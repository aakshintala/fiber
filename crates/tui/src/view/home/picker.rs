//! Home's workspace picker drawing: the typed picker's body rows,
//! the picker's footer, and the typed and untyped picker draws. The
//! draws read only picker state. The parent chooses the untyped window
//! and supplies the typed picker's box top; each draw lays out its own
//! overlay.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use crate::app::App;
use crate::format::cut;
use crate::home::{Spot, TypedScreen};
use crate::mouse::{Target, TargetId};
use crate::text::{cut_left, to_u16};
use crate::theme::Role;
use crate::view::{completions, overlay};

/// One body row of the typed workspace picker, top to bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TypedRow {
    /// The typed path's row, with its cursor.
    Typed,
    /// The completion at its index into the draw list.
    Completion(usize),
    /// The dim "no such directory" row, in place of the completions.
    Missing,
    /// The blank row standing the header off the completions.
    Blank,
    /// The dim "── recents ──" header.
    Header,
    /// The recent at its index into the current recents.
    Recent(usize),
}

/// The typed picker's body rows within `room` rows: the typed row
/// always draws, and the focused row draws whenever the room holds
/// more than it. The blank row and the header draw exactly when a
/// recent row draws, and the separators yield first: with a recent
/// focused and no room for them, the recent stands without them.
/// `focus` indexes the completions then the recents, as the screen
/// carries it; `missing` swaps the completions for the one dim row.
pub(super) fn typed_body(
    completions: usize,
    recents: usize,
    focus: Option<usize>,
    missing: bool,
    room: usize,
) -> Vec<TypedRow> {
    let mut rows = vec![TypedRow::Typed];
    let mut budget = room.saturating_sub(1);
    let focused_recent = match focus {
        Some(at) if at >= completions && recents > 0 => Some(
            at.saturating_sub(completions)
                .min(recents.saturating_sub(1)),
        ),
        Some(_) | None => None,
    };
    if let Some(recent) = focused_recent {
        if budget >= 3 {
            let (off, take) = completions::window(recent, recents, budget.saturating_sub(2));
            let shown = budget.saturating_sub(2).saturating_sub(take);
            // The nearest completions fill what the recents leave, above
            // the header; the missing row takes their place.
            if missing && shown > 0 {
                rows.push(TypedRow::Missing);
            } else if shown > 0 {
                let (coff, ctake) =
                    completions::window(completions.saturating_sub(1), completions, shown);
                rows.extend((coff..coff.saturating_add(ctake)).map(TypedRow::Completion));
            }
            rows.push(TypedRow::Blank);
            rows.push(TypedRow::Header);
            rows.extend((off..off.saturating_add(take)).map(TypedRow::Recent));
        } else if budget == 2 {
            // One context row beside the focused recent: the next
            // recent, else the nearest completion, else the missing row.
            if recent.saturating_add(1) < recents {
                rows.push(TypedRow::Recent(recent));
                rows.push(TypedRow::Recent(recent.saturating_add(1)));
            } else if missing {
                rows.push(TypedRow::Missing);
                rows.push(TypedRow::Recent(recent));
            } else if completions > 0 {
                rows.push(TypedRow::Completion(completions.saturating_sub(1)));
                rows.push(TypedRow::Recent(recent));
            } else {
                rows.push(TypedRow::Recent(recent));
            }
        } else if budget >= 1 {
            rows.push(TypedRow::Recent(recent));
        }
        return rows;
    }
    let anchor = match focus {
        Some(at) if at < completions => at,
        Some(_) | None => 0,
    };
    if missing {
        if budget >= 1 {
            rows.push(TypedRow::Missing);
            budget = budget.saturating_sub(1);
        }
    } else if budget > 0 {
        let (off, take) = completions::window(anchor, completions, budget);
        rows.extend((off..off.saturating_add(take)).map(TypedRow::Completion));
        budget = budget.saturating_sub(take);
    }
    if recents > 0 && budget >= 3 {
        let (off, take) = completions::window(0, recents, budget.saturating_sub(2));
        rows.push(TypedRow::Blank);
        rows.push(TypedRow::Header);
        rows.extend((off..off.saturating_add(take)).map(TypedRow::Recent));
    }
    rows
}

/// The workspace picker's footer: what the mouse does.
pub(super) fn picker_footer(escapes: bool) -> overlay::Row {
    let mut legend = vec![("↑↓", "move"), ("Enter", "open")];
    if escapes {
        legend.push(("Esc", "closes"));
    }
    overlay::legend(&legend)
}

/// Draws the typed workspace picker over `area`: the typed row with
/// its cursor, completions with the focused one on the bar, the blank
/// row, the dim header and the dim recents, with a focused recent barred.
/// Completion rows take clicks by name-derived identity; recent rows use
/// their index into the current recents. Typed, missing, blank and header
/// rows have no target. It centres over `area` while that keeps it clear of
/// the input box's top row `box_top`; otherwise, when it
/// fits above the box, its bottom edge sits on the row above the box.
/// A screen too short for that keeps it centred, over the box.
#[allow(
    clippy::too_many_arguments,
    reason = "a picker draw needs its window, place and targets"
)]
#[allow(
    clippy::indexing_slicing,
    reason = "typed_body builds both indices from the same collections, so both are in range"
)]
pub(super) fn draw_typed_picker(
    app: &App,
    typed: &TypedScreen,
    recents: &[String],
    focus: Option<usize>,
    escapes: bool,
    (area, box_top): (Rect, u16),
    top: usize,
    buf: &mut Buffer,
    targets: &mut Vec<Target>,
) -> Rect {
    // The content wraps at the preferred width first: rows are built
    // once at what fits, and the frame shrinks to what they need.
    let room = usize::from(55u16.saturating_sub(crate::text::to_u16(crate::swapped::FRAME_INSET)))
        .min(usize::from(area.width.saturating_sub(crate::text::to_u16(
            crate::swapped::FRAME_INSET,
        ))));
    // The typed row holds `› `, the text and the drawn cursor.
    let text = room.saturating_sub(3);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().add_modifier(Modifier::DIM);
    let info = Style::new().fg(Role::Info.color());
    // The chrome is two edges, two pad rows, the title and its gap, and
    // the footer's gap and rows.
    const CHROME: u16 = 8;
    let footer = picker_footer(escapes);
    let footer_rows = overlay::footer::height(&footer, area.width);
    let chrome = CHROME.saturating_sub(1).saturating_add(footer_rows);
    // Build the full body so the shared frame, rather than a separate
    // picker window, applies the scroll offset exactly once.
    let body_rows = typed_body(
        typed.completions.len(),
        recents.len(),
        focus,
        typed.missing,
        usize::MAX,
    );
    let tall = to_u16(body_rows.len()).saturating_add(chrome);
    let centred_bottom = area
        .y
        .saturating_add(area.height.saturating_sub(tall) / 2)
        .saturating_add(tall);
    // Above the box: the centred place when it is clear of the box,
    // else the bottom edge on the row above it.
    let place = if tall <= box_top.saturating_sub(area.y) {
        overlay::Place::Across {
            bottom: centred_bottom.min(box_top),
        }
    } else {
        overlay::Place::Centre
    };
    let overall = |row: &TypedRow| match row {
        TypedRow::Completion(at) => Some(*at),
        TypedRow::Recent(at) => Some(typed.completions.len().saturating_add(*at)),
        TypedRow::Typed | TypedRow::Missing | TypedRow::Blank | TypedRow::Header => None,
    };
    let mut body = Vec::with_capacity(body_rows.len());
    for row in &body_rows {
        let focused = overall(row).is_some_and(|at| Some(at) == focus);
        match row {
            TypedRow::Typed => {
                let (symbol, style) =
                    crate::view::cursor::cursor_cell(None, Role::Surface, Role::Text);
                body.push(overlay::Row {
                    spans: vec![
                        Span::styled("› ".to_owned(), info),
                        Span::raw(cut_left(&typed.text, text)),
                        Span::styled(symbol, style),
                    ],
                    right: Vec::new(),
                    targets: Vec::new(),
                    barred: false,
                });
            }
            TypedRow::Completion(at) => {
                let name = &typed.completions[*at];
                body.push(overlay::Row {
                    spans: vec![
                        Span::styled(
                            if focused { "› " } else { "  " }.to_owned(),
                            if focused { bold } else { dim },
                        ),
                        Span::styled(cut(name, text), if focused { bold } else { Style::new() }),
                    ],
                    right: Vec::new(),
                    targets: vec![(
                        0,
                        u16::MAX,
                        TargetId::Home(Spot::PickCompletion(crate::home::CompletionId::for_name(
                            name,
                        ))),
                    )],
                    barred: focused,
                });
            }
            TypedRow::Missing => body.push(overlay::Row {
                spans: vec![
                    Span::styled("  ".to_owned(), dim),
                    Span::styled("no such directory".to_owned(), dim),
                ],
                right: Vec::new(),
                targets: Vec::new(),
                barred: false,
            }),
            TypedRow::Blank => body.push(overlay::Row {
                spans: Vec::new(),
                right: Vec::new(),
                targets: Vec::new(),
                barred: false,
            }),
            TypedRow::Header => body.push(overlay::Row {
                spans: vec![Span::styled("── recents ──".to_owned(), dim)],
                right: Vec::new(),
                targets: Vec::new(),
                barred: false,
            }),
            TypedRow::Recent(at) => {
                let name = &recents[*at];
                body.push(overlay::Row {
                    spans: vec![
                        Span::styled(
                            if focused { "› " } else { "  " }.to_owned(),
                            if focused { bold } else { dim },
                        ),
                        Span::styled(cut(name, text), if focused { bold } else { dim }),
                    ],
                    right: Vec::new(),
                    targets: vec![(0, u16::MAX, TargetId::Home(Spot::Pick(*at)))],
                    barred: focused,
                });
            }
        }
    }
    let title = if app.fork_picker_open() {
        "Fork to continue"
    } else {
        "Workspaces"
    };
    let framed = overlay::Overlay {
        title: Some((title.to_owned(), None)),
        close: None,
        body,
        footer: Some(footer),
        prefer: 55,
    };
    let fixed_body = 1;
    let slab = overlay::draw_from_fixed_body(buf, area, &framed, place, top, fixed_body, targets);
    // Picker rows are cut to one visual row each; each starts its own
    // line.
    let joins = vec![crate::rows::Join::Break; framed.body.len()];
    overlay::note_overlay_from_fixed_body(
        app, buf, slab, &framed, area, place, top, fixed_body, &joins,
    );
    slab
}

/// Places an untyped picker above the input box when the frame fits there.
fn untyped_place(app: &App, area: Rect) -> overlay::Place {
    app.home_screen()
        .map_or(overlay::Place::Centre, |screen| overlay::Place::Across {
            bottom: super::layout(app, &screen, area).box_top,
        })
}

/// Draws the workspace picker over `area`: `window` with the selection
/// barred, in the overlay frame above the input box when it fits. A long
/// path is cut on the right; rows keep their pick targets.
#[allow(
    clippy::too_many_arguments,
    reason = "a picker draw needs its window, place and targets"
)]
pub(super) fn draw_picker(
    app: &App,
    items: &[String],
    selected: usize,
    footer: overlay::Row,
    area: Rect,
    top: usize,
    buf: &mut Buffer,
    targets: &mut Vec<Target>,
) -> Rect {
    // The content wraps at the preferred width first: rows are built
    // once at what fits, and the frame shrinks to what they need.
    let room = usize::from(55u16.saturating_sub(crate::text::to_u16(crate::swapped::FRAME_INSET)))
        .min(usize::from(area.width.saturating_sub(crate::text::to_u16(
            crate::swapped::FRAME_INSET,
        ))));
    let text = room.saturating_sub(2);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().add_modifier(Modifier::DIM);
    let body = items
        .iter()
        .enumerate()
        .map(|(at, item)| {
            let focused = at == selected;
            overlay::Row {
                spans: vec![
                    Span::styled(
                        if focused { "› " } else { "  " }.to_owned(),
                        if focused { bold } else { dim },
                    ),
                    Span::raw(cut(item, text)),
                ],
                right: Vec::new(),
                targets: vec![(0, u16::MAX, TargetId::Home(Spot::Pick(at)))],
                barred: focused,
            }
        })
        .collect();
    let title = if app.fork_picker_open() {
        "Fork to continue"
    } else {
        "Workspaces"
    };
    let framed = overlay::Overlay {
        title: Some((title.to_owned(), None)),
        close: None,
        body,
        footer: Some(footer),
        prefer: 55,
    };
    let place = untyped_place(app, area);
    let slab = overlay::draw_from(buf, area, &framed, place, top, targets);
    // Picker rows are cut to one visual row each; each starts its own
    // line.
    let joins = vec![crate::rows::Join::Break; framed.body.len()];
    overlay::note_overlay_from(app, buf, slab, &framed, area, place, top, &joins);
    slab
}

/// The full row count of the current picker body.
pub(crate) fn body_len(app: &App) -> usize {
    let Some(picker) = app.home_screen().and_then(|screen| screen.picker) else {
        return 0;
    };
    picker.typed.as_ref().map_or(picker.recents.len(), |typed| {
        typed_body(
            typed.completions.len(),
            picker.recents.len(),
            picker.focus,
            typed.missing,
            usize::MAX,
        )
        .len()
    })
}

/// The number of body rows the current picker frame displays per page.
pub(crate) fn visible_rows(app: &App, area: Rect) -> usize {
    let Some(picker) = app.home_screen().and_then(|screen| screen.picker) else {
        return 0;
    };
    let body_len = picker.typed.as_ref().map_or(picker.recents.len(), |typed| {
        typed_body(
            typed.completions.len(),
            picker.recents.len(),
            picker.focus,
            typed.missing,
            usize::MAX,
        )
        .len()
    });
    let row_width = usize::from(
        area.width
            .saturating_sub(crate::text::to_u16(crate::swapped::FRAME_INSET))
            .min(51),
    );
    let body = (0..body_len)
        .map(|_| overlay::Row {
            spans: vec![Span::raw("x".repeat(row_width))],
            right: Vec::new(),
            targets: Vec::new(),
            barred: picker.focus.is_some(),
        })
        .collect();
    let framed = overlay::Overlay {
        title: Some(("Workspaces".to_owned(), None)),
        close: None,
        body,
        footer: Some(picker_footer(picker.escapes)),
        prefer: 55,
    };
    let fixed_body = usize::from(picker.typed.is_some());
    // Placement changes the slab's position, not the number of body rows.
    overlay::body_rows_from_fixed_body(&framed, area, overlay::Place::Centre, 0, fixed_body)
        .1
        .len()
        .saturating_sub(fixed_body)
}

/// The nearest focusable picker choice in the window, as its focus index,
/// preferring the upper row on a tie.
pub(crate) fn focus_in_window(
    app: &App,
    top: usize,
    visible: usize,
    near: Option<usize>,
) -> Option<usize> {
    let picker = app.home_screen()?.picker?;
    let fixed_body = usize::from(picker.typed.is_some());
    let start = fixed_body.saturating_add(top);
    let end = start.saturating_add(visible);
    let near = near.unwrap_or(top);
    let mut choices = if let Some(typed) = picker.typed.as_ref() {
        typed_body(
            typed.completions.len(),
            picker.recents.len(),
            picker.focus,
            typed.missing,
            usize::MAX,
        )
        .into_iter()
        .enumerate()
        .filter_map(|(body, row)| {
            if body < start || body >= end {
                return None;
            }
            let body = body.saturating_sub(fixed_body);
            match row {
                TypedRow::Completion(at) => Some((body, at)),
                TypedRow::Recent(at) => Some((body, typed.completions.len().saturating_add(at))),
                TypedRow::Typed | TypedRow::Missing | TypedRow::Blank | TypedRow::Header => None,
            }
        })
        .collect::<Vec<_>>()
    } else {
        (top..end.min(picker.recents.len()))
            .map(|body| (body, body))
            .collect()
    };
    choices.sort_by_key(|(body, _)| (body.abs_diff(near), *body));
    choices.first().map(|(_, focus)| *focus)
}

/// The focused choice's row in the full picker body, if it has one.
pub(crate) fn focused_body_index(app: &App) -> Option<usize> {
    let picker = app.home_screen()?.picker?;
    let focus = picker.focus?;
    let Some(typed) = picker.typed.as_ref() else {
        return Some(focus);
    };
    let rows = typed_body(
        typed.completions.len(),
        picker.recents.len(),
        picker.focus,
        typed.missing,
        usize::MAX,
    );
    rows.iter().position(|row| match row {
        TypedRow::Completion(at) => *at == focus,
        TypedRow::Recent(at) => typed.completions.len().saturating_add(*at) == focus,
        TypedRow::Typed | TypedRow::Missing | TypedRow::Blank | TypedRow::Header => false,
    })
}

#[cfg(test)]
mod tests {
    use super::{draw_picker, picker_footer};
    use crate::app::App;
    use crate::home::Spot;
    use crate::mouse::TargetId;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use std::path::PathBuf;

    #[test]
    fn a_scrolled_recent_window_keeps_targets_on_their_full_list_indices() {
        let mut app = App::new(PathBuf::from("/w"));
        let area = Rect::new(0, 0, 80, 16);
        app.set_size(area.width, area.height);
        let items: Vec<String> = (0..20)
            .map(|index| format!("/workspace-{index:02}"))
            .collect();
        let mut buf = Buffer::empty(area);
        let mut targets = Vec::new();
        let slab = draw_picker(
            &app,
            &items,
            5,
            picker_footer(true),
            area,
            5,
            &mut buf,
            &mut targets,
        );

        assert!(!slab.is_empty());
        assert!(crate::view::text(&buf).contains("PgUp/PgDn page"));
        assert!(targets.iter().any(|target| {
            target.id == TargetId::Home(Spot::Pick(5)) && target.rect.y > slab.y
        }));
        assert!(
            !targets
                .iter()
                .any(|target| target.id == TargetId::Home(Spot::Pick(4)))
        );
        assert!(
            targets
                .iter()
                .any(|target| { matches!(target.id, TargetId::Home(Spot::Pick(at)) if at > 5) })
        );
    }
}
