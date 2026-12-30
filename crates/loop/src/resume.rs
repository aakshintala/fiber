//! Resuming a session (`docs/events.md`, "Resume"): rebuilding the loop's
//! state from the log and its configuration, nothing else. A suspended turn
//! (`fiber_exited` with `suspended_on`) re-raises its pending approval or
//! question under the same `request_id`, waits for a person's answer (or
//! refuses it as headless when no person can answer), finishes the turn,
//! and then runs the prompt as the next turn.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use contract::events::EventKind;
use contract::events::{
    DecidedBy, Decision, Event, FiberExited, Grant, JobCompleted, ModelSettings, Outcome,
    ToolCallCompleted, ToolCallRequested, TurnCompleted, TurnOutcome, UsageRecorded,
};
use contract::inbox::Delivery;
use contract::shapes::{Failure, Process};
use contract::{ActionId, Envelope, ErrorCode, GenerationId, JobId, SessionId, TurnId};

use crate::calls::{self, Asked, Decided};
use crate::cancel::Commit;
use crate::compaction::Carry;
use crate::completion::resolved;
use crate::jobs::OrphanEnd;
use crate::reviewer::Reviewed;
use crate::suspend::Pending;
use crate::{Error, Loop, Preamble, Session, Step};

/// The denial's reason for a request re-raised in a session nobody can
/// answer (`docs/events.md`, `permission_resolved`).
const NOBODY_TO_ANSWER: &str = "The session was resumed with nobody to answer.";

/// The own-log Fiber starts whose keeper completion has no matching finish.
/// Orphans follow their existing settle path; active jobs and already
/// delivered results are unchanged.
fn completed_delegates(
    starts: &[(JobId, SessionId)],
    completed: &HashSet<JobId>,
    finished: &HashSet<JobId>,
    orphans: &[JobCompleted],
) -> Vec<(JobId, SessionId)> {
    let orphan_ids: HashSet<_> = orphans.iter().map(|job| job.job_id.clone()).collect();
    starts
        .iter()
        .filter(|(job_id, _)| {
            completed.contains(job_id) && !finished.contains(job_id) && !orphan_ids.contains(job_id)
        })
        .cloned()
        .collect()
}

/// The decision line's reason for a call settled on resume: the settled
/// completion's first text part, naming the extension that refused it,
/// failed it, or rewrote it into arguments the tool rejects.
fn settled_reason(completed: &ToolCallCompleted) -> String {
    crate::conversation::text(&completed.content)
}

/// What a resume folds back over the session's chain of logs, root
/// first (`docs/events.md`, "Rewind"): the session, the root the cache
/// keys are built from, the workspace the own log's first
/// `session_started` recorded, the model the last `preamble_built` or
/// `model_changed` names, if any, and the session-wide state a resumed loop restores. The pass
/// also finds the window a resume reads: the lines from the last completed
/// compaction on (`docs/compaction.md`, "Resume").
pub struct Resumed {
    /// The own session's id, from its directory name: the diagnostic log
    /// and the reviewer key are built from it (`docs/prompt-cache.md`,
    /// "Rules for other areas").
    pub session: String,
    /// The root session's id, from its directory name: the cache keys are
    /// built from it (`docs/prompt-cache.md`, "Cache markers and keys").
    pub root: String,
    /// The first `session_started`'s workspace: a resumed session keeps it,
    /// wherever the resume runs (`docs/state.md`, "Sessions and resume").
    /// The own log's, when the session continues another.
    pub workspace: String,
    /// The model of the last `preamble_built` or `model_changed`; a
    /// `usage_recorded` names its call's model, which may be a delegate's
    /// or a reviewer's. A resume that starts the process rebuilds the
    /// conversation seeded from this reference, while the session runs on
    /// the per-run `--model` when one was given
    /// (`docs/model-routing.md`, "Choosing the model"). `None` when the log
    /// holds none.
    pub model: Option<String>,
    /// The last `preamble_built`'s credential label, or the last
    /// `model_changed`'s `after` one when it came later: the label a resumed
    /// session keeps, beating the configured one (`docs/model-routing.md`,
    /// "Which credential a session uses"). `None` when the log holds none.
    pub credential: Option<String>,
    /// The last `preamble_built`'s thinking, or the last
    /// `model_changed`'s `after.thinking` when it came later: a resumed
    /// session treats it as its own choice (`docs/model-routing.md`,
    /// "Thinking"). `None` when the log holds none.
    pub thinking: Option<String>,
    /// The settings the log last recorded: the last `preamble_built`'s, or
    /// the last `model_changed`'s `after` when it came later. `None` when
    /// the log holds neither.
    pub(crate) settings: Option<ModelSettings>,
    pub(crate) parent_runs: HashMap<JobId, crate::jobs::ParentRun>,
    /// The window's start, as a position in the chain: the segment and
    /// the `seq` the window starts at: the latest `turn_started` of the
    /// latest completed compaction's turn, before that compaction; the chain's
    /// start with no completed compaction, or none of its turn's
    /// `turn_started` lines.
    pub(crate) window: (usize, u64),
    /// How many lines the own log holds: the window ends there, before any
    /// line written after the pass.
    pub(crate) end: u64,
    /// The render state at the window start that the window's own lines do
    /// not rebuild: the jobs running and the session log's path.
    pub(crate) seed: Carry,
    /// Every `usage_recorded`, the whole session's.
    pub(crate) ledger: crate::usage::Ledger,
    /// Every grant a `permission_resolved` recorded.
    pub(crate) grants: Vec<Grant>,
    /// Every `directory_added` path, resolved, in log order: the
    /// session's added folders beside the workspace (`docs/events.md`,
    /// "`directory_added`"). A resume, fork or rewind restores them
    /// from the fold through the point it continues from.
    pub(crate) added: Vec<PathBuf>,
    /// What the model's context has seen, folded from the reserved
    /// `details.file_seen` on completed calls (`docs/tools.md`,
    /// "Stale files").
    pub(crate) seen_files: BTreeMap<PathBuf, u64>,
    /// Known hosts folded over the complete history chain.
    pub(crate) known_hosts: crate::known_hosts::KnownHosts,
    /// The reviewer's blocks this session.
    pub(crate) session_blocks: u64,
    pub(crate) no_reviewer_blocks: bool,
    /// The own session's consecutive reviewer-block run.
    pub(crate) consecutive: u64,
    /// What the reviewer is shown: the latest `reviewer_kept`'s messages,
    /// then what followed (`docs/permissions.md`, "At a compaction").
    pub(crate) reviewed: Vec<Reviewed>,
    /// The jobs started and never ended, each as its `orphaned` completion.
    pub(crate) orphans: Vec<JobCompleted>,
    /// Each orphaned job's delegate session, from the own log's
    /// Fiber-harness `delegate_started` lines, in no order: the orphan
    /// backfill resolves its jobs through this. Jobs with no mapping (another
    /// harness, a missing line) resolve to skip-and-continue.
    pub(crate) delegate_sessions: HashMap<JobId, SessionId>,
    /// Fiber delegate starts in the current run, in parent-log order.
    pub(crate) delegate_starts: Vec<(JobId, SessionId)>,
    /// Jobs whose current delegate run already wrote `delegate_finished`.
    pub(crate) delegate_finished: HashSet<JobId>,
    /// Jobs whose current run already wrote `job_completed`.
    pub(crate) completed_jobs: HashSet<JobId>,
    /// The settled finish's worktree inspection: `Some` on the
    /// session-process resume path, which reports the delegate's worktree
    /// at settle time; `None` (rewind, tests, any caller without a session
    /// process) settles with no worktree.
    pub settle_finish: Option<contract::jobs::FinishWorktree>,
    /// The repository's offers: the session's skips and the pending offer.
    pub(crate) offers: crate::offer::Folded,
    /// Whether the person's name pins the session: the fold of every
    /// `session_named` in the own log, in log order (`docs/tools.md`,
    /// "Naming the session").
    pub(crate) naming: crate::naming::Naming,
    pub(crate) fired: crate::quota_notice::Fired,
    /// The latest `preamble_built` in the chain: a rewound session sends
    /// it verbatim as its first request (`docs/events.md`, "Rewind").
    /// `None` when the chain holds none yet.
    pub(crate) preamble: Option<contract::events::PreambleBuilt>,
    /// The own log's `session_started.worktree`: the worktree the session
    /// runs in, when Fiber created one for it or for the session it
    /// continues (`docs/events.md`, `session_started`).
    pub worktree: Option<contract::shapes::Worktree>,
    /// The own log's first-line `session_started.supervised`: a resumed
    /// supervised session stays unanswerable (`docs/permissions.md`,
    /// "Supervised sessions"). Absent on old lines means false.
    pub supervised: bool,
    /// What an earlier process left open in the own segment: the requests
    /// and extension asks `fiber_exited` still reports. The ledger stays
    /// empty: each process reports its own calls (`docs/events.md`,
    /// `fiber_exited`).
    pub(crate) exit: crate::Summary,
}

impl Resumed {
    /// The requests and extension asks an earlier process left open: the
    /// summary `fiber_exited` reports from when the resume fails before a
    /// loop exists, so a signalled exit still names the approval and
    /// declines the asks (`docs/invocation.md`, "Shutdown").
    pub fn exit_seed(&self) -> crate::Summary {
        self.exit.clone()
    }

    /// The latest build's `/tools` answer: whether a built-in was off, and
    /// the names it declared. `None` before any build.
    pub fn listed_tools(&self) -> Option<(bool, std::collections::BTreeSet<String>)> {
        self.preamble.as_ref().map(|built| {
            let names = built.tools.iter().map(|tool| tool.name.clone()).collect();
            (built.built_in_off, names)
        })
    }

    /// Whether the latest build declared a tool named `name`.
    pub fn declares(&self, name: &str) -> bool {
        self.preamble
            .as_ref()
            .is_some_and(|built| built.tools.iter().any(|tool| tool.name == name))
    }

    /// Every folded `directory_added` path, in log order: what a delegate
    /// launch inherits from the parent's full history fold, and what a
    /// fresh spawn child seeds its loop from (`docs/events.md`,
    /// "`directory_added`").
    pub fn added(&self) -> &[PathBuf] {
        &self.added
    }

    /// What the model's context has seen: each resolved path the log's
    /// completed file calls recorded with its whole-file hash, the last
    /// hash-bearing entry winning (`docs/tools.md`, "Stale files"). A
    /// completed compaction clears it; a missing or malformed legacy entry
    /// creates nothing and erases nothing. The main crate seeds the
    /// session's file tools from this, and replay never touches disk bytes.
    pub fn seen_files(&self) -> &BTreeMap<PathBuf, u64> {
        &self.seen_files
    }

    /// Takes the jobs a keeper handed over out of the jobs this resume would
    /// mark `orphaned`: they run again, so their ends are the session's to
    /// deliver (`docs/events.md`, "Resume"). Only the named jobs leave the
    /// list; the replay, the delegate sessions, the usage ledger and the
    /// window are not touched, and a job not in the list is ignored.
    pub fn keep_jobs(&mut self, ids: &[JobId]) {
        self.orphans.retain(|orphan| !ids.contains(&orphan.job_id));
    }
}

/// Folds the log in the session directory `dir` over its chain, root
/// first (`docs/events.md`, "Rewind"): the session, the root, the
/// workspace, the model, the credential label, the session-wide state,
/// and the window a resume reads. A log with no `session_started` is
/// corrupt, as is a line that is not an envelope or a folded line whose
/// payload does not read as its kind.
pub fn resumed(dir: &Path) -> Result<Resumed, Error> {
    crate::history::fold(&log::history(dir)?)
}

/// A turn cut short on a pending approval or question: what the finishing
/// turn writes back under the same turn id (`docs/invocation.md`,
/// "Lifecycle").
pub(crate) struct Suspended {
    /// The cut-short turn, which the finishing turn completes.
    pub(crate) turn: TurnId,
    /// The pending request, re-raised with the same `request_id`.
    pub(crate) pending: Pending,
    /// The call the request was raised for.
    pub(crate) action: ActionId,
    /// The calls with `tool_call_requested` after the log's last
    /// `assistant_message_started` and no `tool_call_completed`, in
    /// request order, each with its request: the batch the finishing turn
    /// completes.
    pub(crate) batch: Vec<(ActionId, ToolCallRequested)>,
    /// The arguments the action started with and who rewrote them, from
    /// its `tool_call_started`: what a suspended question's call runs
    /// again with. `None` for an approval, and for a call that never
    /// started.
    pub(crate) started: Option<crate::before_tool::Started>,
    /// The finishing turn's permission timer, once its approval re-enters
    /// the permission order: process-local, never folded or serialized.
    /// `None` when folded, for an unchecked historic name, a settled hook
    /// refusal, or an already-started interaction. The segment it times
    /// ends at the resumed decision, before any run.
    pub(crate) permission: Option<Box<dyn Send>>,
}

/// The suspended turn `lines` describe, if any: the last line is a
/// `fiber_exited` with `suspended_on` naming a `permission_requested` that
/// has no `permission_resolved`, or an `interaction_requested` a resume may
/// raise again ([`crate::suspend::interaction_pending`]), whose turn has no
/// `turn_completed`, and whose action is in the suspended batch. Anything
/// else resumes as a cut-short turn: an interaction not logged
/// `resumes: true` is never raised again (`docs/events.md`, "Resume"). A
/// `suspended_on` naming a repository offer resumes no turn: the offer is
/// raised again by the offer step.
pub(crate) fn suspended(lines: &[Envelope]) -> Result<Option<Suspended>, Error> {
    let Some(last) = lines.last() else {
        return Ok(None);
    };
    let Some(event) = Event::from_envelope(last).map_err(Error::Unreadable)? else {
        return Ok(None);
    };
    let Event::FiberExited(exited) = event else {
        return Ok(None);
    };
    let Some(pending) = exited.suspended_on else {
        return Ok(None);
    };
    let mut found = None;
    for line in lines.iter().filter(|l| l.is_durable()) {
        let Some(event) = Event::from_envelope(line).map_err(Error::Unreadable)? else {
            continue;
        };
        if let Event::PermissionRequested(request) = &event
            && request.request_id == pending
        {
            let (Some(turn), Some(action)) = (line.turn_id.clone(), line.action_id.clone()) else {
                continue;
            };
            found = Some((request.clone(), turn, action));
        }
        if let Event::PermissionResolved(resolved) = &event
            && resolved.request_id.as_ref() == Some(&pending)
        {
            return Ok(None);
        }
    }
    let (request, turn, action) = match found {
        Some((request, turn, action)) => (Pending::Approval(request), turn, action),
        None => match crate::suspend::interaction_pending(lines, &pending)? {
            Some((asked, turn, action)) => (Pending::Interaction(asked), turn, action),
            None => return Ok(None),
        },
    };
    if lines.iter().any(|l| {
        l.is_durable() && l.kind() == EventKind::TurnCompleted && l.turn_id.as_ref() == Some(&turn)
    }) {
        return Ok(None);
    }
    let completed = crate::conversation::completed_actions(lines)?;
    // Starting at the message line itself is safe: it is an
    // `assistant_message_started`, never a `tool_call_requested`, so the
    // scan below skips it either way.
    let start = lines
        .iter()
        .rposition(|l| l.kind() == EventKind::AssistantMessageStarted)
        .unwrap_or(0);
    let mut batch = Vec::new();
    for line in lines.iter().skip(start) {
        // A call the provider ran is never given a result.
        if line.kind() != EventKind::ToolCallRequested
            || line.payload.contains_key("provider_item")
            || line.payload.contains_key("ran_by")
        {
            continue;
        }
        if let Some(id) = &line.action_id
            && !completed.contains(id)
            && !batch.iter().any(|(queued, _)| queued == id)
            && let Some(Event::ToolCallRequested(call)) =
                Event::from_envelope(line).map_err(Error::Unreadable)?
        {
            batch.push((id.clone(), call));
        }
    }
    if !batch.iter().any(|(id, _)| *id == action) {
        return Ok(None);
    }
    // What the action started with, for a suspended question's call to run
    // again with: its `tool_call_started`'s arguments and who rewrote
    // them. An approval's call is prepared again instead, so only an
    // interaction reads it. A started line with `arguments` but no
    // `changed_by` names nobody.
    let started = matches!(request, Pending::Interaction(_))
        .then(|| started_arguments(lines, &action))
        .transpose()?
        .flatten();
    Ok(Some(Suspended {
        turn,
        pending: request,
        action,
        batch,
        started,
        permission: None,
    }))
}

/// The action's `tool_call_started` arguments and who rewrote them, when
/// it started rewritten: `None` when it never started, or started as
/// asked.
fn started_arguments(
    lines: &[Envelope],
    action: &ActionId,
) -> Result<Option<crate::before_tool::Started>, Error> {
    let mut started = None;
    for line in lines.iter().filter(|l| l.is_durable()) {
        if line.kind() != EventKind::ToolCallStarted || line.action_id.as_ref() != Some(action) {
            continue;
        }
        let Some(Event::ToolCallStarted(call)) =
            Event::from_envelope(line).map_err(Error::Unreadable)?
        else {
            continue;
        };
        if let Some(arguments) = call.arguments {
            started = Some((arguments, call.changed_by.unwrap_or_default()));
        }
    }
    Ok(started)
}

impl Loop {
    /// Resumes the session `resumed` folded on `log`, which already holds
    /// the lock: the conversation is rebuilt from the window `resumed`
    /// found, across the chain it folds, with the fixed results for the calls a crash left without
    /// one, and the folds a new loop builds from nothing are restored. The
    /// window is the only part of the log read here, up to the line count
    /// the pass saw, so lines written since (`fiber_started` and the
    /// like) are not in it. Resume computes the settlement, usage backfill and
    /// recorded model settings but writes none of them: the run's first step
    /// writes settled orphan outcomes, then missing usage copies, then a
    /// possible `model_changed`, after builder-installed hooks are available.
    /// `session_started` is the first line's, and `seq` carries on. Everything
    /// a new loop runs on rides [`crate::Session`].
    pub fn resume(session: Session, resumed: Resumed) -> Result<Self, Error> {
        let mut session = session;
        let Resumed {
            session: session_id,
            root,
            window,
            end,
            seed: carry,
            ledger,
            grants,
            known_hosts,
            session_blocks,
            no_reviewer_blocks,
            consecutive,
            reviewed,
            orphans,
            parent_runs,
            delegate_sessions,
            delegate_starts,
            delegate_finished,
            completed_jobs,
            thinking,
            offers,
            naming,
            preamble,
            fired,
            settings,
            model: recorded_model,
            exit,
            supervised,
            settle_finish,
            ..
        } = resumed;
        let completed_delegates = completed_delegates(
            &delegate_starts,
            &completed_jobs,
            &delegate_finished,
            &orphans,
        );
        let mut lines = crate::history::read_window(&session.log, window, end)?;
        let kept = crate::kept::collect(&lines)?;
        // The suspended turn, if any: its batch stays open, so the rebuild
        // writes no fixed result for it; the finishing turn completes it.
        let halted = suspended(&lines)?;
        let open: HashSet<ActionId> = halted
            .as_ref()
            .map(|halted| halted.batch.iter().map(|(id, _)| id.clone()).collect())
            .unwrap_or_default();
        // The conversation, with the fixed results, and its length at the
        // last `assistant_message_started`: the previous request's end, for
        // the cache markers. Notices the log holds behind the open batch
        // are released after its results, as the finishing turn writes them.
        // The rebuild is seeded from the recorded model, so old reasoning
        // keeps its producer's stamp and a later request sends it only to
        // that model (`docs/loop.md`, "What the model is sent"); a log
        // holding no model falls back to the session's, as a rewind does.
        let replay = recorded_model
            .as_deref()
            .unwrap_or(session.model.reference.as_str());
        let (conversation, sent, held, carry) =
            crate::conversation::rebuild_and_sent(&lines, replay, &open, carry)?;
        // Registered where a new loop registers: a `Tool::definition()`
        // may read the log.
        let (tools, replaced) = calls::register(std::mem::take(&mut session.tools));
        let preamble_baseline = preamble
            .filter(|built| built.model == session.model.reference)
            .map(|built| Preamble::logged(&built, &tools));
        let workspace = PathBuf::from(&session.permissions.workspace);
        let workspace = workspace.canonicalize().unwrap_or(workspace);
        let credentials = crate::permission::resolved(session.permissions.credentials.clone());
        // A log that already holds an opening message keeps it: the
        // conversation rebuild renders it from the log, so the first turn
        // writes none. A log with none gets one at its first turn.
        // A completed compaction starts a new context, which needs a new
        // opening message: one the crash cut off is written at the next turn.
        let suspended_turn = halted.as_ref().map(|halted| halted.turn.clone());
        let mut counted = Vec::new();
        if suspended_turn.is_some() {
            counted.clone_from(&lines);
        }
        let mut opened = false;
        for line in &lines {
            if line.kind() == EventKind::OpeningMessage {
                opened = true;
            } else if line.kind() == EventKind::CompactionCompleted
                && line.payload.get("outcome").and_then(|v| v.as_str()) == Some("completed")
            {
                opened = false;
            }
        }
        // Only the current context's lines: a completed compaction starts the
        // tracked state afresh, as it does live.
        let context = if opened {
            let start = lines
                .iter()
                .rposition(|line| line.kind() == EventKind::OpeningMessage)
                .unwrap_or(0);
            Some(lines.split_off(start))
        } else {
            None
        };
        // A resumed delegate stays one: the first line's
        // `session_started` names its parent.
        let is_delegate = lines.first().is_some_and(|line| {
            line.kind() == EventKind::SessionStarted
                && line.payload.get("parent").is_some_and(|v| !v.is_null())
        });
        let mut resumed = Self::new(
            session,
            crate::Seed {
                reason: contract::events::PreambleReason::Resume,
                session: session_id,
                // The root session's id: every session on a rewind chain
                // shares the root's cache key (`docs/prompt-cache.md`,
                // "Cache markers and keys").
                root,
                suspended: halted,
                held,
                conversation,
                sent,
                tools,
                replaced,
                workspace,
                credentials,
                grants,
                known_hosts,
                reviewed,
                session_blocks,
                no_reviewer_blocks,
                consecutive,
                repository: crate::offer::State::resumed(offers),
                naming,
                fired,
                context,
                ledger,
                summary: exit,
                carry,
                chosen: thinking.and_then(|level| level.parse().ok()),
                mode: crate::Mode::of(is_delegate, supervised),
            },
        )?;
        if let Some(turn) = &suspended_turn {
            resumed.compaction.resume_turn(&counted, turn);
        }
        resumed.preamble_baseline = preamble_baseline;
        resumed.kept = kept;
        let (settled, backfill) = {
            let settled = resumed.settle_orphans(
                &delegate_sessions,
                &orphans,
                &completed_delegates,
                &parent_runs,
                settle_finish.as_ref(),
            )?;
            (
                settled,
                resumed.prepare_backfill(&delegate_sessions, &orphans, &completed_delegates)?,
            )
        };
        resumed.staged_orphans = crate::jobs::StagedTail {
            settled,
            backfill,
            settings,
        };
        Ok(resumed)
    }
}

/// How long a Busy writer-completion retry parks on the session clock:
/// a cheap lock retry, so the bound stays small on the real clock while
/// each fake-clock retry wakes on one advance.
const WRITER_RETRY: Duration = Duration::from_millis(50);

impl Loop {
    /// Prepares the delegate backfill (`docs/delegates.md`, "Lifetime"): the
    /// missing `usage_recorded` lines per mapped ended Fiber delegate, in
    /// orphan order, each delegate once, each delegate's lines in
    /// delegate-log order. Runs before `mark_orphans` or any other resume
    /// write, so the snapshots below precede every line this resume writes.
    /// Each delegate's snapshot is its final one: the old writer's
    /// completion edge is its released session lock, awaited below.
    fn prepare_backfill(
        &self,
        sessions: &HashMap<JobId, SessionId>,
        orphans: &[JobCompleted],
        completed_delegates: &[(JobId, SessionId)],
    ) -> Result<Vec<(SessionId, Vec<UsageRecorded>)>, Error> {
        let mut delegates = Vec::new();
        for orphan in orphans {
            if let Some(session) = sessions.get(&orphan.job_id)
                && !delegates.contains(session)
            {
                delegates.push(session.clone());
            }
        }
        for (_, session) in completed_delegates {
            if !delegates.contains(session) && self.delegate_ended(session)? {
                delegates.push(session.clone());
            }
        }
        if delegates.is_empty() {
            return Ok(Vec::new());
        }
        // One indexed pass over the parent's existing log: the ordered
        // already-copied records per generation. Only copies count: an own
        // line names no originator, so it is never a copy of a delegate's.
        let mut copied: HashMap<GenerationId, usize> = HashMap::new();
        for line in log::read(self.log.dir())? {
            if line.kind() != EventKind::UsageRecorded || !line.is_durable() {
                continue;
            }
            // A malformed line fails the history fold before this resume
            // runs; anything left that does not parse is skipped, as the
            // live tap skips it.
            let Ok(Some(Event::UsageRecorded(recorded))) = Event::from_envelope(&line) else {
                continue;
            };
            if recorded.origin_session_id.is_some() {
                *copied.entry(recorded.generation_id).or_default() += 1;
            }
        }
        let mut backfill = Vec::new();
        for session in delegates {
            backfill.push((session.clone(), self.missing_usage(&session, &copied)?));
        }
        Ok(backfill)
    }

    /// Resolves a mapped delegate session to its log directory: the
    /// session directory beside the own log. `None` when the own log
    /// has no parent directory or the delegate directory does not
    /// exist; callers keep their own missing-directory behavior.
    fn delegate_log_dir(&self, session: &SessionId) -> Option<PathBuf> {
        let home = self.log.dir().parent()?;
        let dir = home.join(session.as_str());
        if !log::dir_exists(&dir) {
            return None;
        }
        Some(dir)
    }

    /// The delegate's `usage_recorded` lines the parent log is missing, in
    /// delegate-log order: each generation's already-copied prefix skipped
    /// by ordered occurrence, never by comparing against the ledger's
    /// latest value. The ledger is not the copy-history index; it dedupes
    /// what these copies fold.
    fn missing_usage(
        &self,
        session: &SessionId,
        copied: &HashMap<GenerationId, usize>,
    ) -> Result<Vec<UsageRecorded>, Error> {
        let Some(dir) = self.delegate_log_dir(session) else {
            return Ok(Vec::new());
        };
        let mut skipped: HashMap<GenerationId, usize> = HashMap::new();
        let mut missing = Vec::new();
        for line in self.final_usage(&dir)? {
            if line.kind() != EventKind::UsageRecorded || !line.is_durable() {
                continue;
            }
            // A malformed line never reaches the loop live, so it never
            // reaches it here either: the delegate is kept, the line is not.
            let Ok(Some(Event::UsageRecorded(recorded))) = Event::from_envelope(&line) else {
                continue;
            };
            // Normalized exactly as live copying normalizes: the direct
            // delegate names itself only when the line names nobody, so a
            // grandchild's line still names the originator.
            let normalized = Self::normalize_copy(session, recorded);
            let at = skipped.entry(normalized.generation_id.clone()).or_default();
            if *at < copied.get(&normalized.generation_id).copied().unwrap_or(0) {
                *at += 1;
                continue;
            }
            missing.push(normalized);
        }
        Ok(missing)
    }

    /// Whether the delegate's latest run ended with `fiber_exited`.
    fn delegate_ended(&self, session: &SessionId) -> Result<bool, Error> {
        let Some(dir) = self.delegate_log_dir(session) else {
            return Ok(false);
        };
        Ok(Self::settle_exit(&self.final_usage(&dir)?, None).is_some())
    }

    /// The delegate log's final lines: waits out an old writer still
    /// holding the session lock, then reads under the held lock. `Busy`
    /// means the old writer may still append, so the loop parks through
    /// the injected clock and retries: neither an initial end of file nor
    /// an elapsed shutdown bound proves completion, while the held lock
    /// proves the writer is done, graceful or crashed. A dead writer's
    /// lock releases with it, so the wait always ends; shutdown observes
    /// the same edge, and no inbox delivery is consumed or reordered here,
    /// so an arriving cancellation still reaches the first turn as sent.
    /// The child log is only read, never written, truncated or appended
    /// to. A missing log or a failed read skips that delegate with its
    /// orphan marking standing; `Busy` is neither.
    fn final_usage(&self, dir: &Path) -> Result<Vec<Envelope>, Error> {
        let parker = std::sync::Arc::new(support::clock::Parker::new());
        let keeper: std::sync::Arc<dyn contract::clock::Wake> = parker.clone();
        self.log
            .clock()
            .subscribe(std::sync::Arc::downgrade(&keeper));
        loop {
            match log::try_hold(dir)? {
                log::Hold::Held(lock) => {
                    // Line by line, not one `read`: a corrupt line ends
                    // the readable log (as `log::lines` ends it), but the
                    // good prefix before it still backfills instead of
                    // the whole log reading as nothing.
                    let mut lines = Vec::new();
                    if let Ok(iter) = log::lines(dir) {
                        for result in iter {
                            let Ok(line) = result else {
                                break;
                            };
                            lines.push(line);
                        }
                    }
                    drop(lock);
                    return Ok(lines);
                }
                log::Hold::Busy => {
                    let seen = parker.generation();
                    let clock = self.log.clock();
                    parker.park(clock.as_ref(), Some(clock.now() + WRITER_RETRY), seen);
                }
            }
        }
    }

    /// Settles each orphan and completed-but-undelivered delegate from its
    /// own log (`docs/delegates.md`, "Lifetime"): in orphan order, one
    /// [`OrphanEnd`] per orphan, then one finish-only end per keeper-completed
    /// delegate whose result is still undelivered. Both paths require the
    /// delegate's current run to match the parent's current start. An orphan
    /// with no `delegate_sessions` entry, a missing delegate directory, or
    /// no matching `fiber_exited` keeps its orphaned completion; any other
    /// shape resolves from the exit line, as a live finish would. A
    /// keeper-completed job gets only its missing finish, after its existing
    /// completion. Shell jobs are unchanged: with no mapping they keep the
    /// orphaned completion.
    fn settle_orphans(
        &self,
        sessions: &HashMap<JobId, SessionId>,
        orphans: &[JobCompleted],
        completed_delegates: &[(JobId, SessionId)],
        parent_runs: &HashMap<JobId, crate::jobs::ParentRun>,
        finish: Option<&contract::jobs::FinishWorktree>,
    ) -> Result<Vec<OrphanEnd>, Error> {
        let mut settled = Vec::with_capacity(orphans.len());
        for orphan in orphans {
            let Some(session) = sessions.get(&orphan.job_id) else {
                settled.push(OrphanEnd::Orphaned(orphan.clone()));
                continue;
            };
            let Some(parent_run) = parent_runs.get(&orphan.job_id) else {
                settled.push(OrphanEnd::Orphaned(orphan.clone()));
                continue;
            };
            let started = parent_run.started.clone();
            let Some(dir) = self.delegate_log_dir(session) else {
                settled.push(OrphanEnd::Orphaned(orphan.clone()));
                continue;
            };
            let lines = self.final_usage(&dir)?;
            let Some(exited) = Self::settle_exit(&lines, Some(parent_run.count)) else {
                settled.push(OrphanEnd::Orphaned(orphan.clone()));
                continue;
            };
            let finished = self.settled_finish(&orphan.job_id, &dir, &lines, &exited, finish);
            let completed = Box::new(settle_completed(&orphan.job_id, &exited));
            if parent_run.finished {
                settled.push(OrphanEnd::FinishedAlready(completed));
            } else {
                settled.push(OrphanEnd::SettledForDelivery(finished, completed, started));
            }
        }
        // The keeper may have durably completed a delegate job before the
        // parent had a chance to write `delegate_finished`. Deliver only
        // those unmatched completed starts whose own delegate run exited.
        for (job_id, session) in completed_delegates {
            let Some(parent_run) = parent_runs.get(job_id) else {
                continue;
            };
            let started = parent_run.started.clone();
            let Some(dir) = self.delegate_log_dir(session) else {
                continue;
            };
            let lines = self.final_usage(&dir)?;
            let Some(exited) = Self::settle_exit(&lines, Some(parent_run.count)) else {
                continue;
            };
            let finished = self.settled_finish(job_id, &dir, &lines, &exited, finish);
            let completed = Box::new(settle_completed(job_id, &exited));
            settled.push(OrphanEnd::FinishAfterCompleted(
                finished, completed, started,
            ));
        }
        Ok(settled)
    }

    fn settled_finish(
        &self,
        job_id: &JobId,
        dir: &Path,
        lines: &[Envelope],
        exited: &FiberExited,
        finish: Option<&contract::jobs::FinishWorktree>,
    ) -> contract::events::DelegateFinished {
        let mut finished = exited.delegate_finished(job_id);
        let branches = contract::events::delegate_finished(lines);
        if !branches.is_empty() {
            finished.branches = Some(branches);
        }
        // A resumed run reports only; its session process owns removal.
        if let (Some(recorded), Some(finish)) = (Self::settle_worktree(lines), finish) {
            finished.worktree = Some(finish(contract::jobs::EndWorktree {
                path: PathBuf::from(recorded.path),
                branch: recorded.branch,
                base: None,
                remove: false,
            }));
        }
        finished.artifact_absolute = Some(
            dir.join(contract::events::FINAL_MESSAGE)
                .to_string_lossy()
                .into_owned(),
        );
        finished
    }

    /// The delegate log's opening `session_started` worktree, when its first
    /// line is one and records a worktree: an isolated delegate's own
    /// worktree, read from the same lines the exit below settles from, with
    /// no new read. A readable first line that is not `session_started`
    /// reads as no worktree, while the exit still settles.
    fn settle_worktree(lines: &[Envelope]) -> Option<contract::shapes::Worktree> {
        let first = lines.first()?;
        match Event::from_envelope(first) {
            Ok(Some(Event::SessionStarted(started))) => started.worktree,
            _ => None,
        }
    }

    /// The delegate log's latest run's exit: the `fiber_exited` after its
    /// last `fiber_started`. When a parent count is supplied, the counts must
    /// match or the job stays orphaned. A torn tail reads as its good prefix.
    fn settle_exit(lines: &[Envelope], expected_starts: Option<usize>) -> Option<FiberExited> {
        let mut starts = 0;
        let mut exit = None;
        for line in lines {
            let Ok(Some(event)) = Event::from_envelope(line) else {
                continue;
            };
            if matches!(event, Event::FiberStarted(_)) {
                starts += 1;
                exit = None;
            } else if let Event::FiberExited(exited) = event {
                exit = Some(exited);
            }
        }
        expected_starts
            .is_none_or(|expected| starts == expected)
            .then_some(exit)
            .flatten()
    }
}

/// The settled orphan's completion from the exit line it settled from: the
/// logged error wins over the code, exit code 0 completes, and any other
/// bare code fails `nonzero_exit` — the live fold's mapping, without an
/// `ExitStatus` the resume never saw. `process` always carries the logged
/// code: no signal was observed and no timeout elapsed.
fn settle_completed(job_id: &JobId, exited: &FiberExited) -> JobCompleted {
    let process = Process {
        exit_code: Some(exited.exit_code),
        signal: None,
        timed_out: false,
    };
    let (status, error) = match exited.error.clone() {
        Some(error) if error.code == ErrorCode::SessionEnded => (Outcome::Cancelled, Some(error)),
        Some(error) => (Outcome::Failed, Some(error)),
        None if exited.exit_code == 0 => (Outcome::Completed, None),
        None => (
            Outcome::Failed,
            Some(Failure {
                code: ErrorCode::NonzeroExit,
                message: format!("Exit code {}.", exited.exit_code),
                retry_after_ms: None,
                provider: None,
            }),
        ),
    };
    JobCompleted {
        job_id: job_id.clone(),
        status,
        error,
        process: Some(process),
        output_tail: None,
        notice: None,
        changed_by: None,
        protected_paths: None,
    }
}

impl Loop {
    /// Finishes a turn cut short on a pending approval, then runs the
    /// prompt as the next turn (`docs/invocation.md`, "Lifecycle"): the
    /// request is raised again under the same `request_id` and answered,
    /// every call of the batch is completed in request order, and the turn
    /// takes its next step as after any completed batch. With no person to
    /// answer, the request is refused as headless. With one, the loop waits
    /// for the answer as any approval does: the calls before the action
    /// complete `cancelled` without running, as an answered request's calls
    /// do across a shutdown (`docs/invocation.md`, "Shutdown"), the action
    /// follows the answer, and the calls after it are judged and run with
    /// it. The preamble runs first, as before any turn; the finishing turn
    /// is not a turn start, so it runs no instruction-file/date check (the
    /// next turn, the prompt's, does it at its own start). `turn_started`
    /// is not written again. Deliveries already waiting are held aside in
    /// `deferred`, so the finishing turn's drains do not reject the prompt
    /// `busy`; a reply to the request among them answers it.
    pub(crate) fn finish_suspended(
        &mut self,
        mut suspended: Suspended,
    ) -> Result<Option<TurnOutcome>, Error> {
        for delivery in self.inbox.try_iter() {
            if let Delivery::ExtensionJob(started, delegate) = delivery {
                self.record_extension_job(started, delegate)?;
            } else {
                self.deferred.push_back(delivery);
            }
        }
        // The repository's offer resolves before the first request. A
        // process that ends on it writes the suspended approval again, so it
        // exits naming the approval and the next resume finishes the turn.
        let offered = self.offer(Some(suspended.pending.request_id()));
        if !matches!(offered, Ok(true)) {
            self.keep_suspended(&suspended)?;
            return offered.map(|_| None);
        }
        self.ensure_preamble()?;
        // The hook runs before the batch completes; a failure keeps the
        // suspension for the next resume, and a cancel leaves it intact.
        match self.start_suspended(&suspended)? {
            crate::lifecycle::Flow::Stop => return Ok(None),
            crate::lifecycle::Flow::Continue => {}
        }
        self.cut_off = false;
        let Pending::Approval(request) = suspended.pending.clone() else {
            return self.finish_suspended_form(suspended);
        };
        let turn = suspended.turn.clone();
        // `suspended` only returns a batch that holds the action.
        let Some((_, call)) = suspended
            .batch
            .iter()
            .find(|(id, _)| *id == suspended.action)
        else {
            return self.run_steps(&turn);
        };
        // The action's call through the hooks once more, before the
        // credential deny and the re-raise: the person judges the call
        // that will run. `Unchecked` keeps today's path below, with the
        // recorded request and the check's failure on allow. `Settled`
        // completes without raising the request again.
        match self.prepared_suspended(call, &turn, &request)? {
            crate::before_tool::Again::Settled(completed) => {
                // Armed with the decision line: a shutdown before it
                // writes nothing more, so the next resume settles again.
                // The decision is always `deny`: a hook still never
                // approves (`docs/extensions.md`, "Hooks").
                let cancel = Arc::clone(&self.cancel);
                let answered = cancel.commit(Commit::Arm, || {
                    self.decided(
                        &suspended.action,
                        &turn,
                        resolved(
                            Some(request.request_id.clone()),
                            Decision::Deny,
                            DecidedBy::Hook,
                            Some(settled_reason(&completed)),
                            None,
                        ),
                    )
                });
                let Some(answered) = answered else {
                    return Ok(None);
                };
                answered?;
                let decision: Decided = Err(completed);
                let calls = crate::suspend::form_batch(
                    suspended.batch,
                    &suspended.action,
                    || Err(self.cancelled_before_ran()),
                    |_| decision,
                );
                let cancelled = self.run_batch(calls, &turn, None, None)?;
                self.finish_batch(&turn, cancelled)
            }
            crate::before_tool::Again::Ready(prepared, rebuilt, state) => {
                let allow: Decided = Ok(prepared);
                // The resumed approval re-enters the permission order:
                // its fresh segment starts here, with the current
                // registry's name for the validated call. An unchecked
                // historic name never reaches this arm. The borrow of the
                // batch ends at the timer, so the guard below moves in.
                let permission = self
                    .diag
                    .timed_tool(contract::diag::Op::ToolPermission, &call.name)
                    .map(|timer| Box::new(timer) as Box<dyn Send>);
                suspended.permission = permission;
                self.finish_ready(suspended, allow, rebuilt, state)
            }
            crate::before_tool::Again::Unchecked(failed) => {
                let allow: Decided = Err(failed);
                self.finish_ready(suspended, allow, request, Vec::new())
            }
        }
    }

    /// The finishing turn for a prepared approval: the restore guard and credential deny
    /// judge the prepared call, the request is raised again, and the
    /// answer completes the batch. `allow` is the prepared call an answer
    /// allows, or the check's failure for a call that no longer checks.
    /// `request` is the recorded one for an unchecked call and the rebuilt
    /// one for a prepared one.
    fn finish_ready(
        &mut self,
        mut suspended: Suspended,
        allow: Decided,
        request: contract::events::PermissionRequested,
        state: Vec<contract::hook::StateLine>,
    ) -> Result<Option<TurnOutcome>, Error> {
        let turn = suspended.turn.clone();
        // The credential deny applies to every call, including one
        // suspended before its path became a configured credential file:
        // it is refused without asking, as `judge` refuses it before any
        // ask. The refusal answers the previously raised request, and the
        // batch completes through the run phase every step uses: the calls
        // before the action complete `cancelled` without running, as an
        // answered request's calls do, and the calls after it are judged
        // and run with it (`docs/loop.md`, "Tool calls that do not run").
        // Armed with the refusal: the calls after it run cancellably, as
        // after the re-raise below. A shutdown before it writes nothing
        // more, so the next resume refuses again.
        let refusal = match &allow {
            Ok(prepared) => crate::permission::credential_why(
                &prepared.effects.declared,
                &prepared.effects.deny_paths,
                &self.workspace,
                &self.credentials,
                &self.credential_files,
            )
            .map(|why| crate::permission::Verdict::Deny {
                by: DecidedBy::CredentialDeny,
                reason: "credentials",
                why,
            })
            .or_else(|| {
                suspended
                    .batch
                    .iter()
                    .find(|(id, _)| *id == suspended.action)
                    .and_then(|(_, call)| self.restore_verdict(&call.name, prepared))
            }),
            // A call that no longer checks has no effects to deny.
            Err(_) => None,
        };
        if let Some(crate::permission::Verdict::Deny { by, reason, why }) = refusal {
            let text = format!("{why} It did not run.");
            let cancel = Arc::clone(&self.cancel);
            let refused = cancel.commit(Commit::Arm, || {
                self.decided(
                    &suspended.action,
                    &turn,
                    crate::completion::resolved(
                        Some(request.request_id.clone()),
                        Decision::Deny,
                        by,
                        Some(why),
                        None,
                    ),
                )
            });
            let Some(refused) = refused else {
                return Ok(None);
            };
            refused?;
            // The refusal stands as decided: it is passed as is, never
            // re-checked into an allow. The resumed segment ends with
            // the refusal, before the batch runs.
            drop(suspended.permission.take());
            let decision: Decided = Err(crate::completion::denied(reason, text));
            let calls = crate::suspend::form_batch(
                suspended.batch,
                &suspended.action,
                || Err(self.cancelled_before_ran()),
                |_| decision,
            );
            let cancelled = self.run_batch(calls, &turn, None, None)?;
            return self.finish_batch(&turn, cancelled);
        }
        // Armed with the re-raise: a shutdown before it leaves the request
        // pending, so the next resume raises it again (`docs/invocation.md`,
        // "Shutdown"). Once raised, a headless request's answer is the
        // refusal below, already in hand: it stands, and a shutdown after
        // the re-raise ends the turn `interrupted`. A shutdown while
        // waiting for a person leaves the request pending again.
        let cancel = Arc::clone(&self.cancel);
        let raised = cancel.commit(Commit::Arm, || {
            self.append(
                &Event::PermissionRequested(request.clone()),
                &turn,
                Some(&suspended.action),
            )
        });
        let Some(raised) = raised else {
            return Ok(None);
        };
        raised?;
        if self.answerable {
            return self.answer_suspended(suspended, &request, allow, state);
        }
        // Nobody decided the re-raised request, review or standing ask: the
        // resume denies it by `cancel` (`docs/events.md`, `permission_resolved`).
        self.decided(
            &suspended.action,
            &turn,
            resolved(
                Some(request.request_id.clone()),
                Decision::Deny,
                DecidedBy::Cancel,
                Some(NOBODY_TO_ANSWER.to_owned()),
                None,
            ),
        )?;
        // Nobody decided the re-raised request: the resumed segment ends
        // with this refusal, before its completions are written.
        drop(suspended.permission.take());
        let denied = calls::no_person();
        for (id, _) in &suspended.batch {
            let completed = if *id == suspended.action {
                denied.clone()
            } else {
                self.cancelled_before_ran()
            };
            self.append(&Event::ToolCallCompleted(*completed), &turn, Some(id))?;
        }
        // Orphan notices the resume logged behind the open batch.
        self.conversation.append(&mut self.held);
        self.run_steps(&turn)
    }

    /// The finishing turn once its request is raised again and a person can
    /// answer it: waits for the answer, then completes the batch through
    /// the run phase every step uses. The idle delay passing while waiting
    /// writes nothing more: the session exits suspended on the same
    /// request, and the next resume raises it again.
    fn answer_suspended(
        &mut self,
        suspended: Suspended,
        request: &contract::events::PermissionRequested,
        allow: Decided,
        state: Vec<contract::hook::StateLine>,
    ) -> Result<Option<TurnOutcome>, Error> {
        let Suspended {
            turn,
            action,
            batch,
            // Taken below: the resumed segment ends at the decision,
            // before the batch runs, never across it.
            permission,
            ..
        } = suspended;
        // `suspended` only returns a batch that holds the action.
        let Some((_, call)) = batch.iter().find(|(id, _)| *id == action) else {
            drop(permission);
            return self.run_steps(&turn);
        };
        let hosts = allow
            .as_ref()
            .ok()
            .and_then(|prepared| prepared.effects.hosts.clone());
        let decision: Decided = {
            let is_review = matches!(&request.step, contract::events::AskStep::Review { .. });
            match self.await_answer(&action, &turn, &call.name, request, hosts)? {
                // The answer allows the prepared call: it runs with no second
                // check.
                Asked::Allow => {
                    if is_review {
                        self.consecutive = 0;
                    }
                    allow
                }
                Asked::Deny(completed) => {
                    if is_review {
                        self.consecutive = 0;
                    }
                    Err(completed)
                }
                Asked::Gone(completed) => Err(completed),
                Asked::Cancelled => Err(self.cancelled_before_ran()),
                Asked::Idle => {
                    self.pending.clear();
                    self.cancel.disarm();
                    return Ok(None);
                }
                // The close already denied the re-raised request by `cancel`:
                // the call completes as one no person can answer
                // (`docs/events.md`, `permission_resolved`).
                Asked::Closed => Err(crate::calls::no_person()),
            }
        };
        // The resumed decision is in: the segment ends here, before the
        // batch runs and its workers start their own timers.
        drop(permission);
        let calls = crate::suspend::form_batch(
            batch,
            &action,
            || Err(self.cancelled_before_ran()),
            |_| decision,
        );
        let cancelled = self.run_batch(calls, &turn, None, Some((action, state)))?;
        self.finish_batch(&turn, cancelled)
    }

    /// The step loop and the `turn_completed` tail every turn ends with:
    /// shared by a new turn and the finishing one, so the two cannot drift.
    pub(crate) fn run_steps(&mut self, turn: &TurnId) -> Result<Option<TurnOutcome>, Error> {
        let completed = loop {
            match self.step(turn)? {
                Step::Next => {}
                // Anything waiting continues the turn (`docs/loop.md`,
                // "Ending a turn"). A steer taken here waits for the next
                // step; a prompt is rejected.
                Step::Replied(reply) => {
                    if let Some(completed) = self.replied(turn, &reply)? {
                        break completed;
                    }
                }
                Step::Ended(completed) => break completed,
            }
        };
        self.end_turn(turn, completed)
    }

    /// `run_steps`'s tail: the idle check, `disarm_cancel`, `turn_completed`.
    /// A cancel that landed after a hook's post-hook check but before this
    /// disarm still wins over that hook's refusal or blocking failure
    /// (`#553's case`: "Cancellation wins"): a hook outcome never yet
    /// written as `turn_completed` does not turn into `failed`.
    pub(crate) fn end_turn(
        &mut self,
        turn: &TurnId,
        mut completed: TurnCompleted,
    ) -> Result<Option<TurnOutcome>, Error> {
        if self.idle_left {
            self.pending.clear();
            // Disarm through the shared helper so it stays the single
            // place that turns `completed` into `interrupted`.
            let mut idle = crate::ended(TurnOutcome::Completed, None);
            self.disarm_cancel(&mut idle);
            return Ok(None);
        }
        let cancelled = self.cancel.disarm();
        if cancelled {
            crate::cancel::interrupted(&mut completed);
            if hook_failure(&completed) {
                completed = crate::ended(TurnOutcome::Interrupted, None);
            }
        } else if self.shutting_down() && hook_failure(&completed) {
            // A shutdown landing between the disarm and the write below
            // still wins: the disarm already cleared the flag, but the
            // shutdown code persists.
            completed = crate::ended(TurnOutcome::Interrupted, None);
        }
        // Apply switches admitted during the turn before recording its
        // completion, even when no next prompt arrives.
        self.apply_switches()?;
        let outcome = completed.outcome;
        self.append(&Event::TurnCompleted(completed), turn, None)?;
        // The turn's resources, right after its `turn_completed`: a turn
        // that ends without one writes none, and a failed append writes
        // none either. Best-effort: a failed read changes nothing.
        self.diag.resources();
        Ok(Some(outcome))
    }
}

/// Whether `completed` is a hook refusal or blocking failure not yet
/// written: `hook_failed` from any of the new hook points, or
/// `budget_exceeded` from a `before_model_call` refusal (a real budget end
/// carries the same code and loses to a cancel the same way). Any other
/// failure, such as a model `tool_error`, stays `failed` under a cancel.
fn hook_failure(completed: &TurnCompleted) -> bool {
    if completed.outcome != TurnOutcome::Failed {
        return false;
    }
    matches!(
        completed.error.as_ref().map(|error| error.code.clone()),
        Some(contract::ErrorCode::HookFailed) | Some(contract::ErrorCode::BudgetExceeded)
    )
}

#[cfg(test)]
#[path = "resume_tests.rs"]
mod tests;

#[cfg(test)]
mod started_arguments_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

    use contract::events::{Event, EventKind, ToolCallStarted};
    use contract::shapes::DeclaredEffects;
    use contract::{ActionId, Envelope, Seq, SessionId};
    use serde_json::{Map, json};

    use super::started_arguments;

    fn envelope(kind: &str, action: &str, payload: Map<String, serde_json::Value>) -> Envelope {
        Envelope {
            kind: EventKind::from_name(kind),
            session_id: SessionId::parse("s_0000000000000001").unwrap(),
            ts: 1,
            schema_version: contract::SCHEMA_VERSION,
            turn_id: None,
            action_id: Some(ActionId(action.into())),
            seq: Some(Seq(1)),
            payload,
        }
    }

    fn started(action: &str) -> Envelope {
        let event = Event::ToolCallStarted(ToolCallStarted {
            always_reviewed: false,
            declared: DeclaredEffects {
                effects: Vec::new(),
                reversible: true,
                paths: None,
                confined: false,
            },
            arguments: Some(json!({"path": "b.txt"}).as_object().unwrap().clone()),
            changed_by: Some(vec!["fiber.test/guard".into()]),
        });
        envelope("tool_call_started", action, event.payload().unwrap())
    }

    #[test]
    fn ignores_other_event_kinds_even_when_the_action_matches() {
        let action = ActionId("a_target".into());
        let line = envelope("tool_call_completed", "a_target", Map::new());

        assert_eq!(started_arguments(&[line], &action).unwrap(), None);
    }

    #[test]
    fn ignores_started_lines_for_other_actions() {
        let action = ActionId("a_target".into());

        assert_eq!(
            started_arguments(&[started("a_other")], &action).unwrap(),
            None
        );
    }

    #[test]
    fn returns_the_started_arguments_for_the_matching_action() {
        let action = ActionId("a_target".into());
        let arguments = json!({"path": "b.txt"}).as_object().unwrap().clone();

        assert_eq!(
            started_arguments(&[started("a_target")], &action).unwrap(),
            Some((arguments, vec!["fiber.test/guard".into()]))
        );
    }
}
