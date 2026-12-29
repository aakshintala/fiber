//! The `rewind` driver command (`docs/events.md`, "Rewind"): its refusals,
//! the point in this session's log or an ancestor's, and `rewound` as the
//! last line.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use contract::commands::RewindArgs;
use contract::events::EventKind;
use contract::events::{CommandResult, Event, Rewound};
use contract::inbox::{Ack, Delivery, Rejection};
use contract::{ActionId, Envelope, ErrorCode, Seq, SessionId};

use crate::inbox::{TurnInput, reject};
use crate::{Error, Loop};

/// `rewind` refused while a turn runs or one is about to start: rewind
/// once it ends.
pub(crate) const TURN_RUNNING: &str = "A turn is running; rewind once it ends.";

/// Every delivery refused once `rewound` is set: the session takes no more
/// commands.
pub(crate) const REWOUND_CLOSING: &str = "The session was rewound and takes no more commands.";

/// `rewind` on a delegate: its parent forks again instead.
const DELEGATE: &str = "A delegate cannot be rewound.";

/// `rewind` with no turn to rewind to.
const NO_TURN: &str = "This session has no turn to rewind to.";

/// The log whose lines the point counts in: this session's own log, or an
/// ancestor's on its `forked_from` chain.
pub(crate) struct Target {
    /// The session whose log `seq` counts in.
    pub(crate) session: SessionId,
    /// That session's directory.
    pub(crate) dir: PathBuf,
    /// The last line of that log this session's history holds; `None`
    /// holds all of it.
    pub(crate) bound: Option<u64>,
}

impl Loop {
    /// Takes `rewind` while idle (`docs/events.md`, "Rewind"): the refusals
    /// in order, then the optional summary, then the stop, then `rewound`
    /// as the last line, naming the minted new session and the point, and
    /// the new session's id as the answer. Every refusal before the
    /// optional summary leaves the log byte for byte as it was, mints
    /// nothing, starts nothing, and stops no job. A failed summary keeps
    /// only its turn and usage. On success the loop stops late-cost
    /// lookups and writes what settled, closes admission, stops every
    /// running job and writes each end that arrives, mints the new
    /// session, appends `rewound`, sets `rewound`, drains what came after,
    /// and only then accepts, so the acknowledgement is sent after
    /// `rewound` is written.
    pub(crate) fn take_rewind(
        &mut self,
        id: contract::CommandId,
        args: RewindArgs,
        ack: Ack,
        input: &TurnInput,
    ) -> Result<(), Error> {
        let Some((ack, own)) = self.open_transition(ack, input, TURN_RUNNING, DELEGATE)? else {
            return Ok(());
        };
        let (from_session, requested, summarise, at_end) = match &args {
            RewindArgs::Rewind {
                from_session_id,
                seq,
                summarise,
            } => (from_session_id.clone(), *seq, *summarise, false),
            RewindArgs::AtEnd => (None, None, false, true),
        };
        let target = match self.target(from_session.as_ref(), &own)? {
            Ok(target) => target,
            Err(rejection) => {
                (ack.0)(Err(rejection));
                return Ok(());
            }
        };
        let lines = log::read(&target.dir)?;
        let point = match point_for(&lines, &target, requested, at_end) {
            Ok(point) => point,
            Err(rejection) => {
                (ack.0)(Err(rejection));
                return Ok(());
            }
        };
        let summary = if summarise {
            match self.summarise(id, &target, point)? {
                Ok(summary) => Some(summary),
                Err(failure) => {
                    reject(
                        ack,
                        ErrorCode::SummaryFailed,
                        &format!("The summary could not be made: {}", failure.message),
                    );
                    return Ok(());
                }
            }
        } else {
            None
        };
        let new_session_id = self.stop_for_transition(Self::stop_jobs_for_rewind)?;
        // `rewound` names the point's session only for an ancestor point:
        // for this session's own point the key is absent.
        let from_session_id = (target.session != own).then(|| target.session.clone());
        let rewound = Event::Rewound(Rewound {
            new_session_id: new_session_id.clone(),
            seq: Seq(point),
            from_session_id,
            summary,
        });
        self.log.append(&rewound, None, None)?;
        self.summary.observe(&rewound, None);
        self.rewound = true;
        for delivery in self.deferred.drain(..) {
            refuse_after_rewound(delivery);
        }
        (ack.0)(Ok(Some(CommandResult::Rewind { new_session_id })));
        Ok(())
    }

    /// The checks `rewind` and `change_workspace` open with, in order: a
    /// closing loop, a turn about to start, a readable own log and a
    /// delegate. `None` once `ack` has been refused; otherwise `ack` and
    /// this session's own id. Nothing is written.
    pub(crate) fn open_transition(
        &self,
        ack: Ack,
        input: &TurnInput,
        turn_running: &str,
        delegate: &str,
    ) -> Result<Option<(Ack, SessionId)>, Error> {
        if self.closing {
            reject(ack, ErrorCode::Closing, crate::inbox::CLOSING);
            return Ok(None);
        }
        // A turn about to start: the drain already admitted a prompt or a
        // steer.
        if !input.pieces.is_empty() {
            reject(ack, ErrorCode::Busy, turn_running);
            return Ok(None);
        }
        // The pre-write check: a malformed line anywhere in the own log
        // refuses the command `log_corrupt` before any write.
        let own_lines = log::read(self.log.dir())?;
        let Some(first) = own_lines.first() else {
            return Err(Error::NoSessionStarted);
        };
        if first.kind() != EventKind::SessionStarted {
            return Err(Error::NoSessionStarted);
        }
        let Some(Event::SessionStarted(started)) =
            Event::from_envelope(first).map_err(Error::Unreadable)?
        else {
            return Err(Error::NoSessionStarted);
        };
        if started.parent.is_some() {
            reject(ack, ErrorCode::DelegateSession, delegate);
            return Ok(None);
        }
        Ok(Some((ack, first.session_id.clone())))
    }

    /// The stop before a transition's last line: writes what settled,
    /// closes admission, stops every running job with `stop_jobs` and mints
    /// the new session's id.
    #[allow(
        clippy::expect_used,
        reason = "mint appends exactly 16 lowercase hexadecimal digits to the prefix"
    )]
    pub(crate) fn stop_for_transition(
        &mut self,
        stop_jobs: fn(&mut Self) -> Result<(), Error>,
    ) -> Result<SessionId, Error> {
        self.write_last_settled()?;
        // No session message enters after this: one admitted before it and
        // still behind the command is dropped with the caller's drain.
        self.close_admission();
        self.close_extension_starts();
        stop_jobs(self)?;
        Ok(SessionId::parse(&crate::mint("s_")).expect("mint creates a valid session id"))
    }

    /// The log the point counts in: this session's own log, or the ancestor
    /// `from_session_id` names on its `forked_from` chain. A session off
    /// the chain is refused before it is opened, locked or read.
    fn target(
        &self,
        from_session: Option<&SessionId>,
        own: &SessionId,
    ) -> Result<Result<Target, Rejection>, Error> {
        // Absent, or this session's own id: the point is in this
        // session's own log.
        let from = from_session.filter(|from| *from != own);
        match from {
            None => Ok(Ok(Target {
                session: own.clone(),
                dir: self.log.dir().to_path_buf(),
                bound: None,
            })),
            Some(from) => {
                if SessionId::parse(from.as_str()).is_err() {
                    return Ok(Err(Rejection {
                        code: ErrorCode::InvalidArguments,
                        message: format!(
                            "{} is not a session id: one is `s_` followed by 16 lowercase hex digits.",
                            from.as_str()
                        ),
                    }));
                }
                let chain = log::history(self.log.dir())?;
                // The own log is the last segment: only an ancestor names
                // the point's log.
                let found = chain
                    .iter()
                    .rev()
                    .skip(1)
                    .find(|segment| segment.session_id == *from);
                match found {
                    Some(segment) => Ok(Ok(Target {
                        session: segment.session_id.clone(),
                        dir: segment.dir.clone(),
                        bound: segment.to.map(|to| to.0),
                    })),
                    None => Ok(Err(Rejection {
                        code: ErrorCode::InvalidArguments,
                        message: format!(
                            "Session {} is neither this session nor one it continues. To rewind it, send `rewind` for it through the hub.",
                            from.as_str()
                        ),
                    })),
                }
            }
        }
    }
}

/// Refuses `delivery` once `rewound` is set: every acknowledgement is
/// answered `closing`, everything else is dropped, and nothing is written.
/// A `moved` ending sets the same guard, so a move's late deliveries are
/// refused the same way (`docs/events.md`, "Change workspace").
pub(crate) fn refuse_after_rewound(delivery: Delivery) {
    match delivery {
        Delivery::Prompt(_, ack)
        | Delivery::ProposeNotes(_, ack)
        | Delivery::Steer(_, ack)
        | Delivery::SteerDrop(_, ack)
        | Delivery::Compaction(_, _, ack)
        | Delivery::Model(_, ack)
        | Delivery::Reload(ack)
        | Delivery::McpReconnect(_, ack)
        | Delivery::Name(_, ack)
        | Delivery::AddDirectory(_, ack)
        | Delivery::Sandbox(_, ack)
        | Delivery::Shell(_, ack)
        | Delivery::ShellStarted(_, _, ack)
        | Delivery::Credential(_, ack)
        | Delivery::Reply(_, ack)
        | Delivery::Close(ack)
        | Delivery::Resolved(_, ack)
        | Delivery::Message(_, ack)
        | Delivery::Rewind(_, _, ack) => reject(ack, ErrorCode::Closing, REWOUND_CLOSING),
        Delivery::ChangeWorkspace(_, _, ack) => reject(
            ack,
            ErrorCode::Closing,
            crate::rewind::workspace::MOVED_CLOSING,
        ),
        Delivery::Job(_)
        | Delivery::JobLine(_)
        | Delivery::ExtensionExec(_)
        | Delivery::Interaction(_)
        | Delivery::ExtensionLog(_)
        | Delivery::ExtensionJob(..)
        | Delivery::ExtensionUsage(_)
        | Delivery::DelegateUsage { .. }
        | Delivery::InnerCall(_)
        | Delivery::Cancelled => {}
    }
}

/// The point `requested` names in the point log's `lines`, or the default
/// point: the latest non-summary `turn_started` at or before the bound, minus one. The
/// point is a step boundary: the log holds a `turn_started` or a
/// `step_started` just after it, and no tool call before it is answered
/// after it (`docs/events.md`, "Rewind"). A point past the bound is not in
/// this session's history. With `at_end`, the point is the log's last line
/// as read at admission, with every tool call in the log answered.
pub(crate) fn point_for(
    lines: &[Envelope],
    target: &Target,
    requested: Option<Seq>,
    at_end: bool,
) -> Result<u64, Rejection> {
    if at_end {
        return end_point(lines);
    }
    match requested {
        None => {
            let mut latest = None;
            for line in lines.iter().filter(|line| {
                line.kind() == EventKind::TurnStarted
                    && target
                        .bound
                        .is_none_or(|to| line.seq.is_some_and(|seq| seq.0 <= to))
            }) {
                let event = Event::from_envelope(line).map_err(|error| Rejection {
                    code: ErrorCode::LogCorrupt,
                    message: error.to_string(),
                })?;
                if let Some(Event::TurnStarted(started)) = event
                    && !crate::reviewer::summary_turn(&started)
                {
                    latest = latest.max(line.seq.map(|seq| seq.0));
                }
            }
            match latest.and_then(|start| start.checked_sub(1)) {
                Some(point) => Ok(point),
                None => Err(Rejection {
                    code: ErrorCode::InvalidArguments,
                    message: NO_TURN.to_owned(),
                }),
            }
        }
        Some(seq) => {
            if target.bound.is_some_and(|to| seq.0 > to) {
                return Err(Rejection {
                    code: ErrorCode::NotStepBoundary,
                    message: format!(
                        "Line {} of session {} is not in this session's history.",
                        seq.0,
                        target.session.as_str()
                    ),
                });
            }
            boundary(lines, seq.0)
        }
    }
}

/// The end-of-log point (`at_end`, sent by `/fork`): the last durable
/// line's `seq` as read at admission. It needs no next line, but every
/// tool call in the log must be answered: each action id a
/// `tool_call_requested` or `tool_call_started` line names needs a
/// matching `tool_call_completed` line.
fn end_point(lines: &[Envelope]) -> Result<u64, Rejection> {
    let not_boundary = |reason: &str| Rejection {
        code: ErrorCode::NotStepBoundary,
        message: format!("The end of the log is not a step boundary: {reason}."),
    };
    let Some(last) = lines.last() else {
        return Err(not_boundary("the log holds no line"));
    };
    let Some(seq) = last.seq.map(|seq| seq.0) else {
        return Err(not_boundary("its last line has no recorded position"));
    };
    let mut completed = HashSet::new();
    for line in lines {
        if line.kind() == EventKind::ToolCallCompleted
            && let Some(action) = &line.action_id
        {
            completed.insert(action);
        }
    }
    for line in lines {
        if (line.kind() == EventKind::ToolCallRequested
            || line.kind() == EventKind::ToolCallStarted)
            && let Some(action) = &line.action_id
            && !completed.contains(action)
        {
            return Err(not_boundary("a tool call before it has no recorded result"));
        }
    }
    Ok(seq)
}

/// Whether `point` is a step boundary in `lines`: the log holds a
/// `turn_started` or a `step_started` just after it. A point with no
/// representable successor has no next line, so it is none.
fn boundary(lines: &[Envelope], point: u64) -> Result<u64, Rejection> {
    let refused = || Rejection {
        code: ErrorCode::NotStepBoundary,
        message: format!(
            "Line {point} is not a step boundary: the start of a turn, just after the person's input, or just after a batch of tool results."
        ),
    };
    let next = point.checked_add(1).and_then(|after| {
        lines
            .iter()
            .find(|line| line.seq.is_some_and(|seq| seq.0 == after))
    });
    match next {
        Some(line)
            if line.kind() == EventKind::TurnStarted || line.kind() == EventKind::StepStarted => {}
        _ => return Err(refused()),
    }
    // When each call was requested: a completion after the point answers
    // a call at or before it only when its request is there too.
    let mut requested_at: HashMap<&ActionId, u64> = HashMap::new();
    for line in lines {
        if line.kind() == EventKind::ToolCallRequested
            && let (Some(action), Some(seq)) = (&line.action_id, line.seq)
        {
            requested_at.insert(action, seq.0);
        }
    }
    for line in lines {
        if line.kind() == EventKind::ToolCallCompleted
            && line.seq.is_some_and(|seq| seq.0 > point)
            && let Some(action) = &line.action_id
            && requested_at.get(action).is_some_and(|at| *at <= point)
        {
            return Err(refused());
        }
    }
    Ok(point)
}

#[cfg(test)]
#[path = "command_tests.rs"]
mod tests;
