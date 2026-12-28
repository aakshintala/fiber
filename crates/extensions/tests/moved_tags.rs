//! A moved version tag must not replace code the person already installed.
mod common;

use std::fs;
use std::path::PathBuf;

use common::{Repos, Setup, manifest};
use extensions::{Origin, Provenance, Request};
use fakes::git::git;
use serde_json::json;

const NAME: &str = "example.com/acme/ext";
const FIBER: &str = "0.1.0";

fn repository(setup: &Setup, name: &str) -> PathBuf {
    setup.root().join("repos").join(name.replace('/', "-"))
}

fn files(setup: &Setup, name: &str) -> PathBuf {
    setup.home().join("extensions").join(config::dir_name(name))
}

fn install(setup: &Setup, origin: &Origin, name: &str) -> Result<Vec<String>, extensions::Error> {
    extensions::plan(
        &setup.home(),
        &Request::Install(name.into()),
        FIBER,
        origin,
        &fakes::clock::SystemClock,
    )?
    .commit()
}

#[test]
fn named_all_and_repeat_install_keep_moved_code_and_record_the_request() {
    fakes::within(
        "moved tag requests",
        fakes::Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
        || {
            for request in [
                Request::Update(NAME.into()),
                Request::UpdateAll(NAME.into()),
                Request::Install(NAME.into()),
            ] {
                let setup = Setup::new();
                let mut repos = Repos::new(&setup);
                let mut initial = manifest(NAME);
                initial["install"] = json!(["sh", "-c", "echo installed >> counter"]);
                repos.tag(NAME, "", "v1.0.0", &initial, &[("code", "original")]);
                let original = repos.commit(NAME, "v1.0.0");
                let origin = repos.origin();
                install(&setup, &origin, NAME).unwrap();
                // Start as a dependency with a floor: named operations promote it
                // and clear that floor; update-all preserves the request bit.
                let record_file = files(&setup, NAME).join(".fiber.json");
                let mut record: serde_json::Value =
                    serde_json::from_str(&fs::read_to_string(&record_file).unwrap()).unwrap();
                record["requested"] = json!(false);
                record["floor"] = json!("v1.0.0");
                fs::write(&record_file, record.to_string()).unwrap();
                let mut moved = manifest(NAME);
                moved["install"] = json!(["sh", "-c", "echo moved >> counter"]);
                repos.tag(NAME, "", "", &moved, &[("code", "moved")]);
                git(&repository(&setup, NAME), &["tag", "-f", "v1.0.0"]);
                let candidate = repos.commit(NAME, "v1.0.0");
                let clock = fakes::clock::SystemClock;
                let plan =
                    extensions::plan(&setup.home(), &request, FIBER, &origin, &clock).unwrap();
                let notices: Vec<_> = plan.moved_tags().collect();
                assert_eq!(notices.len(), 1);
                assert_eq!(notices[0].name, NAME);
                assert_eq!(notices[0].installed, original);
                assert_eq!(notices[0].candidate, candidate);
                assert_eq!(plan.items().next().unwrap().staged(), files(&setup, NAME));
                assert!(plan.commit().unwrap().is_empty());
                assert_eq!(
                    fs::read_to_string(files(&setup, NAME).join("code")).unwrap(),
                    "original"
                );
                assert_eq!(
                    fs::read_to_string(files(&setup, NAME).join("counter")).unwrap(),
                    "installed\n"
                );
                let listing = extensions::list(&setup.home(), &clock).unwrap();
                let have = &listing.installed[0];
                assert_eq!(have.version, "v1.0.0");
                assert_eq!(have.provenance, Provenance::Git { commit: original });
                let all = matches!(request, Request::UpdateAll(_));
                assert_eq!(have.requested, !all);
                assert_eq!(
                    have.floor.as_deref(),
                    if all { Some("v1.0.0") } else { None }
                );
                // Only removal followed by install accepts the tag's new code.
                extensions::removal(&setup.home(), NAME, &clock)
                    .unwrap()
                    .commit()
                    .unwrap();
                install(&setup, &origin, NAME).unwrap();
                assert_eq!(
                    extensions::list(&setup.home(), &clock).unwrap().installed[0].provenance,
                    Provenance::Git { commit: candidate }
                );
                assert_eq!(
                    fs::read_to_string(files(&setup, NAME).join("code")).unwrap(),
                    "moved"
                );
                assert_eq!(
                    fs::read_to_string(files(&setup, NAME).join("counter")).unwrap(),
                    "moved\n"
                );
            }
        },
    );
}

#[test]
fn release_check_precedes_retention_but_a_matching_release_keeps_the_recorded_commit() {
    fakes::within(
        "release and moved tag precedence",
        fakes::Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
        || {
            let setup = Setup::new();
            let mut repos = Repos::new(&setup);
            let repo = "github.com/aakshintala/fiber";
            let name = "github.com/aakshintala/fiber/providers/muse";
            repos.tag(
                repo,
                "providers/muse",
                "v0.1.0",
                &manifest(name),
                &[("code", "original")],
            );
            let original = repos.commit(repo, "v0.1.0");
            let origin = repos.origin();
            install(&setup, &origin, "muse").unwrap();
            let before = fs::read(files(&setup, name).join(".fiber.json")).unwrap();
            repos.tag(
                repo,
                "providers/muse",
                "",
                &manifest(name),
                &[("code", "moved")],
            );
            git(&repository(&setup, repo), &["tag", "-f", "v0.1.0"]);
            let candidate = repos.commit(repo, "v0.1.0");
            let clock = fakes::clock::SystemClock;
            let request = Request::Install("muse".into());
            let error = match extensions::plan_with_release_commit(
                &setup.home(),
                &request,
                FIBER,
                Some(&original),
                &origin,
                &clock,
            ) {
                Ok(_) => panic!("mismatching release accepted"),
                Err(error) => error,
            };
            assert!(matches!(
                error,
                extensions::Error::ReleaseCommitMismatch { .. }
            ));
            assert_eq!(
                fs::read(files(&setup, name).join(".fiber.json")).unwrap(),
                before
            );
            let plan = extensions::plan_with_release_commit(
                &setup.home(),
                &request,
                FIBER,
                Some(&candidate),
                &origin,
                &clock,
            )
            .unwrap();
            assert_eq!(plan.moved_tags().count(), 1);
            plan.commit().unwrap();
            assert_eq!(
                fs::read_to_string(files(&setup, name).join("code")).unwrap(),
                "original"
            );
            assert_eq!(
                extensions::list(&setup.home(), &clock).unwrap().installed[0].provenance,
                Provenance::Git { commit: original }
            );
        },
    );
}
