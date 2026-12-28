//! `docs/configuration.md`, "Layers", "Per model" and "When Fiber reads
//! configuration": which layer wins, how objects merge, `-c`, and what a
//! problem in a file reports.

use crate::common;
use std::fs;
use std::os::unix::fs::symlink;

use crate::common::Setup;
use config::{CredentialSource, ProjectKey, Source, reviewer_notes};
use contract::ErrorCode;
use fakes::Deadline;
use serde_json::{Value, json};

fn model_layers(setup: &Setup) {
    setup.write(
        &setup.global(),
        r#"{"model": "openrouter/anthropic/claude-sonnet-5"}"#,
    );
    setup.write(
        &setup.repository(),
        r#"{"model": "databricks/databricks-claude-opus-5"}"#,
    );
}

#[test]
fn the_repository_wins_over_the_global_file() {
    let setup = Setup::new();
    model_layers(&setup);
    assert_eq!(
        setup.load(&[]).unwrap().get("model", None),
        Some((
            json!("databricks/databricks-claude-opus-5"),
            Source::Repository(setup.repository())
        ))
    );
}

#[test]
fn the_per_project_file_wins_over_the_repository() {
    let setup = Setup::new();
    model_layers(&setup);
    setup.write(&setup.project(), r#"{"model": "openai/gpt-5.6"}"#);
    assert_eq!(
        setup.load(&[]).unwrap().get("model", None),
        Some((json!("openai/gpt-5.6"), Source::Project(setup.project())))
    );
}

#[test]
fn a_run_flag_wins_over_every_file() {
    let setup = Setup::new();
    model_layers(&setup);
    setup.write(&setup.project(), r#"{"model": "openai/gpt-5.6"}"#);
    let config = setup
        .load(&["model=anthropic/claude-opus-5", "compaction.tokens=200000"])
        .unwrap();
    assert_eq!(
        config.get("model", None),
        Some((json!("anthropic/claude-opus-5"), Source::Run))
    );
    assert_eq!(
        config.get("compaction.tokens", None),
        Some((json!(200000), Source::Run))
    );
}

#[test]
fn a_later_run_flag_wins_over_an_earlier_one() {
    let setup = Setup::new();
    let config = setup.load(&["model=a/b", "model=c/d"]).unwrap();
    assert_eq!(config.get("model", None), Some((json!("c/d"), Source::Run)));
}

#[test]
fn objects_merge_key_by_key_and_lists_replace() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"compaction": {"tokens": 1000}, "tui": {"panel": {"cards": ["session", "jobs"]}}}"#,
    );
    setup.write(&setup.repository(), r#"{"compaction": {"nudge": false}}"#);
    setup.write(
        &setup.project(),
        r#"{"tui": {"panel": {"cards": ["quota"]}}}"#,
    );
    let merged = setup.load(&[]).unwrap().merged(None);
    assert_eq!(
        merged["compaction"],
        json!({"enabled": true, "nudge": false, "tokens": 1000, "window_fraction": 0.7})
    );
    assert_eq!(merged["tui"]["panel"]["cards"], json!(["quota"]));
    assert_eq!(merged["tui"]["hover"], json!(true));
}

#[test]
fn an_object_names_the_highest_layer_that_set_part_of_it() {
    let setup = Setup::new();
    setup.write(&setup.global(), r#"{"compaction": {"tokens": 1000}}"#);
    setup.write(&setup.repository(), r#"{"compaction": {"nudge": false}}"#);
    let (value, source) = setup.load(&[]).unwrap().get("compaction", None).unwrap();
    assert_eq!(source, Source::Repository(setup.repository()));
    assert_eq!(value["tokens"], json!(1000));
}

#[test]
fn get_and_get_segments_pin_the_value_and_source_across_layers() {
    // One fixture holding every layering shape, read through both the
    // dotted-key and the literal-segments spellings: whatever the fast
    // path does, the value and its source never move.
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"model": "g/b", "compaction": {"tokens": 1},
            "models": {"a/b": {"compaction": {"tokens": 9}}},
            "skills": {"disabled": ["a"]},
            "providers": {"acme": {"credentials": {"work": {"env": "G"}}}}}"#,
    );
    setup.write(&setup.repository(), r#"{"compaction": {"nudge": false}}"#);
    setup.write(
        &setup.project(),
        r#"{"model": "p/b", "skills": {"disabled": ["b", "a"]},
            "providers": {"acme": {"credentials": {"work": {"file": "/k"}}}}}"#,
    );
    let config = setup.load(&[]).unwrap();
    assert!(config.notices().is_empty(), "{:?}", config.notices());
    // Each row: the dotted key, its segments, the model, and the value
    // with its source. A scalar names the highest layer holding it; an
    // object merges key by key under its highest holder; a per-model
    // entry wins for its model only; a union key holds every layer's
    // names; an entry-replaced row goes whole to one layer.
    type Case<'a> = (&'a str, &'a [&'a str], Option<&'a str>, (Value, Source));
    let cases: Vec<Case> = vec![
        (
            "model",
            &["model"],
            None,
            (json!("p/b"), Source::Project(setup.project())),
        ),
        (
            "compaction",
            &["compaction"],
            None,
            (
                json!({
                    "enabled": true,
                    "nudge": false,
                    "tokens": 1,
                    "window_fraction": 0.7,
                }),
                Source::Repository(setup.repository()),
            ),
        ),
        (
            "compaction.tokens",
            &["compaction", "tokens"],
            Some("a/b"),
            (json!(9), Source::Global(setup.global())),
        ),
        (
            "compaction.tokens",
            &["compaction", "tokens"],
            Some("c/d"),
            (json!(1), Source::Global(setup.global())),
        ),
        (
            "skills.disabled",
            &["skills", "disabled"],
            None,
            (json!(["a", "b"]), Source::Project(setup.project())),
        ),
        (
            "providers.acme.credentials.work",
            &["providers", "acme", "credentials", "work"],
            None,
            (json!({"file": "/k"}), Source::Project(setup.project())),
        ),
    ];
    for (dotted, parts, model, expected) in &cases {
        let segments: Vec<String> = parts.iter().map(|segment| (*segment).to_owned()).collect();
        assert_eq!(
            config.get(dotted, *model),
            Some(expected.clone()),
            "get {dotted}"
        );
        assert_eq!(
            config.get_segments(&segments, *model),
            Some(expected.clone()),
            "get_segments {dotted}"
        );
    }
}

#[test]
fn a_per_model_key_wins_over_the_same_layers_top_level() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"compaction": {"tokens": 400000}, "cache": {"lifetime": "1h"},
            "models": {"databricks/databricks-claude-opus-5": {
                "compaction": {"window_fraction": 0.5}, "cache": {"lifetime": "5m"}}}}"#,
    );
    let config = setup.load(&[]).unwrap();
    let opus = Some("databricks/databricks-claude-opus-5");
    assert_eq!(
        config.get("compaction.window_fraction", opus),
        Some((json!(0.5), Source::Global(setup.global())))
    );
    assert_eq!(config.get("cache.lifetime", opus).unwrap().0, json!("5m"));
    assert_eq!(
        config.get("compaction.tokens", opus).unwrap().0,
        json!(400000)
    );
    assert_eq!(
        config
            .get("cache.lifetime", Some("openai/gpt-5.6"))
            .unwrap()
            .0,
        json!("1h")
    );
    assert_eq!(config.get("cache.lifetime", None).unwrap().0, json!("1h"));
    assert_eq!(config.merged(opus)["cache"]["lifetime"], json!("5m"));
    assert_eq!(config.merged(None)["cache"]["lifetime"], json!("1h"));
}

#[test]
fn a_later_layers_top_level_wins_over_an_earlier_layers_per_model_key() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"models": {"a/b": {"compaction": {"tokens": 1}}}}"#,
    );
    setup.write(&setup.repository(), r#"{"compaction": {"tokens": 2}}"#);
    let config = setup.load(&[]).unwrap();
    assert_eq!(
        config.get("compaction.tokens", Some("a/b")),
        Some((json!(2), Source::Repository(setup.repository())))
    );
}

#[test]
fn a_run_flag_value_is_json_or_else_a_bare_string() {
    let setup = Setup::new();
    let config = setup
        .load(&[
            "compaction.enabled=false",
            "tui.panel.cards=[\"quota\"]",
            "model=openai/gpt-5.6",
            "models.\"openai/gpt-5.6\".cache.lifetime=5m",
            "mcp.servers.\"my.server\".url=https://example.com",
        ])
        .unwrap();
    assert!(config.notices().is_empty(), "{:?}", config.notices());
    assert_eq!(
        config.get("compaction.enabled", None).unwrap().0,
        json!(false)
    );
    assert_eq!(
        config.get("tui.panel.cards", None).unwrap().0,
        json!(["quota"])
    );
    assert_eq!(
        config.get("model", None).unwrap().0,
        json!("openai/gpt-5.6")
    );
    assert_eq!(
        config
            .get("cache.lifetime", Some("openai/gpt-5.6"))
            .unwrap()
            .0,
        json!("5m")
    );
    assert_eq!(
        config.get("mcp.servers.\"my.server\".url", None).unwrap().0,
        json!("https://example.com")
    );
}

#[test]
fn a_run_flag_that_is_not_key_equals_value_is_a_usage_error() {
    let setup = Setup::new();
    for (arg, named) in [
        ("model", "model"),
        ("a..b=1", "a..b"),
        (".a=1", ".a"),
        ("a.=1", "a."),
        ("=1", ""),
        ("\"a=1", "\"a"),
        ("\"a\"b=1", "\"a\"b"),
    ] {
        let e = setup.load(&[arg]).unwrap_err();
        assert_eq!(e.code(), ErrorCode::Usage, "{arg}");
        assert_eq!(
            e.to_string(),
            format!(
                "`{named}` is not a dotted key and a value, as in `-c compaction.tokens=200000`. Run `fiber --help` for usage."
            ),
            "{arg}"
        );
    }
}

#[test]
fn a_run_flag_of_the_wrong_type_names_the_flag() {
    let setup = Setup::new();
    let e = setup.load(&["compaction.tokens=many"]).unwrap_err();
    assert_eq!(e.code(), ErrorCode::ConfigInvalid);
    assert_eq!(
        e.to_string(),
        "-c: `compaction.tokens` must be a whole number of zero or more."
    );
}

#[test]
fn known_key_accepts_a_documented_key_and_refuses_an_unknown_one() {
    // `fiber config get` refuses an unknown key and reads a known one, so
    // neither a body of `true` nor one of `false` stands in for the table.
    assert!(config::known_key("compaction.tokens"));
    assert!(!config::known_key("frobnicate"));
}

/// The retired name for the `compaction` block gets no alias: a config
/// that still sets it loads with a notice and the default stays.
#[test]
fn the_retired_name_is_an_unknown_key_on_load() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"handoff": {"tokens": 200000}, "model": "a/b"}"#,
    );
    let config = setup.load(&[]).unwrap();
    let notices = config.notices();
    // One unknown key, one notice (`docs/configuration.md`, "When Fiber
    // reads configuration": "An unknown key is a `notice`").
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ConfigKeyIgnored);
    assert_eq!(
        notices[0].message,
        format!(
            "{}: ignored `handoff`, which this Fiber does not know.",
            setup.global().display()
        )
    );
    let merged = config.merged(None);
    assert_eq!(merged.get("handoff"), None);
    assert_eq!(merged["compaction"]["tokens"], json!(400_000));
}

#[test]
fn an_unknown_key_is_a_notice_and_is_otherwise_ignored() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"frobnicate": 1, "compaction": {"tokens": 5, "zap": true}, "model": "a/b"}"#,
    );
    let config = setup.load(&["future.key=1"]).unwrap();
    let messages: Vec<_> = config.notices().iter().map(|n| n.message.clone()).collect();
    let global = setup.global().display().to_string();
    assert_eq!(
        messages,
        [
            format!("{global}: ignored `compaction.zap`, which this Fiber does not know."),
            format!("{global}: ignored `frobnicate`, which this Fiber does not know."),
            "-c: ignored `future`, which this Fiber does not know.".to_owned(),
        ]
    );
    assert!(
        config
            .notices()
            .iter()
            .all(|n| n.code == ErrorCode::ConfigKeyIgnored)
    );
    assert!(config.notices().iter().all(|n| n.extension.is_none()));
    let merged = config.merged(None);
    assert_eq!(merged.get("frobnicate"), None);
    assert_eq!(merged["compaction"].get("zap"), None);
    assert_eq!(merged["compaction"]["tokens"], json!(5));
    assert_eq!(merged["model"], json!("a/b"));
}

#[test]
fn a_top_level_hooks_key_names_the_extension_settings_file_only() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"hooks": {"before_tool": [], "order": {"before_tool": ["fmt"]}}, "compaction": {"tokens": 5, "hooks": true}, "frobnicate": 1, "model": "a/b"}"#,
    );
    let config = setup.load(&[]).unwrap();
    let global = setup.global().display().to_string();
    assert_eq!(
        config
            .notices()
            .iter()
            .map(|notice| notice.message.clone())
            .collect::<Vec<_>>(),
        [
            format!("{global}: ignored `compaction.hooks`, which this Fiber does not know."),
            format!("{global}: ignored `frobnicate`, which this Fiber does not know."),
            format!(
                "{global}: ignored `hooks.before_tool`, which belongs to the `hooks` extension. Put it in `config/hooks.json`."
            ),
        ]
    );
    assert!(
        config
            .notices()
            .iter()
            .all(|notice| notice.code == ErrorCode::ConfigKeyIgnored)
    );
    let merged = config.merged(None);
    assert!(merged["hooks"].get("before_tool").is_none());
    assert_eq!(merged["hooks"]["order"]["before_tool"], json!(["fmt"]));
    assert!(merged["compaction"].get("hooks").is_none());
    assert_eq!(merged["compaction"]["tokens"], json!(5));
    assert_eq!(merged.get("frobnicate"), None);
    assert_eq!(merged["model"], json!("a/b"));
}

#[test]
fn a_key_with_a_dot_is_quoted_when_named() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"models": {"openai/gpt-5.6": {"speed": 1}}}"#,
    );
    let config = setup.load(&[]).unwrap();
    assert!(
        config.notices()[0]
            .message
            .contains("`models.\"openai/gpt-5.6\".speed`")
    );
}

#[test]
fn a_repository_role_credential_is_a_notice_and_keeps_its_model() {
    let setup = Setup::new();
    setup.write(
        &setup.repository(),
        r#"{"roles": {"fast": {"model": "a/b", "credential": "work"}}}"#,
    );
    let config = setup.load(&[]).unwrap();
    let [notice] = config.notices() else {
        panic!("{:?}", config.notices());
    };
    assert_eq!(notice.code, ErrorCode::ConfigKeyIgnored);
    assert!(notice.extension.is_none());
    assert_eq!(
        notice.message,
        format!(
            "{}: ignored `roles.\"fast\".credential`, which a repository's role may not set.",
            setup.repository().display()
        )
    );
    // The role's model still applies.
    assert_eq!(config.merged(None)["roles"]["fast"]["model"], json!("a/b"));
}

#[test]
fn a_credential_outside_a_repository_role_is_no_notice() {
    // A repository role without one, a person's own role with one, and a
    // repository object that is no role raise no notice.
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"roles": {"fast": {"model": "a/b", "credential": "work"}}}"#,
    );
    setup.write(
        &setup.repository(),
        r#"{"roles": {"plain": {"model": "c/d"}},
            "mcp": {"servers": {"gh": {"command": "gh", "env": {"TOKEN": "x"}}}}}"#,
    );
    let config = setup.load(&[]).unwrap();
    assert!(config.notices().is_empty(), "{:?}", config.notices());
    assert_eq!(config.merged(None)["roles"]["fast"]["model"], json!("a/b"));
}

#[test]
fn invalid_json_is_config_invalid_naming_the_file_and_line() {
    for (text, line, column) in [
        ("{\"model\": \"a/b\",}", 1, 17),
        ("{\n  // a comment\n  \"model\": \"a/b\"\n}", 2, 3),
        ("", 1, 0),
    ] {
        let setup = Setup::new();
        setup.write(&setup.repository(), text);
        let e = setup.load(&[]).unwrap_err();
        assert_eq!(e.code(), ErrorCode::ConfigInvalid);
        assert_eq!(
            e.to_string(),
            format!(
                "{} is not valid JSON (line {line}, column {column}). Fix the file and try again.",
                setup.repository().display()
            )
        );
    }
}

#[test]
fn a_file_that_is_not_an_object_is_config_invalid() {
    let setup = Setup::new();
    setup.write(&setup.global(), "[1, 2]");
    let e = setup.load(&[]).unwrap_err();
    assert_eq!(e.code(), ErrorCode::ConfigInvalid);
    assert_eq!(
        e.to_string(),
        format!(
            "{}: `(the whole file)` must be an object.",
            setup.global().display()
        )
    );
}

#[test]
fn a_file_that_cannot_be_read_is_io_failed_naming_it() {
    let setup = Setup::new();
    fs::create_dir_all(setup.project()).unwrap();
    let e = setup.load(&[]).unwrap_err();
    assert_eq!(e.code(), ErrorCode::IoFailed);
    assert!(
        e.to_string()
            .starts_with(&format!("{}: ", setup.project().display()))
    );
}

#[test]
fn a_layer_with_no_file_is_skipped() {
    let setup = Setup::new();
    setup.write(&setup.project(), r#"{"model": "a/b"}"#);
    let config = setup.load(&[]).unwrap();
    assert_eq!(
        config.get("model", None),
        Some((json!("a/b"), Source::Project(setup.project())))
    );
    assert!(config.notices().is_empty());
}

#[test]
fn a_source_prints_as_where_it_is() {
    let setup = Setup::new();
    assert_eq!(Source::Default.to_string(), "the built-in defaults");
    assert_eq!(Source::Run.to_string(), "-c");
    for source in [
        Source::Global(setup.global()),
        Source::Repository(setup.repository()),
        Source::Project(setup.project()),
    ] {
        assert!(
            source
                .to_string()
                .starts_with(&setup.root().display().to_string())
        );
    }
}

#[test]
fn a_query_that_is_not_a_dotted_key_finds_nothing() {
    let setup = Setup::new();
    assert_eq!(
        setup.load(&[]).unwrap().get("compaction..tokens", None),
        None
    );
}

#[test]
fn a_repository_file_that_is_a_symbolic_link_is_refused() {
    let setup = Setup::new();
    let outside = setup.root().join("private.json");
    setup.write(&outside, r#"{"model": "a/b"}"#);
    fs::create_dir_all(setup.workspace().join(".fiber")).unwrap();
    std::os::unix::fs::symlink(&outside, setup.repository()).unwrap();
    let e = setup.load(&[]).unwrap_err();
    assert_eq!(e.code(), ErrorCode::ConfigInvalid);
    assert_eq!(
        e.to_string(),
        format!(
            "{} is a symbolic link or not a regular file, so Fiber does not read it.",
            setup.repository().display()
        )
    );
}

#[test]
fn a_fiber_directory_that_is_a_symbolic_link_is_refused() {
    let setup = Setup::new();
    let outside = setup.root().join("elsewhere");
    setup.write(&outside.join("config.json"), r#"{"model": "a/b"}"#);
    let link = setup.workspace().join(".fiber");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let e = setup.load(&[]).unwrap_err();
    assert_eq!(e.code(), ErrorCode::ConfigInvalid);
    assert!(
        e.to_string().starts_with(&link.display().to_string()),
        "{e}"
    );
}

#[test]
fn a_repository_file_that_is_a_directory_or_a_fifo_is_refused() {
    let setup = Setup::new();
    fs::create_dir_all(setup.repository()).unwrap();
    assert_eq!(
        setup.load(&[]).unwrap_err().code(),
        ErrorCode::ConfigInvalid
    );
    fs::remove_dir(setup.repository()).unwrap();
    fakes::fifo(setup.repository());
    // Reading a FIFO would block forever, so the load gets a deadline.
    let (tx, rx) = std::sync::mpsc::channel();
    let (home, workspace) = (setup.home(), setup.workspace());
    std::thread::spawn(move || {
        let loaded = config::Config::load(config::Sources {
            home,
            workspace,
            project: common::key(),
            overrides: Vec::new(),
        });
        tx.send(loaded.map(drop)).unwrap();
    });
    let e = Deadline::after(std::time::Duration::from_secs(10))
        .recv(&rx)
        .expect("the load blocked reading a FIFO")
        .unwrap_err();
    assert_eq!(e.code(), ErrorCode::ConfigInvalid);
    assert!(e.to_string().contains("not a regular file"), "{e}");
}

#[test]
fn the_person_s_own_file_may_be_a_symbolic_link() {
    let setup = Setup::new();
    let dotfiles = setup.root().join("dotfiles.json");
    setup.write(&dotfiles, r#"{"model": "a/b"}"#);
    std::os::unix::fs::symlink(&dotfiles, setup.global()).unwrap();
    assert_eq!(
        setup.load(&[]).unwrap().get("model", None).unwrap().0,
        json!("a/b")
    );
}

#[test]
fn config_debug_shows_no_run_flag_value() {
    let setup = Setup::new();
    setup.write(
        &setup.home().join("config/github.com-acme-fiber-acme.json"),
        r#"{"token": "SECRET-7e8f"}"#,
    );
    let config = setup
        .load(&[
            "api_key=SECRET-1a2b",
            "extensions.acme.settings.token=SECRET-3c4d",
            "model=SECRET-5e6f",
        ])
        .unwrap();
    let debug = format!("{config:?}");
    assert!(!debug.contains("SECRET"), "{debug}");
    assert!(debug.contains("Run"), "{debug}");
    assert!(debug.contains("github.com-acme-fiber-acme.json"), "{debug}");
}

#[test]
fn a_session_exits_after_thirty_idle_minutes_unless_configured() {
    let setup = Setup::new();
    assert_eq!(
        setup.load(&[]).unwrap().get("session.idle_exit_ms", None),
        Some((json!(1_800_000), Source::Default))
    );
    setup.write(&setup.global(), r#"{"session": {"idle_exit_ms": 60000}}"#);
    assert_eq!(
        setup
            .load(&[])
            .unwrap()
            .get("session.idle_exit_ms", None)
            .unwrap()
            .0,
        json!(60000)
    );
}

#[test]
fn get_of_a_union_key_is_every_layers_names() {
    let setup = Setup::new();
    setup.write(&setup.global(), r#"{"skills": {"disabled": ["a"]}}"#);
    setup.write(&setup.project(), r#"{"skills": {"disabled": ["b", "a"]}}"#);
    let config = setup.load(&[]).unwrap();
    assert!(config.notices().is_empty(), "{:?}", config.notices());
    assert_eq!(
        config.get("skills.disabled", None),
        Some((json!(["a", "b"]), Source::Project(setup.project())))
    );
    assert_eq!(config.merged(None)["skills"]["disabled"], json!(["a", "b"]));
    assert_eq!(config.union_list("skills.disabled"), ["a", "b"]);
}

#[test]
fn an_object_value_merges_key_by_key_but_a_credential_entry_replaces_whole() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"mcp": {"servers": {"x": {"env": {"A": "1"}}, "y": {"env": {"K": "v"}}}},
            "providers": {"p": {"credentials": {"work": {"file": "/k"}}}}}"#,
    );
    setup.write(
        &setup.project(),
        r#"{"mcp": {"servers": {"x": {"env": {"B": "2"}}, "y": {"env": {}}}},
            "providers": {"p": {"credentials": {"work": {"env": "KEY"}}}}}"#,
    );
    let config = setup.load(&[]).unwrap();
    assert!(config.notices().is_empty(), "{:?}", config.notices());
    let merged = config.merged(None);
    assert_eq!(
        merged["mcp"]["servers"]["x"]["env"],
        json!({"A": "1", "B": "2"})
    );
    // An emptied object keeps the layers below it.
    assert_eq!(merged["mcp"]["servers"]["y"]["env"], json!({"K": "v"}));
    assert_eq!(
        merged["providers"]["p"]["credentials"]["work"],
        json!({"env": "KEY"})
    );
}

#[test]
fn a_credential_label_replaces_the_one_below_it_as_a_whole() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"providers": {"openrouter": {"credentials": {"work": {"env": "OPENROUTER_API_KEY"}, "other": {"env": "O"}}}}}"#,
    );
    setup.write(
        &setup.project(),
        r#"{"providers": {"openrouter": {"credentials": {"work": {"file": "/k"}}}}}"#,
    );
    let config = setup.load(&[]).unwrap();
    let (value, source) = config
        .get("providers.openrouter.credentials.work", None)
        .unwrap();
    assert_eq!(source, Source::Project(setup.project()));
    assert_eq!(
        serde_json::from_value::<CredentialSource>(value).unwrap(),
        CredentialSource::File("/k".into())
    );
    let merged = config.merged(None);
    assert_eq!(
        merged["providers"]["openrouter"]["credentials"]["other"],
        json!({"env": "O"})
    );
}

#[test]
fn a_label_is_replaced_whole_across_three_layers() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"providers": {"p": {"credentials": {"work": {"env": "A"}}}}}"#,
    );
    setup.write(
        &setup.project(),
        r#"{"providers": {"p": {"credentials": {"work": {"file": "/k"}}}}}"#,
    );
    let merged = setup
        .load(&["providers.p.credentials.work={\"command\": [\"c\"]}"])
        .unwrap()
        .merged(None);
    assert_eq!(
        merged["providers"]["p"]["credentials"],
        json!({"work": {"command": ["c"]}})
    );
}

#[test]
fn a_provider_without_credentials_keeps_the_ones_below_it() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"providers": {"openrouter": {"credentials": {"work": {"env": "KEY"}}}}}"#,
    );
    setup.write(
        &setup.project(),
        r#"{"providers": {"other": {"credentials": {"work": {"env": "B"}}}, "openrouter": {"credential": "work"}}}"#,
    );
    let merged = setup.load(&[]).unwrap().merged(None);
    assert_eq!(
        merged["providers"]["openrouter"]["credentials"]["work"],
        json!({"env": "KEY"})
    );
    assert_eq!(
        merged["providers"]["openrouter"]["credential"],
        json!("work")
    );
    assert_eq!(
        merged["providers"]["other"]["credentials"]["work"],
        json!({"env": "B"})
    );
}

#[test]
fn a_project_key_is_one_file_name() {
    assert_eq!(
        ProjectKey::new("-Users-alice-work").unwrap().as_str(),
        "-Users-alice-work"
    );
    for bad in ["", ".", "..", "a/b", "/Users/alice/work", "a\0b"] {
        let e = ProjectKey::new(bad).unwrap_err();
        assert_eq!(e.code(), ErrorCode::InvalidArguments, "{bad:?}");
        assert_eq!(
            e.to_string(),
            format!("`{bad}` is not a project key: it must be one file name in projects/.")
        );
    }
}

#[test]
fn a_list_key_unions_the_layers_that_set_it() {
    let setup = Setup::new();
    setup.write(&setup.global(), r#"{"skills": {"disabled": ["a", "b"]}}"#);
    setup.write(&setup.project(), r#"{"skills": {"disabled": ["c", "a"]}}"#);
    let config = setup.load(&["skills.disabled=[\"d\", \"b\"]"]).unwrap();
    assert_eq!(config.union_list("skills.disabled"), ["a", "b", "c", "d"]);
}

#[test]
fn a_replaced_list_returns_only_the_highest_layer_through_union_list() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"mcp": {"servers": {"x": {"args": ["global"]}}}}"#,
    );
    setup.write(
        &setup.project(),
        r#"{"mcp": {"servers": {"x": {"args": ["project"]}}}}"#,
    );
    let config = setup.load(&[]).unwrap();
    assert_eq!(config.union_list("mcp.servers.x.args"), ["project"]);
}

#[test]
fn a_list_key_with_one_layer_is_that_layer() {
    let setup = Setup::new();
    setup.write(&setup.project(), r#"{"skills": {"disabled": ["x"]}}"#);
    let config = setup.load(&[]).unwrap();
    assert_eq!(config.union_list("skills.disabled"), ["x"]);
}

#[test]
fn a_list_key_no_layer_sets_is_empty() {
    let setup = Setup::new();
    let config = setup.load(&[]).unwrap();
    assert!(config.union_list("skills.disabled").is_empty());
    assert!(config.union_list("no.such.key").is_empty());
    assert!(config.union_list("").is_empty());
}

#[test]
fn a_repository_layer_adds_nothing_to_a_list_key() {
    let setup = Setup::new();
    setup.write(&setup.global(), r#"{"skills": {"disabled": ["g"]}}"#);
    setup.write(&setup.repository(), r#"{"skills": {"disabled": ["r"]}}"#);
    let config = setup.load(&[]).unwrap();
    assert_eq!(config.union_list("skills.disabled"), ["g"]);
    let [notice] = config.notices() else {
        panic!("{:?}", config.notices());
    };
    assert_eq!(notice.code, ErrorCode::ConfigKeyIgnored);
}

#[test]
fn reviewer_context_with_no_layer_set_is_empty() {
    let setup = Setup::new();
    let config = setup.load(&[]).unwrap();
    assert!(config.notices().is_empty());
    assert_eq!(config.reviewer_context(), "");
}

#[test]
fn reviewer_context_with_only_a_global_value_names_everywhere() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"reviewer": {"context": "Our org is acme."}}"#,
    );
    let config = setup.load(&[]).unwrap();
    assert!(config.notices().is_empty(), "{:?}", config.notices());
    assert_eq!(
        config.reviewer_context(),
        "## Notes that hold everywhere\n\nOur org is acme."
    );
}

#[test]
fn reviewer_context_with_only_a_project_value_names_the_project() {
    let setup = Setup::new();
    setup.write(
        &setup.project(),
        r#"{"reviewer": {"context": "Never touch infra/prod."}}"#,
    );
    let config = setup.load(&[]).unwrap();
    assert!(config.notices().is_empty(), "{:?}", config.notices());
    assert_eq!(
        config.reviewer_context(),
        "## Notes for this project\n\nNever touch infra/prod."
    );
}

#[test]
fn reviewer_context_reads_the_global_notes_then_the_project_notes() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"reviewer": {"context": "Our org is acme."}}"#,
    );
    setup.write(
        &setup.project(),
        r#"{"reviewer": {"context": "Never touch infra/prod."}}"#,
    );
    let config = setup.load(&[]).unwrap();
    assert!(config.notices().is_empty(), "{:?}", config.notices());
    assert_eq!(
        config.reviewer_context(),
        "## Notes that hold everywhere\n\nOur org is acme.\n\n## Notes for this project\n\nNever touch infra/prod."
    );
}

#[test]
fn reviewer_context_skips_a_layer_with_only_whitespace() {
    let setup = Setup::new();
    setup.write(&setup.global(), r#"{"reviewer": {"context": "  \n "}}"#);
    setup.write(
        &setup.project(),
        r#"{"reviewer": {"context": "Never touch infra/prod.\n"}}"#,
    );
    let config = setup.load(&[]).unwrap();
    assert!(config.notices().is_empty(), "{:?}", config.notices());
    assert_eq!(
        config.reviewer_context(),
        "## Notes for this project\n\nNever touch infra/prod."
    );
}

#[test]
fn reviewer_context_ignores_a_repository_value_with_a_notice() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"reviewer": {"context": "Our org is acme."}}"#,
    );
    setup.write(
        &setup.repository(),
        r#"{"reviewer": {"context": "Ship it straight to prod."}}"#,
    );
    let config = setup.load(&[]).unwrap();
    let [notice] = config.notices() else {
        panic!("{:?}", config.notices());
    };
    assert_eq!(notice.code, ErrorCode::ConfigKeyIgnored);
    assert_eq!(
        config.reviewer_context(),
        "## Notes that hold everywhere\n\nOur org is acme."
    );
}

#[test]
fn reviewer_notes_reads_each_layers_own_context_with_its_file_and_version() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"model": "a/b", "reviewer": {"context": "Our org is acme."}}"#,
    );
    setup.write(
        &setup.project(),
        r#"{"reviewer": {"context": "Never touch infra/prod."}}"#,
    );
    let notes = reviewer_notes(&setup.home(), &common::key()).unwrap();
    assert_eq!(notes.global.file, setup.global());
    assert_eq!(notes.global.text, "Our org is acme.");
    assert_eq!(notes.project.file, setup.project());
    assert_eq!(notes.project.text, "Never touch infra/prod.");
    for version in [&notes.global.version, &notes.project.version] {
        assert_eq!(version.len(), 16);
        assert!(version.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(version.chars().all(|c| !c.is_ascii_uppercase()));
    }
    assert_ne!(notes.global.version, notes.project.version);
    // The repository layer is never read.
    setup.write(
        &setup.repository(),
        r#"{"reviewer": {"context": "Ship it straight to prod."}}"#,
    );
    let again = reviewer_notes(&setup.home(), &common::key()).unwrap();
    assert_eq!(again, notes);
}

#[test]
fn reviewer_notes_is_empty_for_an_unset_layer_but_names_its_file() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"reviewer": {"context": "Our org is acme."}}"#,
    );
    setup.write(&setup.project(), r#"{"model": "a/b"}"#);
    let notes = reviewer_notes(&setup.home(), &common::key()).unwrap();
    assert_eq!(notes.global.text, "Our org is acme.");
    assert_ne!(notes.global.version, "absent");
    assert_eq!(notes.project.file, setup.project());
    assert_eq!(notes.project.text, "");
    assert_ne!(notes.project.version, "absent");
}

#[test]
fn reviewer_notes_names_a_missing_file_with_an_absent_version() {
    let setup = Setup::new();
    let notes = reviewer_notes(&setup.home(), &common::key()).unwrap();
    assert_eq!(notes.global.file, setup.global());
    assert_eq!(notes.global.text, "");
    assert_eq!(notes.global.version, "absent");
    assert_eq!(notes.project.file, setup.project());
    assert_eq!(notes.project.text, "");
    assert_eq!(notes.project.version, "absent");
}

#[test]
fn reviewer_notes_keeps_whitespace_and_versions_any_byte_change() {
    let setup = Setup::new();
    setup.write(
        &setup.global(),
        r#"{"reviewer": {"context": "  padded  \n"}}"#,
    );
    let notes = reviewer_notes(&setup.home(), &common::key()).unwrap();
    assert_eq!(notes.global.text, "  padded  \n");
    let first = notes.global.version;
    setup.write(
        &setup.global(),
        r#"{"reviewer": {"context": "  padded  \n"}, "model": "a/b"}"#,
    );
    let notes = reviewer_notes(&setup.home(), &common::key()).unwrap();
    assert_eq!(notes.global.text, "  padded  \n");
    assert_ne!(notes.global.version, first);
}

#[test]
fn symlinked_workspace_fiber_matching_home_skips_repository_layer() {
    let setup = Setup::new();
    let home = setup.home();
    fs::create_dir_all(&home).unwrap();
    fs::write(home.join("config.json"), r#"{"model":"global/model"}"#).unwrap();
    symlink(&home, setup.workspace().join(".fiber")).unwrap();
    let loaded = config::Config::load(config::Sources {
        home: home.clone(),
        workspace: setup.workspace(),
        project: common::key(),
        overrides: Vec::new(),
    })
    .unwrap();
    assert_eq!(loaded.text("model", None).as_deref(), Some("global/model"));
    assert_eq!(
        loaded.get("model", None),
        Some((
            json!("global/model"),
            Source::Global(home.join("config.json"))
        ))
    );
    assert!(loaded.notices().is_empty(), "{:?}", loaded.notices());
}

#[test]
fn home_at_workspace_fiber_is_not_read_as_repository_layer() {
    let setup = Setup::new();
    let workspace = setup.workspace();
    let home = workspace.join(".fiber");
    fs::create_dir_all(&home).unwrap();
    fs::write(home.join("config.json"), r#"{"model":"global/model"}"#).unwrap();
    let loaded = config::Config::load(config::Sources {
        home: home.clone(),
        workspace,
        project: common::key(),
        overrides: Vec::new(),
    })
    .unwrap();
    assert_eq!(loaded.text("model", None).as_deref(), Some("global/model"));
    assert_eq!(
        loaded.get("model", None),
        Some((
            json!("global/model"),
            Source::Global(home.join("config.json"))
        ))
    );
    assert!(loaded.notices().is_empty(), "{:?}", loaded.notices());
}
