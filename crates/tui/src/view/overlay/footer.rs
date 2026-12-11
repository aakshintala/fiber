//! Shared overlay footer fitting: split entries only at their separator,
//! fill rows greedily, and derive the width and height the footer needs.

use ratatui::style::Style;
use ratatui::text::Span;

use super::Row;

const SEPARATOR: [char; 3] = [' ', '·', ' '];

#[derive(Clone, Copy)]
struct Cell {
    ch: char,
    source: usize,
    style: Style,
}

type SplitPart = (Vec<Cell>, std::ops::Range<usize>);
type KeptEntry = (
    Vec<Cell>,
    Option<Vec<Cell>>,
    Vec<(usize, usize)>,
    Option<Vec<(usize, usize)>>,
);
type FittedRow = (Vec<Cell>, Vec<(usize, usize)>);

/// Greedy rows for `footer` at `inner` columns, dropping separators at breaks.
pub(crate) fn rows(footer: &Row, inner: u16) -> Vec<Row> {
    let inner = usize::from(inner);
    let cells = cells(footer);
    // Ignore body-alignment padding when fitting, but retain it for separator parsing and for
    // the unchanged one-row case.
    let visible = cells.iter().rev().skip_while(|cell| cell.ch == ' ').count();
    let full_width = cells_width(&cells.iter().take(visible).copied().collect::<Vec<_>>())
        .saturating_add(right_width(&footer.right));
    if full_width <= inner {
        return vec![Row {
            spans: footer.spans.clone(),
            right: footer.right.clone(),
            targets: footer.targets.clone(),
            barred: footer.barred,
        }];
    }

    let origins = cell_columns(&cells);
    let (entries, separators) = split(&cells);
    let mut kept: Vec<KeptEntry> = Vec::new();
    let mut previous_nonempty = false;
    for (at, (entry, entry_range)) in entries.into_iter().enumerate() {
        if entry.is_empty() {
            previous_nonempty = false;
            continue;
        }
        let separator = previous_nonempty
            .then(|| separators.get(at.saturating_sub(1)).cloned())
            .flatten();
        let (separator_cells, separator_range) = separator.unzip();
        kept.push((
            entry,
            separator_cells,
            columns_in(&origins, &entry_range),
            separator_range
                .as_ref()
                .map(|range| columns_in(&origins, range)),
        ));
        previous_nonempty = true;
    }

    let mut fitted: Vec<FittedRow> = Vec::new();
    let mut current = Vec::new();
    let mut current_origins: Vec<(usize, usize)> = Vec::new();
    let mut current_width = 0usize;
    for (entry, separator, entry_origins, separator_origins) in kept {
        let entry_width = cells_width(&entry);
        if !current.is_empty() && separator.is_none() {
            fitted.push((
                std::mem::take(&mut current),
                std::mem::take(&mut current_origins),
            ));
            current_width = 0;
        }
        let (separator, separator_origins) = if current.is_empty() {
            (&[][..], &[][..])
        } else {
            (
                separator.as_deref().unwrap_or_default(),
                separator_origins.as_deref().unwrap_or_default(),
            )
        };
        let separator_width = cells_width(separator);
        if !current.is_empty()
            && current_width
                .saturating_add(separator_width)
                .saturating_add(entry_width)
                > inner
        {
            fitted.push((
                std::mem::take(&mut current),
                std::mem::take(&mut current_origins),
            ));
            current_width = 0;
        } else if !current.is_empty() {
            current.extend_from_slice(separator);
            current_origins.extend_from_slice(separator_origins);
            current_width = current_width.saturating_add(separator_width);
        }
        current.extend_from_slice(&entry);
        current_origins.extend_from_slice(&entry_origins);
        current_width = current_width.saturating_add(entry_width);
    }
    if !current.is_empty() {
        fitted.push((current, current_origins));
    }
    if fitted.is_empty() {
        fitted.push((Vec::new(), Vec::new()));
    }

    let last = fitted.len().saturating_sub(1);
    fitted
        .into_iter()
        .enumerate()
        .map(|(at, (cells, origins_in_row))| Row {
            spans: spans(&cells),
            right: if at == last {
                footer.right.clone()
            } else {
                Vec::new()
            },
            targets: carried_targets(&footer.targets, &origins_in_row, &cells, inner),
            barred: false,
        })
        .collect()
}

/// The carried targets for one wrapped row: each target clipped to the
/// drawn cells the row keeps, in the row's own columns; none when the
/// target would be clipped by `inner`.
fn carried_targets(
    targets: &[(u16, u16, crate::mouse::TargetId)],
    origins_in_row: &[(usize, usize)],
    row: &[Cell],
    inner: usize,
) -> Vec<(u16, u16, crate::mouse::TargetId)> {
    let row_columns = cell_columns(row);
    let mut carried = Vec::new();
    for &(start, end, id) in targets {
        let start = usize::from(start);
        let end = usize::from(end);
        if start >= end {
            continue;
        }
        let mut row_start = None;
        let mut row_end = 0usize;
        for (&(cell_start, cell_end), &(local_start, local_end)) in
            origins_in_row.iter().zip(row_columns.iter())
        {
            if cell_start >= start && cell_end <= end {
                if row_start.is_none() {
                    row_start = Some(local_start);
                }
                row_end = local_end;
            }
        }
        if let Some(row_start) = row_start
            && row_start < row_end
            && row_end <= inner
        {
            carried.push((
                u16::try_from(row_start).unwrap_or(u16::MAX),
                u16::try_from(row_end).unwrap_or(u16::MAX),
                id,
            ));
        }
    }
    carried
}

/// The display columns in `range`, walked in order without indexing.
fn columns_in(origins: &[(usize, usize)], range: &std::ops::Range<usize>) -> Vec<(usize, usize)> {
    origins
        .iter()
        .skip(range.start)
        .take(range.end.saturating_sub(range.start))
        .copied()
        .collect()
}

/// Each cell's `[start, end)` display columns, walked in order.
fn cell_columns(cells: &[Cell]) -> Vec<(usize, usize)> {
    let mut columns = Vec::with_capacity(cells.len());
    let mut column = 0usize;
    for cell in cells {
        let next = column.saturating_add(crate::format::width(&cell.ch.to_string()));
        columns.push((column, next));
        column = next;
    }
    columns
}

/// The frame width needed for `footer` on one row, within the overlay limits.
pub(crate) fn width(footer: &Row, area_w: u16) -> u16 {
    let content =
        u16::try_from(spans_width(&footer.spans).saturating_add(right_width(&footer.right)))
            .unwrap_or(u16::MAX);
    super::width(content, content, area_w)
}

/// The footer's row count at `area_w`, after frame and screen width limits.
pub(crate) fn height(footer: &Row, area_w: u16) -> u16 {
    let outer = width(footer, area_w);
    u16::try_from(rows(footer, super::inner(outer)).len()).unwrap_or(u16::MAX)
}

fn cells(footer: &Row) -> Vec<Cell> {
    let mut cells = Vec::new();
    for (source, span) in footer.spans.iter().enumerate() {
        cells.extend(span.content.chars().map(|ch| Cell {
            ch,
            source,
            style: span.style,
        }));
    }
    cells
}

fn split(cells: &[Cell]) -> (Vec<SplitPart>, Vec<SplitPart>) {
    let separators = cells
        .windows(SEPARATOR.len())
        .enumerate()
        .filter_map(|(at, window)| {
            window
                .iter()
                .map(|cell| cell.ch)
                .eq(SEPARATOR)
                .then_some((at, window.to_vec()))
        });
    let mut entries = Vec::new();
    let mut kept_separators = Vec::new();
    let mut start = 0;
    for (at, separator) in separators {
        entries.push((
            cells
                .iter()
                .skip(start)
                .take(at.saturating_sub(start))
                .copied()
                .collect(),
            start..at,
        ));
        kept_separators.push((separator, at..at.saturating_add(SEPARATOR.len())));
        start = at.saturating_add(SEPARATOR.len());
    }
    entries.push((
        cells.iter().skip(start).copied().collect(),
        start..cells.len(),
    ));
    (entries, kept_separators)
}

fn spans(cells: &[Cell]) -> Vec<Span<'static>> {
    let mut out: Vec<(usize, String, Style)> = Vec::new();
    for cell in cells {
        if let Some((source, text, _)) = out.last_mut()
            && *source == cell.source
        {
            text.push(cell.ch);
        } else {
            out.push((cell.source, cell.ch.to_string(), cell.style));
        }
    }
    out.into_iter()
        .map(|(_, text, style)| Span::styled(text, style))
        .collect()
}

fn cells_width(cells: &[Cell]) -> usize {
    let mut width = 0usize;
    let mut source = None;
    let mut text = String::new();
    for cell in cells {
        if source.is_some_and(|source| source != cell.source) {
            width = width.saturating_add(crate::format::width(&text));
            text.clear();
        }
        source = Some(cell.source);
        text.push(cell.ch);
    }
    width.saturating_add(crate::format::width(&text))
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().fold(0usize, |width, span| {
        width.saturating_add(crate::format::width(&span.content))
    })
}

fn right_width(right: &[Span<'_>]) -> usize {
    let width = spans_width(right);
    if right.is_empty() {
        0
    } else {
        width.saturating_add(1)
    }
}

#[cfg(test)]
#[path = "footer_tests.rs"]
mod tests;
