//! The `/quota` view: one row per entry of the `quota` answer, in its
//! order (`docs/tui.md`, "Swapped views").
//!
//! Windows show their remaining share, reset time and pace against the
//! supplied `now_ms`. While the fetch is in flight the header's command
//! reads `/quota · fetching`, over the cached answer.

use crate::view::panel::quota::{credit_figure, window_figure};
use contract::events::{QuotaCredit, QuotaInfo, QuotaWindow};

use crate::swapped::{Frame, Ink, List};
use crate::theme::Role;

/// The quota bars cap at this width, so a wide screen keeps them
/// readable: a full-width bar would drown the figures.
const BAR_W: usize = 24;

/// The swapped frame keeps two columns clear on each side of its body.
const BODY_INSET: usize = 4;

/// One cell of a row: its text, never a click target of its own, and how
/// it draws.
fn cell(text: String, ink: Ink) -> (String, Option<crate::swapped::Spot>, Ink) {
    (text, None, ink)
}

/// A reset time as the view draws it: `resets in` then the duration,
/// minutes rounded down, `3h12m`, and days above a day, `2d4h`.
fn resets_in(mins: u64) -> String {
    if mins >= 1440 {
        format!("{}d{}h", mins / 1440, mins % 1440 / 60)
    } else if mins >= 60 {
        format!("{}h{}m", mins / 60, mins % 60)
    } else {
        format!("{mins}m")
    }
}

/// The figure ink preserves the provider's notice threshold.
fn figure_ink(low: bool) -> Ink {
    Ink::Bold(if low { Role::Error } else { Role::Text })
}

/// The bar ink follows the remaining-share tiers, not the notice threshold.
fn bar_ink(share: f64) -> Ink {
    let share = share.clamp(0.0, 100.0);
    if share < 10.0 {
        Ink::Role(Role::Error)
    } else if share < 25.0 {
        Ink::Role(Role::Warning)
    } else {
        Ink::Role(Role::Accent)
    }
}

type Row = Vec<(String, Option<crate::swapped::Spot>, Ink)>;

/// The quota bars use the inner body's width and leave room for a name and
/// its separator when the terminal is narrower than one full bar.
fn bar_width(width: u16) -> usize {
    BAR_W.min(
        usize::from(width)
            .saturating_sub(BODY_INSET)
            .saturating_sub(2),
    )
}

/// A pace label and the share-of-window mark position, both derived from
/// the frame's deterministic `now_ms` value.
fn pace(window: &QuotaWindow, remaining: f64, now_ms: u64) -> Option<(f64, String, Ink)> {
    let window_ms = window.window_ms.filter(|length| *length > 0)?;
    let resets_at = window.resets_at?;
    let remaining_ms = resets_at.saturating_sub(now_ms).min(window_ms);
    let time_left = remaining_ms as f64 / window_ms as f64 * 100.0;
    let remaining = remaining.clamp(0.0, 100.0);
    if remaining >= time_left {
        return Some((
            time_left,
            " · under pace".to_owned(),
            Ink::Role(Role::Accent),
        ));
    }

    let used = 100.0 - remaining;
    let elapsed_ms = window_ms.saturating_sub(remaining_ms);
    let eta = if elapsed_ms > 0 && used > 0.0 {
        let eta_ms = remaining / used * elapsed_ms as f64;
        if eta_ms.is_finite() && eta_ms < remaining_ms as f64 {
            // `eta_ms` is finite, non-negative, and below the `u64` reset
            // duration before conversion to the reset-time display units.
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "the finite ETA is non-negative and strictly below the u64 reset duration"
            )]
            let eta_minutes = (eta_ms / 60_000.0).floor() as u64;
            format!(", out in ~{}", resets_in(eta_minutes))
        } else {
            String::new()
        }
    } else {
        String::new()
    };
    let ink = if remaining < 10.0 {
        Ink::Role(Role::Error)
    } else {
        Ink::Role(Role::Warning)
    };
    Some((time_left, format!(" · over pace{eta}"), ink))
}

/// The view's bar with an optional time-remaining mark over its cells.
fn bar_row(share: f64, mark: Option<f64>, width: usize) -> Row {
    let cells = width.min(BAR_W);
    let spans = crate::view::panel::quota::bar(share, cells, false);
    let mut spans = spans.into_iter();
    let fill = spans
        .next()
        .map(|span| span.content.into_owned())
        .unwrap_or_default();
    let _track = spans
        .next()
        .map(|span| span.content.into_owned())
        .unwrap_or_default();
    let filled = fill.chars().count();
    let mark_at = mark.and_then(|mark| {
        if cells == 0 {
            return None;
        }
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the clamped share maps to a cell within this bounded bar"
        )]
        let position = (mark.clamp(0.0, 100.0) / 100.0 * cells as f64).floor() as usize;
        Some(position.min(cells.saturating_sub(1)))
    });
    let fill_ink = bar_ink(share);
    let mut row: Row = Vec::new();
    for at in 0..cells {
        let (glyph, ink) = if mark_at == Some(at) {
            ('┃', Ink::Bold(Role::Text))
        } else if at < filled {
            ('▆', fill_ink)
        } else {
            ('▆', Ink::Role(Role::Rule))
        };
        if let Some((last, target, last_ink)) = row.last_mut()
            && target.is_none()
            && *last_ink == ink
        {
            last.push(glyph);
        } else {
            row.push(cell(glyph.to_string(), ink));
        }
    }
    row
}

/// One entry's heading: the provider bold in accent, its credential dim.
fn entry_header(rows: &mut Vec<Row>, info: &QuotaInfo) {
    rows.push(vec![
        cell(info.provider.clone(), Ink::Heading),
        cell(format!(" · {}", info.credential), Ink::Muted),
    ]);
}

/// The combined width of the text in a group of row cells.
fn cells_width(cells: &[(String, Option<crate::swapped::Spot>, Ink)]) -> usize {
    cells.iter().fold(0usize, |width, (text, _, _)| {
        width.saturating_add(crate::format::width(text))
    })
}

/// The width a window line needs with its selected whole suffix elements.
fn window_line_width(
    name: usize,
    bar: usize,
    figure: Option<&str>,
    reset: Option<&str>,
    annotation: Option<&Row>,
    narrow: bool,
) -> usize {
    let mut width = name
        .saturating_add(usize::from(name > 0))
        .saturating_add(bar);
    if let Some(figure) = figure {
        width = width.saturating_add(2 + crate::format::width(figure));
    }
    if let Some(reset) = reset {
        width = width.saturating_add(2 + crate::format::width(reset));
    }
    if !narrow && let Some(annotation) = annotation {
        width = width.saturating_add(cells_width(annotation));
    }
    width
}

/// A provider name cut at its end and padded to the window group's width.
fn window_name(name: &str, width: usize) -> String {
    let shown = crate::text::cut_prose(name, width);
    let padding = width.saturating_sub(crate::format::width(&shown));
    format!("{shown}{}", " ".repeat(padding))
}

/// Adds one window row, plus a second indented annotation row on narrow
/// terminals when pace or an unreachable reason is present.
fn window_rows(
    rows: &mut Vec<Row>,
    window: &QuotaWindow,
    notice_at: f64,
    name_width: usize,
    width: u16,
    now_ms: u64,
    annotation: Option<Row>,
) {
    let Some((figure, share, low)) = window_figure(window, notice_at) else {
        return;
    };
    let narrow = width < 80;
    let body_width = usize::from(width).saturating_sub(BODY_INSET);
    let bar_width = bar_width(width);
    let shown_figure = if figure.ends_with('%') {
        format!("{figure} left")
    } else {
        figure
    };
    let reset = window.resets_at.map(|resets_at| {
        let mins = resets_at.saturating_sub(now_ms) / 60_000;
        format!("resets in {}", resets_in(mins))
    });
    let pace_state = pace(window, share, now_ms);
    let mark = pace_state.as_ref().map(|(mark, _, _)| *mark);
    let annotation = annotation.or_else(|| pace_state.map(|(_, text, ink)| vec![cell(text, ink)]));
    let figure = Some(shown_figure.as_str());
    let mut label_width = name_width.max(1);
    let mut show_figure = true;
    let mut show_reset = reset.is_some();
    let available_label = body_width.saturating_sub(
        window_line_width(
            0,
            bar_width,
            figure,
            reset.as_deref(),
            annotation.as_ref(),
            narrow,
        )
        .saturating_add(1),
    );
    if window_line_width(
        label_width,
        bar_width,
        figure,
        reset.as_deref(),
        annotation.as_ref(),
        narrow,
    ) > body_width
    {
        label_width = available_label.max(1).min(label_width);
    }
    if window_line_width(
        label_width,
        bar_width,
        figure,
        reset.as_deref(),
        annotation.as_ref(),
        narrow,
    ) > body_width
        && show_reset
    {
        show_reset = false;
    }
    if window_line_width(
        label_width,
        bar_width,
        figure,
        show_reset.then_some(reset.as_deref()).flatten(),
        annotation.as_ref(),
        narrow,
    ) > body_width
    {
        show_figure = false;
    }

    let mut row = vec![cell(window_name(&window.name, label_width), Ink::Muted)];
    if label_width > 0 {
        row.push(cell(" ".to_owned(), Ink::Plain));
    }
    row.extend(bar_row(share, mark, bar_width));
    if show_figure {
        row.push(cell("  ".to_owned(), Ink::Plain));
        row.push(cell(shown_figure, figure_ink(low)));
    }
    if show_reset && let Some(reset) = reset {
        row.push(cell("  ".to_owned(), Ink::Plain));
        row.push(cell(reset, Ink::Muted));
    }
    if !narrow && let Some(annotation) = &annotation {
        row.extend(annotation.clone());
    }
    rows.push(row);
    if narrow && let Some(annotation) = annotation {
        let indent = label_width.saturating_add(1);
        let mut annotation_row = vec![cell(" ".repeat(indent), Ink::Plain)];
        annotation_row.extend(annotation);
        rows.push(annotation_row);
    }
}

/// The error label and its optional provider-supplied reason.
fn unreachable_label(info: &QuotaInfo) -> Row {
    let mut row = vec![cell("unreachable".to_owned(), Ink::Role(Role::Error))];
    if let Some(reason) = info.reason.as_deref().filter(|reason| !reason.is_empty()) {
        row.push(cell(format!(" · {reason}"), Ink::Muted));
    }
    row
}

/// The error annotation that replaces a window's pace label.
fn unreachable_annotation(info: &QuotaInfo) -> Row {
    let mut row = vec![cell(" · ".to_owned(), Ink::Muted)];
    row.extend(unreachable_label(info));
    row
}

/// One credit value, optionally followed by its limit and remaining-share bar.
fn credit_row(
    rows: &mut Vec<Row>,
    credit: &QuotaCredit,
    name_width: usize,
    width: u16,
    notice_at: f64,
    annotation: Option<Row>,
) {
    let (_, share, low) = credit_figure(credit, notice_at);
    let amount = match credit.limit {
        Some(limit) => format!("${:.2} left of ${limit:.2}", credit.remaining),
        None => format!("${:.2} left", credit.remaining),
    };
    let label_width = name_width.max(crate::format::width("credit"));
    let mut row = vec![
        cell(window_name("credit", label_width), Ink::Muted),
        cell("  ".to_owned(), Ink::Plain),
        cell(amount, figure_ink(low)),
    ];
    if let Some(share) = share {
        row.push(cell("  ".to_owned(), Ink::Plain));
        row.extend(bar_row(share, None, bar_width(width)));
    }
    if let Some(annotation) = annotation {
        row.extend(annotation);
    }
    rows.push(row);
}

/// One entry's rows: its heading, then its windows in vendor order and
/// its credit, or their last values with the unreachable reason.
fn entry_rows(rows: &mut Vec<Row>, info: &QuotaInfo, notice_at: f64, width: u16, now_ms: u64) {
    entry_header(rows, info);
    let name_width = info
        .windows
        .iter()
        .flatten()
        .map(|window| crate::format::width(&window.name))
        .max()
        .unwrap_or(0)
        .max(crate::format::width("credit"));
    if info.unreachable.is_some() {
        let before = rows.len();
        for window in info.windows.iter().flatten() {
            window_rows(
                rows,
                window,
                notice_at,
                name_width,
                width,
                now_ms,
                Some(unreachable_annotation(info)),
            );
        }
        if let Some(credit) = &info.credit {
            credit_row(
                rows,
                credit,
                name_width,
                width,
                notice_at,
                Some(unreachable_annotation(info)),
            );
        }
        if rows.len() == before {
            rows.push(unreachable_label(info));
        }
        return;
    }
    for window in info.windows.iter().flatten() {
        window_rows(rows, window, notice_at, name_width, width, now_ms, None);
    }
    if let Some(credit) = &info.credit {
        credit_row(rows, credit, name_width, width, notice_at, None);
    }
}

/// The quota rows for the swapped view: while the fetch is in flight the
/// header's command carries the `fetching` mark; one dim line stands in
/// place of the rows with no entries.
pub(crate) fn frame(
    rows: &[QuotaInfo],
    notice_at: f64,
    fetching: bool,
    list: List,
    width: u16,
    now_ms: u64,
) -> Frame {
    let mut out = Vec::new();
    if rows.is_empty() {
        out.push(vec![cell(
            "No provider reports quota".to_owned(),
            Ink::Muted,
        )]);
    }
    let mut previous_provider = None;
    for info in rows {
        if previous_provider.is_some_and(|provider| provider != info.provider) {
            out.push(vec![cell(String::new(), Ink::Plain)]);
        }
        entry_rows(&mut out, info, notice_at, width, now_ms);
        previous_provider = Some(info.provider.as_str());
    }
    Frame {
        footer_action: false,
        joins: Vec::new(),
        chrome: None,
        title: "Quota".to_owned(),
        command: if fetching {
            "/quota · fetching".to_owned()
        } else {
            "/quota".to_owned()
        },
        rows: out,
        list: list.blur(),
        gutter_mark: ratatui::style::Style::default(),
        below: Vec::new(),
        field: None,
        footer: "↑↓/PgUp/PgDn scroll".to_owned(),
    }
}

#[cfg(test)]
#[path = "quota_view_tests.rs"]
mod tests;
