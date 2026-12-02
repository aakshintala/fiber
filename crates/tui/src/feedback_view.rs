//! The successful `/feedback` result: its complete report path and issue link
//! in the shared overlay frame, with the fallback attach instruction when
//! the link is unavailable.

use std::path::PathBuf;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Span;

use crate::app::{App, Effect, Surface};
use contract::feedback::FeedbackDone;

use crate::keys::Key;
use crate::mouse::{Target, TargetId};
use crate::view::overlay::{self, Overlay, Place, Row};

const PREFER: u16 = 71;
// Keep room for the `Wrote ` prefix and final period when wrapping the path.
const WRITTEN_DECORATION_WIDTH: usize = 7;

/// The successful result displayed until the person closes it.
#[derive(Debug, Clone)]
pub(crate) struct Feedback {
    path: PathBuf,
    link: String,
    attach: bool,
}

impl Feedback {
    fn new(done: FeedbackDone) -> Self {
        Self {
            path: done.path,
            link: done.link,
            attach: done.attach,
        }
    }

    fn rows(&self, inner: usize) -> Vec<Row> {
        let mut rows = written_rows(&self.path.display().to_string(), inner);
        rows.extend(text_rows("Open this link to file the issue:", inner));
        rows.extend(text_rows(&self.link, inner));
        if self.attach {
            rows.extend(text_rows(contract::feedback::ATTACH_INSTRUCTION, inner));
        }
        rows
    }

    fn frame(&self, inner: usize) -> Overlay {
        Overlay {
            title: Some(("Feedback".to_owned(), Some(Span::raw("✕")))),
            close: Some(TargetId::CloseOverlay),
            body: self.rows(inner),
            footer: Some(Row {
                spans: vec![Span::raw("y copy link · Esc close".to_owned())],
                right: Vec::new(),
                targets: Vec::new(),
                barred: false,
            }),
            prefer: PREFER,
        }
    }
}

fn written_rows(path: &str, inner: usize) -> Vec<Row> {
    let lines =
        crate::format::wrap_joined(path, inner.saturating_sub(WRITTEN_DECORATION_WIDTH).max(1));
    let line_count = lines.len();
    let mut rows = Vec::with_capacity(line_count);
    for (at, (line, join)) in lines.into_iter().enumerate() {
        let prefix = if at == 0 {
            "Wrote ".to_owned()
        } else if join == crate::rows::Join::WrapSpace {
            " ".to_owned()
        } else {
            String::new()
        };
        let suffix = if at + 1 == line_count { "." } else { "" };
        rows.push(Row {
            spans: vec![Span::raw(format!("{prefix}{line}{suffix}"))],
            right: Vec::new(),
            targets: Vec::new(),
            barred: false,
        });
    }
    rows
}

// debt: at most 2 local wrap-to-Row adapters; extract a shared helper in `view/overlay.rs` when a third is added.
fn text_rows(text: &str, inner: usize) -> Vec<Row> {
    crate::format::wrap_joined(text, inner.saturating_sub(1).max(1))
        .into_iter()
        .map(|(line, join)| {
            let prefix = if join == crate::rows::Join::WrapSpace {
                " "
            } else {
                ""
            };
            Row {
                spans: vec![Span::raw(format!("{prefix}{line}"))],
                right: Vec::new(),
                targets: Vec::new(),
                barred: false,
            }
        })
        .collect()
}

impl App {
    /// Opens the feedback result, replacing an earlier result in place.
    pub(crate) fn open_feedback_overlay(&mut self, done: FeedbackDone) {
        self.feedback_overlay = Some(Feedback::new(done));
    }

    /// Whether the feedback result is open.
    pub(crate) fn feedback_overlay_open(&self) -> bool {
        self.feedback_overlay.is_some()
    }

    /// Closes only the feedback result.
    pub(crate) fn close_feedback_overlay(&mut self) {
        self.feedback_overlay = None;
    }

    /// Handles the feedback overlay's keys. Ctrl+C remains global; all
    /// other keys are consumed without changing the draft.
    pub(crate) fn feedback_overlay_key(&mut self, key: &Key) -> Option<Effect> {
        if self.top_surface() != Surface::Feedback && *key != Key::Esc {
            return None;
        }

        match key {
            Key::Char('y') => self
                .feedback_overlay
                .as_ref()
                .map(|feedback| Effect::Copy(feedback.link.clone())),
            Key::Esc => {
                self.close_feedback_overlay();
                Some(Effect::None)
            }
            Key::CtrlC => None,
            Key::Char(_)
            | Key::Backspace
            | Key::Enter
            | Key::CtrlO
            | Key::PageUp
            | Key::PageDown
            | Key::End
            | Key::Up
            | Key::Down
            | Key::AltA
            | Key::Tab
            | Key::BackTab
            | Key::F1
            | Key::CtrlG
            | Key::CtrlR
            | Key::CtrlF
            | Key::AltUp
            | Key::AltDown
            | Key::ShiftUp
            | Key::ShiftDown
            | Key::AltX
            | Key::AltP
            | Key::AltR
            | Key::AltDigit(_)
            | Key::CtrlV
            | Key::CtrlL => Some(Effect::None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::written_rows;

    fn raw_rows(path: &str, inner: usize) -> Vec<String> {
        written_rows(path, inner)
            .into_iter()
            .map(|row| {
                row.spans
                    .into_iter()
                    .map(|span| span.content.into_owned())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn written_rows_preserve_each_continuation_join() {
        assert_eq!(raw_rows("abc def", 10), ["Wrote abc", " def."]);
        assert_eq!(raw_rows("abcdefghi", 10), ["Wrote abc", "def", "ghi."]);
    }
}

/// Draws the feedback surface through the shared frame.
pub(crate) fn draw(app: &App, area: Rect, buf: &mut Buffer, targets: &mut Vec<Target>) -> Rect {
    let Some(feedback) = app.feedback_overlay.as_ref() else {
        return Rect::default();
    };
    let inner = overlay::question_inner(area.width);
    overlay::draw(buf, area, &feedback.frame(inner), Place::Centre, targets)
}
