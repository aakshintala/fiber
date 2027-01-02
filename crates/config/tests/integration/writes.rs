//! `docs/configuration.md`, "When Fiber writes" and "Extension settings", and
//! `docs/state.md`, "Concurrent access": a write takes the lock, changes one
//! key, keeps the rest, and renames a whole file into place.

use crate::common;
use std::fs;
use std::sync::Arc;
use std::thread;

use crate::common::{PROJECT, Setup, key};
use config::{
    Layer, Scope, get_global, has_manifest, remove_extension_settings, replace_global, set,
    set_global_if_unset, settings_file,
};
use contract::ErrorCode;
use fakes::Deadline;
use serde_json::json;

const ACME: &str = "github.com/acme/fiber-acme";
const MEMORY: &str = "github.com/aakshintala/fiber/extensions/memory";

#[test]
fn segments_read_addresses_unparseable_names_and_preserves_layers_and_aliases() {
    fakes::within(
        "segments configuration read",
        Deadline::after(std::time::Duration::from_secs(10)),
        || {
            let setup = Setup::new();
            setup.write(
                &setup.global(),
                &json!({"extensions":{"ac\"me":{"enabled":false}, "opencode":{"enabled":false}}})
                    .to_string(),
            );
            setup.write(
                &setup.project(),
                &json!({"extensions":{"opencode":{"enabled":true}}}).to_string(),
            );
            let config = setup.load(&[]).unwrap();
            for (name, enabled, source) in [
                ("ac\"me", false, config::Source::Global(setup.global())),
                ("opencode", true, config::Source::Project(setup.project())),
                (
                    "github.com/aakshintala/fiber/providers/opencode",
                    true,
                    config::Source::Project(setup.project()),
                ),
            ] {
                let segments = vec!["extensions".into(), name.into(), "enabled".into()];
                assert_eq!(
                    config.get_segments(&segments, None),
                    Some((json!(enabled), source))
                );
            }
            assert_eq!(
                config.get_segments(
                    &[
                        "extensions".into(),
                        "missing\"name".into(),
                        "enabled".into()
                    ],
                    None
                ),
                Some((json!(true), config::Source::Default))
            );
            assert_eq!(config.get_segments(&["unknown".into()], None), None);
        },
    );
}

#[test]
fn set_preserves_equivalent_extension_leaf_spellings_in_person_layers() {
    fakes::within(
        "alias writes and effective reads",
        Deadline::after(std::time::Duration::from_secs(10)),
        || {
            let full = "github.com/aakshintala/fiber/providers/opencode";
            for layer in [Layer::Global, Layer::Project] {
                for (stored, requested) in [(full, "opencode"), ("opencode", full)] {
                    let setup = Setup::new();
                    let file = match layer {
                        Layer::Global => setup.global(),
                        Layer::Project => setup.project(),
                        Layer::Repository => unreachable!(),
                    };
                    setup.write(
                        &file,
                        &json!({"extensions": {stored: {"enabled": false}}, "model": "a/b"})
                            .to_string(),
                    );
                    set(
                        &setup.home(),
                        &setup.workspace(),
                        &key(),
                        layer,
                        &format!("extensions.\"{requested}\".enabled"),
                        json!(true),
                    )
                    .unwrap();
                    let written: serde_json::Value =
                        serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
                    assert_eq!(
                        written,
                        json!({"extensions": {stored: {"enabled": true}}, "model": "a/b"})
                    );
                    let config = setup.load(&[]).unwrap();
                    for name in [full, "opencode"] {
                        assert_eq!(
                            config
                                .get(&format!("extensions.\"{name}\".enabled"), None)
                                .unwrap()
                                .0,
                            json!(true)
                        );
                    }
                    assert!(!setup.repository().exists());
                }
            }
        },
    );
}

#[test]
fn set_joins_an_existing_extension_spelling_without_checking_unrelated_values() {
    fakes::within(
        "new alias leaf writes",
        Deadline::after(std::time::Duration::from_secs(10)),
        || {
            let setup = Setup::new();
            let full = "github.com/aakshintala/fiber/providers/opencode";
            setup.write(
                &setup.global(),
                &json!({"extensions": {full: {"commands": {"run": "renamed"}}}, "model": 3})
                    .to_string(),
            );
            set(
                &setup.home(),
                &setup.workspace(),
                &key(),
                Layer::Global,
                "extensions.\"opencode\".enabled",
                json!(false),
            )
            .unwrap();
            let written: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(setup.global()).unwrap()).unwrap();
            assert_eq!(
                written,
                json!({"extensions": {full: {"commands": {"run": "renamed"}, "enabled": false}}, "model": 3})
            );
        },
    );
}

#[test]
fn set_refuses_duplicate_extension_leaves_without_changing_the_file() {
    fakes::within(
        "duplicate alias refusal",
        Deadline::after(std::time::Duration::from_secs(10)),
        || {
            let setup = Setup::new();
            let text = r#"{"extensions":{"opencode":{"enabled":true},"github.com/aakshintala/fiber/providers/opencode":{"enabled":false}}}"#;
            setup.write(&setup.global(), text);
            let error = set(
                &setup.home(),
                &setup.workspace(),
                &key(),
                Layer::Global,
                "extensions.\"opencode\".enabled",
                json!(true),
            )
            .unwrap_err();
            assert_eq!(error.code(), ErrorCode::ConfigInvalid);
            assert!(matches!(
                error,
                config::ConfigError::DuplicateExtension { .. }
            ));
            assert_eq!(fs::read_to_string(setup.global()).unwrap(), text);
        },
    );
}

#[test]
fn set_keeps_disjoint_alias_leaves_and_uses_requested_spelling_for_new_extensions() {
    fakes::within(
        "disjoint alias and fresh writes",
        Deadline::after(std::time::Duration::from_secs(10)),
        || {
            let setup = Setup::new();
            let full = "github.com/aakshintala/fiber/providers/opencode";
            setup.write(&setup.global(), &json!({"extensions": {full: {"commands": {"run": "renamed"}}, "opencode": {"enabled": false}}}).to_string());
            set(
                &setup.home(),
                &setup.workspace(),
                &key(),
                Layer::Global,
                "extensions.\"opencode\".enabled",
                json!(true),
            )
            .unwrap();
            let written: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(setup.global()).unwrap()).unwrap();
            assert_eq!(
                written,
                json!({"extensions": {full: {"commands": {"run": "renamed"}}, "opencode": {"enabled": true}}})
            );
            assert_eq!(
                setup
                    .load(&[])
                    .unwrap()
                    .get("extensions.\"opencode\".enabled", None)
                    .unwrap()
                    .0,
                json!(true)
            );
            for name in ["memory", "github.com/acme/lint"] {
                set(
                    &setup.home(),
                    &setup.workspace(),
                    &key(),
                    Layer::Project,
                    &format!("extensions.\"{name}\".enabled"),
                    json!(false),
                )
                .unwrap();
            }
            let written: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(setup.project()).unwrap()).unwrap();
            assert_eq!(
                written,
                json!({"extensions": {"memory": {"enabled": false}, "github.com/acme/lint": {"enabled": false}}})
            );
        },
    );
}

#[test]
fn a_write_creates_the_global_file_sorted_with_a_two_space_indent() {
    let setup = Setup::new();
    set(
        &setup.home(),
        &setup.workspace(),
        &key(),
        Layer::Global,
        "model",
        json!("openai/gpt-5.6"),
    )
    .unwrap();
    set(
        &setup.home(),
        &setup.workspace(),
        &key(),
        Layer::Global,
        "compaction.tokens",
        json!(200000),
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(setup.global()).unwrap(),
        "{\n  \"compaction\": {\n    \"tokens\": 200000\n  },\n  \"model\": \"openai/gpt-5.6\"\n}\n"
    );
}

#[test]
fn a_write_out_of_range_is_refused() {
    let setup = Setup::new();
    for (name, value) in [
        ("compaction.tokens", json!(0)),
        ("models.\"a/b\".compaction.tokens", json!(0)),
        ("quota.notice_at", json!(-1)),
        ("quota.notice_at", json!(300)),
    ] {
        let written = set(
            &setup.home(),
            &setup.workspace(),
            &key(),
            Layer::Global,
            name,
            value.clone(),
        );
        assert_eq!(
            written.err().map(|e| e.code()),
            Some(ErrorCode::ConfigInvalid),
            "`{name}` accepted {value}"
        );
    }
    for endpoint in [0, 100] {
        set(
            &setup.home(),
            &setup.workspace(),
            &key(),
            Layer::Global,
            "quota.notice_at",
            json!(endpoint),
        )
        .unwrap();
    }
}

#[test]
fn a_write_keeps_every_key_it_does_not_touch() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"zeta": [3, 1], "compaction": {"nudge": false}, "alpha": {"keep": "me"}}"#,
    );
    set(
        &setup.home(),
        &setup.workspace(),
        &key(),
        Layer::Global,
        "compaction.tokens",
        json!(5),
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(setup.global()).unwrap(),
        concat!(
            "{\n",
            "  \"alpha\": {\n    \"keep\": \"me\"\n  },\n",
            "  \"compaction\": {\n    \"nudge\": false,\n    \"tokens\": 5\n  },\n",
            "  \"zeta\": [\n    3,\n    1\n  ]\n",
            "}\n"
        )
    );
}

#[test]
fn a_written_value_is_what_the_next_read_sees() {
    let setup = Setup::new();
    set(
        &setup.home(),
        &setup.workspace(),
        &key(),
        Layer::Global,
        "models.\"openai/gpt-5.6\".cache.lifetime",
        json!("5m"),
    )
    .unwrap();
    let config = setup.load(&[]).unwrap();
    assert_eq!(
        config
            .get("cache.lifetime", Some("openai/gpt-5.6"))
            .unwrap()
            .0,
        json!("5m")
    );
}

#[test]
fn a_write_of_the_wrong_type_is_refused_and_changes_nothing() {
    let setup = Setup::new();
    setup.write(&setup.global(), r#"{"model": "a/b"}"#);
    let e = set(
        &setup.home(),
        &setup.workspace(),
        &key(),
        Layer::Global,
        "compaction.tokens",
        json!("many"),
    )
    .unwrap_err();
    assert_eq!(e.code(), ErrorCode::ConfigInvalid);
    assert_eq!(
        e.to_string(),
        format!(
            "{}: `compaction.tokens` must be a whole number above 0.",
            setup.global().display()
        )
    );
    assert_eq!(
        fs::read_to_string(setup.global()).unwrap(),
        r#"{"model": "a/b"}"#
    );
}

#[test]
fn a_write_to_a_file_that_is_not_json_is_refused_and_leaves_it() {
    let setup = Setup::new();
    setup.write(&setup.global(), "{\"model\": \"a/b\",}");
    let e = set(
        &setup.home(),
        &setup.workspace(),
        &key(),
        Layer::Global,
        "model",
        json!("c/d"),
    )
    .unwrap_err();
    assert_eq!(e.code(), ErrorCode::ConfigInvalid);
    assert_eq!(
        fs::read_to_string(setup.global()).unwrap(),
        "{\"model\": \"a/b\",}"
    );
}

#[test]
fn a_write_to_a_key_that_is_not_dotted_is_a_usage_error() {
    let setup = Setup::new();
    assert_eq!(
        set(
            &setup.home(),
            &setup.workspace(),
            &key(),
            Layer::Global,
            "a..b",
            json!(1)
        )
        .unwrap_err()
        .code(),
        ErrorCode::Usage
    );
    let mut config = setup.load(&[]).unwrap();
    assert_eq!(
        config
            .extensions_mut()
            .set(ACME, Scope::Machine, "", json!(1))
            .unwrap_err()
            .code(),
        ErrorCode::Usage
    );
    assert!(!setup.global().exists());
}

#[test]
fn an_extension_setting_is_written_to_the_scope_it_names() {
    let setup = Setup::new();
    let mut config = setup.load(&[]).unwrap();
    config
        .extensions_mut()
        .set(ACME, Scope::Machine, "region", json!("eu"))
        .unwrap();
    config
        .extensions_mut()
        .set(ACME, Scope::Project, "model", json!("m"))
        .unwrap();
    assert_eq!(
        fs::read_to_string(setup.home().join("config/github.com-acme-fiber-acme.json")).unwrap(),
        "{\n  \"region\": \"eu\"\n}\n"
    );
    assert_eq!(
        fs::read_to_string(
            setup
                .home()
                .join("projects")
                .join(PROJECT)
                .join("config/github.com-acme-fiber-acme.json")
        )
        .unwrap(),
        "{\n  \"model\": \"m\"\n}\n"
    );
    let expected = json!({"model": "m", "region": "eu"});
    assert_eq!(config.extensions().merged(ACME, &[]).unwrap().0, expected);
    let reloaded = setup.load(&[]).unwrap();
    assert_eq!(reloaded.extensions().merged(ACME, &[]).unwrap().0, expected);
    assert!(
        !setup.global().exists(),
        "an extension never rewrites config.json"
    );
}

#[test]
fn another_session_sees_a_setting_only_at_its_next_reload() {
    let setup = Setup::new();
    let mut writer = setup.load(&[]).unwrap();
    let other = setup.load(&[]).unwrap();
    writer
        .extensions_mut()
        .set(ACME, Scope::Machine, "region", json!("eu"))
        .unwrap();
    assert_eq!(other.extensions().merged(ACME, &[]).unwrap().0, json!({}));
    let reloaded = setup.load(&[]).unwrap();
    assert_eq!(
        reloaded.extensions().merged(ACME, &[]).unwrap().0,
        json!({"region": "eu"})
    );
}

#[test]
fn a_setting_written_on_disk_after_loading_is_not_seen_until_reload() {
    let setup = Setup::new();
    let config = setup.load(&[]).unwrap();
    setup.write(
        &setup.home().join("config/github.com-acme-fiber-acme.json"),
        r#"{"a": 1}"#,
    );
    assert_eq!(config.extensions().merged(ACME, &[]).unwrap().0, json!({}));
}

#[test]
fn a_write_keeps_the_extension_s_other_settings_in_the_session() {
    let setup = Setup::new();
    setup.write(
        &setup.home().join("config/github.com-acme-fiber-acme.json"),
        r#"{"a": 1}"#,
    );
    let mut config = setup.load(&[]).unwrap();
    config
        .extensions_mut()
        .set(ACME, Scope::Machine, "b", json!(2))
        .unwrap();
    assert_eq!(
        config.extensions().merged(ACME, &[]).unwrap().0,
        json!({"a": 1, "b": 2})
    );
}

#[test]
fn removing_an_extension_deletes_its_global_and_every_per_project_file() {
    let setup = Setup::new();
    let file = "github.com-acme-fiber-acme.json";
    let layers = [
        setup.home(),
        setup.home().join("projects/p1"),
        setup.home().join("projects/p2"),
        setup.home().join("projects/p3"),
    ];
    for dir in [&layers[1], &layers[2]] {
        let settings = dir.join("config");
        setup.write(&settings.join(file), "{}");
        setup.write(&settings.join("other.json"), "{}");
    }
    fs::create_dir_all(&layers[3]).unwrap();
    let config = json!({
        "extensions": {
            "github.com/acme/fiber-acme": {"enabled": false},
            "memory": {"enabled": true}
        }
    })
    .to_string();
    for dir in &layers {
        setup.write(&dir.join("config.json"), &config);
    }
    setup.write(&layers[0].join("config").join(file), "{}");
    remove_extension_settings(&layers[0], ACME).unwrap();
    assert!(!layers[0].join("config").join(file).exists());
    for dir in [&layers[1], &layers[2]] {
        let settings = dir.join("config");
        assert!(!settings.join(file).exists());
        assert!(settings.join("other.json").exists());
    }
    let expected = json!({"extensions": {"memory": {"enabled": true}}});
    for dir in &layers {
        let value: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("config.json")).unwrap()).unwrap();
        assert_eq!(value, expected);
    }
    remove_extension_settings(&layers[0], MEMORY).unwrap();
    for dir in &layers {
        let value: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("config.json")).unwrap()).unwrap();
        assert_eq!(value, json!({}));
    }
}

#[test]
fn removing_an_extension_keeps_sibling_enabled_keys_and_extensions() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"extensions":{"github.com/acme/fiber-acme":{"enabled":false},"memory":{"enabled":true}}}"#,
    );

    remove_extension_settings(&setup.home(), ACME).unwrap();

    let value: serde_json::Value =
        serde_json::from_slice(&fs::read(setup.global()).unwrap()).unwrap();
    assert_eq!(value, json!({"extensions": {"memory": {"enabled": true}}}));
    assert!(value.get("extensions").is_some());
}

#[test]
fn removing_the_last_extension_prunes_empty_objects() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"extensions":{"github.com/acme/fiber-acme":{"enabled":false}}}"#,
    );

    remove_extension_settings(&setup.home(), ACME).unwrap();

    assert_eq!(fs::read_to_string(setup.global()).unwrap(), "{}\n");
}

#[cfg(unix)]
#[test]
fn removing_an_extension_reports_a_config_metadata_error() {
    use std::os::unix::fs::symlink;

    let setup = Setup::new();
    let config_file = setup.global();
    symlink(&config_file, &config_file).unwrap();

    let error = remove_extension_settings(&setup.home(), ACME).unwrap_err();
    assert!(
        matches!(&error, config::ConfigError::Io { file, .. } if file == &config_file),
        "expected an I/O error naming {}, got {error:?}",
        config_file.display()
    );
}

#[test]
fn the_settings_file_is_what_removal_deletes() {
    let setup = Setup::new();
    let file = settings_file(&setup.home(), ACME);
    setup.write(&file, "{}");
    setup.write(&setup.home().join("config").join("other.json"), "{}");
    remove_extension_settings(&setup.home(), ACME).unwrap();
    assert!(!file.exists());
    assert!(setup.home().join("config").join("other.json").exists());
}

#[test]
fn removing_an_extension_from_an_empty_home_does_nothing() {
    let setup = Setup::new();
    remove_extension_settings(&setup.home(), ACME).unwrap();
    assert_eq!(fs::read_dir(setup.home()).unwrap().count(), 0);
}

#[test]
fn removing_an_extension_whose_file_cannot_be_deleted_fails() {
    let setup = Setup::new();
    fs::create_dir_all(
        setup
            .home()
            .join("config/github.com-acme-fiber-acme.json/x"),
    )
    .unwrap();
    let e = remove_extension_settings(&setup.home(), ACME).unwrap_err();
    assert_eq!(e.code(), ErrorCode::IoFailed);
}

#[test]
fn has_manifest_is_true_only_for_a_regular_file() {
    let setup = Setup::new();
    let package = setup.home().join("package");
    assert!(!has_manifest(&package));
    fs::create_dir_all(&package).unwrap();
    assert!(!has_manifest(&package));
    setup.write(&package.join("extension.json"), "{}");
    assert!(has_manifest(&package));
    fs::remove_file(package.join("extension.json")).unwrap();
    fs::create_dir_all(package.join("extension.json")).unwrap();
    assert!(
        !has_manifest(&package),
        "a directory named extension.json is not a manifest"
    );
}

#[test]
fn removing_an_extension_when_projects_is_not_a_directory_fails() {
    let setup = Setup::new();
    setup.write(&setup.home().join("projects"), "");
    let e = remove_extension_settings(&setup.home(), ACME).unwrap_err();
    assert_eq!(e.code(), ErrorCode::IoFailed);
    assert!(e.to_string().contains("projects"));
}

#[test]
fn a_write_of_an_object_key_checks_the_object_and_what_it_holds() {
    let setup = Setup::new();
    for (key, value) in [
        ("compaction", json!(5)),
        ("compaction", json!({"tokens": "many"})),
        ("mcp", json!({"servers": {"gh": {"required": "yes"}}})),
        (
            "providers.x",
            json!({"credentials": {"work": {"command": []}}}),
        ),
    ] {
        let e = set(
            &setup.home(),
            &setup.workspace(),
            &common::key(),
            Layer::Global,
            key,
            value,
        )
        .unwrap_err();
        assert_eq!(e.code(), ErrorCode::ConfigInvalid, "{key}");
        assert!(!setup.global().exists(), "{key}");
    }
    set(
        &setup.home(),
        &setup.workspace(),
        &key(),
        Layer::Global,
        "compaction",
        json!({"tokens": 5}),
    )
    .unwrap();
    assert_eq!(
        setup
            .load(&[])
            .unwrap()
            .get("compaction.tokens", None)
            .unwrap()
            .0,
        json!(5)
    );
}

#[test]
fn a_session_s_own_write_does_not_bring_in_another_session_s() {
    let setup = Setup::new();
    let mut a = setup.load(&[]).unwrap();
    let mut b = setup.load(&[]).unwrap();
    b.extensions_mut()
        .set(ACME, Scope::Machine, "region", json!("eu"))
        .unwrap();
    a.extensions_mut()
        .set(ACME, Scope::Machine, "model", json!("m"))
        .unwrap();
    assert_eq!(
        a.extensions().merged(ACME, &[]).unwrap().0,
        json!({"model": "m"})
    );
    assert_eq!(
        setup
            .load(&[])
            .unwrap()
            .extensions()
            .merged(ACME, &[])
            .unwrap()
            .0,
        json!({"model": "m", "region": "eu"})
    );
}

#[test]
fn a_write_over_settings_this_session_read_as_invalid_fails_before_touching_disk() {
    let setup = Setup::new();
    let file = setup.home().join("config/github.com-acme-fiber-acme.json");
    setup.write(&file, "{\"a\": 1,}");
    let mut config = setup.load(&[]).unwrap();
    setup.write(&file, r#"{"a": 1}"#);
    let e = config
        .extensions_mut()
        .set(ACME, Scope::Machine, "b", json!(2))
        .unwrap_err();
    assert_eq!(e.code(), ErrorCode::ConfigInvalid);
    assert_eq!(fs::read_to_string(&file).unwrap(), r#"{"a": 1}"#);
    let mut reloaded = setup.load(&[]).unwrap();
    reloaded
        .extensions_mut()
        .set(ACME, Scope::Machine, "b", json!(2))
        .unwrap();
    assert_eq!(
        reloaded.extensions().merged(ACME, &[]).unwrap().0,
        json!({"a": 1, "b": 2})
    );
}

#[test]
fn an_unset_key_is_written_once_and_a_set_key_is_left_alone() {
    let setup = Setup::new();
    let key = "providers.acme.credential";
    assert!(set_global_if_unset(&setup.home(), key, json!("first")).unwrap());
    assert!(!set_global_if_unset(&setup.home(), key, json!("second")).unwrap());
    let config = setup.load(&[]).unwrap();
    assert_eq!(config.get(key, None).unwrap().0, json!("first"));
}

#[test]
fn a_write_if_unset_keeps_the_keys_around_it_and_names_a_dotted_provider() {
    let setup = Setup::new();
    setup.write(&setup.global(), r#"{"model": "a/b"}"#);
    let key = r#"providers."acme.api".credential"#;
    assert!(set_global_if_unset(&setup.home(), key, json!("default")).unwrap());
    let text = fs::read_to_string(setup.global()).unwrap();
    let written: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        written,
        json!({"model": "a/b", "providers": {"acme.api": {"credential": "default"}}})
    );
}

#[test]
fn a_project_layer_value_does_not_stop_the_global_write_if_unset() {
    let setup = Setup::new();
    setup.write(
        &setup.project(),
        r#"{"providers": {"acme": {"credential": "work"}}}"#,
    );
    assert!(
        set_global_if_unset(&setup.home(), "providers.acme.credential", json!("default")).unwrap()
    );
    let global: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(setup.global()).unwrap()).unwrap();
    assert_eq!(global["providers"]["acme"]["credential"], "default");
}

#[test]
fn a_write_if_unset_of_the_wrong_type_or_a_bad_key_changes_nothing() {
    let setup = Setup::new();
    let e = set_global_if_unset(&setup.home(), "model", json!(3)).unwrap_err();
    assert_eq!(e.code(), ErrorCode::ConfigInvalid);
    let e = set_global_if_unset(&setup.home(), "a..b", json!(1)).unwrap_err();
    assert_eq!(e.code(), ErrorCode::Usage);
    assert!(!setup.global().exists());
}

#[test]
fn concurrent_writes_if_unset_let_exactly_one_win() {
    let setup = Arc::new(Setup::new());
    let wins: usize = (0..8)
        .map(|n| {
            let setup = Arc::clone(&setup);
            thread::spawn(move || {
                set_global_if_unset(
                    &setup.home(),
                    "providers.acme.credential",
                    json!(n.to_string()),
                )
                .unwrap()
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|h| usize::from(h.join().unwrap()))
        .sum();
    assert_eq!(wins, 1);
}

#[test]
fn set_writes_each_layer_s_file_sorted_and_keeps_other_keys() {
    let setup = Setup::new();
    setup.write(&setup.global(), r#"{"model": "a/b"}"#);
    setup.write(&setup.project(), r#"{"model": "a/b"}"#);
    setup.write(&setup.repository(), r#"{"model": "a/b"}"#);
    set(
        &setup.home(),
        &setup.workspace(),
        &key(),
        Layer::Global,
        "compaction.tokens",
        json!(200000),
    )
    .unwrap();
    set(
        &setup.home(),
        &setup.workspace(),
        &key(),
        Layer::Project,
        "compaction.tokens",
        json!(100),
    )
    .unwrap();
    set(
        &setup.home(),
        &setup.workspace(),
        &key(),
        Layer::Repository,
        "compaction.tokens",
        json!(50),
    )
    .unwrap();
    for file in [setup.global(), setup.project(), setup.repository()] {
        let text = fs::read_to_string(&file).unwrap();
        assert!(
            text.contains("\"compaction\": {\n    \"tokens\""),
            "{file:?}: {text:?}"
        );
        assert!(text.contains("\"model\": \""), "{file:?}: {text:?}");
    }
    assert_eq!(
        setup
            .load(&[])
            .unwrap()
            .get("compaction.tokens", None)
            .unwrap()
            .0,
        json!(100),
        "the project layer beats the repository layer"
    );
}

#[test]
fn set_with_a_person_only_key_at_the_repository_layer_is_refused_and_writes_nothing() {
    let setup = Setup::new();
    let e = set(
        &setup.home(),
        &setup.workspace(),
        &key(),
        Layer::Repository,
        "session.idle_exit_ms",
        json!(60000),
    )
    .unwrap_err();
    assert_eq!(e.code(), ErrorCode::Usage);
    assert!(e.to_string().contains("`session.idle_exit_ms`"), "{e}");
    assert!(e.to_string().contains("a repository may not set it"), "{e}");
    assert!(
        e.to_string()
            .contains(&setup.repository().display().to_string()),
        "{e}"
    );
    assert!(!setup.repository().exists());
    assert!(!setup.workspace().join(".fiber").exists());
}

#[test]
fn set_of_diagnostics_level_outside_the_global_layer_is_refused() {
    for (layer, why) in [
        (Layer::Project, "only Fiber home's `config.json` may set it"),
        (Layer::Repository, "a repository may not set it"),
    ] {
        let setup = Setup::new();
        let e = set(
            &setup.home(),
            &setup.workspace(),
            &key(),
            layer,
            "diagnostics.level",
            json!("debug"),
        )
        .unwrap_err();
        assert_eq!(e.code(), ErrorCode::Usage, "{layer:?}");
        assert!(
            e.to_string().contains("`diagnostics.level`"),
            "{layer:?}: {e}"
        );
        assert!(e.to_string().contains(why), "{layer:?}: {e}");
        assert!(!setup.project().exists(), "{layer:?}");
        assert!(!setup.repository().exists(), "{layer:?}");
    }
    let setup = Setup::new();
    set(
        &setup.home(),
        &setup.workspace(),
        &key(),
        Layer::Global,
        "diagnostics.level",
        json!("debug"),
    )
    .unwrap();
    let written: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(setup.global()).unwrap()).unwrap();
    assert_eq!(written, json!({"diagnostics": {"level": "debug"}}));
}

#[test]
fn set_of_a_repository_only_key_outside_the_repository_layer_is_refused() {
    for layer in [Layer::Global, Layer::Project] {
        let setup = Setup::new();
        let e = set(
            &setup.home(),
            &setup.workspace(),
            &key(),
            layer,
            "repository_extensions",
            json!([{"path": "pkg"}]),
        )
        .unwrap_err();
        assert_eq!(e.code(), ErrorCode::Usage, "{layer:?}");
        assert!(
            e.to_string().contains("`repository_extensions`"),
            "{layer:?}: {e}"
        );
        assert!(
            e.to_string()
                .contains("only a repository's own file may set it"),
            "{layer:?}: {e}"
        );
        assert!(!setup.global().exists(), "{layer:?}");
    }
}

#[test]
fn set_of_an_unknown_key_is_refused_and_writes_nothing() {
    for layer in [Layer::Global, Layer::Project, Layer::Repository] {
        let setup = Setup::new();
        setup.write(&setup.global(), r#"{"model": "a/b"}"#);
        let e = set(
            &setup.home(),
            &setup.workspace(),
            &key(),
            layer,
            "hub.nonexistent",
            json!(8080),
        )
        .unwrap_err();
        assert_eq!(e.code(), ErrorCode::Usage, "{layer:?}");
        assert!(
            e.to_string().contains("`hub.nonexistent`"),
            "{layer:?}: {e}"
        );
        assert!(
            e.to_string().contains("this Fiber does not know it"),
            "{layer:?}: {e}"
        );
        assert_eq!(
            fs::read_to_string(setup.global()).unwrap(),
            r#"{"model": "a/b"}"#,
            "{layer:?}"
        );
        assert!(!setup.project().exists(), "{layer:?}");
        assert!(!setup.repository().exists(), "{layer:?}");
    }
}

/// The retired name for `compaction.tokens` gets no alias: `set` refuses
/// it as it refuses any key this Fiber does not know.
#[test]
fn set_of_the_retired_name_is_refused_and_writes_nothing() {
    for layer in [Layer::Global, Layer::Project, Layer::Repository] {
        let setup = Setup::new();
        setup.write(&setup.global(), r#"{"model": "a/b"}"#);
        let e = set(
            &setup.home(),
            &setup.workspace(),
            &key(),
            layer,
            "handoff.tokens",
            json!(200000),
        )
        .unwrap_err();
        assert_eq!(e.code(), ErrorCode::Usage, "{layer:?}");
        assert!(e.to_string().contains("`handoff.tokens`"), "{layer:?}: {e}");
        assert!(
            e.to_string().contains("this Fiber does not know it"),
            "{layer:?}: {e}"
        );
        assert_eq!(
            fs::read_to_string(setup.global()).unwrap(),
            r#"{"model": "a/b"}"#,
            "{layer:?}"
        );
        assert!(!setup.project().exists(), "{layer:?}");
        assert!(!setup.repository().exists(), "{layer:?}");
    }
}

#[test]
fn set_of_a_repo_settable_key_at_the_repository_layer_is_written() {
    let setup = Setup::new();
    set(
        &setup.home(),
        &setup.workspace(),
        &key(),
        Layer::Repository,
        "compaction.tokens",
        json!(50),
    )
    .unwrap();
    let written: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(setup.repository()).unwrap()).unwrap();
    assert_eq!(written, json!({"compaction": {"tokens": 50}}));
}

#[test]
fn set_of_a_wrongly_typed_value_is_config_invalid_and_writes_nothing() {
    let setup = Setup::new();
    let e = set(
        &setup.home(),
        &setup.workspace(),
        &key(),
        Layer::Project,
        "compaction.tokens",
        json!("many"),
    )
    .unwrap_err();
    assert_eq!(e.code(), ErrorCode::ConfigInvalid);
    assert!(!setup.project().exists());
}

#[test]
fn set_at_the_repository_layer_refuses_a_symlinked_dot_fiber() {
    for linked in [".fiber", ".fiber/config.json"] {
        let setup = Setup::new();
        let target = setup.root().join("elsewhere");
        fs::create_dir_all(&target).unwrap();
        let link = setup.workspace().join(linked);
        if let Some(parent) = link.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let e = set(
            &setup.home(),
            &setup.workspace(),
            &key(),
            Layer::Repository,
            "model",
            json!("a/b"),
        )
        .unwrap_err();
        assert_eq!(e.code(), ErrorCode::ConfigInvalid, "{linked}");
    }
}

#[test]
fn set_into_a_file_holding_invalid_json_leaves_it() {
    let setup = Setup::new();
    setup.write(&setup.global(), "{\"model\": \"a/b\",}");
    let e = set(
        &setup.home(),
        &setup.workspace(),
        &key(),
        Layer::Global,
        "model",
        json!("c/d"),
    )
    .unwrap_err();
    assert_eq!(e.code(), ErrorCode::ConfigInvalid);
    assert_eq!(
        fs::read_to_string(setup.global()).unwrap(),
        "{\"model\": \"a/b\",}"
    );
}

#[test]
fn set_of_a_warm_cap_of_twelve_is_config_invalid_and_eleven_is_written() {
    let setup = Setup::new();
    let e = set(
        &setup.home(),
        &setup.workspace(),
        &key(),
        Layer::Repository,
        "cache.warm_cap",
        json!(12),
    )
    .unwrap_err();
    assert_eq!(e.code(), ErrorCode::ConfigInvalid);
    assert!(!setup.repository().exists());
    for (name, value) in [
        ("cache.warm_cap", json!(11)),
        ("cache.warm_idle", json!(true)),
    ] {
        set(
            &setup.home(),
            &setup.workspace(),
            &key(),
            Layer::Repository,
            name,
            value,
        )
        .unwrap();
    }
    let written: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(setup.repository()).unwrap()).unwrap();
    assert_eq!(
        written,
        json!({"cache": {"warm_cap": 11, "warm_idle": true}})
    );
}

#[test]
fn replace_global_returns_the_value_it_replaced() {
    let setup = Setup::new();
    assert_eq!(
        replace_global(&setup.home(), "hub.port", Some(json!(4040))).unwrap(),
        None
    );
    assert_eq!(
        replace_global(&setup.home(), "hub.port", Some(json!(5050))).unwrap(),
        Some(json!(4040))
    );
    assert_eq!(
        fs::read_to_string(setup.global()).unwrap(),
        "{\n  \"hub\": {\n    \"port\": 5050\n  }\n}\n"
    );
}

#[test]
fn replace_global_with_none_removes_the_key_and_keeps_the_rest() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"model": "a/b", "hub": {"port": 4040, "idle_exit_ms": 5}}"#,
    );
    assert_eq!(
        replace_global(&setup.home(), "hub.port", None).unwrap(),
        Some(json!(4040))
    );
    assert_eq!(
        fs::read_to_string(setup.global()).unwrap(),
        "{\n  \"hub\": {\n    \"idle_exit_ms\": 5\n  },\n  \"model\": \"a/b\"\n}\n"
    );
}

#[test]
fn replace_global_removing_an_absent_key_writes_nothing() {
    let setup = Setup::new();
    assert_eq!(
        replace_global(&setup.home(), "hub.port", None).unwrap(),
        None
    );
    assert!(!setup.global().exists(), "no file was created");
    let text = r#"{"model": "a/b", "hub": {"idle_exit_ms": 5}}"#;
    setup.write(&setup.global(), text);
    assert_eq!(
        replace_global(&setup.home(), "hub.port", None).unwrap(),
        None
    );
    assert_eq!(fs::read_to_string(setup.global()).unwrap(), text);
}

#[test]
fn replace_global_of_the_wrong_type_is_refused_and_writes_nothing() {
    let setup = Setup::new();
    for value in [json!("x"), json!(65536), json!(-1)] {
        let e = replace_global(&setup.home(), "hub.port", Some(value.clone())).unwrap_err();
        assert_eq!(e.code(), ErrorCode::ConfigInvalid, "{value}: {e}");
        assert!(!setup.global().exists(), "{value}");
    }
}

#[test]
fn set_returns_the_file_it_wrote_for_each_layer() {
    let setup = Setup::new();
    for (layer, expected) in [
        (Layer::Global, setup.global()),
        (Layer::Project, setup.project()),
        (Layer::Repository, setup.repository()),
    ] {
        let file = set(
            &setup.home(),
            &setup.workspace(),
            &key(),
            layer,
            "compaction.tokens",
            json!(7),
        )
        .unwrap();
        assert_eq!(file, expected);
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"tokens\": 7"), "{file:?}: {text:?}");
    }
}

#[test]
fn a_refused_set_returns_no_file() {
    let setup = Setup::new();
    let result = set(
        &setup.home(),
        &setup.workspace(),
        &key(),
        Layer::Repository,
        "session.idle_exit_ms",
        json!(60000),
    );
    assert!(result.is_err());
    assert!(!setup.repository().exists());
}

#[test]
fn get_global_reads_only_fiber_homes_file() {
    let setup = Setup::new();
    assert_eq!(get_global(&setup.home(), "hub.port").unwrap(), None);
    setup.write(&setup.project(), r#"{"hub": {"port": 5050}}"#);
    setup.write(&setup.global(), r#"{"model": "a/b"}"#);
    assert_eq!(get_global(&setup.home(), "hub.port").unwrap(), None);
    setup.write(&setup.global(), r#"{"hub": {"port": 4040}}"#);
    assert_eq!(
        get_global(&setup.home(), "hub.port").unwrap(),
        Some(json!(4040))
    );
}

#[test]
fn set_of_a_repository_role_credential_says_a_repository_role_cannot_name_one() {
    let setup = Setup::new();
    let e = set(
        &setup.home(),
        &setup.workspace(),
        &key(),
        Layer::Repository,
        "roles.rev",
        json!({"model": "codex/gpt-6.1-sol", "credential": "z"}),
    )
    .unwrap_err();
    assert!(
        e.to_string()
            .contains("a repository's role cannot name a credential"),
        "{e}"
    );
}

#[test]
fn set_of_a_non_string_role_credential_names_the_credential() {
    let setup = Setup::new();
    setup.write(&setup.global(), r#"{"roles": {"qap": {"model": "a/b"}}}"#);
    for value in [json!(5), json!(["a"]), json!(null)] {
        let e = set(
            &setup.home(),
            &setup.workspace(),
            &key(),
            Layer::Global,
            "roles.qap.credential",
            value.clone(),
        )
        .unwrap_err();
        assert!(
            e.to_string()
                .contains("`roles.qap.credential` must be a string."),
            "{value}: {e}"
        );
    }
}
