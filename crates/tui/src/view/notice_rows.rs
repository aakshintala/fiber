//! The notice rows above the working line (`docs/tui.md`, "Notices").
//!
//! One row per notice, oldest first, then one "+N more" row for the
//! rest. Each notice row carries its registry code, and ✕ on its last
//! cell dismisses it. The rows are untinted.

use std::ops::Range;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::overlay::{self, Place, Row};
use crate::app::App;
use crate::app::NoticeLine;
use crate::ext::Bound;
use crate::format;
use crate::mouse::{Target, TargetId};
use crate::text::to_u16;
use crate::theme::{Role, style};

/// The overlay's preferred content width (`docs/tui.md`, "Overlays").
const PREFER: u16 = 71;

/// The seam `app`'s frame draws extension slots through: home binds the
/// home page with no session, so Lua reads nil; the conversation binds
/// its open page, so entries drop with it.
pub(crate) fn frame_bound(app: &App) -> Bound {
    match app.session() {
        Some(session) => {
            let pages = app.pages();
            let index = pages.page_count().saturating_sub(1);
            pages.ext.bind(
                crate::ext::cache::PageKey {
                    session: session.clone(),
                    index,
                },
                crate::ext::SessionCtx {
                    session_id: Some(session.clone()),
                    halves: pages.halves_for(session),
                },
            )
        }
        None => app.pages().ext.bind(
            crate::ext::cache::PageKey::home(),
            crate::ext::SessionCtx {
                session_id: None,
                halves: None,
            },
        ),
    }
}

/// Draws the notice rows bottom-up from `bottom`, moving it up past
/// them: at most the rows above `area.y`, the lowest rows kept, so rows
/// past the top are dropped from the top. Nothing at width zero.
pub(super) fn draw(
    app: &App,
    area: Rect,
    buf: &mut Buffer,
    bottom: &mut u16,
    targets: &mut Vec<Target>,
) {
    let width = usize::from(area.width);
    if width == 0 {
        return;
    }
    let hidden = app.hides_hooks_notice();
    let lines = app
        .notices
        .visible_lines(|code, text| !hidden || !App::is_missing_hooks_refusal(code, text));
    let room = bottom.saturating_sub(area.y) as usize;
    let skip = lines.len().saturating_sub(room);
    let mut noted: Vec<crate::app::SpanRow> = Vec::new();
    for line in lines.iter().skip(skip).rev() {
        match line {
            NoticeLine::Notice { id, code, text } => {
                let Some(row) = bottom.checked_sub(1).filter(|row| *row >= area.y) else {
                    break;
                };
                let (drawn, copied) = notice_row_and_copy(code, text, width);
                buf.set_line(area.x, row, &drawn, area.width);
                noted.push(crate::app::SpanRow {
                    y: row,
                    x: area.x,
                    end: area.x.saturating_add(area.width),
                    text: copied,
                    join: crate::rows::Join::Break,
                });
                targets.push(Target {
                    id: TargetId::Notice(*id),
                    rect: Rect::new(area.x, row, area.width, 1),
                });
                targets.push(Target {
                    id: TargetId::DismissNotice(*id),
                    rect: Rect::new(area.right().saturating_sub(1), row, 1, 1),
                });
                *bottom = row;
            }
            NoticeLine::More(n) => {
                let Some(row) = bottom.checked_sub(1).filter(|row| *row >= area.y) else {
                    break;
                };
                let text = format!("  +{n} more");
                let kept = format::width(&text).min(width);
                buf.set_stringn(
                    area.x,
                    row,
                    &text,
                    kept,
                    Style::default().add_modifier(Modifier::DIM),
                );
                targets.push(Target {
                    id: TargetId::MoreNotices,
                    rect: Rect::new(area.x, row, to_u16(kept), 1),
                });
                noted.push(crate::app::SpanRow {
                    y: row,
                    x: area.x,
                    end: area.x.saturating_add(area.width),
                    text: crate::format::cut(&text, kept),
                    join: crate::rows::Join::Break,
                });
                *bottom = row;
            }
        }
    }
    // Bottom-up drew newest first: reading order is oldest first.
    noted.reverse();
    app.note_surface(crate::app::NotedSurface {
        surface: crate::app::SurfaceId::Notices,
        rows: noted,
    });
    super::marks::paint_selection(app, buf, crate::app::SurfaceId::Notices, area);
}

/// The area in which the notice overlay's body is laid out.
pub(crate) fn overlay_area(app: &App) -> Rect {
    let (width, height) = app.screen_size();
    let screen = Rect::new(0, 0, width, height);
    if app.on_home() && app.swapped_view_open() {
        return screen;
    }
    if let Some(home) = app.home_screen() {
        return super::home::notice_rows_area(app, &home, screen);
    }
    super::placement(app)
        .map(|layout| layout.conversation(app))
        .unwrap_or(screen)
}

/// The notice overlay's full frame and copy joins at `area`.
fn framed(app: &App, area: Rect) -> Option<(overlay::Overlay, Vec<crate::rows::Join>)> {
    let entries = app.notices.overlay_entries()?;
    // The text wraps at the preferred width first and the overlay
    // shrinks to what the wrapped content needs (`docs/tui.md`,
    // "Overlays").
    let room = usize::from(PREFER.saturating_sub(crate::text::to_u16(crate::swapped::FRAME_INSET)))
        .min(usize::from(area.width.saturating_sub(crate::text::to_u16(
            crate::swapped::FRAME_INSET,
        ))))
        .max(1);
    let mut body: Vec<Row> = Vec::new();
    let mut joins: Vec<crate::rows::Join> = Vec::new();
    let title = if entries.all {
        if entries.entries.is_empty() {
            return None;
        }
        for (at, (code, text)) in entries.entries.iter().enumerate() {
            if at > 0 {
                body.push(blank_row());
                joins.push(crate::rows::Join::Break);
            }
            for (row, join) in paragraph(code.name(), text, room) {
                body.push(row);
                joins.push(join);
            }
        }
        "Notices".to_owned()
    } else {
        let (code, text) = entries.entries.first()?;
        for (row, join) in text_rows(text, room) {
            body.push(row);
            joins.push(join);
        }
        if code.name() == crate::app::STATUS {
            "Notice".to_owned()
        } else {
            format!("Notice · {}", code.name())
        }
    };
    Some((
        overlay::Overlay {
            title: Some((title, Some(Span::raw("✕")))),
            close: Some(TargetId::CloseOverlay),
            body,
            footer: Some(overlay::legend(&[("Esc", "closes")])),
            prefer: PREFER,
        },
        joins,
    ))
}

/// The next notice-body offset for a row step or one displayed page.
pub(crate) fn scroll_top(
    app: &App,
    area: Rect,
    top: usize,
    rows: Option<usize>,
    down: bool,
) -> usize {
    let Some((framed, _)) = framed(app, area) else {
        return top;
    };
    match rows {
        Some(rows) => overlay::scroll_top_by(&framed, area, Place::Centre, top, rows, down),
        None => overlay::scroll_top_page(&framed, area, Place::Centre, top, down),
    }
}

/// Draws the notice overlay over `area` in the shared frame, hiding the
/// conversation's targets as before.
pub(super) fn overlay(app: &App, area: Rect, buf: &mut Buffer, targets: &mut Vec<Target>) -> Rect {
    let Some((framed, joins)) = framed(app, area) else {
        return Rect::default();
    };
    targets.retain(|target| {
        !matches!(
            target.id,
            TargetId::Line(_)
                | TargetId::Link { .. }
                | TargetId::FindResult(_)
                | TargetId::NewBelow
                | TargetId::Turn(_)
                | TargetId::Offer(_)
                | TargetId::Extension(_)
        )
    });
    let top = app.notice_overlay_top();
    let slab = overlay::draw_from(buf, area, &framed, Place::Centre, top, targets);
    // Titles, the key-hint legend and blank gaps never copy.
    overlay::note_overlay_from(app, buf, slab, &framed, area, Place::Centre, top, &joins);
    slab
}

/// One blank body row.
fn blank_row() -> Row {
    Row::of(Vec::new())
}

/// One notice as `code · text` rows at most `room` columns wide: the
/// code and its separator dim, the text in the normal colour, wrapped
/// flush left. Each row carries its join, so the copy reads unwrapped.
fn paragraph(code: &str, text: &str, room: usize) -> Vec<(Row, crate::rows::Join)> {
    let dim = Style::new().add_modifier(Modifier::DIM);
    let head = if code == crate::app::STATUS {
        String::new()
    } else {
        format!("{code} · ")
    };
    wrap_joined_runs(&[(head, dim), (text.to_owned(), Style::new())], room)
        .into_iter()
        .map(|(spans, join)| {
            (
                Row {
                    spans,
                    right: Vec::new(),
                    targets: Vec::new(),
                    barred: false,
                },
                join,
            )
        })
        .collect()
}

/// One notice's whole text as plain rows at most `room` columns wide,
/// each with its join.
fn text_rows(text: &str, room: usize) -> Vec<(Row, crate::rows::Join)> {
    wrap_joined_runs(&[(text.to_owned(), Style::new())], room)
        .into_iter()
        .map(|(spans, join)| {
            (
                Row {
                    spans,
                    right: Vec::new(),
                    targets: Vec::new(),
                    barred: false,
                },
                join,
            )
        })
        .collect()
}

/// Wraps styled `runs` at word boundaries into rows at most `room`
/// columns wide, keeping each piece's style across its wrapped rows: a
/// dim code stays dim, the text after it stays plain. Runs join with
/// nothing: a space reads only where the source holds one, so a marked
/// hit split across runs stays one word. A word wider than a row breaks
/// where it reaches the edge; a newline starts a row, as
/// `format::wrap` does; consecutive spaces read as one.
pub(super) fn wrap_runs(runs: &[(String, Style)], room: usize) -> Vec<Vec<Span<'static>>> {
    wrap_joined_runs(runs, room)
        .into_iter()
        .map(|(spans, _)| spans)
        .collect()
}

/// `wrap_runs` with each row's join: how its text follows the row
/// before it, a new line, a word broken at the edge, or the one space
/// the wrap dropped (`docs/tui.md`, "Selection and copy"). The copy
/// joins wrapped rows by these, so the text reads unwrapped.
fn wrap_joined_runs(
    runs: &[(String, Style)],
    room: usize,
) -> Vec<(Vec<Span<'static>>, crate::rows::Join)> {
    use crate::rows::Join;
    let room = room.max(1);
    let mut rows: Vec<(Vec<Span<'static>>, Join)> = vec![(Vec::new(), Join::Break)];
    let mut taken = 0usize;
    // Pushes `word` (holding no space) in `style`, with a space before
    // it when the source holds one, breaking a word wider than a row
    // where it reaches the edge.
    let push_word = |word: &str,
                     style: Style,
                     space_before: bool,
                     rows: &mut Vec<(Vec<Span<'static>>, Join)>,
                     taken: &mut usize| {
        if word.is_empty() {
            return;
        }
        let mut rest = word;
        let mut leading = space_before;
        while !rest.is_empty() {
            let wide = format::width(rest);
            let gap = usize::from(leading);
            if *taken + gap + wide <= room {
                let Some((row, _)) = rows.last_mut() else {
                    return;
                };
                if leading {
                    row.push(Span::styled(" ".to_owned(), style));
                }
                row.push(Span::styled(rest.to_owned(), style));
                *taken += gap + wide;
                return;
            }
            if *taken > 0 {
                // The wrap drops the space before the word: the join
                // remembers it, so the copy reads the space back.
                let join = if leading { Join::WrapSpace } else { Join::Wrap };
                rows.push((Vec::new(), join));
                *taken = 0;
            }
            // At the row's start a word that fits takes the whole rest,
            // and a wider one breaks at the edge.
            let mut chunk = format::cut(rest, room);
            if chunk.is_empty() {
                // A single grapheme wider than the row still moves:
                // the frame cuts the overflow.
                let Some(first) = rest.chars().next() else {
                    return;
                };
                chunk.push(first);
            }
            let Some((row, _)) = rows.last_mut() else {
                return;
            };
            row.push(Span::styled(chunk.clone(), style));
            rest = &rest[chunk.len()..];
            if rest.is_empty() {
                *taken += format::width(&chunk);
            } else {
                rows.push((Vec::new(), Join::Wrap));
            }
            leading = false;
        }
    };
    // Whether the run before ended its text with a space, so a run
    // starting without one still follows it.
    let mut prev_ended_with_space = false;
    // Whether any word has been pushed: the paragraph's own leading
    // spaces drop, as a wrap does.
    let mut started = false;
    for (text, style) in runs {
        for (line_no, line) in text.split('\n').enumerate() {
            if line_no > 0 {
                rows.push((Vec::new(), Join::Break));
                taken = 0;
            }
            for (word_no, word) in line.split(' ').enumerate() {
                let space_before = if word_no > 0 {
                    true
                } else if line_no == 0 {
                    (line.starts_with(' ') || prev_ended_with_space) && started
                } else {
                    false
                };
                if !word.is_empty() {
                    started = true;
                }
                push_word(word, *style, space_before, &mut rows, &mut taken);
            }
        }
        prev_ended_with_space = text.ends_with(' ');
    }
    rows
}

/// Whether this built-in notice's plain text omits its warning prefix.
fn plain_message(code: &contract::ErrorCode, text: &str) -> bool {
    code.name() == crate::app::STATUS
        || matches!(
            code,
            contract::ErrorCode::Workspace | contract::ErrorCode::StaleRequest
        )
        || (matches!(code, contract::ErrorCode::IoFailed)
            && (text == crate::editor::NO_EDITOR || text == crate::paste_image::NO_CLIPBOARD))
}

/// An ordinary notice's row `width` cells: "  ⚠ " and `code` in
/// `attention`, " · " and the message dim, its paths shortened and then its
/// end cut with one "…" so the text ends before the closing blank, and "✕"
/// dim in the last column. A
/// documented plain-message notice omits the warning, code and separator.
/// A newline in the message draws as a space.
#[cfg(test)]
fn notice_row(code: &str, text: &str, width: usize) -> Line<'static> {
    let code = contract::ErrorCode::from_name(code);
    notice_row_and_copy(&code, text, width).0
}

/// `message` with its paths cut until `excess` columns are gone, longest
/// path first (`docs/tui.md`, "Notices"). Every path gives up parents, from
/// the left, before any gives up part of its last component, which is then
/// cut at its end down to "…". The result can still be too wide. Also
/// returns the byte ranges of the "…" the cuts added: decoration the copy
/// leaves out.
fn shorten_paths(message: &str, mut excess: usize) -> (String, Vec<Range<usize>>) {
    // Each path's cut text, and the "…" that cut added within it.
    let mut paths: Vec<(Range<usize>, String, Vec<Range<usize>>)> = path_spans(message)
        .into_iter()
        .filter_map(|span| Some((span.clone(), message.get(span)?.to_owned(), Vec::new())))
        .collect();
    paths.sort_by_key(|(_, path, _)| std::cmp::Reverse(format::width(path)));
    for keep_last in [true, false] {
        for (span, cut, marks) in &mut paths {
            if excess == 0 {
                break;
            }
            let Some(path) = message.get(span.clone()) else {
                continue;
            };
            // A directory's trailing slash stays after its cut name.
            let trimmed = path.trim_end_matches('/');
            let slashes = path.get(trimmed.len()..).unwrap_or_default();
            let least = if keep_last {
                let last = trimmed.rsplit('/').next().unwrap_or_default();
                format::width("…/") + format::width(last)
            } else {
                format::width("…")
            };
            let now = format::width(cut);
            let max = now.saturating_sub(excess + slashes.len()).max(least);
            let (cut_text, cut_marks) = crate::text::cut_path_marked(trimmed, max);
            let shorter = format!("{cut_text}{slashes}");
            excess = excess.saturating_sub(now.saturating_sub(format::width(&shorter)));
            *cut = shorter;
            // The slashes come after the cut, so the marks keep their offsets.
            *marks = cut_marks;
        }
    }
    // Rebuilt in reading order, so each added "…" lands where it is found.
    paths.sort_by_key(|(span, _, _)| span.start);
    let mut out = String::with_capacity(message.len());
    let mut decor = Vec::new();
    let mut at = 0;
    for (span, cut, marks) in paths {
        out.push_str(message.get(at..span.start).unwrap_or_default());
        let base = out.len();
        decor.extend(
            marks
                .into_iter()
                .map(|mark| base + mark.start..base + mark.end),
        );
        out.push_str(&cut);
        at = span.end;
    }
    out.push_str(message.get(at..).unwrap_or_default());
    (out, decor)
}

/// `text` without the decoration at `decor`'s byte ranges. A range that
/// reaches past `text`, as one cut off the drawn end does, is left out.
fn without_decoration(text: &str, decor: &[Range<usize>]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for range in decor.iter().filter(|range| range.end <= text.len()) {
        out.push_str(text.get(at..range.start).unwrap_or_default());
        at = range.end;
    }
    out.push_str(text.get(at..).unwrap_or_default());
    out
}

/// The byte ranges of the paths in `message`. A path starts with `/` or `~/`
/// at the start or after a space, quote or backtick, and holds at least one
/// more `/`. It ends at its closing quote or backtick, else where
/// `unquoted_len` says. A URL and a slash command such as `/cd` are not paths.
fn path_spans(message: &str) -> Vec<Range<usize>> {
    let mut spans: Vec<Range<usize>> = Vec::new();
    let mut before = ' ';
    for (start, ch) in message.char_indices() {
        let opener = std::mem::replace(&mut before, ch);
        // A quoted path may hold a space and a `/`: that is still one path.
        let inside = spans.last().is_some_and(|span| span.contains(&start));
        if inside || !matches!(opener, ' ' | '"' | '\'' | '`') {
            continue;
        }
        let Some(rest) = message.get(start..) else {
            continue;
        };
        let Some(after) = rest.strip_prefix('/').or_else(|| rest.strip_prefix("~/")) else {
            continue;
        };
        let closing = (opener != ' ').then(|| rest.find(opener)).flatten();
        let len = closing.unwrap_or_else(|| unquoted_len(rest));
        let root = rest.len() - after.len();
        if rest.get(root..len).is_some_and(|more| more.contains('/')) {
            spans.push(start..start + len);
        }
    }
    spans
}

/// The byte length of the unquoted path that `rest` starts with. A folder
/// name may hold a space, so the path runs to the last `: ` before the next
/// path, or to the end of the message, and the `: ` ends the path and the
/// reason follows. With no `: ` it runs to the next space, less a trailing
/// `:`, `.` or `,`.
fn unquoted_len(rest: &str) -> usize {
    // A path ends before the space that starts the next one.
    let next = [" /", " ~/"]
        .iter()
        .filter_map(|mark| rest.get(1..)?.find(mark).map(|at| at + 1))
        .min()
        .unwrap_or(rest.len());
    let before = rest.get(..next).unwrap_or(rest);
    match before.rfind(": ") {
        Some(colon) => before
            .get(..colon)
            .unwrap_or_default()
            .trim_end_matches(['.', ',', ':'])
            .len(),
        None => {
            let word = rest.split(' ').next().unwrap_or_default();
            word.strip_suffix([':', '.', ',']).unwrap_or(word).len()
        }
    }
}

/// A notice's drawn row with the text a copy reads: the head and the
/// tail as drawn, without the "…" a cut adds and without the closing
/// blank and ✕ (`docs/tui.md`, "Selection and copy"). Trailing pad
/// stays in the text; the copy drops trailing spaces on each row.
fn notice_row_and_copy(
    code: &contract::ErrorCode,
    text: &str,
    width: usize,
) -> (Line<'static>, String) {
    let text = text.replace('\n', " ");
    let plain = plain_message(code, &text);
    let head = if plain {
        String::new()
    } else {
        format!("  ⚠ {}", code.name())
    };
    let tail = if plain { text } else { format!(" · {text}") };
    // The cells before the closing blank and ✕.
    let room = width.saturating_sub(2);
    let head_width = format::width(&head);
    let (tail, decor) = shorten_paths(
        &tail,
        (head_width + format::width(&tail)).saturating_sub(room),
    );
    let tail_width = format::width(&tail);
    let (head, tail, copied) = if head_width + tail_width <= room {
        let fill = room - head_width - tail_width;
        let padded = format!("{tail}{}", " ".repeat(fill));
        let copied = format!("{head}{}", without_decoration(&tail, &decor));
        (head, padded, copied)
    } else if head_width < room {
        // The message is cut with one "…"; the code keeps its columns.
        // A wide glyph at the cut can leave the cut short of its
        // budget, so the pad fills it: the ✕ stays in the last column.
        let kept = format::cut(&tail, room - head_width - 1);
        let cut = format!("{kept}…");
        let fill = room - head_width - format::width(&cut);
        let copied = format!("{head}{}", without_decoration(&kept, &decor));
        (head, format!("{cut}{}", " ".repeat(fill)), copied)
    } else {
        // Even the code does not fit: it is cut with one "…", padded
        // the same way.
        let kept = if room > 0 {
            let cut = format!("{}…", format::cut(&head, room - 1));
            format!("{cut}{}", " ".repeat(room - format::width(&cut)))
        } else {
            String::new()
        };
        let copied = format::cut(&head, room.saturating_sub(1));
        (kept, String::new(), copied)
    };
    let dim = Style::default().add_modifier(Modifier::DIM);
    let mut spans = vec![
        Span::styled(head, style(Role::Attention)),
        Span::styled(tail, dim),
    ];
    if width >= 2 {
        spans.push(Span::styled(" ".to_owned(), dim));
    }
    if width >= 1 {
        spans.push(Span::styled("✕".to_owned(), dim));
    }
    (Line::from(spans), copied)
}

#[cfg(test)]
#[path = "notice_rows_tests.rs"]
mod tests;
