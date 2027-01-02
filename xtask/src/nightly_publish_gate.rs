//! The nightly publish gate (`docs/ci.md`, "The journey suite"): in
//! `release.yml`, a failing journey stops the `nightly-publish` job before its
//! publish step, and the report steps still run. It reads a fixed structural
//! subset of the workflow and fails closed on anything else. Tests run it
//! over the real workflow and doc, so a change that tolerates a journey
//! failure again fails the xtask tests.

/// The workflow the check reads, relative to the working directory.
pub(crate) const WORKFLOW: &str = ".github/workflows/release.yml";
#[cfg(test)]
const JOB: &str = "nightly-publish";
#[cfg(test)]
const JOURNEY_STEP: &str = "journey-suite";
/// Steps that report the journey and so run whatever its outcome.
#[cfg(test)]
const REPORT_STEPS: [&str; 2] = [
    "Compute journey streak metadata",
    "Upload the journey report files",
];
#[cfg(test)]
const PUBLISH_STEP: &str = "Create the draft, upload every asset, publish last";
/// The token scopes the job holds; the gate must not need more.
#[cfg(test)]
const PERMISSIONS: [&str; 2] = ["contents: write", "actions: read"];
/// What the doc says about the nightly (`docs/ci.md`, "The journey suite").
#[cfg(test)]
pub(crate) const DOC_SENTENCE: &str = "In the nightly, a failure stops the publish and reports.";
#[cfg(test)]
pub(crate) const OLD_DOC_SENTENCE: &str =
    "In the nightly, a failure reports and does not stop the publish.";

/// A journey run's result as the `nightly-publish` job sees it: the test
/// double for the journey step.
#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum JourneyOutcome {
    Pass,
    Fail,
}

/// Every step of the job in order, with whether it runs when the journey step
/// ends as `outcome`. The workflow decides: step order, `if:` guards and
/// `continue-on-error:` are evaluated as GitHub Actions does. Err when a
/// guard or tolerance is outside the subset this reads.
#[cfg(test)]
pub(crate) fn run(workflow: &str, outcome: JourneyOutcome) -> Result<Vec<(String, bool)>, String> {
    let job = job_lines(workflow)?;
    let steps = steps(&job)?;
    let mut failed = false;
    let mut outcomes: Vec<(String, &str)> = Vec::new();
    let mut ran = Vec::new();
    for s in &steps {
        let guard = property(s, "if:").map_or("success()", |g| g["if:".len()..].trim());
        let runs = guard_holds(guard, failed, &outcomes)?;
        let name = property(s, "name:").map_or_else(
            || s[0].text.to_owned(),
            |n| n["name:".len()..].trim().to_owned(),
        );
        let result = if !runs {
            "skipped"
        } else if name == JOURNEY_STEP && matches!(outcome, JourneyOutcome::Fail) {
            "failure"
        } else {
            "success"
        };
        if result == "failure" && !tolerated(s)? {
            failed = true;
        }
        if let Some(id) = property(s, "id:") {
            outcomes.push((id["id:".len()..].trim().to_owned(), result));
        }
        ran.push((name, runs));
    }
    Ok(ran)
}

/// Whether the step's failure is tolerated: `continue-on-error: true`.
#[cfg(test)]
fn tolerated(step: &Step<'_>) -> Result<bool, String> {
    match property(step, "continue-on-error:").map(|v| v["continue-on-error:".len()..].trim()) {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(other) => Err(format!(
            "{WORKFLOW}: `continue-on-error: {other}` in {JOB} is outside the supported subset"
        )),
    }
}

/// Whether an `if:` guard holds: `&&` of `always()`, `success()`,
/// `failure()` and `steps.<id>.outcome ==|!= '<outcome>'`. A guard with no
/// status function gets the implicit `success() &&`. Any other term is Err.
#[cfg(test)]
fn guard_holds(guard: &str, failed: bool, outcomes: &[(String, &str)]) -> Result<bool, String> {
    let mut status_function = false;
    let mut holds = true;
    for term in guard.split(" && ").map(str::trim) {
        holds &= match term {
            "always()" => {
                status_function = true;
                true
            }
            "success()" => {
                status_function = true;
                !failed
            }
            "failure()" => {
                status_function = true;
                failed
            }
            _ => outcome_term(term, outcomes)?,
        };
    }
    Ok(holds && (status_function || !failed))
}

/// `steps.<id>.outcome == '<outcome>'` or `!=`; the literal is one quoted
/// word, so `'a' || 'b' == 'c'` is Err.
#[cfg(test)]
fn outcome_term(term: &str, outcomes: &[(String, &str)]) -> Result<bool, String> {
    let unsupported =
        || format!("{WORKFLOW}: condition `{term}` in {JOB} is outside the supported subset");
    let rest = term.strip_prefix("steps.").ok_or_else(unsupported)?;
    let (id, rest) = rest.split_once(".outcome ").ok_or_else(unsupported)?;
    let (equal, literal) = match (rest.strip_prefix("== "), rest.strip_prefix("!= ")) {
        (Some(literal), _) => (true, literal),
        (_, Some(literal)) => (false, literal),
        _ => return Err(unsupported()),
    };
    let literal = literal
        .strip_prefix('\'')
        .and_then(|l| l.strip_suffix('\''))
        .filter(|l| !l.contains('\''))
        .ok_or_else(unsupported)?;
    let outcome = outcomes
        .iter()
        .find(|(known, _)| known == id)
        .map(|(_, outcome)| *outcome)
        .ok_or_else(unsupported)?;
    Ok(equal == (outcome == literal))
}

/// Failures, sorted, one line each; empty when, run over the workflow with a
/// failing and a passing journey, the report steps run on both, the publish
/// step runs only on the pass, the permissions are the two the job holds, and
/// `ci_doc` states it. Err when the workflow is outside the structural subset
/// it reads.
#[cfg(test)]
pub(crate) fn check(workflow: &str, ci_doc: &str) -> Result<Vec<String>, String> {
    let job = job_lines(workflow)?;
    let mut failures = Vec::new();
    let steps = steps(&job)?;
    for name in [JOURNEY_STEP, PUBLISH_STEP].into_iter().chain(REPORT_STEPS) {
        step(&steps, name)?;
    }
    for (outcome, label, publishes) in [
        (JourneyOutcome::Fail, "fails", false),
        (JourneyOutcome::Pass, "passes", true),
    ] {
        let ran = run(workflow, outcome)?;
        let runs = |name: &str| ran.iter().any(|(step, runs)| step == name && *runs);
        for name in REPORT_STEPS {
            if !runs(name) {
                failures.push(format!(
                    "{WORKFLOW}: report step \"{name}\" in {JOB} does not run when the journey {label}, so its report is lost"
                ));
            }
        }
        if runs(PUBLISH_STEP) != publishes {
            let verdict = if publishes { "does not run" } else { "runs" };
            failures.push(format!(
                "{WORKFLOW}: publish step \"{PUBLISH_STEP}\" in {JOB} {verdict} when the journey {label}; only a passing journey publishes"
            ));
        }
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
#[cfg(test)]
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
#[cfg(test)]
struct Line<'a> {
    indent: usize,
    text: &'a str,
}

/// The lines of the `nightly-publish` job, under its key.
#[cfg(test)]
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
#[cfg(test)]
type Step<'a> = Vec<&'a Line<'a>>;

/// The steps under the job's `steps:` key, split at their `- ` markers.
#[cfg(test)]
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
#[cfg(test)]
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
#[cfg(test)]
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
#[cfg(test)]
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

const REACHABILITY_TARGETS: [&str; 5] = [
    "publish",
    "nightly-publish",
    "candidate-publish",
    "site",
    "release-lower",
];

#[derive(Clone, Copy)]
struct TriggerPath {
    name: &'static str,
    event: &'static str,
    rehearse: bool,
    version_changed: bool,
    nightly_publish: bool,
    candidate: bool,
    site_only: bool,
}

const TRIGGER_PATHS: [TriggerPath; 8] = [
    TriggerPath {
        name: "stable version push",
        event: "push",
        rehearse: false,
        version_changed: true,
        nightly_publish: false,
        candidate: false,
        site_only: false,
    },
    TriggerPath {
        name: "nightly schedule",
        event: "schedule",
        rehearse: false,
        version_changed: false,
        nightly_publish: true,
        candidate: false,
        site_only: false,
    },
    TriggerPath {
        name: "nightly dispatch",
        event: "workflow_dispatch",
        rehearse: false,
        version_changed: false,
        nightly_publish: true,
        candidate: false,
        site_only: false,
    },
    TriggerPath {
        name: "scheduled no-publish run",
        event: "schedule",
        rehearse: false,
        version_changed: false,
        nightly_publish: false,
        candidate: false,
        site_only: false,
    },
    TriggerPath {
        name: "dispatch no-publish run",
        event: "workflow_dispatch",
        rehearse: false,
        version_changed: false,
        nightly_publish: false,
        candidate: false,
        site_only: false,
    },
    TriggerPath {
        name: "candidate dispatch",
        event: "workflow_dispatch",
        rehearse: false,
        version_changed: false,
        nightly_publish: false,
        candidate: true,
        site_only: false,
    },
    TriggerPath {
        name: "rehearsal dispatch",
        event: "workflow_dispatch",
        rehearse: true,
        version_changed: false,
        nightly_publish: false,
        candidate: false,
        site_only: false,
    },
    TriggerPath {
        name: "site-only dispatch",
        event: "workflow_dispatch",
        rehearse: false,
        version_changed: false,
        nightly_publish: false,
        candidate: false,
        site_only: true,
    },
];

#[derive(Debug)]
struct WorkflowJob {
    id: String,
    needs: Vec<String>,
    condition: Option<String>,
}

/// Runs the release reachability check over WORKFLOW or the supplied path.
pub(crate) fn release_publish_reachability(args: &[String]) -> Result<bool, String> {
    let path = match args {
        [] => WORKFLOW,
        [path] => path,
        _ => return Err("usage: cargo xtask release-publish-reachability [WORKFLOW]".to_owned()),
    };
    let workflow =
        std::fs::read_to_string(path).map_err(|error| format!("cannot read {path}: {error}"))?;
    let findings = check_release_publish_reachability(&workflow)?;
    if findings.is_empty() {
        println!("release-publish-reachability: PASS");
        Ok(true)
    } else {
        for finding in findings {
            eprintln!("release-publish-reachability: {finding}");
        }
        Ok(false)
    }
}

fn check_release_publish_reachability(workflow: &str) -> Result<Vec<String>, String> {
    let jobs = parse_workflow_jobs(workflow)?;
    let targets: Vec<_> = REACHABILITY_TARGETS
        .iter()
        .filter(|target| jobs.iter().any(|job| job.id == **target))
        .copied()
        .collect();
    if targets.is_empty() {
        return Err("no publish-type jobs were found".to_owned());
    }

    let mut findings = Vec::new();
    let order: std::collections::HashMap<_, _> = jobs
        .iter()
        .enumerate()
        .map(|(index, job)| (job.id.as_str(), index))
        .collect();
    for trigger in TRIGGER_PATHS {
        let mut required = std::collections::HashSet::new();
        for target in &targets {
            let ancestors = job_ancestors(target, &jobs)?;
            required.insert((*target).to_owned());
            required.extend(ancestors);
        }

        let statuses = job_statuses(&jobs, trigger, required, Default::default())?;

        for target in &targets {
            let target_job = find_job(&jobs, target)
                .ok_or_else(|| format!("publish-type job {target:?} disappeared"))?;
            if starts_with_status_function(target_job.condition.as_deref()) {
                continue;
            }
            let mut skipped = Vec::new();
            for job_id in job_ancestors(target, &jobs)? {
                if statuses
                    .get(&job_id)
                    .is_some_and(|status| status == "skipped")
                {
                    let job = find_job(&jobs, &job_id)
                        .ok_or_else(|| format!("job needs unknown job {job_id:?}"))?;
                    skipped.push(job);
                }
            }
            skipped.sort_by_key(|job| order.get(job.id.as_str()).copied().unwrap_or(usize::MAX));
            if let Some(job) = skipped.first() {
                findings.push(format!(
                    "{} on trigger path '{}' has skipped upstream job '{}' without a leading status function",
                    target_job.id, trigger.name, job.id
                ));
            }
        }
    }
    Ok(findings)
}

/// The result of each job in `pending` on one trigger path. A result already
/// in `statuses` is kept, so a caller can set a job's failure.
fn job_statuses(
    jobs: &[WorkflowJob],
    trigger: TriggerPath,
    mut pending: std::collections::HashSet<String>,
    mut statuses: std::collections::HashMap<String, String>,
) -> Result<std::collections::HashMap<String, String>, String> {
    pending.retain(|id| !statuses.contains_key(id));
    while !pending.is_empty() {
        let mut progressed = false;
        for job in jobs {
            if !pending.contains(&job.id)
                || job
                    .needs
                    .iter()
                    .any(|dependency| !statuses.contains_key(dependency))
            {
                continue;
            }
            let dependencies_succeeded = job.needs.iter().all(|dependency| {
                statuses
                    .get(dependency)
                    .is_some_and(|status| status == "success")
            });
            let status = if !starts_with_status_function(job.condition.as_deref())
                && !dependencies_succeeded
            {
                "skipped"
            } else if evaluate_job_condition(
                job.condition.as_deref(),
                trigger,
                &statuses,
                &job.needs,
            )? {
                "success"
            } else {
                "skipped"
            };
            statuses.insert(job.id.clone(), status.to_owned());
            pending.remove(&job.id);
            progressed = true;
        }
        if !progressed {
            return Err("job needs contain a cycle or unresolved dependency".to_owned());
        }
    }
    Ok(statuses)
}

fn parse_workflow_jobs(workflow: &str) -> Result<Vec<WorkflowJob>, String> {
    let source_lines: Vec<_> = workflow.lines().collect();
    let Some(jobs_start) = source_lines.iter().position(|line| *line == "jobs:") else {
        return Err(format!("{WORKFLOW} has no jobs mapping"));
    };
    let mut lines = source_lines
        .iter()
        .copied()
        .skip(jobs_start)
        .skip(1)
        .peekable();
    let mut jobs = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut current: Option<WorkflowJob> = None;
    while let Some(line) = lines.next() {
        if !line.is_empty() && !line.starts_with(' ') && !line.trim_start().starts_with('#') {
            break;
        }
        if let Some(id) = job_id(line) {
            if !seen.insert(id.to_owned()) {
                return Err(format!("duplicate job id {id:?}"));
            }
            if let Some(job) = current.take() {
                jobs.push(job);
            }
            current = Some(WorkflowJob {
                id: id.to_owned(),
                needs: Vec::new(),
                condition: None,
            });
            continue;
        }
        let Some(job) = current.as_mut() else {
            continue;
        };
        if let Some(value) = line.strip_prefix("    needs:") {
            let value = value.trim();
            if value.starts_with('[') && value.ends_with(']') {
                let dependencies = value
                    .strip_prefix('[')
                    .and_then(|value| value.strip_suffix(']'))
                    .ok_or_else(|| format!("malformed needs list in {WORKFLOW}"))?;
                job.needs = dependencies
                    .split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(unquote)
                    .map(str::to_owned)
                    .collect();
            } else if !value.is_empty() {
                job.needs = vec![unquote(value).to_owned()];
            } else {
                let mut dependencies = Vec::new();
                while let Some(dependency_line) = lines.peek().copied() {
                    if let Some(dependency) = dependency_id(dependency_line) {
                        dependencies.push(dependency.to_owned());
                        if lines.next().is_none() {
                            break;
                        }
                    } else if dependency_line.trim().is_empty()
                        || dependency_line.trim_start().starts_with('#')
                    {
                        if lines.next().is_none() {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                job.needs = dependencies;
            }
            continue;
        }
        if let Some(value) = line.strip_prefix("    if:") {
            let value = value.trim();
            if matches!(value, ">" | ">-" | ">+" | "|" | "|-" | "|+") {
                let mut parts = Vec::new();
                while let Some(block_line) = lines.next_if(|block_line| {
                    block_line.trim().is_empty()
                        || block_line.len() - block_line.trim_start_matches(' ').len() >= 6
                }) {
                    if !block_line.trim().is_empty() && !block_line.trim_start().starts_with('#') {
                        parts.push(block_line.trim().to_owned());
                    }
                }
                job.condition = Some(parts.join(" "));
            } else {
                job.condition = (!value.is_empty()).then(|| value.to_owned());
            }
        }
    }
    if let Some(job) = current {
        jobs.push(job);
    }
    if jobs.is_empty() {
        return Err(format!("{WORKFLOW} has no jobs mapping"));
    }
    if !jobs.iter().any(|job| job.id == "publish") {
        return Err(format!("{WORKFLOW} has no publish job"));
    }
    Ok(jobs)
}

fn job_id(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("  ")?;
    if rest.starts_with(' ') {
        return None;
    }
    let (id, suffix) = rest.split_once(':')?;
    let valid_id = !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    (valid_id && (suffix.trim().is_empty() || suffix.trim_start().starts_with('#'))).then_some(id)
}

fn dependency_id(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("      - ")?;
    let id = rest.trim();
    (!id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')))
    .then_some(id)
}

fn unquote(value: &str) -> &str {
    value
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
        .or_else(|| {
            value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
        })
        .unwrap_or(value)
}

fn find_job<'a>(jobs: &'a [WorkflowJob], id: &str) -> Option<&'a WorkflowJob> {
    jobs.iter().find(|job| job.id == id)
}

fn job_ancestors(
    id: &str,
    jobs: &[WorkflowJob],
) -> Result<std::collections::BTreeSet<String>, String> {
    fn visit(
        id: &str,
        jobs: &[WorkflowJob],
        seen: &mut std::collections::BTreeSet<String>,
    ) -> Result<(), String> {
        let job = find_job(jobs, id).ok_or_else(|| format!("job needs unknown job {id:?}"))?;
        for dependency in &job.needs {
            if seen.insert(dependency.clone()) {
                visit(dependency, jobs, seen)?;
            }
        }
        Ok(())
    }
    let mut seen = std::collections::BTreeSet::new();
    visit(id, jobs, &mut seen)?;
    Ok(seen)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ExpressionValue {
    Bool(bool),
    Text(String),
}

impl ExpressionValue {
    fn truthy(&self) -> bool {
        match self {
            Self::Bool(value) => *value,
            Self::Text(value) => !value.is_empty(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ExpressionToken {
    And,
    Or,
    Equal,
    NotEqual,
    Not,
    Open,
    Close,
    Literal(String),
    Name(String),
}

fn expression_tokens(expression: &str) -> Result<Vec<ExpressionToken>, String> {
    let value = strip_expression(expression);
    let mut characters = value.char_indices().peekable();
    let mut tokens = Vec::new();
    while let Some((position, character)) = characters.next() {
        if character.is_ascii_whitespace() {
            continue;
        }
        let paired = match (character, characters.peek().map(|(_, next)| *next)) {
            ('&', Some('&')) => Some(ExpressionToken::And),
            ('|', Some('|')) => Some(ExpressionToken::Or),
            ('=', Some('=')) => Some(ExpressionToken::Equal),
            ('!', Some('=')) => Some(ExpressionToken::NotEqual),
            _ => None,
        };
        if let Some(token) = paired {
            if characters.next().is_none() {
                return Err("incomplete paired job condition operator".to_owned());
            }
            tokens.push(token);
            continue;
        }
        match character {
            '!' => tokens.push(ExpressionToken::Not),
            '(' => tokens.push(ExpressionToken::Open),
            ')' => tokens.push(ExpressionToken::Close),
            quote @ ('\'' | '"') => {
                let mut literal = String::new();
                let mut closed = false;
                for (_, next) in characters.by_ref() {
                    if next == quote {
                        closed = true;
                        break;
                    }
                    literal.push(next);
                }
                if !closed {
                    let near = value.get(position..).unwrap_or(value);
                    return Err(format!("unsupported job condition near {near:?}"));
                }
                tokens.push(ExpressionToken::Literal(literal));
            }
            name_start if name_start.is_ascii_alphabetic() || name_start == '_' => {
                let mut name = String::from(name_start);
                while let Some((_, next)) = characters.peek().copied() {
                    if !next.is_ascii_alphanumeric() && !matches!(next, '_' | '.' | '-') {
                        break;
                    }
                    let Some((_, next)) = characters.next() else {
                        break;
                    };
                    name.push(next);
                }
                tokens.push(ExpressionToken::Name(name));
            }
            _ => {
                let near = value.get(position..).unwrap_or(value);
                return Err(format!("unsupported job condition near {near:?}"));
            }
        }
    }
    Ok(tokens)
}

fn strip_expression(expression: &str) -> &str {
    let value = expression.trim();
    value
        .strip_prefix("${{")
        .and_then(|value| value.strip_suffix("}}"))
        .map_or(value, str::trim)
}

fn starts_with_status_function(expression: Option<&str>) -> bool {
    let Some(expression) = expression else {
        return false;
    };
    let value = strip_expression(expression);
    ["always", "success", "failure", "cancelled"]
        .iter()
        .any(|name| {
            value
                .strip_prefix(name)
                .is_some_and(|rest| rest.trim_start().starts_with('('))
        })
}

fn evaluate_job_condition(
    expression: Option<&str>,
    path: TriggerPath,
    statuses: &std::collections::HashMap<String, String>,
    needs: &[String],
) -> Result<bool, String> {
    let Some(expression) = expression else {
        return Ok(true);
    };
    let tokens = expression_tokens(expression)?;
    let mut parser = ExpressionParser {
        tokens,
        cursor: 0,
        path,
        statuses,
        needs,
    };
    let result = parser.disjunction()?.truthy();
    if parser.cursor != parser.tokens.len() {
        let token = parser.tokens.get(parser.cursor).map_or_else(
            || "<end of condition>".to_owned(),
            |token| format!("{token:?}"),
        );
        return Err(format!("unexpected token {token} in job condition"));
    }
    Ok(result)
}

struct ExpressionParser<'a> {
    tokens: Vec<ExpressionToken>,
    cursor: usize,
    path: TriggerPath,
    statuses: &'a std::collections::HashMap<String, String>,
    needs: &'a [String],
}

impl ExpressionParser<'_> {
    fn disjunction(&mut self) -> Result<ExpressionValue, String> {
        let mut result = self.conjunction()?.truthy();
        while self.peek() == Some(&ExpressionToken::Or) {
            self.next_token()?;
            let right = self.conjunction()?.truthy();
            result |= right;
        }
        Ok(ExpressionValue::Bool(result))
    }

    fn conjunction(&mut self) -> Result<ExpressionValue, String> {
        let mut result = self.negation()?.truthy();
        while self.peek() == Some(&ExpressionToken::And) {
            self.next_token()?;
            let right = self.negation()?.truthy();
            result &= right;
        }
        Ok(ExpressionValue::Bool(result))
    }

    fn negation(&mut self) -> Result<ExpressionValue, String> {
        if self.peek() == Some(&ExpressionToken::Not) {
            self.next_token()?;
            return Ok(ExpressionValue::Bool(!self.negation()?.truthy()));
        }
        let left = self.primary()?;
        match self.peek() {
            Some(ExpressionToken::Equal) => {
                self.next_token()?;
                Ok(ExpressionValue::Bool(left == self.primary()?))
            }
            Some(ExpressionToken::NotEqual) => {
                self.next_token()?;
                Ok(ExpressionValue::Bool(left != self.primary()?))
            }
            _ => Ok(left),
        }
    }

    fn primary(&mut self) -> Result<ExpressionValue, String> {
        let token = self.next_token()?;
        match token {
            ExpressionToken::Open => {
                let value = self.disjunction()?;
                self.expect(ExpressionToken::Close)?;
                Ok(value)
            }
            ExpressionToken::Literal(value) => Ok(ExpressionValue::Text(value)),
            ExpressionToken::Name(name) => {
                if ["always", "success", "failure", "cancelled"].contains(&name.as_str())
                    && self.peek() == Some(&ExpressionToken::Open)
                {
                    self.next_token()?;
                    self.expect(ExpressionToken::Close)?;
                    return Ok(ExpressionValue::Bool(match name.as_str() {
                        "always" => true,
                        "success" => self.needs.iter().all(|dependency| {
                            self.statuses
                                .get(dependency)
                                .is_some_and(|status| status == "success")
                        }),
                        _ => false,
                    }));
                }
                self.atom(&name)
            }
            ExpressionToken::And
            | ExpressionToken::Or
            | ExpressionToken::Equal
            | ExpressionToken::NotEqual
            | ExpressionToken::Not
            | ExpressionToken::Close => Err(format!(
                "expected a value in job condition, found {token:?}"
            )),
        }
    }

    fn atom(&self, name: &str) -> Result<ExpressionValue, String> {
        if name == "github.event_name" {
            return Ok(ExpressionValue::Text(self.path.event.to_owned()));
        }
        if name == "inputs.rehearse" {
            return Ok(ExpressionValue::Bool(self.path.rehearse));
        }
        if name == "inputs.site_only" {
            return Ok(ExpressionValue::Bool(self.path.site_only));
        }
        if matches!(
            name,
            "inputs.candidate_commit" | "inputs.candidate_version" | "inputs.candidate_build"
        ) {
            let value = if self.path.candidate { "set" } else { "" };
            return Ok(ExpressionValue::Text(value.to_owned()));
        }
        if name == "true" {
            return Ok(ExpressionValue::Bool(true));
        }
        if name == "false" {
            return Ok(ExpressionValue::Bool(false));
        }
        if let Some(rest) = name.strip_prefix("needs.") {
            let parts: Vec<_> = rest.split('.').collect();
            if let [dependency, "result"] = parts.as_slice() {
                return self
                    .statuses
                    .get(*dependency)
                    .cloned()
                    .map(ExpressionValue::Text)
                    .ok_or_else(|| {
                        format!("condition references unresolved job result {dependency:?}")
                    });
            }
            if let [dependency, "outputs", output] = parts.as_slice() {
                if *dependency == "preflight" && *output == "version-changed" {
                    let selected = self
                        .statuses
                        .get(*dependency)
                        .is_some_and(|status| status == "success")
                        && self.path.version_changed;
                    return Ok(ExpressionValue::Text(
                        if selected { "true" } else { "false" }.to_owned(),
                    ));
                }
                if *dependency == "nightly-preflight" && *output == "nightly-needed" {
                    if self
                        .statuses
                        .get(*dependency)
                        .is_none_or(|status| status != "success")
                    {
                        return Ok(ExpressionValue::Text(String::new()));
                    }
                    return Ok(ExpressionValue::Text(if self.path.nightly_publish {
                        "publish".to_owned()
                    } else {
                        "skip".to_owned()
                    }));
                }
                return Err(format!("unsupported job output reference {name:?}"));
            }
            return Err(format!("unsupported needs reference {name:?}"));
        }
        Err(format!("unsupported condition value {name:?}"))
    }

    fn peek(&self) -> Option<&ExpressionToken> {
        self.tokens.get(self.cursor)
    }

    fn next_token(&mut self) -> Result<ExpressionToken, String> {
        let Some(token) = self.tokens.get(self.cursor).cloned() else {
            return Err("incomplete job condition".to_owned());
        };
        self.cursor += 1;
        Ok(token)
    }

    fn expect(&mut self, expected: ExpressionToken) -> Result<(), String> {
        let actual = self.next_token()?;
        if actual == expected {
            Ok(())
        } else {
            Err(format!(
                "expected {expected:?} in job condition, found {actual:?}"
            ))
        }
    }
}

#[cfg(test)]
#[path = "nightly_publish_gate_tests.rs"]
mod tests;
