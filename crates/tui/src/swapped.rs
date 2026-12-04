//! The frame every configuration view draws in (`docs/tui.md`, "Swapped
//! views"): a top row with the view's name, its command and `Esc
//! returns`, the rows with one selected, the lines below them, an edit
//! field when one is open, and a footer naming the view's keys.
//! Attached, a view takes the conversation area; on home it takes the
//! whole screen.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use crate::app::App;
use crate::format;
use crate::keys::Key;
use crate::mouse::{Target, TargetId};
use crate::rows::Join;
use crate::theme::Role;
use crate::view::overlay;

/// The two-column margin between a swapped view's body and its frame.
const INSET: usize = 2;
/// The width of the `> ` edit-field prompt.
const FIELD_PROMPT: usize = 2;
/// The columns a list with a gutter keeps before each row's text.
pub(crate) const GUTTER: usize = 2;

/// The selected action row's background. Its focused marker carries the
/// accent role; the row itself keeps each cell's meaning colour.
const SELECTED: Style = Style::new().bg(Role::Surface.color());
const FOCUS_MARK: Style = Style::new()
    .fg(Role::Accent.color())
    .bg(Role::Surface.color())
    .add_modifier(Modifier::BOLD);

/// A click target in a view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Spot {
    /// The top row: closes the view.
    Close,
    /// A row, by its index: selects it, or chooses it in a choice list.
    Row(usize),
    /// A cell, by its row and place in it: a button, or a chip in the
    /// model picker. A view without cells never sees one.
    Cell(usize, usize),
    /// A switch in a row: `at` 0 is this project, 1 everywhere.
    Switch { row: usize, at: usize },
    /// A rule row's ✕, by its index: revokes the rule
    /// (`docs/tui.md`, "Swapped views").
    Revoke(usize),
    /// A delegate or job row, by its job's serial: a press and a release
    /// on the same serial opens that item, never the row's position.
    /// Only the running lists and the all-delegates view draw one.
    Item(u64),
}

/// How a cell draws: plain text, an accent heading, dimmed text such
/// as a row's roles, one role's colour, or one role's colour in bold.
/// The shared renderer adds the focused action's surface tint without
/// changing the cell's ink.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ink {
    /// Plain text.
    Plain,
    /// A heading: bold.
    Heading,
    /// Dimmed text: faint in the muted role's colour.
    Muted,
    /// One role's colour, such as a context category's.
    Role(Role),
    /// A path, cut in the middle and drawn in its role's colour.
    Path(Role),
    /// A bold path, cut in the middle and drawn in its role's colour.
    BoldPath(Role),
    /// One role's colour in bold, such as a focused row's label.
    Bold(Role),
    /// One role's colour in reverse video, such as a diff's differing words.
    Marked(Role),
}

impl Ink {
    /// The cell's style.
    pub(crate) fn style(self) -> Style {
        match self {
            Ink::Plain => Style::default(),
            Ink::Heading => Style::new()
                .fg(Role::Accent.color())
                .add_modifier(Modifier::BOLD),
            Ink::Muted => Style::new()
                .fg(Role::Muted.color())
                .add_modifier(Modifier::DIM),
            Ink::Role(role) | Ink::Path(role) => Style::new().fg(role.color()),
            Ink::Bold(role) | Ink::BoldPath(role) => {
                Style::new().fg(role.color()).add_modifier(Modifier::BOLD)
            }
            Ink::Marked(role) => Style::new()
                .fg(role.color())
                .add_modifier(Modifier::REVERSED),
        }
    }
}

/// A list's selection and the first row shown.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct List {
    selected: usize,
    top: usize,
    /// Whether the selected row is marked by a "› " gutter instead of the
    /// selection bar.
    gutter: bool,
    /// Whether the selected row's gutter mark draws in the accent role.
    accent: bool,
    /// Whether the selected row uses a surface tint rather than reverse video.
    surface: bool,
}

/// Advances a cursor through `rows`, wrapping at either end.
pub(crate) fn wrap_cursor<T: Copy + PartialEq>(rows: &[T], cur: T, down: bool) -> T {
    if rows.is_empty() {
        return cur;
    }
    let at = rows.iter().position(|row| *row == cur).unwrap_or_default();
    let next = wrap_step(at, rows.len(), if down { 1 } else { -1 });
    rows.get(next).copied().unwrap_or(cur)
}

/// Advances an index by a signed distance, wrapping within `len`.
/// An empty range leaves the index unchanged.
pub(crate) fn wrap_step(at: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return at;
    }
    let shift = delta.unsigned_abs() % len;
    if delta.is_negative() {
        if shift > at {
            len - (shift - at)
        } else {
            at - shift
        }
    } else if shift >= len - at {
        shift - (len - at)
    } else {
        at + shift
    }
}

/// Finds the next target beyond `before`, wrapping to the opposite end.
pub(crate) fn step_target(targets: &[usize], before: usize, down: bool) -> usize {
    if down {
        targets
            .iter()
            .copied()
            .find(|target| *target > before)
            .or_else(|| targets.first().copied())
            .unwrap_or(before)
    } else {
        targets
            .iter()
            .rev()
            .copied()
            .find(|target| *target < before)
            .or_else(|| targets.last().copied())
            .unwrap_or(before)
    }
}

impl List {
    /// A list that marks its selected row with a "› " gutter: every row
    /// draws two columns in, and the selected one draws the mark in them
    /// (`docs/tui.md`, "Swapped views").
    pub(crate) fn gutter() -> Self {
        Self {
            gutter: true,
            ..Self::default()
        }
    }

    /// A gutter list whose focused Changed files name also draws in
    /// accent. Every focus mark comes from the shared renderer.
    pub(crate) fn gutter_accent() -> Self {
        Self {
            gutter: true,
            accent: true,
            ..Self::default()
        }
    }

    /// A gutter list with a surface-tinted selected row and accent mark.
    /// Other list styles keep their existing selection treatment.
    pub(crate) fn gutter_surface(mut self) -> Self {
        self.gutter = true;
        self.accent = true;
        self.surface = true;
        self
    }

    /// Whether the selected row gets a surface tint instead of reverse video.
    pub(crate) fn has_surface_selection(&self) -> bool {
        self.surface
    }

    /// Whether the list marks its selection with an accent gutter.
    pub(crate) fn is_accent(&self) -> bool {
        self.accent
    }

    /// Brings the selection and the first row shown back onto the last
    /// of `rows` rows when a re-flow left them past it; a list already
    /// in range stays where it is.
    pub(crate) fn clamp(&mut self, rows: usize) {
        let last = rows.saturating_sub(1);
        self.selected = self.selected.min(last);
        self.top = self.top.min(last);
    }

    /// Whether the list marks its selection with a gutter.
    pub(crate) fn is_gutter(&self) -> bool {
        self.gutter
    }

    /// The list as a frame draws it with no row focused: no row is
    /// marked and the first row shown stays. Only for the frame; the
    /// view keeps its own list.
    pub(crate) fn blur(mut self) -> Self {
        self.selected = usize::MAX;
        self
    }

    /// Moves the selection by ↑ or ↓ onto the next row in `takes`
    /// (ascending) in that direction: the rows that take Enter or a
    /// switch. Past either end it wraps: ↓ on the last entry goes to
    /// the first, ↑ on the first to the last. Any other key, and a
    /// list with none in `takes`, moves as [`List::key`] does.
    /// Whether it moved.
    pub(crate) fn key_over(
        &mut self,
        key: &Key,
        rows: usize,
        height: usize,
        takes: &[usize],
    ) -> bool {
        if takes.is_empty() {
            return self.key(key, rows, height);
        }
        let at = self.selected;
        // `takes` is not empty, so the wrap arm always finds a row.
        let to = if *key == Key::Down {
            takes
                .iter()
                .copied()
                .find(|row| *row > at)
                .or_else(|| takes.first().copied())
        } else if *key == Key::Up {
            takes
                .iter()
                .rev()
                .copied()
                .find(|row| *row < at)
                .or_else(|| takes.last().copied())
        } else {
            return self.key(key, rows, height);
        };
        let Some(to) = to else {
            return false;
        };
        self.select(to, rows, height);
        self.selected != at
    }

    /// Puts the selection on a row in `takes`: the one it is on, else the
    /// next, else the last. With none in `takes` it stays.
    pub(crate) fn rest_on(&mut self, takes: &[usize], rows: usize, height: usize) {
        let at = takes
            .iter()
            .copied()
            .find(|row| *row >= self.selected)
            .or_else(|| takes.last().copied())
            .unwrap_or(self.selected);
        self.select(at, rows, height);
    }

    /// Moves the selection by `key` over `rows` rows shown `height` at a
    /// time: ↑ and ↓ by one, wrapping past either end (↑ on the first
    /// row goes to the last, ↓ on the last to the first); PageUp and
    /// PageDown by the height less one, clamped at both ends; scrolling
    /// to keep it shown. Whether it moved; any other key, and an empty
    /// list or area, leaves it.
    pub(crate) fn key(&mut self, key: &Key, rows: usize, height: usize) -> bool {
        if rows == 0 || height == 0 {
            return false;
        }
        let page = height.saturating_sub(1).max(1);
        let last = rows - 1;
        let to = if *key == Key::Up {
            if self.selected == 0 {
                last
            } else {
                // Past the end (a blurred or stale selection) still steps
                // down one; the clamp below keeps it, as before.
                self.selected.saturating_sub(1)
            }
        } else if *key == Key::Down {
            if self.selected == last {
                0
            } else {
                // Past the end (a blurred or stale selection) still steps
                // up one; the clamp below keeps it, as before.
                self.selected.saturating_add(1)
            }
        } else if *key == Key::PageUp {
            self.selected.saturating_sub(page)
        } else if *key == Key::PageDown {
            self.selected.saturating_add(page)
        } else {
            return false;
        };
        let before = self.selected;
        self.select(to, rows, height);
        self.selected != before
    }

    /// Shifts the window one wheel step over `rows` rows shown `height`
    /// at a time: up to `step` rows toward the top or the end, clamped
    /// at either end. The selection stays where it is while it shows,
    /// else moves to the nearest shown row. An empty or short list, or
    /// a zero-height window, does not move; a blurred selection stays
    /// blurred. `key` keeps the keyboard's semantics.
    pub(crate) fn wheel(&mut self, up: bool, rows: usize, height: usize, step: usize) {
        let (selected, top) = wheel_window(up, self.selected, self.top, rows, height, step);
        self.selected = selected;
        self.top = top;
    }

    /// Selects row `at`, clamped to the last of `rows`, and scrolls so it
    /// shows in `height` rows. An empty list or area selects nothing.
    pub(crate) fn select(&mut self, at: usize, rows: usize, height: usize) {
        if rows == 0 || height == 0 {
            return;
        }
        self.selected = at.min(rows - 1);
        self.top = self.top.min(self.selected);
        // The distance form never overflows: the clamp above keeps
        // `top <= selected`, so it agrees with the sum form exactly.
        if self.selected - self.top >= height {
            self.top = self.selected + 1 - height;
        }
    }

    /// Sets the selected display line and the first shown one
    /// independently, with no clamping or scrolling: a view whose
    /// selection and scroll move on different lines puts each where
    /// its own rule says, so the selected line may sit above the
    /// first shown one. The gutter mark stays as it was.
    pub(crate) fn set_line_window(&mut self, selected_line: usize, top_line: usize) {
        self.selected = selected_line;
        self.top = top_line;
    }

    /// The selected row's index.
    pub(crate) fn selected(&self) -> usize {
        self.selected
    }

    /// The first row shown.
    pub(crate) fn top(&self) -> usize {
        self.top
    }
}

/// Shifts a viewport one wheel step: the window over `rows` rows shown
/// `height` at a time moves up to `step` rows toward the top or the end,
/// clamped at either end, and the selection stays while it shows, else
/// moves to the nearest shown row. Returns the selection and the first
/// row shown. An empty or short list, or a zero-height window, keeps
/// both; a selection past the last row stays past it. Views whose
/// selection is not a [`List`] share this window.
pub(crate) fn wheel_window(
    up: bool,
    selected: usize,
    top: usize,
    rows: usize,
    height: usize,
    step: usize,
) -> (usize, usize) {
    if rows == 0 || height == 0 {
        return (selected, top);
    }
    let end = rows.saturating_sub(height);
    let top = top.min(end);
    let next = if up {
        top.saturating_sub(step)
    } else {
        top.saturating_add(step).min(end)
    };
    // Clamp into the new window; the equality case needs no branch since
    // it already sits on the window's edge (removed: `<` vs `<=` here is
    // equivalent).
    let selected = if selected < rows {
        selected.clamp(next, next.saturating_add(height).saturating_sub(1))
    } else {
        selected
    };
    (selected, next)
}

/// How many body rows a login/logout-style provider list holds at `width`
/// wide: one per item, then what the last action said with its blank row,
/// at least three so the window never clips them. Both views share this
/// count, so a wrapped status line shifts both windows alike.
pub(crate) fn body_len(items: usize, said: &[String], width: usize) -> usize {
    let mut rows = items;
    if !said.is_empty() {
        let width = u16::try_from(width).unwrap_or(u16::MAX);
        let overlay = overlay::width(u16::MAX, 96, width);
        let inner = overlay::inner(overlay);
        rows = rows.saturating_add(1);
        for line in said {
            rows = rows.saturating_add(format::wrap(line, usize::from(inner)).len());
        }
    }
    rows.max(3)
}

/// Shifts a viewport three rows per wheel step and keeps its selection
/// on a focusable target when possible. A target that leaves the window
/// moves to the nearest shown target; with no targets, selection stays
/// unchanged. `rows` includes non-target rows such as headings and gaps.
pub(crate) fn wheel_targets_window(
    up: bool,
    selected: usize,
    top: usize,
    rows: usize,
    height: usize,
    targets: &[usize],
) -> (usize, usize) {
    if height == 0 {
        return (selected, top);
    }
    let end = rows.saturating_sub(height);
    // The stored top goes stale when keyboard navigation moves focus
    // outside its window: `draw` shows the focus-adjusted start, so the
    // wheel steps from what is visible, not the stored row.
    let low = selected.saturating_add(1).saturating_sub(height);
    let current = top.clamp(low, selected).min(end);
    let next = if up {
        current.saturating_sub(3)
    } else {
        current.saturating_add(3).min(end)
    };
    // The direction re-tests the exclusive bottom, not the top: with the
    // outside check guaranteeing one side holds, `selected < next` inside
    // would leave an equivalent mutant on equality (removed).
    let selected =
        if !targets.is_empty() && (selected < next || selected >= next.saturating_add(height)) {
            if selected >= next.saturating_add(height) {
                targets
                    .iter()
                    .copied()
                    .rev()
                    .find(|at| *at < next.saturating_add(height))
                    .unwrap_or(selected)
            } else {
                targets
                    .iter()
                    .copied()
                    .find(|at| *at >= next)
                    .unwrap_or(selected)
            }
        } else {
            selected
        };
    (selected, next)
}

/// Whether a frame uses the shared swapped-view body layout or the prior
/// geometry retained by views outside this ticket's scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BodyLayout {
    /// One blank row, a two-column inset and shared truncation.
    Shared,
    /// The original full-width body without the extra blank row.
    Existing,
    /// The existing two-column inset without shared spacing or truncation.
    ExistingInset,
}

impl BodyLayout {
    fn is_shared(self) -> bool {
        self == Self::Shared
    }

    fn has_inset(self) -> bool {
        matches!(self, Self::Shared | Self::ExistingInset)
    }
}

/// One frame of a view, as the app builds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Frame {
    /// The header's title.
    pub(crate) title: String,
    /// The slash command that opened the view, or what did for a view
    /// with no slash command: always non-empty, drawn dim on the top
    /// row after the title (`docs/tui.md`, "Swapped views").
    pub(crate) command: String,
    /// The rows, each in cells drawn left to right, some with a click
    /// target of their own, each with how it draws.
    pub(crate) rows: Vec<Vec<(String, Option<Spot>, Ink)>>,
    /// The body geometry and truncation rule for this frame.
    pub(crate) body_layout: BodyLayout,
    /// How each row's text joins the row before it: the first display
    /// line of a wrapped action breaks, its continuations wrap
    /// (`docs/tui.md`, "Selection and copy"). Short or missing means a
    /// break; only the rebinding screen fills it.
    pub(crate) joins: Vec<Join>,
    /// The selection and the first row shown.
    pub(crate) list: List,
    /// Lines below the rows: what a write said, when a key applies.
    pub(crate) below: Vec<String>,
    /// The edit field while it is open: its text and the caret's place in
    /// it, in characters.
    pub(crate) field: Option<(String, usize)>,
    /// The view's keys.
    pub(crate) footer: String,
    /// Fixed rows above the scrolling body, a field drawn in a row, and a
    /// footer with styled keys. `None` for every view that has none of
    /// them, which then draws exactly as it did before.
    pub(crate) chrome: Option<Chrome>,
}

/// A styled run of text.
pub(crate) type Span = (String, Style);

/// What a view with fixed top rows, an in-row field and a styled footer
/// adds to its [`Frame`] (`/settings`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chrome {
    /// Rows right under the title row, outside the scrolling body, each a
    /// run of styled text.
    pub(crate) top: Vec<Vec<Span>>,
    /// A field drawn in place of part of a body row.
    pub(crate) draft: Option<Inline>,
    /// The footer when not empty, replacing [`Frame::footer`].
    pub(crate) footer: Vec<Span>,
}

/// An edit field drawn inside a body row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Inline {
    /// The body row it sits in, as an index into [`Frame::rows`].
    pub(crate) row: usize,
    /// The column, counted from the row's text start (after the gutter),
    /// where the field begins.
    pub(crate) column: usize,
    /// The typed text.
    pub(crate) text: String,
    /// The caret's place in it, in characters.
    pub(crate) caret: usize,
}

/// The fixed rows a frame keeps between its title row and its body.
fn top_rows(frame: &Frame) -> usize {
    frame.chrome.as_ref().map_or(0, |chrome| chrome.top.len())
}

/// Whether this frame reserves one blank line before its action controls.
fn has_control_gap(frame: &Frame) -> bool {
    frame.list.has_surface_selection()
        && frame.rows.iter().any(|row| {
            row.iter()
                .any(|(_, spot, _)| matches!(spot, Some(Spot::Cell(..))))
        })
}

/// The rows a view of `height` shows for `frame`: the height less the
/// header, fixed rows, both body gaps, the lines below, the field and footer.
pub(crate) fn rows_height(frame: &Frame, height: usize) -> usize {
    let gap = usize::from(frame.body_layout.is_shared());
    let fixed = 2
        + gap
        + top_rows(frame)
        + frame.below.len()
        + usize::from(frame.field.is_some())
        + usize::from(has_control_gap(frame));
    height.saturating_sub(fixed)
}

/// `style` on the `surface` tint, as the top row paints; with no colour
/// the style stays as it is.
pub(crate) fn tinted(style: Style) -> Style {
    if crate::surface::boxed() {
        style
    } else {
        style.bg(Role::Surface.color())
    }
}

/// The top row: `" " + name` bold, `"  " + command` dim and `Esc
/// returns` dim right-aligned, all on the `surface` tint across the
/// full width (`docs/tui.md`, "Swapped views"). The whole row is one
/// click target closing the view, pushed before any row's own target,
/// so a row's target still wins on its cells. With no colour the row
/// is plain: bold and dim stay, with no tint and no box.
pub(crate) fn draw_top_row(
    buf: &mut Buffer,
    area: Rect,
    name: &str,
    command: &str,
    close: TargetId,
    targets: &mut Vec<Target>,
) {
    targets.push(Target {
        id: close,
        rect: Rect::new(area.x, area.y, area.width, 1),
    });
    // The tint runs the whole row, padding included; each part paints
    // its own cells over it.
    let paint = tinted;
    buf.set_style(
        Rect::new(area.x, area.y, area.width, 1),
        paint(Style::new()),
    );
    let layout = crate::offer::title_layout(name, command, usize::from(area.width));
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().add_modifier(Modifier::DIM);
    let mut parts = vec![(layout.name, bold)];
    if let Some(command) = layout.command {
        parts.push((command, dim));
    }
    parts.push((" ".repeat(layout.pad), Style::new()));
    if layout.esc {
        parts.push(("Esc returns".to_owned(), dim));
    }
    let mut x = area.x;
    for (text, style) in parts {
        let (end, _) = buf.set_stringn(
            x,
            area.y,
            text.as_str(),
            usize::from(area.right().saturating_sub(x)),
            paint(style),
        );
        x = end;
    }
}

/// Draws the open swapped view into `area`, pushing its click targets:
/// the model picker while it is open, else the open configuration view.
/// The picker keeps the view's top row with its title and command, and
/// draws in the overlay frame under it. Returns the framed slab for the
/// model picker and the `/login` and `/logout` views, `None` for every
/// other view, which draws full-area with no frame of its own.
pub(crate) fn draw(
    app: &App,
    area: Rect,
    buf: &mut Buffer,
    targets: &mut Vec<Target>,
) -> Option<Rect> {
    if area.is_empty() {
        return None;
    }
    if let Some(view) = app.model_picker_view() {
        draw_top_row(
            buf,
            area,
            "Models",
            "/model",
            TargetId::View(Spot::Close),
            targets,
        );
        let below = Rect::new(
            area.x,
            area.y.saturating_add(1),
            area.width,
            area.height.saturating_sub(1),
        );
        let slab = if below.is_empty() {
            Rect::default()
        } else {
            super::view::model_picker::draw(&view, below, buf, targets)
        };
        if !slab.is_empty() {
            app.note_surface(crate::app::NotedSurface {
                surface: crate::app::SurfaceId::Swapped,
                rows: super::view::model_picker::note_selection(&view, below, slab),
            });
            crate::view::marks::paint_selection(app, buf, crate::app::SurfaceId::Swapped, slab);
        }
        return Some(slab);
    }
    let height = usize::from(area.height);
    if let Some(frame) = app.keys_frame(height) {
        render(&frame, area, buf, targets);
        select_frame(app, &frame, area, buf);
        None
    } else if let Some(login) = app.login_view() {
        // The login overlay reads as its own surface over the
        // conversation's rows (`docs/tui.md`, "Selection and copy").
        Some(login.draw_noted(app, area, buf, targets))
    } else if let Some(logout) = app.logout_view() {
        Some(logout.draw(area, buf, targets))
    } else if let Some(frame) = app.config_view_screen() {
        render(&frame, area, buf, targets);
        select_frame(app, &frame, area, buf);
        None
    } else if let Some(frame) = app.session_view_screen(area.width) {
        render(&frame, area, buf, targets);
        select_frame(app, &frame, area, buf);
        None
    } else {
        None
    }
}

/// Notes `frame`'s text rows for the selection and paints the
/// selection over them: each shown row's cells, the focus gutter left
/// out, with the lines below and the field's text
/// (`docs/tui.md`, "Selection and copy"). The title row and the
/// key-hint footer never copy.
pub(crate) fn select_frame(app: &App, frame: &Frame, area: Rect, buf: &mut Buffer) {
    if area.is_empty() {
        return;
    }
    let shown = rows_height(frame, usize::from(area.height));
    let mut noted = Vec::new();
    let inset = if frame.body_layout.has_inset() {
        INSET
    } else {
        0
    };
    let inset_u16 = crate::text::to_u16(inset);
    let inset_width = crate::text::to_u16(inset.saturating_mul(2));
    let gap = u16::from(frame.body_layout.is_shared());
    let mut y = area
        .y
        .saturating_add(1)
        .saturating_add(gap)
        .saturating_add(crate::text::to_u16(top_rows(frame)));
    let body_top = y;
    let display = visible_rows(frame);
    let start = display_start(frame, &display, shown);
    for row in display.iter().skip(start).take(shown) {
        let Some(at) = *row else {
            y = y.saturating_add(1);
            continue;
        };
        let Some(cells) = frame.rows.get(at) else {
            continue;
        };
        let gutter = frame.list.is_gutter() || (frame.body_layout.is_shared() && has_action(cells));
        let x = area.x.saturating_add(inset_u16).saturating_add(if gutter {
            crate::text::to_u16(GUTTER)
        } else {
            0
        });
        let right = area.right().saturating_sub(inset_u16);
        let room = usize::from(right.saturating_sub(x));
        noted.push(crate::app::SpanRow {
            y,
            x,
            end: right,
            text: if frame.body_layout.is_shared() {
                visible_cells(cells, room)
            } else {
                legacy_cells(cells, room)
            },
            join: frame.joins.get(at).copied().unwrap_or(Join::Break),
        });
        y = y.saturating_add(1);
    }
    let inline_row = frame
        .chrome
        .as_ref()
        .and_then(|chrome| chrome.draft.as_ref())
        .and_then(|inline| display_row_offset(&display, start, inline.row, shown));
    if let (Some(inline), Some(shown_row)) = (
        frame
            .chrome
            .as_ref()
            .and_then(|chrome| chrome.draft.as_ref()),
        inline_row,
    ) {
        let x = inline_x(frame, area, inline);
        let room = usize::from(area.right().saturating_sub(inset_u16).saturating_sub(x));
        noted.push(crate::app::SpanRow {
            y: body_top.saturating_add(crate::text::to_u16(shown_row)),
            x,
            end: area.right().saturating_sub(inset_u16),
            text: visible_draft(&inline.text, inline.caret, room),
            join: Join::Break,
        });
    }
    let footer = area.bottom().saturating_sub(1);
    let mut y = footer
        .saturating_sub(u16::try_from(frame.below.len()).unwrap_or(u16::MAX))
        .saturating_sub(u16::from(frame.field.is_some()))
        .max(body_top);
    for line in &frame.below {
        if y >= footer {
            break;
        }
        noted.push(crate::app::SpanRow {
            y,
            x: area.x.saturating_add(inset_u16),
            end: area.right().saturating_sub(inset_u16),
            text: crate::format::cut(line, usize::from(area.width.saturating_sub(inset_width))),
            join: crate::rows::Join::Break,
        });
        y = y.saturating_add(1);
    }
    if let Some((text, caret)) = &frame.field
        && y < footer
    {
        // The field's `> ` prompt marks the edit; the copy reads the
        // text after it, scrolled as drawn, as the input box reads past
        // its prompt.
        let room = usize::from(area.width.saturating_sub(inset_width))
            .saturating_sub(FIELD_PROMPT.saturating_add(1));
        let skip = caret.saturating_sub(room);
        let shown: String = text
            .chars()
            .skip(skip)
            .take(room.saturating_add(1))
            .collect();
        noted.push(crate::app::SpanRow {
            y,
            x: area
                .x
                .saturating_add(inset_u16)
                .saturating_add(crate::text::to_u16(FIELD_PROMPT)),
            end: area.right().saturating_sub(inset_u16),
            text: shown,
            join: crate::rows::Join::Break,
        });
    }
    app.note_surface(crate::app::NotedSurface {
        surface: crate::app::SurfaceId::Swapped,
        rows: noted,
    });
    crate::view::marks::paint_selection(app, buf, crate::app::SurfaceId::Swapped, area);
}

/// Draws `frame` into `area`, using its body layout and the footer on the
/// last row.
pub(crate) fn render(frame: &Frame, area: Rect, buf: &mut Buffer, targets: &mut Vec<Target>) {
    if area.is_empty() {
        return;
    }
    let width = usize::from(area.width);
    draw_top_row(
        buf,
        area,
        &frame.title,
        &frame.command,
        TargetId::View(Spot::Close),
        targets,
    );
    let shown = rows_height(frame, usize::from(area.height));
    let inset = if frame.body_layout.has_inset() {
        INSET
    } else {
        0
    };
    let inset_u16 = crate::text::to_u16(inset);
    let inset_width = crate::text::to_u16(inset.saturating_mul(2));
    let gap = u16::from(frame.body_layout.is_shared());
    let footer = area.bottom().saturating_sub(1);
    let mut y = area.y.saturating_add(1);
    if let Some(chrome) = &frame.chrome {
        for spans in &chrome.top {
            if y >= footer {
                break;
            }
            let mut x = area.x;
            for (text, style) in spans {
                let (end, _) = buf.set_stringn(
                    x,
                    y,
                    text,
                    usize::from(area.right().saturating_sub(x)),
                    *style,
                );
                x = end;
            }
            y = y.saturating_add(1);
        }
    }
    y = y.saturating_add(gap);
    let body_top = y;
    let mut control_gap_drawn = false;
    let display = visible_rows(frame);
    let start = display_start(frame, &display, shown);
    for row in display.iter().skip(start).take(shown) {
        let Some(at) = *row else {
            y = y.saturating_add(1);
            continue;
        };
        let Some(cells) = frame.rows.get(at) else {
            continue;
        };
        if !control_gap_drawn
            && frame.list.has_surface_selection()
            && cells
                .iter()
                .any(|(_, spot, _)| matches!(spot, Some(Spot::Cell(..))))
        {
            y = y.saturating_add(1);
            control_gap_drawn = true;
        }
        let line = Rect::new(
            area.x.saturating_add(inset_u16),
            y,
            area.width.saturating_sub(inset_width),
            1,
        );
        let actionable = has_action(cells) || frame.body_layout == BodyLayout::Existing;
        let focused_action = frame
            .rows
            .get(frame.list.selected())
            .is_some_and(|selected| has_action(selected));
        let gutter = frame.list.is_gutter() || (frame.body_layout.is_shared() && actionable);
        let selected = actionable && at == frame.list.selected();
        let selected_span = if frame.body_layout.is_shared() {
            if frame.list.has_surface_selection() {
                selected
            } else {
                selected || (focused_action && gutter && focused_span(frame, at))
            }
        } else if frame.list.has_surface_selection() {
            selected
        } else if gutter && !frame.joins.is_empty() {
            focused_span(frame, at)
        } else {
            !gutter && selected
        };
        if actionable {
            targets.push(Target {
                id: TargetId::View(Spot::Row(at)),
                rect: line,
            });
        }
        if selected_span {
            let style = if frame.list.has_surface_selection() {
                Style::new().bg(Role::Surface.color())
            } else if frame.body_layout.is_shared() {
                SELECTED
            } else {
                Style::new().add_modifier(Modifier::REVERSED)
            };
            buf.set_style(line, style);
        }
        if selected && gutter {
            buf.set_stringn(line.x, y, "› ", GUTTER, gutter_mark_style(frame));
        }
        let mut x = line.x.saturating_add(if gutter {
            crate::text::to_u16(GUTTER)
        } else {
            0
        });
        let visible = if frame.body_layout.is_shared() {
            visible_spans(cells, usize::from(line.right().saturating_sub(x)))
        } else {
            cells.iter().map(|(text, _, _)| text.clone()).collect()
        };
        for ((_, spot, ink), text) in cells.iter().zip(visible) {
            let room = usize::from(line.right().saturating_sub(x));
            let (end, _) = buf.set_stringn(x, y, &text, room, ink.style());
            if let Some(spot) = spot
                && !matches!(spot, Spot::Row(row) if *row == at)
            {
                targets.push(Target {
                    id: TargetId::View(*spot),
                    rect: Rect::new(x, y, end.saturating_sub(x), 1),
                });
            }
            x = end;
        }
        y = y.saturating_add(1);
    }
    let inline_row = frame
        .chrome
        .as_ref()
        .and_then(|chrome| chrome.draft.as_ref())
        .and_then(|inline| display_row_offset(&display, start, inline.row, shown));
    if let (Some(inline), Some(shown_row)) = (
        frame
            .chrome
            .as_ref()
            .and_then(|chrome| chrome.draft.as_ref()),
        inline_row,
    ) {
        let x = inline_x(frame, area, inline);
        field_in(
            &inline.text,
            inline.caret,
            Rect::new(
                x,
                body_top.saturating_add(crate::text::to_u16(shown_row)),
                area.right().saturating_sub(inset_u16).saturating_sub(x),
                1,
            ),
            buf,
            "",
        );
    }
    let mut y = footer
        .saturating_sub(u16::try_from(frame.below.len()).unwrap_or(u16::MAX))
        .saturating_sub(u16::from(frame.field.is_some()))
        .max(body_top);
    for line in &frame.below {
        if y >= footer {
            break;
        }
        buf.set_stringn(
            area.x.saturating_add(inset_u16),
            y,
            line,
            width.saturating_sub(usize::from(inset_width)),
            Ink::Muted.style(),
        );
        y = y.saturating_add(1);
    }
    if let Some((text, caret)) = &frame.field
        && y < footer
    {
        field_in(
            text,
            *caret,
            Rect::new(
                area.x.saturating_add(inset_u16),
                y,
                area.width.saturating_sub(inset_width),
                1,
            ),
            buf,
            "> ",
        );
    }
    if footer > area.y {
        let styled = frame
            .chrome
            .as_ref()
            .map(|chrome| chrome.footer.as_slice())
            .filter(|spans| !spans.is_empty());
        if let Some(spans) = styled {
            let mut x = area.x;
            for (text, style) in spans {
                let (end, _) = buf.set_stringn(
                    x,
                    footer,
                    text,
                    usize::from(area.right().saturating_sub(x)),
                    *style,
                );
                x = end;
            }
        } else if !frame.footer.is_empty() {
            buf.set_stringn(area.x, footer, &frame.footer, width, Ink::Muted.style());
        }
    }
}

fn display_start(frame: &Frame, display: &[Option<usize>], shown: usize) -> usize {
    let start = display
        .iter()
        .position(|row| *row == Some(frame.list.top()))
        .unwrap_or(0);
    let Some(selected) = display
        .iter()
        .position(|row| *row == Some(frame.list.selected()))
    else {
        return start;
    };
    if selected < start {
        selected
    } else if selected >= start.saturating_add(shown) {
        selected.saturating_add(1).saturating_sub(shown)
    } else {
        start
    }
}

fn display_row_offset(
    display: &[Option<usize>],
    start: usize,
    row: usize,
    shown: usize,
) -> Option<usize> {
    let position = display
        .iter()
        .position(|shown_row| *shown_row == Some(row))?;
    let offset = position.checked_sub(start)?;
    (offset < shown).then_some(offset)
}

/// Whether display line `at` belongs to the focused action's wrapped span.
fn focused_span(frame: &Frame, at: usize) -> bool {
    let selected = frame.list.selected();
    at >= selected
        && ((selected.saturating_add(1))..=at)
            .all(|row| matches!(frame.joins.get(row), Some(Join::Wrap | Join::WrapSpace)))
}

/// Whether a row represents an action rather than information.
fn has_action(cells: &[(String, Option<Spot>, Ink)]) -> bool {
    cells.iter().any(|(_, spot, _)| spot.is_some())
}

fn gutter_mark_style(frame: &Frame) -> Style {
    if frame.body_layout.is_shared() {
        return FOCUS_MARK;
    }
    let mut style = Style::new();
    if frame.list.is_accent() {
        style = style.fg(Role::Accent.color()).add_modifier(Modifier::BOLD);
    }
    if frame.list.has_surface_selection() {
        style = style.bg(Role::Surface.color());
    }
    style
}

/// The content width inside the shared frame's two-column inset on each side.
pub(crate) fn body_width(width: usize) -> usize {
    width.saturating_sub(2 * INSET)
}

/// Display rows include visual group gaps only under the shared layout;
/// the logical row indices keep click targets and selection tied to the model.
fn visible_rows(frame: &Frame) -> Vec<Option<usize>> {
    if !frame.body_layout.is_shared() {
        return (0..frame.rows.len()).map(Some).collect();
    }
    display_rows(frame)
}

/// Adds one visual blank row before each group heading after the first.
fn display_rows(frame: &Frame) -> Vec<Option<usize>> {
    let mut rows = Vec::new();
    let mut has_group = false;
    for (at, cells) in frame.rows.iter().enumerate() {
        let heading = matches!(cells.as_slice(), [(_, None, Ink::Heading)]);
        if heading
            && has_group
            && !at
                .checked_sub(1)
                .and_then(|previous| frame.rows.get(previous))
                .is_some_and(|previous| {
                    previous.is_empty() || previous.iter().all(|(text, _, _)| text.is_empty())
                })
        {
            rows.push(None);
        }
        rows.push(Some(at));
        if heading {
            has_group = true;
        }
    }
    rows
}

/// Cut a cell at a grapheme boundary; only explicit path cells cut in the middle.
fn cut_cell(text: &str, width: usize, ink: Ink) -> String {
    if crate::text::width(text) <= width {
        return text.to_owned();
    }
    match ink {
        Ink::Path(_) | Ink::BoldPath(_) => cut_path_middle(text, width),
        Ink::Plain | Ink::Heading | Ink::Muted | Ink::Role(_) | Ink::Bold(_) | Ink::Marked(_) => {
            crate::text::cut(text, width, "…")
        }
    }
}

/// Keeps the first and last path components where they fit, replacing the
/// middle; at very narrow widths it keeps balanced grapheme prefixes/suffixes.
fn cut_path_middle(path: &str, width: usize) -> String {
    if crate::text::width(path) <= width {
        return path.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let trailing_slash = path.ends_with('/');
    let components = path.strip_suffix('/').unwrap_or(path);
    if components.contains('/') {
        let first = components.split('/').next().unwrap_or_default();
        let last = components.rsplit('/').next().unwrap_or_default();
        let slash = if trailing_slash { "/" } else { "" };
        let ends = format!("{first}/…/{last}{slash}");
        if crate::text::width(&ends) <= width {
            return ends;
        }
    }
    let remaining = width.saturating_sub(crate::text::width("…"));
    let left_width = remaining.saturating_add(1) / 2;
    let right_width = remaining.saturating_sub(left_width);
    format!(
        "{}…{}",
        take_prefix(path, left_width),
        take_suffix(path, right_width)
    )
}

fn take_prefix(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut taken = 0usize;
    crate::text::each_piece(text, |piece, _| {
        let piece_width = crate::text::width(piece);
        if taken.saturating_add(piece_width) > width {
            return false;
        }
        out.push_str(piece);
        taken = taken.saturating_add(piece_width);
        true
    });
    out
}

fn take_suffix(text: &str, width: usize) -> String {
    let mut pieces = Vec::new();
    crate::text::each_piece(text, |piece, _| {
        pieces.push(piece.to_owned());
        true
    });
    let mut taken = 0usize;
    let mut kept = Vec::new();
    for piece in pieces.iter().rev() {
        let piece_width = crate::text::width(piece);
        if taken.saturating_add(piece_width) > width {
            break;
        }
        kept.push(piece.as_str());
        taken = taken.saturating_add(piece_width);
    }
    let mut out = String::new();
    for piece in kept.into_iter().rev() {
        out.push_str(piece);
    }
    out
}

/// The visible part of each cell, reserving room for a running item's tail.
fn visible_spans(cells: &[(String, Option<Spot>, Ink)], width: usize) -> Vec<String> {
    let mut room = width;
    let mut trailing_item_width = cells
        .iter()
        .filter(|(_, spot, _)| matches!(spot, Some(Spot::Item(_))))
        .fold(0usize, |total, (text, _, _)| {
            total.saturating_add(crate::text::width(text))
        });
    let mut visible = Vec::with_capacity(cells.len());
    for (text, spot, ink) in cells {
        let cell_width = crate::text::width(text);
        if matches!(spot, Some(Spot::Item(_))) {
            trailing_item_width = trailing_item_width.saturating_sub(cell_width);
        }
        let cell_room = room.saturating_sub(trailing_item_width.min(room));
        let clipped = cut_cell(text, cell_room, *ink);
        room = room.saturating_sub(crate::text::width(&clipped));
        visible.push(clipped);
    }
    visible
}

/// Joins the visible cells, matching what the renderer draws.
fn visible_cells(cells: &[(String, Option<Spot>, Ink)], width: usize) -> String {
    visible_spans(cells, width).concat()
}

fn legacy_cells(cells: &[(String, Option<Spot>, Ink)], width: usize) -> String {
    let text: String = cells.iter().map(|(text, _, _)| text.as_str()).collect();
    crate::format::cut(&text, width)
}

/// The column an inline field starts at: the row's text start (after the
/// gutter) plus the field's own column, never past the right edge.
fn inline_x(frame: &Frame, area: Rect, inline: &Inline) -> u16 {
    let gutter = if frame.body_layout.is_shared() {
        frame
            .rows
            .get(inline.row)
            .is_some_and(|cells| has_action(cells))
    } else {
        frame.list.is_gutter()
    } as usize
        * GUTTER;
    let inset = if frame.body_layout.has_inset() {
        INSET
    } else {
        0
    };
    area.x
        .saturating_add(crate::text::to_u16(inset))
        .saturating_add(crate::text::to_u16(gutter.saturating_add(inline.column)))
        .min(area.right())
}

/// The text of a field as drawn in `room` columns, scrolled so the caret
/// shows.
fn visible_draft(text: &str, caret: usize, room: usize) -> String {
    let skip = caret.saturating_sub(room.saturating_sub(1));
    text.chars().skip(skip).take(room).collect()
}

/// Draws the edit field on `line`: `prompt` then the text, scrolled so
/// the caret shows, the caret's cell reversed.
fn field_in(text: &str, caret: usize, line: Rect, buf: &mut Buffer, prompt: &str) {
    let lead = prompt.chars().count();
    let room = usize::from(line.width).saturating_sub(lead + 1);
    let skip = caret.saturating_sub(room);
    let shown: String = text
        .chars()
        .skip(skip)
        .take(room.saturating_add(1))
        .collect();
    buf.set_stringn(
        line.x,
        line.y,
        format!("{prompt}{shown}"),
        usize::from(line.width),
        Style::default(),
    );
    let column = u16::try_from(caret - skip + lead).unwrap_or(u16::MAX);
    if column < line.width {
        buf.set_style(
            Rect::new(line.x.saturating_add(column), line.y, 1, 1),
            Style::new().add_modifier(Modifier::REVERSED),
        );
    }
}

/// A compact count as the swapped views say it: exact under 1,000,
/// whole thousands above, whole millions past that, rounded half up
/// (`docs/tui.md`, "Swapped views").
pub(crate) fn compact(n: u64) -> String {
    if n < 1000 {
        return n.to_string();
    }
    let thousands = n.saturating_add(500) / 1000;
    if thousands < 1000 {
        return format!("{thousands}k");
    }
    format!("{}M", thousands.saturating_add(500) / 1000)
}

/// A token count as the views say it: grouped by thousands.
pub(crate) fn about(tokens: u64) -> String {
    let digits = tokens.to_string();
    let mut out = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
#[path = "swapped_tests.rs"]
mod tests;
