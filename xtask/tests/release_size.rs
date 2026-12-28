//! `scripts/release-size` run as a program against a small git repository,
//! with the checked-in stubs under `release_size_fixture/bin/` standing in
//! for cargo, rustup, strip and sha256sum (`docs/dependencies.md`, "Admitting a crate"). A stub cargo fails in the directory the test names and otherwise
//! writes the binary pair, each naming its commit and the marker for the
//! crate it linked, so each test reads which commit the script compared
//! against and which target supplied its crate.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "test code may unwrap (docs/code-quality.md, \"Lints\"); a failure is the test's"
)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use common::git;
use fakes::TempDir;

#[path = "common/mod.rs"]
mod common;

/// How long a test waits for one child, in real time; a passing run never
/// waits on it, it only bounds a hang.
const CHILD_WITHIN: Duration = Duration::from_secs(30);

/// The path component the base worktree has and the head checkout lacks.
const BASE_WORKTREE: &str = "release-base";
/// The path component the head checkout has and the base worktree lacks.
const HEAD_CHECKOUT: &str = "xtask-rsrepo";

/// A repository of three commits on one line: the ancestor, the base, the
/// head. HEAD is the head.
struct Repo {
    dir: TempDir,
    /// What the script writes under: `$RUNNER_TEMP`.
    temp: TempDir,
    ancestor: String,
    base: String,
}

impl Repo {
    fn new() -> Self {
        let dir = TempDir::new("xtask-rsrepo");
        git(&dir, &["init", "-q", "-b", "main"]);
        // No commit holds scripts/: the script under test is the head's, so a
        // base that predates it still compares. The paging jig finds its
        // source at every commit. Each fake checkout has both binary targets.
        dir.write("crates/tui/examples/paging.rs", "fn main() {}\n");
        dir.write(
            "crates/main/Cargo.toml",
            "[[bin]]\nname = \"fiber\"\n\n[[bin]]\nname = \"fiber-keeper\"\n",
        );
        git(&dir, &["add", "crates"]);
        for message in ["ancestor", "base", "head"] {
            git(&dir, &["commit", "-q", "--allow-empty", "-m", message]);
        }
        let ancestor = git(&dir, &["rev-parse", "HEAD~2"]);
        let base = git(&dir, &["rev-parse", "HEAD~1"]);
        Self {
            dir,
            temp: TempDir::new("xtask-rstmp"),
            ancestor,
            base,
        }
    }

    fn short(&self, rev: &str) -> String {
        git(&self.dir, &["rev-parse", "--short", rev])
    }

    /// Runs the script at HEAD with `base` as its argument, under the stubs.
    /// `fail_in` is the path component in which the stub cargo fails.
    fn release_size(
        &self,
        base: Option<&str>,
        fail_in: &str,
        env: &[(&str, &str)],
    ) -> (Option<i32>, String) {
        self.release_size_with_tools(base, fail_in, env, None)
    }

    fn release_size_with_tools(
        &self,
        base: Option<&str>,
        fail_in: &str,
        env: &[(&str, &str)],
        extra_path: Option<&Path>,
    ) -> (Option<i32>, String) {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/release_size_fixture/bin");
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/release-size");
        let system_path = std::env::var("PATH").unwrap();
        let path = match extra_path {
            Some(prefix) => format!("{}:{}:{}", prefix.display(), fixture.display(), system_path),
            None => format!("{}:{}", fixture.display(), system_path),
        };
        let mut command = Command::new("bash");
        command
            .arg(script)
            .args(base)
            .env("PATH", path)
            .env("RELEASE_SWITCH_XTASK", env!("CARGO_BIN_EXE_xtask"))
            .env("RUNNER_TEMP", self.temp.path())
            .env("FAKE_CARGO_FAIL_IN", fail_in)
            .env("FAKE_CARGO_LOG", self.temp.path().join("cargo-targets"))
            .env_remove("BASE_CACHED")
            .env_remove("BASE_MATCHED_KEY")
            .env_remove("GITHUB_STEP_SUMMARY")
            .envs(env.iter().copied())
            .current_dir(self.dir.path())
            .stdin(Stdio::null());
        common::run("scripts/release-size", command, &[], CHILD_WITHIN)
    }

    fn release_size_with_keeper_bytes(&self, bytes: u64) -> (Option<i32>, String) {
        let tools = TempDir::new("release-size-strip");
        tools.write(
            "strip",
            "#!/usr/bin/env bash\nset -euo pipefail\ncp \"$3\" \"$2\"\ncase \"$3\" in *fiber-keeper) truncate -s \"$FAKE_KEEPER_BYTES\" \"$2\" ;; esac\n",
        );
        fs::set_permissions(
            tools.path().join("strip"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let bytes = bytes.to_string();
        self.release_size_with_tools(
            None,
            NEVER,
            &[("FAKE_KEEPER_BYTES", &bytes)],
            Some(tools.path()),
        )
    }

    /// The backstop's run at `rev`: a push, which leaves its binary and
    /// checksum in the cache directory for the workflow to store.
    fn backstop(&self, rev: &str) {
        git(&self.dir, &["checkout", "-q", rev]);
        let (code, out) = self.release_size(None, "never", &[]);
        assert_eq!(code, Some(0), "{out}");
        git(&self.dir, &["checkout", "-q", "main"]);
    }

    /// Runs `scripts/paging-jig` at HEAD, after `release-size` left its base.
    fn paging_jig(&self, env: &[(&str, &str)]) -> String {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/release_size_fixture/bin");
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/paging-jig");
        let path = format!("{}:{}", fixture.display(), std::env::var("PATH").unwrap());
        let mut command = Command::new("bash");
        command
            .arg(script)
            .env("PATH", path)
            .env("RUNNER_TEMP", self.temp.path())
            .env("FAKE_CARGO_FAIL_IN", "never")
            .env("FAKE_CARGO_LOG", self.temp.path().join("cargo-targets"))
            .envs(env.iter().copied())
            .current_dir(self.dir.path())
            .stdin(Stdio::null());
        let (code, out) = common::run("scripts/paging-jig", command, &[], CHILD_WITHIN);
        assert_eq!(code, Some(0), "{out}");
        out
    }

    fn base_jig(&self) -> Option<String> {
        fs::read_to_string(self.temp.path().join("release/base/paging")).ok()
    }

    fn base_commit(&self) -> Option<String> {
        fs::read_to_string(self.temp.path().join("release/base/commit")).ok()
    }

    fn base_binary(&self) -> PathBuf {
        self.temp.path().join("release/base/fiber")
    }

    fn summary(&self) -> String {
        fs::read_to_string(self.temp.path().join("summary")).unwrap_or_default()
    }

    fn summary_env(&self) -> String {
        self.temp.path().join("summary").display().to_string()
    }
}

#[test]
fn a_base_that_builds_is_built_and_compared() {
    let repo = Repo::new();
    let (code, out) = repo.release_size(Some(&repo.base), NEVER, &[]);
    assert_eq!(code, Some(0), "{out}");
    let base = repo.short(&repo.base);
    assert!(
        out.contains(&format!("release-size: base {base} fiber is")),
        "{out}"
    );
    assert!(out.contains("release-size: head - base fiber = "), "{out}");
    assert!(!out.contains("does not build"), "{out}");
    assert_eq!(
        fs::read_to_string(repo.base_binary()).unwrap(),
        format!("built at {base}; linked crate from {base}\n")
    );
    assert_eq!(repo.base_commit().unwrap().trim(), repo.base);
    repo.paging_jig(&[]);
    assert_eq!(
        repo.base_jig().unwrap(),
        format!("built at {base}; linked crate from {base}\n")
    );

    // The base build follows release-size's head build. A later head paging
    // build must link its own crate marker, not a stale marker from the base.
    let repo_root = fs::canonicalize(repo.dir.path()).unwrap();
    let head_target = repo_root.join("target").display().to_string();
    let reuse_target = repo.dir.path().join("target").display().to_string();
    repo.paging_jig(&[("FAKE_CARGO_REUSE_TARGET", &reuse_target)]);
    let head = repo.short("HEAD");
    assert_eq!(
        fs::read_to_string(repo.temp.path().join("release/head/paging")).unwrap(),
        format!("built at {head}; linked crate from {head}\n")
    );
    let invocations = fs::read_to_string(repo.temp.path().join("cargo-targets")).unwrap();
    let base_target = repo_root.join("target/base").display().to_string();
    let observed: std::collections::BTreeSet<_> = invocations
        .lines()
        .map(|line| {
            let (target, commit) = line.split_once('\t').unwrap();
            (target.to_owned(), commit.to_owned())
        })
        .collect();
    let expected = [(head_target, head), (base_target, repo.short(&repo.base))]
        .into_iter()
        .collect();
    assert_eq!(observed, expected);
}

/// A path component no directory in a run has, so the stub cargo never fails.
const NEVER: &str = "no-such-directory";

#[test]
fn a_legacy_stored_base_cache_without_a_keeper_still_compares() {
    let repo = Repo::new();
    repo.backstop(&repo.ancestor);
    let cache = repo.temp.path().join("release/cache");
    fs::remove_file(cache.join("fiber-keeper")).unwrap();
    fs::remove_file(cache.join("fiber-keeper.sha256")).unwrap();

    let (code, out) = repo.release_size(Some(&repo.ancestor), NEVER, &[("BASE_CACHED", "true")]);

    assert_eq!(code, Some(0), "{out}");
    assert!(
        out.contains(&format!(
            "release-size: base {} fiber is",
            repo.short(&repo.ancestor)
        )),
        "{out}"
    );
    assert!(!repo.temp.path().join("release/base/fiber-keeper").exists());
}

#[test]
fn a_base_that_does_not_build_is_compared_against_its_stored_ancestor() {
    let repo = Repo::new();
    repo.backstop(&repo.ancestor);
    let summary = repo.summary_env();
    let key = format!("release-musl-{}", repo.ancestor);
    let (code, out) = repo.release_size(
        Some(&repo.base),
        BASE_WORKTREE,
        &[
            ("BASE_CACHED", "false"),
            ("BASE_MATCHED_KEY", &key),
            ("GITHUB_STEP_SUMMARY", &summary),
        ],
    );
    assert_eq!(code, Some(0), "{out}");
    let (base, ancestor) = (repo.short(&repo.base), repo.short(&repo.ancestor));
    assert_eq!(
        fs::read_to_string(repo.base_binary()).unwrap(),
        format!("built at {ancestor}; linked crate from {ancestor}\n"),
        "the ancestor's stored binary stands in for the base"
    );
    assert!(out.contains("release-size: head - base fiber = "), "{out}");
    for text in [out, repo.summary()] {
        assert!(
            text.contains(&format!("The base {base} does not build")),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "nearest first-parent ancestor with a stored binary, {ancestor}"
            )),
            "{text}"
        );
    }
}

#[test]
fn a_base_that_does_not_build_with_no_stored_ancestor_skips_the_comparison() {
    let repo = Repo::new();
    let summary = repo.summary_env();
    let (code, out) = repo.release_size(
        Some(&repo.base),
        BASE_WORKTREE,
        &[
            ("BASE_CACHED", "false"),
            ("BASE_MATCHED_KEY", ""),
            ("GITHUB_STEP_SUMMARY", &summary),
        ],
    );
    assert_eq!(code, Some(0), "{out}");
    let base = repo.short(&repo.base);
    assert!(!repo.base_binary().exists(), "no base binary to compare");
    assert!(repo.base_commit().is_none());
    let jig = repo.paging_jig(&[]);
    assert!(repo.base_jig().is_none(), "no base jig: {jig}");
    assert!(!out.contains("head - base"), "{out}");
    // The head was still measured and checked against the limit.
    assert!(out.contains("release-size: head "), "{out}");
    for text in [out, repo.summary()] {
        assert!(
            text.contains(&format!(
                "The base {base} does not build and no first-parent ancestor has a stored binary"
            )),
            "{text}"
        );
        assert!(text.contains("skipped"), "{text}");
    }
}

#[test]
fn a_head_that_does_not_build_fails_the_script() {
    let repo = Repo::new();
    let (code, out) = repo.release_size(Some(&repo.base), HEAD_CHECKOUT, &[]);
    assert_ne!(code, Some(0), "{out}");
    assert!(out.contains("could not compile fiber"), "{out}");
    assert!(
        !out.contains("release-size: base"),
        "the base is never reached: {out}"
    );
}

#[test]
fn debug_controls_in_either_head_binary_refuse_the_cache() {
    for binary in ["fiber", "fiber-keeper"] {
        let repo = Repo::new();
        let tools = TempDir::new("release-switch-strip");
        tools.write("strip", "#!/usr/bin/env bash\nset -euo pipefail\ncp \"$3\" \"$2\"\nif [ \"${3##*/}\" = \"$CONTAMINATE\" ]; then printf FIBER_TEST_CLOCK >> \"$2\"; fi\n");
        fs::set_permissions(
            tools.path().join("strip"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let (code, out) = repo.release_size_with_tools(
            None,
            NEVER,
            &[("CONTAMINATE", binary)],
            Some(tools.path()),
        );
        assert_ne!(code, Some(0), "{out}");
        assert!(
            out.contains(&format!(
                "head/{binary}: contains debug-only FIBER_TEST_CLOCK"
            )),
            "{out}"
        );
        assert!(!repo.temp.path().join("release/cache").exists());
    }
    let repo = Repo::new();
    let (code, out) = repo.release_size(None, NEVER, &[]);
    assert_eq!(code, Some(0), "{out}");
    assert!(
        repo.temp
            .path()
            .join("release/cache/fiber-keeper")
            .is_file()
    );
}

#[test]
fn keeper_size_must_be_strictly_below_its_measured_byte_cap() {
    const LIMIT: u64 = 3_622_720;
    for (bytes, expected_status) in [(LIMIT - 1, Some(0)), (LIMIT, Some(1)), (LIMIT + 1, Some(1))] {
        let repo = Repo::new();
        let (status, out) = repo.release_size_with_keeper_bytes(bytes);
        assert_eq!(status, expected_status, "{bytes} bytes: {out}");
        assert!(
            out.contains(&format!("fiber-keeper is {bytes} bytes")),
            "{out}"
        );
        if bytes >= LIMIT {
            assert!(
                out.contains(&format!("at or over the {LIMIT} byte limit")),
                "{out}"
            );
        }
    }
}
