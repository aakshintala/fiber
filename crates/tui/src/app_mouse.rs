//! What a click does to the terminal's state (`docs/tui.md`, "Mouse and
//! hover").

use super::{App, Effect, Surface, Target};
use crate::app::rail::Spot;
use crate::keys::{Button, Key, Mouse, MouseKind};
use crate::mouse::{ClickRoute, Pointer, TargetId};
use ratatui::layout::{Position, Rect};
use std::time::Instant;

/// A wheel step over the conversation scrolls it this many rows: a
/// starting point, not a measurement (`docs/tui.md`, "Turns").
pub(super) const WHEEL_ROWS: usize = 3;

impl App {
    /// Handles one mouse report against the last frame's `targets`:
    /// every left press clears "Copied" and ends a finished attention
    /// title, then the press feeds the drag, the wheel, the selection
    /// and the pointer in order; a click's effect wins, then the wheel's,
    /// then the selection's (`docs/tui.md`, "Mouse and hover", "Getting
    /// the person's attention").
    #[cfg(test)]
    pub(crate) fn on_mouse(
        &mut self,
        mouse: &Mouse,
        targets: &[crate::mouse::Target],
        pointer: &mut Pointer,
        hover: bool,
        now: Instant,
    ) -> Effect {
        let result = self.on_mouse_inner(mouse, targets, pointer, hover, now);
        self.settle();
        result
    }

    /// Handles the route without settling; the caller owns the layout pass.
    pub(crate) fn on_mouse_inner(
        &mut self,
        mouse: &Mouse,
        targets: &[crate::mouse::Target],
        pointer: &mut Pointer,
        hover: bool,
        now: Instant,
    ) -> Effect {
        // Every left click, on a target or not, clears "Copied" and
        // ends a finished attention title (`docs/tui.md`, "Getting the
        // person's attention"); a click on `copy` sets it again.
        if mouse.kind == MouseKind::Press(Button::Left) {
            self.clear_copied();
            self.attention_seen();
            if let Some(effect) = self.outside_press(mouse, now) {
                Self::disarm_press(pointer, mouse, hover);
                return effect;
            }
        }
        self.on_drag_inner(mouse);
        let wheel = self.on_wheel_inner(mouse);
        let selected = self.on_select(mouse, targets);
        let clicked = pointer.on_mouse(mouse, targets, hover);
        // A click's effect wins, then the wheel's, then the selection's.
        // An extension click resolves against the same frame's targets:
        // a handled click consumes the route, anything else drains the
        // handler's notices and resumes the built-in candidate saved
        // under it. With no candidate the wheel and selection results
        // stand as before.
        let effect = match clicked {
            Some(TargetId::Extension(key)) => {
                match crate::mouse::click_route(targets, key, mouse.col, mouse.row) {
                    Some(route) => {
                        let (handled, effect) = self.extension_click(&route);
                        if handled {
                            return effect;
                        }
                        route
                            .fallback
                            .map_or(Effect::None, |id| self.on_click_inner(id))
                    }
                    None => Effect::None,
                }
            }
            Some(target) => self.on_click_inner(target),
            None => Effect::None,
        };
        if effect != Effect::None {
            effect
        } else if wheel != Effect::None {
            wheel
        } else {
            selected
        }
    }

    // The swallowed press holds no press: feeding the
    // pointer a release at its cell clears what no click
    // may later use, through the existing API, and always
    // returns `None`.
    // Deleting `kind` from the synthetic release replays the press with
    // no hit: both clear the same `pressed`, and the `pressed_at`
    // difference is unobservable because the next real press re-pairs
    // both fields.
    // debt: synthetic Release through the public API stays; switch to a Pointer disarm only if mouse.rs gains one (outside this ticket's fence).
    #[cfg_attr(false, mutants::skip)]
    fn disarm_press(pointer: &mut Pointer, mouse: &Mouse, hover: bool) {
        let _disarmed = pointer.on_mouse(
            &Mouse {
                kind: MouseKind::Release,
                ..*mouse
            },
            &[],
            hover,
        );
    }

    /// A left press starting outside the overlay on top's frame closes
    /// that overlay through the same path as Esc and goes no further:
    /// the press reaches none of the drag, the wheel, the selection,
    /// the pointer or the control under it (`docs/tui.md`, "Bindings").
    /// `None` when the press is no outside click on a closing surface.
    fn outside_press(&mut self, mouse: &Mouse, now: Instant) -> Option<Effect> {
        let top = self.top_surface();
        if !top.closes_on_outside_click() {
            return None;
        }
        let slab = match self.frames().slab_of(top) {
            Some(slab) => slab,
            // The offer's names query draws no frame: while it runs the
            // press lands nowhere rather than reaching the rows beneath.
            None if top == Surface::HooksOffer && self.hooks_offer_names().is_none() => {
                return Some(Effect::None);
            }
            None => return None,
        };
        if slab.contains(Position::new(mouse.col, mouse.row)) {
            return None;
        }
        // A shown selection never keeps the panel: Esc alone would
        // clear it first and leave a completion panel open, so the
        // click clears it before closing through the Esc path.
        self.clear_selection();
        Some(self.on_key_inner(Key::Esc, now))
    }

    /// Handles a click on `target` (`docs/tui.md`, "Bindings"): the badge
    /// reopens the approval queue, "↓ New messages below" jumps to the end,
    /// a conversation line opens or closes what it names, a code block's
    /// `copy` copies its code, a steering row is selected, its ✕ drops
    /// it, a notice opens whole, its ✕ dismisses it, "+N more" lists the
    /// notices, and a paste token opens in the editor as Ctrl+G on it does.
    /// A recall waiting for a page waits no more. A click clears "Copied".
    #[cfg(test)]
    pub(crate) fn on_click(&mut self, target: TargetId) -> Effect {
        let result = self.on_click_inner(target);
        self.settle();
        result
    }

    /// Handles the route without settling; the caller owns the layout pass.
    pub(crate) fn on_click_inner(&mut self, target: TargetId) -> Effect {
        // A click drops the rail's focus, except the ✕ that dismisses:
        // the dismiss keeps the focus until its hub answer arrives.
        if !matches!(target, TargetId::Rail(Spot::Dismiss(_))) {
            self.clear_rail_focus();
        }
        self.history.cancel();
        self.copied = false;
        match target {
            TargetId::Badge => self.next_request(),
            TargetId::Link { .. } => self.follow_link(target),
            TargetId::FindCount => {
                self.open_results();
                Effect::None
            }
            TargetId::FindResult(at) => {
                self.jump_to_match(at);
                Effect::None
            }
            TargetId::Line(copy @ Target::Copy { .. }) => self.copy(copy),
            // A failed login offers the login view (`docs/tui.md`, "Turns").
            TargetId::Line(Target::Login) => self.open_config_view(super::ConfigView::Login),
            // An image's line opens in the system viewer
            // (`docs/tui.md`, "Images").
            TargetId::Line(Target::Image(id)) => self.view_image(id),
            TargetId::Line(Target::CallView(id)) => {
                // A click on the more row opens the call's whole view.
                self.open_session_view(super::SessionView::Call(id))
            }
            TargetId::Line(line) => {
                // A click on the pinned row closes what it opened and
                // scrolls the closed row to the top; any other line
                // click only opens or closes.
                if let Some(pin) = self.pinned_row().filter(|pin| pin.target == line) {
                    self.open_inner(line);
                    // The covered row is gone with the closed output:
                    // the closed header keeps its focus stop, so land it
                    // on the top row.
                    self.jump_inner(pin.row);
                } else {
                    self.open_inner(line);
                }
                Effect::None
            }
            TargetId::NewBelow => {
                self.screen.follow();
                Effect::None
            }
            TargetId::Steering(at) => {
                self.select_steering(at);
                Effect::None
            }
            TargetId::DropSteering(at) => self.drop_steering(at),
            TargetId::Notice(id) => {
                if self.notices.text(id) == Some(crate::editor::NO_EDITOR) {
                    self.open_config_view_on(crate::app::ConfigView::Settings, Some("tui.editor"))
                } else {
                    self.open_notice(id);
                    Effect::None
                }
            }
            TargetId::DismissNotice(id) => {
                self.dismiss_notice(id);
                Effect::None
            }
            TargetId::MoreNotices => {
                self.open_more_notices();
                Effect::None
            }
            TargetId::CloseOverlay => {
                self.close_overlay();
                Effect::None
            }
            TargetId::Home(spot) => self.home_click(spot),
            TargetId::Offer(spot) => self.offer_click(spot),
            TargetId::KeymapTab(at) => {
                self.keyboard.select_keymap_tab(at);
                Effect::None
            }
            TargetId::Form(spot) => self.form_click(spot),
            TargetId::Approval(choice) => self.approval_click(choice),
            TargetId::View(crate::swapped::Spot::Esc) => self.route_key(Key::Esc, None),
            TargetId::View(spot) if self.keys_screen_open() => self.keys_screen_click(spot),
            TargetId::View(spot) if self.model_picker_open() => self.model_picker_click(spot),
            TargetId::View(spot) if self.session_view_open() => self.session_view_click(spot),
            TargetId::View(spot) => self.config_view_click(spot),
            TargetId::Panel(spot) => self.panel_click(spot),
            TargetId::Item(spot) => self.item_click_inner(spot),
            TargetId::Rail(spot) => self.rail_click(spot),
            TargetId::Token(number) => self.open_token(number),
            TargetId::Turn(_) => Effect::None,
            // The interrupt targets click like ⌥I: `cancel` of the turn on
            // screen, only while it runs and the terminal is connected.
            TargetId::Interrupt => self.interrupt_turn(),
            TargetId::Extension(key) => {
                // Only the mouse route pairs a press and release; any
                // other path reaching here resolves the key against the
                // last drawn frame and shares the route below.
                let route = self
                    .stops
                    .iter()
                    .find(|target| target.id == TargetId::Extension(key))
                    .and_then(|target| {
                        crate::mouse::click_route(&self.stops, key, target.rect.x, target.rect.y)
                    });
                match route {
                    Some(route) => {
                        let (_, effect) = self.extension_click(&route);
                        effect
                    }
                    None => Effect::None,
                }
            }
        }
    }

    /// Routes one paired extension click through the slot's `on_click`
    /// handler and drains its pending notices. The answer is whether
    /// the handler handled it, independent of the effect: handled
    /// consumes the route, and only not-handled enters the built-in
    /// body. A released key, or a missing renderer, names nothing, so
    /// the click stays unhandled.
    pub(super) fn extension_click(&mut self, route: &ClickRoute) -> (bool, Effect) {
        let Some((extension, slot, id)) = self.screen.pages().ext.cache.click_target(route.id)
        else {
            return (false, Effect::None);
        };
        if slot == "approval" {
            return (true, self.approval_click_id(&id));
        }
        if slot == "question_form" {
            let Some(spot) = crate::approvals::form::Form::choice_from_id(&id) else {
                return (true, Effect::None);
            };
            return (true, self.form_click(spot));
        }
        if slot == "repository_offer" {
            return (true, self.offer_click_id(&id));
        }
        let Some(renderer) = self.handle.get() else {
            return (false, Effect::None);
        };
        let session = self.session().cloned();
        let halves = session
            .as_ref()
            .and_then(|session| self.screen.pages().halves_for(session));
        let ctx = crate::ext::SessionCtx {
            session_id: session,
            halves,
        };
        let owner = self
            .extension_surface()
            .filter(|active| active.extension == extension && active.slot == slot)
            .map(|active| (active.extension.clone(), active.slot.clone()));
        let result = renderer.on_click_result(&ctx, &slot, &id);
        for (code, text) in renderer.take_pending() {
            self.push_notice(contract::ErrorCode::from_name(&code), text);
        }
        let owner = owner
            .as_ref()
            .map(|(extension, slot)| (extension.as_str(), slot.as_str()));
        let handled = self.apply_handler_result(result, owner);
        (handled, Effect::None)
    }

    /// A built-in approval target, answering with the clicked choice.
    fn approval_click(&mut self, choice: crate::approvals::Choice) -> Effect {
        let key = self.queue.click_approval(choice);
        self.request_click_effect(key)
    }

    /// A validated approval-slot id, answering without calling extension `on_click`.
    fn approval_click_id(&mut self, id: &str) -> Effect {
        let key = self.queue.click_approval_id(id);
        self.request_click_effect(key)
    }

    /// Runs the request panel's built-in action for a click.
    fn request_click_effect(&mut self, key: Option<crate::approvals::PanelKey>) -> Effect {
        match key {
            Some(crate::approvals::PanelKey::Answer) => self.answer(),
            Some(crate::approvals::PanelKey::Decline) => self.decline(),
            Some(crate::approvals::PanelKey::Handled) | None => Effect::None,
        }
    }

    /// Puts the request the panel shows aside, as Esc does, so it waits on
    /// the badge. The `hover` jig's way to a badge from an events file.
    pub(crate) fn put_aside(&mut self) {
        self.queue.on_key(&Key::Esc);
        self.settle();
    }

    /// The mouse wheel scrolls what it is over (`docs/tui.md`, "Turns",
    /// "The panel", "The rail", "Layout", "Swapped views"): over the panel
    /// it scrolls only the panel, or over the Delegates card only that
    /// card; over the rail, only the rail; over a swapped view's rows it
    /// shifts that view's visible rows three a step, never the hidden
    /// conversation under it. Over the conversation's visible rows with
    /// no view over them it scrolls the conversation by [`WHEEL_ROWS`]
    /// rows, but only while a session is on screen. Over the header or
    /// below the conversation it scrolls not at all. The one send a
    /// paged view asks for comes back for the loop to send.
    #[cfg(test)]
    pub(crate) fn on_wheel(&mut self, mouse: &Mouse) -> Effect {
        let result = self.on_wheel_inner(mouse);
        self.settle();
        result
    }

    /// Handles the route without settling; the caller owns the layout pass.
    fn on_wheel_inner(&mut self, mouse: &Mouse) -> Effect {
        let up = match mouse.kind {
            MouseKind::WheelUp => true,
            MouseKind::WheelDown => false,
            MouseKind::Press(_) | MouseKind::Release | MouseKind::Motion | MouseKind::Drag(_) => {
                return Effect::None;
            }
        };
        let at = Position::new(mouse.col, mouse.row);
        let order = self.top_surfaces();
        let covered = |covers: &[Surface]| order.iter().any(|open| covers.contains(open));
        // The open report owns the wheel, ahead of the panel, the
        // conversation, home and the rail.
        if order.contains(&Surface::Report) {
            self.scroll_report_rows(!up, WHEEL_ROWS);
            return Effect::None;
        }
        // Feedback owns the wheel only over its slab; the open result
        // still consumes a wheel outside it rather than moving the screen
        // below.
        if self.top_surface() == Surface::Feedback {
            if crate::view::frame_of(self, Surface::Feedback).contains(at) {
                self.scroll_feedback_overlay(!up, WHEEL_ROWS);
            }
            return Effect::None;
        }
        // The hooks offer consumes the wheel while it is on top: its
        // names query draws no frame, so the wheel cannot reach the home
        // list, the panel or the rail. Once shown, the frame scrolls.
        if self.top_surface() == Surface::HooksOffer {
            if self
                .frames()
                .slab_of(Surface::HooksOffer)
                .is_some_and(|slab| slab.contains(at))
            {
                self.scroll_hooks_offer(!up, Some(WHEEL_ROWS));
            }
            return Effect::None;
        }
        // The workspace picker covers the home list and scrolls its own
        // rows only while the pointer is over its drawn slab.
        if self.top_surface() == Surface::WorkspacePicker {
            if self
                .frames()
                .slab_of(Surface::WorkspacePicker)
                .is_some_and(|slab| slab.contains(at))
            {
                self.scroll_picker(!up, WHEEL_ROWS);
            }
            return Effect::None;
        }
        // The notice overlay scrolls its whole text over the frame; the
        // quit and clear questions remain fixed choices.
        if self.top_surface() == Surface::Notice
            && crate::view::frame_of(self, Surface::Notice).contains(at)
        {
            self.scroll_notice_overlay(!up, Some(WHEEL_ROWS));
            return Effect::None;
        }
        if [Surface::Quit, Surface::Clear]
            .into_iter()
            .any(|frame| order.contains(&frame) && crate::view::frame_of(self, frame).contains(at))
        {
            return Effect::None;
        }
        if self
            .chrome()
            .drawn_layout()
            .and_then(|layout| layout.panel())
            .is_some_and(|panel| panel.contains(at))
        {
            self.wheel_panel(mouse.row, up);
        } else if let Some(effect) = self.wheel_swapped(up, at) {
            return effect;
        } else if self.session().is_some()
            && !covered(&[Surface::Keymap])
            && self.over_conversation(at)
        {
            self.scroll_conversation_inner(up);
        } else if self.on_home() && !covered(&[Surface::DeleteQuestion, Surface::WorkspacePicker]) {
            self.wheel_home_inner(up, at);
        }
        let over_rail = self
            .chrome()
            .drawn_layout()
            .and_then(|layout| layout.rail())
            .is_some_and(|rail| rail.contains(Position::new(mouse.col, mouse.row)));
        if over_rail {
            self.scroll_rail(up);
        }
        Effect::None
    }

    /// Routes a wheel to the top surface actually drawn at `at`: a swapped
    /// view's rows shift that view's visible rows three a step, Search
    /// and Completion swallow only inside their drawn slabs, the approval
    /// panel swallows inside its drawn rectangle, and Results and Offer
    /// take the wheel on their drawn rows. The wheel never reaches a
    /// surface not drawn at that cell, and never the hidden conversation
    /// under a covering view (`docs/tui.md`, "Swapped views"). `None`
    /// when no swapped, item, Offer or Results surface covers `at`, so
    /// the existing chain continues; `Some(Effect::None)` when the top
    /// drawn surface deliberately swallows the wheel.
    fn wheel_swapped(&mut self, up: bool, at: Position) -> Option<Effect> {
        // The rail keeps its owner ahead of every swapped route.
        if self
            .chrome()
            .regions()
            .rail
            .is_some_and(|rail| rail.contains(at))
        {
            return None;
        }
        // The approval panel owns its full drawn rectangle: the wheel
        // over it changes no choice and reaches neither the Offer rows
        // below it nor the conversation.
        if self
            .frames()
            .slab_of(Surface::Panel)
            .is_some_and(|slab| slab.contains(at))
        {
            return Some(Effect::None);
        }
        // Search draws after swapped views and owns the wheel without
        // scrolling. Completion moves its focused row by three displayed
        // body rows.
        if self
            .frames()
            .slab_of(Surface::Search)
            .is_some_and(|slab| slab.contains(at))
        {
            return Some(Effect::None);
        }
        if self.top_surface() == Surface::Completion
            && self
                .frames()
                .slab_of(Surface::Completion)
                .is_some_and(|slab| slab.contains(at))
        {
            self.scroll_completion(!up, Some(WHEEL_ROWS));
            return Some(Effect::None);
        }
        // The key map replaces the swapped view over the full content
        // area and swallows there: the whole area on home, the
        // conversation column attached. Its noted slab lies inside the
        // conversation it is drawn in, so testing the slab adds only
        // equivalent mutants on equality (removed).
        if self.keymap_top().is_some() {
            // The whole screen is the map's, on home and attached alike.
            return Some(Effect::None);
        }
        // Attached, a swapped view takes the conversation area; on home
        // it takes the whole screen. No session is attached, even while
        // a covering surface makes `on_home` false.
        let home = self.session().is_none();
        let panel_covers_home = home && self.frames().slab_of(Surface::Panel).is_some();
        let over_swapped = if panel_covers_home {
            self.over_conversation(at)
        } else {
            home || self.over_conversation(at)
        };
        if self.swapped_view_open() && over_swapped {
            // The notice overlay's slab wins over the `/keys` screen:
            // the wheel over it is swallowed, never the list under it.
            if self.keys_screen_open()
                && let Some(slab) = self.frames().slab_of(Surface::Notice)
                && slab.contains(at)
            {
                return Some(Effect::None);
            }
            let effect = if self.model_picker_open() {
                self.model_picker_wheel(up)
            } else if self.config_view_open() {
                self.config_view_wheel(up)?
            } else if self.keys_screen_open() {
                self.keys_screen_wheel(up)
            } else if self.session_view_open() {
                self.session_view_wheel(up)?
            } else {
                return None;
            };
            return Some(effect);
        }
        // The item view lies below swapped views in the draw stack. Its
        // non-scrolling header swallows the wheel; a Fiber transcript
        // scrolls only over its body. Other item states swallow it too.
        if self.item_open() {
            if !self.over_conversation(at) {
                return None;
            }
            let content_top = crate::view::placement(self).map_or_else(
                || {
                    self.chrome()
                        .drawn_layout()
                        .map_or(0, |layout| layout.column().y)
                },
                |placement| placement.conversation(self).y,
            );
            let header_rows =
                crate::view::item::ITEM_HEADER_ROWS.min(self.conversation_area_height());
            if usize::from(at.y.saturating_sub(content_top)) < header_rows {
                return Some(Effect::None);
            }
            if self.item_transcript() {
                self.scroll_conversation_inner(up);
            }
            return Some(Effect::None);
        }
        // Offer is drawn before Results and therefore owns the wheel
        // when both states are open; otherwise Results takes its rows.
        if self.offer_open() && self.over_conversation(at) {
            return self.offer_wheel(up);
        }
        if self.results_open() && self.over_conversation(at) {
            return self.results_wheel(up);
        }
        None
    }

    /// Whether `at` is over the conversation's visible rows: the
    /// conversation column's columns, from its top for the conversation's
    /// height, the same rows the draw keeps for the conversation
    /// (`view.rs`, `render`). An attached item's header rows count: the
    /// wheel over them is the item's, never the conversation's.
    fn over_conversation(&self, at: Position) -> bool {
        if let Some(placement) = crate::view::placement(self) {
            return placement.conversation(self).contains(at);
        }
        let height = self.conversation_area_height();
        let (left, width, top) = match self.chrome().layout() {
            Some(layout) => (layout.column().x, layout.column().width, layout.column().y),
            None => (0, self.screen.width(), 0),
        };
        let in_column = usize::from(at.x) >= usize::from(left)
            && usize::from(at.x).saturating_sub(usize::from(left)) < usize::from(width);
        let in_rows = usize::from(at.y) >= usize::from(top)
            && usize::from(at.y).saturating_sub(usize::from(top)) < height;
        in_column && in_rows
    }

    /// Scrolls the conversation by [`WHEEL_ROWS`] rows, as PageUp and
    /// PageDown scroll by a screen (`docs/tui.md`, "Turns"): up pauses
    /// following, down resumes it at the bottom, and past the top the next
    /// frame pages history in, as `settle` and `needs` already do for a
    /// page (`docs/tui.md`, "History and paging"). While an opening pass
    /// runs, the screen stays as it was, so the wheel step is dropped.
    fn scroll_conversation_inner(&mut self, up: bool) {
        if self.pass_open() {
            return;
        }
        let height = self.conversation_height();
        self.screen.scroll_rows(up, WHEEL_ROWS, height);
    }

    /// Scrolls home's session list by [`WHEEL_ROWS`] rows when `at` is
    /// over its rows, clamped to the rows past its window, a modal
    /// question or picker winning over the list (`docs/tui.md`,
    /// "The session list"). The focus stays where it is: the frame
    /// pulls a focused row outside the window into view.
    fn wheel_home_inner(&mut self, up: bool, at: Position) {
        let Some(screen) = self.home_screen() else {
            return;
        };
        let area = Rect::new(0, 0, self.screen.width(), self.screen.height());
        let (rect, max) = crate::view::list_window(self, &screen, area);
        if !rect.contains(at) {
            return;
        }
        let next = if up {
            self.home_list_scroll().saturating_sub(WHEEL_ROWS)
        } else {
            self.home_list_scroll().saturating_add(WHEEL_ROWS).min(max)
        };
        self.set_home_list_scroll(next);
    }
}

#[cfg(test)]
#[path = "app_mouse_tests.rs"]
mod tests;
