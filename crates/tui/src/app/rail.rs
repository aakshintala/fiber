//! The session rail's state: each card's number, the wall time its
//! elapsed times read, and the glue between the app and the rail
//! (`docs/tui.md`, "The rail"). Drawing lives in `crate::view::rail`.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use contract::ErrorCode;
use contract::commands::hub::{Dismiss, HubCommand};
use contract::events::SessionState;
use contract::{CommandId, Envelope, RequestId, SessionId};
use serde_json::{Map, Value};

use super::{App, Effect, Phase, Sent, hub_line};
use crate::focus::Area;
use crate::home::{Left, Row, State};
use crate::keys::{Edit, Event, Key, default_event};
use crate::keyset::{Context, Resolved};
use crate::stroke::{Code, Mods, Stroke};
use crate::view::rail::{CARD_ROWS, rows};

/// The foot row while the rail holds focus (`docs/tui.md`, "The rail").
pub(crate) const RAIL_HINT: &str = "← full screen · ↑↓ move · Enter switch · Delete stop · → or Esc back to the session · ⌥1–9 jump";

/// Whether `stroke` types into the input box: a character with no
/// modifier or only Shift, Space, or Backspace.
fn types_text(stroke: &Stroke) -> bool {
    match stroke.code {
        Code::Char(_) => stroke.mods == Mods::NONE || stroke.mods == Mods::SHIFT,
        Code::Space | Code::Backspace => true,
        Code::Enter
        | Code::Esc
        | Code::Tab
        | Code::Delete
        | Code::Insert
        | Code::Home
        | Code::End
        | Code::PageUp
        | Code::PageDown
        | Code::Up
        | Code::Down
        | Code::Left
        | Code::Right
        | Code::F(_) => false,
    }
}

/// A rail item that does something when clicked (`docs/tui.md`, "The
/// rail").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Spot {
    /// A card, by its row's key: switches to its session.
    Card(u64),
    /// A crashed card's ✕, by its row's key: dismisses it through the
    /// hub. A CANNOT ATTACH card's ✕ hides the card in this terminal.
    Dismiss(u64),
    /// A project header's "+", by its first card's key: home, with that
    /// card's workspace chosen for the next `start`.
    Start(u64),
    /// A project header's "N ✓", by its first card's key: home, with
    /// focus on that project's first exited row.
    Done(u64),
}

/// The rail's state behind a small interface.
#[derive(Debug, Default)]
pub(crate) struct RailState {
    /// Each card's number, by its session.
    numbers: Vec<(SessionId, usize)>,
    /// New sessions holding their moved number until their first row
    /// folds: `sync` keeps the number while no card carries it.
    retained: BTreeSet<SessionId>,
    /// Old sessions whose card moved to a new session: never a card
    /// again, until the session leaves.
    cardless: BTreeSet<SessionId>,
    /// The focused rail stop; None while the input box has focus.
    /// Only one focus exists: while this is set, [`App::focus`] holds
    /// no rail target (`docs/tui.md`, "The rail"). Every click target
    /// is a focus stop: each card, each project's "+" and "N ✓", each
    /// crashed or CANNOT ATTACH card's "×" (`docs/tui.md`, "Moving
    /// through the conversation").
    focus: Option<Spot>,
    /// The stops the rail's focus reached, in order, no two adjacent
    /// alike: Tab walks the earliest drawn stop not yet in it,
    /// Shift+Tab walks it back.
    walk: Vec<Spot>,
    /// The wall time the loop last set, in milliseconds since the epoch.
    wall: u64,
    /// How many rows the rail has scrolled.
    scroll: usize,
    /// A card to scroll into view once the rail is drawn, by its row's
    /// key.
    reveal: Option<u64>,
    /// The sessions whose CANNOT ATTACH card the person hid with its ✕.
    /// Never cleared: the hide lasts until the terminal exits, and a card
    /// for the session shows again only when its status reads or it
    /// crashes (`docs/tui.md`, "The rail").
    hidden: BTreeSet<SessionId>,
    /// The request to show when it arrives: the session a switch opened
    /// while it waited, and what it waits on.
    arrival: Option<(SessionId, RequestId)>,
}

impl RailState {
    /// Numbers the cards: a session no longer a card gives its number
    /// up, then each card without one, in card order, takes the smallest
    /// number from 1 no other card holds. A number never moves while its
    /// card stays, so a card that leaves leaves a gap until a later card
    /// takes it. A session holding its moved number keeps it until its
    /// row folds, and a cardless session takes none.
    pub(crate) fn sync(&mut self, cards: &[&Row]) {
        for card in cards {
            self.retained.remove(&card.id);
        }
        self.numbers.retain(|(id, _)| {
            cards.iter().any(|card| card.id == *id) || self.retained.contains(id)
        });
        for card in cards {
            if self.cardless.contains(&card.id) {
                continue;
            }
            if self.number(&card.id).is_some() {
                continue;
            }
            let mut held: Vec<usize> = self.numbers.iter().map(|(_, held)| *held).collect();
            held.sort_unstable();
            let free = held
                .iter()
                .fold(1, |next, held| if *held == next { next + 1 } else { next });
            self.numbers.push((card.id.clone(), free));
        }
    }

    /// The number the rail holds for `id`, whether its row has folded
    /// or not.
    pub(crate) fn number(&self, id: &SessionId) -> Option<usize> {
        self.numbers
            .iter()
            .find(|(held, _)| *held == *id)
            .map(|(_, number)| *number)
    }

    /// Moves `old_id`'s number to `new_id` in one step: the number never
    /// passes through a free state, so `sync` cannot give it to another
    /// card. The new id keeps it until its row folds; the old id stays
    /// cardless until it leaves. With no number to move, the old id
    /// still goes cardless and the new id takes its number on its first
    /// fold.
    pub(crate) fn replace(&mut self, old_id: SessionId, new_id: SessionId) {
        if let Some(at) = self.numbers.iter().position(|(id, _)| *id == old_id) {
            let (_, number) = self.numbers.remove(at);
            self.numbers.retain(|(id, _)| *id != new_id);
            self.numbers.push((new_id.clone(), number));
            self.retained.insert(new_id);
        }
        self.cardless.insert(old_id);
    }

    /// Whether `id`'s card moved to a new session: it draws no card.
    pub(crate) fn is_cardless(&self, id: &SessionId) -> bool {
        self.cardless.contains(id)
    }

    /// Forgets the cardless mark once the session has exited: its rows
    /// can never be cards again.
    pub(crate) fn note_exited(&mut self, id: &SessionId) {
        self.cardless.remove(id);
    }

    /// The focused rail stop, if the rail holds focus. The view
    /// reads this; only `set_rail_focus` starts it.
    pub(crate) fn focused(&self) -> Option<Spot> {
        self.focus
    }

    /// The wall time the loop last set, in milliseconds since the epoch.
    pub(crate) fn wall(&self) -> u64 {
        self.wall
    }

    /// How many rows the rail has scrolled.
    pub(crate) fn scroll(&self) -> usize {
        self.scroll
    }
}

impl App {
    /// The rail's state.
    pub(crate) fn rail_state(&self) -> &RailState {
        &self.rail_state
    }

    /// The cards and the launch project, or None without home. The cards
    /// are every card except a CANNOT ATTACH card the person hid
    /// and that has not crashed, and never a session whose card moved to a
    /// new session, plus the on-screen session's exited row until the screen
    /// shows another session. Cards keep row-key order, which is session-start
    /// order (`docs/tui.md`, "The rail").
    pub(crate) fn rail_cards(&self) -> Option<(Vec<&Row>, Option<&str>)> {
        let home = &self.home;
        let hidden = &self.rail_state.hidden;
        // Cards are already in row-key order. Merge the attached exited
        // row by key too, rather than taking `all()`'s feed-first order.
        let mut cards: BTreeMap<u64, &Row> = home
            .sessions
            .cards()
            .into_iter()
            .filter(|row| {
                !(crate::view::rail::cannot_attach(row) && hidden.contains(&row.id))
                    && !self.rail_state.is_cardless(&row.id)
            })
            .map(|row| (row.key, row))
            .collect();
        if let Some(row) = self
            .session()
            .and_then(|id| home.sessions.feed_row(id))
            .filter(|row| row.left == Some(Left::Exited))
        {
            cards.entry(row.key).or_insert(row);
        }
        Some((cards.into_values().collect(), home.launch_project()))
    }

    /// Each project's exited sessions, in display order: the count
    /// beside the rail header's spend and the key its "N ✓" opens
    /// (`docs/tui.md`, "The rail"). Empty without home.
    pub(crate) fn rail_sections(&self) -> Vec<crate::home::Section<'_>> {
        let home = &self.home;
        home.sessions.sections(home.launch_project())
    }

    /// Sets the wall time a card's elapsed time reads, in milliseconds
    /// since the epoch. A frame reads it when it draws; nothing ticks.
    pub(crate) fn set_wall(&mut self, ms: u64) {
        self.rail_state.wall = ms;
    }

    /// Keeps the rail's numbers in step with the cards, on every settle,
    /// and scrolls a card waiting to be revealed into view once the rail
    /// is drawn, moving the least that shows all its rows. Without home
    /// there are no cards and nothing changes. A focus whose card left,
    /// whose rail shed, or whose screen went home clears first, so focus
    /// is set only while the layout draws its card
    /// (`docs/tui.md`, "The rail").
    pub(super) fn sync_rail(&mut self) {
        // A focus whose stop left the drawing clears, with the walk,
        // so focus is set only while the layout draws its stop
        // (`docs/tui.md`, "The rail").
        if self.rail_state.focus.is_some() {
            let kept = self
                .chrome
                .drawn_layout()
                .and_then(|layout| layout.rail())
                .is_some_and(|rail| {
                    let drawn = rows(self, rail.width);
                    self.rail_state.focus.is_some_and(|focus| {
                        drawn.iter().any(|row| match focus {
                            Spot::Card(key) => row.start == Some(key),
                            Spot::Start(_) | Spot::Dismiss(_) | Spot::Done(_) => {
                                row.spots.iter().any(|(_, _, _, spot)| *spot == focus)
                            }
                        })
                    })
                });
            if !kept {
                self.rail_state.focus = None;
                self.rail_state.walk.clear();
            }
        }
        let home = &self.home;
        // Numbers cover every card, hidden ones included, so a hidden
        // card keeps its number for its whole life and a new card takes
        // the smallest free one (`docs/tui.md`, "The rail"). Only the
        // drawn cards show. The on-screen session's exited card keeps its
        // live number the same way, while an exit off screen still gives
        // its number up.
        let attached = self.session().cloned();
        let mut numbered = home.sessions.cards();
        if let Some(id) = &attached
            && let Some(row) = home.sessions.feed_row(id)
            && row.left == Some(Left::Exited)
        {
            numbered.push(row);
        }
        self.rail_state.sync(&numbered);
        let Some(key) = self.rail_state.reveal else {
            return;
        };
        let Some(rail) = self.chrome.drawn_layout().and_then(|layout| layout.rail()) else {
            return;
        };
        let rows = rows(self, rail.width);
        let height = usize::from(rail.height);
        let scroll = self
            .rail_state
            .scroll
            .min(rows.len().saturating_sub(height));
        if let Some(start) = rows.iter().position(|row| row.start == Some(key)) {
            let end = start.saturating_add(CARD_ROWS);
            // A focused "+" or "N ✓" sits one row above its card's
            // top: the reveal shows it too.
            let top = if matches!(
                self.rail_state.focus,
                Some(Spot::Start(k) | Spot::Done(k)) if k == key
            ) {
                start.saturating_sub(1)
            } else {
                start
            };
            self.rail_state.scroll = scroll.min(top).max(end.saturating_sub(height));
        }
        self.rail_state.reveal = None;
    }

    /// Focuses the rail on `spot`, scrolling it into view: entering the
    /// rail starts its Tab walk over, so Tab reaches every stop once.
    pub(super) fn set_rail_focus(&mut self, spot: Spot) {
        self.rail_state.focus = Some(spot);
        self.rail_state.walk = vec![spot];
        self.rail_state.reveal = Some(spot_key(spot));
    }

    /// Moves rail focus to `spot`, scrolling it into view, keeping the
    /// walk: arrows and Tab mark each stop visited as they reach it.
    fn push_rail_focus(&mut self, spot: Spot) {
        self.rail_state.focus = Some(spot);
        self.rail_state.reveal = Some(spot_key(spot));
        self.rail_state.walk.push(spot);
    }

    /// Drops rail focus, with the walk, leaving the draft where it is.
    pub(super) fn clear_rail_focus(&mut self) {
        self.rail_state.focus = None;
        self.rail_state.walk.clear();
    }

    /// The on-screen session's card key, when its session has a card.
    pub(super) fn attached_card_key(&self) -> Option<u64> {
        let (cards, _) = self.rail_cards()?;
        let attached = self.session()?;
        cards
            .iter()
            .find(|row| &row.id == attached)
            .map(|row| row.key)
    }

    /// The on-screen session's home row key.
    fn attached_row_key(&self) -> Option<u64> {
        let attached = self.session().cloned()?;
        self.home.sessions.row(&attached).map(|row| row.key)
    }

    /// The rail's stops in drawn order: each group's "+", then its
    /// "N ✓", then each card with its "×" (`docs/tui.md`, "The
    /// rail"). Only the drawn order moves, never feed order.
    fn rail_stops(&self) -> Vec<Spot> {
        let Some((cards, launch)) = self.rail_cards() else {
            return Vec::new();
        };
        let mut stops = Vec::new();
        let sections = self.rail_sections();
        for group in crate::view::rail::groups(&cards, launch, &sections) {
            if let Some(first) = group.cards.first() {
                stops.push(Spot::Start(first.key));
                stops.push(Spot::Done(first.key));
            }
            for card in &group.cards {
                stops.push(Spot::Card(card.key));
                if crate::view::rail::has_x(card) {
                    stops.push(Spot::Dismiss(card.key));
                }
            }
        }
        stops
    }

    /// Moves rail focus one stop down the drawn order, or up it. Either
    /// stops at every stop, the project "+" headers included. Either
    /// holds at its end. Only the drawn order moves, never feed
    /// order (`docs/tui.md`, "The rail").
    fn move_rail_focus(&mut self, down: bool) {
        if self
            .chrome
            .layout()
            .and_then(|layout| layout.rail())
            .is_none()
        {
            return;
        }
        let stops = self.rail_stops();
        let Some(focus) = self.rail_state.focus else {
            return;
        };
        let Some(at) = stops.iter().position(|stop| *stop == focus) else {
            return;
        };
        let next = if down {
            at.saturating_add(1).min(stops.len().saturating_sub(1))
        } else {
            at.saturating_sub(1)
        };
        if let Some(next) = stops.get(next).copied() {
            self.push_rail_focus(next);
        }
    }

    /// One stroke before the bindings resolve, for the rail's keys
    /// (`docs/tui.md`, "The rail"): the `focus_rail` stroke in an empty
    /// box focuses the rail or widens it home, and plain Up, Down,
    /// Enter, Esc and Tab move a focused rail ahead of any rebound
    /// binding, with Right giving focus back; Shift+Tab walks the walk
    /// back ahead of a rebound `navigate`. Typing goes on to the
    /// input box. None for every other stroke.
    // The no-layout clause reaches go_home only on home, where it shows no visible change.
    #[cfg_attr(false, mutants::skip)]
    pub(super) fn rail_stroke(&mut self, stroke: &Stroke, now: Instant) -> Option<Effect> {
        if self.key_context() != Context::Input
            || self.item_open()
            || self.chrome.layout().is_none()
        {
            return None;
        }
        // A focused rail's own keys win over a rebound `focus_rail`:
        // rebinding that action cannot swallow them.
        if self.rail_state.focus.is_some() && stroke.mods == Mods::NONE {
            if matches!(
                stroke.code,
                Code::Up | Code::Down | Code::Enter | Code::Esc | Code::Tab
            ) {
                if let Some(Event::Key(key)) = default_event(stroke) {
                    return Some(self.on_key_builtin_inner(key, now));
                }
            } else if matches!(stroke.code, Code::Right) {
                self.clear_rail_focus();
                self.edited();
                return Some(Effect::None);
            }
        }
        // A stroke that types nothing and resolves as Delete in the
        // conversation, `delete_session`'s context, asks to stop the
        // focused card. A typing stroke goes to the draft, so a rebound
        // character types and Backspace edits; Delete with the box
        // focused never gets here.
        if self.rail_state.focus.is_some()
            && !types_text(stroke)
            && self.keys().resolve(stroke, Context::Conversation) == Resolved::Edit(Edit::Delete)
        {
            let effect = self.stop_focused_card();
            self.edited();
            return Some(effect);
        }
        // Shift+Tab walks the walk back ahead of a rebound `navigate`,
        // as the plain keys do for `focus_rail`.
        if self.rail_state.focus.is_some()
            && stroke.mods == Mods::SHIFT
            && stroke.code == Code::Tab
            && let Some(Event::Key(key)) = default_event(stroke)
        {
            return Some(self.on_key_builtin_inner(key, now));
        }
        if self.keys().current("focus_rail").contains(stroke) {
            if !self.draft.is_empty() {
                if stroke.mods == Mods::NONE && matches!(stroke.code, Code::Left) {
                    return None;
                }
                return Some(Effect::None);
            }
            if self.rail_state.focus.is_some() {
                let Some(key) = self.attached_row_key() else {
                    return Some(self.leave());
                };
                let effect = self.leave();
                if self.on_home() {
                    self.clear_rail_focus();
                    self.focus_row(key);
                }
                return Some(effect);
            }
            if self
                .chrome
                .layout()
                .is_some_and(|layout| layout.rail().is_some())
            {
                if let Some(key) = self.attached_card_key() {
                    self.set_rail_focus(Spot::Card(key));
                    self.edited();
                    return Some(Effect::None);
                }
                let Some(key) = self.attached_row_key() else {
                    return Some(self.leave());
                };
                let effect = self.leave();
                if self.on_home() {
                    self.focus_row(key);
                }
                return Some(effect);
            }
            return Some(self.leave());
        }
        None
    }

    /// Delete on the focused stop: the stop question for a card, nothing
    /// for a crashed or CANNOT ATTACH card, a "+", an "N ✓" or a ✕.
    fn stop_focused_card(&mut self) -> Effect {
        match self.rail_state.focus {
            Some(Spot::Card(key)) => self.ask_stop(key),
            Some(Spot::Dismiss(_) | Spot::Start(_) | Spot::Done(_)) | None => Effect::None,
        }
    }

    /// The rail's keys (`docs/tui.md`, "Bindings"), ahead of every
    /// overlay: ⌥R hides a drawn rail and shows one that is not, and does
    /// nothing without the session screen's layout; ⌥1 to ⌥9 switch to
    /// the card with that number, and do nothing when no card has it, as
    /// without home, where no card is numbered. While the rail has focus,
    /// and nothing is on top, Up and Down move between stops, Enter does
    /// what a click does, Tab walks the stops not yet reached, Shift+Tab
    /// walks the walk back, and Esc or Right gives focus back to the
    /// input box. `None` for every other key.
    pub(super) fn rail_key(&mut self, key: &Key) -> Option<Effect> {
        // A running `tty` job's view owns Alt+R and Alt+digits: they type
        // into the job ahead of the rail.
        if matches!(key, Key::AltR | Key::AltDigit(_)) && self.item_job_target().is_some() {
            return None;
        }
        if *key == Key::AltR {
            let Some(_) = self.chrome.layout() else {
                return Some(Effect::None);
            };
            return Some(self.toggle_rail());
        }
        if self.unwritable().is_some() && *key == Key::AltDigit(0) {
            return Some(self.on_action("go_home"));
        }
        if let Key::AltDigit(digit) = key {
            self.clear_rail_focus();
            let number = usize::from(*digit);
            // A number names a session, whose row holds the key its
            // card draws under; a number held for a row not yet folded
            // jumps nowhere.
            let id = self
                .rail_state
                .numbers
                .iter()
                .find(|(_, held)| *held == number)
                .map(|(id, _)| id.clone());
            let key = id.and_then(|id| self.home.sessions.row(&id).map(|row| row.key));
            return Some(key.map_or(Effect::None, |key| self.switch_to(key)));
        }
        if *key == Key::AltA {
            self.clear_rail_focus();
            return None;
        }
        if self.rail_state.focus.is_none()
            || self.key_context() != Context::Input
            || self.item_open()
        {
            return None;
        }
        if *key == Key::Up {
            self.move_rail_focus(false);
            return Some(Effect::None);
        }
        if *key == Key::Down {
            self.move_rail_focus(true);
            return Some(Effect::None);
        }
        if *key == Key::Enter {
            let Some(spot) = self.rail_state.focus else {
                return Some(Effect::None);
            };
            // Enter does what a click does (`app_mouse.rs`, `on_click`):
            // a card switches, "+" goes home, "×" dismisses. A
            // dropped link keeps a card's focus: Enter is inert there
            // until reconnect.
            if matches!(spot, Spot::Card(_))
                && (!self.outbox.is_up() || matches!(self.phase, Phase::Pending { .. }))
            {
                return Some(Effect::None);
            }
            if !matches!(spot, Spot::Dismiss(_)) {
                self.clear_rail_focus();
            }
            return Some(self.rail_click(spot));
        }
        if *key == Key::Esc {
            self.clear_rail_focus();
            return Some(Effect::None);
        }
        if *key == Key::Tab {
            // Tab walks the earliest drawn stop not yet reached; past
            // the last stop it walks on from the rail.
            let next = self
                .rail_stops()
                .into_iter()
                .find(|stop| !self.rail_state.walk.contains(stop));
            match next {
                Some(stop) => {
                    self.push_rail_focus(stop);
                    return Some(Effect::None);
                }
                None => {
                    self.clear_rail_focus();
                    self.tab_to(Area::Rail);
                    return Some(Effect::None);
                }
            }
        }
        if *key == Key::BackTab {
            // Shift+Tab walks the walk back; from its first stop it
            // leaves the rail for the conversation, as before.
            let mut walk = std::mem::take(&mut self.rail_state.walk);
            while walk.last() == self.rail_state.focus.as_ref() {
                walk.pop();
            }
            match walk.last().copied() {
                Some(stop) => {
                    self.rail_state.walk = walk;
                    self.rail_state.focus = Some(stop);
                    self.rail_state.reveal = Some(spot_key(stop));
                    return Some(Effect::None);
                }
                None => {
                    self.clear_rail_focus();
                    self.navigate();
                    return Some(Effect::None);
                }
            }
        }
        None
    }

    /// Hides the rail and saves the choice as `tui.rail.shown` off, so
    /// it stays hidden across launches until shown (`docs/tui.md`, "The
    /// rail"). The caller settles.
    pub(super) fn hide_rail(&mut self) {
        self.clear_rail_focus();
        self.chrome.hide_rail();
        self.queue_save("tui.rail.shown", "false".to_owned());
    }

    /// Shows or hides the rail and saves the choice as
    /// `tui.rail.shown` (`docs/tui.md`, "The rail"): nothing without
    /// the session screen's layout; a drawn rail hides; otherwise the
    /// rail shows.
    pub(super) fn toggle_rail(&mut self) -> Effect {
        let Some(layout) = self.chrome.layout() else {
            return Effect::None;
        };
        if layout.rail().is_some() {
            self.hide_rail();
            return Effect::None;
        }
        self.show_rail()
    }

    /// A person-caused show of the rail (⌥R on a hidden rail, `/rail`,
    /// a click on "N waiting", a drag of the grip past the floor): the
    /// rail shows and the choice saves as `tui.rail.shown` on, so it
    /// stays shown across launches. When the screen has no room for it
    /// beside a drawn panel, the panel hides as ⌥P hides it
    /// (`docs/tui.md`, "Shedding"). ⌥P brings the panel back, and the
    /// rail sheds again.
    pub(super) fn show_rail(&mut self) -> Effect {
        let home = super::chrome::HomeState {
            shares: crate::layout::Shares {
                rail: self.home.launch.rail_share,
                panel: self.home.launch.panel_share,
            },
            on_home: self.on_home(),
        };
        let sheds_panel =
            self.chrome
                .show_rail_and_sheds_panel(self.screen.width(), self.screen.height(), home);
        self.queue_save("tui.rail.shown", "true".to_owned());
        if sheds_panel {
            self.chrome.toggle_panel();
        }
        Effect::None
    }

    /// "N waiting" on the Session card while the rail is wanted and not
    /// drawn: how many live cards wait, the one on screen left out. `None`
    /// while the rail is drawn or not wanted.
    pub(crate) fn rail_waiting(&self) -> Option<usize> {
        self.chrome.layout()?.grip?;
        let attached = self.session();
        let home = &self.home;
        Some(
            home.sessions
                .cards()
                .into_iter()
                .filter(|row| {
                    row.left.is_none()
                        && row.state == State::Waiting
                        && Some(&row.id) != attached
                        && !self.rail_state.is_cardless(&row.id)
                })
                .count(),
        )
    }

    /// A click on a rail item. A click on an exited card resumes it
    /// through the same `open_entry` opening its exited row from home
    /// uses, so an unreadable one answers with home's notice and sends
    /// nothing; every other card switches.
    pub(super) fn rail_click(&mut self, spot: Spot) -> Effect {
        match spot {
            Spot::Card(key) => {
                let exited = self
                    .home
                    .sessions
                    .by_key(key)
                    .is_some_and(|row| row.left == Some(Left::Exited));
                if exited {
                    self.open_entry(key)
                } else {
                    self.switch_to(key)
                }
            }
            Spot::Dismiss(key) => self.dismiss_card(key),
            Spot::Start(key) => self.start_in(key),
            Spot::Done(key) => self.exits_in(key),
        }
    }

    // debt: revisit only if rail_click shows up in a profile or the group
    // lookup grows a second caller; clicks are rare and the current shape is
    // pinned by three caught mutants, so a rewrite is churn with no
    // behavioural gain.
    /// A project header's "N ✓": home, with focus on the project's
    /// first exited row, expanding it when it hides behind more. With
    /// no exited row the entry bar keeps focus: a plain `leave`.
    fn exits_in(&mut self, key: u64) -> Effect {
        // The stop is keyed by its group's first card, as "+" is:
        // the group holding that card holds the exited row to open.
        let first = self.rail_cards().and_then(|(cards, launch)| {
            let sections = self.rail_sections();
            crate::view::rail::groups(&cards, launch, &sections)
                .into_iter()
                .find(|group| group.cards.first().is_some_and(|card| card.key == key))
                .and_then(|group| group.first_exited)
        });
        let effect = self.leave();
        if let Some(first) = first {
            self.focus_row(first);
        }
        effect
    }

    /// ⌥A, the badge and `/approvals` (`docs/tui.md`, "Bindings"): a
    /// put-aside offer opens again, else the approval panel opens at the
    /// first request waiting. With neither, the oldest card waiting other
    /// than the one on screen is switched to, and its request opens when
    /// it arrives; with none, a notice says so.
    pub(super) fn next_request(&mut self) -> Effect {
        // The offer holds its session before its first request, so it
        // reopens first.
        if self.offer.reopen() || self.queue.open_first() {
            return Effect::None;
        }
        let attached = self.session();
        let oldest = self
            .home
            .sessions
            .cards()
            .into_iter()
            .filter(|row| {
                row.left.is_none()
                    && row.state == State::Waiting
                    && Some(&row.id) != attached
                    && !self.rail_state.is_cardless(&row.id)
            })
            .min_by_key(|row| row.status.as_ref().map_or(u64::MAX, |status| status.since))
            .map(|row| row.key);
        match oldest {
            Some(key) => self.switch_to(key),
            None => {
                self.notices
                    .push(ErrorCode::StaleRequest, "No requests waiting.".to_owned());
                Effect::None
            }
        }
    }

    /// A request line from any session, already folded into the queue:
    /// the request a switch waits for opens on the approval panel, once.
    /// Its resolution, folded first, has left the queue, so it ends the
    /// wait and opens nothing.
    pub(super) fn request_arrived(&mut self, envelope: &Envelope) {
        let request = envelope.payload.get("request_id").and_then(Value::as_str);
        let awaited = self
            .rail_state
            .arrival
            .as_ref()
            .is_some_and(|(session, id)| {
                *session == envelope.session_id && request == Some(id.0.as_str())
            });
        if awaited {
            self.queue
                .open_request(&envelope.session_id, request.unwrap_or_default());
            self.rail_state.arrival = None;
        }
    }

    /// The hub's answer to a `dismiss` this rail sent; `None` for any
    /// other command. An accepted dismiss drops the card, leaving a gap
    /// in the numbers; a refusal becomes the card's note and a notice.
    pub(super) fn rail_answered(
        &mut self,
        id: &str,
        session: &SessionId,
        accepted: bool,
        payload: &Map<String, Value>,
    ) -> Option<Vec<String>> {
        self.outbox.settled(id);
        if accepted {
            self.home.sessions.remove(session);
        } else {
            let code = super::home::refusal_code(payload);
            let message = super::home::refusal(payload);
            self.home.sessions.note(session, message.clone());
            self.notices.push(code, message);
        }
        Some(Vec::new())
    }

    /// A card's ✕. A crashed card's goes through the hub as `dismiss`, so
    /// every client agrees; a CANNOT ATTACH card's hides it in this
    /// terminal and sends nothing, since `dismiss` drops only a crashed
    /// session (`docs/tui.md`, "The rail"). Nothing happens with the link
    /// not up or for any other card.
    fn dismiss_card(&mut self, key: u64) -> Effect {
        if !self.outbox.is_up() {
            return Effect::None;
        }
        let Some(row) = self.home.sessions.by_key(key) else {
            return Effect::None;
        };
        if crate::view::rail::cannot_attach(row) {
            self.rail_state.hidden.insert(row.id.clone());
            return Effect::None;
        }
        if row.left != Some(Left::Crashed) {
            return Effect::None;
        }
        let session = row.id.clone();
        let id = CommandId(support::mint("c_"));
        let sent = Sent {
            line: hub_line(
                &id,
                HubCommand::Dismiss(Dismiss {
                    session: session.clone(),
                }),
            ),
            id: id.clone(),
        };
        self.outbox
            .wait(&id.0, super::outbox::Waiting::Dismiss(session));
        Effect::SendTracked(vec![sent])
    }

    /// A project header's "+": home, with the workspace of the card with
    /// `key` chosen for the next `start` and focus in the input box.
    fn start_in(&mut self, key: u64) -> Effect {
        let Some(workspace) = self
            .home
            .sessions
            .by_key(key)
            .map(|row| row.workspace.clone())
        else {
            return Effect::None;
        };
        let effect = self.leave();
        self.choose_workspace(workspace);
        self.focus = None;
        effect
    }

    /// Switches the conversation and the panel to the card with `key`:
    /// the session on screen is left, lowered to `summary` when held at
    /// `full`, then the card's session opens as one from home does, and
    /// the card scrolls into view. The approval panel and the key map do
    /// not stop it; a crashed card's session resumes on its `subscribe`.
    /// Nothing happens with the link not up, while a `start` waits, for a
    /// key naming no row, or for the session already on screen. A switch
    /// drops rail focus: the rail shows the new session on screen.
    fn switch_to(&mut self, key: u64) -> Effect {
        self.clear_rail_focus();
        if !self.outbox.is_up() || matches!(self.phase, Phase::Pending { .. }) {
            return Effect::None;
        }
        let Some(row) = self.home.sessions.by_key(key) else {
            return Effect::None;
        };
        if self.session() == Some(&row.id) {
            return Effect::None;
        }
        // Opening an unreadable row gives home's notice and opens
        // nothing, so the session on screen stays.
        if row.state == State::Unreadable {
            return self.open_entry(key);
        }
        // A switch to a waiting card opens its request when it arrives.
        let arrival = row.status.as_ref().and_then(|status| {
            if let SessionState::Waiting { waiting } = &status.state {
                Some((row.id.clone(), waiting.request_id.clone()))
            } else {
                None
            }
        });
        let returned = self.launch_hold.holding();
        let mut lines = sent(self.leave());
        // Opening the card clears the box, so a message the leave just put
        // back there is kept past it.
        let returned = returned.then(|| std::mem::take(&mut self.draft));
        lines.extend(sent(self.open_entry(key)));
        if let Some(draft) = returned {
            self.draft = draft;
        }
        self.rail_state.reveal = Some(key);
        self.rail_state.arrival = arrival;
        Effect::Send(lines)
    }

    /// Scrolls the rail by one card: the stored offset clamps to the rows
    /// past the rail's height first, so a grown screen moves on the first
    /// wheel; down goes to the next card's top, up to the previous one's,
    /// both clamped to that end.
    pub(super) fn scroll_rail(&mut self, up: bool) {
        let Some(rail) = self.chrome.drawn_layout().and_then(|layout| layout.rail()) else {
            return;
        };
        let rows = rows(self, rail.width);
        let max = rows.len().saturating_sub(usize::from(rail.height));
        let clamped = self.rail_state.scroll.min(max);
        let mut starts = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.start.is_some())
            .map(|(at, _)| at);
        let next = if up {
            starts.rfind(|at| *at < clamped).unwrap_or(0)
        } else {
            starts.find(|at| *at > clamped).unwrap_or(max)
        };
        self.rail_state.scroll = next.min(max);
    }
}

/// The card a stop belongs to: a card's own key, a "+" or "N ✓" its
/// group's first card's key, a "×" its card's key.
fn spot_key(spot: Spot) -> u64 {
    match spot {
        Spot::Card(key) | Spot::Dismiss(key) | Spot::Start(key) | Spot::Done(key) => key,
    }
}

/// The lines an effect sends; none for any other effect. Tracked
/// lines unwrap to their lines: the callers pass session lines, which
/// settle by parsing as before.
fn sent(effect: Effect) -> Vec<String> {
    match effect {
        Effect::Send(lines) => lines,
        Effect::SendTracked(sents) => sents.into_iter().map(|sent| sent.line).collect(),
        Effect::None
        | Effect::Quit
        | Effect::ListFiles
        | Effect::Search { .. }
        | Effect::Editor { .. }
        | Effect::Copy(_)
        | Effect::FindPause { .. }
        | Effect::OpenLink(_)
        | Effect::ReadImage(_)
        | Effect::Feedback { .. }
        | Effect::ExitTracked(_)
        | Effect::OpenFile(_) => Vec::new(),
    }
}

#[cfg(test)]
#[path = "rail_tests.rs"]
mod tests;
