//! `cargo xtask bench-report`: judges the benchmark harness's result files
//! against the budget table in `docs/performance.md` and writes the pull
//! request comment. Exact, memory, paging growth-ratio and gated timing
//! budgets fail the run; timings without an eligible class gate stay advisory
//! with their reason ("When a budget is exceeded"). When a gated timing row
//! breaches on a pull request, the job remeasures that row alone, 4 more
//! samples per side, and judges the median of all 7 (`--remeasure`,
//! `--head-extra`, `--base-extra`). The comment also names the stripped binary's size each
//! compared file records, and the head-minus-base change when both record
//! one. Ceilings are read from the table at run time; an exact row's
//! formula is code here, so its cell text is pinned. On a pull request the
//! live base feeds only the timing columns; memory and exact rows compare
//! against the backstop's stored results for the base commit.

use serde_json::Value;

use crate::rules::{section, table_rows};

mod attach;
mod judge;
mod lower;
mod results;

use std::collections::BTreeSet;

use self::judge::{
    Base, Check, Line, MEASURED, NOT_MEASURED, TEN_TURNS_BUDGET, TEN_TURNS_SKIP_NOTE,
    TIMING_WORKLOADS, head_skipped_rows, judge, ten_turns_skipped,
};
#[cfg(test)]
use self::judge::{Quantity, ceiling};
#[cfg(test)]
use self::results::median;
use self::results::{merge_remeasure, parse_results};

/// The comment's first line, which the posting job finds it by.
pub(crate) const MARKER: &str = "<!-- fiber-benchmarks -->";
/// The idle window on a pull request, in seconds ("Measuring").
const MIN_IDLE_SECS: u64 = 10;

/// The run's trigger, from `GITHUB_EVENT_NAME`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Event {
    /// Head and base are both measured; timings compare them.
    PullRequest,
    /// The backstop on `main`: the head alone.
    Push,
}

impl Event {
    pub(crate) fn parse(name: &str) -> Result<Self, String> {
        match name {
            "pull_request" => Ok(Self::PullRequest),
            "push" => Ok(Self::Push),
            other => Err(format!("--event must be pull_request or push, not {other}")),
        }
    }
}

/// The verdict and the comment that shows it.
#[derive(Debug)]
pub(crate) struct Report {
    /// Every broken budget, head self-check and table mismatch; empty passes.
    pub(crate) failures: Vec<String>,
    /// Markdown whose first line is `MARKER`.
    pub(crate) comment: String,
    /// The `--skip-rows` value for the remeasure run: every
    /// `TIMING_WORKLOADS` entry but the breached rows. `Some` only on a
    /// pull request with at least one breached timing row; the CLI writes
    /// it to `--remeasure`.
    pub(crate) remeasure_skip: Option<String>,
}

/// The backstop's stored results for the base or its nearest stored
/// ancestor: the commit they are from, and the file's text or why it could
/// not be read.
pub(crate) struct Stored {
    pub(crate) commit: String,
    pub(crate) text: Result<String, String>,
}

/// Lowers measured ceilings using the exact release-commit report, rounded
/// up and bounded by recorded class ceilings. Missing or mismatched
/// evidence returns the input document unchanged.
pub(crate) fn release_lower(
    commit: &str,
    document: &str,
    report_commit: Option<&str>,
    report: Option<&str>,
) -> Result<(String, String), String> {
    let evidence = match (report_commit, report) {
        (Some(commit), Some(report)) => Some(lower::Evidence { commit, report }),
        (None, None) => None,
        _ => return Err("--report and its commit sidecar must be read together".to_owned()),
    };
    let outcome = lower::lower(commit, document, evidence)?;
    Ok((outcome.document, outcome.message))
}

/// Judges `head` (and `base` on a pull request) against the budget table in
/// `performance`, the text of `docs/performance.md`. `base` is the base
/// result file's text, or why it could not be read. `stored` is the
/// backstop's stored results the memory and exact rows compare against.
/// `base_commit` names the commit the base binary is from. Test-only: the
/// CLI judges through `report_with_extra`, while the unit tests pin the
/// first pass through this shorthand.
#[cfg(test)]
pub(crate) fn report(
    performance: &str,
    head: &str,
    base: Option<Result<String, String>>,
    stored: Option<Stored>,
    event: Event,
    base_commit: &str,
) -> Report {
    report_with_extra(performance, head, base, stored, event, base_commit, None)
}

/// The pair the comment's CPU, size and metadata lines read: the merged
/// results once the extras merged cleanly, else the first pass's. Only the
/// second pass's verdict lines carry the merged timing medians, so which
/// pair this selects changes no line the comment prints.
// Exempt: the arm choice changes no line the comment prints: `cpu_lines` and
// `size_lines` read the same values from the merged pair as from the first
// pass, and `comment` reads none of the fields `merge_pair` changes.
#[cfg_attr(false, mutants::skip)]
fn comment_views<'a>(
    head: Option<&'a results::Results>,
    base: &'a Base,
    merged_head: Option<&'a results::Results>,
    merged_base: Option<&'a Base>,
) -> (Option<&'a results::Results>, &'a Base) {
    match (merged_head, merged_base) {
        (Some(head), Some(base)) => (Some(head), base),
        _ => (head, base),
    }
}

/// Judges like `report`, then, when `extra` carries the remeasure run's
/// files and the first pass breached gated timing rows, merges the extra
/// samples and judges again on all samples. `extra` holds the head extra
/// file's text and, when the base was remeasured, the base extra file's
/// text or why it could not be read. The first pass's breached rows decide
/// which timing metrics merge; memory failures from the first pass are kept
/// in the second verdict; any problem with the extra files keeps the first
/// pass and adds a `remeasure:` failure.
pub(crate) fn report_with_extra(
    performance: &str,
    head: &str,
    base: Option<Result<String, String>>,
    stored: Option<Stored>,
    event: Event,
    base_commit: &str,
    extra: Option<(String, Option<Result<String, String>>)>,
) -> Report {
    let mut failures = Vec::new();
    let head = match parse_results(head) {
        Ok(results) => Some(results),
        Err(e) => {
            failures.push(format!("head results: {e}"));
            None
        }
    };
    // The stored results feed only over-at-base, and only on a pull
    // request: the backstop must fail on a budget the base fails.
    let (stored_results, stored_why): (Option<results::Results>, Option<String>) =
        match (event, &stored) {
            (Event::PullRequest, Some(stored)) => match &stored.text {
                Ok(text) => match parse_results(text) {
                    Ok(results) => (Some(results), None),
                    Err(e) => (None, Some(e)),
                },
                Err(e) => (None, Some(e.clone())),
            },
            (Event::Push, _) | (_, None) => (None, None),
        };
    if let Some(results) = &head {
        failures.extend(results.failures.iter().map(|f| format!("self-check: {f}")));
        if results.idle_secs < MIN_IDLE_SECS {
            failures.push(format!(
                "idle window of {} s, expected at least {MIN_IDLE_SECS} s",
                results.idle_secs
            ));
        }
    }
    let base = match (event, base) {
        (Event::Push, _) => Base::None,
        (Event::PullRequest, None) => {
            failures.push("a pull request run needs --base".to_owned());
            Base::Failed("no base file".to_owned())
        }
        (Event::PullRequest, Some(Err(e))) => Base::Failed(e),
        (Event::PullRequest, Some(Ok(text))) => match parse_results(&text) {
            Ok(results) if results.failures.is_empty() => Base::Ok(results),
            Ok(results) => Base::Failed(results.failures.join("; ")),
            Err(e) => Base::Failed(e),
        },
    };

    let rows = section(performance, "Budgets")
        .map(|lines| table_rows(&lines))
        .unwrap_or_default();
    if rows.is_empty() {
        failures.push("docs/performance.md has no table under \"Budgets\"".to_owned());
    }
    // Over-at-base names the stored commit: the live base feeds only the
    // timing columns.
    let stored_commit = stored.as_ref().map(|s| s.commit.as_str()).unwrap_or("");
    let (mut row_failures, mut lines) = judge_rows(
        &rows,
        head.as_ref(),
        stored_results.as_ref(),
        stored_commit,
        &base,
    );
    for budget in MEASURED
        .iter()
        .map(|(b, _)| *b)
        .chain(NOT_MEASURED.iter().map(|(b, _)| *b))
    {
        if !rows
            .iter()
            .any(|cells| cells.first().map(String::as_str) == Some(budget))
        {
            failures.push(format!(
                "{budget}: listed in xtask/src/bench.rs but not a row of the table in docs/performance.md"
            ));
        }
    }

    // The first pass's breached timing rows, distinct, in table order: they
    // decide the merge and the skip list below.
    let mut breached: Vec<&str> = Vec::new();
    for line in &lines {
        if let Some(row) = line.breached_row
            && !breached.contains(&row)
        {
            breached.push(row);
        }
    }
    let remeasure_skip = if event == Event::PullRequest && !breached.is_empty() {
        Some(
            TIMING_WORKLOADS
                .iter()
                .filter(|workload| !breached.contains(workload))
                .copied()
                .collect::<Vec<_>>()
                .join(","),
        )
    } else {
        None
    };

    // The second pass, on all samples: the merged results below live until
    // the comment is built.
    let mut merged_head: Option<results::Results> = None;
    let mut merged_base: Option<Base> = None;
    let mut remeasured: Vec<&str> = Vec::new();
    if let Some((head_extra, base_extra)) = &extra
        && !breached.is_empty()
        && let Some(head_results) = head.as_ref()
    {
        match merge_pair(
            head_results,
            &base,
            head_extra,
            base_extra.as_ref(),
            &breached,
        ) {
            Ok((second_head, second_base)) => {
                merged_head = Some(second_head);
                merged_base = Some(second_base);
                let (second_failures, second_lines) = judge_rows(
                    &rows,
                    merged_head.as_ref(),
                    stored_results.as_ref(),
                    stored_commit,
                    merged_base.as_ref().unwrap_or(&base),
                );
                // The merge never touches memory metrics, but the
                // first pass's memory failures stand regardless of
                // what the extras show; every other row is judged
                // on all samples, so a sibling that passed on the
                // first pass can fail here.
                let memory = memory_budgets();
                row_failures = row_failures
                    .into_iter()
                    .filter(|(budget, _)| memory.contains(budget.as_str()))
                    .chain(
                        second_failures
                            .into_iter()
                            .filter(|(budget, _)| !memory.contains(budget.as_str())),
                    )
                    .collect();
                lines = second_lines;
                remeasured = breached.clone();
            }
            Err(e) => {
                failures.push(format!("remeasure: {e}"));
            }
        }
    }
    failures.extend(
        row_failures
            .into_iter()
            .map(|(budget, failure)| format!("{budget}: {failure}")),
    );

    let (head_view, base_view) = comment_views(
        head.as_ref(),
        &base,
        merged_head.as_ref(),
        merged_base.as_ref(),
    );
    let mut cpus = cpu_lines(
        head_view,
        base_view,
        base_commit,
        stored_results.as_ref(),
        stored_commit,
    );
    cpus.extend(size_lines(head_view, base_view, base_commit));
    let comment = comment(
        &lines,
        &failures,
        base_view,
        head_view,
        stored_line(
            &stored,
            stored_results.as_ref(),
            stored_why.as_deref(),
            event,
        )
        .as_deref(),
        &cpus,
        &remeasured,
    );
    Report {
        failures,
        comment,
        remeasure_skip,
    }
}

/// Judges every budget row of `rows` on `head` against `base`, with
/// `stored_results` for over-at-base. Returns each row's failures with its
/// budget, and the comment lines.
// Exempt: `NOT_MEASURED` is empty, so the `NOT_MEASURED` `.any(...)` predicate
// never matters; flipping its `==` to `!=` changes no verdict, and no test can
// fail under the flip without changing the list.
#[cfg_attr(false, mutants::skip)]
fn judge_rows(
    rows: &[Vec<String>],
    head: Option<&results::Results>,
    stored_results: Option<&results::Results>,
    stored_commit: &str,
    base: &Base,
) -> (Vec<(String, String)>, Vec<Line>) {
    let mut failures = Vec::new();
    let mut lines = Vec::new();
    for cells in rows {
        let budget = cells.first().map_or("", String::as_str);
        let cell = cells.get(1).map_or("", String::as_str);
        if let Some((_, check)) = MEASURED.iter().find(|(b, _)| *b == budget) {
            let (broken, line) = judge(
                budget,
                cell,
                *check,
                (head, stored_results, stored_commit),
                base,
                rows,
            );
            failures.extend(broken.into_iter().map(|f| (budget.to_owned(), f)));
            lines.push(line);
        } else if !NOT_MEASURED.iter().any(|(b, _)| *b == budget) {
            failures.push((
                budget.to_owned(),
                "a budget row with no benchmark and no \"not measured\" entry in xtask/src/bench.rs"
                    .to_owned(),
            ));
        }
    }
    (failures, lines)
}

/// The budgets that read memory, by Budget cell: their failures come from
/// the first pass even after a remeasure, since the merge never touches
/// memory metrics.
fn memory_budgets() -> BTreeSet<&'static str> {
    MEASURED
        .iter()
        .filter(|(_, check)| is_memory(*check))
        .map(|(budget, _)| *budget)
        .collect()
}

/// Whether `check` reads memory rather than timings.
fn is_memory(check: Check) -> bool {
    matches!(check, Check::Memory(_) | Check::Within { .. })
}

/// Merges the remeasure run's samples into the first pass's for `rows`:
/// the head pair always, the base pair when the base was remeasured. A base
/// that was not remeasured stays as the first pass judged it.
fn merge_pair(
    head: &results::Results,
    base: &Base,
    head_extra: &str,
    base_extra: Option<&Result<String, String>>,
    rows: &[&str],
) -> Result<(results::Results, Base), String> {
    let extra = parse_results(head_extra).map_err(|e| format!("head extra results: {e}"))?;
    let merged_head = merge_remeasure(head, &extra, rows)?;
    let merged_base = match base {
        Base::Ok(results) => match base_extra {
            Some(Ok(text)) => {
                let extra = parse_results(text).map_err(|e| format!("base extra results: {e}"))?;
                Base::Ok(merge_remeasure(results, &extra, rows)?)
            }
            Some(Err(e)) => return Err(format!("base extra results: {e}")),
            None => base.clone(),
        },
        Base::None | Base::Failed(_) => base.clone(),
    };
    Ok((merged_head, merged_base))
}

/// The run-count sentence for the head file: the full count, and the
/// timing count when it differs. The paging jig runs the timing count
/// on a pull request, paired with the base pass at the same count.
/// `remeasured` holds the rows a breach remeasured in the job, empty on
/// the first pass: each named row was measured 4 more times per side and
/// is judged on the median of all 7.
fn run_sentence(head: Option<&results::Results>, remeasured: &[&str]) -> String {
    let mut sentence = match head {
        None => "Each number is the median of its runs on Linux x86_64 (`docs/performance.md`)."
            .to_owned(),
        Some(results) if results.timing_runs != results.runs => format!(
            "Each number is the median of {} runs on Linux x86_64, a timing-only workload's or the paging jig's of {} (`docs/performance.md`).",
            results.runs, results.timing_runs
        ),
        Some(results) => format!(
            "Each number is the median of {} runs on Linux x86_64 (`docs/performance.md`).",
            results.runs
        ),
    };
    if !remeasured.is_empty() {
        sentence.push_str(&format!(
            " {} used 7 samples per side after a breach.",
            remeasured.join(", ")
        ));
    }
    sentence
}

/// The stored-results sentence on a pull request: which stored results the
/// memory and exact rows compare against, or why they are judged against
/// the table alone. A push judges the head alone and carries none.
fn stored_line(
    stored: &Option<Stored>,
    parsed: Option<&results::Results>,
    why: Option<&str>,
    event: Event,
) -> Option<String> {
    match event {
        Event::Push => None,
        Event::PullRequest => Some(match (stored, parsed, why) {
            (Some(stored), Some(_), _) => format!(
                "Memory and exact rows compare against the backstop's stored results for {}.",
                stored.commit
            ),
            (Some(stored), None, Some(why)) => format!(
                "The stored results for {} could not be read ({why}): memory and exact rows are judged against the table alone.",
                stored.commit
            ),
            (Some(stored), None, None) => format!(
                "The stored results for {} could not be read (no reason given): memory and exact rows are judged against the table alone.",
                stored.commit
            ),
            (None, _, _) => "No stored results for the base or its 9 nearest first-parent ancestors: memory and exact rows are judged against the table alone."
                .to_owned(),
        }),
    }
}

/// The CPU models each compared file records, in order: the head's, the
/// live base's, the stored results'. A file without one shows `not
/// recorded`; a file that did not parse shows no line.
fn cpu_lines(
    head: Option<&results::Results>,
    base: &Base,
    base_commit: &str,
    stored: Option<&results::Results>,
    stored_commit: &str,
) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(results) = head {
        lines.push(format!(
            "- Head CPU: {}",
            results.cpu.as_deref().unwrap_or("not recorded")
        ));
    }
    if let Base::Ok(results) = base {
        let cpu = results.cpu.as_deref().unwrap_or("not recorded");
        if base_commit.is_empty() {
            lines.push(format!("- Base CPU: {cpu}"));
        } else {
            lines.push(format!("- Base CPU ({base_commit}): {cpu}"));
        }
    }
    if let Some(results) = stored {
        lines.push(format!(
            "- Stored results CPU ({stored_commit}): {}",
            results.cpu.as_deref().unwrap_or("not recorded")
        ));
    }
    lines
}

/// The stripped binary sizes each compared file records, in order: the
/// head's, the live base's, and the head-minus-base change when both
/// record a size. A file without one shows `not recorded`; a file that
/// did not parse shows no line.
fn size_lines(head: Option<&results::Results>, base: &Base, base_commit: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let head_size = head.and_then(|results| results.binary_size_bytes);
    if head.is_some() {
        match head_size {
            Some(size) => lines.push(format!("- Head size: {size} bytes")),
            None => lines.push("- Head size: not recorded".to_owned()),
        }
    }
    if let Base::Ok(results) = base {
        let shown = results
            .binary_size_bytes
            .map_or("not recorded".to_owned(), |size| format!("{size} bytes"));
        if base_commit.is_empty() {
            lines.push(format!("- Base size: {shown}"));
        } else {
            lines.push(format!("- Base size ({base_commit}): {shown}"));
        }
        if let (Some(head), Some(base)) = (head_size, results.binary_size_bytes) {
            let change = i128::from(head) - i128::from(base);
            lines.push(format!("- Size change, head - base: {change:+} bytes"));
        }
    }
    lines
}

/// The debug-run section, from the head's `op_breakdown`: one table row per
/// operation with `http_request` last, then each workload's error and
/// notes as bullets. Empty without `op_breakdown`, so a file without it
/// renders as before. Reported only: nothing here reaches the failures.
fn breakdown_lines(head: Option<&results::Results>) -> Vec<String> {
    let Some(metric) = head.and_then(|head| head.metrics.get("op_breakdown")) else {
        return Vec::new();
    };
    let mut lines = vec![
        String::new(),
        "### Debug run".to_owned(),
        String::new(),
        "The terminal attach workload, or with `--debug-all` each timing, busy and streaming workload, ran again at `diagnostics.level: \"debug\"`; never a sample, never gated (`docs/performance.md`, \"Measuring\").".to_owned(),
        String::new(),
    ];
    match breakdown_rows(metric) {
        Ok((rows, bullets)) => {
            lines.push("| Workload | Run ms | Operation | Count | Total ms |".to_owned());
            lines.push("|---|---|---|---|---|".to_owned());
            lines.extend(rows);
            if !bullets.is_empty() {
                lines.push(String::new());
                lines.extend(bullets);
            }
        }
        Err(why) => lines.push(format!("The debug run could not be read: {why}.")),
    }
    lines
}

/// The table rows and the bullets of each `op_breakdown` entry, or why the
/// metric cannot be read.
fn breakdown_rows(metric: &Value) -> Result<(Vec<String>, Vec<String>), String> {
    let entries = metric.as_array().ok_or("op_breakdown is not a list")?;
    let (mut rows, mut bullets) = (Vec::new(), Vec::new());
    for entry in entries {
        let workload = entry
            .get("workload")
            .and_then(Value::as_str)
            .ok_or("an entry has no workload name")?;
        let ms = entry
            .get("ms")
            .and_then(Value::as_f64)
            .ok_or_else(|| format!("{workload} has no run time"))?;
        let ops = entry
            .get("ops")
            .and_then(Value::as_object)
            .ok_or_else(|| format!("{workload} has no ops"))?;
        let provider = entry
            .get("http_request")
            .ok_or_else(|| format!("{workload} has no http_request"))?;
        let requests = whole(provider, "count", workload)?;
        let total_ms = whole(provider, "total_ms", workload)?;
        if ops.is_empty() && requests == 0 {
            rows.push(format!("| {workload} | {ms:.1} | none recorded | — | — |"));
        } else {
            for (op, value) in ops {
                let count = whole(value, "count", workload)?;
                let total = whole(value, "ms", workload)?;
                rows.push(format!(
                    "| {workload} | {ms:.1} | {op} | {count} | {total} |"
                ));
            }
            rows.push(format!(
                "| {workload} | {ms:.1} | http_request total_ms | {requests} | {total_ms} |"
            ));
        }
        if let Some(error) = entry.get("error") {
            let error = error.as_str().ok_or("an entry error is not text")?;
            bullets.push(format!("- {workload}: failed: {error}"));
        }
        for note in entry
            .get("notes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let note = note.as_str().ok_or("an entry note is not text")?;
            bullets.push(format!("- {workload}: {note}"));
        }
    }
    Ok((rows, bullets))
}

/// A whole number at `field` of `value`, for a breakdown entry of `workload`.
fn whole(value: &Value, field: &str, workload: &str) -> Result<u64, String> {
    value
        .get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{workload} has no whole {field}"))
}

fn comment(
    lines: &[Line],
    failures: &[String],
    base: &Base,
    head: Option<&results::Results>,
    stored_line: Option<&str>,
    cpus: &[String],
    remeasured: &[&str],
) -> String {
    let ten_turns_skipped = ten_turns_skipped(head);
    let run_sentence = run_sentence(head, remeasured);
    let idle_secs = head.map(|results| results.idle_secs);
    let with_base = !matches!(base, Base::None);
    let mut out = format!("{MARKER}\n## Benchmarks\n\n");
    out.push_str("Exact, memory, paging growth-ratio and gated timing budgets fail the run; timings without an eligible class gate stay advisory with their reason. ");
    out.push_str(&run_sentence);
    out.push('\n');
    if let Some(secs) = idle_secs {
        out.push_str(&format!("The idle window was {secs} s.\n"));
    }
    if let Some(line) = stored_line {
        out.push_str(line);
        out.push('\n');
    }
    // The head and base passes run only the timing rows the selection
    // chooses: the summary names each skipped row on both passes
    // (`docs/ci.md`, "Selection"). A push judges the head alone and
    // names no head skip, even if its file carries one. The judge is
    // unchanged for the rest: a row missing its base metric stays
    // advisory with no ratio and no gate through the existing
    // unavailable arm.
    let head_skips = head_skipped_rows(head);
    if with_base && !head_skips.is_empty() {
        out.push_str(&format!(
            "The head pass skipped {}: the selection did not choose them; the budgets they feed read skipped, and the `main` backstop runs every gating row (`docs/ci.md`, \"Selection\").\n",
            head_skips.join(", ")
        ));
    }
    if let Base::Ok(results) = base
        && !results.skipped.is_empty()
    {
        out.push_str(&format!(
            "The base pass skipped {}: the selection did not choose them (`docs/ci.md`, \"Selection\").\n",
            results.skipped.join(", ")
        ));
    }
    out.push('\n');
    for cpu in cpus {
        out.push_str(cpu);
        out.push('\n');
    }
    out.push('\n');
    if with_base {
        out.push_str("| Budget | Ceiling | Head | Base | Result |\n|---|---|---|---|---|\n");
    } else {
        out.push_str("| Budget | Ceiling | Head | Result |\n|---|---|---|---|\n");
    }
    for line in lines {
        out.push_str(&format!(
            "| {} | {} | {} |",
            line.budget, line.ceiling, line.head
        ));
        if with_base {
            out.push_str(&format!(" {} |", line.base));
        }
        out.push_str(&format!(" {} |\n", line.result));
    }
    if !failures.is_empty() {
        out.push_str("\n### Failures\n\n");
        for failure in failures {
            out.push_str(&format!("- {failure}\n"));
        }
    }
    for line in breakdown_lines(head) {
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str("\n### Not measured\n\n");
    for (budget, owner) in NOT_MEASURED {
        if *budget == TEN_TURNS_BUDGET && ten_turns_skipped {
            // The row does not gate, but the selection's skip is still
            // recorded in the head file, so the summary says so
            // (`docs/ci.md`, "Selection").
            out.push_str(&format!("- {budget}: {owner} ({TEN_TURNS_SKIP_NOTE})\n"));
        } else {
            out.push_str(&format!("- {budget}: {owner}\n"));
        }
    }
    out
}

#[cfg(test)]
#[path = "bench_tests.rs"]
mod bench_tests;
