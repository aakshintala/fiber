//! Painting, click targets and text geometry for extension-owned swapped views.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::ext::spans::FittedLine;
use crate::mouse::{Target, TargetId};
use crate::swapped::{self, Frame, Spot};

<<<<<<< HEAD:crates/tui/src/view/view_slot.rs
/// The rows a view's `builtin(input, width)` returns. Cell targets stay
/// terminal-owned and do not cross the renderer boundary.
pub(crate) fn frame_rows(frame: &Frame) -> Vec<Vec<RawSpan>> {
    frame
        .rows
        .iter()
        .map(|row| {
            let spans: Vec<_> = row
                .iter()
                .map(|(text, _, ink)| Span::styled(text.as_str(), ink.style()))
                .collect();
            crate::ext::spans::from_ratatui(&spans)
        })
        .collect()
}

/// Calls one view slot with the built-in body rows, preserving their
/// content in the cache key only when the renderer decorates them.
pub(crate) fn lines(
    bound: &Bound,
    frame: &Frame,
    slot: &str,
    input: &ValueInput,
    width: u16,
) -> Option<std::sync::Arc<Vec<FittedLine>>> {
    bound.view_lines(slot, width, || Some((input.clone(), frame_rows(frame))))
}

=======
>>>>>>> refs/remotes/origin/main:crates/tui/src/view/extension_view.rs
/// The first body-text column after the view's selection inset and gutter.
pub(crate) fn body_text_x(frame: &Frame, area: Rect) -> u16 {
    let inset = 2;
    let left = area.x.saturating_add(inset).min(area.right());
    let right = area.right().saturating_sub(inset).max(left);
    let gutter = if frame.list.is_gutter() {
        swapped::GUTTER
    } else {
        0
    };
    left.saturating_add(crate::text::to_u16(gutter)).min(right)
}

/// The width of the body text after the view's selection inset and gutter.
pub(crate) fn body_width(frame: &Frame, area: Rect) -> u16 {
    area.right()
        .saturating_sub(2)
        .saturating_sub(body_text_x(frame, area))
}

/// Paints one replacement line and its extension click targets in the
/// same body cells as its built-in row.
pub(crate) fn paint_line(
    cache: &crate::ext::cache::Cache,
    line: &FittedLine,
    rect: Rect,
    buf: &mut Buffer,
    targets: &mut Vec<Target>,
) {
    buf.set_line(rect.x, rect.y, &line.line, rect.width);
    super::marks::paint_fitted_clicks(cache, line, rect, targets);
}

/// The selected text for a replacement row, without its fitted pad.
pub(crate) fn selection_text(line: &FittedLine, width: u16) -> String {
    let text = line.line.to_string();
    crate::format::cut(&text, usize::from(width.saturating_sub(line.pad)))
}

/// The row target a replacement keeps from its built-in frame row.
pub(crate) fn row_target(at: usize) -> TargetId {
    TargetId::View(Spot::Row(at))
}

#[cfg(test)]
#[path = "extension_view_tests.rs"]
mod tests;
