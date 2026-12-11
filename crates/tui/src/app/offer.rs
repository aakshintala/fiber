//! The repository offer's keys, clicks and reply on the app (`docs/tui.md`,
//! "Approving what a repository ships"). The offer's state lives in
//! [`crate::offer`]; this module routes input to it and sends its answer.

use super::{App, Effect, Kind};
use crate::input::Draft;
use crate::keys::{Edit, Key};
use crate::offer::{FileAction, OfferKey, Row, Spot};
use contract::ErrorCode;

impl App {
    /// A key for the open offer, after the key map and the approval panel:
    /// Esc closes the source view when it is open, else puts the offer
    /// aside. `None` while the offer is closed, and for the keys it passes
    /// on.
    pub(super) fn offer_key(&mut self, key: &Key) -> Option<Effect> {
        if !self.offer.open() {
            return None;
        }
        if *key == Key::Esc {
            // Closing the source view retires its ask.
            if let Some(asked) = self.offer.source_asked() {
                self.outbox.settled(&asked);
            }
            if !self.offer.close_source() {
                self.offer.put_aside();
            }
            return Some(Effect::None);
        }
        let height = self.conversation_height();
        match self.offer.on_key(key, self.column_width(), height)? {
            OfferKey::Handled => Some(Effect::None),
            OfferKey::Send => Some(self.send_offer()),
            OfferKey::Source => Some(self.ask_offered_file(FileAction::Open)),
        }
    }

    /// Shifts the open offer three wrapped rows for a wheel step through
    /// its own entry point: the source's rows when open, else the
    /// offer's, keeping the cursor while it shows. The choice never
    /// changes and nothing sends. `None` while the offer is closed.
    /// Never an Up/Down step: the keys keep their own path.
    pub(super) fn offer_wheel(&mut self, up: bool) -> Option<Effect> {
        if !self.offer.open() {
            return None;
        }
        let height = self.conversation_height();
        self.offer.wheel(up, self.column_width(), height);
        Some(Effect::None)
    }

    /// An edit for the open offer; `None` while the approval panel is open,
    /// which takes edits as its feedback, or while the offer is closed.
    pub(super) fn offer_edit(&mut self, edit: &Edit) -> Option<Effect> {
        if self.panel().is_some() || !self.offer.open() {
            return None;
        }
        if self.offer.source_open() {
            return Some(match edit {
                Edit::Left => self.ask_offered_file(FileAction::Prev),
                Edit::Right => self.ask_offered_file(FileAction::Next),
                Edit::ShiftEnter
                | Edit::CtrlJ
                | Edit::WordLeft
                | Edit::WordRight
                | Edit::DeleteWord
                | Edit::DeleteToLineStart
                | Edit::LineStart
                | Edit::LineEnd
                | Edit::Delete
                | Edit::Paste(_) => Effect::None,
            });
        }
        self.offer.on_edit(edit).then_some(Effect::None)
    }

    /// A click on one of the offer's targets.
    pub(super) fn offer_click(&mut self, spot: Spot) -> Effect {
        // Clicking the source view shut retires its ask.
        let asked = if matches!(spot, Spot::Close) {
            self.offer.source_asked()
        } else {
            None
        };
        let effect = match self.offer.click(spot) {
            OfferKey::Handled => Effect::None,
            OfferKey::Source => self.ask_offered_file(FileAction::Open),
            OfferKey::Send => self.send_offer(),
        };
        if let Some(asked) = asked {
            self.outbox.settled(&asked);
        }
        effect
    }

    /// Routes a validated draw-only offer id to the built-in offer action.
    pub(crate) fn offer_click_id(&mut self, id: &str) -> Effect {
        crate::offer::Offer::choice_from_id(id).map_or(Effect::None, |spot| self.offer_click(spot))
    }

    fn ask_offered_file(&mut self, action: FileAction) -> Effect {
        if !self.outbox.is_up() {
            return Effect::None;
        }
        let Some(session) = self.session().cloned() else {
            return Effect::None;
        };
        let id = support::mint("c_");
        let retired = self.offer.source_asked();
        let line = self.offer.step_file(action, &id, &session);
        if let Some(line) = line {
            // Stepping retires the old ask: its wait settles before the
            // new one registers.
            if let Some(retired) = retired {
                self.outbox.settled(&retired);
            }
            self.outbox.wait(&id, super::Waiting::OfferFile);
            return Effect::Send(vec![line]);
        }
        if action == FileAction::Open {
            self.notices.push(
                ErrorCode::InvalidArguments,
                "This item lists no files.".to_owned(),
            );
        }
        Effect::None
    }

    /// Sends the offer's answer. With the link down nothing goes out and
    /// the offer stays open.
    fn send_offer(&mut self) -> Effect {
        if !self.outbox.is_up() {
            return Effect::None;
        }
        let Some(session) = self.session().cloned() else {
            return Effect::None;
        };
        let id = support::mint("c_");
        let asked = self.offer.source_asked();
        let Some(line) = self.offer.answer(&id, &session) else {
            return Effect::None;
        };
        // Answering drops the source view: its retired ask settles
        // before the reply registers.
        if let Some(asked) = asked {
            self.outbox.settled(&asked);
        }
        self.outbox.wait(&id, super::Waiting::Reply);
        self.outbox
            .pending
            .insert(id, (Kind::Reply, Draft::default()));
        Effect::Send(vec![line])
    }

    /// Whether the offer's view is shown.
    pub(crate) fn offer_open(&self) -> bool {
        self.offer.open()
    }

    /// The offer's rows at `width` and its top row, while it is open.
    pub(crate) fn offer_rows(&self, width: u16) -> Option<(Vec<Row>, usize)> {
        self.offer.rows(width)
    }

    /// The offer's draw-only slot values and width-fitted built-in rows.
    pub(crate) fn offer_draw_only(
        &self,
        width: u16,
        flat: bool,
        rows: &[Row],
    ) -> Option<crate::offer::DrawOnlyFrame> {
        self.offer.draw_only(width, flat, rows)
    }
}

#[cfg(test)]
#[path = "offer_tests.rs"]
mod tests;
