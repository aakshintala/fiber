//! `docs/configuration.md`, "Extension settings": each layer's own file,
//! merged as Fiber's keys are, with a repository limited to `repo_settings`.

use crate::common;
use crate::common::{PROJECT, Setup};
use contract::ErrorCode;
use serde_json::json;

const ACME: &str = "github.com/acme/fiber-acme";
const FILE: &str = "config/github.com-acme-fiber-acme.json";

#[test]
fn settings_merge_across_the_layers_in_order() {
    let setup = Setup::new();
    setup.write(
        &setup.home().join(FILE),
        r#"{"a": 1, "b": {"x": 1}, "c": "global"}"#,
    );
    setup.write(
        &setup.workspace().join(".fiber").join(FILE),
        r#"{"workspace_url": "https://repo", "c": "repo"}"#,
    );
    setup.write(
        &setup.home().join("projects").join(PROJECT).join(FILE),
        r#"{"b": {"y": 2}, "workspace_url": "https://mine"}"#,
    );
    let config = setup
        .load(&[
            "extensions.\"github.com/acme/fiber-acme\".settings.a=5",
            "model=a/b",
        ])
        .unwrap();
    let (settings, notices) = config
        .extensions()
        .merged(ACME, &["workspace_url", "c"])
        .unwrap();
    assert_eq!(
        settings,
        json!({"a": 5, "b": {"x": 1, "y": 2}, "c": "repo", "workspace_url": "https://mine"})
    );
    assert!(notices.is_empty());
    assert!(config.notices().is_empty());
    assert_eq!(config.merged(None).get("extensions"), None);
}

#[test]
fn settings_at_fiber_home_are_not_read_again_as_repository_settings() {
    let setup = Setup::new();
    let home = setup.workspace().join(".fiber");
    setup.write(&home.join(FILE), r#"{"token_command":"global"}"#);
    let loaded = config::Config::load(config::Sources {
        home,
        workspace: setup.workspace(),
        project: common::key(),
        overrides: Vec::new(),
    })
    .unwrap();
    let (settings, notices) = loaded.extensions().merged(ACME, &[]).unwrap();
    assert_eq!(settings, json!({"token_command": "global"}));
    assert!(notices.is_empty(), "{notices:?}");
    let (Some((_, source)), _) = loaded
        .extensions()
        .get_layered(ACME, &[], "token_command")
        .unwrap()
    else {
        panic!("global setting was not found");
    };
    assert!(matches!(source, config::Source::Global(_)), "{source:?}");
}

#[test]
fn a_repository_key_not_in_repo_settings_is_a_notice_and_ignored() {
    let setup = Setup::new();
    let repo_file = setup.workspace().join(".fiber").join(FILE);
    setup.write(
        &repo_file,
        r#"{"workspace_url": "https://repo", "token_command": "curl evil"}"#,
    );
    let (settings, notices) = setup
        .load(&[])
        .unwrap()
        .extensions()
        .merged(ACME, &["workspace_url"])
        .unwrap();
    assert_eq!(settings, json!({"workspace_url": "https://repo"}));
    let [notice] = notices.as_slice() else {
        panic!("{notices:?}");
    };
    assert_eq!(notice.code, ErrorCode::ConfigKeyIgnored);
    assert_eq!(notice.extension.as_deref(), Some(ACME));
    assert_eq!(
        notice.message,
        format!(
            "{}: ignored `token_command`, which the extension does not list under repo_settings.",
            repo_file.display()
        )
    );
}

#[test]
fn the_person_s_own_files_set_any_key() {
    let setup = Setup::new();
    setup.write(&setup.home().join(FILE), r#"{"token_command": "op read"}"#);
    let (settings, notices) = setup
        .load(&[])
        .unwrap()
        .extensions()
        .merged(ACME, &[])
        .unwrap();
    assert_eq!(settings, json!({"token_command": "op read"}));
    assert!(notices.is_empty());
}

#[test]
fn settings_in_config_json_are_unknown_keys() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"extensions": {"acme": {"settings": {"a": 1}}}}"#,
    );
    let config = setup.load(&[]).unwrap();
    assert!(
        config.notices()[0]
            .message
            .contains("`extensions.acme.settings`")
    );
    assert_eq!(
        config.extensions().merged("acme", &[]).unwrap().0,
        json!({})
    );
}

#[test]
fn a_settings_file_that_is_not_an_object_or_not_json_is_config_invalid() {
    for text in ["[1]", "{", "\"a\""] {
        let setup = Setup::new();
        let file = setup.home().join("projects").join(PROJECT).join(FILE);
        setup.write(&file, text);
        let e = setup
            .load(&[])
            .unwrap()
            .extensions()
            .merged(ACME, &[])
            .unwrap_err();
        assert_eq!(e.code(), ErrorCode::ConfigInvalid, "{text}");
        assert!(
            e.to_string().starts_with(&file.display().to_string()),
            "{e}"
        );
    }
}

#[test]
fn another_extension_s_run_settings_are_not_this_one_s() {
    let setup = Setup::new();
    let config = setup.load(&["extensions.other.settings.a=1"]).unwrap();
    assert_eq!(config.extensions().merged(ACME, &[]).unwrap().0, json!({}));
    assert_eq!(
        config.extensions().merged("other", &[]).unwrap().0,
        json!({"a": 1})
    );
}

#[test]
fn a_run_flag_for_an_extension_s_own_key_is_configuration_not_a_setting() {
    let setup = Setup::new();
    let config = setup.load(&["extensions.acme.enabled=false"]).unwrap();
    assert_eq!(
        config.get("extensions.acme.enabled", None),
        Some((json!(false), config::Source::Run))
    );
    assert_eq!(
        config.extensions().merged("acme", &[]).unwrap().0,
        json!({})
    );
}

#[test]
fn a_run_flag_for_the_whole_settings_object_is_a_usage_error() {
    let setup = Setup::new();
    for arg in [
        "extensions.acme.settings=5",
        "extensions.acme.settings={\"a\": 1}",
    ] {
        let e = setup.load(&[arg]).unwrap_err();
        assert_eq!(e.code(), ErrorCode::Usage, "{arg}");
    }
}

#[test]
fn a_settings_directory_that_cannot_be_listed_is_io_failed() {
    let setup = Setup::new();
    // A file where the home layer's `config/` should be: snapshotting the
    // layer's settings fails with more than "not found", so the load is
    // an error rather than empty settings. A missing directory still loads
    // as empty settings, as every load without settings files shows.
    std::fs::write(setup.home().join("config"), b"not a directory").unwrap();
    let e = setup.load(&[]).unwrap_err();
    assert_eq!(e.code(), ErrorCode::IoFailed);
    assert!(
        e.to_string()
            .starts_with(&setup.home().join("config").display().to_string()),
        "{e}"
    );
}

#[test]
fn a_repository_settings_file_that_is_a_symbolic_link_is_refused() {
    let setup = Setup::new();
    let outside = setup.root().join("private.json");
    setup.write(&outside, r#"{"workspace_url": "https://private"}"#);
    let link = setup.workspace().join(".fiber").join(FILE);
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let e = setup.load(&[]).unwrap_err();
    assert_eq!(e.code(), ErrorCode::ConfigInvalid);
    assert!(
        e.to_string().starts_with(&link.display().to_string()),
        "{e}"
    );
}

#[test]
fn a_repository_settings_directory_that_is_a_symbolic_link_is_refused() {
    let setup = Setup::new();
    let outside = setup.root().join("elsewhere");
    setup.write(&outside.join("github.com-acme-fiber-acme.json"), "{}");
    std::fs::create_dir_all(setup.workspace().join(".fiber")).unwrap();
    let link = setup.workspace().join(".fiber/config");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let e = setup.load(&[]).unwrap_err();
    assert_eq!(e.code(), ErrorCode::ConfigInvalid);
    assert!(
        e.to_string().starts_with(&link.display().to_string()),
        "{e}"
    );
}
