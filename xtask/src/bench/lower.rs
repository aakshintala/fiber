use std::collections::BTreeMap;

use serde_json::Value;

use super::attach::fold_rates;
use super::judge::{Check, MEASURED, Quantity, ceiling};
use super::results::{Results, median, parse_results};
use crate::rules::{section, table_rows};

const RELEASE_RUNS: usize = 5;

/// The commit identity and result file for one exact backstop run.
pub(super) struct Evidence<'a> {
    pub(super) commit: &'a str,
    pub(super) report: &'a str,
}

/// The updated document and why the command did or did not change it.
pub(super) struct Outcome {
    pub(super) document: String,
    pub(super) message: String,
}

#[derive(Clone, Copy)]
enum Measured {
    Kib(f64),
    Ms(f64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit {
    Kib,
    Mib,
    Ms,
    Seconds,
}

struct QuantityCell {
    number_start: usize,
    number_end: usize,
    unit: Unit,
    value: f64,
}

/// Lowers numeric budget ceilings against one exact backstop report.
/// Missing or mismatched evidence is a safe no-op; malformed matching
/// evidence is an error, never a reason to lower from partial data.
pub(super) fn lower(
    commit: &str,
    document: &str,
    evidence: Option<Evidence<'_>>,
) -> Result<Outcome, String> {
    if commit.trim().is_empty() {
        return Err("--commit must not be empty".to_owned());
    }
    let Some(evidence) = evidence else {
        return Ok(no_evidence(
            document,
            format!("no backstop report for release commit {commit}"),
        ));
    };
    if evidence.commit != commit {
        return Ok(no_evidence(
            document,
            format!(
                "backstop report is for {}, not release commit {commit}",
                evidence.commit
            ),
        ));
    }

    let results = parse_results(evidence.report)
        .map_err(|error| format!("backstop report for {commit}: {error}"))?;
    if !results.failures.is_empty() {
        return Err(format!(
            "backstop report for {commit} contains failures: {}",
            results.failures.join("; ")
        ));
    }
    if !results.skipped.is_empty() {
        return Err(format!(
            "backstop report for {commit} skipped workloads: {}",
            results.skipped.join(", ")
        ));
    }
    results
        .cpu
        .as_deref()
        .map(str::trim)
        .filter(|cpu| !cpu.is_empty())
        .ok_or_else(|| format!("backstop report for {commit} has no CPU model"))?;

    let budget_lines =
        section(document, "Budgets").ok_or("docs/performance.md has no Budgets section")?;
    let rows = table_rows(&budget_lines);
    if rows.is_empty() {
        return Err("docs/performance.md has no table under Budgets".to_owned());
    }

    let mut lowered: BTreeMap<String, BTreeMap<usize, String>> = BTreeMap::new();
    for (budget, check) in MEASURED {
        let matches: Vec<&Vec<String>> = rows
            .iter()
            .filter(|row| row.first().map(String::as_str) == Some(*budget))
            .collect();
        let [row] = matches.as_slice() else {
            return Err(format!(
                "{budget}: expected one row in docs/performance.md, found {}",
                matches.len()
            ));
        };
        let ceiling_cell = row
            .get(1)
            .ok_or_else(|| format!("{budget}: row has no Ceiling cell"))?;
        if ceiling_cell.trim_start().starts_with("within ") {
            // Update this reference after lowering its source row, while
            // preserving the formula's wording.
            continue;
        }
        let Some(measurements) = measured_values(*check, &results)? else {
            // Exact and ratio rows have rule-shaped ceilings, not numbers.
            continue;
        };
        let basis = row
            .get(3)
            .ok_or_else(|| format!("{budget}: row has no Basis cell"))?;
        if basis != "measured" {
            continue;
        }
        let mut floor = 0.0_f64;
        for column in 4..=6 {
            let cell = row
                .get(column)
                .ok_or_else(|| format!("{budget}: row has no recorded class ceiling"))?;
            if cell == "—" {
                continue;
            }
            let quantity = ceiling(cell).map_err(|error| format!("{budget}: {error}"))?;
            let value = match (quantity, measurements.first()) {
                (Quantity::Kib(value), Some(Measured::Kib(_)))
                | (Quantity::Ms(value), Some(Measured::Ms(_))) => value,
                _ => {
                    return Err(format!(
                        "{budget}: class ceiling unit does not match its benchmark metric"
                    ));
                }
            };
            floor = floor.max(value);
        }
        let mut replacements = BTreeMap::new();
        if let Some(replacement) = lower_cell(budget, ceiling_cell, &measurements, floor)? {
            replacements.insert(1, replacement);
        }
        if !replacements.is_empty() {
            lowered.insert((*budget).to_owned(), replacements);
        }
    }

    for (budget, check) in MEASURED {
        let Check::Within { row: source, .. } = *check else {
            continue;
        };
        let Some(source_replacement) = lowered.get(source).and_then(|cells| cells.get(&1)).cloned()
        else {
            continue;
        };
        let source_row = rows
            .iter()
            .find(|row| row.first().map(String::as_str) == Some(source))
            .ok_or_else(|| format!("{source}: no source row for {budget}"))?;
        let source_ceiling = source_row
            .get(1)
            .ok_or_else(|| format!("{source}: row has no Ceiling cell"))?;
        let formula_row = rows
            .iter()
            .find(|row| row.first().map(String::as_str) == Some(*budget))
            .ok_or_else(|| format!("{budget}: no formula row"))?;
        let formula = formula_row
            .get(1)
            .ok_or_else(|| format!("{budget}: row has no Ceiling cell"))?;
        let prefix = formula.strip_suffix(source_ceiling).ok_or_else(|| {
            format!("{budget}: formula ceiling does not end with {source:?} ceiling")
        })?;
        lowered
            .entry((*budget).to_owned())
            .or_default()
            .insert(1, format!("{prefix}{source_replacement}"));
    }

    let count = lowered.len();
    let result = if count == 0 {
        document.to_owned()
    } else {
        replace_ceilings(document, &lowered)?
    };
    let message = if count == 0 {
        format!("backstop report for {commit} lowers no ceilings")
    } else {
        format!("lowered {count} budget ceiling(s) from backstop report for {commit}")
    };
    Ok(Outcome {
        document: result,
        message,
    })
}

fn no_evidence(document: &str, reason: String) -> Outcome {
    Outcome {
        document: document.to_owned(),
        message: format!("{reason}; no ceilings lowered"),
    }
}

fn lower_cell(
    budget: &str,
    cell: &str,
    measurements: &[Measured],
    floor: f64,
) -> Result<Option<String>, String> {
    if cell.trim() == "—" {
        return Ok(None);
    }
    let parts: Vec<&str> = cell.split(';').collect();
    if parts.len() != measurements.len() {
        return Err(format!(
            "{budget}: ceiling has {} numeric parts, measurement has {} values",
            parts.len(),
            measurements.len()
        ));
    }
    let mut updated = Vec::with_capacity(parts.len());
    let mut changed = false;
    for (part, measured) in parts.iter().zip(measurements) {
        let quantity = quantity_cell(part)
            .ok_or_else(|| format!("{budget}: cannot parse a numeric ceiling from {part:?}"))?;
        let measured = normalized_measured(quantity.unit, *measured)?;
        let twice_measured = measured * 2.0;
        let scale = normalized_value(quantity.unit, 1.0);
        let candidate = (twice_measured / scale).ceil().max((floor / scale).ceil());
        if !candidate.is_finite() || quantity.value <= candidate {
            updated.push((*part).to_owned());
            continue;
        }
        let replacement = format_number(candidate);
        let mut next = String::with_capacity(part.len() + 8);
        next.push_str(&part[..quantity.number_start]);
        next.push_str(&replacement);
        next.push_str(&part[quantity.number_end..]);
        updated.push(next);
        changed = true;
    }
    Ok(changed.then(|| updated.join(";")))
}

/// The report metric values that feed a row's one or more numeric ceilings.
fn measured_values(check: Check, results: &Results) -> Result<Option<Vec<Measured>>, String> {
    let values = match check {
        Check::Memory(ids) => {
            let mut maximum = 0.0_f64;
            for id in ids {
                maximum = maximum.max(measured_median(results, id)?);
            }
            vec![Measured::Kib(valid(maximum, "memory")?)]
        }
        Check::Timing(id) => vec![Measured::Ms(measured_median(results, id)?)],
        Check::FirstFrame { id, .. } => {
            let (one, ten) = fixture_values(id, results)?;
            vec![Measured::Ms(one.max(ten))]
        }
        Check::PassEnd { id } => {
            let (one, ten) = fixture_values(id, results)?;
            vec![Measured::Ms(one), Measured::Ms(ten)]
        }
        Check::FoldPerMib { id } => {
            let medians = fold_rates(id, Some(results)).map_err(|e| format!("{id}: {e}"))?;
            vec![Measured::Ms(valid(
                medians.one_mib.max(medians.ten_mib),
                id,
            )?)]
        }
        Check::Within { .. } | Check::Ratio { .. } | Check::Exact { .. } => return Ok(None),
    };
    Ok(Some(values))
}

fn measured_median(results: &Results, id: &str) -> Result<f64, String> {
    let values = results
        .metrics
        .get(id)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{id}: missing or not an array"))?;
    let runs = results.runs_of(id);
    if runs != RELEASE_RUNS {
        return Err(format!("{id}: {runs} runs, expected {RELEASE_RUNS}"));
    }
    if values.len() != runs {
        return Err(format!("{id}: {} samples, expected {runs}", values.len()));
    }
    let samples = values
        .iter()
        .map(|value| {
            let sample = value
                .as_f64()
                .ok_or_else(|| format!("{id}: {value} is not a finite number at or above zero"))?;
            valid(sample, id)
        })
        .collect::<Result<Vec<_>, _>>()?;
    median(&samples, runs).map_err(|error| format!("{id}: {error}"))
}

fn fixture_values(id: &str, results: &Results) -> Result<(f64, f64), String> {
    let entries = results
        .metrics
        .get(id)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{id}: missing or not an array"))?;
    let runs = results.runs_of(id);
    if runs != RELEASE_RUNS {
        return Err(format!("{id}: {runs} runs, expected {RELEASE_RUNS}"));
    }
    let mut one = Vec::new();
    let mut ten = Vec::new();
    for entry in entries {
        let fixture = entry
            .get("fixture")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{id}: {entry} has no fixture"))?;
        let log_bytes = entry
            .get("log_bytes")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("{id}: {entry} has no log_bytes"))?;
        let ms = entry
            .get("ms")
            .and_then(Value::as_f64)
            .ok_or_else(|| format!("{id}: {entry} has no ms"))?;
        let ms = valid(ms, id)?;
        if log_bytes == 0 {
            return Err(format!("{id}: {entry} has no log bytes"));
        }
        match fixture {
            "1 MiB" => one.push(ms),
            "10 MiB" => ten.push(ms),
            other => return Err(format!("{id}: unknown fixture {other:?}")),
        }
    }
    let median_of = |fixture: &str, values: &[f64]| {
        if values.len() != runs {
            return Err(format!(
                "{id}: {fixture} has {} samples, expected {runs}",
                values.len()
            ));
        }
        median(values, runs).map_err(|e| format!("{id}: {fixture}: {e}"))
    };
    Ok((median_of("1 MiB", &one)?, median_of("10 MiB", &ten)?))
}

fn valid(value: f64, what: &str) -> Result<f64, String> {
    if value.is_finite() && value >= 0.0 {
        Ok(value)
    } else {
        Err(format!("{what}: {value} is not finite and non-negative"))
    }
}

fn normalized_measured(unit: Unit, measured: Measured) -> Result<f64, String> {
    match (unit, measured) {
        (Unit::Kib | Unit::Mib, Measured::Kib(value))
        | (Unit::Ms | Unit::Seconds, Measured::Ms(value)) => Ok(value),
        _ => Err("budget ceiling unit does not match its benchmark metric".to_owned()),
    }
}

fn normalized_value(unit: Unit, value: f64) -> f64 {
    match unit {
        Unit::Kib | Unit::Ms => value,
        Unit::Mib => value * 1024.0,
        Unit::Seconds => value * 1000.0,
    }
}

fn format_number(value: f64) -> String {
    let raw = value.to_string();
    let (whole, fraction) = raw.split_once('.').unwrap_or((&raw, ""));
    let mut reversed = String::with_capacity(raw.len() + whole.len() / 3);
    for (index, digit) in whole.chars().rev().enumerate() {
        if index > 0 && index % 3 == 0 {
            reversed.push(',');
        }
        reversed.push(digit);
    }
    let mut formatted: String = reversed.chars().rev().collect();
    if !fraction.is_empty() {
        formatted.push('.');
        formatted.push_str(fraction);
    }
    formatted
}

fn quantity_cell(cell: &str) -> Option<QuantityCell> {
    let tokens: Vec<(usize, usize, &str)> = cell
        .split_whitespace()
        .filter_map(|token| {
            let start = cell.find(token)?;
            Some((start, start + token.len(), token))
        })
        .collect();
    for pair in tokens.windows(2) {
        let [(number_start, number_end, number), (_, _, unit)] = pair else {
            continue;
        };
        let parsed = number.replace(',', "").parse::<f64>().ok()?;
        if !parsed.is_finite() {
            return None;
        }
        let unit = match *unit {
            "KiB" => Unit::Kib,
            "MiB" => Unit::Mib,
            "ms" => Unit::Ms,
            "s" => Unit::Seconds,
            _ => continue,
        };
        let quantity = match unit {
            Unit::Kib | Unit::Mib => Quantity::Kib(normalized_value(unit, parsed)),
            Unit::Ms | Unit::Seconds => Quantity::Ms(normalized_value(unit, parsed)),
        };
        // Keep the existing parser authoritative for which cell forms a
        // budget quantity; this also rejects unit typos and non-numbers.
        let parsed_quantity = ceiling(cell).ok()?;
        if parsed_quantity != quantity {
            continue;
        }
        return Some(QuantityCell {
            number_start: *number_start,
            number_end: *number_end,
            unit,
            value: parsed,
        });
    }
    None
}

fn replace_ceilings(
    document: &str,
    replacements: &BTreeMap<String, BTreeMap<usize, String>>,
) -> Result<String, String> {
    let mut in_budgets = false;
    let mut result = String::with_capacity(document.len());
    for part in document.split_inclusive('\n') {
        let line = part.strip_suffix('\n').unwrap_or(part);
        if let Some((level, title)) = heading(line) {
            if title == "Budgets" {
                in_budgets = true;
            } else if in_budgets && level <= 2 {
                in_budgets = false;
            }
        }
        if in_budgets
            && let Some(cells) = line_cells(line)
            && let Some(budget) = cells.first()
            && let Some(cell_replacements) = replacements.get(*budget)
        {
            let mut updated = line.to_owned();
            for (index, replacement) in cell_replacements.iter().rev() {
                updated = replace_cell(&updated, *index, replacement)?;
            }
            result.push_str(&updated);
            if part.ends_with('\n') {
                result.push('\n');
            }
        } else {
            result.push_str(part);
        }
    }
    Ok(result)
}

fn heading(line: &str) -> Option<(usize, &str)> {
    let level = line
        .chars()
        .take_while(|character| *character == '#')
        .count();
    if level == 0 || !line[level..].starts_with(' ') {
        return None;
    }
    Some((level, line[level..].trim()))
}

fn line_cells(line: &str) -> Option<Vec<&str>> {
    let inner = line.strip_prefix('|')?.strip_suffix('|')?;
    Some(inner.split('|').map(str::trim).collect())
}

fn replace_cell(line: &str, index: usize, value: &str) -> Result<String, String> {
    let pipes: Vec<usize> = line
        .char_indices()
        .filter_map(|(index, character)| (character == '|').then_some(index))
        .collect();
    let left = *pipes
        .get(index)
        .ok_or("budget table row has too few cells")?;
    let right = *pipes
        .get(index + 1)
        .ok_or("budget table row has too few cells")?;
    let cell = &line[left + 1..right];
    let leading = cell.len() - cell.trim_start().len();
    let trailing = cell.len() - cell.trim_end().len();
    let mut result = String::with_capacity(line.len() + value.len());
    result.push_str(&line[..left + 1]);
    result.push_str(&cell[..leading]);
    result.push_str(value);
    result.push_str(&cell[cell.len() - trailing..]);
    result.push_str(&line[right..]);
    Ok(result)
}
