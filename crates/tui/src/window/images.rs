//! The chain's image ids: every image part is noted under its segment
//! session when its line is folded, live or on a page reload, so each
//! `(session, path)` draws under one id (`docs/tui.md`, "Images"). A
//! child of `window`, so it reads the pages' fields.

use contract::events::EventKind;
use contract::{Envelope, events::Event, events::InputItem};

use super::Pages;
use crate::image;

impl Pages {
    /// Shares the app's process-lifetime image ids with this page layout.
    pub(crate) fn set_image_ids(&mut self, ids: image::IdAllocator) {
        self.images.set_allocator(ids);
    }

    /// Notes every image part `envelope` carries under its segment
    /// session, handing each unseen `(session, path)` the next id; a
    /// pair already seen keeps its id, so a page dropped and folded
    /// again draws the same id.
    pub(super) fn note_images(&mut self, envelope: &Envelope) {
        match envelope.kind() {
            EventKind::TurnStarted | EventKind::ToolCallCompleted | EventKind::SteeringApplied => {}
            EventKind::FiberStarted
            | EventKind::FiberExited
            | EventKind::SessionStarted
            | EventKind::WorkspaceIdentified
            | EventKind::Rewound
            | EventKind::Moved
            | EventKind::StepStarted
            | EventKind::TurnCompleted
            | EventKind::SteeringQueue
            | EventKind::ShellCommand
            | EventKind::ShellCommandStarted
            | EventKind::ShellCommandDelta
            | EventKind::DirectoryAdded
            | EventKind::SessionNamed
            | EventKind::Archived
            | EventKind::Clients
            | EventKind::SessionStatus
            | EventKind::ContextAdded
            | EventKind::AssistantMessageStarted
            | EventKind::AssistantMessageDelta
            | EventKind::AssistantMessageCompleted
            | EventKind::TextCompleted
            | EventKind::ToolCallArgumentsDelta
            | EventKind::ReasoningStarted
            | EventKind::ReasoningDelta
            | EventKind::ReasoningCompleted
            | EventKind::ToolCallRequested
            | EventKind::ToolCallStarted
            | EventKind::ToolCallDelta
            | EventKind::PermissionRequested
            | EventKind::PermissionResolved
            | EventKind::InteractionRequested
            | EventKind::InteractionResolved
            | EventKind::RepositoryCodeOffered
            | EventKind::RepositoryCodeResolved
            | EventKind::UsageRecorded
            | EventKind::QuotaNoticed
            | EventKind::QuotaRearmed
            | EventKind::RetryScheduled
            | EventKind::Notice
            | EventKind::PreambleBuilt
            | EventKind::ModelChanged
            | EventKind::OpeningMessage
            | EventKind::InstructionFile
            | EventKind::DateChanged
            | EventKind::SkillsChanged
            | EventKind::CompactionStarted
            | EventKind::CompactionCompleted
            | EventKind::SkillsResent
            | EventKind::ContextNudged
            | EventKind::ReviewerKept
            | EventKind::McpServerFailed
            | EventKind::McpServerReady
            | EventKind::Reloaded
            | EventKind::ExtensionsLoaded
            | EventKind::ExtensionStateSet
            | EventKind::ExtensionStateUnset
            | EventKind::ExtensionUi
            | EventKind::ExtensionMessage
            | EventKind::ExtensionLog
            | EventKind::ExtensionExec
            | EventKind::ExtensionHello
            | EventKind::ExtensionRequest
            | EventKind::JobStarted
            | EventKind::DelegateStarted
            | EventKind::JobDelta
            | EventKind::JobLine
            | EventKind::DelegateFinished
            | EventKind::JobCompleted
            | EventKind::JobsPendingNotified
            | EventKind::KeeperStarted
            | EventKind::KeeperBound
            | EventKind::CommandAccepted
            | EventKind::CommandRejected
            | EventKind::ReviewerDisabled
            | EventKind::Unknown(_) => return,
        }
        let parts: Vec<image::Part> = match Event::from_envelope(envelope) {
            Ok(Some(Event::TurnStarted(started))) => started
                .input
                .iter()
                .filter_map(|input| {
                    if let InputItem::Message { content, .. } = input {
                        Some(image::parts(&envelope.session_id, content))
                    } else {
                        None
                    }
                })
                .flatten()
                .collect(),
            Ok(Some(Event::ToolCallCompleted(done))) => {
                image::parts(&envelope.session_id, &done.content)
            }
            Ok(Some(Event::SteeringApplied(applied))) => {
                image::parts(&envelope.session_id, &applied.content)
            }
            _ => Vec::new(),
        };
        for part in &parts {
            self.images.note(part);
        }
    }

    /// The image `id` names, on any page.
    pub(crate) fn image(&self, id: u32) -> Option<&image::Part> {
        self.images.parts.get(&id)
    }

    /// How the images size: the one line, or the inline grid with its
    /// cell size (`docs/tui.md`, "Images"). A flat page reports text:
    /// flat rendering never fetches (`docs/tui.md`, "Screen readers").
    pub(crate) fn image_sizing(&self) -> image::Sizing {
        if self.ext.flat {
            image::Sizing::Text
        } else {
            self.images.sizing
        }
    }

    /// Sets the image sizing, recounting when it changes, so paging
    /// counts the inline rows from the logged size without decoding any
    /// image (`docs/tui.md`, "Images").
    pub(crate) fn set_image_sizing(&mut self, sizing: image::Sizing) {
        if self.images.sizing == sizing {
            return;
        }
        self.images.sizing = sizing;
        self.recount();
    }

    /// Marks the image at `path` in `session` failed and recounts: its
    /// rows shrink to the one-line form, and no fetch asks for it again
    /// while the session's layout lives (`docs/tui.md`, "Images").
    pub(crate) fn fail_image(&mut self, session: &contract::SessionId, path: &str) {
        self.images.fail(session, path);
        self.recount();
    }

    /// Whether the image at `path` in `session` failed: one line, no
    /// refetch (`docs/tui.md`, "Images").
    pub(crate) fn image_failed(&self, session: &contract::SessionId, path: &str) -> bool {
        self.images.failed(session, path)
    }
}

#[cfg(test)]
#[path = "images_tests.rs"]
mod tests;
