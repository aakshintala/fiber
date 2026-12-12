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
