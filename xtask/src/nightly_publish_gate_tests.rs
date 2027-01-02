use super::*;

fn real_workflow() -> String {
    include_str!("../../.github/workflows/release.yml").to_owned()
}

fn real_doc() -> String {
    include_str!("../../docs/ci.md").to_owned()
}

/// A doc that states the nightly sentence, so workflow tests judge only the workflow.
fn good_doc() -> String {
    format!("## The journey suite\n\n{DOC_SENTENCE}\n")
}

/// The real workflow with `from` replaced by `to`, which must occur once.
fn edited(from: &str, to: &str) -> String {
    let workflow = real_workflow();
    assert_eq!(workflow.matches(from).count(), 1, "{from:?} is not unique");
    workflow.replace(from, to)
}

const JOURNEY_ID: &str = "        id: journey_suite\n";
const COMPUTE_IF: &str = "      - name: Compute journey streak metadata\n        if: always() && steps.journey_suite.outcome != 'skipped'\n";
const UPLOAD_IF: &str = "      - name: Upload the journey report files\n        if: always() && steps.journey_suite.outcome != 'skipped'\n";
/// The nightly's publish step header, up to a line no other job's copy has.
const PUBLISH_HEAD: &str = "      - name: Create the draft, upload every asset, publish last\n        env:\n          GH_TOKEN: ${{ github.token }}\n        run: |\n          pack=\"$GITHUB_WORKSPACE/scripts/release-pack\"\n          cd \"$RUNNER_TEMP/release\" || exit 1\n          # A nightly writes no CHANGELOG.md section and requires none:\n";

fn failures(workflow: &str) -> Vec<String> {
    check(workflow, &good_doc()).unwrap()
}

#[test]
fn the_real_workflow_stops_the_publish_on_a_journey_failure() {
    assert_eq!(failures(&real_workflow()), Vec::<String>::new());
}

#[test]
fn a_tolerated_journey_failure_lets_the_publish_run() {
    let workflow = edited(
        JOURNEY_ID,
        &format!("{JOURNEY_ID}        continue-on-error: true\n"),
    );
    let found = failures(&workflow);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains(PUBLISH_STEP), "{found:?}");
    assert!(
        found[0].contains("runs when the journey fails"),
        "{found:?}"
    );
}

#[test]
fn a_tolerance_set_to_false_changes_nothing() {
    let workflow = edited(
        JOURNEY_ID,
        &format!("{JOURNEY_ID}        continue-on-error: false\n"),
    );
    assert_eq!(failures(&workflow), Vec::<String>::new());
}

#[test]
fn an_unsupported_tolerance_is_an_error() {
    let workflow = edited(
        JOURNEY_ID,
        &format!("{JOURNEY_ID}        continue-on-error: ${{{{ inputs.x }}}}\n"),
    );
    assert!(check(&workflow, &good_doc()).is_err());
}

#[test]
fn a_report_step_without_always_is_named() {
    for (block, name) in [
        (COMPUTE_IF, "Compute journey streak metadata"),
        (UPLOAD_IF, "Upload the journey report files"),
    ] {
        let without = block.replace("if: always() && ", "if: ");
        let found = failures(&edited(block, &without));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains(name), "{found:?}");
        assert!(found[0].contains("when the journey fails"), "{found:?}");
    }
}

#[test]
fn a_report_step_with_no_guard_is_named() {
    let bare = "      - name: Upload the journey report files\n";
    let found = failures(&edited(UPLOAD_IF, bare));
    assert_eq!(found.len(), 1, "{found:?}");
}

#[test]
fn a_report_step_that_runs_only_on_failure_is_named() {
    let guarded = UPLOAD_IF.replace("always() && ", "failure() && ");
    let found = failures(&edited(UPLOAD_IF, &guarded));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("when the journey passes"), "{found:?}");
}

#[test]
fn a_report_guard_that_is_not_the_supported_one_is_an_error() {
    for tail in [
        " && false",
        " || true",
        " && steps.other.outcome != 'skipped'",
    ] {
        let guarded = UPLOAD_IF.replace("!= 'skipped'\n", &format!("!= 'skipped'{tail}\n"));
        let workflow = edited(UPLOAD_IF, &guarded);
        assert!(check(&workflow, &good_doc()).is_err(), "{tail}");
    }
}

#[test]
fn a_report_guard_with_a_trailing_expression_after_the_literal_is_an_error() {
    let guarded = UPLOAD_IF.replace("!= 'skipped'\n", "!= 'failure' || 'x' == 'y'\n");
    let workflow = edited(UPLOAD_IF, &guarded);
    assert!(check(&workflow, &good_doc()).is_err());
}

#[test]
fn a_publish_step_guarded_by_always_or_failure_is_named() {
    for guard in ["always()", "failure()"] {
        let guarded = PUBLISH_HEAD.replacen(
            "\n        env:",
            &format!("\n        if: {guard}\n        env:"),
            1,
        );
        let workflow = edited(PUBLISH_HEAD, &guarded);
        let found = failures(&workflow);
        assert!(!found.is_empty(), "{guard}");
        assert!(
            found
                .iter()
                .any(|f| f.contains("runs when the journey fails")),
            "{guard}: {found:?}"
        );
    }
}

#[test]
fn a_publish_step_moved_before_the_journey_is_named() {
    let workflow = real_workflow();
    let job = workflow.find("  nightly-publish:\n").unwrap();
    let start = job
        + workflow[job..]
            .find("      - name: Create the draft")
            .unwrap();
    let end = start
        + workflow[start..]
            .find("      - name: Delete the draft")
            .unwrap();
    let journey = job
        + workflow[job..]
            .find("      - name: journey-suite\n")
            .unwrap();
    assert!(journey < start);
    let moved = format!(
        "{}{}{}{}",
        &workflow[..journey],
        &workflow[start..end],
        &workflow[journey..start],
        &workflow[end..]
    );
    let found = failures(&moved);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].contains("runs when the journey fails"),
        "{found:?}"
    );
}

#[test]
fn widened_permissions_are_named() {
    let workflow = edited(
        "      contents: write\n      actions: read\n    # The deployment itself",
        "      contents: write\n      actions: read\n      issues: write\n    # The deployment itself",
    );
    let found = failures(&workflow);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("permissions"), "{found:?}");
}

#[test]
fn a_missing_job_or_step_is_an_error_not_a_pass() {
    let renamed_job = edited("  nightly-publish:\n", "  nightly-publishing:\n");
    assert!(check(&renamed_job, &good_doc()).is_err());
    let renamed_step = edited("      - name: journey-suite\n", "      - name: journeys\n");
    assert!(check(&renamed_step, &good_doc()).is_err());
    let renamed_report = edited(UPLOAD_IF, &UPLOAD_IF.replace("Upload the", "Send the"));
    assert!(check(&renamed_report, &good_doc()).is_err());
}

#[test]
fn a_duplicated_step_is_an_error() {
    let workflow = edited(
        "      - name: journey-suite\n",
        "      - name: journey-suite\n        run: true\n      - name: journey-suite\n",
    );
    assert!(check(&workflow, &good_doc()).is_err());
}

#[test]
fn a_tab_is_an_error() {
    let workflow = edited(JOURNEY_ID, &format!("{JOURNEY_ID}\t\n"));
    assert!(check(&workflow, &good_doc()).is_err());
}

fn ran(workflow: &str, outcome: JourneyOutcome, name: &str) -> bool {
    let steps = run(workflow, outcome).unwrap();
    let hits: Vec<_> = steps.iter().filter(|(step, _)| step == name).collect();
    assert_eq!(hits.len(), 1, "{name}: {steps:?}");
    hits[0].1
}

#[test]
fn a_failing_journey_skips_the_publish_and_still_reports() {
    let workflow = real_workflow();
    assert!(!ran(&workflow, JourneyOutcome::Fail, PUBLISH_STEP));
    for name in REPORT_STEPS {
        assert!(ran(&workflow, JourneyOutcome::Fail, name), "{name}");
    }
}

#[test]
fn a_passing_journey_publishes_and_reports() {
    let workflow = real_workflow();
    assert!(ran(&workflow, JourneyOutcome::Pass, PUBLISH_STEP));
    for name in REPORT_STEPS {
        assert!(ran(&workflow, JourneyOutcome::Pass, name), "{name}");
    }
}

#[test]
fn the_real_doc_states_the_nightly_blocks_the_publish() {
    assert_eq!(doc_failures(&real_doc()), Vec::<String>::new());
}

#[test]
fn the_doc_sentence_counts_across_a_line_break() {
    let wrapped = DOC_SENTENCE.replace("failure stops", "failure\nstops");
    assert!(doc_failures(&wrapped).is_empty());
}

#[test]
fn the_old_doc_sentence_is_named() {
    let found = doc_failures(&format!("{DOC_SENTENCE} {OLD_DOC_SENTENCE}"));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("still says"), "{found:?}");
    assert_eq!(doc_failures(OLD_DOC_SENTENCE).len(), 2);
}

#[test]
fn a_repeated_or_missing_doc_sentence_is_named() {
    assert_eq!(doc_failures("").len(), 1);
    let twice = format!("{DOC_SENTENCE} {DOC_SENTENCE}");
    let found = doc_failures(&twice);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("has 2"), "{found:?}");
}

#[test]
fn a_doc_failure_is_reported_by_check() {
    let found = check(&real_workflow(), "").unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
}

const HISTORICAL_REACHABILITY_WORKFLOW: &str = r#"jobs:
  nightly-preflight:
    if: github.event_name == 'schedule'
  preflight:
    if: github.event_name == 'push'
  build:
    needs: nightly-preflight
  publish:
    needs: [preflight, build]
    if: needs.preflight.outputs.version-changed == 'true'
"#;

const TRIGGER_REACHABILITY_WORKFLOW: &str = r#"jobs:
  preflight:
    if: github.event_name == 'push'
  nightly-preflight:
    if: (github.event_name == 'schedule' || github.event_name == 'workflow_dispatch') && inputs.rehearse != true
  publish:
    needs: preflight
    if: needs.preflight.outputs.version-changed == 'true'
  nightly-publish:
    needs: nightly-preflight
    if: needs.nightly-preflight.outputs.nightly-needed == 'publish'
"#;

#[test]
fn the_release_workflow_keeps_every_publish_path_reachable() {
    let workflow = real_workflow();
    assert_eq!(
        check_release_publish_reachability(&workflow).unwrap(),
        Vec::<String>::new()
    );
    let jobs = parse_workflow_jobs(&workflow).unwrap();
    for job in &jobs {
        for dependency in &job.needs {
            assert!(
                find_job(&jobs, dependency).is_some(),
                "{} needs {dependency}",
                job.id
            );
        }
    }
    let stable = TRIGGER_PATHS[0];
    let publish = find_job(&jobs, "publish").unwrap();
    assert_eq!(
        publish.needs,
        ["preflight", "candidate-files", "linux-x86_64-benchmarks"]
    );
    for candidate in ["success", "failure", "skipped", "cancelled"] {
        for benchmark in ["success", "failure", "skipped", "cancelled"] {
            for advisory in ["success", "failure", "skipped"] {
                let statuses = std::collections::HashMap::from([
                    ("preflight".to_owned(), "success".to_owned()),
                    ("candidate-files".to_owned(), candidate.to_owned()),
                    ("linux-x86_64-benchmarks".to_owned(), benchmark.to_owned()),
                    ("benchmark-linux".to_owned(), advisory.to_owned()),
                    ("benchmark-macos".to_owned(), advisory.to_owned()),
                    ("nightly-preflight".to_owned(), "skipped".to_owned()),
                    ("nightly-build".to_owned(), "skipped".to_owned()),
                    ("macos-sign".to_owned(), "skipped".to_owned()),
                ]);
                assert_eq!(
                    evaluate_job_condition(
                        publish.condition.as_deref(),
                        stable,
                        &statuses,
                        &publish.needs
                    )
                    .unwrap(),
                    candidate == "success" && benchmark == "success",
                    "candidate={candidate}, benchmark={benchmark}, advisory={advisory}"
                );
                for id in [
                    "linux-x86_64-benchmarks",
                    "benchmark-linux",
                    "benchmark-macos",
                ] {
                    let job = find_job(&jobs, id).unwrap();
                    assert_eq!(
                        evaluate_job_condition(
                            job.condition.as_deref(),
                            stable,
                            &statuses,
                            &job.needs
                        )
                        .unwrap(),
                        candidate == "success",
                        "{id}, candidate={candidate}"
                    );
                }
            }
        }
    }
    let noop = TriggerPath {
        version_changed: false,
        ..stable
    };
    let statuses = std::collections::HashMap::from([
        ("preflight".to_owned(), "success".to_owned()),
        ("candidate-files".to_owned(), "success".to_owned()),
        ("linux-x86_64-benchmarks".to_owned(), "success".to_owned()),
    ]);
    assert!(
        !evaluate_job_condition(
            publish.condition.as_deref(),
            noop,
            &statuses,
            &publish.needs
        )
        .unwrap()
    );
}

#[test]
fn the_historical_unconditional_publish_is_rejected_on_skipped_upstream_jobs() {
    let found = check_release_publish_reachability(HISTORICAL_REACHABILITY_WORKFLOW).unwrap();
    assert!(
        found.iter().any(|finding| {
            finding.contains("publish on trigger path 'stable version push'")
                && finding.contains("skipped upstream job 'nightly-preflight'")
        }),
        "{found:?}"
    );
}

#[test]
fn trigger_paths_separate_stable_nightly_and_rehearsal_jobs() {
    let found = check_release_publish_reachability(TRIGGER_REACHABILITY_WORKFLOW).unwrap();
    for expected in [
        "publish on trigger path 'nightly schedule' has skipped upstream job 'preflight'",
        "publish on trigger path 'nightly dispatch' has skipped upstream job 'preflight'",
        "publish on trigger path 'rehearsal dispatch' has skipped upstream job 'preflight'",
        "nightly-publish on trigger path 'stable version push' has skipped upstream job 'nightly-preflight'",
        "nightly-publish on trigger path 'rehearsal dispatch' has skipped upstream job 'nightly-preflight'",
    ] {
        assert!(
            found.iter().any(|finding| {
                finding == &format!("{expected} without a leading status function")
            }),
            "{found:?}"
        );
    }
    assert!(
        !found.iter().any(|finding| {
            finding.starts_with(
            "publish on trigger path 'stable version push' has skipped upstream job 'preflight'",
        ) || finding.starts_with(
            "nightly-publish on trigger path 'nightly schedule' has skipped upstream job",
        ) || finding.starts_with(
            "nightly-publish on trigger path 'nightly dispatch' has skipped upstream job",
        )
        }),
        "{found:?}"
    );
}

const STABLE_PUBLISH_STEP_IF: &str = "always() && needs.preflight.outputs.version-changed == 'true' && needs.preflight.result == 'success' && needs.publish.result != 'success'";

#[test]
fn the_stable_publish_check_fails_only_for_a_selected_release_that_did_not_publish() {
    let workflow = real_workflow();
    let jobs = parse_workflow_jobs(&workflow).unwrap();
    let job = find_job(&jobs, "stable-release-publish-check").unwrap();
    assert_eq!(job.needs, ["preflight", "publish"]);
    assert_eq!(
        job.condition.as_deref(),
        Some("always() && inputs.site_only != true")
    );
    let stable_job = workflow
        .split_once("  stable-release-publish-check:\n")
        .map(|(_, remainder)| remainder)
        .unwrap();
    let stable_job_flat = stable_job.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        stable_job_flat.contains(&format!("if: >- {STABLE_PUBLISH_STEP_IF} run: |")),
        "{stable_job_flat}"
    );

    let cases = [
        ("true", "success", "success", false),
        ("true", "success", "failure", true),
        ("true", "success", "skipped", true),
        ("true", "success", "cancelled", true),
        ("false", "success", "skipped", false),
        ("", "skipped", "skipped", false),
        ("", "failure", "skipped", false),
    ];
    for (version_changed, preflight_result, publish_result, expected) in cases {
        let statuses = std::collections::HashMap::from([
            ("preflight".to_owned(), preflight_result.to_owned()),
            ("publish".to_owned(), publish_result.to_owned()),
        ]);
        let path = TriggerPath {
            name: "stable condition case",
            event: "push",
            rehearse: false,
            version_changed: version_changed == "true",
            nightly_publish: false,
            candidate: false,
            site_only: false,
        };
        assert_eq!(
            evaluate_job_condition(Some(STABLE_PUBLISH_STEP_IF), path, &statuses, &job.needs,)
                .unwrap(),
            expected,
            "version_changed={version_changed:?}, preflight={preflight_result}, publish={publish_result}"
        );
    }
}

#[test]
fn malformed_release_job_graphs_fail_closed() {
    for workflow in [
        "not jobs:\n",
        "jobs:\n  other:\n    if: true\n",
        "jobs:\n  publish:\n    needs: missing\n",
        "jobs:\n  publish:\n    needs: publish\n",
        "jobs:\n  publish:\n    if: unsupported.value\n",
    ] {
        assert!(
            check_release_publish_reachability(workflow).is_err(),
            "{workflow}"
        );
    }
}

struct TemporaryWorkflow(std::path::PathBuf);

impl TemporaryWorkflow {
    fn new(contents: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let directory = loop {
            let index = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let directory = std::env::temp_dir().join(format!(
                "fiber-release-publish-reachability-{}-{index}",
                std::process::id()
            ));
            match std::fs::create_dir(&directory) {
                Ok(()) => break directory,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create temporary workflow directory: {error}"),
            }
        };
        std::fs::write(directory.join("release.yml"), contents)
            .expect("write temporary release workflow");
        Self(directory)
    }

    fn argument(&self) -> String {
        self.0.join("release.yml").to_string_lossy().into_owned()
    }
}

impl Drop for TemporaryWorkflow {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).expect("remove temporary workflow directory");
    }
}

#[test]
fn release_publish_command_routes_default_and_explicit_workflow_paths() {
    let default = TemporaryWorkflow::new(&real_workflow());
    let default_workflow = default.0.join(WORKFLOW);
    std::fs::create_dir_all(default_workflow.parent().unwrap()).unwrap();
    std::fs::write(&default_workflow, real_workflow()).unwrap();
    let original_directory = std::env::current_dir().unwrap();
    std::env::set_current_dir(&default.0).unwrap();
    let default_result = release_publish_reachability(&[]);
    std::env::set_current_dir(original_directory).unwrap();
    assert!(default_result.unwrap());

    let valid = TemporaryWorkflow::new(&real_workflow());
    let historical = TemporaryWorkflow::new(HISTORICAL_REACHABILITY_WORKFLOW);
    assert!(release_publish_reachability(&[valid.argument()]).unwrap());
    assert!(!release_publish_reachability(&[historical.argument()]).unwrap());
    assert!(release_publish_reachability(&["one".into(), "two".into()]).is_err());
}

#[test]
fn release_reachability_observes_job_status_dependencies() {
    let successful_chain = r#"jobs:
  build:
    if: true
  publish:
    needs: build
  site:
    needs: publish
"#;
    assert_eq!(
        check_release_publish_reachability(successful_chain).unwrap(),
        Vec::<String>::new()
    );

    let implicitly_skipped_chain = r#"jobs:
  site:
    needs: publish
  publish:
    needs: build
  build:
    needs: preflight
  preflight:
    if: github.event_name == 'push'
"#;
    let findings = check_release_publish_reachability(implicitly_skipped_chain).unwrap();
    assert!(
        findings.iter().any(|finding| {
            finding
                == "site on trigger path 'nightly schedule' has skipped upstream job 'publish' without a leading status function"
        }),
        "{findings:?}"
    );

    let status_function_chain = r#"jobs:
  site:
    needs: publish
  publish:
    needs: preflight
    if: always()
  preflight:
    if: github.event_name == 'push'
"#;
    let findings = check_release_publish_reachability(status_function_chain).unwrap();
    assert!(
        findings.iter().any(|finding| {
            finding
                == "site on trigger path 'nightly schedule' has skipped upstream job 'preflight' without a leading status function"
        }),
        "{findings:?}"
    );
}

#[test]
fn workflow_parser_reads_comments_multiline_needs_and_folded_conditions() {
    let workflow = r#"jobs:
# comments before and between jobs do not end the jobs mapping
  preflight:
  release-job:
  consumer:
    needs:
      - preflight

      # blank lines and comments do not end a needs list
      - release-job
    if: >-
      success() &&

      # folded-condition comments are ignored
      needs.preflight.result == 'success'
  publish:
    needs: [consumer, 'release-job']
# a root-level comment is still part of the jobs document
"#;
    let jobs = parse_workflow_jobs(workflow).unwrap();
    assert_eq!(
        jobs.iter().map(|job| job.id.as_str()).collect::<Vec<_>>(),
        ["preflight", "release-job", "consumer", "publish"]
    );
    assert_eq!(jobs[2].needs, ["preflight", "release-job"]);
    assert_eq!(
        jobs[2].condition.as_deref(),
        Some("success() && needs.preflight.result == 'success'")
    );
    assert_eq!(jobs[3].needs, ["consumer", "release-job"]);

    let only_publish = parse_workflow_jobs("jobs:\n  publish:\n").unwrap();
    assert_eq!(only_publish.len(), 1);
    assert_eq!(only_publish[0].id, "publish");
}

#[test]
fn workflow_parser_distinguishes_bracketed_and_scalar_needs_values() {
    for (value, expected) in [
        ("[preflight]", "preflight"),
        ("[preflight", "[preflight"),
        ("preflight]", "preflight]"),
        ("preflight", "preflight"),
    ] {
        let workflow = format!("jobs:\n  publish:\n    needs: {value}\n");
        let jobs = parse_workflow_jobs(&workflow).unwrap();
        assert_eq!(jobs[0].needs, [expected], "{value:?}");
    }
}

#[test]
fn workflow_job_and_dependency_ids_reject_empty_and_invalid_names() {
    for line in [
        "  :",
        "  bad.id:",
        "  publish: trailing text",
        "   nested:",
        "publish:",
    ] {
        assert_eq!(job_id(line), None, "{line:?}");
    }
    assert_eq!(job_id("  publish:"), Some("publish"));
    assert_eq!(job_id("  release-job: # comment"), Some("release-job"));

    for line in ["      - ", "      - bad.id", "     - preflight"] {
        assert_eq!(dependency_id(line), None, "{line:?}");
    }
    assert_eq!(dependency_id("      - release-job"), Some("release-job"));
}

#[test]
fn job_conditions_cover_negation_success_and_text_truthiness() {
    let path = TRIGGER_PATHS[0];
    let no_statuses = std::collections::HashMap::new();
    assert!(!evaluate_job_condition(Some("!true"), path, &no_statuses, &[]).unwrap());
    assert!(!evaluate_job_condition(Some("!!false"), path, &no_statuses, &[]).unwrap());
    assert!(evaluate_job_condition(Some("!!true"), path, &no_statuses, &[]).unwrap());

    let needs = ["preflight".to_owned()];
    let succeeded =
        std::collections::HashMap::from([("preflight".to_owned(), "success".to_owned())]);
    let skipped = std::collections::HashMap::from([("preflight".to_owned(), "skipped".to_owned())]);
    assert!(evaluate_job_condition(Some("success()"), path, &succeeded, &needs).unwrap());
    assert!(!evaluate_job_condition(Some("success()"), path, &skipped, &needs).unwrap());

    let nightly_path = TriggerPath {
        name: "nightly expression case",
        event: "schedule",
        rehearse: false,
        version_changed: false,
        nightly_publish: true,
        candidate: false,
        site_only: false,
    };
    let nightly_needs = ["nightly-preflight".to_owned()];
    let nightly_succeeded =
        std::collections::HashMap::from([("nightly-preflight".to_owned(), "success".to_owned())]);
    let nightly_failed =
        std::collections::HashMap::from([("nightly-preflight".to_owned(), "failure".to_owned())]);
    let output = "needs.nightly-preflight.outputs.nightly-needed";
    assert!(
        evaluate_job_condition(
            Some(output),
            nightly_path,
            &nightly_succeeded,
            &nightly_needs
        )
        .unwrap()
    );
    assert!(
        !evaluate_job_condition(Some(output), nightly_path, &nightly_failed, &nightly_needs)
            .unwrap()
    );
    assert!(
        !evaluate_job_condition(
            Some("needs.nightly-preflight.outputs.nightly-needed == 'publish'"),
            nightly_path,
            &nightly_failed,
            &nightly_needs,
        )
        .unwrap()
    );
}

#[test]
fn job_condition_names_and_output_pairs_are_parsed_strictly() {
    let path = TRIGGER_PATHS[0];
    let statuses = std::collections::HashMap::new();
    assert_eq!(
        evaluate_job_condition(Some("$"), path, &statuses, &[]).unwrap_err(),
        "unsupported job condition near \"$\""
    );
    assert_eq!(
        evaluate_job_condition(Some("_private"), path, &statuses, &[]).unwrap_err(),
        "unsupported condition value \"_private\""
    );
    for expression in [
        "needs.publish.outputs.version-changed",
        "needs.preflight.outputs.nightly-needed",
    ] {
        assert!(
            evaluate_job_condition(Some(expression), path, &statuses, &[]).is_err(),
            "{expression}"
        );
    }
}

#[test]
fn status_functions_require_a_status_name_and_parentheses() {
    let path = TRIGGER_PATHS[0];
    let statuses = std::collections::HashMap::new();

    assert_eq!(
        evaluate_job_condition(Some("success()"), path, &statuses, &[]),
        Ok(true)
    );
    assert_eq!(
        evaluate_job_condition(Some("success"), path, &statuses, &[]),
        Err("unsupported condition value \"success\"".to_owned())
    );
    assert_eq!(
        evaluate_job_condition(Some("deploy()"), path, &statuses, &[]),
        Err("unsupported condition value \"deploy\"".to_owned())
    );
}

/// A rerun of a failed deploy uploads again, so each Pages upload and its
/// deploy must name one artifact per attempt.
#[test]
fn every_pages_deploy_names_its_attempts_upload() {
    let workflow = real_workflow();
    let mut jobs: Vec<String> = Vec::new();
    for line in workflow.lines() {
        if line.starts_with("  ") && !line.starts_with("   ") && line.ends_with(':') {
            jobs.push(String::new());
        }
        if let Some(job) = jobs.last_mut() {
            job.push_str(line);
            job.push('\n');
        }
    }
    let input = |job: &str, action: &str, key: &str| {
        let (_, after) = job.split_once(action)?;
        let step = after.split("\n      - ").next()?;
        step.lines()
            .find_map(|l| l.trim().strip_prefix(key))
            .map(|v| v.trim().to_owned())
    };
    let pairs: Vec<&String> = jobs
        .iter()
        .filter(|j| j.contains("actions/deploy-pages@"))
        .collect();
    assert!(!pairs.is_empty(), "no Pages deploy job found");
    for job in pairs {
        let title = job.lines().next().unwrap_or_default().trim();
        let upload = input(job, "actions/upload-pages-artifact@", "name:");
        let deploy = input(job, "actions/deploy-pages@", "artifact_name:");
        assert!(
            upload
                .as_deref()
                .is_some_and(|n| n.contains("${{ github.run_attempt }}")),
            "{title} upload name is not per attempt: {upload:?}"
        );
        assert_eq!(upload, deploy, "{title} deploys another artifact");
    }
}

/// The jobs that run on `path`, with `preset` results kept. `nightly-failure`
/// is left out: its guard is outside the subset, and only a schedule runs it.
fn jobs_run(path: TriggerPath, preset: &[(&str, &str)]) -> Vec<String> {
    let jobs = parse_workflow_jobs(&real_workflow()).unwrap();
    let pending = jobs
        .iter()
        .map(|job| job.id.clone())
        .filter(|id| id != "nightly-failure")
        .collect();
    let preset = preset
        .iter()
        .map(|(id, result)| ((*id).to_owned(), (*result).to_owned()))
        .collect();
    let statuses = job_statuses(&jobs, path, pending, preset).unwrap();
    let mut ran: Vec<_> = statuses
        .into_iter()
        .filter(|(_, result)| result == "success")
        .map(|(id, _)| id)
        .collect();
    ran.sort();
    ran
}

fn trigger_path(name: &str) -> TriggerPath {
    *TRIGGER_PATHS.iter().find(|path| path.name == name).unwrap()
}

#[test]
fn a_site_only_dispatch_deploys_the_site_and_nothing_else() {
    let site_only = trigger_path("site-only dispatch");
    assert_eq!(jobs_run(site_only, &[]), ["nightly-site"]);
    for combined in [
        TriggerPath {
            rehearse: true,
            ..site_only
        },
        TriggerPath {
            candidate: true,
            ..site_only
        },
    ] {
        assert_eq!(jobs_run(combined, &[]), Vec::<String>::new());
    }
}

#[test]
fn a_nightly_deploys_the_site_only_after_its_publish_succeeds() {
    for name in ["nightly schedule", "nightly dispatch"] {
        let path = trigger_path(name);
        let site = "nightly-site".to_owned();
        assert!(jobs_run(path, &[]).contains(&site), "{name}");
        let failed = jobs_run(path, &[("nightly-publish", "failure")]);
        assert!(!failed.contains(&site), "{name}: {failed:?}");
    }
}
