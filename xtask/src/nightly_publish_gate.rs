//! The nightly publish gate (`docs/ci.md`, "The journey suite"): in
//! `release.yml`, a failing journey stops the `nightly-publish` job before its
//! publish step, and the report steps still run. It reads a fixed structural
//! subset of the workflow and fails closed on anything else. Tests run it
//! over the real workflow and doc, so a change that tolerates a journey
//! failure again fails the xtask tests.

/// The workflow the check reads, relative to the working directory.
pub(crate) const WORKFLOW: &str = ".github/workflows/release.yml";
const JOB: &str = "nightly-publish";
const JOURNEY_STEP: &str = "journey-suite";
/// Steps that report the journey and so run whatever its outcome.
const REPORT_STEPS: [&str; 2] = [
    "Compute journey streak metadata",
    "Upload the journey report files",
];
const PUBLISH_STEP: &str = "Create the draft, upload every asset, publish last";
/// The token scopes the job holds; the gate must not need more.
const PERMISSIONS: [&str; 2] = ["contents: write", "actions: read"];
/// What the doc says about the nightly (`docs/ci.md`, "The journey suite").
pub(crate) const DOC_SENTENCE: &str = "In the nightly, a failure stops the publish and reports.";
pub(crate) const OLD_DOC_SENTENCE: &str =
    "In the nightly, a failure reports and does not stop the publish.";

/// A journey run's result as the `nightly-publish` job sees it.
#[derive(Clone, Copy)]
pub(crate) enum JourneyOutcome {
    Pass,
    Fail,
}

/// Whether the publish step runs: a failed step fails the job, so every
/// later step without `always()` or `failure()` is skipped.
pub(crate) fn publish_runs(outcome: JourneyOutcome) -> bool {
    matches!(outcome, JourneyOutcome::Pass)
}

/// Whether the report steps run: they carry `always()`.
pub(crate) fn report_runs(_outcome: JourneyOutcome) -> bool {
    true
}

/// Failures, sorted, one line each; empty when the journey step fails the
/// job, the report steps run on every outcome, the publish step runs only on
/// success, the permissions are the two the job holds, and `ci_doc` states it.
/// Err when the workflow is outside the structural subset it reads.
pub(crate) fn check(workflow: &str, ci_doc: &str) -> Result<Vec<String>, String> {
    let job = job_lines(workflow)?;
    let mut failures = Vec::new();
    let steps = steps(&job)?;
    let journey = step(&steps, JOURNEY_STEP)?;
    if let Some(line) = property(journey, "continue-on-error:") {
        failures.push(format!(
            "{WORKFLOW}: step {JOURNEY_STEP} in {JOB} carries `{line}`, so a failing journey no longer stops the publish; delete it"
        ));
    }
    for name in REPORT_STEPS {
        let guard = property(step(&steps, name)?, "if:").unwrap_or_default();
        if !guard.starts_with("if: always()") {
            failures.push(format!(
                "{WORKFLOW}: report step \"{name}\" in {JOB} has no `if: always()`, so a failing journey skips its report"
            ));
        }
    }
    if let Some(guard) = property(step(&steps, PUBLISH_STEP)?, "if:") {
        failures.push(format!(
            "{WORKFLOW}: publish step \"{PUBLISH_STEP}\" in {JOB} carries `{guard}`, so it can run after a failing journey; delete it"
        ));
    }
    if permissions(&job)? != PERMISSIONS {
        failures.push(format!(
            "{WORKFLOW}: {JOB} permissions are not exactly {PERMISSIONS:?}"
        ));
    }
    failures.extend(doc_failures(ci_doc));
    failures.sort();
    Ok(failures)
}

/// The doc failures: the new sentence once, the old one never. Line breaks
/// in the doc are whitespace.
fn doc_failures(ci_doc: &str) -> Vec<String> {
    let flat = ci_doc.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut failures = Vec::new();
    let count = flat.matches(DOC_SENTENCE).count();
    if count != 1 {
        failures.push(format!(
            "docs/ci.md: \"The journey suite\" must state \"{DOC_SENTENCE}\" exactly once; it has {count}"
        ));
    }
    if flat.contains(OLD_DOC_SENTENCE) {
        failures.push(format!(
            "docs/ci.md: \"The journey suite\" still says \"{OLD_DOC_SENTENCE}\""
        ));
    }
    failures
}

/// A non-blank, non-comment line with its indent.
struct Line<'a> {
    indent: usize,
    text: &'a str,
}

/// The lines of the `nightly-publish` job, under its key.
fn job_lines(workflow: &str) -> Result<Vec<Line<'_>>, String> {
    let mut job = Vec::new();
    let mut inside = false;
    let mut found = false;
    for raw in workflow.lines() {
        if raw.contains('\t') {
            return Err(format!("{WORKFLOW}: a tab is in the workflow"));
        }
        let body = raw.trim_start_matches(' ');
        if body.is_empty() || body.starts_with('#') {
            continue;
        }
        let indent = raw.len() - body.len();
        if indent == 2 {
            inside = body == format!("{JOB}:");
            found |= inside;
            continue;
        }
        if indent <= 2 {
            inside = false;
        }
        if inside {
            job.push(Line { indent, text: body });
        }
    }
    if !found {
        return Err(format!("{WORKFLOW}: no {JOB} job at two-space indent"));
    }
    Ok(job)
}

/// One step: its lines, the `- ` marker line first.
type Step<'a> = Vec<&'a Line<'a>>;

/// The steps under the job's `steps:` key, split at their `- ` markers.
fn steps<'a>(job: &'a [Line<'a>]) -> Result<Vec<Step<'a>>, String> {
    let mut steps: Vec<Step<'a>> = Vec::new();
    let mut in_steps = false;
    for line in job {
        if line.indent == 4 {
            in_steps = line.text == "steps:";
            continue;
        }
        if !in_steps {
            continue;
        }
        if line.indent == 6 && line.text.starts_with("- ") {
            steps.push(vec![line]);
        } else if let Some(current) = steps.last_mut() {
            current.push(line);
        } else {
            return Err(format!(
                "{WORKFLOW}: {JOB} has a line before its first step"
            ));
        }
    }
    if steps.is_empty() {
        return Err(format!("{WORKFLOW}: {JOB} has no steps"));
    }
    Ok(steps)
}

/// The step whose `name:` is `name`; Err unless exactly one.
fn step<'a, 'b>(steps: &'b [Step<'a>], name: &str) -> Result<&'b Step<'a>, String> {
    let wanted = format!("name: {name}");
    let mut matched = steps.iter().filter(|s| {
        s.iter().any(|line| {
            (line.indent == 8 && line.text == wanted)
                || (line.indent == 6 && line.text == format!("- {wanted}"))
        })
    });
    let first = matched.next();
    if matched.next().is_some() {
        return Err(format!("{WORKFLOW}: {JOB} has two steps named {name}"));
    }
    first.ok_or_else(|| format!("{WORKFLOW}: {JOB} has no step named {name}"))
}

/// The step's own property line starting with `key` (not one nested under
/// `with:` or `env:`), including a marker line such as `- if: ...`.
fn property<'a>(step: &Step<'a>, key: &str) -> Option<&'a str> {
    step.iter().find_map(|line| {
        let text = match line.indent {
            8 => line.text,
            6 => line.text.strip_prefix("- ")?,
            _ => return None,
        };
        text.starts_with(key).then_some(text)
    })
}

/// The job's `permissions:` entries, in order.
fn permissions<'a>(job: &'a [Line<'a>]) -> Result<Vec<&'a str>, String> {
    let mut entries = Vec::new();
    let mut inside = false;
    let mut found = false;
    for line in job {
        if line.indent == 4 {
            inside = line.text == "permissions:";
            found |= inside;
        } else if inside && line.indent == 6 {
            entries.push(line.text);
        }
    }
    if !found {
        return Err(format!("{WORKFLOW}: {JOB} has no permissions block"));
    }
    Ok(entries)
}

#[cfg(test)]
#[path = "nightly_publish_gate_tests.rs"]
mod tests;
