//! `resolve_channel` precedence (`docs/releasing.md`, "Updating"): the
//! flag beats `FIBER_CHANNEL`, and an empty or unset variable means
//! stable. An invalid non-empty value names itself.

#![allow(clippy::unwrap_used, reason = "a failing resolve is the test's")]

use super::*;

#[test]
fn resolve_channel_prefers_the_flag_over_the_environment() {
    assert_eq!(
        resolve_channel(Some(Channel::Stable), Some("nightly")),
        Ok(Channel::Stable)
    );
    assert_eq!(
        resolve_channel(Some(Channel::Nightly), Some("stable")),
        Ok(Channel::Nightly)
    );
    assert_eq!(
        resolve_channel(Some(Channel::Nightly), None),
        Ok(Channel::Nightly)
    );
}

#[test]
fn resolve_channel_reads_fiber_channel_without_a_flag() {
    assert_eq!(resolve_channel(None, None), Ok(Channel::Stable));
    assert_eq!(resolve_channel(None, Some("")), Ok(Channel::Stable));
    assert_eq!(resolve_channel(None, Some("stable")), Ok(Channel::Stable));
    assert_eq!(resolve_channel(None, Some("nightly")), Ok(Channel::Nightly));
}

#[test]
fn resolve_channel_rejects_any_other_value_naming_it() {
    let error = resolve_channel(None, Some("beta")).unwrap_err();
    assert!(error.to_string().contains("`beta`"), "{error}");
}

#[test]
fn full_update_reports_a_moved_git_tag_once_and_updates_archive_members() {
    fakes::within(
        "full update moved tag",
        fakes::Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
        || {
            let world = World::new("0.1.0", "0.2.0", "v0.2.0", None, OLD_BINARY);
            world.install_widget();
            let repo = world.root.path().join("widget");
            let original = fakes::git::git(&repo, &["rev-parse", "HEAD"]);
            fs::write(repo.join("changed"), "moved").unwrap();
            fakes::git::git(&repo, &["add", "."]);
            fakes::git::git(&repo, &["commit", "-qm", "moved"]);
            fakes::git::git(&repo, &["tag", "-f", "v1.0.0"]);
            let candidate = fakes::git::git(&repo, &["rev-parse", "HEAD"]);
            let fiber = world.fiber.clone();
            let origin = extensions::Origin::new("git", move |name| match name {
                "github.com/aakshintala/fiber" => format!("file://{}", fiber.display()),
                "github.com/acme/widget" => format!("file://{}", repo.display()),
                _ => panic!("unexpected repository {name}"),
            });
            let (result, text) = world.run_with_origin("0.1.0", Channel::Stable, &origin);
            assert_eq!(result.unwrap(), 0);
            assert_eq!(text.matches("tag moved").count(), 1);
            for expected in [
                "github.com/acme/widget",
                &original,
                &candidate,
                "keeping the installed commit",
            ] {
                assert!(text.contains(expected), "{text}");
            }
            assert!(
                !text.contains("fiber: installed github.com/acme/widget"),
                "{text}"
            );
            assert_eq!(member_version(&world.home), "0.2.0");
            assert!(
                !world
                    .home
                    .join("extensions/github.com-acme-widget/changed")
                    .exists()
            );
        },
    );
}

#[test]
fn production_bases_point_at_the_release_roots() {
    let bases = ReleaseBases::production();
    assert_eq!(bases.web, "https://github.com/aakshintala/fiber");
    assert_eq!(bases.api, "https://api.github.com/repos/aakshintala/fiber");
}

#[test]
fn archive_extension_update_uses_fiber_update_channel_and_release_selection() {
    let clock = fakes::clock::FakeClock::new();
    let observe = extensions::Observe {
        debug: None,
        clock: clock.as_ref(),
    };

    let below = World::new("0.1.0", "0.2.0", "v0.2.0", None, OLD_BINARY);
    assert_eq!(
        super::release_version(
            "0.1.0",
            Some(TAG_COMMIT),
            Channel::Stable,
            &below.bases(),
            &observe,
        )
        .unwrap(),
        (
            super::SelectedRelease {
                version: "0.2.0".to_owned(),
                commit: Some(TAG_COMMIT.to_owned()),
                ahead: false,
            },
            false
        )
    );
    let equal = World::new("0.1.0", "0.2.0", "v0.2.0", None, OLD_BINARY);
    assert_eq!(
        super::release_version(
            "0.2.0",
            Some(TAG_COMMIT),
            Channel::Stable,
            &equal.bases(),
            &observe,
        )
        .unwrap(),
        (
            super::SelectedRelease {
                version: "0.2.0".to_owned(),
                commit: Some(TAG_COMMIT.to_owned()),
                ahead: false,
            },
            true
        )
    );
    let older = World::new("0.1.0", "0.2.0", "v0.2.0", None, OLD_BINARY);
    assert_eq!(
        super::release_version(
            "0.3.0",
            Some(TAG_COMMIT),
            Channel::Stable,
            &older.bases(),
            &observe,
        )
        .unwrap(),
        (
            super::SelectedRelease {
                version: "0.3.0".to_owned(),
                commit: Some(TAG_COMMIT.to_owned()),
                ahead: true,
            },
            true
        )
    );

    let nightly_list = serde_json::json!([
        {"tag_name":"v0.2.0-nightly.20240102","prerelease":true,"draft":false}
    ]);
    let nightly = World::new(
        "0.1.0",
        "0.2.0-nightly.20240102",
        "v0.2.0",
        Some(nightly_list),
        OLD_BINARY,
    );
    assert_eq!(
        super::release_version(
            "0.1.0",
            Some(TAG_COMMIT),
            Channel::Nightly,
            &nightly.bases(),
            &observe,
        )
        .unwrap(),
        (
            super::SelectedRelease {
                version: "0.2.0-nightly.20240102".to_owned(),
                commit: Some(TAG_COMMIT.to_owned()),
                ahead: false,
            },
            false
        )
    );

    // A candidate behind the newest nightly takes that nightly's archive.
    let list = serde_json::json!([
        {"tag_name":"v1.3.0-nightly.20270101","prerelease":true,"draft":false}
    ]);
    let ahead = World::new(
        "0.1.0",
        "1.3.0-nightly.20270101",
        "v1.1.0",
        Some(list),
        OLD_BINARY,
    );
    let (selected, _) = super::release_version(
        "1.2.0",
        Some(RUNNING_COMMIT),
        Channel::Nightly,
        &ahead.bases(),
        &observe,
    )
    .unwrap();
    assert_eq!(selected.version, "1.3.0-nightly.20270101");
    assert!(!super::unpublished(&selected, Channel::Nightly, &ahead.bases(), &observe).unwrap());
}

// `update` runs against a fixture release server and a local fiber git
// stand-in (`docs/releasing.md`, "Updating"): the staged release replaces
// the running binary, moves installed first-party members and installs
// docs, while an already-newest binary keeps its bytes.

use std::fs;
use std::io::Cursor;
use std::path::PathBuf;

use fakes::ustar::{archive, gzip, header, sha256};

/// The triple `update` asks the fixture server for: a listed triple,
/// so [`super::run`]'s platform check maps it to itself and the stage
/// asks for the served archive.
const TRIPLE: &str = "x86_64-unknown-linux-musl";
const TAG_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
/// The running build's commit for a rebuilt release with the same version tag.
const RUNNING_COMMIT: &str = "fedcba9876543210fedcba9876543210fedcba98";

/// The bytes the fixture binary archive holds: the staged `fiber` binary.
const MARKER: &[u8] = b"new-fiber-binary";

/// The bytes the running binary holds before an update: replaced on a
/// newer target, untouched on the already-newest path.
const OLD_BINARY: &[u8] = b"old-fiber-binary";

/// The bytes the fixture binary archive holds for `fiber-keeper`.
const KEEPER_MARKER: &[u8] = b"new-fiber-keeper";

/// The bytes an installed `fiber-keeper` holds before a full update.
const OLD_KEEPER: &[u8] = b"old-fiber-keeper";

/// A release server for `install` and `stage`: archives for every version
/// in `archived`, the `/releases/latest` redirect to `redirect`, and the
/// nightly list `nightly` at `/releases`.
fn serve(
    archived: &[&str],
    redirect: &str,
    nightly: Option<serde_json::Value>,
    keeper: Option<&[u8]>,
) -> fakes::ProviderServer {
    let manifest = |version: &str| {
        serde_json::json!({
            "name": "github.com/aakshintala/fiber/providers/anthropic",
            "version": version,
            "fiber": "0.0.0",
            "api": 1,
        })
        .to_string()
    };
    let file = |name: &str, body: &[u8]| header(name, b'0', body.len() as u64, 0o644, "");
    let mut routes: Vec<(String, fakes::Response)> = Vec::new();
    for version in archived {
        let mut binaries = vec![(file("fiber", MARKER), MARKER)];
        if let Some(keeper) = keeper {
            binaries.push((file("fiber-keeper", keeper), keeper));
        }
        let binary = gzip(&archive(&binaries));
        let docs = gzip(&archive(&[(file("README.md", b"docs"), b"docs")]));
        let anthropic = manifest(version);
        let extensions = gzip(&archive(&[(
            file("anthropic/extension.json", anthropic.as_bytes()),
            anthropic.as_bytes(),
        )]));
        let ok = |body: Vec<u8>| fakes::Response::status(200, body);
        // One route per archive: every fetch runs once, against the
        // release the stage resolves.
        for (name, bytes) in [
            (format!("fiber-{TRIPLE}.tar.gz"), binary),
            ("fiber-docs.tar.gz".to_owned(), docs),
            ("fiber-extensions.tar.gz".to_owned(), extensions),
        ] {
            routes.push((
                format!("/releases/download/v{version}/{name}"),
                ok(bytes.clone()),
            ));
            routes.push((
                format!("/releases/download/v{version}/{name}.sha256"),
                ok(sha256(&bytes).into_bytes()),
            ));
        }
        routes.push((
            format!("/commits/v{version}"),
            ok(format!(r#"{{"sha":"{TAG_COMMIT}"}}"#).into_bytes()),
        ));
    }
    if let Some(entries) = nightly.as_ref().and_then(serde_json::Value::as_array) {
        for tag in entries
            .iter()
            .filter_map(|entry| entry.get("tag_name").and_then(serde_json::Value::as_str))
        {
            let path = format!("/commits/{tag}");
            if !routes.iter().any(|(route, _)| route == &path) {
                routes.push((
                    path,
                    fakes::Response::status(
                        200,
                        format!(r#"{{"sha":"{TAG_COMMIT}"}}"#).into_bytes(),
                    ),
                ));
            }
        }
    }
    let repository_releases = redirect == "/aakshintala/fiber/releases";
    let empty_release = redirect == "/releases" || repository_releases;
    let mut latest = fakes::Response::status(302, "");
    latest.headers.push((
        "location".to_owned(),
        if empty_release {
            redirect.to_owned()
        } else {
            format!("/releases/tag/{redirect}")
        },
    ));
    routes.push((
        if repository_releases {
            "/aakshintala/fiber/releases/latest".to_owned()
        } else {
            "/releases/latest".to_owned()
        },
        latest,
    ));
    if !empty_release {
        routes.push((
            format!("/releases/tag/{redirect}"),
            fakes::Response::status(200, ""),
        ));
    }
    if redirect == "/releases" {
        routes.push(("/releases".to_owned(), fakes::Response::status(200, "")));
    }
    if repository_releases {
        routes.push((
            "/aakshintala/fiber/releases".to_owned(),
            fakes::Response::status(200, ""),
        ));
    }
    if let Some(nightly) = nightly {
        routes.push((
            "/releases".to_owned(),
            fakes::Response::status(200, nightly.to_string()),
        ));
    }
    fakes::ProviderServer::start_routed(
        routes
            .iter()
            .map(|(path, response)| (path.as_str(), response.clone())),
        fakes::Response::status(404, "not found"),
    )
    .unwrap()
}

/// The fixture world: a fiber git stand-in tagged with the staged version,
/// a home with `install` at `install`, and a running binary holding
/// [`OLD_BINARY`].
struct World {
    root: fakes::TempDir,
    server: fakes::ProviderServer,
    fiber: PathBuf,
    home: PathBuf,
    binary: PathBuf,
    web_base: String,
    running_commit: String,
}

impl World {
    fn new(
        install: &str,
        stage: &str,
        redirect: &str,
        nightly: Option<serde_json::Value>,
        binary_bytes: &[u8],
    ) -> Self {
        Self::new_with_keeper(install, stage, redirect, nightly, binary_bytes, None, None)
    }

    fn new_with_keeper(
        install: &str,
        stage: &str,
        redirect: &str,
        nightly: Option<serde_json::Value>,
        binary_bytes: &[u8],
        release_keeper: Option<&[u8]>,
        installed_keeper: Option<&[u8]>,
    ) -> Self {
        let root = fakes::TempDir::new("fiber-cli-update");
        let fiber = root.path().join("fiber");
        fs::create_dir(&fiber).unwrap();
        fs::write(fiber.join("fiber.md"), "fiber").unwrap();
        // First-party members stage from the fiber repo's `providers/`
        // tree, replaced from the archives afterwards: the stand-in
        // carries the member the archives install.
        let manifest = serde_json::json!({
            "name": "github.com/aakshintala/fiber/providers/anthropic",
            "version": stage,
            "fiber": "0.0.0",
            "api": 1,
        })
        .to_string();
        let provider = fiber.join("providers").join("anthropic");
        fs::create_dir_all(&provider).unwrap();
        fs::write(provider.join("extension.json"), &manifest).unwrap();
        fakes::git::git(&fiber, &["init", "--quiet"]);
        fakes::git::git(&fiber, &["add", "."]);
        fakes::git::git(&fiber, &["commit", "--quiet", "-m", "fiber"]);
        fakes::git::git(&fiber, &["tag", &format!("v{install}")]);
        if stage != install {
            fakes::git::git(&fiber, &["tag", &format!("v{stage}")]);
        }
        let server = serve(&[install, stage], redirect, nightly, release_keeper);
        let web_base = if redirect == "/aakshintala/fiber/releases" {
            format!("{}/aakshintala/fiber", server.url())
        } else {
            server.url()
        };
        let home = root.path().join("home");
        let base = format!("{}/releases", server.url());
        let commit = fakes::git::git(&fiber, &["rev-parse", "HEAD"]);
        extensions::install_release_observed(
            &home,
            &extensions::Release {
                base,
                version: install.into(),
                commit: commit.trim().into(),
            },
            &fakes::clock::SystemClock,
            &extensions::Observe {
                debug: None,
                clock: &fakes::clock::SystemClock,
            },
        )
        .unwrap();
        let bindir = root.path().join("bin");
        fs::create_dir(&bindir).unwrap();
        let binary = bindir.join("fiber");
        fs::write(&binary, binary_bytes).unwrap();
        if let Some(keeper) = installed_keeper {
            fs::write(bindir.join("fiber-keeper"), keeper).unwrap();
        }
        Self {
            root,
            server,
            fiber,
            home,
            binary,
            web_base,
            running_commit: TAG_COMMIT.to_owned(),
        }
    }

    fn bases(&self) -> ReleaseBases {
        ReleaseBases {
            web: self.web_base.clone(),
            api: self.server.url(),
        }
    }

    fn origin(&self) -> extensions::Origin {
        let fiber = self.fiber.clone();
        extensions::Origin::new("git", move |repo| {
            assert_eq!(repo, "github.com/aakshintala/fiber");
            format!("file://{}", fiber.display())
        })
    }

    fn no_git_origin(&self) -> extensions::Origin {
        extensions::Origin::new("fiber-no-such-git-program", |repo| repo.to_owned())
    }

    fn run_with_origin(
        &self,
        running: &str,
        channel: Channel,
        origin: &extensions::Origin,
    ) -> (Result<i32, CliError>, String) {
        let mut err = Vec::new();
        let result = super::run(
            &self.home,
            running,
            Some(self.running_commit.as_str()),
            TRIPLE,
            channel,
            &self.bases(),
            &fakes::clock::SystemClock,
            Io {
                terminal: false,
                input: &mut Cursor::new(b"".as_slice()),
                err: &mut err,
            },
            &self.binary,
            origin,
            &|from, to| std::fs::rename(from, to),
            &Self::no_restart,
        );
        (result, String::from_utf8(err).unwrap())
    }

    fn install_widget(&self) {
        let name = "github.com/acme/widget";
        let repo = self.root.path().join("widget");
        fs::create_dir(&repo).unwrap();
        fs::write(
            repo.join("extension.json"),
            serde_json::json!({
                "name": name,
                "version": "1.0.0",
                "fiber": "0.0.0",
                "api": 1,
            })
            .to_string(),
        )
        .unwrap();
        fakes::git::git(&repo, &["init", "--quiet"]);
        fakes::git::git(&repo, &["add", "."]);
        fakes::git::git(&repo, &["commit", "--quiet", "-m", "widget"]);
        fakes::git::git(&repo, &["tag", "v1.0.0"]);
        let fiber = self.fiber.clone();
        let repo_path = repo.clone();
        let origin = extensions::Origin::new("git", move |source| match source {
            "github.com/aakshintala/fiber" => format!("file://{}", fiber.display()),
            "github.com/acme/widget" => format!("file://{}", repo_path.display()),
            _ => format!("file:///not-here/{source}"),
        });
        let clock = fakes::clock::FakeClock::new();
        extensions::plan(
            &self.home,
            &extensions::Request::Install(name.into()),
            "0.1.0",
            &origin,
            clock.as_ref(),
        )
        .unwrap()
        .commit()
        .unwrap();
    }

    /// Runs the update with the real binary rename and a scripted restart.
    fn run(
        &self,
        running: &str,
        channel: Channel,
        terminal: bool,
        input: &[u8],
        restart: &dyn Fn(&std::path::Path) -> Result<bool, CliError>,
    ) -> (Result<i32, CliError>, String) {
        self.run_with_rename(running, channel, terminal, input, restart, &|from, to| {
            std::fs::rename(from, to)
        })
    }

    fn run_with_rename(
        &self,
        running: &str,
        channel: Channel,
        terminal: bool,
        input: &[u8],
        restart: &dyn Fn(&std::path::Path) -> Result<bool, CliError>,
        rename: &dyn Fn(&std::path::Path, &std::path::Path) -> std::io::Result<()>,
    ) -> (Result<i32, CliError>, String) {
        let mut err = Vec::new();
        let result = super::run(
            &self.home,
            running,
            Some(self.running_commit.as_str()),
            TRIPLE,
            channel,
            &self.bases(),
            &fakes::clock::SystemClock,
            Io {
                terminal,
                input: &mut Cursor::new(input),
                err: &mut err,
            },
            &self.binary,
            &self.origin(),
            rename,
            restart,
        );
        (result, String::from_utf8(err).unwrap())
    }

    fn no_restart(_: &std::path::Path) -> Result<bool, CliError> {
        Ok(false)
    }
}

/// The installed first-party member's version.
fn member_version(home: &std::path::Path) -> String {
    let text = fs::read_to_string(home.join("extensions/anthropic/extension.json")).unwrap();
    serde_json::from_str::<serde_json::Value>(&text).unwrap()["version"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn stable_update_without_a_release() {
    let world = World::new(
        "0.1.0",
        "0.2.0",
        "/aakshintala/fiber/releases",
        None,
        OLD_BINARY,
    );
    let binary_before = fs::read(&world.binary).unwrap();
    let member_before = fs::read(world.home.join("extensions/anthropic/extension.json")).unwrap();
    let docs_before = fs::read(world.home.join("docs/README.md")).unwrap();
    let home_entries_before = fs::read_dir(&world.home)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<std::collections::BTreeSet<_>>();
    let requests_before = world.server.mark();

    let (result, _) = world.run("0.1.0", Channel::Stable, false, b"", &World::no_restart);
    let error = result.unwrap_err();
    assert_eq!(
        error.to_string(),
        "The stable channel has no release yet. Run `fiber update --channel nightly`."
    );
    assert_eq!(error.code(), ErrorCode::ExtensionNotFound);
    assert!(matches!(
        error,
        CliError::Extensions(extensions::Error::StableNoRelease)
    ));
    let requests = world.server.requests_since(&requests_before);
    // `docs/releasing.md`, "Updating", step 1: stable reads the tag from the
    // `releases/latest` redirect.
    assert_eq!(
        requests
            .iter()
            .map(|request| (request.method.as_str(), request.path.as_str()))
            .collect::<Vec<_>>(),
        [
            ("GET", "/aakshintala/fiber/releases/latest"),
            ("GET", "/aakshintala/fiber/releases"),
        ],
        "the lookup follows the redirect to the repository's `/releases` path"
    );
    assert_eq!(fs::read(&world.binary).unwrap(), binary_before);
    assert_eq!(
        fs::read(world.home.join("extensions/anthropic/extension.json")).unwrap(),
        member_before
    );
    assert_eq!(
        fs::read(world.home.join("docs/README.md")).unwrap(),
        docs_before
    );
    assert_eq!(
        fs::read_dir(&world.home)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<std::collections::BTreeSet<_>>(),
        home_entries_before
    );
}

#[test]
fn stable_full_update_replaces_both_binaries_moves_members_and_installs_docs() {
    let world = World::new_with_keeper(
        "0.1.0",
        "0.2.0",
        "v0.2.0",
        None,
        OLD_BINARY,
        Some(KEEPER_MARKER),
        Some(OLD_KEEPER),
    );
    let (result, err) = world.run("0.1.0", Channel::Stable, false, b"", &World::no_restart);
    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), MARKER);
    assert_eq!(
        fs::read(world.binary.with_file_name("fiber-keeper")).unwrap(),
        KEEPER_MARKER
    );
    assert_eq!(member_version(&world.home), "0.2.0");
    assert!(world.home.join("docs").is_dir(), "{err}");
}

#[test]
fn stable_same_tag_with_a_different_commit_replaces_binary_and_aligns_extensions() {
    let mut world = World::new("0.1.0", "0.2.0", "v0.2.0", None, OLD_BINARY);
    world.running_commit = RUNNING_COMMIT.to_owned();
    assert_ne!(world.running_commit, TAG_COMMIT);

    let (result, err) = world.run("0.2.0", Channel::Stable, false, b"", &World::no_restart);
    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), MARKER);
    assert_eq!(member_version(&world.home), "0.2.0");
    let record = fs::read_to_string(world.home.join("extensions/anthropic/.fiber.json")).unwrap();
    let record: serde_json::Value = serde_json::from_str(&record).unwrap();
    assert_eq!(record["source"]["commit"], TAG_COMMIT);
}

#[test]
fn stable_full_update_uses_the_release_archive_without_git() {
    let world = World::new("0.1.0", "0.2.0", "v0.2.0", None, OLD_BINARY);
    let (result, err) = world.run_with_origin("0.1.0", Channel::Stable, &world.no_git_origin());
    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), MARKER);
    assert_eq!(member_version(&world.home), "0.2.0");
    let record = fs::read_to_string(world.home.join("extensions/anthropic/.fiber.json")).unwrap();
    let record: serde_json::Value = serde_json::from_str(&record).unwrap();
    assert_eq!(record["source"]["commit"], TAG_COMMIT);
}

#[test]
fn stable_already_newest_uses_the_release_archive_without_git() {
    let world = World::new("0.1.0", "0.2.0", "v0.2.0", None, MARKER);
    let (result, err) = world.run_with_origin("0.2.0", Channel::Stable, &world.no_git_origin());
    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), MARKER);
    assert_eq!(member_version(&world.home), "0.2.0");
    let record = fs::read_to_string(world.home.join("extensions/anthropic/.fiber.json")).unwrap();
    let record: serde_json::Value = serde_json::from_str(&record).unwrap();
    assert_eq!(record["source"]["commit"], TAG_COMMIT);
}

#[test]
fn stable_update_names_non_first_party_missing_git_without_git() {
    let world = World::new("0.1.0", "0.2.0", "v0.2.0", None, OLD_BINARY);
    world.install_widget();
    let (result, _) = world.run_with_origin("0.1.0", Channel::Stable, &world.no_git_origin());
    let error = result.unwrap_err();
    assert_eq!(error.code(), ErrorCode::Usage);
    let message = error.to_string();
    assert!(message.contains("github.com/acme/widget"), "{message}");
    assert!(message.contains("Install git"), "{message}");
}

#[test]
fn already_newest_missing_keeper_installs_it_without_replacing_fiber() {
    let world = World::new_with_keeper(
        "0.1.0",
        "0.2.0",
        "v0.2.0",
        None,
        MARKER,
        Some(KEEPER_MARKER),
        None,
    );
    let keeper = world.binary.with_file_name("fiber-keeper");
    assert!(!keeper.exists(), "the installed pair is missing its keeper");
    let (result, err) = world.run("0.2.0", Channel::Stable, false, b"", &World::no_restart);
    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), MARKER);
    assert_eq!(fs::read(keeper).unwrap(), KEEPER_MARKER);
    assert_eq!(
        fs::read_dir(world.binary.parent().unwrap())
            .unwrap()
            .count(),
        2,
        "the installed fiber and keeper are the only files beside the binary directory"
    );
    let staged_fiber = fs::read_dir(&world.home).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".new")
    });
    assert!(
        !staged_fiber,
        "the already-newest path does not stage fiber"
    );
}

#[test]
fn failed_fiber_rename_keeps_old_fiber_after_replacing_keeper() {
    let world = World::new_with_keeper(
        "0.1.0",
        "0.2.0",
        "v0.2.0",
        None,
        OLD_BINARY,
        Some(KEEPER_MARKER),
        Some(OLD_KEEPER),
    );
    let fail_fiber_rename = |staged: &std::path::Path, destination: &std::path::Path| {
        if destination == world.binary.as_path() {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "test blocks the fiber rename",
            ))
        } else {
            fs::rename(staged, destination)
        }
    };
    let (result, _) = world.run_with_rename(
        "0.1.0",
        Channel::Stable,
        false,
        b"",
        &World::no_restart,
        &fail_fiber_rename,
    );
    let CliError::UpdateBinaryRename { binary, .. } = result.unwrap_err() else {
        panic!("the blocked fiber rename is reported");
    };
    assert_eq!(binary, world.binary);
    assert_eq!(fs::read(&world.binary).unwrap(), OLD_BINARY);
    assert_eq!(
        fs::read(world.binary.with_file_name("fiber-keeper")).unwrap(),
        KEEPER_MARKER
    );
}

#[test]
fn stable_already_newest_keeps_the_binary_but_moves_members_and_docs() {
    let world = World::new("0.1.0", "0.2.0", "v0.2.0", None, MARKER);
    fs::remove_dir_all(world.home.join("docs")).unwrap();
    let (result, err) = world.run("0.2.0", Channel::Stable, false, b"", &World::no_restart);
    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), MARKER);
    assert_eq!(member_version(&world.home), "0.2.0");
    assert!(world.home.join("docs").is_dir(), "{err}");
    // The already-newest path stages the missing docs with the rest and
    // swaps them after approval: one docs fetch for the staged version.
    let docs = world
        .server
        .requests()
        .iter()
        .filter(|request| request.path.contains("v0.2.0/fiber-docs.tar.gz"))
        .count();
    assert_eq!(docs, 2, "{err}");
    assert!(err.contains("fiber: updated docs"), "{err}");
    assert_eq!(
        fs::read_dir(world.binary.parent().unwrap())
            .unwrap()
            .count(),
        1,
        "{err}"
    );
}

/// An already-newest run with its docs present stages no docs: the
/// binary keeps its bytes, the members still move, and no docs fetch
/// runs.
#[test]
fn stable_already_newest_with_present_docs_fetches_no_docs() {
    let world = World::new("0.1.0", "0.2.0", "v0.2.0", None, MARKER);
    fs::create_dir_all(world.home.join("docs")).unwrap();
    fs::write(world.home.join("docs").join("v"), "old").unwrap();
    let (result, err) = world.run("0.2.0", Channel::Stable, false, b"", &World::no_restart);
    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), MARKER);
    assert_eq!(member_version(&world.home), "0.2.0");
    assert_eq!(
        fs::read_to_string(world.home.join("docs").join("v")).unwrap(),
        "old",
        "present docs stay untouched"
    );
    // The v0.1.0 docs fetches belong to the install; the stage fetches
    // no docs for its own version.
    assert!(
        world
            .server
            .requests()
            .iter()
            .all(|request| !request.path.contains("v0.2.0/fiber-docs.tar.gz")),
        "no staged docs fetch runs: {:?}",
        world.server.requests()
    );
    assert!(!err.contains("fiber: updated docs"), "{err}");
}

/// A refused already-newest run with missing docs installs nothing: the
/// docs swap after approval, so the refusal leaves them missing.
#[test]
fn stable_already_newest_refusal_leaves_missing_docs_missing() {
    let world = World::new("0.1.0", "0.2.0", "v0.2.0", None, MARKER);
    fs::remove_dir_all(world.home.join("docs")).unwrap();
    let (result, err) = world.run("0.2.0", Channel::Stable, true, b"n\n", &World::no_restart);
    assert_eq!(result.unwrap(), 1, "{err}");
    assert!(
        !world.home.join("docs").exists(),
        "a refused update stages nothing"
    );
    assert_eq!(member_version(&world.home), "0.1.0");
}

/// `update` names each damaged member's skip line and still updates the
/// rest: the damaged directory stays, recorded for `reinstall`.
#[test]
fn stable_update_names_damaged_members_and_updates_the_rest() {
    let world = World::new("0.1.0", "0.2.0", "v0.2.0", None, OLD_BINARY);
    fs::create_dir_all(world.home.join("extensions").join("broken")).unwrap();
    let (result, err) = world.run("0.1.0", Channel::Stable, false, b"", &World::no_restart);
    assert_eq!(result.unwrap(), 0, "{err}");
    assert!(
        err.contains("fiber: `broken` is damaged, so its dependency minimums are unknown"),
        "{err}"
    );
    assert_eq!(member_version(&world.home), "0.2.0");
    assert!(world.home.join("extensions").join("broken").is_dir());
}

#[test]
fn stable_older_than_running_takes_the_already_newest_path() {
    let world = World::new("0.1.0", "0.3.0", "v0.2.0", None, MARKER);
    let (result, err) = world.run("0.3.0", Channel::Stable, false, b"", &World::no_restart);
    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), MARKER);
    assert_eq!(member_version(&world.home), "0.3.0");
}

/// A candidate reports a final version with no published release: the
/// binary stays and the extensions still update.
#[test]
fn candidate_update_keeps_the_binary_and_updates_extensions() {
    let world = World::new_with_keeper(
        "0.1.0",
        "0.2.0",
        "v0.2.0",
        None,
        OLD_BINARY,
        Some(KEEPER_MARKER),
        Some(OLD_KEEPER),
    );
    let docs = world.home.join("docs/README.md");
    fs::write(&docs, "candidate docs").unwrap();
    let (result, err) = world.run("0.3.0", Channel::Stable, false, b"", &World::no_restart);
    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), OLD_BINARY);
    let keeper = world.binary.with_file_name("fiber-keeper");
    assert_eq!(fs::read(keeper).unwrap(), OLD_KEEPER);
    assert_eq!(fs::read_to_string(docs).unwrap(), "candidate docs");
    assert_eq!(member_version(&world.home), "0.2.0", "{err}");
    assert!(
        err.contains("fiber: 0.3.0 is not published, so only extensions were updated."),
        "{err}"
    );
}

/// A fresh candidate install holds the final version its archives were built
/// for, above the newest tag; the no-name update moves every such member and
/// exits 0, with another member at that version or at an older one.
#[test]
fn candidate_update_of_a_fresh_candidate_install_takes_the_newest_tag() {
    for muse_has in ["0.3.0", "0.1.0"] {
        let world = World::new("0.3.0", "0.2.0", "v0.2.0", None, OLD_BINARY);
        let name = "github.com/aakshintala/fiber/providers/muse";
        let manifest =
            serde_json::json!({"name": name, "version": "0.1.0", "fiber": "0.0.0", "api": 1});
        let muse = world.fiber.join("providers/muse");
        fs::create_dir_all(&muse).unwrap();
        fs::write(muse.join("extension.json"), manifest.to_string()).unwrap();
        let release = |tag: &str| {
            fakes::git::git(&world.fiber, &["add", "."]);
            fakes::git::git(&world.fiber, &["commit", "--quiet", "-m", tag]);
            fakes::git::git(&world.fiber, &["tag", tag]);
        };
        fakes::git::git(&world.fiber, &["tag", "-d", "v0.2.0", "v0.3.0"]);
        release("v0.1.0");
        extensions::plan(
            &world.home,
            &extensions::Request::Install(name.into()),
            "0.1.0",
            &world.origin(),
            &fakes::clock::SystemClock,
        )
        .unwrap()
        .commit()
        .unwrap();
        fs::write(muse.join("changed"), "0.2.0").unwrap();
        release("v0.2.0");
        let record = |member: &str| -> serde_json::Value {
            let path = world.home.join("extensions").join(member);
            serde_json::from_slice(&fs::read(path.join(".fiber.json")).unwrap()).unwrap()
        };
        let mut edited = record("muse");
        edited["version"] = muse_has.into();
        fs::write(
            world.home.join("extensions/muse/.fiber.json"),
            edited.to_string(),
        )
        .unwrap();

        let (result, err) = world.run("0.3.0", Channel::Stable, false, b"", &World::no_restart);
        assert_eq!(result.unwrap(), 0, "{err}");
        for member in ["anthropic", "muse"] {
            assert_eq!(record(member)["version"], "0.2.0", "{member}: {err}");
        }
    }
}

#[test]
fn candidate_update_fails_when_an_extension_update_fails() {
    let world = World::new("0.1.0", "0.2.0", "v0.2.0", None, OLD_BINARY);
    let (result, err) = world.run_with_origin("0.3.0", Channel::Stable, &world.no_git_origin());
    assert!(result.is_err(), "{err}");
    assert!(!err.contains("only extensions were updated"), "{err}");
}

#[test]
fn nightly_full_update_replaces_the_binary() {
    let nightly = serde_json::json!([
        {"tag_name": "v0.2.0-nightly.20240102", "prerelease": true, "draft": false},
    ]);
    let world = World::new(
        "0.1.0",
        "0.2.0-nightly.20240102",
        "v0.2.0",
        Some(nightly),
        OLD_BINARY,
    );
    let (result, err) = world.run("0.1.0", Channel::Nightly, false, b"", &World::no_restart);
    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), MARKER);
    assert_eq!(member_version(&world.home), "0.2.0-nightly.20240102");
}

/// A candidate is a pre-release: the nightly list holds it beside the
/// nightlies, and `/releases/latest` never lands on it.
#[test]
fn neither_channel_selects_a_candidate() {
    let clock = fakes::clock::FakeClock::new();
    let observe = extensions::Observe {
        debug: None,
        clock: clock.as_ref(),
    };
    let list = serde_json::json!([
        {"tag_name": "v9.0.0-rc.1", "prerelease": true, "draft": false},
        {"tag_name": "candidate-9.0.0", "prerelease": true, "draft": false},
        {"tag_name": "candidate-9.0.0-rc.2", "prerelease": true, "draft": false},
        {"tag_name": "v0.2.0-nightly.20240102", "prerelease": true, "draft": false},
    ]);
    for (channel, want) in [
        (Channel::Stable, "0.2.0"),
        (Channel::Nightly, "0.2.0-nightly.20240102"),
    ] {
        let world = World::new("0.1.0", want, "v0.2.0", Some(list.clone()), OLD_BINARY);
        let (selected, _) =
            super::release_version("0.1.0", Some(TAG_COMMIT), channel, &world.bases(), &observe)
                .unwrap();
        assert_eq!(selected.version, want);
    }
}

#[test]
fn nightly_without_a_match_names_the_channel() {
    let nightly = serde_json::json!([
        {"tag_name": "v0.2.0", "prerelease": false, "draft": false},
    ]);
    let world = World::new("0.1.0", "0.2.0", "v0.2.0", Some(nightly), OLD_BINARY);
    let (result, _) = world.run("0.1.0", Channel::Nightly, false, b"", &World::no_restart);
    let err = result.unwrap_err();
    assert!(err.to_string().contains("`nightly`"), "{err}");
    let CliError::Extensions(extensions::Error::NoNightly { url, .. }) = err else {
        panic!("a nightly without a match fails as no nightly");
    };
    assert!(url.contains(&world.server.url()), "{url}");
}

#[test]
fn nightly_list_failure_names_the_url() {
    let root = fakes::TempDir::new("fiber-cli-update-nightly-500");
    let server = fakes::ProviderServer::start([fakes::Response::status(500, "nope")]).unwrap();
    let home = root.path().join("home");
    let binary = root.path().join("fiber");
    fs::write(&binary, OLD_BINARY).unwrap();
    let mut err = Vec::new();
    let result = super::run(
        &home,
        "0.1.0",
        None,
        TRIPLE,
        Channel::Nightly,
        &ReleaseBases {
            web: server.url(),
            api: server.url(),
        },
        &fakes::clock::SystemClock,
        Io {
            terminal: false,
            input: &mut Cursor::new(b"".as_slice()),
            err: &mut err,
        },
        &binary,
        &extensions::Origin::github(),
        &|from, to| std::fs::rename(from, to),
        &World::no_restart,
    );
    let CliError::Extensions(extensions::Error::Download { name, why }) = result.unwrap_err()
    else {
        panic!("a failed nightly list fails as its download failed");
    };
    assert_eq!(name, "nightly");
    assert!(
        why.contains(&server.url()),
        "the failure names the URL: {why}"
    );
}

#[test]
fn nightly_skips_non_matching_entries_and_takes_the_maximum_unsorted() {
    let nightly = serde_json::json!([
        {"tag_name": "v0.2.0-nightly.20240101", "prerelease": true, "draft": false},
        {"tag_name": "not-a-version", "prerelease": true, "draft": false},
        {"tag_name": "v0.9.9", "prerelease": false, "draft": false},
        {"tag_name": "v0.3.0-nightly.20240101", "prerelease": false, "draft": false},
        {"tag_name": "v0.3.0-nightly.20240101", "prerelease": true, "draft": true},
        {"tag_name": "v0.3.0-nightly.20240201", "prerelease": true, "draft": false},
        {"tag_name": "v0.9.0-rc.1", "prerelease": true, "draft": false},
        {"tag_name": "candidate-9.0.0", "prerelease": true, "draft": false},
        {"tag_name": "candidate-9.0.0-rc.2", "prerelease": true, "draft": false},
    ]);
    let world = World::new(
        "0.1.0",
        "0.3.0-nightly.20240201",
        "v0.2.0",
        Some(nightly),
        OLD_BINARY,
    );
    let (result, err) = world.run("0.1.0", Channel::Nightly, false, b"", &World::no_restart);
    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), MARKER);
}

#[test]
fn nightly_below_its_own_stable_is_already_newest() {
    let nightly = serde_json::json!([
        {"tag_name": "v0.2.0-nightly.20240101", "prerelease": true, "draft": false},
    ]);
    let world = World::new("0.1.0", "0.2.0", "v0.2.0", Some(nightly), MARKER);
    let (result, err) = world.run("0.2.0", Channel::Nightly, false, b"", &World::no_restart);
    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), MARKER);
}

#[test]
fn nightly_later_date_on_the_same_base_updates() {
    let nightly = serde_json::json!([
        {"tag_name": "v0.2.0-nightly.20240201", "prerelease": true, "draft": false},
    ]);
    let world = World::new(
        "0.1.0",
        "0.2.0-nightly.20240201",
        "v0.2.0",
        Some(nightly),
        OLD_BINARY,
    );
    let (result, err) = world.run(
        "0.2.0-nightly.20240101",
        Channel::Nightly,
        false,
        b"",
        &World::no_restart,
    );
    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), MARKER);
}

#[test]
fn nightly_equal_to_running_is_already_newest() {
    let nightly = serde_json::json!([
        {"tag_name": "v0.2.0-nightly.20240101", "prerelease": true, "draft": false},
    ]);
    let world = World::new(
        "0.1.0",
        "0.2.0-nightly.20240101",
        "v0.2.0",
        Some(nightly),
        MARKER,
    );
    let (result, err) = world.run(
        "0.2.0-nightly.20240101",
        Channel::Nightly,
        false,
        b"",
        &World::no_restart,
    );
    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), MARKER);
}

#[test]
fn stable_redirect_to_an_empty_tag_is_still_a_bad_version() {
    let world = World::new("0.1.0", "0.2.0", "", None, OLD_BINARY);
    let (result, _) = world.run("0.1.0", Channel::Stable, false, b"", &World::no_restart);
    let CliError::Extensions(extensions::Error::BadVersion { text }) = result.unwrap_err() else {
        panic!("an empty tag component is an invalid version, not no release");
    };
    assert_eq!(text, "");
    assert_eq!(fs::read(&world.binary).unwrap(), OLD_BINARY);
    assert_eq!(member_version(&world.home), "0.1.0");
}

#[test]
fn malformed_stable_tag_is_a_bad_version_before_any_rename() {
    let world = World::new("0.1.0", "0.2.0", "not-a-version", None, OLD_BINARY);
    let before = fs::read(&world.binary).unwrap();
    let (result, _) = world.run("0.1.0", Channel::Stable, false, b"", &World::no_restart);
    let CliError::Extensions(extensions::Error::BadVersion { .. }) = result.unwrap_err() else {
        panic!("a malformed redirect tag fails as a bad version");
    };
    assert_eq!(fs::read(&world.binary).unwrap(), before);
    assert_eq!(member_version(&world.home), "0.1.0");
}

#[test]
fn unwritable_binary_directory_names_it_before_any_rename() {
    let world = World::new("0.1.0", "0.2.0", "v0.2.0", None, OLD_BINARY);
    let blocked = world.root.path().join("blocked");
    fs::write(&blocked, "not a directory").unwrap();
    let binary = blocked.join("fiber");
    let mut err = Vec::new();
    let result = super::run(
        &world.home,
        "0.1.0",
        Some(world.running_commit.as_str()),
        TRIPLE,
        Channel::Stable,
        &world.bases(),
        &fakes::clock::SystemClock,
        Io {
            terminal: false,
            input: &mut Cursor::new(b"".as_slice()),
            err: &mut err,
        },
        &binary,
        &world.origin(),
        &|from, to| std::fs::rename(from, to),
        &World::no_restart,
    );
    let CliError::UpdateBinaryDirectory { dir, .. } = result.unwrap_err() else {
        panic!("an unwritable binary directory fails naming it");
    };
    assert_eq!(dir, blocked);
    assert_eq!(member_version(&world.home), "0.1.0");
}

#[test]
fn restart_failure_still_exits_zero_with_a_warning() {
    let world = World::new("0.1.0", "0.2.0", "v0.2.0", None, OLD_BINARY);
    let refused = |_: &std::path::Path| {
        Err(CliError::Forwarded(crate::failed(
            contract::ErrorCode::IoFailed,
            "the manager refused",
        )))
    };
    let (result, err) = world.run("0.1.0", Channel::Stable, false, b"", &refused);
    assert_eq!(result.unwrap(), 0);
    assert!(err.contains("warning"), "{err}");
    assert!(err.contains("the manager refused"), "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), MARKER);
}

#[test]
fn terminal_approval_is_asked_once_over_the_combined_summaries() {
    let world = World::new("0.1.0", "0.2.0", "v0.2.0", None, OLD_BINARY);
    let (result, err) = world.run("0.1.0", Channel::Stable, true, b"y\n", &World::no_restart);
    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(err.matches("Go ahead?").count(), 1, "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), MARKER);
}

#[test]
fn non_terminal_proceeds_without_asking() {
    let world = World::new("0.1.0", "0.2.0", "v0.2.0", None, OLD_BINARY);
    let (result, _) = world.run("0.1.0", Channel::Stable, false, b"", &World::no_restart);
    assert_eq!(result.unwrap(), 0);
    assert_eq!(fs::read(&world.binary).unwrap(), MARKER);
}

#[test]
fn terminal_refusal_installs_nothing() {
    let world = World::new("0.1.0", "0.2.0", "v0.2.0", None, OLD_BINARY);
    let (result, err) = world.run("0.1.0", Channel::Stable, true, b"n\n", &World::no_restart);
    assert_eq!(result.unwrap(), 1, "{err}");
    assert!(err.contains("nothing was installed"), "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), OLD_BINARY);
    assert_eq!(member_version(&world.home), "0.1.0");
}

/// `update` on the already-newest path returns zero through the public
/// entry point: the binary keeps its bytes, the members move, the docs
/// stay, and no rename touches the running binary. This kills
/// `update -> i32 with 1`.
#[test]
fn update_returns_zero_without_touching_the_binary_when_already_newest() {
    let world = World::new("0.2.0", "0.2.0", "v0.2.0", None, MARKER);
    let mut err = Vec::new();
    let code = super::update(
        &world.home,
        "0.2.0",
        Some(world.running_commit.as_str()),
        TRIPLE,
        Channel::Stable,
        &world.bases(),
        &fakes::clock::SystemClock,
        Io {
            terminal: false,
            input: &mut Cursor::new(b"".as_slice()),
            err: &mut err,
        },
        &world.origin(),
    );
    let err = String::from_utf8(err).unwrap();
    assert_eq!(code, 0, "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), MARKER);
    assert_eq!(member_version(&world.home), "0.2.0");
}

/// `update` reports its run's exit code: a failed tag fetch exits one.
/// The failure answers before any git runs, so the fixture origin never
/// leaves the loopback server.
#[test]
fn update_maps_a_failed_tag_fetch_to_exit_one() {
    let root = fakes::TempDir::new("fiber-cli-update-exit");
    let home = root.path().join("home");
    ::support::private_fs::create_private_dir(&home).unwrap();
    let server = fakes::ProviderServer::start_routed(
        [("/releases", fakes::Response::status(500, "boom"))],
        fakes::Response::status(404, "not found"),
    )
    .unwrap();
    let bases = ReleaseBases {
        web: server.url(),
        api: server.url(),
    };
    let mut err = Vec::new();
    let code = super::update(
        &home,
        "0.1.0",
        None,
        TRIPLE,
        Channel::Stable,
        &bases,
        &fakes::clock::SystemClock,
        Io {
            terminal: false,
            input: &mut Cursor::new(b"".as_slice()),
            err: &mut err,
        },
        &extensions::Origin::github(),
    );
    assert_eq!(code, 1);
}

/// A platform with no published archive fails before downloading an
/// archive (`docs/releasing.md`, "Updating" step 2): the run reports
/// the platform and published targets, and the fixture sees no archive
/// download request.
#[test]
fn unlisted_platform_fails_before_any_download() {
    let world = World::new("0.1.0", "0.2.0", "v0.2.0", None, OLD_BINARY);
    let before = world.server.mark();
    let mut err = Vec::new();
    let result = super::run(
        &world.home,
        "0.1.0",
        Some(world.running_commit.as_str()),
        "x86_64-apple-darwin",
        Channel::Stable,
        &world.bases(),
        &fakes::clock::SystemClock,
        Io {
            terminal: false,
            input: &mut Cursor::new(b"".as_slice()),
            err: &mut err,
        },
        &world.binary,
        &world.origin(),
        &|from, to| std::fs::rename(from, to),
        &World::no_restart,
    );
    let failed = result.unwrap_err();
    assert_eq!(failed.code(), contract::ErrorCode::Usage);
    let said = failed.to_string();
    assert!(said.contains("x86_64-apple-darwin"), "{said}");
    for archive in [
        "fiber-aarch64-apple-darwin.tar.gz",
        "fiber-x86_64-unknown-linux-musl.tar.gz",
        "fiber-aarch64-unknown-linux-musl.tar.gz",
    ] {
        assert!(said.contains(archive), "{said}");
    }
    // `docs/releasing.md`, "Updating" step 2: an unlisted platform stops
    // before downloading any archive.
    assert!(
        world
            .server
            .requests_since(&before)
            .iter()
            .all(|request| !request.path.contains("/download/")),
        "no archive is downloaded: {:?}",
        world.server.requests()
    );
}

/// A debug full update logs one `extension_release` line per actual request
/// to the pid-named CLI log: the tag redirect and result, the commit lookup,
/// three archives and their checksum files. The member carries no binary, so
/// no member line follows.
#[test]
fn a_debug_update_logs_one_extension_release_line_per_request() {
    let world = World::new("0.1.0", "0.2.0", "v0.2.0", None, OLD_BINARY);
    fs::write(
        world.home.join("config.json"),
        serde_json::json!({"diagnostics": {"level": "debug"}}).to_string(),
    )
    .unwrap();
    let (result, err) = world.run("0.1.0", Channel::Stable, false, b"", &World::no_restart);
    assert_eq!(result.unwrap(), 0, "{err}");
    let name = format!("cli-{}.log", std::process::id());
    let text = fs::read_to_string(world.home.join("logs").join(&name)).unwrap();
    let host = world.server.url().trim_start_matches("http://").to_owned();
    let requests: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|line: &serde_json::Value| line["code"] == "http_request")
        .filter(|line: &serde_json::Value| {
            line["data"].get("host").and_then(|host| host.as_str()) == Some(host.as_str())
        })
        .collect();
    // `docs/state.md`, "What each part holds": one line per actual request, including each redirect hop.
    assert_eq!(
        requests.len(),
        9,
        "the tag redirect and result, commit lookup, three archives and their checksums: {requests:?}"
    );
    let mut paths: Vec<&str> = requests
        .iter()
        .map(|line| line["data"]["path"].as_str().unwrap())
        .collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        [
            "/commits/v0.2.0",
            "/releases/download/v0.2.0/fiber-docs.tar.gz",
            "/releases/download/v0.2.0/fiber-docs.tar.gz.sha256",
            "/releases/download/v0.2.0/fiber-extensions.tar.gz",
            "/releases/download/v0.2.0/fiber-extensions.tar.gz.sha256",
            "/releases/download/v0.2.0/fiber-x86_64-unknown-linux-musl.tar.gz",
            "/releases/download/v0.2.0/fiber-x86_64-unknown-linux-musl.tar.gz.sha256",
            "/releases/latest",
            "/releases/tag/v0.2.0",
        ]
    );
    for request in &requests {
        assert_eq!(request["process"], "cli");
        assert!(
            request.get("session_id").is_none(),
            "no session on a one-shot command: {request}"
        );
        let data = &request["data"];
        assert_eq!(data["purpose"], "extension_release", "{data}");
        let status = if data["path"] == "/releases/latest" {
            302
        } else {
            200
        };
        assert_eq!(data["status"], status, "{data}");
        assert_eq!(data["attempt"], 1, "{data}");
        assert!(data.get("provider").is_none(), "{data}");
        assert!(data.get("extension").is_none(), "{data}");
        assert!(data.get("model").is_none(), "{data}");
    }
}

#[test]
fn a_candidate_and_its_first_party_extensions_update_to_the_stable_release() {
    let world = World::new("1.2.0", "1.2.1", "v1.2.1", None, OLD_BINARY);
    assert_eq!(member_version(&world.home), "1.2.0");
    let (result, err) = world.run("1.2.0", Channel::Stable, false, b"", &World::no_restart);
    assert_eq!(result.unwrap(), 0, "{err}");
    assert_eq!(fs::read(&world.binary).unwrap(), MARKER);
    assert_eq!(member_version(&world.home), "1.2.1");
}
