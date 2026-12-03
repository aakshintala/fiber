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

    let (entries, separators) = split(&cells);
    let mut kept: Vec<(Vec<Cell>, Option<Vec<Cell>>)> = Vec::new();
    let mut previous_nonempty = false;
    for (at, entry) in entries.into_iter().enumerate() {
        if entry.is_empty() {
            previous_nonempty = false;
            continue;
        }
        let separator = previous_nonempty
            .then(|| separators.get(at.saturating_sub(1)).cloned())
            .flatten();
        kept.push((entry, separator));
        previous_nonempty = true;
    }

    let mut fitted: Vec<Vec<Cell>> = Vec::new();
    let mut current = Vec::new();
    let mut current_width = 0usize;
    for (entry, separator) in kept {
        let entry_width = cells_width(&entry);
        if !current.is_empty() && separator.is_none() {
            fitted.push(std::mem::take(&mut current));
            current_width = 0;
        }
        if entry_width > inner {
            if !current.is_empty() {
                fitted.push(std::mem::take(&mut current));
                current_width = 0;
            }
            fitted.push(entry);
            continue;
        }

        let separator = if current.is_empty() {
            &[][..]
        } else {
            separator.as_deref().unwrap_or_default()
        };
        let separator_width = cells_width(separator);
        if !current.is_empty()
            && current_width
                .saturating_add(separator_width)
                .saturating_add(entry_width)
                > inner
        {
            fitted.push(std::mem::take(&mut current));
            current_width = 0;
        } else if !current.is_empty() {
            current.extend_from_slice(separator);
            current_width = current_width.saturating_add(separator_width);
        }
        current.extend_from_slice(&entry);
        current_width = current_width.saturating_add(entry_width);
    }
    if !current.is_empty() {
        fitted.push(current);
    }
    if fitted.is_empty() {
        fitted.push(Vec::new());
    }

    let last = fitted.len().saturating_sub(1);
    fitted
        .into_iter()
        .enumerate()
        .map(|(at, cells)| Row {
            spans: spans(&cells),
            right: if at == last {
                footer.right.clone()
            } else {
                Vec::new()
            },
            targets: Vec::new(),
            barred: false,
        })
        .collect()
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

fn split(cells: &[Cell]) -> (Vec<Vec<Cell>>, Vec<Vec<Cell>>) {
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
        entries.push(
            cells
                .iter()
                .skip(start)
                .take(at.saturating_sub(start))
                .copied()
                .collect(),
        );
        kept_separators.push(separator);
        start = at.saturating_add(SEPARATOR.len());
    }
    entries.push(cells.iter().skip(start).copied().collect());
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
