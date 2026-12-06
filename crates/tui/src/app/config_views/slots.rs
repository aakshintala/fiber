//! Projected inputs for configuration-family built-in view slots (`docs/tui.md`, "The slots").

use serde_json::json;

use super::{App, Open};
use crate::ext::ValueInput;

impl App {
    /// The open configuration view's slot and source-value input. Buffer
    /// views and the login overlays belong to other parts of the slot family.
    pub(crate) fn config_view_slot_input(&self, flat: bool) -> Option<(&'static str, ValueInput)> {
        let (slot, mut value) = match self.config_views.open.as_ref()? {
            Open::Settings(settings) => (settings.slot_name(), settings.slot_value()),
            Open::Tools(tools) => ("view:tools", tools.slot_value()),
            Open::Skills(skills) => ("view:skills", skills.slot_value()),
            Open::Rules(rules) => ("view:rules", rules.slot_value()),
            Open::Mcp(mcp) => ("view:mcp", mcp.slot_value()),
            Open::Credential(picker) => ("view:credential", picker.slot_value()),
            Open::Doctor(doctor) => ("view:doctor", doctor.slot_value()),
            Open::Login(_) | Open::Logout(_) => return None,
        };
        if let Some(fields) = value.as_object_mut() {
            fields.insert("flat".to_owned(), json!(flat));
        }
        Some((slot, ValueInput::new(value, flat)))
    }
}

#[cfg(test)]
#[path = "slots_tests.rs"]
mod tests;
