//! A question that suspends lives like a pending approval
//! (`docs/tools.md`, "When a person can answer"): once its call is the
//! step's only call without a result, the idle delay or a shutdown ends
//! the step with it still pending, and `fiber_exited` names it
//! (`docs/invocation.md`, "Lifecycle" and "Shutdown"). While another call
//! of the step has no result, the step waits for the answer.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code"
)]

use crate::support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use contract::clock::Clock as _;
use contract::commands::{Reply, ReplyAnswer};
use contract::emit::Emit;
use contract::events::{Answer, Control, Event, EventKind, Interaction, TurnOutcome};
use contract::inbox::{Ack, Delivery};
use contract::jobs::Jobs;
use contract::provider::Input;
use contract::provider::ToolDefinition;
use contract::shapes::{ContentPart, DeclaredEffects, Effect, Question};
use contract::tool::{Answered, Ask, Asking, Cancel, Effects, EffectsError, Output, Tool};
use contract::{ActionId, Envelope, ErrorCode, JobId, RequestId};
use fakes::Deadline;
use fakes::clock::Mark;
use fakes::{Scripted, StubJobs};
use r#loop::{Error, Loop};
use serde_json::{Map, Value, json};

use support::{
    DEADLINE, Gate, OPENING, STEP, Session, Tap, TestTool, answer_value, calls_reply, delivery,
    kinds, of_kind,
};

/// The idle delay every test but the no-timeout one sets.
const IDLE: Duration = Duration::from_secs(60);

/// The text a call returns when its questions go to the driver.
const SENT: &str = "The questions went to the driver.";

/// A tool that asks as `ask_user` does: one `form` of its questions that
/// suspends, or the questions for the driver when nobody can answer. It
/// records the arguments of each run.
struct Former {
    suspends: bool,
    runs: Mutex<Vec<Map<String, Value>>>,
}

impl Former {
    fn new() -> Self {
        Self {
            suspends: true,
            runs: Mutex::default(),
        }
    }

    /// One whose form does not suspend.
    fn plain() -> Self {
        Self {
            suspends: false,
            ..Self::new()
        }
    }

    fn runs(&self) -> Vec<Map<String, Value>> {
        self.runs.lock().unwrap().clone()
    }
}

fn text(text: &str) -> Output {
    Output {
        content: vec![ContentPart::Text { text: text.into() }],
        ..Output::default()
    }
}

fn to_driver(questions: Vec<Question>) -> Output {
    Output {
        control: Some(Control {
            compact: None,
            questions: Some(questions),
            skill: None,
            name: None,
        }),
        ..text(SENT)
    }
}

impl Tool for Former {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "former".into(),
            description: "Asks the person a form.".into(),
            input_schema: json!({"type": "object"}),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
        Ok(Effects {
            deny_paths: Vec::new(),
            declared: DeclaredEffects {
                effects: vec![Effect::Reads],
                reversible: true,
                paths: None,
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
        panic!("the loop runs a call through run_asking")
    }

    fn run_asking(
        &self,
        arguments: &Map<String, Value>,
        cancel: &dyn Cancel,
        _: &dyn Emit,
        ask: &dyn Ask,
    ) -> Output {
        self.runs.lock().unwrap().push(arguments.clone());
        let questions: Vec<Question> =
            serde_json::from_value(arguments["questions"].clone()).unwrap();
        if !ask.answerable() {
            return to_driver(questions);
        }
        let answered = ask.ask(Asking {
            interaction: Interaction::Form {
                fields: questions.clone(),
            },
            action_ids: Vec::new(),
            until: None,
            check: None,
            suspends: self.suspends,
        });
        match answered {
            Answered::Reply(Answer::Declined { .. }) => text("declined"),
            Answered::Reply(answer) => text(&serde_json::to_string(&answer).unwrap()),
            Answered::NoAnswer if cancel.is_cancelled() => text("declined"),
            Answered::NoAnswer => to_driver(questions),
        }
    }
}

/// A tool whose call returns only once its gate opens.
struct Blocker {
    name: &'static str,
    gate: Arc<Gate>,
}

impl Tool for Blocker {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.into(),
            description: "Waits.".into(),
            input_schema: json!({"type": "object"}),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
        Former::new().effects(&Map::new())
    }

    fn run(&self, _: &Map<String, Value>, _: &dyn Cancel, _: &dyn Emit) -> Output {
        self.gate.wait();
        text("waited")
    }
}

fn blocker(name: &'static str) -> (Arc<Blocker>, Arc<Gate>) {
    let gate = Arc::new(Gate::default());
    let tool = Blocker {
        name,
        gate: Arc::clone(&gate),
    };
    (Arc::new(tool), gate)
}

/// The arguments of a `former` call: one question with two options.
fn questions() -> Value {
    json!({"questions": [{
        "header": "Base",
        "question": "Which branch?",
        "options": [{"label": "main"}, {"label": "dev"}],
    }]})
}

/// A session whose first reply makes `calls` and whose second says
/// "Done.", with `tools` registered, an inbox wake, and `idle` as the idle
/// delay.
fn session(calls: &[&str], tools: Vec<Arc<dyn Tool>>, idle: Option<Duration>) -> Session {
    let calls: Vec<(&str, Value)> = calls
        .iter()
        .map(|name| {
            // `unread`'s call does not fit its schema, so it fails
            // without running.
            let arguments = match *name {
                "former" => questions(),
                "unread" => json!({}),
                _ => json!({"city": "Paris"}),
            };
            (*name, arguments)
        })
        .collect();
    let mut session = Session::with_tools(
        vec![calls_reply("", &calls), Scripted::text("Done.")],
        None,
        tools,
    )
    .inbox_woken();
    session.looped = session.looped.take().map(|looped| looped.idle_exit(idle));
    session
}

type Finished = mpsc::Receiver<(Loop, Result<Option<TurnOutcome>, Error>)>;

/// Sends a prompt and runs one turn on its own thread.
fn start(session: &mut Session) -> Finished {
    session.inbox.send(delivery("go")).unwrap();
    run_turn(session)
}

/// Runs one turn on its own thread.
fn run_turn(session: &mut Session) -> Finished {
    let mut looped = session.looped.take().unwrap();
    let (done, finished) = mpsc::channel();
    let turn = thread::spawn(move || {
        let outcome = looped.turn();
        let _sent = done.send((looped, outcome));
    });
    session.turn_thread = Some(turn.thread().id());
    finished
}

/// Waits for the turn `start` started, putting the loop back.
#[track_caller]
fn finish(session: &mut Session, finished: &Finished) -> Option<TurnOutcome> {
    let (looped, outcome) = Deadline::after(DEADLINE)
        .recv(finished)
        .expect("the turn ended in time");
    session.looped = Some(looped);
    outcome.unwrap()
}

/// Asserts the turn has not ended.
fn still_running(finished: &Finished) {
    assert!(finished.try_recv().is_err(), "the turn has not ended");
}

/// An ack that reports how its command was answered.
fn acked() -> (Ack, mpsc::Receiver<contract::inbox::Answer>) {
    let (tx, rx) = mpsc::channel();
    let ack = Ack(Box::new(move |answered| {
        let _sent = tx.send(answered);
    }));
    (ack, rx)
}

/// Sends `answer` to `request`, and returns where its answer arrives.
fn send_reply(
    session: &Session,
    request: &str,
    answer: Value,
) -> mpsc::Receiver<contract::inbox::Answer> {
    let (ack, rx) = acked();
    let reply = Reply {
        request_id: RequestId(request.into()),
        answer: serde_json::from_value::<ReplyAnswer>(answer).unwrap(),
    };
    session.inbox.send(Delivery::Reply(reply, ack)).unwrap();
    rx
}

/// A reply that fits `questions()`.
fn main_branch() -> Value {
    json!({"answers": [{"labels": ["main"]}]})
}

fn request_id(line: &Envelope) -> String {
    line.payload["request_id"].as_str().unwrap().to_owned()
}

fn no_resolution(tap: &Tap) {
    assert!(
        tap.pending()
            .iter()
            .all(|line| line.kind() != EventKind::InteractionResolved),
        "the form is still pending"
    );
}

/// Writes `fiber_exited` as the process does at exit, and returns every
/// line of the session through it.
fn exit(session: &mut Session, signal: Option<i32>) -> Vec<Envelope> {
    r#loop::fiber_exited(
        &session.log,
        session.looped.as_ref().unwrap().summary(),
        Ok(()),
        false,
        signal,
    )
    .unwrap();
    session.events_until("fiber_exited", |line| line.kind() == EventKind::FiberExited)
}

/// The first reply's one tool call: the tail after [`support::OPENING`]
/// and [`support::STEP`] open the turn.
const FIRST_CALL: &[&str] = &[
    "assistant_message_started",
    "assistant_message_delta",
    "tool_call_arguments_delta",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
];

/// The first reply's two tool calls: the tail after [`support::OPENING`]
/// and [`support::STEP`] open the turn.
const TWO_CALLS: &[&str] = &[
    "assistant_message_started",
    "assistant_message_delta",
    "tool_call_arguments_delta",
    "tool_call_arguments_delta",
    "tool_call_requested",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
];

/// The second step, which says "Done.".
const DONE: &[&str] = &[
    "step_started",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];

/// Waits until the step parks at `at`, then advances the clock to 1 ms
/// before it and checks the step waits again with the form pending, then
/// to `at`.
fn idle_passes(session: &Session, tap: &Tap, finished: &Finished, at: Instant) {
    let clock = Arc::clone(&session.clock);
    let left = at
        .duration_since(clock.now())
        .saturating_sub(Duration::from_millis(1));
    let mark = clock.advance_when_parked(
        Some(at),
        session.turn_thread,
        left,
        &Deadline::after(DEADLINE),
    );
    assert!(
        clock.await_parked_since(&mark, Some(at), fakes::Deadline::after(DEADLINE)),
        "1 ms before it, the step waits again"
    );
    no_resolution(tap);
    still_running(finished);
    clock.advance_when_parked(
        Some(at),
        session.turn_thread,
        Duration::from_millis(1),
        &Deadline::after(DEADLINE),
    );
}

/// Advances a step parked with no deadline by `by`, returning the mark.
#[track_caller]
fn advance_step(session: &Session, by: Duration) -> Mark {
    session
        .clock
        .advance_when_parked(None, session.turn_thread, by, &Deadline::after(DEADLINE))
}

/// Whether the loop thread settles into a wait on the clock, rather than
/// spinning: a park caught by a zero advance is followed by another park.
fn settles(session: &Session) -> bool {
    let mark = advance_step(session, Duration::ZERO);
    session
        .clock
        .await_parked_since(&mark, None, fakes::Deadline::after(DEADLINE))
}

#[test]
fn the_idle_delay_exits_on_a_form_that_is_the_steps_only_call() {
    let former = Arc::new(Former::new());
    let mut session = session(&["former"], vec![former.clone()], Some(IDLE));
    let tap = Tap::new(&session.log);
    let at = session.clock.now() + IDLE;
    let finished = start(&mut session);
    let requested = tap.wait_for("interaction_requested");
    assert_eq!(requested.payload["resumes"], true);
    idle_passes(&session, &tap, &finished, at);

    assert_eq!(finish(&mut session, &finished), None);
    let lines = exit(&mut session, None);
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            OPENING,
            STEP,
            FIRST_CALL,
            &["tool_call_started", "interaction_requested", "fiber_exited"],
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let exited = of_kind(&lines, "fiber_exited")[0];
    assert_eq!(exited.payload["suspended_on"], request_id(&requested));
    assert_eq!(former.runs().len(), 1);
}

#[test]
fn a_rejected_reply_does_not_move_the_idle_deadline() {
    let mut session = session(&["former"], vec![Arc::new(Former::new())], Some(IDLE));
    let clock = Arc::clone(&session.clock);
    let tap = Tap::new(&session.log);
    let at = clock.now() + IDLE;
    let finished = start(&mut session);
    let request = request_id(&tap.wait_for("interaction_requested"));
    clock.advance_when_parked(
        Some(at),
        session.turn_thread,
        IDLE / 2,
        &Deadline::after(DEADLINE),
    );
    let mark = clock
        .mark_parked(at, fakes::Deadline::after(DEADLINE))
        .expect("the step waits again");
    let answered = answer_value(&session, &request, json!({"confirmed": true}));
    assert_eq!(answered.unwrap_err().code, ErrorCode::InvalidArguments);
    assert!(
        clock.await_parked_since(&mark, Some(at), fakes::Deadline::after(DEADLINE)),
        "after the rejected reply the step waits until the same deadline"
    );
    idle_passes(&session, &tap, &finished, at);

    assert_eq!(finish(&mut session, &finished), None);
    let lines = exit(&mut session, None);
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            OPENING,
            STEP,
            FIRST_CALL,
            &["tool_call_started", "interaction_requested", "fiber_exited"],
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        of_kind(&lines, "fiber_exited")[0].payload["suspended_on"],
        request
    );
    assert!(of_kind(&lines, "interaction_resolved").is_empty());
}

/// Runs a step whose form comes before a call of `later`, and checks the
/// step still waits for the answer past the idle delay, then writes both
/// completions in request order.
#[track_caller]
fn waits_past_the_idle_delay(later: &'static str) {
    let other = Arc::new(TestTool::reads(later, "read"));
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(Former::new()), other.clone()];
    let mut session = session(&["former", later], tools, Some(IDLE));
    let clock = Arc::clone(&session.clock);
    let tap = Tap::new(&session.log);
    let finished = start(&mut session);
    let request = request_id(&tap.wait_for("interaction_requested"));
    let mark = advance_step(&session, IDLE * 2);
    assert!(
        clock.await_parked_since(&mark, None, fakes::Deadline::after(DEADLINE)),
        "past the idle delay the step still waits with no deadline"
    );
    // A stale reply is answered from the step's wait, after the advance.
    let stale = answer_value(&session, "r_nope", main_branch());
    assert_eq!(stale.unwrap_err().code, ErrorCode::StaleRequest);
    still_running(&finished);
    no_resolution(&tap);
    assert_eq!(answer_value(&session, &request, main_branch()), Ok(None));

    assert_eq!(
        finish(&mut session, &finished),
        Some(TurnOutcome::Completed)
    );
    let lines = session.lines();
    // A call that fails its schema never starts: only `reads` writes the
    // second `tool_call_started`.
    let mut middle = vec!["tool_call_started"];
    if later == "reads" {
        middle.push("tool_call_started");
    }
    middle.extend([
        "interaction_requested",
        "interaction_resolved",
        "tool_call_completed",
        "tool_call_completed",
    ]);
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[OPENING, STEP, TWO_CALLS, &middle, DONE].concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let requested = of_kind(&lines, "tool_call_requested");
    let completed: Vec<_> = of_kind(&lines, "tool_call_completed")
        .iter()
        .map(|line| line.action_id.clone())
        .collect();
    let asked: Vec<_> = requested
        .iter()
        .map(|line| line.action_id.clone())
        .collect();
    assert_eq!(completed, asked, "completions in request order");
    assert_eq!(of_kind(&lines, "interaction_resolved").len(), 1);
    let ran = usize::from(later == "reads");
    assert_eq!(other.ran().len(), ran);
}

#[test]
fn a_form_before_a_call_that_ran_waits_for_its_answer_past_the_idle_delay() {
    waits_past_the_idle_delay("reads");
}

#[test]
fn a_form_before_a_call_that_failed_waits_for_its_answer_past_the_idle_delay() {
    waits_past_the_idle_delay("unread");
}

#[test]
fn the_idle_delay_counts_from_when_the_earlier_call_completes() {
    let (waits, gate) = blocker("waits");
    let tools: Vec<Arc<dyn Tool>> = vec![waits, Arc::new(Former::new())];
    let mut session = session(&["waits", "former"], tools, Some(IDLE));
    let clock = Arc::clone(&session.clock);
    let tap = Tap::new(&session.log);
    let finished = start(&mut session);
    let request = request_id(&tap.wait_for("interaction_requested"));
    let mark = advance_step(&session, IDLE);
    assert!(
        clock.await_parked_since(&mark, None, fakes::Deadline::after(DEADLINE)),
        "the advance leaves the step waiting with no deadline"
    );
    gate.open();
    tap.wait_for("tool_call_completed");
    let at = clock.now() + IDLE;
    idle_passes(&session, &tap, &finished, at);

    assert_eq!(finish(&mut session, &finished), None);
    gate.check("waits");
    let lines = exit(&mut session, None);
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            OPENING,
            STEP,
            TWO_CALLS,
            &[
                "tool_call_started",
                "tool_call_started",
                "interaction_requested",
                "tool_call_completed",
                "fiber_exited",
            ],
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        of_kind(&lines, "fiber_exited")[0].payload["suspended_on"],
        request
    );
}

#[test]
fn a_running_job_keeps_a_pending_form_from_going_idle() {
    let mut session = session(&["former"], vec![Arc::new(Former::new())], Some(IDLE));
    let jobs = Arc::new(StubJobs::new([JobId("j_1".into())]));
    let looped = session.looped.take().unwrap();
    session.looped = Some(looped.jobs(Arc::clone(&jobs) as Arc<dyn Jobs>));
    let clock = Arc::clone(&session.clock);
    let tap = Tap::new(&session.log);
    let finished = start(&mut session);
    let request = request_id(&tap.wait_for("interaction_requested"));
    let mark = advance_step(&session, IDLE * 2);
    assert!(
        clock.await_parked_since(&mark, None, fakes::Deadline::after(DEADLINE)),
        "past the idle delay the step still waits with no deadline"
    );
    still_running(&finished);
    no_resolution(&tap);
    // The job ends: the delay counts from the wait that sees it.
    jobs.set_running([]);
    session.inbox.send(Delivery::Cancelled).unwrap();
    let at = clock.now() + IDLE;
    // The step re-parks at the deadline only after it sees the wake, so
    // wait for that park before advancing to it.
    assert!(
        session
            .clock
            .await_parked(at, fakes::Deadline::after(DEADLINE)),
        "the step waits until the idle deadline after the job ends"
    );
    idle_passes(&session, &tap, &finished, at);

    assert_eq!(finish(&mut session, &finished), None);
    let lines = exit(&mut session, None);
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            OPENING,
            STEP,
            FIRST_CALL,
            &["tool_call_started", "interaction_requested", "fiber_exited"],
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        of_kind(&lines, "fiber_exited")[0].payload["suspended_on"],
        request
    );
}

#[test]
fn a_shutdown_leaves_a_form_pending_when_it_is_the_last_call_without_a_result() {
    let (waits, gate) = blocker("waits");
    let tools: Vec<Arc<dyn Tool>> = vec![waits, Arc::new(Former::new())];
    let mut session = session(&["waits", "former"], tools, Some(IDLE));
    let tap = Tap::new(&session.log);
    let finished = start(&mut session);
    let request = request_id(&tap.wait_for("interaction_requested"));
    session.cancel.shutdown(143);
    assert!(
        settles(&session),
        "the step waits for the earlier call to stop"
    );
    gate.open();

    assert_eq!(finish(&mut session, &finished), None);
    gate.check("waits");
    let lines = exit(&mut session, Some(143));
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            OPENING,
            STEP,
            TWO_CALLS,
            &[
                "tool_call_started",
                "tool_call_started",
                "interaction_requested",
                "tool_call_completed",
                "fiber_exited",
            ],
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        of_kind(&lines, "tool_call_completed")[0].payload["status"],
        "cancelled"
    );
    assert_eq!(
        of_kind(&lines, "fiber_exited")[0].payload["suspended_on"],
        request
    );
}

#[test]
fn a_shutdown_resolves_a_form_with_a_later_call_without_a_result() {
    let (waits, gate) = blocker("waits");
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(Former::new()), waits];
    let mut session = session(&["former", "waits"], tools, Some(IDLE));
    let tap = Tap::new(&session.log);
    let finished = start(&mut session);
    tap.wait_for("interaction_requested");
    session.cancel.shutdown(143);
    let resolved = tap.wait_for("interaction_resolved");
    assert_eq!(resolved.payload["by"], "fiber");
    assert_eq!(resolved.payload["declined"], true);
    gate.open();

    assert_eq!(
        finish(&mut session, &finished),
        Some(TurnOutcome::Interrupted)
    );
    gate.check("waits");
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            OPENING,
            STEP,
            TWO_CALLS,
            &[
                "tool_call_started",
                "tool_call_started",
                "interaction_requested",
                "interaction_resolved",
                "tool_call_completed",
                "tool_call_completed",
                "turn_completed",
            ],
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let completed = of_kind(&lines, "tool_call_completed");
    assert_eq!(completed[0].payload["status"], "cancelled");
    assert_eq!(completed[1].payload["status"], "cancelled");
}

#[test]
fn a_cancel_resolves_a_form_that_is_the_last_call_without_a_result() {
    let (waits, gate) = blocker("waits");
    let tools: Vec<Arc<dyn Tool>> = vec![waits, Arc::new(Former::new())];
    let mut session = session(&["waits", "former"], tools, Some(IDLE));
    let tap = Tap::new(&session.log);
    let finished = start(&mut session);
    tap.wait_for("interaction_requested");
    assert!(session.cancel.cancel());
    let resolved = tap.wait_for("interaction_resolved");
    assert_eq!(resolved.payload["by"], "fiber");
    assert_eq!(resolved.payload["declined"], true);
    gate.open();

    assert_eq!(
        finish(&mut session, &finished),
        Some(TurnOutcome::Interrupted)
    );
    gate.check("waits");
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            OPENING,
            STEP,
            TWO_CALLS,
            &[
                "tool_call_started",
                "tool_call_started",
                "interaction_requested",
                "interaction_resolved",
                "tool_call_completed",
                "tool_call_completed",
                "turn_completed",
            ],
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let completed = of_kind(&lines, "tool_call_completed");
    assert_eq!(completed[1].payload["status"], "cancelled");
    assert_eq!(
        completed[1].payload["content"],
        json!([{"type": "text", "text": "declined"}])
    );
}

#[test]
fn a_cancel_resolves_a_form_that_is_the_steps_only_call() {
    let mut session = session(&["former"], vec![Arc::new(Former::new())], Some(IDLE));
    let tap = Tap::new(&session.log);
    let finished = start(&mut session);
    tap.wait_for("interaction_requested");
    assert!(session.cancel.cancel());

    assert_eq!(
        finish(&mut session, &finished),
        Some(TurnOutcome::Interrupted)
    );
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            OPENING,
            STEP,
            FIRST_CALL,
            &[
                "tool_call_started",
                "interaction_requested",
                "interaction_resolved",
                "tool_call_completed",
                "turn_completed",
            ],
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        of_kind(&lines, "interaction_resolved")[0].payload["by"],
        "fiber"
    );
}

#[test]
fn without_an_idle_delay_a_form_waits_a_day_for_its_answer() {
    let mut session = session(&["former"], vec![Arc::new(Former::new())], None);
    let clock = Arc::clone(&session.clock);
    let tap = Tap::new(&session.log);
    let finished = start(&mut session);
    let request = request_id(&tap.wait_for("interaction_requested"));
    let mark = advance_step(&session, Duration::from_secs(24 * 60 * 60));
    assert!(
        clock.await_parked_since(&mark, None, fakes::Deadline::after(DEADLINE)),
        "a day later the step still waits with no deadline"
    );
    still_running(&finished);
    no_resolution(&tap);
    assert_eq!(answer_value(&session, &request, main_branch()), Ok(None));

    assert_eq!(
        finish(&mut session, &finished),
        Some(TurnOutcome::Completed)
    );
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            OPENING,
            STEP,
            FIRST_CALL,
            &[
                "tool_call_started",
                "interaction_requested",
                "interaction_resolved",
                "tool_call_completed",
            ],
            DONE,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        of_kind(&lines, "tool_call_completed")[0].payload["content"],
        json!([{"type": "text", "text": "{\"answers\":[{\"labels\":[\"main\"]}]}"}])
    );
}

#[test]
fn an_ask_that_does_not_suspend_keeps_the_session_past_the_idle_delay() {
    let mut session = session(&["former"], vec![Arc::new(Former::plain())], Some(IDLE));
    let clock = Arc::clone(&session.clock);
    let tap = Tap::new(&session.log);
    let finished = start(&mut session);
    let requested = tap.wait_for("interaction_requested");
    assert!(requested.payload.get("resumes").is_none());
    let mark = advance_step(&session, IDLE * 2);
    assert!(
        clock.await_parked_since(&mark, None, fakes::Deadline::after(DEADLINE)),
        "past the idle delay the step still waits with no deadline"
    );
    let stale = answer_value(&session, "r_nope", main_branch());
    assert_eq!(stale.unwrap_err().code, ErrorCode::StaleRequest);
    still_running(&finished);
    no_resolution(&tap);
    let request = request_id(&requested);
    assert_eq!(answer_value(&session, &request, main_branch()), Ok(None));
    assert_eq!(
        finish(&mut session, &finished),
        Some(TurnOutcome::Completed)
    );
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            OPENING,
            STEP,
            FIRST_CALL,
            &[
                "tool_call_started",
                "interaction_requested",
                "interaction_resolved",
                "tool_call_completed",
            ],
            DONE,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

/// A session shut down on its form, the form's `interaction_requested`,
/// and the lines through `fiber_exited`.
type ShutDown = (Session, Envelope, Vec<Envelope>);

/// Runs a session whose only call is `former`'s form until the step waits
/// on the pending form, then shuts it down. A question with no timeout
/// lives like a pending approval, so the shutdown alone ends the step
/// with the form still pending; the idle delay never fires. Returns the
/// session, the form's `interaction_requested`, and the lines through
/// `fiber_exited`.
#[track_caller]
fn shut_down_on_form(former: &Arc<Former>) -> ShutDown {
    let mut session = session(&["former"], vec![former.clone()], Some(IDLE));
    let tap = Tap::new(&session.log);
    let at = session.clock.now() + IDLE;
    let finished = start(&mut session);
    let requested = tap.wait_for("interaction_requested");
    assert!(
        session
            .clock
            .await_parked(at, fakes::Deadline::after(DEADLINE)),
        "the step waits on the pending form"
    );
    session.cancel.shutdown(143);
    assert_eq!(finish(&mut session, &finished), None);
    let lines = exit(&mut session, Some(143));
    (session, requested, lines)
}

#[test]
fn a_shutdown_leaves_a_form_that_is_the_steps_only_call_pending() {
    let former = Arc::new(Former::new());
    let (_session, requested, lines) = shut_down_on_form(&former);
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            OPENING,
            STEP,
            FIRST_CALL,
            &["tool_call_started", "interaction_requested", "fiber_exited"],
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert!(
        of_kind(&lines, "interaction_resolved").is_empty(),
        "the form stays pending"
    );
    assert!(
        of_kind(&lines, "tool_call_completed").is_empty(),
        "the call never completes"
    );
    let exited = of_kind(&lines, "fiber_exited")[0];
    assert_eq!(exited.payload["exit_code"], 143);
    assert_eq!(exited.payload["suspended_on"], request_id(&requested));
    assert_eq!(requested.payload["resumes"], true);
    assert_eq!(former.runs().len(), 1);
}

#[test]
fn a_reply_after_a_shutdown_answers_the_form_raised_again() {
    let former = Arc::new(Former::new());
    let (mut session, requested, _) = shut_down_on_form(&former);
    session.resume(vec![former.clone()]);
    let tap = Tap::new(&session.log);
    let finished = run_turn(&mut session);
    let raised = tap.wait_for("interaction_requested");
    assert_eq!(raised.payload, requested.payload, "the same request");
    let request = request_id(&raised);
    assert_eq!(answer_value(&session, &request, main_branch()), Ok(None));
    assert_eq!(
        finish(&mut session, &finished),
        Some(TurnOutcome::Completed)
    );
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            RERAISED,
            &["interaction_resolved", "tool_call_completed"],
            DONE,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        of_kind(&lines, "interaction_resolved")[0].payload["by"],
        "person"
    );
    assert_eq!(
        of_kind(&lines, "tool_call_completed")[0].payload["status"],
        "completed"
    );
    assert_eq!(former.runs().len(), 2);
}

/// Runs a session whose only call is `former`'s form until the idle delay
/// exits it, and returns it with the form's `interaction_requested`. The
/// lines through that line are read; the rest are not.
#[track_caller]
fn suspended_on_form(former: &Arc<Former>) -> (Session, Envelope) {
    let mut session = session(&["former"], vec![former.clone()], Some(IDLE));
    let tap = Tap::new(&session.log);
    let at = session.clock.now() + IDLE;
    let finished = start(&mut session);
    let requested = tap.wait_for("interaction_requested");
    session.clock.advance_when_parked(
        Some(at),
        session.turn_thread,
        IDLE,
        &Deadline::after(DEADLINE),
    );
    assert_eq!(finish(&mut session, &finished), None);
    session.events_until("the form's request", |line| {
        line.kind() == EventKind::InteractionRequested
    });
    (session, requested)
}

/// As [`suspended_on_form`], then `fiber_exited` and a resume with
/// `former`.
#[track_caller]
fn resumed_on_form(former: &Arc<Former>) -> (Session, Envelope) {
    let (mut session, requested) = suspended_on_form(former);
    exit(&mut session, None);
    session.resume(vec![former.clone()]);
    (session, requested)
}

/// The call that raised `requested`.
fn action_of(requested: &Envelope) -> String {
    requested.payload["action_ids"][0]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The finishing turn's lines up to its call's completion: a new process,
/// and the request raised again.
const RERAISED: &[&str] = &["fiber_started", "preamble_built", "interaction_requested"];

#[test]
fn a_reply_held_before_the_resume_answers_the_form_raised_again() {
    let former = Arc::new(Former::new());
    let (mut session, requested) = resumed_on_form(&former);
    let request = request_id(&requested);
    let replied = send_reply(&session, &request, main_branch());
    let finished = run_turn(&mut session);

    assert_eq!(
        finish(&mut session, &finished),
        Some(TurnOutcome::Completed)
    );
    assert_eq!(Deadline::after(DEADLINE).recv(&replied).unwrap(), Ok(None));
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            RERAISED,
            &["interaction_resolved", "tool_call_completed"],
            DONE,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let raised = of_kind(&lines, "interaction_requested")[0];
    assert_eq!(raised.payload, requested.payload, "the same request");
    let resolved = of_kind(&lines, "interaction_resolved")[0];
    assert_eq!(resolved.payload["by"], "person");
    assert_eq!(resolved.payload["request_id"], request.as_str());
    let completed = of_kind(&lines, "tool_call_completed")[0];
    assert_eq!(completed.payload["status"], "completed");
    let runs = former.runs();
    assert_eq!(runs.len(), 2, "the call ran again");
    assert_eq!(runs[0], runs[1], "with the same arguments");
}

#[test]
fn the_rebuilt_conversation_holds_the_form_call_once_then_its_result() {
    let former = Arc::new(Former::new());
    let (mut session, requested) = resumed_on_form(&former);
    let replied = send_reply(&session, &request_id(&requested), main_branch());
    let finished = run_turn(&mut session);
    assert_eq!(
        finish(&mut session, &finished),
        Some(TurnOutcome::Completed)
    );
    assert_eq!(Deadline::after(DEADLINE).recv(&replied).unwrap(), Ok(None));

    let action = action_of(&requested);
    let request = session.requests().pop().unwrap();
    let calls: Vec<usize> = request
        .conversation
        .iter()
        .enumerate()
        .filter(|(_, input)| {
            matches!(input, Input::ToolCall { action_id, .. } if action_id.0 == action)
        })
        .map(|(at, _)| at)
        .collect();
    assert_eq!(calls.len(), 1, "the call once");
    match request.conversation.get(calls[0] + 1) {
        Some(Input::ToolResult {
            action_id, text, ..
        }) => {
            assert_eq!(action_id.0, action);
            assert_eq!(text, "{\"answers\":[{\"labels\":[\"main\"]}]}");
        }
        other => panic!("the call's result follows it, not {other:?}"),
    }
}

#[test]
fn a_reply_after_the_form_is_raised_again_answers_it() {
    let former = Arc::new(Former::new());
    let (mut session, requested) = resumed_on_form(&former);
    let tap = Tap::new(&session.log);
    let finished = run_turn(&mut session);
    let raised = tap.wait_for("interaction_requested");
    assert_eq!(raised.payload, requested.payload);
    let request = request_id(&raised);
    assert_eq!(answer_value(&session, &request, main_branch()), Ok(None));

    assert_eq!(
        finish(&mut session, &finished),
        Some(TurnOutcome::Completed)
    );
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            RERAISED,
            &["interaction_resolved", "tool_call_completed"],
            DONE,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(former.runs().len(), 2);
}

#[test]
fn the_idle_delay_in_the_finishing_turn_suspends_on_the_same_request() {
    let former = Arc::new(Former::new());
    let (mut session, requested) = resumed_on_form(&former);
    session.looped = session
        .looped
        .take()
        .map(|looped| looped.idle_exit(Some(IDLE)));
    let tap = Tap::new(&session.log);
    let at = session.clock.now() + IDLE;
    let finished = run_turn(&mut session);
    tap.wait_for("interaction_requested");
    // The raised-again step settles at the deadline after it asks, so wait
    // for that park before advancing to it.
    assert!(
        session
            .clock
            .await_parked(at, fakes::Deadline::after(DEADLINE)),
        "the finishing step waits until the idle deadline"
    );
    idle_passes(&session, &tap, &finished, at);

    assert_eq!(finish(&mut session, &finished), None);
    let lines = exit(&mut session, None);
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[RERAISED, &["fiber_exited"]].concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        of_kind(&lines, "fiber_exited")[0].payload["suspended_on"],
        request_id(&requested)
    );
}

#[test]
fn a_shutdown_in_the_finishing_turn_suspends_on_the_same_request() {
    let former = Arc::new(Former::new());
    let (mut session, requested) = resumed_on_form(&former);
    session.looped = session
        .looped
        .take()
        .map(|looped| looped.idle_exit(Some(IDLE)));
    let at = session.clock.now() + IDLE;
    let tap = Tap::new(&session.log);
    let finished = run_turn(&mut session);
    tap.wait_for("interaction_requested");
    // The raised-again line is written before the call's worker asks,
    // so only the step waiting on the pending form proves the call
    // asked and the loop pended it. The shutdown alone ends the step.
    assert!(
        session
            .clock
            .await_parked(at, fakes::Deadline::after(DEADLINE)),
        "the finishing step waits on the pending form"
    );
    session.cancel.shutdown(143);
    assert_eq!(finish(&mut session, &finished), None);
    let lines = exit(&mut session, Some(143));
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[RERAISED, &["fiber_exited"]].concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert!(
        of_kind(&lines, "interaction_resolved").is_empty(),
        "the form stays pending"
    );
    assert!(
        of_kind(&lines, "tool_call_completed").is_empty(),
        "the call never completes"
    );
    let exited = of_kind(&lines, "fiber_exited")[0];
    assert_eq!(exited.payload["suspended_on"], request_id(&requested));
    assert_eq!(exited.payload["exit_code"], 143);
    assert_eq!(former.runs().len(), 2);
}

#[test]
fn a_close_held_before_the_resume_ends_the_finishing_turn_with_the_questions() {
    let former = Arc::new(Former::new());
    let (mut session, _) = resumed_on_form(&former);
    let (ack, closed) = acked();
    session.inbox.send(Delivery::Close(ack)).unwrap();
    let finished = run_turn(&mut session);

    assert_eq!(
        finish(&mut session, &finished),
        Some(TurnOutcome::Completed)
    );
    assert_eq!(Deadline::after(DEADLINE).recv(&closed).unwrap(), Ok(None));
    let lines = session.lines();
    ends_on_the_questions(&lines);
}

/// Asserts the finishing turn raised the request again, Fiber declined it,
/// and the turn ended on the call's questions.
fn ends_on_the_questions(lines: &[Envelope]) {
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(lines),
        &[
            RERAISED,
            &[
                "interaction_resolved",
                "tool_call_completed",
                "turn_completed",
            ],
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved = of_kind(lines, "interaction_resolved")[0];
    assert_eq!(resolved.payload["by"], "fiber");
    assert_eq!(resolved.payload["declined"], true);
    let completed = of_kind(lines, "tool_call_completed")[0];
    assert_eq!(completed.payload["status"], "completed");
    assert_eq!(
        completed.payload["content"],
        json!([{"type": "text", "text": SENT}])
    );
    let asked = &completed.payload["control"]["questions"];
    assert_eq!(*asked, questions()["questions"]);
    let ended = of_kind(lines, "turn_completed")[0];
    assert_eq!(ended.payload["questions"], *asked);
}

#[test]
fn a_headless_resume_declines_the_form_and_runs_its_prompt_next() {
    let former = Arc::new(Former::new());
    let (mut session, _) = resumed_on_form(&former);
    session.looped = session.looped.take().map(|looped| looped.answerable(false));
    session.inbox.send(delivery("next")).unwrap();
    let finished = run_turn(&mut session);
    assert_eq!(
        finish(&mut session, &finished),
        Some(TurnOutcome::Completed)
    );
    ends_on_the_questions(&session.lines());

    let finished = run_turn(&mut session);
    assert_eq!(
        finish(&mut session, &finished),
        Some(TurnOutcome::Completed)
    );
    let lines = session.lines();
    let event_kinds = kinds(&lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds[..1],
        &[EventKind::TurnStarted],
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_kinds_multiset(
        &(event_kinds[1..]
            .iter()
            .map(|kind| kind.name())
            .collect::<Vec<_>>()),
        DONE,
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(former.runs().len(), 2);
}

#[test]
fn a_cancel_in_the_finishing_turn_declines_the_form() {
    let former = Arc::new(Former::new());
    let (mut session, _) = resumed_on_form(&former);
    let tap = Tap::new(&session.log);
    let finished = run_turn(&mut session);
    tap.wait_for("interaction_requested");
    assert!(session.cancel.cancel());

    assert_eq!(
        finish(&mut session, &finished),
        Some(TurnOutcome::Interrupted)
    );
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            RERAISED,
            &[
                "interaction_resolved",
                "tool_call_completed",
                "turn_completed",
            ],
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        of_kind(&lines, "interaction_resolved")[0].payload["by"],
        "fiber"
    );
    assert_eq!(
        of_kind(&lines, "tool_call_completed")[0].payload["status"],
        "cancelled"
    );
}

/// Appends a line of `kind` with `payload` under the suspended turn.
fn append(session: &Session, like: &Envelope, kind: &str, payload: Value, action: Option<&str>) {
    let mut line = like.clone();
    line.kind = EventKind::from_name(kind);
    line.payload = payload.as_object().unwrap().clone();
    let event = Event::from_envelope(&line).unwrap().unwrap();
    let action = action.map(|action| ActionId(action.into()));
    session
        .log
        .append(&event, like.turn_id.clone(), action)
        .unwrap();
}

/// Suspends on a form, lets `edit` append lines and name the request
/// `fiber_exited` names, then resumes and runs a prompt: the session
/// resumes as cut short, and the form's call never runs again.
#[track_caller]
fn resumes_as_cut_short(edit: impl FnOnce(&Session, &Envelope) -> String) {
    let former = Arc::new(Former::new());
    let (mut session, requested) = suspended_on_form(&former);
    let named = edit(&session, &requested);
    let usage = json!({
        "tokens": {"input": 0, "cache_read": 0, "cache_write": {}, "output": 0},
        "cost": 0,
        "subscription_cost": 0,
    });
    let exited = json!({"exit_code": 0, "usage": usage, "suspended_on": named});
    let mut like = requested.clone();
    like.turn_id = None;
    append(&session, &like, "fiber_exited", exited, None);
    session.events_until("fiber_exited", |line| line.kind() == EventKind::FiberExited);
    session.resume(vec![former.clone()]);
    session.inbox.send(delivery("next")).unwrap();
    let finished = run_turn(&mut session);

    assert_eq!(
        finish(&mut session, &finished),
        Some(TurnOutcome::Completed)
    );
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[&["fiber_started", "preamble_built", "turn_started"], DONE].concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert!(
        of_kind(&lines, "interaction_requested").is_empty(),
        "nothing is raised again"
    );
    assert_eq!(former.runs().len(), 1, "the call never runs again");
}

/// A copy of `requested` under `id`, changed by `change`, appended.
fn copied(
    session: &Session,
    requested: &Envelope,
    id: &str,
    change: impl FnOnce(&mut Value),
) -> String {
    let mut payload = Value::Object(requested.payload.clone());
    payload["request_id"] = json!(id);
    change(&mut payload);
    append(session, requested, "interaction_requested", payload, None);
    id.to_owned()
}

#[test]
fn a_request_not_logged_resumes_is_not_raised_again() {
    resumes_as_cut_short(|session, requested| {
        copied(session, requested, "r_plain", |payload| {
            payload.as_object_mut().unwrap().remove("resumes");
        })
    });
}

#[test]
fn a_request_naming_two_calls_is_not_raised_again() {
    resumes_as_cut_short(|session, requested| {
        let action = action_of(requested);
        copied(session, requested, "r_two", |payload| {
            payload["action_ids"] = json!([action, "a_other"]);
        })
    });
}

#[test]
fn a_request_an_extension_raised_is_not_raised_again() {
    resumes_as_cut_short(|session, requested| {
        copied(session, requested, "r_ext", |payload| {
            payload["extension"] = json!("fiber.test/notes");
        })
    });
}

#[test]
fn a_resolved_request_is_not_raised_again() {
    resumes_as_cut_short(|session, requested| {
        let request = request_id(requested);
        let resolved = json!({"request_id": request, "by": "fiber", "declined": true});
        append(session, requested, "interaction_resolved", resolved, None);
        request
    });
}

#[test]
fn a_request_whose_call_completed_is_not_raised_again() {
    resumes_as_cut_short(|session, requested| {
        let action = action_of(requested);
        let completed = json!({"status": "completed", "content": []});
        append(
            session,
            requested,
            "tool_call_completed",
            completed,
            Some(&action),
        );
        request_id(requested)
    });
}

#[test]
fn a_request_whose_turn_completed_is_not_raised_again() {
    resumes_as_cut_short(|session, requested| {
        let ended = json!({"outcome": "interrupted"});
        append(session, requested, "turn_completed", ended, None);
        request_id(requested)
    });
}

#[test]
fn a_request_whose_call_never_started_is_not_raised_again() {
    resumes_as_cut_short(|session, requested| {
        let call = json!({"name": "former", "arguments": questions()});
        append(
            session,
            requested,
            "tool_call_requested",
            call,
            Some("a_unstarted"),
        );
        copied(session, requested, "r_unstarted", |payload| {
            payload["action_ids"] = json!(["a_unstarted"]);
        })
    });
}

/// A dropped call's start, written by a notice claim, carries that call's
/// action and turn: the suspending form stands in for the resuming
/// `delegate_message` call, whose output never reaches `finish` because
/// the shutdown ends the step suspended.
#[test]
fn a_start_a_dropped_call_queued_is_written_by_the_notice_claim_under_its_action_and_turn() {
    use contract::events::{
        DelegateFinished, DelegateStarted, EventKind, JobCompleted, JobStarted, Outcome,
    };
    use contract::inbox::JobNotice;
    use contract::jobs::{JobRecord, Taken};
    use contract::shapes::{Tokens, Usage};

    let former = Arc::new(Former::new());
    let mut session = session(&["former"], vec![former], Some(IDLE));
    let tap = Tap::new(&session.log);
    let at = session.clock.now() + IDLE;
    session.inbox.send(delivery("go")).unwrap();
    // `run`, not `turn`: shutdown's settle runs only in `run`.
    let looped = session.looped.take().unwrap();
    let (done_tx, done_rx) = mpsc::channel();
    thread::spawn(move || {
        let _sent = done_tx.send(looped.run());
    });
    let started = tap.wait_for("tool_call_started");
    let action = started.action_id.clone().unwrap();
    let turn = started.turn_id.clone().unwrap();
    let requested = tap.wait_for("interaction_requested");
    // The call's id is only in the request's payload, not its envelope.
    assert_eq!(requested.action_id, None);
    assert_eq!(requested.payload["action_ids"], json!([action.0]));
    // Run 2's start, queued by the dropped call under its action.
    let job = "j_6666666666666666";
    let claims = Arc::new(AtomicUsize::new(0));
    let claim_counted = Arc::clone(&claims);
    let start = Taken {
        record: JobRecord::Started(JobStarted {
            job_id: JobId(job.into()),
            tool: Some("delegate_message".into()),
            extension: None,
            description: "resumed".into(),
            output_path: format!("artifacts/{job}.log"),

            pgid: None,
            start_time: None,
            kind: None,
        }),
        action: Some(action.clone()),
    };
    let delegate_start = Taken {
        record: JobRecord::DelegateStarted(DelegateStarted {
            job_id: JobId(job.into()),
            delegate_session_id: contract::SessionId::parse(
                ("s_d000000000000002".to_owned()).as_str(),
            )
            .expect("canonical session ID"),
            model: "fiber:fake/m".into(),
            workspace: "/w".into(),
            worktree: None,
            forked_from: None,
        }),
        action: Some(action.clone()),
    };
    session
        .inbox
        .send(Delivery::Job(JobNotice {
            completed: JobCompleted {
                job_id: JobId(job.into()),
                status: Outcome::Completed,
                error: None,
                process: None,
                output_tail: None,

                notice: None,
                changed_by: None,
                protected_paths: None,
            },
            claim: contract::inbox::Claim(Box::new(move || {
                claim_counted.fetch_add(1, Ordering::SeqCst);
                Some(vec![start.clone(), delegate_start.clone()])
            })),
            delegate: Some(DelegateFinished {
                job_id: JobId(job.into()),
                text: "Done.".into(),
                artifact: None,
                artifact_absolute: None,
                questions: None,
                usage: Usage {
                    tokens: Tokens {
                        input: 0,
                        cache_read: 0,
                        cache_write: std::collections::BTreeMap::new(),
                        output: 0,
                    },
                    cost: Some(0.0),
                    subscription_cost: 0.0,
                },
                worktree: None,

                changed_by: None,
                branches: None,
            }),
        }))
        .unwrap();
    assert!(
        session
            .clock
            .await_parked(at, fakes::Deadline::after(DEADLINE)),
        "the step waits on the pending form"
    );
    session.cancel.shutdown(143);
    let run = Deadline::after(DEADLINE)
        .recv(&done_rx)
        .expect("run returned");
    assert!(run.result.is_ok(), "{run:?}");
    // The run consumed the loop, so the exit reads its summary.
    r#loop::fiber_exited(&session.log, &run.summary, Ok(()), false, Some(143)).unwrap();
    let lines = session.events_until("fiber_exited", |line| line.kind() == EventKind::FiberExited);
    // No `tool_call_completed`: the output was dropped.
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            OPENING,
            STEP,
            FIRST_CALL,
            &[
                "tool_call_started",
                "interaction_requested",
                "job_started",
                "delegate_started",
                "delegate_finished",
                "job_completed",
                "fiber_exited",
            ],
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(claims.load(Ordering::SeqCst), 1, "the claim ran once");
    assert!(
        of_kind(&lines, "tool_call_completed").is_empty(),
        "the dropped output writes no completion"
    );
    let kinds_at = |kind: &str| of_kind(&lines, kind)[0].clone();
    let job_started = kinds_at("job_started");
    let delegate_started = kinds_at("delegate_started");
    // Both starts carry the dropped call's action and turn.
    assert_eq!(job_started.action_id.as_ref(), Some(&action));
    assert_eq!(job_started.turn_id.as_ref(), Some(&turn));
    assert_eq!(delegate_started.action_id.as_ref(), Some(&action));
    assert_eq!(delegate_started.turn_id.as_ref(), Some(&turn));
    // Run-end news keeps the writer's ids, as shutdown writes them.
    let finished = kinds_at("delegate_finished");
    assert_eq!(finished.action_id, None);
    assert_eq!(finished.turn_id, None);
    let completed = kinds_at("job_completed");
    assert_eq!(completed.action_id, None);
    assert_eq!(completed.turn_id, None);
}
