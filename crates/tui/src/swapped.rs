//! The frame every configuration view draws in (`docs/tui.md`, "Swapped
//! views"): a top row with the view's name and command, the rows with one
//! selected, the lines below them, an edit field when one is open, and a
//! footer naming the view's keys.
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

/// The columns a list with a gutter keeps before each row's text.
pub(crate) const GUTTER: usize = 2;

/// The selected row's style: reversed, so it shows on every theme and
/// with no colour.
const SELECTED: Style = Style::new().add_modifier(Modifier::REVERSED);

/// A click target in a view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Spot {
    /// The footer's Esc label: closes the view, or goes back one level.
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

/// How a cell draws: plain text, a provider heading, dimmed text such
/// as a row's roles, one role's colour, or one role's colour in bold.
/// The selected row still reverses over it, so it shows on every theme
/// and with no colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ink {
    /// Plain text.
    Plain,
    /// A heading: bold.
    Heading,
    /// Dimmed text such as a row's roles.
    Muted,
    /// Dimmed helper text which cannot be focused or clicked.
    Hint,
    /// One role's colour, such as a context category's.
    Role(Role),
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
            Ink::Heading => Style::new().add_modifier(Modifier::BOLD),
            Ink::Muted | Ink::Hint => Style::new()
                .fg(Role::Muted.color())
                .add_modifier(Modifier::DIM),
            Ink::Role(role) => Style::new().fg(role.color()),
            Ink::Bold(role) => Style::new().fg(role.color()).add_modifier(Modifier::BOLD),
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
    /// Whether the gutter mark draws in the accent role: the Changed
    /// files list's focused row (`docs/tui.md`, "Swapped views"). Every
    /// other gutter list keeps the plain mark.
    accent: bool,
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

    /// A gutter list whose mark draws in the accent role: the Changed
    /// files list's focused row (`docs/tui.md`, "Swapped views"). The
    /// focused name still draws from its own row, so other views keep
    /// their plain marks and names.
    pub(crate) fn gutter_accent() -> Self {
        Self {
            gutter: true,
            accent: true,
            ..Self::default()
        }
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
        } else if *key == Key::PageUp || *key == Key::PageDown {
            let page = height.saturating_sub(1).max(1);
            let desired = if *key == Key::PageUp {
                at.saturating_sub(page)
            } else {
                at.saturating_add(page).min(rows.saturating_sub(1))
            };
            if *key == Key::PageUp {
                takes
                    .iter()
                    .rev()
                    .copied()
                    .find(|row| *row <= desired)
                    .or_else(|| takes.first().copied())
            } else {
                takes
                    .iter()
                    .copied()
                    .find(|row| *row >= desired)
                    .or_else(|| takes.last().copied())
            }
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
    /// How each row's text joins the row before it: the first display
    /// line of a wrapped action breaks, its continuations wrap
    /// (`docs/tui.md`, "Selection and copy"). Short or missing means a
    /// break; only the rebinding screen fills it.
    pub(crate) joins: Vec<Join>,
    /// The selection and the first row shown.
    pub(crate) list: List,
    /// How the gutter mark on the focused row draws. Views that mark
    /// their focused row with "› " set this; the default draws it
    /// plain, as before.
    pub(crate) gutter_mark: Style,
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

pub(crate) type Span = (String, Style);

/// Builds the footer text and its key/description styling from named
/// parts, rather than inferring keys from rendered text.
pub(crate) fn footer_parts(parts: &[(&str, &str)]) -> (String, Vec<Span>) {
    let mut text = String::new();
    let mut spans = Vec::new();
    for (at, (key, description)) in parts.iter().enumerate() {
        if at > 0 {
            text.push_str(" · ");
            spans.push((" · ".to_owned(), Ink::Muted.style()));
        }
        text.push_str(key);
        spans.push(((*key).to_owned(), Style::new().add_modifier(Modifier::BOLD)));
        text.push_str(description);
        spans.push(((*description).to_owned(), Ink::Muted.style()));
    }
    (text, spans)
}

impl Frame {
    /// Replaces the footer with structured key and description parts.
    pub(crate) fn set_footer_parts(&mut self, parts: &[(&str, &str)]) {
        let (text, spans) = footer_parts(parts);
        self.set_footer_spans(text, spans);
    }

    /// Replaces the footer with its visible text and styled runs.
    pub(crate) fn set_footer_spans(&mut self, text: String, spans: Vec<Span>) {
        self.footer = text;
        let chrome = self.chrome.get_or_insert_with(|| Chrome {
            top: Vec::new(),
            draft: None,
            footer: Vec::new(),
        });
        chrome.footer = spans;
    }

    /// The footer shared by read-only list views.
    pub(crate) fn set_list_footer(&mut self) {
        self.set_footer_parts(&[("↑↓", " move"), ("PgUp/PgDn", " page"), ("Esc", " close")]);
    }
}

/// A footer entry's key and dim description, kept together while lines
/// wrap at the separator between entries.
type FooterGroup = Vec<Span>;

/// A visible footer line's structured entries.
pub(crate) type FooterLine = Vec<FooterGroup>;

/// The key/description entries in a footer. `Chrome.footer` carries the
/// structured production form; the text fallback keeps hand-built frames
/// useful in tests without inferring key names or click targets from it.
fn footer_groups(frame: &Frame) -> Vec<FooterGroup> {
    let spans = frame
        .chrome
        .as_ref()
        .map(|chrome| chrome.footer.as_slice())
        .filter(|spans| !spans.is_empty());
    if let Some(spans) = spans {
        return footer_groups_from_spans(spans);
    }
    if frame.footer.is_empty() {
        Vec::new()
    } else {
        vec![vec![(frame.footer.clone(), Ink::Muted.style())]]
    }
}

fn footer_groups_from_spans(spans: &[Span]) -> Vec<FooterGroup> {
    let mut groups = Vec::new();
    let mut group = Vec::new();
    for span in spans {
        if span.0 == " · " {
            if !group.is_empty() {
                groups.push(std::mem::take(&mut group));
            }
        } else {
            group.push(span.clone());
        }
    }
    if !group.is_empty() {
        groups.push(group);
    }
    groups
}

/// Footer lines made from styled key and description runs, wrapped only
/// between entries. A single entry wider than the screen stays whole and
/// the renderer clips it at the edge.
pub(crate) fn footer_lines_from_spans(spans: &[Span], width: usize) -> Vec<FooterLine> {
    footer_lines_from_groups(footer_groups_from_spans(spans), width)
}

fn footer_lines_from_groups(groups: Vec<FooterGroup>, width: usize) -> Vec<FooterLine> {
    let mut lines = Vec::new();
    let mut line = Vec::new();
    let mut used = 0usize;
    for group in groups {
        let group_width = group
            .iter()
            .map(|(text, _)| crate::text::width(text))
            .sum::<usize>();
        let separator = usize::from(!line.is_empty()) * crate::text::width(" · ");
        if !line.is_empty() && used.saturating_add(separator).saturating_add(group_width) > width {
            lines.push(std::mem::take(&mut line));
            used = 0;
        } else if !line.is_empty() {
            used = used.saturating_add(separator);
        }
        used = used.saturating_add(group_width);
        line.push(group);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// Wraps footer entries only at their separators, filling each row before
/// starting the next. A single entry wider than the screen stays whole in
/// the layout and is clipped by the row renderer.
fn footer_lines(frame: &Frame, width: usize) -> Vec<FooterLine> {
    footer_lines_from_groups(footer_groups(frame), width)
}

/// The rows reserved for the frame footer at this draw width. Empty
/// footers keep the existing one-row bottom gutter.
fn footer_height(frame: &Frame, width: usize) -> usize {
    footer_lines(frame, width).len().max(1)
}

pub(crate) fn footer_height_from_spans(spans: &[Span], width: usize) -> usize {
    footer_lines_from_spans(spans, width).len().max(1)
}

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

/// The rows a view of `height` shows for `frame`, after reserving its
/// title, fixed rows, body notes, field, and footer at `width` columns.
pub(crate) fn rows_height_at_width(frame: &Frame, height: usize, width: usize) -> usize {
    let fixed = 1
        + footer_height(frame, width)
        + top_rows(frame)
        + frame.below.len()
        + usize::from(frame.field.is_some());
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

/// The top row: the view's name bold and command dim on the `surface`
/// tint across the full width (`docs/tui.md`, "Swapped views"). The
/// footer carries the close/back action.
pub(crate) fn draw_top_row(buf: &mut Buffer, area: Rect, name: &str, command: &str) {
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
        draw_top_row(buf, area, "Models", "/model");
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
    let width = usize::from(area.width);
    let shown = rows_height_at_width(frame, usize::from(area.height), width);
    let mut noted = Vec::new();
    let mut y = area
        .y
        .saturating_add(1)
        .saturating_add(crate::text::to_u16(top_rows(frame)));
    let body_top = y;
    for (at, cells) in frame
        .rows
        .iter()
        .enumerate()
        .skip(frame.list.top())
        .take(shown)
    {
        let gutter = frame.list.is_gutter();
        let x = if gutter {
            area.x.saturating_add(crate::text::to_u16(GUTTER))
        } else {
            area.x
        };
        let mut text = String::new();
        for (cell, _, _) in cells {
            text.push_str(cell);
        }
        let cut = crate::format::cut(&text, usize::from(area.right().saturating_sub(x)));
        noted.push(crate::app::SpanRow {
            y,
            x,
            end: area.right(),
            text: cut,
            join: frame.joins.get(at).copied().unwrap_or(Join::Break),
        });
        y = y.saturating_add(1);
    }
    if let Some(inline) = frame
        .chrome
        .as_ref()
        .and_then(|chrome| chrome.draft.as_ref())
        && let Some(shown_row) = inline.row.checked_sub(frame.list.top())
        && shown_row < shown
    {
        let x = inline_x(frame, area, inline);
        let room = usize::from(area.right().saturating_sub(x));
        noted.push(crate::app::SpanRow {
            y: body_top.saturating_add(crate::text::to_u16(shown_row)),
            x,
            end: area.right(),
            text: visible_draft(&inline.text, inline.caret, room),
            join: Join::Break,
        });
    }
    let footer_rows = footer_height(frame, usize::from(area.width));
    let footer = area
        .bottom()
        .saturating_sub(crate::text::to_u16(footer_rows))
        .max(area.y.saturating_add(1));
    let mut y = footer
        .saturating_sub(u16::try_from(frame.below.len()).unwrap_or(u16::MAX))
        .saturating_sub(u16::from(frame.field.is_some()))
        .max(area.y.saturating_add(1));
    for line in &frame.below {
        if y >= footer {
            break;
        }
        noted.push(crate::app::SpanRow {
            y,
            x: area.x,
            end: area.right(),
            text: crate::format::cut(line, usize::from(area.width)),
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
        let room = usize::from(area.width).saturating_sub(3);
        let skip = caret.saturating_sub(room);
        let shown: String = text
            .chars()
            .skip(skip)
            .take(room.saturating_add(1))
            .collect();
        noted.push(crate::app::SpanRow {
            y,
            x: area.x.saturating_add(2),
            end: area.right(),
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

/// Whether display line `at` belongs to the focused action's span: the
/// selected first line and the wrap continuations after it, up to the
/// next break. A wrapped action reads as one row barred on every line.
fn focused_span(frame: &Frame, at: usize) -> bool {
    let selected = frame.list.selected();
    if at < selected {
        return false;
    }
    if at == selected {
        return true;
    }
    ((selected.saturating_add(1))..=at)
        .all(|row| matches!(frame.joins.get(row), Some(Join::Wrap | Join::WrapSpace)))
}

/// Draws `frame` into `area`: the top row, then what fits top down,
/// the footer on the last row.
pub(crate) fn render(frame: &Frame, area: Rect, buf: &mut Buffer, targets: &mut Vec<Target>) {
    if area.is_empty() {
        return;
    }
    let width = usize::from(area.width);
    draw_top_row(buf, area, &frame.title, &frame.command);
    let shown = rows_height_at_width(frame, usize::from(area.height), width);
    let footer_lines = footer_lines(frame, width);
    let footer_height = footer_lines.len().max(1);
    let available_footer = footer_height.min(usize::from(area.height.saturating_sub(1)));
    let footer_skip = footer_lines.len().saturating_sub(available_footer);
    let footer_start = area
        .bottom()
        .saturating_sub(crate::text::to_u16(available_footer))
        .max(area.y);
    let mut y = area.y.saturating_add(1);
    if let Some(chrome) = &frame.chrome {
        for spans in &chrome.top {
            if y >= footer_start {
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
    let body_top = y;
    for (at, cells) in frame
        .rows
        .iter()
        .enumerate()
        .skip(frame.list.top())
        .take(shown)
    {
        let line = Rect::new(area.x, y, area.width, 1);
        let row_takes = !cells.is_empty()
            && !cells
                .iter()
                .all(|(_, spot, ink)| spot.is_none() && matches!(ink, Ink::Heading | Ink::Hint));
        if row_takes {
            targets.push(Target {
                id: TargetId::View(Spot::Row(at)),
                rect: Rect::new(area.x, y, area.width, 1),
            });
        }
        let gutter = frame.list.is_gutter();
        // The rebinding screen notes how its wrapped lines join: its
        // focused action reads barred on every display line, with the
        // gutter mark on the first only. Every other view keeps its
        // shape: a plain list bars its selected row, a gutter list
        // notes no bar.
        let span = gutter && !frame.joins.is_empty();
        let mut x = area.x;
        if gutter {
            if at == frame.list.selected() {
                buf.set_stringn(x, y, "› ", GUTTER, frame.gutter_mark);
            }
            x = x
                .saturating_add(crate::text::to_u16(GUTTER))
                .min(area.right());
        }
        for (text, spot, ink) in cells {
            let (end, _) = buf.set_stringn(
                x,
                y,
                text,
                usize::from(area.right().saturating_sub(x)),
                ink.style(),
            );
            if let Some(spot) = spot {
                targets.push(Target {
                    id: TargetId::View(*spot),
                    rect: Rect::new(x, y, end.saturating_sub(x), 1),
                });
            }
            x = end;
        }
        let barred = if span {
            focused_span(frame, at)
        } else {
            !gutter && at == frame.list.selected()
        };
        if barred {
            buf.set_style(line, SELECTED);
        }
        y = y.saturating_add(1);
    }
    if let Some(inline) = frame
        .chrome
        .as_ref()
        .and_then(|chrome| chrome.draft.as_ref())
        && let Some(shown_row) = inline.row.checked_sub(frame.list.top())
        && shown_row < shown
    {
        let x = inline_x(frame, area, inline);
        field_in(
            &inline.text,
            inline.caret,
            Rect::new(
                x,
                body_top.saturating_add(crate::text::to_u16(shown_row)),
                area.right().saturating_sub(x),
                1,
            ),
            buf,
            "",
        );
    }
    let mut y = footer_start
        .saturating_sub(u16::try_from(frame.below.len()).unwrap_or(u16::MAX))
        .saturating_sub(u16::from(frame.field.is_some()))
        .max(area.y.saturating_add(1));
    for line in &frame.below {
        if y >= footer_start {
            break;
        }
        buf.set_stringn(area.x, y, line, width, Ink::Muted.style());
        y = y.saturating_add(1);
    }
    if let Some((text, caret)) = &frame.field
        && y < footer_start
    {
        field_in(text, *caret, Rect::new(area.x, y, area.width, 1), buf, "> ");
    }
    draw_footer_lines(
        &footer_lines,
        footer_skip,
        area,
        footer_start,
        TargetId::View(Spot::Close),
        buf,
        targets,
    );
}

pub(crate) fn draw_footer_lines(
    lines: &[FooterLine],
    skip: usize,
    area: Rect,
    start_y: u16,
    close_target: TargetId,
    buf: &mut Buffer,
    targets: &mut Vec<Target>,
) {
    for (row_at, line) in lines.iter().enumerate().skip(skip) {
        let row_y = start_y.saturating_add(crate::text::to_u16(row_at - skip));
        if row_y >= area.bottom() {
            break;
        }
        let mut x = area.x;
        for (group_at, group) in line.iter().enumerate() {
            if group_at > 0 {
                let (end, _) = buf.set_stringn(
                    x,
                    row_y,
                    " · ",
                    usize::from(area.right().saturating_sub(x)),
                    Ink::Muted.style(),
                );
                x = end;
            }
            for (text, style) in group {
                let (end, _) = buf.set_stringn(
                    x,
                    row_y,
                    text,
                    usize::from(area.right().saturating_sub(x)),
                    *style,
                );
                x = end;
            }
        }
        if let Some(rect) = footer_close_target(line, area, row_y) {
            targets.push(Target {
                id: close_target,
                rect,
            });
        }
    }
}

/// The visible Esc close/back segment in one wrapped footer line.
fn footer_close_target(line: &FooterLine, area: Rect, y: u16) -> Option<Rect> {
    let mut offset = 0usize;
    for (at, group) in line.iter().enumerate() {
        if at > 0 {
            offset = offset.saturating_add(crate::text::width(" · "));
        }
        if group.first().is_some_and(|(text, _)| text == "Esc") {
            let width = group
                .iter()
                .map(|(text, _)| crate::text::width(text))
                .sum::<usize>();
            let x = area.x.saturating_add(crate::text::to_u16(offset));
            let visible = width.min(usize::from(area.right().saturating_sub(x)));
            let visible = crate::text::to_u16(visible);
            return (visible > 0).then_some(Rect::new(x, y, visible, 1));
        }
        offset = offset.saturating_add(
            group
                .iter()
                .map(|(text, _)| crate::text::width(text))
                .sum::<usize>(),
        );
    }
    None
}

/// The column an inline field starts at: the row's text start (after the
/// gutter) plus the field's own column, never past the right edge.
fn inline_x(frame: &Frame, area: Rect, inline: &Inline) -> u16 {
    let gutter = if frame.list.is_gutter() { GUTTER } else { 0 };
    area.x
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
            SELECTED,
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
