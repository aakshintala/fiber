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
    top: usize,
}

impl Feedback {
    fn new(done: FeedbackDone) -> Self {
        Self {
            path: done.path,
            link: done.link,
            attach: done.attach,
            top: 0,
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
    crate::view::overlay::wrapped_text_rows(
        path,
        inner.saturating_sub(WRITTEN_DECORATION_WIDTH).max(1),
        "Wrote ",
        ".",
    )
}

fn text_rows(text: &str, inner: usize) -> Vec<Row> {
    crate::view::overlay::wrapped_text_rows(text, inner.saturating_sub(1).max(1), "", "")
}

fn feedback_area(app: &App) -> Rect {
    let (width, height) = app.screen_size();
    let screen = Rect::new(0, 0, width, height);
    if app.home_screen().is_some() {
        screen
    } else {
        app.chrome()
            .drawn_layout()
            .map_or(screen, |layout| layout.column())
    }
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

    /// Scrolls the feedback body by `rows`, clamping to the frame's
    /// current body window.
    pub(crate) fn scroll_feedback_overlay(&mut self, down: bool, rows: usize) {
        let area = feedback_area(self);
        let inner = overlay::question_inner(area.width);
        let Some(feedback) = self.feedback_overlay.as_mut() else {
            return;
        };
        let framed = feedback.frame(inner);
        feedback.top =
            overlay::scroll_top_by(&framed, area, Place::Centre, feedback.top, rows, down);
    }

    /// Scrolls the feedback body by one displayed page.
    fn page_feedback_overlay(&mut self, down: bool) {
        let area = feedback_area(self);
        let inner = overlay::question_inner(area.width);
        let Some(feedback) = self.feedback_overlay.as_mut() else {
            return;
        };
        let framed = feedback.frame(inner);
        feedback.top = overlay::scroll_top_page(&framed, area, Place::Centre, feedback.top, down);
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
            Key::PageUp => {
                self.page_feedback_overlay(false);
                Some(Effect::None)
            }
            Key::PageDown => {
                self.page_feedback_overlay(true);
                Some(Effect::None)
            }
            Key::Up => {
                self.scroll_feedback_overlay(false, 1);
                Some(Effect::None)
            }
            Key::Down => {
                self.scroll_feedback_overlay(true, 1);
                Some(Effect::None)
            }
            Key::CtrlC => None,
            Key::Char(_)
            | Key::Backspace
            | Key::Enter
            | Key::CtrlO
            | Key::End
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

/// Draws the feedback surface through the shared frame.
pub(crate) fn draw(app: &App, area: Rect, buf: &mut Buffer, targets: &mut Vec<Target>) -> Rect {
    let Some(feedback) = app.feedback_overlay.as_ref() else {
        return Rect::default();
    };
    let inner = overlay::question_inner(area.width);
    overlay::draw_from(
        buf,
        area,
        &feedback.frame(inner),
        Place::Centre,
        feedback.top,
        targets,
    )
}

#[cfg(test)]
mod tests {
    use super::written_rows;
    use crate::app::{App, Effect};
    use crate::keys::{Key, Mouse, MouseKind};
    use contract::feedback::FeedbackDone;
    use std::path::PathBuf;

    fn app() -> App {
        let mut app = App::new(PathBuf::from("/w"));
        app.set_size(80, 24);
        app
    }

    fn screen(app: &App) -> String {
        let area = ratatui::layout::Rect::new(0, 0, 80, 24);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        crate::view::render(app, area, &mut buf, None);
        crate::view::text(&buf)
    }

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

    #[test]
    fn wheel_over_the_feedback_frame_scrolls_its_body() {
        let mut app = app();
        let link = format!(
            "https://example.test/{}final-feedback-link",
            "segment-".repeat(400)
        );
        app.open_feedback_overlay(FeedbackDone {
            path: PathBuf::from("/w/fiber-feedback.md"),
            link,
            attach: false,
        });
        let before = screen(&app);
        assert!(before.contains("Wrote /w/fiber-feedback.md."), "{before}");
        let slab = crate::view::frame_of(&app, crate::app::Surface::Feedback);
        app.on_wheel(&Mouse {
            kind: MouseKind::WheelDown,
            col: slab.x.saturating_add(slab.width / 2),
            row: slab.y.saturating_add(slab.height / 2),
        });
        let after = screen(&app);
        assert!(!after.contains("Wrote /w/fiber-feedback.md."), "{after}");
        assert!(after.contains("Feedback"), "{after}");
        assert!(after.contains("y copy link · Esc close"), "{after}");
    }

    #[test]
    fn a_long_feedback_link_scrolls_between_the_fixed_title_and_footer() {
        let mut app = app();
        let link = format!(
            "https://example.test/{} final-feedback-link",
            "segment-".repeat(400)
        );
        app.open_feedback_overlay(FeedbackDone {
            path: PathBuf::from("/w/fiber-feedback.md"),
            link,
            attach: false,
        });

        let top = screen(&app);
        assert!(top.contains("Feedback"), "{top}");
        assert!(top.contains("Wrote /w/fiber-feedback.md."), "{top}");
        assert!(top.contains("PgUp/PgDn page"), "{top}");
        assert!(!top.contains("final-feedback-link"), "{top}");

        for _ in 0..40 {
            assert_eq!(
                app.on_key(Key::PageDown, crate::app::testkit::now()),
                Effect::None
            );
        }
        let bottom = screen(&app);
        assert!(bottom.contains("final-feedback-link"), "{bottom}");
        assert!(bottom.contains("Feedback"), "{bottom}");
        assert!(bottom.contains("y copy link · Esc close"), "{bottom}");

        for _ in 0..40 {
            let _ = app.on_key(Key::PageUp, crate::app::testkit::now());
        }
        let back_at_top = screen(&app);
        assert!(
            back_at_top.contains("Wrote /w/fiber-feedback.md."),
            "{back_at_top}"
        );
        assert!(
            !back_at_top.contains("final-feedback-link"),
            "{back_at_top}"
        );

        app.open_feedback_overlay(FeedbackDone {
            path: PathBuf::from("/w/new.md"),
            link: "https://example.test/short".to_owned(),
            attach: false,
        });
        let refreshed = screen(&app);
        assert!(refreshed.contains("Wrote /w/new.md."), "{refreshed}");
        assert!(!refreshed.contains("PgUp/PgDn page"), "{refreshed}");
    }
}
