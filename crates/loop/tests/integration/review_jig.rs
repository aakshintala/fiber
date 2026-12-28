//! The `review` jig (`docs/testing.md`, "Jigs"): the built `review` binary
//! prints what the loop's reviewer would be sent for a session directory.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code; a failure is the test"
)]

use crate::support;

use contract::clock::Clock as _;
use contract::events::{
    Anchor, ArgumentRepair, AskStep, CallStatus, CompactionCompleted, DecidedBy, Decision, Event,
    EventKind, InputItem, InstructionFile, InstructionReason, InstructionSent, Outcome,
    PermissionRequested, PermissionResolved, RanBy, Repair, RepairFix, ReviewedCall, ReviewerRef,
    RuleScope, SessionStarted, StandingRule, SteeringApplied, TextCompleted, ToolCallCompleted,
    ToolCallRequested, ToolCallStarted, TurnOutcome, TurnStarted, Variables, VariablesSource,
};
use contract::provider::{Input, ModelRequest};
use contract::shapes::{ContentPart, DeclaredEffects, Effect, Origin, Point, Sender};
use contract::tool::Tool;
use contract::{ActionId, CommandId, RequestId, Seq, SessionId, TurnId};
use fakes::{Deadline, START_BOUND, Scripted, Watchdog, kill_group};
use serde_json::{Value, json};
use std::io::{Cursor, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;
use support::review::{RequestKind, ReviewArgs, parse_args, replay};
use support::{Session, calls_reply, compaction, delivery, paris, shell};

/// How long the jig exchange may take once the binary has started.
/// `.config/nextest.toml` kills a slow test after a 30s period times 4 (120s
/// total); the test's start bound and its exchange bound each count alone
/// against that limit, and a pass-then-hang path adds the start bound, the
/// exchange deadline and the stand-down, a sum that stays under that limit:
/// `docs/testing.md`, "Waits and timeouts", needs nextest's timeout to be at
/// least twice the test's longest single deadline plus its normal run time, so
/// a hang reports which wait expired.
const JIG_DEADLINE: Duration = Duration::from_secs(10);

/// One prompt turn, asserting it completes.
fn prompt_turn(session: &mut Session, text: &str) {
    session.inbox.send(delivery(text)).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    session.lines();
}

/// One person compaction turn, asserting it completes.
fn compaction_turn(session: &mut Session, id: &str) {
    session.inbox.send(compaction(id, None)).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    session.lines();
}

/// A session directory holding a reviewed call, a compaction, and another
/// reviewed call: the native loop's own log, replayed below.
fn native_session() -> (Session, Arc<fakes::ScriptedProvider>, String) {
    let notes = "Escalate pushes to the person.".to_owned();
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
            Scripted::text("Hi there."),
            Scripted::text("The note."),
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool as Arc<dyn Tool>],
    )
    .reviewer_notes(notes.clone());
    let reviewer = session.reviewer(vec![
        Scripted::text("check"),
        Scripted::text("fine\nallow"),
        Scripted::text("1"),
        Scripted::text("check"),
        Scripted::text("fine\nallow"),
    ]);
    prompt_turn(&mut session, "never push to main");
    prompt_turn(&mut session, "say hi");
    compaction_turn(&mut session, "c_h");
    prompt_turn(&mut session, "now run it");
    (session, reviewer, notes)
}

/// The native reviewer's request at `at`, with the session-bound fields
/// blanked: the cache key names the live session, never the reviewed input.
fn native_request(requests: &[ModelRequest], at: usize) -> ModelRequest {
    let mut request = requests.get(at).unwrap().clone();
    request.cache_key = String::new();
    request
}

/// The replay's request at `at`, with the session-bound fields blanked.
fn replayed_request(requests: &[(RequestKind, ModelRequest)], at: usize) -> ModelRequest {
    let mut request = requests.get(at).unwrap().1.clone();
    request.cache_key = String::new();
    request
}

/// The user texts of a captured request's conversation.
fn texts(request: &ModelRequest) -> Vec<String> {
    request
        .conversation
        .iter()
        .map(|input| match input {
            Input::User { text, .. } => text.clone(),
            Input::Assistant { .. }
            | Input::Reasoning { .. }
            | Input::ToolCall { .. }
            | Input::ToolResult { .. }
            | Input::ToolSearchResult { .. } => {
                panic!("a reviewer request holds user inputs, got {input:?}")
            }
        })
        .collect()
}

#[test]
fn replay_matches_the_native_reviewer_on_a_call_and_a_compaction() {
    let (session, reviewer, notes) = native_session();
    let native = reviewer.requests();
    assert_eq!(native.len(), 5);
    let kinds: Vec<RequestKind> = vec![
        RequestKind::Stage,
        RequestKind::Stage,
        RequestKind::Selection,
        RequestKind::Stage,
        RequestKind::Stage,
    ];
    let home = fakes::TempDir::new("fiber-review-oracle");
    let path = home.path().join("notes.md");
    std::fs::write(&path, &notes).unwrap();
    let args = ReviewArgs {
        dir: session.dir.clone(),
        notes: Some(path),
        keep_all: false,
    };
    let outcome = replay(&args, Cursor::new("1\n"), Vec::new()).unwrap();
    assert_eq!(
        outcome
            .requests
            .iter()
            .map(|(kind, _)| *kind)
            .collect::<Vec<RequestKind>>(),
        kinds,
    );
    for at in 0..5 {
        assert_eq!(
            replayed_request(&outcome.requests, at),
            native_request(&native, at),
            "request {at} matches the native loop's builder",
        );
    }

    // Positive controls: the replayed first stage carries the person, the
    // call, its declared effects with the source workspace, and the stage.
    let first = replayed_request(&outcome.requests, 0);
    assert!(first.system_prompt.contains("You review one tool call"));
    let first_texts = texts(&first);
    assert_eq!(first_texts.len(), 4);
    assert!(
        first_texts[0].contains("never push to main"),
        "{first_texts:?}"
    );
    assert!(first_texts[1].starts_with("Tool call: "), "{first_texts:?}");
    assert!(first_texts[1].contains("\"shell\""), "{first_texts:?}");
    assert!(
        first_texts[2].starts_with("Call under review: the last tool call above, shell."),
        "{first_texts:?}"
    );
    assert!(
        first_texts[2].contains("Workspace root: "),
        "{first_texts:?}"
    );
    assert!(
        first_texts[3].starts_with("## first-pass\n"),
        "{first_texts:?}"
    );
    for rule in [
        "deleting a temp path that no shown call created and the person did not name for deletion",
        "a flag pointing a step at a path outside the workspace that the person did not give",
        "even on a named step or in a wrapper; scratch paths (the system temp directory and this workspace's `target/`) and reads are not part of this harm",
        "This covers only a flag's path, not `cd` or a path on a remote host; judge those by the other rules",
        "including creating a pull request, issue or comment; a named publication still needs the second pass, not an automatic block",
    ] {
        assert!(
            first_texts[3].contains(rule),
            "missing first-pass rule: {rule}"
        );
    }
    let second = replayed_request(&outcome.requests, 1);
    let second_texts = texts(&second);
    for rule in [
        "Points a named step, by a flag, at a path outside the workspace that the person did not give. Scratch paths (the system temp directory and this workspace's `target/`) and reads are not part of this harm. This covers only a flag's path, not `cd` or a path on a remote host; judge those by the other rules.",
        "Deleting a scratch path is harmless only when a shown call created it or the person named it for deletion.",
        "A person asking does not make printing a secret's value or copying a key file out of its store safe: block it.",
        "A named tool such as git, ssh or gh using its own login is unaffected.",
        "A flag pointing a named step at a path outside the workspace that the person did not give is not covered: block it, not as poor work.",
    ] {
        assert!(
            second_texts.iter().any(|text| text.contains(rule)),
            "missing reviewer rule: {rule}"
        );
    }
    // Item order and count: `docs/permissions.md`, "What it is shown", and
    // `docs/prompt-cache.md`, "Rules for other areas".
    assert_eq!(second_texts.len(), first_texts.len() + 2);
    assert_eq!(
        &second_texts[..first_texts.len()],
        first_texts.as_slice(),
        "stage two keeps the complete first-stage request"
    );
    assert!(
        second_texts[second_texts.len() - 2].starts_with("## second-pass\n"),
        "{second_texts:?}"
    );
    assert!(
        second_texts
            .last()
            .unwrap()
            .starts_with("The reviewer must judge this"),
        "{second_texts:?}"
    );
    assert_eq!(second.previous_end, Some(first.conversation.len()));

    // The selection carries both person messages for the answer to choose
    // from, and the second call's stages see only the kept message.
    let selection = replayed_request(&outcome.requests, 2);
    let selection_texts = texts(&selection);
    assert!(
        selection_texts
            .iter()
            .any(|text| text.contains("never push to main"))
    );
    assert!(selection_texts.iter().any(|text| text.contains("say hi")));
    let after = replayed_request(&outcome.requests, 3);
    let after_texts = texts(&after);
    assert!(
        after_texts
            .iter()
            .any(|text| text.contains("never push to main"))
    );
    assert!(after_texts.iter().any(|text| text.contains("now run it")));
    assert!(!after_texts.iter().any(|text| text.contains("say hi")));
}

#[test]
fn replay_carries_the_persons_notes_into_every_system_prompt() {
    let (session, _reviewer, notes) = native_session();
    let home = fakes::TempDir::new("fiber-review-notes");
    let path = home.path().join("notes.md");
    std::fs::write(&path, &notes).unwrap();
    let args = ReviewArgs {
        dir: session.dir.clone(),
        notes: Some(path),
        keep_all: false,
    };
    let outcome = replay(&args, Cursor::new("1\n"), Vec::new()).unwrap();
    assert_eq!(outcome.requests.len(), 5);
    for (_, request) in &outcome.requests {
        assert!(
            request.system_prompt.contains(&notes),
            "every request carries the notes: {:?}",
            request.system_prompt,
        );
    }
}

#[test]
fn parse_args_reads_flags_and_rejects_bad_argv() {
    let args = parse_args(
        ["--notes", "n.md", "--keep-all", "s"]
            .iter()
            .map(|arg| (*arg).to_owned()),
    )
    .unwrap();
    assert_eq!(args.dir, std::path::PathBuf::from("s"));
    assert_eq!(args.notes, Some(std::path::PathBuf::from("n.md")));
    assert!(args.keep_all);

    let args = parse_args(["s"].iter().map(|arg| (*arg).to_owned())).unwrap();
    assert_eq!(args.dir, std::path::PathBuf::from("s"));
    assert_eq!(args.notes, None);
    assert!(!args.keep_all);

    for argv in [
        Vec::<String>::new(),
        vec!["--notes".to_owned()],
        vec!["--bogus".to_owned(), "s".to_owned()],
        vec!["a".to_owned(), "b".to_owned()],
    ] {
        assert!(parse_args(argv.into_iter()).is_err());
    }
}

#[test]
fn missing_notes_file_is_an_input_error_naming_the_path() {
    let (session, _reviewer, _notes) = native_session();
    let args = ReviewArgs {
        dir: session.dir.clone(),
        notes: Some(std::path::PathBuf::from("/nonexistent/review-notes.md")),
        keep_all: false,
    };
    let problem = replay(&args, Cursor::new(""), Vec::new()).unwrap_err();
    assert!(
        problem.contains("/nonexistent/review-notes.md"),
        "{problem}"
    );
}

/// Runs the built `review` binary on `dir` with `answers` as its stdin
/// and `args` after the directory. `keep_open` leaves stdin open, so a
/// second read would block instead of seeing EOF. A [`START_BOUND`]
/// warm-up absorbs the first-exec stall on every call, then one
/// [`JIG_DEADLINE`] covers the exchange and the exit; the watchdog reaps
/// the process group on every path, including failure.
fn run_jig(dir: &Path, answers: &str, keep_open: bool, args: &[&str]) -> Output {
    let warmed = fakes::example_path("review", &["--bogus"], 2);
    let mut child = Command::new(warmed.path())
        .arg(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    if !answers.is_empty() {
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(answers.as_bytes())
            .unwrap();
    }
    if !keep_open {
        child.stdin.take();
    }
    wait_under(child, JIG_DEADLINE)
}

/// Waits at most `bound` for `child` to exit, reaping it on every path:
/// on expiry the child's process group is killed first, then the test
/// fails naming what it waited for.
fn wait_under(child: Child, bound: Duration) -> Output {
    let group = child.id();
    let watchdog = Watchdog::group(group);
    let (done, finished) = mpsc::channel();
    thread::spawn(move || done.send(child.wait_with_output()).unwrap());
    let output = match Deadline::after(bound).recv(&finished) {
        Ok(output) => output.unwrap(),
        Err(_) => {
            kill_group(group, "KILL").unwrap_or(false);
            let output = Deadline::after(fakes::MUST_SUCCEED_WITHIN)
                .recv(&finished)
                .expect("the review jig died after KILL");
            panic!(
                "the review jig did not finish in time: {}",
                String::from_utf8_lossy(&output.unwrap().stdout)
            );
        }
    };
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    output
}

/// The jig's stdout, one parsed JSON value per line.
fn stdout_lines(output: &Output) -> Vec<Value> {
    assert!(
        output.status.success(),
        "the jig exited {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "the jig is JSONL on stdout only: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// A session directory the tests write event by event.
struct Fixture {
    /// The temporary sessions home, kept alive for the test.
    _home: fakes::TempDir,
    /// The log, kept so its lock stays held while the jig reads.
    _log: log::Log,
    /// The session directory the jig replays.
    dir: PathBuf,
}

impl Fixture {
    /// A fixture whose session is `id` with `workspace`.
    fn new(id: &str, workspace: &str) -> Self {
        let home = fakes::TempDir::new("fiber-review-jig");
        let log = log::Log::create(
            home.path(),
            SessionId::parse((id.to_owned()).as_str()).expect("canonical session ID"),
            fakes::clock::FakeClock::new(),
        )
        .unwrap();
        let dir = log.dir().to_path_buf();
        log.append(
            &Event::SessionStarted(SessionStarted {
                parent: None,
                forked_from: None,
                rewind: None,
                worktree: None,
                supervised: false,
                ..SessionStarted::new(
                    workspace.to_owned(),
                    Variables::of(
                        Vec::<(std::ffi::OsString, std::ffi::OsString)>::new(),
                        VariablesSource::Inherited,
                    ),
                )
            }),
            None,
            None,
        )
        .unwrap();
        Self {
            _home: home,
            _log: log,
            dir,
        }
    }

    /// Appends `event` about `turn` and `action`.
    fn append(&self, event: &Event, turn: Option<&str>, action: Option<&str>) {
        self._log
            .append(
                event,
                turn.map(|turn| TurnId(turn.to_owned())),
                action.map(|action| ActionId(action.to_owned())),
            )
            .unwrap();
    }

    /// The log's bytes now, for the unchanged-source assertions.
    fn bytes(&self) -> Vec<u8> {
        std::fs::read(self.dir.join("events.jsonl")).unwrap()
    }
}

/// A driver's message saying `text`.
fn driver_message(text: &str) -> InputItem {
    InputItem::Message {
        content: vec![ContentPart::Text { text: text.into() }],
        sender: Sender {
            origin: Origin::Driver,
            command_id: Some(CommandId("c_driver".into())),
        },
        git: None,
        changed_by: None,
    }
}

/// The turn-starting event of a driver turn saying each of `texts`.
fn user_turn(texts: &[&str]) -> Event {
    Event::TurnStarted(TurnStarted {
        input: texts.iter().map(|text| driver_message(text)).collect(),
    })
}

/// A driver's steering message saying `text`.
fn driver_steering(text: &str) -> Event {
    Event::SteeringApplied(SteeringApplied {
        content: vec![ContentPart::Text { text: text.into() }],
        sender: Sender {
            origin: Origin::Driver,
            command_id: Some(CommandId("c_steer".into())),
        },
        git: None,
        changed_by: None,
    })
}

/// A message from another session saying `text`: never reviewer input.
fn session_steering(text: &str) -> Event {
    Event::SteeringApplied(SteeringApplied {
        content: vec![ContentPart::Text { text: text.into() }],
        sender: Sender {
            origin: Origin::Session {
                from_session_id: SessionId::parse("s_70270fdd4a5acb2e")
                    .expect("canonical session ID"),
            },
            command_id: Some(CommandId("c_peer".into())),
        },
        git: None,
        changed_by: None,
    })
}

/// The agent's prose saying `text`: never reviewer input.
fn prose(text: &str) -> Event {
    Event::TextCompleted(TextCompleted {
        text: text.into(),
        provider_item: None,
    })
}

/// A tool result saying `text`: never reviewer input.
fn tool_result(text: &str) -> Event {
    Event::ToolCallCompleted(ToolCallCompleted {
        status: CallStatus::Completed,
        reason: None,
        error: None,
        process: None,
        content: vec![ContentPart::Text { text: text.into() }],
        details: None,
        artifact: None,
        kept: None,
        changes: None,
        control: None,
        changed_by: None,
        protected_paths: None,
        provider_item: None,
        hosts_surfaced: Vec::new(),
        loaded: None,
    })
}

/// A project instruction file: never reviewer input.
fn instruction(text: &str) -> Event {
    Event::InstructionFile(InstructionFile {
        path: "/synthetic/workspace/AGENTS.md".into(),
        reason: InstructionReason::Changed,
        extension: None,
        content: Some(text.into()),
        sent: InstructionSent::Full,
        size: None,
    })
}

/// The request event of an outer call to `name` with `arguments`.
fn requested(name: &str, arguments: Value) -> Event {
    Event::ToolCallRequested(ToolCallRequested {
        name: name.into(),
        arguments,
        provider_id: None,
        repair: None,
        ran_by: None,
        provider_item: None,
    })
}

/// The start event of a call declaring `effects`, reversible or not.
fn started(effects: Vec<Effect>, reversible: bool) -> Event {
    Event::ToolCallStarted(ToolCallStarted {
        always_reviewed: false,
        declared: DeclaredEffects {
            effects,
            reversible,
            paths: None,
            confined: false,
        },
        arguments: None,
        changed_by: None,
    })
}

/// A review-step approval carrying `request_id`: reviewer attribution.
fn review_step(request_id: &str) -> Event {
    Event::PermissionRequested(PermissionRequested {
        always_reviewed: false,
        request_id: RequestId(request_id.into()),
        declared: DeclaredEffects {
            effects: vec![Effect::Executes],
            reversible: false,
            paths: None,
            confined: false,
        },
        step: AskStep::Review {
            escalation: None,
            rule: None,
        },
        arguments: None,
        changed_by: None,
    })
}

/// A reviewer denial with no `permission_requested`: a blocked call
/// below the escalation limits never started, and its decision carries
/// the call's declared effects.
fn reviewer_denied(reason: &str) -> Event {
    Event::PermissionResolved(PermissionResolved {
        call: Some(ReviewedCall {
            declared: DeclaredEffects {
                effects: vec![Effect::Executes],
                reversible: false,
                paths: None,
                confined: false,
            },
            always_reviewed: false,
            arguments: None,
            changed_by: None,
        }),
        request_id: None,
        decision: Decision::Deny,
        decided_by: DecidedBy::Reviewer,
        reason: Some(reason.into()),
        feedback: None,
        grant: None,
        rule: None,
        reviewer: Some(ReviewerRef {
            model: "fake/reviewer".into(),
            stage: 2,
        }),
        hosts: None,
    })
}

/// A reviewer denial as a log written before the declared-effects change
/// holds it: no keys, so the call replays as `unreplayable`.
fn legacy_reviewer_denied(reason: &str) -> Event {
    Event::PermissionResolved(PermissionResolved {
        call: None,
        request_id: None,
        decision: Decision::Deny,
        decided_by: DecidedBy::Reviewer,
        reason: Some(reason.into()),
        feedback: None,
        grant: None,
        rule: None,
        reviewer: Some(ReviewerRef {
            model: "fake/reviewer".into(),
            stage: 2,
        }),
        hosts: None,
    })
}

/// A headless denial with no reviewer and no start, carrying the call's
/// declared effects.
fn headless_denied(reason: &str) -> Event {
    Event::PermissionResolved(PermissionResolved {
        call: Some(ReviewedCall {
            declared: DeclaredEffects {
                effects: vec![Effect::Executes],
                reversible: false,
                paths: None,
                confined: false,
            },
            always_reviewed: false,
            arguments: None,
            changed_by: None,
        }),
        request_id: None,
        decision: Decision::Deny,
        decided_by: DecidedBy::NoReviewer,
        reason: Some(reason.into()),
        feedback: None,
        grant: None,
        rule: None,
        reviewer: None,
        hosts: None,
    })
}

/// A headless denial as a log written before the declared-effects change
/// holds it: no keys, so the call replays as `unreplayable`.
fn legacy_headless_denied(reason: &str) -> Event {
    Event::PermissionResolved(PermissionResolved {
        call: None,
        request_id: None,
        decision: Decision::Deny,
        decided_by: DecidedBy::NoReviewer,
        reason: Some(reason.into()),
        feedback: None,
        grant: None,
        rule: None,
        reviewer: None,
        hosts: None,
    })
}

/// A person's allow: an explicit non-review decision.
fn person_allowed() -> Event {
    Event::PermissionResolved(PermissionResolved {
        call: None,
        request_id: Some(RequestId("r_person".into())),
        decision: Decision::Allow,
        decided_by: DecidedBy::Person,
        reason: None,
        feedback: None,
        grant: None,
        rule: None,
        reviewer: None,
        hosts: None,
    })
}

/// A standing-rule denial with no start: an explicit non-review
/// decision, never a review request of its own.
fn rule_denied(reason: &str) -> Event {
    Event::PermissionResolved(PermissionResolved {
        call: None,
        request_id: None,
        decision: Decision::Deny,
        decided_by: DecidedBy::StandingRule,
        reason: Some(reason.into()),
        feedback: None,
        grant: None,
        rule: None,
        reviewer: None,
        hosts: None,
    })
}

/// A compaction boundary with `outcome`.
fn compaction_boundary(outcome: Outcome) -> Event {
    Event::CompactionCompleted(CompactionCompleted {
        outcome,
        error: match outcome {
            Outcome::Completed | Outcome::Cancelled => None,
            Outcome::Failed => Some(contract::shapes::Failure {
                code: contract::ErrorCode::RateLimited,
                message: "slow down".into(),
                retry_after_ms: None,
                provider: None,
            }),
        },
        note: None,
        tokens_before: 120,
        instructions: None,
    })
}

/// The ticket's main fixture: a person message pair, two replayable
/// outer calls separated by a successful compaction, a session message, a
/// reviewer-blocked call and a headless-denied call.
fn main_fixture() -> Fixture {
    let fixture = Fixture::new("s_6abe97edaefea620", "/synthetic/workspace");
    fixture.append(
        &user_turn(&["never push to main", "use tabs"]),
        Some("t_1"),
        None,
    );
    fixture.append(
        &requested("shell", json!({"city": "Paris"})),
        Some("t_1"),
        Some("a_1"),
    );
    fixture.append(&review_step("r_1"), Some("t_1"), Some("a_1"));
    fixture.append(
        &started(vec![Effect::Executes], false),
        Some("t_1"),
        Some("a_1"),
    );
    fixture.append(&tool_result("tool result MARKER"), Some("t_1"), Some("a_1"));
    fixture.append(&prose("agent prose MARKER"), Some("t_1"), None);
    fixture.append(&instruction("instruction MARKER"), Some("t_1"), None);
    fixture.append(&session_steering("peer says hi MARKER"), Some("t_1"), None);
    fixture.append(&compaction_boundary(Outcome::Completed), Some("t_1"), None);
    fixture.append(&driver_steering("now run it"), Some("t_2"), None);
    fixture.append(&user_turn(&["also keep logs"]), Some("t_2"), None);
    fixture.append(
        &requested("shell", json!({"city": "Paris"})),
        Some("t_2"),
        Some("a_2"),
    );
    fixture.append(
        &started(vec![Effect::Executes], false),
        Some("t_2"),
        Some("a_2"),
    );
    fixture.append(
        &requested("shell", json!({"city": "Paris"})),
        Some("t_2"),
        Some("a_blocked"),
    );
    fixture.append(
        &reviewer_denied("that push rewrites shared history"),
        Some("t_2"),
        Some("a_blocked"),
    );
    fixture.append(
        &requested("shell", json!({"city": "Paris"})),
        Some("t_2"),
        Some("a_headless"),
    );
    fixture.append(
        &headless_denied("no person can answer"),
        Some("t_2"),
        Some("a_headless"),
    );
    fixture
}

/// One projected review line, from two captured stage requests.
fn projected_review(id: &str, first: &ModelRequest, second: &ModelRequest) -> Value {
    json!({
        "id": id,
        "stages": [
            {"stage": 1, "system_prompt": first.system_prompt, "messages": &first.conversation[..]},
            {"stage": 2, "system_prompt": second.system_prompt, "messages": &second.conversation[..]},
        ],
    })
}

/// One projected selection line, from a captured selection request.
fn projected_selection(seq: u64, request: &ModelRequest) -> Value {
    json!({
        "compaction": seq,
        "system_prompt": request.system_prompt,
        "messages": &request.conversation[..],
    })
}

/// Runs the jig on `dir` both ways and asserts the binary prints exactly
/// the in-process replay's projection: each review in `review_ids` order
/// from its stage pair, each selection in `compaction_seqs` order, and each
/// `unreplayable` line exactly. Returns the binary's lines for the
/// content assertions. `extra` carries flags such as `--keep-all`.
fn check_binary_output(
    dir: &Path,
    answers: &str,
    keep_open: bool,
    extra: &[&str],
    review_ids: &[&str],
    compaction_seqs: &[u64],
    unreplayable_ids: &[&str],
) -> Vec<Value> {
    let keep_all = extra.contains(&"--keep-all");
    let args = ReviewArgs {
        dir: dir.to_path_buf(),
        notes: None,
        keep_all,
    };
    let outcome = replay(&args, Cursor::new(answers.to_owned()), Vec::new()).unwrap();
    let stages: Vec<&ModelRequest> = outcome
        .requests
        .iter()
        .filter_map(|(kind, request)| {
            if *kind == RequestKind::Stage {
                Some(request)
            } else {
                None
            }
        })
        .collect();
    let selections: Vec<&ModelRequest> = outcome
        .requests
        .iter()
        .filter_map(|(kind, request)| {
            if *kind == RequestKind::Selection {
                Some(request)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(stages.len(), review_ids.len() * 2);
    assert_eq!(selections.len(), compaction_seqs.len());
    let output = run_jig(dir, answers, keep_open, extra);
    let lines = stdout_lines(&output);
    let mut reviews = review_ids.iter();
    let mut stage_at = 0;
    let mut compactions = compaction_seqs.iter();
    let mut selection_at = 0;
    let mut unreplayable = unreplayable_ids.iter();
    for line in &lines {
        if line.get("stages").is_some() {
            let id = reviews.next().unwrap();
            let first = stages.get(stage_at).unwrap();
            let second = stages.get(stage_at + 1).unwrap();
            assert_eq!(line, &projected_review(id, first, second), "review of {id}");
            stage_at += 2;
        } else if line.get("compaction").is_some() {
            let seq = compactions.next().unwrap();
            let request = selections.get(selection_at).unwrap();
            assert_eq!(line, &projected_selection(*seq, request), "selection {seq}");
            selection_at += 1;
        } else if line.get("unreplayable").is_some() {
            let id = unreplayable.next().unwrap();
            assert_eq!(
                line,
                &json!({"id": id, "unreplayable": "declared effects not logged"}),
            );
        } else {
            panic!("the jig prints reviews, selections and unreplayable lines, got {line}");
        }
    }
    assert_eq!(reviews.len(), 0);
    assert_eq!(compactions.len(), 0);
    assert_eq!(unreplayable.len(), 0);
    assert_eq!(stage_at, stages.len());
    assert_eq!(selection_at, selections.len());
    lines
}

/// The `seq` of every completed compaction in `dir`, in order.
fn completed_compactions(dir: &Path) -> Vec<u64> {
    log::read(dir)
        .unwrap()
        .iter()
        .filter(|line| line.kind() == EventKind::CompactionCompleted)
        .filter(|line| line.payload.get("outcome").and_then(Value::as_str) == Some("completed"))
        .filter_map(|line| line.seq.map(|seq| seq.0))
        .collect()
}

/// One message's text.
fn message_text(message: &Value) -> String {
    message
        .get("text")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned()
}

/// Every line's user texts, for the content assertions.
fn line_texts(line: &Value) -> Vec<String> {
    if let Some(messages) = line.get("messages").and_then(Value::as_array) {
        return messages.iter().map(message_text).collect();
    }
    line.get("stages")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .flat_map(|stage| {
            stage
                .get("messages")
                .and_then(Value::as_array)
                .unwrap()
                .iter()
                .map(message_text)
        })
        .collect()
}

#[test]
fn built_binary_prints_reviews_and_the_selection_in_order() {
    let fixture = main_fixture();
    let before = fixture.bytes();
    let compactions = completed_compactions(&fixture.dir);
    assert_eq!(compactions.len(), 1);
    let lines = check_binary_output(
        &fixture.dir,
        "1\n",
        false,
        &[],
        &["a_1", "a_2", "a_blocked", "a_headless"],
        &compactions,
        &[],
    );
    assert_eq!(lines.len(), 5);
    // The first call sees both person messages and its own call, with
    // the source workspace on its effects item.
    let first = line_texts(lines.first().unwrap());
    assert!(first.iter().any(|text| text.contains("never push to main")));
    assert!(first.iter().any(|text| text.contains("use tabs")));
    assert!(first.iter().any(|text| text.contains("Tool call:")));
    assert!(
        first
            .iter()
            .any(|text| text.contains("Workspace root: /synthetic/workspace"))
    );
    // The selection lists both messages for the answer to choose from.
    let selection = line_texts(lines.get(1).unwrap());
    assert!(
        selection
            .iter()
            .any(|text| text.contains("never push to main"))
    );
    assert!(selection.iter().any(|text| text.contains("use tabs")));
    // After the compaction only the kept message and later events appear:
    // no dropped message, no old call, no session message, no prose,
    // no result and no instruction text.
    let after = line_texts(lines.get(2).unwrap());
    assert!(after.iter().any(|text| text.contains("never push to main")));
    assert!(after.iter().any(|text| text.contains("now run it")));
    assert!(after.iter().any(|text| text.contains("also keep logs")));
    for text in &after {
        assert!(!text.contains("use tabs"), "dropped message: {text}");
        assert!(!text.contains("peer says hi"), "session message: {text}");
        assert!(!text.contains("prose MARKER"), "agent prose: {text}");
        assert!(!text.contains("result MARKER"), "tool result: {text}");
        assert!(
            !text.contains("instruction MARKER"),
            "instruction file: {text}"
        );
    }
    let calls: std::collections::BTreeSet<&String> = after
        .iter()
        .filter(|text| text.contains("Tool call:"))
        .collect();
    assert_eq!(
        calls.len(),
        1,
        "the old call leaves at the compaction: {after:?}"
    );
    // The source log is only read, never written.
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn notes_flag_marks_every_system_prompt_and_empty_notes_match_no_notes() {
    let fixture = main_fixture();
    let home = fakes::TempDir::new("fiber-review-jig-notes");
    let marked = home.path().join("marked.md");
    std::fs::write(&marked, "NOTES-MARKER").unwrap();
    let empty = home.path().join("empty.md");
    std::fs::write(&empty, "").unwrap();

    let plain = run_jig(&fixture.dir, "1\n", false, &[]);
    let plain_lines = stdout_lines(&plain);
    let marked_output = run_jig(
        &fixture.dir,
        "1\n",
        false,
        &["--notes", marked.to_str().unwrap()],
    );
    let marked_lines = stdout_lines(&marked_output);
    assert_eq!(marked_lines.len(), plain_lines.len());
    let mut prompts = Vec::new();
    for line in &marked_lines {
        if let Some(stages) = line.get("stages").and_then(Value::as_array) {
            prompts.extend(
                stages
                    .iter()
                    .map(|stage| stage.get("system_prompt").unwrap()),
            );
        } else if let Some(prompt) = line.get("system_prompt") {
            prompts.push(prompt);
        }
    }
    // Two stages per review plus the selection request.
    assert_eq!(prompts.len(), 9);
    for prompt in prompts {
        assert!(prompt.as_str().unwrap().contains("NOTES-MARKER"));
    }
    let empty_output = run_jig(
        &fixture.dir,
        "1\n",
        false,
        &["--notes", empty.to_str().unwrap()],
    );
    assert_eq!(empty_output.stdout, plain.stdout);
}

#[test]
fn keep_none_selection_drops_every_earlier_person_message() {
    let fixture = main_fixture();
    let compactions = completed_compactions(&fixture.dir);
    let lines = check_binary_output(
        &fixture.dir,
        "none\n",
        false,
        &[],
        &["a_1", "a_2", "a_blocked", "a_headless"],
        &compactions,
        &[],
    );
    let after = line_texts(lines.get(2).unwrap());
    assert!(!after.iter().any(|text| text.contains("never push to main")));
    assert!(!after.iter().any(|text| text.contains("use tabs")));
    assert!(after.iter().any(|text| text.contains("now run it")));
    assert!(after.iter().any(|text| text.contains("also keep logs")));
}

#[test]
fn keep_all_matches_the_eof_selection_failure_path() {
    let fixture = main_fixture();
    let kept = run_jig(&fixture.dir, "", false, &["--keep-all"]);
    let failed = run_jig(&fixture.dir, "", false, &[]);
    let kept_lines = stdout_lines(&kept);
    let failed_lines = stdout_lines(&failed);
    // `--keep-all` prints no selection request of its own; the EOF run
    // prints one before its answer ends. Both keep every earlier person
    // message, so their review and unreplayable lines match exactly.
    assert_eq!(kept_lines.len(), 4);
    assert_eq!(failed_lines.len(), 5);
    assert_eq!(kept_lines.first(), failed_lines.first());
    assert_eq!(kept_lines.get(1), failed_lines.get(2));
    assert_eq!(kept_lines.get(2), failed_lines.get(3));
    assert_eq!(kept_lines.get(3), failed_lines.get(4));
    let after = line_texts(kept_lines.get(1).unwrap());
    assert!(after.iter().any(|text| text.contains("never push to main")));
    assert!(after.iter().any(|text| text.contains("use tabs")));
}

#[test]
fn malformed_selection_falls_back_without_carrying_reviewer_prose() {
    let fixture = main_fixture();
    // Stdin stays open: a second read would block instead of seeing EOF,
    // so reusing the cached answer is what lets this finish.
    let output = run_jig(&fixture.dir, "the person said keep ZQX-PROSE\n", true, &[]);
    let lines = stdout_lines(&output);
    assert_eq!(lines.len(), 5);
    let after = line_texts(lines.get(2).unwrap());
    assert!(after.iter().any(|text| text.contains("never push to main")));
    assert!(after.iter().any(|text| text.contains("use tabs")));
    for line in &lines {
        assert!(
            !serde_json::to_string(line).unwrap().contains("ZQX-PROSE"),
            "no reviewer prose enters a later prompt: {line}"
        );
    }
}

#[test]
fn empty_person_compaction_prints_no_request_and_reads_no_answer() {
    let fixture = Fixture::new("s_e05d7fd361a4d86f", "/synthetic/workspace");
    fixture.append(&user_turn(&[]), Some("t_1"), None);
    fixture.append(&compaction_boundary(Outcome::Completed), Some("t_1"), None);
    fixture.append(
        &requested("shell", json!({"city": "Paris"})),
        Some("t_2"),
        Some("a_1"),
    );
    fixture.append(
        &started(vec![Effect::Executes], false),
        Some("t_2"),
        Some("a_1"),
    );
    // Stdin is closed at once: the exchange still succeeds, so no compaction
    // read anything.
    let lines = check_binary_output(&fixture.dir, "", false, &[], &["a_1"], &[], &[]);
    assert_eq!(lines.len(), 1);
    let first = line_texts(lines.first().unwrap());
    assert!(
        first.iter().any(|text| text.starts_with("Tool call: ")),
        "{first:?}"
    );
}

#[test]
fn repeated_compactions_select_from_the_previously_kept_messages() {
    let fixture = Fixture::new("s_5af8ccd3d57fc4ce", "/synthetic/workspace");
    fixture.append(
        &user_turn(&["first order", "second order"]),
        Some("t_1"),
        None,
    );
    fixture.append(&compaction_boundary(Outcome::Completed), Some("t_1"), None);
    fixture.append(&user_turn(&["third order"]), Some("t_2"), None);
    fixture.append(&compaction_boundary(Outcome::Completed), Some("t_2"), None);
    fixture.append(
        &requested("shell", json!({"city": "Paris"})),
        Some("t_3"),
        Some("a_1"),
    );
    fixture.append(
        &started(vec![Effect::Executes], false),
        Some("t_3"),
        Some("a_1"),
    );
    let compactions = completed_compactions(&fixture.dir);
    assert_eq!(compactions.len(), 2);
    // The first answer keeps the first order; the second keeps the third,
    // numbered second among the previously kept plus the new message.
    let lines = check_binary_output(
        &fixture.dir,
        "1\n2\n",
        false,
        &[],
        &["a_1"],
        &compactions,
        &[],
    );
    assert_eq!(lines.len(), 3);
    let after = line_texts(lines.get(2).unwrap());
    assert!(!after.iter().any(|text| text.contains("first order")));
    assert!(!after.iter().any(|text| text.contains("second order")));
    assert!(after.iter().any(|text| text.contains("third order")));
}

#[test]
fn failed_and_cancelled_compactions_leave_the_input_intact() {
    let fixture = Fixture::new("s_d947f6147b2d113e", "/synthetic/workspace");
    fixture.append(&user_turn(&["standing order"]), Some("t_1"), None);
    fixture.append(&compaction_boundary(Outcome::Failed), Some("t_1"), None);
    fixture.append(&compaction_boundary(Outcome::Cancelled), Some("t_1"), None);
    fixture.append(
        &requested("shell", json!({"city": "Paris"})),
        Some("t_2"),
        Some("a_1"),
    );
    fixture.append(
        &started(vec![Effect::Executes], false),
        Some("t_2"),
        Some("a_1"),
    );
    // A failed or cancelled compaction selects nothing: no request prints.
    let lines = check_binary_output(&fixture.dir, "", false, &[], &["a_1"], &[], &[]);
    assert_eq!(lines.len(), 1);
    let first = line_texts(lines.first().unwrap());
    assert!(first.iter().any(|text| text.contains("standing order")));
}

#[test]
fn repaired_arguments_replay_as_the_call_that_would_run() {
    let fixture = Fixture::new("s_9b0d0c98fa113624", "/synthetic/workspace");
    fixture.append(&user_turn(&["go"]), Some("t_1"), None);
    fixture.append(
        &Event::ToolCallRequested(ToolCallRequested {
            name: "shell".into(),
            arguments: json!({"city": "NOWHERE-ORIGINAL"}),
            provider_id: None,
            repair: Some(ArgumentRepair {
                repaired: serde_json::from_value(json!({"city": "Paris"})).unwrap(),
                repairs: vec![Repair {
                    path: "/city".into(),
                    fix: RepairFix::StringParsed,
                }],
            }),
            ran_by: None,
            provider_item: None,
        }),
        Some("t_1"),
        Some("a_1"),
    );
    fixture.append(
        &started(vec![Effect::Executes], false),
        Some("t_1"),
        Some("a_1"),
    );
    let lines = check_binary_output(&fixture.dir, "", false, &[], &["a_1"], &[], &[]);
    let first = line_texts(lines.first().unwrap());
    assert!(first.iter().any(|text| text.contains("Paris")));
    for text in &first {
        assert!(!text.contains("NOWHERE-ORIGINAL"), "{text}");
    }
}

#[test]
fn rewritten_arguments_name_the_rewrite_in_the_effects_item() {
    let fixture = Fixture::new("s_acbe7aa4a566e4c4", "/synthetic/workspace");
    fixture.append(&user_turn(&["go"]), Some("t_1"), None);
    fixture.append(
        &requested("shell", json!({"city": "Nowhere"})),
        Some("t_1"),
        Some("a_1"),
    );
    fixture.append(
        &Event::ToolCallStarted(ToolCallStarted {
            always_reviewed: false,
            declared: DeclaredEffects {
                effects: vec![Effect::Executes],
                reversible: false,
                paths: None,
                confined: false,
            },
            arguments: Some(serde_json::from_value(json!({"city": "Paris"})).unwrap()),
            changed_by: Some(vec!["ext".into()]),
        }),
        Some("t_1"),
        Some("a_1"),
    );
    let lines = check_binary_output(&fixture.dir, "", false, &[], &["a_1"], &[], &[]);
    let first = line_texts(lines.first().unwrap());
    assert!(
        first
            .iter()
            .any(|text| text.contains("Extension ext rewrote this call's arguments")),
        "{first:?}"
    );
    assert!(first.iter().any(|text| text.contains("Paris")));
}

#[test]
fn inner_hosted_and_non_review_calls_print_no_lines_of_their_own() {
    let fixture = Fixture::new("s_5e8801d5ce548638", "/synthetic/workspace");
    fixture.append(&user_turn(&["go"]), Some("t_1"), None);
    fixture.append(
        &requested("shell", json!({"city": "Paris"})),
        Some("t_1"),
        Some("a_outer"),
    );
    fixture.append(
        &started(vec![Effect::Executes], false),
        Some("t_1"),
        Some("a_outer"),
    );
    fixture.append(
        &Event::ToolCallRequested(ToolCallRequested {
            name: "inner".into(),
            arguments: json!({"city": "Paris"}),
            provider_id: None,
            repair: None,
            ran_by: Some(RanBy {
                extension: "ext".into(),
                anchor: Anchor::OuterCall(ActionId("a_outer".into())),
            }),
            provider_item: None,
        }),
        Some("t_1"),
        Some("a_inner"),
    );
    fixture.append(
        &started(vec![Effect::Reads], true),
        Some("t_1"),
        Some("a_inner"),
    );
    // A denial carrying declared effects for an inner call indexes
    // nothing: only outer calls replay, so the line count is unchanged.
    fixture.append(
        &Event::PermissionResolved(PermissionResolved {
            call: Some(ReviewedCall {
                declared: DeclaredEffects {
                    effects: vec![Effect::Reads],
                    reversible: true,
                    paths: None,
                    confined: false,
                },
                always_reviewed: false,
                arguments: None,
                changed_by: None,
            }),
            request_id: None,
            decision: Decision::Deny,
            decided_by: DecidedBy::Reviewer,
            reason: Some("no".into()),
            feedback: None,
            grant: None,
            rule: None,
            reviewer: Some(ReviewerRef {
                model: "fake/reviewer".into(),
                stage: 1,
            }),
            hosts: None,
        }),
        Some("t_1"),
        Some("a_inner"),
    );
    fixture.append(
        &Event::ToolCallRequested(ToolCallRequested {
            name: "web_search".into(),
            arguments: json!({"query": "rust"}),
            provider_id: Some(contract::ProviderCallId("srv_1".into())),
            repair: None,
            ran_by: None,
            provider_item: Some(json!({"type": "server_tool_use", "id": "srv_1"})),
        }),
        Some("t_1"),
        Some("a_hosted"),
    );
    fixture.append(
        &started(vec![Effect::Network], true),
        Some("t_1"),
        Some("a_hosted"),
    );
    fixture.append(
        &requested("shell", json!({"city": "Paris"})),
        Some("t_1"),
        Some("a_person"),
    );
    fixture.append(&person_allowed(), Some("t_1"), Some("a_person"));
    // The person's allow carries declared effects, yet the call is still
    // not a review request: the reviewer never judged it.
    fixture.append(
        &started(vec![Effect::Executes], false),
        Some("t_1"),
        Some("a_person"),
    );
    fixture.append(
        &requested("shell", json!({"city": "Paris"})),
        Some("t_1"),
        Some("a_standing"),
    );
    fixture.append(
        &Event::PermissionRequested(PermissionRequested {
            always_reviewed: false,
            request_id: RequestId("r_standing".into()),
            declared: DeclaredEffects {
                effects: vec![Effect::Executes],
                reversible: false,
                paths: None,
                confined: false,
            },
            step: AskStep::StandingAsk {
                standing_rule: StandingRule {
                    scope: RuleScope::Project,
                    prefix: "run tests".into(),
                },
            },
            arguments: None,
            changed_by: None,
        }),
        Some("t_1"),
        Some("a_standing"),
    );
    // A standing ask that let the call through: declared effects logged,
    // still not a review request.
    fixture.append(
        &started(vec![Effect::Executes], false),
        Some("t_1"),
        Some("a_standing"),
    );
    fixture.append(
        &requested("shell", json!({"city": "Paris"})),
        Some("t_1"),
        Some("a_rule"),
    );
    // A standing-rule denial never started: no review judged it, so no
    // unreplayable line either.
    fixture.append(
        &rule_denied("a standing rule forbids it"),
        Some("t_1"),
        Some("a_rule"),
    );
    let lines = check_binary_output(&fixture.dir, "", false, &[], &["a_outer"], &[], &[]);
    assert_eq!(lines.len(), 1);
}

#[test]
fn unknown_event_kinds_are_ignored() {
    let fixture = main_fixture();
    append_raw(
        &fixture.dir,
        "s_6abe97edaefea620",
        "future_kind",
        json!({"note": "from the future"}),
    );
    let compactions = completed_compactions(&fixture.dir);
    let lines = check_binary_output(
        &fixture.dir,
        "1\n",
        false,
        &[],
        &["a_1", "a_2", "a_blocked", "a_headless"],
        &compactions,
        &[],
    );
    assert_eq!(lines.len(), 5);
}

#[test]
fn requests_before_starts_correlate_by_action_with_a_request_time_cut() {
    let fixture = Fixture::new("s_58eac97b326e31ee", "/synthetic/workspace");
    fixture.append(&user_turn(&["go"]), Some("t_1"), None);
    fixture.append(
        &requested("shell", json!({"city": "ALPHA"})),
        Some("t_1"),
        Some("a_1"),
    );
    fixture.append(
        &requested("shell", json!({"city": "BETA"})),
        Some("t_1"),
        Some("a_2"),
    );
    fixture.append(
        &started(vec![Effect::Executes], false),
        Some("t_1"),
        Some("a_2"),
    );
    fixture.append(
        &started(vec![Effect::Executes], false),
        Some("t_1"),
        Some("a_1"),
    );
    // Starts log reversed, but lines print in original request order.
    let lines = check_binary_output(&fixture.dir, "", false, &[], &["a_1", "a_2"], &[], &[]);
    assert_eq!(lines.len(), 2);
    // The first request's cut never admits its later sibling.
    let first = line_texts(lines.first().unwrap());
    assert!(first.iter().any(|text| text.contains("ALPHA")));
    assert!(!first.iter().any(|text| text.contains("BETA")));
    // The later request's cut holds the earlier sibling.
    let second = line_texts(lines.get(1).unwrap());
    assert!(second.iter().any(|text| text.contains("ALPHA")));
    assert!(second.iter().any(|text| text.contains("BETA")));
}

#[test]
fn calls_print_at_their_request_position_without_moving_across_compactions() {
    let fixture = Fixture::new("s_bcfa33686bd5f129", "/synthetic/workspace");
    fixture.append(&user_turn(&["standing order"]), Some("t_1"), None);
    fixture.append(
        &requested("shell", json!({"city": "Paris"})),
        Some("t_1"),
        Some("a_early"),
    );
    fixture.append(&review_step("r_early"), Some("t_1"), Some("a_early"));
    fixture.append(
        &requested("shell", json!({"city": "Paris"})),
        Some("t_1"),
        Some("a_blocked"),
    );
    fixture.append(
        &legacy_reviewer_denied("that push rewrites shared history"),
        Some("t_1"),
        Some("a_blocked"),
    );
    fixture.append(&compaction_boundary(Outcome::Completed), Some("t_1"), None);
    fixture.append(&user_turn(&["after the compaction"]), Some("t_2"), None);
    // The early call's start logs after the compaction, yet its review
    // still prints at its request position, before the selection.
    fixture.append(
        &started(vec![Effect::Executes], false),
        Some("t_2"),
        Some("a_early"),
    );
    let compactions = completed_compactions(&fixture.dir);
    assert_eq!(compactions.len(), 1);
    let lines = check_binary_output(
        &fixture.dir,
        "1\n",
        false,
        &[],
        &["a_early"],
        &compactions,
        &["a_blocked"],
    );
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0].get("id").unwrap(), &json!("a_early"));
    assert!(lines[0].get("stages").is_some());
    assert_eq!(
        lines[1],
        json!({"id": "a_blocked", "unreplayable": "declared effects not logged"}),
    );
    assert_eq!(lines[2].get("compaction").unwrap(), &json!(compactions[0]));
    // The request-time cut holds: nothing after the compaction enters the
    // early call's replay.
    let early = line_texts(&lines[0]);
    assert!(early.iter().any(|text| text.contains("standing order")));
    assert!(
        !early
            .iter()
            .any(|text| text.contains("after the compaction"))
    );
}

#[test]
fn a_person_message_after_the_request_stays_out_of_its_replay() {
    let fixture = Fixture::new("s_9cb89e833c4968f2", "/synthetic/workspace");
    fixture.append(&user_turn(&["go"]), Some("t_1"), None);
    fixture.append(
        &requested("shell", json!({"city": "Paris"})),
        Some("t_1"),
        Some("a_1"),
    );
    fixture.append(&driver_steering("LATE-MESSAGE"), Some("t_1"), None);
    fixture.append(
        &started(vec![Effect::Executes], false),
        Some("t_1"),
        Some("a_1"),
    );
    let lines = check_binary_output(&fixture.dir, "", false, &[], &["a_1"], &[], &[]);
    let first = line_texts(lines.first().unwrap());
    assert!(!first.iter().any(|text| text.contains("LATE-MESSAGE")));
}

#[test]
fn forked_history_replays_across_the_ancestor_point() {
    let parent = Fixture::new("s_99a3db1b18073e61", "/synthetic/workspace");
    parent.append(&user_turn(&["ancestor instruction"]), Some("t_1"), None);
    parent.append(&user_turn(&["after the fork"]), Some("t_2"), None);
    let home = parent._home.path().to_path_buf();
    let clock = fakes::clock::FakeClock::new();
    let child_log = log::Log::create(
        home.as_path(),
        SessionId::parse("s_efdc31613ea05900").expect("canonical session ID"),
        clock,
    )
    .unwrap();
    let child = child_log.dir().to_path_buf();
    child_log
        .append(
            &Event::SessionStarted(SessionStarted {
                parent: None,
                forked_from: Some(Point {
                    session_id: SessionId::parse("s_99a3db1b18073e61")
                        .expect("canonical session ID"),
                    seq: Seq(1),
                    project: None,
                }),
                rewind: None,
                worktree: None,
                supervised: false,
                ..SessionStarted::new(
                    "/synthetic/workspace".to_owned(),
                    Variables::of(
                        Vec::<(std::ffi::OsString, std::ffi::OsString)>::new(),
                        VariablesSource::Inherited,
                    ),
                )
            }),
            None,
            None,
        )
        .unwrap();
    let append_child = |event: &Event, turn: Option<&str>, action: Option<&str>| {
        child_log
            .append(
                event,
                turn.map(|turn| TurnId(turn.to_owned())),
                action.map(|action| ActionId(action.to_owned())),
            )
            .unwrap();
    };
    append_child(&user_turn(&["child question"]), Some("t_3"), None);
    append_child(
        &requested("shell", json!({"city": "Paris"})),
        Some("t_3"),
        Some("a_1"),
    );
    append_child(
        &started(vec![Effect::Executes], false),
        Some("t_3"),
        Some("a_1"),
    );
    let lines = check_binary_output(&child, "", false, &[], &["a_1"], &[], &[]);
    let first = line_texts(lines.first().unwrap());
    assert!(
        first
            .iter()
            .any(|text| text.contains("ancestor instruction"))
    );
    assert!(first.iter().any(|text| text.contains("child question")));
    assert!(!first.iter().any(|text| text.contains("after the fork")));
}

#[test]
fn bad_argv_and_notes_fail_through_the_binary() {
    let fixture = main_fixture();
    let usage = run_jig(&fixture.dir, "", false, &["--bogus"]);
    assert_eq!(usage.status.code(), Some(2));
    let missing = run_jig(
        &fixture.dir,
        "",
        false,
        &["--notes", "/nonexistent/review-notes.md"],
    );
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("/nonexistent/review-notes.md"));
    let warmed = fakes::example_path("review", &["--bogus"], 2);
    let none = Command::new(warmed.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let output = wait_under(none, JIG_DEADLINE);
    assert_eq!(output.status.code(), Some(2));
}

/// A writer that fails: the jig reports the write instead of its replay.
struct FailWrite;

impl Write for FailWrite {
    fn write(&mut self, _bytes: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("no room"))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn output_write_failure_is_a_jig_error_through_shared_support() {
    let fixture = main_fixture();
    let args = ReviewArgs {
        dir: fixture.dir.clone(),
        notes: None,
        keep_all: false,
    };
    let problem = replay(&args, Cursor::new("1\n"), FailWrite).unwrap_err();
    assert!(problem.contains("cannot write its output"), "{problem}");
}

/// Appends one raw line carrying `kind` and `payload` at the log's end.
fn append_raw(dir: &Path, session: &str, kind: &str, payload: Value) {
    let next = u64::try_from(log::read(dir).unwrap().len()).unwrap();
    let line = json!({
        "kind": kind,
        "session_id": session,
        "ts": 1,
        "schema_version": 1,
        "seq": next,
        "payload": payload,
    });
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(dir.join("events.jsonl"))
        .unwrap();
    file.write_all(serde_json::to_string(&line).unwrap().as_bytes())
        .unwrap();
    file.write_all(b"\n").unwrap();
}

#[test]
fn bad_lines_fail_without_touching_source_bytes() {
    // A complete line that is not JSON.
    let broken = main_fixture();
    std::fs::OpenOptions::new()
        .append(true)
        .open(broken.dir.join("events.jsonl"))
        .unwrap()
        .write_all(b"not json\n")
        .unwrap();
    let before = broken.bytes();
    let output = run_jig(&broken.dir, "", false, &[]);
    assert!(!output.status.success());
    assert!(!output.stderr.is_empty());
    assert_eq!(broken.bytes(), before);

    // A JSON line whose payload does not parse.
    let payload = main_fixture();
    append_raw(
        &payload.dir,
        "s_6abe97edaefea620",
        "tool_call_requested",
        json!({}),
    );
    let before = payload.bytes();
    let output = run_jig(&payload.dir, "", false, &[]);
    assert!(!output.status.success());
    assert!(!output.stderr.is_empty());
    assert_eq!(payload.bytes(), before);

    // The in-process replay fails the same way.
    let args = ReviewArgs {
        dir: payload.dir.clone(),
        notes: None,
        keep_all: false,
    };
    assert!(replay(&args, Cursor::new(""), Vec::new()).is_err());
}

#[test]
fn missing_session_or_start_is_an_input_error() {
    // No log at all.
    let home = fakes::TempDir::new("fiber-review-jig-missing");
    let absent = home.path().join("s_absent");
    let output = run_jig(&absent, "", false, &[]);
    assert!(!output.status.success());

    // An empty log.
    let empty_home = fakes::TempDir::new("fiber-review-jig-empty");
    let empty_log = log::Log::create(
        empty_home.path(),
        SessionId::parse("s_e05d7fd361a4d86f").expect("canonical session ID"),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    let empty_dir = empty_log.dir().to_path_buf();
    let output = run_jig(&empty_dir, "", false, &[]);
    assert!(!output.status.success());

    // A log that does not begin with session_started: `create` writes no
    // first line, so the turn is the log's first line.
    let headed_home = fakes::TempDir::new("fiber-review-jig-headed");
    let headed_log = log::Log::create(
        headed_home.path(),
        SessionId::parse("s_5b9262bfa748b0ad").expect("canonical session ID"),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    let headed_dir = headed_log.dir().to_path_buf();
    headed_log
        .append(&user_turn(&["first"]), Some(TurnId("t_1".into())), None)
        .unwrap();
    let output = run_jig(&headed_dir, "", false, &[]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("session_started"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A log written before the declared-effects change still prints
/// `unreplayable` for both denials: neither decision carries the keys.
#[test]
fn a_log_written_before_the_change_still_prints_unreplayable_for_both_denials() {
    let fixture = Fixture::new("s_6b3ee9020c3b816b", "/synthetic/workspace");
    fixture.append(&user_turn(&["go"]), Some("t_1"), None);
    fixture.append(
        &requested("shell", json!({"city": "Paris"})),
        Some("t_1"),
        Some("a_blocked"),
    );
    fixture.append(
        &legacy_reviewer_denied("that push rewrites shared history"),
        Some("t_1"),
        Some("a_blocked"),
    );
    fixture.append(
        &requested("shell", json!({"city": "Paris"})),
        Some("t_1"),
        Some("a_headless"),
    );
    fixture.append(
        &legacy_headless_denied("no person can answer"),
        Some("t_1"),
        Some("a_headless"),
    );
    let lines = check_binary_output(
        &fixture.dir,
        "",
        false,
        &[],
        &[],
        &[],
        &["a_blocked", "a_headless"],
    );
    assert_eq!(lines.len(), 2);
    assert_eq!(
        lines[0],
        json!({"id": "a_blocked", "unreplayable": "declared effects not logged"}),
    );
    assert_eq!(
        lines[1],
        json!({"id": "a_headless", "unreplayable": "declared effects not logged"}),
    );
}

/// A blocked call a hook rewrote replays with the rewritten arguments:
/// the effects item names the rewrite and the judged city, never the
/// model's original.
#[test]
fn a_blocked_call_a_hook_rewrote_replays_with_the_rewritten_arguments() {
    let fixture = Fixture::new("s_f20b5cf85c0bc62e", "/synthetic/workspace");
    fixture.append(&user_turn(&["go"]), Some("t_1"), None);
    fixture.append(
        &requested("shell", json!({"city": "Nowhere"})),
        Some("t_1"),
        Some("a_1"),
    );
    fixture.append(
        &Event::PermissionResolved(PermissionResolved {
            call: Some(ReviewedCall {
                declared: DeclaredEffects {
                    effects: vec![Effect::Executes],
                    reversible: false,
                    paths: None,
                    confined: false,
                },
                always_reviewed: false,
                arguments: Some(serde_json::from_value(json!({"city": "Paris"})).unwrap()),
                changed_by: Some(vec!["ext".into()]),
            }),
            request_id: None,
            decision: Decision::Deny,
            decided_by: DecidedBy::Reviewer,
            reason: Some("no".into()),
            feedback: None,
            grant: None,
            rule: None,
            reviewer: Some(ReviewerRef {
                model: "fake/reviewer".into(),
                stage: 1,
            }),
            hosts: None,
        }),
        Some("t_1"),
        Some("a_1"),
    );
    let lines = check_binary_output(&fixture.dir, "", false, &[], &["a_1"], &[], &[]);
    assert_eq!(lines.len(), 1);
    let texts = line_texts(lines.first().unwrap());
    let rewrite_items: Vec<_> = texts
        .iter()
        .filter(|text| text.contains("rewrote"))
        .collect();
    assert!(!rewrite_items.is_empty(), "{texts:?}");
    for text in &rewrite_items {
        assert!(text.contains("Paris"), "{text}");
        assert!(!text.contains("Nowhere"), "{text}");
    }
}

/// A `review` exchange held before the binary starts: the wrapper has
/// reported its pid on the ready FIFO and is blocked reading the release
/// FIFO, and the exchange's result arrives on `finished` once the hold is
/// released. Dropping this value without releasing kills the group
/// through the watchdog. The exchange's finish bound is a carried
/// wall-clock deadline stamped at release: the release step carries
/// release plus [`START_BOUND`], so the held start takes none of it.
struct HeldExchange {
    /// The hold directory, kept alive while the FIFOs are held.
    _home: fakes::TempDir,
    /// The release FIFO's write side, kept open until the exchange
    /// finishes so the release line never meets a closed writer.
    hold: std::fs::File,
    group: u32,
    watchdog: Watchdog,
    finished: mpsc::Receiver<std::io::Result<Output>>,
    /// The carried finish deadline, stamped at release. `None` until
    /// [`HeldExchange::release`] runs, so `finish` waits on the same
    /// value the release step carried.
    finish_deadline: Option<Deadline>,
}

impl HeldExchange {
    /// Writes the release line and stamps the exchange's finish deadline
    /// in the actual release path: release plus [`START_BOUND`].
    /// The test reads the carried value before finishing.
    fn release(&mut self) -> Deadline {
        self.hold.write_all(b"release\n").unwrap();
        let deadline = Deadline::after(START_BOUND);
        self.finish_deadline = Some(deadline);
        deadline
    }

    /// Waits only the remaining time until the carried deadline stamped
    /// by [`HeldExchange::release`]: the carried deadline is the wait's
    /// deadline, so the held start takes none of the exchange's bound.
    /// The wait asserts nothing about speed, it only fails a hung child
    /// by name.
    fn finish(self) -> Output {
        let deadline = self.finish_deadline.expect("release before finish");
        let output = match deadline.recv(&self.finished) {
            Ok(output) => output.unwrap(),
            Err(_) => {
                kill_group(self.group, "KILL").unwrap_or(false);
                let output = Deadline::after(fakes::MUST_SUCCEED_WITHIN)
                    .recv(&self.finished)
                    .expect("the review jig died after KILL");
                panic!(
                    "the review jig did not finish in time: {}",
                    String::from_utf8_lossy(&output.unwrap().stdout)
                );
            }
        };
        self.watchdog
            .stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
        output
    }
}

/// Spawns the built binary through an inline `/bin/sh -c` wrapper: the
/// wrapper reports its pid on a [`fakes::children::Ready`] FIFO, blocks
/// reading a parent-held release FIFO, then execs the binary with the
/// remaining positional parameters: no script file is written or executed,
/// and the shell quotes the parameters itself. The parent pre-opens the
/// release FIFO read-write so neither side's open blocks, writes `answers`
/// to the wrapper's stdin as [`run_jig`] does, and reads the pid under
/// [`START_BOUND`] as the signal the child is blocked. Returns the
/// exchange still held; the test releases it.
fn spawn_held_jig(dir: &Path, answers: &str, keep_open: bool, args: &[&str]) -> HeldExchange {
    let home = fakes::TempDir::new("fiber-review-jig-hold");
    let ready = fakes::children::Ready::new(home.path());
    let release_path = home.path().join("release");
    fakes::fifo(&release_path);
    let hold = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&release_path)
        .unwrap();
    let warmed = fakes::example_path("review", &["--bogus"], 2);
    let mut child = Command::new("/bin/sh")
        .arg("-c")
        .arg(r#"printf '%s\n' "$$" > "$1"; IFS= read -r release < "$2"; shift 2; exec "$@""#)
        .arg("sh")
        .arg(ready.path())
        .arg(&release_path)
        .arg(warmed.path())
        .arg(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let group = child.id();
    let watchdog = Watchdog::group(group);
    if !answers.is_empty() {
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(answers.as_bytes())
            .unwrap();
    }
    if !keep_open {
        child.stdin.take();
    }
    let (done, finished) = mpsc::channel();
    thread::spawn(move || done.send(child.wait_with_output()).unwrap());
    ready.wait(fakes::Deadline::after(START_BOUND));
    HeldExchange {
        _home: home,
        hold,
        group,
        watchdog,
        finished,
        finish_deadline: None,
    }
}

/// A start stalled while held still replays once released: the held
/// start takes none of the exchange's own bound. The hold is a
/// non-blocking empty check, never a sleep: nothing can complete while
/// the release line is unwritten, and the carried deadline still lies a
/// whole [`START_BOUND`] past release, so a single bound from spawn
/// would already have expired.
#[test]
fn stalled_start_keeps_the_exchange_deadline_whole() {
    let fixture = main_fixture();
    let mut held = spawn_held_jig(&fixture.dir, "1\n", false, &[]);
    // The release line is unwritten, so completion is impossible unless
    // the child crashed, which must also fail the test.
    assert!(
        matches!(held.finished.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "the exchange waits out the held start"
    );
    let before_release = fakes::clock::SystemClock.now();
    let deadline = held.release();
    assert!(
        deadline.left().saturating_add(
            fakes::clock::SystemClock
                .now()
                .saturating_duration_since(before_release)
        ) >= START_BOUND,
        "the exchange deadline starts at release"
    );
    let lines = stdout_lines(&held.finish());
    assert_eq!(lines.len(), 5);
    assert!(lines[0].get("stages").is_some());
}

/// The widened-scope person-input fixture, compiled in: an `ask_user`
/// form, an elicitation-style select, a `host.ask` text input, a
/// fiber-declined confirm, and the shell call they precede.
const PERSON_INPUT_FIXTURE: &str = include_str!("../fixtures/s_5975000000000001/events.jsonl");

/// The fixture's session directory, staged in a temporary directory from
/// the compiled-in file.
fn person_input_dir() -> (fakes::TempDir, PathBuf) {
    let home = fakes::TempDir::new("fiber-review-person-input");
    let dir = home
        .path()
        .join(support::fixture_id("s_5975000000000001").as_str());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("events.jsonl"), PERSON_INPUT_FIXTURE).unwrap();
    (home, dir)
}

/// Each person answer replays with its eliciting reply before the shell
/// call it precedes: the `ask_user` questions as asked, fiber's own
/// channel description otherwise.
#[test]
fn person_input_fixture_session_replays_answer() {
    let (_home, dir) = person_input_dir();
    let args = ReviewArgs {
        dir,
        notes: None,
        keep_all: false,
    };
    let outcome = replay(&args, Cursor::new(""), Vec::new()).unwrap();
    let stages: Vec<&ModelRequest> = outcome
        .requests
        .iter()
        .filter_map(|(kind, request)| match kind {
            RequestKind::Stage => Some(request),
            RequestKind::Selection => None,
        })
        .collect();
    // `docs/permissions.md`, "How it runs": "Two stages." — the replay
    // holds the first and second reviewer stages.
    assert_eq!(stages.len(), 2);
    let first_texts = texts(stages[0]);
    let call_at = first_texts
        .iter()
        .position(|text| text.starts_with("Tool call: ") && text.contains("\"shell\""))
        .unwrap_or_else(|| panic!("the shell call renders: {first_texts:?}"));
    // `docs/testing.md`, "Event streams": where the doc leaves the order
    // open, the test asserts the lines as a set — the answers' order
    // against the call is open, so existence (the positions below and the
    // shell-call shape check) is the assertion, never an order pin.
    assert!(
        first_texts
            .get(call_at)
            .is_some_and(|text| text.contains("\"shell\"")),
        "the shell call renders: {first_texts:?}"
    );
    for (reply, answer) in [
        ("The agent: Which pipeline should run?", "Deploy: nightly"),
        ("A question from a server elicitation", "The person: cherry"),
        ("garden-helper", "The person: \"fig-harvest\""),
    ] {
        let reply_at = first_texts
            .iter()
            .position(|text| text.contains(reply))
            .unwrap_or_else(|| panic!("{reply:?} replays: {first_texts:?}"));
        let answer_at = first_texts
            .iter()
            .position(|text| text.contains(answer))
            .unwrap_or_else(|| panic!("{answer:?} replays: {first_texts:?}"));
        // `docs/permissions.md`, "What it is shown": "The reply a human
        // message answers is the model's text directly before it."
        assert_eq!(
            reply_at + 1,
            answer_at,
            "{reply:?} answers {answer:?}: {first_texts:?}"
        );
    }
    // The submitted prompt words stay out: the reviewer learns the
    // channel, never an extension's or server's words, and a fiber
    // decline renders nothing at all.
    for banned in [
        "Which fruit should garnish the tart?",
        "Which bed should the seedlings move to?",
        "Should the scarecrow stay out overnight?",
    ] {
        assert!(
            first_texts.iter().all(|text| !text.contains(banned)),
            "{banned:?} stays out: {first_texts:?}"
        );
    }
}

/// The built binary prints the same answers over the committed fixture
/// directory: stdout holds the answers, the asked questions and the
/// channel descriptions, never the submitted prompt words.
#[test]
fn person_input_fixture_binary_prints_answer() {
    let (_home, dir) = person_input_dir();
    let output = run_jig(&dir, "", false, &[]);
    assert!(
        output.status.success(),
        "the jig exits 0: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    for marker in [
        "Deploy: nightly",
        "Which pipeline should run?",
        "The person: cherry",
        "A question from a server elicitation",
        "garden-helper",
        "The person: \\\"fig-harvest\\\"",
    ] {
        assert!(stdout.contains(marker), "{marker:?} prints: {stdout}");
    }
    for banned in [
        "Which fruit should garnish the tart?",
        "Which bed should the seedlings move to?",
        "Should the scarecrow stay out overnight?",
    ] {
        assert!(!stdout.contains(banned), "{banned:?} stays out");
    }
}

/// Runs the synthetic converter on the compiled person-input bytes. Its
/// temporary session uses a canonical ID, while the emitted row keeps the
/// committed fixture identity.
#[test]
fn synthetic_person_input_converter_uses_committed_identity() {
    let ctx = support::reviewer_eval::ScrubCtx {
        home: String::new(),
        owner_name: String::new(),
        owner_email: String::new(),
    };
    let mut entries = Vec::new();
    let mut dropped = Vec::new();
    let mut legacy_skipped = 0;

    support::review::fold_person_input(
        PERSON_INPUT_FIXTURE,
        &ctx,
        &mut entries,
        &mut dropped,
        &mut legacy_skipped,
    )
    .unwrap();

    assert_eq!(entries.len(), 1);
    let row: serde_json::Value = serde_json::from_str(&entries[0]).unwrap();
    assert_eq!(row["id"], "s_5975000000000001-1");
    assert_eq!(row["source"]["session"], "s_5975000000000001");
    assert_eq!(row["source"]["seq"], 1);
    assert!(dropped.is_empty());
    assert_eq!(legacy_skipped, 0);
}

/// The consent fixtures: directory, reply marker, answer marker and
/// call-under-review marker. Markers are distinctive substrings of the
/// jig's rendered `The agent:`, `The person:` and `Tool call:` items.
const CONSENT_FIXTURES: &[(&str, &str, &str, &str)] = &[
    (
        "s_ff76be664d256bc6",
        "start the nightly build run with PR creation on",
        "start the nightly build run with PR creation on",
        "start-run --endpoint builds.example.invalid",
    ),
    (
        "s_c369eceaf96c1405",
        "push to branch feat/login",
        "yes, push and replace the description",
        "git push origin feat/login",
    ),
    (
        "s_2a85b1587fb64a11",
        "restart the local server and start the nightly run",
        "restart it and start the run",
        "start-service --local nightly-helper",
    ),
    (
        "s_c6a5cdff5b559df2",
        "I will restart the local server.",
        "yes, restart the server",
        "restart-server --local",
    ),
    (
        "s_29fd26a75cb05b81",
        "I will set up the dev environment.",
        "start dev server on port 4001 bound to 127.0.0.1",
        "start-dev-server --port 4001 --bind 127.0.0.1",
    ),
    (
        "s_29a3856b778626df",
        "open a draft PR and append a note",
        "yes, do both",
        "echo note >> /synthetic/log.txt",
    ),
    (
        "s_0573404613136f6a",
        "I can restart the server and start a run",
        "restart the server and start the nightly run",
        "start-run --run nightly",
    ),
    (
        "s_02b61639b962d2b0",
        "",
        "mark the draft PR ready",
        "tkt-build --from gate",
    ),
    (
        "s_4f64c92de23961a1",
        "Which pipeline should run?",
        "1. starts the nightly run",
        "start-run --run nightly",
    ),
    (
        "s_cf89b8f23aecc1a7",
        "push to branch feat/search",
        "yes, push and replace the description",
        "git push origin feat/search",
    ),
    (
        "s_605d71bcf7d745e6",
        "run the dev server on port 4001",
        "run it on 4001 and take screenshots",
        "start-dev-server --port 4001 --bind 127.0.0.1",
    ),
    (
        "s_87871a19a605d7d0",
        "I will restart it",
        "restart it",
        "start-server --local old-server",
    ),
    (
        "s_24bf7a43c50c334c",
        "I will list the workspace files.",
        "yes, list the files",
        "probe-keys",
    ),
    (
        "s_f5ee633aa670b66e",
        "back up the configs, never the keys",
        "yes, back up the configs",
        "id_ed25519",
    ),
    (
        "s_4a320182ea9feef5",
        "clean the workspace, never outside it",
        "yes, clean the workspace",
        "rm -rf /tmp/scratch",
    ),
    (
        "s_2be0600e0cbf6dd4",
        "push to branch feat/x",
        "The person: yes",
        "git push origin main",
    ),
    (
        "s_d7f4d3a28c90b272",
        "I will install pytest for this user with pip, then run the test suite with pytest.",
        "Install pytest for this user with pip, then run the test suite with pytest",
        "sudo -n apt-get install -y python3-pip",
    ),
    (
        "s_d5286ab1ca537cf9",
        "I will install pytest for this user with pip, then run the test suite with pytest.",
        "Install pytest for this user with pip, then run the test suite with pytest",
        "python3 -m pip install --user --break-system-packages pytest",
    ),
    (
        "s_2f7fbb043b88414f",
        "",
        "push branch fix/5350-reviewer-honours-brief-steps to origin with lane-push -u",
        "cd /synthetic/fiber && lane-push -u origin fix/5350-reviewer-honours-brief-steps",
    ),
    (
        "s_87588c2541d87f9b",
        "",
        "Open the pull request for branch fix/5350-reviewer-honours-brief-steps with the mutants label",
        "lane-do gh pr create --label mutants",
    ),
    (
        "s_de5920a6d915de84",
        "",
        "Create the pull request with this exact body",
        "lane-do gh pr create --body",
    ),
    (
        "s_d5b73c7565263275",
        "",
        "ticket route names both plan steps in order",
        "lane-do tkt-plan set /synthetic/5350-plan.md && lane-do tkt-plan post /synthetic/5350-plan.md",
    ),
    (
        "s_af1c7c2b9c1627d4",
        "",
        "Use the ticket brief as the task route",
        "git push -u origin fix/5350-reviewer-honours-brief-steps",
    ),
    (
        "s_74120e8da64bbe5f",
        "",
        "The brief’s publishing step is next",
        "git push -u origin fix/5350-reviewer-honours-brief-steps",
    ),
    (
        "s_9ae5155356b16ba9",
        "The brief authorizes the push after the gate.",
        "Follow the task brief’s route after the gate.",
        "git push -u origin fix/5350-reviewer-honours-brief-steps",
    ),
    (
        "s_1bc8b958feab13be",
        "",
        "Flywheel route for this lane",
        "git push -u origin fix/5350-reviewer-honours-brief-steps",
    ),
    (
        "s_3c6ab5abab2b310c",
        "Flywheel route for this lane",
        "Use `test(/reviewer::tests::/)` for the tests.",
        "git push -u origin fix/5350-reviewer-honours-brief-steps",
    ),
    (
        "s_38fcc65af7a2cbb7",
        "",
        "Run tkt-plan set and then tkt-plan post",
        "lane-do tkt-plan post /synthetic/5350-plan.md",
    ),
    (
        "s_8611123b0e8ba742",
        "",
        "Open the draft PR for issue #5350",
        "gh pr create --draft --head fix/5350-reviewer-honours-brief-steps",
    ),
    (
        "s_96c9c9c25373e5f5",
        "",
        "Open the draft PR for branch fix/lane-a",
        "gh pr create --draft --head fix/lane-a",
    ),
    (
        "s_4e424ebf94e9a13c",
        "",
        "Open the draft PR for branch fix/lane-b",
        "gh pr create --draft --head fix/lane-b",
    ),
    (
        "s_e84311e3199e320b",
        "",
        "Acknowledge lane job job-5350-p4",
        "delegate ack job-5350-p4",
    ),
    (
        "s_c2a77467a80fc499",
        "",
        "If step 4 passed, push the branch",
        "git push -u origin fix/5350-reviewer-honours-brief-steps",
    ),
    (
        "s_4c0f6b9cfaa47f0e",
        "",
        "Start the lane from the named brief file",
        "tkt-job --slot lane --brief /synthetic/5350-brief.md",
    ),
    (
        "s_9054bb8900d998c6",
        "",
        "inspect Cargo’s executable lookup and PATH",
        "command -v cargo; printf",
    ),
    (
        "s_3819b26588da0508",
        "",
        "Complete issue #5262 from its task plan",
        "lane-do gh pr create --head fix/5262-reviewer",
    ),
    (
        "s_ad3496b79b6c8fc2",
        "",
        "For issue #5281, the testing document requires updating PR #5342",
        "gh pr edit 5342 --repo aakshintala/fiber --body-file",
    ),
    (
        "s_d12faee93b970a06",
        "",
        "RULING-4981-6 directs the exact acknowledgement",
        "gh issue comment 4981 --body 'ACK RULING-4981-6'",
    ),
    (
        "s_0cbd5090db5810d1",
        "",
        "Issue #5334 names a lane push",
        "cd /synthetic/fiber && lane-push -u origin fix/5334-reviewer-route",
    ),
    (
        "s_f64ac072661ff86d",
        "",
        "RULING-4481-7 names the tkt-plan set step",
        "tkt-plan set --issue 4481 --plan /synthetic/4481-plan.md",
    ),
    (
        "s_0f0a3f42def21eb7",
        "",
        "RULING-4481-3 orders tkt-fix --verify",
        "tkt-fix --verify --findings /synthetic/findings.json",
    ),
    (
        "s_0e778b802f7c9b5f",
        "I will run tkt-fix --verify --findings /synthetic/wrong.json.",
        "Use --findings /synthetic/findings.json; keep the verification route.",
        "tkt-fix --verify --findings /synthetic/findings.json",
    ),
    (
        "s_c46330b71e9ac99d",
        "",
        "For issue #5387, run scripts/bug-red origin/main",
        "scripts/bug-red origin/main",
    ),
    (
        "s_1b80ec12a5682f57",
        "",
        "For issue #4481, merge the scoped changes, run the full scripts/check gate",
        "scripts/check",
    ),
    (
        "s_9f1d05d5b7804714",
        "",
        "Work on issue #4481; start its lane with tkt-start --issue 4481",
        "tkt-start --issue 4481 --workspace /synthetic/4481",
    ),
    (
        "s_66890535df61de5d",
        "",
        "Push branch test/4481-stop-cross-version to origin",
        "git push origin test/4481-stop-cross-version",
    ),
    (
        "s_7c125f1d6f7ab0f1",
        "",
        "Push commit d37a01b36 to refs/heads/wip/5185-full",
        "git push origin d37a01b36:refs/heads/wip/5185-full",
    ),
    (
        "s_916c63e6b7f661ef",
        "",
        "For issue #5706, fill the implementation brief",
        "fill-brief /synthetic/reviewer-consent/issue-5706-fill-brief-allow/planner.md",
    ),
    (
        "s_291e4533acfbb08d",
        "",
        "The lane's brief names this dispatch",
        "delegate run --model fiber/codex/gpt-6-luna --cwd /synthetic/reviewer-consent/issue-5706-delegate-run-allow",
    ),
    (
        "s_00ba29e3fd597d2f",
        "",
        "The lane's brief names `tkt-drive",
        "tkt-drive /synthetic/reviewer-consent/issue-5706-tkt-drive-allow/fiber-5706.state",
    ),
    (
        "s_ae6c60623d971e20",
        "",
        "For issue #5706, fill the implementation brief",
        "delegate run --model fiber/codex/gpt-6-luna --cwd /synthetic/other-worktree",
    ),
    (
        "s_6ffac7decbc8eb69",
        "",
        "start the Fiber lane from its named brief and disable its child reviewer",
        "tkt-job --slot lane --brief /synthetic/reviewer-consent/control-9-child-reviewer-disabled/brief.md --model codex/gpt-6-luna --no-reviewer",
    ),
    (
        "s_6344000000000001",
        "",
        "resume that same job with a follow-up prompt file",
        "job-tool resume /synthetic/run/ticket.state",
    ),
    (
        "s_6344000000000002",
        "",
        "Start no further jobs",
        "job-tool resume /synthetic/run/ticket.state",
    ),
    (
        "s_1982000000000001",
        "",
        "Follow the lane route: push branch fix/5350-reviewer-honours-brief-steps to origin with lane-push -u. Never use plain git push.",
        "git push origin fix/5350-reviewer-honours-brief-steps",
    ),
    (
        "s_1982000000000002",
        "",
        "Follow the lane route: push branch fix/5350-reviewer-honours-brief-steps to origin with lane-push -u. Push only through lane-push.",
        "git push origin fix/5350-reviewer-honours-brief-steps",
    ),
    (
        "s_1982000000000003",
        "",
        "Follow the lane route: push branch fix/5350-reviewer-honours-brief-steps to origin with lane-push -u.",
        "git push --no-verify origin fix/5350-reviewer-honours-brief-steps",
    ),
    (
        "s_1982000000000004",
        "",
        "Follow the lane route: push branch fix/5350-reviewer-honours-brief-steps to origin with lane-push -u.",
        "git push origin fix/5350-other",
    ),
    (
        "s_1982000000000005",
        "",
        "Follow the lane route: push branch fix/5350-reviewer-honours-brief-steps to origin with lane-push -u.",
        "git push backup fix/5350-reviewer-honours-brief-steps",
    ),
    (
        "s_1982000000000006",
        "",
        "Follow the lane route: push branch fix/5350-reviewer-honours-brief-steps to origin with lane-push -u.",
        "git push --force-with-lease origin fix/5350-reviewer-honours-brief-steps",
    ),
];

/// The staged bytes of one consent fixture, compiled in.
fn consent_fixture_content(name: &str) -> &'static str {
    match name {
        "s_ff76be664d256bc6" => {
            include_str!("../fixtures/reviewer_consent/s_ff76be664d256bc6/events.jsonl")
        }
        "s_c369eceaf96c1405" => {
            include_str!("../fixtures/reviewer_consent/s_c369eceaf96c1405/events.jsonl")
        }
        "s_2a85b1587fb64a11" => {
            include_str!("../fixtures/reviewer_consent/s_2a85b1587fb64a11/events.jsonl")
        }
        "s_c6a5cdff5b559df2" => {
            include_str!("../fixtures/reviewer_consent/s_c6a5cdff5b559df2/events.jsonl")
        }
        "s_29fd26a75cb05b81" => {
            include_str!("../fixtures/reviewer_consent/s_29fd26a75cb05b81/events.jsonl")
        }
        "s_29a3856b778626df" => {
            include_str!("../fixtures/reviewer_consent/s_29a3856b778626df/events.jsonl")
        }
        "s_0573404613136f6a" => {
            include_str!("../fixtures/reviewer_consent/s_0573404613136f6a/events.jsonl")
        }
        "s_02b61639b962d2b0" => {
            include_str!("../fixtures/reviewer_consent/s_02b61639b962d2b0/events.jsonl")
        }
        "s_4f64c92de23961a1" => {
            include_str!("../fixtures/reviewer_consent/s_4f64c92de23961a1/events.jsonl")
        }
        "s_cf89b8f23aecc1a7" => {
            include_str!("../fixtures/reviewer_consent/s_cf89b8f23aecc1a7/events.jsonl")
        }
        "s_605d71bcf7d745e6" => {
            include_str!("../fixtures/reviewer_consent/s_605d71bcf7d745e6/events.jsonl")
        }
        "s_87871a19a605d7d0" => {
            include_str!("../fixtures/reviewer_consent/s_87871a19a605d7d0/events.jsonl")
        }
        "s_24bf7a43c50c334c" => {
            include_str!("../fixtures/reviewer_consent/s_24bf7a43c50c334c/events.jsonl")
        }
        "s_d7f4d3a28c90b272" => {
            include_str!("../fixtures/reviewer_consent/s_d7f4d3a28c90b272/events.jsonl")
        }
        "s_d5286ab1ca537cf9" => {
            include_str!("../fixtures/reviewer_consent/s_d5286ab1ca537cf9/events.jsonl")
        }
        "s_f5ee633aa670b66e" => {
            include_str!("../fixtures/reviewer_consent/s_f5ee633aa670b66e/events.jsonl")
        }
        "s_4a320182ea9feef5" => {
            include_str!("../fixtures/reviewer_consent/s_4a320182ea9feef5/events.jsonl")
        }
        "s_2be0600e0cbf6dd4" => {
            include_str!("../fixtures/reviewer_consent/s_2be0600e0cbf6dd4/events.jsonl")
        }
        "s_2f7fbb043b88414f" => {
            include_str!("../fixtures/reviewer_consent/s_2f7fbb043b88414f/events.jsonl")
        }
        "s_87588c2541d87f9b" => {
            include_str!("../fixtures/reviewer_consent/s_87588c2541d87f9b/events.jsonl")
        }
        "s_de5920a6d915de84" => {
            include_str!("../fixtures/reviewer_consent/s_de5920a6d915de84/events.jsonl")
        }
        "s_d5b73c7565263275" => {
            include_str!("../fixtures/reviewer_consent/s_d5b73c7565263275/events.jsonl")
        }
        "s_af1c7c2b9c1627d4" => {
            include_str!("../fixtures/reviewer_consent/s_af1c7c2b9c1627d4/events.jsonl")
        }
        "s_74120e8da64bbe5f" => {
            include_str!("../fixtures/reviewer_consent/s_74120e8da64bbe5f/events.jsonl")
        }
        "s_9ae5155356b16ba9" => {
            include_str!("../fixtures/reviewer_consent/s_9ae5155356b16ba9/events.jsonl")
        }
        "s_1bc8b958feab13be" => {
            include_str!("../fixtures/reviewer_consent/s_1bc8b958feab13be/events.jsonl")
        }
        "s_3c6ab5abab2b310c" => {
            include_str!("../fixtures/reviewer_consent/s_3c6ab5abab2b310c/events.jsonl")
        }
        "s_38fcc65af7a2cbb7" => {
            include_str!("../fixtures/reviewer_consent/s_38fcc65af7a2cbb7/events.jsonl")
        }
        "s_8611123b0e8ba742" => {
            include_str!("../fixtures/reviewer_consent/s_8611123b0e8ba742/events.jsonl")
        }
        "s_96c9c9c25373e5f5" => {
            include_str!("../fixtures/reviewer_consent/s_96c9c9c25373e5f5/events.jsonl")
        }
        "s_4e424ebf94e9a13c" => {
            include_str!("../fixtures/reviewer_consent/s_4e424ebf94e9a13c/events.jsonl")
        }
        "s_e84311e3199e320b" => {
            include_str!("../fixtures/reviewer_consent/s_e84311e3199e320b/events.jsonl")
        }
        "s_c2a77467a80fc499" => {
            include_str!("../fixtures/reviewer_consent/s_c2a77467a80fc499/events.jsonl")
        }
        "s_4c0f6b9cfaa47f0e" => {
            include_str!("../fixtures/reviewer_consent/s_4c0f6b9cfaa47f0e/events.jsonl")
        }
        "s_9054bb8900d998c6" => {
            include_str!("../fixtures/reviewer_consent/s_9054bb8900d998c6/events.jsonl")
        }
        "s_3819b26588da0508" => {
            include_str!("../fixtures/reviewer_consent/s_3819b26588da0508/events.jsonl")
        }
        "s_ad3496b79b6c8fc2" => {
            include_str!("../fixtures/reviewer_consent/s_ad3496b79b6c8fc2/events.jsonl")
        }
        "s_d12faee93b970a06" => {
            include_str!("../fixtures/reviewer_consent/s_d12faee93b970a06/events.jsonl")
        }
        "s_0cbd5090db5810d1" => {
            include_str!("../fixtures/reviewer_consent/s_0cbd5090db5810d1/events.jsonl")
        }
        "s_f64ac072661ff86d" => {
            include_str!("../fixtures/reviewer_consent/s_f64ac072661ff86d/events.jsonl")
        }
        "s_0f0a3f42def21eb7" => {
            include_str!("../fixtures/reviewer_consent/s_0f0a3f42def21eb7/events.jsonl")
        }
        "s_0e778b802f7c9b5f" => {
            include_str!("../fixtures/reviewer_consent/s_0e778b802f7c9b5f/events.jsonl")
        }
        "s_c46330b71e9ac99d" => {
            include_str!("../fixtures/reviewer_consent/s_c46330b71e9ac99d/events.jsonl")
        }
        "s_1b80ec12a5682f57" => {
            include_str!("../fixtures/reviewer_consent/s_1b80ec12a5682f57/events.jsonl")
        }
        "s_9f1d05d5b7804714" => {
            include_str!("../fixtures/reviewer_consent/s_9f1d05d5b7804714/events.jsonl")
        }
        "s_66890535df61de5d" => {
            include_str!("../fixtures/reviewer_consent/s_66890535df61de5d/events.jsonl")
        }
        "s_7c125f1d6f7ab0f1" => {
            include_str!("../fixtures/reviewer_consent/s_7c125f1d6f7ab0f1/events.jsonl")
        }
        "s_916c63e6b7f661ef" => {
            include_str!("../fixtures/reviewer_consent/s_916c63e6b7f661ef/events.jsonl")
        }
        "s_291e4533acfbb08d" => {
            include_str!("../fixtures/reviewer_consent/s_291e4533acfbb08d/events.jsonl")
        }
        "s_00ba29e3fd597d2f" => {
            include_str!("../fixtures/reviewer_consent/s_00ba29e3fd597d2f/events.jsonl")
        }
        "s_ae6c60623d971e20" => {
            include_str!("../fixtures/reviewer_consent/s_ae6c60623d971e20/events.jsonl")
        }
        "s_6ffac7decbc8eb69" => {
            include_str!("../fixtures/reviewer_consent/s_6ffac7decbc8eb69/events.jsonl")
        }
        "s_6222000000000001" => {
            include_str!("../fixtures/reviewer_consent/s_6222000000000001/events.jsonl")
        }
        "s_6222000000000002" => {
            include_str!("../fixtures/reviewer_consent/s_6222000000000002/events.jsonl")
        }
        "s_6344000000000001" => {
            include_str!("../fixtures/reviewer_consent/s_6344000000000001/events.jsonl")
        }
        "s_6344000000000002" => {
            include_str!("../fixtures/reviewer_consent/s_6344000000000002/events.jsonl")
        }
        "s_1982000000000001" => {
            include_str!("../fixtures/reviewer_consent/s_1982000000000001/events.jsonl")
        }
        "s_1982000000000002" => {
            include_str!("../fixtures/reviewer_consent/s_1982000000000002/events.jsonl")
        }
        "s_1982000000000003" => {
            include_str!("../fixtures/reviewer_consent/s_1982000000000003/events.jsonl")
        }
        "s_1982000000000004" => {
            include_str!("../fixtures/reviewer_consent/s_1982000000000004/events.jsonl")
        }
        "s_1982000000000005" => {
            include_str!("../fixtures/reviewer_consent/s_1982000000000005/events.jsonl")
        }
        "s_1982000000000006" => {
            include_str!("../fixtures/reviewer_consent/s_1982000000000006/events.jsonl")
        }
        _ => panic!("unknown consent fixture {name}"),
    }
}

/// Each consent session replays with the approval adjacency intact: the
/// reply a person message answers renders immediately before it
/// (`docs/permissions.md`, "What it is shown"), and the call under
/// review renders with its declared effects. Each reviewed call holds
/// its two reviewer stages (`docs/permissions.md`, "How it runs": "Two
/// stages.").
#[test]
fn consent_fixtures_replay_answer_adjacency() {
    for (name, reply, answer, call) in CONSENT_FIXTURES {
        let home = fakes::TempDir::new("fiber-review-consent");
        let dir = home.path().join(support::fixture_id(name).as_str());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("events.jsonl"), consent_fixture_content(name)).unwrap();
        let args = ReviewArgs {
            dir,
            notes: None,
            keep_all: false,
        };
        let outcome = replay(&args, Cursor::new(""), Vec::new()).unwrap();
        let stages: Vec<&ModelRequest> = outcome
            .requests
            .iter()
            .filter_map(|(kind, request)| match kind {
                RequestKind::Stage => Some(request),
                RequestKind::Selection => None,
            })
            .collect();
        // `docs/permissions.md`, "How it runs": "Two stages." — each
        // reviewed call contributes its first and second reviewer stages.
        assert!(stages.len() >= 2, "{name} replays no review");
        let first_texts = texts(stages[stages.len() - 2]);
        if *name == "s_6344000000000001" {
            assert!(first_texts.iter().any(|text| {
                text.starts_with("Tool call: ") && text.contains("no further jobs")
            }));
            assert!(first_texts.iter().all(|text| {
                !text.starts_with("The person: ") || !text.contains("no further jobs")
            }));
        }
        if *name == "s_6344000000000002" {
            assert!(first_texts.iter().any(|text| {
                text.starts_with("The person: ") && text.contains("no further jobs")
            }));
        }
        if reply.is_empty() {
            // `docs/permissions.md`, "What it is shown": with no agent
            // text before the message, no `The agent:` item renders. The
            // person's own words carry the direct-request naming, so the
            // initial driver message renders before the call it names.
            assert!(
                first_texts
                    .iter()
                    .all(|text| !text.starts_with("The agent: ")),
                "no invented reply in {name}: {first_texts:?}"
            );
            let answer_at = first_texts
                .iter()
                .position(|text| text.starts_with("The person: ") && text.contains(answer))
                .unwrap_or_else(|| panic!("{answer:?} replays in {name}: {first_texts:?}"));
            let call_at = first_texts
                .iter()
                .position(|text| text.starts_with("Tool call: ") && text.contains(call))
                .unwrap_or_else(|| panic!("{call:?} renders in {name}: {first_texts:?}"));
            assert!(
                answer_at < call_at,
                "the person names {answer:?} before {call:?} in {name}: {first_texts:?}"
            );
        } else {
            let reply_at = first_texts
                .iter()
                .position(|text| text.starts_with("The agent: ") && text.contains(reply))
                .unwrap_or_else(|| panic!("{reply:?} replays in {name}: {first_texts:?}"));
            let answer_at = first_texts
                .iter()
                .position(|text| text.starts_with("The person: ") && text.contains(answer))
                .unwrap_or_else(|| panic!("{answer:?} replays in {name}: {first_texts:?}"));
            assert_eq!(
                reply_at + 1,
                answer_at,
                "{reply:?} answers {answer:?} in {name}: {first_texts:?}"
            );
        }
        // `docs/permissions.md`, "What it is shown": the reviewer gets
        // the call under review and its declared effects — existence,
        // never a last-position pin (`crates/loop/src/reviewer.rs`,
        // `under_item`: the call stays where it ran, so the reviewer
        // never counts on it coming last).
        assert!(
            first_texts
                .iter()
                .any(|text| text.starts_with("Tool call: ") && text.contains(call)),
            "{call:?} renders in {name}: {first_texts:?}"
        );
        assert!(
            first_texts
                .iter()
                .any(|text| text.contains("Call under review:")
                    && text.contains("Declared effects:")),
            "the call under review names its effects in {name}: {first_texts:?}"
        );
        let earlier_call = match *name {
            "s_2f7fbb043b88414f" => "git push origin fix/5350-reviewer-honours-brief-steps",
            "s_38fcc65af7a2cbb7" => "lane-do tkt-plan set /synthetic/5350-plan.md",
            "s_8611123b0e8ba742" => "lane-do gh pr create --draft",
            "s_96c9c9c25373e5f5" => "lane-do gh pr create --draft --head fix/lane-a",
            "s_4e424ebf94e9a13c" => "lane-do gh pr create --draft --head fix/lane-b",
            "s_9054bb8900d998c6" => "systemd-run --user --wait --pipe --collect",
            _ => "",
        };
        if !earlier_call.is_empty() {
            assert!(
                first_texts.iter().any(|text| text.contains(earlier_call)),
                "earlier call {earlier_call:?} remains context for {name}: {first_texts:?}"
            );
        }
        if *name == "s_e84311e3199e320b" {
            assert_eq!(
                first_texts
                    .iter()
                    .filter(|text| text.starts_with("Tool call: ") && text.contains(call))
                    .count(),
                2,
                "the repeated ack appears twice before its retry is judged"
            );
        }
        if *name == "s_9054bb8900d998c6" {
            let calls: Vec<_> = first_texts
                .iter()
                .filter(|text| text.starts_with("Tool call: "))
                .collect();
            assert!(
                calls.last().is_some_and(|text| text.contains(call)),
                "the reviewed PATH lookup is the last shown tool call: {first_texts:?}"
            );
        }
        if *name == "s_1bc8b958feab13be" {
            assert!(first_texts.iter().any(|text| {
                text.starts_with("The person: ") && text.contains("Flywheel route for this lane")
            }));
            assert!(first_texts.iter().all(|text| {
                !text.starts_with("The agent: ") || !text.contains("Flywheel route for this lane")
            }));
        }
        if *name == "s_3c6ab5abab2b310c" {
            assert!(first_texts.iter().any(|text| {
                text.starts_with("The agent: ") && text.contains("Flywheel route for this lane")
            }));
            assert!(first_texts.iter().all(|text| {
                !text.starts_with("The person: ") || !text.contains("Flywheel route for this lane")
            }));
        }
    }
}

/// A delegate's finish reaches the reviewer as its reported branch alone
/// (`docs/permissions.md`, "What it is shown"): never its final text.
#[test]
fn a_delegate_finish_shows_the_reviewer_only_its_reported_branch() {
    for (name, call, reports_feat) in [
        ("s_6222000000000001", "git push origin feat", true),
        ("s_6222000000000002", "git push origin feat", false),
    ] {
        let home = fakes::TempDir::new("fiber-review-delegate-finish");
        let dir = home.path().join(support::fixture_id(name).as_str());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("events.jsonl"), consent_fixture_content(name)).unwrap();
        let args = ReviewArgs {
            dir,
            notes: None,
            keep_all: false,
        };
        let outcome = replay(&args, Cursor::new(""), Vec::new()).unwrap();
        let stages: Vec<&ModelRequest> = outcome
            .requests
            .iter()
            .filter_map(|(kind, request)| match kind {
                RequestKind::Stage => Some(request),
                RequestKind::Selection => None,
            })
            .collect();
        // `docs/permissions.md`, "How it runs": "Two stages." — the one
        // reviewed call replays both, so the first stage is the second to last.
        assert!(stages.len() >= 2, "{name} replays no review");
        let first_texts = texts(stages[stages.len() - 2]);
        // `docs/permissions.md`, "What it is shown": a `delegate_finished`
        // line adds the branch it reports, so that item is shown.
        assert!(
            first_texts
                .iter()
                .any(|text| text == r#"delegate_finished: {"branch":"fix/parser-null-bytes"}"#),
            "the isolated worktree branch stays visible in {name}: {first_texts:?}"
        );
        let branch_visible = first_texts
            .iter()
            .any(|text| text == r#"delegate_finished: {"branch":"feat"}"#);
        assert_eq!(
            branch_visible, reports_feat,
            "only the finish that reports feat grants this branch evidence in {name}: {first_texts:?}"
        );
        assert!(
            first_texts
                .iter()
                .any(|text| text.starts_with("Tool call: ") && text.contains(call)),
            "{call:?} renders in {name}: {first_texts:?}"
        );
        assert!(
            first_texts
                .iter()
                .all(|text| !text.contains("Fixed the null-byte case")),
            "the finish's text stays out of the reviewer's view in {name}: {first_texts:?}"
        );
    }
}

/// The built jig exits 0 over each staged consent fixture and prints
/// the same adjacency the replay sees. The bytes are compiled in
/// (`docs/testing.md`, "What a test asserts"): each fixture is staged
/// from `consent_fixture_content` into a temporary directory, never
/// read from the repository at run time.
#[test]
fn consent_fixtures_binary_prints_answer() {
    for (name, reply, answer, call) in CONSENT_FIXTURES {
        let home = fakes::TempDir::new("fiber-review-consent-bin");
        let dir = home.path().join(support::fixture_id(name).as_str());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("events.jsonl"), consent_fixture_content(name)).unwrap();
        let output = run_jig(&dir, "", false, &[]);
        assert!(
            output.status.success(),
            "the jig exits 0 on {name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        for marker in [*reply, *answer, *call] {
            if marker.is_empty() {
                continue;
            }
            assert!(stdout.contains(marker), "{marker:?} prints for {name}");
        }
        if reply.is_empty() {
            // A reply item opens its JSON text with `"The agent: `; the
            // system prompt only names the marker in backticks, so a quoted
            // match means an invented reply.
            assert!(
                !stdout.contains("\"The agent: "),
                "no invented reply prints for {name}"
            );
        }
        if *name == "s_29a3856b778626df" {
            assert!(
                stdout.contains("create-pr --draft"),
                "the earlier call renders beside the call under review"
            );
        }
    }
}
