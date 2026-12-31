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
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use fakes::ustar::{archive, gzip, header, sha256};
use serde_json::json;
use support::{Deadline, Output, Setup, spawn_watched};

/// The scripts and the doc the packed release is made from, compiled in
/// (`docs/testing.md`, "What a test asserts").
const RELEASE_PACK: &str = include_str!("../../../../scripts/release-pack");
const INSTALLER: &str = include_str!("../../../../scripts/install.sh");
const RELEASING: &str = include_str!("../../../../docs/releasing.md");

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

/// Runs `command`, in its own process group, to a successful exit within
/// what is left of `deadline`.
#[track_caller]
fn succeed(deadline: Deadline, what: &str, mut command: Command) {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let done = crate::support::run_to_exit(deadline, what, command);
    assert!(
        done.status.success(),
        "{what}: {}",
        String::from_utf8_lossy(&done.stderr)
    );
}

#[test]
fn a_packing_step_past_its_deadline_is_killed_with_its_descendants() {
    let dir = fakes::TempDir::new("pack");
    let pids = dir.path().join("pids");
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", "sleep 30 & echo $$ $! > \"$1\"; wait", "sh"])
        .arg(&pids)
        .env_clear()
        .envs(fakes::child_env())
        .env("PATH", "/usr/bin:/bin");
    let stalled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        succeed(
            Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            "stall",
            command,
        );
    }));
    assert!(stalled.is_err());
    let pids: Vec<u32> = fs::read_to_string(&pids)
        .unwrap()
        .split_whitespace()
        .map(|pid| pid.parse().unwrap())
        .collect();
    assert_eq!(pids.len(), 2);
    assert!(fakes::pids_exit(
        &pids,
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
    ));
}

/// A release as published: `scripts/release-pack` packs this build's two
/// binaries, and a tree holding the installer, one doc, one extension and a
/// `fake` provider pointed at `model`. Returns the server and the
/// release's `install.sh`.
fn publish_release(setup: &Setup, model: &str) -> (fakes::ProviderServer, PathBuf) {
    let target = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("linux", "x86_64") => "x86_64-unknown-linux-musl",
        ("linux", "aarch64") => "aarch64-unknown-linux-musl",
        other => panic!("no release is published for {other:?}"),
    };
    let [bin, tree, assets] = ["bin", "tree", "assets"].map(|name| setup.root.path().join(name));
    fs::create_dir(&bin).unwrap();
    let fiber = crate::support::fiber_release_binary();
    fs::copy(&fiber, bin.join("fiber")).unwrap();
    fs::copy(
        fiber.with_file_name("fiber-keeper"),
        bin.join("fiber-keeper"),
    )
    .unwrap();
    fs::write(bin.join("THIRD-PARTY-NOTICES"), "notices").unwrap();
    let manifest = json!({
        "name": "github.com/aakshintala/fiber/providers/fake",
        "version": VERSION,
        "fiber": "0.0.0",
        "api": 1,
        "providers": {"fake": [format!("{model}/v1")]},
    });
    let provider = json!({
        "name": "fake",
        "credential": {"env": "FIBER_TEST_FAKE_KEY"},
        "models": [{"id": "m", "protocol": "openai-responses",
            "base_url": format!("{model}/v1"), "context_window": 100000}],
    });
    let fake = tree.join("providers/fake");
    fs::create_dir_all(fake.join("providers")).unwrap();
    fs::write(fake.join("extension.json"), manifest.to_string()).unwrap();
    fs::write(fake.join("providers/fake.json"), provider.to_string()).unwrap();
    let memory = tree.join("extensions/memory");
    fs::create_dir_all(&memory).unwrap();
    let manifest = json!({
        "name": "github.com/aakshintala/fiber/extensions/memory",
        "version": VERSION,
        "fiber": "0.0.0",
        "api": 1,
    });
    fs::write(memory.join("extension.json"), manifest.to_string()).unwrap();
    fs::create_dir(tree.join("docs")).unwrap();
    fs::write(tree.join("docs/releasing.md"), RELEASING).unwrap();
    fs::create_dir(tree.join("scripts")).unwrap();
    fs::write(tree.join("scripts/install.sh"), INSTALLER).unwrap();
    let release_pack = setup.root.path().join("release-pack");
    fs::write(&release_pack, RELEASE_PACK).unwrap();

    // One bound for the four steps together. `pack-target` is nearly all of
    // it: it gzips this build's binaries, about 140 MB in a debug build, 3.6 s
    // on a quiet Mac, and passed 40 s in a full-suite run on a loaded host.
    let packing = Deadline::after(Duration::from_secs(59));
    let pack = |step: &str, args: &[&std::ffi::OsStr]| {
        let mut command = Command::new("/bin/bash");
        command.arg(&release_pack).arg(step).args(args).arg(&assets);
        command
            .env_clear()
            .envs(fakes::child_env())
            .env("PATH", "/usr/bin:/bin");
        succeed(packing, step, command);
    };
    pack("pack-target", &[bin.as_os_str(), target.as_ref()]);
    pack("pack-docs", &[tree.as_os_str()]);
    pack("pack-extensions", &[tree.as_os_str()]);
    pack("stage-installer", &[tree.as_os_str()]);

    let routes: Vec<_> = [
        (
            "latest/download".to_owned(),
            format!("fiber-{target}.tar.gz"),
        ),
        (
            format!("download/v{VERSION}"),
            "fiber-docs.tar.gz".to_owned(),
        ),
        (
            format!("download/v{VERSION}"),
            "fiber-extensions.tar.gz".to_owned(),
        ),
    ]
    .into_iter()
    .flat_map(|(dir, name)| {
        [format!("{name}.sha256"), name].map(|file| {
            let bytes = fs::read(assets.join(&file)).unwrap();
            (
                format!("/{dir}/{file}"),
                fakes::Response::status(200, bytes),
            )
        })
    })
    .collect();
    let server = fakes::ProviderServer::start_routed(
        routes
            .iter()
            .map(|(path, response)| (path.as_str(), response.clone())),
        fakes::Response::status(404, "not found"),
    )
    .unwrap();
    (server, assets.join("install.sh"))
}

/// The whole install (`docs/releasing.md`, "Installing"): `install.sh`
/// downloads a release packed by `scripts/release-pack` and puts it in place,
/// and the
/// installed `fiber` answers a prompt with the installed provider.
#[test]
fn a_downloaded_release_installs_and_starts() {
    let mut setup = Setup::new();
    let model = fakes::ProviderServer::start([crate::support::hello()]).unwrap();
    let (release, installer) = publish_release(&setup, &model.url());
    // Packing is the fixture, not the install: it has its own bound, so a slow
    // pack on a loaded host leaves the waits below their whole deadline.
    setup.deadline = Deadline::start();
    let dest = setup.root.path().join("dest");
    let mut install = Command::new("/bin/sh");
    install
        .arg(installer)
        .args(["--base-url", &release.url(), "--no-path", "--no-setup"])
        .arg("--dir")
        .arg(&dest)
        .current_dir(setup.root.path())
        .env_clear()
        .envs(fakes::child_env())
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", setup.root.path())
        .env("FIBER_HOME", setup.home())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let installed = crate::support::run_to_exit(setup.deadline, "install.sh", install);
    assert_eq!(
        installed.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&installed.stderr)
    );
    assert_eq!(
        fs::read_to_string(setup.home().join("docs/releasing.md")).unwrap(),
        RELEASING
    );
    let mut ask = setup.fiber_at(&dest.join("fiber"), &["ask", "--model", "fake/m", "hi"]);
    ask.current_dir(setup.workspace())
        .env("FIBER_TEST_FAKE_KEY", "sk-test");
    let asked = crate::support::run_to_exit(setup.deadline, "the installed `fiber ask`", ask);
    let stdout = String::from_utf8_lossy(&asked.stdout);
    assert_eq!(
        asked.status.code(),
        Some(0),
        "{stdout}{}",
        String::from_utf8_lossy(&asked.stderr)
    );
    assert!(stdout.contains("Hello."), "{stdout}");
}
