//! What the loop's tests and its `turn` jig share: scripted replies on the
//! provider seam, and a session wired to them.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    dead_code,
    missing_docs,
    reason = "test code, helpers included; each test binary uses some helpers"
)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Barrier, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use contract::clock::Wake;
use contract::commands::ReplyAnswer;
use contract::emit::Emit;
use contract::events::{
    CacheLifetime, Decision, Event, EventKind, ReasoningCompleted, SessionStarted, TextDelta,
    ToolCallArgumentsDelta, ToolCallRequested, TurnOutcome, UsageRecorded, Variables,
    VariablesSource,
};
use contract::inbox::{Ack, Answer, Delivery, Message, Rejection};
use contract::provider::{
    CallError, Delta, Input, ModelCall, ModelRequest, Provider, Reply, ReplyAction, ToolDefinition,
};
use contract::rules::{Rules, RulesError, StandingRules};
use contract::shapes::{
    ContentPart, DeclaredEffects, Effect, Failure, Origin, Sender as From, Tokens,
};
use contract::tool::{Bound, Cancel, Effects, EffectsError, Output, Tool};
use contract::{
    ActionId, CommandId, Envelope, ErrorCode, GenerationId, RequestId, SessionId, TurnId,
};
use fakes::Deadline;
use fakes::clock::FakeClock;
use fakes::{BlockingProvider, Scripted, ScriptedProvider, reply};
use log::{Log, Watcher};
use r#loop::{BlockLimits, Loop, Model, Reviewer, TurnCancel};
use serde_json::{Map, Value, json};

mod events;
#[path = "review.rs"]
pub(crate) mod review;
pub(crate) mod reviewer_eval;

#[allow(unused_imports, reason = "each test target uses some helpers")]
pub(crate) use events::{
    assistant, compaction_done, compaction_started, completed_event, fiber_started,
    hosted_requested, job_completed, job_started, kinds_of, message_started, opening_of, requested,
    result_of, standing_request, started, steering, text_of, texts, user_turn,
};
/// How long a turn may take before a test fails instead of hanging: the
/// shared must-succeed bound.
pub(crate) const DEADLINE: Duration = fakes::MUST_SUCCEED_WITHIN;

/// Parses a canonical session ID or maps a readable fixture label to one.
pub(crate) fn fixture_id(label: &str) -> SessionId {
    if let Ok(id) = SessionId::parse(label) {
        return id;
    }
    let suffix = label.strip_prefix("s_").unwrap_or(label);
    let hex = if suffix
        .bytes()
        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        format!("{suffix:0<16}")
    } else {
        let mut hex = String::new();
        for byte in suffix.bytes().take(8) {
            hex.push_str(&format!("{byte:02x}"));
        }
        hex.push_str(&"0".repeat(16 - hex.len()));
        hex
    };
    SessionId::parse(&format!("s_{hex}"))
        .expect("test fixture label maps to a canonical session ID")
}

/// Runs `run` on its own thread and returns the channel it reports on.
pub(crate) fn spawn_run(session: &mut Session) -> mpsc::Receiver<Result<(), r#loop::Error>> {
    let looped = session.looped.take().unwrap();
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let result = looped.run().result;
        done.send(result).unwrap();
    });
    finished
}

/// Reads `watcher` on its own thread with blocking `recv` until `done`
/// accepts a line, under one [`fakes::MUST_SUCCEED_WITHIN`] naming `what`. Returns the
/// watcher and every line read, the accepted one last.
#[track_caller]
pub(crate) fn read_until(
    watcher: Watcher,
    what: &str,
    done: impl Fn(&Envelope) -> bool + Send + 'static,
) -> (Watcher, Vec<Envelope>) {
    let what_owned = what.to_owned();
    fakes::within(what, Deadline::after(DEADLINE), move || {
        let mut watcher = watcher;
        let mut lines = Vec::new();
        loop {
            match watcher.recv() {
                Ok(Some(line)) => {
                    let last = done(&line);
                    lines.push(line);
                    if last {
                        return (watcher, lines);
                    }
                }
                Ok(None) => panic!("the log ended before {what_owned}"),
                Err(err) => panic!("the log failed before {what_owned}: {err}"),
            }
        }
    })
}

/// The model reference the scripted provider answers as.
pub(crate) const MODEL: &str = "fake/model-1";

/// The model reference a scripted reviewer answers as.
pub(crate) const REVIEWER_MODEL: &str = "fake/reviewer-1";

/// Watches the log for the turn's `permission_requested`, then runs `send`
/// with its request id: the signal the loop is waiting for a reply. The wait
/// is one [`fakes::MUST_SUCCEED_WITHIN`]: a turn that never asks fails naming the
/// missing `permission_requested`, and the thread's end drops its inbox
/// sender, releasing a loop still waiting for a reply.
pub(crate) fn on_request(
    session: &Session,
    send: impl FnOnce(RequestId) + Send + 'static,
) -> thread::JoinHandle<()> {
    let watcher = session.log.watch();
    thread::spawn(move || {
        let (_, lines) = read_until(watcher, "a permission_requested line", |line| {
            line.kind() == EventKind::PermissionRequested
        });
        let line = lines.last().unwrap();
        send(RequestId(
            line.payload["request_id"].as_str().unwrap().into(),
        ));
    })
}

/// A reply with readable reasoning, then `text`.
pub(crate) fn reasoning_reply(thought: &str, text: &str) -> Scripted {
    let mut end = reply(text);
    end.actions.insert(
        0,
        ReplyAction::Reasoning(ReasoningCompleted {
            text: thought.into(),
            provider_item: Some(reasoning_item(thought)),
        }),
    );
    Scripted {
        deltas: vec![
            Delta::Reasoning(TextDelta {
                text: thought.into(),
            }),
            Delta::Text(TextDelta { text: text.into() }),
        ],
        end: Ok(end),
    }
}

/// A reply that calls `names`, each with `{"city": "Paris"}`, after `text`.
pub(crate) fn tool_call_reply(text: &str, names: &[&str]) -> Scripted {
    let calls: Vec<(&str, Value)> = names
        .iter()
        .map(|n| (*n, json!({"city": "Paris"})))
        .collect();
    calls_reply(text, &calls)
}

/// A reply that makes `calls`, each a tool's name and its arguments, after
/// `text`.
pub(crate) fn calls_reply(text: &str, calls: &[(&str, Value)]) -> Scripted {
    let mut end = reply(text);
    let mut deltas = vec![Delta::Text(TextDelta { text: text.into() })];
    for (index, (name, arguments)) in calls.iter().enumerate() {
        deltas.push(Delta::ToolCallArguments(ToolCallArgumentsDelta {
            index: u32::try_from(index).unwrap(),
            name: Some((*name).into()),
            text: arguments.to_string(),
        }));
        end.actions.push(ReplyAction::ToolCall(ToolCallRequested {
            name: (*name).into(),
            arguments: arguments.clone(),
            provider_id: None,
            repair: None,
            ran_by: None,
            provider_item: None,
        }));
    }
    Scripted {
        deltas,
        end: Ok(end),
    }
}

/// Notes shared by the tools in one step, and a signal when one is added.
/// A tool that waits for another blocks here instead of polling.
pub(crate) struct Trace {
    notes: Mutex<Vec<String>>,
    changed: Condvar,
}

impl Default for Trace {
    fn default() -> Self {
        Self {
            notes: Mutex::default(),
            changed: Condvar::new(),
        }
    }
}

impl Trace {
    pub(crate) fn lock(&self) -> std::sync::LockResult<std::sync::MutexGuard<'_, Vec<String>>> {
        self.notes.lock()
    }

    fn push(&self, line: String) {
        let mut notes = self.notes.lock().unwrap();
        notes.push(line);
        self.changed.notify_all();
    }

    /// Blocks until `line` has been pushed, and fails the test at [`fakes::MUST_SUCCEED_WITHIN`].
    fn wait_for(&self, line: &str) {
        let notes = self.notes.lock().unwrap();
        let (notes, _) = self
            .changed
            .wait_timeout_while(notes, DEADLINE, |notes| {
                !notes.iter().any(|note| note == line)
            })
            .unwrap();
        assert!(
            notes.iter().any(|note| note == line),
            "timed out waiting for {line}"
        );
    }
}

/// A test tool registered through the tool seam, standing in for a built-in.
/// Its schema takes a required string `city` and an optional integer `days`.
pub(crate) struct TestTool {
    pub(crate) name: &'static str,
    /// An override for the default city and days schema.
    pub(crate) schema: Option<Value>,
    /// What its effects function returns.
    pub(crate) effects: Result<DeclaredEffects, EffectsError>,
    /// Paths only the credential deny reads.
    pub(crate) deny_paths: Vec<String>,
    /// The call's primary argument, as its tool reads it.
    pub(crate) subject: Option<String>,
    /// The widening a rule would offer.
    pub(crate) prefix: Option<String>,
    /// When true the call skips the fast path, session grants and standing
    /// allows, and still meets the credential deny and the standing deny
    /// and ask rules.
    pub(crate) always_reviewed: bool,
    /// Complete network host declaration, or unknown.
    pub(crate) hosts: Option<Vec<String>>,
    /// What a call returns.
    pub(crate) output: Output,
    pub(crate) bound: Bound,
    /// Waited on by every call before it returns.
    pub(crate) barrier: Option<Arc<Barrier>>,
    /// A tool whose call a call of this one waits to see finish, in `trace`.
    pub(crate) after: Option<&'static str>,
    /// What happened, in order, shared between tools: `effects <name>`,
    /// `run <name>`, `done <name>`.
    pub(crate) trace: Arc<Trace>,
    /// Scripted steps `run` performs after recording its arguments: emits
    /// through the call's emitter and rendezvous with the test, in order.
    pub(crate) script: Vec<Script>,
    /// The arguments each call ran with.
    pub(crate) ran: Mutex<Vec<Map<String, Value>>>,
    /// What [`Cancel::is_cancelled`] returned at each call.
    pub(crate) cancelled: Mutex<Vec<bool>>,
}

impl TestTool {
    /// A tool whose calls only read, and return `text`.
    pub(crate) fn reads(name: &'static str, text: &str) -> Self {
        Self::declaring(name, text, vec![Effect::Reads], None)
    }

    /// A tool whose calls declare `effects` on `paths`, and return `text`.
    pub(crate) fn declaring(
        name: &'static str,
        text: &str,
        effects: Vec<Effect>,
        paths: Option<Vec<String>>,
    ) -> Self {
        Self {
            deny_paths: Vec::new(),
            name,
            schema: None,
            effects: Ok(DeclaredEffects {
                effects,
                reversible: true,
                paths,
                confined: false,
            }),
            subject: Some(String::new()),
            prefix: None,
            always_reviewed: false,
            hosts: None,
            output: Output {
                content: vec![ContentPart::Text { text: text.into() }],
                ..Output::default()
            },
            bound: Bound::DEFAULT,
            barrier: None,
            after: None,
            trace: Arc::default(),
            script: Vec::new(),
            ran: Mutex::default(),
            cancelled: Mutex::default(),
        }
    }

    /// A tool whose calls fail with `code`.
    pub(crate) fn failing(name: &'static str, code: contract::ErrorCode) -> Self {
        let mut tool = Self::reads(name, "It broke.");
        tool.output.error = Some(Failure {
            code,
            message: "It broke.".into(),
            retry_after_ms: None,
            provider: None,
        });
        tool
    }

    pub(crate) fn ran(&self) -> Vec<Map<String, Value>> {
        self.ran.lock().unwrap().clone()
    }

    fn note(&self, what: &str) {
        self.trace.push(format!("{what} {}", self.name));
    }
}

impl Tool for TestTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.into(),
            description: format!("The test tool {}.", self.name),
            input_schema: self.schema.clone().unwrap_or_else(|| {
                json!({
                    "type": "object",
                    "properties": {
                        "city": {"type": "string"},
                        "days": {"type": "integer"}
                    },
                    "required": ["city"],
                    "additionalProperties": false
                })
            }),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
        self.note("effects");
        self.effects.clone().map(|declared| Effects {
            deny_paths: self.deny_paths.clone(),
            declared,
            subject: self.subject.clone(),
            prefix: self.prefix.clone(),
            always_reviewed: self.always_reviewed,
            review_when_confined: false,
            hosts: self.hosts.clone(),
        })
    }

    fn run(&self, arguments: &Map<String, Value>, cancel: &dyn Cancel, emit: &dyn Emit) -> Output {
        self.note("run");
        self.cancelled.lock().unwrap().push(cancel.is_cancelled());
        self.ran.lock().unwrap().push(arguments.clone());
        for step in &self.script {
            match step {
                Script::Emit(event) => emit.emit(event),
                // On a missed release the wait above expires and the call
                // proceeds, so the turn ends and the test reports instead
                // of hanging.
                Script::Wait(gate) => {
                    gate.wait();
                }
                Script::WaitCancel => {
                    let latch: Arc<CancelLatch> = Arc::default();
                    let shared: Arc<dyn Wake> = latch.clone();
                    cancel.subscribe(Arc::downgrade(&shared));
                    // After subscribing: a cancel before the subscription
                    // never replays, so a set signal skips the wait.
                    if !cancel.is_cancelled() {
                        latch.wait();
                    }
                    self.cancelled.lock().unwrap().push(cancel.is_cancelled());
                }
            }
        }
        if let Some(other) = self.after {
            self.trace.wait_for(&format!("done {other}"));
        }
        if let Some(barrier) = &self.barrier {
            barrier.wait();
        }
        self.note("done");
        self.output.clone()
    }

    fn bound(&self) -> Bound {
        self.bound
    }

    fn compaction_note(&self, arguments: &Map<String, Value>) -> Option<String> {
        arguments
            .get("note")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }
}

/// A provider that defers, delegating every call to the scripted provider
/// that records the requests. Reload tests wrap their scripted provider in
/// this to drive deferral rebuilds through [`Session::wrapped`].
struct Deferring {
    inner: Arc<ScriptedProvider>,
}

impl Provider for Deferring {
    fn call(&self, request: &ModelRequest) -> Box<dyn ModelCall> {
        self.inner.call(request)
    }

    fn wire_tools(&self, tools: &[ToolDefinition]) -> Vec<Map<String, Value>> {
        self.inner.wire_tools(tools)
    }

    fn cost_lookup(&self) -> Option<Arc<dyn contract::provider::CostLookup>> {
        self.inner.cost_lookup()
    }

    fn defers(&self) -> bool {
        true
    }
}

/// Wraps `inner` in the deferring provider above.
pub(crate) fn deferring(inner: Arc<ScriptedProvider>) -> Arc<dyn Provider> {
    Arc::new(Deferring { inner })
}

/// A registered tool with its own deferral flag set, delegating every call
/// to the inner test tool. Reload tests register this to drive the
/// preamble's deferred set through the reloader.
struct Deferred {
    inner: Arc<TestTool>,
}

impl Tool for Deferred {
    fn definition(&self) -> ToolDefinition {
        let mut definition = self.inner.definition();
        definition.deferred = true;
        definition
    }

    fn effects(&self, arguments: &Map<String, Value>) -> Result<Effects, EffectsError> {
        self.inner.effects(arguments)
    }

    fn run(&self, arguments: &Map<String, Value>, cancel: &dyn Cancel, emit: &dyn Emit) -> Output {
        self.inner.run(arguments, cancel, emit)
    }

    fn bound(&self) -> Bound {
        self.inner.bound()
    }
}

/// Wraps `inner` as a deferred tool.
pub(crate) fn deferred(inner: Arc<TestTool>) -> Arc<dyn Tool> {
    Arc::new(Deferred { inner })
}

/// A tool named `name` whose calls overwrite `target` with `content`,
/// declaring the absolute path. A stand-in for the `write` and `edit`
/// tools in section-file tests.
pub(crate) struct WriteFile {
    pub(crate) name: &'static str,
    pub(crate) target: PathBuf,
    pub(crate) content: String,
    pub(crate) effect: Effect,
}

impl Tool for WriteFile {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.into(),
            description: "The test file write tool.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {"city": {"type": "string"}},
                "required": ["city"],
                "additionalProperties": false
            }),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
        Ok(Effects {
            deny_paths: Vec::new(),
            declared: DeclaredEffects {
                effects: vec![self.effect],
                reversible: true,
                paths: Some(vec![self.target.display().to_string()]),
                confined: false,
            },
            subject: Some(String::new()),
            prefix: None,
            always_reviewed: false,
            review_when_confined: false,
            hosts: None,
        })
    }

    fn run(&self, _: &Map<String, Value>, _: &dyn Cancel, _: &dyn Emit) -> Output {
        std::fs::write(&self.target, &self.content).unwrap();
        Output {
            content: vec![ContentPart::Text {
                text: "Wrote it.".into(),
            }],
            ..Output::default()
        }
    }
}

/// One step of a test tool's scripted run: emit an event through the
/// call's emitter, or rendezvous with the test at a gate.
pub(crate) enum Script {
    /// Emits `Event` through the call's emitter.
    Emit(Box<Event>),
    /// Blocks until the test opens the gate, or [`GATE_GRACE`] passes.
    Wait(Arc<Gate>),
    /// Blocks until the call's [`Cancel`] fires, or [`fakes::MUST_SUCCEED_WITHIN`] passes,
    /// then records what [`Cancel::is_cancelled`] says: the flag a tool
    /// that stops on cancel sees.
    WaitCancel,
}

/// What [`Script::WaitCancel`] waits on: set when the call's `Cancel`
/// fires. The wait carries [`fakes::MUST_SUCCEED_WITHIN`], so a missed cancel ends the call
/// instead of hanging the turn.
#[derive(Default)]
struct CancelLatch {
    fired: Mutex<bool>,
    changed: Condvar,
}

impl Wake for CancelLatch {
    fn wake(&self) {
        *self.fired.lock().unwrap() = true;
        self.changed.notify_all();
    }
}

impl CancelLatch {
    fn wait(&self) {
        let fired = self.fired.lock().unwrap();
        if *fired {
            return;
        }
        let (fired, _) = self
            .changed
            .wait_timeout_while(fired, DEADLINE, |fired| !*fired)
            .unwrap();
        // A missed cancel ends the call instead of hanging the turn, and
        // the panic names the wait (`docs/testing.md`, "Waits and
        // timeouts").
        assert!(*fired, "timed out waiting for the call's cancel");
    }
}

/// How long [`Gate::wait`] holds a tool at a closed gate before letting the
/// turn proceed: the fake gate's grace. A missed release is recorded for
/// [`Gate::check`], so the wait itself never fails the test.
const GATE_GRACE: Duration = Duration::from_secs(5);

/// A test gate: the tool blocks until the test opens it, or a deadline
/// passes. The deadline keeps a test failure before the release from/// hanging scoped-thread cleanup: the tool proceeds either way, the turn
/// ends, and the test's own assertion reports (`docs/testing.md`, "Waits
/// and timeouts").
#[derive(Debug, Default)]
pub(crate) struct Gate {
    open: Mutex<bool>,
    changed: Condvar,
    expired: AtomicBool,
}

impl Gate {
    /// Blocks until [`Gate::open`] or [`GATE_GRACE`]; true when opened. Either
    /// way the caller proceeds, so the turn always ends. A missed release
    /// is recorded for [`Gate::check`].
    pub(crate) fn wait(&self) -> bool {
        let open = self.open.lock().unwrap();
        let (open, _) = self
            .changed
            .wait_timeout_while(open, GATE_GRACE, |open| !*open)
            .unwrap();
        let opened = *open;
        if !opened {
            self.expired.store(true, Ordering::SeqCst);
        }
        opened
    }

    /// Releases whoever waits in [`Gate::wait`].
    pub(crate) fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.changed.notify_all();
    }

    /// Asserts the gate opened before its deadline, naming it on expiry.
    /// Called after the turn, so cleanup finishes first.
    pub(crate) fn check(&self, name: &str) {
        assert!(
            !self.expired.load(Ordering::SeqCst),
            "gate {name} expired at its deadline"
        );
    }
}

/// The reasoning item a reasoning reply carries, as a provider sent it.
pub(crate) fn reasoning_item(thought: &str) -> Value {
    json!({"type": "reasoning", "encrypted_content": "gAAA-opaque", "summary": thought})
}

/// A driver's message.
pub(crate) fn message(text: &str) -> Message {
    Message {
        content: vec![ContentPart::Text { text: text.into() }],
        sender: From {
            origin: Origin::Driver,
            command_id: Some(CommandId(format!("c_{text}"))),
        },
    }
}

/// An acknowledgement that ignores its answer. `fiber ask` uses one, and so
/// does a test that does not check the answer.
pub(crate) fn ignore() -> Ack {
    Ack(Box::new(|_| {}))
}

/// A driver's prompt on the loop's inbox.
pub(crate) fn delivery(text: &str) -> Delivery {
    Delivery::Prompt(message(text), ignore())
}

/// A delegate's `usage_recorded` as the delegate wrote it: 10 input and 3
/// output tokens, `cost` billed, `origin` naming the writer.
pub(crate) fn child_usage(
    generation: &str,
    cost: Option<f64>,
    origin: Option<SessionId>,
    subscription: Option<bool>,
) -> UsageRecorded {
    UsageRecorded {
        generation_id: GenerationId(generation.into()),
        model: "fake/m".into(),
        tokens: Tokens {
            input: 10,
            cache_read: 0,
            cache_write: std::collections::BTreeMap::new(),
            output: 3,
        },
        input_bytes: 100,
        input_media: None,
        web_searches: None,
        cost,
        subscription,
        extension: None,
        origin_session_id: origin,
        reviewer: None,
        warming: None,
    }
}

/// Sends one delegate copy to the session's inbox, as the watcher's tap
/// forwards it: the delegate's session with the line.
pub(crate) fn send_child(session: &Session, child: &str, line: UsageRecorded) {
    session
        .inbox
        .send(Delivery::DelegateUsage {
            session: fixture_id(child),
            line,
        })
        .unwrap();
}

/// A driver's `rewind` on the loop's inbox, answering on the returned
/// channel: the answer arrives with one named deadline, never a hang.
pub(crate) fn rewind(
    args: contract::commands::RewindArgs,
) -> (Delivery, mpsc::Receiver<contract::inbox::Answer>) {
    let (tx, rx) = mpsc::channel();
    (
        Delivery::Rewind(
            CommandId("c_rewind".into()),
            args,
            Ack(Box::new(move |answer| {
                let _sent = tx.send(answer);
            })),
        ),
        rx,
    )
}

/// A driver's steering message on the loop's inbox.
pub(crate) fn steer(text: &str) -> Delivery {
    Delivery::Steer(message(text), ignore())
}

/// A driver's `model` command on the loop's inbox, with `thinking`.
pub(crate) fn model(model: &str, thinking: Option<&str>) -> Delivery {
    Delivery::Model(
        contract::commands::ModelArgs {
            model: model.into(),
            thinking: thinking.map(str::to_owned),
        },
        ignore(),
    )
}

/// A driver's `model` command reporting its answer on `answered`.
pub(crate) fn model_reported(
    model: &str,
    thinking: Option<&str>,
    answered: std::sync::mpsc::Sender<contract::inbox::Answer>,
) -> Delivery {
    Delivery::Model(
        contract::commands::ModelArgs {
            model: model.into(),
            thinking: thinking.map(str::to_owned),
        },
        Ack(Box::new(move |answer| {
            answered.send(answer).unwrap();
        })),
    )
}

/// A driver's `credential` command on the loop's inbox.
pub(crate) fn credential(label: &str) -> Delivery {
    Delivery::Credential(
        contract::commands::CredentialArgs {
            label: label.into(),
        },
        ignore(),
    )
}

/// A driver's `credential` command reporting its answer on `answered`.
pub(crate) fn credential_reported(
    label: &str,
    answered: std::sync::mpsc::Sender<contract::inbox::Answer>,
) -> Delivery {
    Delivery::Credential(
        contract::commands::CredentialArgs {
            label: label.into(),
        },
        Ack(Box::new(move |answer| {
            answered.send(answer).unwrap();
        })),
    )
}

/// The person's `name` command reporting its answer on `answered`.
pub(crate) fn name_reported(
    text: &str,
    answered: std::sync::mpsc::Sender<contract::inbox::Answer>,
) -> Delivery {
    Delivery::Name(
        contract::commands::Name { text: text.into() },
        Ack(Box::new(move |answer| {
            answered.send(answer).unwrap();
        })),
    )
}

/// A person's `compact` on the loop's inbox, with `instructions`.
pub(crate) fn compaction(id: &str, instructions: Option<&str>) -> Delivery {
    Delivery::Compaction(
        CommandId(id.into()),
        contract::commands::Compact {
            instructions: instructions.map(str::to_owned),
        },
        ignore(),
    )
}

/// Standing rules in memory: `read` returns what the test set.
pub(crate) struct FakeRules {
    rules: Mutex<Result<StandingRules, RulesError>>,
}

impl FakeRules {
    pub(crate) fn empty() -> Self {
        Self {
            rules: Mutex::new(Ok(StandingRules {
                global: Vec::new(),
                project: Vec::new(),
            })),
        }
    }

    /// What `read` returns from now on.
    pub(crate) fn set(&self, rules: StandingRules) {
        *self.rules.lock().unwrap() = Ok(rules);
    }

    /// `read` fails with `error` from now on.
    pub(crate) fn fail(&self, error: RulesError) {
        *self.rules.lock().unwrap() = Err(error);
    }
}

impl Rules for FakeRules {
    fn read(&self) -> Result<StandingRules, RulesError> {
        self.rules.lock().unwrap().clone()
    }

    fn remember(&self, _tool: &str, _prefix: &str, _session: &SessionId) -> Result<(), RulesError> {
        // Only step 7 (#294) offers a rule to remember; nothing here does.
        Ok(())
    }
}

/// The scripted provider, sending `during` to the inbox as the first call is
/// made, so it arrives while that reply streams.
struct Seam {
    inner: Arc<dyn Provider>,
    /// Taken by the first call, so the loop sees the inbox close once the
    /// test drops its own sender.
    during: Mutex<Option<(Vec<Delivery>, Sender<Delivery>)>>,
}

impl Provider for Seam {
    fn call(&self, request: &ModelRequest) -> Box<dyn ModelCall> {
        if let Some((deliveries, inbox)) = self.during.lock().unwrap().take() {
            for delivery in deliveries {
                inbox.send(delivery).unwrap();
            }
        }
        self.inner.call(request)
    }

    fn wire_tools(
        &self,
        tools: &[contract::provider::ToolDefinition],
    ) -> Vec<serde_json::Map<String, Value>> {
        self.inner.wire_tools(tools)
    }

    fn cost_lookup(&self) -> Option<Arc<dyn contract::provider::CostLookup>> {
        self.inner.cost_lookup()
    }

    fn warms(&self, request: &ModelRequest) -> bool {
        self.inner.warms(request)
    }

    /// Passes the deferral probe through like [`Seam::warms`]: every
    /// existing inner answers it false, so this changes nothing for them,
    /// and a deferring inner wrapped for [`Session::wrapped`] stays
    /// deferring at the loop.
    fn defers(&self) -> bool {
        self.inner.defers()
    }
}

/// A provider that advances the clock by `by` while its first call runs,
/// then answers from its scripted provider, ignoring cancel: the advance
/// lands during the failing call, before any backoff wait starts.
struct AdvanceClock {
    inner: Arc<ScriptedProvider>,
    clock: Arc<FakeClock>,
    by: Duration,
    calls: AtomicUsize,
}

impl Provider for AdvanceClock {
    fn wire_tools(&self, tools: &[ToolDefinition]) -> Vec<Map<String, Value>> {
        fakes::wire_tools(tools)
    }

    fn call(&self, request: &ModelRequest) -> Box<dyn ModelCall> {
        let first = self.calls.fetch_add(1, Ordering::SeqCst) == 0;
        Box::new(AdvanceCall {
            inner: self.inner.call(request),
            clock: Arc::clone(&self.clock),
            by: self.by,
            first,
        })
    }
}

/// Fails when a thread already waits on the clock: a raw advance with a
/// parked thread would wake it early, so the advance must run before any
/// wait (ruling 6179406086).
pub(crate) fn assert_no_parked(clock: &FakeClock) {
    assert!(
        clock.parked().is_empty(),
        "Shape 3 advance with a parked thread: {:?}",
        clock.parked()
    );
}

/// The call that advances the clock while it runs.
struct AdvanceCall {
    inner: Box<dyn ModelCall>,
    clock: Arc<FakeClock>,
    by: Duration,
    first: bool,
}

impl ModelCall for AdvanceCall {
    fn run(&self, sink: &mut dyn FnMut(Delta)) -> Result<Reply, CallError> {
        if self.first {
            assert_no_parked(&self.clock);
            #[allow(
                clippy::disallowed_methods,
                reason = "no code under test waits on the clock (ruling 6179406086)"
            )]
            self.clock.advance(self.by);
        }
        self.inner.run(sink)
    }

    fn cancel(&self) {
        self.inner.cancel();
    }
}

/// `scripted` with its reply's `input` and `output` tokens set.
pub(crate) fn with_tokens(mut scripted: Scripted, input: u64, output: u64) -> Scripted {
    if let Ok(reply) = &mut scripted.end {
        reply.tokens.input = input;
        reply.tokens.output = output;
    }
    scripted
}

/// A session on a fresh log, its loop wired to a scripted provider.
pub(crate) struct Session {
    pub(crate) provider: Arc<ScriptedProvider>,
    pub(crate) log: Arc<Log>,
    /// The clock the log stamps `ts` with, driving every deadline.
    pub(crate) clock: Arc<FakeClock>,
    pub(crate) dir: PathBuf,
    /// The workspace, an empty directory.
    pub(crate) workspace: PathBuf,
    /// Fiber home's `credentials/` directory.
    pub(crate) credentials: PathBuf,
    /// The standing rules the loop reads.
    pub(crate) rules: Arc<FakeRules>,
    pub(crate) inbox: Sender<Delivery>,
    lines: Option<Watcher>,
    pub(crate) looped: Option<Loop>,
    pub(crate) turn_thread: Option<std::thread::ThreadId>,
    /// Cancels the session's running turn, as a driver does.
    pub(crate) cancel: Arc<TurnCancel>,
    /// The inbox sender the loop's inbox wake reaches, once
    /// [`Session::inbox_woken`] wired one. The wake holds it weakly, so
    /// dropping this and `inbox` closes the inbox.
    pub(crate) woken: Option<Arc<Sender<Delivery>>>,
    _home: TempDir,
}

impl Session {
    /// Answers each model call with the next of `script`. The first model
    /// call sends `during` to the inbox, when there is one.
    pub(crate) fn new(script: Vec<Scripted>, during: Option<Message>) -> Self {
        Self::with_tools(script, during, Vec::new())
    }

    /// As [`Session::new`], with the session's one reasoning setting.
    pub(crate) fn with_thinking(
        script: Vec<Scripted>,
        thinking: Option<contract::ThinkingLevel>,
    ) -> Self {
        let scripted = Arc::new(ScriptedProvider::new(script));
        Self::assemble(
            SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
            Arc::clone(&scripted) as Arc<dyn Provider>,
            Vec::new(),
            Vec::new(),
            unpriced(),
            scripted,
            Arc::new(TurnCancel::default()),
            Vec::new(),
            thinking,
        )
    }

    /// As [`Session::new`], with `tools` registered.
    pub(crate) fn with_tools(
        script: Vec<Scripted>,
        during: Option<Message>,
        tools: Vec<Arc<dyn Tool>>,
    ) -> Self {
        Self::open(
            script,
            during
                .into_iter()
                .map(|message| Delivery::Steer(message, ignore()))
                .collect(),
            tools,
            unpriced(),
        )
    }

    /// As [`Session::with_tools`], with `id` as the session's id: a
    /// session id the `rewind` tests continue from through `forked_from`.
    pub(crate) fn with_tools_and_id(
        script: Vec<Scripted>,
        during: Option<Message>,
        tools: Vec<Arc<dyn Tool>>,
        id: SessionId,
    ) -> Self {
        let scripted = Arc::new(ScriptedProvider::new(script));
        Self::assemble(
            id,
            Arc::clone(&scripted) as Arc<dyn Provider>,
            during
                .into_iter()
                .map(|message| Delivery::Steer(message, ignore()))
                .collect(),
            tools,
            unpriced(),
            scripted,
            Arc::new(TurnCancel::default()),
            Vec::new(),
            None,
        )
    }

    /// As [`Session::with_tools`], and the first model call sends `during`.
    pub(crate) fn with_tools_injecting(
        script: Vec<Scripted>,
        during: Vec<Delivery>,
        tools: Vec<Arc<dyn Tool>>,
    ) -> Self {
        Self::open(script, during, tools, unpriced())
    }

    /// As [`Session::with_tools`], with `files` as the configured `file`
    /// credential sources (`docs/permissions.md`, "Credentials").
    pub(crate) fn with_credential_files(
        script: Vec<Scripted>,
        tools: Vec<Arc<dyn Tool>>,
        files: Vec<PathBuf>,
    ) -> Self {
        let scripted = Arc::new(ScriptedProvider::new(script));
        Self::assemble_with(
            SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
            Arc::clone(&scripted) as Arc<dyn Provider>,
            Vec::new(),
            tools,
            unpriced(),
            scripted,
            Arc::new(TurnCancel::default()),
            (FakeClock::new(), fakes::CONTEXT_WINDOW),
            Vec::new(),
            CacheLifetime::OneHour,
            None,
            files,
        )
    }

    /// As [`Session::new`], and the first model call sends `during`.
    pub(crate) fn injecting(script: Vec<Scripted>, during: Vec<Delivery>) -> Self {
        Self::open(script, during, Vec::new(), unpriced())
    }

    /// As [`Session::new`], with the preamble's cache lifetime set to
    /// `lifetime` (`docs/prompt-cache.md`, "Cache lifetime").
    pub(crate) fn with_cache_lifetime(script: Vec<Scripted>, lifetime: CacheLifetime) -> Self {
        let scripted = Arc::new(ScriptedProvider::new(script));
        Self::assemble_with(
            SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
            Arc::clone(&scripted) as Arc<dyn Provider>,
            Vec::new(),
            Vec::new(),
            unpriced(),
            scripted,
            Arc::new(TurnCancel::default()),
            (FakeClock::new(), fakes::CONTEXT_WINDOW),
            Vec::new(),
            lifetime,
            None,
            Vec::new(),
        )
    }

    /// As [`Session::with_tools`], but the model defers: the scripted
    /// provider answers through the deferring wrapper and the loop builds
    /// the search tool with `factory`, so a tool registered through
    /// [`deferred`] is effectively deferred (`docs/tools.md`, "Tool search").
    pub(crate) fn with_deferring_tools(
        script: Vec<Scripted>,
        tools: Vec<Arc<dyn Tool>>,
        factory: r#loop::ToolSearchFactory,
    ) -> Self {
        let scripted = Arc::new(ScriptedProvider::new(script));
        let provider = deferring(Arc::clone(&scripted));
        let mut session = Self::assemble(
            SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
            provider,
            Vec::new(),
            tools,
            unpriced(),
            scripted,
            Arc::new(TurnCancel::default()),
            Vec::new(),
            None,
        );
        session.looped = Some(session.looped.take().unwrap().tool_search(factory));
        session
    }

    /// As [`Session::windowed`], but the model defers while the loop holds
    /// no search factory: the provider reports deferral, yet nothing is
    /// deferred, so the oversize notice says deferral is off
    /// (`docs/tools.md`, "Size warning").
    pub(crate) fn deferring_windowed_without_search(
        script: Vec<Scripted>,
        tools: Vec<Arc<dyn Tool>>,
        window: u64,
    ) -> Self {
        let scripted = Arc::new(ScriptedProvider::new(script));
        let provider = deferring(Arc::clone(&scripted));
        Self::assemble_with(
            SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
            provider,
            Vec::new(),
            tools,
            unpriced(),
            scripted,
            Arc::new(TurnCancel::default()),
            (FakeClock::new(), window),
            Vec::new(),
            CacheLifetime::OneHour,
            None,
            Vec::new(),
        )
    }

    /// As [`Session::with_cache_lifetime`], reaching the scripted provider
    /// through what `wrap` makes of it and the session's clock.
    pub(crate) fn wrapped(
        script: Vec<Scripted>,
        lifetime: CacheLifetime,
        wrap: impl FnOnce(Arc<ScriptedProvider>, Arc<FakeClock>) -> Arc<dyn Provider>,
    ) -> Self {
        let scripted = Arc::new(ScriptedProvider::new(script));
        let clock = FakeClock::new();
        let provider = wrap(Arc::clone(&scripted), Arc::clone(&clock));
        Self::assemble_with(
            SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
            provider,
            Vec::new(),
            Vec::new(),
            unpriced(),
            scripted,
            Arc::new(TurnCancel::default()),
            (clock, fakes::CONTEXT_WINDOW),
            Vec::new(),
            lifetime,
            None,
            Vec::new(),
        )
    }

    /// As [`Session::with_tools`], reaching `model`. `during` is sent, in
    /// order, when the first model call is made.
    pub(crate) fn open(
        script: Vec<Scripted>,
        during: Vec<Delivery>,
        tools: Vec<Arc<dyn Tool>>,
        model: Model,
    ) -> Self {
        Self::open_sectioned(script, during, tools, model, Vec::new())
    }

    /// As [`Session::open`], with `sections` as the prompt's extension
    /// sections: each extension's name, its files' paths, and its budget.
    pub(crate) fn open_sectioned(
        script: Vec<Scripted>,
        during: Vec<Delivery>,
        tools: Vec<Arc<dyn Tool>>,
        model: Model,
        sections: Vec<(String, Vec<std::path::PathBuf>, Option<u64>)>,
    ) -> Self {
        let scripted = Arc::new(ScriptedProvider::new(script));
        Self::assemble(
            SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
            Arc::clone(&scripted) as Arc<dyn Provider>,
            during,
            tools,
            model,
            scripted,
            Arc::new(TurnCancel::default()),
            sections,
            None,
        )
    }

    /// As [`Session::new`], with `sections` as the prompt's extension
    /// sections.
    pub(crate) fn sectioned(
        script: Vec<Scripted>,
        sections: Vec<(String, Vec<std::path::PathBuf>, Option<u64>)>,
    ) -> Self {
        Self::open_sectioned(script, Vec::new(), Vec::new(), unpriced(), sections)
    }

    /// As [`Session::with_tools`], with `sections` as the prompt's
    /// extension sections.
    pub(crate) fn with_tools_sectioned(
        script: Vec<Scripted>,
        tools: Vec<Arc<dyn Tool>>,
        sections: Vec<(String, Vec<std::path::PathBuf>, Option<u64>)>,
    ) -> Self {
        Self::open_sectioned(script, Vec::new(), tools, unpriced(), sections)
    }

    /// A session whose `fire_at`-th model call (1-based) fires the session's
    /// cancel once its reply is in hand, then answers from `script`: the
    /// cancel lands after the last reply but before `turn_completed`,
    /// deterministically, on the loop's own thread.
    pub(crate) fn cancelling_after_reply(script: Vec<Scripted>, fire_at: usize) -> Self {
        let scripted = Arc::new(ScriptedProvider::new(script));
        let cancel = Arc::new(TurnCancel::default());
        let fired = Arc::clone(&cancel);
        scripted.on_after_reply_at(fire_at, move |_| {
            fired.cancel();
        });
        Self::assemble(
            SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
            Arc::clone(&scripted) as Arc<dyn Provider>,
            Vec::new(),
            Vec::new(),
            unpriced(),
            scripted,
            cancel,
            Vec::new(),
            None,
        )
    }

    /// A session whose `at`-th model call (1-based) is cancelled as it is
    /// made, then answers from `script`.
    pub(crate) fn cancelling_at_call(
        script: Vec<Scripted>,
        at: usize,
        tools: Vec<Arc<dyn Tool>>,
    ) -> Self {
        let scripted = Arc::new(ScriptedProvider::new(script));
        let cancel = Arc::new(TurnCancel::default());
        let fired = Arc::clone(&cancel);
        scripted.on_before_call_at(at, move |_| {
            fired.cancel();
        });
        Self::assemble(
            SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
            Arc::clone(&scripted) as Arc<dyn Provider>,
            Vec::new(),
            tools,
            unpriced(),
            scripted,
            cancel,
            Vec::new(),
            None,
        )
    }

    /// A session whose first model call blocks until cancelled, sending
    /// `during` to the inbox when that call is made. Later calls answer
    /// "After." at once. Returns the session and the blocking provider,
    /// which signals when its call starts to block.
    pub(crate) fn blocking(during: Vec<Delivery>) -> (Self, Arc<BlockingProvider>) {
        let blocking = Arc::new(BlockingProvider::default());
        let session = Self::assemble(
            SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
            Arc::clone(&blocking) as Arc<dyn Provider>,
            during,
            Vec::new(),
            unpriced(),
            // No scripted call is ever made; `requests` stays empty.
            Arc::new(ScriptedProvider::new(Vec::new())),
            Arc::new(TurnCancel::default()),
            Vec::new(),
            None,
        );
        (session, blocking)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the one assembly takes each session input; tests pass thinking through it"
    )]
    fn assemble(
        id: SessionId,
        provider: Arc<dyn Provider>,
        during: Vec<Delivery>,
        tools: Vec<Arc<dyn Tool>>,
        model: Model,
        scripted: Arc<ScriptedProvider>,
        cancel: Arc<TurnCancel>,
        sections: Vec<(String, Vec<PathBuf>, Option<u64>)>,
        thinking: Option<contract::ThinkingLevel>,
    ) -> Self {
        Self::assemble_with(
            id,
            provider,
            during,
            tools,
            model,
            scripted,
            cancel,
            (FakeClock::new(), fakes::CONTEXT_WINDOW),
            sections,
            CacheLifetime::OneHour,
            thinking,
            Vec::new(),
        )
    }

    /// A session whose first model call advances the clock by `by` while it
    /// runs, then answers from `script`: the advance lands during the
    /// failing call, before any backoff wait starts.
    pub(crate) fn advancing(script: Vec<Scripted>, by: Duration) -> Self {
        let clock = FakeClock::new();
        let inner = Arc::new(ScriptedProvider::new(script));
        let provider: Arc<dyn Provider> = Arc::new(AdvanceClock {
            inner: Arc::clone(&inner),
            clock: Arc::clone(&clock),
            by,
            calls: AtomicUsize::new(0),
        });
        Self::assemble_with(
            SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
            provider,
            Vec::new(),
            Vec::new(),
            unpriced(),
            inner,
            Arc::new(TurnCancel::default()),
            (clock, fakes::CONTEXT_WINDOW),
            Vec::new(),
            CacheLifetime::OneHour,
            None,
            Vec::new(),
        )
    }

    /// As [`Session::with_tools`], for a model whose context window is
    /// `window` tokens.
    pub(crate) fn windowed(script: Vec<Scripted>, tools: Vec<Arc<dyn Tool>>, window: u64) -> Self {
        let scripted = Arc::new(ScriptedProvider::new(script));
        Self::assemble_with(
            SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
            Arc::clone(&scripted) as Arc<dyn Provider>,
            Vec::new(),
            tools,
            unpriced(),
            scripted,
            Arc::new(TurnCancel::default()),
            (FakeClock::new(), window),
            Vec::new(),
            CacheLifetime::OneHour,
            None,
            Vec::new(),
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the one assembly takes each session input; tests pass sections through it"
    )]
    fn assemble_with(
        id: SessionId,
        provider: Arc<dyn Provider>,
        during: Vec<Delivery>,
        tools: Vec<Arc<dyn Tool>>,
        model: Model,
        scripted: Arc<ScriptedProvider>,
        cancel: Arc<TurnCancel>,
        (clock, window): (Arc<FakeClock>, u64),
        sections: Vec<(String, Vec<PathBuf>, Option<u64>)>,
        cache_lifetime: CacheLifetime,
        thinking: Option<contract::ThinkingLevel>,
        credential_files: Vec<PathBuf>,
    ) -> Self {
        let home = TempDir::new();
        let workspace = home.0.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let credentials = home.0.join("credentials");
        std::fs::create_dir_all(&credentials).unwrap();
        let log = Arc::new(Log::create(&home.0, id.clone(), clock.clone()).unwrap());
        let lines = Some(log.watch());
        let (inbox, rx) = mpsc::channel();
        let seam = Seam {
            inner: provider,
            during: Mutex::new((!during.is_empty()).then(|| (during, inbox.clone()))),
        };
        let rules = Arc::new(FakeRules::empty());
        let dir = home.0.join(id.as_str());
        let session_log = dir.join("events.jsonl").display().to_string();
        let owned: Arc<FakeClock> = Arc::clone(&clock);
        let prompt_clock: Arc<dyn contract::clock::Clock> = owned;
        let looped = Loop::start(
            r#loop::Session {
                log: Arc::clone(&log),
                provider: Arc::new(seam),
                model,
                prompt: {
                    let mut prompt = r#loop::PromptInputs::new(
                        home.0.clone(),
                        "/bin/sh".into(),
                        session_log,
                        prompt_clock,
                        window,
                    );
                    prompt.credential = Some("work".into());
                    prompt.extension_sections = sections;
                    prompt.cache_lifetime = cache_lifetime;
                    prompt.thinking = thinking;
                    prompt
                },
                inbox: rx,
                tools: tools
                    .into_iter()
                    .map(|tool| ("builtin".to_owned(), tool))
                    .collect(),
                permissions: r#loop::Permissions {
                    workspace: workspace.display().to_string(),
                    credentials: credentials.clone(),
                    credential_files,
                    rules: rules.clone(),
                },
            },
            None,
        )
        .unwrap()
        .cancelled_by(Arc::clone(&cancel));
        Self {
            provider: scripted,
            dir: home.0.join(id.as_str()),
            workspace,
            credentials,
            rules,
            log,
            clock,
            inbox,
            lines,
            looped: Some(looped),
            cancel,
            turn_thread: None,
            woken: None,
            _home: home,
        }
    }

    /// Resumes the session's log in a new loop with `tools`, as a new
    /// process does once the old loop is gone: `fiber_started`, a new
    /// inbox, a new cancel signal, and the inbox wake wired.
    pub(crate) fn resume(&mut self, tools: Vec<Arc<dyn Tool>>) {
        let folded = r#loop::resumed(&self.dir).unwrap();
        r#loop::fiber_started(&self.log, "0.0.1", true, Vec::new()).unwrap();
        let (inbox, rx) = mpsc::channel();
        self.inbox = inbox;
        let home = self.dir.parent().unwrap().to_path_buf();
        let clock: Arc<dyn contract::clock::Clock> = self.clock.clone();
        let mut prompt = r#loop::PromptInputs::new(
            home,
            "/bin/sh".into(),
            self.dir.join("events.jsonl").display().to_string(),
            clock,
            fakes::CONTEXT_WINDOW,
        );
        prompt.credential = Some("work".into());
        self.cancel = Arc::new(TurnCancel::default());
        let sender = Arc::new(self.inbox.clone());
        let wake = Arc::new(InboxWake(Arc::downgrade(&sender)));
        self.woken = Some(sender);
        let looped = Loop::resume(
            r#loop::Session {
                log: Arc::clone(&self.log),
                provider: Arc::clone(&self.provider) as Arc<dyn Provider>,
                model: unpriced(),
                prompt,
                inbox: rx,
                tools: tools
                    .into_iter()
                    .map(|tool| ("builtin".to_owned(), tool))
                    .collect(),
                permissions: r#loop::Permissions {
                    workspace: self.workspace.display().to_string(),
                    credentials: self.credentials.clone(),
                    credential_files: Vec::new(),
                    rules: self.rules.clone(),
                },
            },
            folded,
        )
        .unwrap()
        .cancelled_by(Arc::clone(&self.cancel))
        .inbox_wake(wake);
        self.looped = Some(looped);
    }

    /// Resumes the session's log and runs one `again` turn, returning
    /// what the resumed request was built from without the prompt: what
    /// `rebuild` over the whole log returned. The last thing a test does
    /// with the session: the provider's script holds one more reply.
    #[track_caller]
    pub(crate) fn rebuilt(&mut self) -> Vec<Input> {
        self.resume(Vec::new());
        self.inbox.send(delivery("again")).unwrap();
        assert_eq!(self.turn(), Some(TurnOutcome::Completed));
        let mut conversation = self.requests().pop().unwrap().conversation.to_vec();
        assert_eq!(
            conversation.pop(),
            Some(Input::User {
                text: "again".into(),
                images: Vec::new(),
            })
        );
        conversation
    }

    /// Whether a person can answer an approval.
    pub(crate) fn answerable(mut self, yes: bool) -> Self {
        self.looped = self.looped.take().map(|looped| looped.answerable(yes));
        self
    }

    /// Whether the reviewer may decide calls that reach step 7.
    pub(crate) fn reviewer_enabled(mut self, enabled: bool) -> Self {
        self.looped = self
            .looped
            .take()
            .map(|looped| looped.reviewer_enabled(enabled));
        self
    }

    /// Wires the loop's inbox wake, as a door does: it puts
    /// `Delivery::Cancelled` in the inbox through a sender it holds only
    /// weakly.
    pub(crate) fn inbox_woken(mut self) -> Self {
        let sender = Arc::new(self.inbox.clone());
        let wake = Arc::new(InboxWake(Arc::downgrade(&sender)));
        self.woken = Some(sender);
        self.looped = self.looped.take().map(|looped| looped.inbox_wake(wake));
        self
    }

    /// Judges step 7's calls with a scripted reviewer answering `script`,
    /// with the default block limits. Returns the reviewer, so a test can
    /// read the requests it was given.
    pub(crate) fn reviewer(&mut self, script: Vec<Scripted>) -> Arc<ScriptedProvider> {
        self.reviewer_limits(script, BlockLimits::default())
    }

    /// As [`Session::reviewer`], with `limits`.
    pub(crate) fn reviewer_limits(
        &mut self,
        script: Vec<Scripted>,
        limits: BlockLimits,
    ) -> Arc<ScriptedProvider> {
        self.reviewer_priced(script, limits, None)
    }

    /// As [`Session::reviewer`], with `limits` and the reviewer's prices.
    pub(crate) fn reviewer_priced(
        &mut self,
        script: Vec<Scripted>,
        limits: BlockLimits,
        cost: Option<contract::provider::Cost>,
    ) -> Arc<ScriptedProvider> {
        self.reviewer_with(
            script,
            limits,
            cost,
            CacheLifetime::OneHour,
            fakes::CONTEXT_WINDOW,
            Vec::new(),
        )
    }

    /// As [`Session::reviewer`], with the reviewer's cache lifetime.
    pub(crate) fn reviewer_cached(
        &mut self,
        script: Vec<Scripted>,
        cache_lifetime: CacheLifetime,
    ) -> Arc<ScriptedProvider> {
        self.reviewer_with(
            script,
            BlockLimits::default(),
            None,
            cache_lifetime,
            fakes::CONTEXT_WINDOW,
            Vec::new(),
        )
    }

    /// As [`Session::reviewer`], with the reviewer model's context window.
    pub(crate) fn reviewer_windowed(
        &mut self,
        script: Vec<Scripted>,
        window: u64,
    ) -> Arc<ScriptedProvider> {
        self.reviewer_with(
            script,
            BlockLimits::default(),
            None,
            CacheLifetime::OneHour,
            window,
            Vec::new(),
        )
    }

    /// As [`Session::reviewer`], with the reviewer's model declaring
    /// `thinking_levels` (`docs/model-routing.md`, "Thinking").
    pub(crate) fn reviewer_thinking(
        &mut self,
        script: Vec<Scripted>,
        thinking_levels: Vec<contract::ThinkingLevel>,
    ) -> Arc<ScriptedProvider> {
        self.reviewer_with(
            script,
            BlockLimits::default(),
            None,
            CacheLifetime::OneHour,
            fakes::CONTEXT_WINDOW,
            thinking_levels,
        )
    }

    /// As [`Session::reviewer`], on a route that reports `by(thinking)` as
    /// the `tool_choice` it takes at the level a stage asks at. Routes that
    /// declare a tool use calls; `AutoOnly` and `Ignored` routes send no tool
    /// and read replies as prose (`docs/permissions.md`, "How it runs"). The
    /// reviewer's model declares no thinking levels, so both stages ask at
    /// `None`.
    pub(crate) fn reviewer_tool_choice(
        &mut self,
        script: Vec<Scripted>,
        by: fn(Option<contract::ThinkingLevel>) -> contract::provider::ToolChoiceSupport,
    ) -> Arc<ScriptedProvider> {
        self.reviewer_tool_choice_thinking(script, by, Vec::new())
    }

    /// As [`Session::reviewer_tool_choice`], with a provider that calls the
    /// first offered tool or answers with `text` when no tool is offered.
    pub(crate) fn reviewer_calling_offered_tool(
        &mut self,
        arguments: serde_json::Value,
        text: &str,
        by: fn(Option<contract::ThinkingLevel>) -> contract::provider::ToolChoiceSupport,
    ) -> Arc<ScriptedProvider> {
        let provider = Arc::new(
            ScriptedProvider::calling_offered_tool(arguments, text).with_tool_choice_support(by),
        );
        self.install_reviewer(
            provider.clone(),
            BlockLimits::default(),
            None,
            CacheLifetime::OneHour,
            fakes::CONTEXT_WINDOW,
            Vec::new(),
        );
        provider
    }

    /// As [`Session::reviewer_tool_choice`], with the reviewer's model
    /// declaring `thinking_levels`, so the two stages ask at different levels.
    pub(crate) fn reviewer_tool_choice_thinking(
        &mut self,
        script: Vec<Scripted>,
        by: fn(Option<contract::ThinkingLevel>) -> contract::provider::ToolChoiceSupport,
        thinking_levels: Vec<contract::ThinkingLevel>,
    ) -> Arc<ScriptedProvider> {
        let provider = Arc::new(ScriptedProvider::new(script).with_tool_choice_support(by));
        self.install_reviewer(
            provider.clone(),
            BlockLimits::default(),
            None,
            CacheLifetime::OneHour,
            fakes::CONTEXT_WINDOW,
            thinking_levels,
        );
        provider
    }

    fn reviewer_with(
        &mut self,
        script: Vec<Scripted>,
        limits: BlockLimits,
        cost: Option<contract::provider::Cost>,
        cache_lifetime: CacheLifetime,
        context_window: u64,
        thinking_levels: Vec<contract::ThinkingLevel>,
    ) -> Arc<ScriptedProvider> {
        let provider = Arc::new(ScriptedProvider::new(script));
        self.install_reviewer(
            provider.clone(),
            limits,
            cost,
            cache_lifetime,
            context_window,
            thinking_levels,
        );
        provider
    }

    /// Wires `provider` as the reviewer, before the loop is first used.
    fn install_reviewer(
        &mut self,
        provider: Arc<ScriptedProvider>,
        limits: BlockLimits,
        cost: Option<contract::provider::Cost>,
        cache_lifetime: CacheLifetime,
        context_window: u64,
        thinking_levels: Vec<contract::ThinkingLevel>,
    ) {
        let looped = self.looped.take().unwrap().reviewer(
            Ok(Reviewer {
                provider,
                model: Model {
                    reference: REVIEWER_MODEL.into(),
                    cost,
                    subscription: false,
                },
                cache_lifetime,
                reviewer_history_cutting: true,
                context_window,
                thinking_levels,
            }),
            limits,
        );
        self.looped = Some(looped);
    }

    /// Sends a person's answer to a pending approval.
    pub(crate) fn reply(&self, reply: contract::commands::Reply) {
        self.inbox.send(Delivery::Reply(reply, ignore())).unwrap();
    }

    /// Caps the session's billed spend at `usd` US dollars.
    pub(crate) fn budget(mut self, usd: Option<f64>) -> Self {
        self.looped = self.looped.take().map(|looped| looped.budget(usd));
        self
    }

    /// The person's `reviewer.context` notes, rendered as the loop reads
    /// them (`docs/permissions.md`, "What the person tells it").
    pub(crate) fn reviewer_notes(mut self, notes: impl Into<String>) -> Self {
        let notes = notes.into();
        self.looped = self
            .looped
            .take()
            .map(|looped| looped.reviewer_notes(notes));
        self
    }

    /// Sets automatic compaction's triggers.
    pub(crate) fn compaction(mut self, settings: r#loop::CompactionSettings) -> Self {
        self.looped = self.looped.take().map(|looped| looped.compaction(settings));
        self
    }

    /// Runs `forget` on every completed compaction.
    pub(crate) fn on_compaction(mut self, forget: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.looped = self
            .looped
            .take()
            .map(|looped| looped.on_compaction(forget));
        self
    }

    /// Runs the session's hooks.
    pub(crate) fn hooks(mut self, hooks: Arc<dyn contract::hook::Hooks>) -> Self {
        self.looped = self.looped.take().map(|looped| looped.hooks(hooks));
        self
    }

    /// Retries a failed model call with `retry`.
    pub(crate) fn retry(mut self, retry: r#loop::Retry) -> Self {
        self.looped = self.looped.take().map(|looped| looped.retry(retry));
        self
    }

    /// Runs the session's MCP prompts by `/name` through `prompts`.
    pub(crate) fn server_prompts(mut self, prompts: r#loop::ServerPrompts) -> Self {
        self.looped = self
            .looped
            .take()
            .map(|looped| looped.server_prompts(prompts));
        self
    }

    /// Switches off the skills and prompts these names name.
    pub(crate) fn disabled_skills(mut self, names: Vec<String>) -> Self {
        self.looped = self
            .looped
            .take()
            .map(|looped| looped.skills_disabled(names));
        self
    }

    /// Runs one turn on its own thread, failing the test if it outlives
    /// [`fakes::MUST_SUCCEED_WITHIN`].
    #[track_caller]
    pub(crate) fn turn(&mut self) -> Option<TurnOutcome> {
        let mut looped = self.looped.take().unwrap();
        let (done, finished) = mpsc::channel();
        let turn = thread::spawn(move || {
            let outcome = looped.turn().unwrap();
            done.send((looped, outcome)).unwrap();
        });
        self.turn_thread = Some(turn.thread().id());
        let (looped, outcome) = Deadline::after(DEADLINE)
            .recv(&finished)
            .expect("the turn ended in time");
        self.looped = Some(looped);
        outcome
    }

    /// Every request the loop built, in order.
    pub(crate) fn requests(&self) -> Vec<ModelRequest> {
        self.provider.requests()
    }

    /// The current end of the session's request log.
    pub(crate) fn request_mark(&self) -> fakes::ScriptedRequestMark {
        self.provider.request_mark()
    }

    /// Requests recorded after `mark`, in call order.
    pub(crate) fn requests_since(&self, mark: fakes::ScriptedRequestMark) -> Vec<ModelRequest> {
        self.provider.requests_since(mark)
    }

    /// Every line emitted since the last call, ephemeral ones included,
    /// through the next `turn_completed`.
    #[track_caller]
    pub(crate) fn lines(&mut self) -> Vec<Envelope> {
        self.events_until("a turn_completed line", |line| {
            line.kind() == EventKind::TurnCompleted
        })
    }

    /// Every line emitted through the first one matching `done`.
    #[track_caller]
    pub(crate) fn events_until(
        &mut self,
        what: &str,
        done: impl Fn(&Envelope) -> bool + Send + 'static,
    ) -> Vec<Envelope> {
        let watcher = self.lines.take().unwrap();
        let (watcher, lines) = read_until(watcher, what, done);
        self.lines = Some(watcher);
        // `run` starts the status observer, whose lines race the
        // loop's own; `tests/status.rs` reads them.
        lines
            .into_iter()
            .filter(|line| line.kind() != EventKind::SessionStatus)
            .collect()
    }
}

/// Waits until the session's turn thread parks with no deadline, failing
/// the test at [`fakes::MUST_SUCCEED_WITHIN`] naming what is parked and which thread ran
/// the turn.
fn await_step_park(session: &Session) {
    let id = session
        .turn_thread
        .expect("a turn is running on its own thread");
    assert!(
        session
            .clock
            .await_thread_parked(id, None, fakes::Deadline::after(DEADLINE)),
        "the step thread {id:?} parked with no deadline: {:?}",
        session.clock.parked(),
    );
}

/// The loop's inbox wake in a test: a weak sender, so it never keeps the
/// inbox open.
struct InboxWake(std::sync::Weak<Sender<Delivery>>);

impl Wake for InboxWake {
    fn wake(&self) {
        if let Some(sender) = self.0.upgrade() {
            let _sent = sender.send(Delivery::Cancelled);
        }
    }
}

/// A model with no declared prices.
fn unpriced() -> Model {
    Model {
        reference: MODEL.into(),
        cost: None,
        subscription: false,
    }
}

/// The kinds of `lines`, in order.
pub(crate) fn kinds(lines: &[Envelope]) -> Vec<EventKind> {
    lines.iter().map(|l| l.kind()).collect()
}

/// The start of every turn's event kinds: the session opens and the turn
/// begins. Tests compose it with [`STEP`], a reply segment such as
/// [`REPLY`], and scenario-specific tails.
pub(crate) const OPENING: &[&str] = &[
    "session_started",
    "preamble_built",
    "opening_message",
    "turn_started",
];

/// The event kinds opening one model step.
pub(crate) const STEP: &[&str] = &["step_started"];

/// The event kinds of a reply of one text part, streamed as two
/// fragments.
pub(crate) const REPLY: &[&str] = &[
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
];

/// The event kinds of a reply calling two tools, with streamed fragments.
pub(crate) const TWO_CALLS_REPLY: &[&str] = &[
    "assistant_message_started",
    "assistant_message_delta",
    "tool_call_arguments_delta",
    "tool_call_arguments_delta",
    "tool_call_requested",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
];
/// The event kinds of both tool calls' runs, in request order.
pub(crate) const TWO_CALLS_RUNS: &[&str] = &[
    "tool_call_started",
    "tool_call_started",
    "tool_call_completed",
    "tool_call_completed",
];

/// The event kinds closing a turn.
pub(crate) const ENDED: &[&str] = &["turn_completed"];

/// The `{"city": "Paris"}` arguments every weather-tool test calls with.
pub(crate) fn paris() -> Value {
    json!({"city": "Paris"})
}

/// The `tool_call_completed` lines, in request order.
pub(crate) fn completed(lines: &[Envelope]) -> Vec<&Envelope> {
    lines
        .iter()
        .filter(|line| line.kind() == EventKind::ToolCallCompleted)
        .collect()
}

/// The first text part of a completed call's content.
pub(crate) fn text_first(line: &Envelope) -> &str {
    line.payload["content"][0]["text"].as_str().unwrap()
}

/// The text of a completed call's content, every part joined.
pub(crate) fn text_all(line: &Envelope) -> String {
    line.payload["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|part| part["text"].as_str().unwrap())
        .collect()
}

/// A tool whose calls declare `executes`, with `subject` and `prefix` as
/// its tool reads them.
pub(crate) fn shell(subject: Option<&str>, prefix: Option<&str>) -> Arc<TestTool> {
    let mut tool = TestTool::declaring("shell", "Ran it.", vec![Effect::Executes], None);
    tool.subject = subject.map(str::to_owned);
    tool.prefix = prefix.map(str::to_owned);
    Arc::new(tool)
}

/// An approval that allows the call.
pub(crate) fn allow() -> ReplyAnswer {
    ReplyAnswer::Approval {
        decision: Decision::Allow,
        feedback: None,
        remember: None,
    }
}

/// An approval that denies the call, with `feedback` as its reason.
pub(crate) fn deny(feedback: Option<&str>) -> ReplyAnswer {
    ReplyAnswer::Approval {
        decision: Decision::Deny,
        feedback: feedback.map(str::to_owned),
        remember: None,
    }
}

/// A reply to `request_id` carrying `answer`, acknowledged by `ack`.
pub(crate) fn reply_to(request_id: RequestId, answer: ReplyAnswer, ack: Ack) -> Delivery {
    Delivery::Reply(contract::commands::Reply { request_id, answer }, ack)
}

/// A reply to `request_id` carrying `answer`, whose acknowledgement is
/// dropped unread.
pub(crate) fn reply_delivery(request_id: RequestId, answer: ReplyAnswer) -> Delivery {
    Delivery::Reply(contract::commands::Reply { request_id, answer }, ignore())
}

/// Sends `answer` to `request` and returns how the command was answered,
/// waiting one [`fakes::MUST_SUCCEED_WITHIN`] instead of hanging.
#[track_caller]
pub(crate) fn answer(session: &Session, request: &str, answer: ReplyAnswer) -> Answer {
    let (tx, rx) = mpsc::channel();
    let ack = Ack(Box::new(move |answer| {
        let _sent = tx.send(answer);
    }));
    session
        .inbox
        .send(Delivery::Reply(
            contract::commands::Reply {
                request_id: RequestId(request.into()),
                answer,
            },
            ack,
        ))
        .unwrap();
    Deadline::after(DEADLINE)
        .recv(&rx)
        .expect("the reply is answered")
}

/// Sends the JSON `answer` to `request` and returns how the command was
/// answered, waiting one [`fakes::MUST_SUCCEED_WITHIN`] instead of hanging.
#[track_caller]
pub(crate) fn answer_value(session: &Session, request: &str, value: Value) -> Answer {
    answer(
        session,
        request,
        serde_json::from_value::<ReplyAnswer>(value).unwrap(),
    )
}

/// The lines of `kind`, in order.
pub(crate) fn of_kind<'a>(lines: &'a [Envelope], kind: &str) -> Vec<&'a Envelope> {
    lines
        .iter()
        .filter(|line| line.kind() == EventKind::from_name(kind))
        .collect()
}

/// A command answer that accepts with no result.
pub(crate) fn accepted() -> Answer {
    Ok(None)
}

/// A command answer that rejects with `code` and `message`.
pub(crate) fn rejected(code: ErrorCode, message: &str) -> Answer {
    Err(Rejection {
        code,
        message: message.to_owned(),
    })
}

/// A history log with helpers, then a resumed loop on it: a temp dir
/// holding `workspace/` and `credentials/`, a `FakeClock`, a `Log` opened
/// on session `s_77ceec1a9c3f6d4a`, and its `SessionStarted` line. Per-binary extras live
/// in that binary's own `impl History` block.
pub(crate) struct History<Tag = ()> {
    marker: std::marker::PhantomData<Tag>,
    pub(crate) root: fakes::TempDir,
    pub(crate) dir: PathBuf,
    pub(crate) log: Arc<Log>,
    pub(crate) workspace: String,
    pub(crate) credentials: PathBuf,
    pub(crate) clock: Arc<FakeClock>,
    pub(crate) provider: Arc<ScriptedProvider>,
    pub(crate) rules: Arc<FakeRules>,
    pub(crate) inbox_tx: mpsc::Sender<Delivery>,
    pub(crate) inbox_rx: Option<mpsc::Receiver<Delivery>>,
    /// How many lines the history held when the test froze it.
    pub(crate) history_len: usize,
}

impl<Tag> History<Tag> {
    /// A history answering `script`, with its `SessionStarted` line written.
    pub(crate) fn new(script: Vec<Scripted>) -> Self {
        let root = fakes::TempDir::new("fiber-history");
        let workspace_dir = root.path().join("w");
        std::fs::create_dir_all(&workspace_dir).unwrap();
        let credentials = root.path().join("credentials");
        std::fs::create_dir_all(&credentials).unwrap();
        let workspace = workspace_dir.display().to_string();
        let clock = FakeClock::new();
        let log = Arc::new(
            Log::create(
                root.path(),
                SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
                Arc::clone(&clock) as Arc<dyn contract::clock::Clock>,
            )
            .unwrap(),
        );
        let dir = log.dir().to_path_buf();
        let (tx, rx) = mpsc::channel();
        let history = Self {
            marker: std::marker::PhantomData,
            root,
            dir,
            log,
            workspace,
            credentials,
            clock,
            provider: Arc::new(ScriptedProvider::new(script)),
            rules: Arc::new(FakeRules::empty()),
            inbox_tx: tx,
            inbox_rx: Some(rx),
            history_len: 0,
        };
        history.session_started();
        history
    }

    /// Appends the opening `SessionStarted` line.
    pub(crate) fn session_started(&self) {
        self.log
            .append(
                &Event::SessionStarted(SessionStarted {
                    parent: None,
                    forked_from: None,
                    rewind: None,
                    worktree: None,
                    supervised: false,
                    ..SessionStarted::new(
                        self.workspace.clone(),
                        Variables {
                            path: String::new(),
                            names: Vec::new(),
                            source: VariablesSource::Inherited,
                        },
                    )
                }),
                None,
                None,
            )
            .unwrap();
    }

    /// Every line of the session log.
    pub(crate) fn lines(&self) -> Vec<Envelope> {
        log::read(&self.dir).unwrap()
    }

    /// Appends `event` on `turn` and `action`.
    pub(crate) fn append(&self, event: &Event, turn: Option<TurnId>, action: Option<ActionId>) {
        self.log.append(event, turn, action).unwrap();
    }
}

/// One attempt number per `assistant_message_started`, in order. A start
/// that follows a failed `assistant_message_completed` in the same step
/// with no compaction line between is the next attempt at the same request;
/// any other start is attempt 1 of its request.
pub(crate) fn attempt_numbers(lines: &[Envelope]) -> Vec<u32> {
    let mut numbers = Vec::new();
    let mut pending: Option<u32> = None;
    let mut last_started: Option<u32> = None;
    for line in lines {
        // `==` and not `match`: a `_` arm on the enum would trip
        // `wildcard_enum_match_arm` (`docs/code-quality/lints.md`).
        let kind = line.kind();
        if kind == EventKind::AssistantMessageStarted {
            let n = pending.map(|p| p + 1).unwrap_or(1);
            numbers.push(n);
            last_started = Some(n);
            pending = None;
        } else if kind == EventKind::AssistantMessageCompleted {
            let failed = line.payload.get("outcome").and_then(|o| o.as_str()) == Some("failed");
            if failed {
                pending = last_started;
            } else {
                pending = None;
            }
        } else if kind == EventKind::CompactionStarted
            || kind == EventKind::CompactionCompleted
            || kind == EventKind::StepStarted
            || kind == EventKind::TurnStarted
        {
            pending = None;
        }
    }
    numbers
}

/// Asserts no `assistant_message_completed` stores an `attempt` key.
pub(crate) fn assert_no_stored_attempt(lines: &[Envelope]) {
    for line in lines
        .iter()
        .filter(|l| l.kind() == EventKind::AssistantMessageCompleted)
    {
        assert!(
            line.payload.get("attempt").is_none(),
            "a failed call stores no attempt: {}",
            serde_json::to_string(&line.payload).unwrap()
        );
    }
}

/// Cross-checks every `retry_scheduled` against the derived attempt
/// numbers: its `attempt` is the failed start it names (its `action_id`)
/// plus one, and the next start that follows it carries that number too,
/// unless the wait was cancelled and no retry ran.
pub(crate) fn assert_scheduled_attempts(lines: &[Envelope]) {
    let numbers = attempt_numbers(lines);
    let starts: Vec<(&Envelope, u32)> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::AssistantMessageStarted)
        .zip(numbers)
        .collect();
    let by_action: std::collections::HashMap<String, u32> = starts
        .iter()
        .filter_map(|(l, n)| l.action_id.clone().map(|a| (a.0.clone(), *n)))
        .collect();
    for (i, line) in lines.iter().enumerate() {
        if line.kind() != EventKind::RetryScheduled {
            continue;
        }
        let scheduled = u32::try_from(line.payload["attempt"].as_u64().unwrap()).unwrap();
        if let Some(id) = line.action_id.clone().map(|a| a.0.clone())
            && let Some(failed) = by_action.get(&id)
        {
            assert_eq!(scheduled, failed + 1, "schedule after {id}");
        }
        // The retry that ran is the next start; a schedule cancelled
        // during its wait has no next start and is checked by the first
        // half only. A new request after a compaction starts at 1, so only
        // a next start past 1 is checked against the schedule.
        let next_number = lines[i + 1..]
            .iter()
            .find(|l| l.kind() == EventKind::AssistantMessageStarted)
            .and_then(|next| {
                next.action_id
                    .clone()
                    .and_then(|a| by_action.get(&a.0).copied())
            });
        if let Some(n) = next_number
            && n != 1
        {
            assert_eq!(n, scheduled, "the retry after the schedule");
        }
    }
}

/// A live tap on a session's log: its own watcher, readable mid-turn with
/// a deadline, alongside `Session::lines`, which drains after the turn.
/// Lines read here stay in the session's own queue: each watcher has one.
pub(crate) struct Tap {
    watcher: Mutex<Option<Watcher>>,
    buffered: Mutex<Vec<Envelope>>,
}

impl Tap {
    /// Taps `log` from now on.
    pub(crate) fn new(log: &Arc<Log>) -> Self {
        Self {
            watcher: Mutex::new(Some(log.watch())),
            buffered: Mutex::default(),
        }
    }

    /// The next line of `kind`, buffering the rest for later calls, and
    /// failing the test at [`fakes::MUST_SUCCEED_WITHIN`].
    #[track_caller]
    pub(crate) fn wait_for(&self, kind: &str) -> Envelope {
        let owned = kind.to_owned();
        let what = format!("a {kind} line");
        self.wait_until(
            move |line| line.kind() == EventKind::from_name(&owned),
            what,
        )
    }

    /// The next `tool_call_delta` whose text is `text`, buffering the
    /// rest, and failing the test at [`fakes::MUST_SUCCEED_WITHIN`].
    #[track_caller]
    pub(crate) fn wait_for_delta(&self, text: &str) -> Envelope {
        let owned = text.to_owned();
        let what = format!("a tool_call_delta with {text:?}");
        self.wait_until(move |line| delta_text(line) == Some(owned.as_str()), what)
    }

    /// The next line `matches` accepts, buffering the rest, and failing the
    /// test at [`fakes::MUST_SUCCEED_WITHIN`]. Takes the watcher lock and the buffer lock one
    /// at a time, never nested, and never holds the buffer lock across the
    /// wait.
    #[track_caller]
    fn wait_until(
        &self,
        matches: impl Fn(&Envelope) -> bool + Send + 'static,
        what: String,
    ) -> Envelope {
        if let Some(found) = take_from(&self.buffered, &matches) {
            return found;
        }
        let watcher = self.watcher.lock().unwrap().take().unwrap();
        let (watcher, lines) = read_until(watcher, &what, matches);
        *self.watcher.lock().unwrap() = Some(watcher);
        let mut lines = lines.into_iter();
        let last = lines.next_back().unwrap();
        self.buffered.lock().unwrap().extend(lines);
        last
    }

    /// Every line received and buffered so far, without waiting.
    pub(crate) fn pending(&self) -> Vec<Envelope> {
        let mut lines = std::mem::take(&mut *self.buffered.lock().unwrap());
        let mut slot = self.watcher.lock().unwrap();
        let watcher = slot.as_mut().unwrap();
        loop {
            match watcher.try_recv() {
                Ok(Some(line)) => lines.push(line),
                Ok(None) => break,
                Err(e) => panic!("the tap's watcher failed: {e}"),
            }
        }
        lines
    }
}

/// Removes and returns the first buffered line `matches` accepts, if any.
fn take_from(
    buffered: &Mutex<Vec<Envelope>>,
    matches: impl Fn(&Envelope) -> bool,
) -> Option<Envelope> {
    let mut buffered = buffered.lock().unwrap();
    let found = buffered.iter().position(&matches)?;
    Some(buffered.remove(found))
}

/// The text of a `tool_call_delta` line, if it carries any.
fn delta_text(line: &Envelope) -> Option<&str> {
    (line.kind() == EventKind::ToolCallDelta)
        .then(|| line.payload.get("text")?.as_str())
        .flatten()
}

/// A directory removed when dropped.
pub(crate) struct TempDir(pub(crate) PathBuf, fakes::TempDir);

impl TempDir {
    pub(crate) fn new() -> Self {
        let held = fakes::TempDir::new("fiber-loop");
        let dir = held.path().to_path_buf();
        Self(dir, held)
    }
}

/// A `Hooks` stub that counts `before_model_call` calls and passes
/// everything else: warming refreshes and reviewer requests never reach
/// the hook, so the count is the session-model requests.
pub(crate) struct CountingHooks {
    calls: AtomicUsize,
}

impl CountingHooks {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
        })
    }

    /// How many session-model requests reached `before_model_call`.
    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl contract::hook::Hooks for CountingHooks {
    fn after_tool(
        &self,
        _call: &contract::hook::AfterToolCall<'_>,
    ) -> contract::hook::AfterToolAnswer {
        contract::hook::AfterToolAnswer {
            outcome: contract::hook::AfterToolOutcome::Unchanged,
            changed_by: Vec::new(),
            notices: Vec::new(),
        }
    }

    fn before_tool(
        &self,
        _call: &contract::hook::BeforeToolCall<'_>,
    ) -> contract::hook::BeforeToolAnswer {
        contract::hook::BeforeToolAnswer {
            outcome: contract::hook::BeforeToolOutcome::Unchanged,
            notices: Vec::new(),
        }
    }

    fn check_tool(
        &self,
        _call: &contract::hook::BeforeToolCall<'_>,
    ) -> contract::hook::CheckAnswer {
        contract::hook::CheckAnswer {
            outcome: contract::hook::CheckOutcome::Passed,
            notices: Vec::new(),
        }
    }

    fn before_message(
        &self,
        _message: &contract::hook::BeforeMessage<'_>,
    ) -> contract::hook::BeforeMessageAnswer {
        contract::hook::BeforeMessageAnswer {
            outcome: contract::hook::BeforeMessageOutcome::Passed {
                replaced: None,
                context: Vec::new(),
            },
            notices: Vec::new(),
        }
    }

    fn session_start(
        &self,
        _start: &contract::hook::SessionStart<'_>,
    ) -> contract::hook::ContextAnswer {
        contract::hook::ContextAnswer {
            outcome: contract::hook::ContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }

    fn turn_start(&self, _turn: &contract::hook::TurnStart<'_>) -> contract::hook::ContextAnswer {
        contract::hook::ContextAnswer {
            outcome: contract::hook::ContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }

    fn before_model_call(
        &self,
        _call: &contract::hook::BeforeModelCall<'_>,
    ) -> contract::hook::CheckAnswer {
        self.calls.fetch_add(1, Ordering::SeqCst);
        contract::hook::CheckAnswer {
            outcome: contract::hook::CheckOutcome::Passed,
            notices: Vec::new(),
        }
    }

    fn turn_end(&self, _end: &contract::hook::TurnEnd<'_>) -> contract::hook::ContextAnswer {
        contract::hook::ContextAnswer {
            outcome: contract::hook::ContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }

    fn before_compaction(
        &self,
        _compaction: &contract::hook::BeforeCompaction<'_>,
    ) -> contract::hook::BeforeCompactionAnswer {
        fakes::no_note()
    }

    fn deliver_to(&self, _inbox: std::sync::mpsc::Sender<Delivery>) {}
}

/// A scripted `Hooks` fake for `session_start`: a queue of answers, what
/// each call was shown, and an optional cancel, shutdown or park inside
/// the call. Every other point passes empty, as `CountingHooks` does.
pub(crate) struct StartHooks {
    answers: Mutex<std::collections::VecDeque<contract::hook::ContextAnswer>>,
    calls: AtomicUsize,
    seen: Mutex<Vec<(String, String, String)>>,
    cancel_in_call: Mutex<Option<Arc<TurnCancel>>>,
    shutdown_in_call: Mutex<Option<Arc<TurnCancel>>>,
    pause: Mutex<Option<(Sender<()>, mpsc::Receiver<()>)>>,
    /// The call the parked cancel, shutdown or pause fires in: the
    /// first call runs the start reason, a compaction the second.
    inside_at: AtomicUsize,
    turn_calls: AtomicUsize,
}

impl StartHooks {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(std::collections::VecDeque::new()),
            calls: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
            cancel_in_call: Mutex::new(None),
            shutdown_in_call: Mutex::new(None),
            pause: Mutex::new(None),
            inside_at: AtomicUsize::new(1),
            turn_calls: AtomicUsize::new(0),
        })
    }

    /// Answers the next `session_start` call with `answer`.
    pub(crate) fn answer(&self, answer: contract::hook::ContextAnswer) {
        self.answers.lock().unwrap().push_back(answer);
    }

    /// How many `session_start` calls ran.
    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// How many `turn_start` calls ran.
    pub(crate) fn turn_calls(&self) -> usize {
        self.turn_calls.load(Ordering::SeqCst)
    }

    /// What each call was shown: the reason, the session id and the
    /// workspace, in call order.
    pub(crate) fn seen(&self) -> Vec<(String, String, String)> {
        self.seen.lock().unwrap().clone()
    }

    /// Cancels the turn inside the next `session_start` call.
    pub(crate) fn cancel_inside(&self, cancel: Arc<TurnCancel>) {
        *self.cancel_in_call.lock().unwrap() = Some(cancel);
    }

    /// Starts a shutdown inside the next `session_start` call.
    pub(crate) fn shutdown_inside(&self, cancel: Arc<TurnCancel>) {
        *self.shutdown_in_call.lock().unwrap() = Some(cancel);
    }

    /// Parks the next `session_start` call on a point the test owns: the
    /// hook signals `started`, waits for `release`, then answers.
    pub(crate) fn pause(&self, started: Sender<()>, release: mpsc::Receiver<()>) {
        *self.pause.lock().unwrap() = Some((started, release));
    }

    /// Fires the parked cancel, shutdown or pause in the `n`th
    /// `session_start` call instead of the first.
    pub(crate) fn fire_inside_at(&self, n: usize) {
        self.inside_at.store(n, Ordering::SeqCst);
    }
}

/// A `session_start` answer adding `text` as `extension`'s context.
pub(crate) fn start_added(extension: &str, text: &str) -> contract::hook::ContextAnswer {
    contract::hook::ContextAnswer {
        outcome: contract::hook::ContextOutcome::Added(vec![contract::hook::Context {
            state: Vec::new(),
            extension: extension.to_owned(),
            text: text.to_owned(),
        }]),
        notices: Vec::new(),
    }
}

/// A `session_start` answer adding nothing, with no notice.
pub(crate) fn start_empty() -> contract::hook::ContextAnswer {
    contract::hook::ContextAnswer {
        outcome: contract::hook::ContextOutcome::Added(Vec::new()),
        notices: Vec::new(),
    }
}

/// A `session_start` answer adding nothing, with `extension`'s
/// `non-blocking` failure as a notice.
pub(crate) fn start_noticed(extension: &str) -> contract::hook::ContextAnswer {
    contract::hook::ContextAnswer {
        outcome: contract::hook::ContextOutcome::Added(Vec::new()),
        notices: vec![contract::events::Notice {
            code: contract::ErrorCode::HookFailed,
            message: format!("extension {extension} failed softly"),
            extension: Some(extension.to_owned()),
        }],
    }
}

/// A `session_start` answer failing as `extension` with `message`.
pub(crate) fn start_failed(extension: &str, message: &str) -> contract::hook::ContextAnswer {
    contract::hook::ContextAnswer {
        outcome: contract::hook::ContextOutcome::Failed(contract::hook::HookFailure {
            extension: extension.to_owned(),
            message: message.to_owned(),
        }),
        notices: Vec::new(),
    }
}

impl contract::hook::Hooks for StartHooks {
    fn after_tool(
        &self,
        _call: &contract::hook::AfterToolCall<'_>,
    ) -> contract::hook::AfterToolAnswer {
        contract::hook::AfterToolAnswer {
            outcome: contract::hook::AfterToolOutcome::Unchanged,
            changed_by: Vec::new(),
            notices: Vec::new(),
        }
    }

    fn before_tool(
        &self,
        _call: &contract::hook::BeforeToolCall<'_>,
    ) -> contract::hook::BeforeToolAnswer {
        contract::hook::BeforeToolAnswer {
            outcome: contract::hook::BeforeToolOutcome::Unchanged,
            notices: Vec::new(),
        }
    }

    fn check_tool(
        &self,
        _call: &contract::hook::BeforeToolCall<'_>,
    ) -> contract::hook::CheckAnswer {
        contract::hook::CheckAnswer {
            outcome: contract::hook::CheckOutcome::Passed,
            notices: Vec::new(),
        }
    }

    fn before_message(
        &self,
        _message: &contract::hook::BeforeMessage<'_>,
    ) -> contract::hook::BeforeMessageAnswer {
        contract::hook::BeforeMessageAnswer {
            outcome: contract::hook::BeforeMessageOutcome::Passed {
                replaced: None,
                context: Vec::new(),
            },
            notices: Vec::new(),
        }
    }

    fn session_start(
        &self,
        start: &contract::hook::SessionStart<'_>,
    ) -> contract::hook::ContextAnswer {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push((
            format!("{:?}", start.reason),
            start.session_id.as_str().to_owned(),
            start.workspace.to_owned(),
        ));
        if self.calls.load(Ordering::SeqCst) == self.inside_at.load(Ordering::SeqCst) {
            if let Some((started, release)) = self.pause.lock().unwrap().take() {
                started.send(()).unwrap();
                release.recv().unwrap();
            }
            if let Some(cancel) = self.cancel_in_call.lock().unwrap().clone() {
                cancel.cancel();
            }
            if let Some(cancel) = self.shutdown_in_call.lock().unwrap().clone() {
                cancel.shutdown(143);
            }
        }
        self.answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(contract::hook::ContextAnswer {
                outcome: contract::hook::ContextOutcome::Added(Vec::new()),
                notices: Vec::new(),
            })
    }

    fn turn_start(&self, _turn: &contract::hook::TurnStart<'_>) -> contract::hook::ContextAnswer {
        self.turn_calls.fetch_add(1, Ordering::SeqCst);
        contract::hook::ContextAnswer {
            outcome: contract::hook::ContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }

    fn before_model_call(
        &self,
        _call: &contract::hook::BeforeModelCall<'_>,
    ) -> contract::hook::CheckAnswer {
        contract::hook::CheckAnswer {
            outcome: contract::hook::CheckOutcome::Passed,
            notices: Vec::new(),
        }
    }

    fn turn_end(&self, _end: &contract::hook::TurnEnd<'_>) -> contract::hook::ContextAnswer {
        contract::hook::ContextAnswer {
            outcome: contract::hook::ContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }

    fn before_compaction(
        &self,
        _compaction: &contract::hook::BeforeCompaction<'_>,
    ) -> contract::hook::BeforeCompactionAnswer {
        fakes::no_note()
    }

    fn deliver_to(&self, _inbox: std::sync::mpsc::Sender<Delivery>) {}
}
