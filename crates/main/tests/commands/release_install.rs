//! Binary-level tests of the release install step `install.sh` runs
//! (`docs/releasing.md`, "Installing"): the built `fiber release-install`
//! puts a fixture release's docs and first-party extensions in place, and
//! `fiber extension list` reads each one as healthy, recorded at the
//! binary's commit. A build with no commit refuses instead. Every run
//! carries a wall-clock deadline.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

use fakes::ustar::{archive, gzip, header, sha256};
use serde_json::json;
use support::{Deadline, Output, Setup, spawn_watched};

/// The version the binary under test was built as.
const VERSION: &str = env!("CARGO_PKG_VERSION");

trait SetupExt: Sized {
    fn new_without_dirs() -> Self;
    fn run_in_root(&self, args: &[&str]) -> Output;
}

impl SetupExt for Setup {
    fn new_without_dirs() -> Self {
        let deadline = Deadline::start();
        Self {
            deadline,
            root: fakes::TempDir::new("fri"),
            hub_slots: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Runs `fiber` with `args` and waits for it under the test's
    /// [`Deadline`].
    #[track_caller]
    fn run_in_root(&self, args: &[&str]) -> Output {
        let mut command = Command::new(crate::support::fiber_release_binary());
        command
            .args(args)
            .current_dir(self.root.path())
            .env_clear()
            .envs(fakes::child_env())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.root.path())
            .env("FIBER_HOME", self.home())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (child, watchdog) = spawn_watched(&mut command);
        let group = child.id();
        let (done, finished) = mpsc::channel();
        thread::spawn(move || done.send(child.wait_with_output()).unwrap());
        let output = match self.deadline.recv(&finished) {
            Ok(output) => output.unwrap(),
            Err(_) => support::expired(
                self.deadline,
                group,
                &finished,
                &format!("`fiber {}` to exit", args.join(" ")),
            ),
        };
        watchdog.stand_down(self.deadline.cleanup_phase());
        Output::from(output)
    }
}

/// A release of `anthropic` and `memory` at this binary's version, served
/// at `/download/v<version>/`.
fn serve() -> fakes::ProviderServer {
    let manifest = |short: &str, kind: &str| {
        json!({
            "name": format!("github.com/aakshintala/fiber/{kind}/{short}"),
            "version": VERSION,
            "fiber": "0.0.0",
            "api": 1,
        })
        .to_string()
    };
    let anthropic = manifest("anthropic", "providers");
    let memory = manifest("memory", "extensions");
    let file = |name: &str, data: &str| header(name, b'0', data.len() as u64, 0o644, "");
    let docs = gzip(&archive(&[(file("README.md", "docs"), b"docs")]));
    let extensions = gzip(&archive(&[
        (
            file("anthropic/extension.json", &anthropic),
            anthropic.as_bytes(),
        ),
        (file("memory/extension.json", &memory), memory.as_bytes()),
    ]));
    let ok = |body: Vec<u8>| fakes::Response::status(200, body);
    let routes = [
        ("fiber-docs.tar.gz", ok(docs.clone())),
        ("fiber-docs.tar.gz.sha256", ok(sha256(&docs).into_bytes())),
        ("fiber-extensions.tar.gz", ok(extensions.clone())),
        (
            "fiber-extensions.tar.gz.sha256",
            ok(sha256(&extensions).into_bytes()),
        ),
    ]
    .map(|(file, response)| (format!("/download/v{VERSION}/{file}"), response));
    fakes::ProviderServer::start_routed(
        routes
            .iter()
            .map(|(path, response)| (path.as_str(), response.clone())),
        fakes::Response::status(404, "not found"),
    )
    .unwrap()
}

/// The commit `fiber --version` shows, if the build recorded one: the
/// recorded commit's first 7 characters.
#[track_caller]
fn commit(setup: &Setup) -> Option<String> {
    let run = setup.run_in_root(&["--version"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let line = run.stdout.trim();
    let open = line.find('(')?;
    Some(line.get(open + 1..line.len() - 1).unwrap().to_owned())
}

/// Whether `text` is a full commit SHA: 40 lowercase hex digits.
fn is_full_sha(text: &str) -> bool {
    text.len() == 40
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[test]
fn the_step_installs_what_extension_list_reads_as_healthy() {
    let setup = Setup::new_without_dirs();
    let server = serve();
    let url = server.url();
    let run = setup.run_in_root(&["release-install", VERSION, "--base-url", &url]);
    let Some(commit) = commit(&setup) else {
        assert_eq!(run.code, Some(1), "{}", run.stderr);
        assert_eq!(
            run.stderr,
            "fiber: This build records no commit, so it cannot install a release's extensions.\n"
        );
        assert!(server.requests().is_empty());
        return;
    };
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(
        run.stderr,
        "fiber: installed memory\nfiber: installed anthropic\nfiber: installed docs\n"
    );
    assert_eq!(
        fs::read_to_string(setup.home().join("docs/README.md")).unwrap(),
        "docs"
    );
    let listed = setup.run_in_root(&["extension", "list"]);
    assert_eq!(listed.code, Some(0), "{}", listed.stderr);
    // The records hold the full SHA; `--version` shows its first 7.
    let mut full: Option<String> = None;
    for line in listed.stdout.lines() {
        let mut fields = line.split_whitespace();
        fields.next();
        fields.next();
        let record = fields.next().unwrap_or("missing").to_owned();
        assert!(is_full_sha(&record), "{line:?} records no full SHA");
        assert!(
            record.starts_with(&commit),
            "{record:?} is not the commit --version shows"
        );
        assert!(
            full.as_ref().is_none_or(|seen| seen == &record),
            "the records disagree"
        );
        full = Some(record);
    }
    let full = full.unwrap();
    assert_eq!(
        listed.stdout.lines().collect::<Vec<_>>(),
        [
            format!("github.com/aakshintala/fiber/extensions/memory {VERSION} {full}"),
            format!("github.com/aakshintala/fiber/providers/anthropic {VERSION} {full}"),
        ],
        "{}",
        listed.stderr
    );
    assert!(!listed.stdout.contains("damaged"), "{}", listed.stdout);
}

#[test]
fn another_version_is_refused_and_creates_no_home() {
    let setup = Setup::new_without_dirs();
    let server = serve();
    let url = server.url();
    let run = setup.run_in_root(&["release-install", "999.0.0", "--base-url", &url]);
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    assert_eq!(
        run.stderr,
        format!(
            "fiber: This is Fiber {VERSION}; it cannot install the docs and extensions of 999.0.0.\n"
        )
    );
    assert!(server.requests().is_empty());
    assert!(!setup.home().exists());
}
