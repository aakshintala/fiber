//! Binary-level tests of `fiber extension update` with no name
//! (`docs/extensions.md`, "Versions"): every installed extension,
//! dependencies included, moves to its newest tag within the accepted
//! major, and a moved dependency records that version as a floor while
//! staying unrequested. Every step runs the built `fiber` against a local
//! git stand-in for `github.com`, never `plan()`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::print_stderr,
    reason = "test helpers; a failure is the test's; a live test prints its outcome"
)]

use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

use fakes::ustar::{archive, gzip, header, sha256};
use serde_json::json;
use support::{Deadline, KillGroup, Output, Setup, git, is_status, spawn_watched};

trait SetupExt: Sized {
    fn fiber_with_env(&self, args: &[&str], env: &[(&str, &str)]) -> Output;
    fn extension_update_all_run(&self, args: &[&str]) -> Output;
}

impl SetupExt for Setup {
    /// Runs `fiber` with `args` and the extra environment `env`, stdin
    /// closed, in its own process group under the test's deadline.
    #[track_caller]
    fn fiber_with_env(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(crate::support::fiber_release_binary());
        command
            .args(args)
            .current_dir(self.root.path().join("w"))
            .env_clear()
            .envs(fakes::child_env())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.root.path())
            .env("FIBER_HOME", self.home())
            .env("FIBER_TEST_FAKE_KEY", "sk-test")
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (child, watchdog) = spawn_watched(&mut command);
        let group = child.id();
        let guard = KillGroup(group);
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
        assert!(
            !fakes::group_alive(group),
            "`fiber` left a process in its group behind"
        );
        std::mem::forget(guard);
        watchdog.stand_down(self.deadline.cleanup_phase());
        Output::from(output)
    }

    /// Runs `fiber` with `args` and a closed stdin.
    #[track_caller]
    fn extension_update_all_run(&self, args: &[&str]) -> Output {
        self.fiber_with_env(args, &[])
    }
}

/// A first-party provider package in the repository's `providers/`.
fn package(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../providers")
        .join(name)
}

const MUSE: &str = "github.com/aakshintala/fiber/providers/muse";
const NEEDS_MUSE: &str = "github.com/aakshintala/fiber/providers/needs-muse";

/// Fiber's own repository as a local one, with `providers/muse` (the
/// dependency), `providers/needs-muse` (depending on it) and
/// `providers/opencode` (unrelated), and the environment that makes
/// `https://github.com/` mean the directory holding it.
struct Github {
    repo: PathBuf,
    deadline: Deadline,
    key: String,
    value: String,
    muse_name: String,
    needs_muse_name: String,
    opencode_name: String,
}

impl Github {
    #[track_caller]
    fn new(setup: &Setup) -> Self {
        Self::with_owner(setup, "aakshintala")
    }

    #[track_caller]
    fn third_party(setup: &Setup) -> Self {
        Self::with_owner(setup, "example")
    }

    #[track_caller]
    fn with_owner(setup: &Setup, owner: &str) -> Self {
        let base = setup.root.path().join("gh");
        let repo = base.join(owner).join("fiber");
        std::fs::create_dir_all(&repo).unwrap();
        git(setup.deadline, &repo, &["init", "--quiet"]);
        Self {
            repo,
            deadline: setup.deadline,
            key: format!("url.file://{}/.insteadOf", base.display()),
            value: "https://github.com/".into(),
            muse_name: format!("github.com/{owner}/fiber/providers/muse"),
            needs_muse_name: format!("github.com/{owner}/fiber/providers/needs-muse"),
            opencode_name: format!("github.com/{owner}/fiber/providers/opencode"),
        }
    }

    fn env(&self) -> [(&str, &str); 3] {
        [
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", &self.key),
            ("GIT_CONFIG_VALUE_0", &self.value),
        ]
    }

    fn write_muse(&self, tag: &str) {
        let dir = self.repo.join("providers/muse");
        std::fs::create_dir_all(dir.join("providers")).unwrap();
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(package("muse").join("extension.json")).unwrap())
                .unwrap();
        manifest["name"] = json!(self.muse_name);
        std::fs::write(dir.join("extension.json"), manifest.to_string()).unwrap();
        std::fs::copy(
            package("muse").join("providers/muse.json"),
            dir.join("providers/muse.json"),
        )
        .unwrap();
        std::fs::write(dir.join("NOTES.md"), format!("notes for {tag}\n")).unwrap();
    }

    fn write_needs_muse(&self, tag: &str, muse_min: &str) {
        let dir = self.repo.join("providers/needs-muse");
        std::fs::create_dir_all(dir.join("providers")).unwrap();
        let manifest = format!(
            r#"{{"name":"{}","version":"0.0.0","fiber":"0.0.0","api":1,"depends":{{"{}":"{muse_min}"}}}}"#,
            self.needs_muse_name, self.muse_name,
        );
        std::fs::write(dir.join("extension.json"), manifest).unwrap();
        std::fs::write(dir.join("providers/.gitkeep"), "").unwrap();
        std::fs::write(dir.join("NOTES.md"), format!("needs-muse {tag}\n")).unwrap();
    }

    fn write_opencode(&self, tag: &str) {
        let dir = self.repo.join("providers/opencode");
        std::fs::create_dir_all(dir.join("providers")).unwrap();
        let mut manifest: serde_json::Value = serde_json::from_slice(
            &std::fs::read(package("opencode").join("extension.json")).unwrap(),
        )
        .unwrap();
        manifest["name"] = json!(self.opencode_name);
        std::fs::write(dir.join("extension.json"), manifest.to_string()).unwrap();
        for entry in std::fs::read_dir(package("opencode").join("providers")).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), dir.join("providers").join(entry.file_name())).unwrap();
        }
        std::fs::write(dir.join("NOTES.md"), format!("notes for {tag}\n")).unwrap();
    }

    fn commit(&self, message: &str) {
        git(self.deadline, &self.repo, &["add", "."]);
        git(
            self.deadline,
            &self.repo,
            &["commit", "--quiet", "-m", message],
        );
    }

    fn tag(&self, tag: &str) {
        git(self.deadline, &self.repo, &["tag", tag]);
    }

    /// Commits all three providers and tags each: the one release step
    /// costs one commit instead of three.
    #[track_caller]
    fn release(&self, muse_tag: &str, needs_tag: &str, opencode_tag: &str, muse_min: &str) {
        self.write_muse(muse_tag);
        self.write_needs_muse(needs_tag, muse_min);
        self.write_opencode(opencode_tag);
        self.commit(needs_tag);
        self.tag(muse_tag);
        self.tag(needs_tag);
        self.tag(opencode_tag);
    }

    /// Tags one more release of `muse` alone.
    #[track_caller]
    fn release_muse(&self, tag: &str) {
        self.write_muse(tag);
        self.commit(tag);
        self.tag(tag);
    }
}

const ARCHIVE_VERSION: &str = "1.5.0";
const ARCHIVE_COMMIT: &str = "abcdef0123456789abcdef0123456789abcdef01";

/// A `git` found first on the update command's `PATH`: records any attempt
/// and refuses, so archive-update tests cannot silently fall back to Git.
struct GitRefusal {
    marker: PathBuf,
    marker_env: String,
    path: String,
}

impl GitRefusal {
    fn new(setup: &Setup) -> Self {
        // The command reads this repository directly for diagnostics. Keep
        // that workspace-identity read off the Git shim used to detect
        // extension-source fallback.
        let workspace = setup.root.path().join("w");
        git(setup.deadline, &workspace, &["init", "--quiet"]);
        let bin = setup.root.path().join("git-refusal");
        std::fs::create_dir_all(&bin).unwrap();
        let executable = bin.join("git");
        std::fs::write(
            &executable,
            "#!/bin/sh\nprintf 'called\\n' >> \"$FIBER_GIT_MARKER\"\nexit 73\n",
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let marker = setup.root.path().join("git-was-called");
        let marker_env = marker.to_string_lossy().into_owned();
        let mut paths = vec![bin];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        let path = std::env::join_paths(paths)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        Self {
            marker,
            marker_env,
            path,
        }
    }

    fn env(&self) -> [(&str, &str); 2] {
        [("PATH", &self.path), ("FIBER_GIT_MARKER", &self.marker_env)]
    }

    fn was_called(&self) -> bool {
        self.marker.exists()
    }
}

/// A recorded release containing both installed first-party members.
fn serve_extension_release() -> fakes::ProviderServer {
    let muse_manifest = std::fs::read_to_string(package("muse").join("extension.json")).unwrap();
    let muse_provider = std::fs::read(package("muse").join("providers/muse.json")).unwrap();
    let needs_manifest = json!({
        "name": NEEDS_MUSE,
        "version": "0.0.0",
        "fiber": "0.0.0",
        "api": 1,
        "depends": { MUSE: "1.5" },
    })
    .to_string();
    let files = [
        ("muse/extension.json", muse_manifest.as_bytes()),
        ("muse/providers/muse.json", muse_provider.as_slice()),
        ("muse/NOTES.md", b"archive muse v1.5.0\n".as_slice()),
        ("needs-muse/extension.json", needs_manifest.as_bytes()),
        (
            "needs-muse/NOTES.md",
            b"archive needs-muse v1.5.0\n".as_slice(),
        ),
    ];
    let members = files
        .iter()
        .map(|(name, data)| (header(name, b'0', data.len() as u64, 0o644, ""), *data))
        .collect::<Vec<_>>();
    let archive = gzip(&archive(&members));
    let ok = |body: Vec<u8>| fakes::Response::status(200, body);
    let mut latest = fakes::Response::status(302, "");
    latest.headers.push((
        "location".to_owned(),
        format!("/releases/tag/v{ARCHIVE_VERSION}"),
    ));
    let routes = [
        ("/releases/latest".to_owned(), latest),
        (format!("/releases/tag/v{ARCHIVE_VERSION}"), ok(Vec::new())),
        (
            format!("/releases/download/v{ARCHIVE_VERSION}/fiber-extensions.tar.gz"),
            ok(archive.clone()),
        ),
        (
            format!("/releases/download/v{ARCHIVE_VERSION}/fiber-extensions.tar.gz.sha256"),
            ok(sha256(&archive).into_bytes()),
        ),
        (
            format!("/commits/v{ARCHIVE_VERSION}"),
            ok(json!({ "sha": ARCHIVE_COMMIT }).to_string().into_bytes()),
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

fn install_first_party_pair(setup: &Setup) -> Github {
    let github = Github::new(setup);
    github.release("v1.2.0", "v1.0.0", "v0.9.0", "1.2");
    let run = setup.fiber_with_env(&["extension", "install", NEEDS_MUSE], &github.env());
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    github
}

fn installed_record(setup: &Setup, short: &str) -> serde_json::Value {
    let text = std::fs::read_to_string(
        setup
            .home()
            .join("extensions")
            .join(short)
            .join(".fiber.json"),
    )
    .unwrap();
    serde_json::from_str(&text).unwrap()
}

/// The install record of the `muse` directory, as JSON.
fn muse_record(setup: &Setup, name: &str) -> serde_json::Value {
    let slug = config::dir_name(name);
    let text = std::fs::read_to_string(
        setup
            .home()
            .join("extensions")
            .join(slug)
            .join(".fiber.json"),
    )
    .unwrap();
    serde_json::from_str(&text).unwrap()
}

/// The `muse` line of `fiber extension list`, if it is installed.
fn muse_line(setup: &Setup) -> Option<String> {
    setup
        .extension_update_all_run(&["extension", "list"])
        .stdout
        .lines()
        .filter(|line| !is_status(line))
        .find(|line| line.contains("providers/muse "))
        .map(str::to_owned)
}

#[test]
fn update_all_moves_a_dependency_to_its_newest_minor_and_floors_it() {
    let setup = Setup::new();
    let gh = Github::third_party(&setup);
    gh.release("v1.2.0", "v1.0.0", "v0.9.0", "1.2");
    let run = setup.fiber_with_env(&["extension", "install", &gh.needs_muse_name], &gh.env());
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    gh.release_muse("v1.5.0");
    let run = setup.fiber_with_env(&["extension", "update"], &gh.env());
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    // The dependency moved without becoming a person request, and the
    // floor, not just the installed version, is recorded.
    let line = muse_line(&setup).expect("muse is listed");
    assert!(line.contains(" v1.5.0 "), "{line}");
    let record = muse_record(&setup, &gh.muse_name);
    assert_eq!(record["floor"], serde_json::json!("v1.5.0"), "{record}");
    assert_eq!(record["requested"], serde_json::json!(false), "{record}");
}

#[test]
fn an_unrelated_install_keeps_the_floor() {
    let setup = Setup::new();
    let gh = Github::third_party(&setup);
    gh.release("v1.2.0", "v1.0.0", "v0.9.0", "1.2");
    let run = setup.fiber_with_env(&["extension", "install", &gh.needs_muse_name], &gh.env());
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    gh.release_muse("v1.5.0");
    let run = setup.fiber_with_env(&["extension", "update"], &gh.env());
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let run = setup.fiber_with_env(&["extension", "install", &gh.opencode_name], &gh.env());
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let line = muse_line(&setup).expect("muse is listed");
    assert!(line.contains(" v1.5.0 "), "{line}");
    let record = muse_record(&setup, &gh.muse_name);
    assert_eq!(record["floor"], serde_json::json!("v1.5.0"), "{record}");
    assert_eq!(record["requested"], serde_json::json!(false), "{record}");
}

#[test]
fn removing_the_last_dependent_removes_the_floor_with_it() {
    let setup = Setup::new();
    let gh = Github::third_party(&setup);
    gh.release("v1.2.0", "v1.0.0", "v0.9.0", "1.2");
    let run = setup.fiber_with_env(&["extension", "install", &gh.needs_muse_name], &gh.env());
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    gh.release_muse("v1.5.0");
    let run = setup.fiber_with_env(&["extension", "update"], &gh.env());
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let removed =
        setup.extension_update_all_run(&["extension", "remove", &gh.needs_muse_name, "--yes"]);
    assert_eq!(removed.code, Some(0), "{}", removed.stderr);
    assert_eq!(
        removed.stderr,
        format!(
            "fiber: removed {}\nfiber: removed {}\n",
            gh.needs_muse_name, gh.muse_name
        )
    );
    let muse_slug = config::dir_name(&gh.muse_name);
    assert!(!setup.home().join("extensions").join(&muse_slug).exists());
    assert!(
        !setup
            .home()
            .join("extensions")
            .join(&muse_slug)
            .join(".fiber.json")
            .exists()
    );
    // With the floor gone, a fresh install takes the lowest tag again,
    // with no floor.
    let run = setup.fiber_with_env(&["extension", "install", &gh.needs_muse_name], &gh.env());
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let line = muse_line(&setup).unwrap_or_else(|| {
        panic!(
            "muse is listed; listing: {:?}",
            setup
                .extension_update_all_run(&["extension", "list"])
                .stdout
        )
    });
    assert!(line.contains(" v1.2.0 "), "{line}");
    let record = muse_record(&setup, &gh.muse_name);
    assert_eq!(record.get("floor"), None, "{record}");
}

#[test]
fn update_all_stays_within_the_major_a_dependent_accepts() {
    let setup = Setup::new();
    let gh = Github::third_party(&setup);
    gh.release("v1.2.0", "v1.0.0", "v0.9.0", "1.2");
    gh.release_muse("v1.5.0");
    gh.release_muse("v2.0.0");
    let run = setup.fiber_with_env(&["extension", "install", &gh.needs_muse_name], &gh.env());
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let line = muse_line(&setup).expect("muse is listed");
    assert!(line.contains(" v1.2.0 "), "{line}");
    let run = setup.fiber_with_env(&["extension", "update"], &gh.env());
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    // The dependent's 1.x minimum constrains the update to the newest
    // 1.x tag, floored there and still unrequested.
    let line = muse_line(&setup).expect("muse is listed");
    assert!(line.contains(" v1.5.0 "), "{line}");
    let record = muse_record(&setup, &gh.muse_name);
    assert_eq!(record["floor"], serde_json::json!("v1.5.0"), "{record}");
    assert_eq!(record["requested"], serde_json::json!(false), "{record}");
}

#[test]
fn archive_update_all_first_party_members_use_the_release_without_git() {
    let setup = Setup::without_provider();
    let _github = install_first_party_pair(&setup);
    let release = serve_extension_release();
    let base = release.url();
    let args = ["extension", "update", "--base-url", base.as_str()];
    let git = GitRefusal::new(&setup);
    let run = setup.fiber_with_env(&args, &git.env());

    assert!(
        !git.was_called(),
        "extension update invoked Git: {}",
        run.stderr
    );
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    for (short, name, notes) in [
        ("muse", MUSE, "archive muse v1.5.0\n"),
        ("needs-muse", NEEDS_MUSE, "archive needs-muse v1.5.0\n"),
    ] {
        let record = installed_record(&setup, short);
        assert_eq!(record["version"], ARCHIVE_VERSION, "{record}");
        assert_eq!(
            std::fs::read_to_string(setup.home().join("extensions").join(short).join("NOTES.md"))
                .unwrap(),
            notes
        );
        let progress = format!("fiber: installed {name}");
        assert_eq!(
            run.stderr.lines().filter(|line| *line == progress).count(),
            1,
            "{progress}: {}",
            run.stderr
        );
    }
}

#[test]
fn archive_update_named_first_party_member_leaves_the_other_install_unchanged() {
    let setup = Setup::without_provider();
    let _github = install_first_party_pair(&setup);
    let needs_slug = config::dir_name(NEEDS_MUSE);
    let needs_before = installed_record(&setup, &needs_slug);
    let needs_notes_path = setup
        .home()
        .join("extensions")
        .join(&needs_slug)
        .join("NOTES.md");
    let needs_notes_before = std::fs::read_to_string(&needs_notes_path).unwrap();
    let release = serve_extension_release();
    let base = release.url();
    let args = ["extension", "update", MUSE, "--base-url", base.as_str()];
    let git = GitRefusal::new(&setup);
    let run = setup.fiber_with_env(&args, &git.env());

    assert!(
        !git.was_called(),
        "extension update invoked Git: {}",
        run.stderr
    );
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(installed_record(&setup, "muse")["version"], ARCHIVE_VERSION);
    assert_eq!(installed_record(&setup, &needs_slug), needs_before);
    assert_eq!(
        std::fs::read_to_string(setup.home().join("extensions/muse/NOTES.md")).unwrap(),
        "archive muse v1.5.0\n"
    );
    assert_eq!(
        std::fs::read_to_string(&needs_notes_path).unwrap(),
        needs_notes_before
    );
}
