use super::*;
use crate::select::tests::strings;
use crate::select::{CommitSha, MatchedReuse};

// (`docs/ci.md`, "Runners").
const BOTH_TEST_RUNNERS: [&str; 2] = ["ubuntu-24.04-arm", "macos-26"];
const MACOS_TEST_RUNNERS: [&str; 1] = ["macos-26"];

fn changed(path: &str, contents: Option<&str>) -> ChangedPath {
    ChangedPath {
        path: path.to_owned(),
        state: contents.map_or(PathState::Deleted, |text| {
            PathState::Present(Some(text.as_bytes().to_vec()))
        }),
    }
}

#[test]
fn deleted_and_unreadable_paths_do_not_match_macos_triggers() {
    let deleted = changed("src/lib.rs", None);
    let unreadable = ChangedPath {
        path: "src/probe".into(),
        state: PathState::Present(None),
    };
    assert_eq!(deleted.state, PathState::Deleted);
    assert!(matches!(unreadable.state, PathState::Present(None)));
    let plan_result = plan_with_changed_paths(
        plan(
            "docs",
            &[],
            "pull_request",
            false,
            false,
            MutantPlanInput {
                labels: Vec::new(),
                head_ref: String::new(),
                count: 0,
                reuse: None,
            },
        ),
        true,
        &[deleted, unreadable],
        false,
    );
    assert!(!plan_result.jobs["clippy_macos"]);
    assert!(!plan_result.jobs["scripts_self_test_macos"]);

    let deleted_script = plan_with_changed_paths(
        plan(
            "docs",
            &[],
            "pull_request",
            false,
            false,
            MutantPlanInput {
                labels: Vec::new(),
                head_ref: String::new(),
                count: 0,
                reuse: None,
            },
        ),
        true,
        &[changed("scripts/probe", None)],
        false,
    );
    assert!(!deleted_script.jobs["scripts_self_test_macos"]);

    let unreadable_script = plan_with_changed_paths(
        plan(
            "docs",
            &[],
            "pull_request",
            false,
            false,
            MutantPlanInput {
                labels: Vec::new(),
                head_ref: String::new(),
                count: 0,
                reuse: None,
            },
        ),
        true,
        &[ChangedPath {
            path: "scripts/probe".into(),
            state: PathState::Present(None),
        }],
        false,
    );
    assert!(unreadable_script.jobs["scripts_self_test_macos"]);
}

#[test]
fn arm64_static_pie_selection_follows_pr_paths_and_verdict_names_job() {
    let selected = plan_with_changed_paths(
        plan(
            "docs",
            &[],
            "pull_request",
            false,
            false,
            MutantPlanInput {
                labels: Vec::new(),
                head_ref: String::new(),
                count: 0,
                reuse: None,
            },
        ),
        true,
        &[changed(".cargo/config.toml", Some("config"))],
        false,
    );
    assert!(selected.jobs["arm64_static_pie"]);

    for path in [
        "Cargo.toml",
        "crates/main/Cargo.toml",
        "xtask/Cargo.toml",
        "rust-toolchain.toml",
        ".github/workflows/release.yml",
        ".github/workflows/ci.yml",
    ] {
        let plan = plan_with_changed_paths(
            plan(
                "docs",
                &[],
                "pull_request",
                false,
                false,
                MutantPlanInput {
                    labels: Vec::new(),
                    head_ref: String::new(),
                    count: 0,
                    reuse: None,
                },
            ),
            true,
            &[changed(path, Some("content"))],
            false,
        );
        assert!(plan.jobs["arm64_static_pie"], "{path}");
    }

    for path in [
        "README.md",
        "research/Cargo.toml",
        "research/prototype/Cargo.toml",
    ] {
        let unselected = plan_with_changed_paths(
            plan(
                "docs",
                &[],
                "pull_request",
                false,
                false,
                MutantPlanInput {
                    labels: Vec::new(),
                    head_ref: String::new(),
                    count: 0,
                    reuse: None,
                },
            ),
            true,
            &[changed(path, Some("content"))],
            false,
        );
        assert!(!unselected.jobs["arm64_static_pie"], "{path}");
    }

    for path in [
        ".cargo/config.toml",
        "crates/main/Cargo.toml",
        "rust-toolchain.toml",
        ".github/workflows/ci.yml",
    ] {
        let unselected = plan_with_changed_paths(
            plan(
                "docs",
                &[],
                "pull_request",
                false,
                false,
                MutantPlanInput {
                    labels: Vec::new(),
                    head_ref: String::new(),
                    count: 0,
                    reuse: None,
                },
            ),
            true,
            &[changed(path, None)],
            false,
        );
        assert!(!unselected.jobs["arm64_static_pie"], "deleted: {path}");
    }

    let unselected = plan_with_changed_paths(
        plan(
            "docs",
            &[],
            "pull_request",
            false,
            false,
            MutantPlanInput {
                labels: Vec::new(),
                head_ref: String::new(),
                count: 0,
                reuse: None,
            },
        ),
        true,
        &[changed("README.md", Some("docs"))],
        false,
    );
    assert!(!unselected.jobs["arm64_static_pie"]);
    let push = plan_with_changed_paths(
        plan(
            "all",
            &[],
            "push",
            false,
            false,
            MutantPlanInput {
                labels: Vec::new(),
                head_ref: String::new(),
                count: 0,
                reuse: None,
            },
        ),
        false,
        &[changed(".cargo/config.toml", Some("config"))],
        false,
    );
    assert!(!push.jobs["arm64_static_pie"]);
    let verdict_results = results(&[("select", "success"), ("arm64_static_pie", "success")]);
    let selected_jobs = selected
        .jobs
        .into_iter()
        .map(|(name, selected)| (name.to_owned(), selected))
        .collect();
    assert!(
        verdict(
            &verdict_results,
            &selected_jobs,
            &[],
            &BaseResults::Untestable,
            false,
        )
        .is_empty()
    );
}

#[test]
fn macos_jobs_follow_pull_request_paths_and_contents() {
    let cases = [
        (
            vec![changed("src/lib.rs", Some("plain"))],
            false,
            false,
            false,
            false,
            &BOTH_TEST_RUNNERS[..],
        ),
        (
            vec![changed("src/lib.rs", Some("target_os"))],
            true,
            true,
            false,
            true,
            &MACOS_TEST_RUNNERS[..],
        ),
        (
            vec![changed("src/lib.rs", Some("target_o"))],
            false,
            false,
            false,
            false,
            &BOTH_TEST_RUNNERS[..],
        ),
        (
            vec![changed("scripts/test-x", Some("plain"))],
            false,
            false,
            true,
            false,
            &BOTH_TEST_RUNNERS[..],
        ),
        (
            vec![changed("scripts", Some("plain"))],
            false,
            false,
            false,
            false,
            &BOTH_TEST_RUNNERS[..],
        ),
        (
            vec![changed("scripts-extra/test-x", Some("plain"))],
            false,
            false,
            false,
            false,
            &BOTH_TEST_RUNNERS[..],
        ),
        (
            vec![changed("target_os.rs", None)],
            false,
            false,
            false,
            false,
            &BOTH_TEST_RUNNERS[..],
        ),
        (
            vec![ChangedPath {
                path: "target_os.rs".into(),
                state: PathState::Present(None),
            }],
            false,
            false,
            false,
            false,
            &BOTH_TEST_RUNNERS[..],
        ),
    ];
    for (paths, target_os_line, clippy, scripts, test, test_runners) in cases {
        let plan = plan_with_changed_paths(
            plan(
                "docs",
                &[],
                "pull_request",
                false,
                false,
                MutantPlanInput {
                    labels: Vec::new(),
                    head_ref: String::new(),
                    count: 0,
                    reuse: None,
                },
            ),
            true,
            &paths,
            target_os_line,
        );
        assert_eq!(plan.jobs["clippy_macos"], clippy);
        assert_eq!(plan.jobs["scripts_self_test_macos"], scripts);
        // The test selection follows (`docs/ci.md`, "On every pull request
        // that changes code"); its runner set follows (`docs/ci.md`,
        // "Runners").
        assert_eq!(plan.jobs["test"], test);
        assert_eq!(plan.test_runners.as_slice(), test_runners);

        if test {
            let selected_jobs = plan
                .jobs
                .iter()
                .map(|(name, selected)| ((*name).to_owned(), *selected))
                .collect();
            let mut job_results = BTreeMap::from([("select".to_owned(), "success".to_owned())]);
            for (name, selected) in &plan.jobs {
                let result = if *selected { "success" } else { "skipped" };
                job_results.insert((*name).to_owned(), result.to_owned());
            }
            // (`docs/ci.md`, "The merge gate").
            assert_eq!(
                verdict(
                    &job_results,
                    &selected_jobs,
                    &[],
                    &BaseResults::Untestable,
                    false,
                ),
                Vec::<String>::new()
            );
        }
    }
}

/// The pull request's plan when one path changed (`docs/ci.md`, "Runners").
fn pull_request_plan_for(entry: ChangedPath) -> Plan {
    plan_with_changed_paths(
        plan(
            "docs",
            &[],
            "pull_request",
            false,
            false,
            MutantPlanInput {
                labels: Vec::new(),
                head_ref: String::new(),
                count: 0,
                reuse: None,
            },
        ),
        true,
        &[entry],
        false,
    )
}

#[test]
fn a_present_rust_path_containing_worktree_selects_only_the_macos_test_leg() {
    let unreadable = ChangedPath {
        path: "crates/worktree/src/create.rs".into(),
        state: PathState::Present(None),
    };
    for entry in [
        changed("crates/worktree/src/create.rs", Some("plain")),
        changed(
            "crates/main/tests/screens/resume_missing_worktree.rs",
            Some("plain"),
        ),
        unreadable,
    ] {
        let path = entry.path.clone();
        let plan = pull_request_plan_for(entry);
        assert!(plan.jobs["test"], "{path}");
        assert_eq!(
            plan.test_runners.as_slice(),
            &MACOS_TEST_RUNNERS[..],
            "{path}"
        );
        assert!(!plan.jobs["clippy_macos"], "{path}");
    }
}

#[test]
fn a_deleted_or_non_rust_path_containing_worktree_selects_neither_macos_job() {
    for entry in [
        changed("crates/worktree/src/create.rs", None),
        changed("crates/worktree/Cargo.toml", Some("plain")),
        changed("docs/worktree.md", Some("plain")),
        changed("crates/worktree/src/create.rs.snap", Some("plain")),
    ] {
        let path = entry.path.clone();
        let plan = pull_request_plan_for(entry);
        assert!(!plan.jobs["test"], "{path}");
        assert_eq!(
            plan.test_runners.as_slice(),
            &BOTH_TEST_RUNNERS[..],
            "{path}"
        );
        assert!(!plan.jobs["clippy_macos"], "{path}");
    }
}

#[test]
fn changed_paths_restore_missing_macos_job_keys() {
    let mut plan = plan(
        "docs",
        &[],
        "pull_request",
        false,
        false,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 0,
            reuse: None,
        },
    );
    plan.jobs.remove("clippy_macos");
    plan.jobs.remove("scripts_self_test_macos");

    let plan = plan_with_changed_paths(
        plan,
        true,
        &[changed("scripts/test-x", Some("plain"))],
        false,
    );

    assert_eq!(plan.jobs.get("clippy_macos"), Some(&false));
    assert_eq!(plan.jobs.get("scripts_self_test_macos"), Some(&true));
}

#[test]
fn moved_matching_file_uses_its_head_path_and_content() {
    let plan = plan_with_changed_paths(
        plan(
            "docs",
            &[],
            "pull_request",
            false,
            false,
            MutantPlanInput {
                labels: Vec::new(),
                head_ref: String::new(),
                count: 0,
                reuse: None,
            },
        ),
        true,
        &[changed("renamed.rs", Some("target_os"))],
        true,
    );
    assert!(plan.jobs["clippy_macos"]);
    // The test selection follows (`docs/ci.md`, "On every pull request
    // that changes code"); its runner set follows (`docs/ci.md`,
    // "Runners").
    assert!(plan.jobs["test"]);
    assert_eq!(plan.test_runners.as_slice(), &MACOS_TEST_RUNNERS[..]);
}

#[test]
fn macos_jobs_are_off_for_non_pull_request_events() {
    for event in ["push", "workflow_dispatch"] {
        let initial = plan(
            "all",
            &[],
            event,
            false,
            false,
            MutantPlanInput {
                labels: Vec::new(),
                head_ref: String::new(),
                count: 0,
                reuse: None,
            },
        );
        let initial_test = initial.jobs["test"];
        let initial_test_runners = initial.test_runners.clone();
        let plan = plan_with_changed_paths(
            initial,
            false,
            &[
                changed("scripts/test-x", Some("target_os")),
                changed("crates/worktree/src/create.rs", Some("plain")),
            ],
            true,
        );
        assert!(!plan.jobs["clippy_macos"]);
        assert!(!plan.jobs["scripts_self_test_macos"]);
        assert!(plan.jobs["platform_checks_macos"]);
        assert_eq!(plan.jobs["test"], initial_test);
        assert_eq!(plan.test_runners, initial_test_runners);
        // (`docs/ci.md`, "Runners").
        assert!(plan.jobs["test"]);
        assert_eq!(plan.test_runners.as_slice(), &BOTH_TEST_RUNNERS[..]);
    }
}

/// A code pull request's plan with `bug` and `labels`, then `paths` and
/// whether a `target_os` line changed (`docs/ci.md`, "Runners").
fn macos_plan(bug: bool, labels: &[&str], paths: &[ChangedPath], target_os_line: bool) -> Plan {
    plan_with_changed_paths(
        plan(
            "crates",
            &strings(&["log"]),
            "pull_request",
            false,
            bug,
            MutantPlanInput {
                labels: strings(labels),
                head_ref: String::new(),
                count: 0,
                reuse: None,
            },
        ),
        true,
        paths,
        target_os_line,
    )
}

#[test]
fn only_a_changed_target_os_line_or_worktree_code_selects_the_macos_tests() {
    let gated = changed("src/lib.rs", Some("#[cfg(target_os = \"macos\")]"));
    let worktree = changed("crates/worktree/src/create.rs", Some("plain"));
    for (path, line, clippy, test) in [
        (&gated, false, true, false),
        (&gated, true, true, true),
        // A removed line leaves no `target_os` at head.
        (&changed("src/lib.rs", Some("plain")), true, false, true),
        (&worktree, false, false, true),
    ] {
        let plan = macos_plan(false, &[], std::slice::from_ref(path), line);
        assert_eq!(plan.jobs["clippy_macos"], clippy, "{path:?} {line}");
        let runners: &[&str] = if test {
            &MACOS_TEST_RUNNERS
        } else {
            &BOTH_TEST_RUNNERS
        };
        assert_eq!(plan.test_runners.as_slice(), runners, "{path:?} {line}");
        assert_eq!(plan.jobs["test"], test, "{path:?} {line}");
    }
}

#[test]
fn the_macos_bug_red_leg_follows_the_macos_test_rule_or_the_label() {
    let plain = [changed("src/lib.rs", Some("target_os"))];
    let worktree = [changed("crates/worktree/src/create.rs", Some("plain"))];
    for (bug, labels, paths, line, linux, macos) in [
        (true, &[][..], &plain, false, true, false),
        (true, &[][..], &plain, true, true, true),
        (true, &[][..], &worktree, false, true, true),
        (true, &["macos-proof"][..], &plain, false, true, true),
        (true, &["macos"][..], &plain, false, true, false),
        (false, &["macos-proof"][..], &plain, true, false, false),
    ] {
        let plan = macos_plan(bug, labels, paths, line);
        assert_eq!(plan.jobs["bug_red"], linux, "{bug} {labels:?} {line}");
        assert_eq!(plan.jobs["bug_red_macos"], macos, "{bug} {labels:?} {line}");
    }
    let breach = "## Budget breach\nBase: 1\nHead: 2\n";
    let exempt = plan_with_changed_paths(
        plan_with_budget_breach_body(bug_pr_plan(0), true, breach),
        true,
        &worktree,
        true,
    );
    assert!(!exempt.jobs["bug_red_macos"]);
}

#[test]
fn only_added_and_removed_lines_count_as_target_os_changes() {
    let header = "diff --git a/target_os b/target_os\n--- a/target_os\n+++ b/target_os\n";
    for (hunk, expected) in [
        ("@@ -1 +1 @@ fn target_os()\n-a\n+b\n", false),
        ("@@ -1,2 +1,2 @@\n target_os\n-a\n+b\n", false),
        ("@@ -0,0 +1 @@\n+#[cfg(target_os = \"macos\")]\n", true),
        ("@@ -1 +0,0 @@\n-#[cfg(target_os = \"macos\")]\n", true),
        // A removed line that itself starts with `--`.
        ("@@ -1 +0,0 @@\n--- target_os\n", true),
    ] {
        let diff = format!("{header}{hunk}{header}");
        assert_eq!(changes_target_os_line(diff.as_bytes()), expected, "{hunk}");
    }
}

fn jobs(
    lint: bool,
    test_linux: bool,
    test: bool,
    mutants: bool,
    bug_red: bool,
    release: bool,
    stress: bool,
) -> BTreeMap<&'static str, bool> {
    BTreeMap::from([
        ("clippy_macos", false),
        ("scripts_self_test_macos", false),
        ("lint", lint),
        ("test_linux", test_linux),
        ("test", test),
        // No case built here selects `main` on a push.
        ("test_macos_merge", false),
        // Selected with `test` on the backstop, which `release` marks.
        ("platform_checks_macos", release && test),
        ("mutants", mutants),
        ("bug_red", bug_red),
        ("bug_red_macos", false),
        ("release", release),
        ("stress", stress),
        ("arm64_static_pie", false),
    ])
}

#[test]
fn plan_computes_mutants_eligibility_and_reuse() {
    let packages = strings(&["log"]);
    let matched = Some(MatchedReuse {
        run_id: 7,
        pr_head: CommitSha("abc123".to_owned()),
    });
    let cases = [
        ("pull_request", false, vec![], None, true),
        ("pull_request", false, strings(&["mutants"]), None, true),
        ("pull_request", true, strings(&["mutants"]), None, true),
        ("pull_request", true, vec![], None, false),
        ("push", false, strings(&["mutants"]), None, false),
        ("pull_request", false, vec![], matched, false),
    ];
    for (event, draft, labels, reuse, expected) in cases {
        let actual = plan(
            "crates",
            &packages,
            event,
            draft,
            false,
            MutantPlanInput {
                labels: labels.clone(),
                head_ref: String::new(),
                count: 40,
                reuse,
            },
        );
        assert_eq!(
            actual.jobs["mutants"], expected,
            "{event}, draft={draft}, labels={labels:?}"
        );
        assert_eq!(actual.shards > 0, expected);
    }
}

#[test]
fn a_draft_on_a_yard_branch_runs_mutants_without_the_label() {
    let packages = strings(&["log"]);
    let cases = [
        ("yard/t-1", vec![], true),
        ("feature/t-1", vec![], false),
        ("fix/yard/t-1", vec![], false),
        ("feature/t-1", strings(&["mutants"]), true),
    ];
    for (head_ref, labels, expected) in cases {
        let actual = plan(
            "crates",
            &packages,
            "pull_request",
            true,
            false,
            MutantPlanInput {
                labels: labels.clone(),
                head_ref: head_ref.to_owned(),
                count: 40,
                reuse: None,
            },
        );
        assert_eq!(
            actual.jobs["mutants"], expected,
            "{head_ref}, labels={labels:?}"
        );
        assert_eq!(actual.shards > 0, expected, "{head_ref}, labels={labels:?}");
    }
}

#[test]
fn a_docs_only_pull_request_runs_no_job_after_the_selection() {
    let plan = plan(
        "docs",
        &[],
        "pull_request",
        false,
        true,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert_eq!(
        plan,
        Plan {
            jobs: jobs(false, false, false, false, false, false, false),
            shards: 0,
            test_runners: BOTH_TEST_RUNNERS.to_vec()
        }
    );
}

#[test]
fn a_code_pull_request_runs_what_it_selected() {
    let plan = plan(
        "crates",
        &strings(&["log"]),
        "pull_request",
        false,
        true,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert_eq!(
        plan,
        Plan {
            jobs: jobs(true, true, false, true, true, false, false),
            shards: 7,
            test_runners: BOTH_TEST_RUNNERS.to_vec()
        }
    );
}

fn bug_pr_plan(count: u64) -> Plan {
    plan(
        "crates",
        &strings(&["log"]),
        "pull_request",
        false,
        true,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count,
            reuse: None,
        },
    )
}

#[test]
fn budget_breach_section_exempts_only_complete_unfenced_bug_prs() {
    let complete = "## Budget breach\nThe change fixes the measured regression.\nBase: 10 bytes\nHead: 12 bytes\n";
    let cases = [
        ("complete section", complete, true),
        (
            "second heading ends incomplete section",
            "## Budget breach\nCause\n## Other\nBase: 10\nHead: 12",
            false,
        ),
        ("missing section", "Cause\nBase: 10\nHead: 12", false),
        ("missing Base", "## Budget breach\nCause\nHead: 12", false),
        ("missing Head", "## Budget breach\nCause\nBase: 10", false),
        (
            "fenced heading",
            "```md\n## Budget breach\nCause\nBase: 10\nHead: 12\n```",
            false,
        ),
    ];

    for (name, body, exempt) in cases {
        let selected = plan_with_budget_breach_body(bug_pr_plan(0), true, body);
        assert_eq!(selected.jobs["bug_red"], !exempt, "{name}");
    }

    assert!(plan_with_budget_breach_body(bug_pr_plan(0), false, complete).jobs["bug_red"]);
}

#[test]
fn budget_breach_fences_require_matching_marker_and_sufficient_width() {
    let cases = [
        (
            "tilde fenced heading",
            "~~~md\n## Budget breach\nBase: x\nHead: y\n~~~",
            false,
        ),
        (
            "mismatched fence marker",
            "```md\n~~~\n## Budget breach\nBase: x\nHead: y\n~~~\n```",
            false,
        ),
        (
            "short closing fence",
            "````md\n## Budget breach\nBase: x\nHead: y\n```\n## Budget breach\nBase: x\nHead: y\n",
            false,
        ),
        (
            "matching wide close",
            "~~~md\nexample\n~~~~\n## Budget breach\nBase: x\nHead: y\n",
            true,
        ),
        (
            "heading after closed fence",
            "~~~md\nexample\n~~~\n## Budget breach\nBase: x\nHead: y",
            true,
        ),
        (
            "heading whitespace",
            "##  Budget breach\nBase: x\nHead: y",
            true,
        ),
        ("exact heading", "## Budget breach\nBase: x\nHead: y", true),
    ];
    for (name, body, exempt) in cases {
        let result = plan_with_budget_breach_body(bug_pr_plan(0), true, body);
        assert_eq!(result.jobs["bug_red"], !exempt, "{name}");
    }
}

#[test]
fn budget_breach_suppression_does_not_change_mutant_or_reuse_selection() {
    let body = "## Budget breach\nBase: 10 bytes\nHead: 12 bytes";
    let ordinary = bug_pr_plan(40);
    let suppressed = plan_with_budget_breach_body(ordinary.clone(), true, body);
    assert!(!suppressed.jobs["bug_red"]);
    assert_eq!(suppressed.jobs["mutants"], ordinary.jobs["mutants"]);
    assert_eq!(suppressed.shards, ordinary.shards);
    for (job, selected) in ordinary.jobs {
        if job != "bug_red" {
            assert_eq!(suppressed.jobs[job], selected, "{job}");
        }
    }
}

#[test]
fn a_pull_request_without_a_bug_label_skips_the_bug_check() {
    let plan = plan(
        "all",
        &strings(&["log"]),
        "pull_request",
        false,
        false,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert_eq!(
        plan.jobs,
        jobs(true, true, false, true, false, false, false)
    );
}

#[test]
fn a_pull_request_that_selects_no_crate_skips_the_tests() {
    let plan = plan(
        "crates",
        &[],
        "pull_request",
        false,
        false,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert_eq!(
        plan.jobs,
        jobs(true, false, false, false, false, false, false)
    );
    assert_eq!(plan.shards, 0);
}

#[test]
fn a_draft_pull_request_skips_test_but_runs_test_linux() {
    let draft = plan(
        "crates",
        &strings(&["log"]),
        "pull_request",
        true,
        true,
        MutantPlanInput {
            labels: strings(&["mutants"]),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    let ready = plan(
        "crates",
        &strings(&["log"]),
        "pull_request",
        false,
        true,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert!(!draft.jobs["test"]);
    assert!(draft.jobs["test_linux"]);
    for job in ["lint", "test_linux", "mutants", "bug_red"] {
        assert_eq!(draft.jobs[job], ready.jobs[job], "{job}");
    }
    assert!(!draft.jobs["release"]);
    assert!(!draft.jobs["stress"]);
    assert!(!ready.jobs["stress"]);
    assert_eq!(draft.shards, ready.shards);
}

#[test]
fn no_pull_request_runs_the_release_job_for_any_input_that_selected_it() {
    let inputs = [
        ("binary package", strings(&["main"]), vec![]),
        (
            "benchmark path",
            strings(&["log"]),
            strings(&["crates/bench/src/lib.rs"]),
        ),
        (
            "release-size path",
            strings(&["log"]),
            strings(&["scripts/release-size"]),
        ),
    ];

    for (input, packages, _release_paths) in inputs {
        for draft in [true, false] {
            let plan = plan(
                "crates",
                &packages,
                "pull_request",
                draft,
                false,
                MutantPlanInput {
                    labels: Vec::new(),
                    head_ref: String::new(),
                    count: 0,
                    reuse: None,
                },
            );
            assert!(!plan.jobs["release"], "{input}, draft {draft}");
            assert!(plan.jobs["lint"], "{input}, draft {draft}");
            assert!(plan.jobs["test_linux"], "{input}, draft {draft}");
        }
    }

    let push = plan(
        "crates",
        &[],
        "push",
        false,
        false,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 0,
            reuse: None,
        },
    );
    assert!(push.jobs["release"]);
}

#[test]
fn a_ready_pull_request_with_packages_skips_the_stress_job() {
    let plan = plan(
        "crates",
        &strings(&["log"]),
        "pull_request",
        false,
        true,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert!(!plan.jobs["stress"]);
}

#[test]
fn a_draft_pull_request_skips_the_stress_job() {
    let plan = plan(
        "crates",
        &strings(&["log"]),
        "pull_request",
        true,
        true,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert!(!plan.jobs["stress"]);
}

#[test]
fn a_pull_request_without_packages_skips_the_stress_job() {
    let plan = plan(
        "crates",
        &[],
        "pull_request",
        false,
        true,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert!(!plan.jobs["stress"]);
}

#[test]
fn a_push_runs_the_stress_job() {
    let plan = plan(
        "crates",
        &strings(&["log"]),
        "push",
        false,
        true,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert!(plan.jobs["stress"]);
}

#[test]
fn a_docs_only_pull_request_skips_the_stress_job() {
    let plan = plan(
        "docs",
        &[],
        "pull_request",
        false,
        true,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert!(!plan.jobs["stress"]);
}

#[test]
fn an_unlabelled_draft_skips_mutants_and_runs_the_rest() {
    let plan = plan(
        "crates",
        &strings(&["log"]),
        "pull_request",
        true,
        false,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert!(!plan.jobs["mutants"]);
    assert_eq!(plan.shards, 0);
    assert!(plan.jobs["lint"] && plan.jobs["test_linux"]);
}

#[test]
fn a_docs_push_runs_lint_tests_release_and_stress_but_no_mutants() {
    let plan = plan(
        "docs",
        &[],
        "push",
        false,
        true,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert_eq!(
        plan,
        Plan {
            jobs: jobs(true, true, true, false, false, true, true),
            shards: 0,
            test_runners: BOTH_TEST_RUNNERS.to_vec()
        }
    );
}

#[test]
fn a_code_push_runs_lint_tests_release_and_stress_but_no_mutants_or_bug_check() {
    let plan = plan(
        "all",
        &strings(&["log"]),
        "push",
        false,
        true,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 1000,
            reuse: None,
        },
    );
    assert_eq!(
        plan,
        Plan {
            jobs: jobs(true, true, true, false, false, true, true),
            shards: 0,
            test_runners: BOTH_TEST_RUNNERS.to_vec()
        }
    );
}

#[test]
fn a_push_with_mutants_requested_starts_no_shard() {
    let plan = plan(
        "all",
        &strings(&["log"]),
        "push",
        false,
        true,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 1000,
            reuse: None,
        },
    );
    assert!(!plan.jobs["mutants"]);
    assert_eq!(plan.shards, 0);
}

#[test]
fn a_pull_request_that_selects_the_binary_skips_the_release_job() {
    let plan = plan(
        "crates",
        &strings(&["log", "main"]),
        "pull_request",
        false,
        false,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert_eq!(
        plan.jobs,
        jobs(true, true, false, true, false, false, false)
    );
}

#[test]
fn a_pull_request_that_runs_everything_skips_the_release_job() {
    let packages = strings(&["config", "log", "main", "xtask"]);
    let plan = plan(
        "all",
        &packages,
        "pull_request",
        false,
        false,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert_eq!(
        plan.jobs,
        jobs(true, true, false, true, false, false, false)
    );
}

#[test]
fn a_pull_request_without_the_binary_skips_the_release_job() {
    let plan = plan(
        "crates",
        &strings(&["log", "xtask"]),
        "pull_request",
        false,
        false,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert_eq!(
        plan.jobs,
        jobs(true, true, false, true, false, false, false)
    );
}

#[test]
fn a_pull_request_touching_the_bench_crate_skips_the_release_job() {
    for path in [
        "crates/bench/src/lib.rs",
        "crates/bench/examples/bench/wheel.rs",
    ] {
        let plan = plan(
            "crates",
            &strings(&["log"]),
            "pull_request",
            false,
            false,
            MutantPlanInput {
                labels: Vec::new(),
                head_ref: String::new(),
                count: 100,
                reuse: None,
            },
        );
        assert!(!plan.jobs["release"], "{path}");
    }
}

#[test]
fn a_pull_request_touching_the_bench_harness_skips_the_release_job() {
    for path in [
        "xtask/src/bench.rs",
        "xtask/src/bench_tests.rs",
        "xtask/src/bench/judge.rs",
    ] {
        let plan = plan(
            "crates",
            &strings(&["log"]),
            "pull_request",
            false,
            false,
            MutantPlanInput {
                labels: Vec::new(),
                head_ref: String::new(),
                count: 100,
                reuse: None,
            },
        );
        assert!(!plan.jobs["release"], "{path}");
    }
}

#[test]
fn a_pull_request_touching_the_release_size_script_skips_the_release_job() {
    let plan = plan(
        "crates",
        &strings(&["log"]),
        "pull_request",
        false,
        false,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert!(!plan.jobs["release"]);
}

#[test]
fn a_pull_request_touching_the_stored_results_script_skips_the_release_job() {
    let plan = plan(
        "crates",
        &strings(&["log"]),
        "pull_request",
        false,
        false,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert!(!plan.jobs["release"]);
}

#[test]
fn a_pull_request_touching_only_the_performance_table_skips_the_release_job() {
    let plan = plan(
        "crates",
        &strings(&["xtask"]),
        "pull_request",
        false,
        false,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 0,
            reuse: None,
        },
    );
    assert_eq!(
        plan,
        Plan {
            jobs: jobs(true, true, false, false, false, false, false),
            shards: 0,
            test_runners: BOTH_TEST_RUNNERS.to_vec()
        }
    );
}

#[test]
fn a_pull_request_touching_another_docs_file_skips_the_release_job() {
    let plan = plan(
        "crates",
        &strings(&["xtask"]),
        "pull_request",
        false,
        false,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 0,
            reuse: None,
        },
    );
    assert_eq!(
        plan,
        Plan {
            jobs: jobs(true, true, false, false, false, false, false),
            shards: 0,
            test_runners: BOTH_TEST_RUNNERS.to_vec()
        }
    );
}

#[test]
fn a_pull_request_touching_a_release_path_lookalike_skips_the_release_job() {
    for path in [
        "crates/benchmark/src/lib.rs",
        "xtask/src/select.rs",
        "xtask/tests/bench.rs",
        "xtask/tests/release_size.rs",
        "scripts/release-size-old",
        "scripts/check",
    ] {
        let plan = plan(
            "crates",
            &strings(&["log", "xtask"]),
            "pull_request",
            false,
            false,
            MutantPlanInput {
                labels: Vec::new(),
                head_ref: String::new(),
                count: 100,
                reuse: None,
            },
        );
        assert!(!plan.jobs["release"], "{path}");
    }
}

#[test]
fn a_docs_only_pull_request_touching_the_bench_crate_runs_no_job() {
    let plan = plan(
        "docs",
        &[],
        "pull_request",
        false,
        true,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert_eq!(
        plan,
        Plan {
            jobs: jobs(false, false, false, false, false, false, false),
            shards: 0,
            test_runners: BOTH_TEST_RUNNERS.to_vec()
        }
    );
}

#[test]
fn an_ordinary_docs_only_pull_request_still_runs_no_job() {
    let plan = plan(
        "docs",
        &[],
        "pull_request",
        false,
        true,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert_eq!(
        plan,
        Plan {
            jobs: jobs(false, false, false, false, false, false, false),
            shards: 0,
            test_runners: BOTH_TEST_RUNNERS.to_vec()
        }
    );
}

#[test]
fn a_code_pull_request_with_a_bench_readme_skips_the_release_job() {
    let plan = plan(
        "crates",
        &strings(&["log"]),
        "pull_request",
        false,
        false,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 100,
            reuse: None,
        },
    );
    assert!(!plan.jobs["release"]);
}

#[test]
fn a_pull_request_touching_the_loop_crate_runs_the_ten_turns_workload() {
    for path in [
        "crates/loop/src/status.rs",
        "crates/bench/examples/bench/busy.rs",
        "xtask/src/bench/judge.rs",
        "xtask/src/bench_tests.rs",
    ] {
        assert!(ten_turns_runs("pull_request", &strings(&[path])), "{path}");
    }
}

#[test]
fn a_pull_request_touching_nothing_the_workload_measures_skips_it() {
    for paths in [
        vec![],
        strings(&["crates/log/src/lib.rs"]),
        strings(&["crates/benchmark/src/lib.rs"]),
        strings(&["xtask/src/select.rs"]),
        // A Markdown file under a measured path is not measured code.
        strings(&["crates/bench/README.md"]),
        strings(&["docs/performance.md"]),
    ] {
        assert!(!ten_turns_runs("pull_request", &paths), "{paths:?}");
    }
}

#[test]
fn a_push_always_runs_the_ten_turns_workload() {
    for paths in [vec![], strings(&["crates/log/src/lib.rs"])] {
        assert!(ten_turns_runs("push", &paths), "{paths:?}");
    }
}

/// The base timing rows `paths` leaves out on `event`: `paths` are
/// test inputs, not files.
fn skipped(event: &str, paths: &[&str]) -> Vec<&'static str> {
    base_rows_skipped(event, &strings(paths))
}

#[test]
fn a_tui_diff_skips_the_session_rows() {
    assert_eq!(
        skipped("pull_request", &["crates/tui/src/editor.rs"]),
        vec!["session start", "sessions list", "sandbox setup"]
    );
}

#[test]
fn a_loop_diff_skips_the_list_and_paging_rows() {
    assert_eq!(
        skipped("pull_request", &["crates/loop/src/status.rs"]),
        vec!["sessions list", "paging", "sandbox setup"]
    );
}

#[test]
fn a_routing_diff_skips_the_list_and_paging_rows() {
    assert_eq!(
        skipped("pull_request", &["crates/routing/src/lib.rs"]),
        vec!["sessions list", "paging", "sandbox setup"]
    );
}

#[test]
fn a_hub_diff_skips_only_paging() {
    assert_eq!(
        skipped("pull_request", &["crates/hub/src/feed.rs"]),
        vec!["paging", "sandbox setup"]
    );
}

#[test]
fn a_cli_diff_skips_session_start_and_paging() {
    assert_eq!(
        skipped("pull_request", &["crates/cli/src/hub_status.rs"]),
        vec!["session start", "paging", "sandbox setup"]
    );
}

#[test]
fn a_worktree_diff_selects_the_list_row() {
    // The `docs/ci.md`, "Selection" row names crates that select
    // `sessions list`; `worktree` belongs there because
    // `cli::sessions_list::list` resolves the project in `worktree`
    // (`cli/src/sessions_list.rs:137`), so a worktree change selects
    // `sessions list` alongside `session start` and the terminal rows:
    // only `paging` is skipped.
    assert_eq!(
        skipped("pull_request", &["crates/worktree/src/project.rs"]),
        vec!["paging", "sandbox setup"]
    );
}

#[test]
fn an_unmapped_path_selects_every_row() {
    for path in [
        "crates/bench/examples/bench/main.rs",
        "crates/bench/README.md",
        "xtask/src/bench.rs",
        "xtask/src/bench/judge.rs",
        "xtask/src/select.rs",
        "Cargo.lock",
        "Cargo.toml",
        "rust-toolchain.toml",
        "scripts/paging-jig",
        "scripts/release-size",
        "scripts/stored-results",
        ".github/workflows/ci.yml",
        "crates/fakes/src/lib.rs",
        "crates/picture/src/lib.rs",
        "crates/newcrate/src/lib.rs",
    ] {
        assert_eq!(
            skipped("pull_request", &[path]),
            Vec::<&'static str>::new(),
            "{path}"
        );
    }
}

#[test]
fn a_docs_file_selects_no_row() {
    // The pinned literal list of the seven names in table order, cited by
    // `crates/bench/examples/bench/main_tests.rs`: each side names the
    // other.
    let all = vec![
        "session start",
        "sessions list",
        "terminal first frame",
        "terminal attach",
        "terminal wheel",
        "paging",
        "sandbox setup",
    ];
    // `docs/invocation.md` is compiled in, so `release` runs on it, but
    // its paths are all docs: every base row is skipped.
    assert_eq!(skipped("pull_request", &["docs/ci.md"]), all);
    assert_eq!(skipped("pull_request", &["docs/invocation.md"]), all);
    // Docs beside code change nothing.
    assert_eq!(
        skipped("pull_request", &["docs/ci.md", "crates/tui/src/editor.rs"]),
        vec!["session start", "sessions list", "sandbox setup"]
    );
}

#[test]
fn markdown_under_crates_is_code() {
    // A Markdown file under a measured path is measured code, never a
    // docs skip: the loop's prompts compile in.
    assert_eq!(
        skipped("pull_request", &["crates/loop/prompt/system.md"]),
        vec!["sessions list", "paging", "sandbox setup"]
    );
    assert_eq!(
        skipped("pull_request", &["crates/tools/prompt/guidelines.md"]),
        vec!["sessions list", "paging"]
    );
}

#[test]
fn two_crates_take_the_union() {
    // The loop selects the session and terminal rows, `cli` the list and
    // terminal rows: neither selects paging, so only it is skipped.
    assert_eq!(
        skipped(
            "pull_request",
            &["crates/loop/src/status.rs", "crates/cli/src/hub_status.rs"]
        ),
        vec!["paging", "sandbox setup"]
    );
    // The tui selects the terminal and paging rows: with the loop only
    // the list row is left out.
    assert_eq!(
        skipped(
            "pull_request",
            &["crates/loop/src/status.rs", "crates/tui/src/editor.rs"]
        ),
        vec!["sessions list", "sandbox setup"]
    );
}

#[test]
fn odd_paths_select_every_row() {
    // The invariant "a path no row's crate list covers selects every
    // row": slash-bounded matching keeps lookalikes out.
    for path in [
        "CRATES/TUI/SRC/X.RS",
        "crates/tui",
        "crates/tui_extra/src/x.rs",
    ] {
        assert_eq!(
            skipped("pull_request", &[path]),
            Vec::<&'static str>::new(),
            "{path}"
        );
    }
    // Both ends of a rename count, and duplicates change nothing.
    assert_eq!(
        skipped(
            "pull_request",
            &["crates/tui/src/x.rs", "crates/tui/src/x.rs"]
        ),
        skipped("pull_request", &["crates/tui/src/x.rs"])
    );
}

#[test]
fn an_empty_diff_or_a_push_skips_nothing() {
    assert_eq!(skipped("pull_request", &[]), Vec::<&'static str>::new());
    assert_eq!(
        skipped("push", &["crates/tui/src/editor.rs"]),
        Vec::<&'static str>::new()
    );
}

fn results(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn selected() -> BTreeMap<String, bool> {
    BTreeMap::from([
        ("docs".to_owned(), true),
        ("test".to_owned(), true),
        ("mutants".to_owned(), false),
    ])
}

#[test]
fn ci_passes_when_selected_jobs_passed_and_the_rest_skipped() {
    let needs = results(&[
        ("select", "success"),
        ("docs", "success"),
        ("test", "success"),
        ("mutants", "skipped"),
    ]);
    assert_eq!(
        verdict(&needs, &selected(), &[], &BaseResults::Untestable, false),
        Vec::<String>::new()
    );
}

#[test]
fn ci_fails_when_a_selected_job_failed_or_was_skipped() {
    for result in ["failure", "cancelled", "skipped"] {
        let needs = results(&[
            ("select", "success"),
            ("docs", "success"),
            ("test", result),
            ("mutants", "skipped"),
        ]);
        assert_eq!(
            verdict(&needs, &selected(), &[], &BaseResults::Untestable, false),
            vec![format!("test: selected, but {result}")]
        );
    }
}

#[test]
fn ci_fails_when_an_unselected_job_ran() {
    let needs = results(&[
        ("select", "success"),
        ("docs", "success"),
        ("test", "success"),
        ("mutants", "success"),
    ]);
    assert_eq!(
        verdict(&needs, &selected(), &[], &BaseResults::Untestable, false),
        vec!["mutants: not selected, but success".to_owned()]
    );
}

#[test]
fn ci_passes_when_stress_was_not_selected_and_was_skipped() {
    let needs = results(&[
        ("select", "success"),
        ("docs", "success"),
        ("test", "success"),
        ("mutants", "skipped"),
        ("stress", "skipped"),
    ]);
    let jobs = BTreeMap::from([
        ("docs".to_owned(), true),
        ("test".to_owned(), true),
        ("mutants".to_owned(), false),
        ("stress".to_owned(), false),
    ]);
    assert_eq!(
        verdict(&needs, &jobs, &[], &BaseResults::Untestable, false),
        Vec::<String>::new()
    );
}

#[test]
fn ci_fails_when_selected_stress_failed() {
    let needs = results(&[
        ("select", "success"),
        ("docs", "success"),
        ("test", "success"),
        ("mutants", "skipped"),
        ("stress", "failure"),
    ]);
    let jobs = BTreeMap::from([
        ("docs".to_owned(), true),
        ("test".to_owned(), true),
        ("mutants".to_owned(), false),
        ("stress".to_owned(), true),
    ]);
    assert!(
        !verdict(&needs, &jobs, &[], &BaseResults::Untestable, false).is_empty(),
        "a selected stress failure must fail the verdict"
    );
}

#[test]
fn ci_fails_when_the_selection_fails() {
    let needs = results(&[
        ("select", "failure"),
        ("docs", "skipped"),
        ("test", "skipped"),
        ("mutants", "skipped"),
    ]);
    assert_eq!(
        verdict(
            &needs,
            &BTreeMap::new(),
            &[],
            &BaseResults::Untestable,
            false
        ),
        vec!["select: failure, so the selection failed".to_owned()]
    );
    assert_eq!(
        verdict(
            &BTreeMap::new(),
            &selected(),
            &[],
            &BaseResults::Untestable,
            false
        ),
        vec!["select: missing, so the selection failed".to_owned()]
    );
}

#[test]
fn ci_fails_on_a_job_the_selection_does_not_name() {
    let needs = results(&[
        ("select", "success"),
        ("docs", "success"),
        ("test", "success"),
        ("mutants", "skipped"),
        ("extra", "skipped"),
    ]);
    assert_eq!(
        verdict(&needs, &selected(), &[], &BaseResults::Untestable, false),
        vec!["extra: not in the selection".to_owned()]
    );
}

#[test]
fn shards_grow_with_the_mutant_count_between_one_and_the_cap() {
    // (mutants, shards): each boundary of MUTANTS_PER_SHARD and the cap.
    let table = [
        (0, 0),
        (1, 1),
        (15, 1),
        (16, 2),
        (30, 2),
        (31, 3),
        (240, 16),
        (241, 16),
        (319, 16),
        (480, 16),
        (481, 16),
        (100_000, 16),
        (u64::MAX, 16),
    ];
    for (count, shards) in table {
        assert_eq!(mutant_shards(count), shards, "{count} mutants");
    }
}

#[test]
fn shard_timeouts_grow_with_the_largest_shard_past_the_cap() {
    // (mutants, minutes): 40 minutes per 15 of the largest shard's
    // mutants, rounded up, at most 360.
    let table = [
        (0, 40),
        (1, 40),
        (15, 40),
        (240, 40),
        (241, 43),
        (256, 43),
        (257, 46),
        (480, 80),
        (4320, 360),
        (4321, 360),
        (100_000, 360),
        (u64::MAX, 360),
    ];
    for (count, minutes) in table {
        assert_eq!(shard_timeout_minutes(count), minutes, "{count} mutants");
    }
}

#[test]
fn a_selected_run_with_no_mutants_starts_no_shard() {
    let plan = plan(
        "crates",
        &strings(&["log"]),
        "pull_request",
        false,
        false,
        MutantPlanInput {
            labels: Vec::new(),
            head_ref: String::new(),
            count: 0,
            reuse: None,
        },
    );
    assert!(!plan.jobs["mutants"]);
    assert_eq!(plan.shards, 0);
}

fn listed(pairs: &[(&str, BaseOutcome)]) -> BaseResults {
    BaseResults::Listed(
        pairs
            .iter()
            .map(|(id, outcome)| ((*id).to_owned(), *outcome))
            .collect(),
    )
}

#[test]
fn a_head_failure_passing_at_base_is_newly_broken() {
    // A base pass reached on retry still counts as a pass: the id failed
    // at the head and passed at the base, so the head broke it.
    let head = strings(&["main::suite case"]);
    assert_eq!(
        new_breaks(&head, &listed(&[("main::suite case", BaseOutcome::Passed)])),
        NewBreaks {
            broken: head.clone(),
            dropped: Vec::new(),
            mutants_config: None,
        }
    );
}

#[test]
fn a_head_failure_also_failing_at_base_is_not_newly_broken() {
    assert_eq!(
        new_breaks(
            &strings(&["main::suite case"]),
            &listed(&[("main::suite case", BaseOutcome::Failed)]),
        ),
        NewBreaks {
            broken: Vec::new(),
            dropped: Vec::new(),
            mutants_config: Some(
                "[profile.mutants]\ndefault-filter = \"not ((binary_id(main::suite) & test(=case)))\"\n".to_owned(),
            ),
        }
    );
}

#[test]
fn a_head_failure_missing_at_base_is_pr_added_and_fails() {
    // The base list does not name the id, so the pull request added the
    // test and the head broke it.
    let head = strings(&["main::suite new_case"]);
    assert_eq!(
        new_breaks(&head, &listed(&[])),
        NewBreaks {
            broken: head.clone(),
            dropped: Vec::new(),
            mutants_config: None,
        }
    );
}

#[test]
fn a_head_failure_unrunnable_at_base_is_dropped_not_failed() {
    assert_eq!(
        new_breaks(
            &strings(&["main::suite case"]),
            &listed(&[("main::suite case", BaseOutcome::Unrunnable)]),
        ),
        NewBreaks {
            broken: Vec::new(),
            dropped: strings(&["main::suite case"]),
            mutants_config: None,
        }
    );
}

#[test]
fn an_untestable_base_fails_every_head_failure_closed() {
    let head = strings(&["main::suite first", "main::suite second"]);
    assert_eq!(
        new_breaks(&head, &BaseResults::Untestable),
        NewBreaks {
            broken: head.clone(),
            dropped: Vec::new(),
            mutants_config: None,
        }
    );
}

#[test]
fn a_mixed_base_splits_broken_from_dropped_in_head_order() {
    let head = strings(&[
        "main::suite added",
        "main::suite old",
        "main::suite new",
        "main::suite skipped",
    ]);
    assert_eq!(
        new_breaks(
            &head,
            &listed(&[
                ("main::suite old", BaseOutcome::Failed),
                ("main::suite new", BaseOutcome::Passed),
                ("main::suite skipped", BaseOutcome::Unrunnable),
            ]),
        ),
        NewBreaks {
            broken: strings(&["main::suite added", "main::suite new"]),
            dropped: strings(&["main::suite skipped"]),
            mutants_config: None,
        }
    );
}

#[test]
fn base_red_failures_produce_an_exact_mutants_nextest_filter() {
    let head = strings(&["a::suite same", "b::suite same"]);
    assert_eq!(
        new_breaks(
            &head,
            &listed(&[
                ("a::suite same", BaseOutcome::Failed),
                ("b::suite same", BaseOutcome::Failed),
            ]),
        ),
        NewBreaks {
            broken: Vec::new(),
            dropped: Vec::new(),
            mutants_config: Some(
                "[profile.mutants]\ndefault-filter = \"not ((binary_id(a::suite) & test(=same)) | (binary_id(b::suite) & test(=same)))\"\n".to_owned(),
            ),
        }
    );
}

#[test]
fn no_head_failures_do_not_make_mutants_eligible() {
    assert!(new_breaks(&[], &listed(&[])).mutants_config.is_none());
}

#[test]
fn touched_retry_failures_do_not_make_base_red_mutants_eligible() {
    let breaks = new_breaks(
        &strings(&["main::suite base_red"]),
        &listed(&[("main::suite base_red", BaseOutcome::Failed)]),
    );
    assert!(breaks.mutants_config_for(false).is_some());
    assert!(breaks.mutants_config_for(true).is_none());
}

#[test]
fn mutants_config_escapes_filter_names_and_toml_strings() {
    let id = r#"bin a"b\c"#;
    assert_eq!(
        new_breaks(&strings(&[id]), &listed(&[(id, BaseOutcome::Failed)]),).mutants_config,
        Some(
            r#"[profile.mutants]
default-filter = "not ((binary_id(bin) & test(=a\\\"b\\\\c)))"
"#
            .to_owned(),
        )
    );
}

#[test]
fn a_newly_broken_failure_does_not_produce_a_mutants_filter() {
    let head = strings(&["main::suite base_red", "main::suite new_break"]);
    assert_eq!(
        new_breaks(
            &head,
            &listed(&[
                ("main::suite base_red", BaseOutcome::Failed),
                ("main::suite new_break", BaseOutcome::Passed),
            ]),
        ),
        NewBreaks {
            broken: strings(&["main::suite new_break"]),
            dropped: Vec::new(),
            mutants_config: None,
        }
    );
}

#[test]
fn head_failures_parse_to_exact_nextest_ids() {
    assert_eq!(
        parse_head_failures("main::suite case\n\nlib::other other\n"),
        Ok(strings(&["main::suite case", "lib::other other"]))
    );
    assert_eq!(
        parse_head_failures("main::suite  padded\n"),
        Ok(strings(&["main::suite padded"]))
    );
}

#[test]
fn head_failures_reject_a_line_that_is_not_an_id() {
    for text in ["lonely\n", "three part id\n", "pass\tmain::suite case\n"] {
        assert!(parse_head_failures(text).is_err(), "{text:?}");
    }
}

#[test]
fn base_outcomes_match_by_exact_binary_and_name() {
    // The same test name under another binary is another test: only the
    // exact `binary-id name` line decides, and an id the base list does
    // not name gets no line (the pull request added it).
    let head = strings(&["b fold::tests::first", "c fold::tests::first"]);
    assert_eq!(
        classify_base(
            &head,
            "a fold::tests::first\nb fold::tests::first\n",
            "",
            "b fold::tests::first\n",
        ),
        BTreeMap::from([("b fold::tests::first".to_owned(), BaseOutcome::Passed)]),
    );
}

#[test]
fn a_base_failure_beats_an_execution() {
    let head = strings(&["b fold::tests::first"]);
    assert_eq!(
        classify_base(
            &head,
            "b fold::tests::first\n",
            "b fold::tests::first\n",
            "b fold::tests::first\n",
        ),
        BTreeMap::from([("b fold::tests::first".to_owned(), BaseOutcome::Failed)]),
    );
}

#[test]
fn a_base_pass_on_retry_counts_as_a_pass() {
    // Executed without failing: the base passed, if only on retry, so a
    // retry never masks a head break.
    let head = strings(&["b fold::tests::first"]);
    assert_eq!(
        classify_base(
            &head,
            "b fold::tests::first\n",
            "",
            "b fold::tests::first\n",
        ),
        BTreeMap::from([("b fold::tests::first".to_owned(), BaseOutcome::Passed)]),
    );
}

#[test]
fn a_listed_but_unexecuted_id_is_unrunnable() {
    let head = strings(&["b fold::tests::first"]);
    assert_eq!(
        classify_base(&head, "b fold::tests::first\n", "", "",),
        BTreeMap::from([("b fold::tests::first".to_owned(), BaseOutcome::Unrunnable)]),
    );
}

#[test]
fn base_lists_skip_empty_lines() {
    let head = strings(&["b fold::tests::first"]);
    assert_eq!(
        classify_base(
            &head,
            "\nb fold::tests::first\n\n",
            "\n",
            "\nb fold::tests::first\n",
        ),
        BTreeMap::from([("b fold::tests::first".to_owned(), BaseOutcome::Passed)]),
    );
}

fn break_jobs() -> BTreeMap<String, bool> {
    BTreeMap::from([("test_linux".to_owned(), true)])
}

fn break_needs(result: &str) -> BTreeMap<String, String> {
    results(&[("select", "success"), ("test_linux", result)])
}

#[test]
fn ci_passes_when_every_head_failure_also_fails_at_base() {
    assert_eq!(
        verdict(
            &break_needs("failure"),
            &break_jobs(),
            &strings(&["main::suite old"]),
            &listed(&[("main::suite old", BaseOutcome::Failed)]),
            false,
        ),
        Vec::<String>::new()
    );
}

#[test]
fn ci_passes_when_every_head_failure_is_dropped_at_base() {
    assert_eq!(
        verdict(
            &break_needs("failure"),
            &break_jobs(),
            &strings(&["main::suite skipped"]),
            &listed(&[("main::suite skipped", BaseOutcome::Unrunnable)]),
            false,
        ),
        Vec::<String>::new()
    );
}

#[test]
fn ci_fails_listing_only_newly_broken_ids() {
    assert_eq!(
        verdict(
            &break_needs("failure"),
            &break_jobs(),
            &strings(&["main::suite new", "main::suite old"]),
            &listed(&[
                ("main::suite new", BaseOutcome::Passed),
                ("main::suite old", BaseOutcome::Failed),
            ]),
            false,
        ),
        vec!["test_linux: newly broken: main::suite new".to_owned()]
    );
}

#[test]
fn ci_fails_a_newly_broken_id_the_base_list_does_not_name() {
    assert_eq!(
        verdict(
            &break_needs("failure"),
            &break_jobs(),
            &strings(&["main::suite added"]),
            &listed(&[]),
            false,
        ),
        vec!["test_linux: newly broken: main::suite added".to_owned()]
    );
}

#[test]
fn ci_fails_closed_when_a_failed_leg_has_no_break_data() {
    assert_eq!(
        verdict(
            &break_needs("failure"),
            &break_jobs(),
            &[],
            &BaseResults::Untestable,
            false,
        ),
        vec!["test_linux: selected, but failure".to_owned()]
    );
}

#[test]
fn ci_passes_a_successful_leg_even_with_break_data() {
    assert_eq!(
        verdict(
            &break_needs("success"),
            &break_jobs(),
            &strings(&["main::suite new"]),
            &listed(&[("main::suite new", BaseOutcome::Passed)]),
            false,
        ),
        Vec::<String>::new()
    );
}

#[test]
fn ci_does_not_excuse_a_leg_the_selection_did_not_choose() {
    assert_eq!(
        verdict(
            &break_needs("failure"),
            &BTreeMap::from([("test_linux".to_owned(), false)]),
            &strings(&["main::suite old"]),
            &listed(&[("main::suite old", BaseOutcome::Failed)]),
            false,
        ),
        vec!["test_linux: not selected, but failure".to_owned()]
    );
}

#[test]
fn ci_keeps_a_touched_retry_failure_with_no_new_breaks() {
    // Every head failure also fails at the base, so nothing is newly
    // broken, but a touched test passed only on retry, which blocks the
    // merge (`docs/testing/running.md`, "Flaky tests").
    assert_eq!(
        verdict(
            &break_needs("failure"),
            &break_jobs(),
            &strings(&["main::suite old"]),
            &listed(&[("main::suite old", BaseOutcome::Failed)]),
            true,
        ),
        vec!["test_linux: touched test passed only on retry".to_owned()]
    );
}

#[test]
fn ci_reports_both_new_breaks_and_a_touched_retry() {
    assert_eq!(
        verdict(
            &break_needs("failure"),
            &break_jobs(),
            &strings(&["main::suite new", "main::suite old"]),
            &listed(&[
                ("main::suite new", BaseOutcome::Passed),
                ("main::suite old", BaseOutcome::Failed),
            ]),
            true,
        ),
        vec![
            "test_linux: newly broken: main::suite new".to_owned(),
            "test_linux: touched test passed only on retry".to_owned(),
        ]
    );
}

#[test]
fn ci_passes_a_successful_leg_despite_a_touched_retry_signal() {
    assert_eq!(
        verdict(
            &break_needs("success"),
            &break_jobs(),
            &strings(&["main::suite old"]),
            &listed(&[("main::suite old", BaseOutcome::Failed)]),
            true,
        ),
        Vec::<String>::new()
    );
}

#[test]
fn a_selftest_input_with_no_crate_to_test_selects_lint() {
    let inputs = "# note\nresearch/session-search/*\ncrates/*/tests/* ExampleFixture\nCargo.toml\n";
    let docs_plan = |path: &str, pull_request: bool| {
        let base = plan(
            "docs",
            &[],
            "pull_request",
            false,
            false,
            MutantPlanInput {
                labels: Vec::new(),
                head_ref: String::new(),
                count: 0,
                reuse: None,
            },
        );
        plan_with_selftest_inputs(base, pull_request, &[path.to_owned()], inputs).jobs["lint"]
    };
    assert!(docs_plan("research/session-search/a/b.md", true));
    assert!(docs_plan("Cargo.toml", true));
    assert!(!docs_plan("research/other/a.md", true));
    assert!(!docs_plan("crates/a/tests/b.md", true));
    assert!(!docs_plan("research/session-search/a.md", false));
}

#[test]
fn the_macos_tests_split_only_on_a_push_that_selects_main() {
    let cases = [
        ("push", &["log", "main"][..], Some(2)),
        ("push", &["log"][..], Some(1)),
        ("pull_request", &["main"][..], None),
    ];
    for (event, packages, macos_legs) in cases {
        let plan = plan(
            "crates",
            &strings(packages),
            event,
            false,
            false,
            MutantPlanInput {
                labels: Vec::new(),
                head_ref: String::new(),
                count: 0,
                reuse: None,
            },
        );
        assert_eq!(
            plan.jobs["test_macos_merge"],
            macos_legs == Some(2),
            "{event} {packages:?}"
        );
        // A pull request's legs come from its paths, added later.
        let Some(count) = macos_legs else { continue };
        let mut expected: Vec<TestLeg> = vec![("ubuntu-24.04-arm", None)];
        if count == 2 {
            expected.extend([("macos-26", Some((1, 2))), ("macos-26", Some((2, 2)))]);
        } else {
            expected.push(("macos-26", None));
        }
        assert_eq!(test_legs(&plan), expected, "{event} {packages:?}");
    }
}
