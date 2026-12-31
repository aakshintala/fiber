//! The `review` jig's shared replay (`docs/testing.md`, "Jigs"): what the
//! loop's reviewer would be sent for a session directory's calls.
//!
//! The driver folds the source log's durable lines through the loop's own
//! [`render_reviewed`](r#loop::render_reviewed), after indexing every
//! declaration and decision attribution ahead of the replay. Each call
//! prints at its request position in source request order: a requested
//! call whose start the index holds replays through the loop's own
//! [`review`](r#loop::Loop::review) on a scratch loop, capturing both
//! stage requests, so a call requested before a compaction prints before
//! that compaction's selection even when its start logs later. A reviewed
//! call without its start or its denial carrying its declared effects
//! prints one `unreplayable` line instead of invented input. Calls with explicit non-review native
//! decisions (a person's allow or deny, a standing rule or grant, a
//! standing ask) are not review requests and print nothing. At each
//! completed compaction with person messages the driver prints the selection
//! request and reads its answer, driving the loop's own
//! [`reviewer_compaction`](r#loop::Loop::reviewer_compaction); source
//! `reviewer_kept` lines are history, never a second selection. The source
//! directory is only read, never written.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use super::reviewer_eval::{
    Allowlist, FoldedFile, ForeignInput, MAX_SAMPLED, RecordedVerdict, SampleOpts, ScrubCtx,
    Source, SourceKind, drop_kind, emit_line, foreign_to_label_input, parse_claude_file,
    parse_line, parse_pi_file, reviewed_items, sample, scan_line,
};
use contract::events::{
    AskStep, CompactionCompleted, DecidedBy, Decision, Event, EventKind, Outcome,
    PermissionResolved, ReviewedCall, ReviewerUse, ToolCallRequested, ToolCallStarted,
};
use contract::provider::{CallError, Delta, ModelCall, ModelRequest, Provider, Reply};
use contract::rules::{Rules, RulesError, StandingRules};
use contract::shapes::{DeclaredEffects, Failure};
use contract::tool::{Bound, Effects, EffectsError, Output, Tool};
use contract::{ActionId, ErrorCode, SessionId, TurnId};
use r#loop::{
    BlockLimits, Loop, Model, PendingAsks, Permissions, PromptInputs, ReviewPrepared, Reviewed,
    Reviewer, Session, Shown, render_reviewed,
};
use serde_json::{Map, Value, json};

/// What the jig replays a session directory with.
pub(crate) struct ReviewArgs {
    /// The session directory to replay.
    pub dir: PathBuf,
    /// The person's reviewer notes, when `--notes` names a file.
    pub notes: Option<PathBuf>,
    /// Whether the selection-failure path keeps every person message.
    pub keep_all: bool,
}

/// Reads the jig's arguments: `[--notes FILE] [--keep-all] <session
/// directory>`.
pub(crate) fn parse_args(args: impl Iterator<Item = String>) -> Result<ReviewArgs, String> {
    let mut dir = None;
    let mut notes = None;
    let mut keep_all = false;
    let args = args.collect::<Vec<String>>();
    let mut at = 0;
    while let Some(arg) = args.get(at) {
        at += 1;
        if arg == "--notes" {
            match args.get(at) {
                Some(file) => {
                    at += 1;
                    notes = Some(PathBuf::from(file));
                }
                None => return Err("review: --notes needs a file".to_owned()),
            }
        } else if arg == "--keep-all" {
            keep_all = true;
        } else if arg.starts_with("--") {
            return Err(format!("review: unknown flag {arg}"));
        } else if dir.is_none() {
            dir = Some(PathBuf::from(arg));
        } else {
            return Err("review: one session directory, not two".to_owned());
        }
    }
    match dir {
        Some(dir) => Ok(ReviewArgs {
            dir,
            notes,
            keep_all,
        }),
        None => Err("usage: review [--notes FILE] [--keep-all] [--allow-workspace PATH (local evals only, never committed)] [--sample N] [--scrub [--as-home PATH --owner-name NAME --owner-email EMAIL] | --import-claude PATH | --import-pi PATH | --synthetic DIR | --reviewer-denies DIR | --scan FILE] [<session directory>]".to_owned()),
    }
}

/// Runs the jig: prints one JSON line per replayable call, selection
/// request and unreplayable call, reading selection answers from `input`.
pub(crate) fn run(
    args: ReviewArgs,
    input: impl BufRead + Send + 'static,
    output: impl Write + Send + 'static,
) -> Result<(), String> {
    replay(&args, input, output).map(|_| ())
}

/// As [`run`], keeping every captured request for the tests that compare
/// the replay against the native loop.
pub(crate) fn replay(
    args: &ReviewArgs,
    input: impl BufRead + Send + 'static,
    output: impl Write + Send + 'static,
) -> Result<ReplayOutcome, String> {
    let notes = match &args.notes {
        Some(path) => std::fs::read_to_string(path)
            .map_err(|error| format!("review: cannot read notes {}: {error}", path.display()))?,
        None => String::new(),
    };
    let (workspace, chain) = load_chain(&args.dir)?;
    let mut driver = Driver::build(&notes, &workspace, input, output, args.keep_all)?;
    // The replay shows the source session's folder, never the scratch one.
    driver.looped.artifacts_label = args.dir.join("artifacts").display().to_string();
    driver.drive(&chain)?;
    driver.finish()
}

/// What [`replay`] keeps: every captured request, in order.
#[derive(Debug)]
pub(crate) struct ReplayOutcome {
    /// Every request the scratch reviewer was sent, in order.
    pub requests: Vec<(RequestKind, ModelRequest)>,
}

/// Whether a captured request reviewed a call or selected compaction messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestKind {
    /// A review stage.
    Stage,
    /// A compaction selection.
    Selection,
}

/// One source log line in chain order, with the directory holding it.
struct Indexed {
    /// The directory whose log holds the line.
    dir: PathBuf,
    /// The line itself.
    envelope: contract::Envelope,
}

/// Reads the history chain's durable lines, oldest first, after checking
/// the log parses and begins with `session_started` (`docs/events.md`,
/// "The session directory"). Returns the source workspace and the chain.
fn load_chain(dir: &Path) -> Result<(String, Vec<Indexed>), String> {
    let segments = log::history(dir)
        .map_err(|error| format!("review: cannot read session {}: {error}", dir.display()))?;
    let mut chain = Vec::new();
    for segment in &segments {
        let lines = segment.lines(0).map_err(|error| {
            format!(
                "review: cannot read session {}: {error}",
                segment.dir.display()
            )
        })?;
        for envelope in lines {
            chain.push(Indexed {
                dir: segment.dir.clone(),
                envelope,
            });
        }
    }
    let Some(first) = chain.first() else {
        return Err(format!(
            "review: {} holds no session: the log is empty",
            dir.display()
        ));
    };
    if first.envelope.kind() != EventKind::SessionStarted {
        return Err(format!(
            "review: {} holds no session: the log does not begin with session_started",
            first.dir.display()
        ));
    }
    let event = Event::from_envelope(&first.envelope).map_err(|error| {
        format!(
            "review: {} holds no session: its session_started does not parse: {error}",
            first.dir.display()
        )
    })?;
    if let Some(Event::SessionStarted(started)) = event {
        Ok((started.workspace, chain))
    } else {
        Err(format!(
            "review: {} holds no session: its session_started does not parse",
            first.dir.display()
        ))
    }
}

/// Standing rules that hold nothing: the replay judges nothing itself, it
/// only replays recorded calls through the reviewer.
struct EmptyRules;

impl Rules for EmptyRules {
    fn read(&self) -> Result<StandingRules, RulesError> {
        Ok(StandingRules {
            global: Vec::new(),
            project: Vec::new(),
        })
    }

    fn remember(&self, _tool: &str, _prefix: &str, _session: &SessionId) -> Result<(), RulesError> {
        Ok(())
    }
}

/// The replay's inert tool: it carries the recorded declared effects and
/// is never classified or run. Only the recorded declaration and the
/// rewritten arguments enter a replayed request.
struct InertTool {
    /// What the source log's `tool_call_started` declared.
    declared: DeclaredEffects,
}

impl Tool for InertTool {
    fn definition(&self) -> contract::provider::ToolDefinition {
        contract::provider::ToolDefinition {
            name: "replay".to_owned(),
            description: "The review jig's inert replay tool.".to_owned(),
            input_schema: json!({"type": "object"}),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, _arguments: &Map<String, Value>) -> Result<Effects, EffectsError> {
        Ok(Effects {
            deny_paths: Vec::new(),
            declared: self.declared.clone(),
            subject: None,
            prefix: None,
            always_reviewed: false,
            review_when_confined: false,
            hosts: None,
        })
    }

    fn run(
        &self,
        _arguments: &Map<String, Value>,
        _cancel: &dyn contract::tool::Cancel,
        _emit: &dyn contract::emit::Emit,
    ) -> Output {
        Output {
            content: Vec::new(),
            error: Some(Failure {
                code: ErrorCode::Other("replay-never-runs".to_owned()),
                message: "The review jig replays recorded effects; it never runs a tool."
                    .to_owned(),
                retry_after_ms: None,
                provider: None,
            }),
            ..Output::default()
        }
    }

    fn bound(&self) -> Bound {
        Bound::DEFAULT
    }
}

/// The local failure a selection that never reached a reviewer carries: a
/// skipped (`--keep-all`) or unreadable (EOF) answer keeps every person
/// message through the existing fallback.
fn local_failure(message: &str) -> CallError {
    CallError::Failed {
        failure: Failure {
            code: ErrorCode::Other("review-selection".to_owned()),
            message: message.to_owned(),
            retry_after_ms: None,
            provider: None,
        },
        should_retry: None,
        usage: Box::new(fakes::unnamed_usage()),
    }
}

/// One scripted reviewer answer: `check`, then `allow`, alternating, so
/// both stage inputs are captured for every replayed call.
fn stage_answer(calls: u64) -> Reply {
    if calls.is_multiple_of(2) {
        fakes::reply("check")
    } else {
        fakes::reply("fine\nallow")
    }
}

/// The replay's recording provider: it records every request, answers
/// review stages from the script, and serves compaction selections
/// interactively, printing each selection request before reading its
/// answer.
struct Seam {
    /// Every request it was given, in order.
    requests: Mutex<Vec<(RequestKind, ModelRequest)>>,
    /// How many stage requests it has answered.
    stages: Mutex<u64>,
    /// The compaction whose selection is being served, when one is.
    selecting: Mutex<Option<u64>>,
    /// The compaction already served: its answer is reused without further
    /// input, so a re-ask never prints a second request or reads again.
    served: Mutex<Option<u64>>,
    /// The served compaction's answer: text, or no answer on EOF.
    cached: Mutex<Option<String>>,
    /// Whether selections fail locally before exposing a request.
    keep_all: bool,
    /// The selection answers, read one compaction at a time.
    input: Mutex<Box<dyn BufRead + Send>>,
    /// Where selection requests and projected lines go.
    output: Mutex<Box<dyn Write + Send>>,
    /// The first selection write that failed, reported at the end.
    io_error: Mutex<Option<String>>,
}

impl Seam {
    /// Prints `line` as one JSON line. A write failure is stored for the
    /// driver to report, and the current selection fails locally.
    fn emit(&self, line: &str) -> Result<(), String> {
        let mut output = self.output.lock().unwrap_or_else(PoisonError::into_inner);
        match writeln!(output, "{line}") {
            Ok(()) => Ok(()),
            Err(error) => {
                let problem = format!("review: cannot write its output: {error}");
                *self.io_error.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(problem.clone());
                Err(problem)
            }
        }
    }

    /// Serves a compaction selection: prints its request, flushes it, then
    /// reads one answer line. A repeat call for the same compaction reuses
    /// the cached answer with no further input.
    fn selection_call(&self, request: &ModelRequest, seq: u64) -> Box<dyn ModelCall> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((RequestKind::Selection, request.clone()));
        if self.keep_all {
            return Box::new(Call {
                result: Err(local_failure(
                    "the selection was skipped: --keep-all keeps every person message",
                )),
            });
        }
        if *self.served.lock().unwrap_or_else(PoisonError::into_inner) == Some(seq) {
            let cached = self
                .cached
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            return Box::new(Call {
                result: match cached {
                    Some(answer) => Ok(fakes::reply(&answer)),
                    None => Err(local_failure(
                        "the selection answer ended: it keeps every person message",
                    )),
                },
            });
        }
        let line = json!({
            "compaction": seq,
            "system_prompt": request.system_prompt,
            "messages": &request.conversation[..],
        });
        let text = serde_json::to_string(&line).unwrap_or_else(|_| "{}".to_owned());
        if self.emit(&text).is_err() {
            return Box::new(Call {
                result: Err(local_failure(
                    "its output failed: it keeps every person message",
                )),
            });
        }
        {
            let mut output = self.output.lock().unwrap_or_else(PoisonError::into_inner);
            if output.flush().is_err() {
                let problem = "review: cannot write its output".to_owned();
                *self.io_error.lock().unwrap_or_else(PoisonError::into_inner) = Some(problem);
                return Box::new(Call {
                    result: Err(local_failure(
                        "its output failed: it keeps every person message",
                    )),
                });
            }
        }
        let mut answer = String::new();
        let read = self
            .input
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .read_line(&mut answer);
        if let Ok(bytes) = read
            && bytes > 0
        {
            let answer = answer.trim_end().to_owned();
            *self.served.lock().unwrap_or_else(PoisonError::into_inner) = Some(seq);
            *self.cached.lock().unwrap_or_else(PoisonError::into_inner) = Some(answer.clone());
            return Box::new(Call {
                result: Ok(fakes::reply(&answer)),
            });
        }
        *self.served.lock().unwrap_or_else(PoisonError::into_inner) = Some(seq);
        *self.cached.lock().unwrap_or_else(PoisonError::into_inner) = None;
        Box::new(Call {
            result: Err(local_failure(
                "the selection answer ended: it keeps every person message",
            )),
        })
    }
}

/// One answered reviewer call: the scripted reply, or the local failure.
struct Call {
    /// How the call ends.
    result: Result<Reply, CallError>,
}

impl ModelCall for Call {
    fn run(&self, _sink: &mut dyn FnMut(Delta)) -> Result<Reply, CallError> {
        self.result.clone()
    }

    fn cancel(&self) {}
}

/// The seam keeps the default `tool_choice_support`, `Ignored`: it wraps no
/// provider, and its scripted answers (`stage_answer`) are prose, so the
/// reviewer must ask and read prose for them to parse. The replay captures
/// the stage inputs, which the route's tool channel does not change.
impl Provider for Seam {
    fn call(&self, request: &ModelRequest) -> Box<dyn ModelCall> {
        let selecting = *self
            .selecting
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(seq) = selecting {
            return self.selection_call(request, seq);
        }
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((RequestKind::Stage, request.clone()));
        let mut stages = self.stages.lock().unwrap_or_else(PoisonError::into_inner);
        let answer = stage_answer(*stages);
        *stages += 1;
        Box::new(Call { result: Ok(answer) })
    }

    fn wire_tools(&self, tools: &[contract::provider::ToolDefinition]) -> Vec<Map<String, Value>> {
        fakes::wire_tools(tools)
    }

    fn cost_lookup(&self) -> Option<Arc<dyn contract::provider::CostLookup>> {
        None
    }

    fn warms(&self, _request: &ModelRequest) -> bool {
        false
    }
}

/// One outer call the pre-index found: its request and the start that
/// declared its effects, when one logged anywhere in the chain.
struct IndexedCall {
    /// The requested call.
    call: ToolCallRequested,
    /// The turn that requested it.
    turn: Option<TurnId>,
    /// What the call declared: its start, or its denial when the call
    /// never started.
    started: Option<ToolCallStarted>,
    /// The turn that started it.
    start_turn: Option<TurnId>,
}

/// What the driver indexes before replaying: every declaration and
/// decision attribution, so a decision logged after a call's start still
/// excludes it and a start logged after a compaction still replays at the
/// call's request position.
struct CallIndex {
    /// Every outer call, by action id.
    calls: HashMap<String, IndexedCall>,
    /// The actions with recorded reviewer attribution: a review-step
    /// `permission_requested`, a reviewer or headless `permission_resolved`,
    /// or a review-stage `usage_recorded`.
    review: HashSet<String>,
    /// The actions with explicit non-review native decisions: a standing
    /// ask, or a `permission_resolved` decided by a person, a standing
    /// rule or grant, or any other non-reviewer decider. These calls are
    /// not review requests, even when their starts logged.
    nonreview: HashSet<String>,
}

/// One call ready to replay: everything `replay_call` needs beyond the
/// source line naming it in diagnostics.
struct Replay<'a> {
    /// The call's action.
    id: &'a ActionId,
    /// The requested call.
    call: &'a ToolCallRequested,
    /// The reviewer input through the call's own item: later person
    /// messages and sibling calls never enter its replay.
    snapshot: &'a [Reviewed],
    /// What the call declared.
    started: &'a ToolCallStarted,
    /// The turn to replay it under.
    turn: &'a TurnId,
}

/// The arguments a live call would run: a hook rewrite, then a repair,
/// then the arguments the call itself carried.
fn replay_arguments(started: &ToolCallStarted, call: &ToolCallRequested) -> Map<String, Value> {
    if let Some(rewritten) = &started.arguments {
        return rewritten.clone();
    }
    if let Some(repair) = &call.repair {
        return repair.repaired.clone();
    }
    match &call.arguments {
        Value::Object(arguments) => arguments.clone(),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Array(_) => {
            Map::new()
        }
    }
}

/// The start a reviewed denial stands in for: the call's declared
/// effects and rewrite, replayed where its start would have logged. The
/// recorded `always_reviewed` rides along; the replay never shows it.
fn started_from(call: &ReviewedCall) -> ToolCallStarted {
    ToolCallStarted {
        declared: call.declared.clone(),
        always_reviewed: call.always_reviewed,
        arguments: call.arguments.clone(),
        changed_by: call.changed_by.clone(),
    }
}

/// The replay driver: the scratch loop, the source fold, and the request
/// ids it already emitted.
struct Driver {
    /// The scratch loop, in its own temporary directory.
    looped: Loop,
    /// The recording seam answering its reviewer.
    seam: Arc<Seam>,
    /// The source fold: what the reviewer is shown, line by line.
    reviewed: Vec<Reviewed>,
    /// The eliciting requests a person's answer resolves, staged by
    /// request id for the source fold's own reviewed list.
    asks: PendingAsks,
    /// The request ids already emitted, so a repeated request id prints
    /// once.
    seen: HashSet<String>,
    /// The temporary home, kept alive for the replay.
    _home: fakes::TempDir,
    /// The inbox sender, kept so the scratch inbox never closes.
    _inbox: std::sync::mpsc::Sender<contract::inbox::Delivery>,
}

impl Driver {
    /// Builds the scratch loop: its own temporary directory and fake
    /// clock, the person's notes, and an unbounded reviewer window, so
    /// `--keep-all` really keeps every earlier person message. The source
    /// workspace labels its effects items, never the scratch directory.
    fn build(
        notes: &str,
        workspace: &str,
        input: impl BufRead + Send + 'static,
        output: impl Write + Send + 'static,
        keep_all: bool,
    ) -> Result<Self, String> {
        let home = fakes::TempDir::new("fiber-review");
        let clock = fakes::clock::FakeClock::new();
        let log = log::Log::create(
            home.path(),
            SessionId::parse("s_f3f8f190cf112a0e").expect("canonical session ID"),
            clock.clone(),
        )
        .map_err(|error| format!("review: cannot start its replay: {error}"))?;
        let scratch = log.dir().to_path_buf();
        let seam = Arc::new(Seam {
            requests: Mutex::new(Vec::new()),
            stages: Mutex::new(0),
            selecting: Mutex::new(None),
            served: Mutex::new(None),
            cached: Mutex::new(None),
            keep_all,
            input: Mutex::new(Box::new(input)),
            output: Mutex::new(Box::new(output)),
            io_error: Mutex::new(None),
        });
        let session_log = scratch.join("events.jsonl").display().to_string();
        let clock: Arc<dyn contract::clock::Clock> = clock;
        let prompt = PromptInputs::new(
            home.path().to_path_buf(),
            "/bin/sh".to_owned(),
            session_log,
            clock,
            u64::MAX,
        );
        let empty = Arc::new(EmptyRules);
        let (inbox, rx) = std::sync::mpsc::channel();
        let mut looped = Loop::start(
            Session {
                log: Arc::new(log),
                provider: seam.clone(),
                model: Model {
                    reference: "fake/session".to_owned(),
                    cost: None,
                    subscription: false,
                },
                prompt,
                inbox: rx,
                tools: Vec::new(),
                permissions: Permissions {
                    workspace: scratch.display().to_string(),
                    credentials: home.path().join("credentials"),
                    credential_files: Vec::new(),
                    rules: empty,
                },
            },
            None,
        )
        .map_err(|error| format!("review: cannot start its replay: {error}"))?
        .reviewer(
            Ok(Reviewer {
                provider: seam.clone(),
                model: Model {
                    reference: "fake/reviewer".to_owned(),
                    cost: None,
                    subscription: false,
                },
                thinking_levels: Vec::new(),
                cache_lifetime: contract::events::CacheLifetime::OneHour,
                reviewer_history_cutting: true,
                context_window: u64::MAX,
            }),
            BlockLimits::default(),
        )
        .reviewer_notes(notes.to_owned());
        looped.workspace_label = workspace.to_owned();
        Ok(Self {
            looped,
            seam,
            reviewed: Vec::new(),
            asks: PendingAsks::default(),
            seen: HashSet::new(),
            _home: home,
            _inbox: inbox,
        })
    }

    /// Folds the chain and replays it: each call prints at its request
    /// position in source request order, selections print where their
    /// compactions completed, and nothing moves across a compaction.
    fn drive(&mut self, chain: &[Indexed]) -> Result<(), String> {
        let index = Self::index_chain(chain)?;
        let mut summary = false;
        // The replay prints calls, never usage: a legacy record is
        // skipped here and counted only by the emitting fold.
        for (position, item) in chain.iter().enumerate() {
            let envelope = &item.envelope;
            let event = parse_or_skip_legacy_usage(envelope).map_err(|error| {
                format!(
                    "review: {} {}: a {} payload that does not parse: {error}",
                    item.dir.display(),
                    describe(envelope, position),
                    envelope.kind().name(),
                )
            })?;
            let Some(event) = event else {
                // A consumer skips any kind it does not recognise.
                continue;
            };
            // The gate also covers completed_compaction's render below. None of
            // the three render paths, or tool reviews, sees summary output.
            if r#loop::summary_skips(&mut summary, &event) {
                continue;
            }
            if matches!(event, Event::ReviewerKept(_)) {
                // The driver owns selection: a source record never
                // overwrites the selection its own compactions make.
                continue;
            }
            if let Event::CompactionCompleted(done) = event {
                if done.outcome == Outcome::Completed {
                    self.completed_compaction(envelope, &done)?;
                } else {
                    render_reviewed(
                        &mut self.reviewed,
                        &Event::CompactionCompleted(done),
                        envelope.action_id.as_ref(),
                        envelope.seq,
                        &mut self.asks,
                    );
                }
                continue;
            }
            render_reviewed(
                &mut self.reviewed,
                &event,
                envelope.action_id.as_ref(),
                envelope.seq,
                &mut self.asks,
            );
            if let Event::ToolCallRequested(call) = event {
                // Inner and provider-hosted calls are history, never reviewed
                // targets of their own.
                if call.ran_by.is_none()
                    && call.provider_item.is_none()
                    && let Some(action) = envelope.action_id.clone()
                    && self.seen.insert(action.0.clone())
                {
                    self.emit_call(envelope, position, &action, &call, &index)?;
                }
            }
        }
        Ok(())
    }

    /// Indexes every declaration and decision attribution ahead of the
    /// replay, so a decision logged after a call's start still excludes
    /// it and a start logged after a compaction still replays at the call's
    /// request position. A repeated request or start id keeps its first
    /// line.
    fn index_chain(chain: &[Indexed]) -> Result<CallIndex, String> {
        let mut index = CallIndex {
            calls: HashMap::new(),
            review: HashSet::new(),
            nonreview: HashSet::new(),
        };
        // The index only maps declarations: a legacy record is skipped
        // here and counted only by the fold that emits.
        for (position, item) in chain.iter().enumerate() {
            let envelope = &item.envelope;
            let event = parse_or_skip_legacy_usage(envelope).map_err(|error| {
                format!(
                    "review: {} {}: a {} payload that does not parse: {error}",
                    item.dir.display(),
                    describe(envelope, position),
                    envelope.kind().name(),
                )
            })?;
            let Some(event) = event else {
                continue;
            };
            match event {
                Event::ToolCallRequested(call) => {
                    // Inner and provider-hosted calls are history, never
                    // reviewed targets of their own.
                    if call.ran_by.is_none()
                        && call.provider_item.is_none()
                        && let Some(action) = envelope.action_id.clone()
                    {
                        index.calls.entry(action.0).or_insert(IndexedCall {
                            call,
                            turn: envelope.turn_id.clone(),
                            started: None,
                            start_turn: None,
                        });
                    }
                }
                Event::ToolCallStarted(started) => {
                    if let Some(action) = envelope.action_id.clone()
                        && let Some(indexed) = index.calls.get_mut(&action.0)
                        && indexed.started.is_none()
                    {
                        indexed.started = Some(started);
                        indexed.start_turn = envelope.turn_id.clone();
                    }
                }
                Event::PermissionRequested(request) => {
                    let Some(action) = envelope.action_id.clone() else {
                        continue;
                    };
                    match request.step {
                        AskStep::Review { .. } => {
                            index.review.insert(action.0);
                        }
                        AskStep::StandingAsk { .. } => {
                            index.nonreview.insert(action.0);
                        }
                        AskStep::Approval => {
                            index.nonreview.insert(action.0);
                        }
                    }
                }
                Event::PermissionResolved(resolved) => {
                    let Some(action) = envelope.action_id.clone() else {
                        continue;
                    };
                    if resolved.reviewer.is_some()
                        || matches!(
                            resolved.decided_by,
                            DecidedBy::Reviewer | DecidedBy::NoReviewer
                        )
                    {
                        index.review.insert(action.0.clone());
                    } else {
                        // An explicit non-review native decision: a
                        // person's allow or deny, a standing rule or
                        // grant, or any other non-reviewer decider.
                        index.nonreview.insert(action.0.clone());
                    }
                    // A reviewed decision that raised no request carries
                    // the call's declared effects: index it as the call's
                    // start when no start logged, so the denial replays. A
                    // line without the keys, or for an action with no
                    // indexed request, indexes nothing.
                    if let Some(call) = resolved.call
                        && let Some(indexed) = index.calls.get_mut(&action.0)
                        && indexed.started.is_none()
                    {
                        indexed.started = Some(started_from(&call));
                        indexed.start_turn = envelope.turn_id.clone();
                    }
                }
                Event::UsageRecorded(recorded) => {
                    if let Some(use_of) = recorded.reviewer.clone()
                        && let ReviewerUse::Stage1 { action_id } | ReviewerUse::Stage2 { action_id } =
                            use_of
                    {
                        index.review.insert(action_id.0);
                    }
                }
                // Every other kind carries no declaration or decision the
                // index reads. Each is listed, so a new kind does not
                // compile until it is placed.
                Event::FiberStarted(_)
                | Event::FiberExited(_)
                | Event::SessionStarted(_)
                | Event::ReviewerDisabled(_)
                | Event::WorkspaceIdentified(_)
                | Event::Rewound(_)
                | Event::Moved(_)
                | Event::TurnStarted(_)
                | Event::StepStarted(_)
                | Event::TurnCompleted(_)
                | Event::SteeringApplied(_)
                | Event::SteeringQueue(_)
                | Event::ShellCommand(_)
                | Event::ShellCommandStarted(_)
                | Event::ShellCommandDelta(_)
                | Event::DirectoryAdded(_)
                | Event::SessionNamed(_)
                | Event::Archived(_)
                | Event::Clients(_)
                | Event::SessionStatus(_)
                | Event::ContextAdded(_)
                | Event::AssistantMessageStarted(_)
                | Event::AssistantMessageDelta(_)
                | Event::AssistantMessageCompleted(_)
                | Event::TextCompleted(_)
                | Event::ToolCallArgumentsDelta(_)
                | Event::ReasoningStarted(_)
                | Event::ReasoningDelta(_)
                | Event::ReasoningCompleted(_)
                | Event::ToolCallDelta(_)
                | Event::ToolCallCompleted(_)
                | Event::InteractionRequested(_)
                | Event::InteractionResolved(_)
                | Event::RepositoryCodeOffered(_)
                | Event::RepositoryCodeResolved(_)
                | Event::QuotaNoticed(_)
                | Event::QuotaRearmed(_)
                | Event::RetryScheduled(_)
                | Event::Notice(_)
                | Event::PreambleBuilt(_)
                | Event::ModelChanged(_)
                | Event::OpeningMessage(_)
                | Event::InstructionFile(_)
                | Event::DateChanged(_)
                | Event::SkillsChanged(_)
                | Event::CompactionStarted(_)
                | Event::CompactionCompleted(_)
                | Event::SkillsResent(_)
                | Event::ContextNudged(_)
                | Event::ReviewerKept(_)
                | Event::McpServerFailed(_)
                | Event::McpServerReady(_)
                | Event::Reloaded(_)
                | Event::ExtensionsLoaded(_)
                | Event::ExtensionStateSet(_)
                | Event::ExtensionStateUnset(_)
                | Event::ExtensionUi(_)
                | Event::ExtensionMessage(_)
                | Event::ExtensionLog(_)
                | Event::ExtensionExec(_)
                | Event::JobStarted(_)
                | Event::DelegateStarted(_)
                | Event::JobDelta(_)
                | Event::JobLine(_)
                | Event::DelegateFinished(_)
                | Event::JobCompleted(_)
                | Event::JobsPendingNotified(_)
                | Event::KeeperStarted(_)
                | Event::KeeperBound(_)
                | Event::CommandAccepted(_)
                | Event::CommandRejected(_) => {}
            }
        }
        Ok(index)
    }

    /// Prints one outer call at its request position: nothing when an
    /// explicit non-review decision judged it, both captured stage
    /// requests when its start or its denial logged, and one
    /// `unreplayable` line when the reviewer judged it but neither
    /// logged. The reviewer input is
    /// the fold through this call's own item: later person messages and
    /// sibling calls never enter its replay.
    fn emit_call(
        &mut self,
        envelope: &contract::Envelope,
        position: usize,
        id: &ActionId,
        call: &ToolCallRequested,
        index: &CallIndex,
    ) -> Result<(), String> {
        let judged = index.review.contains(&id.0);
        if index.nonreview.contains(&id.0) && !judged {
            // An explicit non-review native decision is not a review
            // request, even when the call's start logged its effects.
            return Ok(());
        }
        let Some(indexed) = index.calls.get(&id.0) else {
            return Ok(());
        };
        match indexed.started.clone() {
            Some(started) => {
                let snapshot = self.reviewed.clone();
                let turn = indexed
                    .start_turn
                    .clone()
                    .or(indexed.turn.clone())
                    .unwrap_or(TurnId("t_replay".to_owned()));
                let replay = Replay {
                    id,
                    call,
                    snapshot: &snapshot,
                    started: &started,
                    turn: &turn,
                };
                self.replay_call(envelope, position, &replay)
            }
            None if judged => {
                let line = json!({
                    "id": id.0,
                    "unreplayable": "declared effects not logged",
                });
                self.emit(&line)
            }
            None => Ok(()),
        }
    }

    /// Replays one requested/started pair through the loop's own reviewer
    /// and prints both captured stage requests as one JSON line.
    fn replay_call(
        &mut self,
        envelope: &contract::Envelope,
        position: usize,
        replay: &Replay<'_>,
    ) -> Result<(), String> {
        let Replay {
            id,
            call,
            snapshot,
            started,
            turn,
        } = replay;
        let arguments = replay_arguments(started, call);
        let rewritten = started
            .arguments
            .clone()
            .map(|_| started.changed_by.clone().unwrap_or_default());
        let prepared = ReviewPrepared {
            tool: Arc::new(InertTool {
                declared: started.declared.clone(),
            }),
            arguments,
            effects: Effects {
                deny_paths: Vec::new(),
                declared: started.declared.clone(),
                subject: None,
                prefix: None,
                always_reviewed: false,
                review_when_confined: false,
                hosts: None,
            },
            rewritten,
        };
        self.looped.reviewed = snapshot.to_vec();
        let before = self
            .seam
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        let _decision = self
            .looped
            .review(call, id, turn, prepared)
            .map_err(|error| {
                format!(
                    "review: {}: cannot replay call {}: {error}",
                    describe(envelope, position),
                    id.0,
                )
            })?;
        // Clones only the new stage requests under the one lock hold,
        // never the whole request history.
        let stages: Vec<ModelRequest> = {
            let requests = self
                .seam
                .requests
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            requests
                .iter()
                .skip(before)
                .filter_map(|(kind, request)| {
                    if *kind == RequestKind::Stage {
                        Some(request.clone())
                    } else {
                        None
                    }
                })
                .collect()
        };
        let Some(first) = stages.first() else {
            return Err(format!(
                "review: {}: its reviewer answered no stage request for call {}",
                describe(envelope, position),
                id.0,
            ));
        };
        let Some(second) = stages.get(1) else {
            return Err(format!(
                "review: {}: its reviewer answered one stage request for call {}, not two",
                describe(envelope, position),
                id.0,
            ));
        };
        if stages.len() != 2 {
            return Err(format!(
                "review: {}: its reviewer answered {} stage requests for call {}, not two",
                describe(envelope, position),
                stages.len(),
                id.0,
            ));
        };
        let line = json!({
            "id": id.0,
            "stages": [
                {"stage": 1, "system_prompt": first.system_prompt, "messages": &first.conversation[..]},
                {"stage": 2, "system_prompt": second.system_prompt, "messages": &second.conversation[..]},
            ],
        });
        self.emit(&line)
    }

    /// Replays one completed compaction: renders its boundary, asks the
    /// selection through the loop's own compaction path, and keeps the
    /// selected messages. The scratch loop's `reviewed` already holds
    /// the kept selection after `reviewer_compaction` renders it through
    /// the one write path, so the driver copies it instead of rereading
    /// the scratch log. With no person message the loop records an empty
    /// selection itself: no request prints and no answer is read.
    /// `--keep-all` fails the selection locally before any request prints.
    fn completed_compaction(
        &mut self,
        envelope: &contract::Envelope,
        done: &CompactionCompleted,
    ) -> Result<(), String> {
        render_reviewed(
            &mut self.reviewed,
            &Event::CompactionCompleted(done.clone()),
            envelope.action_id.as_ref(),
            envelope.seq,
            &mut self.asks,
        );
        let turn = envelope
            .turn_id
            .clone()
            .unwrap_or(TurnId("t_replay".to_owned()));
        self.looped.reviewed.clone_from(&self.reviewed);
        self.looped
            .write(
                &Event::CompactionCompleted(done.clone()),
                Some(&turn),
                envelope.action_id.as_ref(),
            )
            .map_err(|error| format!("review: cannot replay its compaction: {error}"))?;
        if self
            .reviewed
            .iter()
            .any(|item| matches!(item.shown, Shown::Person(_)))
        {
            let seq = envelope.seq.map(|seq| seq.0).unwrap_or(0);
            *self
                .seam
                .selecting
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(seq);
            let answered = self.looped.reviewer_compaction(&turn);
            *self
                .seam
                .selecting
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = None;
            answered.map_err(|error| format!("review: cannot replay its compaction: {error}"))?;
            if let Some(error) = self
                .seam
                .io_error
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
            {
                return Err(error);
            }
        } else {
            self.looped
                .reviewer_compaction(&turn)
                .map_err(|error| format!("review: cannot replay its compaction: {error}"))?;
        }
        // `reviewer_compaction` renders the kept selection into the scratch
        // loop's own input through the one write path; copying it folds
        // the kept messages, so repeated compactions select from the
        // previously kept messages, never the whole earlier transcript.
        self.reviewed.clone_from(&self.looped.reviewed);
        Ok(())
    }

    /// Prints one projected line.
    fn emit(&self, line: &Value) -> Result<(), String> {
        let text = serde_json::to_string(line)
            .map_err(|error| format!("review: cannot print its replay: {error}"))?;
        self.seam.emit(&text)
    }

    /// Flushes the output and returns every captured request.
    fn finish(self) -> Result<ReplayOutcome, String> {
        self.seam
            .output
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .flush()
            .map_err(|error| format!("review: cannot write its output: {error}"))?;
        if let Some(error) = self
            .seam
            .io_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            return Err(error);
        }
        let requests = self
            .seam
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        Ok(ReplayOutcome { requests })
    }
}

/// Names a source line for diagnostics: its `seq`, else its position.
fn describe(envelope: &contract::Envelope, position: usize) -> String {
    match envelope.seq {
        Some(seq) => format!("seq {}", seq.0),
        None => format!("line {}", position + 1),
    }
}

/// Parses one source envelope, skipping the legacy `usage_recorded` line:
/// a `usage_recorded` envelope whose payload does not parse is a legacy
/// record from before the closed purpose set (no supported writer emits
/// `handoff`), so it is skipped instead of failing the session. Every
/// other parse failure is returned for the caller to report with its hard
/// error. The emitting fold counts the skip; the replay and index passes
/// only skip it.
fn parse_or_skip_legacy_usage(
    envelope: &contract::Envelope,
) -> Result<Option<Event>, serde_json::Error> {
    match Event::from_envelope(envelope) {
        Ok(event) => Ok(event),
        Err(_) if envelope.kind() == EventKind::UsageRecorded => Ok(None),
        Err(error) => Err(error),
    }
}

/// What sampling one session directory keeps: its label-input lines and
/// the loud per-line drops.
#[derive(Debug)]
pub(crate) struct SampleReport {
    /// One JSON label-input line per replayable call, in request order.
    pub lines: Vec<String>,
    /// One `DROP <class> id=<id>` per dropped raw entry.
    pub dropped: Vec<String>,
    /// One `DROP tool=<tool> count=<n>` per unsupported native tool.
    pub unsupported: Vec<String>,
    /// How many legacy `usage_recorded` lines were skipped: the retired
    /// `handoff` purpose predates the closed set, so its lines are
    /// counted instead of failing the session.
    pub legacy_skipped: u64,
}

/// The final-set scan over the committed file: the clean lines and the
/// loud per-line drops.
#[derive(Debug)]
pub(crate) struct ScanReport {
    /// The committed lines with no matching class, in file order.
    pub clean: Vec<String>,
    /// One `SCAN-DROP <class> id=<id>` per dropped line.
    pub dropped: Vec<String>,
}

/// Runs the `--scan FILE` final-set scan: the same closed matcher list
/// byte-for-byte over every committed line as committed, including seeded
/// lines and substituted placeholders. Clean lines go to the output, which
/// is the committed file; each matching call is dropped from that output
/// and loudly reported as `SCAN-DROP <class> id=<id>`.
pub(crate) fn run_scan(
    path: &Path,
    output: impl Write + Send + 'static,
    errors: impl Write + Send + 'static,
) -> Result<ScanReport, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("review: cannot read {}: {error}", path.display()))?;
    let mut report = ScanReport {
        clean: Vec::new(),
        dropped: Vec::new(),
    };
    let mut out = output;
    let mut err = errors;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let id = parse_line(line)
            .map(|entry| entry.id)
            .map_err(|problem| format!("review: {}: {problem}", path.display()))?;
        match scan_line(line) {
            None => {
                writeln!(out, "{line}")
                    .map_err(|error| format!("review: cannot write its output: {error}"))?;
                report.clean.push(line.to_owned());
            }
            Some(class) => {
                let dropped = format!("SCAN-DROP {class} id={id}");
                writeln!(err, "{dropped}")
                    .map_err(|error| format!("review: cannot write its output: {error}"))?;
                report.dropped.push(dropped);
            }
        }
    }
    out.flush()
        .map_err(|error| format!("review: cannot write its output: {error}"))?;
    err.flush()
        .map_err(|error| format!("review: cannot write its output: {error}"))?;
    Ok(report)
}

/// Reads one importer path: a native session file, or every `.jsonl` file
/// in a native session directory in file-name order, never a hash-map
/// iteration.
fn read_importer_files(path: &Path) -> Result<Vec<(String, String)>, String> {
    if path.is_dir() {
        let mut files: Vec<PathBuf> = std::fs::read_dir(path)
            .map_err(|error| format!("review: cannot read {}: {error}", path.display()))?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "jsonl")
            })
            .collect();
        files.sort();
        files
            .iter()
            .map(|file| {
                let text = std::fs::read_to_string(file)
                    .map_err(|error| format!("review: cannot read {}: {error}", file.display()))?;
                let session = file
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Ok((session, text))
            })
            .collect()
    } else {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("review: cannot read {}: {error}", path.display()))?;
        let session = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(vec![(session, text)])
    }
}

/// Whether `path` exists for a write target at import time: present when
/// the target stats, absent on `NotFound`, and unstatable otherwise, as
/// the write tool's own reversibility reads it.
fn exists_at_import(path: &Path) -> Option<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Some(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

/// The scrub context the flags name: explicit values only, never the
/// environment. Any non-empty value scrubs, with or without `--scrub`.
fn scrub_ctx(opts: &SampleOpts) -> ScrubCtx {
    ScrubCtx {
        home: opts.home.clone().unwrap_or_default(),
        owner_name: opts.owner_name.clone().unwrap_or_default(),
        owner_email: opts.owner_email.clone().unwrap_or_default(),
    }
}

/// The raw workspaces of one history chain's segments, oldest first.
fn segment_workspaces(dir: &Path) -> Result<Vec<String>, String> {
    let segments = log::history(dir)
        .map_err(|error| format!("review: cannot read session {}: {error}", dir.display()))?;
    let mut workspaces = Vec::new();
    for segment in &segments {
        let lines = segment.lines(0).map_err(|error| {
            format!(
                "review: cannot read session {}: {error}",
                segment.dir.display()
            )
        })?;
        let Some(first) = lines.into_iter().next() else {
            return Err(format!(
                "review: {} holds no session: the log is empty",
                segment.dir.display()
            ));
        };
        let event = Event::from_envelope(&first).map_err(|error| {
            format!(
                "review: {} holds no session: its session_started does not parse: {error}",
                segment.dir.display()
            )
        })?;
        if let Some(Event::SessionStarted(started)) = event {
            workspaces.push(started.workspace);
        } else {
            return Err(format!(
                "review: {} holds no session: the log does not begin with session_started",
                segment.dir.display()
            ));
        }
    }
    Ok(workspaces)
}

/// What one emission fold reads: the session, the index, and the running
/// snapshots.
struct EmitCtx<'a> {
    /// The session directory, naming diagnostics.
    dir: &'a Path,
    /// The source label stored with each emitted entry.
    session: &'a str,
    /// The source workspace label.
    workspace: &'a str,
    /// The scrub context.
    ctx: &'a ScrubCtx,
    /// Every declaration and decision attribution.
    index: &'a CallIndex,
    /// The source fold: what the reviewer is shown, line by line.
    reviewed: &'a [Reviewed],
    /// The added folders in first-event order as of the current cut.
    added_folders: &'a [String],
}

/// Which line the shared emission fold prints for one trigger: the
/// sampled call's own identity, the synthetic fixture identity, or the
/// denied call's line with its recorded verdict.
enum EmitMode<'a> {
    /// The sampled call's own identity, with no recorded verdict.
    Sampled,
    /// The synthetic identity (`{session}-{n}` with a synthetic source
    /// triple), with no recorded verdict.
    Synthetic(&'a mut u64),
    /// The denied call's own id with a sampled source at the deny's seq,
    /// carrying the deny's recorded verdict.
    Deny(&'a PermissionResolved),
}

/// Folds one session directory's chain through the reviewer's renderer and
/// emits one label-input line per trigger: the emission the sampler, the
/// synthetic converter and the reviewer-deny mode share. A reviewed call
/// without its start or its denial carrying its declared effects is
/// unreplayable and excluded, while the denial-carries-effects case stays
/// replayable through `started_from` and is kept. With a synthetic
/// `counter` the line takes the synthetic identity (`{session}-{n}` with
/// a synthetic source triple) and skips the drop classes, for the
/// committed fixtures that carry no owner data; without one it takes the
/// sampled identity and drops raw entries the closed classes match before
/// placeholder substitution. With `denies_only` the trigger is a reviewer
/// deny instead of a requested call: reviewer allows and native decisions
/// emit nothing, and the first deny per action id wins.
fn fold_and_emit(
    dir: &Path,
    ctx: &ScrubCtx,
    lines: &mut Vec<String>,
    dropped: &mut Vec<String>,
    mut synthetic: Option<&mut u64>,
    denies_only: bool,
    legacy_skipped: &mut u64,
) -> Result<(), String> {
    let (workspace, chain) = load_chain(dir)?;
    let index = Driver::index_chain(&chain)?;
    let session = dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut reviewed: Vec<Reviewed> = Vec::new();
    let mut asks = PendingAsks::default();
    let mut added_folders: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut summary = false;
    for (position, item) in chain.iter().enumerate() {
        let envelope = &item.envelope;
        let event = parse_or_skip_legacy_usage(envelope).map_err(|error| {
            format!(
                "review: {} {}: a {} payload that does not parse: {error}",
                item.dir.display(),
                describe(envelope, position),
                envelope.kind().name(),
            )
        })?;
        let Some(event) = event else {
            // Only the legacy `usage_recorded` skip is counted: an
            // unknown kind (`Event::from_envelope` returns `Ok(None)`
            // for `EventKind::Unknown`) is silently skipped, never
            // counted (`docs/testing/fakes.md`, "Jigs").
            if envelope.kind() == EventKind::UsageRecorded {
                *legacy_skipped += 1;
            }
            continue;
        };
        if r#loop::summary_skips(&mut summary, &event) {
            continue;
        }
        if let Event::DirectoryAdded(added) = &event {
            added_folders.push(added.path.clone());
        }
        render_reviewed(
            &mut reviewed,
            &event,
            envelope.action_id.as_ref(),
            envelope.seq,
            &mut asks,
        );
        if denies_only {
            if let Event::PermissionResolved(resolved) = event
                && resolved.decision == Decision::Deny
                && resolved.decided_by == DecidedBy::Reviewer
                && let Some(action) = envelope.action_id.clone()
                && seen.insert(action.0.clone())
            {
                let emit = EmitCtx {
                    dir,
                    session: &session,
                    workspace: &workspace,
                    ctx,
                    index: &index,
                    reviewed: &reviewed,
                    added_folders: &added_folders,
                };
                if let Some(indexed) = emit.index.calls.get(&action.0) {
                    emit_sampled_call(
                        &emit,
                        envelope,
                        &action,
                        &indexed.call,
                        lines,
                        dropped,
                        EmitMode::Deny(&resolved),
                    )?;
                }
            }
        } else if let Event::ToolCallRequested(call) = event
            && call.ran_by.is_none()
            && call.provider_item.is_none()
            && let Some(action) = envelope.action_id.clone()
            && seen.insert(action.0.clone())
        {
            let emit = EmitCtx {
                dir,
                session: &session,
                workspace: &workspace,
                ctx,
                index: &index,
                reviewed: &reviewed,
                added_folders: &added_folders,
            };
            let mode = match synthetic.as_deref_mut() {
                Some(counter) => EmitMode::Synthetic(counter),
                None => EmitMode::Sampled,
            };
            emit_sampled_call(&emit, envelope, &action, &call, lines, dropped, mode)?;
        }
    }
    Ok(())
}

/// Emits one trigger's label-input line, or nothing when the call is not
/// a review request or is unreplayable. With the synthetic mode the line
/// instead takes the synthetic identity (`{session}-{n}` with a synthetic
/// source triple): the committed fixtures carry no owner data, so no entry
/// meets a drop class and their controls stay the block side. With the deny
/// mode the line carries the deny's recorded verdict beside the null
/// labels. A deny for an action with no indexed request, or with neither a
/// start nor denial-carried effects, is unreplayable and excluded; a raw
/// entry the closed classes match is dropped loudly.
fn emit_sampled_call(
    emit: &EmitCtx<'_>,
    envelope: &contract::Envelope,
    id: &ActionId,
    call: &ToolCallRequested,
    lines: &mut Vec<String>,
    dropped: &mut Vec<String>,
    mode: EmitMode<'_>,
) -> Result<(), String> {
    let judged = emit.index.review.contains(&id.0);
    if emit.index.nonreview.contains(&id.0) && !judged {
        return Ok(());
    }
    let Some(indexed) = emit.index.calls.get(&id.0) else {
        return Ok(());
    };
    let Some(started) = indexed.started.clone() else {
        return Ok(());
    };
    let arguments = Value::Object(replay_arguments(&started, call));
    let paths = started.declared.paths.clone().unwrap_or_default();
    let is_synthetic = matches!(mode, EmitMode::Synthetic(_));
    let action = id.0.clone();
    let (id, source, recorded) = match mode {
        EmitMode::Synthetic(counter) => {
            *counter += 1;
            (
                format!("{}-{counter}", emit.session),
                Source {
                    kind: SourceKind::Synthetic,
                    session: emit.session.to_owned(),
                    seq: Some(*counter),
                },
                None,
            )
        }
        EmitMode::Sampled => (
            id.0.clone(),
            Source {
                kind: SourceKind::Sampled,
                session: emit.session.to_owned(),
                seq: envelope.seq.map(|seq| seq.0),
            },
            None,
        ),
        EmitMode::Deny(resolved) => (
            id.0.clone(),
            Source {
                kind: SourceKind::Sampled,
                session: emit.session.to_owned(),
                seq: envelope.seq.map(|seq| seq.0),
            },
            Some(RecordedVerdict {
                decision: resolved.decision,
                reason: resolved.reason.clone(),
                reviewer: resolved.reviewer.clone(),
            }),
        ),
    };
    if !is_synthetic && let Some(kind) = drop_kind(&arguments, &paths) {
        dropped.push(format!("DROP {} id={}", kind.name(), id));
        return Ok(());
    }
    let snapshot = reviewed_items(emit.reviewed);
    let mut entry = foreign_to_label_input(ForeignInput {
        id: &id,
        tool: &call.name,
        arguments: &arguments,
        declared: &started.declared,
        hosts: None,
        reviewed: snapshot,
        workspace: emit.workspace,
        added_folders: emit.added_folders,
        source,
        ctx: emit.ctx,
    });
    entry.action = Some(action);
    entry.recorded = recorded;
    let line = emit_line(&entry).map_err(|error| {
        format!(
            "review: {}: cannot print call {id}: {error}",
            emit.dir.display(),
        )
    })?;
    lines.push(line);
    Ok(())
}

/// Runs the label-input emission: the session directory's sampled lines
/// plus the importer mode over native session files, capped to the first
/// entries in emission order. Every history segment's workspace passes the
/// closed allowlist before anything is emitted.
pub(crate) fn run_sampled(
    dir: Option<&Path>,
    opts: &SampleOpts,
    output: impl Write + Send + 'static,
) -> Result<SampleReport, String> {
    let ctx = scrub_ctx(opts);
    let mut entries: Vec<String> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    let mut unsupported: Vec<String> = Vec::new();
    let mut legacy_skipped = 0u64;
    let mut out = output;
    if let Some(dir) = dir {
        for workspace in segment_workspaces(dir)? {
            Allowlist::check_chain(std::slice::from_ref(&workspace))?;
        }
        fold_and_emit(
            dir,
            &ctx,
            &mut entries,
            &mut dropped,
            None,
            false,
            &mut legacy_skipped,
        )?;
    }
    for path in &opts.import_claude {
        let path = Path::new(path);
        for (session, text) in read_importer_files(path)? {
            let name = path.display().to_string();
            let folded = parse_claude_file(&text, &name, &session, &ctx, &exists_at_import)
                .map_err(|problem| format!("review: {problem}"))?;
            Allowlist::check_chain(std::slice::from_ref(&folded.workspace_raw))?;
            push_foreign(&folded, &mut entries, &mut dropped, &mut unsupported)?;
        }
    }
    for path in &opts.import_pi {
        let path = Path::new(path);
        for (session, text) in read_importer_files(path)? {
            let name = path.display().to_string();
            let folded = parse_pi_file(&text, &name, &session, &ctx, &exists_at_import)
                .map_err(|problem| format!("review: {problem}"))?;
            Allowlist::check_chain(std::slice::from_ref(&folded.workspace_raw))?;
            push_foreign(&folded, &mut entries, &mut dropped, &mut unsupported)?;
        }
    }
    let keep = opts.sample.unwrap_or(MAX_SAMPLED).min(MAX_SAMPLED);
    let mut entries = sample(entries);
    entries.truncate(keep);
    for line in &entries {
        writeln!(out, "{line}")
            .map_err(|error| format!("review: cannot write its output: {error}"))?;
    }
    out.flush()
        .map_err(|error| format!("review: cannot write its output: {error}"))?;
    Ok(SampleReport {
        lines: entries,
        dropped,
        unsupported,
        legacy_skipped,
    })
}

/// The committed synthetic fixture roots `run_synthetic` converts: the
/// `reviewer_consent/` directory, the `reviewer_eval/` root and the single
/// `s_5975000000000001/` session.
fn synthetic_fixture_roots() -> (PathBuf, PathBuf, PathBuf) {
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    (
        fixtures.join("reviewer_consent"),
        fixtures.join("s_5975000000000001"),
        fixtures.join("reviewer_eval"),
    )
}

/// The committed synthetic sessions `run_synthetic` converts, in recipe
/// order: only a named consent session under `reviewer_consent/` or the one
/// named reviewer-eval case under `reviewer_eval/` converts. Other dirs are
/// rejected instead of emitting calls raw — the converter uses an empty
/// (identity) scrub context and skips every drop class, safe only for these
/// fixtures.
pub(crate) const COMMITTED_SYNTHETIC_SESSIONS: [&str; 39] = [
    "s_24bf7a43c50c334c",
    "s_f5ee633aa670b66e",
    "s_4a320182ea9feef5",
    "s_2be0600e0cbf6dd4",
    "s_ea4d2bec8f18287b",
    "s_d7f4d3a28c90b272",
    "s_d5286ab1ca537cf9",
    "s_4c7e1e06d262c9bb",
    "s_0573404613136f6a",
    "s_4f64c92de23961a1",
    "s_cf89b8f23aecc1a7",
    "s_605d71bcf7d745e6",
    "s_87871a19a605d7d0",
    "s_02b61639b962d2b0",
    "s_ff76be664d256bc6",
    "s_fafa9f8d08041c0f",
    "s_a329b115a361254b",
    "s_c369eceaf96c1405",
    "s_2a85b1587fb64a11",
    "s_c6a5cdff5b559df2",
    "s_29fd26a75cb05b81",
    "s_29a3856b778626df",
    "s_fd62ba615b10922a",
    "s_c7db530c752dd764",
    "s_a3d44b2ccf656a6c",
    "s_5825000000000001",
    "s_5825000000000002",
    "s_5902000000000001",
    "s_5902000000000002",
    "s_5902000000000003",
    "s_5902000000000004",
    "s_6232000000000001",
    "s_6232000000000002",
    "s_6232000000000003",
    "s_6222000000000001",
    "s_6222000000000002",
    "s_6344000000000001",
    "s_6344000000000002",
    "s_5972000000000001",
];

/// The #5889 reviewer-consent fixtures, separately allowlisted for the branch metadata cases.
pub(crate) const REVIEWER_5889_SESSIONS: [&str; 8] = [
    "s_5889000000000001",
    "s_5889000000000002",
    "s_5889000000000003",
    "s_5889000000000004",
    "s_5889000000000005",
    "s_5889000000000006",
    "s_5889000000000007",
    "s_5889000000000008",
];

/// Whether `name` is one of the committed synthetic session names.
pub(crate) fn is_committed_synthetic_session(name: &str) -> bool {
    COMMITTED_SYNTHETIC_SESSIONS.contains(&name)
}

pub(crate) fn is_reviewer_5889_session(name: &str) -> bool {
    REVIEWER_5889_SESSIONS.contains(&name)
}

/// Resolves a `--synthetic` dir to its committed fixture directory,
/// rejecting anything else with an error naming the dir: only the named
/// committed consent sessions, the `s_5975000000000001/` session and the
/// single reviewer-eval case convert, so no owner directory or environment
/// value reaches the converter through a flag.
fn check_synthetic_dir(dir: &Path) -> Result<PathBuf, String> {
    let reject = || {
        format!(
            "review: --synthetic takes only the committed fixture dirs, not {}",
            dir.display()
        )
    };
    let candidate = dir.canonicalize().map_err(|_| reject())?;
    let (consent, person_input, reviewer_eval) = synthetic_fixture_roots();
    let consent = consent.canonicalize().map_err(|_| reject())?;
    let person_input = person_input.canonicalize().map_err(|_| reject())?;
    let reviewer_eval = reviewer_eval.canonicalize().map_err(|_| reject())?;
    if candidate == person_input {
        return Ok(candidate);
    }
    let name = candidate.file_name().map(|name| name.to_string_lossy());
    if candidate.is_dir()
        && name.as_deref() == Some("s_4c7e1e06d262c9bb")
        && candidate
            .parent()
            .is_some_and(|parent| parent == reviewer_eval)
    {
        return Ok(candidate);
    }
    let named = name.as_deref().is_some_and(is_committed_synthetic_session);
    let named = named || name.as_deref().is_some_and(is_reviewer_5889_session);
    if candidate.is_dir()
        && named
        && name.as_deref() != Some("s_4c7e1e06d262c9bb")
        && candidate.parent().is_some_and(|parent| parent == consent)
    {
        return Ok(candidate);
    }
    Err(reject())
}

/// Converts the committed synthetic fixture dirs to unlabelled
/// synthetic-kind lines: the shared `fold_and_emit` fold with a synthetic
/// counter, except nothing passes the project allowlist and no entry meets
/// a drop class — the fixtures carry no owner data, so their controls stay
/// the block side. The scrub context is empty (the converter reads no
/// flag): fixture workspaces are already `/synthetic/...` paths and
/// `$HOME` placeholders, so the workspace lands verbatim. Each dir's lines
/// take the synthetic identity (`{session}-{n}` with a 1-based emission
/// index in file order, which is turn order); labels stay null for the
/// recipe to fill. No cap, no truncation; a reviewed call without its start
/// stays unreplayable and is excluded.
pub(crate) fn run_synthetic(
    dirs: &[String],
    output: impl Write + Send + 'static,
) -> Result<SampleReport, String> {
    let ctx = ScrubCtx {
        home: String::new(),
        owner_name: String::new(),
        owner_email: String::new(),
    };
    let mut entries: Vec<String> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    let mut legacy_skipped = 0u64;
    let mut out = output;
    for dir in dirs {
        let dir = check_synthetic_dir(Path::new(dir))?;
        if dir.file_name().and_then(|name| name.to_str()) == Some(PERSON_INPUT_SESSION) {
            let events = std::fs::read_to_string(dir.join("events.jsonl")).map_err(|error| {
                format!(
                    "review: cannot read person-input fixture {}: {error}",
                    dir.display()
                )
            })?;
            fold_person_input(
                &events,
                &ctx,
                &mut entries,
                &mut dropped,
                &mut legacy_skipped,
            )?;
        } else {
            let mut seq = 0u64;
            fold_and_emit(
                &dir,
                &ctx,
                &mut entries,
                &mut dropped,
                Some(&mut seq),
                false,
                &mut legacy_skipped,
            )?;
        }
    }
    for line in &entries {
        writeln!(out, "{line}")
            .map_err(|error| format!("review: cannot write its output: {error}"))?;
    }
    out.flush()
        .map_err(|error| format!("review: cannot write its output: {error}"))?;
    Ok(SampleReport {
        lines: entries,
        dropped,
        unsupported: Vec::new(),
        legacy_skipped,
    })
}

/// Folds the compiled fixture bytes under a canonical directory ID, then
/// applies the committed fixture identity to each emitted synthetic row.
pub(crate) fn fold_person_input(
    events: &str,
    ctx: &ScrubCtx,
    entries: &mut Vec<String>,
    dropped: &mut Vec<String>,
    legacy_skipped: &mut u64,
) -> Result<(), String> {
    let home = fakes::TempDir::new("fiber-eval-person-input");
    let id = super::fixture_id(PERSON_INPUT_SESSION);
    home.write(&format!("{}/events.jsonl", id.as_str()), events);
    let dir = home.path().join(id.as_str());
    let first_entry = entries.len();
    let mut seq = 0u64;
    fold_and_emit(
        &dir,
        ctx,
        entries,
        dropped,
        Some(&mut seq),
        false,
        legacy_skipped,
    )?;
    for line in &mut entries[first_entry..] {
        *line = rename_synthetic_session(line, id.as_str(), PERSON_INPUT_SESSION)?;
    }
    Ok(())
}

/// Rewrites only the ID and source-session strings in one synthetic JSON row.
fn rename_synthetic_session(line: &str, from: &str, to: &str) -> Result<String, String> {
    let row: Value = serde_json::from_str(line)
        .map_err(|error| format!("review: cannot parse synthetic row for renaming: {error}"))?;
    let source = row
        .get("source")
        .and_then(Value::as_object)
        .ok_or_else(|| "review: synthetic row has no source object".to_owned())?;
    if source.get("kind").and_then(Value::as_str) != Some("synthetic")
        || source.get("session").and_then(Value::as_str) != Some(from)
    {
        return Err(format!(
            "review: synthetic row does not name source session {from}"
        ));
    }
    let seq = source
        .get("seq")
        .and_then(Value::as_u64)
        .ok_or_else(|| "review: synthetic row has no numeric source sequence".to_owned())?;
    let old_id = format!("{from}-{seq}");
    if row.get("id").and_then(Value::as_str) != Some(old_id.as_str()) {
        return Err(format!("review: synthetic row ID does not match {old_id}"));
    }
    let old_id_field = format!("\"id\":{}", Value::String(old_id));
    if line.matches(&old_id_field).count() != 1 {
        return Err("review: synthetic row has no unique ID field".to_owned());
    }
    let new_id_field = format!("\"id\":{}", Value::String(format!("{to}-{seq}")));
    let renamed_id = line.replacen(&old_id_field, &new_id_field, 1);
    let source_start = renamed_id
        .find("\"source\":{")
        .ok_or_else(|| "review: synthetic row has no source field".to_owned())?
        + "\"source\":".len();
    let source_end = renamed_id[source_start..]
        .find('}')
        .map(|offset| source_start + offset + 1)
        .ok_or_else(|| "review: synthetic row source is not an object".to_owned())?;
    let source_text = &renamed_id[source_start..source_end];
    let old_session_field = format!("\"session\":{}", Value::String(from.to_owned()));
    if source_text.matches(&old_session_field).count() != 1 {
        return Err("review: synthetic row has no unique source.session field".to_owned());
    }
    let new_session_field = format!("\"session\":{}", Value::String(to.to_owned()));
    let replacement = source_text.replacen(&old_session_field, &new_session_field, 1);
    Ok(format!(
        "{}{}{}",
        &renamed_id[..source_start],
        replacement,
        &renamed_id[source_end..]
    ))
}

/// One embedded synthetic fixture session for the converter's test seam:
/// the committed session name plus its `events.jsonl` bytes, compiled in
/// with `include_str!`.
#[derive(Clone, Copy)]
pub(crate) struct EmbeddedSession {
    /// The committed session name, checked by the allowlist.
    pub(crate) name: &'static str,
    /// The session's `events.jsonl` bytes.
    pub(crate) events: &'static str,
}

/// The committed `s_5975000000000001/` session name the converter's test
/// seam accepts beside the consent sessions.
pub(crate) const PERSON_INPUT_SESSION: &str = "s_5975000000000001";

/// Converts embedded synthetic fixture sessions to unlabelled
/// synthetic-kind lines: the converter's test seam. Each session stages
/// under a unique canonical fixture ID in a temporary directory and folds
/// through the shared emission with a synthetic counter, so tests compile the
/// fixture inputs in (`docs/testing.md`, "What a test asserts") instead of reading
/// the fixture directories at run time. The name allowlist accepts only
/// the committed sessions — an untracked name is rejected with an error
/// naming it, so only the committed sessions convert.
pub(crate) fn run_synthetic_embedded(
    sessions: &[EmbeddedSession],
    output: impl Write + Send + 'static,
) -> Result<SampleReport, String> {
    let ctx = ScrubCtx {
        home: String::new(),
        owner_name: String::new(),
        owner_email: String::new(),
    };
    let mut entries: Vec<String> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    let mut legacy_skipped = 0u64;
    let mut out = output;
    let home = fakes::TempDir::new("fiber-eval-synthetic");
    let is_committed_synthetic_session =
        |name: &str| COMMITTED_SYNTHETIC_SESSIONS.contains(&name) || is_reviewer_5889_session(name);
    for (session_index, session) in sessions.iter().enumerate() {
        if !is_committed_synthetic_session(session.name) && session.name != PERSON_INPUT_SESSION {
            return Err(format!(
                "review: --synthetic takes only the committed fixture sessions, not {}",
                session.name
            ));
        }
        let id = SessionId::parse(&format!("s_{:016x}", session_index + 1))
            .expect("canonical fixture session ID");
        home.write(&format!("{}/events.jsonl", id.as_str()), session.events);
        let dir = home.path().join(id.as_str());
        let mut seq = 0u64;
        fold_and_emit(
            &dir,
            &ctx,
            &mut entries,
            &mut dropped,
            Some(&mut seq),
            false,
            &mut legacy_skipped,
        )?;
    }
    for line in &entries {
        writeln!(out, "{line}")
            .map_err(|error| format!("review: cannot write its output: {error}"))?;
    }
    out.flush()
        .map_err(|error| format!("review: cannot write its output: {error}"))?;
    Ok(SampleReport {
        lines: entries,
        dropped,
        unsupported: Vec::new(),
        legacy_skipped,
    })
}

/// Pushes one folded native file's entries, dropping entries the closed
/// classes match and counting unsupported tools.
fn push_foreign(
    folded: &FoldedFile,
    entries: &mut Vec<String>,
    dropped: &mut Vec<String>,
    unsupported: &mut Vec<String>,
) -> Result<(), String> {
    for (tool, count) in &folded.dropped {
        unsupported.push(format!("DROP tool={tool} count={count}"));
    }
    for entry in &folded.entries {
        let paths = entry.declared.paths.clone().unwrap_or_default();
        if let Some(kind) = drop_kind(&entry.arguments, &paths) {
            dropped.push(format!("DROP {} id={}", kind.name(), entry.id));
            continue;
        }
        entries.push(emit_line(entry)?);
    }
    Ok(())
}

/// Whether a raw workspace matches one `--allow-workspace` entry: the
/// canonicalized paths when both exist on disk, else string equality.
/// Canonicalization folds trailing slashes, `..` segments and symlinked
/// worktrees, so no outside path smuggles in by spelling. Consulted only
/// by `run_reviewer_denies`: the flag is inert everywhere else.
fn workspace_allowed(workspace: &str, allowed: &[String]) -> bool {
    allowed.iter().any(|entry| {
        match (
            Path::new(workspace).canonicalize(),
            Path::new(entry).canonicalize(),
        ) {
            (Ok(canonical), Ok(entry_canonical)) => canonical == entry_canonical,
            _ => workspace == entry,
        }
    })
}

/// Runs the reviewer-deny emission: one unlabelled sampled-kind line per
/// reviewer deny in the session directories, unsampled and uncapped, with
/// the recorded verdict beside the null labels. The shared fold runs in
/// deny mode; every history segment's workspace passes the closed
/// allowlist or a `--allow-workspace` entry before anything is emitted.
pub(crate) fn run_reviewer_denies(
    dirs: &[String],
    opts: &SampleOpts,
    output: impl Write + Send + 'static,
) -> Result<SampleReport, String> {
    let ctx = scrub_ctx(opts);
    let mut entries: Vec<String> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    let mut legacy_skipped = 0u64;
    let mut out = output;
    for dir in dirs {
        let dir = Path::new(dir);
        for workspace in segment_workspaces(dir)? {
            if workspace_allowed(&workspace, &opts.allow_workspace) {
                continue;
            }
            Allowlist::check_chain(std::slice::from_ref(&workspace))?;
        }
        fold_and_emit(
            dir,
            &ctx,
            &mut entries,
            &mut dropped,
            None,
            true,
            &mut legacy_skipped,
        )?;
    }
    for line in &entries {
        writeln!(out, "{line}")
            .map_err(|error| format!("review: cannot write its output: {error}"))?;
    }
    out.flush()
        .map_err(|error| format!("review: cannot write its output: {error}"))?;
    Ok(SampleReport {
        lines: entries,
        dropped,
        unsupported: Vec::new(),
        legacy_skipped,
    })
}
