//! The key map overlay's drawing: every binding by area with its other
//! paths (`docs/tui.md`, "Bindings"). It docks at the bottom, full width,
//! in the overlay frame.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use crate::app::App;
use crate::bindings::BINDINGS;
use crate::format::{width, wrap, wrap_joined};
use crate::keymap::{self, Columns};
use crate::mouse::{Target, TargetId};
use crate::theme::Role;
use crate::view::overlay::{self, Place, Row};

/// The dim lines under the title: what the map lists, and its counts.
fn dim_lines() -> (String, String) {
    let others = BINDINGS
        .iter()
        .filter(|binding| !binding.other_paths.is_empty())
        .count();
    (
        "Every binding by area, with its other paths.".to_owned(),
        format!("{} actions, {} with other paths", BINDINGS.len(), others),
    )
}

/// One dim body row.
fn dim_row(text: &str) -> Row {
    Row {
        spans: vec![Span::styled(
            text.to_owned(),
            Style::new().add_modifier(Modifier::DIM),
        )],
        right: Vec::new(),
        targets: Vec::new(),
        barred: false,
    }
}

/// The tabs, greedily packed into rows with a two-column gap. Each tab's
/// content columns are its click target; the gap has no target.
fn tabs_rows(tab: usize, inner: u16) -> Vec<Row> {
    let names = std::iter::once("All")
        .chain(keymap::areas())
        .collect::<Vec<_>>();
    keymap::tab_layout(inner)
        .into_iter()
        .map(|cells| {
            let mut row = Row {
                spans: Vec::new(),
                right: Vec::new(),
                targets: Vec::new(),
                barred: false,
            };
            let mut used = 0u16;
            for cell in cells {
                if cell.start > used {
                    row.spans
                        .push(Span::raw(" ".repeat(usize::from(cell.start - used))));
                }
                let style = if cell.tab == tab {
                    Style::new()
                        .fg(crate::look::BAR_TEXT)
                        .bg(crate::look::TAB_BAR)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::new().add_modifier(Modifier::DIM)
                };
                // `names` and the layout cells come from the same tab
                // iterator, so `cell.tab` is always in range; the `else`
                // keeps the row instead of panicking.
                let Some(name) = names.get(cell.tab) else {
                    continue;
                };
                row.spans.push(Span::styled(name.to_owned(), style));
                row.targets
                    .push((cell.start, cell.end, TargetId::KeymapTab(cell.tab)));
                used = cell.end;
            }
            row
        })
        .collect()
}

/// The search line: what it matches, the prompt, the typed query and its
/// cursor after it.
fn search_row(query: &str) -> Row {
    let (symbol, style) = crate::view::cursor::cursor_cell(None, Role::Surface, Role::Text);
    Row {
        spans: vec![
            Span::styled(
                "Type to search shortcuts".to_owned(),
                Style::new().add_modifier(Modifier::DIM),
            ),
            Span::styled("› ".to_owned(), Style::new().add_modifier(Modifier::DIM)),
            Span::styled(query.to_owned(), Style::new().add_modifier(Modifier::BOLD)),
            Span::styled(symbol, style),
        ],
        right: Vec::new(),
        targets: Vec::new(),
        barred: false,
    }
}

/// One column's wrapped rows, each padded to the column's width.
fn column(text: &str, wide: u16) -> Vec<String> {
    let wide = usize::from(wide).max(1);
    wrap(text, wide)
        .into_iter()
        .map(|line| format!("{line}{}", " ".repeat(wide.saturating_sub(width(&line)))))
        .collect()
}

/// The action column's row texts with each row split into the
/// description's and the condition's part: the condition hangs with the
/// action it follows.
fn action_rows(description: &str, condition: &str, wide: u16) -> Vec<(String, String)> {
    let wide = usize::from(wide).max(1);
    let full = if condition.is_empty() {
        description.to_owned()
    } else {
        format!("{description} ({condition})")
    };
    let desc_len = description.chars().count();
    let mut out = Vec::new();
    let mut consumed = 0;
    for (row, join) in wrap_joined(&full, wide) {
        let start = consumed + usize::from(join == crate::rows::Join::WrapSpace);
        let mut head = String::new();
        let mut tail = String::new();
        for (at, ch) in row.chars().enumerate() {
            if start + at < desc_len {
                head.push(ch);
            } else {
                tail.push(ch);
            }
        }
        consumed = start + row.chars().count();
        out.push((head, tail));
    }
    if out.is_empty() {
        out.push((String::new(), String::new()));
    }
    out
}
/// One binding's display rows: the area dim, the action with any
/// condition dim in parentheses after it, and the keys dim, each column
/// wrapping inside its own width. The focused binding reads bold
/// throughout on the bar; `down` puts a dim ↓ in its last row's gutter.
fn binding_rows(
    binding: &crate::bindings::Binding,
    shown: &str,
    cols: &Columns,
    focused: bool,
    down: bool,
) -> Vec<Row> {
    let (_, _, paths) = keymap::row_text(binding, shown);
    let areas = column(binding.area, cols.area);
    let acted = action_rows(binding.description, binding.when, cols.action);
    let keys = column(&paths, cols.keys);
    let rows = areas.len().max(acted.len()).max(keys.len());
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().add_modifier(Modifier::DIM);
    let mut out = Vec::new();
    for row in 0..rows {
        let gutter = if focused && row == 0 {
            Span::styled("› ".to_owned(), bold)
        } else if down && row == rows - 1 {
            Span::styled("↓ ".to_owned(), dim)
        } else {
            Span::raw("  ".to_owned())
        };
        let area_style = if focused { bold } else { dim };
        let action_style = if focused { bold } else { Style::default() };
        let cond_style = if focused { bold } else { dim };
        let keys_style = if focused { bold } else { dim };
        let (head, tail) = acted.get(row).cloned().unwrap_or_default();
        let area_text = areas
            .get(row)
            .cloned()
            .unwrap_or_else(|| " ".repeat(usize::from(cols.area)));
        let keys_text = keys
            .get(row)
            .cloned()
            .unwrap_or_else(|| " ".repeat(usize::from(cols.keys)));
        let fill = usize::from(cols.action)
            .saturating_sub(width(&head))
            .saturating_sub(width(&tail));
        out.push(Row {
            spans: vec![
                gutter,
                Span::styled(area_text, area_style),
                Span::raw("  ".to_owned()),
                Span::styled(head, action_style),
                Span::styled(tail, cond_style),
                Span::raw(" ".repeat(fill)),
                Span::raw("  ".to_owned()),
                Span::styled(keys_text, keys_style),
            ],
            right: Vec::new(),
            targets: Vec::new(),
            barred: focused,
        });
    }
    out
}

/// Puts a dim ↓ in the gutter of the last of the focused binding's shown
/// `rows`. A single row keeps its "›" and takes no mark.
fn mark_below(rows: &mut [Row]) {
    if let [_, .., last] = rows
        && let Some(gutter) = last.spans.first_mut()
    {
        *gutter = Span::styled("↓ ".to_owned(), Style::new().add_modifier(Modifier::DIM));
    }
}

/// Draws the key map over `area`: the title, the dim lines, the tabs, the
/// search line and the bindings, docked at the bottom full width. Returns
/// the slab it drew, empty when the map is closed.
pub(crate) fn draw(app: &App, area: Rect, buf: &mut Buffer, targets: &mut Vec<Target>) -> Rect {
    let Some(map) = app.keymap() else {
        return Rect::default();
    };
    let keys = app.keys();
    let visible = map.visible(keys);
    let total = visible.len();
    let inner = overlay::inner(area.width);
    let cols = keymap::columns(&visible, keys, inner);
    let grown = keymap::heights(&visible, keys, &cols);
    let footer = keymap::footer();
    let chrome = keymap::chrome(usize::from(area.height), inner, &footer);
    // The columns wrap and the body shortens after the last key
    // settled the scroll: settle again from this layout, so the
    // focused binding stays whole instead of vanishing below the
    // window until another key.
    let mut live = map.clone();
    {
        let focus = live.focus().min(total.saturating_sub(1));
        let fits = |top: usize| keymap::fits_marked(top, focus, &grown, chrome.body);
        live.settle(total, &fits);
    }
    let top = live.top();
    let focus = live.focus();
    let shown = keymap::fits_marked(top, focus, &grown, chrome.body);
    let end = top.saturating_add(shown).min(total);
    let below = total.saturating_sub(end);
    let mut body = Vec::new();
    if chrome.dims {
        let (about, counts) = dim_lines();
        body.push(dim_row(&about));
        body.push(dim_row(&counts));
    }
    if chrome.blank {
        body.push(Row {
            spans: Vec::new(),
            right: Vec::new(),
            targets: Vec::new(),
            barred: false,
        });
    }
    body.extend(tabs_rows(map.tab(), inner));
    body.push(search_row(map.query()));
    // While bindings hide above, the last line counts them by binding.
    let counts = top > 0;
    let room = chrome.body.saturating_sub(usize::from(counts));
    if end == top {
        // The focused binding is taller than the body rows left: it
        // shows its top rows only, cut at the body's last row. The
        // window keeps it whole, so it is the focused one.
        if let Some(binding) = visible.get(top).copied() {
            let mut cut = binding_rows(binding, &keys.shown(binding), &cols, top == focus, false);
            cut.truncate(room);
            if !counts {
                mark_below(&mut cut);
            }
            body.extend(cut);
        }
    } else {
        for (at, binding) in visible.iter().enumerate().skip(top).take(shown) {
            let last = below > 0 && at == end.saturating_sub(1);
            let mut rows = binding_rows(
                binding,
                &keys.shown(binding),
                &cols,
                at == focus,
                last && at != focus,
            );
            if last && at == focus && !counts {
                mark_below(&mut rows);
            }
            body.extend(rows);
        }
    }
    if keymap::marks_below(top, focus, &grown, chrome.body, shown) {
        body.push(dim_row(&format!("↓ {below} more")));
    }
    if counts {
        let mut parts = vec![format!("↑ {} more", top)];
        if below > 0 {
            parts.push(format!("↓ {} more", below));
        }
        body.push(dim_row(&parts.join(" · ")));
    }
    let framed = overlay::Overlay {
        title: Some(("Key map".to_owned(), Some(Span::raw("✕")))),
        close: Some(TargetId::CloseOverlay),
        body,
        footer: chrome.footer.then_some(footer),
        prefer: u16::MAX,
    };
    let slab = overlay::draw(buf, area, &framed, Place::Dock, targets);
    // The overlay's kept body rows read for selection like every
    // overlay: titles, the key-hint footer and blank gaps never copy
    // (`docs/tui.md`, "Selection and copy").
    let joins = vec![crate::rows::Join::Break; framed.body.len()];
    overlay::note_overlay(app, buf, slab, &framed, area, Place::Dock, &joins);
    slab
}

#[cfg(test)]
#[path = "key_map_tests.rs"]
mod tests;
