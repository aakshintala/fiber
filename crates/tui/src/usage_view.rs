//! The `/usage` view: model-call totals grouped by turn, model and delegate
//! (`docs/tui.md`, "Swapped views").

use std::collections::{BTreeMap, BTreeSet};

use contract::events::{DelegateStarted, UsageRecorded};
use contract::shapes::Usage;
use contract::{JobId, SessionId, TurnId};

use crate::format::{self, Spend, money};
use crate::swapped::{Frame, Ink, List, Spot, compact};

/// The latest call line per generation, and its first turn.
#[derive(Debug, Default)]
pub(crate) struct UsageFold {
    spend: Spend,
    turns: Vec<TurnId>,
    delegates: Vec<(SessionId, String)>,
    jobs: BTreeMap<JobId, String>,
}

impl UsageFold {
    /// Keeps a turn once, in arrival order.
    pub(crate) fn turn_started(&mut self, turn: TurnId) {
        if !self.turns.contains(&turn) {
            self.turns.push(turn);
        }
    }

    /// Keeps a job's description for the delegate that follows it.
    pub(crate) fn job_started(&mut self, job: JobId, description: String) {
        self.jobs.insert(job, description);
    }

    /// Labels a delegate with its job description and model.
    pub(crate) fn delegate_started(&mut self, started: &DelegateStarted) {
        if self
            .delegates
            .iter()
            .any(|(session, _)| session == &started.delegate_session_id)
        {
            return;
        }
        let description = self
            .jobs
            .get(&started.job_id)
            .cloned()
            .unwrap_or_else(|| started.job_id.0.clone());
        self.delegates.push((
            started.delegate_session_id.clone(),
            format!("◆ {description} · {}", started.model),
        ));
    }

    /// Keeps the first turn for a generation and its latest usage line.
    pub(crate) fn recorded(&mut self, turn: Option<TurnId>, line: UsageRecorded) {
        self.spend.record(turn, line);
    }

    /// The source fields the swapped-view slot reads, without formatted
    /// spend strings or terminal list state.
    #[allow(
        clippy::expect_used,
        reason = "usage records come from validated JSON events, which cannot carry non-finite numbers"
    )]
    pub(crate) fn slot_value(&self) -> serde_json::Value {
        let spend = self
            .spend
            .iter()
            .map(|(turn, line)| {
                let mut line = serde_json::to_value(line).expect("usage record is JSON-safe");
                if let Some(fields) = line.as_object_mut()
                    && fields.get("cost").is_some_and(serde_json::Value::is_null)
                {
                    fields.remove("cost");
                }
                let mut row = serde_json::json!({"line": line});
                if let (Some(turn), Some(fields)) = (turn, row.as_object_mut()) {
                    fields.insert("turn".to_owned(), serde_json::json!(turn));
                }
                row
            })
            .collect::<Vec<_>>();
        let delegates = self
            .delegates
            .iter()
            .map(|(session, label)| serde_json::json!({"session": session, "label": label}))
            .collect::<Vec<_>>();
        let jobs = self
            .jobs
            .iter()
            .map(|(id, description)| serde_json::json!({"id": id, "description": description}))
            .collect::<Vec<_>>();
        serde_json::json!({
            "spend": spend,
            "turns": self.turns,
            "delegates": delegates,
            "jobs": jobs,
        })
    }
}

/// The `/usage` tables: totals grouped by turn, model and delegate. The
/// session summary is first, and the budget is last (`docs/tui.md`,
/// "Swapped views").
pub(crate) fn frame(fold: &UsageFold, budget: Option<f64>, list: List) -> Frame {
    let calls: Vec<&UsageRecorded> = fold.spend.iter().map(|(_, line)| line).collect();
    let session = entry("session total", &calls);
    let columns = Columns::from_calls(&calls);

    let mut turns_by_id: BTreeMap<TurnId, Vec<&UsageRecorded>> = BTreeMap::new();
    let mut outside = Vec::new();
    let known_turns: BTreeSet<TurnId> = fold.turns.iter().cloned().collect();
    for (turn, line) in fold.spend.iter() {
        match turn.as_ref().filter(|turn| known_turns.contains(*turn)) {
            Some(turn) => turns_by_id.entry(turn.clone()).or_default().push(line),
            None => outside.push(line),
        }
    }
    let mut turn_rows = fold
        .turns
        .iter()
        .enumerate()
        .map(|(at, turn)| {
            let label = format!("turn {}", at.saturating_add(1));
            entry(label, turns_by_id.get(turn).map_or(&[][..], Vec::as_slice))
        })
        .collect::<Vec<_>>();
    if !outside.is_empty() {
        turn_rows.push(entry("outside a turn", &outside));
    }

    let mut models: BTreeMap<&str, Vec<&UsageRecorded>> = BTreeMap::new();
    for line in &calls {
        models.entry(&line.model).or_default().push(*line);
    }
    let model_rows = models
        .into_iter()
        .map(|(model, group)| entry(model, &group))
        .collect::<Vec<_>>();

    let mut delegates_by_session: BTreeMap<SessionId, Vec<&UsageRecorded>> = BTreeMap::new();
    let mut this_session = Vec::new();
    for line in &calls {
        match &line.origin_session_id {
            Some(origin) => delegates_by_session
                .entry(origin.clone())
                .or_default()
                .push(*line),
            None => this_session.push(*line),
        }
    }
    let mut delegate_rows = Vec::new();
    if !this_session.is_empty() {
        delegate_rows.push(entry("this session", &this_session));
    }
    for (session, label) in &fold.delegates {
        let group = delegates_by_session.remove(session).unwrap_or_default();
        delegate_rows.push(entry(label, &group));
    }
    for (session, group) in delegates_by_session {
        delegate_rows.push(entry(format!("session {}", session.0), &group));
    }

    let mut all_entries = vec![&session];
    all_entries.extend(turn_rows.iter());
    all_entries.extend(model_rows.iter());
    all_entries.extend(delegate_rows.iter());
    let widths = Widths::new(&columns, &all_entries);

    let mut rows = vec![draw_entry(
        &session,
        &columns,
        &widths,
        Ink::Muted,
        Ink::Strong,
        true,
    )];
    if calls.is_empty() {
        rows.push(row("No model calls yet.", Ink::Muted));
    }
    let note = cost_note(&columns, &calls);
    let mut sections = 0usize;
    if !turn_rows.is_empty() {
        append_table(
            &mut rows,
            &mut sections,
            "By turn",
            &turn_rows,
            &columns,
            &widths,
            note,
        );
    }
    if !model_rows.is_empty() {
        append_table(
            &mut rows,
            &mut sections,
            "By model",
            &model_rows,
            &columns,
            &widths,
            note,
        );
    }
    let has_delegate =
        !fold.delegates.is_empty() || calls.iter().any(|call| call.origin_session_id.is_some());
    if has_delegate {
        append_table(
            &mut rows,
            &mut sections,
            "By delegate",
            &delegate_rows,
            &columns,
            &widths,
            note,
        );
    }
    budget_row(&mut rows, budget, session.usage.cost.unwrap_or(0.0));

    let takes = turn_rows
        .iter()
        .filter_map(|entry| displayed_turn_number(&entry.label))
        .collect::<BTreeSet<_>>();
    let turn_rows = rows
        .iter()
        .enumerate()
        .filter_map(|(at, row)| {
            row.first()
                .and_then(|(text, _, _)| displayed_turn_number(text))
                .filter(|number| takes.contains(number))
                .map(|_| at)
        })
        .collect::<Vec<_>>();
    let list = if turn_rows.contains(&list.selected()) {
        list.gutter_surface()
    } else {
        list.gutter_surface().blur()
    };

    Frame {
        footer_action: true,
        joins: Vec::new(),
        split_body: None,
        title_accessory: None,
        chrome: None,
        title: "Usage".to_owned(),
        command: "/usage".to_owned(),
        rows,
        list,
        gutter_mark: ratatui::style::Style::default(),
        below: Vec::new(),
        field: None,
        footer: "↑↓/PgUp/PgDn move · Enter go to turn · Esc close".to_owned(),
    }
}

pub(crate) fn displayed_turn_number(label: &str) -> Option<usize> {
    label.trim().strip_prefix("turn ")?.parse().ok()
}

const MAX_LABEL_WIDTH: usize = 24;
const UNKNOWN_SUFFIX: &str = " + unknown";

type Cell = (String, Option<Spot>, Ink);

struct Entry<'a> {
    label: String,
    usage: Usage,
    unknown_billed: bool,
    calls: Vec<&'a UsageRecorded>,
}

fn entry<'a>(label: impl Into<String>, calls: &[&'a UsageRecorded]) -> Entry<'a> {
    Entry {
        label: label.into(),
        usage: diag::usage(calls.iter().copied()),
        unknown_billed: calls
            .iter()
            .any(|call| call.subscription != Some(true) && call.cost.is_none()),
        calls: calls.to_vec(),
    }
}

#[derive(Default)]
struct Columns {
    input: bool,
    output: bool,
    cache_read: bool,
    cache_write: bool,
    billed: bool,
    subscription: bool,
}

impl Columns {
    fn from_calls(calls: &[&UsageRecorded]) -> Self {
        Self {
            input: calls.iter().any(|call| call.tokens.input > 0),
            output: calls.iter().any(|call| call.tokens.output > 0),
            cache_read: calls.iter().any(|call| call.tokens.cache_read > 0),
            cache_write: calls
                .iter()
                .any(|call| call.tokens.cache_write.values().any(|count| *count > 0)),
            billed: calls.iter().any(|call| {
                call.subscription != Some(true) && call.cost.is_none_or(|cost| cost != 0.0)
            }),
            subscription: calls.iter().any(|call| {
                call.subscription == Some(true) && call.cost.is_some_and(|cost| cost != 0.0)
            }),
        }
    }
}

struct Widths {
    label: usize,
    input: usize,
    output: usize,
    cache_read: usize,
    cache_write: usize,
    billed: usize,
    subscription: usize,
}

impl Widths {
    fn new(columns: &Columns, entries: &[&Entry<'_>]) -> Self {
        let label = entries
            .iter()
            .map(|entry| format::width(&format::cut(&entry.label, MAX_LABEL_WIDTH)))
            .chain(std::iter::once(format::width("session total")))
            .max()
            .unwrap_or_default();
        let count_width = |enabled: bool, heading: &str, count: fn(&Usage) -> u64| {
            if !enabled {
                return 0;
            }
            entries
                .iter()
                .map(|entry| format::width(&count_text(count(&entry.usage))))
                .chain(std::iter::once(format::width(heading)))
                .max()
                .unwrap_or_default()
        };
        let cost_width = |enabled: bool, heading: &str, billed: bool| {
            if !enabled {
                return 0;
            }
            entries
                .iter()
                .map(|entry| {
                    if billed && entry.unknown_billed {
                        format::width(&money(entry.usage.cost.unwrap_or(0.0)))
                            .saturating_add(format::width(UNKNOWN_SUFFIX))
                    } else if billed && entry.usage.cost.is_none() {
                        format::width("unknown")
                    } else {
                        let amount = if billed {
                            entry.usage.cost.unwrap_or(0.0)
                        } else {
                            entry.usage.subscription_cost
                        };
                        format::width(&cost_text(amount, false))
                    }
                })
                .chain(std::iter::once(format::width(heading)))
                .max()
                .unwrap_or_default()
        };
        Self {
            label,
            input: count_width(columns.input, "input", |usage| usage.tokens.input),
            output: count_width(columns.output, "output", |usage| usage.tokens.output),
            cache_read: count_width(columns.cache_read, "cache read", |usage| {
                usage.tokens.cache_read
            }),
            cache_write: count_width(columns.cache_write, "cache write", |usage| {
                usage
                    .tokens
                    .cache_write
                    .values()
                    .fold(0u64, |sum, count| sum.saturating_add(*count))
            }),
            billed: cost_width(columns.billed, "billed", true),
            subscription: cost_width(columns.subscription, "subscription", false),
        }
    }

    fn line_width(&self, columns: &Columns) -> usize {
        self.label
            .saturating_add(if columns.input {
                self.input.saturating_add(1)
            } else {
                0
            })
            .saturating_add(if columns.output {
                self.output.saturating_add(1)
            } else {
                0
            })
            .saturating_add(if columns.cache_read {
                self.cache_read.saturating_add(1)
            } else {
                0
            })
            .saturating_add(if columns.cache_write {
                self.cache_write.saturating_add(1)
            } else {
                0
            })
            .saturating_add(if columns.billed {
                self.billed.saturating_add(1)
            } else {
                0
            })
            .saturating_add(if columns.subscription {
                self.subscription.saturating_add(1)
            } else {
                0
            })
    }
}

fn count_text(value: u64) -> String {
    if value == 0 {
        "–".to_owned()
    } else {
        compact(value)
    }
}

fn cost_text(value: f64, unknown: bool) -> String {
    if unknown {
        format!("{}{UNKNOWN_SUFFIX}", money(value))
    } else if value == 0.0 {
        "–".to_owned()
    } else {
        money(value)
    }
}

fn label_cell(label: &str, width: usize, ink: Ink) -> Cell {
    let label = crate::text::cut(label, width, "…");
    let padding = width.saturating_sub(format::width(&label));
    (format!("{label}{}", " ".repeat(padding)), None, ink)
}

fn number_cell(value: &str, width: usize, ink: Ink) -> Cell {
    let padding = width.saturating_sub(format::width(value));
    (format!(" {}{value}", " ".repeat(padding)), None, ink)
}

fn cost_cell(value: f64, unknown: bool, width: usize, ink: Ink, row: &mut Vec<Cell>) {
    if unknown {
        let amount = money(value);
        let padding = width
            .saturating_sub(format::width(&amount))
            .saturating_sub(format::width(UNKNOWN_SUFFIX));
        row.push((format!(" {}{amount}", " ".repeat(padding)), None, ink));
        row.push((UNKNOWN_SUFFIX.to_owned(), None, Ink::Muted));
    } else {
        let shown = cost_text(value, false);
        row.push(number_cell(
            &shown,
            width,
            if value == 0.0 { Ink::Muted } else { ink },
        ));
    }
}

fn draw_entry(
    entry: &Entry<'_>,
    columns: &Columns,
    widths: &Widths,
    label_ink: Ink,
    value_ink: Ink,
    total: bool,
) -> Vec<Cell> {
    let mut row = vec![label_cell(&entry.label, widths.label, label_ink)];
    let count_cell = |value: u64, width: usize| {
        // removed: every section total covers all calls, so a kept count column has a positive total.
        let ink = if value > 0 { value_ink } else { Ink::Muted };
        number_cell(&count_text(value), width, ink)
    };
    if columns.input {
        row.push(count_cell(entry.usage.tokens.input, widths.input));
    }
    if columns.output {
        row.push(count_cell(entry.usage.tokens.output, widths.output));
    }
    if columns.cache_read {
        row.push(count_cell(entry.usage.tokens.cache_read, widths.cache_read));
    }
    if columns.cache_write {
        let cache_write = entry
            .usage
            .tokens
            .cache_write
            .values()
            .fold(0u64, |sum, count| sum.saturating_add(*count));
        row.push(count_cell(cache_write, widths.cache_write));
    }
    if columns.billed {
        if entry.usage.cost.is_none() && !total {
            row.push(number_cell("unknown", widths.billed, Ink::Muted));
        } else {
            cost_cell(
                entry.usage.cost.unwrap_or(0.0),
                entry.unknown_billed,
                widths.billed,
                value_ink,
                &mut row,
            );
        }
    }
    if columns.subscription {
        cost_cell(
            entry.usage.subscription_cost,
            false,
            widths.subscription,
            value_ink,
            &mut row,
        );
    }
    row
}

fn header_row(columns: &Columns, widths: &Widths) -> Vec<Cell> {
    let mut row = vec![label_cell("", widths.label, Ink::Muted)];
    let (billed_label, subscription_label) = match (columns.billed, columns.subscription) {
        (true, false) => ("cost", "subscription"),
        (false, true) => ("billed", "cost"),
        _ => ("billed", "subscription"),
    };
    for (enabled, label, width) in [
        (columns.input, "input", widths.input),
        (columns.output, "output", widths.output),
        (columns.cache_read, "cache read", widths.cache_read),
        (columns.cache_write, "cache write", widths.cache_write),
        (columns.billed, billed_label, widths.billed),
        (
            columns.subscription,
            subscription_label,
            widths.subscription,
        ),
    ] {
        if enabled {
            row.push(number_cell(label, width, Ink::Muted));
        }
    }
    row
}

fn append_table(
    rows: &mut Vec<Vec<Cell>>,
    sections: &mut usize,
    heading: &str,
    entries: &[Entry<'_>],
    columns: &Columns,
    widths: &Widths,
    note: Option<&str>,
) {
    if *sections > 0 {
        rows.push(Vec::new());
    }
    let mut title = vec![(heading.to_owned(), None, Ink::Heading)];
    if let Some(note) = note {
        title.push((format!(" · {note}"), None, Ink::Muted));
    }
    rows.push(title);
    rows.push(header_row(columns, widths));
    rows.extend(
        entries
            .iter()
            .map(|entry| draw_entry(entry, columns, widths, Ink::Plain, Ink::Plain, false)),
    );
    if entries.len() > 1 {
        rows.push(vec![(
            "─".repeat(widths.line_width(columns)),
            None,
            Ink::Muted,
        )]);
        let calls = entries
            .iter()
            .flat_map(|entry| entry.calls.iter().copied())
            .collect::<Vec<_>>();
        let total = entry("total", &calls);
        rows.push(draw_entry(
            &total,
            columns,
            widths,
            Ink::Strong,
            Ink::Strong,
            true,
        ));
    }
    *sections = sections.saturating_add(1);
}

fn cost_note(columns: &Columns, calls: &[&UsageRecorded]) -> Option<&'static str> {
    if columns.billed && columns.subscription {
        return None;
    }
    let billed_calls = calls.iter().any(|call| call.subscription != Some(true));
    let subscription_calls = calls.iter().any(|call| call.subscription == Some(true));
    match (columns.billed, columns.subscription) {
        (true, false) => Some("nothing on subscription"),
        (false, true) => Some("all on subscription · nothing billed"),
        (false, false) if subscription_calls && !billed_calls => {
            Some("all on subscription · nothing billed")
        }
        (false, false) => Some("nothing billed · nothing on subscription"),
        (true, true) => None,
    }
}

fn budget_row(rows: &mut Vec<Vec<Cell>>, budget: Option<f64>, billed: f64) {
    if let Some(budget) = budget {
        let left = (budget - billed).max(0.0);
        rows.push(row(
            format!("budget left {} of {}", money(left), money(budget)),
            Ink::Muted,
        ));
    } else {
        rows.push(row("no budget set (budget.usd)", Ink::Muted));
    }
}

fn row(text: impl Into<String>, ink: Ink) -> Vec<Cell> {
    vec![(text.into(), None, ink)]
}

#[cfg(test)]
#[path = "usage_view_tests.rs"]
mod tests;
