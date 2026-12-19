//! The release step's parts: the checksum file, the URL, the docs swap with
//! renames that fail on purpose, a commit that cannot be put back, and the
//! scratch directory.

use std::cell::Cell;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use fakes::ustar::{archive, gzip, header, sha256 as sha};

use super::{
    Observe, Release, expected_digest, fetch_nightly_tag_observed, fetch_tag_commit_observed,
    fetch_verified_observed, install_release_with, latest_stable_tag_observed, remove_empty_dirs,
    swap_docs, url,
};
use crate::Error;
use contract::diag::{DebugLog, HttpRequest, Purpose};

/// The silent observe on `clock`: no sink, so the download writes no line.
fn silent(clock: &fakes::clock::FakeClock) -> Observe<'_> {
    Observe { debug: None, clock }
}

/// Every `http_request` line the observed release calls write, in order.
#[derive(Default)]
struct Lines {
    lines: Mutex<Vec<HttpRequest>>,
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

/// The observed release calls on `clock`, with the sink their lines go to.
fn observed(clock: &fakes::clock::FakeClock) -> (Arc<Lines>, Observe<'_>) {
    let lines = Arc::new(Lines::default());
    let observe = Observe {
        debug: Some(Arc::clone(&lines) as Arc<dyn DebugLog>),
        clock,
    };
    (lines, observe)
}

/// The `extension_release` shape every release line holds: no identity,
/// one GET, nothing posted, and the headers before the end.
fn assert_release_shape(line: &HttpRequest) {
    assert_eq!(line.purpose(), Purpose::ExtensionRelease, "{line:?}");
    assert_eq!(line.identity(), None, "no identity: {line:?}");
    assert_eq!(line.model, None, "no model: {line:?}");
    assert_eq!(line.first_token_ms, None, "no model call: {line:?}");
    assert_eq!(line.attempt, 1, "every download sends once: {line:?}");
    assert_eq!(line.request_bytes, 0, "a download posts nothing: {line:?}");
    if let Some(headers) = line.headers_ms {
        assert!(
            headers <= line.total_ms,
            "headers land before the end: {line:?}"
        );
    }
}

const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn a_checksum_file_holds_its_digest_first() {
    let upper = DIGEST.to_ascii_uppercase();
    let cases: [(String, Option<&str>); 11] = [
        (DIGEST.into(), Some(DIGEST)),
        (format!("{DIGEST}  fiber-docs.tar.gz\n"), Some(DIGEST)),
        (upper, Some(DIGEST)),
        (format!("{DIGEST}\r\n"), Some(DIGEST)),
        (format!("  {DIGEST}\n"), Some(DIGEST)),
        (String::new(), None),
        ("   ".into(), None),
        (DIGEST[..63].into(), None),
        (format!("{DIGEST}0"), None),
        (format!("g{}", &DIGEST[1..]), None),
        (format!("{}  x", &DIGEST[..63]), None),
    ];
    for (text, want) in cases {
        assert_eq!(expected_digest(&text).as_deref(), want, "{text:?}");
    }
}

#[test]
fn a_release_file_is_under_its_version() {
    for base in ["http://x/releases", "http://x/releases/"] {
        assert_eq!(
            url(base, "0.3.0", "fiber-docs.tar.gz"),
            "http://x/releases/download/v0.3.0/fiber-docs.tar.gz"
        );
    }
}

/// What `layout` accepts as an unknown member's short directory name: the
/// characters the short names this binary knows use, so `-` holds and
/// nothing else outside alphanumerics does, and an empty name never counts
/// (the only input distinguishing the emptiness check from `all`, which is
/// vacuous there; unreachable through the filesystem, where directory names
/// are never empty).
#[test]
fn short_names_may_hold_a_dash_but_never_stand_empty() {
    for short in ["futuristic", "my-ext", "a-b", "0"] {
        assert!(super::is_valid_short(short), "{short:?}");
    }
    for short in ["", ".hidden", "a..b", "a/b", "a\\b", "..", "a.b", "a b"] {
        assert!(!super::is_valid_short(short), "{short:?}");
    }
}

/// A Fiber home whose `docs/` holds `old`, and staged docs holding `new`.
struct Docs {
    held: fakes::TempDir,
}

impl Docs {
    fn new(with_old: bool) -> Self {
        let held = fakes::TempDir::new("fiber-swap-docs");
        fs::create_dir(held.path().join(".docs.new")).unwrap();
        fs::write(held.path().join(".docs.new/v"), "new").unwrap();
        if with_old {
            fs::create_dir(held.path().join("docs")).unwrap();
            fs::write(held.path().join("docs/v"), "old").unwrap();
        }
        Self { held }
    }

    fn at(&self, name: &str) -> std::path::PathBuf {
        self.held.path().join(name)
    }

    /// Swaps with a rename that fails on each call number in `fail`.
    fn swap(&self, fail: &[usize]) -> Result<(), Error> {
        let calls = Cell::new(0);
        swap_docs(
            &self.at(".docs.new"),
            &self.at("docs"),
            &self.at(".docs.old"),
            &|from: &Path, to: &Path| {
                calls.set(calls.get() + 1);
                if fail.contains(&calls.get()) {
                    Err(io::Error::other("injected"))
                } else {
                    fs::rename(from, to)
                }
            },
        )
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.held.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

#[test]
fn the_docs_swap_puts_the_new_docs_in_place() {
    for with_old in [true, false] {
        let docs = Docs::new(with_old);
        docs.swap(&[]).unwrap();
        assert_eq!(fs::read_to_string(docs.at("docs/v")).unwrap(), "new");
        assert_eq!(docs.names(), ["docs"], "with old docs: {with_old}");
    }
}

#[test]
fn a_failed_docs_swap_puts_the_old_docs_back() {
    // Moves: docs aside, new docs in place (fails), old docs back.
    let docs = Docs::new(true);
    let err = docs.swap(&[2]).unwrap_err();
    assert!(matches!(err, Error::Io { .. }), "{err:?}");
    assert_eq!(fs::read_to_string(docs.at("docs/v")).unwrap(), "old");
    assert_eq!(docs.names(), [".docs.new", "docs"]);
}

#[test]
fn old_docs_that_cannot_be_put_back_stay_where_the_error_says() {
    let docs = Docs::new(true);
    let err = docs.swap(&[2, 3]).unwrap_err();
    let Error::Rollback { stuck, .. } = &err else {
        panic!("{err:?}");
    };
    assert_eq!(stuck, &[docs.at(".docs.old")]);
    assert!(err.to_string().contains(".docs.old"), "{err}");
    assert_eq!(fs::read_to_string(docs.at(".docs.old/v")).unwrap(), "old");
}

#[test]
fn a_failed_first_install_of_docs_is_the_rename_error() {
    let docs = Docs::new(false);
    let err = docs.swap(&[1, 2]).unwrap_err();
    assert!(matches!(err, Error::Io { .. }), "{err:?}");
    assert_eq!(docs.names(), [".docs.new"]);
}

#[test]
fn a_failed_move_aside_leaves_the_docs() {
    let docs = Docs::new(true);
    docs.swap(&[1]).unwrap_err();
    assert_eq!(fs::read_to_string(docs.at("docs/v")).unwrap(), "old");
}

#[test]
fn docs_that_cannot_be_looked_at_are_an_error_before_any_rename() {
    // `file/docs` cannot be looked at, since `file` is not a directory: the
    // error is that, not a first install's rename.
    let docs = Docs::new(false);
    fs::write(docs.at("file"), "x").unwrap();
    let calls = Cell::new(0);
    let err = swap_docs(
        &docs.at(".docs.new"),
        &docs.at("file/docs"),
        &docs.at(".docs.old"),
        &|_: &Path, _: &Path| {
            calls.set(calls.get() + 1);
            Ok(())
        },
    )
    .unwrap_err();
    let Error::Io { path, source } = &err else {
        panic!("{err:?}");
    };
    assert_eq!(path, &docs.at("file/docs"));
    assert_eq!(source.kind(), io::ErrorKind::NotADirectory, "{err}");
    assert_eq!(calls.get(), 0);
}

/// A release with `docs/v` holding `docs`, and `anthropic` and `memory`.
fn serve(docs: &str) -> fakes::ProviderServer {
    let manifest = |short: &str, kind: &str| {
        serde_json::json!({
            "name": format!("github.com/aakshintala/fiber/{kind}/{short}"),
            "version": "0.0.0",
            "fiber": "0.0.0",
            "api": 1,
        })
        .to_string()
    };
    let anthropic = manifest("anthropic", "providers");
    let memory = manifest("memory", "extensions");
    let file = |name: &str, data: &str| header(name, b'0', data.len() as u64, 0o644, "");
    let docs_gz = gzip(&archive(&[(file("v", docs), docs.as_bytes())]));
    let extensions_gz = gzip(&archive(&[
        (
            file("anthropic/extension.json", &anthropic),
            anthropic.as_bytes(),
        ),
        (file("memory/extension.json", &memory), memory.as_bytes()),
    ]));
    let route = |file: &str| format!("/download/v0.0.0/{file}");
    let ok = |body: &[u8]| fakes::Response::status(200, body.to_vec());
    let paths = [
        route("fiber-docs.tar.gz"),
        route("fiber-docs.tar.gz.sha256"),
        route("fiber-extensions.tar.gz"),
        route("fiber-extensions.tar.gz.sha256"),
    ];
    let bodies = [
        ok(&docs_gz),
        ok(sha(&docs_gz).as_bytes()),
        ok(&extensions_gz),
        ok(sha(&extensions_gz).as_bytes()),
    ];
    fakes::ProviderServer::start_routed(
        paths.iter().map(String::as_str).zip(bodies),
        fakes::Response::status(404, "not found"),
    )
    .unwrap()
}

fn release(server: &fakes::ProviderServer, commit: &str) -> Release {
    Release {
        base: server.url(),
        version: "0.0.0".into(),
        commit: commit.into(),
    }
}

fn commit_of(home: &Path, short: &str) -> String {
    let text = fs::read_to_string(home.join("extensions").join(short).join(".fiber.json")).unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    json["source"]["commit"].as_str().unwrap().to_owned()
}

#[test]
fn a_commit_that_cannot_be_put_back_is_finished_by_the_next_lock() {
    let held = fakes::TempDir::new("fiber-release-rollback");
    let home = held.path().join("home");
    let clock = fakes::clock::FakeClock::new();
    let rename = |from: &Path, to: &Path| fs::rename(from, to);
    install_release_with(
        &home,
        &release(&serve("one"), "aaa"),
        &*clock,
        &rename,
        &silent(clock.as_ref()),
    )
    .unwrap();

    // Moves: anthropic aside, anthropic in place, memory aside, memory in
    // place (fails), then every move back fails too.
    let calls = Cell::new(0);
    let failing = |from: &Path, to: &Path| {
        calls.set(calls.get() + 1);
        if calls.get() >= 4 {
            Err(io::Error::other("injected"))
        } else {
            fs::rename(from, to)
        }
    };
    let err = install_release_with(
        &home,
        &release(&serve("two"), "bbb"),
        &*clock,
        &failing,
        &silent(clock.as_ref()),
    )
    .unwrap_err();
    assert!(matches!(err, Error::Rollback { .. }), "{err:?}");
    assert!(home.join("extensions/.commit").exists());
    assert_eq!(fs::read_to_string(home.join("docs/v")).unwrap(), "one");
    let docs_left = fs::read_dir(&home)
        .unwrap()
        .filter(|e| {
            let name = e.as_ref().unwrap().file_name();
            name.to_string_lossy().starts_with(".docs-")
        })
        .count();
    assert_eq!(docs_left, 0);

    let listed = crate::list(&home, &*clock).unwrap();
    assert_eq!(listed.installed.len(), 2);
    assert!(!home.join("extensions/.commit").exists());
    assert_eq!(commit_of(&home, "anthropic"), "aaa");
    assert_eq!(commit_of(&home, "memory"), "aaa");
}

/// This process's release scratch directories left in `home`'s fetch
/// directory; an absent fetch directory holds none.
fn scratch_left(home: &Path) -> Vec<String> {
    let prefix = format!("fiber-release-{}-", std::process::id());
    let Ok(entries) = fs::read_dir(config::fetch_scratch_dir(home)) else {
        return Vec::new();
    };
    entries
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(&prefix))
        .collect()
}

#[test]
fn the_scratch_directory_is_removed_after_success_and_after_a_refusal() {
    let held = fakes::TempDir::new("fiber-release-scratch");
    let home = held.path().join("home");
    let clock = fakes::clock::FakeClock::new();
    // The scratch exists in the fetch directory while the install renames.
    let seen_in_flight = Cell::new(false);
    let rename = |from: &Path, to: &Path| {
        if !scratch_left(&home).is_empty() {
            seen_in_flight.set(true);
        }
        fs::rename(from, to)
    };
    install_release_with(
        &home,
        &release(&serve("one"), "aaa"),
        &*clock,
        &rename,
        &silent(clock.as_ref()),
    )
    .unwrap();
    assert!(
        seen_in_flight.get(),
        "the scratch was made in the fetch directory"
    );
    // `docs/state.md`, "Fiber home": the scratch is "removed when it ends".
    assert_eq!(scratch_left(&home), Vec::<String>::new());

    let bad = gzip(&archive(&[(header("acme/x", b'0', 0, 0o644, ""), b"")]));
    let docs = gzip(&archive(&[(header("v", b'0', 0, 0o644, ""), b"")]));
    let ok = |body: &[u8]| fakes::Response::status(200, body.to_vec());
    let server = fakes::ProviderServer::start_routed(
        [
            ("/download/v0.0.0/fiber-docs.tar.gz", ok(&docs)),
            (
                "/download/v0.0.0/fiber-docs.tar.gz.sha256",
                ok(sha(&docs).as_bytes()),
            ),
            ("/download/v0.0.0/fiber-extensions.tar.gz", ok(&bad)),
            (
                "/download/v0.0.0/fiber-extensions.tar.gz.sha256",
                ok(sha(&bad).as_bytes()),
            ),
        ],
        fakes::Response::status(404, "not found"),
    )
    .unwrap();
    let err = install_release_with(
        &home,
        &release(&server, "aaa"),
        &*clock,
        &rename,
        &silent(clock.as_ref()),
    )
    .unwrap_err();
    assert!(matches!(err, Error::BadArchive { .. }), "{err:?}");
    assert_eq!(scratch_left(&home), Vec::<String>::new());
}

/// A home whose `cache/extension-fetch` is a regular file, so no scratch
/// directory can be made in Fiber home.
fn home_refusing_a_fetch_scratch(held: &fakes::TempDir) -> std::path::PathBuf {
    let home = held.path().join("home");
    let fetch = config::fetch_scratch_dir(&home);
    fs::create_dir_all(fetch.parent().unwrap()).unwrap();
    fs::write(&fetch, "in the way").unwrap();
    home
}

#[test]
fn fetch_scratch_refused_in_home_fails_install_release() {
    let held = fakes::TempDir::new("fiber-release-scratch-refused");
    let home = home_refusing_a_fetch_scratch(&held);
    let clock = fakes::clock::FakeClock::new();
    let rename = |from: &Path, to: &Path| fs::rename(from, to);
    let err = install_release_with(
        &home,
        &release(&serve("one"), "aaa"),
        &*clock,
        &rename,
        &silent(clock.as_ref()),
    )
    .unwrap_err();
    let Error::Io { path, .. } = &err else {
        panic!("expected Error::Io, got {err:?}");
    };
    assert_eq!(path, &config::fetch_scratch_dir(&home));
    assert!(!home.join("extensions").exists());
    assert!(!home.join("docs").exists());
}

#[test]
fn fetch_scratch_refused_in_home_fails_install_docs_if_missing() {
    let held = fakes::TempDir::new("fiber-docs-scratch-refused");
    let home = home_refusing_a_fetch_scratch(&held);
    let clock = fakes::clock::FakeClock::new();
    let err = super::install_docs_if_missing_observed(
        &home,
        &release(&serve("one"), "aaa"),
        &silent(clock.as_ref()),
    )
    .unwrap_err();
    let Error::Io { path, .. } = &err else {
        panic!("expected Error::Io, got {err:?}");
    };
    assert_eq!(path, &config::fetch_scratch_dir(&home));
    assert!(!home.join("docs").exists());
}

/// A release `fiber-update-fixture` serving a binary archive holding
/// `marker`, the docs and extensions archives, and a release list holding
/// `nightlies`.
fn update_fixture(marker: &[u8], nightlies: serde_json::Value) -> fakes::ProviderServer {
    let binary = gzip(&archive(&[(
        header("fiber", b'0', marker.len() as u64, 0o755, ""),
        marker,
    )]));
    let docs = gzip(&archive(&[(header("v", b'0', 3, 0o644, ""), b"new")]));
    let extensions = gzip(&archive(&[]));
    let ok = |body: Vec<u8>| fakes::Response::status(200, body);
    fakes::ProviderServer::start_routed(
        [
            (
                "/download/v0.2.0/fiber-test-triple.tar.gz",
                ok(binary.clone()),
            ),
            (
                "/download/v0.2.0/fiber-test-triple.tar.gz.sha256",
                ok(sha(&binary).into_bytes()),
            ),
            ("/download/v0.2.0/fiber-docs.tar.gz", ok(docs.clone())),
            (
                "/download/v0.2.0/fiber-docs.tar.gz.sha256",
                ok(sha(&docs).into_bytes()),
            ),
            (
                "/download/v0.2.0/fiber-extensions.tar.gz",
                ok(extensions.clone()),
            ),
            (
                "/download/v0.2.0/fiber-extensions.tar.gz.sha256",
                ok(sha(&extensions).into_bytes()),
            ),
            ("/releases", ok(nightlies.to_string().into_bytes())),
        ],
        fakes::Response::status(404, "not found"),
    )
    .unwrap()
}

fn fixture_nightly_list() -> serde_json::Value {
    serde_json::json!([
        {"tag_name": "v0.2.0", "prerelease": false, "draft": false},
        {"tag_name": "v0.3.0-nightly.20240102", "prerelease": true, "draft": false},
        {"tag_name": "v0.2.9-nightly.20241231", "prerelease": true, "draft": false},
        {"tag_name": "v0.3.0-nightly.20240101", "prerelease": true, "draft": false},
    ])
}

fn fixture_release(server: &fakes::ProviderServer, commit: &str) -> Release {
    Release {
        base: server.url(),
        version: "0.2.0".into(),
        commit: commit.into(),
    }
}

fn serve_commit_response(status: u16, body: &[u8]) -> fakes::ProviderServer {
    fakes::ProviderServer::start_routed(
        [(
            "/commits/v0.2.0",
            fakes::Response::status(status, body.to_vec()),
        )],
        fakes::Response::status(404, "not found"),
    )
    .unwrap()
}

#[test]
fn fetch_tag_commit_accepts_full_lowercase_sha_lengths() {
    for commit in ["0123456789abcdef0123456789abcdef01234567", DIGEST] {
        let body = format!(r#"{{"sha":"{commit}"}}"#);
        let server = serve_commit_response(200, body.as_bytes());
        let clock = fakes::clock::FakeClock::new();
        let (lines, observe) = observed(&clock);
        assert_eq!(
            fetch_tag_commit_observed(&server.url(), "v0.2.0", &observe).unwrap(),
            commit
        );
        let lines = lines.recorded();
        assert_eq!(lines.len(), 1, "one commit GET: {lines:?}");
        let line = &lines[0];
        assert_release_shape(line);
        assert_eq!(line.path.as_deref(), Some("/commits/v0.2.0"), "{line:?}");
        assert_eq!(line.status, Some(200), "{line:?}");
        assert_eq!(line.response_bytes, body.len() as u64, "{line:?}");
    }
}

#[test]
fn fetch_tag_commit_rejects_bad_json_missing_sha_and_invalid_hashes() {
    let mut bodies = vec![
        b"not JSON".to_vec(),
        br#"{"commit":"0123456789abcdef0123456789abcdef01234567"}"#.to_vec(),
    ];
    for length in [39, 41, 63, 65] {
        bodies.push(format!(r#"{{"sha":"{}"}}"#, "a".repeat(length)).into_bytes());
    }
    bodies.push(format!(r#"{{"sha":"{}"}}"#, "A".repeat(40)).into_bytes());
    for body in bodies {
        let server = serve_commit_response(200, &body);
        let clock = fakes::clock::FakeClock::new();
        let error =
            fetch_tag_commit_observed(&server.url(), "v0.2.0", &silent(&clock)).unwrap_err();
        let Error::Download { name, why } = error else {
            panic!("an invalid commit response is a download error: {error}");
        };
        assert_eq!(name, "release commit");
        assert!(
            why.contains(&format!("{}/commits/v0.2.0", server.url())),
            "{why}"
        );
    }
}

#[test]
fn fetch_tag_commit_names_api_rate_limit_failures() {
    let server = serve_commit_response(403, b"API rate limit exceeded");
    let clock = fakes::clock::FakeClock::new();
    let error = fetch_tag_commit_observed(&server.url(), "v0.2.0", &silent(&clock)).unwrap_err();
    let Error::Download { name, why } = error else {
        panic!("a rate-limited commit lookup is a download error: {error}");
    };
    assert_eq!(name, "release commit");
    assert!(
        why.contains(&format!("{}/commits/v0.2.0", server.url())),
        "{why}"
    );
}

#[test]
fn fetch_verified_returns_the_checked_bytes() {
    let server = update_fixture(b"marker", fixture_nightly_list());
    let release = fixture_release(&server, "abc1234");
    let clock = fakes::clock::FakeClock::new();
    let bytes = fetch_verified_observed(
        &release,
        "fiber-test-triple.tar.gz",
        &silent(clock.as_ref()),
    )
    .unwrap();
    let archived = gzip(&archive(&[(
        header("fiber", b'0', 6, 0o755, ""),
        b"marker".as_slice(),
    )]));
    assert_eq!(bytes, archived);
}

#[test]
fn fetch_verified_refuses_a_tampered_archive() {
    let binary = gzip(&archive(&[(
        header("fiber", b'0', 6, 0o755, ""),
        b"marker",
    )]));
    let server = fakes::ProviderServer::start_routed(
        [
            (
                "/download/v0.2.0/fiber-test-triple.tar.gz",
                fakes::Response::status(200, b"tampered".to_vec()),
            ),
            (
                "/download/v0.2.0/fiber-test-triple.tar.gz.sha256",
                fakes::Response::status(200, sha(&binary).into_bytes()),
            ),
        ],
        fakes::Response::status(404, "not found"),
    )
    .unwrap();
    let release = fixture_release(&server, "abc1234");
    let clock = fakes::clock::FakeClock::new();
    let err = fetch_verified_observed(
        &release,
        "fiber-test-triple.tar.gz",
        &silent(clock.as_ref()),
    )
    .unwrap_err();
    let Error::ArchiveChecksum { archive, .. } = &err else {
        panic!("a tampered archive fails its checksum: {err}");
    };
    assert_eq!(archive, "fiber-test-triple.tar.gz");
}

#[test]
fn fetch_verified_names_a_missing_checksum_file() {
    let server = fakes::ProviderServer::start_routed(
        [(
            "/download/v0.2.0/fiber-test-triple.tar.gz",
            fakes::Response::status(200, b"bytes".to_vec()),
        )],
        fakes::Response::status(404, "not found"),
    )
    .unwrap();
    let release = fixture_release(&server, "abc1234");
    let clock = fakes::clock::FakeClock::new();
    let err = fetch_verified_observed(
        &release,
        "fiber-test-triple.tar.gz",
        &silent(clock.as_ref()),
    )
    .unwrap_err();
    let Error::Download { name, .. } = &err else {
        panic!("a missing checksum fails the download: {err}");
    };
    assert_eq!(name, "fiber-test-triple.tar.gz.sha256");
}

#[test]
fn unpack_release_archive_writes_the_members_under_the_directory() {
    let marker = b"marker";
    let archive = gzip(&archive(&[(
        header("fiber", b'0', marker.len() as u64, 0o755, ""),
        marker.as_slice(),
    )]));
    let held = fakes::TempDir::new("fiber-unpack-release");
    let into = held.path().join("binary");
    std::fs::create_dir(&into).unwrap();
    super::unpack_release_archive(&archive, &into, "fiber-test-triple.tar.gz").unwrap();
    assert_eq!(std::fs::read(into.join("fiber")).unwrap(), marker);
}

#[test]
fn unpack_release_archive_names_a_refused_archive() {
    let held = fakes::TempDir::new("fiber-unpack-release-bad");
    let into = held.path().join("binary");
    std::fs::create_dir(&into).unwrap();
    let err =
        super::unpack_release_archive(b"not gzip", &into, "fiber-test-triple.tar.gz").unwrap_err();
    let Error::BadArchive { archive, .. } = &err else {
        panic!("a refused archive names itself: {err}");
    };
    assert_eq!(archive, "fiber-test-triple.tar.gz");
}

#[test]
fn staged_docs_swap_into_an_absent_or_present_docs_directory() {
    for with_old in [true, false] {
        let held = fakes::TempDir::new("fiber-stage-docs");
        let home = held.path().join("home");
        ::support::private_fs::create_private_dir(&home).unwrap();
        if with_old {
            std::fs::create_dir(home.join("docs")).unwrap();
            std::fs::write(home.join("docs/v"), "old").unwrap();
        }
        let docs = gzip(&archive(&[(header("v", b'0', 3, 0o644, ""), b"new")]));
        let scratch = super::Scratch::create(held.path(), "fiber-stage-docs", 0o700).unwrap();
        let fresh = super::stage_docs_from(&home, &docs, scratch.path()).unwrap();
        assert!(fresh.starts_with(&home));
        super::swap_docs_in(&home, &fresh).unwrap();
        assert_eq!(std::fs::read_to_string(home.join("docs/v")).unwrap(), "new");
    }
}

#[test]
fn staged_docs_refuse_an_empty_archive_before_any_rename() {
    let held = fakes::TempDir::new("fiber-stage-docs-empty");
    let scratch_held = fakes::TempDir::new("fiber-stage-docs-empty-scratch");
    let scratch =
        super::Scratch::create(scratch_held.path(), "fiber-stage-docs-empty", 0o700).unwrap();
    let err =
        super::stage_docs_from(held.path(), &gzip(&archive(&[])), scratch.path()).unwrap_err();
    let Error::BadArchive { archive, why } = &err else {
        panic!("empty docs fail the staging: {err}");
    };
    assert_eq!(archive, "fiber-docs.tar.gz");
    assert!(why.contains("no entries"), "{err}");
    assert!(held.path().read_dir().unwrap().next().is_none());
}

#[test]
fn install_docs_if_missing_leaves_present_docs_alone() {
    let held = fakes::TempDir::new("fiber-docs-if-missing");
    let home = held.path().join("home");
    std::fs::create_dir_all(home.join("docs")).unwrap();
    std::fs::write(home.join("docs/v"), "old").unwrap();
    let server = update_fixture(b"marker", fixture_nightly_list());
    super::install_docs_if_missing(&home, &fixture_release(&server, "abc1234")).unwrap();
    assert_eq!(std::fs::read_to_string(home.join("docs/v")).unwrap(), "old");
    assert!(server.requests().is_empty());
}

#[test]
fn install_docs_if_missing_installs_absent_docs() {
    let held = fakes::TempDir::new("fiber-docs-if-absent");
    let home = held.path().join("home");
    ::support::private_fs::create_private_dir(&home).unwrap();
    let server = update_fixture(b"marker", fixture_nightly_list());
    super::install_docs_if_missing(&home, &fixture_release(&server, "abc1234")).unwrap();
    assert_eq!(std::fs::read_to_string(home.join("docs/v")).unwrap(), "new");
}

#[test]
fn fetch_nightly_tag_picks_the_newest_base_then_date() {
    let server = update_fixture(b"marker", fixture_nightly_list());
    assert_eq!(
        super::fetch_nightly_tag(&server.url()).unwrap(),
        "v0.3.0-nightly.20240102"
    );
}

/// Two entries equal in (base, date) keep the deterministic winner: the
/// strictly-greater comparison holds the first the list names, in either
/// order. The `v` prefix is not part of the key, so `v0.3.0-nightly.D`
/// and `0.3.0-nightly.D` tie.
#[test]
fn fetch_nightly_tag_keeps_the_first_of_equal_base_and_date() {
    let server = update_fixture(
        b"marker",
        serde_json::json!([
            {"tag_name": "v0.3.0-nightly.20240101", "prerelease": true, "draft": false},
            {"tag_name": "0.3.0-nightly.20240101", "prerelease": true, "draft": false},
        ]),
    );
    assert_eq!(
        super::fetch_nightly_tag(&server.url()).unwrap(),
        "v0.3.0-nightly.20240101"
    );
    let server = update_fixture(
        b"marker",
        serde_json::json!([
            {"tag_name": "0.3.0-nightly.20240101", "prerelease": true, "draft": false},
            {"tag_name": "v0.3.0-nightly.20240101", "prerelease": true, "draft": false},
        ]),
    );
    assert_eq!(
        super::fetch_nightly_tag(&server.url()).unwrap(),
        "0.3.0-nightly.20240101"
    );
}

#[test]
fn fetch_nightly_tag_skips_what_is_not_a_matching_release() {
    let list = serde_json::json!([
        {"tag_name": "v0.3.0", "prerelease": false, "draft": false},
        {"tag_name": "v0.3.0-nightly.20240101", "prerelease": false, "draft": false},
        {"tag_name": "v0.3.0-nightly.20240101", "prerelease": true, "draft": true},
        {"tag_name": "v0.3.0-nightly.2024010", "prerelease": true, "draft": false},
        {"tag_name": 7, "prerelease": true, "draft": false},
        {"prerelease": true, "draft": false},
        "v0.3.0-nightly.20240101",
    ]);
    let server = update_fixture(b"marker", list);
    let err = super::fetch_nightly_tag(&server.url()).unwrap_err();
    let Error::NoNightly { url, .. } = &err else {
        panic!("no matching nightly names the channel: {err}");
    };
    assert!(err.to_string().contains("`nightly`"), "{err}");
    assert_eq!(
        url.as_str(),
        format!("{}/releases?per_page=100", server.url())
    );
}

#[test]
fn fetch_nightly_tag_names_a_failed_list() {
    let server = fakes::ProviderServer::start_routed(
        [("/releases", fakes::Response::status(500, "boom"))],
        fakes::Response::status(404, "not found"),
    )
    .unwrap();
    let err = super::fetch_nightly_tag(&server.url()).unwrap_err();
    let Error::Download { name, why } = &err else {
        panic!("a failed list names its URL: {err}");
    };
    assert!(
        why.contains(&format!("{}/releases?per_page=100", server.url())),
        "{err}"
    );
    assert_eq!(name, "nightly");
}

#[test]
fn latest_stable_tag_reads_the_redirect_tag() {
    let mut redirect = fakes::Response::status(302, "");
    redirect
        .headers
        .push(("location".into(), "/releases/tag/v0.2.0".into()));
    let server = fakes::ProviderServer::start_routed(
        [
            ("/releases/latest", redirect),
            ("/releases/tag/v0.2.0", fakes::Response::status(200, "")),
        ],
        fakes::Response::status(404, "not found"),
    )
    .unwrap();
    assert_eq!(
        super::latest_stable_tag(&server.url()).unwrap(),
        Some("v0.2.0".into())
    );
}

#[test]
fn latest_stable_tag_names_a_failed_redirect() {
    let server = fakes::ProviderServer::start([fakes::Response::status(500, "nope")]).unwrap();
    let err = super::latest_stable_tag(&server.url()).unwrap_err();
    let Error::Download { name, why } = err else {
        panic!("a failed redirect fails as its download failed: {err}");
    };
    assert_eq!(name, "stable");
    assert!(
        why.contains(&server.url()),
        "the failure names the URL: {why}"
    );
}

/// An observed nightly tag writes its list's line: the server's host,
/// the list's path without the query, status 200, and the served list
/// count.
#[test]
fn an_observed_nightly_tag_writes_its_lists_line() {
    let server = update_fixture(b"marker", fixture_nightly_list());
    let clock = fakes::clock::FakeClock::new();
    let (lines, observe) = observed(&clock);
    let tag = fetch_nightly_tag_observed(&server.url(), &observe).unwrap();
    assert_eq!(tag, "v0.3.0-nightly.20240102");
    let lines = lines.recorded();
    // `docs/state.md`, "What each part holds": one line per actual release HTTP request, including redirect hops.
    assert_eq!(lines.len(), 1, "one line per list: {lines:?}");
    let line = &lines[0];
    assert_release_shape(line);
    let host = server.url().trim_start_matches("http://").to_owned();
    assert_eq!(line.host.as_deref(), Some(host.as_str()), "{line:?}");
    // The query never reaches the line.
    assert_eq!(line.path.as_deref(), Some("/releases"), "{line:?}");
    assert_eq!(line.status, Some(200), "{line:?}");
}

/// A stable redirect to `/releases` has no tag, rather than the word
/// `releases` being treated as a version.
#[test]
fn latest_stable_tag_returns_none_for_releases_without_a_tag() {
    let mut redirect = fakes::Response::status(302, "");
    redirect
        .headers
        .push(("location".into(), "/releases".into()));
    let server = fakes::ProviderServer::start_routed(
        [
            ("/releases/latest", redirect),
            ("/releases", fakes::Response::status(200, "")),
        ],
        fakes::Response::status(404, "not found"),
    )
    .unwrap();
    let clock = fakes::clock::FakeClock::new();
    let tag = latest_stable_tag_observed(&server.url(), &silent(&clock)).unwrap();
    assert_eq!(tag, None);
}

#[test]
fn latest_stable_tag_returns_none_for_repository_releases_path() {
    let path = "/aakshintala/fiber";
    let mut redirect = fakes::Response::status(302, "");
    redirect
        .headers
        .push(("location".into(), format!("{path}/releases")));
    let server = fakes::ProviderServer::start_routed(
        [
            ("/aakshintala/fiber/releases/latest", redirect),
            (
                "/aakshintala/fiber/releases",
                fakes::Response::status(200, ""),
            ),
        ],
        fakes::Response::status(404, "not found"),
    )
    .unwrap();
    let clock = fakes::clock::FakeClock::new();
    let web_base = format!("{}{path}", server.url());
    let tag = latest_stable_tag_observed(&web_base, &silent(&clock)).unwrap();
    assert_eq!(tag, None);
}

/// An observed stable-tag lookup writes a line for both the redirect
/// request and the final request.
#[test]
fn an_observed_stable_tag_writes_its_probes_line() {
    let mut redirect = fakes::Response::status(302, "");
    redirect
        .headers
        .push(("location".into(), "/releases/tag/v0.2.0".into()));
    let server = fakes::ProviderServer::start_routed(
        [
            ("/releases/latest", redirect),
            ("/releases/tag/v0.2.0", fakes::Response::status(200, "")),
        ],
        fakes::Response::status(404, "not found"),
    )
    .unwrap();
    let clock = fakes::clock::FakeClock::new();
    let (lines, observe) = observed(&clock);
    let tag = latest_stable_tag_observed(&server.url(), &observe).unwrap();
    assert_eq!(tag.as_deref(), Some("v0.2.0"));
    let lines = lines.recorded();
    // `docs/state.md`, "What each part holds": one line per actual release HTTP request, each redirect included.
    assert_eq!(lines.len(), 2, "one line per request: {lines:?}");
    for line in &lines {
        assert_release_shape(line);
        assert_eq!(line.response_bytes, 0, "the body is never read: {line:?}");
    }
    assert_eq!(lines[0].path.as_deref(), Some("/releases/latest"));
    assert_eq!(lines[0].status, Some(302));
    assert_eq!(lines[1].path.as_deref(), Some("/releases/tag/v0.2.0"));
    assert_eq!(lines[1].status, Some(200));
}

#[test]
fn latest_stable_tag_preserves_a_tag_named_releases() {
    let path = "/aakshintala/fiber";
    let target = format!("{path}/releases/tag/releases");
    let mut redirect = fakes::Response::status(302, "");
    redirect
        .headers
        .push(("location".into(), target.clone()));
    let latest = format!("{path}/releases/latest");
    let server = fakes::ProviderServer::start_routed(
        [
            (latest.as_str(), redirect),
            (target.as_str(), fakes::Response::status(200, "")),
        ],
        fakes::Response::status(404, "not found"),
    )
    .unwrap();
    let clock = fakes::clock::FakeClock::new();
    let web_base = format!("{}{path}", server.url());
    let tag = latest_stable_tag_observed(&web_base, &silent(&clock)).unwrap();
    assert_eq!(tag.as_deref(), Some("releases"));
}

#[test]
fn latest_stable_tag_preserves_other_empty_redirect_targets() {
    for target in ["/", "/releases/tag/"] {
        let mut redirect = fakes::Response::status(302, "");
        redirect.headers.push(("location".into(), target.into()));
        let server = fakes::ProviderServer::start_routed(
            [
                ("/releases/latest", redirect),
                (target, fakes::Response::status(200, "")),
            ],
            fakes::Response::status(404, "not found"),
        )
        .unwrap();
        let clock = fakes::clock::FakeClock::new();
        let tag = latest_stable_tag_observed(&server.url(), &silent(&clock)).unwrap();
        assert_eq!(tag.as_deref(), Some(""), "redirect to {target}");
    }
}

/// An observed stable tag whose probe fails with a status keeps the
/// status and the header timing: a response arrived, so the line is a
/// status line with zero body bytes, as a download's is.
#[test]
fn an_observed_stable_tag_failure_keeps_the_status_and_header_timing() {
    let server = fakes::ProviderServer::start([fakes::Response::status(500, "boom")]).unwrap();
    let clock = fakes::clock::FakeClock::new();
    let (lines, observe) = observed(&clock);
    let err = latest_stable_tag_observed(&server.url(), &observe).unwrap_err();
    assert!(
        matches!(err, super::Error::Download { .. }),
        "a failed probe names its URL: {err}"
    );
    let lines = lines.recorded();
    // `docs/state.md`, "What each part holds": one line per actual release HTTP request, including redirect hops.
    assert_eq!(lines.len(), 1, "one line per probe: {lines:?}");
    let line = &lines[0];
    assert_release_shape(line);
    assert_eq!(line.path.as_deref(), Some("/releases/latest"), "{line:?}");
    assert_eq!(line.status, Some(500), "{line:?}");
    assert_eq!(
        line.headers_ms,
        Some(0),
        "the response head arrived: {line:?}"
    );
    assert_eq!(
        line.response_bytes, 0,
        "the error body is never read: {line:?}"
    );
}

/// An observed nightly tag whose list fails writes only the lists
/// line: the rejection never reads a target, and the failed status
/// keeps zero body bytes.
#[test]
fn an_observed_nightly_tag_failure_writes_only_the_lists_line() {
    let server = fakes::ProviderServer::start_routed(
        [("/releases", fakes::Response::status(500, "boom"))],
        fakes::Response::status(404, "not found"),
    )
    .unwrap();
    let clock = fakes::clock::FakeClock::new();
    let (lines, observe) = observed(&clock);
    let err = super::fetch_nightly_tag_observed(&server.url(), &observe).unwrap_err();
    assert!(
        matches!(err, super::Error::Download { .. }),
        "a failed list names its URL: {err}"
    );
    let lines = lines.recorded();
    // `docs/state.md`, "What each part holds": one line per actual release HTTP request, including redirect hops.
    assert_eq!(lines.len(), 1, "the rejection reads no target: {lines:?}");
    let line = &lines[0];
    assert_release_shape(line);
    let host = server.url().trim_start_matches("http://").to_owned();
    assert_eq!(line.host.as_deref(), Some(host.as_str()), "{line:?}");
    assert_eq!(line.path.as_deref(), Some("/releases"), "{line:?}");
    assert_eq!(line.status, Some(500), "{line:?}");
    assert_eq!(
        line.response_bytes, 0,
        "the error body is never read: {line:?}"
    );
}

/// `remove_empty_dirs` skips a directory already gone and carries on to the
/// next, and stops at one it cannot remove (here, one that is not empty),
/// leaving the rest.
#[test]
fn removing_empty_directories_skips_a_gone_one_and_stops_at_a_full_one() {
    let held = fakes::TempDir::new("fiber-remove-empty-dirs");
    let root = held.path();
    let (gone, empty, full, after) = (
        root.join("gone"),
        root.join("empty"),
        root.join("full"),
        root.join("after"),
    );
    for dir in [&empty, &full, &after] {
        fs::create_dir(dir).unwrap();
    }
    fs::write(full.join("kept"), "x").unwrap();

    remove_empty_dirs(&[gone, empty.clone()]);
    assert!(!empty.exists(), "the walk went past the missing directory");

    remove_empty_dirs(&[full.clone(), after.clone()]);
    assert!(full.exists(), "a directory holding a file stays");
    assert!(after.exists(), "the walk ended at the directory it kept");
}
