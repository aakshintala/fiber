//! The step boundary after a step's calls completed: a call's
//! `control.questions` ends the turn (`docs/tools.md`, "What a result
//! carries"). The loop reads the field, never which tool set it.

use contract::TurnId;
use contract::events::{TurnCompleted, TurnOutcome};

use crate::{Error, Loop};

impl Loop {
    /// The headless block-budget exhaustion, if any, as the turn's end:
    /// the budget ends the turn `failed` with code `blocked`, with no
    /// questions, before questions are processed
    /// (`docs/permissions.md`, "Headless"). Every site that calls
    /// [`Loop::after_calls`] checks this first, so the sites cannot drift.
    pub(crate) fn take_blocked_end(&mut self) -> Option<TurnCompleted> {
        let error = self.turn_blocked.take()?;
        Some(crate::ended(TurnOutcome::Failed, Some(error)))
    }

    /// Collects the questions the step's completed calls set and, when any
    /// were asked, takes the queued subdirectory lines; runs the tools'
    /// compaction; writes the taken lines unless a compaction ran; returns the
    /// turn's end when questions were asked. Both are taken before the
    /// compaction, whose restart empties the step and replaces the
    /// instruction-file state. This ending builds no request, so the queued
    /// lines are written here, before `turn_completed`, rather than at a
    /// next step's start. After a compaction they belong to the old context:
    /// they are dropped, and a call that next touches the directory sends
    /// the file again (`docs/system-prompt.md`, "Subdirectory files").
    pub(crate) fn after_calls(&mut self, turn: &TurnId) -> Result<Option<TurnCompleted>, Error> {
        if let Some(failed) = self.take_compacted_too_often() {
            // The old context stays, so the queued lines are still its own.
            for event in self.changes.take_queued() {
                self.append(&event, turn, None)?;
            }
            return Ok(Some(failed));
        }
        let asked = self.compaction.carry.asked();
        if asked.is_empty() {
            self.compaction_from_tools(turn)?;
            return Ok(None);
        }
        let queued = self.changes.take_queued();
        if !self.compaction_from_tools(turn)? {
            for event in queued {
                self.append(&event, turn, None)?;
            }
        }
        let mut completed = crate::ended(TurnOutcome::Completed, None);
        completed.questions = Some(asked);
        Ok(Some(completed))
    }
}
