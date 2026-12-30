//! Resolving `fiber:` references, building the child's command and watching
//! its socket (`docs/delegates.md`, "Choosing a model" and "Lifetime").

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code; a failure is the test's"
)]

use crate::test_support::{install_extension, load};
use fakes::MUST_SUCCEED_WITHIN;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use contract::ErrorCode;
use contract::SessionId;
use serde_json::json;

use super::{launcher, quota_text, resolver, watcher};
use crate::switch::quota::{LabelQuota, QuotaView};
use extensions::{Quota, QuotaEntry, Window, WindowUse};
use fakes::Deadline;

fn sandbox_handle(enabled: bool) -> crate::settings::SandboxHandle {
    Arc::new(Mutex::new(tools::SandboxSettings {
        enabled,
        allow_write: vec!["/grant with spaces".into()],
        deny_read: vec!["/secret".into()],
        fiber_home: "/fiber".into(),
    }))
}

#[test]
fn sandbox_snapshot_reads_the_live_settings_and_disabled_omits_paths() {
    let handle = sandbox_handle(true);
    let reader = super::sandbox_snapshot_reader(&handle);
    assert_eq!(
        reader().unwrap(),
        [
            "sandbox.enabled=true",
            "sandbox.allow_write=[\"/grant with spaces\"]",
            "sandbox.deny_read=[\"/secret\"]"
        ]
    );
    handle.lock().unwrap().deny_read = vec!["/late-secret".into()];
    assert_eq!(
        reader().unwrap(),
        [
            "sandbox.enabled=true",
            "sandbox.allow_write=[\"/grant with spaces\"]",
            "sandbox.deny_read=[\"/late-secret\"]"
        ]
    );
    handle.lock().unwrap().enabled = false;
    assert_eq!(reader().unwrap(), ["sandbox.enabled=false"]);
}

#[cfg(target_os = "linux")]
#[test]
fn sandbox_snapshot_rejects_each_non_utf8_path_only_when_enabled() {
    use std::os::unix::ffi::OsStringExt as _;
    for key in ["sandbox.allow_write", "sandbox.deny_read"] {
        let handle = sandbox_handle(true);
        let path = std::ffi::OsString::from_vec(vec![b'/', 0xff]);
        match key {
            "sandbox.allow_write" => handle.lock().unwrap().allow_write = vec![path.into()],
            "sandbox.deny_read" => handle.lock().unwrap().deny_read = vec![path.into()],
            _ => unreachable!(),
        }
        let reader = super::sandbox_snapshot_reader(&handle);
        assert_eq!(reader(), Err(key.into()));
        handle.lock().unwrap().enabled = false;
        assert_eq!(reader().unwrap(), ["sandbox.enabled=false"]);
    }
}

#[test]
fn sandbox_overrides_follow_the_credential_for_spawn_fork_and_resume() {
    let mut spawn = launched();
    spawn.start = jobs::Start::Fresh(jobs::Fresh::Spawn {
        model: "fake/m".into(),
        credential: Some("personal".into()),
    });
    let fork = jobs::Launched {
        start: jobs::Start::Fresh(jobs::Fresh::Fork {
            from: jobs::Forking {
                point: contract::shapes::Point {
                    project: None,
                    session_id: SessionId("s_parent".into()),
                    seq: contract::Seq(1),
                },
                model: "fiber:fake/m".into(),
            },
        }),
        ..launched()
    };
    let parent_run_layer = vec![
        "model=parent/m".to_owned(),
        "reviewer.model=scripted/reviewer.json".to_owned(),
        "reviewer.block_limits.session=2".to_owned(),
        "providers.fake.credential=\"parent\"".to_owned(),
        "sandbox.enabled=false".to_owned(),
        "malformed-parent-override".to_owned(),
    ];
    for mut launch in [spawn, fork, resumed()] {
        let is_spawn = matches!(&launch.start, jobs::Start::Fresh(jobs::Fresh::Spawn { .. }));
        launch.run_layer = parent_run_layer.clone();
        launch.sandbox = super::sandbox_snapshot_reader(&sandbox_handle(true))().unwrap();
        let run_layer = parent_run_layer.clone();
        let argv: Vec<_> = super::launcher_with_run_layer(
            std::path::Path::new("/bin/fiber"),
            Arc::new(move || run_layer.clone()),
        )(&launch)
        .get_args()
        .map(|arg| arg.to_str().unwrap().to_owned())
        .collect();
        let overrides: Vec<_> = argv
            .windows(2)
            .filter(|pair| pair[0] == "-c")
            .map(|pair| pair[1].clone())
            .collect();
        let mut expected = Vec::new();
        if is_spawn {
            expected.push("providers.fake.credential=\"personal\"".to_owned());
            expected.extend([
                "reviewer.model=scripted/reviewer.json".to_owned(),
                "reviewer.block_limits.session=2".to_owned(),
                "sandbox.enabled=false".to_owned(),
                "malformed-parent-override".to_owned(),
            ]);
        } else {
            expected.extend(parent_run_layer.iter().cloned());
        }
        expected.extend([
            "sandbox.enabled=true".to_owned(),
            "sandbox.allow_write=[\"/grant with spaces\"]".to_owned(),
            "sandbox.deny_read=[\"/secret\"]".to_owned(),
            "reviewer.enabled=true".to_owned(),
        ]);
        assert_eq!(overrides, expected);
    }
}

#[test]
fn reviewer_choice_is_shared_by_spawn_and_fork_wiring() {
    let root = fakes::TempDir::new("delegate-reviewer-setting");
    let delegates = delegates_for(&root, "s_parent").with_reviewer_enabled(false);
    assert!(!delegates.tool().wiring.reviewer_enabled);
    assert!(!delegates.fork().wiring.reviewer_enabled);
}

#[test]
fn live_spawn_forwards_person_approval_requirement() {
    let root = fakes::TempDir::new("delegate-person-approval");
    let delegates = delegates_for(&root, "s_parent");
    let tool = delegates.tool();
    let arguments = json!({"reviewer": "yolo"}).as_object().unwrap().clone();

    assert!(contract::tool::Tool::requires_person_approval(
        &tool, &arguments
    ));
}

#[test]
fn reviewer_setting_is_last_for_spawn_fork_and_resume_launches() {
    let fork = jobs::Launched {
        start: jobs::Start::Fresh(jobs::Fresh::Fork {
            from: jobs::Forking {
                point: contract::shapes::Point {
                    project: None,
                    session_id: SessionId("s_parent".into()),
                    seq: contract::Seq(1),
                },
                model: "fiber:fake/m".into(),
            },
        }),
        ..launched()
    };
    for mut launch in [launched(), fork, resumed()] {
        launch.reviewer_enabled = false;
        launch.run_layer = vec!["reviewer.enabled=true".into()];
        let snapshot = launch.run_layer.clone();
        let argv: Vec<_> = super::launcher_with_run_layer(
            std::path::Path::new("/bin/fiber"),
            Arc::new(move || snapshot.clone()),
        )(&launch)
        .get_args()
        .map(|arg| arg.to_str().unwrap().to_owned())
        .collect();
        let overrides: Vec<_> = argv
            .windows(2)
            .filter(|pair| pair[0] == "-c")
            .map(|pair| pair[1].as_str())
            .collect();
        assert_eq!(overrides.last(), Some(&"reviewer.enabled=false"));
        assert_eq!(
            overrides
                .iter()
                .filter(|value| value.starts_with("reviewer.enabled="))
                .count(),
            2
        );
    }
}

/// Installs a provider `fake` with a leveled model `m` and a plain model
/// `plain` (unless `install` is false), writes `{"roles": <roles>}` to
/// the test home's configuration, and returns the loaded registry with
/// that configuration.
fn rig_with(roles: serde_json::Value, install: bool) -> (extensions::Providers, config::Config) {
    let root = fakes::TempDir::new("fd");
    rig_loaded(&root, roles, install, &[], None)
}

/// Loads a rig in `root`: the fake provider reads its key from the
/// environment, so `default` is always a label it has, and `stored` are
/// stored as `credentials/fake/<label>` on disk. `repo_roles` writes a
/// repository-layer `{"roles": ...}` into the workspace. Callers needing
/// the stored labels or the repository layer keep `root` alive: the label
/// set is read from disk at call time.
fn rig_loaded(
    root: &fakes::TempDir,
    roles: serde_json::Value,
    install: bool,
    stored: &[&str],
    repo_roles: Option<&serde_json::Value>,
) -> (extensions::Providers, config::Config) {
    let home = root.path().join("home");
    if install {
        install_extension(
            &home,
            "extensions/fake",
            serde_json::from_str(
                r#"{"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1}"#,
            )
            .unwrap(),
            &[(
                "fake",
                serde_json::from_str(
                    r#"{"name": "fake", "credential": {"env": "FIBER_TEST_FAKE_KEY"}, "models": [
            {"id": "m", "protocol": "openai-responses", "base_url": "http://127.0.0.1:9/v1",
             "context_window": 1000, "thinking_levels": ["low", "high"], "thinking_default": "low"},
            {"id": "colon:ultra", "protocol": "openai-responses", "base_url": "http://127.0.0.1:9/v1",
             "context_window": 1000},
            {"id": "plain", "protocol": "openai-responses", "base_url": "http://127.0.0.1:9/v1",
             "context_window": 1000}
        ]}"#,
                )
                .unwrap(),
            )],
        );
    } else {
        ::support::private_fs::create_private_dir(&home).unwrap();
    }
    for label in stored {
        config::store_credential(
            &home,
            "fake",
            label,
            &config::Secret::new(format!("{label}-key")),
        )
        .unwrap();
    }
    std::fs::write(
        home.join("config.json"),
        json!({"roles": roles}).to_string(),
    )
    .unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    if let Some(repo_roles) = repo_roles {
        let dir = workspace.join(".fiber");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.json"),
            json!({"roles": repo_roles}).to_string(),
        )
        .unwrap();
    }
    let config = load(&home, &workspace, "test", Vec::<String>::new());
    let (providers, _notices) = extensions::Providers::load(&home).unwrap();
    // `root` is dropped here; the registry and configuration were read.
    (providers, config)
}

/// A rig with `stored` labels on disk for the fake provider, whose temp
/// dir stays alive under the caller: the label set is read from disk at
/// call time.
fn stored_rig(
    roles: serde_json::Value,
    stored: &[&str],
) -> (fakes::TempDir, extensions::Providers, config::Config) {
    let root = fakes::TempDir::new("fd-label");
    let (providers, config) = rig_loaded(&root, roles, true, stored, None);
    (root, providers, config)
}

/// Installs the `fake` provider and returns the loaded registry with
/// `roles` configured.
fn rig(roles: serde_json::Value) -> (extensions::Providers, config::Config) {
    rig_with(roles, true)
}

#[test]
fn a_full_reference_resolves_to_its_provider_model_and_level() {
    let (root, providers, _) = stored_rig(json!({}), &["work"]);
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    assert_eq!(
        (resolve.lookup)("fiber:fake/m:high").unwrap(),
        "fake/m:high"
    );
}

#[test]
fn a_reference_without_a_level_resolves_to_its_provider_model() {
    let (root, providers, _) = stored_rig(json!({}), &["work"]);
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    assert_eq!((resolve.lookup)("fiber:fake/m").unwrap(), "fake/m");
}

#[test]
fn a_level_the_model_does_not_take_fails_with_the_thinking_message() {
    let (root, providers, _) = stored_rig(json!({}), &["work"]);
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    let Err(reason) = (resolve.lookup)("fiber:fake/plain:high") else {
        panic!("a level the model does not take resolves");
    };
    assert!(
        reason.contains("not one model `fake/plain` takes"),
        "{reason}"
    );
}

/// A suffix that is no level name on a model that exists is a level the
/// model does not take (`docs/delegates.md`, "Choosing a model").
#[test]
fn a_suffix_that_is_no_level_name_names_the_models_levels() {
    let (root, providers, _) = stored_rig(json!({}), &["work"]);
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    let reason = (resolve.lookup)("fiber:fake/m:ultra").unwrap_err();
    assert!(
        reason.contains("`ultra`") && reason.contains("takes `low`, `high`"),
        "{reason}"
    );
}

/// Unsupported unknown suffixes retain the model's own refusal and role context.
#[test]
fn unknown_suffixes_on_models_and_roles() {
    let (root, providers, _) = stored_rig(json!({"scout": "fiber:fake/m:ultra"}), &["work"]);
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    for reference in ["fiber:fake/m:ultra", "fake/m:ultra", "scout"] {
        let reason = (resolve.lookup)(reference).unwrap_err();
        assert!(
            reason.contains("`ultra`") && reason.contains("takes `low`, `high`"),
            "{reason}"
        );
    }
    let reason = (resolve.lookup)("fiber:fake/plain:ultra").unwrap_err();
    assert!(reason.contains("takes no thinking level"), "{reason}");
    let reason = (resolve.lookup)("fiber:fake/missing:ultra").unwrap_err();
    assert!(reason.contains("Unknown delegate model"), "{reason}");
    assert_eq!(
        (resolve.lookup)("fiber:fake/colon:ultra").unwrap(),
        "fake/colon:ultra"
    );
}

/// The text before the last `:` may carry a level of its own: it still
/// names a model, so the refusal names the suffix and the model's levels.
#[test]
fn an_unknown_suffix_after_a_level_names_the_models_levels() {
    let (root, providers, _) = stored_rig(json!({"scout": "fiber:fake/m:low:ultra"}), &["work"]);
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    for reference in ["fiber:fake/m:high:ultra", "fake/m:low:ultra", "scout"] {
        let reason = (resolve.lookup)(reference).unwrap_err();
        assert!(
            reason.contains("`ultra`") && reason.contains("takes `low`, `high`"),
            "{reason}"
        );
    }
}

/// A `scripted/` reference keeps the unknown refusal even with its script
/// registered.
#[test]
fn an_unknown_suffix_on_a_registered_script_stays_unknown() {
    let (root, mut providers, _) = stored_rig(json!({}), &["work"]);
    providers.add_scripted("scripted/a.json");
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    for reference in ["fiber:scripted/a.json:ultra", "scripted/a.json:ultra"] {
        assert_eq!(
            (resolve.lookup)(reference).unwrap_err(),
            format!("Unknown delegate model \"{reference}\".")
        );
    }
}

/// A level the model does not take refuses with the model's own levels on
/// the first line, then the roles line, then the closest references, then
/// the pointer: the order `ModelUnresolved` prints. The closest list is
/// pinned by count and prefix only; its ranking is `suggest_tests.rs`'s.
#[test]
fn a_bad_level_on_a_valid_model_names_its_levels_before_the_roles_and_references() {
    let (root, providers, _) = stored_rig(json!({"deep": "fiber:fake/m:high"}), &["work"]);
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    let typed = "fiber:fake/m:medium";
    let Err(reason) = (resolve.lookup)(typed) else {
        panic!("a level the model does not take resolves");
    };
    let levels =
        "The thinking level `medium` is not one model `fake/m` takes: it takes `low`, `high`.";
    assert_eq!(reason, levels);
    let Err(two) = (resolve.lookup)("fiber:fake/m:high:low") else {
        panic!("two levels resolve");
    };
    assert_eq!(
        two,
        "`fiber:fake/m:high:low` names two thinking levels, `high` and `low`; name one."
    );
    let closest = (resolve.closest)(typed);
    assert_eq!(closest.len(), 3, "{closest:?}");
    assert!(
        closest.iter().all(|entry| entry.starts_with("fiber:fake/")),
        "{closest:?}"
    );
    let message = jobs::JobsError::ModelUnresolved {
        reason,
        roles: resolve.roles.to_string(),
        closest: closest.clone(),
    }
    .to_string();
    let lines: Vec<&str> = message.lines().collect();
    assert_eq!(
        lines,
        [
            levels,
            "Roles: deep",
            &format!("Closest references: {}", closest.join(", ")),
            "Call delegate_models for every reference.",
        ],
        "{message}"
    );
}

/// A catalogue of 41 models, one with a 3004-character id, still suggests
/// exactly 3 references for a typo of the long one, each printed whole: the
/// bound counts the parts of a refusal, and a suggested id is exempt from it.
#[test]
fn a_big_catalogue_with_a_long_id_suggests_at_most_three_each_whole() {
    let root = fakes::TempDir::new("fd-big");
    let home = root.path().join("home");
    let long_id = format!("long{}", "x".repeat(3000));
    let mut models: Vec<serde_json::Value> = (0..40)
        .map(|n| {
            json!({"id": format!("m{n:02}"), "protocol": "openai-responses",
                   "base_url": "http://127.0.0.1:9/v1", "context_window": 1000})
        })
        .collect();
    models.push(json!({"id": long_id, "protocol": "openai-responses",
                       "base_url": "http://127.0.0.1:9/v1", "context_window": 1000}));
    install_extension(
        &home,
        "extensions/fake",
        json!({"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1}),
        &[(
            "fake",
            json!({"name": "fake", "credential": {"env": "FIBER_TEST_FAKE_KEY"}, "models": models}),
        )],
    );
    // A stored label logs the provider in, so it is switched on without
    // the environment variable set.
    config::store_credential(
        &home,
        "fake",
        "work",
        &config::Secret::new("work-key".to_owned()),
    )
    .unwrap();
    std::fs::write(home.join("config.json"), json!({"roles": {}}).to_string()).unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let config = load(
        &home,
        &workspace,
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let (providers, _notices) = extensions::Providers::load(&home).unwrap();
    let resolve = resolver(&providers, &config, "fake/m00");
    let typed = format!("fiber:fake/long{}y", "x".repeat(2999));
    let Err(reason) = (resolve.lookup)(&typed) else {
        panic!("a typo of a model resolves");
    };
    assert_eq!(reason, format!("Unknown delegate model {typed:?}."));
    let closest = (resolve.closest)(&typed);
    assert_eq!(closest.len(), 3, "out of a pool of 41");
    assert_eq!(closest[0], format!("fiber:fake/{long_id}"));
    let message = jobs::JobsError::ModelUnresolved {
        reason,
        roles: resolve.roles.to_string(),
        closest: closest.clone(),
    }
    .to_string();
    let lines: Vec<&str> = message.lines().collect();
    assert_eq!(lines.len(), 4, "{} bytes", message.len());
    assert_eq!(
        lines[2],
        format!("Closest references: {}", closest.join(", "))
    );
    assert!(message.len() > 2048, "{} bytes", message.len());
}

#[test]
fn scripted_references_require_a_nonempty_path_without_a_colon() {
    let (providers, config) = rig(json!({}));
    let resolve = resolver(&providers, &config, "fake/m");

    assert_eq!(
        (resolve.lookup)("fiber:scripted/run.json").unwrap(),
        "scripted/run.json"
    );
    assert_eq!(
        (resolve.lookup)("fiber:scripted/run:bad.json").unwrap_err(),
        "Unknown delegate model \"fiber:scripted/run:bad.json\"."
    );
}

#[test]
fn an_unknown_model_lists_the_valid_references() {
    let (providers, config) = rig(json!({}));
    let resolve = resolver(&providers, &config, "fake/m");
    assert_eq!(
        (resolve.lookup)("fiber:fake/nope").unwrap_err(),
        "Unknown delegate model \"fiber:fake/nope\"."
    );
}

#[test]
fn a_bare_reference_resolves_through_the_fiber_prefix() {
    let (root, providers, _) = stored_rig(json!({}), &["work"]);
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    assert_eq!((resolve.lookup)("fake/m").unwrap(), "fake/m");
    // `claude:opus` is an arbitrary unknown model reference, not a harness.
    assert_eq!(
        (resolve.lookup)("claude:opus").unwrap_err(),
        "Unknown delegate model \"claude:opus\"."
    );
}

#[test]
fn a_bare_reference_with_a_level_resolves() {
    let (root, providers, _) = stored_rig(json!({}), &["work"]);
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    assert_eq!((resolve.lookup)("fake/m:high").unwrap(), "fake/m:high");
}

#[test]
fn a_bare_reference_with_a_level_the_model_does_not_take_keeps_the_thinking_message() {
    let (root, providers, _) = stored_rig(json!({}), &["work"]);
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    // Only the `Unknown` refusal is rewritten to the typed argument: a
    // thinking failure passes through untouched, so both forms agree.
    assert_eq!(
        (resolve.lookup)("fake/plain:high").unwrap_err(),
        (resolve.lookup)("fiber:fake/plain:high").unwrap_err()
    );
}

#[test]
fn a_role_named_like_a_bare_reference_resolves_as_the_role() {
    let (root, providers, _) = stored_rig(json!({"fake/m": "fiber:fake/plain"}), &["work"]);
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    // The role check runs first, so the colliding name never reaches
    // the bare-form branch.
    assert_eq!((resolve.lookup)("fake/m").unwrap(), "fake/plain");
}

#[test]
fn an_unknown_bare_reference_names_the_typed_argument() {
    let (root, providers, _) = stored_rig(json!({}), &["work"]);
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    // The refusal names `nope/x`, not the `fiber:`-prefixed form the
    // lookup resolved internally.
    assert_eq!(
        (resolve.lookup)("nope/x").unwrap_err(),
        "Unknown delegate model \"nope/x\"."
    );
}

#[test]
fn a_bare_reference_on_a_switched_off_provider_is_refused() {
    // Installed but never logged in: the fake's only credential source
    // is its unset `FIBER_TEST_FAKE_KEY` variable and no label is
    // stored, so the switched-on narrowing from #4190 leaves it out.
    let (providers, config) = rig(json!({}));
    let resolve = resolver(&providers, &config, "fake/m");
    assert_eq!(
        (resolve.lookup)("fake/m").unwrap_err(),
        "Unknown delegate model \"fake/m\"."
    );
    assert_eq!(
        (resolve.lookup)("fake/m:ultra").unwrap_err(),
        "Unknown delegate model \"fake/m:ultra\"."
    );
    assert_eq!(
        resolve.catalogue.as_ref(),
        "Session model: fiber:fake/m\nRoles: none\nReferences: none"
    );
}

#[test]
fn a_bare_id_without_a_provider_is_refused() {
    let (providers, config) = rig(json!({}));
    let resolve = resolver(&providers, &config, "fake/m");
    assert_eq!(
        (resolve.lookup)("fiber:m").unwrap_err(),
        "Unknown delegate model \"fiber:m\"."
    );
}

#[test]
fn odd_references_list_the_valid_references() {
    let (providers, config) = rig(json!({}));
    let resolve = resolver(&providers, &config, "fake/m");
    for reference in ["fiber:", "fiber:/", "fiber:fake/m:", "fiber:fake/"] {
        assert_eq!(
            (resolve.lookup)(reference).unwrap_err(),
            format!("Unknown delegate model {reference:?}."),
            "{reference}"
        );
    }
}

#[test]
fn a_role_resolves_to_its_reference_and_level() {
    let (root, providers, _) = stored_rig(json!({"deep": "fiber:fake/m:high"}), &["work"]);
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    assert_eq!((resolve.lookup)("deep").unwrap(), "fake/m:high");
}

#[test]
fn a_role_object_resolves_through_its_model() {
    let (root, providers, _) = stored_rig(
        json!({"fast": {"model": "fiber:fake/plain", "credential": "work"}}),
        &["work"],
    );
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    assert_eq!((resolve.lookup)("fast").unwrap(), "fake/plain");
}

#[test]
fn a_bare_switched_on_provider_role_resolves() {
    let (root, providers, _) = stored_rig(json!({"plain": "fake/plain"}), &["work"]);
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    assert_eq!((resolve.lookup)("plain").unwrap(), "fake/plain");
}

#[test]
fn a_role_to_another_harness_or_unknown_model_is_refused() {
    let (providers, config) = rig(json!({
        "gone": "claude:opus",
        "bare": "fake/m",
        "missing": "fiber:fake/nope",
    }));
    let resolve = resolver(&providers, &config, "fake/m");
    assert_eq!(
        (resolve.lookup)("gone").unwrap_err(),
        "Role \"gone\" maps to \"claude:opus\": Unknown delegate model \"claude:opus\"."
    );
    assert_eq!(
        (resolve.lookup)("bare").unwrap_err(),
        "Role \"bare\" maps to \"fake/m\": Unknown delegate model \"fake/m\"."
    );
    assert_eq!(
        (resolve.lookup)("missing").unwrap_err(),
        "Role \"missing\" maps to \"fiber:fake/nope\": Unknown delegate model \"fiber:fake/nope\"."
    );
}

#[test]
fn a_role_with_a_level_its_model_does_not_take_is_refused() {
    let (root, providers, _) = stored_rig(json!({"bad": "fiber:fake/plain:high"}), &["work"]);
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    let reason = (resolve.lookup)("bad").unwrap_err();
    assert!(
        reason.starts_with("Role \"bad\" maps to \"fiber:fake/plain:high\": "),
        "{reason}"
    );
    assert!(
        reason.contains("not one model `fake/plain` takes"),
        "{reason}"
    );
}

#[test]
fn roles_do_not_chain() {
    let (root, providers, _) = stored_rig(json!({"a": "b", "b": "fiber:fake/m"}), &["work"]);
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    // `a` maps to `b`, which is resolved as a reference only: no role
    // lookup follows.
    assert_eq!(
        (resolve.lookup)("a").unwrap_err(),
        "Role \"a\" maps to \"b\": Unknown delegate model \"b\"."
    );
    assert_eq!((resolve.lookup)("b").unwrap(), "fake/m");
}

#[test]
fn the_catalogue_lists_roles_then_references_sorted() {
    let (root, providers, _) = stored_rig(
        json!({
            "gone": "claude:opus",
            "deep": "fiber:fake/m:high",
            "fast": {"model": "fiber:fake/plain"},
            "bare": "fake/plain",
        }),
        &["work"],
    );
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    assert_eq!(
        resolve.catalogue.as_ref(),
        "Session model: fiber:fake/m\nRoles:\nbare: fiber:fake/plain\ndeep: fiber:fake/m:high\nfast: fiber:fake/plain\ngone: claude:opus (unavailable)\nReferences:\nfake (3):\nfiber:fake/colon:ultra\nfiber:fake/m (thinking: low, high)\nfiber:fake/plain"
    );
}

#[test]
fn an_empty_catalogue_reads_none() {
    let (providers, config) = rig_with(json!({}), false);
    let resolve = resolver(&providers, &config, "fake/m");
    assert_eq!(
        resolve.catalogue.as_ref(),
        "Session model: fiber:fake/m\nRoles: none\nReferences: none"
    );
}

#[test]
fn lookup_and_catalogue_agree_for_every_role() {
    let (root, providers, _) = stored_rig(
        json!({
            "gone": "claude:opus",
            "deep": "fiber:fake/m:high",
            "fast": {"model": "fiber:fake/plain"},
            "bare": "fake/plain",
        }),
        &["work"],
    );
    let config = load(
        &root.path().join("home"),
        &root.path().join("workspace"),
        "test",
        vec!["providers.fake.credential=default".to_owned()],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    let catalogue = resolve.catalogue.as_ref().to_owned();
    let rest = catalogue
        .strip_prefix("Session model: fiber:fake/m\n")
        .expect("the session first line");
    let mut sections = rest.split("\nReferences:\n");
    let roles = sections
        .next()
        .expect("a roles section")
        .strip_prefix("Roles:\n")
        .expect("the roles header");
    let references = sections.next().expect("a references section");
    // At least one role on each side, so the test asserts a positive
    // fact about each branch.
    let mut usable = 0;
    let mut unavailable = 0;
    for line in roles.split('\n') {
        let (name, target) = line.split_once(": ").expect("a role line");
        let (target, marked) = match target.strip_suffix(" (unavailable)") {
            Some(target) => (target, true),
            None => (target, false),
        };
        match (resolve.lookup)(name) {
            Ok(resolved) => {
                assert!(!marked, "{name} is marked but resolves");
                assert_eq!(format!("fiber:{resolved}"), target);
                usable += 1;
            }
            Err(_) => {
                assert!(marked, "{name} resolves nothing but is unmarked");
                unavailable += 1;
            }
        }
    }
    assert!(usable > 0 && unavailable > 0);
    // Every listed reference looks up `Ok`.
    let mut seen = 0;
    if references == "none" {
        panic!("the fixture lists references");
    }
    for line in references.split('\n') {
        if line.ends_with(':') {
            continue;
        }
        let reference = line.split_once(' ').map(|(head, _)| head).unwrap_or(line);
        assert!((resolve.lookup)(reference).is_ok(), "{reference}");
        seen += 1;
    }
    assert!(seen > 0);
}

/// The launch the runner receives for one delegate.
fn launched() -> jobs::Launched {
    jobs::Launched {
        worktree: None,
        depth: 1,
        session_id: SessionId("s_child".into()),
        job_id: contract::JobId("j_1".into()),
        parent: SessionId("s_parent".into()),
        prompt: "scan the tree".to_owned(),
        workspace: std::path::PathBuf::from("/w"),
        added: Vec::new(),
        run_layer: Vec::new(),
        reviewer_enabled: true,
        sandbox: Vec::new(),
        start: jobs::Start::Fresh(jobs::Fresh::Spawn {
            model: "fake/m:high".to_owned(),
            credential: None,
        }),
    }
}

#[test]
fn isolated_launch_carries_the_precreated_workspace_and_worktree_flag() {
    let mut launched = launched();
    launched.workspace = "/fiber/worktrees/s_child".into();
    launched.worktree = Some(contract::shapes::Worktree {
        path: launched.workspace.to_string_lossy().into_owned(),
        branch: "fiber/s_child".into(),
        repository: None,
    });
    let command = launcher(std::path::Path::new("/bin/fiber"))(&launched);
    let argv: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        argv,
        [
            "session",
            "--id=s_child",
            "--workspace=/fiber/worktrees/s_child",
            "--model=fake/m:high",
            "-c",
            "reviewer.enabled=true",
            "--prompt=scan the tree",
            "--worktree",
            "--parent=s_parent",
            "--delegate-id=j_1",
            "--depth=1"
        ]
    );
}

const HANGING_GIT_CHILD: &str = "FIBER_DELEGATE_WORKTREE_HANG_CHILD";
const HANGING_GIT_GROUP: &str = "FIBER_DELEGATE_WORKTREE_HANG_GROUP";

#[test]
fn worktree_creator_bounds_hanging_git_add() {
    if std::env::var_os(HANGING_GIT_CHILD).is_some() {
        let rig = service_rig(0);
        fakes::git::git(rig._dir.path(), &["init", "--quiet"]);
        std::fs::write(rig._dir.path().join("file.txt"), "x").unwrap();
        fakes::git::git(rig._dir.path(), &["add", "."]);
        fakes::git::git(rig._dir.path(), &["commit", "--quiet", "-m", "first"]);

        let output = spawn_output(&rig.delegates.tool(), &isolated_arguments(rig._dir.path()));
        let failure = output.error.expect("a hanging worktree add fails");
        assert_eq!(failure.code, ErrorCode::IoFailed);
        assert!(failure.message.contains("git worktree add"), "{failure:?}");
        assert!(failure.message.contains("120"), "{failure:?}");
        return;
    }

    let temp = fakes::TempDir::new("delegate-hanging-worktree-add");
    let bin = temp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let stub = bin.join("git");
    std::fs::write(
        &stub,
        "#!/bin/sh\ncase \" $* \" in\n  *\" worktree add \"*) printf '%s\\n' \"$$\" > \"$FIBER_DELEGATE_WORKTREE_HANG_GROUP\"; exec sleep 600 ;;\nesac\nPATH=${PATH#*:} exec git \"$@\"\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.to_str().unwrap(),
        std::env::var("PATH").unwrap_or_default()
    );
    let group_file = temp.path().join("git-group");
    let group_path = group_file.to_str().unwrap();
    let name = module_path!().split_once("::").unwrap().1;
    let test = format!("{name}::worktree_creator_bounds_hanging_git_add");
    let output = fakes::rerun_prepared(
        &test,
        &[
            (HANGING_GIT_CHILD, "1"),
            (HANGING_GIT_GROUP, group_path),
            ("PATH", path.as_str()),
        ],
        Deadline::after(MUST_SUCCEED_WITHIN),
        |_| {},
    );
    if let Ok(group) = std::fs::read_to_string(&group_file)
        && let Ok(group) = group.trim().parse()
    {
        let watchdog = fakes::Watchdog::group(group);
        if output.status.success() {
            watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
        }
    }
    assert!(
        output.status.success(),
        "the bounded child start failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn delegate_worktree_creation_maps_nonrepository_and_git_failure_codes() {
    fakes::within(
        "delegate creation mapping",
        fakes::Deadline::after(std::time::Duration::from_secs(30)),
        || {
            let home = fakes::TempDir::new("delegate-map-home");
            let workspace = fakes::TempDir::new("delegate-map-workspace");
            let clock: Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
            let create = super::worktree_creator(home.path(), &clock, None);
            let id = SessionId("s_0123456789abcdef".into());
            let Err(error) = create(workspace.path(), &id) else {
                panic!("nonrepository must fail");
            };
            assert_eq!(error.code(), ErrorCode::InvalidArguments);
            assert!(
                error
                    .to_string()
                    .contains(&workspace.path().to_string_lossy().to_string())
            );
            fakes::git::git(workspace.path(), &["init", "--quiet"]);
            let Err(error) = create(workspace.path(), &id) else {
                panic!("unborn HEAD must fail");
            };
            assert_eq!(error.code(), ErrorCode::IoFailed);
        },
    );
}

/// A delegate's worktree is created under the baseline lock, so a confined
/// call that ends meanwhile cannot roll the new registration back
/// (`docs/sandbox.md`, "Protected paths"): a `post-checkout` hook, which runs
/// inside `git worktree add`, finds the lock taken, and the lock is free
/// once the creation returns.
#[cfg(target_os = "linux")]
#[test]
fn worktree_creator_holds_the_baseline_lock_across_git_add() {
    use std::os::unix::fs::PermissionsExt as _;

    if std::process::Command::new("flock")
        .arg("--version")
        .output()
        .is_err()
    {
        // No `flock` binary to probe the lock with.
        return;
    }
    fakes::within(
        "delegate creation lock",
        fakes::Deadline::after(std::time::Duration::from_secs(30)),
        || {
            let home = fakes::TempDir::new("delegate-lock-home");
            let workspace = fakes::git::repo("delegate-lock-workspace");
            // The creation runs a real git child and a hook under its bound.
            // A plain fake clock moves 10 ms per poll of the child, so the
            // bound would expire in a few thousand polls. This clock stays
            // fixed and its sleep only yields, so the bound never expires and
            // the test's own deadline ends a hung creation.
            let fixed = fakes::Overridden::wrap(&fakes::clock::FakeClock::new());
            *support::lock(&fixed.on_sleep) = Some(Box::new(|_, _| std::thread::yield_now()));
            let clock: Arc<dyn contract::clock::Clock> = Arc::new(fixed);
            let common = workspace
                .path()
                .join(".git")
                .canonicalize()
                .expect("the common directory resolves");
            let key = config::ProjectKey::new(support::project_key::project_key(&common))
                .expect("the project key is valid");
            let state = config::project_protected_paths_dir(home.path(), &key);
            std::fs::create_dir_all(&state).expect("the project state exists");
            let lock = state.join("baseline.lock");
            let held = home.path().join("held");
            let hook = workspace.path().join(".git/hooks/post-checkout");
            std::fs::write(
                &hook,
                format!(
                    "#!/bin/sh\nflock -n '{}' -c true || touch '{}'\n",
                    lock.display(),
                    held.display()
                ),
            )
            .expect("the hook is written");
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))
                .expect("the hook is executable");
            let protection = tools::ProtectedPaths::deferred(home.path(), workspace.path())
                .expect("the handle defers");
            // Through the session's own wiring, so a `with_protection` that
            // drops the handle, or a wiring that does not pass it, creates
            // with no lock held and fails the hook's probe below.
            let jobs = jobs::Registry::new(
                home.path().join("artifacts"),
                Arc::clone(&clock),
                Arc::new(fakes::Recorder::default()),
            );
            let create = super::Delegates::new(
                "/bin/fiber".into(),
                home.path().into(),
                SessionId("s_parent".into()),
                workspace.path().into(),
                home.path().join("sessions"),
                jobs,
                Arc::clone(&clock),
                jobs::Resolve {
                    lookup: Arc::new(|_| Err("unused".into())),
                    catalogue: Arc::from("unused"),
                    roles: Arc::from("unused"),
                    closest: Arc::new(|_| Vec::new()),
                    credential: Arc::new(|_| Ok(None)),
                },
                sandbox_handle(false),
                Vec::new(),
            )
            .with_protection(protection)
            .wiring()
            .create;
            let id = SessionId("s_0123456789abcdef".into());

            let (end, _guard) = match create(workspace.path(), &id) {
                Ok(created) => created,
                Err(error) => panic!("the worktree is created: {error}"),
            };

            assert!(
                held.exists(),
                "the baseline lock is taken while git adds the worktree"
            );
            let lock = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&lock)
                .expect("the lock file exists");
            assert!(
                lock.try_lock().is_ok(),
                "the lock is released once the worktree is created"
            );
            assert!(end.path.is_dir(), "the worktree exists");
        },
    );
}

#[test]
fn refused_extension_start_discards_its_created_worktree() {
    let rig = service_rig(0);
    let workspace = fakes::git::repo("delegate-refused-worktree");
    let session = SessionId("s_0123456789abcdef".into());
    let (created, shared) = doors::create_delegate_worktree(
        workspace.path(),
        rig.delegates.home.as_path(),
        &session,
        &std::process::Command::output,
    )
    .unwrap();
    let end = jobs::EndWorktree {
        path: created.path,
        branch: created.branch,
        base: Some(created.base),
        remove: true,
    };
    let path = end.path.clone();
    let branch = end.branch.clone();
    let guard = jobs::WorktreeGuard::new(move || drop(shared));
    let create_end = end.clone();
    let create_guard = guard.clone();
    let mut spawn = rig.delegates.tool();
    spawn.wiring.create = Arc::new(
        #[allow(
            clippy::result_large_err,
            reason = "the jobs boundary returns its typed error by value"
        )]
        move |_, _| Ok((create_end.clone(), create_guard.clone())),
    );
    contract::jobs::Jobs::close_extension_starts(spawn.wiring.registry.as_ref());

    let mut bound = Vec::new();
    let error = spawn
        .start_extension(
            "fiber.test/x",
            &isolated_arguments(workspace.path()),
            &mut |id| bound.push(id.clone()),
        )
        .unwrap_err();

    assert!(matches!(error, jobs::JobsError::ExtensionStartsClosed));
    assert_eq!(bound.len(), 1, "the extension id is bound before creation");
    assert!(!path.exists(), "the refused start's worktree is removed");
    assert!(!fakes::git::branch_exists(workspace.path(), &branch));
}

fn isolated_arguments(workspace: &std::path::Path) -> serde_json::Map<String, serde_json::Value> {
    let mut arguments = arguments();
    arguments.insert("isolation".to_owned(), json!("worktree"));
    arguments.insert("workspace".to_owned(), json!(workspace.to_string_lossy()));
    arguments
}

fn spawn_output(
    spawn: &super::LiveSpawn,
    arguments: &serde_json::Map<String, serde_json::Value>,
) -> contract::tool::Output {
    use contract::tool::Tool as _;
    spawn.run(
        arguments,
        &fakes::CancelToken::new(),
        &fakes::Recorder::default(),
    )
}

fn started_delegate(output: &contract::tool::Output) -> contract::events::DelegateStarted {
    output
        .jobs
        .iter()
        .find_map(|record| match record {
            contract::jobs::JobRecord::DelegateStarted(started) => Some(started.clone()),
            contract::jobs::JobRecord::Started(_)
            | contract::jobs::JobRecord::DelegateFinished(_)
            | contract::jobs::JobRecord::Completed(_) => None,
        })
        .expect("a successful start records delegate_started")
}

#[test]
fn the_launch_runs_the_child_session_with_its_ids_model_and_prompt() {
    let launched = launched();
    let command = launcher(std::path::Path::new("/bin/fiber"))(&launched);
    assert_eq!(command.get_program(), "/bin/fiber");
    let argv: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        argv,
        [
            "session",
            "--id=s_child",
            "--workspace=/w",
            "--model=fake/m:high",
            "-c",
            "reviewer.enabled=true",
            "--prompt=scan the tree",
            "--parent=s_parent",
            "--delegate-id=j_1",
            "--depth=1",
        ]
    );
}

#[test]
fn launch_carries_the_childs_depth() {
    let mut launched = launched();
    launched.depth = 2;
    let command = launcher(std::path::Path::new("/bin/fiber"))(&launched);
    let argv: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert!(
        argv.windows(2)
            .any(|args| args == ["--delegate-id=j_1", "--depth=2"])
    );
}

#[test]
fn launch_carries_inherited_roots_as_added_flags() {
    let mut launch = launched();
    launch.added = vec![
        std::path::PathBuf::from("/shared"),
        std::path::PathBuf::from("/-leading-dash"),
    ];
    let command = launcher(std::path::Path::new("/bin/fiber"))(&launch);
    let argv: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    // One `--added=<path>` per root after `--depth`, so a root starting
    // with `-` still travels as one argument.
    assert_eq!(
        argv,
        [
            "session",
            "--id=s_child",
            "--workspace=/w",
            "--model=fake/m:high",
            "-c",
            "reviewer.enabled=true",
            "--prompt=scan the tree",
            "--parent=s_parent",
            "--delegate-id=j_1",
            "--depth=1",
            "--added=/shared",
            "--added=/-leading-dash",
        ]
    );
}

#[test]
fn fork_launch_carries_inherited_roots_as_added_flags() {
    let mut fork = jobs::Launched {
        start: jobs::Start::Fresh(jobs::Fresh::Fork {
            from: jobs::Forking {
                point: contract::shapes::Point {
                    session_id: SessionId("s_parent".into()),
                    seq: contract::Seq(41),
                    project: None,
                },
                model: "fiber:parent-model".to_owned(),
            },
        }),
        prompt: "-go".to_owned(),
        ..launched()
    };
    fork.added = vec![std::path::PathBuf::from("/shared")];
    let command = launcher(std::path::Path::new("/bin/fiber"))(&fork);
    let argv: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        argv,
        [
            "session",
            "--id=s_child",
            "--workspace=/w",
            "-c",
            "reviewer.enabled=true",
            "--prompt=-go",
            "--forked-from=s_parent",
            "--forked-seq=41",
            "--parent=s_parent",
            "--delegate-id=j_1",
            "--depth=1",
            "--added=/shared",
        ]
    );
}

/// A `Delegates` bound to parent `id`: the temp dir stays alive under
/// the caller, and the sessions dir is where the test writes logs.
fn delegates_for(root: &fakes::TempDir, id: &str) -> super::Delegates {
    let clock: Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    super::Delegates::new(
        "/bin/fiber".into(),
        root.path().into(),
        SessionId(id.to_owned()),
        root.path().into(),
        root.path().join("sessions"),
        jobs,
        clock,
        jobs::Resolve {
            lookup: Arc::new(|_| Err("unused".into())),
            catalogue: Arc::from("unused"),
            roles: Arc::from("unused"),
            closest: Arc::new(|_| Vec::new()),
            credential: Arc::new(|_| Ok(None)),
        },
        sandbox_handle(false),
        Vec::new(),
    )
}

fn log_envelope(session: &str, seq: u64, event: &contract::events::Event) -> contract::Envelope {
    contract::Envelope {
        kind: contract::events::EventKind::from_name(event.kind()),
        session_id: SessionId(session.to_owned()),
        ts: 1_759_150_000_000 + seq,
        schema_version: contract::SCHEMA_VERSION,
        turn_id: None,
        action_id: None,
        seq: Some(contract::Seq(seq)),
        payload: event.payload().unwrap(),
    }
}

fn started(workspace: &str, parent: Option<contract::events::Parent>) -> contract::events::Event {
    contract::events::Event::SessionStarted(contract::events::SessionStarted {
        parent,
        ..contract::events::SessionStarted::new(
            workspace.to_owned(),
            contract::events::Variables {
                path: "/usr/bin".to_owned(),
                names: Vec::new(),
                source: contract::events::VariablesSource::Inherited,
            },
        )
    })
}

fn added_dir(path: &str) -> contract::events::Event {
    contract::events::Event::DirectoryAdded(contract::events::DirectoryAdded {
        path: path.to_owned(),
        inherited: false,
    })
}

fn write_typed_log(sessions: &std::path::Path, session: &str, lines: &[contract::Envelope]) {
    let dir = sessions.join(session);
    std::fs::create_dir_all(&dir).unwrap();
    let mut text = String::new();
    for line in lines {
        text.push_str(&serde_json::to_string(line).unwrap());
        text.push('\n');
    }
    std::fs::write(dir.join("events.jsonl"), text).unwrap();
}

#[test]
fn the_reader_folds_additions_after_wiring() {
    let root = fakes::TempDir::new("fiber-inherited-roots");
    let delegates = delegates_for(&root, "s_cddbea8a971458c5");
    let sessions = root.path().join("sessions");
    let inherited = delegates.tool().wiring.inherited;
    write_typed_log(
        &sessions,
        "s_cddbea8a971458c5",
        &[log_envelope("s_cddbea8a971458c5", 0, &started("/w", None))],
    );
    assert!(inherited().is_empty());
    // Written after the wiring was built: the launch-time read folds
    // the current tail, so the late addition is captured.
    write_typed_log(
        &sessions,
        "s_cddbea8a971458c5",
        &[
            log_envelope("s_cddbea8a971458c5", 0, &started("/w", None)),
            log_envelope("s_cddbea8a971458c5", 1, &added_dir("/shared")),
        ],
    );
    assert_eq!(inherited(), [std::path::PathBuf::from("/shared")]);
}

#[test]
fn the_reader_folds_a_fork_from_the_launch_tail_not_its_selected_point() {
    let root = fakes::TempDir::new("fiber-inherited-point");
    let delegates = delegates_for(&root, "s_cddbea8a971458c5");
    let sessions = root.path().join("sessions");
    let inherited = delegates.tool().wiring.inherited;
    write_typed_log(
        &sessions,
        "s_cddbea8a971458c5",
        &[
            log_envelope("s_cddbea8a971458c5", 0, &started("/w", None)),
            log_envelope("s_cddbea8a971458c5", 1, &added_dir("/shared")),
            log_envelope("s_cddbea8a971458c5", 2, &added_dir("/later")),
        ],
    );
    // The delegate's conversation point precedes `/later`, but its
    // boundary is the parent's launch-time state: the point never
    // narrows these roots.
    assert_eq!(
        inherited(),
        [
            std::path::PathBuf::from("/shared"),
            std::path::PathBuf::from("/later")
        ]
    );
}

#[test]
fn a_descendant_launch_folds_the_childs_own_log() {
    let root = fakes::TempDir::new("fiber-inherited-descendant");
    let delegates = delegates_for(&root, "s_53c9085371d7d9a7");
    let sessions = root.path().join("sessions");
    let inherited = delegates.tool().wiring.inherited;
    // What a spawn child wrote: its `session_started` naming its parent,
    // then the inherited roots as its own `directory_added` events. The
    // grandchild's launch folds them from the child's log, so no
    // ancestor-log walk is needed.
    write_typed_log(
        &sessions,
        "s_53c9085371d7d9a7",
        &[
            log_envelope(
                "s_53c9085371d7d9a7",
                0,
                &started(
                    "/w",
                    Some(contract::events::Parent {
                        session_id: SessionId("s_cddbea8a971458c5".into()),
                        delegate_id: contract::JobId("j_1".into()),
                    }),
                ),
            ),
            log_envelope("s_53c9085371d7d9a7", 1, &added_dir("/shared")),
        ],
    );
    assert_eq!(inherited(), [std::path::PathBuf::from("/shared")]);
}

fn tool_depth() -> u32 {
    let dir = fakes::TempDir::new("fiber-delegate-depth");
    let clock: Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        dir.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    super::Delegates::new(
        "/bin/fiber".into(),
        dir.path().into(),
        SessionId("s_parent".into()),
        dir.path().into(),
        dir.path().join("sessions"),
        jobs,
        clock,
        jobs::Resolve {
            lookup: Arc::new(|_| Err("unused".into())),
            catalogue: Arc::from("unused"),
            roles: Arc::from("unused"),
            closest: Arc::new(|_| Vec::new()),
            credential: Arc::new(|_| Ok(None)),
        },
        sandbox_handle(false),
        Vec::new(),
    )
    .tool()
    .wiring
    .depth
}

#[test]
fn top_level_depth_defaults_to_zero() {
    assert_eq!(super::depth(), 0);
    assert_eq!(tool_depth(), 0);
}

#[test]
fn the_first_session_depth_reaches_its_tool() {
    super::set_depth(1);
    super::set_depth(2);
    assert_eq!(super::depth(), 1);
    assert_eq!(tool_depth(), 1);
}

#[test]
fn a_delegate_of_a_login_shell_session_carries_the_flag() {
    r#loop::set_variables_source(contract::events::VariablesSource::LoginShell);
    let launched = launched();
    let argv: Vec<_> = launcher(std::path::Path::new("/bin/fiber"))(&launched)
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(argv.last().map(String::as_str), Some("--login-shell"));
}

/// Serves one subscription on the socket `home/run/<id>`: acknowledges it,
/// then sends one `fiber_exited` line per `seq`, each carrying it, and
/// closes. The thread owns the listener and ends once it served the one
/// connection.
fn serve(home: &std::path::Path, id: &str, seqs: Vec<Option<u64>>) -> std::thread::JoinHandle<()> {
    let run = home.join("run");
    std::fs::create_dir_all(&run).unwrap();
    // Bound before returning, so the socket file exists when the watch
    // connects; only the accept runs on the thread.
    let listener = UnixListener::bind(run.join(id)).unwrap();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut writer = stream;
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let command: serde_json::Value = serde_json::from_str(&line).unwrap();
        let accepted = json!({
            "kind": "command_accepted",
            "payload": {"command_id": command["id"]},
            "schema_version": contract::SCHEMA_VERSION,
            "ts": 0,
        });
        writeln!(writer, "{accepted}").unwrap();
        for seq in seqs {
            let line = match seq {
                Some(seq) => json!({
                    "kind": "fiber_exited",
                    "session_id": "s_test",
                    "ts": 0,
                    "schema_version": contract::SCHEMA_VERSION,
                    "seq": seq,
                    "payload": {},
                }),
                None => json!({
                    "kind": "fiber_exited",
                    "session_id": "s_test",
                    "ts": 0,
                    "schema_version": contract::SCHEMA_VERSION,
                    "payload": {},
                }),
            };
            writeln!(writer, "{line}").unwrap();
        }
    })
}

#[test]
fn the_watch_maps_the_socket_exit_to_the_runner_exit() {
    let root = fakes::TempDir::new("dw");
    let home = root.path().join("home");
    let _served = serve(&home, "s_exited", vec![None]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let watched = watch_bounded(&watcher(&home), "s_exited", None, &seen).unwrap();
    assert!(matches!(watched, jobs::Watched::Exited));
    assert_eq!(*seen.lock().unwrap(), ["fiber_exited"]);
}

#[test]
fn the_watch_maps_a_close_before_the_exit_to_the_runner_close() {
    let root = fakes::TempDir::new("dw");
    let home = root.path().join("home");
    let _served = serve(&home, "s_closed", vec![]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let watched = watch_bounded(&watcher(&home), "s_closed", None, &seen).unwrap();
    assert!(matches!(watched, jobs::Watched::Closed));
}

#[test]
fn a_refused_watch_is_an_error() {
    let root = fakes::TempDir::new("dw");
    let home = root.path().join("home");
    std::fs::create_dir_all(home.join("run")).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    assert!(watch_bounded(&watcher(&home), "s_missing", None, &seen).is_err());
}

/// Runs the watch on a thread and receives its outcome within the shared must-succeed bound: every
/// blocking socket read happens there, so a watch that never returns
/// fails the test instead of hanging it. Seen envelope kinds arrive over
/// the shared record.
#[track_caller]
fn watch_bounded(
    watch: &jobs::Watch,
    id: &str,
    after: Option<u64>,
    seen: &Arc<Mutex<Vec<String>>>,
) -> std::io::Result<jobs::Watched> {
    let watch = Arc::clone(watch);
    let id = SessionId(id.to_owned());
    let seen = Arc::clone(seen);
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut on_line = |envelope: &contract::Envelope| {
            seen.lock().unwrap().push(envelope.kind.name().to_owned());
        };
        done.send(watch(&id, after, &mut on_line)).unwrap_or(());
    });
    Deadline::after(MUST_SUCCEED_WITHIN).recv_or_fail(&finished, "the watch to return")
}

fn resumed() -> jobs::Launched {
    jobs::Launched {
        worktree: None,
        depth: 1,
        session_id: SessionId("s_child".into()),
        job_id: contract::JobId("j_1".into()),
        parent: SessionId("s_parent".into()),
        prompt: "- also check Y".to_owned(),
        workspace: std::path::PathBuf::from("/w"),
        added: Vec::new(),
        run_layer: Vec::new(),
        reviewer_enabled: true,
        sandbox: Vec::new(),
        start: jobs::Start::Resume,
    }
}

#[test]
fn a_resume_builds_the_resume_argv_with_the_message_whole_and_no_model() {
    let command = launcher(std::path::Path::new("/bin/fiber"))(&resumed());
    assert_eq!(command.get_program(), "/bin/fiber");
    let argv: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    // One `--prompt=<message>` argument, so a message starting with `-`
    // reaches the child whole; no `--model`.
    assert_eq!(
        argv,
        [
            "session",
            "--id=s_child",
            "--workspace=/w",
            "-c",
            "reviewer.enabled=true",
            "--resume",
            "--prompt=- also check Y",
            "--parent=s_parent",
            "--delegate-id=j_1",
            "--depth=1",
        ]
    );
    assert!(!argv.iter().any(|arg| arg.starts_with("--model")));
}

#[test]
fn a_fork_builds_the_fork_argv_with_no_model_or_credential() {
    let fork = jobs::Launched {
        worktree: None,
        start: jobs::Start::Fresh(jobs::Fresh::Fork {
            from: jobs::Forking {
                point: contract::shapes::Point {
                    session_id: SessionId("s_parent".into()),
                    seq: contract::Seq(41),
                    project: None,
                },
                model: "fiber:parent-model".to_owned(),
            },
        }),
        prompt: "-go".to_owned(),
        ..launched()
    };
    let command = launcher(std::path::Path::new("/bin/fiber"))(&fork);
    assert_eq!(command.get_program(), "/bin/fiber");
    let argv: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    // One `--forked-from` and one `--forked-seq` in `to_argv` order,
    // with the delegate's ids and no `--model` or credential override:
    // a fork continues its point on the parent's build.
    assert_eq!(
        argv,
        [
            "session",
            "--id=s_child",
            "--workspace=/w",
            "-c",
            "reviewer.enabled=true",
            "--prompt=-go",
            "--forked-from=s_parent",
            "--forked-seq=41",
            "--parent=s_parent",
            "--delegate-id=j_1",
            "--depth=1",
        ]
    );
    // Side by side, the same launch as a spawn carries the model, the
    // credential pair and the label, none of which the fork emits.
    let spawned = jobs::Launched {
        worktree: None,
        start: jobs::Start::Fresh(jobs::Fresh::Spawn {
            model: "fake/m:high".to_owned(),
            credential: Some("work".to_owned()),
        }),
        prompt: "scan the tree".to_owned(),
        ..launched()
    };
    let argv: Vec<_> = launcher(std::path::Path::new("/bin/fiber"))(&spawned)
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert!(
        argv.iter().any(|arg| arg.starts_with("--model")),
        "{argv:?}"
    );
    assert!(argv.iter().any(|arg| arg == "-c"), "{argv:?}");
    assert!(
        argv.iter()
            .any(|arg| arg == "providers.fake.credential=\"work\""),
        "{argv:?}"
    );
    // And the fork argv carries none of those shapes.
    let fork_argv: Vec<_> = launcher(std::path::Path::new("/bin/fiber"))(&fork)
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert!(
        !fork_argv.iter().any(|arg| arg.starts_with("--model")),
        "{fork_argv:?}"
    );
    assert!(fork_argv.iter().any(|arg| arg == "-c"), "{fork_argv:?}");
    assert!(
        fork_argv.iter().any(|arg| arg == "reviewer.enabled=true"),
        "{fork_argv:?}"
    );
    assert!(
        !fork_argv.iter().any(|arg| arg.starts_with("--credential")),
        "{fork_argv:?}"
    );
}

#[test]
fn a_resume_of_a_login_shell_session_carries_the_flag_last() {
    r#loop::set_variables_source(contract::events::VariablesSource::LoginShell);
    let resumed = resumed();
    let argv: Vec<_> = launcher(std::path::Path::new("/bin/fiber"))(&resumed)
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(argv.last().map(String::as_str), Some("--login-shell"));
    // A new delegate's argv is unchanged.
    let launched = launched();
    let argv: Vec<_> = launcher(std::path::Path::new("/bin/fiber"))(&launched)
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(argv.last().map(String::as_str), Some("--login-shell"));
}

#[test]
fn the_watch_skips_a_replayed_exit_at_or_before_the_boundary() {
    let root = fakes::TempDir::new("dw");
    let home = root.path().join("home");
    let _served = serve(&home, "s_replay", vec![Some(5)]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let watched = watch_bounded(&watcher(&home), "s_replay", Some(5), &seen).unwrap();
    assert!(matches!(watched, jobs::Watched::Closed));
    assert!(seen.lock().unwrap().is_empty(), "no line passes");
}

#[test]
fn the_watch_without_a_boundary_takes_the_replayed_exit() {
    let root = fakes::TempDir::new("dw");
    let home = root.path().join("home");
    let _served = serve(&home, "s_replay", vec![Some(5)]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let watched = watch_bounded(&watcher(&home), "s_replay", None, &seen).unwrap();
    assert!(matches!(watched, jobs::Watched::Exited));
    assert_eq!(*seen.lock().unwrap(), ["fiber_exited"]);
}

/// Serves one steer on the socket `home/run/<id>`: answers the subscribe
/// with this build's schema, reads the steer line and the tools probe,
/// answers the probe, then answers the steer. Bound before returning, so
/// the socket exists when the seam connects; the thread owns the listener
/// and serves the one connection. The parsed steer line comes back over
/// the channel: `None` when the client closed after the subscribe, so no
/// byte of the steer line was written.
fn serve_steer(
    home: &std::path::Path,
    id: &str,
    reject: bool,
) -> (
    std::thread::JoinHandle<()>,
    std::sync::mpsc::Receiver<Option<serde_json::Value>>,
) {
    let run = home.join("run");
    std::fs::create_dir_all(&run).unwrap();
    // Bound before returning, so the socket file exists when the seam
    // connects; only the accept runs on the thread.
    let listener = UnixListener::bind(run.join(id)).unwrap();
    let (seen, received) = std::sync::mpsc::channel();
    let served = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut writer = stream;
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let sub: serde_json::Value = serde_json::from_str(&line).unwrap();
        let accepted = json!({
            "kind": "command_accepted",
            "payload": {"command_id": sub["id"]},
            "schema_version": contract::SCHEMA_VERSION,
            "ts": 0,
        });
        writeln!(writer, "{accepted}").unwrap();
        // The steer line, unless the commit refused it and the client
        // closed instead.
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            seen.send(None).unwrap_or(());
            return;
        }
        let steered: serde_json::Value = serde_json::from_str(&line).unwrap();
        // The tools probe follows the steer line on the same connection.
        line.clear();
        reader.read_line(&mut line).unwrap();
        let probe: serde_json::Value = serde_json::from_str(&line).unwrap();
        // The probe's answer proves the message is queued, so it goes
        // first; the steer's answer ends the attempt.
        let probe_ok = json!({
            "kind": "command_accepted",
            "payload": {"command_id": probe["id"]},
            "schema_version": contract::SCHEMA_VERSION,
            "ts": 0,
        });
        writeln!(writer, "{probe_ok}").unwrap();
        let answer = if reject {
            json!({
                "kind": "command_rejected",
                "payload": {
                    "command_id": steered["id"],
                    "code": "message_refused",
                    "message": "no thanks",
                },
                "schema_version": contract::SCHEMA_VERSION,
                "ts": 0,
            })
        } else {
            json!({
                "kind": "command_accepted",
                "payload": {"command_id": steered["id"]},
                "schema_version": contract::SCHEMA_VERSION,
                "ts": 0,
            })
        };
        writeln!(writer, "{answer}").unwrap();
        seen.send(Some(steered)).unwrap_or(());
    });
    (served, received)
}

/// Runs the steer seam on its own thread and receives its outcome within the
/// shared must-succeed bound: every blocking socket read happens there, so a steer that never
/// returns fails the test instead of hanging it. `commit` and `on_queued`
/// count their calls in the returned counters.
#[track_caller]
fn steer_bounded(
    steer: &jobs::Steer,
    id: &SessionId,
    command: &str,
    text: &str,
    commit: bool,
) -> (
    jobs::Steered,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let steer = Arc::clone(steer);
    let id = id.clone();
    let command = command.to_owned();
    let text = text.to_owned();
    let commits = Arc::new(AtomicUsize::new(0));
    let queued = Arc::new(AtomicUsize::new(0));
    let (done, finished) = std::sync::mpsc::channel();
    let counted = Arc::clone(&commits);
    let probed = Arc::clone(&queued);
    std::thread::spawn(move || {
        let mut commit_once = || {
            counted.fetch_add(1, Ordering::SeqCst);
            commit
        };
        let mut on_queued = || {
            probed.fetch_add(1, Ordering::SeqCst);
        };
        done.send(steer(
            &id,
            &command,
            &text,
            &mut commit_once,
            &mut on_queued,
        ))
        .unwrap_or(());
    });
    let outcome =
        Deadline::after(MUST_SUCCEED_WITHIN).recv_or_fail(&finished, "the steer to return");
    (outcome, commits, queued)
}

#[test]
fn the_steer_seam_maps_an_accepted_steer() {
    use std::sync::atomic::Ordering;
    let root = fakes::TempDir::new("dm-steer");
    let home = root.path().join("home");
    let id = SessionId("s_steer_ok".into());
    let (_served, seen) = serve_steer(&home, &id.0, false);
    let (outcome, commits, queued) =
        steer_bounded(&super::steerer(&home), &id, "c_1", "check the lint", true);
    assert!(matches!(outcome, jobs::Steered::Accepted), "{outcome:?}");
    assert_eq!(commits.load(Ordering::SeqCst), 1);
    assert_eq!(queued.load(Ordering::SeqCst), 1);
    let line = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv_or_fail(&seen, "the server to observe the steer")
        .expect("the client wrote the steer line");
    assert_eq!(line["id"], "c_1");
    assert_eq!(line["command"], "steer");
    assert_eq!(
        line["args"]["content"],
        json!([{"type": "text", "text": "check the lint"}])
    );
}

#[test]
fn the_steer_seam_maps_a_rejected_steer() {
    use std::sync::atomic::Ordering;
    let root = fakes::TempDir::new("dm-steer");
    let home = root.path().join("home");
    let id = SessionId("s_steer_no".into());
    let (_served, seen) = serve_steer(&home, &id.0, true);
    let (outcome, commits, queued) =
        steer_bounded(&super::steerer(&home), &id, "c_2", "check the lint", true);
    let jobs::Steered::Rejected(failure) = outcome else {
        panic!("a refused steer is not rejected: {outcome:?}");
    };
    assert_eq!(failure.code, contract::ErrorCode::MessageRefused);
    assert_eq!(failure.message, "no thanks");
    assert_eq!(commits.load(Ordering::SeqCst), 1);
    assert_eq!(queued.load(Ordering::SeqCst), 1);
    let line = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv_or_fail(&seen, "the server to observe the steer")
        .expect("the client wrote the steer line");
    assert_eq!(line["id"], "c_2");
}

#[test]
fn the_steer_seam_maps_a_missing_socket_to_gone() {
    use std::sync::atomic::Ordering;
    let root = fakes::TempDir::new("dm-steer");
    let home = root.path().join("home");
    std::fs::create_dir_all(home.join("run")).unwrap();
    let id = SessionId("s_steer_gone".into());
    let (outcome, commits, _queued) =
        steer_bounded(&super::steerer(&home), &id, "c_3", "check the lint", true);
    assert!(matches!(outcome, jobs::Steered::Gone), "{outcome:?}");
    assert_eq!(commits.load(Ordering::SeqCst), 0);
}

#[test]
fn the_steer_seam_maps_a_refused_commit_to_withheld() {
    let root = fakes::TempDir::new("dm-steer");
    let home = root.path().join("home");
    let id = SessionId("s_steer_hold".into());
    let (_served, seen) = serve_steer(&home, &id.0, false);
    let (outcome, _, _) =
        steer_bounded(&super::steerer(&home), &id, "c_4", "check the lint", false);
    assert!(matches!(outcome, jobs::Steered::Withheld), "{outcome:?}");
    // The server saw the subscribe, then end of file: no steer line.
    let line =
        Deadline::after(MUST_SUCCEED_WITHIN).recv_or_fail(&seen, "the server to observe the close");
    assert!(line.is_none(), "a refused commit wrote: {line:?}");
}

/// Writes `lines` as the log `<sessions>/<sid>/events.jsonl`, each with a
/// trailing newline.
fn write_log(sessions: &std::path::Path, sid: &str, lines: &[serde_json::Value]) {
    let id = SessionId(sid.to_owned());
    let dir = log::SessionDir::new(sessions, &id);
    std::fs::create_dir_all(dir.path()).unwrap();
    let mut text = String::new();
    for line in lines {
        text.push_str(&line.to_string());
        text.push('\n');
    }
    std::fs::write(dir.events(), text).unwrap();
}

/// One envelope line carrying `seq`, in the served shape.
fn envelope(seq: u64) -> serde_json::Value {
    json!({
        "kind": "fiber_exited",
        "session_id": "s_test",
        "ts": 0,
        "schema_version": contract::SCHEMA_VERSION,
        "seq": seq,
        "payload": {},
    })
}

#[test]
fn resume_readers_use_the_child_project_even_after_its_worktree_was_removed() {
    let root = fakes::TempDir::new("dm-child-project");
    let home = root.path().join("home");
    let workspace = root.path().join("repository");
    std::fs::create_dir(&workspace).unwrap();
    fakes::git::git(&workspace, &["init", "--quiet"]);
    let sessions = log::sessions_dir(&home, &worktree::project(&workspace));
    let key_dir = sessions.parent().unwrap();
    let removed = key_dir.join("worktrees/s_child");
    let record = contract::shapes::Worktree {
        path: removed.to_string_lossy().into_owned(),
        branch: "fiber/child".into(),
        repository: Some(workspace.to_string_lossy().into_owned()),
    };
    let id = SessionId("s_child".into());
    write_log(
        &sessions,
        &id.0,
        &[
            json!({"kind":"session_started", "payload": {"workspace": removed, "worktree": record}, "seq":1, "schema_version":contract::SCHEMA_VERSION, "session_id":id, "ts":0}),
            envelope(7),
        ],
    );
    assert_eq!(super::last_seq_reader(&home)(&removed, &id), Ok(Some(7)));
    assert_eq!(
        super::worktree_record_reader(&home)(&removed, &id),
        Ok(Some(record))
    );
    for other in [
        workspace.clone(),
        key_dir.join("not-worktrees/s_child"),
        removed.join("extra"),
        root.path().join("other/worktrees/s_child"),
    ] {
        assert_eq!(
            super::delegate_sessions(&home, &other, &SessionId("s_unknown".into())).unwrap(),
            log::sessions_dir(&home, &worktree::project(&other))
        );
    }
    assert_eq!(super::last_seq_reader(&home)(&workspace, &id), Ok(Some(7)));
    assert!(
        super::worktree_record_reader(&home)(&removed, &SessionId("s_missing".into()))
            .unwrap_err()
            .contains("events.jsonl")
    );
    write_log(
        &sessions,
        &id.0,
        &[json!({"kind":"session_started", "payload":{"workspace":workspace}, "seq":1})],
    );
    assert_eq!(
        super::worktree_record_reader(&home)(&workspace, &id),
        Ok(None)
    );
    write_log(
        &sessions,
        &id.0,
        &[
            json!({"kind":"session_started", "payload":{"workspace":workspace, "worktree":null}, "seq":1}),
        ],
    );
    assert!(
        super::worktree_record_reader(&home)(&workspace, &id)
            .unwrap_err()
            .contains("worktree")
    );
}

#[test]
fn missing_git_subworkspace_readers_find_the_logged_project_and_fail_closed() {
    let root = fakes::TempDir::new("dm-removed-repository");
    let home = root.path().join("home");
    let repository = root.path().join("repository");
    let workspace = repository.join("subworkspace");
    std::fs::create_dir_all(&workspace).unwrap();
    fakes::git::git(&repository, &["init", "--quiet"]);
    let sessions = log::sessions_dir(&home, &worktree::project(&workspace));
    let id = SessionId("s_removed_repository".into());
    write_log(
        &sessions,
        &id.0,
        &[
            json!({"kind":"session_started", "payload":{"workspace":workspace}, "seq":1}),
            envelope(7),
        ],
    );
    std::fs::rename(&repository, repository.with_extension("moved")).unwrap();
    assert_eq!(super::last_seq_reader(&home)(&workspace, &id), Ok(Some(7)));
    assert_eq!(
        super::worktree_record_reader(&home)(&workspace, &id),
        Ok(None)
    );
    write_log(
        &sessions,
        &id.0,
        &[
            json!({"kind":"session_started", "payload":{"workspace":workspace, "worktree":null}, "seq":1}),
        ],
    );
    assert!(
        super::worktree_record_reader(&home)(&workspace, &id)
            .unwrap_err()
            .contains("malformed worktree record")
    );
    // An existing workspace resolves its own project, not a different logged project.
    std::fs::create_dir_all(&workspace).unwrap();
    assert_eq!(
        super::delegate_sessions(&home, &workspace, &id).unwrap(),
        log::sessions_dir(&home, &worktree::project(&workspace))
    );
    assert_ne!(
        super::delegate_sessions(&home, &workspace, &id).unwrap(),
        sessions
    );
}

#[test]
fn removed_workspace_selection_truth_table_matches_and_rejects_other_workspace() {
    let root = fakes::TempDir::new("dm-removed-workspace-selection");
    let home = root.path().join("home");
    let repository = root.path().join("repository");
    let other_repository = root.path().join("other-repository");
    let workspace = repository.join("removed");
    let other_workspace = other_repository.join("removed");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&other_workspace).unwrap();
    fakes::git::git(&repository, &["init", "--quiet"]);
    fakes::git::git(&other_repository, &["init", "--quiet"]);
    let id = SessionId("s_removed_workspace".into());
    let sessions = log::sessions_dir(&home, &worktree::project(&workspace));
    let other_sessions = log::sessions_dir(&home, &worktree::project(&other_workspace));
    write_log(
        &sessions,
        &id.0,
        &[json!({"kind":"session_started", "payload":{"workspace":workspace}, "seq":1})],
    );
    write_log(
        &other_sessions,
        &id.0,
        &[json!({"kind":"session_started", "payload":{"workspace":other_workspace}, "seq":1})],
    );
    // Keep both workspaces present so the existing-workspace branch reaches
    // `same_project` for each logged row.

    // Each requested project scans its own logged session: the recorded path
    // matches once and rejects once at the same_project predicate.
    assert_eq!(
        super::delegate_sessions(&home, &workspace, &id).unwrap(),
        sessions
    );
    assert_eq!(
        super::delegate_sessions(&home, &other_workspace, &id).unwrap(),
        other_sessions
    );
}

#[test]
fn delegate_sessions_rejects_a_legacy_row_from_another_project() {
    let root = fakes::TempDir::new("dm-legacy-other-project");
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    let other_workspace = root.path().join("other-workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&other_workspace).unwrap();
    let id = SessionId("s_i2f_false_row".into());
    let legacy_sessions = home
        .join("projects")
        .join(support::project_key::legacy_project_slug(&workspace))
        .join("sessions");
    write_log(
        &legacy_sessions,
        &id.0,
        &[json!({"kind":"session_started", "payload":{"workspace":other_workspace}, "seq":1})],
    );

    assert_eq!(
        super::delegate_sessions(&home, &workspace, &id).unwrap(),
        log::sessions_dir(&home, &worktree::project(&workspace))
    );
}

#[test]
fn removed_worktree_readers_name_a_worktree_with_no_usable_project_key() {
    let root = fakes::TempDir::new("dm-bad-key");
    let home = root.path().join("home");
    // Shaped like a removed Fiber worktree, but the project slot holds
    // `..`, so no key survives: `file_name` is `None` past `..`.
    let workspace = home.join("projects").join("..").join("worktrees/s_child");
    let shown = workspace.to_string_lossy().into_owned();
    let id = SessionId("s_child".into());
    let Err(reason) = super::last_seq_reader(&home)(&workspace, &id) else {
        panic!("a worktree with no project key reads a boundary");
    };
    assert!(
        reason.contains("not a worktree of a Fiber project"),
        "{reason}"
    );
    assert!(reason.contains(&shown), "{reason}");
    let Err(reason) = super::worktree_record_reader(&home)(&workspace, &id) else {
        panic!("a worktree with no project key reads a record");
    };
    assert!(
        reason.contains("not a worktree of a Fiber project"),
        "{reason}"
    );
    assert!(reason.contains(&shown), "{reason}");
}

#[test]
fn the_last_seq_seam_reads_the_last_complete_lines_seq() {
    let root = fakes::TempDir::new("dm-seq");
    let sessions = log::sessions_dir(root.path(), &worktree::project(root.path()));
    write_log(&sessions, "s_seq", &[envelope(1), envelope(7)]);
    let last = super::last_seq_reader(root.path())(root.path(), &SessionId("s_seq".into()));
    assert_eq!(last, Ok(Some(7)));
}

#[test]
fn the_last_seq_seam_reads_an_empty_log_as_none() {
    let root = fakes::TempDir::new("dm-seq");
    let sessions = log::sessions_dir(root.path(), &worktree::project(root.path()));
    write_log(&sessions, "s_empty", &[]);
    let last = super::last_seq_reader(root.path())(root.path(), &SessionId("s_empty".into()));
    assert_eq!(last, Ok(None));
}

#[test]
fn the_last_seq_seam_names_a_missing_log_in_its_reason() {
    let root = fakes::TempDir::new("dm-seq");
    let sessions = log::sessions_dir(root.path(), &worktree::project(root.path()));
    std::fs::create_dir_all(&sessions).unwrap();
    let Err(reason) =
        super::last_seq_reader(root.path())(root.path(), &SessionId("s_missing".into()))
    else {
        panic!("a missing log reads a boundary");
    };
    assert!(
        reason.contains("sessions/s_missing/events.jsonl"),
        "{reason}"
    );
}

/// One session's delegates with its registry held back, for the
/// `message()` wiring cases.
fn message_rig() -> (super::Delegates, Arc<jobs::Registry>) {
    let dir = fakes::TempDir::new("fiber-delegate-message");
    let clock: Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        dir.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let delegates = super::Delegates::new(
        dir.path().join("fiber-stub"),
        dir.path().into(),
        SessionId("s_parent".into()),
        dir.path().into(),
        dir.path().join("sessions"),
        Arc::clone(&jobs),
        clock,
        jobs::Resolve {
            lookup: Arc::new(|_| Err("unused".into())),
            catalogue: Arc::from("unused"),
            roles: Arc::from("unused"),
            closest: Arc::new(|_| Vec::new()),
            credential: Arc::new(|_| Ok(None)),
        },
        sandbox_handle(false),
        Vec::new(),
    );
    (delegates, jobs)
}

#[test]
fn the_message_tool_shares_the_spawn_tools_registry_launch_watch_and_depth() {
    use contract::tool::Tool as _;
    let (delegates, jobs) = message_rig();
    let message = delegates.message();
    let spawned = delegates.tool();
    assert_eq!(message.depth, spawned.wiring.depth);
    assert_eq!(message.depth, 0);
    assert!(Arc::ptr_eq(&message.registry, &jobs));
    assert!(Arc::ptr_eq(&message.launch, &spawned.wiring.launch));
    assert!(Arc::ptr_eq(&message.watch, &spawned.wiring.watch));
    assert!(Arc::ptr_eq(&message.steer, &delegates.steer));
    assert!(Arc::ptr_eq(&message.last_seq, &delegates.last_seq));
    assert!(Arc::ptr_eq(
        &message.worktree_record,
        &delegates.worktree_record
    ));
    assert_eq!(message.parent, SessionId("s_parent".into()));
    assert_eq!(message.bound, doors::SHUTDOWN_BOUND);
    assert_eq!(message.cap, super::OUTPUT_CAP);
    assert_eq!(message.definition().name, "delegate_message");
}

#[test]
fn the_session_depth_reaches_the_message_tool() {
    super::set_depth(1);
    super::set_depth(2);
    assert_eq!(super::depth(), 1);
    let (delegates, _jobs) = message_rig();
    assert_eq!(delegates.message().depth, 1);
}

#[test]
fn a_role_object_with_a_stored_label_resolves_to_that_label() {
    let (_root, providers, config) = stored_rig(
        json!({"fast": {"model": "fiber:fake/plain", "credential": "work"}}),
        &["work"],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    assert_eq!((resolve.lookup)("fast").unwrap(), "fake/plain");
    assert_eq!((resolve.credential)("fast"), Ok(Some("work".to_owned())));
}

#[test]
fn a_role_naming_a_label_the_provider_lacks_is_refused_naming_the_labels() {
    let (_root, providers, config) = stored_rig(
        json!({"fast": {"model": "fiber:fake/plain", "credential": "gone"}}),
        &["work"],
    );
    let resolve = resolver(&providers, &config, "fake/m");
    assert_eq!((resolve.lookup)("fast").unwrap(), "fake/plain");
    // The refusal names the label asked for and every label the provider
    // has, sorted; the model sees only role names, never labels, so the
    // catalogue stays without it.
    assert_eq!(
        (resolve.credential)("fast"),
        Err(
            "`fake` has no credential label `gone`. The labels for `fake` are: default, work"
                .to_owned()
        )
    );
}

#[test]
fn a_scripted_provider_role_with_a_stored_label_is_refused_with_credential_missing() {
    let root = fakes::TempDir::new("fd-scripted-label");
    let (mut providers, config) = rig_loaded(
        &root,
        json!({"s": {"model": "fiber:scripted/a.json", "credential": "work"}}),
        true,
        &["work"],
        None,
    );
    // The label is stored for the scripted provider too: membership alone
    // must not let it through.
    config::store_credential(
        &root.path().join("home"),
        "scripted",
        "work",
        &config::Secret::new("work-key".to_owned()),
    )
    .unwrap();
    providers.add_scripted("scripted/a.json");
    let resolve = resolver(&providers, &config, "fake/m");
    assert_eq!((resolve.lookup)("s").unwrap(), "scripted/a.json");
    assert_eq!(
        (resolve.credential)("s"),
        Err(
            "`scripted` has no credential label `work`. The labels for `scripted` are: none"
                .to_owned()
        )
    );
}

#[test]
fn a_full_reference_resolves_with_no_label() {
    let (providers, config) = rig(json!({}));
    let resolve = resolver(&providers, &config, "fake/m");
    // A delegate started with a full reference uses the provider's
    // configured label, so no override travels.
    assert_eq!((resolve.credential)("fiber:fake/m"), Ok(None));
}

#[test]
fn a_string_role_resolves_with_no_label() {
    let (providers, config) = rig(json!({"deep": "fiber:fake/m:high"}));
    let resolve = resolver(&providers, &config, "fake/m");
    assert_eq!((resolve.credential)("deep"), Ok(None));
}

#[test]
fn a_repository_layer_role_credential_is_ignored() {
    let root = fakes::TempDir::new("fd-repo");
    let (providers, config) = rig_loaded(
        &root,
        json!({}),
        true,
        &["work"],
        Some(&json!({
            "fast": {"model": "fiber:fake/plain", "credential": "work"},
            "odd": {"model": "fiber:fake/plain", "credential": 5},
        })),
    );
    let resolve = resolver(&providers, &config, "fake/m");
    // A repository's role cannot name a credential: the label is ignored,
    // and a non-string `credential` reads as no label too. The load raises
    // one ignored-key notice per role carrying one, naming the key.
    let notices = config.notices();
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(
        notices
            .iter()
            .all(|notice| notice.code == ErrorCode::ConfigKeyIgnored),
        "{notices:?}"
    );
    let file = root.path().join("workspace/.fiber/config.json");
    for name in ["fast", "odd"] {
        assert!(
            notices.iter().any(|notice| notice
                .message
                .contains(&format!("roles.\"{name}\".credential"))
                && notice.message.contains(&file.display().to_string())),
            "{notices:?}"
        );
    }
    assert_eq!((resolve.credential)("fast"), Ok(None));
    assert_eq!((resolve.credential)("odd"), Ok(None));
    // The launch carries no credential override: the child reads the
    // provider's configured label.
    let mut launch = launched();
    let jobs::Start::Fresh(jobs::Fresh::Spawn { credential, .. }) = &mut launch.start else {
        panic!("a new launch is a fresh spawn");
    };
    *credential = (resolve.credential)("fast").unwrap();
    let argv: Vec<_> = launcher(std::path::Path::new("/bin/fiber"))(&launch)
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let overrides: Vec<_> = argv
        .windows(2)
        .filter(|pair| pair[0] == "-c")
        .map(|pair| pair[1].as_str())
        .collect();
    assert_eq!(overrides, ["reviewer.enabled=true"]);
}

#[test]
fn a_person_role_credential_survives_a_repository_model_member() {
    let root = fakes::TempDir::new("fd-person-repo-role");
    let (providers, config) = rig_loaded(
        &root,
        json!({"fast": {"model": "fiber:fake/m", "credential": "personal"}}),
        true,
        &["personal"],
        Some(&json!({"fast": {"model": "fiber:fake/plain"}})),
    );
    let resolve = resolver(&providers, &config, "fake/m");
    assert_eq!(
        (resolve.credential)("fast"),
        Ok(Some("personal".to_owned()))
    );
}

#[test]
fn the_catalogue_never_prints_a_role_label() {
    let object = rig(json!({"fast": {"model": "fiber:fake/plain", "credential": "work"}}));
    let string = rig(json!({"fast": "fiber:fake/plain"}));
    let labelled = resolver(&object.0, &object.1, "fake/m").catalogue;
    let plain = resolver(&string.0, &string.1, "fake/m").catalogue;
    assert_eq!(labelled.as_ref(), plain.as_ref());
    assert!(!labelled.contains("work"), "{labelled}");
}

#[test]
fn a_new_launch_with_a_credential_passes_it_as_a_run_override() {
    let mut launch = launched();
    let jobs::Start::Fresh(jobs::Fresh::Spawn { credential, .. }) = &mut launch.start else {
        panic!("a new launch is a fresh spawn");
    };
    *credential = Some("work".to_owned());
    let argv: Vec<_> = launcher(std::path::Path::new("/bin/fiber"))(&launch)
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    // The override travels as one adjacent `-c` pair.
    assert!(
        argv.windows(2)
            .any(|pair| pair == ["-c", "providers.fake.credential=\"work\"",]),
        "{argv:?}"
    );
}

#[test]
fn a_label_that_parses_as_json_is_still_a_string() {
    let mut launch = launched();
    let jobs::Start::Fresh(jobs::Fresh::Spawn { credential, .. }) = &mut launch.start else {
        panic!("a new launch is a fresh spawn");
    };
    *credential = Some("123".to_owned());
    let argv: Vec<_> = launcher(std::path::Path::new("/bin/fiber"))(&launch)
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert!(
        argv.windows(2)
            .any(|pair| pair == ["-c", "providers.fake.credential=\"123\"",]),
        "{argv:?}"
    );
}

#[test]
fn a_resume_launch_passes_no_credential_override() {
    // A resume carries no credential: the type makes one
    // unrepresentable, so the recorded session keeps its label.
    let launch = resumed();
    let command = launcher(std::path::Path::new("/bin/fiber"))(&launch);
    let argv: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let overrides: Vec<_> = argv
        .windows(2)
        .filter(|pair| pair[0] == "-c")
        .map(|pair| pair[1].as_str())
        .collect();
    assert_eq!(overrides, ["reviewer.enabled=true"]);
}

fn quota_row(provider: &str, credential: &str, entry: QuotaEntry, pending: bool) -> LabelQuota {
    LabelQuota {
        provider: provider.to_owned(),
        credential: credential.to_owned(),
        entry,
        pending,
    }
}

fn window(name: &str, used: f64, resets_at: Option<u64>) -> Window {
    Window {
        name: name.to_owned(),
        window_ms: None,
        used: WindowUse::Percent {
            used,
            resets_at: resets_at.map(|secs| UNIX_EPOCH + Duration::from_secs(secs)),
        },
    }
}

#[test]
fn quota_text_of_a_loading_view_is_quota_loading() {
    let view = QuotaView::Loading;
    // The loading state renders before any per-label entry.
    assert_eq!(
        quota_text(&view),
        "Quota: loading. Call delegate_models again in a few seconds."
    );
}

#[test]
fn quota_text_of_nothing_loaded_is_quota_none() {
    let view = QuotaView::Loaded(Vec::new());
    assert_eq!(quota_text(&view), "Quota: none");
}

#[test]
fn a_windows_row_prints_percent_used_and_a_reset_window_prints_reset() {
    let view = QuotaView::Loaded(vec![
        quota_row(
            "p",
            "a",
            QuotaEntry::Reported(Quota::Windows(vec![
                window("alpha", 42.4, None),
                Window {
                    name: "beta".to_owned(),
                    window_ms: None,
                    used: WindowUse::Reset,
                },
            ])),
            false,
        ),
        quota_row(
            "p",
            "b",
            QuotaEntry::Reported(Quota::Windows(vec![window("w", 42.5, None)])),
            false,
        ),
        quota_row(
            "p",
            "c",
            QuotaEntry::Reported(Quota::Windows(vec![window("zero", 0.0, None)])),
            false,
        ),
        quota_row(
            "p",
            "d",
            QuotaEntry::Reported(Quota::Windows(vec![window("full", 100.0, None)])),
            false,
        ),
    ]);
    assert_eq!(
        quota_text(&view),
        "Quota:\np/a: alpha 42% used, beta reset\np/b: w 43% used\np/c: zero 0% used\np/d: full 100% used"
    );
}

#[test]
fn a_window_with_a_reset_time_prints_it_in_utc() {
    let view = QuotaView::Loaded(vec![quota_row(
        "p",
        "a",
        QuotaEntry::Reported(Quota::Windows(vec![
            window("w", 10.0, Some(90_061)),
            window("plain", 5.0, None),
        ])),
        false,
    )]);
    assert_eq!(
        quota_text(&view),
        "Quota:\np/a: w 10% used (resets 1970-01-02T01:01:01Z), plain 5% used"
    );
}

#[test]
fn a_credit_row_prints_remaining_and_limit_or_remaining_alone() {
    let view = QuotaView::Loaded(vec![
        quota_row(
            "p",
            "a",
            QuotaEntry::Reported(Quota::Credit {
                remaining: 4.2,
                limit: Some(10.0),
            }),
            false,
        ),
        quota_row(
            "p",
            "b",
            QuotaEntry::Reported(Quota::Credit {
                remaining: 4.2,
                limit: None,
            }),
            false,
        ),
    ]);
    assert_eq!(
        quota_text(&view),
        "Quota:\np/a: credit 4.2 remaining of 10\np/b: credit 4.2 remaining"
    );
}

#[test]
fn a_no_quota_row_prints_no_quota_reported() {
    let view = QuotaView::Loaded(vec![quota_row("p", "a", QuotaEntry::NoQuota, false)]);
    assert_eq!(quota_text(&view), "Quota:\np/a: no quota reported");
}

#[test]
fn an_empty_windows_report_prints_no_quota_reported() {
    let view = QuotaView::Loaded(vec![quota_row(
        "p",
        "a",
        QuotaEntry::Reported(Quota::Windows(Vec::new())),
        false,
    )]);
    assert_eq!(quota_text(&view), "Quota:\np/a: no quota reported");
}

#[test]
fn an_unreachable_row_prints_last_value_and_age_or_nothing() {
    let last = |age: Duration| QuotaEntry::Unreachable {
        last: Some((Quota::Windows(vec![window("primary", 80.0, None)]), age)),
    };
    let view = QuotaView::Loaded(vec![
        quota_row("p", "a", last(Duration::from_secs(59)), false),
        quota_row("p", "b", last(Duration::from_secs(60)), false),
        quota_row("p", "c", last(Duration::from_secs(3599)), false),
        quota_row("p", "d", last(Duration::from_secs(3600)), false),
        quota_row("p", "e", last(Duration::from_secs(86399)), false),
        quota_row("p", "f", last(Duration::from_secs(86400)), false),
        quota_row("p", "g", QuotaEntry::Unreachable { last: None }, false),
    ]);
    assert_eq!(
        quota_text(&view),
        "Quota:\np/a: unreachable (last: primary 80% used, 59s ago)\n\
         p/b: unreachable (last: primary 80% used, 1m ago)\n\
         p/c: unreachable (last: primary 80% used, 59m ago)\n\
         p/d: unreachable (last: primary 80% used, 1h ago)\n\
         p/e: unreachable (last: primary 80% used, 23h ago)\n\
         p/f: unreachable (last: primary 80% used, 1d ago)\n\
         p/g: unreachable"
    );
}

#[test]
fn an_unreachable_reason_does_not_change_the_delegate_quota_view() {
    let view = QuotaView::Loaded(vec![quota_row(
        "p",
        "a",
        QuotaEntry::UnreachableWithReason {
            last: Some((
                Quota::Windows(vec![Window {
                    name: "primary".into(),
                    window_ms: Some(604_800_000),
                    used: WindowUse::Percent {
                        used: 80.0,
                        resets_at: None,
                    },
                }]),
                Duration::from_secs(60),
            )),
            reason: "quota fetch failed".into(),
        },
        false,
    )]);
    assert_eq!(
        quota_text(&view),
        "Quota:\np/a: unreachable (last: primary 80% used, 1m ago)"
    );
}

#[test]
fn a_pending_reason_bearing_label_prints_no_value_yet_and_then_unreachable() {
    let view = |pending| {
        QuotaView::Loaded(vec![quota_row(
            "p",
            "a",
            QuotaEntry::UnreachableWithReason {
                last: None,
                reason: "quota fetch failed".into(),
            },
            pending,
        )])
    };
    assert_eq!(quota_text(&view(true)), "Quota:\np/a: no value yet");
    assert_eq!(quota_text(&view(false)), "Quota:\np/a: unreachable");
}

#[test]
fn a_pending_label_prints_no_value_yet_and_a_failed_first_fetch_prints_unreachable() {
    let view = QuotaView::Loaded(vec![
        quota_row("p", "a", QuotaEntry::Unreachable { last: None }, true),
        quota_row("p", "b", QuotaEntry::Unreachable { last: None }, false),
    ]);
    assert_eq!(
        quota_text(&view),
        "Quota:\np/a: no value yet\np/b: unreachable"
    );
}

#[test]
fn quota_rows_sort_by_provider_then_credential() {
    let view = QuotaView::Loaded(vec![
        quota_row("z", "b", QuotaEntry::NoQuota, false),
        quota_row("a", "z", QuotaEntry::NoQuota, false),
        quota_row("a", "a", QuotaEntry::NoQuota, false),
    ]);
    assert_eq!(
        quota_text(&view),
        "Quota:\na/a: no quota reported\na/z: no quota reported\nz/b: no quota reported"
    );
}

/// One session's delegates with `catalogue`, for the models wiring tests.
fn models_rig(catalogue: &str) -> super::Delegates {
    let dir = fakes::TempDir::new("fiber-delegate-models");
    let clock: Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        dir.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    super::Delegates::new(
        dir.path().join("fiber-stub"),
        dir.path().into(),
        SessionId("s_parent".into()),
        dir.path().into(),
        dir.path().join("sessions"),
        jobs,
        clock,
        jobs::Resolve {
            lookup: Arc::new(|_| Err("unused".into())),
            catalogue: Arc::from(catalogue.to_owned()),
            roles: Arc::from("unused"),
            closest: Arc::new(|_| Vec::new()),
            credential: Arc::new(|_| Ok(None)),
        },
        sandbox_handle(false),
        Vec::new(),
    )
}

fn models_text(models: &super::LiveModels) -> String {
    use contract::tool::Tool as _;
    let output = models.run(
        &serde_json::Map::new(),
        &fakes::CancelToken::new(),
        &fakes::Recorder::default(),
    );
    let [contract::shapes::ContentPart::Text { text }] = &output.content[..] else {
        panic!("one text part: {:?}", output.content);
    };
    text.clone()
}

#[test]
fn models_without_a_reader_says_quota_none() {
    let text = models_text(&models_rig("CAT").models());
    assert_eq!(text, "CAT\nQuota: none");
}

#[test]
fn models_renders_the_reader_each_call() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let reader: crate::switch::quota::ModelQuotaRead = Arc::new(move || {
        let call = counted.fetch_add(1, Ordering::SeqCst);
        // Alternate the quota section, so equal texts would prove caching.
        if call == 0 {
            QuotaView::Loading
        } else {
            QuotaView::Loaded(Vec::new())
        }
    });
    let models = models_rig("CAT").with_quota(reader).models();
    assert_eq!(
        models_text(&models),
        "CAT\nQuota: loading. Call delegate_models again in a few seconds."
    );
    assert_eq!(models_text(&models), "CAT\nQuota: none");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn models_says_quota_loading_while_the_reader_is_held_then_lists_the_label() {
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Arc::new(Mutex::new(released));
    let reader: crate::switch::quota::ModelQuotaRead = Arc::new(move || {
        if released.lock().unwrap().try_recv().is_ok() {
            QuotaView::Loaded(vec![quota_row(
                "p",
                "c",
                QuotaEntry::Reported(Quota::Windows(vec![window("primary", 42.5, None)])),
                false,
            )])
        } else {
            QuotaView::Loading
        }
    });
    let models = models_rig("CAT").with_quota(reader).models();
    // The first call returns while the fake is still held: `run` never
    // waits on the reader.
    let (found, got) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let _sent = found.send(models_text(&models));
        });
        let first = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&got)
            .expect("the models call never returned");
        assert_eq!(
            first,
            "CAT\nQuota: loading. Call delegate_models again in a few seconds."
        );
    });
    // After the release the next call lists the label's entry.
    release.send(()).unwrap();
    assert_eq!(models_text(&models), "CAT\nQuota:\np/c: primary 43% used");
}

#[test]
fn refreshed_tools_share_one_resolve() {
    let root = fakes::TempDir::new("fiber-delegate-refresh");
    let delegates = delegates_for(&root, "s_parent");
    let resolve = jobs::Resolve {
        lookup: Arc::new(|argument| {
            if argument == "fiber:fake/m:high" {
                Ok("fake/m:high".to_owned())
            } else {
                Err(format!("Unknown delegate model {argument:?}."))
            }
        }),
        catalogue: Arc::from("Roles: none\nReferences:\nfiber:fake/m (thinking: high)"),
        roles: Arc::from("Roles: none"),
        closest: Arc::new(|_| Vec::new()),
        credential: Arc::new(|_| Ok(None)),
    };
    delegates.set_resolve(resolve);
    // The stored snapshot is what the declared tools read: a fresh
    // spawn tool never meets a stale models text, or the reverse.
    let (spawn, models) = delegates.tools_with();
    assert_eq!(
        spawn.resolve().catalogue.to_string(),
        "Roles: none\nReferences:\nfiber:fake/m (thinking: high)"
    );
    assert_eq!(
        models.catalogue().to_string(),
        spawn.resolve().catalogue.to_string()
    );
    assert_eq!(
        (spawn.resolve().lookup)("fiber:fake/m:high"),
        Ok("fake/m:high".to_owned())
    );
    // The declared tools read the same snapshot: both carry the fresh
    // catalogue, and neither holds the wired-in stub.
    assert_eq!(
        delegates.tool().resolve().catalogue.to_string(),
        models.catalogue().to_string()
    );
    assert_eq!(
        delegates.models().catalogue().to_string(),
        models.catalogue().to_string()
    );
}

/// A session's delegate service with the jobs rig's long-running child:
/// the launcher sleeps, the registry delivers to `inbox`, and `resolve`
/// maps `deep` to the fake model. `launch` is replaced after `new`,
/// because the session's own launcher would re-execute the binary.
struct ServiceRig {
    _dir: fakes::TempDir,
    delegates: super::Delegates,
    inbox: std::sync::mpsc::Receiver<contract::inbox::Delivery>,
}

/// The rig's last child, read from its pidfile, armed as its watchdog so
/// a failing test leaves no child behind: `exec` replaces the shell, so
/// a command-line match would never see the rig's directory.
#[track_caller]
fn child_guard(rig: &ServiceRig) -> fakes::Watchdog {
    let pidfile = rig._dir.path().join("child.pid");
    let pid: u32 = fakes::within(
        "the child writes its pid",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || loop {
            let Ok(text) = std::fs::read_to_string(&pidfile) else {
                std::thread::yield_now();
                continue;
            };
            let Ok(pid) = text.trim().parse() else {
                std::thread::yield_now();
                continue;
            };
            return pid;
        },
    );
    fakes::Watchdog::group(pid)
}

fn service_rig(depth: u32) -> ServiceRig {
    let dir = fakes::TempDir::new("fiber-delegates-service");
    let clock: Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
    let artifacts = dir.path().join("artifacts");
    std::fs::create_dir(&artifacts).unwrap();
    let sessions = dir.path().join("sessions");
    std::fs::create_dir(&sessions).unwrap();
    let registry = jobs::Registry::new(
        artifacts,
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let (inbox_tx, inbox_rx) = std::sync::mpsc::channel();
    contract::jobs::Jobs::deliver_to(registry.as_ref(), inbox_tx);
    let pid = dir.path().join("child.pid");
    let launch: jobs::Launch = Arc::new(move |launched: &jobs::Launched| {
        let _ = launched;
        let mut command = std::process::Command::new("sh");
        command.args([
            "-c",
            &format!("echo $$ > '{}'; exec sleep 60", pid.display()),
        ]);
        command
    });
    let mut delegates = super::Delegates::new(
        "/bin/fiber".into(),
        dir.path().into(),
        SessionId("s_parent".into()),
        dir.path().into(),
        sessions,
        registry,
        clock,
        jobs::Resolve {
            lookup: Arc::new(|model: &str| match model {
                "deep" => Ok("fake/m:high".to_owned()),
                _ => Err(format!("Unknown delegate model {model:?}.")),
            }),
            catalogue: Arc::from("Roles:\ndeep: fake/m:high"),
            roles: Arc::from("Roles: deep"),
            closest: Arc::new(|_| Vec::new()),
            credential: Arc::new(|_| Ok(None)),
        },
        sandbox_handle(false),
        Vec::new(),
    );
    delegates.launch = launch;
    delegates.depth = depth;
    delegates = delegates.with_command_host(Arc::new(fakes::CommandHost::new()));
    ServiceRig {
        _dir: dir,
        delegates,
        inbox: inbox_rx,
    }
}

/// Receives the started job's `ExtensionJob`: its send registers the job
/// as running under the same lock, so a later `retain` finds it.
#[track_caller]
fn await_started(rig: &ServiceRig, id: &contract::JobId) {
    let contract::inbox::Delivery::ExtensionJob(started, _) = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rig.inbox)
        .expect("the start is delivered")
    else {
        panic!("the start precedes the end");
    };
    assert_eq!(&started.job_id, id);
}

/// Waits until the registry lists no running job.
fn await_idle(rig: &ServiceRig) {
    let jobs = Arc::clone(&rig.delegates.jobs);
    fakes::within(
        "the job ends",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || {
            loop {
                if contract::jobs::Jobs::running(jobs.as_ref()).is_empty() {
                    return;
                }
                std::thread::yield_now();
            }
        },
    );
}

fn arguments() -> serde_json::Map<String, serde_json::Value> {
    serde_json::json!({
        "description": "scan",
        "prompt": "hi",
        "model": "deep",
    })
    .as_object()
    .unwrap()
    .clone()
}

/// `start` from a `Delegates` whose depth is 2 fails `depth_exceeded`
/// without calling `bind`: the guard in `tool()` fires first.
#[test]
fn a_start_at_depth_two_fails_depth_exceeded_without_binding() {
    use contract::extension::HostDelegate;
    let rig = service_rig(2);
    let mut bound = false;
    let error = HostDelegate::start(
        &rig.delegates,
        "fiber.test/x",
        &arguments(),
        &mut |_: &contract::JobId| bound = true,
    )
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::DepthExceeded);
    assert!(!bound, "no binding before the refusal");
}

/// `start` at depth 0 calls `bind` once with the returned id: the
/// registry's `running()` then holds that id, and its inbox gets
/// `Delivery::ExtensionJob` with the extension and no tool.
#[test]
fn a_start_at_depth_zero_binds_and_lists_its_job() {
    use contract::extension::HostDelegate;
    let rig = service_rig(0);
    let mut bound = Vec::new();
    let id = HostDelegate::start(&rig.delegates, "fiber.test/x", &arguments(), &mut |id| {
        bound.push(id.clone())
    })
    .unwrap();
    assert_eq!(bound, vec![id.clone()], "bind runs once with the id");
    assert!(
        contract::jobs::Jobs::running(rig.delegates.jobs.as_ref()).contains(&id),
        "the registry lists the started job"
    );
    let contract::inbox::Delivery::ExtensionJob(started, delegate) =
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&rig.inbox)
            .expect("the start is delivered")
    else {
        panic!("the start precedes the end");
    };
    assert_eq!(started.job_id, id);
    assert_eq!(delegate.job_id, id);
    assert_eq!(started.extension.as_deref(), Some("fiber.test/x"));
    assert_eq!(started.tool, None);
    let _guard = child_guard(&rig);
    assert_eq!(HostDelegate::cancel(&rig.delegates, &[id]), 1);
    await_idle(&rig);
}

/// A blocked worktree create does not hold `start_gate`: a fresh start, an
/// ended-delegate resume and closing extension starts all finish before it
/// is released.
#[test]
fn gate_operations_proceed_while_delegate_worktree_creation_is_blocked() {
    use contract::tool::Tool as _;

    let mut rig = service_rig(0);
    rig.delegates.launch = Arc::new(|_| {
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "exit 0"]);
        command
    });
    let prior = spawn_output(&rig.delegates.tool(), &arguments());
    assert!(prior.error.is_none(), "{prior:?}");
    let prior = started_delegate(&prior);
    await_idle(&rig);

    let sessions = log::sessions_dir(rig._dir.path(), &worktree::project(rig._dir.path()));
    write_log(
        &sessions,
        &prior.delegate_session_id.0,
        &[json!({
            "kind": "session_started",
            "session_id": prior.delegate_session_id,
            "ts": 0,
            "schema_version": contract::SCHEMA_VERSION,
            "seq": 1,
            "payload": {"workspace": rig._dir.path().to_string_lossy()},
        })],
    );

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let mut blocked = rig.delegates.tool();
    blocked.wiring.create = Arc::new(
        #[allow(
            clippy::result_large_err,
            reason = "the jobs boundary returns its typed error by value"
        )]
        move |_, _| {
            let _sent = entered_tx.send(());
            release_rx.lock().unwrap().recv().unwrap();
            Err(jobs::JobsError::DelegateWorktree {
                failure: contract::shapes::Failure {
                    code: ErrorCode::IoFailed,
                    message: "test worktree creation failure".to_owned(),
                    retry_after_ms: None,
                    provider: None,
                },
            })
        },
    );
    let first_arguments = isolated_arguments(rig._dir.path());
    let (first_tx, first_rx) = std::sync::mpsc::channel();
    let first = std::thread::spawn(move || {
        let output = spawn_output(&blocked, &first_arguments);
        let _sent = first_tx.send(output);
    });
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv_or_fail(&entered_rx, "the isolated start to enter creation");

    let second_arguments = arguments();
    let (second_tx, second_rx) = std::sync::mpsc::channel();
    let second_spawn = rig.delegates.tool();
    let second = std::thread::spawn(move || {
        let output = spawn_output(&second_spawn, &second_arguments);
        let _sent = second_tx.send(output);
    });

    let message = rig.delegates.message();
    let resume_arguments = json!({
        "id": prior.job_id.0,
        "message": "continue",
    })
    .as_object()
    .unwrap()
    .clone();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    let resume = std::thread::spawn(move || {
        let output = message.run(
            &resume_arguments,
            &fakes::CancelToken::new(),
            &fakes::Recorder::default(),
        );
        let _sent = resume_tx.send(output);
    });

    let registry = Arc::clone(&rig.delegates.jobs);
    let (closed_tx, closed_rx) = std::sync::mpsc::channel();
    let close = std::thread::spawn(move || {
        contract::jobs::Jobs::close_extension_starts(registry.as_ref());
        let _sent = closed_tx.send(());
    });

    let deadline = Deadline::after(MUST_SUCCEED_WITHIN);
    let second_before_release = deadline.recv(&second_rx).ok();
    let resume_before_release = deadline.recv(&resume_rx).ok();
    let close_before_release = deadline.recv(&closed_rx).is_ok();
    let second_proceeded = second_before_release.is_some();
    let resume_proceeded = resume_before_release.is_some();

    let _sent = release_tx.send(());
    let first_output = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv_or_fail(&first_rx, "the blocked create to return");
    let second_output = second_before_release.unwrap_or_else(|| {
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv_or_fail(&second_rx, "the second start after releasing create")
    });
    let resume_output = resume_before_release.unwrap_or_else(|| {
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv_or_fail(&resume_rx, "the resume after releasing create")
    });
    if !close_before_release {
        Deadline::after(MUST_SUCCEED_WITHIN).recv_or_fail(
            &closed_rx,
            "closing extension starts after releasing create",
        );
    }
    first.join().unwrap();
    second.join().unwrap();
    resume.join().unwrap();
    close.join().unwrap();

    let second_started = second_output
        .jobs
        .iter()
        .any(|record| matches!(record, contract::jobs::JobRecord::DelegateStarted(_)));
    await_idle(&rig);

    assert!(first_output.error.is_some(), "the blocked creation fails");
    assert!(second_proceeded, "the second start took the gate");
    assert!(resume_proceeded, "the resume took the gate");
    assert!(close_before_release, "close_extension_starts took the gate");
    assert!(second_output.error.is_none(), "{second_output:?}");
    assert!(second_started, "{second_output:?}");
    assert!(resume_output.error.is_none(), "{resume_output:?}");
    assert!(
        resume_output.content.iter().any(|part| matches!(
            part,
            contract::shapes::ContentPart::Text { text } if text.contains("Resumed delegate")
        )),
        "{resume_output:?}"
    );
}

/// `retain(&[])` stops the running child and returns 1; `cancel` with
/// that id returns 0 once it has ended.
#[test]
fn retain_stops_what_is_no_longer_loaded_and_cancel_counts_true_stops() {
    use contract::extension::HostDelegate;
    let rig = service_rig(0);
    let mut bound = Vec::new();
    let id = HostDelegate::start(&rig.delegates, "fiber.test/x", &arguments(), &mut |id| {
        bound.push(id.clone())
    })
    .unwrap();
    await_started(&rig, &id);
    assert_eq!(HostDelegate::retain(&rig.delegates, &[]), 1);
    await_idle(&rig);
    assert_eq!(HostDelegate::cancel(&rig.delegates, &[id]), 0);
}

/// One envelope line of a parent's own log for the fork-point reader:
/// `kind` with `seq`, carrying `action_id` when `action` names one and
/// `payload` as its body.
fn point_line(
    kind: &str,
    seq: u64,
    action: Option<&str>,
    payload: serde_json::Value,
) -> serde_json::Value {
    let mut line = json!({
        "kind": kind,
        "session_id": "s_parent",
        "ts": 0,
        "schema_version": contract::SCHEMA_VERSION,
        "seq": seq,
        "payload": payload,
    });
    if let Some(action) = action {
        line["action_id"] = json!(action);
    }
    line
}

/// A `tool_call_requested` line for `name` with `seq` and `action`,
/// carrying `ran_by` when the call ran inside something else.
fn call_line(
    seq: u64,
    action: &str,
    name: &str,
    ran_by: Option<serde_json::Value>,
) -> serde_json::Value {
    let mut payload = json!({"name": name, "arguments": {}});
    if let Some(ran_by) = ran_by {
        payload["ran_by"] = ran_by;
    }
    point_line("tool_call_requested", seq, Some(action), payload)
}

/// A model call's `usage_recorded` for message `action`: its `model` is
/// what the reader reports for the calling message.
fn usage_line(seq: u64, action: &str, model: &str) -> serde_json::Value {
    point_line(
        "usage_recorded",
        seq,
        Some(action),
        json!({
            "generation_id": "g_1",
            "model": model,
            "tokens": {"input": 1, "output": 2},
            "input_bytes": 10,
        }),
    )
}

/// Writes `lines` as the parent's own log for the fork-point reader.
fn point_log(sessions: &std::path::Path, lines: &[serde_json::Value]) {
    write_log(sessions, "s_parent", lines);
}

/// The reader over `sessions`, whose parent is `s_parent`.
fn reader(sessions: &std::path::Path) -> jobs::ForkPoint {
    super::fork_point_reader(sessions, &SessionId("s_parent".into()))
}

/// Reads the point for `action` from the log in `sessions`.
fn read_for(
    sessions: &std::path::Path,
    action: Option<&str>,
) -> Result<jobs::Forking, contract::shapes::Failure> {
    let action = action.map(|action| contract::ActionId(action.to_owned()));
    reader(sessions)(action.as_ref())
}

/// A parent log whose first reply calls `delegate_fork`: the call `a_call`
/// at seq 8, its message `a_msg` at seq 7, and a later message `a_next`
/// at seq 12 that must not move the point.
fn fork_call_log() -> Vec<serde_json::Value> {
    vec![
        point_line("session_started", 0, None, json!({})),
        point_line("fiber_started", 1, None, json!({})),
        point_line("extensions_loaded", 2, None, json!({})),
        point_line("preamble_built", 3, None, json!({})),
        point_line("opening_message", 4, None, json!({})),
        point_line("turn_started", 5, None, json!({})),
        point_line("step_started", 6, None, json!({})),
        point_line("assistant_message_started", 7, Some("a_msg"), json!({})),
        call_line(8, "a_call", "delegate_fork", None),
        usage_line(9, "a_msg", "fiber:pa/m"),
        point_line("assistant_message_completed", 10, Some("a_msg"), json!({})),
        point_line("step_started", 11, None, json!({})),
        point_line("assistant_message_started", 12, Some("a_next"), json!({})),
        point_line("text_completed", 13, Some("a_next"), json!({"text": "hi"})),
        usage_line(14, "a_next", "fiber:pa/m"),
        point_line("assistant_message_completed", 15, Some("a_next"), json!({})),
    ]
}

/// The point is `S - 1`, where `S` is the latest
/// `assistant_message_started` before the call's own
/// `tool_call_requested`: the later message leaves it alone, and the
/// model is the calling message's `usage_recorded.model`.
#[test]
fn the_reader_points_just_before_the_calling_message_with_its_model() {
    let root = fakes::TempDir::new("dm-fork-point");
    let sessions = log::sessions_dir(root.path(), &worktree::project(root.path()));
    point_log(&sessions, &fork_call_log());
    let forking = read_for(&sessions, Some("a_call")).unwrap();
    assert_eq!(
        forking.point,
        contract::shapes::Point {
            session_id: SessionId("s_parent".into()),
            seq: contract::Seq(6),
            project: None,
        }
    );
    assert_eq!(forking.model, "fiber:pa/m");
}

/// A parent log where the fork call runs inside an outer model call: the
/// `outer_action_id` chain resolves through `a_outer` to a root with no
/// `ran_by`, so the parent keeps its point and its message's model.
#[test]
fn the_reader_walks_the_outer_chain_to_its_root_call() {
    let root = fakes::TempDir::new("dm-fork-outer");
    let sessions = log::sessions_dir(root.path(), &worktree::project(root.path()));
    point_log(
        &sessions,
        &[
            point_line("assistant_message_started", 7, Some("a_first"), json!({})),
            call_line(8, "a_outer", "shell", None),
            usage_line(9, "a_first", "fiber:pa/m"),
            point_line("assistant_message_started", 12, Some("a_msg"), json!({})),
            call_line(
                13,
                "a_call",
                "delegate_fork",
                Some(json!({"extension": "e", "outer_action_id": "a_outer"})),
            ),
            usage_line(14, "a_msg", "fiber:pa/m"),
        ],
    );
    let forking = read_for(&sessions, Some("a_call")).unwrap();
    assert_eq!(forking.point.seq, contract::Seq(11));
    assert_eq!(forking.model, "fiber:pa/m");
}

/// A point whose root is a command (`ran_by.command_id`) is refused with
/// `invalid_arguments`: directly on the call, and through an outer link.
#[test]
fn a_command_root_is_refused_as_invalid_arguments() {
    let root = fakes::TempDir::new("dm-fork-command");
    let sessions = log::sessions_dir(root.path(), &worktree::project(root.path()));
    point_log(
        &sessions,
        &[
            point_line("assistant_message_started", 7, Some("a_msg"), json!({})),
            call_line(
                8,
                "a_direct",
                "delegate_fork",
                Some(json!({"extension": "e", "command_id": "c_1"})),
            ),
            usage_line(9, "a_msg", "fiber:pa/m"),
            point_line("assistant_message_started", 12, Some("a_later"), json!({})),
            call_line(
                13,
                "a_nested",
                "delegate_fork",
                Some(json!({"extension": "e", "outer_action_id": "a_outer"})),
            ),
            call_line(
                10,
                "a_outer",
                "shell",
                Some(json!({"extension": "e", "command_id": "c_2"})),
            ),
            usage_line(14, "a_later", "fiber:pa/m"),
        ],
    );
    for action in ["a_direct", "a_nested"] {
        let error = read_for(&sessions, Some(action)).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArguments);
    }
}

/// An outer link the log does not hold, and a cycle back to the call,
/// keep the point and fall back to the calling message's
/// `usage_recorded.model`: the parent never fails on its ancestry.
#[test]
fn an_unreadable_ancestry_keeps_the_point_and_falls_back() {
    let root = fakes::TempDir::new("dm-fork-ancestry");
    let sessions = log::sessions_dir(root.path(), &worktree::project(root.path()));
    point_log(
        &sessions,
        &[
            point_line("assistant_message_started", 7, Some("a_msg"), json!({})),
            call_line(
                8,
                "a_dangling",
                "delegate_fork",
                Some(json!({"extension": "e", "outer_action_id": "a_gone"})),
            ),
            usage_line(9, "a_msg", "fiber:pa/m"),
            point_line("assistant_message_started", 12, Some("a_loop"), json!({})),
            call_line(
                13,
                "a_cycle",
                "delegate_fork",
                Some(json!({"extension": "e", "outer_action_id": "a_cycle"})),
            ),
            usage_line(14, "a_loop", "fiber:pa/m"),
        ],
    );
    for action in ["a_dangling", "a_cycle"] {
        let forking = read_for(&sessions, Some(action)).unwrap();
        let expected = if action == "a_dangling" { 6 } else { 11 };
        assert_eq!(forking.point.seq, contract::Seq(expected));
        assert_eq!(forking.model, "fiber:pa/m");
    }
}

/// A failure that reads only the parent's own log is a `tool_error`: a
/// missing log, a line that does not parse, a call the log does not
/// hold, a call with no `seq`, a call with no message before it, and a
/// calling message with no `usage_recorded`.
#[test]
fn own_log_failures_are_tool_errors() {
    let root = fakes::TempDir::new("dm-fork-own-log");
    let sessions = log::sessions_dir(root.path(), &worktree::project(root.path()));
    std::fs::create_dir_all(&sessions).unwrap();
    // A missing log.
    let error = read_for(&sessions, Some("a_call")).unwrap_err();
    assert_eq!(error.code, ErrorCode::ToolError);
    // A line that does not parse.
    point_log(
        &sessions,
        &[point_line("session_started", 0, None, json!({}))],
    );
    std::fs::write(sessions.join("s_parent").join("events.jsonl"), "{nope\n").unwrap();
    let error = read_for(&sessions, Some("a_call")).unwrap_err();
    assert_eq!(error.code, ErrorCode::ToolError);
    // A call the log does not hold.
    point_log(&sessions, &fork_call_log());
    let error = read_for(&sessions, Some("a_gone")).unwrap_err();
    assert_eq!(error.code, ErrorCode::ToolError);
    // A call with no `seq` reads as absent.
    let mut no_seq = fork_call_log();
    no_seq[8].as_object_mut().unwrap().remove("seq");
    point_log(&sessions, &no_seq);
    let error = read_for(&sessions, Some("a_call")).unwrap_err();
    assert_eq!(error.code, ErrorCode::ToolError);
    // A call with no message before it.
    point_log(&sessions, &[call_line(8, "a_call", "delegate_fork", None)]);
    let error = read_for(&sessions, Some("a_call")).unwrap_err();
    assert_eq!(error.code, ErrorCode::ToolError);
    // A calling message with no `usage_recorded`.
    point_log(
        &sessions,
        &[
            point_line("assistant_message_started", 7, Some("a_msg"), json!({})),
            call_line(8, "a_call", "delegate_fork", None),
        ],
    );
    let error = read_for(&sessions, Some("a_call")).unwrap_err();
    assert_eq!(error.code, ErrorCode::ToolError);
}

/// With no calling action, `S` is the latest `assistant_message_started`
/// in the parent's own log; an empty log is a `tool_error`.
#[test]
fn no_calling_action_reads_the_latest_message_in_the_log() {
    let root = fakes::TempDir::new("dm-fork-no-action");
    let sessions = log::sessions_dir(root.path(), &worktree::project(root.path()));
    point_log(&sessions, &fork_call_log());
    let forking = read_for(&sessions, None).unwrap();
    assert_eq!(forking.point.seq, contract::Seq(11));
    assert_eq!(forking.model, "fiber:pa/m");
    point_log(&sessions, &[]);
    let error = read_for(&sessions, None).unwrap_err();
    assert_eq!(error.code, ErrorCode::ToolError);
}

/// The fork tool shares the spawn tool's wiring: depth, registry,
/// parent, workspace, log resolver, clock, bound, cap, launch and watch.
/// It carries a point reader, not a model resolver.
#[test]
fn the_fork_tool_shares_the_spawn_tools_wiring() {
    use contract::tool::Tool as _;
    let (delegates, jobs) = message_rig();
    let forked = delegates.fork();
    let spawned = delegates.tool();
    assert_eq!(forked.wiring.depth, spawned.wiring.depth);
    assert!(Arc::ptr_eq(&forked.wiring.registry, &jobs));
    assert!(Arc::ptr_eq(
        &forked.wiring.registry,
        &spawned.wiring.registry
    ));
    assert_eq!(forked.wiring.parent, spawned.wiring.parent);
    assert_eq!(forked.wiring.workspace, spawned.wiring.workspace);
    let child = SessionId("s_child".into());
    assert_eq!(
        (forked.wiring.events_for)(&forked.wiring.workspace, &child),
        (spawned.wiring.events_for)(&spawned.wiring.workspace, &child)
    );
    assert!(Arc::ptr_eq(&forked.wiring.clock, &spawned.wiring.clock));
    assert_eq!(forked.wiring.bound, spawned.wiring.bound);
    assert_eq!(forked.wiring.cap, spawned.wiring.cap);
    assert!(Arc::ptr_eq(&forked.wiring.launch, &spawned.wiring.launch));
    assert!(Arc::ptr_eq(&forked.wiring.watch, &spawned.wiring.watch));
    assert_eq!(forked.definition().name, "delegate_fork");
}

/// N17: with a stored list that lacks `x`, `start` for `x` returns
/// `Ok(id)` and the job is stopped; with `x` listed, it is not.
#[test]
fn a_start_missing_from_the_stored_list_ends_stopped() {
    use contract::extension::HostDelegate;
    let rig = service_rig(0);
    HostDelegate::retain(&rig.delegates, &["fiber.test/kept".to_owned()]);
    let mut bound = Vec::new();
    let id = HostDelegate::start(&rig.delegates, "fiber.test/x", &arguments(), &mut |id| {
        bound.push(id.clone())
    })
    .unwrap();
    assert_eq!(bound, vec![id.clone()]);
    await_started(&rig, &id);
    await_idle(&rig);
    assert!(
        contract::jobs::Jobs::running(rig.delegates.jobs.as_ref()).is_empty(),
        "the unlisted job is stopped"
    );
    HostDelegate::retain(&rig.delegates, &["fiber.test/x".to_owned()]);
    let mut bound = Vec::new();
    let kept = HostDelegate::start(&rig.delegates, "fiber.test/x", &arguments(), &mut |id| {
        bound.push(id.clone())
    })
    .unwrap();
    assert_eq!(bound, vec![kept.clone()]);
    assert!(
        contract::jobs::Jobs::running(rig.delegates.jobs.as_ref()).contains(&kept),
        "the listed job keeps running"
    );
    let _guard = child_guard(&rig);
    assert_eq!(HostDelegate::cancel(&rig.delegates, &[kept]), 1);
    await_idle(&rig);
}
