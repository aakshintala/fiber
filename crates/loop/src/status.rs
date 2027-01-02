//! The session's own summary of itself (`docs/events.md`, `session_status`).
//!
//! An observer thread folds the session's event stream into a
//! [`SessionStatus`] and emits it, ephemeral, whenever a field changes. It
//! reads the stream through a watcher, so it sees every line the loop writes
//! from every site, once, in order.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::thread::{Builder, JoinHandle};
use std::time::Duration;

use contract::clock::Clock;
use contract::emit::Emit;
use contract::events::{
    CacheLifetime, ContextFill, Event, EventKind, Git, InputItem, Interaction, NamedBy,
    PreambleReason, SentTool, SessionState, SessionStatus, Waiting, WaitingKind,
};
use contract::shapes::{ContentPart, Origin, Tokens, Usage};
use contract::{ActionId, Envelope, JobId, RequestId, SessionId};
use log::{Injector, Log, Watcher};
use support::text::one_line;

use crate::Loop;
use crate::naming::clean_name;

use crate::usage::Ledger;

/// The control line that ends history: every line before it is folded
/// without emitting.
const LIVE: &str = "status_live";

/// The control lines are internal: they go to this watcher alone, never to a client or the log.
const STOP: &str = "status_stop";

/// The control line that wakes the observer when a branch read finishes.
const GIT: &str = "status_git";

/// The maximum time the workspace branch probe gets to exit.
const GIT_BRANCH_BOUND: Duration = Duration::from_secs(2);

#[cfg(test)]
fn status_git_fixture_dir() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/status_git")
}

/// A classified subject, kept only on this watcher's queue.
const SUBJECT: &str = "status_subject";

/// The control line that marks an accepted `close`: the fold sets
/// `closing` and emits it before the loop answers. A control kind like
/// the others: it goes to the status watcher alone, never to a client or
/// the log.
const CLOSING: &str = "status_closing";

/// The reply half a close request carries: sent once the `session_status`
/// with `closing` is what the log serves, dropped when the observer ends.
type Published = std::sync::mpsc::Sender<()>;

/// What a state is, for deciding when `since` restarts: the state's kind,
/// and the tool name or request id it names.
type Key = (&'static str, Option<String>);

/// Reads the jobs running now.
pub(crate) type Running = Box<dyn Fn() -> Vec<JobId> + Send>;

/// Reads the workspace's branch: `None` outside a git repository.
type Branch = Box<dyn Fn() -> Option<Git> + Send + Sync>;

/// Prevents branch probes from starting after shutdown and discards results
/// from probes that finish after shutdown.
#[derive(Default)]
struct GitChild {
    state: Mutex<GitChildState>,
}

#[derive(Default)]
struct GitChildState {
    stopped: bool,
}

struct GitOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
}

impl GitChild {
    fn output(
        &self,
        command: &mut Command,
        bound: Duration,
        clock: &dyn Clock,
    ) -> Option<GitOutput> {
        {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.stopped {
                return None;
            }
        }
        let output = support::git::output_bounded(command, bound, clock).ok()?;
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.stopped {
            return None;
        }
        Some(GitOutput {
            status: output.status,
            stdout: output.stdout,
        })
    }

    fn stop(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.stopped = true;
    }
}

/// Reads the `full` connections attached now.
pub(crate) type Count = Box<dyn Fn() -> u32 + Send>;

/// The fold of the session's lines into one [`SessionStatus`].
pub(crate) struct Fold {
    name: Option<String>,
    name_by: Option<NamedBy>,
    /// The first driver prompt, once a turn carried one.
    first_prompt: Option<String>,
    workspace: String,
    project: String,
    /// The project's identity path, when the loop was told it.
    project_path: Option<String>,
    parent: Option<SessionId>,
    supervised: bool,
    model: String,
    thinking: Option<String>,
    window: Option<u64>,
    /// Each requested call's tool name, by action.
    tools: BTreeMap<ActionId, String>,
    /// Started calls not yet completed, in start order.
    running_calls: Vec<ActionId>,
    /// Requests waiting on a person, in the order requested.
    pending: Vec<Waiting>,
    turn_running: bool,
    /// Each call with a `tool_call_started`, by action.
    started_calls: BTreeSet<ActionId>,
    /// Unanswered requests a resumed process may raise again: every
    /// approval, and a question `suspend::interaction_pending` would take.
    resumable: BTreeSet<RequestId>,
    /// The requests a process start cut off, kept until the next turn: a
    /// later `fiber_exited` may still suspend on one.
    cut: Vec<Waiting>,
    /// The last process exited suspended on a pending approval or question:
    /// the next one finishes its turn.
    resumes_turn: bool,
    retrying: bool,
    /// True once the session accepted `close`: nothing clears it.
    closing: bool,
    context: Option<u64>,
    /// The latest cache-pinning request's end, as `ts`: none until the
    /// first qualifying `usage_recorded`.
    cache_ts: Option<u64>,
    /// The preamble's cache lifetime; the countdown counts from the
    /// pinned end through it.
    lifetime: Option<CacheLifetime>,
    /// What the latest preamble built with, for telling an unchanged
    /// resume from one that rebuilt the cache's inputs.
    preamble_tag: Option<PreambleTag>,
    ledger: Ledger,
    spend: Usage,
    /// Delegates started and not yet finished.
    delegates: BTreeSet<JobId>,
    /// The jobs running at the latest read.
    running: Vec<JobId>,
    git: Option<Git>,
    git_child: Arc<GitChild>,
    clients: u32,
    /// The status as last computed: `observe` builds it once per folded
    /// line instead of twice.
    last: SessionStatus,
    since: Option<u64>,
    started: u64,
    process_started: Option<u64>,
    /// The `output_at` value last written: reset on
    /// `assistant_message_started`, `turn_started` and `turn_completed`,
    /// and emitted only with `streaming` or `retrying`.
    output_at: Option<u64>,
    /// The `tool_output_at` value last written: reset when no call is
    /// running, and emitted only with `tool`.
    tool_output_at: Option<u64>,
    /// The latest `tool_call_requested`'s name and as-sent arguments, for
    /// counting the repeat run.
    last_call: Option<(String, serde_json::Value)>,
    /// How many calls in a row, ending with the latest, had the same name
    /// and the same arguments.
    repeat_run: u64,
    calls: u64,
    turns: u64,
    step: Option<String>,
    latest: Option<(String, serde_json::Map<String, serde_json::Value>)>,
    pending_subject: Option<(serde_json::Value, Option<String>)>,
    /// Whether history is folded: from then on `running` and clients are read.
    live: bool,
    read_running: Running,
    /// The branch reader moves to its worker when the observer starts.
    read_git: Option<Branch>,
    read_clients: Count,
}

impl Fold {
    /// A fold that knows only what the loop was built with.
    pub(crate) fn new(
        project: String,
        workspace: String,
        model: String,
        window: Option<u64>,
        read_running: Running,
        read_git: Branch,
        read_clients: Count,
    ) -> Self {
        let ledger = Ledger::default();
        let spend = ledger.usage();
        let mut fold = Self {
            name: None,
            name_by: None,
            first_prompt: None,
            project,
            project_path: None,
            workspace,
            parent: None,
            supervised: false,
            model,
            thinking: None,
            window,
            tools: BTreeMap::new(),
            running_calls: Vec::new(),
            pending: Vec::new(),
            turn_running: false,
            started_calls: BTreeSet::new(),
            resumable: BTreeSet::new(),
            cut: Vec::new(),
            resumes_turn: false,
            retrying: false,
            closing: false,
            context: None,
            spend,
            ledger,
            delegates: BTreeSet::new(),
            running: Vec::new(),
            git: None,
            git_child: Arc::new(GitChild::default()),
            clients: 0,
            last: SessionStatus {
                name: String::new(),
                named: false,
                workspace: String::new(),
                project: String::new(),
                project_path: None,
                parent: None,
                supervised: false,
                model: String::new(),
                thinking: None,
                state: SessionState::Idle,
                since: 0,
                output_at: None,
                tool_output_at: None,
                started: 0,
                process_started: None,
                calls: 0,
                repeats: None,
                turns: Some(0),
                step: None,
                git: None,
                context: None,
                cache_expires: None,
                spend: Usage {
                    tokens: Tokens {
                        input: 0,
                        cache_read: 0,
                        cache_write: BTreeMap::new(),
                        output: 0,
                    },
                    cost: Some(0.0),
                    subscription_cost: 0.0,
                },
                closing: false,
                delegates: 0,
                jobs: 0,
                clients: 0,
            },
            since: None,
            started: 0,
            process_started: None,
            output_at: None,
            tool_output_at: None,
            last_call: None,
            repeat_run: 0,
            calls: 0,
            cache_ts: None,
            lifetime: None,
            preamble_tag: None,
            turns: 0,
            step: None,
            latest: None,
            pending_subject: None,
            live: false,
            read_running,
            read_git: Some(read_git),
            read_clients,
        };
        fold.last = fold.status();
        fold
    }

    /// Accepts `close`: sets `closing` once and recomputes the status.
    /// True when the status changed, as `subject` does.
    pub(crate) fn close(&mut self) -> bool {
        if self.closing {
            return false;
        }
        self.closing = true;
        self.last = self.status();
        true
    }

    /// History is folded: reads the jobs and clients now; live branch
    /// refreshes are requested here and at each turn start.
    pub(crate) fn go_live(&mut self) {
        self.live = true;
        self.running = (self.read_running)();
        self.clients = (self.read_clients)();
        self.last = self.status();
    }

    /// Folds a branch-read result. Equal values leave the status untouched.
    fn git(&mut self, git: Option<Git>) -> bool {
        if self.git == git {
            return false;
        }
        self.git = git;
        self.last = self.status();
        true
    }

    /// Folds `line`. True when a field of the status changed.
    pub(crate) fn observe(&mut self, line: &Envelope) -> bool {
        // An ephemeral line is a delta, apart from the retry notice, the
        // connection count, and the output deltas the `output_at` and
        // `tool_output_at` facts fold.
        if !line.is_durable()
            && line.kind() != EventKind::RetryScheduled
            && line.kind() != EventKind::Clients
            && !is_output_delta(line.kind())
        {
            return false;
        }
        // A line that does not read is skipped: the fold never panics.
        let Ok(Some(event)) = Event::from_envelope(line) else {
            return false;
        };
        let key = self.key();
        self.apply(&event, line);
        // The connection count moves only on a `clients` line: a
        // streaming reply does not re-read it per delta.
        if self.live && !is_output_delta(line.kind()) {
            self.clients = (self.read_clients)();
        }
        if self.since.is_none() || self.key() != key {
            self.since = Some(line.ts);
        }
        let status = self.status();
        let changed = status != self.last;
        self.last = status;
        changed
    }

    /// Holds the latest classification even when its request is still in
    /// the lagged watcher's history. Equal call payloads have equal subjects.
    pub(crate) fn subject(&mut self, line: &Envelope) -> bool {
        let Some(call) = line.payload.get("call") else {
            return false;
        };
        let subject = line
            .payload
            .get("subject")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        self.pending_subject = Some((call.clone(), subject.clone()));
        if let Some((name, payload)) = &self.latest
            && call.as_object() == Some(payload)
        {
            self.step = Some(call_step(name, subject.as_deref()));
        }
        let status = self.status();
        let changed = status != self.last;
        self.last = status;
        changed
    }

    fn apply(&mut self, event: &Event, line: &Envelope) {
        match event {
            Event::SessionStarted(started) => {
                self.started = line.ts;
                self.workspace.clone_from(&started.workspace);
                self.parent = started.parent.as_ref().map(|p| p.session_id.clone());
                self.supervised = started.supervised;
            }
            Event::SessionNamed(named) => {
                self.name.clone_from(&named.name);
                self.name_by = Some(named.by);
            }
            Event::PreambleBuilt(built) => {
                self.model.clone_from(&built.model);
                self.thinking.clone_from(&built.thinking);
                self.window = Some(built.context_window);
                // A process that built its preamble no longer waits on an offer.
                self.pending.retain(|p| p.kind != WaitingKind::Offer);
                // The countdown counts through the latest preamble's
                // lifetime. A resume that rebuilt the cache's inputs
                // starts a cold cache; an unchanged one keeps the old
                // chain alive, so the pin stays.
                self.lifetime = Some(built.cache_lifetime);
                let tag = PreambleTag::of(built);
                if built.reason == PreambleReason::Resume
                    && self.preamble_tag.as_ref().is_some_and(|prev| *prev != tag)
                {
                    self.cache_ts = None;
                }
                self.preamble_tag = Some(tag);
            }
            Event::ModelChanged(changed) => {
                self.model.clone_from(&changed.after.model);
                self.thinking.clone_from(&changed.after.thinking);
                // A vendor holds its cache per account or workspace, so
                // the new label starts with a cold cache
                // (`docs/prompt-cache.md`, "Switching model").
                self.cache_ts = None;
            }
            Event::TurnStarted(started) => {
                if line.turn_id.is_some() {
                    self.turns += 1;
                }
                if self.first_prompt.is_none() {
                    self.first_prompt = clean_first_prompt(&started.input);
                }
                self.turn_running = true;
                self.cut.clear();
                self.retrying = false;
                // A new turn is a new request: no output yet.
                self.output_at = None;
                self.refresh_running();
            }
            Event::TurnCompleted(_) => {
                self.turn_running = false;
                self.retrying = false;
                // No live request and no running call: neither output
                // fact applies.
                self.output_at = None;
                self.tool_output_at = None;
                // A completed turn's calls are named nowhere further:
                // pending summaries were stored at request time, and no
                // running call or turn is left to name.
                self.tools.clear();
                self.running_calls.clear();
                self.pending.clear();
                self.refresh_running();
            }
            Event::RetryScheduled(_) => self.retrying = true,
            // A new model call is a new request: the retry is a new action.
            Event::AssistantMessageStarted(_) => {
                self.retrying = false;
                self.output_at = None;
            }
            Event::StepStarted(_) => self.retrying = false,
            // Every output delta of the current request moves the
            // `output_at` candidate through the 10-second gate.
            Event::AssistantMessageDelta(_)
            | Event::ReasoningDelta(_)
            | Event::ToolCallArgumentsDelta(_) => gate_output(&mut self.output_at, line.ts),
            // Every delta of a running call moves the `tool_output_at`
            // candidate through the same gate.
            Event::ToolCallDelta(_) => gate_output(&mut self.tool_output_at, line.ts),
            Event::ToolCallRequested(call) => {
                self.calls += 1;
                let arguments = normalize_arguments(&call.arguments);
                if self
                    .last_call
                    .as_ref()
                    .is_some_and(|(name, args)| *name == call.name && *args == arguments)
                {
                    self.repeat_run += 1;
                } else {
                    self.repeat_run = 1;
                }
                self.last_call = Some((call.name.clone(), arguments));
                self.step = Some(one_line(&call.name));
                self.latest = Some((call.name.clone(), line.payload.clone()));
                if let Some((payload, subject)) = &self.pending_subject
                    && payload.as_object() == Some(&line.payload)
                {
                    self.step = Some(call_step(&call.name, subject.as_deref()));
                }
                if let Some(id) = &line.action_id {
                    self.tools.insert(id.clone(), call.name.clone());
                }
            }
            Event::ToolCallStarted(_) => {
                if let Some(id) = &line.action_id {
                    self.started_calls.insert(id.clone());
                    self.running_calls.push(id.clone());
                }
            }
            Event::ToolCallCompleted(_) => {
                if let Some(id) = &line.action_id {
                    self.running_calls.retain(|call| call != id);
                    // A completed call is named nowhere further: it is
                    // no longer running, and its approval was requested
                    // before it started.
                    self.tools.remove(id);
                    if self.running_calls.is_empty() {
                        self.tool_output_at = None;
                    }
                }
            }
            Event::PermissionRequested(asked) => {
                let summary = self.tool_of(line.action_id.as_ref());
                self.resumable.insert(asked.request_id.clone());
                self.pending.push(Waiting {
                    request_id: asked.request_id.clone(),
                    kind: WaitingKind::Approval,
                    summary,
                });
            }
            Event::PermissionResolved(resolved) => {
                if let Some(id) = &resolved.request_id {
                    self.resumable.remove(id);
                    self.pending.retain(|p| p.request_id != *id);
                }
            }
            Event::InteractionRequested(asked) => {
                // The latest logging of a request stands.
                let resumes = asked.resumes
                    && asked.extension.is_none()
                    && matches!(asked.action_ids.as_deref(), Some([call]) if self.started_calls.contains(call));
                if resumes {
                    self.resumable.insert(asked.request_id.clone());
                } else {
                    self.resumable.remove(&asked.request_id);
                }
                let text = match &asked.interaction {
                    Interaction::Form { fields } => fields.first().map(|f| f.question.clone()),
                    Interaction::Confirm { prompt }
                    | Interaction::Select { prompt, .. }
                    | Interaction::MultiSelect { prompt, .. }
                    | Interaction::TextInput { prompt } => Some(prompt.clone()),
                }
                .unwrap_or_default();
                let summary = if text.is_empty() {
                    self.tool_of(asked.action_ids.as_ref().and_then(|ids| ids.first()))
                } else {
                    text
                };
                self.pending.push(Waiting {
                    request_id: asked.request_id.clone(),
                    kind: WaitingKind::Question,
                    summary: one_line(&summary),
                });
            }
            Event::InteractionResolved(resolved) => {
                self.resumable.remove(&resolved.request_id);
                self.pending.retain(|p| p.request_id != resolved.request_id);
            }
            // The offer comes before any approval its process raises, so it
            // is shown first. A re-raise adds a second entry with the same
            // id; the resolution removes both.
            Event::RepositoryCodeOffered(offered) => {
                self.pending.insert(
                    0,
                    Waiting {
                        request_id: offered.request_id.clone(),
                        kind: WaitingKind::Offer,
                        summary: offer_summary(offered.items.len()),
                    },
                );
            }
            Event::RepositoryCodeResolved(resolved) => {
                self.pending.retain(|p| p.request_id != resolved.request_id);
            }
            Event::UsageRecorded(recorded) => {
                let corrected = self.ledger.record(recorded);
                self.spend = self.ledger.usage();
                // A session-model reply: not the reviewer's (no action), a
                // delegate's copy or an extension's call. A late correction
                // of an earlier call is not the context's latest size, and a
                // record that reported no input tokens measured nothing
                // (`docs/events.md`, `session_status`).
                if !corrected
                    && line.action_id.is_some()
                    && recorded.extension.is_none()
                    && recorded.origin_session_id.is_none()
                    && crate::compaction::prompt_tokens(&recorded.tokens) > 0
                {
                    self.context = Some(crate::compaction::context_tokens(&recorded.tokens));
                }
                // The cache pin moves on a conversation request (an
                // envelope action of the session's own, not an
                // extension's) or a warming refresh, never on a
                // correction, a copy, a reviewer's call or a notes
                // proposal, which carries no action and no marker.
                let conversation = line.action_id.is_some()
                    && recorded.extension.is_none()
                    && recorded.reviewer.is_none();
                let refresh = recorded.warming == Some(true) && recorded.reviewer.is_none();
                // A model with no prompt cache pins nothing, so its
                // countdown never starts (`docs/model-routing.md`, "The
                // scripted provider").
                if !corrected
                    && recorded.origin_session_id.is_none()
                    && (conversation || refresh)
                    && contract::model::has_prompt_cache(&self.model)
                {
                    self.cache_ts = Some(line.ts);
                }
            }
            Event::CompactionCompleted(_) => {
                self.context = None;
                // The reviewer misses the cache once, as the model does
                // (`docs/prompt-cache.md`, "Rules for other areas").
                self.cache_ts = None;
            }
            // A reload rebuilds the preamble from the start, so the old
            // cache entry is dead (`docs/prompt-cache.md`, "What misses the cache on purpose").
            Event::Reloaded(_) => self.cache_ts = None,
            Event::JobStarted(_) => self.refresh_running(),
            // A delegate's end removes it from the status fold, whether
            // its `delegate_finished` or only its `job_completed` was
            // seen: an orphaned delegate resumed without its finish would
            // otherwise stay listed forever.
            Event::JobCompleted(completed) => {
                self.delegates.remove(&completed.job_id);
                self.refresh_running();
            }
            Event::DelegateStarted(started) => {
                self.delegates.insert(started.job_id.clone());
            }
            Event::DelegateFinished(finished) => {
                self.delegates.remove(&finished.job_id);
            }
            // A process boundary: a call the last process left running is
            // not running now. A turn goes on only when that process
            // exited suspended on a request the resumed one raises again;
            // any other open turn was cut short, and its requests with it.
            Event::FiberStarted(_) => {
                if std::mem::take(&mut self.resumes_turn) {
                    self.pending.retain(|p| {
                        p.kind == WaitingKind::Offer || self.resumable.contains(&p.request_id)
                    });
                } else {
                    self.turn_running = false;
                    self.output_at = None;
                    let (offers, cut): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending)
                        .into_iter()
                        .partition(|p| p.kind == WaitingKind::Offer);
                    self.pending = offers;
                    self.cut.extend(cut);
                }
                self.process_started = Some(
                    self.process_started
                        .map_or(line.ts, |previous| line.ts.max(previous.saturating_add(1))),
                );
                self.running_calls.clear();
                self.tool_output_at = None;
                self.retrying = false;
            }
            Event::WorkspaceIdentified(_) => {}
            Event::ReviewerDisabled(_) => {}
            Event::FiberExited(exited) => {
                let suspended = exited
                    .suspended_on
                    .as_ref()
                    .filter(|id| self.resumable.contains(id));
                // It may name a request an earlier process left, which the
                // start of this one cut off.
                if suspended.is_some_and(|id| self.cut.iter().any(|p| p.request_id == *id)) {
                    self.turn_running = true;
                    let cut = std::mem::take(&mut self.cut);
                    self.pending.extend(
                        cut.into_iter()
                            .filter(|p| self.resumable.contains(&p.request_id)),
                    );
                }
                self.resumes_turn =
                    suspended.is_some_and(|id| self.pending.iter().any(|p| p.request_id == *id));
            }
            Event::Rewound(_)
            | Event::Moved(_)
            | Event::SteeringApplied(_)
            | Event::SteeringQueue(_)
            | Event::ShellCommand(_)
            | Event::ShellCommandStarted(_)
            | Event::ShellCommandDelta(_)
            | Event::Clients(_)
            | Event::SessionStatus(_)
            | Event::ContextAdded(_)
            | Event::AssistantMessageCompleted(_)
            | Event::TextCompleted(_)
            | Event::ReasoningStarted(_)
            | Event::ReasoningCompleted(_)
            | Event::QuotaNoticed(_)
            | Event::QuotaRearmed(_)
            | Event::Notice(_)
            | Event::OpeningMessage(_)
            | Event::InstructionFile(_)
            | Event::DateChanged(_)
            | Event::SkillsChanged(_)
            | Event::CompactionStarted(_)
            | Event::SkillsResent(_)
            | Event::ContextNudged(_)
            | Event::ReviewerKept(_)
            | Event::McpServerFailed(_)
            | Event::McpServerReady(_)
            | Event::ExtensionsLoaded(_)
            | Event::ExtensionStateSet(_)
            | Event::ExtensionStateUnset(_)
            | Event::ExtensionUi(_)
            | Event::ExtensionMessage(_)
            | Event::ExtensionLog(_)
            | Event::ExtensionExec(_)
            | Event::JobDelta(_)
            | Event::JobLine(_)
            | Event::JobsPendingNotified(_)
            | Event::KeeperStarted(_)
            | Event::KeeperBound(_)
            | Event::CommandAccepted(_)
            | Event::DirectoryAdded(_)
            | Event::Archived(_)
            | Event::CommandRejected(_) => {}
        }
    }

    fn refresh_running(&mut self) {
        if self.live {
            self.running = (self.read_running)();
        }
    }

    /// The tool a call named; empty when the call is unknown.
    fn tool_of(&self, action: Option<&ActionId>) -> String {
        action
            .and_then(|id| self.tools.get(id))
            .cloned()
            .unwrap_or_default()
    }

    /// The precedence order: a pending request, a running call, a turn, then
    /// the jobs.
    fn state(&self) -> SessionState {
        if let Some(first) = self.pending.first() {
            return SessionState::Waiting {
                waiting: first.clone(),
            };
        }
        if let Some(call) = self.running_calls.last() {
            return SessionState::Tool {
                tool: self.tool_of(Some(call)),
            };
        }
        if self.turn_running {
            return if self.retrying {
                SessionState::Retrying
            } else {
                SessionState::Streaming
            };
        }
        if self.running.is_empty() {
            SessionState::Idle
        } else {
            SessionState::Jobs
        }
    }

    fn key(&self) -> Key {
        match self.state() {
            SessionState::Streaming => ("streaming", None),
            SessionState::Tool { tool } => ("tool", Some(tool)),
            SessionState::Retrying => ("retrying", None),
            SessionState::Waiting { waiting } => ("waiting", Some(waiting.request_id.0)),
            SessionState::Jobs => ("jobs", None),
            SessionState::Idle => ("idle", None),
        }
    }

    /// The status line as the fold stands.
    pub(crate) fn status(&self) -> SessionStatus {
        let jobs = self
            .running
            .iter()
            .filter(|id| !self.delegates.contains(id))
            .count();
        let state = self.state();
        // The output facts apply only where the ticket says they do: the
        // model's output while its request is live, the tool's while the
        // call runs. The repeat run rides every state until a differing
        // call resets it.
        let output_at = match state {
            SessionState::Streaming | SessionState::Retrying => self.output_at,
            SessionState::Tool { .. }
            | SessionState::Waiting { .. }
            | SessionState::Jobs
            | SessionState::Idle => None,
        };
        let tool_output_at = match state {
            SessionState::Tool { .. } => self.tool_output_at,
            SessionState::Streaming
            | SessionState::Retrying
            | SessionState::Waiting { .. }
            | SessionState::Jobs
            | SessionState::Idle => None,
        };
        let fork_name_yielded = self.name_by == Some(NamedBy::Fork) && self.first_prompt.is_some();
        let name = if fork_name_yielded {
            self.first_prompt.as_ref()
        } else {
            self.name.as_ref().or(self.first_prompt.as_ref())
        };
        SessionStatus {
            named: self.name.is_some() && !fork_name_yielded,
            name: name.cloned().unwrap_or_default(),
            workspace: self.workspace.clone(),
            project: self.project.clone(),
            project_path: self.project_path.clone(),
            parent: self.parent.clone(),
            supervised: self.supervised,
            model: self.model.clone(),
            thinking: self.thinking.clone(),
            state,
            closing: self.closing,
            since: self.since.unwrap_or_default(),
            output_at,
            tool_output_at,
            started: self.started,
            process_started: self.process_started,
            calls: self.calls,
            repeats: if self.repeat_run >= 2 {
                Some(self.repeat_run)
            } else {
                None
            },
            turns: Some(self.turns),
            step: self.step.clone(),
            git: self.git.clone(),
            // A window of 0 is no window: a fill against it means nothing.
            context: self
                .context
                .zip(self.window.filter(|window| *window > 0))
                .map(|(tokens, window)| ContextFill { tokens, window }),
            // The pinned request's end plus the folded lifetime,
            // saturating: absent until the first qualifying request.
            cache_expires: self
                .cache_ts
                .zip(self.lifetime)
                .map(|(ts, lifetime)| ts.saturating_add(crate::warm::lifetime_ms(lifetime))),
            spend: self.spend.clone(),
            delegates: u32::try_from(self.delegates.len()).unwrap_or(u32::MAX),
            jobs: u32::try_from(jobs).unwrap_or(u32::MAX),
            clients: self.clients,
        }
    }
}

/// Whether `kind` is one of the four output deltas the fold admits: the
/// model's text, reasoning and tool-argument fragments (`output_at`
/// candidates) and a running tool's output (`tool_call_delta`).
fn is_output_delta(kind: EventKind) -> bool {
    matches!(
        kind,
        EventKind::AssistantMessageDelta
            | EventKind::ReasoningDelta
            | EventKind::ToolCallArgumentsDelta
            | EventKind::ToolCallDelta
    )
}

/// The first cleaned driver prompt in `dir`, using the same selection as
/// the status fold.
pub(crate) fn first_prompt(dir: &Path) -> Option<String> {
    for line in log::read(dir).ok()? {
        if line.kind() != EventKind::TurnStarted {
            continue;
        }
        let started: contract::events::TurnStarted =
            serde_json::from_value(serde_json::Value::Object(line.payload)).ok()?;
        if let Some(prompt) = clean_first_prompt(&started.input) {
            return Some(prompt);
        }
    }
    None
}

/// The first driver's message in a turn, with its text parts in order;
/// `None` when the turn has no driver message.
fn prompt_of(input: &[InputItem]) -> Option<String> {
    let content = input.iter().find_map(|item| match item {
        InputItem::Message {
            content, sender, ..
        } if sender.origin == Origin::Driver => Some(content),
        InputItem::Message { .. }
        | InputItem::ShellCommand { .. }
        | InputItem::Jobs { .. }
        | InputItem::Compaction { .. }
        | InputItem::Rewind { .. }
        | InputItem::Unknown => None,
    });
    content.map(|content| {
        content
            .iter()
            .filter_map(|part| match part {
                ContentPart::Text { text } => Some(text.as_str()),
                ContentPart::Image { .. } | ContentPart::Pdf(_) | ContentPart::Unknown => None,
            })
            .collect()
    })
}

/// The text of a turn's first driver message, cleaned for session status
/// and child-name fallbacks.
fn clean_first_prompt(input: &[InputItem]) -> Option<String> {
    prompt_of(input).map(|prompt| clean_name(&prompt))
}

/// What a preamble built with that decides whether a resume kept the
/// cache's chain alive: the settings, the system prompt and the tool
/// definitions. Anything else (a compaction point, a budget, a window)
/// leaves the cached prefix alone.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PreambleTag {
    model: String,
    thinking: Option<String>,
    cache_lifetime: CacheLifetime,
    credential: Option<String>,
    tool_choice: String,
    system_prompt: String,
    tools: Vec<SentTool>,
}

impl PreambleTag {
    fn of(built: &contract::events::PreambleBuilt) -> Self {
        Self {
            model: built.model.clone(),
            thinking: built.thinking.clone(),
            cache_lifetime: built.cache_lifetime,
            credential: built.credential.clone(),
            tool_choice: built.tool_choice.clone(),
            system_prompt: built.system_prompt.clone(),
            tools: built.tools.clone(),
        }
    }
}

/// A tool with no usable subject shows its name alone.
fn call_step(name: &str, subject: Option<&str>) -> String {
    match subject.filter(|subject| !subject.is_empty()) {
        Some(subject) => one_line(&format!("{name} {subject}")),
        None => one_line(name),
    }
}

/// The 10-second gate (`docs/events.md`, `session_status`): the first
/// output writes immediately, and a later one writes only once it has moved
/// at least 10 seconds from the value last written. `ts` is milliseconds,
/// so the step is 10_000.
fn gate_output(last: &mut Option<u64>, candidate: u64) {
    if last.is_none_or(|written| candidate >= written + 10_000) {
        *last = Some(candidate);
    }
}

/// The arguments a repeat run compares by: the as-sent value, with a string
/// holding JSON parsed first, so a whitespace-only JSON difference counts
/// as the same call while a non-JSON string compares by bytes. The repaired
/// form is never consulted.
fn normalize_arguments(arguments: &serde_json::Value) -> serde_json::Value {
    if let serde_json::Value::String(text) = arguments {
        serde_json::from_str(text).unwrap_or_else(|_| arguments.clone())
    } else {
        arguments.clone()
    }
}

/// Classification's private path to the status watcher, and the request
/// half of the close handshake; neither is ever logged.
#[derive(Clone)]
pub(crate) struct Tap {
    injector: Injector,
    closing: mpsc::Sender<Published>,
    /// Test-only: fired once `closing` has queued its request, so a test
    /// can order the observer's end after the queue. Never read in
    /// production builds.
    #[cfg(test)]
    queued: Option<mpsc::Sender<()>>,
}

impl Tap {
    /// Queues the subject with exactly the call payload the log wrote.
    pub(crate) fn subject(
        &self,
        call: &contract::events::ToolCallRequested,
        subject: Option<&str>,
    ) {
        let Ok(call) = serde_json::to_value(call) else {
            return;
        };
        let mut line = control(SUBJECT);
        line.payload.insert("call".to_owned(), call);
        line.payload.insert("subject".to_owned(), subject.into());
        self.injector.push_kept(line);
    }

    /// Test-only: `tx` fires once `closing` has queued its request.
    #[cfg(test)]
    pub(crate) fn announce_queued(&mut self, tx: mpsc::Sender<()>) {
        self.queued = Some(tx);
    }

    /// Marks the accepted `close`: queues the control line, then waits
    /// until the `session_status` carrying `closing` is written, or the
    /// observer has ended. A dropped request sender means the observer is
    /// gone, so the loop answers at once; a dropped reply means the
    /// observer ended before it answered, so the loop answers too.
    pub(crate) fn closing(&self) {
        let (reply, published) = mpsc::channel();
        if self.closing.send(reply).is_err() {
            return;
        }
        #[cfg(test)]
        if let Some(queued) = &self.queued {
            // The test's own wait fails first and drops the receiver,
            // which releases this send.
            match queued.send(()) {
                Ok(()) | Err(_) => {}
            }
        }
        self.injector.push_kept(control(CLOSING));
        match published.recv() {
            Ok(()) | Err(_) => {}
        }
    }
}

/// The running observer thread.
pub(crate) struct Status {
    injector: Injector,
    closing: mpsc::Sender<Published>,
    git_child: Arc<GitChild>,
    thread: JoinHandle<()>,
    git_spawn_error_rx: mpsc::Receiver<std::io::Error>,
}

impl Status {
    /// A sender for this observer's private control queue.
    pub(crate) fn tap(&self) -> Tap {
        Tap {
            injector: self.injector.clone(),
            closing: self.closing.clone(),
            #[cfg(test)]
            queued: None,
        }
    }

    /// Ends the thread after every line already written, and waits for it:
    /// no `session_status` follows this call.
    pub(crate) fn stop(self) -> Result<(), crate::Error> {
        self.signal();
        self.join()
    }

    /// Queues the stop line, after every line already written.
    fn signal(&self) {
        self.injector.push_kept(control(STOP));
    }

    /// Waits for the thread to end.
    fn join(self) -> Result<(), crate::Error> {
        self.git_child.stop();
        // A thread that panicked has nothing left to write.
        match self.thread.join() {
            Ok(()) | Err(_) => {}
        }
        match self.git_spawn_error_rx.try_recv() {
            Ok(error) => Err(crate::Error::StatusGitSpawn(error.to_string())),
            Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => Ok(()),
        }
    }
}

#[allow(
    clippy::expect_used,
    reason = "the watcher control event uses a canonical constant session ID"
)]
fn control(kind: &str) -> Envelope {
    Envelope {
        kind: EventKind::from_name(kind),
        session_id: SessionId::parse("s_0000000000000000").expect("canonical session ID"),
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        turn_id: None,
        action_id: None,
        seq: None,
        payload: serde_json::Map::new(),
    }
}

/// Starts the observer for `looped`'s session: it folds the log from the
/// start, so a resumed session's history is one status, then follows it. A
/// thread that cannot start leaves the session with no status. A first page
/// that does not parse folds the lines before the failure, then the follow
/// loop ends at the failure as it does for a later page; only a line
/// damaged after [`Log::open`] read it, or a line of a kind open does not
/// fold that is JSON but not an event line, reaches this.
pub(crate) fn spawn(looped: &Loop) -> Option<Status> {
    let jobs = looped.ending.jobs.clone();
    let workspace = looped.workspace.clone();
    let project = log::project_of(looped.log.dir());
    let git_child = Arc::new(GitChild::default());
    let reader_git_child = Arc::clone(&git_child);
    let clock = support::clock::System;
    let weak = Arc::downgrade(&looped.log);
    let mut fold = Fold::new(
        project,
        looped.workspace_label.clone(),
        looped.model.reference.clone(),
        Some(looped.prompt.context_window),
        Box::new(move || jobs.as_ref().map(|jobs| jobs.running()).unwrap_or_default()),
        Box::new(move || branch(&workspace, &reader_git_child, &clock)),
        Box::new(move || clients_of(&weak)),
    );
    fold.git_child = git_child;
    fold.project_path = looped.project_path.clone();
    start(&looped.log, fold)
}

/// Registers the watcher and starts the thread that folds it with `fold`.
fn start(log: &Arc<Log>, mut fold: Fold) -> Option<Status> {
    let read_git = fold.read_git.take()?;
    let git_child = Arc::clone(&fold.git_child);
    let weak = Arc::downgrade(log);
    let mut watcher = log.watch_all();
    let injector = watcher.injector();
    injector.push_kept(control(LIVE));
    let git_injector = injector.clone();
    let (git_result_tx, git_results) = mpsc::channel::<Option<Git>>();
    let (git_spawn_error_tx, git_spawn_error_rx) = mpsc::channel();
    let (closing, requests) = mpsc::channel::<Published>();
    let thread = match Builder::new().name("status".to_owned()).spawn(move || {
        let mut observer = Observer {
            fold,
            log: weak,
            live: false,
            last: None,
            requests,
            git_results,
            git_result_tx,
            git_injector,
            git_spawn_error_tx,
            read_git: Arc::from(read_git),
            git_read: GitRead::Idle,
        };
        follow(&mut watcher, &mut observer);
    }) {
        Ok(thread) => thread,
        Err(_) => {
            git_child.stop();
            return None;
        }
    };
    Some(Status {
        injector,
        closing,
        git_child,
        thread,
        git_spawn_error_rx,
    })
}

/// Folds the watcher's lines until the stop line, the end of the log, or a
/// log that is gone.
fn follow(watcher: &mut Watcher, observer: &mut Observer) {
    while let Ok(Some(line)) = watcher.recv() {
        match observer.line(&line) {
            Flow::Go => {}
            Flow::Stop => {
                // The stop line is kept, so it can come before durable
                // lines a lagging watcher has not read yet: fold every one
                // already written before the thread ends.
                while let Ok(Some(line)) = watcher.try_recv() {
                    if matches!(observer.line(&line), Flow::Gone) {
                        return;
                    }
                }
                return;
            }
            Flow::Gone => return,
        }
    }
}

/// What the thread does after a line.
enum Flow {
    Go,
    /// The stop line.
    Stop,
    /// The log is gone.
    Gone,
}

enum GitRead {
    Idle,
    Reading {
        handle: JoinHandle<()>,
        refresh_pending: bool,
    },
}

/// The thread's state: the fold and what was last emitted.
struct Observer {
    fold: Fold,
    log: Weak<Log>,
    live: bool,
    last: Option<SessionStatus>,
    requests: mpsc::Receiver<Published>,
    git_results: mpsc::Receiver<Option<Git>>,
    git_result_tx: mpsc::Sender<Option<Git>>,
    git_injector: Injector,
    git_spawn_error_tx: mpsc::Sender<std::io::Error>,
    read_git: Arc<dyn Fn() -> Option<Git> + Send + Sync>,
    git_read: GitRead,
}

impl Observer {
    fn line(&mut self, line: &Envelope) -> Flow {
        let refresh_git = self.live && line.kind() == EventKind::TurnStarted;
        let changed = match line.kind() {
            EventKind::Unknown(name) if name == STOP => return Flow::Stop,
            EventKind::Unknown(name) if name == GIT => self.git_result(),
            EventKind::Unknown(name) if name == SUBJECT => self.fold.subject(line),
            EventKind::Unknown(name) if name == CLOSING => {
                let changed = self.fold.close();
                if self.live && changed && !self.emit() {
                    return Flow::Gone;
                }
                if let Ok(reply) = self.requests.try_recv() {
                    match reply.send(()) {
                        Ok(()) | Err(_) => {}
                    }
                }
                return Flow::Go;
            }
            EventKind::Unknown(name) if name == LIVE => {
                self.live = true;
                self.fold.go_live();
                self.request_git();
                true
            }
            EventKind::FiberStarted
            | EventKind::FiberExited
            | EventKind::SessionStarted
            | EventKind::ReviewerDisabled
            | EventKind::WorkspaceIdentified
            | EventKind::Rewound
            | EventKind::Moved
            | EventKind::TurnStarted
            | EventKind::StepStarted
            | EventKind::TurnCompleted
            | EventKind::SteeringApplied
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
            | EventKind::ToolCallCompleted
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
            | EventKind::Unknown(_) => self.fold.observe(line),
        };
        if refresh_git {
            self.request_git();
        }
        if self.live && changed && !self.emit() {
            return Flow::Gone;
        }
        Flow::Go
    }

    fn request_git(&mut self) {
        if let GitRead::Reading {
            refresh_pending, ..
        } = &mut self.git_read
        {
            *refresh_pending = true;
            return;
        }
        let read_git = Arc::clone(&self.read_git);
        let result_tx = self.git_result_tx.clone();
        let injector = self.git_injector.clone();
        let result = Builder::new().name("status-git".to_owned()).spawn(move || {
            let result = read_git();
            if result_tx.send(result).is_ok() {
                injector.push_kept(control(GIT));
            }
        });
        self.git_read = match result {
            Ok(handle) => GitRead::Reading {
                handle,
                refresh_pending: false,
            },
            Err(error) => {
                match self.git_spawn_error_tx.send(error) {
                    Ok(()) | Err(_) => {}
                }
                GitRead::Idle
            }
        };
    }

    fn reap_reader(&mut self) -> bool {
        match std::mem::replace(&mut self.git_read, GitRead::Idle) {
            GitRead::Reading {
                handle,
                refresh_pending,
            } => {
                match handle.join() {
                    Ok(()) | Err(_) => {}
                }
                refresh_pending
            }
            GitRead::Idle => false,
        }
    }

    /// Folds one branch-read result and reaps its transient worker.
    fn git_result(&mut self) -> bool {
        let Ok(git) = self.git_results.try_recv() else {
            return false;
        };
        let refresh_pending = self.reap_reader();
        let changed = self.fold.git(git);
        if refresh_pending {
            self.request_git();
        }
        changed
    }

    /// Emits the fold's status when it differs from the last one emitted.
    /// False once the log is gone.
    fn emit(&mut self) -> bool {
        let status = self.fold.status();
        if self.last.as_ref() == Some(&status) {
            return true;
        }
        // The log is held only while the line is written.
        let Some(log) = self.log.upgrade() else {
            return false;
        };
        log.emit(&Event::SessionStatus(status.clone()));
        self.last = Some(status);
        true
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        self.fold.git_child.stop();
        self.reap_reader();
    }
}

/// What an offer of `items` items says while it waits.
fn offer_summary(items: usize) -> String {
    if items == 1 {
        "1 item from the repository".to_owned()
    } else {
        format!("{items} items from the repository")
    }
}

/// The `count` of the log's latest `clients` line; 0 when there is none,
/// it does not read as `clients`, or the log is gone.
pub(crate) fn clients_of(log: &Weak<Log>) -> u32 {
    let Some(log) = log.upgrade() else {
        return 0;
    };
    let Some(line) = log.latest("clients") else {
        return 0;
    };
    match Event::from_envelope(&line) {
        Ok(Some(Event::Clients(clients))) => clients.count,
        Ok(_) | Err(_) => 0,
    }
}

/// The workspace's branch, named before the first commit too: no name is a
/// detached head, and a failed or absent `git`, or a directory outside a
/// repository, is no repository.
fn branch(workspace: &PathBuf, git_child: &GitChild, clock: &dyn Clock) -> Option<Git> {
    let mut command = support::git::command("git");
    command
        .arg("-C")
        .arg(workspace)
        .args(["branch", "--show-current"]);
    let out = git_child.output(&mut command, GIT_BRANCH_BOUND, clock)?;
    if !out.status.success() {
        return None;
    }
    let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    Some(Git {
        branch: (!name.is_empty()).then_some(name),
    })
}

/// Captures reviewer-consent Git facts only for messages from the driver.
pub(crate) fn driver_git(
    sender: &contract::shapes::Sender,
    workspace: &std::path::Path,
    clock: &dyn Clock,
) -> Option<contract::events::PersonGit> {
    if sender.origin == Origin::Driver {
        person_git(workspace, clock)
    } else {
        None
    }
}

/// Captures the reviewer-consent Git facts for a person message. Every probe
/// is bounded; failures omit the unavailable fact and never invent a branch.
pub(crate) fn person_git(
    workspace: &std::path::Path,
    clock: &dyn Clock,
) -> Option<contract::events::PersonGit> {
    if !workspace
        .ancestors()
        .any(|ancestor| ancestor.join(".git").exists())
    {
        return None;
    }
    let child = GitChild::default();
    let read = |args: &[&str]| -> Option<String> {
        let mut command = support::git::command("git");
        command.arg("-C").arg(workspace).args(args);
        let out = child.output(&mut command, GIT_BRANCH_BOUND, clock)?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let refs = read(&[
        "for-each-ref",
        "--format=%(HEAD)%00%(refname)%00%(upstream:remotename)%00%(symref)",
        "refs/heads",
        "refs/remotes/origin",
    ])?;
    let mut branch = None;
    let mut upstream = None;
    let mut origin_head = None;
    let mut local_defaults = Vec::new();
    for line in refs.lines() {
        let mut fields = line.split('\0');
        let head = fields.next().unwrap_or_default();
        let reference = fields.next().unwrap_or_default();
        let remote = fields.next().unwrap_or_default();
        let symref = fields.next().unwrap_or_default();
        if head == "*" {
            branch = reference.strip_prefix("refs/heads/").map(str::to_owned);
            upstream = (!remote.is_empty()).then(|| remote.to_owned());
        }
        if reference == "refs/remotes/origin/HEAD" {
            origin_head = Some(symref.to_owned());
        }
        if let Some(name) = reference.strip_prefix("refs/heads/")
            && matches!(name, "main" | "master")
        {
            local_defaults.push(name.to_owned());
        }
    }
    let branch = branch?;
    if upstream.is_none() {
        let remotes = read(&["remote"])?;
        if remotes.lines().any(|remote| remote == "origin") {
            upstream = Some("origin".to_owned());
        }
    }
    let origin_head = origin_head.filter(|target| {
        refs.lines()
            .any(|line| line.split('\0').nth(1) == Some(target.as_str()))
    });
    Some(contract::events::PersonGit {
        branch: Some(branch),
        upstream,
        default: origin_head.map_or(local_defaults, |target| {
            vec![
                target
                    .strip_prefix("refs/remotes/origin/")
                    .unwrap_or(&target)
                    .to_owned(),
            ]
        }),
    })
}

#[cfg(test)]
#[path = "status_tests.rs"]
mod tests;
