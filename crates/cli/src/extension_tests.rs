//! `fiber extension install`, `update`, `remove` and `list` against a
//! temporary Fiber home, with extension sources built by hand: what each
//! command writes, the exit code it gives, and the directories it leaves.

#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "test code; a failure is the test's"
)]

use std::fs;
use std::io::{self, BufRead, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use contract::ErrorCode;
use extensions::{Origin, Request};
use fakes::Deadline;
use fakes::ustar::{archive, gzip, header, sha256 as sha};

use crate::update::{Channel, ReleaseBases};

use super::{
    ExtensionUpdateContext, Io, first_party_archive_extension, install, list, remove, update_all,
};
use crate::CliError;

#[test]
fn update_all_names_a_moved_unrequested_dependency_once_and_continues() {
    fakes::within(
        "CLI moved dependency",
        Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
        || {
            let setup = Setup::new();
            let repo = fakes::git::repo("cli-moved-dependency");
            let dep = "example.com/acme/dep";
            write_file(
                &repo.path().join("extension.json"),
                &manifest(dep).to_string(),
            );
            fakes::git::git(repo.path(), &["add", "."]);
            fakes::git::git(repo.path(), &["commit", "-qm", "original"]);
            fakes::git::git(repo.path(), &["tag", "v1.0.0"]);
            let original = fakes::git::git(repo.path(), &["rev-parse", "HEAD"]);
            let path = repo.path().to_owned();
            let origin = Origin::new("git", move |_| format!("file://{}", path.display()));
            for name in ["a-root", "z-root"] {
                let mut root = manifest(name);
                root["depends"] = serde_json::json!({dep:"1.0"});
                let source = setup.source(name, &root, &[]);
                assert_eq!(
                    run_install(
                        &setup.home(),
                        Request::Path(source),
                        &origin,
                        false,
                        &mut Unread
                    )
                    .1
                    .unwrap(),
                    0
                );
            }
            write_file(&repo.path().join("code"), "moved");
            fakes::git::git(repo.path(), &["add", "."]);
            fakes::git::git(repo.path(), &["commit", "-qm", "moved"]);
            fakes::git::git(repo.path(), &["tag", "-f", "v1.0.0"]);
            let candidate = fakes::git::git(repo.path(), &["rev-parse", "HEAD"]);
            let (text, result) = run_update_all(&setup.home(), &origin, false, &mut Unread);
            assert_eq!(result.unwrap(), 0);
            assert_eq!(text.matches("tag moved").count(), 1);
            for expected in [
                dep,
                &original,
                &candidate,
                "fiber: installed a-root",
                "fiber: installed z-root",
            ] {
                assert!(text.contains(expected), "{text}");
            }
            assert!(!text.contains("fiber: installed example.com/acme/dep"));
            let listing = extensions::list(&setup.home(), &fakes::clock::SystemClock).unwrap();
            assert!(
                !listing
                    .installed
                    .iter()
                    .find(|item| item.name == dep)
                    .unwrap()
                    .requested
            );
        },
    );
}

#[test]
fn moved_tags_are_reported_once_without_claiming_to_install_them() {
    fakes::within(
        "moved tag CLI",
        Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
        || {
            for request in [
                Request::Update("example.com/acme/ext".into()),
                Request::UpdateAll("example.com/acme/ext".into()),
                Request::Install("example.com/acme/ext".into()),
            ] {
                let setup = Setup::new();
                let repo = fakes::git::repo("cli-moved-tag");
                let name = "example.com/acme/ext";
                write_file(
                    &repo.path().join("extension.json"),
                    &manifest(name).to_string(),
                );
                fakes::git::git(repo.path(), &["add", "."]);
                fakes::git::git(repo.path(), &["commit", "-qm", "original"]);
                fakes::git::git(repo.path(), &["tag", "v1.0.0"]);
                let original = fakes::git::git(repo.path(), &["rev-parse", "HEAD"]);
                let path = repo.path().to_owned();
                let origin = Origin::new("git", move |_| format!("file://{}", path.display()));
                assert_eq!(
                    run_install(
                        &setup.home(),
                        Request::Install(name.into()),
                        &origin,
                        false,
                        &mut Unread
                    )
                    .1
                    .unwrap(),
                    0
                );
                write_file(&repo.path().join("code"), "moved");
                fakes::git::git(repo.path(), &["add", "."]);
                fakes::git::git(repo.path(), &["commit", "-qm", "moved"]);
                fakes::git::git(repo.path(), &["tag", "-f", "v1.0.0"]);
                let candidate = fakes::git::git(repo.path(), &["rev-parse", "HEAD"]);
                let (text, result) = if matches!(request, Request::UpdateAll(_)) {
                    run_update_all(&setup.home(), &origin, true, &mut Unread)
                } else {
                    run_install(&setup.home(), request, &origin, true, &mut Unread)
                };
                assert_eq!(result.unwrap(), 0);
                assert_eq!(text.matches("tag moved").count(), 1);
                for expected in [name, &original, &candidate, "keeping the installed commit"] {
                    assert!(text.contains(expected), "{text}");
                }
                assert!(!text.contains("fiber: installed"), "{text}");
            }
        },
    );
}

#[test]
fn release_mismatch_reaches_cli_and_provider_install_errors_before_approval() {
    fakes::within(
        "CLI release mismatch",
        Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
        || {
            let setup = Setup::new();
            let repo = first_party_repo();
            let origin = fixture_origin(repo.path());
            let actual = fakes::git::git(repo.path(), &["rev-parse", "HEAD"]);
            let expected = "0000000000000000000000000000000000000000";
            let release = super::ExtensionRelease {
                version: "0.1.0",
                commit: Some(expected),
            };
            let clock = fakes::clock::SystemClock;
            let mut text = Vec::new();
            let error = super::install_with_release_commit(
                &setup.home(),
                Request::Install("openai".into()),
                None,
                release,
                &origin,
                &clock,
                Io {
                    terminal: true,
                    input: &mut Unread,
                    err: &mut text,
                },
            )
            .unwrap_err();
            assert_eq!(error.code(), ErrorCode::IoFailed);
            for value in ["v0.1.0", expected, &actual] {
                assert!(error.to_string().contains(value));
            }
            assert!(text.is_empty());
            let config = first_party_config(&setup);
            let error = super::install_first_party_with_release_commit(
                &setup.home(),
                &config,
                "openai",
                release,
                &origin,
                &clock,
                None,
            )
            .unwrap_err();
            assert_eq!(error.code(), ErrorCode::IoFailed);
            assert!(error.to_string().contains(&actual));
            assert!(
                extensions::list(&setup.home(), &clock)
                    .unwrap()
                    .installed
                    .is_empty()
            );
            super::install_first_party_with_release_commit(
                &setup.home(),
                &config,
                "openai",
                super::ExtensionRelease {
                    version: "0.1.0",
                    commit: Some(&actual),
                },
                &origin,
                &clock,
                None,
            )
            .unwrap();
            assert_eq!(
                extensions::list(&setup.home(), &clock).unwrap().installed[0].provenance,
                extensions::Provenance::Git { commit: actual }
            );
        },
    );
}

#[test]
fn release_identity_requires_a_published_build_and_a_commit() {
    assert_eq!(super::release_commit(Some("1"), Some("abc")), Some("abc"));
    assert_eq!(super::release_commit(None, Some("abc")), None);
    assert_eq!(super::release_commit(Some("1"), None), None);
    assert_eq!(super::release_commit(Some("1"), Some("")), None);
    assert_eq!(
        super::extension_release_commit(Some("abc")),
        super::release_commit(option_env!("FIBER_RELEASE_BUILD"), Some("abc"))
    );
}

#[test]
fn public_install_wrapper_propagates_project_scope() {
    const SCOPED_CHILD: &str = "FIBER_TEST_SCOPED_INSTALL_CHILD";
    if std::env::var_os(SCOPED_CHILD).is_some() {
        let source = std::env::var("FIBER_TEST_SCOPED_SOURCE").unwrap();
        std::process::exit(super::extension_install(
            &source,
            true,
            FIBER_VERSION,
            &fakes::clock::SystemClock,
        ));
    }
    let setup = Setup::new();
    let source = setup.source("acme", &manifest("acme"), &[]);
    let workspace = setup.root.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let name = format!(
        "{}::public_install_wrapper_propagates_project_scope",
        module_path!().split_once("::").unwrap().1
    );
    let output = fakes::rerun_prepared(
        &name,
        &[(SCOPED_CHILD, "1")],
        Deadline::after(Duration::from_secs(20)),
        |command| {
            command
                .env("FIBER_HOME", setup.home())
                .env("FIBER_TEST_SCOPED_SOURCE", &source)
                .current_dir(&workspace);
        },
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (global, project) = scope_files(&setup);
    assert_eq!(
        json_file(&global),
        serde_json::json!({"extensions":{"acme":{"enabled":false}}})
    );
    assert_eq!(
        json_file(&project),
        serde_json::json!({"extensions":{"acme":{"enabled":true}}})
    );
    assert!(setup.home().join("extensions/acme/.fiber.json").is_file());
}

#[test]
fn scoped_git_dependencies_keep_existing_global_state_and_write_all_projects_first() {
    fakes::within(
        "scoped dependency writes",
        Deadline::after(Duration::from_secs(40)),
        || {
            let setup = Setup::new();
            let root = "example.com/acme/root";
            let dep = "example.com/acme/dep";
            let new = "example.com/acme/new";
            let mut paths = std::collections::BTreeMap::new();
            for name in [dep, new, root] {
                let m = if name == root {
                    let mut m = manifest(root);
                    m["depends"] = serde_json::json!({dep:"1.1", new:"1.0"});
                    m
                } else {
                    manifest(name)
                };
                let source = setup.source(name, &m, &[]);
                fakes::git::git(&source, &["init", "--quiet"]);
                fakes::git::git(&source, &["add", "."]);
                fakes::git::git(&source, &["commit", "--quiet", "-m", "release"]);
                fakes::git::git(&source, &["tag", "v1.0.0"]);
                if name == dep {
                    fakes::git::git(&source, &["tag", "v1.1.0"]);
                    assert_eq!(
                        run_install(
                            &setup.home(),
                            Request::Path(source.clone()),
                            &Origin::github(),
                            false,
                            &mut Unread
                        )
                        .1
                        .unwrap(),
                        0
                    );
                }
                paths.insert(name.to_owned(), source);
            }
            let origin = Origin::new("git", move |name| {
                format!("file://{}", paths[name].display())
            });
            let workspace = setup.root.path().join("workspace");
            fs::create_dir(&workspace).unwrap();
            let (_, project) = crate::project_of(&setup.home(), &workspace).unwrap();
            let scope = super::ScopedInstall { workspace, project };
            let code = install(
                &setup.home(),
                Request::Install(root.into()),
                Some(&scope),
                FIBER_VERSION,
                &origin,
                &fakes::clock::SystemClock,
                Io {
                    terminal: false,
                    input: &mut Unread,
                    err: &mut Vec::new(),
                },
            )
            .unwrap();
            assert_eq!(code, 0);
            let (global, project) = scope_files(&setup);
            assert_eq!(
                json_file(&global),
                serde_json::json!({"extensions":{root:{"enabled":false},new:{"enabled":false}}})
            );
            assert_eq!(
                json_file(&project),
                serde_json::json!({"extensions":{root:{"enabled":true},new:{"enabled":true},dep:{"enabled":true}}})
            );
            let listed = extensions::list(&setup.home(), &fakes::clock::SystemClock).unwrap();
            assert_eq!(listed.installed.len(), 3);
            assert_eq!(
                listed
                    .installed
                    .iter()
                    .find(|i| i.name == dep)
                    .unwrap()
                    .version,
                "1.1.0"
            );
        },
    );
}

#[test]
fn a_later_scope_key_failure_keeps_completed_keys_and_never_runs_install_steps() {
    fakes::within(
        "partial scope writes",
        Deadline::after(Duration::from_secs(20)),
        || {
            let setup = Setup::new();
            let dep = "example.com/acme/dep";
            let dep_source = setup.source("dep", &manifest(dep), &[]);
            for args in [
                vec!["init", "--quiet"],
                vec!["add", "."],
                vec!["commit", "--quiet", "-m", "release"],
                vec!["tag", "v1.0.0"],
            ] {
                fakes::git::git(&dep_source, &args);
            }
            let origin = Origin::new("git", move |_| format!("file://{}", dep_source.display()));
            let marker = setup.root.path().join("install-step");
            let mut m = manifest("z\"acme");
            m["depends"] = serde_json::json!({dep:"1.0"});
            m["install"] = serde_json::json!([
                "sh",
                "-c",
                format!("printf marker > '{}'", marker.display())
            ]);
            let source = setup.source("root", &m, &[]);
            let workspace = setup.root.path().join("workspace");
            fs::create_dir(&workspace).unwrap();
            let (_, project) = crate::project_of(&setup.home(), &workspace).unwrap();
            let scope = super::ScopedInstall { workspace, project };
            let failure = install(
                &setup.home(),
                Request::Path(source),
                Some(&scope),
                FIBER_VERSION,
                &origin,
                &fakes::clock::SystemClock,
                Io {
                    terminal: false,
                    input: &mut Unread,
                    err: &mut Vec::new(),
                },
            )
            .unwrap_err();
            assert!(
                matches!(&failure, CliError::Config(_)),
                "expected Config, got {failure:?}"
            );
            assert_eq!(failure.code(), ErrorCode::Usage);
            let (global, project) = scope_files(&setup);
            assert_eq!(
                json_file(&project),
                serde_json::json!({"extensions":{dep:{"enabled":true}}})
            );
            assert!(!global.exists());
            assert!(!marker.exists());
            assert!(
                extensions::list(&setup.home(), &fakes::clock::SystemClock)
                    .unwrap()
                    .installed
                    .is_empty()
            );
        },
    );
}

fn scoped_install(
    setup: &Setup,
    source: &Path,
    terminal: bool,
    input: &mut dyn BufRead,
) -> Result<i32, CliError> {
    let workspace = setup.root.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let (_, project) = crate::project_of(&setup.home(), &workspace).unwrap();
    let scope = super::ScopedInstall { workspace, project };
    install(
        &setup.home(),
        Request::Path(source.into()),
        Some(&scope),
        FIBER_VERSION,
        &Origin::github(),
        &fakes::clock::SystemClock,
        Io {
            terminal,
            input,
            err: &mut Vec::new(),
        },
    )
}

fn scope_files(setup: &Setup) -> (PathBuf, PathBuf) {
    let workspace = setup.root.path().join("workspace");
    let (_, project) = crate::project_of(&setup.home(), &workspace).unwrap();
    (
        setup.home().join("config.json"),
        setup
            .home()
            .join("projects")
            .join(project.as_str())
            .join("config.json"),
    )
}

fn json_file(file: &Path) -> serde_json::Value {
    serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
}

#[test]
fn scoped_install_writes_keys_before_commit_and_other_commands_keep_them() {
    fakes::within(
        "scoped keys before install",
        Deadline::after(Duration::from_secs(20)),
        || {
            let setup = Setup::new();
            let workspace = setup.root.path().join("workspace");
            fs::create_dir_all(&workspace).unwrap();
            let (global, project) = scope_files(&setup);
            let artifact = setup.root.path().join("keys");
            let mut m = manifest("acme");
            m["install"] = serde_json::json!([
                "sh",
                "-c",
                format!(
                    "cat '{}' '{}' > '{}'",
                    project.display(),
                    global.display(),
                    artifact.display()
                )
            ]);
            let source = setup.source("acme", &m, &[]);
            assert_eq!(
                scoped_install(&setup, &source, false, &mut Unread).unwrap(),
                0
            );
            let on = serde_json::json!({"extensions":{"acme":{"enabled":true}}});
            let off = serde_json::json!({"extensions":{"acme":{"enabled":false}}});
            assert_eq!(json_file(&project), on);
            assert_eq!(json_file(&global), off);
            assert_eq!(
                fs::read_to_string(&artifact).unwrap(),
                format!(
                    "{}{}",
                    fs::read_to_string(&project).unwrap(),
                    fs::read_to_string(&global).unwrap()
                )
            );
            assert!(!workspace.join(".fiber").exists());
            for request in [
                Request::Path(source.clone()),
                Request::Update("acme".into()),
                Request::Reinstall("acme".into()),
            ] {
                assert_eq!(
                    run_install(
                        &setup.home(),
                        request,
                        &Origin::github(),
                        false,
                        &mut Unread
                    )
                    .1
                    .unwrap(),
                    0
                );
                assert_eq!(json_file(&project), on);
                assert_eq!(json_file(&global), off);
            }
            assert_eq!(
                run_remove(&setup.home(), "acme", true, false, &mut Unread)
                    .1
                    .unwrap(),
                0
            );
            assert_eq!(json_file(&project), serde_json::json!({}));
            assert_eq!(json_file(&global), serde_json::json!({}));
        },
    );
}

#[test]
fn plain_install_of_a_project_scoped_extension_names_the_enable_command() {
    fakes::within(
        "plain install of a scoped extension",
        Deadline::after(Duration::from_secs(20)),
        || {
            let setup = Setup::new();
            let source = setup.source("acme", &manifest("acme"), &[]);
            assert_eq!(
                scoped_install(&setup, &source, false, &mut Unread).unwrap(),
                0
            );
            let (err, got) = run_install(
                &setup.home(),
                Request::Path(source),
                &Origin::github(),
                false,
                &mut Unread,
            );
            assert_eq!(got.unwrap(), 0, "{err}");
            let command = "fiber config set 'extensions.\"acme\".enabled' true";
            assert_eq!(
                err.lines().filter(|line| line.contains(command)).count(),
                1,
                "{err}"
            );
        },
    );
}

#[test]
fn plain_install_names_an_installed_dependency_that_is_off_in_a_shell_safe_command() {
    fakes::within(
        "plain install over a scoped dependency",
        Deadline::after(Duration::from_secs(20)),
        || {
            let setup = Setup::new();
            let dep = setup.source("dep", &manifest(NAME_B), &[]);
            assert_eq!(scoped_install(&setup, &dep, false, &mut Unread).unwrap(), 0);
            let mut root = manifest(NAME_A);
            root["depends"] = serde_json::json!({NAME_B: "1.0"});
            let root = setup.source("root", &root, &[]);
            let (err, got) = run_install(
                &setup.home(),
                Request::Path(root),
                &Origin::github(),
                false,
                &mut Unread,
            );
            assert_eq!(got.unwrap(), 0, "{err}");
            // Run the printed command in a shell whose `fiber` prints its
            // arguments: the key must arrive with its quotes.
            let command = err.split('`').nth(1).expect(&err);
            let output = std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("fiber() {{ printf '%s\\n' \"$@\"; }}; {command}"))
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                format!("config\nset\nextensions.\"{NAME_B}\".enabled\ntrue\n")
            );
        },
    );
}

#[test]
fn plain_install_says_nothing_about_an_extension_that_is_not_off() {
    fakes::within(
        "plain install of an extension left on",
        Deadline::after(Duration::from_secs(20)),
        || {
            for global in [None, Some(true)] {
                let setup = Setup::new();
                if let Some(value) = global {
                    write_file(
                        &setup.home().join("config.json"),
                        &serde_json::json!({"extensions":{"acme":{"enabled":value}}}).to_string(),
                    );
                }
                let source = setup.source("acme", &manifest("acme"), &[]);
                let (err, got) = run_install(
                    &setup.home(),
                    Request::Path(source),
                    &Origin::github(),
                    false,
                    &mut Unread,
                );
                assert_eq!(got.unwrap(), 0, "{err}");
                assert_eq!(err, "fiber: installed acme\n");
            }
        },
    );
}

#[test]
fn existing_installs_keep_global_state_and_fresh_installs_replace_stale_keys() {
    fakes::within(
        "scoped freshness configuration",
        Deadline::after(Duration::from_secs(20)),
        || {
            for global in [None, Some(false), Some(true)] {
                let setup = Setup::new();
                let source = setup.source("acme", &manifest("acme"), &[]);
                assert_eq!(
                    run_install(
                        &setup.home(),
                        Request::Path(source.clone()),
                        &Origin::github(),
                        false,
                        &mut Unread
                    )
                    .1
                    .unwrap(),
                    0
                );
                let expected = global
                    .map(|value| serde_json::json!({"extensions":{"acme":{"enabled":value}}}));
                if let Some(ref expected) = expected {
                    write_file(&setup.home().join("config.json"), &expected.to_string());
                }
                assert_eq!(
                    scoped_install(&setup, &source, false, &mut Unread).unwrap(),
                    0
                );
                let (global_file, project) = scope_files(&setup);
                assert_eq!(
                    json_file(&project),
                    serde_json::json!({"extensions":{"acme":{"enabled":true}}})
                );
                assert_eq!(global_file.exists(), expected.is_some());
                if let Some(expected) = expected {
                    assert_eq!(json_file(&global_file), expected);
                }
            }
            let setup = Setup::new();
            let source = setup.source("acme", &manifest("acme"), &[]);
            write_file(
                &setup.home().join("config.json"),
                r#"{"extensions":{"acme":{"enabled":true}},"model":3}"#,
            );
            assert_eq!(
                scoped_install(&setup, &source, false, &mut Unread).unwrap(),
                0
            );
            let (global, project) = scope_files(&setup);
            assert_eq!(
                json_file(&global),
                serde_json::json!({"extensions":{"acme":{"enabled":false}},"model":3})
            );
            assert_eq!(
                json_file(&project),
                serde_json::json!({"extensions":{"acme":{"enabled":true}}})
            );
        },
    );
}

#[test]
fn scope_write_failures_stop_install_and_keep_completed_project_keys() {
    fakes::within(
        "scope write failure ordering",
        Deadline::after(Duration::from_secs(20)),
        || {
            for broken_project in [true, false] {
                let setup = Setup::new();
                fs::create_dir_all(setup.root.path().join("workspace")).unwrap();
                let (global, project) = scope_files(&setup);
                let broken = if broken_project { &project } else { &global };
                write_file(broken, "not JSON");
                let marker = setup.root.path().join("installed");
                let mut m = manifest("acme");
                m["install"] = serde_json::json!([
                    "sh",
                    "-c",
                    format!("printf marker > '{}'", marker.display())
                ]);
                let source = setup.source("acme", &m, &[]);
                let failure = scoped_install(&setup, &source, false, &mut Unread).unwrap_err();
                assert!(
                    matches!(&failure, CliError::Config(_)),
                    "expected Config, got {failure:?}"
                );
                assert_eq!(failure.code(), ErrorCode::ConfigInvalid);
                assert_eq!(fs::read_to_string(broken).unwrap(), "not JSON");
                assert!(!marker.exists());
                assert!(!setup.home().join("extensions/acme").exists());
                if broken_project {
                    assert!(!global.exists());
                } else {
                    assert_eq!(
                        json_file(&project),
                        serde_json::json!({"extensions":{"acme":{"enabled":true}}})
                    );
                }
            }
        },
    );
}

#[test]
fn declined_scope_and_failed_fresh_or_replacement_installs_preserve_safety() {
    fakes::within(
        "scope approval and install failure",
        Deadline::after(Duration::from_secs(20)),
        || {
            let setup = Setup::new();
            let source = setup.source("acme", &manifest("acme"), &[]);
            assert_eq!(
                scoped_install(&setup, &source, true, &mut io::Cursor::new(b"n\n")).unwrap(),
                1
            );
            let (global, project) = scope_files(&setup);
            assert!(!global.exists());
            assert!(!project.exists());
            let mut failed = manifest("acme");
            failed["install"] = serde_json::json!(["sh", "-c", "exit 1"]);
            write_file(&source.join("extension.json"), &failed.to_string());
            assert!(scoped_install(&setup, &source, false, &mut Unread).is_err());
            assert_eq!(
                json_file(&global),
                serde_json::json!({"extensions":{"acme":{"enabled":false}}})
            );
            assert_eq!(
                json_file(&project),
                serde_json::json!({"extensions":{"acme":{"enabled":true}}})
            );
            assert!(!setup.home().join("extensions/acme").exists());
            write_file(
                &source.join("extension.json"),
                &manifest("acme").to_string(),
            );
            assert_eq!(
                scoped_install(&setup, &source, false, &mut Unread).unwrap(),
                0
            );
            let old = fs::read(setup.home().join("extensions/acme/extension.json")).unwrap();
            write_file(&source.join("extension.json"), &failed.to_string());
            assert!(scoped_install(&setup, &source, false, &mut Unread).is_err());
            assert_eq!(
                fs::read(setup.home().join("extensions/acme/extension.json")).unwrap(),
                old
            );
        },
    );
}

/// The Fiber version an install checks against, as the manifest states.
const FIBER_VERSION: &str = "0.1.0";

/// The two extensions the update tests install, in listing order.
const NAME_A: &str = "github.com/acme/fiber-aaa";
const NAME_B: &str = "github.com/acme/fiber-bbb";

/// Their directories under `extensions/`.
const SLUG_A: &str = "github.com-acme-fiber-aaa";
const SLUG_B: &str = "github.com-acme-fiber-bbb";

const FIRST_PARTY: &str = "github.com/aakshintala/fiber/providers/openai";

fn first_party_repo() -> fakes::TempDir {
    let repo = fakes::git::repo("fiber-first-party-install");
    let dir = repo.path().join("providers/openai");
    write_file(&dir.join("extension.json"), &serde_json::json!({"name":FIRST_PARTY,"version":"0.1.0","fiber":"0.1.0","api":1,"providers":{"openai":["https://example.com"]}}).to_string());
    write_file(&dir.join("providers/openai.json"), &serde_json::json!({"name":"openai","models":[{"id":"m","protocol":"openai-responses","base_url":"https://example.com","context_window":1000}]}).to_string());
    fakes::git::git(repo.path(), &["add", "."]);
    fakes::git::git(repo.path(), &["commit", "--quiet", "-m", "provider"]);
    fakes::git::git(repo.path(), &["tag", "v0.1.0"]);
    repo
}

fn first_party_config(setup: &Setup) -> config::Config {
    config::Config::load(config::Sources {
        home: setup.home(),
        workspace: setup.root.path().to_path_buf(),
        project: config::ProjectKey::new("test").unwrap(),
        overrides: Vec::new(),
    })
    .unwrap()
}

fn fixture_origin(repo: &Path) -> Origin {
    let repo = repo.to_path_buf();
    Origin::new("git", move |name| {
        assert_eq!(name, "github.com/aakshintala/fiber");
        format!("file://{}", repo.display())
    })
}

fn assert_no_staging(home: &Path) {
    for entry in fs::read_dir(home.join("extensions")).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.ends_with(".new"), "staged directory left: {name}");
    }
}

#[test]
fn first_party_install_returns_the_install_summary_and_missing_login_without_asking() {
    fakes::within(
        "first-party install",
        Deadline::after(Duration::from_secs(20)),
        || {
            let setup = Setup::new();
            let repo = first_party_repo();
            let origin = fixture_origin(repo.path());
            let config = first_party_config(&setup);
            let clock = fakes::clock::FakeClock::new();
            let plan = extensions::plan(
                &setup.home(),
                &Request::Install("openai".into()),
                FIBER_VERSION,
                &origin,
                &*clock,
            )
            .unwrap();
            let expected: Vec<_> = super::approve::summary_text(&super::summaries(&plan))
                .lines()
                .map(str::to_owned)
                .collect();
            drop(plan);
            let answer = super::install_first_party(
                &setup.home(),
                &config,
                "openai",
                FIBER_VERSION,
                &origin,
                &*clock,
                None,
            )
            .unwrap();
            assert_eq!(answer.installed, [FIRST_PARTY]);
            assert_eq!(answer.summary, expected);
            assert_eq!(
                answer.summary[0],
                format!("Install {FIRST_PARTY} from {FIRST_PARTY}")
            );
            assert!(
                answer
                    .summary
                    .contains(&"Provider openai: https://example.com".to_owned())
            );
            assert_eq!(
                answer.login,
                [super::LoginNeed {
                    provider: "openai".into(),
                    error: None
                }]
            );
            let installed = extensions::list(&setup.home(), &*clock).unwrap().installed;
            assert_eq!(installed.len(), 1);
            assert_eq!(installed[0].name, FIRST_PARTY);
        },
    );
}

#[test]
fn first_party_install_rejects_scripted_before_fetching() {
    let setup = Setup::new();
    let origin = Origin::new("git", |_| panic!("unknown provider fetched"));
    let error = super::install_first_party(
        &setup.home(),
        &first_party_config(&setup),
        "scripted",
        FIBER_VERSION,
        &origin,
        &*fakes::clock::FakeClock::new(),
        None,
    )
    .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArguments);
    let CliError::NoFirstPartyPackage { provider } = &error else {
        panic!("expected NoFirstPartyPackage, got {error:?}");
    };
    assert_eq!(provider, "scripted");
    assert!(!setup.home().join("extensions").exists());
}

#[test]
fn first_party_install_keeps_fetch_failures_and_cleans_staging() {
    fakes::within(
        "first-party fetch failure",
        Deadline::after(Duration::from_secs(20)),
        || {
            let setup = Setup::new();
            let origin = fixture_origin(&setup.root.path().join("absent"));
            let clock = fakes::clock::FakeClock::new();
            let error = super::install_first_party(
                &setup.home(),
                &first_party_config(&setup),
                "openai",
                FIBER_VERSION,
                &origin,
                &*clock,
                None,
            )
            .unwrap_err();
            assert_eq!(error.code(), ErrorCode::ExtensionNotFound);
            assert!(
                matches!(
                    &error,
                    CliError::Extensions(extensions::Error::NoRepository { .. })
                ),
                "expected Extensions(NoRepository), got {error:?}"
            );
            assert!(
                extensions::list(&setup.home(), &*clock)
                    .unwrap()
                    .installed
                    .is_empty()
            );
            assert_no_staging(&setup.home());
        },
    );
}

#[test]
fn first_party_install_reinstalls_an_installed_provider() {
    fakes::within(
        "first-party reinstall",
        Deadline::after(Duration::from_secs(20)),
        || {
            let setup = Setup::new();
            let repo = first_party_repo();
            let origin = fixture_origin(repo.path());
            let config = first_party_config(&setup);
            let clock = fakes::clock::FakeClock::new();
            for _ in 0..2 {
                let answer = super::install_first_party(
                    &setup.home(),
                    &config,
                    "openai",
                    FIBER_VERSION,
                    &origin,
                    &*clock,
                    None,
                )
                .unwrap();
                assert_eq!(answer.installed, [FIRST_PARTY]);
            }
            assert_eq!(
                extensions::list(&setup.home(), &*clock)
                    .unwrap()
                    .installed
                    .len(),
                1
            );
        },
    );
}

#[test]
fn first_party_install_rejects_an_unreadable_existing_provider_before_commit() {
    fakes::within(
        "first-party existing data",
        Deadline::after(Duration::from_secs(20)),
        || {
            let setup = Setup::new();
            let source = setup.source(
                "a",
                &manifest("a"),
                &[provider("pa", &["https://example.com"])],
            );
            let clock = fakes::clock::FakeClock::new();
            extensions::plan(
                &setup.home(),
                &Request::Path(source),
                FIBER_VERSION,
                &Origin::github(),
                &*clock,
            )
            .unwrap()
            .commit()
            .unwrap();
            write_file(
                &setup.home().join("extensions/a/providers/pa.json"),
                "not JSON",
            );
            let repo = first_party_repo();
            let error = super::install_first_party(
                &setup.home(),
                &first_party_config(&setup),
                "openai",
                FIBER_VERSION,
                &fixture_origin(repo.path()),
                &*clock,
                None,
            )
            .unwrap_err();
            assert_eq!(error.code(), ErrorCode::ConfigInvalid);
            assert!(
                matches!(&error, CliError::Extensions(extensions::Error::Config(..))),
                "expected Extensions(Config), got {error:?}"
            );
            let installed = extensions::list(&setup.home(), &*clock).unwrap().installed;
            assert_eq!(
                installed
                    .iter()
                    .map(|entry| entry.name.as_str())
                    .collect::<Vec<_>>(),
                ["a"]
            );
            assert_no_staging(&setup.home());
        },
    );
}

#[test]
fn first_party_install_rejects_an_unreadable_cache_before_commit() {
    fakes::within(
        "first-party staged cache",
        Deadline::after(Duration::from_secs(20)),
        || {
            let setup = Setup::new();
            let repo = first_party_repo();
            let cache = setup.home().join("cache/models/openai.json");
            fs::create_dir_all(&cache).unwrap();
            let clock = fakes::clock::FakeClock::new();
            let error = super::install_first_party(
                &setup.home(),
                &first_party_config(&setup),
                "openai",
                FIBER_VERSION,
                &fixture_origin(repo.path()),
                &*clock,
                None,
            )
            .unwrap_err();
            assert_eq!(error.code(), ErrorCode::IoFailed);
            let CliError::Extensions(extensions::Error::Config(config::ConfigError::Io {
                file,
                ..
            })) = &error
            else {
                panic!("expected Extensions(Config(Io)), got {error:?}");
            };
            assert_eq!(file, &cache);
            assert!(
                extensions::list(&setup.home(), &*clock)
                    .unwrap()
                    .installed
                    .is_empty()
            );
            assert_no_staging(&setup.home());
        },
    );
}

#[test]
fn first_party_install_checks_present_empty_and_unreadable_keys_without_exposing_them() {
    fakes::within(
        "first-party login check",
        Deadline::after(Duration::from_secs(20)),
        || {
            let setup = Setup::new();
            let repo = first_party_repo();
            let origin = fixture_origin(repo.path());
            let config = first_party_config(&setup);
            let clock = fakes::clock::FakeClock::new();
            let key = setup.home().join("credentials/openai/default");
            write_file(&key, "secret-key");
            let answer = super::install_first_party(
                &setup.home(),
                &config,
                "openai",
                FIBER_VERSION,
                &origin,
                &*clock,
                None,
            )
            .unwrap();
            assert!(answer.login.is_empty());
            write_file(&key, "");
            let answer = super::install_first_party(
                &setup.home(),
                &config,
                "openai",
                FIBER_VERSION,
                &origin,
                &*clock,
                None,
            )
            .unwrap();
            assert_eq!(
                answer.login,
                [super::LoginNeed {
                    provider: "openai".into(),
                    error: None
                }]
            );
            fs::remove_file(&key).unwrap();
            fs::create_dir(&key).unwrap();
            let answer = super::install_first_party(
                &setup.home(),
                &config,
                "openai",
                FIBER_VERSION,
                &origin,
                &*clock,
                None,
            )
            .unwrap();
            assert_eq!(answer.login.len(), 1);
            assert_eq!(answer.login[0].provider, "openai");
            let error = answer.login[0].error.as_ref().unwrap();
            assert!(error.contains(&key.display().to_string()));
            assert!(!error.contains("secret-key"));
        },
    );
}

#[test]
fn first_party_install_rejects_a_staged_dependency_with_an_unreadable_addendum() {
    fakes::within(
        "first-party staged addendum",
        Deadline::after(Duration::from_secs(20)),
        || {
            let setup = Setup::new();
            let repo = first_party_repo();
            fakes::git::git(repo.path(), &["tag", "--delete", "v0.1.0"]);
            let c = "github.com/aakshintala/fiber/c";
            let dir = repo.path().join("c");
            write_file(&dir.join("extension.json"), &serde_json::json!({"name":c,"version":"0.2.0","fiber":"0.1.0","api":1,"providers":{"pc":["https://example.com"]}}).to_string());
            write_file(&dir.join("providers/pc.json"), &serde_json::json!({"name":"pc","models":[{"id":"m","protocol":"openai-responses","base_url":"https://example.com","context_window":1000,"prompt_addendum":"addenda/pc.md"}]}).to_string());
            fs::create_dir_all(dir.join("addenda/pc.md")).unwrap();
            // Git keeps files, not empty directories; a child preserves the bad path.
            write_file(&dir.join("addenda/pc.md/child"), "not an addendum");
            let manifest_path = repo.path().join("providers/openai/extension.json");
            let mut value: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
            value["depends"] = serde_json::json!({c:"0.2.0"});
            write_file(&manifest_path, &value.to_string());
            fakes::git::git(repo.path(), &["add", "."]);
            fakes::git::git(repo.path(), &["commit", "--quiet", "-m", "dependency"]);
            fakes::git::git(repo.path(), &["tag", "v0.2.0"]);
            let clock = fakes::clock::FakeClock::new();
            let error = super::install_first_party(
                &setup.home(),
                &first_party_config(&setup),
                "openai",
                FIBER_VERSION,
                &fixture_origin(repo.path()),
                &*clock,
                None,
            )
            .unwrap_err();
            assert_eq!(error.code(), ErrorCode::ConfigInvalid);
            let CliError::Extensions(extensions::Error::Config(config::ConfigError::WrongType {
                source_name,
                ..
            })) = &error
            else {
                panic!("expected Extensions(Config(WrongType)), got {error:?}");
            };
            assert!(source_name.ends_with("addenda/pc.md"), "{source_name}");
            assert!(
                extensions::list(&setup.home(), &*clock)
                    .unwrap()
                    .installed
                    .is_empty()
            );
            assert_no_staging(&setup.home());
        },
    );
}

/// A Fiber home and extension sources in a temporary directory, removed
/// on drop. No test touches the real home or the test process's
/// environment.
struct Setup {
    root: fakes::TempDir,
}

impl Setup {
    fn new() -> Self {
        let setup = Self {
            root: fakes::TempDir::new("fiber-cli-extension"),
        };
        fs::create_dir_all(setup.home()).unwrap();
        setup
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    /// An extension source directory named `dir` with this manifest and
    /// these provider files.
    fn source(
        &self,
        dir: &str,
        manifest: &serde_json::Value,
        providers: &[serde_json::Value],
    ) -> PathBuf {
        let mut manifest = manifest.clone();
        if manifest.get("providers").is_none() {
            let mut map = serde_json::Map::new();
            for data in providers {
                let Some(pname) = data.get("name").and_then(|n| n.as_str()) else {
                    continue;
                };
                let mut urls = Vec::new();
                for model in data
                    .get("models")
                    .and_then(|m| m.as_array())
                    .into_iter()
                    .flatten()
                {
                    if let Some(url) = model.get("base_url").and_then(|u| u.as_str())
                        && !urls.contains(&url)
                    {
                        urls.push(url);
                    }
                }
                map.insert(
                    pname.to_owned(),
                    serde_json::Value::Array(
                        urls.into_iter().map(serde_json::Value::from).collect(),
                    ),
                );
            }
            manifest["providers"] = serde_json::Value::Object(map);
        }
        let path = self.root.path().join("src").join(dir);
        write_file(&path.join("extension.json"), &manifest.to_string());
        for provider in providers {
            let name = provider["name"].as_str().unwrap();
            write_file(
                &path.join("providers").join(format!("{name}.json")),
                &provider.to_string(),
            );
        }
        path
    }
}

fn write_file(file: &Path, text: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

fn manifest(name: &str) -> serde_json::Value {
    serde_json::json!({ "name": name, "version": "v1.0.0", "fiber": "0.1.0", "api": 1 })
}

/// A provider with one model per base URL, named `m0`, `m1` and so on.
fn provider(name: &str, urls: &[&str]) -> serde_json::Value {
    let models: Vec<serde_json::Value> = urls
        .iter()
        .enumerate()
        .map(|(i, url)| {
            serde_json::json!({
                "id": format!("m{i}"),
                "protocol": "openai-responses",
                "base_url": url,
                "context_window": 1000,
            })
        })
        .collect();
    serde_json::json!({
        "name": name,
        "credential": { "env": "FIBER_TEST_UNSET_KEY" },
        "models": models,
    })
}

/// Input that fails the test if anything reads it: without a terminal
/// nothing is asked and nothing is read.
struct Unread;

impl Read for Unread {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        panic!("nothing is read without a terminal");
    }
}

impl BufRead for Unread {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        panic!("nothing is read without a terminal");
    }

    fn consume(&mut self, _: usize) {}
}

/// Runs `install` for `request`: its stderr, and its exit code or
/// failure.
fn run_install(
    home: &Path,
    request: Request,
    origin: &Origin,
    terminal: bool,
    input: &mut dyn BufRead,
) -> (String, Result<i32, CliError>) {
    let clock = fakes::clock::FakeClock::new();
    let mut err = Vec::new();
    let got = install(
        home,
        request,
        None,
        FIBER_VERSION,
        origin,
        &*clock,
        Io {
            terminal,
            input,
            err: &mut err,
        },
    );
    (String::from_utf8(err).unwrap(), got)
}

/// Runs `update_all` against `origin`: its stderr, and its exit code or
/// failure.
fn run_update_all(
    home: &Path,
    origin: &Origin,
    terminal: bool,
    input: &mut dyn BufRead,
) -> (String, Result<i32, CliError>) {
    let clock = fakes::clock::FakeClock::new();
    let mut err = Vec::new();
    let got = update_all(
        home,
        FIBER_VERSION,
        origin,
        &*clock,
        Io {
            terminal,
            input,
            err: &mut err,
        },
    );
    (String::from_utf8(err).unwrap(), got)
}

/// Runs `remove` for `typed`: its stderr, and its exit code or failure.
fn run_remove(
    home: &Path,
    typed: &str,
    yes: bool,
    terminal: bool,
    input: &mut dyn BufRead,
) -> (String, Result<i32, CliError>) {
    let clock = fakes::clock::FakeClock::new();
    let mut err = Vec::new();
    let got = remove(
        home,
        typed,
        yes,
        &*clock,
        Io {
            terminal,
            input,
            err: &mut err,
        },
    );
    (String::from_utf8(err).unwrap(), got)
}

/// Runs `list`: its stdout, and its failure, if any.
fn run_list(home: &Path) -> (String, Result<(), CliError>) {
    let clock = fakes::clock::FakeClock::new();
    let mut out = Vec::new();
    let got = list(home, &*clock, &mut out);
    (String::from_utf8(out).unwrap(), got)
}

/// Installs the extension in `source` without a terminal, failing the
/// test when it does not exit zero.
fn install_fixture(home: &Path, source: &Path) {
    let mut unread = Unread;
    let (err, got) = run_install(
        home,
        Request::Path(source.to_path_buf()),
        &Origin::github(),
        false,
        &mut unread,
    );
    assert_eq!(got.unwrap(), 0, "{err}");
}

/// The damaged line an install or update names, without the `fiber: `
/// prefix, for a directory whose record does not read.
const BROKEN_SKIPPED: &str = "`broken` is damaged, so its dependency minimums are unknown and the versions chosen did not count them; run `fiber extension reinstall broken`.";

/// The damaged line `list` prints for the same directory.
const BROKEN_DISPLAY: &str = "`broken` is damaged; run `fiber extension reinstall broken`.";

#[test]
fn install_from_a_path_without_a_terminal_installs_and_names_it() {
    let setup = Setup::new();
    let source = setup.source(
        "aaa",
        &manifest(NAME_A),
        &[provider("p", &["http://127.0.0.1:1/v1"])],
    );
    let mut unread = Unread;
    let (err, got) = run_install(
        &setup.home(),
        Request::Path(source),
        &Origin::github(),
        false,
        &mut unread,
    );
    assert_eq!(got.unwrap(), 0);
    assert_eq!(err, format!("fiber: installed {NAME_A}\n"));
    assert!(
        setup
            .home()
            .join("extensions")
            .join(SLUG_A)
            .join(".fiber.json")
            .exists()
    );
    assert!(!err.contains("Go ahead?"), "{err}");
}

#[test]
fn install_of_a_process_manifest_without_init_lua_says_it_does_nothing() {
    let setup = Setup::new();
    let mut manifest = manifest(NAME_A);
    manifest["process"] = serde_json::json!({"program": "bin/x"});
    let source = setup.source("aaa", &manifest, &[]);
    // An empty content directory holds nothing to load.
    for dir in ["skills", "prompts", "themes", "tui"] {
        fs::create_dir_all(source.join(dir)).unwrap();
    }
    let mut unread = Unread;
    let (err, _) = run_install(
        &setup.home(),
        Request::Path(source),
        &Origin::github(),
        false,
        &mut unread,
    );
    assert!(err.contains("do nothing"), "{err}");
}

#[test]
fn install_of_a_process_manifest_whose_install_step_writes_init_lua_is_not_called_idle() {
    let setup = Setup::new();
    let mut manifest = manifest(NAME_A);
    manifest["process"] = serde_json::json!({"program": "bin/x"});
    manifest["install"] = serde_json::json!(["sh", "-c", ": > init.lua"]);
    let source = setup.source("aaa", &manifest, &[]);
    let mut unread = Unread;
    let (err, got) = run_install(
        &setup.home(),
        Request::Path(source),
        &Origin::github(),
        false,
        &mut unread,
    );
    assert_eq!(got.unwrap(), 0, "{err}");
    assert!(!err.contains("do nothing"), "{err}");
}

#[test]
fn install_in_a_terminal_shows_the_summary_and_installs_on_yes() {
    let setup = Setup::new();
    let source = setup.source(
        "aaa",
        &manifest(NAME_A),
        &[provider(
            "p",
            &["http://b.test/v1", "http://a.test/v1", "http://b.test/v1"],
        )],
    );
    let mut input = io::Cursor::new(b"y\n".to_vec());
    let (err, got) = run_install(
        &setup.home(),
        Request::Path(source.clone()),
        &Origin::github(),
        true,
        &mut input,
    );
    assert_eq!(got.unwrap(), 0);
    // The plan canonicalises the source, so the summary shows the
    // resolved path (`/var` is a link to `/private/var` on macOS).
    let shown = source.canonicalize().unwrap();
    assert_eq!(
        err,
        format!(
            "Install {NAME_A} from {}\n\
             Version v1.0.0\n\
             Provider p: http://a.test/v1, http://b.test/v1\n\
             Go ahead? [y/N/s to show the full source] fiber: installed {NAME_A}\n",
            shown.display(),
        )
    );
}

#[test]
fn install_in_a_terminal_shows_what_the_extension_replaces() {
    let setup = Setup::new();
    let mut manifest = manifest(NAME_A);
    manifest["replaces"] = serde_json::json!(["shell", "read"]);
    let source = setup.source("aaa", &manifest, &[]);
    let mut input = io::Cursor::new(b"n\n".to_vec());
    let (err, _) = run_install(
        &setup.home(),
        Request::Path(source),
        &Origin::github(),
        true,
        &mut input,
    );
    assert!(err.contains("Replaces `shell`\nReplaces `read`\n"), "{err}");
}

#[test]
fn install_declined_installs_nothing_and_exits_one() {
    let setup = Setup::new();
    let source = setup.source(
        "aaa",
        &manifest(NAME_A),
        &[provider("p", &["http://127.0.0.1:1/v1"])],
    );
    let mut input = io::Cursor::new(b"n\n".to_vec());
    let (err, got) = run_install(
        &setup.home(),
        Request::Path(source),
        &Origin::github(),
        true,
        &mut input,
    );
    assert_eq!(got.unwrap(), 1);
    assert!(err.ends_with("fiber: nothing was installed.\n"), "{err}");
    assert!(
        !setup.home().join("extensions").join(SLUG_A).exists(),
        "a declined install puts nothing in place"
    );
}

#[test]
fn install_names_each_damaged_directory_before_the_summary() {
    let setup = Setup::new();
    fs::create_dir_all(setup.home().join("extensions").join("broken")).unwrap();
    let source = setup.source(
        "aaa",
        &manifest(NAME_A),
        &[provider("p", &["http://127.0.0.1:1/v1"])],
    );
    let mut input = io::Cursor::new(b"n\n".to_vec());
    let (err, got) = run_install(
        &setup.home(),
        Request::Path(source),
        &Origin::github(),
        true,
        &mut input,
    );
    assert_eq!(got.unwrap(), 1);
    assert!(
        err.starts_with(&format!("fiber: {BROKEN_SKIPPED}\n")),
        "{err}"
    );
    assert!(err.contains("Go ahead?"), "{err}");
}

#[test]
fn install_by_name_without_git_is_a_usage_failure() {
    let setup = Setup::new();
    let origin = Origin::new("fiber-no-such-git-program", |r| r.to_owned());
    let mut unread = Unread;
    let (_, got) = run_install(
        &setup.home(),
        Request::Install("github.com/acme/fiber-acme".into()),
        &origin,
        false,
        &mut unread,
    );
    let failure = got.unwrap_err();
    assert!(
        matches!(&failure, CliError::Extensions(_)),
        "expected Extensions, got {failure:?}"
    );
    assert_eq!(failure.code(), ErrorCode::Usage);
}

#[test]
fn reinstall_of_a_path_extension_without_a_terminal_reinstalls_and_names_it() {
    let setup = Setup::new();
    let source = setup.source(
        "aaa",
        &manifest(NAME_A),
        &[provider("p", &["http://127.0.0.1:1/v1"])],
    );
    install_fixture(&setup.home(), &source);
    let mut unread = Unread;
    let (err, got) = run_install(
        &setup.home(),
        Request::Reinstall(NAME_A.into()),
        &Origin::github(),
        false,
        &mut unread,
    );
    assert_eq!(got.unwrap(), 0);
    assert_eq!(err, format!("fiber: installed {NAME_A}\n"));
}

#[test]
fn reinstall_names_each_other_damaged_directory_before_the_summary() {
    let setup = Setup::new();
    fs::create_dir_all(setup.home().join("extensions").join("broken")).unwrap();
    let source = setup.source(
        "aaa",
        &manifest(NAME_A),
        &[provider("p", &["http://127.0.0.1:1/v1"])],
    );
    install_fixture(&setup.home(), &source);
    let mut unread = Unread;
    let (err, got) = run_install(
        &setup.home(),
        Request::Reinstall(NAME_A.into()),
        &Origin::github(),
        false,
        &mut unread,
    );
    assert_eq!(got.unwrap(), 0);
    assert_eq!(
        err,
        format!("fiber: {BROKEN_SKIPPED}\nfiber: installed {NAME_A}\n")
    );
}

#[test]
fn reinstall_of_a_name_not_installed_fails() {
    let setup = Setup::new();
    let mut unread = Unread;
    let (_, got) = run_install(
        &setup.home(),
        Request::Reinstall(NAME_A.into()),
        &Origin::github(),
        false,
        &mut unread,
    );
    let failure = got.unwrap_err();
    assert!(
        matches!(&failure, CliError::Extensions(_)),
        "expected Extensions, got {failure:?}"
    );
    assert_eq!(failure.code(), ErrorCode::ExtensionMissing);
}

#[test]
fn update_of_one_extension_reinstalls_it() {
    let setup = Setup::new();
    let source = setup.source(
        "aaa",
        &manifest(NAME_A),
        &[provider("p", &["http://127.0.0.1:1/v1"])],
    );
    install_fixture(&setup.home(), &source);
    let mut unread = Unread;
    let (err, got) = run_install(
        &setup.home(),
        Request::Update(NAME_A.into()),
        &Origin::github(),
        false,
        &mut unread,
    );
    assert_eq!(got.unwrap(), 0);
    assert_eq!(err, format!("fiber: installed {NAME_A}\n"));
}

#[test]
fn update_all_updates_each_requested_extension_in_order() {
    let setup = Setup::new();
    install_fixture(
        &setup.home(),
        &setup.source(
            "aaa",
            &manifest(NAME_A),
            &[provider("p", &["http://127.0.0.1:1/v1"])],
        ),
    );
    install_fixture(
        &setup.home(),
        &setup.source(
            "bbb",
            &manifest(NAME_B),
            &[provider("p", &["http://127.0.0.1:1/v1"])],
        ),
    );
    let mut unread = Unread;
    let (err, got) = run_update_all(&setup.home(), &Origin::github(), false, &mut unread);
    assert_eq!(got.unwrap(), 0);
    assert_eq!(
        err,
        format!("fiber: installed {NAME_A}\nfiber: installed {NAME_B}\n")
    );
}

#[test]
fn update_all_moves_a_dependency_and_leaves_it_unrequested() {
    let setup = Setup::new();
    // `bbb` lives in a git repository with one tag; `aaa` is a local
    // extension depending on it.
    let dep_source = setup.source(
        "bbb",
        &manifest(NAME_B),
        &[provider("p", &["http://127.0.0.1:1/v1"])],
    );
    for args in [
        vec!["init", "--quiet"],
        vec!["add", "."],
        vec!["commit", "--quiet", "-m", "release"],
        vec!["tag", "v1.0.0"],
    ] {
        fakes::git::git(&dep_source, &args);
    }
    let origin = Origin::new("git", {
        let dep_source = dep_source.clone();
        move |_| format!("file://{}", dep_source.display())
    });
    let mut root = manifest(NAME_A);
    root["depends"] = serde_json::json!({NAME_B: "1.0"});
    let root_source = setup.source("aaa", &root, &[provider("p", &["http://127.0.0.1:1/v1"])]);
    let mut unread = Unread;
    let (err, got) = run_install(
        &setup.home(),
        Request::Path(root_source.clone()),
        &origin,
        false,
        &mut unread,
    );
    assert_eq!(got.unwrap(), 0, "{err}");
    let listed = extensions::list(&setup.home(), &fakes::clock::SystemClock).unwrap();
    let dep = listed.installed.iter().find(|i| i.name == NAME_B).unwrap();
    assert_eq!(
        dep.version, "1.0.0",
        "an install records a tag without its v"
    );
    // A newer tag arrives after the install.
    fs::write(dep_source.join("notes.txt"), "new").unwrap();
    for args in [
        vec!["add", "."],
        vec!["commit", "--quiet", "-m", "release"],
        vec!["tag", "v1.1.0"],
    ] {
        fakes::git::git(&dep_source, &args);
    }
    let mut unread = Unread;
    let (err, got) = run_update_all(&setup.home(), &origin, false, &mut unread);
    assert_eq!(got.unwrap(), 0);
    assert_eq!(
        err,
        format!("fiber: installed {NAME_A}\nfiber: installed {NAME_B}\n")
    );
    let listed = extensions::list(&setup.home(), &fakes::clock::SystemClock).unwrap();
    assert!(listed.damaged.is_empty());
    let dep = listed.installed.iter().find(|i| i.name == NAME_B).unwrap();
    assert_eq!(dep.version, "1.1.0");
    assert!(!dep.requested, "an update-all dependency stays unrequested");
    assert_eq!(dep.floor.as_deref(), Some("v1.1.0"));
    let root = listed.installed.iter().find(|i| i.name == NAME_A).unwrap();
    assert!(root.requested);
    assert_eq!(root.floor, None);
}

#[test]
fn update_all_stops_at_the_first_declined_install() {
    let setup = Setup::new();
    install_fixture(
        &setup.home(),
        &setup.source(
            "aaa",
            &manifest(NAME_A),
            &[provider("p", &["http://127.0.0.1:1/v1"])],
        ),
    );
    install_fixture(
        &setup.home(),
        &setup.source(
            "bbb",
            &manifest(NAME_B),
            &[provider("p", &["http://127.0.0.1:1/v1"])],
        ),
    );
    let mut input = io::Cursor::new(b"n\n".to_vec());
    let (err, got) = run_update_all(&setup.home(), &Origin::github(), true, &mut input);
    assert_eq!(got.unwrap(), 1);
    assert_eq!(err.matches("Go ahead?").count(), 1, "{err}");
    assert!(err.ends_with("fiber: nothing was installed.\n"), "{err}");
    assert!(!err.contains(NAME_B), "{err}");
}

#[test]
fn update_all_stops_at_the_first_failed_plan() {
    let setup = Setup::new();
    let source = setup.source(
        "aaa",
        &manifest(NAME_A),
        &[provider("p", &["http://127.0.0.1:1/v1"])],
    );
    install_fixture(&setup.home(), &source);
    install_fixture(
        &setup.home(),
        &setup.source(
            "bbb",
            &manifest(NAME_B),
            &[provider("p", &["http://127.0.0.1:1/v1"])],
        ),
    );
    fs::remove_dir_all(&source).unwrap();
    let mut unread = Unread;
    let (err, got) = run_update_all(&setup.home(), &Origin::github(), false, &mut unread);
    assert!(got.is_err(), "a missing source fails the plan");
    assert!(!err.contains(&format!("installed {NAME_B}")), "{err}");
}

#[test]
fn update_all_names_each_damaged_directory_once() {
    let setup = Setup::new();
    fs::create_dir_all(setup.home().join("extensions").join("broken")).unwrap();
    install_fixture(
        &setup.home(),
        &setup.source(
            "aaa",
            &manifest(NAME_A),
            &[provider("p", &["http://127.0.0.1:1/v1"])],
        ),
    );
    let mut unread = Unread;
    let (err, got) = run_update_all(&setup.home(), &Origin::github(), false, &mut unread);
    assert_eq!(got.unwrap(), 0);
    assert_eq!(
        err,
        format!("fiber: {BROKEN_SKIPPED}\nfiber: installed {NAME_A}\n")
    );
}

#[test]
fn update_all_on_an_empty_home_is_zero_and_silent() {
    let setup = Setup::new();
    let mut unread = Unread;
    let (err, got) = run_update_all(&setup.home(), &Origin::github(), false, &mut unread);
    assert_eq!(got.unwrap(), 0);
    assert_eq!(err, "");
}

#[test]
fn remove_without_a_terminal_refuses_and_keeps_it() {
    let setup = Setup::new();
    install_fixture(
        &setup.home(),
        &setup.source(
            "aaa",
            &manifest(NAME_A),
            &[provider("p", &["http://127.0.0.1:1/v1"])],
        ),
    );
    let mut unread = Unread;
    let (err, got) = run_remove(&setup.home(), NAME_A, false, false, &mut unread);
    let failure = got.unwrap_err();
    assert!(
        matches!(&failure, CliError::NobodyToAsk { .. }),
        "expected NobodyToAsk, got {failure:?}"
    );
    assert_eq!(failure.code(), ErrorCode::Usage);
    assert!(err.is_empty(), "{err}");
    assert!(setup.home().join("extensions").join(SLUG_A).exists());
}

#[test]
fn management_diagnostics_name_fields_codes_versions_and_settings() {
    let mut failures = Vec::new();
    for (label, field, provider_file) in
        [("manifest", "version", false), ("provider", "name", true)]
    {
        let setup = Setup::new();
        let mut value = if provider_file {
            provider("p", &["http://127.0.0.1:1/v1"])
        } else {
            manifest(NAME_A)
        };
        value.as_object_mut().unwrap().remove(field);
        let source = if provider_file {
            let source = setup.source(
                "aaa",
                &manifest(NAME_A),
                &[provider("p", &["http://127.0.0.1:1/v1"])],
            );
            write_file(&source.join("providers/p.json"), &value.to_string());
            source
        } else {
            setup.source("aaa", &value, &[])
        };
        let (_, got) = run_install(
            &setup.home(),
            Request::Path(source),
            &Origin::github(),
            false,
            &mut Unread,
        );
        let error = got.unwrap_err().to_string();
        if !error.contains(field) || !error.contains(".json") {
            failures.push(format!("{label} missing {field}: {error}"));
        }
    }
    for (field, value) in [
        ("api", serde_json::json!(999)),
        ("fiber", serde_json::json!("999.0.0")),
    ] {
        let setup = Setup::new();
        let mut value_manifest = manifest(NAME_A);
        value_manifest[field] = value;
        let source = setup.source("aaa", &value_manifest, &[]);
        let (_, got) = run_install(
            &setup.home(),
            Request::Path(source),
            &Origin::github(),
            false,
            &mut Unread,
        );
        let error = got.unwrap_err();
        if !error.to_string().contains("extension_incompatible") {
            failures.push(format!(
                "{field} compatibility display (code {:?}): {error}",
                error.code()
            ));
        }
    }
    let setup = Setup::new();
    install_fixture(&setup.home(), &setup.source("aaa", &manifest(NAME_A), &[]));
    let (summary, got) = run_remove(
        &setup.home(),
        NAME_A,
        false,
        true,
        &mut io::Cursor::new(b"n\n"),
    );
    assert_eq!(got.unwrap(), 1);
    let key = format!("extensions.\"{NAME_A}\".enabled");
    if !summary.contains(&key) {
        failures.push(format!("removal missing {key}: {summary}"));
    }
    let setup = Setup::new();
    let repo = fakes::git::repo("management-diagnostics-version");
    let mut value = manifest(NAME_A);
    value["version"] = serde_json::json!("1.0.0");
    write_file(&repo.path().join("extension.json"), &value.to_string());
    fakes::git::git(repo.path(), &["add", "."]);
    fakes::git::git(repo.path(), &["commit", "-qm", "fixture"]);
    fakes::git::git(repo.path(), &["tag", "v1.0.0"]);
    let path = repo.path().to_owned();
    let origin = Origin::new("git", move |_| format!("file://{}", path.display()));
    assert_eq!(
        run_install(
            &setup.home(),
            Request::Install(NAME_A.into()),
            &origin,
            false,
            &mut Unread
        )
        .1
        .unwrap(),
        0
    );
    let (before, got) = run_list(&setup.home());
    got.unwrap();
    assert_eq!(
        run_install(
            &setup.home(),
            Request::Reinstall(NAME_A.into()),
            &origin,
            false,
            &mut Unread
        )
        .1
        .unwrap(),
        0
    );
    let (after, got) = run_list(&setup.home());
    got.unwrap();
    if before != after {
        failures.push(format!(
            "version changed: before={before:?}, after={after:?}"
        ));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn remove_declined_removes_nothing_and_exits_one() {
    let setup = Setup::new();
    install_fixture(
        &setup.home(),
        &setup.source(
            "aaa",
            &manifest(NAME_A),
            &[provider("p", &["http://127.0.0.1:1/v1"])],
        ),
    );
    let mut input = io::Cursor::new(b"n\n".to_vec());
    let (err, got) = run_remove(&setup.home(), NAME_A, false, true, &mut input);
    assert_eq!(got.unwrap(), 1);
    assert!(err.ends_with("fiber: nothing was removed.\n"), "{err}");
    assert!(setup.home().join("extensions").join(SLUG_A).exists());
}

#[test]
fn remove_of_a_name_not_installed_fails() {
    let setup = Setup::new();
    let mut unread = Unread;
    let (_, got) = run_remove(&setup.home(), NAME_A, false, false, &mut unread);
    let failure = got.unwrap_err();
    assert!(
        matches!(&failure, CliError::Extensions(_)),
        "expected Extensions, got {failure:?}"
    );
    assert_eq!(failure.code(), ErrorCode::ExtensionNotInstalled);
}

#[test]
fn list_prints_damaged_directories_then_each_extension_with_its_commit() {
    let setup = Setup::new();
    fs::create_dir_all(setup.home().join("extensions").join("broken")).unwrap();
    install_fixture(
        &setup.home(),
        &setup.source(
            "aaa",
            &manifest(NAME_A),
            &[provider("p", &["http://127.0.0.1:1/v1"])],
        ),
    );
    install_fixture(
        &setup.home(),
        &setup.source(
            "bbb",
            &manifest(NAME_B),
            &[provider("p", &["http://127.0.0.1:1/v1"])],
        ),
    );
    let record = setup
        .home()
        .join("extensions")
        .join(SLUG_B)
        .join(".fiber.json");
    let mut json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&record).unwrap()).unwrap();
    json["source"] = serde_json::json!({"commit": "0123abcd"});
    fs::write(&record, json.to_string()).unwrap();
    let (out, got) = run_list(&setup.home());
    got.unwrap();
    assert_eq!(
        out,
        format!("{BROKEN_DISPLAY}\n{NAME_A} v1.0.0 local\n{NAME_B} v1.0.0 0123abcd\n")
    );
}

#[test]
fn list_of_an_empty_home_prints_nothing() {
    let setup = Setup::new();
    let (out, got) = run_list(&setup.home());
    got.unwrap();
    assert_eq!(out, "");
}

/// The child's marker: set, the test runs one public wrapper and exits
/// with its code.
const CHILD: &str = "FIBER_CLI_EXTENSION_CHILD";

/// The path the `install` child installs, on the command only: the child
/// cannot otherwise know the source the parent built.
const CHILD_SOURCE: &str = "FIBER_CLI_EXTENSION_SOURCE";

/// How long a child may run before the test kills it and fails.
const CHILD_DEADLINE: Duration = Duration::from_secs(50);

/// The child's stdout before the test's own lines: the libtest harness
/// writes its prelude, then names the running test before it runs. No
/// result line ever follows, since the child exits from inside the
/// test. Fails the test when either marker is absent, so a harness
/// change is loud rather than a false pass.
fn strip_prelude<'a>(out: &'a str, name: &str) -> &'a str {
    const PRELUDE: &str = "running 1 test\n";
    let rest = match out.find(PRELUDE) {
        Some(at) => &out[at + PRELUDE.len()..],
        None => panic!("the child wrote no libtest prelude: {out:?}"),
    };
    match rest.strip_prefix(&format!("test {name} ... ")) {
        Some(command) => command,
        None => panic!("the child wrote no test line: {rest:?}"),
    }
}

fn child_test_name(case: &str) -> &'static str {
    match case {
        "list" => "list_command_gives_its_exit_code",
        "install" => "install_command_gives_its_exit_code",
        "update-one" => "update_one_command_gives_its_exit_code",
        "update-all" => "update_all_commands_give_their_exit_code",
        "remove" => "remove_command_gives_its_exit_code",
        "reinstall" => "reinstall_command_gives_its_exit_code",
        "install-by-name" => "install_by_name_command_gives_its_exit_code",
        unknown => panic!("unknown extension child case: {unknown}"),
    }
}

#[track_caller]
fn run_case(case: &str) {
    if let Ok(child_case) = std::env::var(CHILD) {
        assert_eq!(child_case, case);
        let clock = fakes::clock::FakeClock::new();
        let code = match child_case.as_str() {
            "list" => super::extension_list(&*clock),
            "install" => super::extension_install(
                &std::env::var(CHILD_SOURCE).unwrap(),
                false,
                FIBER_VERSION,
                &*clock,
            ),
            "update-one" => super::extension_update_with_bases(
                Some(NAME_A),
                FIBER_VERSION,
                None,
                &super::ReleaseBases::production(),
                &*clock,
            ),
            "update-all" => super::extension_update_with_bases(
                None,
                FIBER_VERSION,
                None,
                &super::ReleaseBases::production(),
                &*clock,
            ),
            "remove" => super::extension_remove(NAME_A, true, &*clock),
            "reinstall" => super::extension_reinstall(NAME_A, FIBER_VERSION, &*clock),
            "install-by-name" => super::extension_install(
                "github.com/acme/fiber-acme",
                false,
                FIBER_VERSION,
                &*clock,
            ),
            unknown => panic!("unknown extension child case: {unknown}"),
        };
        std::process::exit(code);
    }
    let setup = Setup::new();
    let source = setup.source(
        "aaa",
        &manifest(NAME_A),
        &[provider("p", &["http://127.0.0.1:1/v1"])],
    );
    let test_name = child_test_name(case);
    // Each case's home, prepared by the parent through the private
    // functions; no variable is set in the test process itself.
    let home = setup.root.path().join(format!("home-{case}"));
    ::support::private_fs::create_private_dir(&home).unwrap();
    if case != "install" && case != "install-by-name" {
        install_fixture(&home, &source);
    }
    let full_test_name = format!(
        "{}::{test_name}",
        module_path!().split_once("::").unwrap().1
    );
    let output = fakes::rerun_prepared(
        &full_test_name,
        &[(CHILD, case)],
        Deadline::after(CHILD_DEADLINE),
        |command| {
            command.env("FIBER_HOME", &home).env(CHILD_SOURCE, &source);
            if case == "install-by-name" {
                // No `git` on the path: the install fails before any fetch.
                command.env("PATH", "");
            }
        },
    );
    let stdout_text = String::from_utf8(output.stdout).unwrap();
    let stdout = strip_prelude(&stdout_text, &full_test_name);
    let stderr = String::from_utf8(output.stderr).unwrap();
    match case {
        "list" => {
            assert_eq!(output.status.code(), Some(0), "{case}: {stderr}");
            assert_eq!(stdout, format!("{NAME_A} v1.0.0 local\n"));
            assert_eq!(stderr, "");
        }
        "install" => {
            assert_eq!(output.status.code(), Some(0), "{case}: {stderr}");
            assert_eq!(stdout, "");
            assert_eq!(stderr, format!("fiber: installed {NAME_A}\n"));
            assert!(
                home.join("extensions")
                    .join(SLUG_A)
                    .join(".fiber.json")
                    .exists()
            );
        }
        "update-one" | "update-all" => {
            assert_eq!(output.status.code(), Some(0), "{case}: {stderr}");
            assert_eq!(stdout, "");
            assert_eq!(stderr, format!("fiber: installed {NAME_A}\n"));
        }
        "reinstall" => {
            assert_eq!(output.status.code(), Some(0), "{case}: {stderr}");
            assert_eq!(stdout, "");
            assert_eq!(stderr, format!("fiber: installed {NAME_A}\n"));
        }
        "remove" => {
            assert_eq!(output.status.code(), Some(0), "{case}: {stderr}");
            assert_eq!(stdout, "");
            assert_eq!(stderr, format!("fiber: removed {NAME_A}\n"));
            assert!(!home.join("extensions").join(SLUG_A).exists());
        }
        "install-by-name" => {
            assert_eq!(output.status.code(), Some(2), "{case}: {stderr}");
            assert!(stderr.contains("Install git"), "{stderr}");
        }
        _ => unreachable!("every case has its own test"),
    }
}

#[test]
fn list_command_gives_its_exit_code() {
    run_case("list");
}

#[test]
fn install_command_gives_its_exit_code() {
    run_case("install");
}

#[test]
fn update_one_command_gives_its_exit_code() {
    run_case("update-one");
}

#[test]
fn update_all_commands_give_their_exit_code() {
    run_case("update-all");
}

#[test]
fn remove_command_gives_its_exit_code() {
    run_case("remove");
}

#[test]
fn reinstall_command_gives_its_exit_code() {
    run_case("reinstall");
}

#[test]
fn install_by_name_command_gives_its_exit_code() {
    run_case("install-by-name");
}

/// Set in the child that deletes its working directory before running one
/// entry point: the value names the entry point. The child prints the
/// bare directory-read error on stdout, then runs the entry point and
/// exits with its code, so the parent can compare the printed `fiber: `
/// line against the bare text without leaving its own directory.
const DIR_CHILD: &str = "FIBER_CLI_EXTENSION_DIR_CHILD";

fn dir_child_test_name(case: &str) -> &'static str {
    match case {
        "install-dir" => "install_with_project_in_a_deleted_directory_names_the_bare_error",
        "remove-dir" => "remove_in_a_deleted_directory_names_the_bare_error",
        "list-dir" => "list_in_a_deleted_directory_names_the_bare_error",
        unknown => panic!("unknown extension directory child case: {unknown}"),
    }
}

#[track_caller]
#[allow(clippy::print_stdout, reason = "the parent test reads this line")]
fn run_dir_case(case: &str) {
    if let Ok(child_case) = std::env::var(DIR_CHILD) {
        assert_eq!(child_case, case);
        let dir =
            std::env::temp_dir().join(format!("fiber-extcwd-{}-{child_case}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        std::env::set_current_dir(&dir).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        // The bare text the parent compares stderr against, read here in
        // the child: the parent never leaves its own directory.
        println!("{}", std::env::current_dir().unwrap_err());
        let clock = fakes::clock::FakeClock::new();
        let code = match child_case.as_str() {
            "install-dir" => {
                super::extension_install("github.com/acme/fiber-acme", true, FIBER_VERSION, &*clock)
            }
            "remove-dir" => super::extension_remove("github.com/acme/fiber-acme", false, &*clock),
            _ => super::extension_list(&*clock),
        };
        std::process::exit(code);
    }
    let setup = Setup::new();
    let full_test_name = format!(
        "{}::{}",
        module_path!().split_once("::").unwrap().1,
        dir_child_test_name(case)
    );
    let output = fakes::rerun_prepared(
        &full_test_name,
        &[(DIR_CHILD, case)],
        Deadline::after(CHILD_DEADLINE),
        |command| {
            command.env("FIBER_HOME", setup.home());
        },
    );
    let stdout_text = String::from_utf8(output.stdout).unwrap();
    let stdout = strip_prelude(&stdout_text, &full_test_name);
    let stderr = String::from_utf8(output.stderr).unwrap();
    // The `IoFailed` exit through the real conversion, whatever its number.
    let converted =
        contract::shapes::Failure::from(&CliError::ExtensionDirectory(io::Error::other("probe")));
    assert_eq!(
        output.status.code(),
        Some(doors::exit_code(&converted)),
        "{case}: {stderr}"
    );
    // Exactly the bare error after `fiber: `: wiring a site to
    // `CurrentDirectory` prints its prefix and fails here.
    assert_eq!(stderr, format!("fiber: {stdout}"));
}

#[test]
fn install_with_project_in_a_deleted_directory_names_the_bare_error() {
    run_dir_case("install-dir");
}

#[test]
fn remove_in_a_deleted_directory_names_the_bare_error() {
    run_dir_case("remove-dir");
}

#[test]
fn list_in_a_deleted_directory_names_the_bare_error() {
    run_dir_case("list-dir");
}

#[test]
fn install_summary_lists_a_lua_only_declared_provider() {
    let setup = Setup::new();
    let mut declared = manifest(NAME_A);
    declared["providers"] = serde_json::json!({"p": ["http://b.test/v1", "http://a.test/v1"]});
    let source = setup.source("aaa", &declared, &[]);
    let mut input = io::Cursor::new(b"n\n".to_vec());
    let (err, _) = run_install(
        &setup.home(),
        Request::Path(source),
        &Origin::github(),
        true,
        &mut input,
    );
    assert!(
        err.contains("Provider p: http://a.test/v1, http://b.test/v1\n"),
        "{err}"
    );
}

/// A debug path install logs the binary request without its manifest-declared
/// path to the pid-named CLI log: the commit downloads it through the plan's
/// sink.
#[test]
fn a_debug_path_install_omits_the_manifest_binary_path() {
    let setup = Setup::new();
    let body = b"binary-bytes".to_vec();
    let server =
        fakes::ProviderServer::start([fakes::Response::status(200, body.clone())]).unwrap();
    let url = format!("{}/bin", server.url());
    let mut manifest = manifest("example.com/acme/tool");
    manifest["binaries"] = serde_json::json!({
        extensions::platform(): {"url": url, "sha256": fakes::ustar::sha256(&body)},
    });
    let source = setup.source("tool", &manifest, &[]);
    fs::write(
        setup.home().join("config.json"),
        serde_json::json!({"diagnostics": {"level": "debug"}}).to_string(),
    )
    .unwrap();
    struct Read;
    impl std::io::Read for Read {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Ok(0)
        }
    }
    impl BufRead for Read {
        fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
            Ok(&[])
        }
        fn consume(&mut self, _amount: usize) {}
    }
    let (_, got) = run_install(
        &setup.home(),
        Request::Path(source),
        &Origin::github(),
        false,
        &mut Read,
    );
    assert_eq!(got.unwrap(), 0);
    let name = format!("cli-{}.log", std::process::id());
    let text = fs::read_to_string(setup.home().join("logs").join(&name)).unwrap();
    let host = server.url().trim_start_matches("http://").to_owned();
    let requests: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|line: &serde_json::Value| line["code"] == "http_request")
        .filter(|line: &serde_json::Value| {
            line["data"].get("host").and_then(|host| host.as_str()) == Some(host.as_str())
        })
        .collect();
    // `docs/state.md`, "What each part holds": one line per actual request;
    // manifest-binary paths are omitted.
    assert_eq!(requests.len(), 1, "one line per binary: {requests:?}");
    let data = &requests[0]["data"];
    assert_eq!(data["purpose"], "extension_release", "{data}");
    assert_eq!(data["host"], host, "{data}");
    assert!(data.get("path").is_none(), "{data}");
    assert_eq!(data["status"], 200, "{data}");
    assert_eq!(data["response_bytes"], body.len(), "{data}");
    assert_eq!(requests[0]["process"], "cli");
}

const ARCHIVE_MEMORY: &str = "github.com/aakshintala/fiber/extensions/memory";
const ARCHIVE_EXPORT: &str = "github.com/aakshintala/fiber/extensions/export";
const ARCHIVE_RELEASE: &str = "0.2.0";
const ARCHIVE_RELEASE_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn archive_extension_manifest(name: &str, version: &str) -> String {
    serde_json::json!({
        "name": name,
        "version": version,
        "fiber": FIBER_VERSION,
        "api": 1,
    })
    .to_string()
}

fn serve_extension_archive(version: &str, manifests: &[(&str, &str)]) -> fakes::ProviderServer {
    serve_extension_archive_with_latest(version, manifests, &format!("/releases/tag/v{version}"))
}

fn serve_extension_archive_with_latest(
    version: &str,
    manifests: &[(&str, &str)],
    latest_path: &str,
) -> fakes::ProviderServer {
    let archive_members: Vec<_> = manifests
        .iter()
        .map(|(short, manifest)| {
            (
                header(
                    &format!("{short}/extension.json"),
                    b'0',
                    manifest.len() as u64,
                    0o644,
                    "",
                ),
                manifest.as_bytes(),
            )
        })
        .collect();
    let archive_bytes = gzip(&archive(&archive_members));
    let tag = format!("v{version}");
    let ok = |body: Vec<u8>| fakes::Response::status(200, body);
    let mut latest = fakes::Response::status(302, "");
    latest
        .headers
        .push(("location".to_owned(), latest_path.to_owned()));
    let routes = [
        ("/releases/latest".to_owned(), latest),
        (format!("/releases/tag/{tag}"), ok(Vec::new())),
        ("/releases/tag/v0.1.0".to_owned(), ok(Vec::new())),
        ("/releases".to_owned(), ok(Vec::new())),
        (
            format!("/releases/download/{tag}/fiber-extensions.tar.gz"),
            ok(archive_bytes.clone()),
        ),
        (
            format!("/releases/download/{tag}/fiber-extensions.tar.gz.sha256"),
            ok(sha(&archive_bytes).into_bytes()),
        ),
        (
            format!("/commits/{tag}"),
            ok(serde_json::json!({ "sha": ARCHIVE_RELEASE_COMMIT })
                .to_string()
                .into_bytes()),
        ),
    ];
    fakes::ProviderServer::start_routed(
        routes
            .iter()
            .map(|(path, response)| (path.as_str(), response.clone())),
        fakes::Response::status(404, "not found"),
    )
    .unwrap()
}

fn install_local_extension(setup: &Setup, short: &str, name: &str) -> PathBuf {
    let source = setup.source(
        short,
        &serde_json::json!({
            "name": name,
            "version": "v0.1.0",
            "fiber": FIBER_VERSION,
            "api": 1,
        }),
        &[],
    );
    install_fixture(&setup.home(), &source);
    source
}

fn install_first_party_git_members(setup: &Setup, members: &[(&str, &str)]) {
    const TAG: &str = "v0.1.0";
    let repo = setup.root.path().join("first-party-repo");
    fs::create_dir_all(&repo).unwrap();
    for (short, name) in members {
        write_file(
            &repo.join("extensions").join(short).join("extension.json"),
            &serde_json::json!({
                "name": name,
                "version": TAG,
                "fiber": FIBER_VERSION,
                "api": 1,
            })
            .to_string(),
        );
    }
    fakes::git::git(&repo, &["init", "--quiet"]);
    fakes::git::git(&repo, &["add", "."]);
    fakes::git::git(&repo, &["commit", "--quiet", "-m", TAG]);
    fakes::git::git(&repo, &["tag", TAG]);
    let origin_repo = repo.clone();
    let origin = Origin::new("git", move |name| {
        assert_eq!(name, "github.com/aakshintala/fiber");
        format!("file://{}", origin_repo.display())
    });
    let clock = fakes::clock::FakeClock::new();
    for (_, name) in members {
        extensions::plan(
            &setup.home(),
            &Request::Install((*name).to_owned()),
            FIBER_VERSION,
            &origin,
            clock.as_ref(),
        )
        .unwrap()
        .commit()
        .unwrap();
    }
}

fn install_git_extension(setup: &Setup) -> (PathBuf, Origin) {
    let source = setup.source("third-party", &manifest(NAME_A), &[]);
    fakes::git::git(&source, &["init", "--quiet"]);
    fakes::git::git(&source, &["add", "."]);
    fakes::git::git(&source, &["commit", "--quiet", "-m", "v1.0.0"]);
    fakes::git::git(&source, &["tag", "v1.0.0"]);
    let repo = source.clone();
    let origin = Origin::new("git", move |name| {
        assert_eq!(name, NAME_A);
        format!("file://{}", repo.display())
    });
    let clock = fakes::clock::FakeClock::new();
    extensions::plan(
        &setup.home(),
        &Request::Install(NAME_A.into()),
        FIBER_VERSION,
        &origin,
        clock.as_ref(),
    )
    .unwrap()
    .commit()
    .unwrap();
    (source, origin)
}

fn publish_git_extension(source: &Path) {
    write_file(
        &source.join("extension.json"),
        &serde_json::json!({
            "name": NAME_A,
            "version": "v1.1.0",
            "fiber": FIBER_VERSION,
            "api": 1,
        })
        .to_string(),
    );
    fakes::git::git(source, &["add", "."]);
    fakes::git::git(source, &["commit", "--quiet", "-m", "v1.1.0"]);
    fakes::git::git(source, &["tag", "v1.1.0"]);
}

fn run_release_extension_update(
    home: &Path,
    name: Option<&str>,
    bases: &ReleaseBases,
    origin: &Origin,
    terminal: bool,
    input: &mut dyn BufRead,
) -> (String, Result<i32, CliError>) {
    let clock = fakes::clock::FakeClock::new();
    let mut err = Vec::new();
    let got = super::update_from_channel(
        home,
        name,
        ExtensionUpdateContext {
            fiber_version: FIBER_VERSION,
            running_commit: None,
            channel: Channel::Stable,
            bases,
            origin,
            clock: clock.as_ref(),
        },
        Io {
            terminal,
            input,
            err: &mut err,
        },
    );
    (String::from_utf8(err).unwrap(), got)
}

#[test]
fn archive_extension_update_named_uses_archive_and_leaves_other_first_party_member_alone() {
    let setup = Setup::new();
    install_first_party_git_members(
        &setup,
        &[("memory", ARCHIVE_MEMORY), ("export", ARCHIVE_EXPORT)],
    );
    let memory = archive_extension_manifest(ARCHIVE_MEMORY, ARCHIVE_RELEASE);
    let export = archive_extension_manifest(ARCHIVE_EXPORT, ARCHIVE_RELEASE);
    let server =
        serve_extension_archive(ARCHIVE_RELEASE, &[("memory", &memory), ("export", &export)]);
    let bases = ReleaseBases {
        web: server.url(),
        api: server.url(),
    };
    let origin = Origin::new("fiber-no-such-git-program", |repo| repo.to_owned());
    let (err, result) = run_release_extension_update(
        &setup.home(),
        Some("memory"),
        &bases,
        &origin,
        false,
        &mut Unread,
    );

    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(
        err,
        format!("fiber: installed {ARCHIVE_MEMORY}\n"),
        "a headless named update reports its committed extension"
    );
    assert_eq!(
        extensions::list(&setup.home(), &fakes::clock::SystemClock)
            .unwrap()
            .installed
            .iter()
            .find(|item| item.name == ARCHIVE_MEMORY)
            .unwrap()
            .version,
        ARCHIVE_RELEASE
    );
    assert_eq!(
        extensions::list(&setup.home(), &fakes::clock::SystemClock)
            .unwrap()
            .installed
            .iter()
            .find(|item| item.name == ARCHIVE_EXPORT)
            .unwrap()
            .version,
        "0.1.0"
    );
    let paths: Vec<String> = server
        .requests()
        .iter()
        .map(|request| request.path.clone())
        .collect();
    assert!(
        paths
            .iter()
            .any(|path| path.ends_with("fiber-extensions.tar.gz")),
        "the extension archive is fetched: {paths:?}"
    );
    assert!(
        paths
            .iter()
            .all(|path| !path.contains("fiber-docs") && !path.contains("fiber-x86")),
        "extension update fetches no binary or docs archive: {paths:?}"
    );
}

#[test]
fn archive_extension_update_all_reports_headless_first_party_and_git_members() {
    let setup = Setup::new();
    install_first_party_git_members(
        &setup,
        &[("memory", ARCHIVE_MEMORY), ("export", ARCHIVE_EXPORT)],
    );
    let (git_source, git_origin) = install_git_extension(&setup);
    publish_git_extension(&git_source);
    let memory = archive_extension_manifest(ARCHIVE_MEMORY, ARCHIVE_RELEASE);
    let export = archive_extension_manifest(ARCHIVE_EXPORT, ARCHIVE_RELEASE);
    let server =
        serve_extension_archive(ARCHIVE_RELEASE, &[("memory", &memory), ("export", &export)]);
    let bases = ReleaseBases {
        web: server.url(),
        api: server.url(),
    };
    let (err, result) =
        run_release_extension_update(&setup.home(), None, &bases, &git_origin, false, &mut Unread);

    assert_eq!(result.unwrap(), 0, "{err}");
    for name in [ARCHIVE_MEMORY, ARCHIVE_EXPORT, NAME_A] {
        let line = format!("fiber: installed {name}");
        assert_eq!(
            err.lines().filter(|candidate| *candidate == line).count(),
            1,
            "{err}"
        );
    }
    let listing = extensions::list(&setup.home(), &fakes::clock::SystemClock).unwrap();
    assert_eq!(
        listing
            .installed
            .iter()
            .find(|item| item.name == ARCHIVE_MEMORY)
            .unwrap()
            .version,
        ARCHIVE_RELEASE
    );
    assert_eq!(
        listing
            .installed
            .iter()
            .find(|item| item.name == NAME_A)
            .unwrap()
            .version,
        "1.1.0"
    );
    assert!(
        server
            .requests()
            .iter()
            .any(|request| request.path.ends_with("fiber-extensions.tar.gz")),
        "first-party members use the release archive"
    );
}

#[test]
fn archive_extension_update_decline_keeps_the_installed_member_unchanged() {
    let setup = Setup::new();
    install_first_party_git_members(&setup, &[("memory", ARCHIVE_MEMORY)]);
    let before = fs::read(setup.home().join("extensions/memory/extension.json")).unwrap();
    let memory = archive_extension_manifest(ARCHIVE_MEMORY, ARCHIVE_RELEASE);
    let server = serve_extension_archive(ARCHIVE_RELEASE, &[("memory", &memory)]);
    let bases = ReleaseBases {
        web: server.url(),
        api: server.url(),
    };
    let origin = Origin::new("fiber-no-such-git-program", |repo| repo.to_owned());
    let mut input = io::Cursor::new(b"n\n".to_vec());
    let (err, result) = run_release_extension_update(
        &setup.home(),
        Some("memory"),
        &bases,
        &origin,
        true,
        &mut input,
    );

    assert_eq!(result.unwrap(), 1, "{err}");
    assert!(err.contains("Go ahead?"), "{err}");
    assert!(err.ends_with("fiber: nothing was installed.\n"), "{err}");
    assert_eq!(
        fs::read(setup.home().join("extensions/memory/extension.json")).unwrap(),
        before,
        "declining happens before the archive member is committed"
    );
}

#[test]
fn first_party_archive_extension_rejects_unregistered_first_party_prefix_names() {
    assert!(first_party_archive_extension("memory"));
    assert!(!first_party_archive_extension(
        "github.com/aakshintala/fiber/extensions/notashort"
    ));
}

#[test]
fn extension_update_named_first_party_path_install_uses_its_recorded_path() {
    let setup = Setup::new();
    let source = install_local_extension(&setup, "memory", ARCHIVE_MEMORY);
    let server =
        fakes::ProviderServer::start([fakes::Response::status(500, "unexpected release fetch")])
            .unwrap();
    let bases = ReleaseBases {
        web: server.url(),
        api: server.url(),
    };
    let origin = Origin::new("fiber-no-such-git-program", |repo| repo.to_owned());
    let (err, result) = run_release_extension_update(
        &setup.home(),
        Some(ARCHIVE_MEMORY),
        &bases,
        &origin,
        false,
        &mut Unread,
    );

    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(err, format!("fiber: installed {ARCHIVE_MEMORY}\n"));
    assert!(
        server.requests().is_empty(),
        "path updates do not fetch releases"
    );
    let item = extensions::list(&setup.home(), &fakes::clock::SystemClock)
        .unwrap()
        .installed
        .into_iter()
        .find(|item| item.name == ARCHIVE_MEMORY)
        .unwrap();
    assert_eq!(
        item.provenance,
        extensions::Provenance::Path(fs::canonicalize(source).unwrap())
    );
}

#[test]
fn extension_update_all_keeps_first_party_path_installs_on_their_recorded_paths() {
    let setup = Setup::new();
    let memory = install_local_extension(&setup, "memory", ARCHIVE_MEMORY);
    let export = install_local_extension(&setup, "export", ARCHIVE_EXPORT);
    let server =
        fakes::ProviderServer::start([fakes::Response::status(500, "unexpected release fetch")])
            .unwrap();
    let bases = ReleaseBases {
        web: server.url(),
        api: server.url(),
    };
    let origin = Origin::new("fiber-no-such-git-program", |repo| repo.to_owned());
    let (err, result) =
        run_release_extension_update(&setup.home(), None, &bases, &origin, false, &mut Unread);

    assert_eq!(result.unwrap(), 0, "{err}");
    for name in [ARCHIVE_MEMORY, ARCHIVE_EXPORT] {
        assert_eq!(
            err.lines()
                .filter(|line| *line == format!("fiber: installed {name}"))
                .count(),
            1,
            "{err}"
        );
    }
    assert!(
        server.requests().is_empty(),
        "path updates do not fetch releases"
    );
    let listing = extensions::list(&setup.home(), &fakes::clock::SystemClock).unwrap();
    for (name, source) in [(ARCHIVE_MEMORY, memory), (ARCHIVE_EXPORT, export)] {
        let item = listing
            .installed
            .iter()
            .find(|item| item.name == name)
            .unwrap();
        assert_eq!(
            item.provenance,
            extensions::Provenance::Path(fs::canonicalize(source).unwrap())
        );
    }
}

#[test]
fn archive_extension_update_named_third_party_keeps_the_git_path() {
    let setup = Setup::new();
    let (git_source, origin) = install_git_extension(&setup);
    publish_git_extension(&git_source);
    let server =
        fakes::ProviderServer::start([fakes::Response::status(500, "unexpected release fetch")])
            .unwrap();
    let bases = ReleaseBases {
        web: server.url(),
        api: server.url(),
    };
    let (err, result) = run_release_extension_update(
        &setup.home(),
        Some(NAME_A),
        &bases,
        &origin,
        false,
        &mut Unread,
    );

    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(err, format!("fiber: installed {NAME_A}\n"));
    assert!(
        server.requests().is_empty(),
        "a third-party update uses Git only"
    );
    let item = extensions::list(&setup.home(), &fakes::clock::SystemClock)
        .unwrap()
        .installed
        .into_iter()
        .find(|item| item.name == NAME_A)
        .unwrap();
    assert_eq!(item.version, "1.1.0");
}

#[test]
fn stable_extension_update_without_stable_release_fails() {
    let setup = Setup::new();
    install_first_party_git_members(&setup, &[("memory", ARCHIVE_MEMORY)]);
    let manifest = archive_extension_manifest(ARCHIVE_MEMORY, "1.2.0");
    let server =
        serve_extension_archive_with_latest("1.2.0", &[("memory", &manifest)], "/releases");
    let bases = ReleaseBases {
        web: server.url(),
        api: server.url(),
    };
    let origin = Origin::new("fiber-no-such-git-program", |repo| repo.to_owned());
    let clock = fakes::clock::FakeClock::new();
    let result = super::update_from_channel(
        &setup.home(),
        Some("memory"),
        ExtensionUpdateContext {
            fiber_version: "1.2.0",
            running_commit: Some(ARCHIVE_RELEASE_COMMIT),
            channel: Channel::Stable,
            bases: &bases,
            origin: &origin,
            clock: clock.as_ref(),
        },
        Io {
            terminal: true,
            input: &mut Unread,
            err: &mut Vec::new(),
        },
    );
    assert!(matches!(
        result,
        Err(CliError::Extensions(extensions::Error::StableNoRelease))
    ));
}

/// A candidate reports a final version that has no release yet, so both
/// forms of update take the newest tag through git.
#[test]
fn a_candidate_update_moves_first_party_extensions_to_the_newest_git_tag() {
    for name in [Some("memory"), None] {
        let setup = Setup::new();
        install_first_party_git_members(&setup, &[("memory", ARCHIVE_MEMORY)]);
        let repo = setup.root.path().join("first-party-repo");
        write_file(
            &repo.join("extensions/memory/extension.json"),
            &archive_extension_manifest(ARCHIVE_MEMORY, "v0.2.0"),
        );
        fakes::git::git(&repo, &["add", "."]);
        fakes::git::git(&repo, &["commit", "--quiet", "-m", "v0.2.0"]);
        fakes::git::git(&repo, &["tag", "v0.2.0"]);
        let origin = Origin::new("git", move |_| format!("file://{}", repo.display()));
        let server = serve_extension_archive("1.1.0", &[]);
        let bases = ReleaseBases {
            web: server.url(),
            api: server.url(),
        };
        let clock = fakes::clock::FakeClock::new();
        let mut err = Vec::new();
        let result = super::update_from_channel(
            &setup.home(),
            name,
            ExtensionUpdateContext {
                fiber_version: "1.2.0",
                running_commit: Some(ARCHIVE_RELEASE_COMMIT),
                channel: Channel::Stable,
                bases: &bases,
                origin: &origin,
                clock: clock.as_ref(),
            },
            Io {
                terminal: false,
                input: &mut Unread,
                err: &mut err,
            },
        );
        let err = String::from_utf8(err).unwrap();
        assert_eq!(result.unwrap(), 0, "{name:?}: {err}");
        let listing = extensions::list(&setup.home(), &fakes::clock::SystemClock).unwrap();
        assert_eq!(listing.installed[0].version, "0.2.0", "{name:?}: {err}");
    }
}
