//! A finished background job wakes the loop (`docs/tools.md`, "Background
//! jobs"): its notice starts a turn while the loop is idle, joins the
//! running turn at the next step boundary, and is written as a
//! `job_completed` with no action. A session about to end with jobs running
//! wakes the model once with the ending notice, then waits for every job.
//! A resume marks each job a crash left running `orphaned`
//! (`docs/events.md`, "Resume").

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use contract::events::{
    ContextAdded, DelegateFinished, Event, InputItem, JobCompleted, JobLine, JobsPendingNotified,
    Outcome, PendingReason,
};
use contract::inbox::{Delivery, JobNotice, Message};
use contract::jobs::{JobRecord, Jobs, Taken};
use contract::provider::Input;
use contract::shapes::{ContentPart, Failure, Origin, Sender};
use contract::tool::{COMMAND_RUNNER, JOB_CONTROL};
use contract::{CommandId, ErrorCode, JobId, Seq, TurnId};
use support::lock;

use crate::before_message::Hooked;
use crate::prompt::{fill, message};
use crate::{Error, Loop};

/// What an orphaned job's `job_completed` says.
const ORPHANED: &str = "The process that ran this job died; it may still be running.";

/// Something taken from the inbox and not yet written, in arrival order:
/// a steering message, a job notice not yet claimed, or a job's end
/// whose claim held.
#[allow(
    clippy::large_enum_variant,
    reason = "a delegate's finish rides its job's queue entry; boxing would allocate on every job end"
)]
#[derive(Debug)]
pub(crate) enum Queued {
    /// Written as `steering_applied`, or as a `message` item when it starts
    /// a turn. Fiber's own ending notice only ever starts a turn. The
    /// second field is what the `before_message` chain left on the message.
    Steer(Message, Hooked),
    /// A running turn's job notice, not yet claimed: claimed at the
    /// step boundary that writes it, at the move of leftover pieces
    /// into a turn's input, or at shutdown's settle, and written as
    /// `delegate_finished` (bounded) then `job_completed` only when
    /// the claim holds.
    Notice(JobNotice),
    /// Written as the queued records the claim took ahead, then
    /// `delegate_finished` (bounded) then `job_completed`
    /// with no action; named in a `jobs` item when it starts a turn.
    Job(Vec<Taken>, JobCompleted, Option<DelegateFinished>),
    /// A monitor's batch: written as `job_line`; named in a `jobs` item when
    /// it starts a turn. No claim applies to it.
    Line(JobLine),
    /// A person's `compact`: named in a `compaction` item when it starts a
    /// turn, and run at the next step boundary (`docs/compaction.md`, "A
    /// person"); no line is written for it.
    Compaction(CommandId, Option<String>),
    /// The jobs the ending notice or the jobs check named, and which of the
    /// two it was: written as `jobs_pending_notified`, the first line of its
    /// turn's first step.
    Pending(Vec<JobId>, PendingReason),
}

/// The session's jobs as the loop ends (`docs/tools.md`, "Background
/// jobs"; `docs/invocation.md`, "Lifecycle").
#[derive(Default)]
pub(crate) struct Ending {
    /// The session's jobs. `None`: no job ever runs, and the loop ends as
    /// it would without jobs.
    pub(crate) jobs: Option<Arc<dyn Jobs>>,
    /// The ending notice was given. It is given once per process.
    notified: bool,
    /// A turn started after `close` was taken: it, and every later turn,
    /// takes no steer.
    pub(crate) after_close: bool,
    /// An idle wait saw a job running and has not since seen none.
    ran: bool,
    /// The idle deadline counted from when a wait last saw the jobs end.
    quiet: Option<Instant>,
    /// When the last prompt or steer was taken, or the first idle wait
    /// began: the unattended delay counts from here.
    attended: Option<Instant>,
    /// The jobs check was given since the last prompt or steer, so it is
    /// not armed (`docs/invocation.md`, "Lifecycle").
    checked: bool,
    /// What each delivery's hooks read: the jobs the log started, folded
    /// from `job_started` and `delegate_started` on the write path.
    pub(crate) starts: super::deliveries::Starts,
}

/// The notice's completion and its delegate's finish, when its claim
/// holds, with the queued records the claim took ahead of them: no
/// `jobs wait` or `stop` already returned the job's final state to the
/// model.
pub(crate) fn claimed(
    notice: JobNotice,
) -> Option<(Vec<Taken>, JobCompleted, Option<DelegateFinished>)> {
    (notice.claim.0)().map(|ahead| (ahead, notice.completed, notice.delegate))
}

impl Loop {
    /// Records an extension's delegate at intake, without starting a turn.
    pub(crate) fn record_extension_job(
        &mut self,
        started: contract::events::JobStarted,
        delegate: contract::events::DelegateStarted,
    ) -> Result<(), Error> {
        self.write(&Event::JobStarted(started), None, None)?;
        self.write(&Event::DelegateStarted(delegate), None, None)?;
        Ok(())
    }

    /// Folds starts sent during the running-list read without admitting other input.
    pub(crate) fn record_waiting_extension_jobs(&mut self) -> Result<(), Error> {
        for delivery in self.inbox.take_extension_jobs() {
            if let Delivery::ExtensionJob(started, delegate) = delivery {
                self.record_extension_job(started, delegate)?;
            }
        }
        Ok(())
    }

    /// Records a claimed extension-owned end, after its delivery hooks,
    /// without waking the model or joining a turn's input.
    pub(crate) fn end_extension_job(&mut self, notice: JobNotice) -> Result<(), Error> {
        self.redact_output(&notice.completed, None)?;
        if let Some((ahead, completed, delegate)) = claimed(notice) {
            let (ahead, completed, delegate) =
                self.deliver_end(None, ahead, completed, delegate)?;
            self.write_job_end(ahead, completed, delegate)?;
        }
        Ok(())
    }

    /// The model-owned ids in a running list, in the same order.
    pub(crate) fn model_running(&self, running: Vec<JobId>) -> Vec<JobId> {
        running
            .into_iter()
            .filter(|id| !self.compaction.carry.owned(&id.0))
            .collect()
    }

    /// The session's jobs: their ends wake the model, and the session does
    /// not end while one runs (`docs/tools.md`, "Background jobs"). Without
    /// them no job ever runs. Installs the watcher-side budget update over
    /// the loop-owned tripwire: the tap holds only a weak reference to the
    /// supplied jobs, so replacing the attachment never retains or stops a
    /// previous registry. Publishes the restored ledger and budget under
    /// the tripwire lock, preserving watcher contributions not yet folded
    /// by only adding ledger lines the map lacks.
    pub fn jobs(mut self, jobs: Arc<dyn Jobs>) -> Self {
        let trip = Arc::clone(&self.spend_trip);
        // Replacing an attachment uninstalls the previous registry's
        // tap first: a still-running delegate on it must neither update
        // the shared tripwire nor stop the detached registry.
        if let Some(previous) = self.ending.jobs.take() {
            previous.install_usage_tap(None);
        }
        // Publishes the restored ledger and budget before the tap runs,
        // so a tap firing between the publish and the install still
        // serialises on the same lock and loses nothing.
        {
            let mut guard = lock(&trip);
            for line in self.ledger.lines() {
                // Preserves watcher records not yet folded: only ledger
                // lines the map lacks join the sum here; the per-line
                // publish on the fold path reconciles the rest.
                guard.publish_missing(line);
            }
            guard.set_budget(self.budget);
        }
        let weak = Arc::downgrade(&jobs);
        let tap: contract::jobs::UsageTap = Arc::new(move |line| {
            // Counts the arrival as pending and folds it atomically: the
            // loop's later acknowledgment of this arrival's delivery keeps
            // this newer value instead of replaying the delivery's older
            // line. The guard is released before stopping delegates.
            let tripped = {
                let mut guard = lock(&trip);
                guard.tap(&line)
            };
            if tripped && let Some(jobs) = weak.upgrade() {
                jobs.stop_delegates();
            }
        });
        jobs.install_usage_tap(Some(tap));
        self.ending.jobs = Some(jobs);
        self
    }

    /// Whether the loop was given the session's jobs.
    pub(crate) fn has_jobs(&self) -> bool {
        self.ending.jobs.is_some()
    }

    /// The jobs still running, in start order.
    pub(crate) fn running(&self) -> Vec<JobId> {
        self.ending
            .jobs
            .as_ref()
            .map(|jobs| jobs.running())
            .unwrap_or_default()
    }

    /// The ending notice for `running`, once per process: true when this
    /// call gave it. Its text is a `message` from Fiber that starts the
    /// next turn, and `jobs_pending_notified` is queued for that turn's
    /// first step (`docs/events.md`, `jobs_pending_notified`).
    pub(crate) fn notify_pending(&mut self, running: Vec<JobId>, input: &mut Vec<Queued>) -> bool {
        if std::mem::replace(&mut self.ending.notified, true) {
            return false;
        }
        self.notice(running, PendingReason::Ending, input);
        true
    }

    /// A prompt or a steer was taken: the session is attended from now,
    /// and the jobs check is armed again.
    pub(crate) fn attended(&mut self) {
        self.ending.attended = Some(self.log.clock().now());
        self.ending.checked = false;
    }

    /// When an idle wait starts the unattended clock: from now, unless a
    /// prompt or an earlier wait already started it.
    pub(crate) fn start_unattended(&mut self) {
        if self.ending.attended.is_none() {
            self.ending.attended = Some(self.log.clock().now());
        }
    }

    /// When the jobs check comes due: the idle delay after the last prompt,
    /// while it is armed and jobs run. `None` with no idle delay, no jobs
    /// running, or the check already given since the last prompt.
    pub(crate) fn check_deadline(&self, model: &[JobId]) -> Option<Instant> {
        let after = self.idle_exit?;
        if self.ending.checked || model.is_empty() {
            return None;
        }
        self.ending.attended?.checked_add(after)
    }

    /// The jobs check, once until the next prompt: a `message` from Fiber
    /// listing the running jobs starts the next turn, and
    /// `jobs_pending_notified` with `reason` `unattended` is queued for its
    /// first step. The session does not end.
    pub(crate) fn check_jobs(&mut self, input: &mut crate::inbox::TurnInput) -> Result<(), Error> {
        let running = self.running();
        self.record_waiting_extension_jobs()?;
        let model = self.model_running(running);
        if !model.is_empty() {
            self.ending.checked = true;
            self.notice(model, PendingReason::Unattended, &mut input.pieces);
        }
        Ok(())
    }

    /// One notice about `running`: its text, as a `message` from Fiber, is
    /// the next turn's input, and `jobs_pending_notified` is queued for that
    /// turn's first step (`docs/events.md`, `jobs_pending_notified`).
    fn notice(&mut self, running: Vec<JobId>, reason: PendingReason, input: &mut Vec<Queued>) {
        input.push(Queued::Steer(
            Message {
                content: vec![ContentPart::Text {
                    text: pending_text(&running, reason, &self.off_names()),
                }],
                sender: Sender {
                    origin: Origin::Fiber,
                    command_id: None,
                },
            },
            Hooked::default(),
        ));
        self.queued.push_back(Queued::Pending(running, reason));
    }

    /// The deadline an idle wait keeps, from the `deadline` it began with:
    /// none while a job runs, since idle means no jobs running, and never
    /// before the idle delay has passed since a wait saw the last job end
    /// (`docs/invocation.md`, "Lifecycle"). The caller reads the running
    /// list and drains the inbox before filtering out extension-owned jobs.
    pub(crate) fn idle_until(
        &mut self,
        deadline: Option<Instant>,
        model: &[JobId],
    ) -> Option<Instant> {
        let deadline = deadline?;
        if !model.is_empty() {
            self.ending.ran = true;
            return None;
        }
        // A session message waiting to join a turn keeps the session from
        // being idle (`docs/invocation.md`, "Lifecycle").
        if self.holds_message() {
            return None;
        }
        if std::mem::take(&mut self.ending.ran) {
            self.ending.quiet = self.idle_deadline();
        }
        Some(
            self.ending
                .quiet
                .map_or(deadline, |quiet| quiet.max(deadline)),
        )
    }

    /// A notice taken while a turn runs or an approval waits: queued for
    /// the next step boundary, after anything already queued. The claim
    /// is asked when the notice is written, not here; the output file
    /// pass runs now, at intake.
    pub(crate) fn admit_job(&mut self, notice: JobNotice, turn: &TurnId) -> Result<(), Error> {
        self.redact_output(&notice.completed, Some(turn))?;
        self.queued.push_back(Queued::Notice(notice));
        Ok(())
    }

    /// `turn_started`'s input, from what the idle wait collected, in
    /// arrival order: each message as a `message` item, each run of
    /// consecutive job notices and monitor batches as one `jobs` item that
    /// names each job once. They are queued, so their `job_completed` and
    /// `job_line` lines are written at the first step boundary
    /// (`docs/events.md`, `turn_started`). The second part is the contexts
    /// the `before_message` hooks added, in order, for the turn to write
    /// after `turn_started`.
    pub(crate) fn turn_input(
        &mut self,
        pieces: Vec<Queued>,
    ) -> (
        Vec<InputItem>,
        Vec<contract::hook::Context>,
        Vec<contract::hook::StateLine>,
    ) {
        let mut input: Vec<InputItem> = Vec::new();
        // Every held `shell_command` line joins this turn first, in `seq`
        // order: the `turn_started` naming them releases them.
        for seq in self.compaction.carry.pending() {
            input.push(InputItem::ShellCommand { seq: Seq(seq) });
        }
        let mut contexts = Vec::new();
        let mut state = Vec::new();
        for piece in pieces {
            match piece {
                Queued::Steer(message, hooked) => {
                    state.extend(hooked.state);
                    contexts.extend(hooked.context);
                    let git = crate::status::driver_git(
                        &message.sender,
                        &self.workspace,
                        self.log.clock().as_ref(),
                    );
                    input.push(InputItem::Message {
                        content: message.content,
                        sender: message.sender,
                        git,
                        changed_by: hooked.changed_by,
                    });
                }
                Queued::Compaction(command_id, instructions) => {
                    input.push(InputItem::Compaction {
                        command_id: command_id.clone(),
                    });
                    self.queued
                        .push_back(Queued::Compaction(command_id, instructions));
                }
                Queued::Job(ahead, completed, delegate) => {
                    name_job(&mut input, &completed.job_id);
                    self.queued
                        .push_back(Queued::Job(ahead, completed, delegate));
                }
                // Notices are claimed at admission while idle and at the
                // move into a turn's input while running: none reaches a
                // turn unclaimed.
                Queued::Notice(..) => unreachable!("notices are claimed before a turn takes them"),
                // A monitor's batch: named in a `jobs` item when it starts a turn.
                Queued::Line(line) => {
                    name_job(&mut input, &line.job_id);
                    self.queued.push_back(Queued::Line(line));
                }
                // A `jobs_pending_notified` a cancelled turn kept: its
                // message is already logged, so it is no input item, and is
                // written at the first step boundary.
                Queued::Pending(ids, reason) => self.queued.push_back(Queued::Pending(ids, reason)),
            }
        }
        (input, contexts, state)
    }

    /// Writes each `jobs_pending_notified` at the front of the queue: the
    /// ending notice or the jobs check queues it before anything else, and
    /// it is the first line after its turn's first `step_started`
    /// (`docs/events.md`, `jobs_pending_notified`).
    pub(crate) fn write_pending(&mut self, turn: &TurnId) -> Result<(), Error> {
        while let Some(Queued::Pending(..)) = self.queued.front() {
            if let Some(Queued::Pending(job_ids, reason)) = self.queued.pop_front() {
                let event = Event::JobsPendingNotified(JobsPendingNotified { job_ids, reason });
                self.append(&event, turn, None)?;
            }
        }
        Ok(())
    }

    /// Writes everything queued, in arrival order: a steer as
    /// `steering_applied`, a notice whose claim holds as its delegate's
    /// finish (`delegate_finished`, bounded) then its end as
    /// `job_completed` with no action, a refused notice as nothing.
    /// Returns whether a steer was written.
    pub(crate) fn write_queued(&mut self, turn: &TurnId) -> Result<bool, Error> {
        let mut steered = false;
        while let Some(piece) = self.queued.pop_front() {
            let event = match piece {
                Queued::Steer(message, hooked) => {
                    steered = true;
                    self.write_carried(hooked.state, Some(turn))?;
                    let git = crate::status::driver_git(
                        &message.sender,
                        &self.workspace,
                        self.log.clock().as_ref(),
                    );
                    self.append(
                        &Event::SteeringApplied(contract::events::SteeringApplied {
                            content: message.content,
                            sender: message.sender,
                            git,
                            changed_by: hooked.changed_by,
                        }),
                        turn,
                        None,
                    )?;
                    for added in hooked.context {
                        self.write_carried(added.state, Some(turn))?;
                        self.append(
                            &Event::ContextAdded(ContextAdded {
                                text: added.text,
                                extension: added.extension,
                                hook: "before_message".into(),
                            }),
                            turn,
                            None,
                        )?;
                    }
                    continue;
                }
                // The claim is asked here, at the step boundary that
                // writes the notice.
                Queued::Notice(notice) => {
                    if let Some((ahead, completed, delegate)) = claimed(notice) {
                        self.write_end(turn, ahead, completed, delegate)?;
                    }
                    continue;
                }
                Queued::Job(ahead, completed, delegate) => {
                    self.write_end(turn, ahead, completed, delegate)?;
                    continue;
                }
                Queued::Line(line) => Event::JobLine(self.deliver_line(line, Some(turn))?),
                // Held for the step's compaction check, which runs it.
                Queued::Compaction(_, instructions) => {
                    self.compaction.held.push(instructions);
                    continue;
                }
                Queued::Pending(job_ids, reason) => {
                    Event::JobsPendingNotified(JobsPendingNotified { job_ids, reason })
                }
            };
            self.append(&event, turn, None)?;
        }
        Ok(steered)
    }

    /// A claimed job's end: the queued records taken ahead first, then
    /// its delegate's final message, bounded as it is written, then
    /// `job_completed`.
    fn write_end(
        &mut self,
        turn: &TurnId,
        ahead: Vec<Taken>,
        completed: JobCompleted,
        delegate: Option<DelegateFinished>,
    ) -> Result<(), Error> {
        let (ahead, completed, delegate) =
            self.deliver_end(Some(turn), ahead, completed, delegate)?;
        // Already hooked above: the raw write, so the hooks run once.
        for taken in ahead {
            self.write_taken_raw(taken, Some(turn), None)?;
        }
        if let Some(finished) = delegate {
            let event =
                super::calls::job_event(JobRecord::DelegateFinished(finished), self.log.read_off());
            self.append(&event, turn, None)?;
        }
        self.append(&Event::JobCompleted(completed), turn, None)?;
        Ok(())
    }

    /// Moves everything queued into a turn's input, in arrival order: a
    /// notice is claimed at the move, held as a job's end, refused as
    /// nothing, so a notice no settle took never starts a turn on its
    /// own.
    pub(crate) fn take_queued(&mut self) -> Vec<Queued> {
        self.queued
            .drain(..)
            .filter_map(|piece| match piece {
                Queued::Notice(notice) => claimed(notice)
                    .map(|(ahead, completed, delegate)| Queued::Job(ahead, completed, delegate)),
                piece @ (Queued::Steer(..)
                | Queued::Job(..)
                | Queued::Line(_)
                | Queued::Compaction(..)
                | Queued::Pending(..)) => Some(piece),
            })
            .collect()
    }

    /// Writes orphan ends in start order ([`Orphans`]): each orphan is its
    /// orphaned completion as-is, or the settled pair the delegate's own log
    /// supplied, `delegate_finished` immediately before `job_completed`;
    /// a keeper-completed job gets its missing `delegate_finished` after its
    /// existing completion (`docs/delegates.md`, "Lifetime"). The orphaned
    /// completion says the process that ran the job died with the one
    /// that wrote the log; a settled pair reports the exit the delegate
    /// wrote itself. Nothing touches a process (`docs/events.md`,
    /// "Resume"). Settled finishes run `after_tool` before their new records
    /// are written. A suspended turn's batch is still open, and a message there
    /// would separate its calls from their results, so those notices join the
    /// conversation once [`Loop::finish_suspended`] has written the batch's
    /// results, where `rebuild` renders them too; a settled finish's final text
    /// joins `held`, as a live finish does.
    pub(crate) fn mark_orphans(&mut self, orphans: Vec<OrphanEnd>) -> Result<(), Error> {
        for orphan in orphans {
            let (mut finish, completed, start) = match orphan {
                OrphanEnd::Orphaned(completed) => (OrphanFinish::Pair(None), completed, None),
                #[cfg(test)]
                OrphanEnd::Settled(finished, completed) => {
                    (OrphanFinish::Pair(Some(finished)), *completed, None)
                }
                OrphanEnd::SettledForDelivery(finished, completed, start) => {
                    (OrphanFinish::Pair(Some(finished)), *completed, Some(start))
                }
                OrphanEnd::FinishedAlready(completed) => {
                    (OrphanFinish::Pair(None), *completed, None)
                }
                OrphanEnd::FinishAfterCompleted(finished, completed, start) => {
                    (OrphanFinish::Only(finished), *completed, Some(start))
                }
            };
            if let Some(start) = start {
                self.ending.starts.fold(&Event::JobStarted(start));
                finish = match finish {
                    OrphanFinish::Pair(Some(raw)) => {
                        let process = completed.process.clone();
                        let delivered =
                            self.deliver_finish(raw, completed.status, process.as_ref(), None)?;
                        OrphanFinish::Pair(Some(crate::delegated::bounded(
                            delivered,
                            self.log.read_off(),
                        )))
                    }
                    OrphanFinish::Pair(None) => OrphanFinish::Pair(None),
                    OrphanFinish::Only(raw) => {
                        let process = completed.process.clone();
                        let delivered =
                            self.deliver_finish(raw, completed.status, process.as_ref(), None)?;
                        OrphanFinish::Only(crate::delegated::bounded(
                            delivered,
                            self.log.read_off(),
                        ))
                    }
                };
            }
            let finished = match finish {
                OrphanFinish::Only(finished) => {
                    if self.suspended.is_some() {
                        self.log
                            .append(&Event::DelegateFinished(finished.clone()), None, None)?;
                    } else {
                        self.write(&Event::DelegateFinished(finished.clone()), None, None)?;
                    }
                    if !self.compaction.carry.owned(&finished.job_id.0) {
                        self.held.push(Input::User {
                            text: delegate_text(&finished),
                            images: Vec::new(),
                        });
                    }
                    continue;
                }
                OrphanFinish::Pair(finished) => finished,
            };
            if self.suspended.is_some() {
                if let Some(finished) = &finished {
                    let event = Event::DelegateFinished(finished.clone());
                    self.log.append(&event, None, None)?;
                    if !self.compaction.carry.owned(&finished.job_id.0) {
                        self.held.push(Input::User {
                            text: delegate_text(finished),
                            images: Vec::new(),
                        });
                    }
                }
                let event = Event::JobCompleted(completed.clone());
                self.log.append(&event, None, None)?;
                self.compaction.carry.fold_jobs(&event);
                if !self.compaction.carry.owned(&completed.job_id.0) {
                    self.held.push(Input::User {
                        text: notice_text(&completed),
                        images: Vec::new(),
                    });
                }
                continue;
            }
            if let Some(finished) = finished {
                self.write(&Event::DelegateFinished(finished), None, None)?;
            }
            self.write(&Event::JobCompleted(completed), None, None)?;
        }
        Ok(())
    }
}

/// Names `id` in the `jobs` item `input` ends with, once, or starts one.
fn name_job(input: &mut Vec<InputItem>, id: &JobId) {
    if let Some(InputItem::Jobs { job_ids }) = input.last_mut() {
        if !job_ids.contains(id) {
            job_ids.push(id.clone());
        }
    } else {
        input.push(InputItem::Jobs {
            job_ids: vec![id.clone()],
        });
    }
}

/// A resume end's finish, keeping the finish-only delivery case explicit.
enum OrphanFinish {
    Pair(Option<DelegateFinished>),
    Only(DelegateFinished),
}

/// One resume end: the orphaned completion as-is, the settled pair the
/// delegate's own exit line supplied, or the missing finish after an existing
/// keeper completion. [`Loop::resume`] builds the list;
/// [`Loop::mark_orphans`] writes it.
pub(crate) enum OrphanEnd {
    /// No `fiber_exited` settled the job: the orphan marking stands.
    Orphaned(JobCompleted),
    /// Settled from the delegate's own exit line and delivered through
    /// `after_tool` before bounding or writing. The final parent start is
    /// carried so its tool is available to tool-scoped hooks.
    SettledForDelivery(
        DelegateFinished,
        Box<JobCompleted>,
        contract::events::JobStarted,
    ),
    /// The current run already has a finish: write only its missing completion.
    FinishedAlready(Box<JobCompleted>),
    /// Settled pair used by direct unit tests of orphan writing.
    #[cfg(test)]
    Settled(DelegateFinished, Box<JobCompleted>),
    /// The keeper already wrote `job_completed`; deliver only the finish
    /// after it, from the delegate's own exited run.
    FinishAfterCompleted(
        DelegateFinished,
        Box<JobCompleted>,
        contract::events::JobStarted,
    ),
}

/// Resume work staged by history and drained at the start of `Loop::run`.
#[derive(Default)]
pub(crate) struct StagedTail {
    pub(crate) settled: Vec<OrphanEnd>,
    pub(crate) backfill: Vec<(contract::SessionId, Vec<contract::events::UsageRecorded>)>,
    pub(crate) settings: Option<contract::events::ModelSettings>,
}

/// Accumulates job starts, finishes and completions while folding history.
#[derive(Default)]
pub(crate) struct Orphans {
    pub(crate) parent_runs: HashMap<JobId, ParentRun>,
    started: Vec<JobId>,
    folded_settled: HashSet<JobId>,
}

#[derive(Clone)]
pub(crate) struct ParentRun {
    pub(crate) count: usize,
    pub(crate) started: contract::events::JobStarted,
    pub(crate) finished: bool,
}

impl Orphans {
    /// Folds one durable line's event. A `job_started` reopens its job:
    /// a later run a crash cut short is still owed its orphaned end.
    pub(crate) fn fold(&mut self, event: &Event) {
        if let Event::JobStarted(job) = event {
            if job.kind == Some(contract::events::JobKind::Detached) {
                return;
            }
            let run = self
                .parent_runs
                .entry(job.job_id.clone())
                .or_insert_with(|| ParentRun {
                    count: 0,
                    started: job.clone(),
                    finished: false,
                });
            run.count += 1;
            run.started = job.clone();
            run.finished = false;
            self.started.push(job.job_id.clone());
            self.folded_settled.remove(&job.job_id);
        } else if let Event::DelegateFinished(finished) = event {
            if let Some(run) = self.parent_runs.get_mut(&finished.job_id) {
                run.finished = true;
            }
        } else if let Event::JobCompleted(job) = event {
            self.folded_settled.insert(job.job_id.clone());
        }
    }

    /// The jobs started and never settled, in start order, each once.
    pub(crate) fn finish(self) -> (Vec<JobCompleted>, HashMap<JobId, ParentRun>) {
        let Self {
            started,
            mut folded_settled,
            parent_runs,
        } = self;
        let orphans = started
            .into_iter()
            .filter(|id| folded_settled.insert(id.clone()))
            .map(|job_id| JobCompleted {
                job_id,
                status: Outcome::Failed,
                error: Some(Failure {
                    code: ErrorCode::Orphaned,
                    message: ORPHANED.to_owned(),
                    retry_after_ms: None,
                    provider: None,
                }),
                process: None,
                output_tail: None,
                notice: None,
                changed_by: None,
                protected_paths: None,
            })
            .collect();
        (orphans, parent_runs)
    }
}

/// What a notice about running jobs tells the model, naming `job_ids`: the
/// ending notice, or the jobs check. It is logged as its turn's `message`
/// item, which a resume renders as it does any message
/// (`docs/prompt-cache.md`). A clause sending the model to a tool in `off`
/// is left out.
fn pending_text(job_ids: &[JobId], reason: PendingReason, off: &BTreeSet<String>) -> String {
    let ids: Vec<&str> = job_ids.iter().map(|id| id.0.as_str()).collect();
    let mut template = message(match reason {
        PendingReason::Ending => "jobs-pending",
        PendingReason::Unattended => "jobs-check",
    })
    .trim_end()
    .to_owned();
    for (tool, clause) in [
        (
            JOB_CONTROL,
            " Stop with `jobs stop` only jobs you no longer need, such as one started by mistake.",
        ),
        (
            COMMAND_RUNNER,
            " A process meant to outlive the session must be started with `shell` and `detach: true`.",
        ),
        (
            JOB_CONTROL,
            ", and stop with `jobs stop` any that look hung or that you no longer need",
        ),
    ] {
        if off.contains(tool) {
            template = template.replacen(clause, "", 1);
        }
    }
    fill(&template, &[("job_ids", ids.join(", ").as_str())])
}

/// What a `job_line` tells the model: the monitor's batch, and the count
/// the rate limit suppressed when there is one. Read from the line alone,
/// so a resume renders the same bytes.
pub(crate) fn line_text(line: &JobLine) -> String {
    let mut text = fill(
        message("job-line").trim_end(),
        &[
            ("job_id", line.job_id.0.as_str()),
            ("lines", line.lines.as_str()),
        ],
    );
    if let Some(suppressed) = line.suppressed {
        text.push('\n');
        text.push_str(&fill(
            message("job-line-suppressed").trim_end(),
            &[("suppressed", suppressed.to_string().as_str())],
        ));
    }
    text
}

/// What a `delegate_finished` with no action tells the model: the
/// delegate's final message, the file holding it whole when the line names
/// one, then its questions when it ended asking.
/// Read from the line alone, so a resume renders the same bytes.
pub(crate) fn delegate_text(finished: &DelegateFinished) -> String {
    let mut text = if finished.text.is_empty() {
        fill(
            message("delegate-finished-empty").trim_end(),
            &[("job_id", finished.job_id.0.as_str())],
        )
    } else {
        fill(
            message("delegate-finished").trim_end(),
            &[
                ("job_id", finished.job_id.0.as_str()),
                ("text", finished.text.as_str()),
            ],
        )
    };
    if let Some(file) = finished
        .artifact_absolute
        .as_ref()
        .filter(|_| !finished.text.is_empty())
    {
        text.push_str("\nFull final message: ");
        text.push_str(file);
    }
    if let Some(questions) = finished
        .questions
        .as_ref()
        .filter(|asked| !asked.is_empty())
    {
        let rendered = questions
            .iter()
            .map(|asked| format!("{}: {}", asked.header, asked.question))
            .collect::<Vec<_>>()
            .join("\n");
        text.push('\n');
        text.push_str(&fill(
            message("delegate-questions").trim_end(),
            &[("questions", rendered.as_str())],
        ));
    }
    text
}

/// What a `job_completed` with no action tells the model: the hook's
/// rewritten notice when one changed it, else the job, how it ended,
/// then any exit code, signal, error and last output. Read from the line
/// alone, so a resume renders the same bytes.
pub(crate) fn notice_text(completed: &JobCompleted) -> String {
    if let Some(notice) = &completed.notice {
        return notice.clone();
    }
    let status = match completed.status {
        Outcome::Completed => "completed",
        Outcome::Failed => "failed",
        Outcome::Cancelled => "cancelled",
    };
    let mut text = fill(
        message("job-completed").trim_end(),
        &[("job_id", completed.job_id.0.as_str()), ("status", status)],
    );
    let process = completed.process.as_ref();
    if let Some(code) = process.and_then(|process| process.exit_code) {
        text.push_str(&format!("\nExit code {code}."));
    }
    if let Some(signal) = process.and_then(|process| process.signal.as_deref()) {
        text.push_str(&format!("\nKilled by {signal}."));
    }
    // A shell's error repeats its exit code or signal line; it is said
    // once.
    if let Some(error) = &completed.error
        && !text.lines().any(|line| line == error.message.trim_end())
    {
        text.push('\n');
        text.push_str(error.message.trim_end());
    }
    // A failed model call keeps the provider's own words on their own
    // labelled line, directly after Fiber's message.
    if let Some(line) = completed
        .error
        .as_ref()
        .and_then(|error| error.provider.as_ref())
        .and_then(contract::shapes::ProviderFailure::provider_line)
    {
        text.push('\n');
        text.push_str(line.strip_suffix('\n').unwrap_or(&line));
    }
    if let Some(tail) = &completed.output_tail {
        text.push_str("\nLast output:\n");
        text.push_str(tail.trim_end());
    }
    if let Some(paths) = &completed.protected_paths {
        for line in paths.warning_lines() {
            text.push('\n');
            text.push_str(&line);
        }
    }
    text
}

#[cfg(test)]
#[path = "jobs_tests.rs"]
mod tests;
