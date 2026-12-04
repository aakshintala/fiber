//! The hooks install offer while a refused `start` waits on it
//! (`docs/extensions.md`, "Hooks declared in configuration"): the title,
//! the dim blocking-names line, and the choice rows, Enter's focused.

use crate::app::App;
use crate::home::{HooksChoice, Spot};
use crate::mouse::{Target, TargetId};
use crate::view::overlay::{self, Place};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

/// The offer's choices: installing and starting, or cancelling, each
/// beside the click it takes.
const CHOICES: [(&str, &str, HooksChoice); 2] = [
    ("Enter", "install and start", HooksChoice::Install),
    ("Esc", "cancel", HooksChoice::Cancel),
];

/// The offer's names for display: sorted and comma-separated, with
/// control characters as spaces, so the frame wraps plain text.
fn display(names: &[String]) -> String {
    let mut names: Vec<String> = names
        .iter()
        .map(|name| crate::text::controls_to_space(name))
        .collect();
    names.sort();
    names.join(", ")
}

/// The offer actions and hint stay in the frame footer while names scroll.
fn choices_footer(inner: u16) -> crate::view::overlay::Row {
    let labels: Vec<(&str, &str)> = CHOICES
        .iter()
        .map(|(key, label, _)| (*key, *label))
        .collect();
    let mut choices = overlay::choices(&labels, 0, inner).into_iter();
    let mut install = choices.next().unwrap_or_else(|| overlay::hint(""));
    let cancel = choices.next().unwrap_or_else(|| overlay::hint(""));
    for span in &mut install.spans {
        span.style = span.style.patch(
            ratatui::style::Style::new()
                .fg(crate::look::BAR_TEXT)
                .bg(crate::theme::Role::Accent.color())
                .add_modifier(ratatui::style::Modifier::BOLD),
        );
    }

    let width = |row: &crate::view::overlay::Row| {
        row.spans.iter().fold(0usize, |width, span| {
            width.saturating_add(crate::format::width(&span.content))
        })
    };
    let install_width = width(&install);
    let cancel_start = install_width.saturating_add(3);
    let cancel_end = cancel_start.saturating_add(width(&cancel));
    let mut spans = install.spans;
    let separator = || {
        ratatui::text::Span::styled(
            " · ".to_owned(),
            ratatui::style::Style::new().add_modifier(ratatui::style::Modifier::DIM),
        )
    };
    spans.push(separator());
    spans.extend(cancel.spans);
    spans.push(separator());
    spans.extend(overlay::hint("click a choice").spans);
    crate::view::overlay::Row {
        spans,
        right: Vec::new(),
        targets: vec![
            (
                0,
                u16::try_from(install_width).unwrap_or(u16::MAX),
                TargetId::Home(Spot::HooksOffer(HooksChoice::Install)),
            ),
            (
                u16::try_from(cancel_start).unwrap_or(u16::MAX),
                u16::try_from(cancel_end).unwrap_or(u16::MAX),
                TargetId::Home(Spot::HooksOffer(HooksChoice::Cancel)),
            ),
        ],
        barred: false,
    }
}

/// Footer wrapping drops targets when it needs multiple rows. Restore
/// the hook choices where the rendered footer gives each entry room.
fn restore_choice_targets(slab: Rect, buf: &Buffer, targets: &mut Vec<Target>) {
    for (key, prefix, width, choice) in [
        ("Enter", 2usize, 26usize, HooksChoice::Install),
        ("Esc", 2usize, 15usize, HooksChoice::Cancel),
    ] {
        let id = TargetId::Home(Spot::HooksOffer(choice));
        if targets.iter().any(|target| target.id == id) {
            continue;
        }
        for y in (slab.y..slab.bottom()).rev() {
            let mut row = String::new();
            for x in slab.x..slab.right() {
                row.push_str(buf[(x, y)].symbol());
            }
            let Some(at) = row.find(key) else {
                continue;
            };
            let key_col = crate::format::width(&row[..at]);
            let start = key_col.saturating_sub(prefix);
            let x = slab
                .x
                .saturating_add(u16::try_from(start).unwrap_or(u16::MAX));
            let rect =
                Rect::new(x, y, u16::try_from(width).unwrap_or(u16::MAX), 1).intersection(slab);
            if !rect.is_empty() {
                targets.push(Target { id, rect });
                break;
            }
        }
    }
}

/// The offer's full wrapped frame and copy joins, or none while the
/// names query runs or the offer is closed.
fn framed(app: &App, area: Rect) -> Option<(overlay::Overlay, Vec<crate::rows::Join>)> {
    let names = app.hooks_offer_names()?;
    let choices: Vec<(&str, &str, TargetId)> = CHOICES
        .iter()
        .map(|(key, label, choice)| (*key, *label, TargetId::Home(Spot::HooksOffer(*choice))))
        .collect();
    let message = format!(
        "Configuration declares blocking hooks: {}.",
        display(&names)
    );
    let inner = overlay::question_inner(area.width);
    let mut body = overlay::wrapped_text_rows(&message, inner.into(), "", "");
    for row in &mut body {
        for span in &mut row.spans {
            span.style = ratatui::style::Style::new().add_modifier(ratatui::style::Modifier::DIM);
        }
    }
    let joins: Vec<crate::rows::Join> = crate::format::wrap_joined(&message, usize::from(inner))
        .into_iter()
        .map(|(_, join)| join)
        .collect();
    let mut question = overlay::choice_question(
        "Install hooks?",
        String::new(),
        TargetId::Home(Spot::HooksOffer(HooksChoice::Cancel)),
        &choices,
        "click a choice",
    );
    question.body = body;
    question.footer = Some(choices_footer(u16::try_from(inner).unwrap_or(u16::MAX)));
    let mut joins = joins;
    joins.resize(question.body.len(), crate::rows::Join::Break);
    Some((question, joins))
}

/// The offer's next body offset for a row step or one displayed page.
pub(crate) fn scroll_top(
    app: &App,
    area: Rect,
    top: usize,
    rows: Option<usize>,
    down: bool,
) -> usize {
    let Some((question, _)) = framed(app, area) else {
        return top;
    };
    match rows {
        Some(rows) => overlay::scroll_top_by(&question, area, Place::Centre, top, rows, down),
        None => overlay::scroll_top_page(&question, area, Place::Centre, top, down),
    }
}

/// Draws the hooks install offer as the framed `HooksOffer` surface,
/// returning the slab it drew, or nothing with the offer closed or its
/// names still on the worker.
pub(crate) fn draw(app: &App, area: Rect, buf: &mut Buffer, targets: &mut Vec<Target>) -> Rect {
    let Some((question, joins)) = framed(app, area) else {
        return Rect::default();
    };
    let top = app.hooks_offer_top();
    let before = targets.len();
    let slab = overlay::draw_from(buf, area, &question, Place::Centre, top, targets);
    overlay::note_overlay_from(app, buf, slab, &question, area, Place::Centre, top, &joins);
    restore_choice_targets(slab, buf, targets);
    // One slab-wide target under the frame's own targets, as the delete
    // question keeps: the ✕ and the choices keep their clicks, and every
    // other frame cell swallows its click instead of reaching the rows
    // under it.
    if !slab.is_empty() {
        targets.insert(
            before.min(targets.len()),
            Target {
                id: TargetId::Home(Spot::Question),
                rect: slab,
            },
        );
    }
    slab
}

#[cfg(test)]
#[path = "hooks_offer_tests.rs"]
mod tests;
