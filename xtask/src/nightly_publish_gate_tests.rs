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
fn a_tolerated_journey_failure_is_named() {
    let workflow = edited(
        JOURNEY_ID,
        &format!("{JOURNEY_ID}        continue-on-error: true\n"),
    );
    let found = failures(&workflow);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("journey-suite"), "{found:?}");
    assert!(found[0].contains("continue-on-error: true"), "{found:?}");
}

#[test]
fn a_tolerance_set_to_false_is_still_named() {
    let workflow = edited(
        JOURNEY_ID,
        &format!("{JOURNEY_ID}        continue-on-error: false\n"),
    );
    assert_eq!(failures(&workflow).len(), 1);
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
    }
}

#[test]
fn a_report_step_with_no_guard_is_named() {
    let bare = "      - name: Upload the journey report files\n";
    let found = failures(&edited(UPLOAD_IF, bare));
    assert_eq!(found.len(), 1, "{found:?}");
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
        assert_eq!(found.len(), 1, "{guard}: {found:?}");
        assert!(found[0].contains(&format!("if: {guard}")), "{found:?}");
    }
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

#[test]
fn a_failing_journey_skips_the_publish_and_still_reports() {
    assert!(!publish_runs(JourneyOutcome::Fail));
    assert!(report_runs(JourneyOutcome::Fail));
}

#[test]
fn a_passing_journey_publishes_and_reports() {
    assert!(publish_runs(JourneyOutcome::Pass));
    assert!(report_runs(JourneyOutcome::Pass));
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
