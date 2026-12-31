//! The history fold over a session's chain of logs
//! (`docs/events.md`, "Rewind"): the parent logs folded to their points,
//! root first, then the own log. A resume folds the whole chain, so a
//! resumed rewound session keeps its history.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use contract::events::EventKind;
use contract::events::{
    CallStatus, Control, DecidedBy, Decision, Event, ModelSettings, Outcome, SkillLoad,
};
use contract::{Envelope, JobId, RequestId, Seq, SessionId, TurnId};
use log::{Log, Segment};
use serde_json::Value;

use crate::Error;
use crate::compaction::Carry;
use crate::resume::Resumed;
use crate::reviewer::{PendingAsks, render_reviewed};

/// The kinds the fold reads a payload of. Every other line's envelope is
/// read and its payload never parsed, except the three request kinds the
/// exit's seed reads from the raw payload.
const FOLDED: &[EventKind] = &[
    EventKind::SessionStarted,
    EventKind::DirectoryAdded,
    EventKind::InstructionFile,
    EventKind::ToolCallCompleted,
    EventKind::UsageRecorded,
    EventKind::PreambleBuilt,
    EventKind::ModelChanged,
    EventKind::PermissionResolved,
    EventKind::InteractionRequested,
    EventKind::InteractionResolved,
    EventKind::TurnStarted,
    EventKind::SteeringApplied,
    EventKind::TextCompleted,
    EventKind::AssistantMessageCompleted,
    EventKind::TurnCompleted,
    EventKind::ToolCallRequested,
    EventKind::JobStarted,
    EventKind::JobCompleted,
    EventKind::DelegateStarted,
    EventKind::DelegateFinished,
    EventKind::Rewound,
    EventKind::OpeningMessage,
    EventKind::SkillsResent,
    EventKind::CompactionCompleted,
    EventKind::ReviewerKept,
    EventKind::RepositoryCodeOffered,
    EventKind::RepositoryCodeResolved,
    EventKind::SessionNamed,
    EventKind::QuotaNoticed,
    EventKind::QuotaRearmed,
];

/// Folds `segments`, root first, in one pass, one line at a time, holding
/// no parsed vector of them: the session, the root, the workspace, the
/// model, the credential label, the session-wide state, and the window a
/// resume reads. Each parent segment folds only to its point; the own
/// segment folds whole. The usage ledger and the reviewer's session block
/// count fold only the own segment (`docs/events.md`, "Rewind"): one
/// session's spend and blocks are its own. A chain with no segment, or an
/// own log with no `session_started`, is corrupt, as is a folded line
/// whose payload does not read as its kind.
pub(crate) fn fold(segments: &[Segment]) -> Result<Resumed, Error> {
    let first = segments.first().ok_or(Error::NoSessionStarted)?;
    let last = segments.last().ok_or(Error::NoSessionStarted)?;
    let mut resumed = Resumed {
        session: last.session_id.as_str().to_owned(),
        root: first.session_id.as_str().to_owned(),
        // A placeholder until the own `session_started` below writes
        // the real one: the error returns first, so it never leaves.
        workspace: String::new(),
        worktree: None,
        supervised: false,
        model: None,
        credential: None,
        thinking: None,
        settings: None,
        parent_runs: HashMap::new(),
        window: (0, 0),
        end: 0,
        seed: Carry::default(),
        ledger: crate::usage::Ledger::default(),
        grants: Vec::new(),
        added: Vec::new(),
        seen_files: BTreeMap::new(),
        known_hosts: crate::known_hosts::KnownHosts::default(),
        session_blocks: 0,
        no_reviewer_blocks: false,
        consecutive: 0,
        // The reviewer's input follows the session's compactions
        // (`docs/permissions.md`, "At a compaction").
        reviewed: Vec::new(),
        orphans: Vec::new(),
        delegate_sessions: HashMap::new(),
        delegate_starts: Vec::new(),
        delegate_finished: HashSet::new(),
        completed_jobs: HashSet::new(),
        settle_finish: None,
        offers: crate::offer::Folded::default(),
        naming: crate::naming::Naming::default(),
        fired: crate::quota_notice::Fired::default(),
        preamble: None,
        exit: crate::Summary::default(),
    };
    let mut pass = Pass {
        own_segment: false,
        continues: false,
        index: 0,
        workspace: None,
        previous_workspace: None,
        // A parent segment's own first-seen generations, so a correction
        // there keeps the model its call was first recorded at, as the
        // ledger does for the own segment. Never written anywhere.
        parent_ledger: crate::usage::Ledger::default(),
        asks: PendingAsks::default(),
        staged: HashMap::new(),
        // The jobs running and the session log's path as of the line read.
        running: Carry::default(),
        // Each turn's latest `turn_started` since the last completed
        // compaction, with the state at it: a later compaction names one of
        // them. The position names its segment, so a turn in a parent
        // and one in the child never share it.
        starts: HashMap::new(),
        orphans: crate::jobs::Orphans::default(),
        delegate_sessions: HashMap::new(),
        summary: false,
    };
    let mut no_model_escalations = HashSet::new();
    let mut end = 0;
    let Some(own) = segments.len().checked_sub(1) else {
        return Err(Error::NoSessionStarted);
    };
    for (index, segment) in segments.iter().enumerate() {
        pass.own_segment = index == own;
        pass.index = index;
        if pass.own_segment {
            for line in log::lines(&segment.dir)? {
                let line = line?;
                end += 1;
                let seq = line.seq.as_ref().map(|seq| seq.0);
                // Past the point the log is unread (`docs/events.md`,
                // "Resume"): breaking here leaves those lines unparsed,
                // however corrupt they are.
                if segment
                    .to
                    .as_ref()
                    .is_some_and(|to| seq.is_some_and(|seq| seq > to.0))
                {
                    break;
                }
                fold_line_with_no_model(&line, &mut resumed, &mut pass, &mut no_model_escalations)?;
                // The point is inclusive (`docs/events.md`, "Rewind"):
                // its own line is the last one read.
                if segment
                    .to
                    .as_ref()
                    .is_some_and(|to| seq.is_some_and(|seq| seq == to.0))
                {
                    break;
                }
            }
        } else {
            for line in segment.lines(0)? {
                fold_line_with_no_model(&line, &mut resumed, &mut pass, &mut no_model_escalations)?;
            }
        }
    }
    let Some(workspace) = pass.workspace.take() else {
        return Err(Error::NoSessionStarted);
    };
    resumed.workspace = workspace;
    // An unresolved eliciting request survives a resume only through the
    // persisted store: the fold's running store rides the seed carry, so
    // the resumed loop stages no request twice and answers what is pending.
    resumed.seed.pending_asks = pass.asks.clone();
    // A continuing chain never adopted a parent opening, so an empty seed
    // names no log yet: it defaults to the own log, pinned, so the nudge
    // and the note request name the session's own log from the first
    // opening on. A plain resume keeps whatever its latest opening left.
    if pass.continues {
        if resumed.seed.session_log.is_empty() {
            resumed.seed.session_log = own_session_log(last)?;
        }
        resumed.seed.session_log_pinned = true;
    }
    // Every request the own segment left open belongs to an earlier process.
    resumed.exit.carry();
    let (orphans, parent_runs) = pass.orphans.finish();
    resumed.orphans = orphans;
    resumed.parent_runs = parent_runs;
    resumed.delegate_sessions = pass.delegate_sessions;
    resumed.end = end;
    Ok(resumed)
}

/// The continuing chain's own session log: `events.jsonl` in the
/// `sessions/` directory holding the own segment, built the one way the log
/// crate allows (`SessionDir`), never a bare join.
fn own_session_log(own: &Segment) -> Result<String, Error> {
    let sessions = own.dir.parent().ok_or(Error::NoSessionStarted)?;
    Ok(log::SessionDir::new(sessions, &own.session_id)
        .events()
        .display()
        .to_string())
}

/// What [`fold_line`] carries through the pass besides the [`Resumed`] it
/// builds: the own segment's workspace until it moves, the workspace of
/// the previously read `session_started`, and the state that only exists
/// mid-pass. Every field is owned.
struct Pass {
    own_segment: bool,
    continues: bool,
    index: usize,
    workspace: Option<String>,
    previous_workspace: Option<String>,
    parent_ledger: crate::usage::Ledger,
    // The eliciting requests a person's answer resolves, staged by
    // request id for the fold's own reviewed list.
    asks: PendingAsks,
    // Every review escalation id the chain holds, with whether the own
    // segment counted it: a parent raise only records its id, and the own
    // segment counts each id once, at its raise or at the settlement that
    // answers it with no re-raise.
    staged: HashMap<RequestId, bool>,
    running: Carry,
    starts: HashMap<TurnId, ((usize, u64), Carry)>,
    orphans: crate::jobs::Orphans,
    delegate_sessions: HashMap<JobId, SessionId>,
    summary: bool,
}

/// The reserved `details.file_seen` on a completed file-tool call
/// (`docs/events.md`, `tool_call_completed`): the resolved path and the
/// whole file's content hash. A missing or malformed object is none, so
/// legacy lines and corrupt values create no record and erase none.
fn file_seen(details: &Option<Value>) -> Option<(PathBuf, u64)> {
    let seen = details.as_ref()?.get("file_seen")?;
    let path = seen.get("path")?.as_str()?;
    let hash = seen.get("hash")?.as_u64()?;
    Some((PathBuf::from(path), hash))
}

/// A review escalation's cause, parsed from the raw payload's
/// `escalation.cause` alone. It mirrors `contract::events::Escalation`'s
/// tag: only the tag is parsed, so a line whose associated data no longer
/// reads (such as a `reviewer_failed` line with an unreadable `error`)
/// still counts, as the raw read counts it now. A full `Escalation` parse
/// would drop those lines.
// debt: local EscalationCause tag enum parsed via serde_json::from_value stays instead of Event::from_envelope, ceiling: one tag-only mirror of Escalation keeping the FOLDED raw-payload rule, upgrade trigger: revisit if Escalation gains a tag-only TryFrom or the FOLDED raw-payload rule changes
#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum EscalationCause {
    ConsecutiveBlocks,
    SessionBlocks,
    ReviewerFailed,
}

/// The id of a review escalation a `permission_requested` line carries,
/// read from the raw payload: step `review` with an escalation cause in
/// `consecutive_blocks | session_blocks | reviewer_failed`. A line that
/// does not read as one contributes nothing, as with the exit seed's raw
/// read. `step` stays text: `AskStep` derives `Serialize` only
/// (`crates/contract/src/events/action.rs`), so no closed enum can read
/// it here without a contract change.
fn review_escalation_id(payload: &serde_json::Map<String, Value>) -> Option<RequestId> {
    let id = payload.get("request_id").and_then(Value::as_str)?;
    if payload.get("step").and_then(Value::as_str) != Some("review") {
        return None;
    }
    let cause: EscalationCause =
        serde_json::from_value(payload.get("escalation")?.get("cause")?.clone()).ok()?;
    match cause {
        EscalationCause::ConsecutiveBlocks
        | EscalationCause::SessionBlocks
        | EscalationCause::ReviewerFailed => Some(RequestId(id.to_owned())),
    }
}

/// Whether a raw review escalation carries the attended no-model failure.
/// A person resolution removes this raise's provisional fold count, matching
/// the live loop, which never counts an answerable `no_model` failure.
fn attended_no_model_escalation(payload: &serde_json::Map<String, Value>) -> Option<RequestId> {
    let id = review_escalation_id(payload)?;
    let escalation = payload.get("escalation")?;
    (escalation.get("cause").and_then(Value::as_str) == Some("reviewer_failed")
        && escalation
            .get("error")
            .and_then(|error| error.get("code"))
            .and_then(Value::as_str)
            == Some("no_model"))
    .then_some(id)
}

/// The request id of a person-answerable resolution.
fn person_answered_escalation(payload: &serde_json::Map<String, Value>) -> Option<RequestId> {
    if payload.get("decided_by").and_then(Value::as_str) != Some("person")
        || !matches!(
            payload.get("decision").and_then(Value::as_str),
            Some("allow" | "deny")
        )
    {
        return None;
    }
    Some(RequestId(payload.get("request_id")?.as_str()?.to_owned()))
}

/// Folds a line and reconciles an attended no-model raise with the person
/// answer that proves it did not count as a block.
fn fold_line_with_no_model(
    line: &Envelope,
    resumed: &mut Resumed,
    pass: &mut Pass,
    no_model_escalations: &mut HashSet<RequestId>,
) -> Result<(), Error> {
    let raised = (line.is_durable() && line.kind() == EventKind::PermissionRequested)
        .then(|| attended_no_model_escalation(&line.payload))
        .flatten();
    let answered = (line.is_durable() && line.kind() == EventKind::PermissionResolved)
        .then(|| person_answered_escalation(&line.payload))
        .flatten();
    fold_line(line, resumed, pass)?;
    if let Some(id) = raised {
        no_model_escalations.insert(id);
    }
    if pass.own_segment
        && let Some(id) = answered
        && no_model_escalations.remove(&id)
    {
        resumed.session_blocks = resumed.session_blocks.saturating_sub(1);
    }
    Ok(())
}

/// Folds one line of segment `pass.index` into `resumed`: the workspace
/// from the own segment's `session_started`, the model, the credential
/// label and the thinking, the session-wide state, and the compaction
/// window. The ledger and the reviewer's block count fold only the own
/// segment.
fn fold_line(line: &Envelope, resumed: &mut Resumed, pass: &mut Pass) -> Result<(), Error> {
    let kind = line.kind();
    // A review escalation counts at its raise, once per id, in log order:
    // every staged id is provisionally counted, whether a person answers it,
    // a cancel ends it or nothing settles it yet. The outer fold reconciles
    // an attended `no_model` raise when a person answers. A parent-segment
    // raise only records its id; an own-segment raise of an uncounted id
    // counts it.
    if line.is_durable()
        && kind == EventKind::PermissionRequested
        && let Some(id) = review_escalation_id(&line.payload)
    {
        if pass.own_segment {
            if pass.staged.insert(id, true) != Some(true) {
                resumed.session_blocks += 1;
                resumed.consecutive += 1;
            }
        } else {
            pass.staged.entry(id).or_insert(false);
        }
    }
    // The requests an earlier process left open are read from the raw
    // payload: a line outside the compaction window never has to parse for the
    // exit to report them. Interaction lines seed the exit the same way,
    // then fall through to the typed parse below, so the reviewer reads
    // the person's answers with what they answer.
    if pass.own_segment && line.is_durable() {
        if kind == EventKind::PermissionRequested {
            resumed.exit.seed_raw(line.kind(), &line.payload);
            return Ok(());
        }
        if matches!(
            kind,
            EventKind::InteractionRequested | EventKind::InteractionResolved
        ) {
            resumed.exit.seed_raw(line.kind(), &line.payload);
        }
    }
    // Process starts close the reviewer's summary window even though the
    // fold itself does not use them. Leave every other unused payload unread.
    if !line.is_durable() || !(FOLDED.contains(&kind) || kind == EventKind::FiberStarted) {
        return Ok(());
    }
    // A load is a Fiber-run completion carrying `control.skill`, whichever
    // tool wrote it (`docs/tools.md`, "What a result carries"): the same
    // `admitted` rule the live render uses, read from the raw payload. No
    // early return: the guard and the typed parse below run unchanged.
    if kind == EventKind::ToolCallCompleted {
        let completed = line.payload.get("status").and_then(Value::as_str) == Some("completed");
        if completed
            && let Some(action) = line.action_id.as_ref()
            && !pass.running.is_inner(action)
        {
            let provider_run = line
                .payload
                .get("provider_item")
                .is_some_and(|item| !item.is_null());
            let control: Option<Control> = line
                .payload
                .get("control")
                .and_then(|control| serde_json::from_value(control.clone()).ok());
            if let Some(load) =
                crate::conversation::admitted(CallStatus::Completed, provider_run, control.as_ref())
                    .and_then(|control| control.skill.clone())
            {
                pass.running.loaded(load);
            }
        }
    }
    // Results without host lists, file changes or client details cannot
    // affect known hosts or the seen-files fold below: a file tool's
    // details-only completion carries the reserved `file_seen` record, so
    // it folds.
    if kind == EventKind::ToolCallCompleted
        && !line.payload.contains_key("hosts_surfaced")
        && !line.payload.contains_key("changes")
        && !line.payload.contains_key("details")
    {
        return Ok(());
    }
    let Some(event) = Event::from_envelope(line).map_err(Error::Unreadable)? else {
        return Ok(());
    };
    let summary = crate::reviewer::summary_skips(&mut pass.summary, &event);
    if !FOLDED.contains(&kind) {
        return Ok(());
    }
    if !summary {
        render_reviewed(
            &mut resumed.reviewed,
            &event,
            line.action_id.as_ref(),
            line.seq,
            &mut pass.asks,
        );
    }
    resumed.known_hosts.fold(&event);
    if pass.own_segment {
        // A parent segment's jobs stopped or stayed with the parent: the new
        // session owns none, so a later resume marks none orphaned
        // (`docs/events.md`, "Rewind").
        pass.orphans.fold(&event);
        if let Event::JobStarted(started) = &event {
            resumed.delegate_finished.remove(&started.job_id);
            resumed.completed_jobs.remove(&started.job_id);
        }
        if let Event::JobCompleted(completed) = &event {
            resumed.completed_jobs.insert(completed.job_id.clone());
        }
        if let Event::DelegateFinished(finished) = &event {
            resumed.delegate_finished.insert(finished.job_id.clone());
        }
    }
    resumed.offers.fold(&event);
    // The pin is the own log's alone: a rewound or forked session starts
    // unpinned, as the name every consumer shows is the own log's.
    if pass.own_segment {
        resumed.naming.fold(&event);
        resumed.fired.fold(&event);
        // The kinds that open and close a request, beside the raw ones read
        // above.
        if matches!(
            event,
            Event::PermissionResolved(_)
                | Event::RepositoryCodeOffered(_)
                | Event::RepositoryCodeResolved(_)
                | Event::PreambleBuilt(_)
        ) {
            resumed.exit.observe(&event, None);
        }
    }
    pass.running.fold_jobs(&event);
    // A completed compaction starts a new context: what the old one saw is
    // forgotten, as the live loop forgets it (`docs/tools.md`, "Stale
    // files"). Any other compaction outcome keeps the record.
    if let Event::CompactionCompleted(done) = &event
        && done.outcome == Outcome::Completed
    {
        resumed.seen_files.clear();
    }
    // Only a well-formed `file_seen` on a completed call creates a record:
    // the last hash-bearing entry for a path wins, and a missing or
    // malformed legacy entry creates nothing and erases nothing. Disk
    // bytes are never inspected or hashed here; `write` compares the
    // folded hash against the current bytes and reports `StaleChanged` on
    // a mismatch (`docs/tools.md`, "Stale files").
    if let Event::ToolCallCompleted(completed) = &event
        && completed.status == CallStatus::Completed
        && let Some((path, hash)) = file_seen(&completed.details)
    {
        resumed.seen_files.insert(path, hash);
    }
    if let Event::SessionStarted(started) = &event {
        // A move starts a new workspace: grants, added folders and
        // repository-code offers folded before it belong to the old run,
        // so a segment with no parent in another workspace clears them on
        // entry (`docs/events.md`, "Change workspace"). Delegate forks keep
        // them: their `parent` names the delegating turn. The previous
        // workspace comes from the same already-read event: no extra
        // read, no segment marker.
        if started.parent.is_none()
            && let Some(previous) = pass.previous_workspace.as_ref()
            && *previous != started.workspace
        {
            resumed.grants.clear();
            resumed.added.clear();
            resumed.offers = crate::offer::Folded::default();
        }
        pass.previous_workspace = Some(started.workspace.clone());
        // A fork or rewind continues its parent's log: its seed defaults
        // to the own log below, pinned, so the nudge and the note request
        // name the session's own log.
        if pass.own_segment && (started.forked_from.is_some() || started.rewind.is_some()) {
            pass.continues = true;
        }
        if pass.own_segment && pass.workspace.is_none() {
            pass.workspace = Some(started.workspace.clone());
            resumed.worktree = started.worktree.clone();
            resumed.supervised = started.supervised;
        }
    } else if let Event::UsageRecorded(recorded) = &event {
        // The call's model is not the session's: the line may be a
        // delegate's copy, a reviewer's call or an extension's.
        let ledger = if pass.own_segment {
            &mut resumed.ledger
        } else {
            &mut pass.parent_ledger
        };
        ledger.record(recorded);
    } else if let Event::DelegateStarted(started) = &event {
        // The job-to-session map the orphan backfill resolves through:
        // the own segment's delegate starts. A missing line means no
        // mapping: skip-and-continue at backfill.
        if pass.own_segment {
            pass.delegate_sessions
                .insert(started.job_id.clone(), started.delegate_session_id.clone());
            resumed
                .delegate_starts
                .push((started.job_id.clone(), started.delegate_session_id.clone()));
        }
    } else if let Event::PreambleBuilt(built) = &event {
        pass.running.preamble_changed(built);
        resumed.model = Some(built.model.clone());
        resumed.credential.clone_from(&built.credential);
        resumed.thinking.clone_from(&built.thinking);
        resumed.preamble = Some(built.clone());
        // The settings the log last recorded, for a resume that switches
        // the credential label (`docs/model-routing.md`, "Which credential
        // a session uses").
        resumed.settings = Some(ModelSettings {
            model: built.model.clone(),
            thinking: built.thinking.clone(),
            cache_lifetime: built.cache_lifetime,
            credential: built.credential.clone(),
        });
    } else if let Event::ModelChanged(changed) = &event {
        resumed.model = Some(changed.after.model.clone());
        resumed.credential.clone_from(&changed.after.credential);
        resumed.thinking = changed.after.thinking.clone();
        resumed.settings = Some(changed.after.clone());
    } else if let Event::DirectoryAdded(added) = &event {
        // The ordered, deduplicated fold the live loop holds: later
        // duplicates are already impossible there, and a point's fold
        // reads each line once.
        let path = std::path::PathBuf::from(&added.path);
        if !resumed.added.contains(&path) {
            resumed.added.push(path);
        }
    } else if let Event::PermissionResolved(resolved) = &event {
        if let Some(grant) = &resolved.grant {
            resumed.grants.push(grant.clone());
        }
        // A model's block, a reviewer failure and a denial with no
        // reviewer set up each count, as they do live: the reviewer's own
        // block line carries no request. The spending-budget denial is
        // `decided_by: budget` and does not.
        if pass.own_segment
            && resolved.request_id.is_none()
            && resolved.decision == Decision::Deny
            && matches!(
                resolved.decided_by,
                DecidedBy::Reviewer | DecidedBy::NoReviewer
            )
        {
            resumed.session_blocks += 1;
            resumed.no_reviewer_blocks |= resolved.decided_by == DecidedBy::NoReviewer;
            resumed.consecutive += 1;
        }
        // A settlement answering a staged-but-uncounted escalation counts
        // the block its raise recorded but never wrote here: a hook or
        // credential deny settling a parent escalation with no
        // own-segment re-raise. A counted id already counted at its raise;
        // an unknown id never incremented live.
        if pass.own_segment
            && let Some(id) = &resolved.request_id
            && let Some(counted) = pass.staged.get_mut(id)
            && !*counted
        {
            resumed.session_blocks += 1;
            resumed.consecutive += 1;
            *counted = true;
        }
        if pass.own_segment
            && resolved.decided_by == DecidedBy::Reviewer
            && resolved.decision == Decision::Allow
        {
            resumed.consecutive = 0;
        }
        if pass.own_segment
            && resolved.decided_by == DecidedBy::Person
            && matches!(resolved.decision, Decision::Allow | Decision::Deny)
            && resolved
                .request_id
                .as_ref()
                .is_some_and(|id| pass.staged.contains_key(id))
        {
            resumed.consecutive = 0;
        }
    } else if let Event::OpeningMessage(message) = &event {
        // Only the own log's openings seed the running path: a parent
        // segment's openings belong to the parent's session log, and the
        // fold end pins a continuing chain to the own log instead.
        if pass.own_segment {
            pass.running
                .session_log
                .clone_from(&message.environment.session_log);
        }
    } else if let Event::TurnStarted(_) = &event {
        if let (Some(turn), Some(seq)) = (&line.turn_id, line.seq) {
            let state = Carry {
                jobs: pass.running.jobs.clone(),
                extension_jobs: pass.running.extension_jobs.clone(),
                session_log: pass.running.session_log.clone(),
                preamble: pass.running.preamble.clone(),
                skills: pass.running.skills.clone(),
                reviewed: pass.running.reviewed.clone(),
                pending_asks: pass.asks.clone(),
                ..Carry::default()
            };
            pass.starts
                .insert(turn.clone(), ((pass.index, seq.0), state));
        }
    } else if let Event::ToolCallRequested(_) = &event {
        crate::conversation::inner_action(&event, line.action_id.as_ref(), &mut pass.running);
    } else if let Event::SkillsResent(resent) = &event {
        for sent in &resent.skills {
            pass.running.loaded(SkillLoad {
                name: sent.name.clone(),
                path: sent.path.clone(),
            });
        }
    } else if let Event::CompactionCompleted(done) = &event
        && done.outcome == Outcome::Completed
    {
        let turn = line.turn_id.as_ref();
        let (window, seed) = turn
            .and_then(|turn| pass.starts.get(turn))
            .cloned()
            .unwrap_or_default();
        resumed.window = window;
        resumed.seed = seed;
        // Only this context's loads resend: a later compaction rearms the
        // resend from what its own context loaded.
        pass.running.skills.clear();
        // Only this turn can complete another compaction before its
        // next `turn_started`.
        pass.starts.retain(|started, _| Some(started) == turn);
    }
    // Observe after `turn_started` snapshots the state from before that
    // line: the resume rebuild renders the line again from the seed. The
    // shared summary gate also covers recovery after a process start.
    if !summary {
        pass.running
            .observe_reviewed(&event, line.action_id.as_ref(), line.seq, false);
    }
    Ok(())
}

/// Folds `dir`'s chain to `point`: the history of any session on the
/// chain, the old session or an ancestor, continued from `point`. The
/// model and credential are the parent's latest build at or before the
/// point, when there is one, and so is the thinking level unless a later
/// `model_changed` kept that model and set another (`docs/events.md`,
/// "Rewind"): an explicitly chosen model or thinking level is kept even
/// before the old session's first request.
pub fn forked(dir: &Path, point: Seq) -> Result<Resumed, Error> {
    let mut folded = fold(&log::history_to(dir, point)?)?;
    if let Some(built) = &folded.preamble {
        folded.thinking = thinking_after(built, folded.settings.as_ref());
        folded.model = Some(built.model.clone());
        folded.credential.clone_from(&built.credential);
    }
    Ok(folded)
}

/// The thinking level a continuation of `built` takes: the one `latest`,
/// the log's last settings, set on the same model, else the build's. A
/// level set for another model does not carry over to this one.
pub(crate) fn thinking_after(
    built: &contract::events::PreambleBuilt,
    latest: Option<&ModelSettings>,
) -> Option<String> {
    match latest {
        Some(latest) if latest.model == built.model => latest.thinking.clone(),
        _ => built.thinking.clone(),
    }
}

/// The window's lines across the chain: parent segments through
/// [`Segment::lines`], with every image and PDF part's `path` (and each
/// PDF's pages) made absolute against that segment's directory in memory
/// only, and the own log
/// through [`Log::range`] as a plain resume reads it. The body carries an
/// image's bytes, not its path, so byte identity holds.
pub(crate) fn read_window(
    log: &Log,
    window: (usize, u64),
    end: u64,
) -> Result<Vec<Envelope>, Error> {
    let segments = log::history(log.dir())?;
    let Some(own) = segments.len().checked_sub(1) else {
        return Err(Error::NoSessionStarted);
    };
    let mut lines = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        if index < window.0 {
            continue;
        }
        let from = if index == window.0 { window.1 } else { 0 };
        if index == own {
            let max = if index == window.0 {
                end.saturating_sub(from)
            } else {
                end
            };
            lines.extend(log.range(from, usize::try_from(max).unwrap_or(usize::MAX))?);
        } else {
            for mut line in segment.lines(from)? {
                rewrite_images(&mut line, &segment.dir);
                absolutize_artifact(&mut line, &segment.dir);
                lines.push(line);
            }
        }
    }
    Ok(lines)
}

/// Makes every image and PDF part's `path` in `line` absolute against
/// `dir`: an image or PDF part's path is relative to the session directory
/// that wrote it,
/// and a request reads it under its own. Only the content parts a
/// protocol reads as images: a person's message, a steering message and
/// a tool result. Tool-call arguments are never rewritten, even when
/// they are shaped like an image: the history replays the call byte for
/// byte. In memory only; nothing is written or copied.
fn rewrite_images(line: &mut Envelope, dir: &Path) {
    let kind = line.kind();
    if kind == EventKind::TurnStarted {
        if let Some(items) = line.payload.get_mut("input").and_then(Value::as_array_mut) {
            for item in items {
                if let Some(content) = item.get_mut("content").and_then(Value::as_array_mut) {
                    rewrite_parts(content, dir);
                }
            }
        }
    } else if matches!(
        kind,
        EventKind::SteeringApplied | EventKind::ToolCallCompleted
    ) && let Some(content) = line
        .payload
        .get_mut("content")
        .and_then(Value::as_array_mut)
    {
        rewrite_parts(content, dir);
    }
}

/// Makes every image and PDF part's `path` in `parts` absolute against
/// `dir`, including each PDF part's rendered pages.
fn rewrite_parts(parts: &mut [Value], dir: &Path) {
    for part in parts {
        let kind = part
            .as_object()
            .and_then(|map| map.get("type").and_then(Value::as_str))
            .unwrap_or("")
            .to_owned();
        if kind != "image" && kind != "pdf" {
            continue;
        }
        make_absolute(part, dir);
        if kind == "pdf"
            && let Some(pages) = part
                .as_object_mut()
                .and_then(|map| map.get_mut("pages").and_then(Value::as_array_mut))
        {
            for page in pages.iter_mut() {
                make_absolute(page, dir);
            }
        }
    }
}

/// Makes a parent segment's tool result `artifact` absolute against that
/// segment's directory when it is relative: the artifact names a file in
/// the artifacts directory of the session that wrote it, and the compaction
/// note resolves it under the session log's directory (`docs/compaction.md`,
/// "Overflow"). Own lines and absolute paths pass through untouched. In
/// memory only; nothing is written or copied.
fn absolutize_artifact(line: &mut Envelope, dir: &Path) {
    if line.kind() != EventKind::ToolCallCompleted {
        return;
    }
    let artifact = line
        .payload
        .get("artifact")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(artifact) = artifact
        && Path::new(&artifact).is_relative()
    {
        line.payload.insert(
            "artifact".to_owned(),
            Value::String(dir.join(artifact).display().to_string()),
        );
    }
}

/// Makes the part's own `path` absolute against `dir` when it is relative.
fn make_absolute(part: &mut Value, dir: &Path) {
    let path = part
        .as_object()
        .and_then(|map| map.get("path")?.as_str().map(str::to_owned));
    if let Some(path) = path
        && std::path::Path::new(&path).is_relative()
        && let Some(map) = part.as_object_mut()
    {
        map.insert(
            "path".to_owned(),
            Value::String(dir.join(path).display().to_string()),
        );
    }
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
