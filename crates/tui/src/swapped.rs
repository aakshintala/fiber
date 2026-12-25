//! The frame every configuration view draws in (`docs/tui.md`, "Swapped
//! views"): a title row with the view's name and command, the rows with
//! one selected, the lines below them, an edit field when one is open,
//! and a footer naming the view's keys and Esc action.
//! Attached, a view takes the conversation area; on home it takes the
//! whole screen.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use crate::app::App;
use crate::ext::cache::Cache;
use crate::ext::spans::FittedLine;
use crate::format;
use crate::keys::Key;
use crate::mouse::{Target, TargetId};
use crate::rows::Join;
use crate::theme::Role;
use crate::view::overlay;

/// The columns a list with a gutter keeps before each row's text.
pub(crate) const GUTTER: usize = 2;

/// The swapped frame keeps two columns clear on each side of its body.
pub(crate) const FRAME_INSET: usize = 4;

/// The shared frame's body width after its two-column inset on each side.
pub(crate) fn body_width(width: usize) -> usize {
    width.saturating_sub(FRAME_INSET)
}

/// The selected row's style: reversed, so it shows on every theme and
/// with no colour.
const SELECTED: Style = Style::new().add_modifier(Modifier::REVERSED);

/// A click target in a view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Spot {
    /// The footer's Esc action, routed by the app through the key path.
    Esc,
    /// An explicit close action, distinct from Esc.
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

/// How a cell draws: plain text, a provider heading, bold text, dimmed text
/// such as a row's roles, one role's colour, or one role's colour in bold.
/// The selected row still reverses over it, so it shows on every theme and
/// with no colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ink {
    /// Plain text.
    Plain,
    /// A heading: bold in the accent role.
    Heading,
    /// Bold text without a colour.
    Strong,
    /// Dimmed text: faint in the muted role's colour.
    Muted,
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
            Ink::Heading => Style::new()
                .fg(Role::Accent.color())
                .add_modifier(Modifier::BOLD),
            Ink::Strong => Style::new().add_modifier(Modifier::BOLD),
            Ink::Muted => Style::new()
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
    /// Whether the selected row's gutter mark draws in the accent role.
    accent: bool,
    /// Whether the gutter is paired with a surface tint on the selected row.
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

/// One frame of a view, as the app builds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Frame {
    /// The header's title.
    pub(crate) title: String,
    /// The slash command that opened the view, or what did for a view
    /// with no slash command: always non-empty, drawn dim on the title
    /// row after the name (`docs/tui.md`, "Swapped views").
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
    /// The existing footer owns the Esc action when true; otherwise the
    /// shared renderer supplies close, or the title's Esc action.
    pub(crate) footer_action: bool,
    /// The frame's optional two-pane body. `None` keeps the one-pane
    /// renderer unchanged.
    pub(crate) split_body: Option<SplitBody>,
    /// The title row's right-aligned count, when the view has one.
    pub(crate) title_accessory: Option<TitleAccessory>,
    /// Fixed rows above the scrolling body, a field drawn in a row, and a
    /// footer with styled keys. `None` for every view that has none of
    /// them, which then draws exactly as it did before.
    pub(crate) chrome: Option<Chrome>,
}

/// Cells for one line in a split pane. The optional spot receives a
/// click target covering exactly the text drawn in that cell.
pub(crate) type SplitCells = Vec<(String, Option<Spot>, Style)>;

/// The right pane of a split frame. The frame's rows supply its left pane;
/// the header stays fixed while the body scrolls independently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SplitBody {
    /// The narrowest frame width that shows both panes.
    pub(crate) minimum_width: u16,
    /// Fixed right-pane rows, such as the selected item's metadata.
    pub(crate) right_header: Vec<SplitCells>,
    /// Scrollable right-pane rows, such as rendered Markdown text.
    pub(crate) right_body: Vec<SplitCells>,
    /// The first visible right-body row.
    pub(crate) right_scroll: usize,
}

/// Styled text aligned to the right of a swapped view's title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TitleAccessory {
    /// The accessory text.
    pub(crate) text: String,
    /// The accessory's style.
    pub(crate) style: Style,
}

/// A footer string as bold key labels and muted descriptions.
fn footer_parts(text: &str) -> Vec<(String, Style)> {
    let mut parts = Vec::new();
    for (at, segment) in text.split(" · ").enumerate() {
        if at > 0 {
            parts.push((" · ".to_owned(), Ink::Muted.style()));
        }
        let (key, description) = segment.split_once(' ').unwrap_or((segment, ""));
        parts.push((key.to_owned(), Style::new().add_modifier(Modifier::BOLD)));
        if !description.is_empty() {
            parts.push((format!(" {description}"), Ink::Muted.style()));
        }
    }
    parts
}

/// The verb already at the end of an Esc label, if any.
fn footer_esc_verb(text: &str) -> Option<&'static str> {
    [
        ("Esc close", "close"),
        ("Esc back", "back"),
        ("Esc cancel", "cancel"),
    ]
    .into_iter()
    .find_map(|(suffix, verb)| text.ends_with(suffix).then_some(verb))
}

/// A title that carries the old back label, without that label.
fn title_without_esc(title: &str) -> (&str, Option<&'static str>) {
    [
        ("Esc close", "close"),
        ("Esc back", "back"),
        ("Esc cancel", "cancel"),
    ]
    .into_iter()
    .find_map(|(suffix, verb)| {
        title
            .strip_suffix(suffix)
            .map(|prefix| (prefix.trim_end(), Some(verb)))
    })
    .unwrap_or((title, None))
}

/// Adds the shared Esc suffix when a footer does not already name it.
fn footer_with_esc(text: &str, verb: &str) -> String {
    if footer_esc_verb(text).is_some() {
        text.to_owned()
    } else if text.is_empty() {
        format!("Esc {verb}")
    } else {
        format!("{text} · Esc {verb}")
    }
}

/// Keeps a styled footer and adds the shared Esc suffix when it lacks one.
fn styled_footer_with_esc(spans: &[Span], verb: &str) -> Vec<Span> {
    let text: String = spans.iter().map(|(text, _)| text.as_str()).collect();
    if footer_esc_verb(&text).is_some() {
        return spans.to_vec();
    }
    let mut parts = spans.to_vec();
    if !text.is_empty() {
        parts.push((" · ".to_owned(), Ink::Muted.style()));
    }
    parts.push(("Esc".to_owned(), Style::new().add_modifier(Modifier::BOLD)));
    parts.push((format!(" {verb}"), Ink::Muted.style()));
    parts
}

/// A styled run of text.
pub(crate) type Span = (String, Style);

/// Where a frame's fixed top rows sit relative to the shared title gap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChromeTopPlacement {
    /// The top rows begin directly under the title; the body retains a blank row after them.
    UnderTitle,
    /// The top rows begin after the shared blank row under the title.
    AfterTitleGap,
}

/// What a view with fixed top rows, an in-row field and a styled footer
/// adds to its [`Frame`] (`/settings`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chrome {
    /// Fixed rows above the body, either under the title or after its gap.
    pub(crate) top: Vec<Vec<Span>>,
    /// The placement of fixed top rows.
    pub(crate) top_placement: ChromeTopPlacement,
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
/// header, the fixed rows, the control gap, the lines below, the field and the footer.
pub(crate) fn rows_height(frame: &Frame, height: usize) -> usize {
    let fixed = 3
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

/// The title row with its name and command, without an Esc label or target.
pub(crate) fn draw_top_row_title_only(buf: &mut Buffer, area: Rect, name: &str, command: &str) {
    if area.is_empty() {
        return;
    }
    let paint = tinted;
    buf.set_style(
        Rect::new(area.x, area.y, area.width, 1),
        paint(Style::new()),
    );
    let title = format!(" {name}");
    let command = format!("  {command}");
    let width = usize::from(area.width);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let dim = Style::new().add_modifier(Modifier::DIM);
    let command_fits =
        crate::format::width(&title).saturating_add(crate::format::width(&command)) <= width;
    let (x, _) = buf.set_stringn(area.x, area.y, &title, width, paint(bold));
    if command_fits {
        let _ = buf.set_stringn(
            x,
            area.y,
            &command,
            usize::from(area.right().saturating_sub(x)),
            paint(dim),
        );
    }
}

/// Draws a title with a right-aligned accessory, reserving its cells from
/// the title and command.
fn draw_title_accessory(
    buf: &mut Buffer,
    area: Rect,
    name: &str,
    command: &str,
    accessory: &TitleAccessory,
) {
    if area.is_empty() {
        return;
    }
    buf.set_style(
        Rect::new(area.x, area.y, area.width, 1),
        tinted(Style::default()),
    );
    let accessory_width =
        crate::text::to_u16(crate::format::width(&accessory.text)).min(area.width);
    let accessory_x = area
        .right()
        .saturating_sub(accessory_width)
        .saturating_sub(1)
        .max(area.x);
    let title_width = accessory_x.saturating_sub(area.x).saturating_sub(1);
    draw_top_row_title_only(
        buf,
        Rect::new(area.x, area.y, title_width, 1),
        name,
        command,
    );
    let available = area.right().saturating_sub(accessory_x).saturating_sub(1);
    let _ = buf.set_stringn(
        accessory_x,
        area.y,
        &accessory.text,
        usize::from(available),
        tinted(accessory.style),
    );
}

/// Targets the model picker's existing Esc footer without making the
/// overlay's title row clickable. A footer that gives way on a short
/// screen draws no target.
fn target_model_picker_esc(
    view: &crate::model_picker::PickerView,
    slab: Rect,
    buf: &Buffer,
    targets: &mut Vec<Target>,
) {
    const SUFFIX: &str = "Esc close";
    if slab.is_empty()
        || targets
            .iter()
            .any(|target| target.id == TargetId::View(Spot::Esc))
    {
        return;
    }
    let footer = overlay::legend(&view.footer);
    let rows = overlay::footer::rows(&footer, overlay::inner(slab.width));
    let Some(last) = rows.last() else {
        return;
    };
    let text: String = last
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    let Some(prefix) = text.strip_suffix(SUFFIX) else {
        return;
    };
    let (text_x, inner) = overlay::inner_width(slab);
    let row = slab.bottom().saturating_sub(3);
    if row < slab.y || row >= buf.area.bottom() {
        return;
    }
    let visible: String = (text_x..text_x.saturating_add(inner).min(buf.area.right()))
        .map(|x| buf[(x, row)].symbol())
        .collect();
    if !visible.trim_end().ends_with(SUFFIX) {
        return;
    }
    let start = text_x.saturating_add(crate::text::to_u16(format::width(prefix)));
    let end = start
        .saturating_add(crate::text::to_u16(format::width(SUFFIX)))
        .min(text_x.saturating_add(inner));
    let rect = Rect::new(start, row, end.saturating_sub(start), 1)
        .intersection(slab)
        .intersection(buf.area);
    if !rect.is_empty() {
        targets.push(Target {
            id: TargetId::View(Spot::Esc),
            rect,
        });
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
        draw_top_row_title_only(buf, area, "Models", "/model");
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
        target_model_picker_esc(&view, slab, buf, targets);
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
        let bound = crate::view::notice_rows::frame_bound(app);
        let projected = app.keys_slot_input(bound.flat);
        let fitted = projected.as_ref().and_then(|(slot, input)| {
            crate::view::view_slot::lines(
                &bound,
                &frame,
                slot,
                input,
                crate::view::view_slot::body_width(&frame, area),
            )
        });
        let view = fitted
            .as_deref()
            .map(|lines| (lines.as_slice(), bound.cache.as_ref()));
        render_with_view(&frame, view, area, buf, targets);
        select_frame_with_view(app, &frame, area, buf, fitted.as_deref().map(Vec::as_slice));
        None
    } else if let Some(login) = app.login_view() {
        // The login overlay reads as its own surface over the
        // conversation's rows (`docs/tui.md`, "Selection and copy").
        Some(login.draw_noted(app, area, buf, targets))
    } else if let Some(logout) = app.logout_view() {
        Some(logout.draw(area, buf, targets))
    } else if let Some(frame) = app.config_view_screen() {
        let bound = crate::view::notice_rows::frame_bound(app);
        let projected = app.config_view_slot_input(bound.flat);
        let fitted = projected.as_ref().and_then(|(slot, input)| {
            crate::view::view_slot::lines(
                &bound,
                &frame,
                slot,
                input,
                crate::view::view_slot::body_width(&frame, area),
            )
        });
        let view = fitted
            .as_deref()
            .map(|lines| (lines.as_slice(), bound.cache.as_ref()));
        render_with_view(&frame, view, area, buf, targets);
        select_frame_with_view(app, &frame, area, buf, fitted.as_deref().map(Vec::as_slice));
        None
    } else if let Some(frame) = app.session_view_window(area.width, height) {
        let bound = crate::view::notice_rows::frame_bound(app);
        let width = crate::view::view_slot::body_width(&frame, area);
        let fitted = if crate::app::session_view_slots::context_open(app) {
            // The context view's input and built-in rows hold every
            // result's content: built only for a renderer that draws it.
            bound.view_lines(crate::app::session_view_slots::CONTEXT, width, || {
                let (_, input) = crate::app::session_view_slots::input(app, bound.flat)?;
                let full = app.session_view_window(area.width, usize::MAX)?;
                Some((input, crate::view::view_slot::frame_rows(&full)))
            })
        } else {
            crate::app::session_view_slots::input(app, bound.flat).and_then(|(slot, input)| {
                crate::view::view_slot::lines(&bound, &frame, slot, &input, width)
            })
        };
        let view = fitted
            .as_deref()
            .map(|lines| (lines.as_slice(), bound.cache.as_ref()));
        render_with_view(&frame, view, area, buf, targets);
        select_frame_with_view(app, &frame, area, buf, fitted.as_deref().map(Vec::as_slice));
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
#[cfg(test)]
pub(crate) fn select_frame(app: &App, frame: &Frame, area: Rect, buf: &mut Buffer) {
    select_frame_with_view(app, frame, area, buf, None);
}

/// Notes and highlights the exact replacement text the frame displays.
pub(crate) fn select_frame_with_view(
    app: &App,
    frame: &Frame,
    area: Rect,
    buf: &mut Buffer,
    replacement: Option<&[FittedLine]>,
) {
    if area.is_empty() {
        return;
    }
    let shown = rows_height(frame, usize::from(area.height));
    let mut noted = Vec::new();
    let body_x = area.x.saturating_add(2).min(area.right());
    let body_right = area.right().saturating_sub(2).max(body_x);
    let body_width = body_right.saturating_sub(body_x);
    let mut y = area
        .y
        .saturating_add(2)
        .saturating_add(crate::text::to_u16(top_rows(frame)));
    let body_top = y;
    for (at, cells) in frame
        .rows
        .iter()
        .enumerate()
        .skip(frame.list.top())
        .take(shown)
    {
        let x = crate::view::view_slot::body_text_x(frame, area);
        let text = if let Some(line) = replacement.and_then(|lines| lines.get(at)) {
            crate::view::view_slot::selection_text(
                line,
                crate::view::view_slot::body_width(frame, area),
            )
        } else {
            let mut text = String::new();
            for (cell, _, _) in cells {
                text.push_str(cell);
            }
            text
        };
        let cut = crate::format::cut(
            &text,
            usize::from(crate::view::view_slot::body_width(frame, area)),
        );
        noted.push(crate::app::SpanRow {
            y,
            x,
            end: body_right,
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
        let room = usize::from(body_right.saturating_sub(x));
        noted.push(crate::app::SpanRow {
            y: body_top.saturating_add(crate::text::to_u16(shown_row)),
            x,
            end: body_right,
            text: visible_draft(&inline.text, inline.caret, room),
            join: Join::Break,
        });
    }
    let footer = area.bottom().saturating_sub(1);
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
            x: body_x,
            end: body_right,
            text: crate::format::cut(line, usize::from(body_width)),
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
        let room = usize::from(body_width).saturating_sub(3);
        let skip = caret.saturating_sub(room);
        let shown: String = text
            .chars()
            .skip(skip)
            .take(room.saturating_add(1))
            .collect();
        noted.push(crate::app::SpanRow {
            y,
            x: body_x.saturating_add(2),
            end: body_right,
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

/// The parts shared by the frame's footer renderer and row budget.
fn frame_footer_parts(frame: &Frame, title_esc: Option<&str>) -> Vec<(String, Style)> {
    let verb = if frame.footer_action {
        "close"
    } else {
        title_esc.unwrap_or("close")
    };
    if let Some(spans) = frame
        .chrome
        .as_ref()
        .map(|chrome| chrome.footer.as_slice())
        .filter(|spans| !spans.is_empty())
    {
        styled_footer_with_esc(spans, verb)
    } else {
        footer_parts(&footer_with_esc(&frame.footer, verb))
    }
}

/// Uses the overlay's shared footer breaker for a footer in swapped-view
/// text columns.
pub(crate) fn wrapped_footer_rows(parts: &[(String, Style)], width: u16) -> Vec<overlay::Row> {
    let row = overlay::Row {
        spans: parts
            .iter()
            .map(|(text, style)| ratatui::text::Span::styled(text.clone(), *style))
            .collect(),
        right: Vec::new(),
        targets: Vec::new(),
        barred: false,
    };
    overlay::footer_rows(Some(&row), width)
}

/// Draws `parts` at the bottom of `area`. It wraps at the overlay's
/// separators and targets only the visible cells of a trailing Esc action.
pub(crate) fn draw_footer<'a>(
    buf: &mut Buffer,
    area: Rect,
    parts: impl IntoIterator<Item = (&'a str, Style)>,
    action: TargetId,
    targets: &mut Vec<Target>,
) {
    if area.is_empty() {
        return;
    }
    let parts: Vec<_> = parts
        .into_iter()
        .map(|(text, style)| (text.to_owned(), style))
        .collect();
    let rows = wrapped_footer_rows(&parts, area.width);
    let row_count = u16::try_from(rows.len()).unwrap_or(u16::MAX);
    let first_row = area.bottom().saturating_sub(row_count);
    for (at, row) in rows.iter().enumerate() {
        let y = first_row.saturating_add(u16::try_from(at).unwrap_or(u16::MAX));
        if y < area.y || y >= area.bottom() {
            continue;
        }
        let mut x = area.x;
        let mut text = String::new();
        for span in &row.spans {
            text.push_str(span.content.as_ref());
            if x >= area.right() {
                continue;
            }
            (x, _) = buf.set_stringn(
                x,
                y,
                span.content.as_ref(),
                usize::from(area.right().saturating_sub(x)),
                span.style,
            );
        }
        let suffix = ["Esc close", "Esc back", "Esc cancel"]
            .into_iter()
            .find(|suffix| text.ends_with(suffix));
        if let Some(suffix) = suffix {
            let start = area
                .x
                .saturating_add(crate::text::to_u16(crate::format::width(
                    text.strip_suffix(suffix).unwrap_or_default(),
                )));
            let end = start
                .saturating_add(crate::text::to_u16(crate::format::width(suffix)))
                .min(area.right());
            if end > start {
                targets.push(Target {
                    id: action,
                    rect: Rect::new(start, y, end.saturating_sub(start), 1),
                });
            }
        }
    }
}

/// Draws `frame` into `area`: the top row, then what fits top down,
/// the footer on the last row.
#[cfg(test)]
pub(crate) fn render(frame: &Frame, area: Rect, buf: &mut Buffer, targets: &mut Vec<Target>) {
    render_with_view(frame, None, area, buf, targets);
}

/// Draws a frame, replacing only its body rows when `view` has a result.
pub(crate) fn render_with_view(
    frame: &Frame,
    view: Option<(&[FittedLine], &Cache)>,
    area: Rect,
    buf: &mut Buffer,
    targets: &mut Vec<Target>,
) {
    if area.is_empty() {
        return;
    }
    let body_inset = 2;
    let body_x = area.x.saturating_add(body_inset).min(area.right());
    let body_right = area.right().saturating_sub(body_inset).max(body_x);
    let body_width = body_right.saturating_sub(body_x);
    let (title, title_esc) = title_without_esc(&frame.title);
    if let Some(accessory) = &frame.title_accessory {
        draw_title_accessory(buf, area, title, &frame.command, accessory);
    } else {
        draw_top_row_title_only(buf, area, title, &frame.command);
    }
    if let Some(split) = frame
        .split_body
        .as_ref()
        .filter(|split| area.width >= split.minimum_width)
    {
        render_split_body(frame, split, view, area, buf, targets, title_esc);
        return;
    }
    let footer_parts = frame_footer_parts(frame, title_esc);
    let footer_row_count = wrapped_footer_rows(&footer_parts, area.width).len();
    let footer_extra = footer_row_count.saturating_sub(1);
    let shown = rows_height(frame, usize::from(area.height)).saturating_sub(footer_extra);
    let footer_height = u16::try_from(footer_row_count).unwrap_or(u16::MAX);
    let footer = area.bottom().saturating_sub(footer_height);
    let top_placement = frame
        .chrome
        .as_ref()
        .map_or(ChromeTopPlacement::AfterTitleGap, |chrome| {
            chrome.top_placement
        });
    let mut y = area.y.saturating_add(match top_placement {
        ChromeTopPlacement::UnderTitle => 1,
        ChromeTopPlacement::AfterTitleGap => 2,
    });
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
    if top_placement == ChromeTopPlacement::UnderTitle {
        // Keep the body's blank row below the fixed metadata row.
        y = y.saturating_add(1);
    }
    let body_top = y;
    let mut control_gap_drawn = false;
    for (at, cells) in frame
        .rows
        .iter()
        .enumerate()
        .skip(frame.list.top())
        .take(shown)
    {
        if !control_gap_drawn
            && frame.list.has_surface_selection()
            && cells
                .iter()
                .any(|(_, spot, _)| matches!(spot, Some(Spot::Cell(..))))
        {
            y = y.saturating_add(1);
            control_gap_drawn = true;
        }
        let line = Rect::new(body_x, y, body_width, 1);
        targets.push(Target {
            id: crate::view::view_slot::row_target(at),
            rect: line,
        });
        let gutter = frame.list.is_gutter();
        // The rebinding screen notes how its wrapped lines join: its
        // focused action reads barred on every display line, with the
        // gutter mark on the first only. Every other view keeps its
        // shape: a plain list bars its selected row, a gutter list
        // notes no bar.
        let span = gutter && !frame.joins.is_empty();
        let mut x = body_x;
        if gutter {
            if at == frame.list.selected() {
                buf.set_stringn(x, y, "› ", GUTTER, frame.gutter_mark);
            }
            x = x
                .saturating_add(crate::text::to_u16(GUTTER))
                .min(body_right);
        }
        if let Some((lines, cache)) = view
            && let Some(replacement) = lines.get(at)
        {
            crate::view::view_slot::paint_line(
                cache,
                replacement,
                Rect::new(x, y, body_right.saturating_sub(x), 1),
                buf,
                targets,
            );
        } else {
            for (text, spot, ink) in cells {
                let (end, _) = buf.set_stringn(
                    x,
                    y,
                    text,
                    usize::from(body_right.saturating_sub(x)),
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
        }
        let barred = if frame.list.has_surface_selection() {
            at == frame.list.selected()
        } else if span {
            focused_span(frame, at)
        } else {
            !gutter && at == frame.list.selected()
        };
        if barred {
            let style = if frame.list.has_surface_selection() {
                Style::new().bg(Role::Surface.color())
            } else {
                SELECTED
            };
            buf.set_style(line, style);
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
    let mut y = footer
        .saturating_sub(u16::try_from(frame.below.len()).unwrap_or(u16::MAX))
        .saturating_sub(u16::from(frame.field.is_some()))
        .max(area.y.saturating_add(1));
    for line in &frame.below {
        if y >= footer {
            break;
        }
        buf.set_stringn(body_x, y, line, usize::from(body_width), Ink::Muted.style());
        y = y.saturating_add(1);
    }
    if let Some((text, caret)) = &frame.field
        && y < footer
    {
        field_in(text, *caret, Rect::new(body_x, y, body_width, 1), buf, "> ");
    }
    if footer > area.y {
        draw_footer(
            buf,
            area,
            footer_parts
                .iter()
                .map(|(text, style)| (text.as_str(), *style)),
            TargetId::View(Spot::Esc),
            targets,
        );
    }
}

/// Whether a cell gives its row an action and therefore a focus target.
fn row_action(spot: &Spot) -> bool {
    match spot {
        Spot::Esc => false,
        Spot::Close
        | Spot::Row(_)
        | Spot::Cell(..)
        | Spot::Switch { .. }
        | Spot::Revoke(_)
        | Spot::Item(_) => true,
    }
}

/// Draws right-pane cells and gives each action only its visible text as a
/// click target.
fn draw_split_cells(cells: &SplitCells, line: Rect, buf: &mut Buffer, targets: &mut Vec<Target>) {
    if line.is_empty() {
        return;
    }
    let mut x = line.x;
    for (text, spot, style) in cells {
        if x >= line.right() {
            break;
        }
        let (end, _) = buf.set_stringn(
            x,
            line.y,
            text,
            usize::from(line.right().saturating_sub(x)),
            *style,
        );
        if let Some(spot) = spot
            && end > x
        {
            targets.push(Target {
                id: TargetId::View(*spot),
                rect: Rect::new(x, line.y, end.saturating_sub(x), 1),
            });
        }
        x = end;
    }
}

/// Draws the opt-in two-pane body. The ordinary renderer keeps the
/// existing row, footer and Esc behavior when the width rule falls back.
fn render_split_body(
    frame: &Frame,
    split: &SplitBody,
    view: Option<(&[FittedLine], &Cache)>,
    area: Rect,
    buf: &mut Buffer,
    targets: &mut Vec<Target>,
    title_esc: Option<&str>,
) {
    let body_x = area.x.saturating_add(2).min(area.right());
    let body_right = area.right().saturating_sub(2).max(body_x);
    let body_width = body_right.saturating_sub(body_x);
    let split_x = body_x.saturating_add(body_width / 2);
    let left_right = split_x.saturating_sub(2).max(body_x);
    let left_width = left_right.saturating_sub(body_x);
    let right_x = split_x.saturating_add(2).min(body_right);
    let right_width = body_right.saturating_sub(right_x);

    let footer_parts = frame_footer_parts(frame, title_esc);
    let footer_row_count = wrapped_footer_rows(&footer_parts, area.width).len();
    let footer_extra = footer_row_count.saturating_sub(1);
    let shown = rows_height(frame, usize::from(area.height)).saturating_sub(footer_extra);
    let footer_height = u16::try_from(footer_row_count).unwrap_or(u16::MAX);
    let footer = area.bottom().saturating_sub(footer_height);
    let mut y = area.y.saturating_add(2);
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
    let body_top = y;
    let mut control_gap_drawn = false;
    for (at, cells) in frame
        .rows
        .iter()
        .enumerate()
        .skip(frame.list.top())
        .take(shown)
    {
        if !control_gap_drawn
            && frame.list.has_surface_selection()
            && cells
                .iter()
                .any(|(_, spot, _)| matches!(spot, Some(Spot::Cell(..))))
        {
            y = y.saturating_add(1);
            control_gap_drawn = true;
        }
        let line = Rect::new(body_x, y, left_width, 1);
        let action = cells
            .iter()
            .any(|(_, spot, _)| spot.as_ref().is_some_and(row_action));
        let gutter = frame.list.is_gutter();
        let mut x = body_x;
        if gutter {
            if action && at == frame.list.selected() {
                buf.set_stringn(x, y, "› ", GUTTER, frame.gutter_mark);
            }
            x = x
                .saturating_add(crate::text::to_u16(GUTTER))
                .min(left_right);
        }
        if let Some((lines, cache)) = view
            && let Some(replacement) = lines.get(at)
        {
            crate::view::view_slot::paint_line(
                cache,
                replacement,
                Rect::new(x, y, left_right.saturating_sub(x), 1),
                buf,
                targets,
            );
        } else {
            for (text, spot, ink) in cells {
                if x >= left_right {
                    break;
                }
                let (end, _) = buf.set_stringn(
                    x,
                    y,
                    text,
                    usize::from(left_right.saturating_sub(x)),
                    ink.style(),
                );
                if let Some(spot) = spot
                    && end > x
                {
                    targets.push(Target {
                        id: TargetId::View(*spot),
                        rect: Rect::new(x, y, end.saturating_sub(x), 1),
                    });
                }
                x = end;
            }
        }
        if action && at == frame.list.selected() {
            let style = if frame.list.has_surface_selection() {
                Style::new().bg(Role::Surface.color())
            } else {
                SELECTED
            };
            buf.set_style(line, style);
        }
        y = y.saturating_add(1);
    }

    for (offset, cells) in split.right_header.iter().take(shown).enumerate() {
        let row = body_top.saturating_add(crate::text::to_u16(offset));
        if row >= footer {
            break;
        }
        draw_split_cells(cells, Rect::new(right_x, row, right_width, 1), buf, targets);
    }
    let header_rows = split.right_header.len().min(shown);
    let body_rows = shown.saturating_sub(header_rows);
    let start = split.right_scroll.min(split.right_body.len());
    let remaining = split.right_body.len().saturating_sub(start);
    let overflow = remaining > body_rows;
    let text_rows = if overflow {
        body_rows.saturating_sub(1)
    } else {
        body_rows
    };
    let drawn = remaining.min(text_rows);
    for offset in 0..drawn {
        if let Some(cells) = split.right_body.get(start.saturating_add(offset)) {
            let row = body_top
                .saturating_add(crate::text::to_u16(header_rows))
                .saturating_add(crate::text::to_u16(offset));
            if row >= footer {
                break;
            }
            draw_split_cells(cells, Rect::new(right_x, row, right_width, 1), buf, targets);
        }
    }
    let more = remaining.saturating_sub(drawn);
    if more > 0 && body_rows > 0 {
        let row = body_top
            .saturating_add(crate::text::to_u16(header_rows))
            .saturating_add(crate::text::to_u16(drawn));
        // removed: the body-row budget puts an eligible overflow marker
        // strictly above the footer.
        let marker = format!("↓ {more} more lines");
        let _ = buf.set_stringn(
            right_x,
            row,
            marker,
            usize::from(right_width),
            Ink::Muted.style(),
        );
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
                left_right.saturating_sub(x),
                1,
            ),
            buf,
            "",
        );
    }
    let mut below_y = footer
        .saturating_sub(u16::try_from(frame.below.len()).unwrap_or(u16::MAX))
        .saturating_sub(u16::from(frame.field.is_some()))
        .max(area.y.saturating_add(1));
    for line in &frame.below {
        if below_y >= footer {
            break;
        }
        buf.set_stringn(
            body_x,
            below_y,
            line,
            usize::from(left_width),
            Ink::Muted.style(),
        );
        below_y = below_y.saturating_add(1);
    }
    if let Some((text, caret)) = &frame.field
        && below_y < footer
    {
        field_in(
            text,
            *caret,
            Rect::new(body_x, below_y, left_width, 1),
            buf,
            "> ",
        );
    }
    if footer > area.y {
        draw_footer(
            buf,
            area,
            footer_parts
                .iter()
                .map(|(text, style)| (text.as_str(), *style)),
            TargetId::View(Spot::Esc),
            targets,
        );
    }
}

/// The column an inline field starts at: the row's text start (after the
/// gutter) plus the field's own column, never past the right edge.
fn inline_x(frame: &Frame, area: Rect, inline: &Inline) -> u16 {
    let gutter = if frame.list.is_gutter() { GUTTER } else { 0 };
    area.x
        .saturating_add(2)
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
