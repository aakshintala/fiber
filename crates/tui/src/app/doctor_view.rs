//! The `/doctor` view (`docs/tui.md`, "Swapped views"): it receives the
//! shared structured report and never parses CLI text. Part 2 renders its
//! groups and actions from these facts.

use contract::feedback::{DoctorReport, DoctorVerdict};

use crate::keys::Key;
use crate::settings_view::Act;
use crate::swapped::{Frame, Ink, List};

/// `/doctor`'s state: the captured report and its current list position.
#[derive(Debug)]
pub(crate) struct Doctor {
    /// The report shared with the CLI.
    report: DoctorReport,
    /// The selected row.
    list: List,
}

impl Doctor {
    /// Opens the view with the accepted report value.
    pub(crate) fn open(report: DoctorReport) -> Self {
        Self {
            report,
            list: List::default(),
        }
    }

    /// Esc closes; other keys move within the current body.
    pub(crate) fn key(&mut self, key: &Key, height: usize) -> Act {
        if *key == Key::Esc {
            return Act::Close;
        }
        let frame = self.frame();
        let shown = crate::swapped::rows_height(&frame, height);
        self.list.key(key, frame.rows.len(), shown);
        Act::Stay
    }

    /// Shifts the body three rows while keeping a visible selection in place.
    pub(crate) fn wheel(&mut self, up: bool, height: usize) -> Act {
        let frame = self.frame();
        let shown = crate::swapped::rows_height(&frame, height);
        self.list.wheel(up, frame.rows.len(), shown, 3);
        Act::Stay
    }

    /// The report facts currently exposed to the doctor view slot.
    pub(crate) fn slot_value(&self) -> serde_json::Value {
        serde_json::json!({
            "version": &self.report.fiber.version,
            "ready": matches!(&self.report.verdict, DoctorVerdict::Ready),
        })
    }

    /// Builds the frame from the structured report; the full grouped body is
    /// implemented in Part 2.
    pub(crate) fn frame(&self) -> Frame {
        let verdict = match &self.report.verdict {
            DoctorVerdict::Ready => "✓ A session can start.",
            DoctorVerdict::Blocked { .. } => "✗ A session can't start.",
        };
        Frame {
            footer_action: true,
            joins: Vec::new(),
            chrome: None,
            title: "Doctor".to_owned(),
            command: "/doctor".to_owned(),
            rows: vec![vec![(verdict.to_owned(), None, Ink::Plain)]],
            list: self.list,
            gutter_mark: ratatui::style::Style::default(),
            below: Vec::new(),
            field: None,
            footer: "↑↓/PgUp/PgDn move · Esc close".to_owned(),
        }
    }
}
