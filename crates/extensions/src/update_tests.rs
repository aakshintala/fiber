//! Staging `fiber update` against a fixture release: the filter over the
//! installed set, the failures that rename nothing, and the staged
//! binary.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code"
)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use fakes::ustar::{archive, gzip, header, sha256 as sha};

use super::{
    BinaryDestinations, Observe, PUBLISHED_ARCHIVES, StagedExtensionsUpdate, StagedUpdate, Target,
    is_bundled_update_conflict, release_triple, stage_extensions_update_observed_with_commit,
    stage_update_observed_with_commit,
};
use crate::manage::{ArchiveMember, Request, plan};
use crate::release::{Release, install_release_observed};
use crate::{ConflictContext, ConflictRequirer, ConflictSide, Error, Origin};
use contract::ErrorCode;
use contract::clock::Clock;
use contract::diag::{DebugLog, HttpRequest, Purpose};

const RELEASE: &str = "0.2.0";
/// A listed triple the fixture serves: [`release_triple`] maps it to
/// itself, so every existing stage test asks for the served archive.
const TRIPLE: &str = "x86_64-unknown-linux-musl";
/// The nightly release the fixture serves above [`RELEASE`].
const NIGHTLY: &str = "0.2.1-nightly.20240101";
const TAG_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// Stages with no release commit supplied and no download lines written.
fn stage_update<'c>(
    home: &Path,
    release: &Target,
    origin: &Origin,
    clock: &'c dyn Clock,
    stage_docs: bool,
    installed_binary: Option<&Path>,
) -> Result<StagedUpdate<'c>, Error> {
    stage_update_observed(
        home,
        release,
        origin,
        clock,
        stage_docs,
        BinaryDestinations {
            fiber: installed_binary,
            keeper: None,
        },
        &Observe {
            debug: None,
            clock: &support::clock::System,
        },
    )
}

/// Stages with no release commit supplied, so staging resolves the tag.
fn stage_update_observed<'c>(
    home: &Path,
    release: &Target,
    origin: &Origin,
    clock: &'c dyn Clock,
    stage_docs: bool,
    binaries: BinaryDestinations<'_>,
    observe: &Observe<'_>,
) -> Result<StagedUpdate<'c>, Error> {
    stage_update_observed_with_commit(
        home, release, origin, clock, stage_docs, binaries, None, observe,
    )
}

/// As [`stage_update_observed`], for the extensions-only path.
fn stage_extensions_update_observed<'c>(
    home: &Path,
    release: &Target,
    origin: &Origin,
    clock: &'c dyn Clock,
    name: Option<&str>,
    observe: &Observe<'_>,
) -> Result<StagedExtensionsUpdate<'c>, Error> {
    stage_extensions_update_observed_with_commit(home, release, origin, clock, name, None, observe)
}

#[test]
fn fetch_scratch_refused_in_home_fails_stage_update() {
    let setup = Setup::new();
    setup.tag_release();
    let fetch = config::fetch_scratch_dir(&setup.home());
    fs::create_dir_all(fetch.parent().unwrap()).unwrap();
    fs::write(&fetch, "in the way").unwrap();
    let server = serve(
        b"new",
        b"docs",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let err = setup.stage_err(&server);
    let Error::Io { path, .. } = &err else {
        panic!("expected Error::Io, got {err:?}");
    };
    assert_eq!(path, &fetch);
}

#[test]
fn published_archives_match_the_releasing_table() {
    let table = include_str!("../../../docs/releasing.md")
        .split("## What a release publishes\n")
        .nth(1)
        .unwrap()
        .split("\n## ")
        .next()
        .unwrap();
    let documented: Vec<_> = table
        .lines()
        .filter(|line| line.starts_with("| "))
        .filter_map(|line| line.split('`').nth(1))
        .collect();
    // `docs/releasing.md`, "What a release publishes": one archive per target.
    assert_eq!(documented, PUBLISHED_ARCHIVES);
}

#[test]
fn fetch_scratch_in_home_is_removed_when_the_staged_update_drops() {
    if !fakes::under_group_writable_umask(concat!(
        module_path!(),
        "::fetch_scratch_in_home_is_removed_when_the_staged_update_drops"
    )) {
        return;
    }
    let setup = Setup::new();
    setup.tag_release();
    let server = serve(
        b"new",
        b"docs",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let staged = stage_update(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        true,
        None,
    )
    .unwrap();
    let pid = std::process::id();
    let listing = || -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(config::fetch_scratch_dir(&setup.home()))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let update_prefix = format!("fiber-update-{pid}-");
    let fetch_prefix = format!("fiber-fetch-{pid}-");
    let names = listing();
    let update = names
        .iter()
        .find(|name| name.starts_with(&update_prefix))
        .unwrap();
    for name in ["extensions", "binary"] {
        let path = config::fetch_scratch_dir(&setup.home())
            .join(update)
            .join(name);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700,
            "{}",
            path.display()
        );
    }
    // `docs/state.md`, "What each part holds": the cache directory holds a
    // fetch in progress. The doc promises no count of scratches, so the test
    // asks only that this update's scratch is there.
    assert!(
        names.iter().any(|name| name.starts_with(&update_prefix)),
        "{names:?}"
    );
    assert!(
        names
            .iter()
            .all(|name| name.starts_with(&update_prefix) || name.starts_with(&fetch_prefix)),
        "{names:?}"
    );
    let in_temp = fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(Result::ok)
        .any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(&update_prefix)
        });
    assert!(!in_temp, "no update scratch in the system temp directory");
    drop(staged);
    // `docs/state.md`, "Fiber home": the scratch is "removed when it ends",
    // so nothing of this update's two scratches is left.
    assert_eq!(listing(), Vec::<String>::new());
}

/// A fixture release served over HTTP: a binary archive holding `marker`
/// as the top-level `fiber` file, the docs archive holding `docs`, the
/// first-party extensions archive holding `shorts` (each short with its
/// manifest), and the nightly list.
fn serve(
    marker: &[u8],
    docs: &[u8],
    shorts: &[(&str, &str)],
    nightlies: &str,
) -> fakes::ProviderServer {
    serve_binary(marker, None, docs, shorts, nightlies)
}

fn serve_binary(
    marker: &[u8],
    keeper: Option<&[u8]>,
    docs: &[u8],
    shorts: &[(&str, &str)],
    nightlies: &str,
) -> fakes::ProviderServer {
    serve_binary_with_commit(
        marker,
        keeper,
        docs,
        shorts,
        nightlies,
        fakes::Response::status(200, format!(r#"{{"sha":"{TAG_COMMIT}"}}"#).into_bytes()),
    )
}

fn serve_binary_with_commit(
    marker: &[u8],
    keeper: Option<&[u8]>,
    docs: &[u8],
    shorts: &[(&str, &str)],
    nightlies: &str,
    commit_response: fakes::Response,
) -> fakes::ProviderServer {
    serve_version_with_commit(
        RELEASE,
        marker,
        keeper,
        docs,
        shorts,
        nightlies,
        commit_response,
    )
}

fn serve_version_with_commit(
    version: &str,
    marker: &[u8],
    keeper: Option<&[u8]>,
    docs: &[u8],
    shorts: &[(&str, &str)],
    nightlies: &str,
    commit_response: fakes::Response,
) -> fakes::ProviderServer {
    let mut binary_members = vec![(
        header("fiber", b'0', marker.len() as u64, 0o755, ""),
        marker,
    )];
    if let Some(keeper) = keeper {
        binary_members.push((
            header("fiber-keeper", b'0', keeper.len() as u64, 0o755, ""),
            keeper,
        ));
    }
    let binary = gzip(&archive(&binary_members));
    let docs_archive = gzip(&archive(&[(
        header("v", b'0', docs.len() as u64, 0o644, ""),
        docs,
    )]));
    let members: Vec<([u8; 512], &[u8])> = shorts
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
    let extensions = gzip(&archive(&members));
    let binary_file = format!("fiber-{TRIPLE}.tar.gz");
    let paths = [
        format!("/download/v{version}/{binary_file}"),
        format!("/download/v{version}/{binary_file}.sha256"),
        format!("/download/v{version}/fiber-docs.tar.gz"),
        format!("/download/v{version}/fiber-docs.tar.gz.sha256"),
        format!("/download/v{version}/fiber-extensions.tar.gz"),
        format!("/download/v{version}/fiber-extensions.tar.gz.sha256"),
        format!("/commits/v{version}"),
        "/releases".into(),
    ];
    let ok = |body: Vec<u8>| fakes::Response::status(200, body);
    let bodies = [
        ok(binary.clone()),
        ok(sha(&binary).into_bytes()),
        ok(docs_archive.clone()),
        ok(sha(&docs_archive).into_bytes()),
        ok(extensions.clone()),
        ok(sha(&extensions).into_bytes()),
        commit_response,
        ok(nightlies.as_bytes().to_vec()),
    ];
    fakes::ProviderServer::start_routed(
        paths.iter().map(String::as_str).zip(bodies),
        fakes::Response::status(404, "not found"),
    )
    .unwrap()
}

/// A fixture nightly release served over HTTP: the binary, docs and
/// first-party extensions archives for [`NIGHTLY`], and the nightly
/// list. Every archive route is answered twice, since the install and
/// the stage fetch every archive and the fixture server answers one
/// request per route.
// debt: serve and serve_nightly build the same three archives from
// (marker, docs, shorts); share one archives(marker, docs, shorts) helper
// after lane 1232's held update_tests work lands and serve is available
// to edit.
fn serve_nightly(marker: &[u8], docs: &[u8], shorts: &[(&str, &str)]) -> fakes::ProviderServer {
    let binary = gzip(&archive(&[(
        header("fiber", b'0', marker.len() as u64, 0o755, ""),
        marker,
    )]));
    let docs_archive = gzip(&archive(&[(
        header("v", b'0', docs.len() as u64, 0o644, ""),
        docs,
    )]));
    let members: Vec<([u8; 512], &[u8])> = shorts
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
    let extensions = gzip(&archive(&members));
    let binary_file = format!("fiber-{TRIPLE}.tar.gz");
    let mut paths = Vec::new();
    let mut bodies = Vec::new();
    let ok = |body: Vec<u8>| fakes::Response::status(200, body);
    // The install and the stage fetch every archive: two answers per
    // route, as a real server answers every request.
    for _ in 0..2 {
        for (name, bytes) in [
            (
                format!("/download/v{NIGHTLY}/{binary_file}"),
                binary.clone(),
            ),
            (
                format!("/download/v{NIGHTLY}/fiber-docs.tar.gz"),
                docs_archive.clone(),
            ),
            (
                format!("/download/v{NIGHTLY}/fiber-extensions.tar.gz"),
                extensions.clone(),
            ),
        ] {
            paths.push(name);
            bodies.push(ok(bytes.clone()));
            paths.push(format!("{}.sha256", paths.last().unwrap()));
            bodies.push(ok(sha(&bytes).into_bytes()));
        }
    }
    paths.push("/releases".into());
    bodies.push(ok("[]".as_bytes().to_vec()));
    paths.push(format!("/commits/v{NIGHTLY}"));
    bodies.push(ok(format!(r#"{{"sha":"{TAG_COMMIT}"}}"#).into_bytes()));
    fakes::ProviderServer::start_routed(
        paths.iter().map(String::as_str).zip(bodies),
        fakes::Response::status(404, "not found"),
    )
    .unwrap()
}

fn manifest(name: &str, version: &str) -> String {
    serde_json::json!({
        "name": name,
        "version": version,
        "fiber": "0.0.0",
        "api": 1,
    })
    .to_string()
}

const MEMORY: &str = "github.com/aakshintala/fiber/extensions/memory";
const NEEDS_MEMORY: &str = "github.com/aakshintala/fiber/extensions/needs-memory";

fn install_archive_dependency_pair(setup: &mut Setup) {
    setup.member(MEMORY, "0.1.0");
    let root = setup.fiber.join("extensions/needs-memory");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("extension.json"),
        serde_json::json!({
            "name": NEEDS_MEMORY,
            "version": "0.1.1",
            "fiber": "0.0.0",
            "api": 1,
            "depends": { MEMORY: "0.1.0" },
        })
        .to_string(),
    )
    .unwrap();
    fakes::git::git(&setup.fiber, &["add", "."]);
    fakes::git::git(&setup.fiber, &["commit", "--quiet", "-m", "needs-memory"]);
    fakes::git::git(&setup.fiber, &["tag", "v0.1.1"]);
    setup.install(NEEDS_MEMORY);
}

fn commit_of(repo: &Path, tag: &str) -> String {
    fakes::git::git(repo, &["rev-list", "-n", "1", tag])
}

/// A git repository with `extension.json` holding `manifest` at the
/// repository-relative directory the extension `name` installs from,
/// committed and tagged `tag`.
fn member_repo(root: &Path, dir: &str, name: &str, manifest: &str, tag: &str) -> PathBuf {
    let repo = root.join(dir);
    let source = repo.join(subdir(name));
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("extension.json"), manifest).unwrap();
    fakes::git::git(&repo, &["init", "--quiet"]);
    fakes::git::git(&repo, &["add", "."]);
    fakes::git::git(&repo, &["commit", "--quiet", "-m", "release"]);
    fakes::git::git(&repo, &["tag", tag]);
    repo
}

/// The repository-relative directory `name` installs from: the segments
/// after the repository's own three, so a first-party member lives
/// under `extensions/<short>` as it does in the fiber repository.
fn subdir(name: &str) -> PathBuf {
    name.split('/').skip(3).collect()
}

/// The fixture home, the member repositories by extension name, and the
/// fiber repository the release tag is cut in.
struct Setup {
    root: fakes::TempDir,
    repos: BTreeMap<String, PathBuf>,
    fiber: PathBuf,
}

impl Setup {
    fn new() -> Self {
        let root = fakes::TempDir::new("fiber-update");
        let fiber = root.path().join("fiber-repo");
        fs::create_dir_all(&fiber).unwrap();
        fs::write(fiber.join("fiber.md"), "fiber").unwrap();
        fakes::git::git(&fiber, &["init", "--quiet"]);
        fakes::git::git(&fiber, &["add", "."]);
        fakes::git::git(&fiber, &["commit", "--quiet", "-m", "fiber"]);
        Self {
            root,
            repos: BTreeMap::new(),
            fiber,
        }
    }

    /// Commits a release marker in the fiber repository and tags it with
    /// the release, so the release tag's commit resolves.
    fn tag_release(&self) {
        fs::write(self.fiber.join("fiber.md"), "fiber release").unwrap();
        fakes::git::git(&self.fiber, &["add", "."]);
        fakes::git::git(&self.fiber, &["commit", "--quiet", "-m", "release"]);
        fakes::git::git(&self.fiber, &["tag", &format!("v{RELEASE}")]);
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn member(&mut self, name: &str, version: &str) {
        // A monorepo member lives in the fiber repository, as first-party
        // extensions do; anything else gets its own repository.
        if subdir(name).as_os_str().is_empty() {
            let dir = name.replace('/', "-");
            let repo = member_repo(
                self.root.path(),
                &dir,
                name,
                &manifest(name, version),
                &format!("v{version}"),
            );
            self.repos.insert(name.into(), repo);
        } else {
            let source = self.fiber.join(subdir(name));
            fs::create_dir_all(&source).unwrap();
            fs::write(source.join("extension.json"), manifest(name, version)).unwrap();
            fakes::git::git(&self.fiber, &["add", "."]);
            fakes::git::git(&self.fiber, &["commit", "--quiet", "-m", name]);
            fakes::git::git(&self.fiber, &["tag", &format!("v{version}")]);
            self.repos.insert(name.into(), self.fiber.clone());
        }
    }

    /// Commits `manifest` for `version` in `name`'s repository and tags
    /// it, so the update has a newer tag to move to.
    fn release(&self, name: &str, version: &str) {
        self.release_manifest(name, version, &manifest(name, version));
    }

    /// Commits `manifest` for `version` in `name`'s repository and tags
    /// it, so the update has a newer tag to move to.
    fn release_manifest(&self, name: &str, version: &str, manifest: &str) {
        let repo = &self.repos[name];
        let source = repo.join(subdir(name));
        fs::write(source.join("extension.json"), manifest).unwrap();
        fakes::git::git(repo, &["add", "."]);
        fakes::git::git(repo, &["commit", "--quiet", "-m", "release"]);
        fakes::git::git(repo, &["tag", &format!("v{version}")]);
    }

    fn origin(&self) -> crate::Origin {
        let repos = self.repos.clone();
        let fiber = self.fiber.clone();
        crate::Origin::new("git", move |repo| {
            if repo == "github.com/aakshintala/fiber" {
                return format!("file://{}", fiber.display());
            }
            match repos.get(repo) {
                Some(dir) => format!("file://{}", dir.display()),
                None => format!("file:///definitely-not-here-{}", repo.replace('/', "-")),
            }
        })
    }

    fn no_git_origin(&self) -> crate::Origin {
        crate::Origin::new("fiber-no-such-git-program", |repo| repo.to_owned())
    }

    /// Installs `name` from its repository, as asked for.
    fn install(&self, name: &str) {
        let clock = fakes::clock::FakeClock::new();
        plan(
            &self.home(),
            &Request::Install(name.into()),
            RELEASE,
            &self.origin(),
            clock.as_ref(),
        )
        .unwrap()
        .commit()
        .unwrap();
    }

    fn target(&self, server: &fakes::ProviderServer) -> Target {
        Target {
            base: server.url(),
            api: server.url(),
            version: RELEASE.into(),
            triple: TRIPLE.into(),
        }
    }

    fn record(&self, dir: &str) -> serde_json::Value {
        let text = fs::read_to_string(self.home().join("extensions").join(dir).join(".fiber.json"))
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// Stages the fixture update, expecting it to fail.
    fn stage_err(&self, server: &fakes::ProviderServer) -> Error {
        let clock = fakes::clock::FakeClock::new();
        match stage_update(
            &self.home(),
            &self.target(server),
            &self.origin(),
            clock.as_ref(),
            true,
            None,
        ) {
            Ok(_) => panic!("the staged update was expected to fail"),
            Err(err) => err,
        }
    }

    /// Every installed extension and docs file, and the commit journal:
    /// what a failure before the first rename must leave alone.
    fn installed_state(&self) -> (Vec<(PathBuf, Vec<u8>)>, bool, bool) {
        let mut files = Vec::new();
        for root in [self.home().join("extensions"), self.home().join("docs")] {
            if root.exists() {
                let mut stack = vec![root];
                while let Some(dir) = stack.pop() {
                    for entry in fs::read_dir(&dir).unwrap() {
                        let path = entry.unwrap().path();
                        if path.is_dir() {
                            stack.push(path);
                        } else {
                            files.push((path.clone(), fs::read(&path).unwrap()));
                        }
                    }
                }
            }
        }
        files.sort();
        let docs = self.home().join("docs").exists();
        let journal = self.home().join("extensions/.commit").exists();
        (files, docs, journal)
    }
}

/// The scratch-to-staged rename crosses filesystems when the installed
/// binary lives on another mount, so the commit falls back to a copy:
/// the installed binary sits in a fresh directory on `/dev/shm`, and a
/// probe rename from the test root there first proves the filesystems
/// differ. Flipping the `CrossesDevices` comparison to `!=` makes the
/// commit return `Err` instead of copying, so this test kills that mutant.
#[cfg(target_os = "linux")]
#[test]
fn cross_device_commit_falls_back_to_copy() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    setup.tag_release();
    assert!(
        Path::new("/dev/shm").is_dir(),
        "`/dev/shm` is absent: the cross-device commit test needs it"
    );
    let shm = fakes::TempDir::under(Path::new("/dev/shm"), "fiber-update");
    // The scratch directory lives under Fiber home inside the test root,
    // so a probe rename from the test root to `/dev/shm` takes the same
    // cross-filesystem path the commit's rename takes.
    let probe_src = setup.root.path().join("probe");
    fs::write(&probe_src, b"probe").unwrap();
    let probe_dst = shm.path().join("probe");
    match fs::rename(&probe_src, &probe_dst) {
        Err(err) if err.kind() == std::io::ErrorKind::CrossesDevices => {}
        Err(err) => panic!("the probe rename failed unexpectedly: {err}"),
        Ok(()) => panic!("the probe rename succeeded: `/dev/shm` is no separate filesystem"),
    }
    let installed = shm.path().join("fiber");
    let server = serve(
        b"marker",
        b"new",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let staged = stage_update(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        true,
        Some(&installed),
    )
    .unwrap();
    let (binary, _) = staged.commit().unwrap();
    let binary = binary.unwrap();
    assert_eq!(fs::read(&binary).unwrap(), b"marker");
    assert_eq!(binary.parent(), Some(shm.path()));
}

#[test]
fn pair_archive_stages_both_binaries_beside_the_install() {
    let setup = Setup::new();
    setup.tag_release();
    let server = serve_binary(
        b"fiber staged",
        Some(b"keeper staged"),
        b"new",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let bindir = setup.root.path().join("bin");
    fs::create_dir(&bindir).unwrap();
    let binary = bindir.join("fiber");
    let keeper = bindir.join("fiber-keeper");
    let observe = Observe {
        debug: None,
        clock: clock.as_ref(),
    };
    let staged = stage_update_observed(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        true,
        BinaryDestinations {
            fiber: Some(&binary),
            keeper: Some(&keeper),
        },
        &observe,
    )
    .unwrap();
    let (staged_binary, staged_keeper) = staged.commit().unwrap();
    let staged_binary = staged_binary.unwrap();
    let staged_keeper = staged_keeper.unwrap();
    assert_eq!(staged_binary.parent(), Some(bindir.as_path()));
    assert_eq!(staged_keeper.parent(), Some(bindir.as_path()));
    assert_eq!(fs::read(staged_binary).unwrap(), b"fiber staged");
    assert_eq!(fs::read(staged_keeper).unwrap(), b"keeper staged");
}

#[test]
fn fiber_only_archive_stages_only_the_fiber_binary() {
    let setup = Setup::new();
    setup.tag_release();
    let server = serve(
        b"fiber staged",
        b"new",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let bindir = setup.root.path().join("bin");
    fs::create_dir(&bindir).unwrap();
    let binary = bindir.join("fiber");
    let keeper = bindir.join("fiber-keeper");
    let observe = Observe {
        debug: None,
        clock: clock.as_ref(),
    };
    let staged = stage_update_observed(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        true,
        BinaryDestinations {
            fiber: Some(&binary),
            keeper: Some(&keeper),
        },
        &observe,
    )
    .unwrap();
    let (staged_binary, staged_keeper) = staged.commit().unwrap();
    let staged_binary = staged_binary.unwrap();
    assert_eq!(staged_keeper, None);
    assert_eq!(staged_binary.parent(), Some(bindir.as_path()));
    assert_eq!(fs::read(staged_binary).unwrap(), b"fiber staged");
}

#[test]
fn an_update_moves_every_member_and_leaves_a_removed_first_party_absent() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    // A newer tag the update moves to.
    setup.release("github.com/acme/widget", "1.1.0");
    setup.tag_release();
    // `memory` ships in the release but is not installed: removed stays
    // removed.
    let server = serve(
        b"marker",
        b"new",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    // The installed binary lives in its own directory, so the staged
    // binary sits beside it rather than in the home.
    let bindir = setup.root.path().join("bin");
    fs::create_dir(&bindir).unwrap();
    let installed = bindir.join("fiber");
    let staged = stage_update(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        true,
        Some(&installed),
    )
    .unwrap();
    let names: Vec<String> = staged.plan().items().map(|i| i.name.clone()).collect();
    assert_eq!(names, ["github.com/acme/widget"]);
    let (binary, _) = staged.commit().unwrap();
    let binary = binary.unwrap();
    assert_eq!(fs::read(&binary).unwrap(), b"marker");
    assert_eq!(binary.parent(), Some(bindir.as_path()));
    assert_eq!(
        fs::read_to_string(setup.home().join("docs/v")).unwrap(),
        "new"
    );
    assert_eq!(
        fs::read_to_string(
            setup
                .home()
                .join("extensions/github.com-acme-widget/extension.json")
        )
        .unwrap(),
        manifest("github.com/acme/widget", "1.1.0")
    );
    assert!(
        !setup.home().join("extensions/memory").exists(),
        "a removed first-party extension stays removed"
    );
}

/// A home the nightly release installed, with its nightly-versioned
/// records, stages an update to that nightly: the shared floor accepts
/// the nightly form, so the update succeeds and keeps the nightly.
#[test]
fn stage_update_to_a_nightly_release_stages_nightly_installed_records() {
    let mut setup = Setup::new();
    let memory = "github.com/aakshintala/fiber/extensions/memory";
    // The member's package lives in the fiber repository, committed
    // before the nightly tag, so the update's clone finds it.
    setup.member(memory, "0.2.1");
    fakes::git::git(&setup.fiber, &["tag", &format!("v{NIGHTLY}")]);
    let server = serve_nightly(b"marker", b"new", &[("memory", &manifest(memory, "0.2.1"))]);
    let clock = fakes::clock::FakeClock::new();
    install_release_observed(
        &setup.home(),
        &Release {
            base: server.url(),
            version: NIGHTLY.into(),
            commit: commit_of(&setup.fiber, &format!("v{NIGHTLY}")),
        },
        clock.as_ref(),
        &Observe {
            debug: None,
            clock: clock.as_ref(),
        },
    )
    .unwrap();
    let staged = stage_update(
        &setup.home(),
        &Target {
            base: server.url(),
            api: server.url(),
            version: NIGHTLY.into(),
            triple: TRIPLE.into(),
        },
        &setup.origin(),
        clock.as_ref(),
        true,
        None,
    )
    .unwrap();
    let names: Vec<String> = staged.plan().items().map(|i| i.name.clone()).collect();
    assert_eq!(names, [memory]);
    let (binary, _) = staged.commit().unwrap();
    let binary = binary.unwrap();
    assert_eq!(std::fs::read(&binary).unwrap(), b"marker");
    let record = setup.record("memory");
    assert_eq!(record["version"], NIGHTLY);
    assert_eq!(record["requested"], true);
}

/// `fresh` holds only members not yet installed: the installed widget
/// the update moves is not fresh, while the dependency its newer tag
/// newly needs joins the plan fresh.
#[test]
fn fresh_names_hold_only_members_not_yet_installed() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.member("github.com/acme/dep", "1.0.0");
    setup.install("github.com/acme/widget");
    // The newer widget newly depends on dep, which nothing installed.
    setup.release_manifest(
        "github.com/acme/widget",
        "1.1.0",
        &serde_json::json!({
            "name": "github.com/acme/widget",
            "version": "1.1.0",
            "fiber": "0.0.0",
            "api": 1,
            "depends": { "github.com/acme/dep": "1.0.0" },
        })
        .to_string(),
    );
    setup.tag_release();
    let server = serve(
        b"marker",
        b"new",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let staged = stage_update(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        true,
        None,
    )
    .unwrap();
    let mut fresh: Vec<&str> = staged.plan().fresh_names().collect();
    fresh.sort();
    assert_eq!(fresh, ["github.com/acme/dep"]);
}

#[test]
fn an_archive_member_keeps_its_requested_and_floor() {
    let mut setup = Setup::new();
    setup.member("github.com/aakshintala/fiber/extensions/memory", "0.1.0");
    setup.install("github.com/aakshintala/fiber/extensions/memory");
    // An update-all run records the floor the archive member keeps.
    let clock = fakes::clock::FakeClock::new();
    plan(
        &setup.home(),
        &Request::UpdateAll("github.com/aakshintala/fiber/extensions/memory".into()),
        RELEASE,
        &setup.origin(),
        clock.as_ref(),
    )
    .unwrap()
    .commit()
    .unwrap();
    assert_eq!(setup.record("memory")["floor"], "v0.1.0");
    setup.tag_release();

    let server = serve(
        b"marker",
        b"new",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let staged = stage_update(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        true,
        None,
    )
    .unwrap();
    staged.commit().unwrap();
    let record = setup.record("memory");
    assert_eq!(record["version"], "0.2.0");
    assert_eq!(record["requested"], true);
    assert_eq!(record["floor"], "v0.1.0");
    assert_eq!(record["source"]["commit"], TAG_COMMIT);
}

#[test]
fn stage_update_uses_the_release_archive_for_first_party_without_git() {
    let mut setup = Setup::new();
    let memory = "github.com/aakshintala/fiber/extensions/memory";
    setup.member(memory, "0.1.0");
    setup.install(memory);
    setup.tag_release();
    let server = serve(
        b"marker",
        b"new",
        &[("memory", &manifest(memory, RELEASE))],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let staged = stage_update(
        &setup.home(),
        &setup.target(&server),
        &setup.no_git_origin(),
        clock.as_ref(),
        true,
        None,
    )
    .unwrap();
    staged.commit().unwrap();

    let record = setup.record("memory");
    assert_eq!(record["version"], RELEASE);
    assert_eq!(record["source"]["commit"], TAG_COMMIT);
}

#[test]
fn archive_extension_update_removes_a_stale_directory_for_its_matching_member() {
    let mut setup = Setup::new();
    setup.member(MEMORY, "0.1.0");
    setup.install(MEMORY);
    setup.tag_release();

    let home = setup.home();
    let stale = config::extensions_dir(&home).join("legacy-memory-copy");
    fs::create_dir_all(&stale).unwrap();
    fs::write(stale.join("extension.json"), manifest(MEMORY, "0.1.0")).unwrap();
    assert!(stale.exists());

    let release_manifest = manifest(MEMORY, RELEASE);
    let server = serve(
        b"marker",
        b"new docs",
        &[("memory", &release_manifest)],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let observe = Observe {
        debug: None,
        clock: clock.as_ref(),
    };
    let staged = stage_extensions_update_observed(
        &home,
        &setup.target(&server),
        &setup.no_git_origin(),
        clock.as_ref(),
        Some(MEMORY),
        &observe,
    )
    .unwrap();

    assert_eq!(staged.commit().unwrap(), vec![MEMORY.to_owned()]);
    assert_eq!(setup.record("memory")["version"], RELEASE);
    assert!(
        !stale.exists(),
        "the old directory for this member is removed"
    );
}

#[test]
fn archive_extension_update_all_stages_two_installed_first_party_members_without_git() {
    let mut setup = Setup::new();
    install_archive_dependency_pair(&mut setup);
    setup.tag_release();
    let memory_manifest = manifest(MEMORY, RELEASE);
    let needs_manifest = serde_json::json!({
        "name": NEEDS_MEMORY,
        "version": "1.1.0",
        "fiber": "0.0.0",
        "api": 1,
        "depends": { MEMORY: RELEASE },
    })
    .to_string();
    let server = serve(
        b"marker",
        b"new docs",
        &[
            ("memory", &memory_manifest),
            ("needs-memory", &needs_manifest),
        ],
        "[]",
    );
    let home = setup.home();
    let binary = setup.root.path().join("fiber-copy");
    let docs = home.join("docs/README.md");
    fs::create_dir_all(docs.parent().unwrap()).unwrap();
    fs::write(&binary, b"fiber remains here").unwrap();
    fs::write(&docs, b"docs remain here").unwrap();
    let clock = fakes::clock::FakeClock::new();
    let observe = Observe {
        debug: None,
        clock: clock.as_ref(),
    };
    let target = setup.target(&server);
    let origin = setup.no_git_origin();
    let staged =
        stage_extensions_update_observed(&home, &target, &origin, clock.as_ref(), None, &observe)
            .unwrap();
    let mut names: Vec<_> = staged
        .plan()
        .items()
        .map(|item| item.name.as_str())
        .collect();
    names.sort();
    assert_eq!(names, [MEMORY, NEEDS_MEMORY]);
    let paths: Vec<String> = server
        .requests()
        .iter()
        .map(|request| request.path.clone())
        .collect();
    assert!(
        paths
            .iter()
            .any(|path| path.contains("fiber-extensions.tar.gz")),
        "the extension archive was fetched: {paths:?}"
    );
    assert!(
        paths
            .iter()
            .all(|path| !path.contains("fiber-docs") && !path.contains("fiber-x86")),
        "the extension-only stage fetches neither docs nor binaries: {paths:?}"
    );
    assert_eq!(staged.commit().unwrap().len(), 2);
    assert_eq!(fs::read(&binary).unwrap(), b"fiber remains here");
    assert_eq!(fs::read(&docs).unwrap(), b"docs remain here");
    assert_eq!(setup.record("memory")["version"], RELEASE);
    assert_eq!(setup.record("memory")["requested"], false);
    assert_eq!(setup.record("memory")["floor"], format!("v{RELEASE}"));
    assert_eq!(setup.record("needs-memory")["version"], RELEASE);
}

#[test]
fn archive_extension_update_named_resolves_only_its_archived_dependency() {
    let mut setup = Setup::new();
    install_archive_dependency_pair(&mut setup);
    let unrelated = "github.com/acme/unrelated";
    setup.member(unrelated, "0.9.0");
    setup.install(unrelated);
    setup.tag_release();
    let memory_manifest = manifest(MEMORY, RELEASE);
    let needs_manifest = serde_json::json!({
        "name": NEEDS_MEMORY,
        "version": "1.1.0",
        "fiber": "0.0.0",
        "api": 1,
        "depends": { MEMORY: RELEASE },
    })
    .to_string();
    let server = serve(
        b"marker",
        b"new docs",
        &[
            ("memory", &memory_manifest),
            ("needs-memory", &needs_manifest),
        ],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let observe = Observe {
        debug: None,
        clock: clock.as_ref(),
    };
    let target = setup.target(&server);
    let origin = setup.no_git_origin();
    let staged = stage_extensions_update_observed(
        &setup.home(),
        &target,
        &origin,
        clock.as_ref(),
        Some(NEEDS_MEMORY),
        &observe,
    )
    .unwrap();
    let mut names: Vec<_> = staged
        .plan()
        .items()
        .map(|item| item.name.as_str())
        .collect();
    names.sort();
    assert_eq!(names, [MEMORY, NEEDS_MEMORY]);
    assert_eq!(staged.commit().unwrap().len(), 2);
    assert_eq!(setup.record("needs-memory")["version"], RELEASE);
    assert_eq!(setup.record("memory")["version"], RELEASE);
    assert_eq!(
        setup.record(&config::dir_name(unrelated))["version"],
        "v0.9.0"
    );
}

#[test]
fn archive_extension_update_drop_removes_staged_members_and_scratch() {
    let mut setup = Setup::new();
    install_archive_dependency_pair(&mut setup);
    setup.tag_release();
    let memory_manifest = manifest(MEMORY, RELEASE);
    let needs_manifest = serde_json::json!({
        "name": NEEDS_MEMORY,
        "version": "1.1.0",
        "fiber": "0.0.0",
        "api": 1,
        "depends": { MEMORY: RELEASE },
    })
    .to_string();
    let server = serve(
        b"marker",
        b"new docs",
        &[
            ("memory", &memory_manifest),
            ("needs-memory", &needs_manifest),
        ],
        "[]",
    );
    let home = setup.home();
    let before_memory = setup.record("memory");
    let needs_dir = config::dir_name(NEEDS_MEMORY);
    let before_needs = setup.record(&needs_dir);
    let binary = setup.root.path().join("fiber-copy");
    let docs = home.join("docs/README.md");
    fs::create_dir_all(docs.parent().unwrap()).unwrap();
    fs::write(&binary, b"fiber remains here").unwrap();
    fs::write(&docs, b"docs remain here").unwrap();
    let clock = fakes::clock::FakeClock::new();
    let observe = Observe {
        debug: None,
        clock: clock.as_ref(),
    };
    let target = setup.target(&server);
    let origin = setup.no_git_origin();
    let staged = stage_extensions_update_observed(
        &home,
        &target,
        &origin,
        clock.as_ref(),
        Some(NEEDS_MEMORY),
        &observe,
    )
    .unwrap();
    let staged_paths: Vec<_> = staged
        .plan()
        .items()
        .map(|item| item.staged().to_owned())
        .collect();
    assert!(!staged_paths.is_empty());
    assert!(staged_paths.iter().all(|path| path.exists()));
    let fetch = config::fetch_scratch_dir(&home);
    assert!(fs::read_dir(&fetch).unwrap().next().is_some());
    drop(staged);
    assert!(staged_paths.iter().all(|path| !path.exists()));
    assert!(fs::read_dir(&fetch).unwrap().next().is_none());
    assert_eq!(setup.record("memory"), before_memory);
    assert_eq!(setup.record(&needs_dir), before_needs);
    assert_eq!(fs::read(&binary).unwrap(), b"fiber remains here");
    assert_eq!(fs::read(&docs).unwrap(), b"docs remain here");
}

#[test]
fn stage_update_names_non_first_party_missing_git_without_git() {
    let mut setup = Setup::new();
    let widget = "github.com/acme/widget";
    setup.member(widget, "1.0.0");
    setup.install(widget);
    setup.tag_release();
    let server = serve(
        b"marker",
        b"new",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", RELEASE),
        )],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let error = match stage_update(
        &setup.home(),
        &setup.target(&server),
        &setup.no_git_origin(),
        clock.as_ref(),
        true,
        None,
    ) {
        Ok(_) => panic!("a non-first-party git member needs git"),
        Err(error) => error,
    };
    assert_eq!(error.code(), ErrorCode::Usage);
    let message = error.to_string();
    assert!(message.contains(widget), "{message}");
    assert!(message.contains("Install git"), "{message}");
}

#[test]
fn an_archive_member_conflicts_with_a_higher_dependency_minimum() {
    let mut setup = Setup::new();
    let memory = "github.com/aakshintala/fiber/extensions/memory";
    setup.member(memory, "0.1.0");
    setup.install(memory);
    setup.tag_release();
    fakes::git::git(&setup.fiber, &["tag", "v0.3.0"]);

    let widget = "github.com/acme/widget";
    setup.member(widget, "1.0.0");
    setup.install(widget);
    setup.release_manifest(
        widget,
        "1.1.0",
        &serde_json::json!({
            "name": widget,
            "version": "1.1.0",
            "fiber": "0.0.0",
            "api": 1,
            "depends": { "github.com/aakshintala/fiber/extensions/memory": "0.3.0" },
        })
        .to_string(),
    );
    let server = serve(
        b"marker",
        b"new",
        &[("memory", &manifest(memory, RELEASE))],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let error = match stage_update(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        true,
        None,
    ) {
        Ok(_) => panic!("a minimum above the archive version conflicts"),
        Err(error) => error,
    };
    assert_eq!(error.code(), ErrorCode::VersionConflict);
    assert!(error.to_string().contains(memory), "{error}");
    assert!(error.to_string().contains("0.3.0"), "{error}");
}

fn test_archive_member(name: &str) -> ArchiveMember {
    ArchiveMember {
        short: "test".into(),
        name: name.into(),
        source: PathBuf::new(),
    }
}

#[test]
fn bundled_update_conflict_accepts_each_first_party_requirer() {
    let memory = "github.com/aakshintala/fiber/extensions/memory";
    let members = [test_archive_member(memory)];
    let first_party = [
        ConflictRequirer::ThisRequest,
        ConflictRequirer::YourInstall,
        ConflictRequirer::YourUpdate,
        ConflictRequirer::Extension(memory.into()),
    ];
    for requirer in first_party {
        let marked = is_bundled_update_conflict(
            memory,
            &ConflictSide {
                requirer: requirer.clone(),
                minimum: "0.2.0".into(),
            },
            &ConflictSide {
                requirer: ConflictRequirer::YourUpdate,
                minimum: "1.0.0".into(),
            },
            &members,
        );
        assert!(marked, "{requirer:?} is a first-party requirer");
    }
}

#[test]
fn bundled_update_conflict_rejects_a_third_party_requirer_or_dependency() {
    let memory = "github.com/aakshintala/fiber/extensions/memory";
    let widget = "github.com/acme/widget";
    let members = [test_archive_member(memory)];
    let side = |requirer| ConflictSide {
        requirer,
        minimum: "1.0.0".into(),
    };
    for (a, b) in [
        (
            side(ConflictRequirer::Extension(widget.into())),
            side(ConflictRequirer::YourUpdate),
        ),
        (
            side(ConflictRequirer::YourInstall),
            side(ConflictRequirer::Extension(widget.into())),
        ),
    ] {
        assert!(
            !is_bundled_update_conflict(memory, &a, &b, &members),
            "a third-party requirer keeps the generic conflict"
        );
    }
    assert!(
        !is_bundled_update_conflict(
            widget,
            &side(ConflictRequirer::YourInstall),
            &side(ConflictRequirer::YourUpdate),
            &members
        ),
        "a third-party dependency keeps the generic conflict"
    );
}

#[test]
fn a_bundled_extension_major_conflict_is_marked_for_cli_recovery_hint() {
    let mut setup = Setup::new();
    let memory = "github.com/aakshintala/fiber/extensions/memory";
    setup.member(memory, "0.1.0");
    setup.install(memory);
    setup.tag_release();

    let version = "1.0.0";
    let server = serve_version_with_commit(
        version,
        b"marker",
        None,
        b"new",
        &[("memory", &manifest(memory, version))],
        "[]",
        fakes::Response::status(200, format!(r#"{{"sha":"{TAG_COMMIT}"}}"#).into_bytes()),
    );
    let mut target = setup.target(&server);
    target.version = version.into();
    let clock = fakes::clock::FakeClock::new();
    let error = match stage_update(
        &setup.home(),
        &target,
        &setup.origin(),
        clock.as_ref(),
        true,
        None,
    ) {
        Ok(_) => panic!("a first-party cross-major update conflicts"),
        Err(error) => error,
    };
    assert_eq!(error.code(), ErrorCode::VersionConflict);
    assert!(
        matches!(
            &error,
            Error::MajorConflict {
                context: ConflictContext::BundledUpdate,
                ..
            }
        ),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(message.contains(memory), "{message}");
    assert!(
        message.contains("two major versions cannot both be installed"),
        "{message}"
    );
}

#[test]
fn a_third_party_major_conflict_keeps_generic_version_conflict_text() {
    let mut setup = Setup::new();
    let memory = "github.com/aakshintala/fiber/extensions/memory";
    setup.member(memory, "0.1.0");
    setup.install(memory);
    let widget = "github.com/acme/widget";
    setup.member(widget, "1.0.0");
    setup.install(widget);
    setup.release_manifest(
        widget,
        "1.1.0",
        &serde_json::json!({
            "name": widget,
            "version": "1.1.0",
            "fiber": "0.0.0",
            "api": 1,
            "depends": { memory: "1.0.0" },
        })
        .to_string(),
    );
    setup.tag_release();

    let server = serve(
        b"marker",
        b"new",
        &[("memory", &manifest(memory, RELEASE))],
        "[]",
    );
    let error = setup.stage_err(&server);
    assert_eq!(error.code(), ErrorCode::VersionConflict);
    assert!(
        matches!(
            &error,
            Error::MajorConflict {
                context: ConflictContext::Resolution,
                ..
            }
        ),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(message.contains(widget), "{message}");
    assert!(
        message.contains("two major versions cannot both be installed"),
        "{message}"
    );
    assert!(!message.contains("install.sh"), "{message}");
}

#[test]
fn docs_are_installed_when_absent() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    assert!(!setup.home().join("docs").exists());
    setup.tag_release();
    let server = serve(
        b"marker",
        b"new",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    stage_update(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        true,
        None,
    )
    .unwrap()
    .commit()
    .unwrap();
    assert_eq!(
        fs::read_to_string(setup.home().join("docs/v")).unwrap(),
        "new"
    );
}

/// The update's pre-stage runs no install step: the step first runs at
/// the commit, in the installed directory.
#[test]
fn an_install_step_runs_at_the_commit_not_the_stage() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    setup.release_manifest(
        "github.com/acme/widget",
        "1.1.0",
        &serde_json::json!({
            "name": "github.com/acme/widget",
            "version": "1.1.0",
            "fiber": "0.0.0",
            "api": 1,
            "install": ["sh", "-c", "touch step-ran"],
        })
        .to_string(),
    );
    setup.tag_release();
    let server = serve(
        b"marker",
        b"new",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let staged = stage_update(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        true,
        None,
    )
    .unwrap();
    for item in staged.plan().items() {
        assert!(
            !item.staged().join("step-ran").exists(),
            "the stage runs no install step for {}",
            item.name
        );
    }
    staged.commit().unwrap();
    assert!(
        setup
            .home()
            .join("extensions/github.com-acme-widget/step-ran")
            .exists(),
        "the commit runs the install step"
    );
}

/// A staged update that stages no docs swaps none in: the commit moves
/// the extensions and leaves `docs/` alone.
#[test]
fn a_stageless_docs_stage_leaves_docs_alone() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    setup.tag_release();
    assert!(!setup.home().join("docs").exists());
    let server = serve(
        b"marker",
        b"new",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    stage_update(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        false,
        None,
    )
    .unwrap()
    .commit()
    .unwrap();
    assert!(
        !setup.home().join("docs").exists(),
        "a stageless docs stage swaps no docs in"
    );
}

/// Dropping a staged update without committing removes the staged docs
/// and installs nothing: the fresh directory beside `docs/` is gone and
/// the installed tree is untouched.
#[test]
fn dropping_a_staged_update_removes_the_staged_docs_and_installs_nothing() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    setup.tag_release();
    let before = setup.installed_state();
    let server = serve(
        b"marker",
        b"new",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let staged = stage_update(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        true,
        None,
    )
    .unwrap();
    // The docs sit staged beside `docs/`, not yet swapped in.
    let fresh: Vec<PathBuf> = fs::read_dir(setup.home())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(".docs-"))
        })
        .collect();
    assert_eq!(fresh.len(), 1, "one staged docs directory: {fresh:?}");
    drop(staged);
    assert!(
        !fresh[0].exists(),
        "dropping the staged update removes the staged docs"
    );
    assert_eq!(
        setup.installed_state(),
        before,
        "dropping the staged update installs nothing"
    );
}

#[test]
fn a_tampered_binary_archive_errors_before_any_rename() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    setup.tag_release();
    let before = setup.installed_state();
    let binary = gzip(&archive(&[(
        header("fiber", b'0', 6, 0o755, ""),
        b"marker".as_slice(),
    )]));
    let binary_file = format!("fiber-{TRIPLE}.tar.gz");
    let server = fakes::ProviderServer::start_routed(
        [
            (
                format!("/download/v{RELEASE}/{binary_file}").as_str(),
                fakes::Response::status(200, b"tampered".to_vec()),
            ),
            (
                format!("/download/v{RELEASE}/{binary_file}.sha256").as_str(),
                fakes::Response::status(200, sha(&binary).into_bytes()),
            ),
        ],
        fakes::Response::status(404, "not found"),
    )
    .unwrap();
    let err = setup.stage_err(&server);
    let Error::ArchiveChecksum { archive, .. } = &err else {
        panic!("a tampered archive fails its checksum: {err}");
    };
    assert_eq!(archive, &binary_file);
    assert_eq!(setup.installed_state(), before);
}

#[test]
fn a_missing_release_commit_api_response_errors_before_any_rename() {
    let mut setup = Setup::new();
    let memory = "github.com/aakshintala/fiber/extensions/memory";
    setup.member(memory, "0.1.0");
    setup.install(memory);
    setup.tag_release();
    let before = setup.installed_state();
    let server = serve_binary_with_commit(
        b"marker",
        None,
        b"new",
        &[("memory", &manifest(memory, RELEASE))],
        "[]",
        fakes::Response::status(404, "missing commit"),
    );
    let err = setup.stage_err(&server);
    let Error::Download { name, why } = &err else {
        panic!("a missing release commit response fails as a download: {err}");
    };
    assert_eq!(name, "release commit");
    assert!(
        why.contains(&format!("{}/commits/v{RELEASE}", server.url())),
        "{err}"
    );
    assert_eq!(setup.installed_state(), before);
}

#[test]
fn an_unreachable_second_member_renames_nothing() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/aaa", "1.0.0");
    setup.member("github.com/acme/zzz", "1.0.0");
    setup.install("github.com/acme/aaa");
    setup.install("github.com/acme/zzz");
    setup.tag_release();
    // The second member's repository vanishes after the install: staging
    // it fails after the first member staged.
    fs::remove_dir_all(&setup.repos["github.com/acme/zzz"]).unwrap();
    let before = setup.installed_state();
    let server = serve(
        b"marker",
        b"new",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let err = setup.stage_err(&server);
    assert!(
        matches!(err, Error::NoRepository { .. }),
        "an unreachable member names its repository: {err}"
    );
    assert!(err.to_string().contains("github.com/acme/zzz"), "{err}");
    assert_eq!(setup.installed_state(), before);
}

#[test]
fn an_empty_extensions_archive_errors_before_any_rename() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    setup.tag_release();
    let before = setup.installed_state();
    let server = serve(b"marker", b"new", &[], "[]");
    let err = setup.stage_err(&server);
    let Error::BadArchive { archive, .. } = &err else {
        panic!("an empty extensions archive fails the layout: {err}");
    };
    assert_eq!(archive, "fiber-extensions.tar.gz");
    assert_eq!(setup.installed_state(), before);
}

#[test]
fn a_moved_git_member_keeps_its_prepared_binary_without_downloading_or_running_steps() {
    fakes::within(
        "retained update binary",
        fakes::Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
        || {
            let mut setup = Setup::new();
            let name = "github.com/acme/widget";
            setup.member(name, "1.0.0");
            let body = b"#!/bin/sh\necho original\n";
            let binary_server =
                fakes::ProviderServer::start([fakes::Response::status(200, body.to_vec())])
                    .unwrap();
            let original_manifest = serde_json::json!({
                "name":name,"version":"1.0.0","fiber":"0.0.0","api":1,
                "install":["sh","-c","echo original >> counter"],
                "binaries":{crate::prepare::platform():{"url":format!("{}/tool",binary_server.url()),"sha256":sha(body)}},
            });
            let repo = &setup.repos[name];
            fs::write(repo.join("extension.json"), original_manifest.to_string()).unwrap();
            fakes::git::git(repo, &["add", "."]);
            fakes::git::git(repo, &["commit", "-qm", "binary"]);
            fakes::git::git(repo, &["tag", "-f", "v1.0.0"]);
            setup.install(name);
            let original = commit_of(repo, "v1.0.0");
            drop(binary_server);
            fs::write(repo.join("extension.json"), serde_json::json!({"name":name,"version":"1.0.0","fiber":"0.0.0","api":1,"install":["sh","-c","exit 99"]}).to_string()).unwrap();
            fakes::git::git(repo, &["add", "."]);
            fakes::git::git(repo, &["commit", "-qm", "moved"]);
            fakes::git::git(repo, &["tag", "-f", "v1.0.0"]);
            let candidate = commit_of(repo, "v1.0.0");
            setup.tag_release();
            let server = serve(
                b"marker",
                b"docs",
                &[(
                    "memory",
                    &manifest("github.com/aakshintala/fiber/extensions/memory", RELEASE),
                )],
                "[]",
            );
            let clock = fakes::clock::SystemClock;
            let staged = stage_update(
                &setup.home(),
                &setup.target(&server),
                &setup.origin(),
                &clock,
                true,
                None,
            )
            .unwrap();
            let notices: Vec<_> = staged.plan().moved_tags().collect();
            assert_eq!(notices.len(), 1);
            assert_eq!(notices[0].installed, original);
            assert_eq!(notices[0].candidate, candidate);
            staged.commit().unwrap();
            let installed = setup.home().join("extensions/github.com-acme-widget");
            assert_eq!(fs::read(installed.join("bin/widget")).unwrap(), body);
            assert_eq!(
                fs::read_to_string(installed.join("counter")).unwrap(),
                "original\n"
            );
            assert_eq!(
                setup.record("github.com-acme-widget")["source"]["commit"],
                original
            );
        },
    );
}

#[test]
fn a_member_binary_mismatch_in_pre_stage_renames_nothing() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    let body = b"#!/bin/sh\necho hi\n";
    let server =
        fakes::ProviderServer::start([fakes::Response::status(200, body.to_vec())]).unwrap();
    let url = format!("{}/tool", server.url());
    // The newer tag carries a binary whose digest does not match: the
    // pre-stage prepare fails before the first rename.
    setup.release_manifest(
        "github.com/acme/widget",
        "1.1.0",
        &serde_json::json!({
            "name": "github.com/acme/widget",
            "version": "1.1.0",
            "fiber": "0.0.0",
            "api": 1,
            "binaries": { crate::prepare::platform(): { "url": url, "sha256": "0".repeat(64) } },
        })
        .to_string(),
    );
    setup.tag_release();
    let before = setup.installed_state();
    let release = serve(
        b"marker",
        b"new",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let err = setup.stage_err(&release);
    let Error::BinaryChecksum { name, url: got } = &err else {
        panic!("a member binary mismatch fails as its checksum failed: {err}");
    };
    assert_eq!(name, "github.com/acme/widget");
    assert_eq!(got, &url);
    assert_eq!(setup.installed_state(), before);
}

#[test]
fn binary_staging_failure_leaves_installed_state_and_staged_keeper_untouched() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    setup.release("github.com/acme/widget", "1.1.0");
    setup.tag_release();
    fs::create_dir_all(setup.home().join("docs")).unwrap();
    fs::write(setup.home().join("docs/README.md"), b"installed docs").unwrap();
    let before = setup.installed_state();
    let blocked_parent = setup.root.path().join("not-a-directory");
    fs::write(&blocked_parent, b"not a directory").unwrap();
    let installed_binary = blocked_parent.join("fiber");
    let keeper_dir = setup.root.path().join("keeper-install");
    fs::create_dir(&keeper_dir).unwrap();
    let installed_keeper = keeper_dir.join("fiber-keeper");
    let server = serve_binary(
        b"new fiber",
        Some(b"new keeper"),
        b"new docs",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let staged = stage_update_observed(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        true,
        BinaryDestinations {
            fiber: Some(&installed_binary),
            keeper: Some(&installed_keeper),
        },
        &Observe {
            debug: None,
            clock: clock.as_ref(),
        },
    )
    .unwrap();
    let err = match staged.commit() {
        Ok(_) => panic!("a fiber staging destination that is not a directory fails"),
        Err(err) => err,
    };
    assert!(
        matches!(err, Error::Io { .. }),
        "the failed staging is an I/O error: {err}"
    );
    assert_eq!(setup.installed_state(), before);
    assert!(
        fs::read_dir(&keeper_dir).unwrap().next().is_none(),
        "a keeper staged before the fiber failure is removed"
    );
}

#[test]
fn fiber_staging_failure_cleans_staged_keeper_and_versions_untouched() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    setup.release("github.com/acme/widget", "1.1.0");
    setup.tag_release();
    let before = setup.installed_state();
    let bindir = setup.root.path().join("installed");
    fs::create_dir(&bindir).unwrap();
    let installed_fiber = bindir.join("fiber");
    fs::write(&installed_fiber, b"old fiber").unwrap();
    let installed_keeper = bindir.join("fiber-keeper");
    fs::write(&installed_keeper, b"old keeper").unwrap();
    let blocked_parent = setup.root.path().join("not-a-directory");
    fs::write(&blocked_parent, b"not a directory").unwrap();
    let blocked_fiber_destination = blocked_parent.join("fiber");
    let server = serve_binary(
        b"new fiber",
        Some(b"new keeper"),
        b"new docs",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let staged = stage_update_observed(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        false,
        BinaryDestinations {
            fiber: Some(&blocked_fiber_destination),
            keeper: Some(&installed_keeper),
        },
        &Observe {
            debug: None,
            clock: clock.as_ref(),
        },
    )
    .unwrap();
    let err = match staged.commit() {
        Ok(_) => panic!("a fiber staging destination whose parent is not a directory fails"),
        Err(err) => err,
    };
    assert!(
        matches!(err, Error::Io { .. }),
        "the failed staging is an I/O error: {err}"
    );
    assert_eq!(fs::read(&installed_fiber).unwrap(), b"old fiber");
    assert_eq!(fs::read(&installed_keeper).unwrap(), b"old keeper");
    assert_eq!(setup.installed_state(), before);
}

#[test]
fn keeper_staging_failure_leaves_installed_fiber_and_versions_untouched() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    setup.release("github.com/acme/widget", "1.1.0");
    setup.tag_release();
    let before = setup.installed_state();
    let bindir = setup.root.path().join("installed");
    fs::create_dir(&bindir).unwrap();
    let installed_fiber = bindir.join("fiber");
    fs::write(&installed_fiber, b"old fiber").unwrap();
    let installed_keeper = bindir.join("fiber-keeper");
    fs::write(&installed_keeper, b"old keeper").unwrap();
    let blocked_parent = setup.root.path().join("not-a-directory");
    fs::write(&blocked_parent, b"not a directory").unwrap();
    let blocked_keeper_destination = blocked_parent.join("fiber-keeper");
    let server = serve_binary(
        b"new fiber",
        Some(b"new keeper"),
        b"new docs",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let staged = stage_update_observed(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        false,
        BinaryDestinations {
            fiber: Some(&installed_fiber),
            keeper: Some(&blocked_keeper_destination),
        },
        &Observe {
            debug: None,
            clock: clock.as_ref(),
        },
    )
    .unwrap();
    let err = match staged.commit() {
        Ok(_) => panic!("a keeper staging destination whose parent is not a directory fails"),
        Err(err) => err,
    };
    assert!(
        matches!(err, Error::Io { .. }),
        "the failed staging is an I/O error: {err}"
    );
    assert_eq!(fs::read(&installed_fiber).unwrap(), b"old fiber");
    assert_eq!(fs::read(&installed_keeper).unwrap(), b"old keeper");
    assert_eq!(setup.installed_state(), before);
}

#[test]
fn fiber_staging_failure_leaves_installed_fiber_and_versions_untouched() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    setup.tag_release();
    fs::create_dir_all(setup.home().join("docs")).unwrap();
    fs::write(setup.home().join("docs/README.md"), b"installed docs").unwrap();
    let before = setup.installed_state();
    let binary = gzip(&archive(&[(
        header("not-fiber", b'0', 6, 0o755, ""),
        b"marker".as_slice(),
    )]));
    let binary_file = format!("fiber-{TRIPLE}.tar.gz");
    let server = fakes::ProviderServer::start_routed(
        [
            (
                format!("/download/v{RELEASE}/{binary_file}").as_str(),
                fakes::Response::status(200, binary.clone()),
            ),
            (
                format!("/download/v{RELEASE}/{binary_file}.sha256").as_str(),
                fakes::Response::status(200, sha(&binary).into_bytes()),
            ),
        ],
        fakes::Response::status(404, "not found"),
    )
    .unwrap();
    let err = setup.stage_err(&server);
    let Error::BadArchive { archive, .. } = &err else {
        panic!("a binary archive without fiber fails the layout: {err}");
    };
    assert_eq!(archive, &binary_file);
    assert_eq!(setup.installed_state(), before);
}

fn keeper_archive_member_errors_before_any_rename(
    keeper_header: [u8; 512],
    keeper_payload: &[u8],
    expected_reason: &str,
) {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    setup.tag_release();
    fs::create_dir_all(setup.home().join("docs")).unwrap();
    fs::write(setup.home().join("docs/README.md"), b"installed docs").unwrap();
    let before = setup.installed_state();
    let binary = gzip(&archive(&[
        (header("fiber", b'0', 6, 0o755, ""), b"marker".as_slice()),
        (keeper_header, keeper_payload),
    ]));
    let binary_file = format!("fiber-{TRIPLE}.tar.gz");
    let server = fakes::ProviderServer::start_routed(
        [
            (
                format!("/download/v{RELEASE}/{binary_file}").as_str(),
                fakes::Response::status(200, binary.clone()),
            ),
            (
                format!("/download/v{RELEASE}/{binary_file}.sha256").as_str(),
                fakes::Response::status(200, sha(&binary).into_bytes()),
            ),
        ],
        fakes::Response::status(404, "not found"),
    )
    .unwrap();
    let err = setup.stage_err(&server);
    let Error::BadArchive { archive, why } = &err else {
        panic!("a malformed keeper member fails the archive: {err}");
    };
    assert_eq!(archive, &binary_file);
    assert!(
        why.contains(expected_reason),
        "the error names the malformed member: {err}"
    );
    assert_eq!(setup.installed_state(), before);
}

#[test]
fn a_non_file_keeper_archive_member_errors_before_any_rename() {
    keeper_archive_member_errors_before_any_rename(
        header("fiber-keeper", b'5', 0, 0o755, ""),
        b"",
        "fiber-keeper",
    );
}

#[test]
fn a_dangling_symlink_keeper_archive_member_errors_before_any_rename() {
    keeper_archive_member_errors_before_any_rename(
        header("fiber-keeper", b'2', 0, 0o777, "missing-target"),
        b"",
        "fiber-keeper",
    );
}

#[test]
fn a_symlink_keeper_archive_member_errors_before_any_rename() {
    keeper_archive_member_errors_before_any_rename(
        header("fiber-keeper", b'2', 0, 0o777, "fiber"),
        b"",
        "fiber-keeper",
    );
}

/// A Linux gnu build stages the musl archive: the fixture serves only
/// the musl archive, and the stage asks for it rather than the gnu
/// name the binary was built against.
#[test]
fn a_gnu_linux_build_stages_the_musl_archive() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    setup.tag_release();
    let server = serve(
        b"marker",
        b"new",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let staged = stage_update(
        &setup.home(),
        &Target {
            base: server.url(),
            api: server.url(),
            version: RELEASE.into(),
            triple: "x86_64-unknown-linux-gnu".into(),
        },
        &setup.origin(),
        clock.as_ref(),
        true,
        None,
    )
    .unwrap();
    let (binary, _) = staged.commit().unwrap();
    let binary = binary.unwrap();
    assert_eq!(fs::read(&binary).unwrap(), b"marker");
    // Only the musl archive is ever fetched: no request names the gnu
    // archive the binary was built against.
    let paths: Vec<String> = server
        .requests()
        .iter()
        .map(|request| request.path.clone())
        .collect();
    assert!(
        paths
            .iter()
            .any(|path| path.contains("fiber-x86_64-unknown-linux-musl.tar.gz")),
        "the stage fetches the musl archive: {paths:?}"
    );
    assert!(
        paths.iter().all(|path| !path.contains("linux-gnu")),
        "no request names the gnu archive: {paths:?}"
    );
}

/// A platform with no published archive fails before any download
/// (`docs/releasing.md`, "Updating" step 2): the error names the
/// platform and every published target, and the fixture sees no
/// request of any kind.
#[test]
fn an_unlisted_platform_fails_before_any_download() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    setup.tag_release();
    let server = serve(
        b"marker",
        b"new",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let err = match stage_update(
        &setup.home(),
        &Target {
            base: server.url(),
            api: server.url(),
            version: RELEASE.into(),
            triple: "x86_64-apple-darwin".into(),
        },
        &setup.origin(),
        clock.as_ref(),
        true,
        None,
    ) {
        Ok(_) => panic!("an unlisted platform stages no update"),
        Err(err) => err,
    };
    assert_eq!(err.code(), ErrorCode::Usage);
    let said = err.to_string();
    assert!(said.contains("x86_64-apple-darwin"), "{said}");
    for archive in [
        "fiber-aarch64-apple-darwin.tar.gz",
        "fiber-x86_64-unknown-linux-musl.tar.gz",
        "fiber-aarch64-unknown-linux-musl.tar.gz",
    ] {
        assert!(said.contains(archive), "{said}");
    }
    // `docs/releasing.md`, "Updating" step 2: an unlisted platform stops
    // before any download.
    assert!(
        server.requests().is_empty(),
        "no download runs: {:?}",
        server.requests()
    );
}

/// Both Linux gnu builds map to their own architecture's musl archive:
/// flipping an arch maps a build at the other's archive, which the
/// release never publishes.
#[test]
fn release_triple_maps_linux_gnu_builds_to_their_musl_archive() {
    assert_eq!(
        release_triple("x86_64-unknown-linux-gnu").unwrap(),
        "x86_64-unknown-linux-musl"
    );
    assert_eq!(
        release_triple("aarch64-unknown-linux-gnu").unwrap(),
        "aarch64-unknown-linux-musl"
    );
}

/// Listed triples stay themselves: both musl archives and the macOS
/// archive pass through untouched.
#[test]
fn release_triple_passes_listed_triples_through() {
    assert_eq!(
        release_triple("x86_64-unknown-linux-musl").unwrap(),
        "x86_64-unknown-linux-musl"
    );
    assert_eq!(
        release_triple("aarch64-unknown-linux-musl").unwrap(),
        "aarch64-unknown-linux-musl"
    );
    assert_eq!(
        release_triple("aarch64-apple-darwin").unwrap(),
        "aarch64-apple-darwin"
    );
}

/// Platforms with no published archive fail with the platform and every
/// published archive named: widening the match to pass one through
/// asks for an archive the release never publishes.
#[test]
fn release_triple_rejects_platforms_with_no_published_archive() {
    for unlisted in ["x86_64-apple-darwin", "x86_64-pc-windows-msvc"] {
        let err = release_triple(unlisted).unwrap_err();
        assert_eq!(err.code(), ErrorCode::Usage, "{unlisted}");
        let said = err.to_string();
        assert!(said.contains(unlisted), "{said}");
        for archive in [
            "fiber-aarch64-apple-darwin.tar.gz",
            "fiber-x86_64-unknown-linux-musl.tar.gz",
            "fiber-aarch64-unknown-linux-musl.tar.gz",
        ] {
            assert!(said.contains(archive), "{said}");
        }
    }
}

/// Every `http_request` line the observed stage writes, in order.
#[derive(Default)]
struct Lines {
    lines: std::sync::Mutex<Vec<HttpRequest>>,
}

impl DebugLog for Lines {
    fn debugging(&self) -> bool {
        true
    }

    fn http_request(&self, request: &HttpRequest) {
        self.lines.lock().unwrap().push(request.clone());
    }
}

impl Lines {
    fn recorded(&self) -> Vec<HttpRequest> {
        self.lines.lock().unwrap().clone()
    }
}

/// An observed stage writes one `extension_release` line per download:
/// the binary, extensions and docs archives and their checksum files.
/// The fixture members carry no binary, so no member line follows.
#[test]
fn an_observed_stage_writes_one_extension_release_line_per_archive() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    setup.release("github.com/acme/widget", "1.1.0");
    setup.tag_release();
    let server = serve(
        b"marker",
        b"new",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let lines = std::sync::Arc::new(Lines::default());
    let observe = Observe {
        debug: Some(std::sync::Arc::clone(&lines) as std::sync::Arc<dyn DebugLog>),
        clock: clock.as_ref(),
    };
    let staged = stage_update_observed(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        true,
        BinaryDestinations {
            fiber: None,
            keeper: None,
        },
        &observe,
    )
    .unwrap();
    let names: Vec<String> = staged
        .plan()
        .items()
        .map(|item| item.name.clone())
        .collect();
    assert_eq!(names, ["github.com/acme/widget"]);
    let lines = lines.recorded();
    let host = server.url().trim_start_matches("http://").to_owned();
    let paths = [
        "/download/v0.2.0/fiber-x86_64-unknown-linux-musl.tar.gz",
        "/download/v0.2.0/fiber-x86_64-unknown-linux-musl.tar.gz.sha256",
        "/download/v0.2.0/fiber-extensions.tar.gz",
        "/download/v0.2.0/fiber-extensions.tar.gz.sha256",
        "/download/v0.2.0/fiber-docs.tar.gz",
        "/download/v0.2.0/fiber-docs.tar.gz.sha256",
    ];
    // `docs/state.md`, "What each part holds": one line per actual release HTTP request, including redirect hops.
    assert_eq!(
        lines.len(),
        paths.len(),
        "one line per archive and checksum: {lines:?}"
    );
    for (line, path) in lines.iter().zip(paths) {
        assert_eq!(line.purpose(), Purpose::ExtensionRelease, "{line:?}");
        assert_eq!(line.host.as_deref(), Some(host.as_str()), "{line:?}");
        assert_eq!(line.path.as_deref(), Some(path), "{line:?}");
        assert_eq!(line.status, Some(200), "{line:?}");
        assert_eq!(line.attempt, 1, "{line:?}");
        assert_eq!(line.request_bytes, 0, "{line:?}");
        assert_eq!(line.identity(), None, "no identity: {line:?}");
        assert_eq!(line.model, None, "no model: {line:?}");
        if let Some(headers) = line.headers_ms {
            assert!(
                headers <= line.total_ms,
                "headers land before the end: {line:?}"
            );
        }
    }
}

/// An unlisted platform stages nothing and writes nothing: the triple
/// check fails before any download, so the observed stage stays silent.
/// No member installs: the check runs before any repository read.
#[test]
fn an_unlisted_platform_stage_writes_no_line() {
    let setup = Setup::new();
    let server = serve(
        b"marker",
        b"new",
        &[(
            "memory",
            &manifest("github.com/aakshintala/fiber/extensions/memory", "0.2.0"),
        )],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let lines = std::sync::Arc::new(Lines::default());
    let observe = Observe {
        debug: Some(std::sync::Arc::clone(&lines) as std::sync::Arc<dyn DebugLog>),
        clock: clock.as_ref(),
    };
    let err = match stage_update_observed(
        &setup.home(),
        &Target {
            base: server.url(),
            api: server.url(),
            version: RELEASE.into(),
            triple: "x86_64-apple-darwin".into(),
        },
        &setup.origin(),
        clock.as_ref(),
        true,
        BinaryDestinations {
            fiber: None,
            keeper: None,
        },
        &observe,
    ) {
        Ok(_) => panic!("an unlisted platform stages no update"),
        Err(err) => err,
    };
    assert_eq!(err.code(), ErrorCode::Usage);
    assert!(
        lines.recorded().is_empty(),
        "no download ran: {:?}",
        lines.recorded()
    );
    assert!(
        server.requests().is_empty(),
        "no download ran: {:?}",
        server.requests()
    );
}

/// The first-party extension the running binary does not know.
const FUTURISTIC: &str = "github.com/aakshintala/fiber/extensions/futuristic";

/// An installed first-party extension the running binary does not know is
/// adopted from the archive: the archive's own manifest names the member,
/// so the running binary trusts it and stages it under its short
/// directory.
#[test]
fn stage_update_adopts_an_installed_extension_the_binary_does_not_know() {
    let mut setup = Setup::new();
    setup.member(FUTURISTIC, "0.1.0");
    setup.install(FUTURISTIC);
    setup.tag_release();
    let server = serve(
        b"marker",
        b"new",
        &[("futuristic", &manifest(FUTURISTIC, "0.2.0"))],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let staged = stage_update(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        true,
        None,
    )
    .unwrap();
    let names: Vec<String> = staged.plan().items().map(|i| i.name.clone()).collect();
    assert_eq!(names, [FUTURISTIC]);
    staged.commit().unwrap();
    let dir = setup.home().join("extensions/futuristic");
    assert_eq!(
        fs::read_to_string(dir.join("extension.json")).unwrap(),
        manifest(FUTURISTIC, "0.2.0")
    );
    assert_eq!(setup.record("futuristic")["name"], FUTURISTIC);
}

/// An unknown first-party extension that is not installed stays absent:
/// the update still succeeds and stages only what is installed.
#[test]
fn stage_update_leaves_an_unknown_first_party_extension_absent_when_not_installed() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    setup.tag_release();
    let server = serve(
        b"marker",
        b"new",
        &[("futuristic", &manifest(FUTURISTIC, "0.2.0"))],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let staged = stage_update(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        true,
        None,
    )
    .unwrap();
    let names: Vec<String> = staged.plan().items().map(|i| i.name.clone()).collect();
    assert_eq!(names, ["github.com/acme/widget"]);
    staged.commit().unwrap();
    assert!(
        server
            .requests()
            .iter()
            .all(|request| request.path != format!("/commits/v{RELEASE}")),
        "no commit lookup for an uninstalled archive member: {:?}",
        server.requests()
    );
    assert!(
        !setup.home().join("extensions/futuristic").exists(),
        "an extension that is not installed is not adopted"
    );
}

/// An uninstalled unknown member whose manifest declares an incompatible
/// API refuses with that manifest's error, not the layout refusal.
#[test]
fn stage_update_refuses_an_uninstalled_unknown_extension_with_a_bad_api() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    setup.tag_release();
    let before = setup.installed_state();
    let bad = serde_json::json!({
        "name": FUTURISTIC,
        "version": "0.2.0",
        "fiber": "0.0.0",
        "api": 99,
    })
    .to_string();
    let server = serve(b"marker", b"new", &[("futuristic", &bad)], "[]");
    let err = setup.stage_err(&server);
    let Error::ApiVersion { name, .. } = &err else {
        panic!("a bad API refuses as its own error: {err}");
    };
    assert_eq!(name, FUTURISTIC);
    assert_eq!(setup.installed_state(), before);
}

/// An archive member that would take the directory of an installed
/// third-party extension refuses before the first rename, naming that
/// directory, and leaves both installs in place.
#[test]
fn an_update_that_would_replace_a_third_party_extension_refuses_before_any_rename() {
    let mut setup = Setup::new();
    // A third-party extension installed from a path, living at
    // `extensions/futuristic/`.
    let src = fakes::TempDir::new("fiber-4392-third-party");
    fs::write(
        src.path().join("extension.json"),
        serde_json::json!({
            "name": "futuristic",
            "version": "1.0.0",
            "fiber": "0.0.0",
            "api": 1,
        })
        .to_string(),
    )
    .unwrap();
    let clock = fakes::clock::FakeClock::new();
    plan(
        &setup.home(),
        &Request::Path(src.path().into()),
        RELEASE,
        &setup.origin(),
        clock.as_ref(),
    )
    .unwrap()
    .commit()
    .unwrap();
    // The first-party extension of the same short, installed from git
    // under its slugged directory.
    setup.member(FUTURISTIC, "0.1.0");
    setup.install(FUTURISTIC);
    setup.tag_release();
    let before = setup.installed_state();
    let server = serve(
        b"marker",
        b"new",
        &[("futuristic", &manifest(FUTURISTIC, "0.2.0"))],
        "[]",
    );
    let err = setup.stage_err(&server);
    assert!(
        err.to_string().contains("extensions/futuristic"),
        "the refusal names the directory: {err}"
    );
    assert_eq!(setup.installed_state(), before);
}

/// One later update leaves a single directory for a layout-accepted
/// unknown: the slugged directory an older install used is stale once the
/// member commits under its short.
#[test]
fn a_later_update_leaves_a_single_directory_for_a_layout_accepted_unknown() {
    let mut setup = Setup::new();
    setup.member(FUTURISTIC, "0.1.0");
    setup.install(FUTURISTIC);
    let slugged = setup
        .home()
        .join("extensions/github.com-aakshintala-fiber-extensions-futuristic");
    assert!(slugged.is_dir(), "the older install used the slugged name");
    setup.tag_release();
    let server = serve(
        b"marker",
        b"new",
        &[("futuristic", &manifest(FUTURISTIC, "0.2.0"))],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    stage_update(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        true,
        None,
    )
    .unwrap()
    .commit()
    .unwrap();
    let root = setup.home().join("extensions");
    let mut dirs: Vec<String> = fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .collect();
    dirs.sort();
    assert_eq!(dirs, ["futuristic"]);
    assert_eq!(
        fs::read_to_string(root.join("futuristic/extension.json")).unwrap(),
        manifest(FUTURISTIC, "0.2.0")
    );
    assert_eq!(setup.record("futuristic")["name"], FUTURISTIC);
}

/// Adopting an archive member while an unrelated member is staged succeeds:
/// the occupied-short refusal only fires when another staged member's slug
/// is the adopted short, so an unrelated staged member never blocks the
/// adopt.
#[test]
fn stage_update_adopts_while_an_unrelated_member_is_staged() {
    let mut setup = Setup::new();
    setup.member("github.com/acme/widget", "1.0.0");
    setup.install("github.com/acme/widget");
    setup.member(FUTURISTIC, "0.1.0");
    setup.install(FUTURISTIC);
    setup.tag_release();
    let server = serve(
        b"marker",
        b"new",
        &[("futuristic", &manifest(FUTURISTIC, "0.2.0"))],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    stage_update(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        true,
        None,
    )
    .unwrap()
    .commit()
    .unwrap();
    assert_eq!(
        fs::read_to_string(setup.home().join("extensions/futuristic/extension.json")).unwrap(),
        manifest(FUTURISTIC, "0.2.0")
    );
    assert_eq!(
        fs::read_to_string(
            setup
                .home()
                .join("extensions/github.com-acme-widget/extension.json")
        )
        .unwrap(),
        manifest("github.com/acme/widget", "1.0.0")
    );
}

/// A file mode restored on drop, so a failure still leaves the tree
/// removable.
struct RestoreMode {
    path: PathBuf,
    mode: u32,
}

impl RestoreMode {
    fn set(path: &Path, mode: u32) -> Self {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        Self {
            path: path.to_owned(),
            mode: 0o755,
        }
    }
}

impl Drop for RestoreMode {
    fn drop(&mut self) {
        fs::set_permissions(&self.path, fs::Permissions::from_mode(self.mode)).unwrap_or(());
    }
}

/// A stale directory that cannot be removed fails the commit with its path,
/// instead of reporting success with the duplicate left behind.
#[test]
fn a_commit_that_cannot_remove_its_stale_directory_reports_it() {
    let mut setup = Setup::new();
    setup.member(FUTURISTIC, "0.1.0");
    setup.install(FUTURISTIC);
    let slugged = setup
        .home()
        .join("extensions/github.com-aakshintala-fiber-extensions-futuristic");
    assert!(slugged.is_dir(), "the older install used the slugged name");
    // A subdirectory holding files, made unwriteable, so removing the
    // stale directory fails with `PermissionDenied`.
    let sub = slugged.join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("v"), "x").unwrap();
    fs::write(sub.join("probe"), "x").unwrap();
    let restore = RestoreMode::set(&sub, 0o500);
    // Precondition: without write permission the probe cannot go, so a
    // root runner fails here loudly instead of passing vacuously.
    let probe_err = fs::remove_file(sub.join("probe")).unwrap_err();
    assert_eq!(
        probe_err.kind(),
        std::io::ErrorKind::PermissionDenied,
        "{probe_err}"
    );
    setup.tag_release();
    let server = serve(
        b"marker",
        b"new",
        &[("futuristic", &manifest(FUTURISTIC, "0.2.0"))],
        "[]",
    );
    let clock = fakes::clock::FakeClock::new();
    let err = stage_update(
        &setup.home(),
        &setup.target(&server),
        &setup.origin(),
        clock.as_ref(),
        true,
        None,
    )
    .unwrap()
    .commit()
    .unwrap_err();
    let Error::Io { path, .. } = &err else {
        panic!("an unremovable stale directory names its path: {err}");
    };
    assert_eq!(path, &slugged, "{err}");
    // The new member committed under its short; only the stale duplicate
    // is left, reported by the error above rather than kept silently.
    assert_eq!(
        fs::read_to_string(setup.home().join("extensions/futuristic/extension.json")).unwrap(),
        manifest(FUTURISTIC, "0.2.0")
    );
    assert!(
        slugged.is_dir(),
        "the stale directory is still reported, not silently kept"
    );
    drop(restore);
}
