//! Driver commands the loop answers at its drain (`docs/invocation.md`,
//! "Driver commands" and "Lifecycle").

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code"
)]

use crate::support;

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use contract::commands::{Reply, ReplyAnswer};
use contract::events::{Decision, EventKind, TurnOutcome};
use contract::inbox::{Ack, Answer, Delivery};
use contract::provider::ToolDefinition;
use contract::rules::{Rule, RuleDecision, StandingRules};
use contract::shapes::{ContentPart, DeclaredEffects, Effect};
use contract::tool::{Bound, Cancel, Effects, EffectsError, Output, Tool};
use contract::{CommandId, Envelope, ErrorCode, RequestId};
use fakes::Deadline;
use fakes::Scripted;
use serde_json::{Map, Value, json};

use support::{
    Session, TestTool, accepted, allow, calls_reply, kinds, message, on_request, paris, rejected,
    reply_to, shell,
};

const BUSY: &str = "A turn is running; send `steer` to add to it.";
const CLOSING: &str = "The session is closing and takes no new turn.";
const STALE_STEER: &str = "That steering message was already applied, or was never queued.";
const STALE_REPLY: &str = "That request is no longer pending.";
const UNFIT: &str = "That answer does not fit the pending request.";

fn capture() -> (Ack, mpsc::Receiver<Answer>) {
    let (tx, rx) = mpsc::channel();
    (Ack(Box::new(move |answer| tx.send(answer).unwrap())), rx)
}

fn take(rx: &mpsc::Receiver<Answer>) -> Answer {
    rx.try_recv().expect("the command was answered")
}

/// A prompt whose acknowledgement records whether `turn_started` was already
/// in the log.
fn watched_prompt(text: &str, dir: &Path) -> (Delivery, mpsc::Receiver<(Answer, bool)>) {
    let dir = dir.to_path_buf();
    let (tx, rx) = mpsc::channel();
    let ack = Ack(Box::new(move |answer| {
        let saw = log::read(&dir)
            .unwrap()
            .iter()
            .any(|line| line.kind() == EventKind::TurnStarted);
        tx.send((answer, saw)).unwrap();
    }));
    (Delivery::Prompt(message(text), ack), rx)
}

fn steer_with(text: &str, ack: Ack) -> Delivery {
    Delivery::Steer(message(text), ack)
}

fn drop_of(text: &str, ack: Ack) -> Delivery {
    Delivery::SteerDrop(CommandId(format!("c_{text}")), ack)
}

fn allow_with_feedback() -> ReplyAnswer {
    ReplyAnswer::Approval {
        decision: Decision::Allow,
        feedback: Some("no".into()),
        remember: None,
    }
}

fn plain() -> Vec<EventKind> {
    [
        support::OPENING,
        support::STEP,
        support::REPLY,
        support::ENDED,
    ]
    .concat()
    .into_iter()
    .map(EventKind::from_name)
    .collect()
}

/// `tool_turn` with `steering_applied` at the start of its last step: the
/// drain lists the queued steer, the step clears the queue, then applies
/// the claimed snapshot.
fn applied(middle: &[&str]) -> Vec<EventKind> {
    let mut kinds = tool_turn(middle);
    let step = kinds
        .iter()
        .rposition(|kind| *kind == EventKind::StepStarted)
        .unwrap();
    for (at, kind) in ["steering_queue", "steering_queue", "steering_applied"]
        .into_iter()
        .enumerate()
    {
        kinds.insert(step + 1 + at, EventKind::from_name(kind));
    }
    kinds
}

/// A turn whose first reply calls `once` and whose second says "Done.", with
/// `middle` between the reply and the next step.
fn tool_turn(middle: &[&str]) -> Vec<EventKind> {
    let mut out = [
        support::OPENING,
        support::STEP,
        &[
            "assistant_message_started",
            "assistant_message_delta",
            "tool_call_arguments_delta",
            "tool_call_requested",
            "usage_recorded",
            "assistant_message_completed",
        ],
    ]
    .concat();
    out.extend(middle);
    out.extend([
        "step_started",
        "assistant_message_started",
        "assistant_message_delta",
        "assistant_message_delta",
        "text_completed",
        "usage_recorded",
        "assistant_message_completed",
        "turn_completed",
    ]);
    out.into_iter().map(EventKind::from_name).collect()
}

/// One call's send, run once the tool is joined and before the next drain.
type Job = Box<dyn FnOnce(mpsc::Sender<Delivery>) + Send>;

/// One call sends the next queued job. The inbox sender is installed after
/// the session exists, and before the turn runs.
struct SendTool {
    inbox: Arc<Mutex<Option<mpsc::Sender<Delivery>>>>,
    jobs: Mutex<VecDeque<Job>>,
}

impl SendTool {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inbox: Arc::new(Mutex::new(None)),
            jobs: Mutex::new(VecDeque::new()),
        })
    }

    fn install(&self, inbox: mpsc::Sender<Delivery>) {
        *self.inbox.lock().unwrap() = Some(inbox);
    }

    fn push(&self, job: impl FnOnce(mpsc::Sender<Delivery>) + Send + 'static) {
        self.jobs.lock().unwrap().push_back(Box::new(job));
    }
}

impl Tool for SendTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "once".into(),
            description: "Sends what the test queued.".into(),
            input_schema: json!({"type": "object", "additionalProperties": false}),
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

    fn run(&self, _: &Map<String, Value>, _: &dyn Cancel, _: &dyn contract::emit::Emit) -> Output {
        let inbox = self
            .inbox
            .lock()
            .unwrap()
            .clone()
            .expect("the inbox sender is installed");
        if let Some(job) = self.jobs.lock().unwrap().pop_front() {
            job(inbox);
        }
        Output {
            content: vec![ContentPart::Text { text: "ok".into() }],
            ..Output::default()
        }
    }

    fn bound(&self) -> Bound {
        Bound::DEFAULT
    }
}

fn once_session(script: Vec<Scripted>) -> (Arc<SendTool>, Session) {
    let tool = SendTool::new();
    let session = Session::with_tools(script, None, vec![Arc::clone(&tool) as Arc<dyn Tool>]);
    tool.install(session.inbox.clone());
    (tool, session)
}

fn ask_session(tool: Arc<TestTool>) -> Session {
    let session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool as Arc<dyn Tool>],
    );
    session.rules.set(standing_ask());
    session
}

/// An approval that was answered, then the call ran.
fn asked(after: &[&str]) -> Vec<EventKind> {
    let mut middle = vec!["permission_requested", "permission_resolved"];
    middle.extend(after);
    tool_turn(&middle)
}

/// Two asks in one reply, both denied without a second request, then "Done.".
fn denied_pair() -> Vec<EventKind> {
    [
        support::OPENING,
        support::STEP,
        &[
            "assistant_message_started",
            "assistant_message_delta",
            "tool_call_arguments_delta",
            "tool_call_arguments_delta",
            "tool_call_requested",
            "tool_call_requested",
            "usage_recorded",
            "assistant_message_completed",
            "permission_requested",
            "permission_resolved",
        ],
        &[
            "permission_resolved",
            "tool_call_completed",
            "tool_call_completed",
        ],
        support::STEP,
        support::REPLY,
        support::ENDED,
    ]
    .concat()
    .into_iter()
    .map(EventKind::from_name)
    .collect()
}

/// A text reply continued by a second step: a steer taken at the end of
/// the turn lists the queue, and its drop on the next step lists it empty
/// again, with nothing applied.
fn continued() -> Vec<EventKind> {
    [
        support::OPENING,
        support::STEP,
        support::REPLY,
        &["steering_queue"],
        support::STEP,
        &["steering_queue"],
        support::REPLY,
        support::ENDED,
    ]
    .concat()
    .into_iter()
    .map(EventKind::from_name)
    .collect()
}

/// `close` during the final reply, then a steer into the turn still in
/// flight: the steer is applied on the step that continues it.
fn closed_and_steered() -> Vec<EventKind> {
    [
        support::OPENING,
        support::STEP,
        support::REPLY,
        &["steering_queue"],
        support::STEP,
        &["steering_queue", "steering_applied"],
        support::REPLY,
        support::ENDED,
    ]
    .concat()
    .into_iter()
    .map(EventKind::from_name)
    .collect()
}

/// A steer applied on the second step, then a later drop that is too late.
fn applied_then_dropped() -> Vec<EventKind> {
    [
        support::OPENING,
        support::STEP,
        &[
            "assistant_message_started",
            "assistant_message_delta",
            "tool_call_arguments_delta",
            "tool_call_requested",
            "usage_recorded",
            "assistant_message_completed",
            "tool_call_started",
            "tool_call_completed",
        ],
        support::STEP,
        &[
            "steering_queue",
            "steering_queue",
            "steering_applied",
            "assistant_message_started",
            "assistant_message_delta",
            "tool_call_arguments_delta",
            "tool_call_requested",
            "usage_recorded",
            "assistant_message_completed",
            "tool_call_started",
        ],
        &["tool_call_completed"],
        support::STEP,
        support::REPLY,
        support::ENDED,
    ]
    .concat()
    .into_iter()
    .map(EventKind::from_name)
    .collect()
}

fn standing_ask() -> StandingRules {
    StandingRules {
        global: vec![Rule {
            decision: RuleDecision::Ask,
            tool: "shell".into(),
            prefix: "npm publish".into(),
            added: None,
            session_id: None,
        }],
        project: Vec::new(),
    }
}

/// `run` until it returns. The session keeps its inbox sender, so the loop
/// ends because `close` was taken.
#[track_caller]
fn run_until_close(session: &mut Session) -> Vec<Envelope> {
    let finished = support::spawn_run(session);
    let lines = session.lines();
    Deadline::after(support::DEADLINE)
        .recv(&finished)
        .expect("close ended the loop")
        .unwrap();
    lines
}

/// Writes the `review-pr` skill into `workspace`'s `.agents/skills/`.
fn review_skill(workspace: &Path) {
    let dir = workspace.join(".agents/skills/review-pr");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: review-pr\ndescription: Reviews.\n---\nReview the pull request named in the arguments.\n",
    )
    .unwrap();
}

#[test]
fn a_prompt_naming_no_skill_is_sent_as_written() {
    let mut session = Session::new(vec![Scripted::text("Hi.")], None);
    session.inbox.send(support::delivery("/nope x")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(plain()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        lines[3].payload["input"][0]["content"][0]["text"],
        "/nope x"
    );
}

#[test]
fn a_steer_naming_a_skill_is_not_expanded() {
    let mut session = Session::new(vec![Scripted::text("Hi.")], None);
    review_skill(&session.workspace);
    let (ack, answers) = capture();
    session
        .inbox
        .send(steer_with("/review-pr 42", ack))
        .unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    assert_eq!(take(&answers), accepted());
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(plain()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        lines[3].payload["input"][0]["content"][0]["text"],
        "/review-pr 42"
    );
}

#[test]
fn a_prompt_is_accepted_once_its_turn_has_started() {
    let mut session = Session::new(vec![Scripted::text("Hi.")], None);
    let (prompt, answers) = watched_prompt("hi", &session.dir);
    session.inbox.send(prompt).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let (answer, saw) = answers.try_recv().unwrap();
    assert_eq!(answer, accepted());
    assert!(saw, "turn_started is written before the prompt is accepted");
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&session.lines())),
        &(plain()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_prompt_mid_turn_is_busy_and_starts_nothing() {
    let (tool, mut session) = once_session(vec![
        calls_reply("", &[("once", json!({}))]),
        Scripted::text("Done."),
    ]);
    let (ack, answers) = capture();
    tool.push(move |inbox| {
        inbox
            .send(Delivery::Prompt(message("another"), ack))
            .unwrap();
    });
    session.inbox.send(support::delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    assert_eq!(take(&answers), rejected(ErrorCode::Busy, BUSY));
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(tool_turn(&["tool_call_started", "tool_call_completed"])),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.kind() == EventKind::TurnStarted)
            .count(),
        1
    );
}

/// The text of each message in the first `turn_started`'s input, in order.
fn input_texts(lines: &[Envelope]) -> Vec<String> {
    let started = lines
        .iter()
        .find(|line| line.kind() == EventKind::TurnStarted)
        .unwrap();
    started.payload["input"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["content"][0]["text"].as_str().unwrap().to_owned())
        .collect()
}

/// Each prompt was accepted, and only once `turn_started` was written.
fn accepted_after_turn_started(answers: &[mpsc::Receiver<(Answer, bool)>]) {
    for rx in answers {
        let (answer, saw) = rx.try_recv().expect("the prompt was answered");
        assert_eq!(answer, accepted());
        assert!(saw, "a prompt is accepted once turn_started is written");
    }
}

#[test]
fn two_prompts_waiting_while_idle_join_one_turn() {
    let mut session = Session::new(vec![Scripted::text("Hi.")], None);
    let (first, first_answers) = watched_prompt("one", &session.dir);
    let (second, second_answers) = watched_prompt("two", &session.dir);
    session.inbox.send(first).unwrap();
    session.inbox.send(second).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    accepted_after_turn_started(&[first_answers, second_answers]);
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(plain()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(input_texts(&lines), ["one", "two"]);
}

#[test]
fn three_prompts_sent_together_start_one_turn_in_arrival_order() {
    let mut session = Session::new(vec![Scripted::text("Hi.")], None);
    let mut answers = Vec::new();
    for text in ["one", "two", "three"] {
        let (prompt, rx) = watched_prompt(text, &session.dir);
        session.inbox.send(prompt).unwrap();
        answers.push(rx);
    }
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    accepted_after_turn_started(&answers);
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(plain()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(input_texts(&lines), ["one", "two", "three"]);
}

#[test]
fn a_prompt_after_a_steer_while_idle_joins_its_turn() {
    let mut session = Session::new(vec![Scripted::text("Hi.")], None);
    let (steer_ack, steer_answers) = capture();
    let (prompt, prompt_answers) = watched_prompt("go", &session.dir);
    session.inbox.send(steer_with("more", steer_ack)).unwrap();
    session.inbox.send(prompt).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    assert_eq!(take(&steer_answers), accepted());
    accepted_after_turn_started(&[prompt_answers]);
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(plain()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(input_texts(&lines), ["more", "go"]);
}

#[test]
fn a_drop_while_idle_removes_a_steer_between_prompts_and_never_a_prompt() {
    let mut session = Session::new(vec![Scripted::text("Hi.")], None);
    let (first, first_answers) = watched_prompt("one", &session.dir);
    let (steer_ack, _steer_answers) = capture();
    let (second, second_answers) = watched_prompt("two", &session.dir);
    let (steer_drop_ack, steer_drop_answers) = capture();
    let (prompt_drop_ack, prompt_drop_answers) = capture();
    session.inbox.send(first).unwrap();
    session.inbox.send(steer_with("s1", steer_ack)).unwrap();
    session.inbox.send(second).unwrap();
    session.inbox.send(drop_of("s1", steer_drop_ack)).unwrap();
    // The second prompt now sits where the steer was; it is still a prompt.
    session.inbox.send(drop_of("two", prompt_drop_ack)).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    assert_eq!(take(&steer_drop_answers), accepted());
    assert_eq!(
        take(&prompt_drop_answers),
        rejected(ErrorCode::StaleRequest, STALE_STEER)
    );
    accepted_after_turn_started(&[first_answers, second_answers]);
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(plain()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(input_texts(&lines), ["one", "two"]);
}

#[test]
fn a_steer_mid_turn_is_accepted_and_applied_at_the_next_step() {
    let (tool, mut session) = once_session(vec![
        calls_reply("", &[("once", json!({}))]),
        Scripted::text("Done."),
    ]);
    let dir = session.dir.clone();
    let (tx, answers) = mpsc::channel();
    let ack = Ack(Box::new(move |answer| {
        let applied = log::read(&dir)
            .unwrap()
            .iter()
            .any(|line| line.kind() == EventKind::SteeringApplied);
        tx.send((answer, applied)).unwrap();
    }));
    tool.push(move |inbox| inbox.send(steer_with("more", ack)).unwrap());
    session.inbox.send(support::delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let (answer, already) = answers.try_recv().unwrap();
    assert_eq!(answer, accepted());
    assert!(
        !already,
        "a steer is accepted when it is taken, before steering_applied"
    );
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(applied(&["tool_call_started", "tool_call_completed"])),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        lines
            .iter()
            .find(|line| line.kind() == EventKind::SteeringApplied)
            .unwrap()
            .payload["content"][0]["text"],
        "more"
    );
}

#[test]
fn a_steer_while_idle_starts_a_turn() {
    let mut session = Session::new(vec![Scripted::text("Hi.")], None);
    let (ack, answers) = capture();
    session.inbox.send(steer_with("hello", ack)).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    assert_eq!(take(&answers), accepted());
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(plain()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(lines[3].payload["input"][0]["content"][0]["text"], "hello");
    assert!(
        lines
            .iter()
            .all(|line| line.kind() != EventKind::SteeringApplied),
        "an idle steer is the turn's input"
    );
}

#[test]
fn a_steer_dropped_while_idle_is_not_the_turns_input() {
    let mut session = Session::new(vec![Scripted::text("Hi.")], None);
    let (steer_ack, steer_answers) = capture();
    let (drop_ack, drop_answers) = capture();
    let (prompt, prompt_answers) = watched_prompt("go", &session.dir);
    session.inbox.send(steer_with("more", steer_ack)).unwrap();
    session.inbox.send(drop_of("more", drop_ack)).unwrap();
    session.inbox.send(prompt).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    assert_eq!(take(&steer_answers), accepted());
    assert_eq!(take(&drop_answers), accepted());
    let (answer, saw) = prompt_answers.try_recv().unwrap();
    assert_eq!(answer, accepted());
    assert!(saw);
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(plain()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(lines[3].payload["input"][0]["content"][0]["text"], "go");
}

#[test]
fn a_drop_while_idle_removes_only_its_steer_after_the_prompt() {
    let mut session = Session::new(vec![Scripted::text("Hi.")], None);
    let (prompt, _prompt_answers) = watched_prompt("go", &session.dir);
    let (one_ack, _one_answers) = capture();
    let (two_ack, _two_answers) = capture();
    let (drop_ack, drop_answers) = capture();
    session.inbox.send(prompt).unwrap();
    session.inbox.send(steer_with("one", one_ack)).unwrap();
    session.inbox.send(steer_with("two", two_ack)).unwrap();
    session.inbox.send(drop_of("two", drop_ack)).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    assert_eq!(take(&drop_answers), accepted());
    let lines = session.lines();
    let input = &lines[3].payload["input"];
    assert_eq!(input.as_array().unwrap().len(), 2);
    assert_eq!(input[0]["content"][0]["text"], "go");
    assert_eq!(input[1]["content"][0]["text"], "one");
}

#[test]
fn a_steer_then_its_drop_in_one_drain_apply_nothing_and_both_are_accepted() {
    let (tool, mut session) = once_session(vec![
        calls_reply("", &[("once", json!({}))]),
        Scripted::text("Done."),
    ]);
    let (steer_ack, steer_answers) = capture();
    let (drop_ack, drop_answers) = capture();
    tool.push(move |inbox| {
        inbox.send(steer_with("more", steer_ack)).unwrap();
        inbox.send(drop_of("more", drop_ack)).unwrap();
    });
    session.inbox.send(support::delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    assert_eq!(take(&steer_answers), accepted());
    assert_eq!(take(&drop_answers), accepted());
    // The steer lists the queue when taken, and the drop lists it again
    // when it removes the steer, leaving nothing to apply.
    let mut expected = tool_turn(&["tool_call_started", "tool_call_completed"]);
    let at = expected
        .iter()
        .rposition(|kind| *kind == EventKind::StepStarted)
        .unwrap();
    expected.insert(at + 1, EventKind::from_name("steering_queue"));
    expected.insert(at + 2, EventKind::from_name("steering_queue"));
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&session.lines())),
        &(expected),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_drop_before_its_steer_is_stale_and_the_steer_is_applied() {
    let (tool, mut session) = once_session(vec![
        calls_reply("", &[("once", json!({}))]),
        Scripted::text("Done."),
    ]);
    let (drop_ack, drop_answers) = capture();
    let (steer_ack, steer_answers) = capture();
    tool.push(move |inbox| {
        inbox.send(drop_of("more", drop_ack)).unwrap();
        inbox.send(steer_with("more", steer_ack)).unwrap();
    });
    session.inbox.send(support::delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    assert_eq!(
        take(&drop_answers),
        rejected(ErrorCode::StaleRequest, STALE_STEER)
    );
    assert_eq!(take(&steer_answers), accepted());
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(applied(&["tool_call_started", "tool_call_completed"])),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        lines
            .iter()
            .find(|line| line.kind() == EventKind::SteeringApplied)
            .unwrap()
            .payload["content"][0]["text"],
        "more"
    );
}

#[test]
fn a_drop_after_steering_applied_is_stale() {
    let (tool, mut session) = once_session(vec![
        calls_reply("", &[("once", json!({}))]),
        calls_reply("", &[("once", json!({}))]),
        Scripted::text("Done."),
    ]);
    let (steer_ack, steer_answers) = capture();
    let (drop_ack, drop_answers) = capture();
    // The first call sends the steer, which the next step applies. The
    // second call sends the drop, after that `steering_applied`.
    tool.push(move |inbox| inbox.send(steer_with("more", steer_ack)).unwrap());
    tool.push(move |inbox| inbox.send(drop_of("more", drop_ack)).unwrap());
    session.inbox.send(support::delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    assert_eq!(take(&steer_answers), accepted());
    assert_eq!(
        take(&drop_answers),
        rejected(ErrorCode::StaleRequest, STALE_STEER)
    );
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&session.lines())),
        &(applied_then_dropped()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_steer_held_during_an_approval_can_be_dropped() {
    let tool = shell(Some("npm publish"), None);
    let mut session = ask_session(Arc::clone(&tool));
    let inbox = session.inbox.clone();
    let (steer_ack, steer_answers) = capture();
    let (drop_ack, drop_answers) = capture();
    let (reply_ack, reply_answers) = capture();
    let answered = on_request(&session, move |id| {
        inbox.send(steer_with("wait", steer_ack)).unwrap();
        inbox.send(drop_of("wait", drop_ack)).unwrap();
        inbox.send(reply_to(id, allow(), reply_ack)).unwrap();
    });
    session.inbox.send(support::delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    answered.join().unwrap();
    assert_eq!(take(&steer_answers), accepted());
    assert_eq!(take(&drop_answers), accepted());
    assert_eq!(take(&reply_answers), accepted());
    let lines = session.lines();
    // The steer queued during the approval lists the queue, and its drop
    // lists it again, before the person's answer resolves the request.
    let mut expected = asked(&["tool_call_started", "tool_call_completed"]);
    let at = expected
        .iter()
        .position(|kind| *kind == EventKind::PermissionRequested)
        .unwrap();
    expected.insert(at + 1, EventKind::from_name("steering_queue"));
    expected.insert(at + 2, EventKind::from_name("steering_queue"));
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(expected),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert!(
        lines
            .iter()
            .all(|line| line.kind() != EventKind::SteeringApplied)
    );
    assert_eq!(tool.ran().len(), 1);
}

#[test]
fn a_drop_of_a_steer_taken_at_the_end_of_a_turn_applies_nothing() {
    let slot: Arc<Mutex<Option<mpsc::Sender<Delivery>>>> = Arc::new(Mutex::new(None));
    let (drop_ack, drop_answers) = capture();
    let (steer_tx, steer_answers) = mpsc::channel();
    let slot_for_ack = Arc::clone(&slot);
    let steer_ack = Ack(Box::new(move |answer| {
        let inbox = slot_for_ack.lock().unwrap().clone().unwrap();
        inbox.send(drop_of("later", drop_ack)).unwrap();
        steer_tx.send(answer).unwrap();
    }));
    let mut session = Session::injecting(
        vec![Scripted::text("First."), Scripted::text("Second.")],
        vec![steer_with("later", steer_ack)],
    );
    *slot.lock().unwrap() = Some(session.inbox.clone());
    session.inbox.send(support::delivery("hi")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    assert_eq!(take(&steer_answers), accepted());
    assert_eq!(take(&drop_answers), accepted());
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&session.lines())),
        &(continued()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_reply_to_the_pending_request_is_accepted_and_resolves_it() {
    let tool = shell(Some("npm publish"), None);
    let mut session = ask_session(Arc::clone(&tool));
    let inbox = session.inbox.clone();
    let (stale_ack, stale_answers) = capture();
    let (ack, answers) = capture();
    let answered = on_request(&session, move |id| {
        inbox
            .send(reply_to(RequestId("r_other".into()), allow(), stale_ack))
            .unwrap();
        inbox.send(reply_to(id, allow(), ack)).unwrap();
    });
    session.inbox.send(support::delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    answered.join().unwrap();
    assert_eq!(
        take(&stale_answers),
        rejected(ErrorCode::StaleRequest, STALE_REPLY)
    );
    assert_eq!(take(&answers), accepted());
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(asked(&["tool_call_started", "tool_call_completed"])),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved = lines
        .iter()
        .find(|line| line.kind() == EventKind::PermissionResolved)
        .unwrap();
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(resolved.payload["decided_by"], "person");
    assert_eq!(tool.ran().len(), 1);
}

#[test]
fn a_reply_that_does_not_fit_is_rejected_and_a_fitting_one_still_resolves() {
    let tool = shell(Some("npm publish"), None);
    let mut session = ask_session(Arc::clone(&tool));
    let inbox = session.inbox.clone();
    let (bad_ack, bad_answers) = capture();
    let (ack, answers) = capture();
    let answered = on_request(&session, move |id| {
        inbox
            .send(reply_to(id.clone(), allow_with_feedback(), bad_ack))
            .unwrap();
        inbox.send(reply_to(id, allow(), ack)).unwrap();
    });
    session.inbox.send(support::delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    answered.join().unwrap();
    assert_eq!(
        take(&bad_answers),
        rejected(ErrorCode::InvalidArguments, UNFIT)
    );
    assert_eq!(take(&answers), accepted());
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(asked(&["tool_call_started", "tool_call_completed"])),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        lines
            .iter()
            .find(|line| line.kind() == EventKind::PermissionResolved)
            .unwrap()
            .payload["decision"],
        "allow"
    );
    assert_eq!(tool.ran().len(), 1);
}

#[test]
fn a_reply_with_nothing_pending_is_stale_and_writes_no_line() {
    let (idle_ack, idle_answers) = capture();
    let (later_ack, later_answers) = capture();
    let mut session = Session::injecting(
        vec![Scripted::text("Hi.")],
        vec![Delivery::Reply(
            Reply {
                request_id: RequestId("r_none".into()),
                answer: allow(),
            },
            later_ack,
        )],
    );
    session
        .inbox
        .send(reply_to(RequestId("r_idle".into()), allow(), idle_ack))
        .unwrap();
    session.inbox.send(support::delivery("hi")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    assert_eq!(
        take(&idle_answers),
        rejected(ErrorCode::StaleRequest, STALE_REPLY)
    );
    assert_eq!(
        take(&later_answers),
        rejected(ErrorCode::StaleRequest, STALE_REPLY)
    );
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&session.lines())),
        &(plain()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_drop_of_an_unknown_steer_is_stale() {
    let mut session = Session::new(vec![Scripted::text("Hi.")], None);
    let (ack, answers) = capture();
    session.inbox.send(drop_of("missing", ack)).unwrap();
    session.inbox.send(support::delivery("hi")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    assert_eq!(
        take(&answers),
        rejected(ErrorCode::StaleRequest, STALE_STEER)
    );
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&session.lines())),
        &(plain()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn close_while_idle_ends_run() {
    let mut session = Session::new(vec![Scripted::text("Hi.")], None);
    let (ack, answers) = capture();
    let (steer_ack, steer_answers) = capture();
    session.inbox.send(Delivery::Close(ack)).unwrap();
    session.inbox.send(steer_with("later", steer_ack)).unwrap();
    let looped = session.looped.take().unwrap();
    let (done, finished) = mpsc::channel();
    thread::spawn(move || done.send(looped.run().result).unwrap());
    Deadline::after(support::DEADLINE)
        .recv(&finished)
        .expect("close ended the loop")
        .unwrap();
    assert_eq!(take(&answers), accepted());
    assert_eq!(take(&steer_answers), rejected(ErrorCode::Closing, CLOSING));
    fakes::event_kinds::assert_kinds_multiset(
        &(log::read(&session.dir)
            .unwrap()
            .iter()
            .map(|line| line.kind())
            .collect::<Vec<_>>()),
        &(["session_started"].map(EventKind::from_name)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert!(session.provider.requests().is_empty());
}

#[test]
fn close_mid_turn_lets_the_turn_finish_and_a_later_prompt_is_closing() {
    let (close_ack, close_answers) = capture();
    let (prompt_ack, prompt_answers) = capture();
    let (steer_ack, steer_answers) = capture();
    let mut session = Session::injecting(
        vec![Scripted::text("First."), Scripted::text("Second.")],
        vec![
            Delivery::Close(close_ack),
            Delivery::Prompt(message("next"), prompt_ack),
            steer_with("more", steer_ack),
        ],
    );
    session.inbox.send(support::delivery("hi")).unwrap();
    let lines = run_until_close(&mut session);
    assert_eq!(take(&close_answers), accepted());
    assert_eq!(take(&prompt_answers), rejected(ErrorCode::Closing, CLOSING));
    assert_eq!(take(&steer_answers), accepted());
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(closed_and_steered()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.kind() == EventKind::TurnStarted)
            .count(),
        1
    );
}

#[test]
fn close_during_an_approval_denies_it_by_cancel() {
    let tool = shell(Some("npm publish"), None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![Arc::clone(&tool) as Arc<dyn Tool>],
    );
    session.rules.set(standing_ask());
    let inbox = session.inbox.clone();
    let (close_ack, close_answers) = capture();
    let answered = on_request(&session, move |_id| {
        inbox.send(Delivery::Close(close_ack)).unwrap();
    });
    session.inbox.send(support::delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    answered.join().unwrap();
    assert_eq!(take(&close_answers), accepted());
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(denied_pair()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved: Vec<_> = lines
        .iter()
        .filter(|line| line.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved[0].payload["decision"], "deny");
    // The close denies the pending request itself, whatever its step: the
    // standing rule decides nothing (`docs/events.md`,
    // `permission_resolved`).
    assert_eq!(resolved[0].payload["decided_by"], "cancel");
    assert_eq!(
        resolved[0].payload["reason"],
        "The session closed while waiting for an answer."
    );
    assert!(resolved[0].payload.get("request_id").is_some());
    assert_eq!(resolved[1].payload["decision"], "deny");
    assert_eq!(resolved[1].payload["decided_by"], "standing_rule");
    assert!(resolved[1].payload.get("request_id").is_none());
    assert!(tool.ran().is_empty());
    for done in lines
        .iter()
        .filter(|line| line.kind() == EventKind::ToolCallCompleted)
    {
        assert_eq!(done.payload["status"], "denied");
        assert_eq!(done.payload["reason"], "no_person");
    }
}

/// A shutdown that closes the inbox while a standing ask waits leaves the
/// request pending: no denial is written, so resuming raises it again
/// (`docs/invocation.md`, "Shutdown").
#[test]
fn a_shutdown_that_closes_the_inbox_during_a_standing_ask_leaves_the_request_pending() {
    let tool = shell(Some("npm publish"), None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![Arc::clone(&tool) as Arc<dyn Tool>],
    );
    session.rules.set(standing_ask());
    // Swapping in an unrelated sender drops the session's only one once the
    // thread below drops it: the disconnect is the path taken, because the
    // loop is parked in `recv` when it lands.
    let inbox = std::mem::replace(&mut session.inbox, mpsc::channel().0);
    inbox.send(support::delivery("go")).unwrap();
    let watcher = session.log.watch();
    let clock = Arc::clone(&session.clock);
    let cancel = Arc::clone(&session.cancel);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            support::read_until(watcher, "a permission_requested line", |line| {
                line.kind() == EventKind::PermissionRequested
            });
            // The wait parks in `recv` with no deadline, so the drop below
            // disconnects it: the shutdown's wake would end the wait
            // without a disconnect instead. The park wait takes
            // [`support::DEADLINE`].
            assert!(
                clock.await_parked_unbounded(fakes::Deadline::after(support::DEADLINE)),
                "the standing ask's wait parked in recv"
            );
            cancel.shutdown(143);
            drop(inbox);
        });
        // The wait ends as the idle delay ends it: no turn outcome.
        assert_eq!(session.turn(), None);
    });
    // `Session::lines` waits for a `turn_completed` the shutdown never
    // writes, so the log is read directly (`docs/testing.md`, "Waits and
    // timeouts").
    let lines: Vec<contract::Envelope> = log::read(&session.dir).unwrap();
    let kinds = kinds(&lines);
    assert_eq!(kinds.last(), Some(&EventKind::PermissionRequested));
    assert!(!kinds.contains(&EventKind::PermissionResolved));
    assert!(!kinds.contains(&EventKind::ToolCallCompleted));
    assert!(!kinds.contains(&EventKind::TurnCompleted));
    assert!(tool.ran().is_empty());
    let request_id = lines.last().unwrap().payload["request_id"].clone();
    let written = r#loop::fiber_exited(
        &session.log,
        session.looped.as_ref().unwrap().summary(),
        Ok(()),
        true,
        Some(143),
    )
    .unwrap();
    assert_eq!(written.code, 143);
    let exited = log::read(&session.dir).unwrap().pop().unwrap();
    assert_eq!(exited.payload["suspended_on"], request_id);
}

/// Writes the `late` skill into `workspace`'s `.agents/skills/`.
fn late_skill(workspace: &Path) {
    let dir = workspace.join(".agents/skills/late");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: late\ndescription: Runs late.\n---\nRuns late.\n",
    )
    .unwrap();
}

#[test]
fn a_skill_written_after_the_first_lookup_is_sent_as_written() {
    let mut session = Session::new(vec![Scripted::text("Hi."), Scripted::text("Again.")], None);
    session.inbox.send(support::delivery("hi")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&session.lines())),
        &(plain()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    // Written after the opening's discovery, the skill is unknown to the
    // maintained set when it is admitted: the prompt is sent as written,
    // and the turn-start check appends its added line.
    late_skill(&session.workspace);
    session.inbox.send(support::delivery("/late 1")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &([
            "skills_changed",
            "turn_started",
            "step_started",
            "assistant_message_started",
            "assistant_message_delta",
            "assistant_message_delta",
            "text_completed",
            "usage_recorded",
            "assistant_message_completed",
            "turn_completed",
        ]
        .map(EventKind::from_name)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let started = lines
        .iter()
        .find(|line| line.kind() == EventKind::TurnStarted)
        .unwrap();
    assert_eq!(started.payload["input"][0]["content"][0]["text"], "/late 1");
}
