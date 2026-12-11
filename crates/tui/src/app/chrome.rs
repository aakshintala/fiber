//! The session screen's chrome: where the rail, the conversation column
//! and the panel go, and the person's hide of the panel (`docs/tui.md`,
//! "Layout", "Shedding"). [`Chrome`] owns that state; the app hands
//! it the screen's size and home's counts on every settle. The layout
//! applies only while the app has home state and is not on home; without
//! home the conversation is the whole screen. The header names the
//! session for the item view's breadcrumb (`docs/tui.md", "Naming the
//! session").

use std::cell::Cell;

use super::{App, Effect};
use crate::focus::Regions;
use crate::layout::{self, Layout, Shares, Want};

/// What the app knows about home when it lays the screen out.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HomeState {
    /// The rail's and the panel's shares from the launch description.
    pub(crate) shares: Shares,
    /// Home draws: no layout applies.
    pub(crate) on_home: bool,
}

/// The screen's regions, as the latest settle laid them out, and what the
/// person chose to show.
#[derive(Debug, Default)]
pub(crate) struct Chrome {
    /// ⌥P or `/panel` hid the panel.
    panel_hidden: bool,
    /// ⌥R hid the rail: it stays hidden until shown.
    rail_hidden: bool,
    /// The session screen's split and the placed rectangles for its latest frame.
    layout: Option<Layout>,
    /// The last placed layout for conversation-height queries.
    conversation_placement: Cell<Option<Layout>>,
    /// A region-affecting change awaits a fresh placement.
    placement_stale: Cell<bool>,
    /// The floor line, while the screen is below the floor.
    floor: Option<String>,
}

impl Chrome {
    fn layout_for(
        width: u16,
        height: u16,
        home: HomeState,
        rail_hidden: bool,
        panel_hidden: bool,
    ) -> Option<Layout> {
        (!home.on_home && layout::floor_line(width, height).is_none()).then(|| {
            let want = Want {
                rail: !rail_hidden,
                rail_by_count: true,
                panel: !panel_hidden,
            };
            layout::split(width, height, &home.shares, &want)
        })
    }

    /// Shows or hides the panel.
    pub(crate) fn toggle_panel(&mut self) {
        self.invalidate_placement();
        self.panel_hidden = !self.panel_hidden;
    }

    /// The person hides the rail.
    pub(crate) fn hide_rail(&mut self) {
        self.invalidate_placement();
        self.rail_hidden = true;
    }

    /// The person shows the rail: it returns wherever the width allows.
    pub(crate) fn show_rail(&mut self) {
        self.invalidate_placement();
        self.rail_hidden = false;
    }

    /// Shows the rail and reports whether the panel must shed at this size.
    pub(crate) fn show_rail_and_sheds_panel(
        &mut self,
        width: u16,
        height: u16,
        home: HomeState,
    ) -> bool {
        self.show_rail();
        Self::layout_for(width, height, home, false, self.panel_hidden)
            .is_some_and(|layout| layout.rail().is_none() && layout.panel().is_some())
    }

    /// Lays a `width` by `height` screen out. The rail is wanted unless
    /// the person hid it; a rail the width sheds leaves its grip.
    fn lay_out(&mut self, width: u16, height: u16, home: HomeState) {
        self.floor = layout::floor_line(width, height);
        self.layout = Self::layout_for(width, height, home, self.rail_hidden, self.panel_hidden);
    }

    /// The session screen's split and placed regions for the latest settled frame.
    pub(crate) fn layout(&self) -> Option<Layout> {
        self.layout
    }

    /// The split and placed region map for the latest settled frame.
    pub(crate) fn drawn_layout(&self) -> Option<Layout> {
        self.layout
    }

    /// The placement can be stale after a region-affecting state change.
    /// A held page batch keeps the last settled placement until its end.
    pub(super) fn conversation_placement(&self, app: &App) -> Option<Layout> {
        if self.placement_stale.get() && !app.screen.pages().holding() {
            self.conversation_placement.set(crate::view::placement(app));
            self.placement_stale.set(false);
        }
        self.conversation_placement.get()
    }

    /// Marks the placed conversation regions stale after a state change.
    pub(super) fn invalidate_placement(&self) {
        self.placement_stale.set(true);
    }

    /// Stores the placed layout used for drawing and hit-testing.
    fn place(&mut self, layout: Option<Layout>) {
        self.layout = layout;
        self.conversation_placement.set(layout);
        self.placement_stale.set(false);
    }

    /// The one line a screen below the floor shows in place of
    /// everything, home included.
    pub(crate) fn floor_line(&self) -> Option<&str> {
        self.floor.as_deref()
    }

    /// The width the column takes: the column's, or `screen` without the
    /// layout. The conversation's rows wrap one column narrower, leaving
    /// the last column to the scroll bar.
    pub(crate) fn column_width(&self, screen: u16) -> u16 {
        self.drawn_layout()
            .map_or(screen, |layout| layout.column().width)
    }

    /// The gutter the conversation's rows keep on their left: one blank
    /// column while the layout applies, else none (`docs/tui.md",
    /// "Layout").
    pub(crate) fn gutter(&self) -> u16 {
        if self.layout.is_some() {
            crate::layout::GUTTER
        } else {
            0
        }
    }

    /// Where the panel and the rail are drawn.
    pub(crate) fn regions(&self) -> Regions {
        let regions = self
            .layout
            .map_or_else(crate::layout::RegionMap::default, Layout::regions);
        Regions {
            panel: regions.get(crate::layout::Region::Panel),
            rail: regions.get(crate::layout::Region::Rail),
        }
    }
}

/// The session's name: the feed row's, else the latest `session_named`,
/// else nothing.
fn name<'a>(row: Option<&'a str>, named: Option<&'a str>) -> &'a str {
    row.filter(|name| !name.is_empty())
        .or(named)
        .unwrap_or_default()
}

/// The header's text: the session's name, each control character drawn
/// as a space.
pub(crate) fn header(row: Option<&str>, named: Option<&str>) -> String {
    name(row, named)
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

/// The terminal title: `fiber` with no session attached, else the state
/// glyph and the session's name before ` · fiber`, each left out when it
/// is empty. The title's bytes drop control characters.
pub(crate) fn title(attached: bool, glyph: Option<&str>, name: &str) -> String {
    if !attached {
        return "fiber".to_owned();
    }
    let parts: Vec<&str> = [glyph.unwrap_or_default(), name]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return "fiber".to_owned();
    }
    format!("{} · fiber", parts.join(" "))
}

impl App {
    /// The screen's chrome, as the latest settle laid it out.
    pub(crate) fn chrome(&self) -> &Chrome {
        &self.chrome
    }

    /// The width the conversation column takes. The conversation's rows
    /// wrap one column narrower, leaving the last column to the scroll
    /// bar.
    pub(crate) fn column_width(&self) -> u16 {
        self.chrome.column_width(self.screen.width())
    }

    /// The attached session's feed row.
    pub(super) fn attached_row(&self) -> Option<&crate::home::Row> {
        let session = self.session()?;
        self.home.sessions.row(session)
    }

    /// The header's text for the attached session: the item view's
    /// breadcrumb's parent name (`docs/tui.md`, "Swapped views").
    pub(crate) fn header(&self) -> String {
        header(
            self.attached_row().map(|row| row.name.as_str()),
            self.name(),
        )
    }

    /// The terminal title (`docs/tui.md`, "State glyphs", "Getting the
    /// person's attention"): the attention's while a session needs the
    /// person, else `fiber` on home, the attached session's glyph and name
    /// otherwise.
    pub(crate) fn title(&self) -> String {
        if let Some(title) = self.attention_title() {
            return title;
        }
        let row = self.attached_row();
        title(
            self.session().is_some(),
            row.map(crate::home::glyph),
            name(row.map(|row| row.name.as_str()), self.name()),
        )
    }

    /// Lays the screen out from its size and home's counts and wraps the
    /// pages at the rows' width, one column narrower than the column, so
    /// a change that shows or hides a region rewraps before the next
    /// frame. Where the panel and the rail are is recorded when they
    /// move.
    pub(super) fn relayout(&mut self) {
        // Input settlement can change below-conversation rows, extension regions,
        // the screen split, or chrome visibility; guard the next height query.
        self.chrome.invalidate_placement();
        // A hub batch has no frame between its lines. Keep the last placed
        // layout until `end_batch` settles the batch's final state.
        if self.screen.pages().holding() {
            return;
        }
        let regions_before = self.chrome.regions();
        let home = HomeState {
            shares: Shares {
                rail: self.home.launch.rail_share,
                panel: self.home.launch.panel_share,
            },
            on_home: self.on_home(),
        };
        self.chrome
            .lay_out(self.screen.width(), self.screen.height(), home);
        let placement = crate::view::placement(self);
        self.chrome.place(placement);
        let width = crate::view::scroll_bar::text_width(
            self.column_width().saturating_sub(self.chrome.gutter()),
        );
        // While a pass is open the recount waits: the newest width is
        // owed, and the pass end recounts once at the width in force
        // then. A later resize overwrites the owed width.
        if self.pass_open() {
            self.recount_owed = Some(width);
        } else {
            // The recount runs now at the newest width, so a width an
            // earlier pass owed is stale.
            self.recount_owed = None;
            // A new width moves every row, so a selection clears.
            if self.screen.wrap_at(width) {
                self.clear_selection();
            }
        }
        self.rewrap_call_view();
        let regions = self.chrome.regions();
        if regions != regions_before {
            self.set_regions(regions);
        }
        self.sync_rail();
    }

    /// ⌥P and `/panel`: shows or hides the panel.
    pub(super) fn toggle_panel(&mut self) -> Effect {
        self.chrome.toggle_panel();
        Effect::None
    }
}

#[cfg(test)]
#[path = "chrome_tests.rs"]
mod tests;
