//! Commit identity checks against local repositories (`docs/extensions.md`, "Versions").

mod common;

use common::{Repos, Setup, manifest};
use extensions::{Error, Request, plan_with_release_commit};

#[test]
fn own_release_tag_requires_the_running_release_commit() {
    fakes::within(
        "release commit check",
        fakes::Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
        || {
            let setup = Setup::new();
            let mut repos = Repos::new(&setup);
            let repo = "github.com/aakshintala/fiber";
            let name = "github.com/aakshintala/fiber/providers/muse";
            repos.tag(repo, "providers/muse", "v0.1.0", &manifest(name), &[]);
            let actual = repos.commit(repo, "v0.1.0");
            let origin = repos.origin();
            let clock = fakes::clock::SystemClock;
            let request = Request::Install("muse".into());
            let expected = "0000000000000000000000000000000000000000";
            let error = match plan_with_release_commit(
                &setup.home(),
                &request,
                "0.1.0",
                Some(expected),
                &origin,
                &clock,
            ) {
                Ok(_) => panic!("a mismatching release tag was accepted"),
                Err(error) => error,
            };
            assert!(
                matches!(&error, Error::ReleaseCommitMismatch { tag, expected: e, actual: a } if tag == "v0.1.0" && e == expected && a == &actual)
            );
            for text in ["v0.1.0", expected, &actual] {
                assert!(error.to_string().contains(text));
            }
            assert!(
                extensions::list(&setup.home(), &clock)
                    .unwrap()
                    .installed
                    .is_empty()
            );
            plan_with_release_commit(
                &setup.home(),
                &request,
                "0.1.0",
                Some(&actual),
                &origin,
                &clock,
            )
            .unwrap()
            .commit()
            .unwrap();
            let installed_before = extensions::list(&setup.home(), &clock).unwrap().installed;
            let error = match plan_with_release_commit(
                &setup.home(),
                &request,
                "0.1.0",
                Some(expected),
                &origin,
                &clock,
            ) {
                Ok(_) => panic!("a mismatching release tag was accepted on repeat install"),
                Err(error) => error,
            };
            assert!(matches!(error, Error::ReleaseCommitMismatch { .. }));
            assert_eq!(
                extensions::list(&setup.home(), &clock).unwrap().installed,
                installed_before
            );
            assert_eq!(
                installed_before[0].provenance,
                extensions::Provenance::Git { commit: actual }
            );
        },
    );
}

#[test]
fn no_identity_full_address_and_missing_own_tag_are_unchecked() {
    fakes::within(
        "unchecked git selections",
        fakes::Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
        || {
            for (typed, version, expected) in [
                ("muse", "0.1.0", None),
                (
                    "github.com/aakshintala/fiber/providers/muse",
                    "0.1.0",
                    Some("wrong"),
                ),
                ("muse", "0.2.0", Some("wrong")),
            ] {
                let setup = Setup::new();
                let mut repos = Repos::new(&setup);
                let repo = "github.com/aakshintala/fiber";
                let name = "github.com/aakshintala/fiber/providers/muse";
                repos.tag(repo, "providers/muse", "v0.1.0", &manifest(name), &[]);
                let origin = repos.origin();
                let clock = fakes::clock::SystemClock;
                plan_with_release_commit(
                    &setup.home(),
                    &Request::Install(typed.into()),
                    version,
                    expected,
                    &origin,
                    &clock,
                )
                .unwrap()
                .commit()
                .unwrap();
                let listing = extensions::list(&setup.home(), &clock).unwrap();
                assert_eq!(listing.installed[0].version, "v0.1.0");
                assert_eq!(
                    listing.installed[0].provenance,
                    extensions::Provenance::Git {
                        commit: repos.commit(repo, "v0.1.0")
                    }
                );
            }
        },
    );
}
