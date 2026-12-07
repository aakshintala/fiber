//! State for one extension-owned view or overlay opened by a TUI handler.

use contract::SessionId;
use serde_json::Value;

/// One extension-owned surface, with the handler's unmodified value.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct OpenSurface {
    /// The extension that registered the slot.
    pub(crate) extension: String,
    /// The full registered slot name.
    pub(crate) slot: String,
    /// The handler's value table, copied without transformation.
    pub(crate) value: Value,
    /// The session on screen when this surface opened.
    pub(crate) session: Option<SessionId>,
}

impl OpenSurface {
    /// Whether this is an extension-owned swapped view.
    pub(crate) fn is_view(&self) -> bool {
        self.slot.starts_with("view:")
    }

    /// Whether this is an extension-owned floating overlay.
    pub(crate) fn is_overlay(&self) -> bool {
        self.slot.starts_with("overlay:")
    }
}

/// At most one extension-owned view or overlay is active.
#[derive(Debug, Default)]
pub(crate) struct State {
    active: Option<OpenSurface>,
}

impl State {
    /// The currently open surface.
    pub(crate) fn active(&self) -> Option<&OpenSurface> {
        self.active.as_ref()
    }

    /// Opens or replaces one registered extension surface.
    pub(crate) fn open(
        &mut self,
        extension: String,
        slot: String,
        value: Value,
        session: Option<SessionId>,
    ) -> bool {
        if !(slot.starts_with("view:") || slot.starts_with("overlay:")) {
            return false;
        }
        if let Some(active) = self.active.as_mut()
            && active.extension == extension
            && active.slot == slot
        {
            active.value = value;
            return true;
        }
        self.active = Some(OpenSurface {
            extension,
            slot,
            value,
            session,
        });
        true
    }

    /// Closes the current surface and returns it for cache/focus cleanup.
    pub(crate) fn close(&mut self) -> Option<OpenSurface> {
        self.active.take()
    }

    /// Closes an overlay when the session on screen no longer matches.
    pub(crate) fn close_overlay_on_session_change(&mut self, session: Option<&SessionId>) -> bool {
        let changed = self
            .active
            .as_ref()
            .is_some_and(|active| active.is_overlay() && active.session.as_ref() != session);
        if changed {
            self.close();
        }
        changed
    }
}

use super::{App, Effect, Surface};
use crate::ext::{HandlerResult, ValueInput};
use crate::keys::Key;

impl App {
    /// Whether an extension-owned view currently takes the conversation.
    pub(crate) fn extension_view_open(&self) -> bool {
        self.extension_surface
            .active()
            .is_some_and(OpenSurface::is_view)
    }

    /// Whether an extension-owned overlay currently floats above content.
    pub(crate) fn extension_overlay_open(&self) -> bool {
        self.extension_surface
            .active()
            .is_some_and(OpenSurface::is_overlay)
    }

    /// The active view's full slot and projected renderer input.
    pub(crate) fn extension_view_input(&self, flat: bool) -> Option<(String, ValueInput)> {
        let active = self
            .extension_surface
            .active()
            .filter(|surface| surface.is_view())?;
        Some((
            active.slot.clone(),
            ValueInput::new(
                serde_json::json!({"value": active.value, "flat": flat}),
                flat,
            ),
        ))
    }

    /// The active extension surface's identity and value, for drawing.
    pub(crate) fn extension_surface(&self) -> Option<&OpenSurface> {
        self.extension_surface.active()
    }

    /// Opens or replaces an extension-owned view or overlay and gives it
    /// focus, closing only the built-in swapped view that cannot remain
    /// underneath a swapped extension view.
    pub(crate) fn open_extension_surface(
        &mut self,
        extension: String,
        slot: String,
        value: Value,
    ) -> bool {
        let session = self.session().cloned();
        let replacing = self
            .extension_surface
            .active()
            .is_some_and(|active| active.extension == extension && active.slot == slot);
        if !self.extension_surface.open(extension, slot, value, session) {
            return false;
        }
        if replacing {
            return true;
        }
        self.focus = None;
        self.keyboard.close_keymap();
        if self.extension_view_open() {
            self.keyboard.close_screen();
            self.model_picker.close();
            self.close_config_view();
            self.close_session_view();
        }
        true
    }

    /// Closes the extension surface, if present.
    pub(crate) fn close_extension_surface(&mut self) -> bool {
        self.extension_surface.close().is_some()
    }

    /// Applies a callback result. A close result is valid only when it
    /// names the extension surface whose own input handler ran.
    pub(super) fn apply_handler_result(
        &mut self,
        result: HandlerResult,
        owner: Option<(&str, &str)>,
    ) -> bool {
        match result {
            HandlerResult::Handled(handled) => handled,
            HandlerResult::Open {
                extension,
                slot,
                value,
            } => self.open_extension_surface(extension, slot, value),
            HandlerResult::Close { extension } => {
                let Some((owner_extension, owner_slot)) = owner else {
                    return false;
                };
                let matches = self.extension_surface.active().is_some_and(|active| {
                    active.extension == extension
                        && active.extension == owner_extension
                        && active.slot == owner_slot
                });
                matches && self.close_extension_surface()
            }
        }
    }

    /// Offers only Esc to an extension-owned view or overlay until the
    /// wider key-routing contract is implemented. Other keys stay with
    /// the terminal's established paths.
    pub(super) fn extension_surface_key(&mut self, key: &Key) -> Option<Effect> {
        if !matches!(
            self.top_surface(),
            Surface::ExtensionView | Surface::ExtensionOverlay
        ) {
            return None;
        }
        if *key == Key::Esc {
            self.close_extension_surface();
            self.edited();
            return Some(Effect::None);
        }
        Some(Effect::None)
    }

    /// Closes an overlay when the attached session changes.
    pub(crate) fn close_extension_overlay_on_session_change(
        &mut self,
        session: Option<&SessionId>,
    ) -> bool {
        self.extension_surface
            .close_overlay_on_session_change(session)
    }
}
