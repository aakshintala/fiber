//! The overlay frame every floating surface shares: the key map, the
//! quit question, the pickers and the completion panels (`docs/tui.md`,
//! "Look", "Overlays").
//!
//! The frame is a `surface` slab with a ▄ edge above and a ▀ edge below
//! and no border glyphs. Each row holding text opens with two blank
//! columns and ends with two blank columns, with no stripe, and one blank
//! row sits inside each edge. It is generic over its body, so each surface
//! builds its rows and the frame places, pads, bars and clips them.

use std::collections::VecDeque;

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use super::marks;
use crate::app::{App, NotedSurface, SpanRow, SurfaceId};
use crate::format::{cut, width as cells, wrap_joined};
use crate::mouse::{Target, TargetId};
use crate::rows::Join;
use crate::theme::Role;

pub(crate) mod footer;

/// The narrowest overlay, in columns.
const MIN_W: u16 = 40;
/// The widest overlay, in columns.
const MAX_W: u16 = 150;
/// The blank columns opening and closing every text row.
const PAD: u16 = 2;

/// One content row. Column 0 is the first text column, past the frame's
/// two blank columns.
pub(crate) struct Row {
    /// The row's text, styled without a background; the frame tints it.
    pub(crate) spans: Vec<Span<'static>>,
    /// Right-aligned at the content's right end, such as a tag, a count
    /// or a cost; may be empty. It keeps priority over the left text when
    /// the row is cut.
    pub(crate) right: Vec<Span<'static>>,
    /// Click targets as `[start, end)` content columns.
    pub(crate) targets: Vec<(u16, u16, TargetId)>,
    /// Whether the focused-choice bar covers the row.
    pub(crate) barred: bool,
}

/// What the frame draws: a title, a body and a footer with one blank row
/// between each two present sections.
pub(crate) struct Overlay {
    /// The title text and its right end (a ✕ or a count), drawn dim.
    pub(crate) title: Option<(String, Option<Span<'static>>)>,
    /// The click target on the title's ✕, if any.
    pub(crate) close: Option<TargetId>,
    /// The body rows.
    pub(crate) body: Vec<Row>,
    /// The footer: one row, or more when it wraps.
    pub(crate) footer: Option<Row>,
    /// The content width the rows wrap at before the overlay shrinks to
    /// what they need: 71 for a question, 55 for the workspace picker, 96
    /// for the model picker and the completion panels.
    pub(crate) prefer: u16,
}

/// Where the frame sits in its area.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    /// Centred across and down the area.
    Centre,
    /// Above the input box: the slab's ▀ edge on the row above `bottom`.
    /// The completion panels take it.
    Across {
        /// The input box's top-edge row.
        bottom: u16,
    },
    /// Under a view's top row: the slab's ▄ edge on `top`. The model
    /// picker takes it.
    Under {
        /// The first row below the header.
        top: u16,
    },
    /// Docked at the bottom, full width.
    Dock,
}

/// The overlay's width for `content` columns of text in `area` columns:
/// the content plus the four blank columns, kept between 40 and 150 and
/// never wider than the screen. Below 40 columns the overlay is the area
/// wide.
pub(crate) fn width(content: u16, prefer: u16, area: u16) -> u16 {
    (content
        .min(prefer.min(area.saturating_sub(4)))
        .saturating_add(4))
    .clamp(MIN_W, MAX_W)
    .min(area)
}

/// The width that fits body content and the footer on one row, within
/// the overlay limits and the screen.
pub(crate) fn fit_width(content: u16, prefer: u16, footer: Option<&Row>, area_w: u16) -> u16 {
    let body = width(content, prefer, area_w);
    footer.map_or(body, |footer| body.max(self::footer::width(footer, area_w)))
}

/// The text columns inside an overlay `width` wide.
pub(crate) fn inner(width: u16) -> u16 {
    width.saturating_sub(4)
}

/// The text columns inside the drawn `slab`, with the first text
/// column: what a drag maps through
/// (`docs/tui.md`, "Selection and copy").
pub(crate) fn inner_width(slab: Rect) -> (u16, u16) {
    (slab.x.saturating_add(PAD), inner(slab.width))
}

/// The question-class frame's wrap width in `area_w` columns: the
/// frame's four blank columns off, kept where wrapping stays readable
/// (67 content columns at the 71-column preference).
pub(crate) fn question_inner(area_w: u16) -> usize {
    usize::from(area_w.saturating_sub(4)).clamp(1, 67)
}

/// The question-class frame's body rows in `height` rows: two edges,
/// two pad rows, the title and its gap, and the footer and its gap,
/// leaving the rest, at least one row.
pub(crate) fn question_capacity(height: u16) -> usize {
    usize::from(height.saturating_sub(8)).max(1)
}

/// The overlay's full height in rows: two edges, two pad rows, the title
/// and its gap, the body, and the footer's gap and row. Later surfaces
/// budget their rows against it.
pub(crate) fn height(overlay: &Overlay) -> u16 {
    let mut rows: u16 = 4;
    if overlay.title.is_some() {
        rows = rows.saturating_add(1);
    }
    if overlay.title.is_some() && (!overlay.body.is_empty() || overlay.footer.is_some()) {
        rows = rows.saturating_add(1);
    }
    rows = rows.saturating_add(u16::try_from(overlay.body.len()).unwrap_or(u16::MAX));
    if overlay.footer.is_some() {
        if !overlay.body.is_empty() {
            rows = rows.saturating_add(1);
        }
        rows = rows.saturating_add(1);
    }
    rows
}

/// Converts wrapped plain text to overlay rows, preserving copy joins.
/// The first row gets `first_prefix`, the final row gets `last_suffix`,
/// and continuation rows retain spaces only when the wrap broke at one.
pub(crate) fn wrapped_text_rows(
    text: &str,
    width: usize,
    first_prefix: &str,
    last_suffix: &str,
) -> Vec<Row> {
    let wrapped = wrap_joined(text, width.max(1));
    let count = wrapped.len();
    wrapped
        .into_iter()
        .enumerate()
        .map(|(at, (line, join))| {
            let prefix = if at == 0 {
                first_prefix
            } else if join == Join::WrapSpace {
                " "
            } else {
                ""
            };
            let suffix = if at + 1 == count { last_suffix } else { "" };
            Row {
                spans: vec![Span::raw(format!("{prefix}{line}{suffix}"))],
                right: Vec::new(),
                targets: Vec::new(),
                barred: false,
            }
        })
        .collect()
}

/// Marks `row` as the focused choice. Later bodies bar their focused
/// row through it.
#[allow(
    dead_code,
    reason = "overlay tests use this test-only seam to mark a focused row"
)]
pub(crate) fn bar(mut row: Row) -> Row {
    row.barred = true;
    row
}

/// Choice rows for `choices`, each a key and its description: the keys in
/// one column as wide as the widest key, two spaces, then the description
/// dim, with a description that wraps hanging under its own start. Each
/// row starts with two columns of gutter; the focused choice has "› " in
/// its gutter, reads bold throughout, and its rows are barred.
pub(crate) fn choices(choices: &[(&str, &str)], focused: usize, inner: u16) -> Vec<Row> {
    let keys = choices.iter().map(|(key, _)| cells(key)).max().unwrap_or(0);
    let mut rows = Vec::new();
    for (at, (key, description)) in choices.iter().enumerate() {
        let barred = at == focused;
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let desc = if barred {
            bold
        } else {
            Style::new().add_modifier(Modifier::DIM)
        };
        let hang = 2 + keys + 2;
        let room = usize::from(inner).saturating_sub(hang).max(1);
        let mut wrapped = crate::format::wrap(description, room);
        if wrapped.is_empty() {
            wrapped.push(String::new());
        }
        for (line, text) in wrapped.iter().enumerate() {
            // Only the choice's first row carries "› ": wrapped rows
            // hang under their own start on blank gutters.
            let gutter = if barred && line == 0 { "› " } else { "  " };
            let mut spans = vec![Span::styled(gutter.to_owned(), bold)];
            if line == 0 {
                spans.push(Span::styled(
                    format!("{key}{}", " ".repeat(keys.saturating_sub(cells(key)))),
                    bold,
                ));
                spans.push(Span::styled("  ".to_owned(), bold));
            } else {
                spans.push(Span::styled(" ".repeat(keys.saturating_add(2)), bold));
            }
            spans.push(Span::styled(text.clone(), desc));
            rows.push(Row {
                spans,
                right: Vec::new(),
                targets: Vec::new(),
                barred,
            });
        }
    }
    rows
}

/// Builds the common centred question body: one dim line, the choice rows
/// with their click targets, and the footer.
pub(crate) fn choice_question(
    title: &str,
    body: String,
    close: TargetId,
    options: &[(&str, &str, TargetId)],
    footer: &str,
) -> Overlay {
    let labels: Vec<(&str, &str)> = options
        .iter()
        .map(|(key, label, _)| (*key, *label))
        .collect();
    let mut rows = vec![
        Row {
            spans: vec![Span::styled(body, Style::new().add_modifier(Modifier::DIM))],
            right: Vec::new(),
            targets: Vec::new(),
            barred: false,
        },
        Row {
            spans: Vec::new(),
            right: Vec::new(),
            targets: Vec::new(),
            barred: false,
        },
    ];
    rows.extend(choices(&labels, 0, 67));
    for (row, (_, _, target)) in rows.iter_mut().skip(2).zip(options) {
        row.targets.push((0, u16::MAX, *target));
    }
    Overlay {
        title: Some((title.to_owned(), Some(Span::raw("✕")))),
        close: Some(close),
        body: rows,
        footer: Some(hint(footer)),
        prefer: 71,
    }
}

/// A legend footer: each key bold and its label dim, joined by " · ".
pub(crate) fn legend(items: &[(&str, &str)]) -> Row {
    let mut spans = Vec::new();
    let mut targets = Vec::new();
    let mut column = 0usize;
    for (at, (key, label)) in items.iter().enumerate() {
        if at != 0 {
            spans.push(Span::styled(
                " · ".to_owned(),
                Style::new().add_modifier(Modifier::DIM),
            ));
            column = column.saturating_add(cells(" · "));
        }
        let start = column;
        spans.push(Span::styled(
            (*key).to_owned(),
            Style::new().add_modifier(Modifier::BOLD),
        ));
        column = column.saturating_add(cells(key));
        spans.push(Span::raw(" ".to_owned()));
        column = column.saturating_add(cells(" "));
        spans.push(Span::styled(
            (*label).to_owned(),
            Style::new().add_modifier(Modifier::DIM),
        ));
        column = column.saturating_add(cells(label));
        let esc_start = if *key == "Esc" {
            Some(start)
        } else {
            key.strip_suffix(", Esc")
                .filter(|prefix| !prefix.is_empty())
                .map(|prefix| {
                    start
                        .saturating_add(cells(prefix))
                        .saturating_add(cells(", "))
                })
        };
        if at + 1 == items.len()
            && let Some(esc_start) = esc_start
        {
            targets.push((
                u16::try_from(esc_start).unwrap_or(u16::MAX),
                u16::try_from(column).unwrap_or(u16::MAX),
                TargetId::View(crate::swapped::Spot::Esc),
            ));
        }
    }
    Row {
        spans,
        right: Vec::new(),
        targets,
        barred: false,
    }
}

/// One `head` + `tail` + `dot` paragraph's rows at `inner` columns:
/// the head in `head_style` (with `dot` closing it) and the tail in
/// `tail_style`, wrapped as one paragraph. Each source char carries
/// its segment's style in a queue: the wrap drops spaces and line
/// breaks, so the styles follow the chars, not offsets into the
/// combined text.
pub(crate) fn head_tail_rows(
    head: &str,
    head_style: Style,
    tail: &str,
    tail_style: Style,
    dot: &str,
    inner: usize,
) -> Vec<Row> {
    let combined = format!("{head}{tail}{dot}");
    let mut source: VecDeque<(char, bool)> = VecDeque::new();
    source.extend(head.chars().map(|ch| (ch, false)));
    source.extend(tail.chars().map(|ch| (ch, true)));
    source.extend(dot.chars().map(|ch| (ch, false)));
    let mut out = Vec::new();
    for (row, join) in wrap_joined(&combined, inner.max(1)) {
        // The wrap dropped one space or line break here; an empty
        // row's only source char is this separator.
        match join {
            Join::WrapSpace => {
                if matches!(source.front(), Some((' ', _))) {
                    source.pop_front();
                }
            }
            Join::Break => {
                if matches!(source.front(), Some(('\n', _))) {
                    source.pop_front();
                }
            }
            Join::Wrap => {}
        }
        let mut styled: Vec<(char, bool)> = Vec::new();
        for ch in row.chars() {
            // Skip anything else the wrap dropped, such as the spaces
            // before a row's first word, keeping each char with its
            // source's style.
            while matches!(source.front(), Some((next, _)) if *next != ch) {
                source.pop_front();
            }
            let tailed = source.pop_front().is_some_and(|(_, tailed)| tailed);
            styled.push((ch, tailed));
        }
        let mut spans = Vec::new();
        let mut run = String::new();
        let mut run_tail: Option<bool> = None;
        for (ch, tailed) in styled {
            if run_tail.is_none() {
                run_tail = Some(tailed);
            }
            if run_tail == Some(tailed) {
                run.push(ch);
            } else {
                spans.push(Span::styled(
                    std::mem::take(&mut run),
                    if run_tail == Some(true) {
                        tail_style
                    } else {
                        head_style
                    },
                ));
                run.push(ch);
                run_tail = Some(tailed);
            }
        }
        if let Some(tailed) = run_tail {
            spans.push(Span::styled(
                run,
                if tailed { tail_style } else { head_style },
            ));
        }
        out.push(Row {
            spans,
            right: Vec::new(),
            targets: Vec::new(),
            barred: false,
        });
    }
    out
}

/// One dim footer row.
pub(crate) fn hint(text: &str) -> Row {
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

/// The width of `spans` in columns.
fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|span| cells(&span.content)).sum()
}

/// `spans` cut to at most `max` columns, keeping each kept cell's style.
fn cut_spans(spans: &[Span<'static>], max: usize) -> Vec<Span<'static>> {
    let mut kept = Vec::new();
    let mut room = max;
    for span in spans {
        if room == 0 {
            break;
        }
        let text = cut(&span.content, room);
        room = room.saturating_sub(cells(&text));
        if !text.is_empty() {
            kept.push(Span::styled(text, span.style));
        }
    }
    kept
}

/// One drawn content line: its spans across the inner columns, its
/// targets, and whether the bar covers it.
struct Line {
    spans: Vec<Span<'static>>,
    right: Vec<Span<'static>>,
    targets: Vec<(u16, u16, TargetId)>,
    barred: bool,
}

/// The frame's stack of rows, top to bottom.
#[derive(Clone, Copy)]
enum Slot {
    EdgeTop,
    PadTop,
    Title,
    TitleGap,
    FixedBody(usize),
    Body(usize),
    FootGap,
    Footer(usize),
    PadBottom,
    EdgeBottom,
}

/// The footer's rows at the overlay's inner width.
fn footer_rows(footer: Option<&Row>, slab_width: u16) -> Vec<Row> {
    let Some(footer) = footer else {
        return Vec::new();
    };
    let inner_w = inner(slab_width);
    let mut rows = self::footer::rows(footer, inner_w);
    for &(start, end, id) in &footer.targets {
        if id != TargetId::View(crate::swapped::Spot::Esc) || start >= end || end - start > inner_w
        {
            continue;
        }
        let Some(label) = footer_target_text(footer, start, end) else {
            continue;
        };
        let label_width = usize::from(end - start);
        for row in &mut rows {
            let text: String = row.spans.iter().map(|span| span.content.as_ref()).collect();
            let Some(byte_start) = text.rfind(&label) else {
                continue;
            };
            let row_start = cells(&text[..byte_start]);
            let row_end = row_start.saturating_add(label_width);
            if row_end > usize::from(inner_w) {
                continue;
            }
            let target = (
                u16::try_from(row_start).unwrap_or(u16::MAX),
                u16::try_from(row_end).unwrap_or(u16::MAX),
                id,
            );
            if !row.targets.contains(&target) {
                row.targets.push(target);
            }
            break;
        }
    }
    rows
}

/// The text covered by a footer target, when its bounds are on cell edges.
fn footer_target_text(footer: &Row, start: u16, end: u16) -> Option<String> {
    let mut column = 0usize;
    let mut text = String::new();
    for ch in footer.spans.iter().flat_map(|span| span.content.chars()) {
        let next = column.saturating_add(cells(&ch.to_string()));
        if column >= usize::from(start) && next <= usize::from(end) {
            text.push(ch);
        } else if column < usize::from(end) && next > usize::from(start) {
            return None;
        }
        column = next;
    }
    (cells(&text) == usize::from(end - start)).then_some(text)
}

/// The laid-out slab, stack, fitted footer and visible overflow markers.
struct Layout {
    slab: Rect,
    placed: Vec<(Slot, u16)>,
    footer_rows: Vec<Row>,
    markers: Vec<Marker>,
}

/// A dim overflow indicator in a body row's trailing pad.
struct Marker {
    y: u16,
    symbol: char,
    barred: bool,
    right_offset: u16,
}

/// The overflow-only scroll labels; choices already use Up and Down to move.
fn scroll_legend(overlay: &Overlay) -> Row {
    let page_already_named = overlay.footer.as_ref().is_some_and(|footer| {
        let text: String = footer
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        text.contains("PgUp/PgDn page")
    });
    let choices = overlay.body.iter().any(|row| row.barred)
        || overlay
            .footer
            .as_ref()
            .is_some_and(|footer| !footer.targets.is_empty());
    let mut items = Vec::new();
    if !page_already_named {
        items.push(("PgUp/PgDn", "page"));
    }
    items.push(("wheel", "scroll"));
    if !choices {
        items.push(("↑↓", "scroll"));
    }
    legend(&items)
}

/// The slab and visible rows with one offset. Overflow is measured before
/// adding the scroll legend; the final window includes its fitted rows.
fn layout(
    overlay: &Overlay,
    area: Rect,
    place: Place,
    width_footer: Option<&Row>,
    top: usize,
    fixed_body: usize,
) -> Layout {
    if area.is_empty() {
        return Layout {
            slab: Rect::new(area.x, area.y, 0, 0),
            placed: Vec::new(),
            footer_rows: Vec::new(),
            markers: Vec::new(),
        };
    }
    let fixed_body = fixed_body
        .min(overlay.body.len())
        .min(usize::from(area.height).saturating_sub(usize::from(overlay.title.is_some())));
    let scrollable = overlay.body.len().saturating_sub(fixed_body);
    let base_width_footer = width_footer.or(overlay.footer.as_ref());
    let base_layout = layout_once(
        overlay,
        area,
        place,
        base_width_footer,
        overlay.footer.as_ref(),
        0,
        fixed_body,
    );
    let visible = base_layout
        .placed
        .iter()
        .filter(|(slot, _)| matches!(slot, Slot::Body(_)))
        .count();
    if visible >= scrollable {
        return layout_once(
            overlay,
            area,
            place,
            base_width_footer,
            overlay.footer.as_ref(),
            top,
            fixed_body,
        );
    }

    let scrolling = scroll_legend(overlay);
    let draw_footer = append_footer(overlay.footer.as_ref(), &scrolling);
    let measured_footer = width_footer.map(|footer| append_footer(Some(footer), &scrolling));
    let width_footer = measured_footer.as_ref().or(overlay.footer.as_ref());
    let mut layout = layout_once(
        overlay,
        area,
        place,
        width_footer,
        Some(&draw_footer),
        top,
        fixed_body,
    );
    let final_scroll_visible = layout
        .placed
        .iter()
        .filter(|(slot, _)| matches!(slot, Slot::Body(_)))
        .count();
    if final_scroll_visible == 0 && visible > 0 {
        // The overflow-only footer gives way rather than hiding the last
        // body row below the existing tiny-overlay floor.
        let mut layout = layout_once(
            overlay,
            area,
            place,
            base_width_footer,
            overlay.footer.as_ref(),
            top,
            fixed_body,
        );
        mark_overflow(&mut layout, overlay, fixed_body, top);
        return layout;
    }
    mark_overflow(&mut layout, overlay, fixed_body, top);
    layout
}

/// Marks the visible body's clipped ends in its trailing pad.
fn mark_overflow(layout: &mut Layout, overlay: &Overlay, fixed_body: usize, top: usize) {
    let body: Vec<(usize, u16, bool, bool)> = layout
        .placed
        .iter()
        .filter_map(|(slot, y)| match slot {
            Slot::FixedBody(at) => overlay.body.get(*at).map(|row| (*at, *y, row.barred, true)),
            Slot::Body(at) => overlay
                .body
                .get(*at)
                .map(|row| (*at, *y, row.barred, false)),
            Slot::EdgeTop
            | Slot::PadTop
            | Slot::Title
            | Slot::TitleGap
            | Slot::FootGap
            | Slot::Footer(_)
            | Slot::PadBottom
            | Slot::EdgeBottom => None,
        })
        .collect();
    let fixed: Vec<_> = body
        .iter()
        .filter(|(_, _, _, pinned)| *pinned)
        .map(|(at, y, barred, _)| (*at, *y, *barred))
        .collect();
    let scrolling: Vec<_> = body
        .iter()
        .filter(|(_, _, _, pinned)| !pinned)
        .map(|(at, y, barred, _)| (*at, *y, *barred))
        .collect();
    let fallback = fixed
        .last()
        .copied()
        .or_else(|| body.first().map(|(at, y, barred, _)| (*at, *y, *barred)));
    let above = scrolling
        .first()
        .copied()
        .filter(|(at, _, _)| *at > fixed_body)
        .or_else(|| (top > 0).then_some(fallback).flatten());
    let below = scrolling
        .last()
        .copied()
        .filter(|(at, _, _)| at.saturating_add(1) < overlay.body.len())
        .or_else(|| {
            (scrolling.is_empty() && overlay.body.len() > fixed_body)
                .then_some(fallback)
                .flatten()
        });
    if let (Some((_, up_y, barred)), Some((_, down_y, _))) = (above, below)
        && up_y == down_y
    {
        layout.markers.push(Marker {
            y: up_y,
            symbol: '↑',
            barred,
            right_offset: 2,
        });
        layout.markers.push(Marker {
            y: down_y,
            symbol: '↓',
            barred,
            right_offset: 1,
        });
    } else {
        if let Some((_, y, barred)) = above {
            layout.markers.push(Marker {
                y,
                symbol: '↑',
                barred,
                right_offset: 1,
            });
        }
        if let Some((_, y, barred)) = below {
            layout.markers.push(Marker {
                y,
                symbol: '↓',
                barred,
                right_offset: 1,
            });
        }
    }
}

/// Appends scroll labels while preserving the original footer measurement.
fn append_footer(footer: Option<&Row>, scrolling: &Row) -> Row {
    let mut spans = footer
        .map(|footer| footer.spans.clone())
        .unwrap_or_default();
    if !spans.is_empty() && !scrolling.spans.is_empty() {
        spans.push(Span::styled(
            " · ".to_owned(),
            Style::new().add_modifier(Modifier::DIM),
        ));
    }
    spans.extend(scrolling.spans.clone());
    Row {
        spans,
        right: footer
            .map(|footer| footer.right.clone())
            .unwrap_or_default(),
        targets: footer
            .map(|footer| footer.targets.clone())
            .unwrap_or_default(),
        barred: footer.is_some_and(|footer| footer.barred),
    }
}

/// One layout pass with a known footer and offset.
fn layout_once(
    overlay: &Overlay,
    area: Rect,
    place: Place,
    width_footer: Option<&Row>,
    footer: Option<&Row>,
    top: usize,
    fixed_body: usize,
) -> Layout {
    // The content's width is the widest row's, the left text and its
    // right end a column apart when both show.
    let row_width = |spans: &[Span<'static>], right: &[Span<'static>]| {
        let mut wide = spans_width(spans);
        if !right.is_empty() {
            wide = wide.saturating_add(spans_width(right).saturating_add(1));
        }
        u16::try_from(wide).unwrap_or(u16::MAX)
    };
    let mut content: u16 = 0;
    if let Some((title, right)) = overlay.title.as_ref() {
        let mut wide = u16::try_from(cells(title)).unwrap_or(u16::MAX);
        if let Some(right) = right {
            wide = wide.saturating_add(
                u16::try_from(cells(&right.content))
                    .unwrap_or(u16::MAX)
                    .saturating_add(1),
            );
        }
        content = content.max(wide);
    }
    for row in &overlay.body {
        content = content.max(row_width(&row.spans, &row.right));
    }
    let slab_w = match place {
        Place::Dock => area.width,
        Place::Centre | Place::Across { .. } | Place::Under { .. } => {
            fit_width(content, overlay.prefer, width_footer, area.width)
        }
    };
    let footer_rows = footer_rows(footer, slab_w);
    // The full stack, then chrome gives way until it fits: body rows,
    // the footer and its gap, the title's gap, the pad rows with the
    // bottom one first, and the top edge before the bottom one. The title
    // stays while the area holds a row, so heights 1 and 2 keep it with
    // no edges and the ▀ edge.
    let mut stack: Vec<Slot> = vec![Slot::EdgeTop, Slot::PadTop];
    if overlay.title.is_some() {
        stack.push(Slot::Title);
    }
    if overlay.title.is_some() && (!overlay.body.is_empty() || footer.is_some()) {
        stack.push(Slot::TitleGap);
    }
    for at in 0..fixed_body {
        stack.push(Slot::FixedBody(at));
    }
    for at in fixed_body..overlay.body.len() {
        stack.push(Slot::Body(at));
    }
    if !footer_rows.is_empty() {
        if !overlay.body.is_empty() {
            stack.push(Slot::FootGap);
        }
        stack.extend((0..footer_rows.len()).map(Slot::Footer));
    }
    stack.push(Slot::PadBottom);
    stack.push(Slot::EdgeBottom);
    let stack_height = |stack: &[Slot]| u16::try_from(stack.len()).unwrap_or(u16::MAX);
    // Keep as many body rows as the available height allows before
    // giving way to footer and frame chrome. The offset selects within
    // that actual window and is clamped after each layout (including a
    // resize).
    let keep = usize::from(overlay.title.is_none());
    let bodies = stack
        .iter()
        .filter(|slot| matches!(slot, Slot::Body(_)))
        .count();
    let drop = bodies.saturating_sub(keep).min(usize::from(
        stack_height(&stack).saturating_sub(area.height),
    ));
    let keep_bodies = bodies - drop;
    let start = fixed_body.saturating_add(top.min(bodies.saturating_sub(keep_bodies)));
    let end = start.saturating_add(keep_bodies);
    stack.retain(|slot| !matches!(slot, Slot::Body(at) if *at < start || *at >= end));
    if stack_height(&stack) > area.height {
        stack.retain(|slot| !matches!(slot, Slot::Footer(_) | Slot::FootGap));
    }
    if stack_height(&stack) > area.height {
        stack.retain(|slot| !matches!(slot, Slot::TitleGap));
    }
    if stack_height(&stack) > area.height {
        stack.retain(|slot| !matches!(slot, Slot::PadBottom));
    }
    if stack_height(&stack) > area.height {
        stack.retain(|slot| !matches!(slot, Slot::PadTop));
    }
    if stack_height(&stack) > area.height {
        stack.retain(|slot| !matches!(slot, Slot::EdgeTop));
    }
    if stack_height(&stack) > area.height {
        stack.retain(|slot| !matches!(slot, Slot::EdgeBottom));
    }
    let slab_h = stack_height(&stack);
    if slab_h == 0 {
        return Layout {
            slab: Rect::new(area.x, area.y, 0, 0),
            placed: Vec::new(),
            footer_rows,
            markers: Vec::new(),
        };
    }
    let (slab_x, slab_y) = match place {
        Place::Centre => (
            area.x.saturating_add(area.width.saturating_sub(slab_w) / 2),
            area.y
                .saturating_add(area.height.saturating_sub(slab_h) / 2),
        ),
        Place::Dock => (area.x, area.bottom().saturating_sub(slab_h)),
        Place::Across { bottom } => (
            area.x.saturating_add(area.width.saturating_sub(slab_w) / 2),
            bottom.min(area.bottom()).saturating_sub(slab_h).max(area.y),
        ),
        Place::Under { top } => (
            area.x.saturating_add(area.width.saturating_sub(slab_w) / 2),
            top.max(area.y)
                .min(area.bottom().saturating_sub(slab_h.min(area.height))),
        ),
    };
    let slab = Rect::new(slab_x, slab_y, slab_w, slab_h);
    let mut y = slab_y;
    let mut placed = Vec::with_capacity(stack.len());
    for slot in stack {
        placed.push((slot, y));
        y = y.saturating_add(1);
    }
    Layout {
        slab,
        placed,
        footer_rows,
        markers: Vec::new(),
    }
}

/// `spans` cut to `room` columns and joined: the drawn cells as text.
pub(crate) fn cut_text(spans: &[Span<'static>], room: usize) -> String {
    cut_spans(spans, room)
        .iter()
        .map(|span| span.content.clone())
        .collect()
}

/// A body row's drawn text at `room` inner columns: its left spans cut
/// to what fits past its right end, as the draw cuts them, with the
/// choice gutter and the focus mark left out. The `right` end follows
/// after the drawn gap, so a copy reads what the row shows
/// (`docs/tui.md`, "Selection and copy"). A gutter the cut removed
/// stays removed: the text never exceeds what fits.
pub(crate) fn body_text(row: &Row, room: usize) -> String {
    let right_w = spans_width(&row.right);
    let right = cut_spans(&row.right, room.min(right_w));
    let left = cut_spans(&row.spans, room.saturating_sub(spans_width(&right)));
    // The choice rows open with their gutter: `› ` on the focused
    // choice, two blanks elsewhere (`docs/tui.md`, "Selection and
    // copy": the focus gutter and mark never copy). A continuation
    // row's padding goes with it. Any other row keeps its cells.
    let mut left = left;
    if left
        .first()
        .is_some_and(|span| span.content == "› " || span.content == "  ")
    {
        left.remove(0);
        if left.first().is_some_and(|span| {
            !span.content.is_empty() && span.content.chars().all(|ch| ch == ' ')
        }) {
            left.remove(0);
        }
    }
    let mut text: String = left.iter().map(|span| span.content.clone()).collect();
    if !right.is_empty() {
        let gap = room
            .saturating_sub(cells(&text))
            .saturating_sub(spans_width(&right));
        text.push_str(&" ".repeat(gap));
        text.extend(right.iter().map(|span| span.content.clone()));
    }
    text
}

/// Notes an overlay's kept body rows with their copy text and paints
/// the selection over them: each row's drawn cells with the choice
/// gutter left out, titles, key-hint footers and blank gaps never
/// copied (`docs/tui.md`, "Selection and copy"). `joins` runs parallel
/// to the frame's body, saying how each row's text follows the row
/// before it.
pub(crate) fn note_overlay(
    app: &App,
    buf: &mut Buffer,
    slab: Rect,
    framed: &Overlay,
    area: Rect,
    place: Place,
    joins: &[Join],
) {
    note_overlay_from(app, buf, slab, framed, area, place, 0, joins);
}

/// Notes the body rows drawn at the same `top` offset as the frame.
#[allow(
    clippy::too_many_arguments,
    reason = "keeps body selection mapping on the draw's area, place and offset"
)]
pub(crate) fn note_overlay_from(
    app: &App,
    buf: &mut Buffer,
    slab: Rect,
    framed: &Overlay,
    area: Rect,
    place: Place,
    top: usize,
    joins: &[Join],
) {
    note_overlay_from_fixed_body(app, buf, slab, framed, area, place, top, 0, joins);
}

/// Notes the body rows drawn after keeping `fixed_body` rows at the top.
#[allow(
    clippy::too_many_arguments,
    reason = "keeps body selection mapping on the draw's area, place and offset"
)]
pub(crate) fn note_overlay_from_fixed_body(
    app: &App,
    buf: &mut Buffer,
    slab: Rect,
    framed: &Overlay,
    area: Rect,
    place: Place,
    top: usize,
    fixed_body: usize,
    joins: &[Join],
) {
    if slab.is_empty() {
        return;
    }
    let (text_x, inner) = inner_width(slab);
    let (_, placed) = body_rows_from_fixed_body(framed, area, place, top, fixed_body);
    let mut noted = Vec::with_capacity(placed.len());
    for (y, at) in placed {
        let (Some(row), Some(join)) = (framed.body.get(at), joins.get(at)) else {
            continue;
        };
        if row.spans.is_empty() {
            continue;
        }
        let text = body_text(row, usize::from(inner));
        // The copy drops the choice gutter, so the noted text starts
        // past it (`docs/tui.md`, "Selection and copy").
        let mut x = text_x;
        if row
            .spans
            .first()
            .is_some_and(|span| span.content == "› " || span.content == "  ")
        {
            x = x.saturating_add(PAD);
        }
        noted.push(SpanRow {
            y,
            x,
            end: slab.x.saturating_add(slab.width),
            text,
            join: *join,
        });
    }
    app.note_surface(NotedSurface {
        surface: SurfaceId::Overlay,
        rows: noted,
    });
    marks::paint_selection(app, buf, SurfaceId::Overlay, slab);
}

/// The slab an overlay takes and its drawn body rows' screen rows with
/// their body indices: what a drag maps through
/// (`docs/tui.md`, "Selection and copy"). The draw keeps the same rows.
pub(crate) fn body_rows(overlay: &Overlay, area: Rect, place: Place) -> (Rect, Vec<(u16, usize)>) {
    body_rows_with_width_footer(overlay, area, place, None)
}

/// The slab and body rows at `top`, with the same offset as the draw.
pub(crate) fn body_rows_from(
    overlay: &Overlay,
    area: Rect,
    place: Place,
    top: usize,
) -> (Rect, Vec<(u16, usize)>) {
    if top == 0 {
        body_rows(overlay, area, place)
    } else {
        body_rows_with_width_footer_from(overlay, area, place, None, top)
    }
}

/// The slab and body rows at `top`, with `fixed_body` rows held at the top.
pub(crate) fn body_rows_from_fixed_body(
    overlay: &Overlay,
    area: Rect,
    place: Place,
    top: usize,
    fixed_body: usize,
) -> (Rect, Vec<(u16, usize)>) {
    let layout = layout(overlay, area, place, None, top, fixed_body);
    let rows = layout
        .placed
        .into_iter()
        .filter_map(|(slot, y)| match slot {
            Slot::FixedBody(at) | Slot::Body(at) => overlay.body.get(at).map(|_| (y, at)),
            Slot::EdgeTop
            | Slot::PadTop
            | Slot::Title
            | Slot::TitleGap
            | Slot::FootGap
            | Slot::Footer(_)
            | Slot::PadBottom
            | Slot::EdgeBottom => None,
        })
        .collect();
    (layout.slab, rows)
}

/// Moves a frame offset by `rows`, clamped to the actual body window.
pub(crate) fn scroll_top_by(
    overlay: &Overlay,
    area: Rect,
    place: Place,
    top: usize,
    rows: usize,
    down: bool,
) -> usize {
    let visible = body_rows_from(overlay, area, place, 0).1.len();
    let max = overlay.body.len().saturating_sub(visible);
    let top = top.min(max);
    if down {
        top.saturating_add(rows).min(max)
    } else {
        top.saturating_sub(rows)
    }
}

/// Moves a frame offset by one displayed body page.
pub(crate) fn scroll_top_page(
    overlay: &Overlay,
    area: Rect,
    place: Place,
    top: usize,
    down: bool,
) -> usize {
    let page = body_rows_from(overlay, area, place, 0).1.len();
    scroll_top_by(overlay, area, place, top, page, down)
}

/// The slab and body rows when a footer sizes the slab without being drawn.
pub(crate) fn body_rows_with_width_footer(
    overlay: &Overlay,
    area: Rect,
    place: Place,
    width_footer: Option<&Row>,
) -> (Rect, Vec<(u16, usize)>) {
    body_rows_with_width_footer_from(overlay, area, place, width_footer, 0)
}

/// The width-footer layout and body rows at `top`, matching the draw.
pub(crate) fn body_rows_with_width_footer_from(
    overlay: &Overlay,
    area: Rect,
    place: Place,
    width_footer: Option<&Row>,
    top: usize,
) -> (Rect, Vec<(u16, usize)>) {
    let layout = layout(overlay, area, place, width_footer, top, 0);
    let mut rows = Vec::new();
    for (slot, y) in layout.placed {
        if let Slot::Body(at) = slot
            && overlay.body.get(at).is_some()
        {
            rows.push((y, at));
        }
    }
    (layout.slab, rows)
}

/// Draws `overlay` in `area` of `buf` at `place`: the slab tint and both
/// edge rows, the padded title, body and footer, and no cell outside the
/// slab. Every position is relative to `area`, never to the buffer's
/// origin. Returns the slab rect clipped to `area`, which may be empty.
pub(crate) fn draw(
    buf: &mut Buffer,
    area: Rect,
    overlay: &Overlay,
    place: Place,
    targets: &mut Vec<Target>,
) -> Rect {
    draw_with_width_footer(buf, area, overlay, place, None, targets)
}

/// Draws `overlay` at `top`, with its title, fitted footer and visible body rows.
pub(crate) fn draw_from(
    buf: &mut Buffer,
    area: Rect,
    overlay: &Overlay,
    place: Place,
    top: usize,
    targets: &mut Vec<Target>,
) -> Rect {
    draw_with_width_footer_from(buf, area, overlay, place, None, top, targets)
}

/// Draws an overlay whose footer sizes the slab but is not drawn.
pub(crate) fn draw_with_width_footer(
    buf: &mut Buffer,
    area: Rect,
    overlay: &Overlay,
    place: Place,
    width_footer: Option<&Row>,
    targets: &mut Vec<Target>,
) -> Rect {
    draw_with_width_footer_from(buf, area, overlay, place, width_footer, 0, targets)
}

/// Draws an overlay with a width-measuring footer and one shared body offset.
pub(crate) fn draw_with_width_footer_from(
    buf: &mut Buffer,
    area: Rect,
    overlay: &Overlay,
    place: Place,
    width_footer: Option<&Row>,
    top: usize,
    targets: &mut Vec<Target>,
) -> Rect {
    draw_with_fixed_body_from(buf, area, overlay, place, width_footer, top, 0, targets)
}

/// Draws an overlay with `fixed_body` rows before the shared scroll window.
pub(crate) fn draw_from_fixed_body(
    buf: &mut Buffer,
    area: Rect,
    overlay: &Overlay,
    place: Place,
    top: usize,
    fixed_body: usize,
    targets: &mut Vec<Target>,
) -> Rect {
    draw_with_fixed_body_from(buf, area, overlay, place, None, top, fixed_body, targets)
}

#[allow(
    clippy::too_many_arguments,
    reason = "keeps the fixed-body layout inputs aligned with the draw"
)]
fn draw_with_fixed_body_from(
    buf: &mut Buffer,
    area: Rect,
    overlay: &Overlay,
    place: Place,
    width_footer: Option<&Row>,
    top: usize,
    fixed_body: usize,
    targets: &mut Vec<Target>,
) -> Rect {
    // The slab and its kept rows come from the shared layout, so the
    // selection notes the rows the frame draws.
    let layout = layout(overlay, area, place, width_footer, top, fixed_body);
    let slab = layout.slab;
    if slab.is_empty() {
        return Rect::new(area.x, area.y, 0, 0);
    }
    let placed = &layout.placed;
    let stack: Vec<Slot> = placed.iter().map(|(slot, _)| *slot).collect();
    let (slab_x, slab_y, slab_w) = (slab.x, slab.y, slab.width);
    let inner_w = inner(slab_w);
    let footer_rows = &layout.footer_rows;
    // The tint covers the slab's text rows, with only the edges the
    // height stack kept: a trimmed edge row would draw above or below
    // the slab, outside the area.
    let edged =
        |slot: Option<&Slot>| u16::from(matches!(slot, Some(Slot::EdgeTop | Slot::EdgeBottom)));
    let text_top = slab_y.saturating_add(edged(stack.first()));
    let text_bottom = slab.bottom().saturating_sub(edged(stack.last()));
    let edges = crate::surface::Edges {
        top: matches!(stack.first(), Some(Slot::EdgeTop)),
        bottom: matches!(stack.last(), Some(Slot::EdgeBottom)),
    };
    // Without colour the frame is a thin box: the interior paints with
    // no tint, and ┌─┐, │ and └─┘ draw dim after it, so the title, the
    // body, the padding and the barred rows keep their cells
    // (`docs/tui.md`, "Look").
    let boxed = crate::surface::box_fit(slab_w);
    if text_bottom > text_top {
        let text = Rect::new(slab_x, text_top, slab_w, text_bottom - text_top);
        if boxed {
            let blank = text.intersection(area).intersection(buf.area);
            for y in blank.top()..blank.bottom() {
                for x in blank.left()..blank.right() {
                    buf[(x, y)].set_symbol(" ");
                }
            }
        } else {
            crate::surface::draw_slab(buf, text, Role::Surface, None, edges);
            // The tint keeps the symbols underneath: blank the interior so
            // the screen behind cannot bleed through the pad and gap rows.
            // The content rows repaint over it below.
            let blank = text.intersection(area).intersection(buf.area);
            for y in blank.top()..blank.bottom() {
                for x in blank.left()..blank.right() {
                    buf[(x, y)].set_symbol(" ");
                }
            }
        }
    }
    for (slot, row_y) in placed {
        let row_y = *row_y;
        let line = match slot {
            Slot::Title => overlay
                .title
                .as_ref()
                .map(|(title, right)| title_line(title, right.as_ref(), inner_w)),
            Slot::FixedBody(at) | Slot::Body(at) => overlay.body.get(*at).map(|row| Line {
                spans: row.spans.clone(),
                right: row.right.clone(),
                targets: row.targets.clone(),
                barred: row.barred,
            }),
            Slot::Footer(at) => footer_rows.get(*at).map(|row| Line {
                spans: row.spans.clone(),
                right: row.right.clone(),
                targets: row.targets.clone(),
                barred: row.barred,
            }),
            Slot::EdgeTop
            | Slot::EdgeBottom
            | Slot::PadTop
            | Slot::PadBottom
            | Slot::TitleGap
            | Slot::FootGap => None,
        };
        let Some(line) = line else { continue };
        draw_line(buf, &slab, area, row_y, &line, inner_w);
        if let Some(close) = overlay.close
            && matches!(slot, Slot::Title)
        {
            let cross = Rect::new(slab.right().saturating_sub(3), row_y, 1, 1);
            let cross = cross.intersection(slab).intersection(area);
            if !cross.is_empty() {
                targets.push(Target {
                    id: close,
                    rect: cross,
                });
            }
        }
        for (start, end, id) in &line.targets {
            let from = (*start).min(inner_w);
            let to = (*end).min(inner_w);
            if from >= to {
                continue;
            }
            let rect = Rect::new(
                slab_x.saturating_add(PAD).saturating_add(from),
                row_y,
                to - from,
                1,
            );
            let rect = rect.intersection(slab).intersection(area);
            if !rect.is_empty() {
                targets.push(Target { id: *id, rect });
            }
        }
    }
    // Without colour the box draws after the interior: ┌─┐ and └─┘ on
    // the kept edge rows and │ on the slab's columns, dim. The content
    // keeps its cells; only the outermost pad column takes the sides.
    if boxed && text_bottom > text_top {
        crate::surface::draw_box(
            buf,
            area,
            Rect::new(slab_x, text_top, slab_w, text_bottom - text_top),
            edges,
        );
    }
    // The marker occupies the trailing pad rather than body text, so the
    // row's text, copy span and click targets keep their original columns.
    for marker in &layout.markers {
        let x = slab.right().saturating_sub(marker.right_offset);
        if area.contains(Position::new(x, marker.y))
            && buf.area.contains(Position::new(x, marker.y))
        {
            let mut style = Style::new()
                .bg(if marker.barred {
                    Role::Accent.color()
                } else {
                    Role::Surface.color()
                })
                .add_modifier(Modifier::DIM);
            if marker.barred {
                style = style.fg(crate::look::BAR_TEXT).add_modifier(Modifier::BOLD);
            }
            let symbol = marker.symbol.to_string();
            buf[(x, marker.y)].set_symbol(&symbol).set_style(style);
        }
    }
    slab.intersection(area)
}

/// The title's content line: bold in `accent` with its right end dim.
fn title_line(title: &str, right: Option<&Span<'static>>, inner_w: u16) -> Line {
    Line {
        spans: vec![Span::styled(
            cut(title, usize::from(inner_w)),
            Style::new()
                .fg(Role::Accent.color())
                .add_modifier(Modifier::BOLD),
        )],
        right: right
            .map(|span| {
                vec![Span::styled(
                    span.content.clone(),
                    span.style.patch(Style::new().add_modifier(Modifier::DIM)),
                )]
            })
            .unwrap_or_default(),
        targets: Vec::new(),
        barred: false,
    }
}

/// Draws one content `line` on `row_y`: its text on the bar or the surface
/// tint, padded with two blank columns on each side.
fn draw_line(buf: &mut Buffer, slab: &Rect, area: Rect, row_y: u16, line: &Line, inner_w: u16) {
    let tint = if line.barred {
        Role::Accent
    } else {
        Role::Surface
    };
    // The frame tints the row, but a span naming its own background
    // keeps it: the key map's chosen tab draws dark on white. The bar
    // covers the whole row in `accent` with black text whatever the row
    // names.
    let paint = |mut span: Span<'static>| {
        if line.barred {
            span.style = span.style.patch(
                Style::new()
                    .bg(tint.color())
                    .fg(crate::look::BAR_TEXT)
                    .add_modifier(Modifier::BOLD),
            );
        } else if span.style.bg.is_none() {
            span.style = span.style.patch(Style::new().bg(tint.color()));
        }
        span
    };
    let room = usize::from(inner_w);
    let right_w = spans_width(&line.right);
    // Cutting text that already fits keeps it, so one branch cuts
    // both ends whether or not they overflow: at an exact fit it
    // keeps both, agreeing with the old fit branch.
    let right = cut_spans(&line.right, room.min(right_w));
    let left = cut_spans(&line.spans, room.saturating_sub(spans_width(&right)));
    let mut cells: Vec<Span<'static>> = vec![paint(Span::raw("  ".to_owned()))];
    for span in left {
        cells.push(paint(span));
    }
    let gap = room
        .saturating_sub(spans_width(&cells).saturating_sub(usize::from(PAD)))
        .saturating_sub(spans_width(&right));
    for _ in 0..gap {
        cells.push(paint(Span::raw(" ".to_owned())));
    }
    for span in right {
        cells.push(paint(span));
    }
    let trailing = usize::from(slab.width).saturating_sub(spans_width(&cells));
    for _ in 0..trailing {
        cells.push(paint(Span::raw(" ".to_owned())));
    }
    let line = ratatui::text::Line::from(cells);
    let at = slab.x.max(area.x);
    let keep = slab.right().min(area.right()).saturating_sub(at);
    buf.set_line(at, row_y, &line, keep);
}

#[cfg(test)]
#[path = "overlay_tests.rs"]
mod tests;
