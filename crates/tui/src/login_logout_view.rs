//! List primitives shared by the login and logout views.

use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;

use crate::view::overlay;

/// A heading's group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Group {
    /// Provider rows.
    Providers,
    /// Secret rows.
    Secrets,
}

/// One row in a login or logout list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Item {
    /// A group's heading; Enter on it does nothing.
    Heading(Group),
    /// One provider or secret: its index in the source rows.
    Target(usize),
    /// The blank row between groups.
    Gap,
    /// The note shown when both groups are empty.
    Note,
}

/// List rows, focus and scroll position shared by login and logout.
#[derive(Debug)]
pub(crate) struct ListState {
    pub(super) items: Vec<Item>,
    pub(super) selected: usize,
    pub(super) top: usize,
}

impl ListState {
    pub(super) fn new(items: Vec<Item>) -> Self {
        Self {
            items,
            selected: 0,
            top: 0,
        }
    }
    /// The target rows' indices in display order.
    pub(super) fn target_rows(&self) -> Vec<usize> {
        self.items
            .iter()
            .enumerate()
            .filter_map(|(at, item)| matches!(item, Item::Target(_)).then_some(at))
            .collect()
    }

    /// Moves focus through targets using the visible page size.
    pub(super) fn move_focus(&mut self, key: &crate::keys::Key, shown: usize) {
        use crate::keys::Key;
        // With no body row shown both selections stay put.
        if shown == 0 {
            return;
        }
        let targets = self.target_rows();
        if targets.is_empty() {
            return;
        }
        let before = self.selected;
        if *key == Key::Up {
            // The nearest target above, wrapping to the last.
            self.selected = crate::swapped::step_target(&targets, before, false);
        } else if *key == Key::Down {
            // The nearest target below, wrapping to the first.
            self.selected = crate::swapped::step_target(&targets, before, true);
        } else {
            // A page is the shown body rows less one, at least one.
            let page = shown.saturating_sub(1).max(1);
            if *key == Key::PageUp {
                let land = before.saturating_sub(page);
                // The nearest target at or above the landing row, else
                // the first target below it.
                self.selected = targets
                    .iter()
                    .copied()
                    .rfind(|at| *at <= land)
                    .or(targets.first().copied())
                    .unwrap_or(before);
            } else {
                let land = before
                    .saturating_add(page)
                    .min(self.items.len().saturating_sub(1));
                // The nearest target at or below the landing row, else
                // the last target above it.
                self.selected = targets
                    .iter()
                    .copied()
                    .find(|at| *at >= land)
                    .or(targets.last().copied())
                    .unwrap_or(before);
            }
        }
    }
}

/// Builds the common grouped list from a per-row provider flag.
pub(super) fn build(provider_rows: &[bool]) -> Vec<Item> {
    let mut items = Vec::new();
    if provider_rows.iter().any(|provider| *provider) {
        items.push(Item::Heading(Group::Providers));
        for (at, provider) in provider_rows.iter().enumerate() {
            if *provider {
                items.push(Item::Target(at));
            }
        }
    }
    if provider_rows.iter().any(|provider| !provider) {
        if !items.is_empty() {
            items.push(Item::Gap);
        }
        items.push(Item::Heading(Group::Secrets));
        for (at, provider) in provider_rows.iter().enumerate() {
            if !provider {
                items.push(Item::Target(at));
            }
        }
    }
    if items.is_empty() {
        items.push(Item::Note);
    }
    items
}

/// The row legend for the login or logout list.
pub(super) fn list_footer(login: bool) -> overlay::Row {
    overlay::legend(&[
        ("↑↓", "move"),
        ("PgUp/PgDn", "page"),
        ("Enter", if login { "log in" } else { "delete" }),
        ("Space", if login { "log in" } else { "delete" }),
        ("Esc", "close"),
    ])
}

/// Groups keys that share an action when the screen is narrower than an overlay.
pub(super) fn list_footer_for_width(login: bool, width: u16) -> overlay::Row {
    if width >= 40 {
        return list_footer(login);
    }
    overlay::legend(&[
        ("↑↓", "move"),
        ("PgUp/PgDn", "page"),
        ("Enter/Space", if login { "log in" } else { "delete" }),
        ("Esc", "close"),
    ])
}

/// Keeps all list keys and the close action in a compact footer on narrow screens.
pub(super) fn list_footer_for_view(login: bool, width: u16) -> overlay::Row {
    if width >= 40 {
        return list_footer_for_width(login, width);
    }
    overlay::legend(&[("↑↓", "move/PgUp/PgDn page"), ("Enter/Space, Esc", "close")])
}

/// A rectangle from the view context's terminal dimensions.
pub(super) fn area_from_size(height: usize, width: usize) -> Rect {
    Rect::new(
        0,
        0,
        u16::try_from(width).unwrap_or(u16::MAX),
        u16::try_from(height).unwrap_or(u16::MAX),
    )
}

/// The overlay's body rows after reserving its title and wrapped footer.
pub(super) fn shown_body_rows(area: Rect, title: &str, footer: &overlay::Row) -> usize {
    usize::from(area.height).saturating_sub(overlay_chrome(title, area.width, footer))
}

fn overlay_chrome(title: &str, width: u16, footer: &overlay::Row) -> usize {
    let probe = overlay::Overlay {
        title: Some((title.to_owned(), Some(Span::raw("✕")))),
        close: None,
        body: vec![blank_row()],
        footer: Some(blank_row()),
        prefer: 96,
    };
    let fixed = usize::from(overlay::height(&probe)).saturating_sub(1);
    fixed.saturating_add(usize::from(
        overlay::footer::height(footer, width).saturating_sub(1),
    ))
}

/// One overlay body row holding `text` in `style`.
pub(super) fn text_row(text: impl Into<String>, style: Style) -> overlay::Row {
    overlay::Row {
        spans: vec![Span::styled(text.into(), style)],
        right: Vec::new(),
        targets: Vec::new(),
        barred: false,
    }
}

/// One blank overlay body row.
pub(super) fn blank_row() -> overlay::Row {
    overlay::Row {
        spans: Vec::new(),
        right: Vec::new(),
        targets: Vec::new(),
        barred: false,
    }
}

#[cfg(test)]
pub(super) fn assert_wrapped_footer_rows(
    footer: &overlay::Row,
    area: Rect,
    shown: &str,
    rows: &[&str],
    next: &str,
    entries: &[&str],
) {
    assert!(overlay::footer::height(footer, area.width) > 1);
    for row in rows {
        assert!(shown.contains(row), "the fitted row {row} draws:\n{shown}");
    }
    assert!(!shown.contains(next), "the next row waits:\n{shown}");
    for entry in entries {
        assert!(shown.contains(entry), "the whole footer draws:\n{shown}");
    }
}
