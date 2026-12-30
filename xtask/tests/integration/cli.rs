//! `cargo xtask` run as a program, against a small git repository holding a
//! Cargo workspace.

#![allow(
    clippy::unwrap_used,
    reason = "test code may unwrap (docs/code-quality.md, \"Lints\"); clippy exempts only #[test] functions here"
)]

use fakes::MUST_SUCCEED_WITHIN;
use std::collections::BTreeSet;
use std::process::{Command, Stdio};

use fakes::TempDir;

use crate::common;

const DEPENDENCIES: &str = "# Dependencies

## Runtime dependencies

| Crate | Used for |
|---|---|
| serde_json | JSON |

## Tests and development tools

| Crate or tool | Kind | Used for |
|---|---|---|
| cargo-nextest | tool | tests |
";

const CODE_QUALITY: &str = "# Code quality

## `unsafe`

| Crate | File | Why |
|---|---|---|
| none yet | | |
";

/// Runs the built `xtask` in `dir`. Each child, a `git` or an `xtask`, waits
/// under `fakes::MUST_SUCCEED_WITHIN`. A hang fails at the first child that
/// runs out, after one bounded reap, so one test runs out at most 2 x 10 s =
/// 20 s, under half of nextest's 120 s kill. A passing run never waits on
/// the bound.
fn xtask(dir: &TempDir, args: &[&str], env: &[(&str, &str)], stdin: &str) -> (i32, String) {
    xtask_without(dir, args, env, &["GITHUB_EVENT_NAME"], stdin)
}

/// `xtask`, with the `unset` variables removed from the child's environment
/// before `env` is applied, so a case does not depend on the caller's shell.
fn xtask_without(
    dir: &TempDir,
    args: &[&str],
    env: &[(&str, &str)],
    unset: &[&str],
    stdin: &str,
) -> (i32, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_xtask"));
    for name in unset {
        command.env_remove(name);
    }
    command
        .args(args)
        .envs(env.iter().copied())
        .current_dir(dir.path())
        .stdin(Stdio::piped());
    let (code, text) = common::run(
        &format!("xtask {args:?}"),
        command,
        stdin.as_bytes(),
        MUST_SUCCEED_WITHIN,
    );
    (code.unwrap(), text)
}

/// A `cargo nextest list` fixture and binary dep-info for the test sources
/// used by the stress-plan integration cases.
fn fake_nextest(dir: &TempDir, list_b_tests: bool) -> (String, String) {
    let root = dir.path();
    let deps = root.join("target/debug/deps");
    std::fs::create_dir_all(&deps).unwrap();
    let a_binary = deps.join("a-t");
    let b_binary = deps.join("b");
    let a_source = root.join("crates/a/tests/t.rs");
    let b_source = root.join("crates/b/src/fold_tests.rs");
    let b_support_source = root.join("crates/b/tests/support/mod.rs");
    std::fs::write(
        format!("{}.d", a_binary.display()),
        format!("{}: {}\n", a_binary.display(), a_source.display()),
    )
    .unwrap();
    std::fs::write(
        format!("{}.d", b_binary.display()),
        format!(
            "{}: {} {}\n",
            b_binary.display(),
            b_source.display(),
            b_support_source.display()
        ),
    )
    .unwrap();
    let b_testcases = if list_b_tests {
        serde_json::json!({
            "fold::tests::first": {"filter-match": {"status": "matches"}},
            "fold::tests::second": {"filter-match": {"status": "matches"}}
        })
    } else {
        serde_json::json!({})
    };
    let listed = serde_json::json!({
        "rust-suites": {
            "a::t": {
                "package-name": "a",
                "binary-id": "a::t",
                "kind": "test",
                "binary-path": a_binary.display().to_string(),
                "testcases": {
                    "new_test": {"filter-match": {"status": "matches"}}
                }
            },
            "b": {
                "package-name": "b",
                "binary-id": "b",
                "kind": "lib",
                "binary-path": b_binary.display().to_string(),
                "testcases": b_testcases
            }
        }
    });
    dir.write("nextest.json", &listed.to_string());

    let bin = root.join("fake-bin");
    std::fs::create_dir_all(&bin).unwrap();
    fakes::script(
        &bin,
        "cargo",
        "#!/bin/sh\nif [ \"$1\" = nextest ] && [ \"$2\" = list ]; then\n  cat \"$NEXTTEST_JSON\"\nelse\n  PATH=\"${PATH#*:}\"\n  export PATH\n  exec cargo \"$@\"\nfi\n",
    );
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let json = root.join("nextest.json").display().to_string();
    (path, json)
}

fn xtask_with_nextest(dir: &TempDir, args: &[&str], home: &str, stdin: &str) -> (i32, String) {
    xtask_with_nextest_listing(dir, args, home, stdin, true)
}

fn xtask_with_empty_b_nextest(
    dir: &TempDir,
    args: &[&str],
    home: &str,
    stdin: &str,
) -> (i32, String) {
    xtask_with_nextest_listing(dir, args, home, stdin, false)
}

fn xtask_with_nextest_listing(
    dir: &TempDir,
    args: &[&str],
    home: &str,
    stdin: &str,
    list_b_tests: bool,
) -> (i32, String) {
    let (path, json) = fake_nextest(dir, list_b_tests);
    let mut env = home_env(home);
    env.push(("PATH", &path));
    env.push(("NEXTTEST_JSON", &json));
    xtask(dir, args, &env, stdin)
}

fn git(dir: &TempDir, args: &[&str]) {
    // This wrapper's shape differs from `common::git` (no output, the shared
    // must-succeed bound), so it keeps its body and shares only the wait.
    let mut command = Command::new("git");
    command
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(dir.path())
        .stdin(Stdio::null());
    let (code, out) = common::run(&format!("git {args:?}"), command, &[], MUST_SUCCEED_WITHIN);
    assert_eq!(code, Some(0), "git {args:?}: {out}");
}

/// A committed workspace: `a`, `b` depending on `a`, binary-only `c`
/// depending on `a`, and `outside`, a path crate that is not a member.
fn workspace() -> TempDir {
    let dir = TempDir::new("xtask-cli");
    dir.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/a\", \"crates/b\", \"crates/c\"]\nexclude = [\"outside\"]\nresolver = \"3\"\n",
    );
    dir.write(".gitignore", "target/\nCargo.lock\n");
    let package = |name: &str, deps: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\n{deps}"
        )
    };
    dir.write("crates/a/Cargo.toml", &package("a", ""));
    dir.write("crates/a/src/lib.rs", "//! a\n");
    dir.write("crates/a/src/deleted.rs", "//! deleted fixture\n");
    dir.write(
        "crates/b/Cargo.toml",
        &package("b", "a = { path = \"../a\" }\n"),
    );
    dir.write("crates/b/src/lib.rs", "//! b\n");
    dir.write(
        "crates/c/Cargo.toml",
        &package("c", "a = { path = \"../a\" }\n"),
    );
    dir.write("crates/c/src/main.rs", "fn main() {}\n");
    dir.write("outside/Cargo.toml", &package("outside", ""));
    dir.write("outside/src/lib.rs", "");
    dir.write("docs/dependencies.md", DEPENDENCIES);
    dir.write("docs/code-quality.md", CODE_QUALITY);
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "base"]);
    dir
}

fn architecture_workspace() -> TempDir {
    let dir = workspace();
    dir.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/a\", \"crates/b\", \"crates/c\", \"crates/tools\", \"crates/loop\"]\nexclude = [\"outside\"]\nresolver = \"3\"\n",
    );
    dir.write(
        "crates/tools/Cargo.toml",
        "[package]\nname = \"tools\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    );
    dir.write(
        "crates/tools/src/lib.rs",
        "pub struct Tool { pub name: String }\npub fn tool() -> Tool { Tool { name: \"shell\".to_owned() } }\n",
    );
    dir.write(
        "crates/loop/Cargo.toml",
        "[package]\nname = \"loop\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    );
    dir.write("crates/loop/src/lib.rs", "//! loop\n");
    dir
}

fn add_architecture_noise(dir: &TempDir, source: &str) {
    dir.write(
        ".gitignore",
        "target/\nCargo.lock\ncrates/a/src/ignored.rs\n",
    );
    dir.write("crates/a/src/ignored.rs", source);
    dir.write("outside/src/lib.rs", source);
    dir.write("crates/a/src/lib.rs", "#[cfg(test)]\nmod test_support;\n");
    dir.write("crates/a/src/test_support.rs", source);
    dir.write("crates/a/src/architecture_tests.rs", source);
    dir.write("crates/a/tests/architecture.rs", source);
    dir.write("crates/a/src/deleted.rs", source);
    std::fs::remove_file(dir.path().join("crates/a/src/deleted.rs")).unwrap();
}

#[test]
fn select_runs_a_changed_crate_and_its_dependents() {
    let dir = workspace();
    dir.write("crates/a/src/lib.rs", "//! a, changed\n");
    // The exact output pins the keys `scripts/check` reads (`mode`,
    // `packages`, `package_specs`, `library_specs`) and the absence of
    // any `libraries=` line.
    let (code, out) = xtask(&dir, &["select", "--base", "main"], &[], "");
    assert_eq!(
        (code, out.as_str()),
        (
            0,
            "mode=crates\npackages=a b c\npackage_specs=a@0.0.0 b@0.0.0 c@0.0.0\n\
             library_specs=a@0.0.0 b@0.0.0\n"
        )
    );
}

#[test]
fn select_counts_untracked_and_committed_changes() {
    let dir = workspace();
    dir.write("crates/b/src/new.rs", "");
    let (_, out) = xtask(&dir, &["select", "--base", "main"], &[], "");
    assert_eq!(
        out,
        "mode=crates\npackages=b\npackage_specs=b@0.0.0\nlibrary_specs=b@0.0.0\n"
    );

    git(&dir, &["checkout", "-qb", "topic"]);
    dir.write("docs/notes.md", "notes\n");
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "docs"]);
    let (_, out) = xtask(&dir, &["select", "--base", "main"], &[], "");
    assert_eq!(
        out,
        "mode=crates\npackages=b\npackage_specs=b@0.0.0\nlibrary_specs=b@0.0.0\n"
    );
    std::fs::remove_file(dir.path().join("crates/b/src/new.rs")).unwrap();
    let (_, out) = xtask(&dir, &["select", "--base", "main"], &[], "");
    assert_eq!(
        out,
        "mode=docs\npackages=\npackage_specs=\nlibrary_specs=\n"
    );
}

#[test]
fn select_prints_an_unambiguous_spec_for_a_crate_named_like_a_dependency() {
    // Fiber has a workspace crate named `log`. Once any crate depends on
    // `ureq`, which pulls in the crates.io `log` 0.4.x, `cargo -p log`
    // fails with "specification 'log' is ambiguous". `package_specs` and
    // `library_specs` must print `name@version` so `scripts/check` can pass
    // an unambiguous spec to `cargo clippy`/`nextest`/`test --doc`, which
    // resolve `-p` against the whole dependency graph, not just workspace
    // members.
    let dir = TempDir::new("xtask-named-like-a-dependency");
    dir.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/log\"]\nresolver = \"3\"\n",
    );
    dir.write(".gitignore", "target/\nCargo.lock\n");
    dir.write(
        "crates/log/Cargo.toml",
        "[package]\nname = \"log\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    );
    dir.write("crates/log/src/lib.rs", "//! log\n");
    dir.write("docs/dependencies.md", DEPENDENCIES);
    dir.write("docs/code-quality.md", CODE_QUALITY);
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "base"]);
    dir.write("crates/log/src/lib.rs", "//! log, changed\n");
    let (code, out) = xtask(&dir, &["select", "--base", "main"], &[], "");
    assert_eq!(
        (code, out.as_str()),
        (
            0,
            "mode=crates\npackages=log\npackage_specs=log@0.0.0\n\
             library_specs=log@0.0.0\n"
        )
    );
}

#[test]
fn select_fails_without_a_base() {
    let dir = workspace();
    assert_eq!(xtask(&dir, &["select"], &[], "").0, 2);
    let (code, out) = xtask(&dir, &["select", "--base", "nonexistent"], &[], "");
    assert_eq!(code, 2);
    assert!(out.starts_with("xtask: git merge-base"), "{out}");
}

/// `docs/ci.md`, "On every pull request that changes code": CI plans one
/// shard per 15 mutants, rounded up, so 40 mutants produce three shards.
#[test]
fn plan_prints_the_jobs_and_shards() {
    let dir = workspace();
    let args = [
        "plan",
        "--base",
        "main",
        "--mode",
        "crates",
        "--packages",
        "a b",
        "--event",
        "pull_request",
        "--draft",
        "false",
        "--bug",
        "true",
        "--mutants",
        "true",
        "--mutant-count",
        "40",
    ];
    let (code, out) = xtask(&dir, &args, &[], "");
    assert_eq!(code, 0);
    assert_eq!(
        out,
        "jobs={\"arm64_static_pie\":false,\"bug_red\":true,\"bug_red_macos\":false,\"clippy_macos\":false,\"lint\":true,\"mutants\":true,\"platform_checks_macos\":false,\"release\":false,\"scripts_self_test_macos\":false,\"stress\":false,\"test\":false,\"test_linux\":true,\"test_macos_merge\":false}\ntest_legs=[{\"runner\":\"ubuntu-24.04-arm\"},{\"runner\":\"macos-26\"}]\ntest_runners=[\"ubuntu-24.04-arm\",\"macos-26\"]\nshards=[0,1,2]\nmutants=true\nreuse=false\nshard_total=3\nshard_timeout=40\nten_turns=false\nbase_skip=\n"
    );
    let bad = [
        "plan",
        "--base",
        "main",
        "--mode",
        "crates",
        "--packages",
        "",
        "--event",
        "push",
    ];
    assert_eq!(xtask(&dir, &bad, &[], "").0, 2);
    let mut not_a_count = args.to_vec();
    *not_a_count.last_mut().unwrap() = "many";
    assert_eq!(xtask(&dir, &not_a_count, &[], "").0, 2);
}

/// `docs/ci.md`, "Script self-tests": a docs-only pull request that changes a
/// listed input selects `lint`, which runs the self-tests.
#[test]
fn plan_selects_lint_for_a_self_test_input_in_a_docs_diff() {
    let dir = workspace();
    git(&dir, &["checkout", "-q", "-b", "pr"]);
    dir.write(
        "scripts/script-selftest-inputs",
        include_str!("../../../scripts/script-selftest-inputs"),
    );
    git(&dir, &["add", "scripts"]);
    git(&dir, &["commit", "-qm", "list"]);
    git(&dir, &["branch", "-f", "main"]);
    let args = [
        "plan",
        "--base",
        "main",
        "--mode",
        "docs",
        "--packages",
        "",
        "--event",
        "pull_request",
        "--draft",
        "false",
        "--bug",
        "false",
        "--mutant-count",
        "0",
    ];
    dir.write("research/other/notes.md", "x\n");
    let (code, out) = xtask(&dir, &args, &[], "");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("\"lint\":false"), "{out}");
    dir.write("research/session-search/notes.md", "x\n");
    let (code, out) = xtask(&dir, &args, &[], "");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("\"lint\":true"), "{out}");
}

#[test]
fn plan_reuse_candidates_prints_unique_ids_in_source_order() {
    let dir = workspace();
    dir.write(
        "runs.json",
        r#"{"workflow_runs":[{"id":7},{"id":8},{"id":7},{"id":"bad"}]}"#,
    );
    let args = ["plan", "reuse-candidates", "--runs", "runs.json"];
    let (code, out) = xtask(&dir, &args, &[], "");
    assert_eq!(code, 0, "{out}");
    assert_eq!(out, "7\n8\n");
}

#[test]
fn plan_reuses_a_matching_pull_request_run_and_prints_its_identity() {
    let dir = workspace();
    let base = common::git(&dir, &["rev-parse", "main"]);
    let runs = serde_json::json!({
        "workflow_runs": [{
            "id": 7,
            "head_sha": "abc123",
            "status": "completed",
            "pull_requests": [{
                "number": 3899,
                "head": { "sha": "abc123" },
                "base": { "sha": base },
            }],
        }]
    });
    let jobs_dir = dir.path().join("jobs");
    std::fs::create_dir_all(&jobs_dir).unwrap();
    let shard_jobs: Vec<_> = (0..3)
        .map(|i| {
            serde_json::json!({
                "name": format!("Mutants (shard {i}, base {base})"),
                "conclusion": "success",
            })
        })
        .collect();
    let first_page = serde_json::json!({"jobs": [shard_jobs[0].clone()]});
    let second_page = serde_json::json!({"jobs": [shard_jobs[1].clone(), shard_jobs[2].clone()]});
    dir.write("runs.json", &runs.to_string());
    dir.write("jobs/7.json", &format!("{}\n{}\n", first_page, second_page));
    let args = vec![
        "plan",
        "--base",
        &base,
        "--mode",
        "crates",
        "--packages",
        "a",
        "--event",
        "pull_request",
        "--draft",
        "false",
        "--bug",
        "false",
        "--mutant-count",
        "40",
        "--lookup-ok",
        "true",
        "--head",
        "abc123",
        "--run-id",
        "100",
        "--pr",
        "3899",
        "--runs",
        "runs.json",
        "--jobs",
        "jobs",
    ];
    let (code, out) = xtask(&dir, &args, &[], "");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("mutants=false\n"), "{out}");
    assert!(
        out.contains("reuse=true\nmatched_run_id=7\nmatched_pr_head=abc123\n"),
        "{out}"
    );

    let mut failed_lookup = args.clone();
    let runs_arg = failed_lookup
        .iter()
        .position(|arg| *arg == "--runs")
        .unwrap();
    failed_lookup[runs_arg + 1] = "missing-runs.json";
    let (code, out) = xtask(&dir, &failed_lookup, &[], "");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("mutants=true\n"), "{out}");
    assert!(out.contains("shards=[0,1,2]\n"), "{out}");
    assert!(out.contains("reuse=false\n"), "{out}");

    let mut unsuccessful_lookup = args.clone();
    let lookup_arg = unsuccessful_lookup
        .iter()
        .position(|arg| *arg == "--lookup-ok")
        .unwrap();
    unsuccessful_lookup[lookup_arg + 1] = "false";
    let (code, out) = xtask(&dir, &unsuccessful_lookup, &[], "");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("mutants=true\n"), "{out}");
    assert!(out.contains("shards=[0,1,2]\n"), "{out}");
    assert!(out.contains("reuse=false\n"), "{out}");

    std::fs::remove_file(dir.path().join("jobs/7.json")).unwrap();
    let (code, out) = xtask(&dir, &args, &[], "");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("mutants=true\n"), "{out}");
    assert!(out.contains("shards=[0,1,2]\n"), "{out}");

    dir.write("jobs/7.json", "{not json}\n");
    let (code, out) = xtask(&dir, &args, &[], "");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("mutants=true\n"), "{out}");
    assert!(out.contains("shards=[0,1,2]\n"), "{out}");
}

#[test]
fn plan_reports_budget_breach_exemption_and_preserves_mutant_selection() {
    let dir = workspace();
    git(&dir, &["checkout", "-q", "-b", "pr"]);
    dir.write("scripts/test-plan.sh", "#!/bin/sh\n");
    git(&dir, &["add", "scripts/test-plan.sh"]);
    git(&dir, &["commit", "-qm", "change script path"]);
    let summary = dir.path().join("summary.md");
    std::fs::write(&summary, "").unwrap();
    let summary_path = summary.to_str().unwrap();
    let args = [
        "plan",
        "--base",
        "main",
        "--mode",
        "crates",
        "--packages",
        "a b",
        "--event",
        "pull_request",
        "--draft",
        "false",
        "--bug",
        "true",
        "--mutant-count",
        "40",
        "--pr-body",
        "## Budget breach\nCause\nBase: 10 bytes\nHead: 12 bytes",
    ];
    let (code, out) = xtask(&dir, &args, &[("GITHUB_STEP_SUMMARY", summary_path)], "");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("budget_breach=true\n"), "{out}");
    assert!(
        out.contains("jobs={\"arm64_static_pie\":false,\"bug_red\":false"),
        "{out}"
    );
    assert!(out.contains("\"scripts_self_test_macos\":true"), "{out}");
    assert!(out.contains("\"mutants\":true"), "{out}");
    // `docs/ci.md`, "On every pull request that changes code": CI plans one
    // shard per 15 mutants, rounded up; 40 mutants therefore produce three.
    assert!(out.contains("shards=[0,1,2]\n"), "{out}");
    assert_eq!(
        std::fs::read_to_string(&summary).unwrap(),
        "Budget breach exemption: bug-red legs skipped; reviewers judge Base/Head measurements.\n"
    );

    std::fs::write(&summary, "").unwrap();
    let (code, ordinary) = xtask(
        &dir,
        &args[..args.len() - 2],
        &[("GITHUB_STEP_SUMMARY", summary_path)],
        "",
    );
    assert_eq!(code, 0, "{ordinary}");
    assert!(!ordinary.contains("budget_breach="), "{ordinary}");
    assert!(
        ordinary.contains("jobs={\"arm64_static_pie\":false,\"bug_red\":true"),
        "{ordinary}"
    );
    assert_eq!(std::fs::read_to_string(&summary).unwrap(), "");

    std::fs::write(&summary, "").unwrap();
    let mut non_bug = args.to_vec();
    non_bug[12] = "false";
    let (code, non_bug_out) = xtask(&dir, &non_bug, &[("GITHUB_STEP_SUMMARY", summary_path)], "");
    assert_eq!(code, 0, "{non_bug_out}");
    assert!(!non_bug_out.contains("budget_breach="), "{non_bug_out}");
    assert!(
        non_bug_out.contains("jobs={\"arm64_static_pie\":false,\"bug_red\":false"),
        "{non_bug_out}"
    );
    assert!(non_bug_out.contains("\"mutants\":true"), "{non_bug_out}");
    assert!(non_bug_out.contains("shards=[0,1,2]\n"), "{non_bug_out}");
    assert_eq!(std::fs::read_to_string(&summary).unwrap(), "");

    let (code, unset_summary) = xtask_without(&dir, &args, &[], &["GITHUB_STEP_SUMMARY"], "");
    assert_eq!(code, 0, "{unset_summary}");
    assert!(
        unset_summary.contains("budget_breach=true\n"),
        "{unset_summary}"
    );

    let mut push = args.to_vec();
    push[8] = "push";
    let (code, push_out) = xtask(&dir, &push, &[("GITHUB_STEP_SUMMARY", summary_path)], "");
    assert_eq!(code, 0, "{push_out}");
    assert!(!push_out.contains("budget_breach="), "{push_out}");
    assert!(
        push_out.contains("\"scripts_self_test_macos\":false"),
        "{push_out}"
    );
    assert!(
        !push_out.contains("jobs={\"arm64_static_pie\":false,\"bug_red\":true"),
        "{push_out}"
    );
    assert_eq!(std::fs::read_to_string(&summary).unwrap(), "");
}

/// `docs/ci.md`, "Runners": the macOS test leg needs an added or removed
/// `target_os` line, not a changed file that only holds one.
#[test]
fn plan_selects_the_macos_tests_by_changed_target_os_lines() {
    let dir = workspace();
    let gated = "#[cfg(target_os = \"macos\")]\nfn gated() {}\n";
    dir.write("crates/a/src/lib.rs", &format!("//! a\n{gated}"));
    git(&dir, &["commit", "-qam", "base gate"]);
    let args = [
        "plan",
        "--base",
        "main",
        "--mode",
        "docs",
        "--packages",
        "",
        "--event",
        "pull_request",
        "--draft",
        "false",
        "--bug",
        "false",
        "--mutant-count",
        "0",
    ];
    for (branch, contents, selected) in [
        ("elsewhere", format!("//! b\n{gated}"), false),
        (
            "added",
            format!("//! a\n{gated}#[cfg(target_os = \"linux\")]\nfn other() {{}}\n"),
            true,
        ),
        ("removed", "//! a\n".to_owned(), true),
    ] {
        git(&dir, &["switch", "-qc", branch, "main"]);
        dir.write("crates/a/src/lib.rs", &contents);
        git(&dir, &["commit", "-qam", branch]);
        let (code, out) = xtask(&dir, &args, &[], "");
        assert_eq!(code, 0, "{out}");
        assert!(
            out.contains(&format!("\"test\":{selected},")),
            "{branch}: {out}"
        );
    }
}

#[test]
fn plan_does_not_select_scripts_job_for_deleted_script_path() {
    let dir = workspace();
    std::fs::create_dir_all(dir.path().join("scripts")).unwrap();
    dir.write("scripts/probe", "#!/bin/sh\n");
    git(&dir, &["add", "-f", "scripts/probe"]);
    git(&dir, &["commit", "-qm", "base probe"]);
    git(&dir, &["switch", "-qc", "pr"]);
    git(&dir, &["rm", "scripts/probe"]);
    git(&dir, &["commit", "-qm", "delete probe"]);
    let args = [
        "plan",
        "--base",
        "main",
        "--mode",
        "docs",
        "--packages",
        "",
        "--event",
        "pull_request",
        "--draft",
        "false",
        "--bug",
        "false",
        "--mutants",
        "false",
        "--mutant-count",
        "0",
    ];
    let (code, out) = xtask(&dir, &args, &[], "");
    assert_eq!(code, 0, "{out}");
    let jobs: serde_json::Value = serde_json::from_str(
        out.lines()
            .next()
            .and_then(|line| line.strip_prefix("jobs="))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(jobs["scripts_self_test_macos"], false);
}

#[test]
fn plan_keeps_unreadable_script_path_present() {
    let dir = workspace();
    std::fs::create_dir_all(dir.path().join("scripts")).unwrap();
    dir.write("scripts/probe", "#!/bin/sh\n");
    git(&dir, &["add", "-f", "scripts/probe"]);
    git(&dir, &["commit", "-qm", "base probe"]);
    git(&dir, &["switch", "-qc", "pr"]);
    dir.write("scripts/probe", "#!/bin/sh\n# changed\n");
    git(&dir, &["add", "scripts/probe"]);
    git(&dir, &["commit", "-qm", "change probe"]);
    std::fs::remove_file(dir.path().join("scripts/probe")).unwrap();
    std::fs::create_dir_all(dir.path().join("scripts/probe")).unwrap();
    let args = [
        "plan",
        "--base",
        "main",
        "--mode",
        "docs",
        "--packages",
        "",
        "--event",
        "pull_request",
        "--draft",
        "false",
        "--bug",
        "false",
        "--mutants",
        "false",
        "--mutant-count",
        "0",
    ];
    let (code, out) = xtask(&dir, &args, &[], "");
    assert_eq!(code, 0, "{out}");
    let jobs: serde_json::Value = serde_json::from_str(
        out.lines()
            .next()
            .and_then(|line| line.strip_prefix("jobs="))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(jobs["scripts_self_test_macos"], true);
}

#[test]
fn plan_uses_rename_detected_head_diff_paths_for_scripts_job() {
    let args = [
        "plan",
        "--base",
        "main",
        "--mode",
        "docs",
        "--packages",
        "",
        "--event",
        "pull_request",
        "--draft",
        "false",
        "--bug",
        "false",
        "--mutants",
        "false",
        "--mutant-count",
        "0",
    ];
    for (source, destination, expected) in [
        ("src/probe", "scripts/probe", true),
        ("scripts/probe", "other/probe", false),
    ] {
        let dir = workspace();
        if source.starts_with("scripts/") {
            std::fs::create_dir_all(dir.path().join("scripts")).unwrap();
        }
        dir.write(source, "#!/bin/sh\n");
        git(&dir, &["add", "-f", source]);
        git(&dir, &["commit", "-qm", "base probe"]);
        git(&dir, &["switch", "-qc", "pr"]);
        if destination.starts_with("scripts/") {
            std::fs::create_dir_all(dir.path().join("scripts")).unwrap();
        }
        if destination.starts_with("other/") {
            std::fs::create_dir_all(dir.path().join("other")).unwrap();
        }
        git(&dir, &["config", "diff.renames", "false"]);
        git(&dir, &["mv", source, destination]);
        git(&dir, &["commit", "-qm", "move probe"]);
        let (code, out) = xtask(&dir, &args, &[], "");
        assert_eq!(code, 0, "{out}");
        let jobs: serde_json::Value = serde_json::from_str(
            out.lines()
                .next()
                .and_then(|line| line.strip_prefix("jobs="))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            jobs["scripts_self_test_macos"], expected,
            "{source} -> {destination}"
        );
    }
}

/// `HOME` and `TMPDIR` point at the temp dir, so a test that runs `git`
/// or the built `xtask` reaches no real home.
fn home(dir: &TempDir) -> String {
    dir.path().to_str().unwrap_or_default().to_owned()
}

fn home_env(home: &str) -> Vec<(&str, &str)> {
    vec![("HOME", home), ("TMPDIR", home)]
}

/// A branch whose head adds a test to `crates/a/tests/t.rs` and edits one
/// of the two tests in `crates/b/src/fold_tests.rs`, on top of a base that
/// holds both tests.
fn stress_branch() -> TempDir {
    let dir = workspace();
    dir.write(
        "crates/b/src/lib.rs",
        "#[cfg(test)] #[path = \"fold_tests.rs\"] mod fold;\n",
    );
    dir.write(
        "crates/b/src/fold_tests.rs",
        "mod tests {\n    #[test]\n    fn first() {}\n\n    #[test]\n    fn second() {}\n}\n",
    );
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "two tests"]);
    git(&dir, &["switch", "-qc", "pr"]);
    dir.write("crates/a/tests/t.rs", "#[test]\nfn new_test() {}\n");
    dir.write(
        "crates/b/src/fold_tests.rs",
        "mod tests {\n    #[test]\n    fn first() {}\n\n    #[test]\n    fn second() {\n        let _ = 1;\n    }\n}\n",
    );
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "touch two tests"]);
    dir
}

#[test]
fn stress_plan_prints_the_touched_tests() {
    let dir = stress_branch();
    let home = home(&dir);
    let (code, out) = xtask_with_nextest(&dir, &["stress-plan", "--base", "main"], &home, "");
    assert_eq!(code, 0);
    // `docs/ci.md` promises which tests run but not the order of the
    // selection lines, so every line but the run/count head compares as a
    // set, and the filter terms compare as a set too.
    let mut head = Vec::new();
    let mut terms = Vec::new();
    let mut rest = Vec::new();
    for line in out.lines() {
        if let Some(filter) = line.strip_prefix("filter\t") {
            terms.extend(filter.split(" | ").map(str::to_owned));
        } else if line.starts_with("run\t") || line.starts_with("count\t") {
            head.push(line.to_owned());
        } else {
            rest.push(line.to_owned());
        }
    }
    head.sort();
    terms.sort();
    rest.sort();
    assert_eq!(head, ["count\t30".to_owned(), "run\ttrue".to_owned()]);
    assert_eq!(
        terms,
        [
            "(binary_id(a::t) & test(=new_test))".to_owned(),
            "(package(b) & test(=fold::tests::second))".to_owned(),
        ]
    );
    assert_eq!(
        rest,
        [
            "package\ta@0.0.0".to_owned(),
            "package\tb@0.0.0".to_owned(),
            "test\ta::t new_test".to_owned(),
            "test\tb fold::tests::second".to_owned(),
        ]
    );
    let (code, out) = xtask_with_nextest(
        &dir,
        &["stress-plan", "--base", "main", "--labels", "test-only"],
        &home,
        "",
    );
    assert_eq!(code, 0);
    assert!(out.starts_with("run\ttrue\ncount\t100\n"), "{out}");
}

fn fold_helper_only_branch() -> TempDir {
    let dir = workspace();
    dir.write(
        "crates/b/src/lib.rs",
        "#[cfg(test)] #[path = \"fold_tests.rs\"] mod fold;\n",
    );
    dir.write(
        "crates/b/src/fold_tests.rs",
        "mod tests {\n    #[test]\n    fn first() {}\n\n    #[test]\n    fn second() {}\n}\n",
    );
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "two tests"]);
    git(&dir, &["switch", "-qc", "pr"]);
    dir.write(
        "crates/b/src/fold_tests.rs",
        "mod tests {\n    #[test]\n    fn first() {}\n\n    #[test]\n    fn second() {}\n}\nfn helper() {}\n",
    );
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "helper only"]);
    dir
}

#[test]
fn stress_plan_skips_a_helper_only_change_in_a_test_file() {
    let dir = fold_helper_only_branch();
    let home = home(&dir);
    let (code, out) = xtask_with_nextest(&dir, &["stress-plan", "--base", "main"], &home, "");
    assert_eq!(code, 0, "{out}");
    assert!(out.starts_with("run\tfalse\n"), "{out}");

    dir.write("flaky.txt", "b fold::tests::first\tfirst failure\n");
    let list = dir.path().join("flaky.txt");
    let list = list.to_str().unwrap();
    let (code, out) = xtask_with_nextest(
        &dir,
        &["touched-retries", "--base", "main", "--list", list],
        &home,
        "",
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(out, "touched-retries: ok\n");
}

#[test]
fn stress_commands_error_when_the_index_lists_no_tests_for_a_test_file() {
    let dir = fold_helper_only_branch();
    let home = home(&dir);
    let expected = "xtask: crates/b/src/fold_tests.rs: changed test file selected no tests\n";
    let (code, out) =
        xtask_with_empty_b_nextest(&dir, &["stress-plan", "--base", "main"], &home, "");
    assert_eq!(code, 2);
    assert_eq!(out, expected);

    dir.write("flaky.txt", "b fold::tests::first\tfirst failure\n");
    let list = dir.path().join("flaky.txt");
    let list = list.to_str().unwrap();
    let (code, out) = xtask_with_empty_b_nextest(
        &dir,
        &["touched-retries", "--base", "main", "--list", list],
        &home,
        "",
    );
    assert_eq!(code, 2);
    assert_eq!(out, expected);
}

#[test]
fn stress_plan_and_touched_retries_skip_test_support_files_without_test_functions() {
    let dir = workspace();
    dir.write(
        "crates/b/src/lib.rs",
        "#[cfg(test)] #[path = \"fold_tests.rs\"] mod fold;\n",
    );
    dir.write(
        "crates/b/src/fold_tests.rs",
        "mod tests {\n    #[test]\n    fn first() {}\n\n    #[test]\n    fn second() {}\n}\n",
    );
    dir.write("crates/b/tests/support/mod.rs", "pub fn setup() {}\n");
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "tests and support helper"]);
    git(&dir, &["switch", "-qc", "pr"]);
    dir.write(
        "crates/b/tests/support/mod.rs",
        "pub fn setup() { let _ = 1; }\n",
    );
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "edit support helper"]);
    let home = home(&dir);
    let (code, out) = xtask_with_nextest(&dir, &["stress-plan", "--base", "main"], &home, "");
    assert_eq!(code, 0, "{out}");
    assert!(out.starts_with("run\tfalse\n"), "{out}");

    dir.write("flaky.txt", "b fold::tests::first\tfirst failure\n");
    let list = dir.path().join("flaky.txt");
    let list = list.to_str().unwrap();
    let (code, out) = xtask_with_nextest(
        &dir,
        &["touched-retries", "--base", "main", "--list", list],
        &home,
        "",
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(out, "touched-retries: ok\n");
}

#[test]
fn stress_plan_appends_its_summary() {
    let dir = stress_branch();
    let home = home(&dir);
    dir.write("summary.md", "before\n");
    let summary = dir.path().join("summary.md");
    let summary = summary.to_str().unwrap();
    let (code, out) = xtask_with_nextest(
        &dir,
        &["stress-plan", "--base", "main", "--summary", summary],
        &home,
        "",
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        std::fs::read_to_string(summary).unwrap(),
        "before\n\
         ### Stress job: 2 tests, 30 runs each\n\
         ```\n\
         test\ta::t new_test\n\
         test\tb fold::tests::second\n\
         ```\n"
    );
}

#[test]
fn stress_plan_with_no_touched_tests_summarises_the_empty_selection() {
    let dir = workspace();
    git(&dir, &["switch", "-qc", "pr"]);
    dir.write("crates/b/src/lib.rs", "//! b\n\nfn helper() {}\n");
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "helper only"]);
    let home = home(&dir);
    dir.write("summary.md", "");
    let summary = dir.path().join("summary.md");
    let summary = summary.to_str().unwrap();
    let (code, out) = xtask(
        &dir,
        &["stress-plan", "--base", "main", "--summary", summary],
        &home_env(&home),
        "",
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        std::fs::read_to_string(summary).unwrap(),
        "### Stress job: no test added or changed\n"
    );
}

/// A linked flake issue's text as the plan step writes it: the filer's marker
/// sentence, a `tested` line, fenced failure text carrying a stray backticked
/// span, then a closing fence, a reopened fence, and a marker-looking line
/// that stays inside the open fence and names nothing.
const ISSUE_BODY: &str = "The test `b fold::tests::second` passed after a retry on linux.\n\
     tested deadbeef\n\
     ```\n\
     failure text quoting `other::t`\n\
     ```\n\
     ```\n\
     The test `sneaky::inside` passed after a retry on linux.\n";

/// A marker for a test the selection does not contain.
const GHOST_MARKER: &str = "The test `b missing::ghost` passed after a retry on linux.\n";

#[test]
fn stress_plan_with_only_named_plans_the_named_tests() {
    let dir = stress_branch();
    let home = home(&dir);
    dir.write("issue.txt", ISSUE_BODY);
    let issue = dir.path().join("issue.txt");
    let issue = issue.to_str().unwrap();
    dir.write("summary.md", "");
    let summary = dir.path().join("summary.md");
    let summary = summary.to_str().unwrap();
    let (code, out) = xtask_with_nextest(
        &dir,
        &[
            "stress-plan",
            "--base",
            "main",
            "--labels",
            "test-only",
            "--issue-text",
            issue,
            "--only",
            "named",
            "--summary",
            summary,
        ],
        &home,
        "",
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        out,
        "run\ttrue\n\
         count\t100\n\
         filter\t(package(b) & test(=fold::tests::second))\n\
         package\tb@0.0.0\n\
         test\tb fold::tests::second\n"
    );
    assert_eq!(
        std::fs::read_to_string(summary).unwrap(),
        "### Stress job: 1 test, 100 runs each (named by the linked flake issue)\n\
         ```\n\
         test\tb fold::tests::second\n\
         ```\n"
    );
}

#[test]
fn stress_plan_with_only_rest_plans_the_rest_at_thirty() {
    let dir = stress_branch();
    let home = home(&dir);
    dir.write("issue.txt", ISSUE_BODY);
    let issue = dir.path().join("issue.txt");
    let issue = issue.to_str().unwrap();
    dir.write("summary.md", "");
    let summary = dir.path().join("summary.md");
    let summary = summary.to_str().unwrap();
    let (code, out) = xtask_with_nextest(
        &dir,
        &[
            "stress-plan",
            "--base",
            "main",
            "--labels",
            "test-only",
            "--issue-text",
            issue,
            "--only",
            "rest",
            "--summary",
            summary,
        ],
        &home,
        "",
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        out,
        "run\ttrue\n\
         count\t30\n\
         filter\t(binary_id(a::t) & test(=new_test))\n\
         package\ta@0.0.0\n\
         test\ta::t new_test\n"
    );
    assert_eq!(
        std::fs::read_to_string(summary).unwrap(),
        "### Stress job: 1 test, 30 runs each (rest)\n\
         ```\n\
         test\ta::t new_test\n\
         ```\n"
    );
}

#[test]
fn stress_plan_with_only_rest_reports_names_matching_no_test() {
    let dir = stress_branch();
    let home = home(&dir);
    dir.write("issue.txt", &[GHOST_MARKER, ISSUE_BODY].concat());
    let issue = dir.path().join("issue.txt");
    let issue = issue.to_str().unwrap();
    dir.write("summary.md", "");
    let summary = dir.path().join("summary.md");
    let summary = summary.to_str().unwrap();
    let (code, out) = xtask_with_nextest(
        &dir,
        &[
            "stress-plan",
            "--base",
            "main",
            "--labels",
            "test-only",
            "--issue-text",
            issue,
            "--only",
            "rest",
            "--summary",
            summary,
        ],
        &home,
        "",
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        out,
        "run\ttrue\n\
         count\t30\n\
         filter\t(binary_id(a::t) & test(=new_test))\n\
         package\ta@0.0.0\n\
         test\ta::t new_test\n\
         Unmatched: missing::ghost\n"
    );
    assert_eq!(
        std::fs::read_to_string(summary).unwrap(),
        "### Stress job: 1 test, 30 runs each (rest)\n\
         ```\n\
         test\ta::t new_test\n\
         ```\n"
    );
}

#[test]
fn stress_plan_with_only_named_and_no_match_skips_the_run() {
    let dir = stress_branch();
    let home = home(&dir);
    dir.write("issue.txt", &[GHOST_MARKER, "tested deadbeef\n"].concat());
    let issue = dir.path().join("issue.txt");
    let issue = issue.to_str().unwrap();
    dir.write("summary.md", "");
    let summary = dir.path().join("summary.md");
    let summary = summary.to_str().unwrap();
    let (code, out) = xtask_with_nextest(
        &dir,
        &[
            "stress-plan",
            "--base",
            "main",
            "--labels",
            "test-only",
            "--issue-text",
            issue,
            "--only",
            "named",
            "--summary",
            summary,
        ],
        &home,
        "",
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(out, "run\tfalse\ncount\t100\nfilter\t\n");
    assert_eq!(
        std::fs::read_to_string(summary).unwrap(),
        "### Stress job: 0 tests, 100 runs each (named by the linked flake issue)\n\
         ```\n\
         ```\n"
    );
}

#[test]
fn stress_plan_without_only_plans_every_test_at_the_label_count() {
    let dir = stress_branch();
    let home = home(&dir);
    dir.write("issue.txt", ISSUE_BODY);
    let issue = dir.path().join("issue.txt");
    let issue = issue.to_str().unwrap();
    dir.write("summary.md", "");
    let summary = dir.path().join("summary.md");
    let summary = summary.to_str().unwrap();
    let (code, out) = xtask_with_nextest(
        &dir,
        &[
            "stress-plan",
            "--base",
            "main",
            "--labels",
            "test-only",
            "--issue-text",
            issue,
            "--summary",
            summary,
        ],
        &home,
        "",
    );
    assert_eq!(code, 0, "{out}");
    // The single group holds exactly: the file the plan step wrote changes
    // nothing without `--only`, so lines compare as a set as above.
    let mut head = Vec::new();
    let mut rest = Vec::new();
    for line in out.lines() {
        if line.starts_with("run\t") || line.starts_with("count\t") {
            head.push(line.to_owned());
        } else {
            rest.push(line.to_owned());
        }
    }
    head.sort();
    rest.sort();
    assert_eq!(head, ["count\t100".to_owned(), "run\ttrue".to_owned()]);
    assert!(rest.contains(&"test\ta::t new_test".to_owned()), "{rest:?}");
    assert!(
        rest.contains(&"test\tb fold::tests::second".to_owned()),
        "{rest:?}"
    );
    assert_eq!(
        std::fs::read_to_string(summary).unwrap(),
        "### Stress job: 2 tests, 100 runs each\n\
         ```\n\
         test\ta::t new_test\n\
         test\tb fold::tests::second\n\
         ```\n"
    );
}

#[test]
fn stress_plan_with_only_rest_and_no_names_plans_the_rest_at_thirty() {
    let dir = stress_branch();
    let home = home(&dir);
    dir.write(
        "issue.txt",
        "A note about the flake, naming no test.\n\
         tested deadbeef\n\
         ```\n\
         a fenced failure excerpt\n\
         ```\n",
    );
    let issue = dir.path().join("issue.txt");
    let issue = issue.to_str().unwrap();
    dir.write("summary.md", "");
    let summary = dir.path().join("summary.md");
    let summary = summary.to_str().unwrap();
    // No marker names no test: every selected test runs the pilot default,
    // here 30, in the rest group that carries them all.
    let (code, out) = xtask_with_nextest(
        &dir,
        &[
            "stress-plan",
            "--base",
            "main",
            "--labels",
            "test-only",
            "--issue-text",
            issue,
            "--only",
            "rest",
            "--summary",
            summary,
        ],
        &home,
        "",
    );
    assert_eq!(code, 0, "{out}");
    let mut head = Vec::new();
    let mut rest = Vec::new();
    for line in out.lines() {
        if line.starts_with("run\t") || line.starts_with("count\t") {
            head.push(line.to_owned());
        } else {
            rest.push(line.to_owned());
        }
    }
    head.sort();
    rest.sort();
    assert_eq!(head, ["count\t30".to_owned(), "run\ttrue".to_owned()]);
    assert!(rest.contains(&"test\ta::t new_test".to_owned()), "{rest:?}");
    assert!(
        rest.contains(&"test\tb fold::tests::second".to_owned()),
        "{rest:?}"
    );
    assert!(
        !rest.iter().any(|line| line.starts_with("Unmatched:")),
        "{rest:?}"
    );
    assert_eq!(
        std::fs::read_to_string(summary).unwrap(),
        "### Stress job: 2 tests, 30 runs each (rest)\n\
         ```\n\
         test\ta::t new_test\n\
         test\tb fold::tests::second\n\
         ```\n"
    );
}

#[test]
fn stress_plan_with_only_named_and_no_names_prints_no_group() {
    let dir = stress_branch();
    let home = home(&dir);
    dir.write(
        "issue.txt",
        "A note about the flake, naming no test.\n\
         tested deadbeef\n\
         ```\n\
         a fenced failure excerpt\n\
         ```\n",
    );
    let issue = dir.path().join("issue.txt");
    let issue = issue.to_str().unwrap();
    dir.write("summary.md", "");
    let summary = dir.path().join("summary.md");
    let summary = summary.to_str().unwrap();
    // No names means no named group: the rest call carries the fallback,
    // so the named call appends nothing to the summary.
    let (code, out) = xtask_with_nextest(
        &dir,
        &[
            "stress-plan",
            "--base",
            "main",
            "--labels",
            "test-only",
            "--issue-text",
            issue,
            "--only",
            "named",
            "--summary",
            summary,
        ],
        &home,
        "",
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(out, "run\tfalse\ncount\t100\nfilter\t\n");
    assert_eq!(std::fs::read_to_string(summary).unwrap(), "");
}

#[test]
fn stress_plan_with_a_bad_only_is_an_error() {
    let dir = stress_branch();
    let home = home(&dir);
    let (code, out) = xtask(
        &dir,
        &["stress-plan", "--base", "main", "--only", "bogus"],
        &home_env(&home),
        "",
    );
    assert_eq!(code, 2, "{out}");
    assert!(out.starts_with("xtask: --only"), "{out}");
}

#[test]
fn stress_plan_with_a_missing_issue_text_file_is_an_error() {
    let dir = stress_branch();
    let home = home(&dir);
    let missing = dir.path().join("issue-missing.txt");
    let missing = missing.to_str().unwrap();
    let (code, out) = xtask(
        &dir,
        &[
            "stress-plan",
            "--base",
            "main",
            "--issue-text",
            missing,
            "--only",
            "named",
        ],
        &home_env(&home),
        "",
    );
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("issue-missing.txt"), "{out}");
}

#[test]
fn stress_plan_with_an_empty_issue_text_file_plans_every_test_at_the_label_count() {
    let dir = stress_branch();
    let home = home(&dir);
    dir.write("issue.txt", "");
    let issue = dir.path().join("issue.txt");
    let issue = issue.to_str().unwrap();
    dir.write("summary.md", "");
    let summary = dir.path().join("summary.md");
    let summary = summary.to_str().unwrap();
    // An empty issue-text file yields no names: the all-100 fallback.
    let (code, out) = xtask_with_nextest(
        &dir,
        &[
            "stress-plan",
            "--base",
            "main",
            "--labels",
            "test-only",
            "--issue-text",
            issue,
            "--summary",
            summary,
        ],
        &home,
        "",
    );
    assert_eq!(code, 0, "{out}");
    let mut head = Vec::new();
    let mut rest = Vec::new();
    for line in out.lines() {
        if line.starts_with("run\t") || line.starts_with("count\t") {
            head.push(line.to_owned());
        } else {
            rest.push(line.to_owned());
        }
    }
    head.sort();
    rest.sort();
    assert_eq!(head, ["count\t100".to_owned(), "run\ttrue".to_owned()]);
    assert!(rest.contains(&"test\ta::t new_test".to_owned()), "{rest:?}");
    assert!(
        rest.contains(&"test\tb fold::tests::second".to_owned()),
        "{rest:?}"
    );
    assert_eq!(
        std::fs::read_to_string(summary).unwrap(),
        "### Stress job: 2 tests, 100 runs each\n\
         ```\n\
         test\ta::t new_test\n\
         test\tb fold::tests::second\n\
         ```\n"
    );
}

#[test]
fn stress_plan_with_a_bad_base_is_an_error() {
    let dir = stress_branch();
    git(&dir, &["switch", "main"]);
    git(&dir, &["branch", "-D", "pr"]);
    git(&dir, &["switch", "-qc", "pr"]);
    git(&dir, &["branch", "-D", "main"]);
    let home = home(&dir);
    let (code, out) = xtask(
        &dir,
        &["stress-plan", "--base", "main"],
        &home_env(&home),
        "",
    );
    assert_eq!(code, 2);
    assert!(out.starts_with("xtask: git merge-base"), "{out}");
    assert!(!out.contains("run\t"), "{out}");
}

#[test]
fn touched_retries_fails_on_a_touched_test() {
    let dir = stress_branch();
    let home = home(&dir);
    dir.write(
        "flaky.txt",
        "a::t new_test\tfirst failure\nb fold::tests::second\tfirst failure\n",
    );
    let list = dir.path().join("flaky.txt");
    let list = list.to_str().unwrap();
    let (code, out) = xtask_with_nextest(
        &dir,
        &["touched-retries", "--base", "main", "--list", list],
        &home,
        "",
    );
    assert_eq!(code, 1);
    assert_eq!(
        out,
        "touched-retries: a::t new_test was added or changed by this pull request and passed only on retry\n\
         touched-retries: b fold::tests::second was added or changed by this pull request and passed only on retry\n"
    );
}

#[test]
fn touched_retries_passes_on_an_untouched_test() {
    let dir = stress_branch();
    let home = home(&dir);
    dir.write(
        "flaky.txt",
        "a::t other\tfirst failure\nc whatever\tfirst failure\n",
    );
    let list = dir.path().join("flaky.txt");
    let list = list.to_str().unwrap();
    let (code, out) = xtask_with_nextest(
        &dir,
        &["touched-retries", "--base", "main", "--list", list],
        &home,
        "",
    );
    assert_eq!(code, 0);
    assert_eq!(out, "touched-retries: ok\n");
}

#[test]
fn touched_retries_with_a_missing_list_is_an_error() {
    let dir = stress_branch();
    let home = home(&dir);
    let missing = dir.path().join("missing.txt");
    let missing = missing.to_str().unwrap();
    let (code, out) = xtask_with_nextest(
        &dir,
        &["touched-retries", "--base", "main", "--list", missing],
        &home,
        "",
    );
    assert_eq!(code, 2);
    assert!(out.starts_with("xtask: "), "{out}");
}

#[test]
fn stress_cost_prints_the_cost_block() {
    let dir = workspace();
    let home = home(&dir);
    let (code, out) = xtask(
        &dir,
        &[
            "stress-cost",
            "--start",
            "100",
            "--end",
            "532",
            "--count",
            "30",
            "--tests",
            "5",
            "--outcome",
            "success",
        ],
        &home_env(&home),
        "",
    );
    assert_eq!(code, 0);
    assert_eq!(
        out,
        "### Stress job cost\n\
         wall time: 7m 12s (432 s)\n\
         runner minutes: 8\n\
         stress-cost: wall_seconds=432 runner_minutes=8 count=30 tests=5 outcome=success\n"
    );
    let bad = [
        "stress-cost",
        "--start",
        "many",
        "--end",
        "532",
        "--count",
        "30",
        "--tests",
        "5",
        "--outcome",
        "success",
    ];
    assert_eq!(xtask(&dir, &bad, &home_env(&home), "").0, 2);
    let missing = [
        "stress-cost",
        "--end",
        "532",
        "--count",
        "30",
        "--tests",
        "5",
        "--outcome",
        "success",
    ];
    assert_eq!(xtask(&dir, &missing, &home_env(&home), "").0, 2);
}

/// The `plan` arguments the release-code CLI tests run: a code push, so the
/// backstop selects `release` on every run.
fn release_plan_args(base: &str) -> Vec<&str> {
    vec![
        "plan",
        "--base",
        base,
        "--mode",
        "crates",
        "--packages",
        "a",
        "--event",
        "push",
        "--draft",
        "false",
        "--bug",
        "false",
        "--mutants",
        "false",
        "--mutant-count",
        "0",
    ]
}

fn plan_selects_release(dir: &TempDir, base: &str) -> bool {
    let args = release_plan_args(base);
    let (code, out) = xtask(dir, &args, &[], "");
    assert_eq!(code, 0, "{out}");
    let jobs = out
        .lines()
        .find(|line| line.starts_with("jobs="))
        .unwrap_or_default();
    assert!(!jobs.is_empty(), "{out}");
    jobs.contains("\"release\":true")
}

/// The `plan` arguments the workload-selection CLI tests run: a code pull
/// request, so the ten-turns and base-row rules pin their pull-request
/// behaviour.
fn pr_plan_args(base: &str) -> Vec<&str> {
    vec![
        "plan",
        "--base",
        base,
        "--mode",
        "crates",
        "--packages",
        "a",
        "--event",
        "pull_request",
        "--draft",
        "false",
        "--bug",
        "false",
        "--mutants",
        "true",
        "--mutant-count",
        "0",
    ]
}

#[test]
fn plan_runs_the_ten_turns_workload_only_where_it_is_measured() {
    let dir = workspace();
    let args = pr_plan_args("main");
    let ten_turns = |dir: &TempDir| {
        let (code, out) = xtask(dir, &args, &[], "");
        assert_eq!(code, 0, "{out}");
        let line = out
            .lines()
            .find(|line| line.starts_with("ten_turns="))
            .unwrap_or_default();
        assert!(!line.is_empty(), "{out}");
        line == "ten_turns=true"
    };
    assert!(!ten_turns(&dir));
    dir.write("crates/loop/src/status.rs", "//! status\n");
    assert!(ten_turns(&dir));
}

#[test]
fn plan_skips_the_base_rows_the_diff_does_not_select() {
    let dir = workspace();
    let args = pr_plan_args("main");
    let base_skip = |dir: &TempDir| {
        let (code, out) = xtask(dir, &args, &[], "");
        assert_eq!(code, 0, "{out}");
        let line = out
            .lines()
            .find(|line| line.starts_with("base_skip="))
            .unwrap_or_default();
        assert!(!line.is_empty(), "{out}");
        line.to_owned()
    };
    assert_eq!(base_skip(&dir), "base_skip=");
    dir.write("crates/tui/src/x.rs", "//! x\n");
    assert_eq!(
        base_skip(&dir),
        "base_skip=session start,sessions list,sandbox setup"
    );
    dir.write("crates/loop/src/status.rs", "//! status\n");
    assert_eq!(base_skip(&dir), "base_skip=sessions list,sandbox setup");
}

#[test]
fn plan_runs_release_for_a_push_with_or_without_release_paths() {
    // A push selects `release` however small the diff: the backstop
    // measures every push.
    let dir = workspace();
    assert!(plan_selects_release(&dir, "main"));
    dir.write("xtask/src/bench.rs", "//! bench\n");
    assert!(plan_selects_release(&dir, "main"));
}

#[test]
fn plan_runs_release_when_the_bench_harness_is_renamed_away() {
    let dir = workspace();
    dir.write("xtask/src/bench.rs", "//! bench\n//! line\n");
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "bench"]);
    git(&dir, &["checkout", "-qb", "topic"]);
    git(&dir, &["mv", "xtask/src/bench.rs", "xtask/src/judge.rs"]);
    git(&dir, &["commit", "-qm", "rename"]);
    // A push selects `release` however the diff names its paths.
    assert!(plan_selects_release(&dir, "main"));
}

#[test]
fn plan_runs_release_for_a_non_ascii_bench_path() {
    let dir = workspace();
    git(&dir, &["checkout", "-qb", "topic"]);
    dir.write("crates/bench/examples/bench/\u{e9}.rs", "//! bench\n");
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "bench"]);
    // A push selects `release` however git quotes the path.
    assert!(plan_selects_release(&dir, "main"));

    let dir = workspace();
    dir.write("crates/bench/src/\u{e9}.rs", "//! bench\n");
    assert!(plan_selects_release(&dir, "main"));
}

#[test]
fn select_ignores_a_rename_source_for_its_own_selection() {
    let dir = workspace();
    dir.write("crates/a/src/x.rs", "//! x\n");
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "x"]);
    git(&dir, &["checkout", "-qb", "topic"]);
    git(&dir, &["mv", "crates/a/src/x.rs", "docs/x.rs"]);
    git(&dir, &["commit", "-qm", "rename"]);
    let (code, out) = xtask(&dir, &["select", "--base", "main"], &[], "");
    assert_eq!(code, 0, "{out}");
    assert!(out.starts_with("mode=docs\n"), "{out}");
}

#[test]
fn plan_fails_without_a_base() {
    let dir = workspace();
    let args = [
        "plan",
        "--mode",
        "crates",
        "--packages",
        "a",
        "--event",
        "pull_request",
        "--draft",
        "false",
        "--bug",
        "false",
        "--mutants",
        "false",
        "--mutant-count",
        "0",
    ];
    assert_eq!(xtask(&dir, &args, &[], "").0, 2);
}

#[test]
fn verdict_passes_and_fails_by_exit_code() {
    let dir = TempDir::new("xtask-verdict");
    let needs = r#"{"select":{"result":"success","outputs":{}},"docs":{"result":"success"},"test":{"result":"skipped"}}"#;
    let pass = [("NEEDS", needs), ("JOBS", r#"{"docs":true,"test":false}"#)];
    assert_eq!(
        xtask(&dir, &["verdict"], &pass, ""),
        (
            0,
            "verdict: every selected job passed and every other job was skipped\n".to_owned()
        )
    );
    let fail = [("NEEDS", needs), ("JOBS", r#"{"docs":true,"test":true}"#)];
    assert_eq!(
        xtask(&dir, &["verdict"], &fail, ""),
        (1, "verdict: test: selected, but skipped\n".to_owned())
    );
    assert_eq!(xtask(&dir, &["verdict"], &[("NEEDS", "[]")], "").0, 2);
    assert_eq!(xtask(&dir, &["verdict"], &[("NEEDS", "{")], "").0, 2);
}

#[test]
fn verdict_counts_stress_like_every_gating_job() {
    let dir = TempDir::new("xtask-verdict-stress");
    let skipped = r#"{"select":{"result":"success","outputs":{}},"stress":{"result":"skipped"}}"#;
    let unselected = [("NEEDS", skipped), ("JOBS", r#"{"stress":false}"#)];
    assert_eq!(
        xtask(&dir, &["verdict"], &unselected, ""),
        (
            0,
            "verdict: every selected job passed and every other job was skipped\n".to_owned()
        )
    );
    let failed = r#"{"select":{"result":"success","outputs":{}},"stress":{"result":"failure"}}"#;
    let selected = [("NEEDS", failed), ("JOBS", r#"{"stress":true}"#)];
    assert_ne!(
        xtask(&dir, &["verdict"], &selected, "").0,
        0,
        "a selected stress failure must fail the verdict"
    );
}

#[test]
fn ticket_reads_the_body_on_stdin() {
    let dir = TempDir::new("xtask-ticket");
    assert_eq!(
        xtask(&dir, &["ticket"], &[], "Body.\n\nResolves #42\n"),
        (0, "42\n".to_owned())
    );
    assert_eq!(
        xtask(&dir, &["ticket"], &[], "No ticket.\n"),
        (0, String::new())
    );
}

#[cfg(unix)]
#[test]
fn stress_tickets_write_one_test_only_issue_body_and_comments() {
    let dir = TempDir::new("xtask-stress-tickets-one");
    let path = fake_gh(
        &dir,
        "#!/bin/sh\n[ \"$3\" = 42 ] && [ \"$5\" = owner/repo ] || exit 3\nprintf '%s\\n' '{\"labels\":[{\"name\":\"test-only\"}],\"body\":\"issue body\",\"comments\":[{\"body\":\"issue comment\"}]}'\n",
    );
    let (code, output) = xtask(
        &dir,
        &[
            "stress-tickets",
            "--repo",
            "owner/repo",
            "--issue-text",
            "issue-text.txt",
        ],
        &[("PATH", path.as_str())],
        "Fixes #42\n",
    );
    assert_eq!(code, 0);
    let lines: BTreeSet<_> = output.lines().collect();
    assert_eq!(
        lines,
        BTreeSet::from(["Stress ticket: #42", "labels=test-only"])
    );
    let issue_text = std::fs::read_to_string(dir.path().join("issue-text.txt")).unwrap();
    let issue_lines: BTreeSet<_> = issue_text.lines().collect();
    assert_eq!(issue_lines, BTreeSet::from(["issue body", "issue comment"]));
}

#[cfg(unix)]
#[test]
fn stress_tickets_accumulate_only_distinct_test_only_issues() {
    let dir = TempDir::new("xtask-stress-tickets-many");
    let calls = dir.path().join("calls");
    std::fs::create_dir_all(&calls).unwrap();
    let calls = calls.display().to_string();
    let path = fake_gh(
        &dir,
        "#!/bin/sh\n[ \"$5\" = owner/repo ] || exit 3\ncase \"$3\" in\n  42) [ ! -e \"$CALLS/42\" ] || exit 5; touch \"$CALLS/42\" || exit 6; printf '%s\\n' '{\"labels\":[{\"name\":\"test-only\"}],\"body\":\"named body\",\"comments\":[{\"body\":\"named comment\"}]}' ;;\n  17) printf '%s\\n' '{\"labels\":[{\"name\":\"test-only\"}],\"body\":\"second body\",\"comments\":[{\"body\":\"second comment\"}]}' ;;\n  18) printf '%s\\n' '{\"labels\":[{\"name\":\"enhancement\"}],\"body\":\"ignored body\",\"comments\":[{\"body\":\"ignored comment\"}]}' ;;\n  *) exit 4 ;;\nesac\n",
    );
    let (code, output) = xtask(
        &dir,
        &[
            "stress-tickets",
            "--repo",
            "owner/repo",
            "--issue-text",
            "issue-text.txt",
        ],
        &[("PATH", path.as_str()), ("CALLS", calls.as_str())],
        "Closes #42\nResolves #17\nCloses #18\nResolves #42\n",
    );
    assert_eq!(code, 0);
    let lines: BTreeSet<_> = output.lines().collect();
    assert_eq!(
        lines,
        BTreeSet::from([
            "Stress ticket: #42",
            "Stress ticket: #17",
            "Stress ticket: #18",
            "labels=test-only",
        ])
    );
    let issue_text = std::fs::read_to_string(dir.path().join("issue-text.txt")).unwrap();
    let issue_lines: BTreeSet<_> = issue_text.lines().collect();
    assert_eq!(
        issue_lines,
        BTreeSet::from([
            "named body",
            "named comment",
            "second body",
            "second comment"
        ])
    );
}

#[cfg(unix)]
#[test]
fn stress_tickets_without_a_test_only_label_leave_issue_text_empty() {
    let dir = TempDir::new("xtask-stress-tickets-not-test-only");
    let path = fake_gh(
        &dir,
        "#!/bin/sh\nprintf '%s\\n' '{\"labels\":[{\"name\":\"enhancement\"}],\"body\":\"ignored body\",\"comments\":[{\"body\":\"ignored comment\"}]}'\n",
    );
    let (code, output) = xtask(
        &dir,
        &[
            "stress-tickets",
            "--repo",
            "owner/repo",
            "--issue-text",
            "issue-text.txt",
        ],
        &[("PATH", path.as_str())],
        "Resolves #18\n",
    );
    assert_eq!(code, 0);
    let lines: BTreeSet<_> = output.lines().collect();
    assert_eq!(lines, BTreeSet::from(["Stress ticket: #18", "labels="]));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("issue-text.txt")).unwrap(),
        ""
    );
}

#[cfg(unix)]
#[test]
fn stress_tickets_without_a_closing_issue_write_no_issue_text() {
    let dir = TempDir::new("xtask-stress-tickets-none");
    let path = fake_gh(&dir, "#!/bin/sh\nexit 1\n");
    let (code, output) = xtask(
        &dir,
        &[
            "stress-tickets",
            "--repo",
            "owner/repo",
            "--issue-text",
            "issue-text.txt",
        ],
        &[("PATH", path.as_str())],
        "No ticket here.\n",
    );
    assert_eq!(code, 0);
    let lines: BTreeSet<_> = output.lines().collect();
    assert_eq!(lines, BTreeSet::from(["Stress ticket: none", "labels="]));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("issue-text.txt")).unwrap(),
        ""
    );
}

#[cfg(unix)]
#[test]
fn stress_tickets_fail_when_an_issue_lookup_fails() {
    let dir = TempDir::new("xtask-stress-tickets-gh-fails");
    let path = fake_gh(&dir, "#!/bin/sh\nexit 1\n");
    let (code, output) = xtask(
        &dir,
        &[
            "stress-tickets",
            "--repo",
            "owner/repo",
            "--issue-text",
            "issue-text.txt",
        ],
        &[("PATH", path.as_str())],
        "Fixes #42\n",
    );
    assert_eq!(code, 2);
    assert!(output.contains("gh issue view #42:"), "{output}");
}

/// A `gh` that runs `script` through `/bin/sh`: `fakes::script` links `bin/gh`
/// to a checked-in trampoline, so no test executes a file it wrote
/// (`docs/testing.md`, "Waits and timeouts").
#[cfg(unix)]
fn fake_gh(dir: &TempDir, script: &str) -> String {
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    fakes::script(&bin, "gh", script);
    format!(
        "{}:{}",
        dir.path().join("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

#[cfg(unix)]
#[test]
fn ticket_selection_on_pull_request_keeps_bug_preference() {
    let dir = TempDir::new("xtask-ticket-selection-pr");
    let path = fake_gh(
        &dir,
        "#!/bin/sh\nif [ \"$3\" = \"2\" ]; then echo bug; else echo enhancement; fi\n",
    );
    let (code, output) = xtask(
        &dir,
        &["ticket"],
        &[
            ("GITHUB_EVENT_NAME", "pull_request"),
            ("PATH", path.as_str()),
        ],
        "Resolves #1\nResolves #2\n",
    );
    assert_eq!(code, 0);
    let tickets: BTreeSet<_> = output.lines().collect();
    assert_eq!(tickets, BTreeSet::from(["2"]));
}

#[cfg(unix)]
#[test]
fn ticket_prefers_the_issue_labelled_bug() {
    let dir = TempDir::new("xtask-ticket-bug");
    let path = fake_gh(
        &dir,
        "#!/bin/sh\nif [ \"$3\" = \"2\" ]; then echo bug; else echo enhancement; fi\n",
    );
    assert_eq!(
        xtask(
            &dir,
            &["ticket"],
            &[("PATH", path.as_str())],
            "Resolves #1\nResolves #2\n"
        ),
        (0, "2\n".to_owned())
    );
}

#[cfg(unix)]
#[test]
fn ticket_prints_the_first_issue_when_none_is_labelled_bug() {
    let dir = TempDir::new("xtask-ticket-no-bug");
    let path = fake_gh(&dir, "#!/bin/sh\necho enhancement\n");
    assert_eq!(
        xtask(
            &dir,
            &["ticket"],
            &[("PATH", path.as_str())],
            "Resolves #1\nResolves #2\n"
        ),
        (0, "1\n".to_owned())
    );
}

#[cfg(unix)]
#[test]
fn ticket_fails_when_the_label_lookup_fails() {
    let dir = TempDir::new("xtask-ticket-gh-fails");
    let path = fake_gh(&dir, "#!/bin/sh\nexit 1\n");
    assert_eq!(
        xtask(
            &dir,
            &["ticket"],
            &[("PATH", path.as_str())],
            "Resolves #1\nResolves #2\n"
        )
        .0,
        2
    );
}

#[test]
fn bug_filter_prints_the_filter_and_packages() {
    let dir = workspace();
    dir.write(
        "crates/b/src/lib.rs",
        "#[cfg(test)] #[path = \"fold_tests.rs\"] mod fold;\n",
    );
    dir.write(
        "crates/b/src/fold_tests.rs",
        "mod tests {\n    #[test]\n    fn first() {}\n\n    #[test]\n    fn second() {}\n}\n",
    );
    dir.write("crates/a/tests/t.rs", "#[test]\nfn new_test() {}\n");
    let home = home(&dir);
    let args = [
        "bug-filter",
        "crates/b/src/lib.rs",
        "crates/b/src/fold_tests.rs",
        "crates/a/tests/t.rs",
    ];
    let (code, out) = xtask_with_nextest(&dir, &args, &home, "");
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        out,
        "filter\t(package(b) & test(=fold::tests::first)) | (package(b) & test(=fold::tests::second)) | (binary_id(a::t) & test(=new_test))\n\
         package\ta\npackage\tb\n\
         planned\tb\t\ttrue\tfold::tests::first\n\
         planned\tb\t\ttrue\tfold::tests::second\n\
         planned\ta\ta::t\tfalse\tnew_test\n"
    );
}

#[test]
fn session_paths_cli_reports_an_untracked_production_violation_only() {
    let dir = architecture_workspace();
    add_architecture_noise(&dir, "fn fake() { let _ = dir.join(\"sessions\"); }\n");
    assert_eq!(
        xtask(&dir, &["session-paths"], &[], ""),
        (0, "session-paths: ok\n".to_owned())
    );
    dir.write(
        "crates/b/src/new.rs",
        "fn open_session() { let _ = dir.join(\"sessions\"); }\n",
    );
    assert_eq!(
        xtask(&dir, &["session-paths"], &[], ""),
        (
            1,
            "session-paths: crates/b/src/new.rs:1: fn open_session: session path outside log\n"
                .to_owned()
        )
    );
}

#[test]
fn fiber_home_paths_cli_reports_an_untracked_production_violation_only() {
    let dir = architecture_workspace();
    add_architecture_noise(
        &dir,
        "fn fake(home: &Path) { let _ = home.join(\"projects\"); }\n",
    );
    assert_eq!(
        xtask(&dir, &["fiber-home-paths"], &[], ""),
        (0, "fiber-home-paths: ok\n".to_owned())
    );
    dir.write(
        "crates/b/src/new.rs",
        "fn read_project(home: &Path) { let _ = home.join(\"projects\"); }\n",
    );
    assert_eq!(
        xtask(&dir, &["fiber-home-paths"], &[], ""),
        (
            1,
            "fiber-home-paths: crates/b/src/new.rs:1: fn read_project|root:home: Fiber-home path outside config\n".to_owned()
        )
    );
}

#[test]
fn loop_tool_names_cli_reports_an_untracked_production_violation_only() {
    let dir = architecture_workspace();
    add_architecture_noise(&dir, "fn fake() { let _ = \"shell\"; }\n");
    assert_eq!(
        xtask(&dir, &["loop-tool-names"], &[], ""),
        (0, "loop-tool-names: ok\n".to_owned())
    );
    dir.write(
        "crates/loop/src/new.rs",
        "fn choose_tool() { let _ = \"shell\"; }\n",
    );
    assert_eq!(
        xtask(&dir, &["loop-tool-names"], &[], ""),
        (
            1,
            "loop-tool-names: crates/loop/src/new.rs:1: built-in tool name shell\n".to_owned()
        )
    );
}

#[test]
fn architecture_command_reports_source_collection_failure_as_exit_two() {
    let dir = workspace();
    std::fs::remove_dir_all(dir.path().join(".git")).unwrap();
    let (code, out) = xtask(&dir, &["session-paths"], &[], "");
    assert_eq!(code, 2);
    assert!(out.starts_with("xtask: git ls-files --cached --others --exclude-standard -- crates/a crates/b crates/c: fatal: not a git repository"), "{out}");
}

#[test]
fn the_checks_pass_on_a_clean_workspace() {
    let dir = workspace();
    for check in ["line-cap", "unsafe-table", "check-docs"] {
        assert_eq!(
            xtask(&dir, &[check], &[], ""),
            (0, format!("{check}: ok\n"))
        );
    }
}

#[test]
fn the_line_cap_lists_a_long_file() {
    let dir = workspace();
    dir.write("crates/b/src/long.rs", &"x\n".repeat(801));
    dir.write("crates/b/src/long_tests.rs", &"x\n".repeat(900));
    dir.write("crates/b/tests/long.rs", &"x\n".repeat(900));
    dir.write("crates/b/notes.txt", &"x\n".repeat(900));
    assert_eq!(
        xtask(&dir, &["line-cap"], &[], ""),
        (
            0,
            "line-cap: crates/b/src/long.rs: 801 lines, over 800\n".to_owned()
        )
    );
}

#[test]
fn the_unsafe_table_fails_unlisted_unsafe() {
    let dir = workspace();
    dir.write("crates/c/src/main.rs", "fn main() { unsafe {} }\n");
    let (code, out) = xtask(&dir, &["unsafe-table"], &[], "");
    assert_eq!(code, 1);
    assert_eq!(
        out,
        "unsafe-table: crates/c/src/main.rs: uses unsafe, but the table in docs/code-quality.md does not list it\n"
    );
}

#[test]
fn the_signal_check_fails_a_signal_outside_the_allowlist() {
    let dir = workspace();
    assert_eq!(
        xtask(&dir, &["signal-sites"], &[], ""),
        (0, "signal-sites: ok\n".to_owned())
    );
    // Built from parts so this file holds no signal pattern itself; the
    // file is an untracked test file, which the check still scans.
    let pattern = ["kill", "pg"].concat();
    dir.write(
        "crates/b/tests/evil.rs",
        &format!("// call {pattern}(1);\n"),
    );
    assert_eq!(
        xtask(&dir, &["signal-sites"], &[], ""),
        (0, "signal-sites: ok\n".to_owned())
    );
    dir.write("crates/b/tests/evil.rs", &format!("call {pattern}(1);\n"));
    let (code, out) = xtask(&dir, &["signal-sites"], &[], "");
    assert_eq!(code, 1);
    assert_eq!(
        out,
        format!("signal-sites: crates/b/tests/evil.rs:1: {pattern}\n")
    );
}

#[test]
fn the_signal_check_passes_a_signal_in_the_allowlist() {
    let dir = TempDir::new("xtask-signal-allowlist");
    dir.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/fakes\"]\nresolver = \"3\"\n",
    );
    dir.write(".gitignore", "target/\nCargo.lock\n");
    dir.write(
        "crates/fakes/Cargo.toml",
        "[package]\nname = \"fakes\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    );
    // Built from parts so this file holds no signal pattern itself.
    let pattern = ["kill", "pg"].concat();
    dir.write("crates/fakes/src/lib.rs", "//! fakes\n");
    dir.write(
        "crates/fakes/src/process_group.rs",
        &format!("call {pattern}(1);\n"),
    );
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "base"]);
    assert_eq!(
        xtask(&dir, &["signal-sites"], &[], ""),
        (0, "signal-sites: ok\n".to_owned())
    );
}

#[test]
fn the_visibility_check_fails_a_pub_crate_fn_used_only_in_its_own_module() {
    let dir = workspace();
    assert_eq!(
        xtask(&dir, &["check-docs"], &[], ""),
        (0, "check-docs: ok\n".to_owned())
    );
    assert_eq!(
        xtask(&dir, &["visibility"], &[], ""),
        (0, "visibility: ok\n".to_owned())
    );
    // The qualifier is built from parts so this file holds no declaration
    // the repo scan could trip on; only the fixture carries one.
    let vis = ["pub", "(crate)"].concat();
    let decl = format!("{vis} fn helper() -> u32 {{ 1 }}\n");
    dir.write(
        "crates/b/src/only.rs",
        &format!("//! only\n//! fixture\n{decl}"),
    );
    let expected_check_docs = format!(
        "check-docs: crates/b/src/only.rs:3: helper is {vis} but no other file in b names it\n"
    );
    let expected_visibility = format!(
        "visibility: crates/b/src/only.rs:3: helper is {vis} but no other file in b names it\n"
    );
    assert_eq!(
        xtask(&dir, &["check-docs"], &[], ""),
        (1, expected_check_docs.clone())
    );
    let standalone = xtask(&dir, &["visibility"], &[], "");
    assert_eq!(standalone, (1, expected_visibility));
    assert_eq!(
        standalone.1.replace("visibility: ", ""),
        expected_check_docs.replace("check-docs: ", "")
    );
    dir.write("crates/b/src/lib.rs", "//! b\nlet _ = helper();\n");
    assert_eq!(
        xtask(&dir, &["check-docs"], &[], ""),
        (0, "check-docs: ok\n".to_owned())
    );
    assert_eq!(
        xtask(&dir, &["visibility"], &[], ""),
        (0, "visibility: ok\n".to_owned())
    );
}

#[test]
fn the_visibility_baseline_skips_listed_sites_and_flags_stale_entries() {
    let dir = workspace();
    // The qualifier is built from parts so this file holds no declaration
    // the repo scan could trip on; only the fixture carries one.
    let vis = ["pub", "(crate)"].concat();
    let decl = format!("{vis} fn helper() -> u32 {{ 1 }}\n");
    dir.write(
        "crates/b/src/only.rs",
        &format!("//! only\n//! fixture\n{decl}"),
    );
    let flagged =
        format!("crates/b/src/only.rs:3: helper is {vis} but no other file in b names it\n");
    assert_eq!(
        xtask(&dir, &["visibility"], &[], ""),
        (1, format!("visibility: {flagged}"))
    );
    assert_eq!(
        xtask(&dir, &["check-docs"], &[], ""),
        (1, format!("check-docs: {flagged}"))
    );
    // A baseline listing the site passes both arms.
    dir.write(
        "xtask/src/visibility_baseline.txt",
        "crates/b/src/only.rs:helper\n",
    );
    assert_eq!(
        xtask(&dir, &["visibility"], &[], ""),
        (0, "visibility: ok\n".to_owned())
    );
    assert_eq!(
        xtask(&dir, &["check-docs"], &[], ""),
        (0, "check-docs: ok\n".to_owned())
    );
    // Naming the site elsewhere turns its baseline line stale on both arms.
    dir.write("crates/b/src/lib.rs", "//! b\nfn run() { helper(); }\n");
    let stale =
        "crates/b/src/only.rs:helper is in the visibility baseline but matches no flagged site\n";
    assert_eq!(
        xtask(&dir, &["visibility"], &[], ""),
        (1, format!("visibility: {stale}"))
    );
    assert_eq!(
        xtask(&dir, &["check-docs"], &[], ""),
        (1, format!("check-docs: {stale}"))
    );
}

#[test]
fn the_must_succeed_check_passes_a_clean_workspace_and_fails_a_short_bound() {
    let dir = workspace();
    assert_eq!(
        xtask(&dir, &["must-succeed"], &[], ""),
        (0, "must-succeed: ok\n".to_owned())
    );
    dir.write(
        "crates/b/tests/slow.rs",
        "fn wait() { fakes::Deadline::after(Duration::from_secs(5)); }\n",
    );
    let (code, out) = xtask(&dir, &["must-succeed"], &[], "");
    assert_eq!(code, 1);
    assert_eq!(
        out,
        "must-succeed: crates/b/tests/slow.rs:1: Deadline::after(Duration::from_secs(5)) is below MUST_SUCCEED_WITHIN (10 s)\n"
    );
}

#[test]
fn the_dependency_list_fails_an_unlisted_crate() {
    let dir = workspace();
    assert_eq!(
        xtask(&dir, &["dependency-list"], &[], ""),
        (0, "dependency-list: ok\n".to_owned())
    );
    dir.write("crates/a/Cargo.toml", "[package]\nname = \"a\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\noutside = { path = \"../../outside\" }\n");
    assert_eq!(
        xtask(&dir, &["dependency-list"], &[], ""),
        (
            1,
            "dependency-list: a depends on outside, which docs/dependencies.md does not list\n"
                .to_owned()
        )
    );
}

#[test]
fn the_isolation_checks_fail_a_crate_that_links_an_isolated_crate() {
    let dir = workspace();
    assert_eq!(
        xtask(&dir, &["image-isolation"], &[], ""),
        (
            0,
            "image-isolation: no crate but picture and main links image code\n".to_owned()
        )
    );
    assert_eq!(
        xtask(&dir, &["tui-isolation"], &[], ""),
        (
            0,
            "tui-isolation: no crate but tui and main links ratatui or crossterm\n".to_owned()
        )
    );
    // `outside` renamed `ratatui`: `a` links it, and so `b` and `c` do.
    dir.write(
        "outside/Cargo.toml",
        "[package]\nname = \"ratatui\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    );
    dir.write("crates/a/Cargo.toml", "[package]\nname = \"a\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\nratatui = { path = \"../../outside\" }\n");
    let why = "its normal dependency tree holds ratatui; only the terminal links terminal UI code";
    assert_eq!(
        xtask(&dir, &["tui-isolation"], &[], ""),
        (
            1,
            format!("tui-isolation: a: {why}\ntui-isolation: b: {why}\ntui-isolation: c: {why}\n")
        )
    );
}

fn crate_edges_workspace() -> TempDir {
    let dir = workspace();
    dir.write("docs/architecture.md", "## The call rules\n");
    dir
}

#[test]
fn crate_edges_cli_reports_each_unlisted_normal_edge() {
    let dir = crate_edges_workspace();
    let (code, out) = xtask(&dir, &["crate-edges"], &[], "");
    assert_eq!(code, 1, "{out}");
    let edges: Vec<&str> = out.lines().filter(|line| line.contains('→')).collect();
    assert_eq!(
        edges,
        [
            "crate-edges: b → a: docs/architecture.md, \"The call rules\", has no sentence for b",
            "crate-edges: c → a: docs/architecture.md, \"The call rules\", has no sentence for c",
        ]
    );
}

#[test]
fn crate_edges_cli_filters_dev_build_and_nonmember_edges_but_keeps_target_normal() {
    let dir = crate_edges_workspace();
    dir.write(
        "crates/b/Cargo.toml",
        "[package]\nname = \"b\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dev-dependencies]\na = { path = \"../a\" }\nc = { path = \"../c\" }\n\n[build-dependencies]\nc = { path = \"../c\" }\n\n[target.'cfg(unix)'.dependencies]\nrenamed_a = { package = \"a\", path = \"../a\" }\n",
    );
    dir.write(
        "crates/c/Cargo.toml",
        "[package]\nname = \"c\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\noutside = { path = \"../../outside\" }\n\n[dev-dependencies]\na = { path = \"../a\" }\n\n[build-dependencies]\na = { path = \"../a\" }\n",
    );
    let (code, out) = xtask(&dir, &["crate-edges"], &[], "");
    assert_eq!(code, 1, "{out}");
    let edges: Vec<&str> = out.lines().filter(|line| line.contains('→')).collect();
    assert_eq!(
        edges,
        ["crate-edges: b → a: docs/architecture.md, \"The call rules\", has no sentence for b"]
    );
}

#[test]
fn crate_edges_cli_rejects_a_changed_architecture_quote() {
    let dir = crate_edges_workspace();
    dir.write(
        "docs/architecture.md",
        "## The call rules\n`support` depends on nothing.\n",
    );
    let (code, out) = xtask(&dir, &["crate-edges"], &[], "");
    assert_ne!(code, 0, "{out}");
    assert!(
        out.contains("table quote not in docs/architecture.md"),
        "{out}"
    );
}

#[test]
fn crate_edges_cli_requires_architecture_doc() {
    let dir = workspace();
    let (code, out) = xtask(&dir, &["crate-edges"], &[], "");
    assert_eq!(code, 2);
    assert!(out.starts_with("xtask: docs/architecture.md: "), "{out}");
}

#[test]
fn the_docs_check_fails_a_broken_link() {
    let dir = workspace();
    dir.write("README.md", "[x][y]\n\n[y]: docs/missing.md\n");
    assert_eq!(
        xtask(&dir, &["check-docs"], &[], ""),
        (
            1,
            "check-docs: README.md:3: link to docs/missing.md: no such file\n".to_owned()
        )
    );
}

#[test]
fn the_printed_table_round_trips_odd_names() {
    let dir = workspace();
    let q = '"';
    let doc = "docs/code-quality.md";
    dir.write(
        "crates/tab\tname.rs",
        &format!("// {doc},\n// {q}Missing heading here{q}\n"),
    );
    let (code, out) = xtask(&dir, &["doc-citations", "--print"], &[], "");
    assert_eq!(code, 0, "{out}");
    let mut lines = out.lines();
    let first = lines.next().unwrap_or("");
    let second = lines.next().unwrap_or("");
    assert!(first.starts_with('#'), "{out}");
    assert!(second.starts_with('#'), "{out}");
    let mut entries = 0;
    for line in lines {
        assert_eq!(line.split('\t').count(), 3, "{line}");
        entries += 1;
    }
    assert_eq!(entries, 1);
    assert!(out.contains("\\t"), "{out}");
    assert!(out.contains("\\n"), "{out}");
    dir.write("xtask/doc-citations.allow", &out);
    assert_eq!(
        xtask(&dir, &["check-docs"], &[], ""),
        (0, "check-docs: ok\n".to_owned())
    );
}

#[test]
fn the_docs_check_fails_a_line_number_cite_in_code() {
    let dir = workspace();
    let doc = "docs/x.md";
    dir.write("crates/b/src/cite.rs", &format!("// {doc}:{}\n", 7));
    dir.write("docs/x.md", "# X\n\n## Y\nt\nt\nt\nt\nt\nt\nt\n");
    assert_eq!(
        xtask(&dir, &["check-docs"], &[], ""),
        (
            1,
            format!(
                "check-docs: crates/b/src/cite.rs:1: unlisted cite \"{doc}:7\": wrap the path in backticks\n"
            )
        )
    );
    dir.write(
        "xtask/doc-citations.allow",
        &format!("crates/b/src/cite.rs\t1\t{doc}:7\n"),
    );
    assert_eq!(
        xtask(&dir, &["check-docs"], &[], ""),
        (0, "check-docs: ok\n".to_owned())
    );
    dir.write(
        "xtask/doc-citations.allow",
        &format!("crates/b/src/cite.rs\t2\t{doc}:7\n"),
    );
    assert_eq!(
        xtask(&dir, &["check-docs"], &[], ""),
        (
            1,
            format!(
                "check-docs: xtask/doc-citations.allow:1: stale: crates/b/src/cite.rs: \"{doc}:7\" allowed 2, found 1: lower or delete the entry\n"
            )
        )
    );
}

#[test]
fn doc_citations_print_lists_the_table() {
    let dir = workspace();
    let doc = "docs/x.md";
    dir.write("crates/b/src/cite.rs", &format!("// {doc}:{}\n", 7));
    dir.write("docs/x.md", "# X\n\n## Y\nt\nt\nt\nt\nt\nt\nt\n");
    dir.write("xtask/doc-citations.allow", "bad table\n");
    let header = "# Code citations still allowed a line number, a missing heading, or a doc path not in backticks.\n# Printed by `cargo xtask doc-citations --print`; check-docs fails what this file does not list.\n";
    assert_eq!(
        xtask(&dir, &["doc-citations", "--print"], &[], ""),
        (0, format!("{header}crates/b/src/cite.rs\t1\t{doc}:7\n"))
    );
    assert_eq!(
        xtask(&dir, &["doc-citations"], &[], ""),
        (
            2,
            "xtask: usage: cargo xtask doc-citations --print\n".to_owned()
        )
    );
}

#[test]
fn a_check_without_its_doc_is_an_error() {
    let dir = workspace();
    std::fs::remove_file(dir.path().join("docs/code-quality.md")).unwrap();
    assert_eq!(xtask(&dir, &["unsafe-table"], &[], "").0, 2);
}

// `docs/performance.md`, "When a budget is exceeded": no exact backstop
// report means no release-time ceiling change.
#[test]
fn release_lower_cli_leaves_the_document_unchanged_without_a_report() {
    let dir = TempDir::new("xtask-release-lower-no-report");
    let document = include_str!("../../../docs/performance.md");
    dir.write("performance.md", document);

    let (code, out) = xtask(
        &dir,
        &[
            "release-lower",
            "--commit",
            "release-sha",
            "--doc",
            "performance.md",
            "--output",
            "out.md",
        ],
        &[],
        "",
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("no backstop report for release commit release-sha"));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("out.md")).unwrap(),
        document
    );
}

#[test]
fn release_lower_cli_treats_a_missing_report_file_as_no_evidence() {
    let dir = TempDir::new("xtask-release-lower-missing-report-file");
    let document = include_str!("../../../docs/performance.md");
    dir.write("performance.md", document);

    let (code, out) = xtask(
        &dir,
        &[
            "release-lower",
            "--commit",
            "release-sha",
            "--doc",
            "performance.md",
            "--report",
            "report/head.json",
            "--output",
            "out.md",
        ],
        &[],
        "",
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("no backstop report for release commit release-sha"));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("out.md")).unwrap(),
        document
    );
}

#[test]
fn release_lower_cli_reports_errors_reading_the_report_file() {
    let dir = TempDir::new("xtask-release-lower-unreadable-report");
    dir.write(
        "performance.md",
        include_str!("../../../docs/performance.md"),
    );
    std::fs::create_dir(dir.path().join("report")).unwrap();

    let (code, out) = xtask(
        &dir,
        &[
            "release-lower",
            "--commit",
            "release-sha",
            "--doc",
            "performance.md",
            "--report",
            "report",
            "--output",
            "out.md",
        ],
        &[],
        "",
    );
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("report:"), "{out}");
}

#[test]
fn release_lower_cli_reports_errors_reading_the_commit_sidecar() {
    let dir = TempDir::new("xtask-release-lower-unreadable-sidecar");
    dir.write(
        "performance.md",
        include_str!("../../../docs/performance.md"),
    );
    dir.write("report/head.json", "{}");
    std::fs::create_dir(dir.path().join("report/commit")).unwrap();

    let (code, out) = xtask(
        &dir,
        &[
            "release-lower",
            "--commit",
            "release-sha",
            "--doc",
            "performance.md",
            "--report",
            "report/head.json",
            "--output",
            "out.md",
        ],
        &[],
        "",
    );
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("report/commit:"), "{out}");
}

// `docs/performance.md`, "When a budget is exceeded": the report must
// identify the backstop run at the exact release commit.
#[test]
fn release_lower_cli_requires_the_adjacent_commit_sidecar_for_evidence() {
    let dir = TempDir::new("xtask-release-lower-no-sidecar");
    let document = include_str!("../../../docs/performance.md");
    dir.write("performance.md", document);
    dir.write("report/head.json", "{}");

    let (code, out) = xtask(
        &dir,
        &[
            "release-lower",
            "--commit",
            "release-sha",
            "--doc",
            "performance.md",
            "--report",
            "report/head.json",
            "--output",
            "out.md",
        ],
        &[],
        "",
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("no backstop report for release commit release-sha"));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("out.md")).unwrap(),
        document
    );
}

// `docs/performance.md`, "When a budget is exceeded": a report for another
// commit cannot lower the release's ceilings.
#[test]
fn release_lower_cli_ignores_a_report_for_another_commit() {
    let dir = TempDir::new("xtask-release-lower-mismatched-commit");
    let document = include_str!("../../../docs/performance.md");
    dir.write("performance.md", document);
    dir.write("report/head.json", "{}");
    dir.write("report/commit", "different-sha\n");

    let (code, out) = xtask(
        &dir,
        &[
            "release-lower",
            "--commit",
            "release-sha",
            "--doc",
            "performance.md",
            "--report",
            "report/head.json",
            "--output",
            "out.md",
        ],
        &[],
        "",
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("not release commit release-sha"));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("out.md")).unwrap(),
        document
    );
}

#[test]
fn docs_only_reports_whether_the_files_are_docs() {
    let dir = TempDir::new("xtask-docs-only");
    assert_eq!(
        xtask(&dir, &["docs-only", "docs/ci.md", "GLOSSARY.md"], &[], ""),
        (0, "docs-only: yes\n".to_owned())
    );
    assert_eq!(
        xtask(
            &dir,
            &["docs-only", "docs/ci.md", "crates/a/src/lib.rs"],
            &[],
            ""
        ),
        (1, "docs-only: no\n".to_owned())
    );
    assert_eq!(
        xtask(&dir, &["docs-only"], &[], ""),
        (1, "docs-only: no\n".to_owned())
    );
}

#[test]
fn ci_needs_passes_fails_and_errors() {
    const WORKFLOW: &str = "name: CI\non: push\njobs:\n  select:\n    runs-on: ubuntu-24.04\n  lint:\n    runs-on: ubuntu-24.04\n  bug_red_linux:\n    runs-on: ubuntu-24.04\n  bug_red_macos:\n    runs-on: macos-26\n  bug_red:\n    needs: [bug_red_linux, bug_red_macos]\n    runs-on: ubuntu-24.04\n  bench_comment:\n    runs-on: ubuntu-24.04\n  cache_prune:\n    runs-on: ubuntu-24.04\n  flake_decide:\n    runs-on: ubuntu-24.04\n  flake_report:\n    runs-on: ubuntu-24.04\n  journey:\n    runs-on: ubuntu-24.04\n  journey_report:\n    runs-on: ubuntu-24.04\n  stress:\n    runs-on: ubuntu-24.04\n  ci:\n    needs: [select, lint, stress, bug_red]\n    runs-on: ubuntu-24.04\n";
    const DOC: &str = "# CI\n\n## The merge gate\n\nEvery job but the verdict job is in its needs, except the jobs that report without gating it directly: `bench_comment`, `cache_prune`, `flake_decide`, `flake_report`, `bug_red_linux`, `bug_red_macos`, `journey`, `journey_report`. Done.\n";
    const FAILURE: &str = "ci-needs: .github/workflows/ci.yml: job lint is not in the ci job's needs, so CI passes without it; add it to needs, or, if it reports without gating the verdict directly, add it to REPORT_JOBS in xtask/src/ci_needs.rs and to docs/ci.md, \"The merge gate\"\n";
    let dir = workspace();
    dir.write(".github/workflows/ci.yml", WORKFLOW);
    dir.write("docs/ci.md", DOC);
    assert_eq!(
        xtask(&dir, &["ci-needs"], &[], ""),
        (
            0,
            "ci-needs: every job but ci and the report jobs is in the ci job's needs\n".to_owned()
        )
    );
    dir.write(
        ".github/workflows/ci.yml",
        &WORKFLOW.replace(
            "needs: [select, lint, stress, bug_red]",
            "needs: [select, stress, bug_red]",
        ),
    );
    assert_eq!(xtask(&dir, &["ci-needs"], &[], ""), (1, FAILURE.to_owned()));
    std::fs::remove_file(dir.path().join("docs/ci.md")).unwrap();
    let (code, out) = xtask(&dir, &["ci-needs"], &[], "");
    assert_eq!(code, 2);
    assert!(out.contains("docs/ci.md"), "{out}");
}

#[test]
fn flake_report_prints_one_json_line_per_unmatched_title() {
    let dir = TempDir::new("xtask-flake-report");
    const INPUT: &str = "{\"flakes\": [{\"title\": \"Flaky tests: a\"}, {\"title\": \"Flaky tests: b\"}, {\"title\": \"Flaky tests: a\"}], \"open\": {\"ok\": true, \"issues\": [{\"number\": 7, \"title\": \"Flaky tests: b\"}]}, \"closed\": {\"ok\": true, \"issues\": [{\"number\": 9, \"title\": \"Flaky tests: a\", \"closed_at\": \"2026-10-24T11:00:00Z\"}]}, \"events\": {\"9\": {\"ok\": true, \"events\": [{\"event\": \"closed\", \"id\": 1, \"commit_id\": null, \"created_at\": \"2026-10-24T11:00:00Z\"}]}}, \"comments\": {\"9\": {\"ok\": true, \"comments\": []}}, \"ancestry\": {}}";
    assert_eq!(
        xtask(&dir, &["flake-report"], &[], INPUT),
        (
            0,
            "{\"action\":\"reopen\",\"issue\":9,\"title\":\"Flaky tests: a\"}\n".to_owned()
        )
    );
    assert_eq!(xtask(&dir, &["flake-report"], &[], "{}").0, 2);
}

#[test]
fn flake_report_tested_commit_reopens_when_the_latest_fix_is_an_ancestor() {
    // The real `git merge-base --is-ancestor` probe: the fix commit is an
    // ancestor of the tested commit, so the decision reopens. Without the
    // existence check the probe answers unknown instead.
    let dir = TempDir::new("xtask-flake-report-ancestry");
    git(&dir, &["init", "-q", "-b", "main"]);
    dir.write("fix.txt", "the fix\n");
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "fix"]);
    let fix = common::git(&dir, &["rev-parse", "HEAD"]);
    let input = format!(
        "{{\"flakes\": [{{\"title\": \"Flaky tests: a\"}}], \"open\": {{\"ok\": true, \"issues\": []}}, \"closed\": {{\"ok\": true, \"issues\": [{{\"number\": 9, \"title\": \"Flaky tests: a\", \"closed_at\": \"2026-10-24T11:00:00Z\"}}]}}, \"events\": {{\"9\": {{\"ok\": true, \"events\": [{{\"event\": \"closed\", \"id\": 1, \"commit_id\": \"{fix}\", \"created_at\": \"2026-10-24T11:00:00Z\"}}]}}}}}}"
    );
    assert_eq!(
        xtask(
            &dir,
            &["flake-report", "--tested-commit", &fix],
            &[],
            &input
        ),
        (
            0,
            "{\"action\":\"reopen\",\"issue\":9,\"title\":\"Flaky tests: a\"}\n".to_owned()
        )
    );
}

#[test]
fn flake_report_tested_commit_is_unknown_when_the_fix_object_is_missing() {
    // `git cat-file` fails for an object the checkout lacks, so the probe
    // answers unknown. A probe stuck at a boolean decides instead.
    let dir = TempDir::new("xtask-flake-report-missing-fix");
    git(&dir, &["init", "-q", "-b", "main"]);
    dir.write("fix.txt", "the fix\n");
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "fix"]);
    let tested = common::git(&dir, &["rev-parse", "HEAD"]);
    let missing = "0123456789012345678901234567890123456789";
    let input = format!(
        "{{\"flakes\": [{{\"title\": \"Flaky tests: a\"}}], \"open\": {{\"ok\": true, \"issues\": []}}, \"closed\": {{\"ok\": true, \"issues\": [{{\"number\": 9, \"title\": \"Flaky tests: a\", \"closed_at\": \"2026-10-24T11:00:00Z\"}}]}}, \"events\": {{\"9\": {{\"ok\": true, \"events\": [{{\"event\": \"closed\", \"id\": 1, \"commit_id\": \"{missing}\", \"created_at\": \"2026-10-24T11:00:00Z\"}}]}}}}}}"
    );
    assert_eq!(
        xtask(
            &dir,
            &["flake-report", "--tested-commit", &tested],
            &[],
            &input
        ),
        (
            0,
            "{\"action\":\"unknown\",\"issue\":9,\"source\":\"ancestry\",\"title\":\"Flaky tests: a\"}\n"
                .to_owned()
        )
    );
}

#[test]
fn flake_report_comment_fix_counts_only_when_it_is_on_main() {
    // The real Git probes over a null-commit close: the bot comment's
    // commit is checked against main's head before the tested commit.
    let dir = TempDir::new("xtask-flake-report-comment-fix");
    let commit = |file: &str| {
        dir.write(file, file);
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", file]);
        common::git(&dir, &["rev-parse", "HEAD"])
    };
    git(&dir, &["init", "-q", "-b", "main"]);
    let before = commit("before.txt");
    let on_main = commit("fix.txt");
    git(&dir, &["checkout", "-q", "-b", "side", &before]);
    let off_main = commit("side.txt");
    let missing = "0123456789012345678901234567890123456789".to_owned();

    let decide = |fix: &str, tested: &str, main: &str| {
        let input = format!(
            "{{\"flakes\": [{{\"title\": \"Flaky tests: a\"}}], \"open\": {{\"ok\": true, \"issues\": []}}, \"closed\": {{\"ok\": true, \"issues\": [{{\"number\": 9, \"title\": \"Flaky tests: a\", \"closed_at\": \"2026-10-24T11:00:00Z\"}}]}}, \"events\": {{\"9\": {{\"ok\": true, \"events\": [{{\"event\": \"closed\", \"id\": 1, \"commit_id\": null, \"created_at\": \"2026-10-24T11:00:00Z\"}}]}}}}, \"comments\": {{\"9\": {{\"ok\": true, \"comments\": [{{\"id\": 1, \"user\": {{\"login\": \"switchyard-agents[bot]\"}}, \"body\": \"Resolved by #12, merged as {fix}.\", \"created_at\": \"2026-10-24T11:00:00Z\"}}]}}}}}}"
        );
        xtask(
            &dir,
            &[
                "flake-report",
                "--tested-commit",
                tested,
                "--main-ref",
                main,
            ],
            &[],
            &input,
        )
    };
    let unknown = (
        0,
        "{\"action\":\"unknown\",\"issue\":9,\"source\":\"ancestry\",\"title\":\"Flaky tests: a\"}\n"
            .to_owned(),
    );
    assert_eq!(decide(&missing, &before, "main"), unknown);
    assert_eq!(decide(&off_main, &before, "main"), unknown);
    assert_eq!(decide(&off_main, &off_main, "main"), unknown);
    // Main's head can't be read. Git's own complaint follows the decision
    // in the captured output.
    let (code, out) = decide(&on_main, &on_main, "no-such-ref");
    assert_eq!(code, unknown.0);
    assert!(out.starts_with(&unknown.1), "{out}");
    assert_eq!(
        decide(&on_main, &before, "main"),
        (
            0,
            "{\"action\":\"stale\",\"issue\":9,\"title\":\"Flaky tests: a\"}\n".to_owned()
        )
    );
}

#[test]
fn flake_report_events_prints_only_numbers_needing_event_fetches() {
    let dir = TempDir::new("xtask-flake-report-events");
    const INPUT: &str = "{\"flakes\": [{\"title\": \"Flaky tests: a\"}, {\"title\": \"Flaky tests: b\"}], \"open\": {\"ok\": true, \"issues\": [{\"number\": 7, \"title\": \"Flaky tests: b\"}]}, \"closed\": {\"ok\": true, \"issues\": [{\"number\": 9, \"title\": \"Flaky tests: a\", \"closed_at\": \"2026-10-24T11:00:00Z\"}]}}";
    assert_eq!(
        xtask(&dir, &["flake-report-events"], &[], INPUT),
        (0, "9\n".to_owned())
    );
    assert_eq!(xtask(&dir, &["flake-report-events"], &[], "{}").0, 2);
}

#[test]
fn flake_classify_prints_one_record_per_unique_title() {
    // A repeated title is written once, from its first occurrence; a
    // line with no TAB has an empty detail and no failing file.
    let dir = TempDir::new("xtask-flake-classify");
    dir.write(
        "flaky/flaky-tests-linux.txt",
        "main::a\tthread a panicked at crates/a.rs:10\nmain::a\tthread a panicked at crates/a.rs:10\n",
    );
    dir.write("flaky/flaky-tests-arm.txt", "main::b\n");
    let flaky = dir.path().join("flaky");
    let (code, out) = xtask(
        &dir,
        &[
            "flake-classify",
            "--flaky-dir",
            flaky.to_str().unwrap(),
            "--event",
            "push",
            "--tested-commit",
            "1111111111111111111111111111111111111111",
        ],
        &[],
        "",
    );
    assert_eq!(code, 0, "{out}");
    let records: Vec<serde_json::Value> = out
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    // Records are matched by title: their order is not part of this
    // test's contract. The count holds `docs/testing/running.md`, "Flaky
    // tests": "Within one report job a file's title files or comments once;
    // a repeat is skipped".
    assert_eq!(records.len(), 2, "{out}");
    let by_title = |title: &str| {
        records
            .iter()
            .find(|record| record["title"] == title)
            .unwrap_or_else(|| panic!("no record titled {title}: {out}"))
    };
    let b = by_title("Flaky tests: main::b");
    assert_eq!(b["action"], "lookup");
    assert_eq!(b["runner"], "arm");
    assert_eq!(b["detail"], "");
    assert!(b.get("failing").is_none(), "{out}");
    let a = by_title("Flaky tests: main::a");
    assert_eq!(a["action"], "lookup");
    assert_eq!(a["failing"], "crates/a.rs");
    assert_eq!(a["runner"], "linux");
    assert_eq!(
        a["tested"],
        "tested 1111111111111111111111111111111111111111"
    );
}

#[test]
fn flake_classify_files_two_tests_of_one_binary_once() {
    // Two tests of one binary across two lists: file-name byte order reads
    // the arm list first, so one record carries the arm occurrence.
    let dir = TempDir::new("xtask-flake-classify-one-binary");
    dir.write(
        "flaky/flaky-tests-linux.txt",
        "main::a second\tthread second panicked at crates/a.rs:10\n",
    );
    dir.write(
        "flaky/flaky-tests-arm.txt",
        "main::a first\tthread first panicked at crates/a.rs:10\n",
    );
    let flaky = dir.path().join("flaky");
    let (code, out) = xtask(
        &dir,
        &[
            "flake-classify",
            "--flaky-dir",
            flaky.to_str().unwrap(),
            "--event",
            "push",
            "--tested-commit",
            "1111111111111111111111111111111111111111",
        ],
        &[],
        "",
    );
    assert_eq!(code, 0, "{out}");
    let records: Vec<serde_json::Value> = out
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    // `docs/testing/running.md`, "Flaky tests": "Within one report job a file's
    // title files or comments once; a repeat is skipped".
    // `docs/testing/running.md`, "Flaky tests": "a repeated title takes its
    // runner and detail from its first occurrence in file-name byte order".
    assert_eq!(records.len(), 1, "{out}");
    assert_eq!(records[0]["title"], "Flaky tests: main::a", "{out}");
    assert_eq!(records[0]["name"], "main::a first", "{out}");
    assert_eq!(records[0]["runner"], "arm", "{out}");
    assert_eq!(
        records[0]["detail"], "thread first panicked at crates/a.rs:10",
        "{out}"
    );
}

#[test]
fn flake_classify_keys_main_modules_by_file() {
    // An area binary yields one record per test-module file, while a
    // root-level test in one falls back to its binary title and a
    // single-file integration binary keeps its title. The arm-list
    // occurrence contributes the reload-module record.
    let dir = TempDir::new("xtask-flake-classify-main-key");
    dir.write(
        "flaky/flaky-tests-linux.txt",
        "main::extension_host reviewer_setup::the_setup_saves\tthread the_setup_saves panicked at crates/main/tests/reviewer_setup.rs:10\nmain::extension_host root_level_test\tthread root_level_test panicked at crates/main/tests/main.rs:5\nmain::hub_service helper_tests::case\tthread case panicked at crates/main/tests/hub_service.rs:7\n",
    );
    dir.write(
        "flaky/flaky-tests-arm.txt",
        "main::session_turns reload_tests::some_test\tthread some_test panicked at crates/main/tests/reload_tests.rs:3\n",
    );
    let flaky = dir.path().join("flaky");
    let (code, out) = xtask(
        &dir,
        &[
            "flake-classify",
            "--flaky-dir",
            flaky.to_str().unwrap(),
            "--event",
            "push",
            "--tested-commit",
            "1111111111111111111111111111111111111111",
        ],
        &[],
        "",
    );
    assert_eq!(code, 0, "{out}");
    let records: Vec<serde_json::Value> = out
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    // `docs/testing/running.md`, "Flaky tests": "Within one report job a file's
    // title files or comments once; a repeat is skipped".
    // `docs/ci.md`, "On every pull request that changes code": "writes one
    // classification line per unique title": two modules give two titles plus
    // the root fallback and integration titles.
    // `docs/testing/running.md`, "Flaky tests": "an area binary names its first
    // test-module segment, the file".
    assert_eq!(records.len(), 4, "{out}");
    let by_title = |title: &str| {
        records
            .iter()
            .find(|record| record["title"] == title)
            .unwrap_or_else(|| panic!("no record titled {title}: {out}"))
    };
    let reviewer = by_title("Flaky tests: main::reviewer_setup");
    assert_eq!(reviewer["action"], "lookup");
    assert_eq!(reviewer["runner"], "linux");
    assert_eq!(
        reviewer["name"],
        "main::extension_host reviewer_setup::the_setup_saves"
    );
    assert_eq!(
        reviewer["detail"],
        "thread the_setup_saves panicked at crates/main/tests/reviewer_setup.rs:10"
    );
    assert_eq!(
        reviewer["tested"],
        "tested 1111111111111111111111111111111111111111"
    );
    let reload = by_title("Flaky tests: main::reload_tests");
    assert_eq!(reload["action"], "lookup");
    assert_eq!(reload["runner"], "arm");
    let fallback = by_title("Flaky tests: main::extension_host");
    assert_eq!(fallback["action"], "lookup");
    assert_eq!(fallback["name"], "main::extension_host root_level_test");
    assert_eq!(fallback["runner"], "linux");
    let integration = by_title("Flaky tests: main::hub_service");
    assert_eq!(integration["action"], "lookup");
    assert_eq!(integration["name"], "main::hub_service helper_tests::case");
    assert_eq!(integration["runner"], "linux");
}

#[test]
fn flake_classify_absent_compare_files_are_an_empty_list() {
    // No --compare-files flag: a pull request run with the file only in
    // the PR list is PR-owned, never stale.
    let dir = TempDir::new("xtask-flake-classify-no-compare");
    dir.write(
        "flaky/flaky-tests-linux.txt",
        "main::a\tthread a panicked at crates/a.rs:10\n",
    );
    dir.write("pr.txt", "crates/a.rs\n");
    let flaky = dir.path().join("flaky");
    let pr = dir.path().join("pr.txt");
    let (code, out) = xtask(
        &dir,
        &[
            "flake-classify",
            "--flaky-dir",
            flaky.to_str().unwrap(),
            "--event",
            "pull_request",
            "--tested-commit",
            "1111111111111111111111111111111111111111",
            "--base",
            "2222222222222222222222222222222222222222",
            "--head",
            "3333333333333333333333333333333333333333",
            "--pr-files",
            pr.to_str().unwrap(),
        ],
        &[],
        "",
    );
    assert_eq!(code, 0, "{out}");
    let record: serde_json::Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
    assert_eq!(record["action"], "pr-owned");
}

#[test]
fn flake_classify_skips_directories_named_like_lists() {
    // A directory named flaky-tests-d.txt holds no list: only the real
    // file is read.
    let dir = TempDir::new("xtask-flake-classify-dir");
    dir.write(
        "flaky/flaky-tests-linux.txt",
        "main::a\tthread a panicked at crates/a.rs:10\n",
    );
    std::fs::create_dir_all(dir.path().join("flaky/flaky-tests-d.txt")).unwrap();
    let flaky = dir.path().join("flaky");
    let (code, out) = xtask(
        &dir,
        &[
            "flake-classify",
            "--flaky-dir",
            flaky.to_str().unwrap(),
            "--event",
            "push",
            "--tested-commit",
            "1111111111111111111111111111111111111111",
        ],
        &[],
        "",
    );
    assert_eq!(code, 0, "{out}");
    for line in out.lines() {
        let record: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(record["title"], "Flaky tests: main::a", "{out}");
        assert_eq!(record["runner"], "linux", "{out}");
    }
    assert!(out.contains("Flaky tests: main::a"), "{out}");
}

#[test]
fn flake_classify_missing_flags_and_unreadable_files_are_errors() {
    let dir = TempDir::new("xtask-flake-classify-errors");
    dir.write("flaky/flaky-tests-linux.txt", "main::a\n");
    let flaky = dir.path().join("flaky");
    let missing = dir.path().join("missing.txt");
    // A missing --flaky-dir exits 2.
    assert_eq!(
        xtask(&dir, &["flake-classify", "--event", "push"], &[], "").0,
        2
    );
    // An unreadable --flaky-dir exits 2.
    assert_eq!(
        xtask(
            &dir,
            &[
                "flake-classify",
                "--flaky-dir",
                missing.to_str().unwrap(),
                "--event",
                "push",
                "--tested-commit",
                "1111111111111111111111111111111111111111",
            ],
            &[],
            "",
        )
        .0,
        2
    );
    // A missing --event exits 2.
    assert_eq!(
        xtask(
            &dir,
            &[
                "flake-classify",
                "--flaky-dir",
                flaky.to_str().unwrap(),
                "--tested-commit",
                "1111111111111111111111111111111111111111",
            ],
            &[],
            "",
        )
        .0,
        2
    );
    // An unreadable --pr-files exits 2.
    assert_eq!(
        xtask(
            &dir,
            &[
                "flake-classify",
                "--flaky-dir",
                flaky.to_str().unwrap(),
                "--event",
                "push",
                "--tested-commit",
                "1111111111111111111111111111111111111111",
                "--pr-files",
                missing.to_str().unwrap(),
            ],
            &[],
            "",
        )
        .0,
        2
    );
}

#[test]
fn journey_streak_cli_dispatches_input_output() {
    let dir = TempDir::new("journey-streak-cli");
    let input = r#"[{"databaseId":2,"event":"push","headBranch":"main","conclusion":"failure"}]"#;
    let (code, output) = xtask(&dir, &["journey-streak", "select"], &[], input);
    assert_eq!(code, 0);
    assert_eq!(output.trim(), "2");

    let current = dir.path().join("current.txt");
    let runs = dir.path().join("runs.json");
    let history = dir.path().join("history");
    let prior = history.join("1");
    std::fs::create_dir_all(&prior).unwrap();
    std::fs::write(&current, "qa\n").unwrap();
    std::fs::write(&runs, r#"[{"databaseId":2,"headSha":"0123456789abcdef0123456789abcdef01234567","event":"push","headBranch":"main","conclusion":"failure"},{"databaseId":1,"headSha":"abcdef0123456789abcdef0123456789abcdef01","event":"push","headBranch":"main","conclusion":"failure"}]"#).unwrap();
    std::fs::write(
        prior.join("view.json"),
        r#"{"jobs":[{"name":"Journey suite on the release binary","conclusion":"failure"}]}"#,
    )
    .unwrap();
    std::fs::write(prior.join("journey-failures.txt"), "qa\n").unwrap();
    let output_path = dir.path().join("streaks.json");
    let (code, output) = xtask(
        &dir,
        &[
            "journey-streak",
            "compute",
            "--current-id",
            "2",
            "--current-sha",
            "0123456789abcdef0123456789abcdef01234567",
            "--failures",
            current.to_str().unwrap(),
            "--runs",
            runs.to_str().unwrap(),
            "--history-dir",
            history.to_str().unwrap(),
            "--output",
            output_path.to_str().unwrap(),
        ],
        &[],
        "",
    );
    assert_eq!(code, 0, "{output}");
    assert_eq!(
        std::fs::read_to_string(&output_path).unwrap(),
        r#"{"qa":{"count":2,"first_sha":"abcdef0123456789abcdef0123456789abcdef01"}}"#
    );
    std::fs::write(&runs, "[]").unwrap();
    let current_only_output = dir.path().join("current-only.json");
    let (code, output) = xtask(
        &dir,
        &[
            "journey-streak",
            "compute",
            "--current-id",
            "2",
            "--current-sha",
            "0123456789abcdef0123456789abcdef01234567",
            "--failures",
            current.to_str().unwrap(),
            "--runs",
            runs.to_str().unwrap(),
            "--history-dir",
            history.to_str().unwrap(),
            "--output",
            current_only_output.to_str().unwrap(),
        ],
        &[],
        "",
    );
    assert_eq!(code, 0, "{output}");
    assert!(!current_only_output.exists());
}

#[test]
fn an_unknown_or_missing_command_is_an_error() {
    let dir = TempDir::new("xtask-unknown");
    assert_eq!(
        xtask(&dir, &["nope"], &[], ""),
        (2, "xtask: unknown command nope\n".to_owned())
    );
    assert_eq!(xtask(&dir, &[], &[], "").0, 2);
}

#[test]
fn kinds_ratchet_passes_at_both_caps_and_fails_above_them() {
    let dir = workspace();
    // Two literal sites on one line plus one direct-support site: both
    // occurrences on the shared line count.
    dir.write(
        "crates/a/src/lib.rs",
        "fn check() {\nassert_eq!(kinds(&a), A); assert_eq!(kinds(&b), B);\nassert_eq!(support::kinds(&c), C);\n}\n",
    );
    let (code, out) = xtask(
        &dir,
        &["kinds-ratchet", "--max", "2", "--support-max", "1"],
        &[],
        "",
    );
    assert_eq!((code, out.as_str()), (0, "kinds-ratchet: ok\n"));
    let (code, out) = xtask(
        &dir,
        &["kinds-ratchet", "--max", "1", "--support-max", "1"],
        &[],
        "",
    );
    assert_eq!(code, 1);
    assert!(
        out.contains("2 `assert_eq!(kinds(` occurrences") && out.contains("committed maximum 1"),
        "{out}"
    );
    let (code, out) = xtask(
        &dir,
        &["kinds-ratchet", "--max", "2", "--support-max", "0"],
        &[],
        "",
    );
    assert_eq!(code, 1);
    assert!(
        out.contains("1 `assert_eq!(support::kinds` occurrences")
            && out.contains("committed maximum 0"),
        "{out}"
    );
    // A missing flag is a usage error, proving argument parsing.
    assert_eq!(xtask(&dir, &["kinds-ratchet", "--max", "2"], &[], "").0, 2);
}

#[test]
fn census_ratchet_passes_at_the_maxima_and_fails_above_it() {
    let dir = workspace();
    // One site in a production file; the test file's site stays out of scope.
    dir.write("crates/a/src/lib.rs", "struct A { kind: String }\n");
    dir.write("crates/a/tests/t.rs", "struct A { kind: String }\n");
    let (code, table) = xtask(&dir, &["census-ratchet", "--print"], &[], "");
    assert_eq!((code, table.as_str()), (0, "crates/a/src/lib.rs 1\n"));
    let (code, out) = xtask(&dir, &["census-ratchet"], &[], table.as_str());
    assert_eq!((code, out.as_str()), (0, "census-ratchet: ok\n"));
    let (code, out) = xtask(&dir, &["census-ratchet"], &[], "crates/a/src/lib.rs 5\n");
    assert_eq!((code, out.as_str()), (0, "census-ratchet: ok\n"));
    // A file absent from the table holds none.
    let (code, out) = xtask(&dir, &["census-ratchet"], &[], "");
    assert_eq!(code, 1);
    assert!(
        out.contains("crates/a/src/lib.rs holds 1 string-typed closed-set sites (maximum 0)"),
        "{out}"
    );
}

#[test]
fn stale_wait_ratchet_fails_an_unlisted_site_and_passes_at_its_maximum() {
    // The ticket's acceptance ("The doc line, the shared helper and the
    // check, with a test that the check fails on a new `recv_reply`."): a
    // file missing from the stdin table fails, and one named at its count
    // passes. The fixture workspace holds a `main` member so the rule's
    // `crates/main/tests/` scope has a file to scan.
    let dir = TempDir::new("xtask-stale-wait");
    dir.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/main\"]\nresolver = \"3\"\n",
    );
    dir.write(".gitignore", "target/\nCargo.lock\n");
    dir.write(
        "crates/main/Cargo.toml",
        "[package]\nname = \"main\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    );
    dir.write("crates/main/src/lib.rs", "//! main\n");
    dir.write(
        "crates/main/tests/a.rs",
        "fn subscribe(client: &Socket, session: &str) {}\n",
    );
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "base"]);
    let (code, out) = xtask(&dir, &["stale-wait-ratchet"], &[], "");
    assert_eq!(code, 1);
    assert!(
        out.contains("crates/main/tests/a.rs") && out.contains("maximum 0"),
        "{out}"
    );
    let (code, out) = xtask(
        &dir,
        &["stale-wait-ratchet"],
        &[],
        "crates/main/tests/a.rs 1\n",
    );
    assert_eq!((code, out.as_str()), (0, "stale-wait-ratchet: ok\n"));
}

#[test]
fn verdict_excuses_a_test_linux_failure_with_no_new_breaks() {
    let dir = TempDir::new("xtask-verdict-new-breaks");
    dir.write(
        "head-failures.txt",
        "main::suite old\nmain::suite skipped\n",
    );
    dir.write("base-ids.txt", "main::suite old\nmain::suite skipped\n");
    dir.write("base-failed.txt", "main::suite old\n");
    dir.write("base-executed.txt", "main::suite old\n");
    let head = dir.path().join("head-failures.txt");
    let list = dir.path().join("base-ids.txt");
    let failed = dir.path().join("base-failed.txt");
    let executed = dir.path().join("base-executed.txt");
    let needs = r#"{"select":{"result":"success"},"test_linux":{"result":"failure"}}"#;
    let env = [
        ("NEEDS", needs),
        ("JOBS", r#"{"test_linux":true}"#),
        ("HEAD_FAILURES", head.to_str().unwrap()),
        ("BASE_LIST", list.to_str().unwrap()),
        ("BASE_FAILED", failed.to_str().unwrap()),
        ("BASE_EXECUTED", executed.to_str().unwrap()),
    ];
    let (code, out) = xtask(&dir, &["verdict"], &env, "");
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("new-breaks: 2 failing at head, 1 also failing at base, 0 newly broken"),
        "{out}"
    );
    assert!(
        out.contains("new-breaks dropped (unrunnable at base): main::suite skipped"),
        "{out}"
    );
    assert!(
        out.contains("verdict: every selected job passed and every other job was skipped"),
        "{out}"
    );
}

#[test]
fn verdict_fails_a_newly_broken_test_linux_failure() {
    let dir = TempDir::new("xtask-verdict-newly-broken");
    dir.write("head-failures.txt", "main::suite new\n");
    dir.write("base-ids.txt", "main::suite new\n");
    dir.write("base-failed.txt", "");
    dir.write("base-executed.txt", "main::suite new\n");
    let head = dir.path().join("head-failures.txt");
    let list = dir.path().join("base-ids.txt");
    let failed = dir.path().join("base-failed.txt");
    let executed = dir.path().join("base-executed.txt");
    let needs = r#"{"select":{"result":"success"},"test_linux":{"result":"failure"}}"#;
    let env = [
        ("NEEDS", needs),
        ("JOBS", r#"{"test_linux":true}"#),
        ("HEAD_FAILURES", head.to_str().unwrap()),
        ("BASE_LIST", list.to_str().unwrap()),
        ("BASE_FAILED", failed.to_str().unwrap()),
        ("BASE_EXECUTED", executed.to_str().unwrap()),
    ];
    let (code, out) = xtask(&dir, &["verdict"], &env, "");
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("new-breaks: 1 failing at head, 0 also failing at base, 1 newly broken"),
        "{out}"
    );
    assert!(
        out.contains("verdict: test_linux: newly broken: main::suite new"),
        "{out}"
    );
}

#[test]
fn verdict_fails_closed_without_break_data() {
    let dir = TempDir::new("xtask-verdict-no-break-data");
    let needs = r#"{"select":{"result":"success"},"test_linux":{"result":"failure"}}"#;
    let env = [("NEEDS", needs), ("JOBS", r#"{"test_linux":true}"#)];
    assert_eq!(
        xtask(&dir, &["verdict"], &env, ""),
        (1, "verdict: test_linux: selected, but failure\n".to_owned())
    );
}

#[test]
fn verdict_treats_a_missing_break_file_as_absent() {
    // A break file that does not exist (NotFound) falls back to the job
    // results alone instead of failing closed.
    let dir = TempDir::new("xtask-verdict-missing-break-file");
    let missing = dir.path().join("head-failures.txt");
    let needs = r#"{"select":{"result":"success"},"test_linux":{"result":"failure"}}"#;
    let env = [
        ("NEEDS", needs),
        ("JOBS", r#"{"test_linux":true}"#),
        ("HEAD_FAILURES", missing.to_str().unwrap()),
    ];
    assert_eq!(
        xtask(&dir, &["verdict"], &env, ""),
        (1, "verdict: test_linux: selected, but failure\n".to_owned())
    );
}

#[test]
fn verdict_fails_closed_on_an_unreadable_break_file() {
    // A break file that fails for any reason other than absence is unusable
    // break data: the verdict fails closed instead of falling back. Reading
    // a directory always fails with a non-NotFound error on every platform
    // the verdict runs on.
    let dir = TempDir::new("xtask-verdict-unreadable-break-file");
    let needs = r#"{"select":{"result":"success"},"test_linux":{"result":"failure"}}"#;
    let env = [
        ("NEEDS", needs),
        ("JOBS", r#"{"test_linux":true}"#),
        ("HEAD_FAILURES", dir.path().to_str().unwrap()),
    ];
    let (code, out) = xtask(&dir, &["verdict"], &env, "");
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("HEAD_FAILURES"), "{out}");
}

#[test]
fn verdict_keeps_a_touched_retry_failure_with_no_new_breaks() {
    let dir = TempDir::new("xtask-verdict-touched-retry");
    dir.write("head-failures.txt", "main::suite old\n");
    dir.write("base-ids.txt", "main::suite old\n");
    dir.write("base-failed.txt", "main::suite old\n");
    dir.write("base-executed.txt", "main::suite old\n");
    let head = dir.path().join("head-failures.txt");
    let list = dir.path().join("base-ids.txt");
    let failed = dir.path().join("base-failed.txt");
    let executed = dir.path().join("base-executed.txt");
    let needs = r#"{"select":{"result":"success"},"test_linux":{"result":"failure"}}"#;
    let env = [
        ("NEEDS", needs),
        ("JOBS", r#"{"test_linux":true}"#),
        ("HEAD_FAILURES", head.to_str().unwrap()),
        ("BASE_LIST", list.to_str().unwrap()),
        ("BASE_FAILED", failed.to_str().unwrap()),
        ("BASE_EXECUTED", executed.to_str().unwrap()),
        ("TOUCHED_FAILED", "true"),
    ];
    let (code, out) = xtask(&dir, &["verdict"], &env, "");
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("verdict: test_linux: touched test passed only on retry"),
        "{out}"
    );
}

#[test]
fn break_glass_audit_rejects_an_unknown_argument() {
    let dir = workspace();
    let (code, out) = xtask_without(
        &dir,
        &["break-glass-audit", "--bogus"],
        &[],
        &["GITHUB_ACTIONS"],
        "",
    );
    assert_eq!(code, 2);
    assert!(
        out.starts_with("xtask: usage: cargo xtask break-glass-audit"),
        "{out}"
    );
}

#[test]
fn break_glass_audit_since_prints_the_cutoff_without_stdin() {
    let dir = workspace();
    let (code, out) = xtask_without(
        &dir,
        &["break-glass-audit", "--since", "--now", "1794000000"],
        &[],
        &["GITHUB_ACTIONS"],
        "",
    );
    assert_eq!((code, out.as_str()), (0, "2026-11-04T21:20:00Z\n"));
}

#[test]
fn break_glass_audit_exits_one_on_an_undeclared_merge_and_two_on_bad_input() {
    let dir = workspace();
    let sha = "a".repeat(40);
    let head = "1".repeat(40);
    let input = serde_json::json!({
        "commits": {"ok": true, "body": [{"sha": sha, "commit": {"committer": {"date": "2026-11-06T20:00:00Z"}}}]},
        "pulls": {sha.clone(): {"ok": true, "body": [{"number": 7, "body": "x", "merged_at": "2026-11-06T20:00:01Z", "base": {"ref": "main"}, "head": {"sha": head}}]}},
        "checks": {head.clone(): {"ok": true, "body": {"total_count": 0, "check_runs": []}}},
    });
    let args = ["break-glass-audit", "--now", "1794000000"];
    let (code, out) = xtask_without(&dir, &args, &[], &["GITHUB_ACTIONS"], &input.to_string());
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains(&format!(
            "merge {sha} head {head} PR #7 ticket - undeclared\n"
        )),
        "{out}"
    );
    assert!(!out.contains("::error::"), "{out}");
    let (code, out) = xtask(
        &dir,
        &args,
        &[("GITHUB_ACTIONS", "true")],
        &input.to_string(),
    );
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("::error::merge "), "{out}");

    let (code, out) = xtask_without(&dir, &args, &[], &["GITHUB_ACTIONS"], "{not json");
    assert_eq!(code, 2, "{out}");
    assert!(out.starts_with("xtask: break-glass-audit:"), "{out}");
}

#[test]
fn shellcheck_files_lists_a_new_broken_script() {
    let dir = TempDir::new("xtask-shellcheck-files-cli");
    dir.write("scripts/ok", "#!/usr/bin/env bash\n");
    dir.write("scripts/install.sh", "#!/usr/bin/env bash\n");
    dir.write("scripts/lib/release.sh", "# no shebang\n");
    dir.write(
        "scripts/broken",
        "#!/usr/bin/env bash\nif [ ; then echo $unquoted\n",
    );
    let (code, out) = xtask(&dir, &["shellcheck-files"], &[], "");
    assert_eq!(code, 0, "{out}");
    // `docs/ci.md` leaves the order open: compare as a set.
    let mut listed: Vec<&str> = out.lines().collect();
    listed.sort_unstable();
    assert_eq!(
        listed,
        ["scripts/broken", "scripts/lib/release.sh", "scripts/ok"],
        "{out}"
    );

    let only_install = TempDir::new("xtask-shellcheck-files-cli");
    only_install.write("scripts/install.sh", "#!/bin/sh\n");
    let (code, out) = xtask(&only_install, &["shellcheck-files"], &[], "");
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("no bash files"), "{out}");

    dir.write("other/tool", "#!/bin/bash\n");
    let (code, out) = xtask(&dir, &["shellcheck-files", "other"], &[], "");
    assert_eq!(code, 0, "{out}");
    assert_eq!(out, "other/tool\n", "{out}");

    let (code, out) = xtask(&dir, &["shellcheck-files", "missing"], &[], "");
    assert_eq!(code, 2, "{out}");
}
