//! Warming while idle (`docs/prompt-cache.md`, "Warming while idle"): with
//! `cache.warm_idle` set, the wait between turns resends the last step's
//! request with a one-token output cap 30 seconds before the cache lifetime
//! ends, until `cache.warm_cap` lifetimes after the last turn; then the idle
//! clock starts (`docs/invocation.md`, "Lifecycle").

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
use std::time::{Duration, Instant};

use contract::clock::Clock;
use contract::commands::{Reply as Answer, ReplyAnswer};
use contract::events::{CacheLifetime, Decision, EventKind};
use contract::inbox::{Ack, Delivery};
use contract::jobs::Jobs;
use contract::provider::{
    CallError, CallUsage, Delta, InputSize, ModelCall, ModelRequest, Provider, Reply,
};
use contract::shapes::Failure;
use contract::{Envelope, ErrorCode, JobId, RequestId};
use fakes::Deadline;
use fakes::clock::FakeClock;
use fakes::{Scripted, ScriptedProvider, StubJobs, call_usage};

use support::{
    CountingHooks, DEADLINE, ENDED, OPENING, REPLY, STEP, Session, Tap, delivery, kinds, spawn_run,
};

const MINUTE: Duration = Duration::from_secs(60);

/// A session whose loop exits `idle` after warming stops and warms for
/// `cap` lifetimes.
fn session(script: Vec<Scripted>, lifetime: CacheLifetime) -> Session {
    Session::with_cache_lifetime(script, lifetime)
}

fn arm(session: &mut Session, idle: Duration, cap: Option<u32>) {
    let looped = session.looped.take().unwrap();
    session.looped = Some(looped.idle_exit(Some(idle)).warm(cap));
}

fn parked(clock: &FakeClock, until: Instant, what: &str) {
    assert!(
        clock.await_parked(until, fakes::Deadline::after(DEADLINE)),
        "{what}"
    );
}

/// Moves the clock to `to` once the loop parks at `park`, and wakes the
/// loop, as a real clock's timeout would; `to` never passes `park`.
#[track_caller]
fn advance_short_of(session: &Session, park: Instant, to: Instant) {
    session.clock.advance_when_parked(
        Some(park),
        None,
        to.saturating_duration_since(session.clock.now()),
        &Deadline::after(DEADLINE),
    );
    wake(session);
}

/// Moves the clock to `to` and wakes the loop, as a real clock's timeout
/// would.
#[track_caller]
fn advance_to(session: &Session, to: Instant) {
    advance_short_of(session, to, to);
}

/// Wakes the loop with a reply naming nothing, and returns once the loop
/// has taken it: its earlier park is over, so a later [`parked`] sees only
/// where it parks next.
#[track_caller]
fn wake(session: &Session) {
    let (done, taken) = mpsc::channel();
    session
        .inbox
        .send(Delivery::Reply(
            Answer {
                request_id: RequestId("r_absent".into()),
                answer: ReplyAnswer::Approval {
                    decision: Decision::Deny,
                    feedback: None,
                    remember: None,
                },
            },
            Ack(Box::new(move |_| {
                done.send(()).unwrap();
            })),
        ))
        .unwrap();
    Deadline::after(DEADLINE)
        .recv(&taken)
        .expect("the loop took the wake");
}

#[track_caller]
fn ended(finished: &mpsc::Receiver<Result<(), r#loop::Error>>, wait: &Deadline) {
    let ran = wait.recv(finished).expect("run ended in time");
    assert!(ran.is_ok(), "{ran:?}");
}

/// The durable lines after the last `turn_completed`.
fn after_turns(session: &Session) -> Vec<Envelope> {
    let lines = log::read(&session.dir).unwrap();
    let last = lines
        .iter()
        .rposition(|line| line.kind() == EventKind::TurnCompleted)
        .expect("a turn ran");
    lines[last + 1..].to_vec()
}

/// `step` with its output capped at one token: what a refresh sends.
fn capped(step: &ModelRequest) -> ModelRequest {
    let mut request = step.clone();
    request.max_output_tokens = Some(1);
    request
}

/// A reply of `text` from generation `generation`, at an inline `cost`.
fn priced(text: &str, generation: &str, cost: f64) -> Scripted {
    let mut scripted = Scripted::text(text);
    if let Ok(reply) = &mut scripted.end {
        reply.generation_id = Some(contract::GenerationId(generation.into()));
        reply.cost = Some(cost);
    }
    scripted
}

fn refresh_reply() -> Scripted {
    Scripted::text("")
}

/// Every request after the first is the first, capped.
fn assert_refreshes(session: &Session, count: usize) {
    let requests = session.requests();
    assert_eq!(requests.len(), 1 + count, "{count} refreshes");
    assert_eq!(requests[0].max_output_tokens, None);
    for refresh in &requests[1..] {
        assert_eq!(*refresh, capped(&requests[0]));
    }
}

/// The switched turn's opening: the model changed, so the preamble is
/// rebuilt before the turn starts.
const SWITCHED_OPENING: &[&str] = &["model_changed", "preamble_built", "turn_started"];

/// Each refresh's durable `usage_recorded`, in no turn and no action, and
/// nothing else after the turn.
fn assert_usage_only(session: &Session, count: usize) {
    let after = after_turns(session);
    fakes::event_kinds::assert_kinds_multiset(
        &(after.iter().map(|l| l.kind()).collect::<Vec<_>>()),
        &(vec![EventKind::UsageRecorded; count]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    for line in after {
        assert!(line.turn_id.is_none(), "a refresh belongs to no turn");
        assert!(line.action_id.is_none(), "a refresh belongs to no action");
        assert!(line.is_durable());
        assert_eq!(line.payload["input_bytes"], 1000);
        assert!(line.payload.get("input_media").is_none());
    }
}

#[test]
fn an_hour_lifetime_refreshes_twice_then_the_idle_clock_starts_at_the_cap() {
    let mut session = session(
        vec![Scripted::text("ok."), refresh_reply(), refresh_reply()],
        CacheLifetime::OneHour,
    );
    arm(&mut session, 30 * MINUTE, Some(2));
    let start = session.clock.now();
    session.inbox.send(delivery("hi")).unwrap();
    let finished = spawn_run(&mut session);

    let first = start + Duration::from_secs(3570);
    parked(&session.clock, first, "the first refresh is 30s before 1h");
    assert_refreshes(&session, 0);
    advance_to(&session, first);
    let second = first + Duration::from_secs(3570);
    parked(&session.clock, second, "the second counts from the first");
    assert_refreshes(&session, 1);
    advance_to(&session, second);
    // The third would come at 3 × 3570 s, past the cap of 7200 s.
    let exit = start + Duration::from_secs(7200) + 30 * MINUTE;
    parked(&session.clock, exit, "idle counts from the cap");
    assert_refreshes(&session, 2);
    advance_short_of(&session, exit, start + Duration::from_millis(8_999_999));
    parked(&session.clock, exit, "not idle yet");
    assert!(finished.try_recv().is_err());
    advance_to(&session, exit);
    let wait = Deadline::after(DEADLINE);
    ended(&finished, &wait);
    assert_refreshes(&session, 2);
    assert_usage_only(&session, 2);
}

#[test]
fn a_five_minute_lifetime_refreshes_at_270_and_540_seconds() {
    let mut session = session(
        vec![Scripted::text("ok."), refresh_reply(), refresh_reply()],
        CacheLifetime::FiveMinutes,
    );
    arm(&mut session, MINUTE, Some(2));
    let start = session.clock.now();
    session.inbox.send(delivery("hi")).unwrap();
    let finished = spawn_run(&mut session);
    for (at, count) in [(270, 0), (540, 1)] {
        let due = start + Duration::from_secs(at);
        parked(&session.clock, due, "a refresh is due");
        assert_refreshes(&session, count);
        advance_to(&session, due);
    }
    let exit = start + Duration::from_secs(600) + MINUTE;
    parked(&session.clock, exit, "idle counts from 600 s");
    advance_to(&session, exit);
    let wait = Deadline::after(DEADLINE);
    ended(&finished, &wait);
    assert_refreshes(&session, 2);
}

#[test]
fn warming_off_or_a_cap_of_zero_sends_nothing_after_the_turn() {
    for cap in [None, Some(0)] {
        let mut session = session(
            vec![Scripted::text("ok."), refresh_reply()],
            CacheLifetime::FiveMinutes,
        );
        arm(&mut session, MINUTE, cap);
        let start = session.clock.now();
        session.inbox.send(delivery("hi")).unwrap();
        let finished = spawn_run(&mut session);
        let exit = start + MINUTE;
        parked(&session.clock, exit, "idle counts from the wait start");
        advance_to(&session, exit);
        let wait = Deadline::after(DEADLINE);
        ended(&finished, &wait);
        assert_refreshes(&session, 0);
        assert_usage_only(&session, 0);
    }
}

/// A provider whose last request does not warm: no refresh is sent, and
/// the idle clock counts from the wait start.
struct NoWarm {
    inner: Arc<ScriptedProvider>,
}

impl Provider for NoWarm {
    fn wire_tools(
        &self,
        tools: &[contract::provider::ToolDefinition],
    ) -> Vec<serde_json::Map<String, serde_json::Value>> {
        fakes::wire_tools(tools)
    }

    fn call(&self, request: &ModelRequest) -> Box<dyn ModelCall> {
        self.inner.call(request)
    }

    fn warms(&self, _request: &ModelRequest) -> bool {
        false
    }
}

#[test]
fn a_provider_that_does_not_warm_sends_no_refresh() {
    let mut session = Session::wrapped(
        vec![Scripted::text("ok."), refresh_reply()],
        CacheLifetime::FiveMinutes,
        move |inner, _clock| Arc::new(NoWarm { inner }),
    );
    arm(&mut session, MINUTE, Some(2));
    let start = session.clock.now();
    session.inbox.send(delivery("hi")).unwrap();
    let finished = spawn_run(&mut session);
    let exit = start + MINUTE;
    parked(&session.clock, exit, "idle counts from the wait start");
    advance_to(&session, exit);
    let wait = Deadline::after(DEADLINE);
    ended(&finished, &wait);
    assert_refreshes(&session, 0);
    assert_usage_only(&session, 0);
}

#[test]
fn a_refresh_due_at_the_cap_is_not_sent() {
    // The step's call takes 240 s, so the wait starts at 240 s and the cap of
    // one 5-minute lifetime ends at 540 s: the second refresh, due at 540 s,
    // is not before it.
    let mut session = advancing(Duration::from_secs(240));
    arm(&mut session, MINUTE, Some(1));
    let start = session.clock.now();
    session.inbox.send(delivery("hi")).unwrap();
    let finished = spawn_run(&mut session);
    let first = start + Duration::from_secs(270);
    parked(&session.clock, first, "the first refresh");
    advance_to(&session, first);
    let exit = start + Duration::from_secs(540) + MINUTE;
    parked(&session.clock, exit, "warming stopped at the cap");
    advance_to(&session, exit);
    let wait = Deadline::after(DEADLINE);
    ended(&finished, &wait);
    assert_refreshes(&session, 1);
}

/// A refresh reached only past its due park is not sent: the loop wakes
/// past the 540 s park at 550 s, while the cache from the 270 s refresh
/// still holds, and that late wake is the behaviour under test.
#[test]
fn a_refresh_reached_only_at_the_cap_is_not_sent() {
    let mut session = advancing(Duration::from_secs(250));
    arm(&mut session, MINUTE, Some(1));
    let start = session.clock.now();
    session.inbox.send(delivery("hi")).unwrap();
    let finished = spawn_run(&mut session);
    let first = start + Duration::from_secs(270);
    parked(&session.clock, first, "the first refresh");
    advance_to(&session, first);
    parked(
        &session.clock,
        start + Duration::from_secs(540),
        "the second is due before the cap",
    );
    let late = start + Duration::from_secs(550);
    // Late wake past the 540 s park to 550 s; the park is proven just above (ruling 6261259790).
    #[allow(
        clippy::disallowed_methods,
        reason = "late wake: one advance past a park proven at its exact instant just before (ruling 6261259790)"
    )]
    session
        .clock
        .advance(late.saturating_duration_since(session.clock.now()));
    wake(&session);
    let exit = late + MINUTE;
    parked(&session.clock, exit, "warming stopped at the cap");
    advance_to(&session, exit);
    let wait = Deadline::after(DEADLINE);
    ended(&finished, &wait);
    assert_refreshes(&session, 1);
}

#[test]
fn a_spent_budget_stops_warming_and_fails_no_turn() {
    let mut session = session(
        vec![priced("ok.", "g_1", 1.0), refresh_reply()],
        CacheLifetime::FiveMinutes,
    )
    .budget(Some(1.0));
    arm(&mut session, MINUTE, Some(2));
    let start = session.clock.now();
    session.inbox.send(delivery("hi")).unwrap();
    let finished = spawn_run(&mut session);
    let due = start + Duration::from_secs(270);
    parked(&session.clock, due, "the refresh is due");
    advance_to(&session, due);
    let exit = due + MINUTE;
    parked(&session.clock, exit, "idle counts from the refused refresh");
    advance_to(&session, exit);
    let wait = Deadline::after(DEADLINE);
    ended(&finished, &wait);
    assert_refreshes(&session, 0);
    assert_usage_only(&session, 0);
}

#[test]
fn a_refresh_s_spend_counts_toward_the_budget() {
    let mut session = session(
        vec![
            priced("ok.", "g_1", 0.4),
            priced("", "g_2", 0.6),
            refresh_reply(),
        ],
        CacheLifetime::FiveMinutes,
    )
    .budget(Some(1.0));
    arm(&mut session, MINUTE, Some(3));
    let start = session.clock.now();
    session.inbox.send(delivery("hi")).unwrap();
    let finished = spawn_run(&mut session);
    let first = start + Duration::from_secs(270);
    parked(&session.clock, first, "the first refresh");
    advance_to(&session, first);
    let second = start + Duration::from_secs(540);
    parked(&session.clock, second, "the second is due");
    advance_to(&session, second);
    let exit = second + MINUTE;
    parked(&session.clock, exit, "the first refresh spent the budget");
    advance_to(&session, exit);
    let wait = Deadline::after(DEADLINE);
    ended(&finished, &wait);
    assert_refreshes(&session, 1);
    let after = after_turns(&session);
    assert_eq!(after[0].payload["cost"], 0.6);
}

#[test]
fn a_prompt_while_warming_starts_a_turn_and_the_cap_counts_from_the_next_wait() {
    let mut session = session(
        vec![
            Scripted::text("ok."),
            Scripted::text("again."),
            refresh_reply(),
            refresh_reply(),
        ],
        CacheLifetime::FiveMinutes,
    );
    arm(&mut session, MINUTE, Some(2));
    let start = session.clock.now();
    session.inbox.send(delivery("hi")).unwrap();
    let finished = spawn_run(&mut session);
    session.clock.advance_when_parked(
        Some(start + Duration::from_secs(270)),
        None,
        Duration::from_secs(100),
        &Deadline::after(DEADLINE),
    );
    session.inbox.send(delivery("again")).unwrap();
    let second = start + Duration::from_secs(100);
    for at in [370, 640] {
        let due = start + Duration::from_secs(at);
        parked(&session.clock, due, "warming counts from the second turn");
        advance_to(&session, due);
    }
    // The cap ends 600 s after the second wait began, at 700 s.
    let exit = second + Duration::from_secs(600) + MINUTE;
    parked(&session.clock, exit, "idle counts from the second cap");
    advance_to(&session, exit);
    let wait = Deadline::after(DEADLINE);
    ended(&finished, &wait);
    let requests = session.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[2], capped(&requests[1]));
    assert_eq!(requests[3], capped(&requests[1]));
}

#[test]
fn a_failed_refresh_is_not_retried_and_stops_warming_with_a_notice() {
    let mut session = session(
        vec![
            Scripted::text("ok."),
            Scripted::failed(Failure {
                code: ErrorCode::ProviderUnavailable,
                message: "Overloaded.".into(),
                retry_after_ms: None,
                provider: None,
            }),
            refresh_reply(),
        ],
        CacheLifetime::FiveMinutes,
    );
    arm(&mut session, MINUTE, Some(2));
    let tap = Tap::new(&session.log);
    let start = session.clock.now();
    session.inbox.send(delivery("hi")).unwrap();
    let finished = spawn_run(&mut session);
    let due = start + Duration::from_secs(270);
    parked(&session.clock, due, "the refresh is due");
    advance_to(&session, due);
    let notice = tap.wait_for("notice");
    assert_eq!(notice.payload["code"], "provider_unavailable");
    assert!(
        notice.payload["message"]
            .as_str()
            .unwrap()
            .contains("Overloaded."),
        "{notice:?}"
    );
    assert!(!notice.is_durable(), "the notice is ephemeral");
    assert!(notice.turn_id.is_none());
    let exit = due + MINUTE;
    parked(&session.clock, exit, "idle counts from the failure");
    advance_to(&session, exit);
    let wait = Deadline::after(DEADLINE);
    ended(&finished, &wait);
    // One failed refresh, no retry, and its record under an id Fiber
    // minted, with the input it sent.
    assert_eq!(session.requests().len(), 2);
    assert_usage_only(&session, 1);
    assert_minted_refresh(&session);
}

/// Asserts the one refresh record after the turns carries an id Fiber
/// minted, no tokens and a `null` cost (`docs/events.md`, `usage_recorded`).
fn assert_minted_refresh(session: &Session) {
    let after = after_turns(session);
    let id = after[0].payload["generation_id"].as_str().unwrap();
    assert!(id.starts_with("fiber-"), "{id}");
    assert_eq!(after[0].payload["tokens"]["input"], 0);
    assert!(after[0].payload["cost"].is_null());
}

/// A refresh held by a running job goes at once when the job ends, and a
/// job running across that due park holds it again until the cache
/// expires: the late wake past the 550 s park to 580 s is the behaviour
/// under test.
#[test]
fn no_refresh_while_a_job_runs_and_one_at_once_when_it_ends_in_time() {
    let mut session = session(
        vec![Scripted::text("ok."), refresh_reply(), refresh_reply()],
        CacheLifetime::FiveMinutes,
    );
    let jobs = Arc::new(StubJobs::new([JobId("j_1".into())]));
    let looped = session.looped.take().unwrap();
    session.looped = Some(looped.jobs(Arc::clone(&jobs) as Arc<dyn Jobs>));
    let idle = 30 * MINUTE;
    arm(&mut session, idle, Some(2));
    let start = session.clock.now();
    session.inbox.send(delivery("hi")).unwrap();
    let finished = spawn_run(&mut session);
    // While a job runs the wait keeps only the jobs check, from the prompt.
    let check = start + idle;
    parked(&session.clock, check, "a running job holds the refresh");
    advance_short_of(&session, check, start + Duration::from_secs(280));
    parked(&session.clock, check, "still no refresh at 280 s");
    assert_refreshes(&session, 0);

    // The job ends before the cache does: the late refresh goes at once.
    jobs.set_running([]);
    wake(&session);
    let next = start + Duration::from_secs(550);
    parked(
        &session.clock,
        next,
        "the next counts from the late refresh",
    );
    assert_refreshes(&session, 1);

    // A job runs across that due instant and ends as the cache expires.
    jobs.set_running([JobId("j_1".into())]);
    let expired = start + Duration::from_secs(580);
    parked(&session.clock, next, "the due park before the late wake");
    // Late wake past the 550 s park to 580 s; the park is proven just above (ruling 6261259790).
    #[allow(
        clippy::disallowed_methods,
        reason = "late wake: one advance past a park proven at its exact instant just before (ruling 6261259790)"
    )]
    session
        .clock
        .advance(expired.saturating_duration_since(session.clock.now()));
    wake(&session);
    parked(&session.clock, check, "a running job holds the refresh");
    jobs.set_running([]);
    wake(&session);
    let exit = expired + idle;
    parked(&session.clock, exit, "an expired cache stops warming");
    advance_to(&session, exit);
    let wait = Deadline::after(DEADLINE);
    ended(&finished, &wait);
    assert_refreshes(&session, 1);
}

#[test]
fn a_shutdown_while_waiting_for_a_refresh_ends_run() {
    let mut session = session(
        vec![Scripted::text("ok."), refresh_reply()],
        CacheLifetime::FiveMinutes,
    );
    arm(&mut session, MINUTE, Some(2));
    let start = session.clock.now();
    session.inbox.send(delivery("hi")).unwrap();
    let finished = spawn_run(&mut session);
    parked(
        &session.clock,
        start + Duration::from_secs(270),
        "waiting to refresh",
    );
    session.cancel.shutdown(130);
    session.inbox.send(Delivery::Cancelled).unwrap();
    let wait = Deadline::after(DEADLINE);
    ended(&finished, &wait);
    assert_refreshes(&session, 0);
}

#[test]
fn a_shutdown_cancels_a_refresh_in_flight_and_records_its_usage() {
    let started = Arc::new(Mutex::new(None));
    let signal = Arc::clone(&started);
    let mut session = Session::wrapped(
        vec![Scripted::text("ok."), refresh_reply()],
        CacheLifetime::FiveMinutes,
        move |inner, _clock| {
            let (tx, rx) = mpsc::channel();
            *signal.lock().unwrap() = Some(rx);
            Arc::new(BlockSecond {
                inner,
                calls: AtomicUsize::new(0),
                started: tx,
            })
        },
    );
    arm(&mut session, MINUTE, Some(2));
    let start = session.clock.now();
    session.inbox.send(delivery("hi")).unwrap();
    let finished = spawn_run(&mut session);
    let due = start + Duration::from_secs(270);
    parked(&session.clock, due, "waiting to refresh");
    advance_to(&session, due);
    let blocked = started.lock().unwrap().take().unwrap();
    Deadline::after(DEADLINE)
        .recv(&blocked)
        .expect("the refresh is in flight");
    session.cancel.shutdown(130);
    let wait = Deadline::after(DEADLINE);
    ended(&finished, &wait);
    assert_eq!(session.requests().len(), 2);
    assert_usage_only(&session, 1);
    assert_minted_refresh(&session);
}

/// A provider whose second call blocks until cancelled, signalling when it
/// starts; every other call is the scripted one.
struct BlockSecond {
    inner: Arc<ScriptedProvider>,
    calls: AtomicUsize,
    started: mpsc::Sender<()>,
}

impl Provider for BlockSecond {
    fn wire_tools(
        &self,
        tools: &[contract::provider::ToolDefinition],
    ) -> Vec<serde_json::Map<String, serde_json::Value>> {
        fakes::wire_tools(tools)
    }

    fn call(&self, request: &ModelRequest) -> Box<dyn ModelCall> {
        let call = self.inner.call(request);
        if self.calls.fetch_add(1, Ordering::SeqCst) == 1 {
            let (cancel, cancelled) = mpsc::channel();
            Box::new(Blocked {
                started: self.started.clone(),
                cancel,
                cancelled: Mutex::new(cancelled),
            })
        } else {
            call
        }
    }
}

struct Blocked {
    started: mpsc::Sender<()>,
    cancel: mpsc::Sender<()>,
    cancelled: Mutex<mpsc::Receiver<()>>,
}

impl ModelCall for Blocked {
    #[track_caller]
    fn run(&self, _sink: &mut dyn FnMut(Delta)) -> Result<Reply, CallError> {
        self.started.send(()).unwrap();
        let got = Deadline::after(DEADLINE).recv(&self.cancelled.lock().unwrap());
        assert!(got.is_ok(), "the shutdown cancels the refresh");
        Err(CallError::Cancelled {
            usage: Box::new(CallUsage::unnamed(InputSize {
                bytes: 1000,
                media: false,
            })),
        })
    }

    fn cancel(&self) {
        let _sent = self.cancel.send(()).is_ok();
    }
}

/// A 5-minute session whose first model call moves the clock on by `by`
/// while it runs: the step is stamped before it, so the idle wait starts
/// `by` after the send.
fn advancing(by: Duration) -> Session {
    Session::wrapped(
        vec![Scripted::text("ok."), refresh_reply(), refresh_reply()],
        CacheLifetime::FiveMinutes,
        move |inner, clock| {
            Arc::new(Advance {
                inner,
                clock,
                by,
                calls: AtomicUsize::new(0),
            })
        },
    )
}

struct Advance {
    inner: Arc<ScriptedProvider>,
    clock: Arc<FakeClock>,
    by: Duration,
    calls: AtomicUsize,
}

impl Provider for Advance {
    fn wire_tools(
        &self,
        tools: &[contract::provider::ToolDefinition],
    ) -> Vec<serde_json::Map<String, serde_json::Value>> {
        fakes::wire_tools(tools)
    }

    fn call(&self, request: &ModelRequest) -> Box<dyn ModelCall> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            support::assert_no_parked(&self.clock);
            #[allow(
                clippy::disallowed_methods,
                reason = "no code under test waits on the clock (ruling 6179406086)"
            )]
            self.clock.advance(self.by);
        }
        self.inner.call(request)
    }
}

#[test]
fn a_failed_refresh_after_its_generation_writes_its_usage_then_the_notice() {
    let mut session = session(
        vec![
            Scripted::text("ok."),
            Scripted::failed_after(
                Failure {
                    code: ErrorCode::ProviderUnavailable,
                    message: "Overloaded.".into(),
                    retry_after_ms: None,
                    provider: None,
                },
                call_usage("gen_refresh"),
            ),
            refresh_reply(),
        ],
        CacheLifetime::FiveMinutes,
    );
    arm(&mut session, MINUTE, Some(2));
    let mut watcher = session.log.watch();
    let start = session.clock.now();
    session.inbox.send(delivery("hi")).unwrap();
    let finished = spawn_run(&mut session);
    let due = start + Duration::from_secs(270);
    parked(&session.clock, due, "the refresh is due");
    advance_to(&session, due);
    // No doc promises the relative order of `turn_completed`,
    // `usage_recorded` and `notice`, so collect the three under one
    // deadline and assert them as a set (`docs/testing.md`, "Event
    // streams"). Every wait takes what remains of that one deadline, so
    // the drain's reads share a single bound. `session_status` lines have
    // no position relative to the session's other lines and are set aside.
    // The watcher also carries initial-turn lines, so match only the three
    // required event identities without using one as a boundary.
    let wait = Deadline::after(DEADLINE);
    let mut seen: Vec<Envelope> = Vec::new();
    while seen.len() < 3 {
        let line = watcher
            .recv_timeout(wait.left())
            .expect("a line in time")
            .expect("the log outlives the turn")
            .expect("the log ended before the awaited line");
        if line.kind() == EventKind::SessionStatus {
            continue;
        }
        // `==` and not `match`: a `_` arm on the enum would trip
        // `wildcard_enum_match_arm` (`docs/code-quality/lints.md`).
        let kind = line.kind();
        let required = if kind == EventKind::TurnCompleted || kind == EventKind::Notice {
            true
        } else if kind == EventKind::UsageRecorded {
            line.payload["generation_id"] == "gen_refresh"
        } else {
            false
        };
        if required {
            seen.push(line);
        }
    }
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&seen),
        &([
            EventKind::Notice,
            EventKind::TurnCompleted,
            EventKind::UsageRecorded,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let usage = seen
        .iter()
        .find(|line| {
            line.kind() == EventKind::UsageRecorded
                && line.payload["generation_id"] == "gen_refresh"
        })
        .expect("a usage_recorded line");
    assert!(usage.turn_id.is_none(), "a refresh belongs to no turn");
    assert!(usage.action_id.is_none(), "a refresh belongs to no action");
    assert_eq!(usage.payload["generation_id"], "gen_refresh");
    let notice = seen
        .iter()
        .find(|line| {
            line.kind() == EventKind::Notice && line.payload["code"] == "provider_unavailable"
        })
        .expect("a notice line");
    assert_eq!(notice.payload["code"], "provider_unavailable");
    assert!(!notice.is_durable(), "the notice is ephemeral");
    assert!(notice.turn_id.is_none());
    let exit = due + MINUTE;
    parked(&session.clock, exit, "idle counts from the failure");
    advance_to(&session, exit);
    let wait = Deadline::after(DEADLINE);
    ended(&finished, &wait);
    assert_eq!(session.requests().len(), 2);
    let after = after_turns(&session);
    fakes::event_kinds::assert_kinds_multiset(
        &(after.iter().map(|l| l.kind()).collect::<Vec<_>>()),
        &[EventKind::UsageRecorded],
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_switch_while_warming_sends_no_refresh_and_restarts_idle_from_the_switch() {
    use support::model as model_delivery;

    let next: Arc<ScriptedProvider> = Arc::new(ScriptedProvider::new(vec![]));
    let prepare: r#loop::Prepare = Arc::new(
        move |args: &contract::commands::ModelArgs,
              _label: Option<&str>,
              chosen: Option<contract::ThinkingLevel>| {
            let _ = chosen;
            Ok(r#loop::Prepared {
                provider: Arc::clone(&next) as Arc<dyn contract::provider::Provider>,
                model: r#loop::Model {
                    reference: args.model.clone(),
                    cost: None,
                    subscription: false,
                },
                thinking: None,
                chosen: None,
                credential: Some("work".into()),
                cache_lifetime: CacheLifetime::FiveMinutes,
                context_window: fakes::CONTEXT_WINDOW,
                addendum: None,
                compaction: r#loop::CompactionSettings::default(),
                reviewer: Err(contract::shapes::Failure {
                    code: ErrorCode::NoModel,
                    message: r#loop::NO_MODEL_MESSAGE.into(),
                    retry_after_ms: None,
                    provider: None,
                }),
                web_search: r#loop::Hosted::Keep,
                notices: Vec::new(),
                applied: None,
                credential_files: Vec::new(),
                observe: None,
                reviewer_observe: None,
            })
        },
    );
    let mut session = session(
        vec![Scripted::text("ok."), refresh_reply()],
        CacheLifetime::FiveMinutes,
    );
    {
        let looped = session
            .looped
            .take()
            .unwrap()
            .switcher(prepare, r#loop::Switchable { chosen: None });
        session.looped = Some(looped);
    }
    arm(&mut session, MINUTE, Some(2));
    let start = session.clock.now();
    session.inbox.send(delivery("hi")).unwrap();
    let finished = spawn_run(&mut session);
    let turn_lines = session.events_until("the first turn completion", |line| {
        line.kind() == EventKind::TurnCompleted
    });
    // Warming after the turn: the first refresh is due 30 s before 5 min.
    parked(
        &session.clock,
        start + Duration::from_secs(270),
        "the refresh is due",
    );
    assert_refreshes(&session, 0);
    // A switch at t1, before anything refreshes.
    let switched = start + Duration::from_secs(100);
    advance_short_of(&session, start + Duration::from_secs(270), switched);
    session
        .inbox
        .send(model_delivery("fake/model-2", None))
        .unwrap();
    // The idle exit lands at the switch plus the delay, not at the cap plus it.
    let exit = switched + MINUTE;
    parked(&session.clock, exit, "idle counts from the switch");
    advance_to(&session, exit);
    let wait = Deadline::after(DEADLINE);
    ended(&finished, &wait);
    assert_refreshes(&session, 0);
    let after = after_turns(&session);
    fakes::event_kinds::assert_kinds_multiset(
        &(after.iter().map(|l| l.kind()).collect::<Vec<_>>()),
        &[EventKind::ModelChanged],
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let switch_lines = session.events_until("the model_changed line", |line| {
        line.kind() == EventKind::ModelChanged
    });
    let mut stream = turn_lines;
    stream.extend(switch_lines);
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&stream),
        &[OPENING, STEP, REPLY, ENDED, &["model_changed"]].concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_during_turn_switch_followed_by_a_turn_keeps_warming_the_new_cache() {
    use support::model as model_delivery;

    let next: Arc<ScriptedProvider> = Arc::new(ScriptedProvider::new(vec![
        Scripted::text("again."),
        refresh_reply(),
        refresh_reply(),
    ]));
    let for_prepare = Arc::clone(&next);
    let prepare: r#loop::Prepare = Arc::new(
        move |args: &contract::commands::ModelArgs,
              _label: Option<&str>,
              chosen: Option<contract::ThinkingLevel>| {
            let _ = chosen;
            Ok(r#loop::Prepared {
                provider: Arc::clone(&for_prepare) as Arc<dyn contract::provider::Provider>,
                model: r#loop::Model {
                    reference: args.model.clone(),
                    cost: None,
                    subscription: false,
                },
                thinking: None,
                chosen: None,
                credential: Some("work".into()),
                cache_lifetime: CacheLifetime::FiveMinutes,
                context_window: fakes::CONTEXT_WINDOW,
                addendum: None,
                compaction: r#loop::CompactionSettings::default(),
                reviewer: Err(contract::shapes::Failure {
                    code: ErrorCode::NoModel,
                    message: r#loop::NO_MODEL_MESSAGE.into(),
                    retry_after_ms: None,
                    provider: None,
                }),
                web_search: r#loop::Hosted::Keep,
                notices: Vec::new(),
                applied: None,
                credential_files: Vec::new(),
                observe: None,
                reviewer_observe: None,
            })
        },
    );
    // The first turn's call sends the switch while it runs: it waits in
    // `pending` for the next turn boundary.
    let mut session = Session::with_tools_injecting(
        vec![Scripted::text("ok.")],
        vec![model_delivery("fake/model-2", None)],
        Vec::new(),
    );
    {
        let looped = session
            .looped
            .take()
            .unwrap()
            .switcher(prepare, r#loop::Switchable { chosen: None });
        session.looped = Some(looped);
    }
    arm(&mut session, MINUTE, Some(2));
    let start = session.clock.now();
    session.inbox.send(delivery("hi")).unwrap();
    assert_eq!(
        session.turn(),
        Some(contract::events::TurnOutcome::Completed)
    );
    let first_lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(first_lines
            .iter()
            .map(|line| line.kind())
            .collect::<Vec<_>>()),
        &([
            EventKind::SessionStarted,
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::AssistantMessageDelta,
            EventKind::AssistantMessageDelta,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::ModelChanged,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    // The next turn uses the pending switch and takes the queued prompt
    // immediately, without parking idle before its first request.
    session.inbox.send(delivery("again")).unwrap();
    assert_eq!(
        session.turn(),
        Some(contract::events::TurnOutcome::Completed)
    );
    let second_lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(second_lines
            .iter()
            .map(|line| line.kind())
            .collect::<Vec<_>>()),
        &([
            EventKind::PreambleBuilt,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::AssistantMessageDelta,
            EventKind::AssistantMessageDelta,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let finished = spawn_run(&mut session);
    let first = start + Duration::from_secs(270);
    parked(&session.clock, first, "the new cache's first refresh");
    advance_to(&session, first);
    let second = first + Duration::from_secs(270);
    parked(&session.clock, second, "the second counts from the first");
    advance_to(&session, second);
    let exit = start + Duration::from_secs(600) + MINUTE;
    parked(&session.clock, exit, "idle counts from the second cap");
    advance_to(&session, exit);
    let wait = Deadline::after(DEADLINE);
    ended(&finished, &wait);
    // One step on each provider, then two refreshes of the second step,
    // capped at one token.
    assert_eq!(session.requests().len(), 1);
    let requests = next.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].max_output_tokens, None);
    assert_eq!(requests[1], capped(&requests[0]));
    assert_eq!(requests[2], capped(&requests[0]));
    let after = after_turns(&session);
    fakes::event_kinds::assert_kinds_multiset(
        &(after.iter().map(|l| l.kind()).collect::<Vec<_>>()),
        &[EventKind::UsageRecorded, EventKind::UsageRecorded],
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let lines = log::read(&session.dir).unwrap();
    let changed: Vec<&contract::Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::ModelChanged)
        .collect();
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].payload["after"]["model"], "fake/model-2");
    let count = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&count);
    let refresh_lines = session.events_until("two cache refreshes", move |line| {
        line.kind() == EventKind::UsageRecorded && seen.fetch_add(1, Ordering::SeqCst) == 1
    });
    let mut stream = first_lines;
    stream.extend(second_lines);
    stream.extend(refresh_lines);
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&stream),
        &[
            OPENING,
            STEP,
            REPLY,
            ENDED,
            SWITCHED_OPENING,
            STEP,
            REPLY,
            ENDED,
            &["usage_recorded", "usage_recorded"],
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_cache_refresh_sends_no_before_model_call_hook() {
    let mut session = session(
        vec![Scripted::text("ok."), refresh_reply(), refresh_reply()],
        CacheLifetime::FiveMinutes,
    );
    let counting = CountingHooks::new();
    session.looped = session
        .looped
        .take()
        .map(|looped| looped.hooks(Arc::clone(&counting) as Arc<dyn contract::hook::Hooks>));
    arm(&mut session, MINUTE, Some(2));
    let start = session.clock.now();
    session.inbox.send(delivery("hi")).unwrap();
    let finished = spawn_run(&mut session);
    // The turn's step ran the hook once; each refresh resends the step's
    // request without it.
    for at in [270, 540] {
        let due = start + Duration::from_secs(at);
        parked(&session.clock, due, "a refresh is due");
        advance_to(&session, due);
    }
    let exit = start + Duration::from_secs(600) + MINUTE;
    parked(&session.clock, exit, "idle counts from 600 s");
    advance_to(&session, exit);
    let wait = Deadline::after(DEADLINE);
    ended(&finished, &wait);
    assert_eq!(counting.calls(), 1);
    assert_refreshes(&session, 2);
}
