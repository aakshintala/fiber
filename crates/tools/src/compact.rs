//! The `compact` tool (`docs/compaction.md`, "A tool"): the model restarts its
//! context from a note it writes as the argument.

use contract::emit::Emit;
use contract::events::Control;
use contract::provider::ToolDefinition;
use contract::tool::{Cancel, Effects, EffectsError, Output, Tool};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::tool_util::{errored, no_effects};

/// The call's arguments, checked against the schema before the call runs.
#[derive(Debug, Deserialize)]
struct Args {
    note: String,
}

/// Restarts the model's context from `note`. It declares no effects, so it is
/// never reviewed, and its result has no content: it carries only
/// `control.compact`, which the loop acts on.
pub struct Compact;

impl Tool for Compact {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "compact".to_owned(),
            description: "Restarts your context from the note you give. Kept messages with \
                 their replies, running jobs and loaded skills come along with the note. Write \
                 the note so a fresh agent can continue the work: refer to specs, issues, \
                 commits and files by path or URL instead of copying them, and leave out \
                 secrets. The next request misses the prompt cache, because it starts from \
                 the note."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note": {
                        "type": "string",
                        "description": "The note: what the next context needs to continue."
                    }
                },
                "required": ["note"],
                "additionalProperties": false
            }),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, arguments: &Map<String, Value>) -> Result<Effects, EffectsError> {
        let _args: Args =
            crate::tool_util::arguments(arguments).map_err(EffectsError::Arguments)?;
        Ok(no_effects())
    }

    fn run(
        &self,
        arguments: &Map<String, Value>,
        _cancel: &dyn Cancel,
        _emit: &dyn Emit,
    ) -> Output {
        match crate::tool_util::parsed::<Args>(arguments) {
            Ok(Args { note }) => Output {
                control: Some(Control {
                    compact: Some(note),
                    questions: None,
                    skill: None,
                    name: None,
                }),
                ..Output::default()
            },
            Err(error) => errored(error),
        }
    }

    fn compaction_note(&self, arguments: &Map<String, Value>) -> Option<String> {
        crate::tool_util::parsed::<Args>(arguments)
            .ok()
            .map(|Args { note }| note)
    }

    fn guidelines(&self) -> Option<String> {
        crate::guidelines::of("compact")
    }
}

#[cfg(test)]
#[path = "compact_tests.rs"]
mod tests;
