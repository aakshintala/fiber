//! `host.ask` (`docs/extensions.md`, "Commands and screens"): the Lua half
//! and the scheduler arm, with a fake clock and an `mpsc` inbox standing in
//! for the loop, which acks each `Resolved` it receives. Every receive has
//! one named wall-clock deadline.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code"
)]

use fakes::MUST_SUCCEED_WITHIN;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use contract::RequestId;
use contract::commands::{Reply, ReplyAnswer};
use contract::events::{Interaction, InteractionRequested, ResolvedBy};
use contract::inbox::{Ack, Delivery};
use fakes::Deadline;
use fakes::clock::FakeClock;

use crate::{Error, LuaExtension};

/// `clock` as the extension's clock.
fn clocked(clock: &Arc<FakeClock>) -> Arc<dyn contract::clock::Clock> {
    Arc::clone(clock) as _
}

/// The extension `init`, delivering to `inbox`, answered when `answerable`.
fn extension(
    init: &str,
    clock: &Arc<FakeClock>,
    inbox: mpsc::Sender<Delivery>,
    answerable: bool,
) -> (fakes::TempDir, Arc<LuaExtension>) {
    let dir = fakes::TempDir::new("fiber-ask");
    std::fs::write(dir.path().join("init.lua"), init).unwrap();
    let ext = Arc::new(LuaExtension::new(
        "ext",
        dir.path(),
        "/nonexistent-fiber-home",
        clocked(clock),
    ));
    ext.deliver_to(inbox);
    ext.set_answerable(answerable);
    (dir, ext)
}

fn command(run: &str) -> String {
    format!(
        "fiber.command(\"go\", {{ timeout = 5000, run = function() {run} end }})\n",
        run = run
    )
}

#[track_caller]
fn interaction(rx: &mpsc::Receiver<Delivery>, wait: &Deadline) -> InteractionRequested {
    let Delivery::Interaction(requested) = wait.recv(rx).expect("the Interaction arrives") else {
        panic!("an unexpected delivery arrives");
    };
    requested
}

/// Answers `id` and acks the `Resolved`, so the parked call resumes; the
/// driver's answer follows.
#[track_caller]
fn answer(
    ext: &Arc<LuaExtension>,
    rx: &mpsc::Receiver<Delivery>,
    wait: &Deadline,
    reply: Reply,
) -> mpsc::Receiver<bool> {
    let (tx, accepted) = mpsc::channel();
    let ack = Ack(Box::new(move |answer| {
        let _sent = tx.send(answer.is_ok());
    }));
    assert!(
        ext.answer(reply, ack).is_none(),
        "a held ask takes the answer"
    );
    let Delivery::Resolved(_, ack) = wait.recv(rx).expect("the Resolved arrives") else {
        panic!("a Resolved arrives");
    };
    (ack.0)(Ok(None));
    accepted
}

#[test]
fn not_answerable_returns_declined_at_once() {
    let clock = FakeClock::new();
    let (inbox_tx, rx) = mpsc::channel();
    let (_dir, ext) = extension(
        &command("return json.encode(host.ask(\"confirm\", { prompt = \"go?\" }))"),
        &clock,
        inbox_tx,
        false,
    );
    let held = Arc::clone(&ext);
    assert_eq!(
        fakes::within(
            "held.command",
            Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            move || held.command("go", "")
        )
        .unwrap(),
        "{\"declined\":true}"
    );
    assert!(rx.try_recv().is_err(), "nothing reaches the inbox");
}

#[test]
fn an_answerable_confirm_round_trips() {
    let clock = FakeClock::new();
    let (inbox_tx, rx) = mpsc::channel();
    let (_dir, ext) = extension(
        &command(
            "local answer = host.ask(\"confirm\", { prompt = \"go?\" }) return tostring(answer.confirmed)",
        ),
        &clock,
        inbox_tx,
        true,
    );
    let held = Arc::clone(&ext);
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _sent = done_tx.send(held.command("go", ""));
    });
    let requested = interaction(&rx, &Deadline::after(MUST_SUCCEED_WITHIN));
    assert_eq!(requested.extension.as_deref(), Some("ext"));
    assert!(
        requested.request_id.0.starts_with("r_"),
        "the ask mints its request id"
    );
    let accepted = answer(
        &ext,
        &rx,
        &Deadline::after(MUST_SUCCEED_WITHIN),
        Reply {
            request_id: requested.request_id,
            answer: ReplyAnswer::Confirmed { confirmed: true },
        },
    );
    assert!(
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&accepted)
            .expect("the reply is answered"),
        "the reply is accepted once the line is in the log"
    );
    assert_eq!(
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&done_rx)
            .expect("the command returns")
            .unwrap(),
        "true"
    );
}

#[test]
fn each_kinds_answer_table_round_trips_to_lua() {
    let cases = [
        (
            "select",
            "host.ask(\"select\", { prompt = \"go?\", options = {{ label = \"a\" }, { label = \"b\" }} })",
            ReplyAnswer::Labels {
                labels: vec!["b".into()],
            },
            "answer.labels[1]",
            "b",
        ),
        (
            "multi_select",
            "host.ask(\"multi_select\", { prompt = \"go?\", options = {{ label = \"a\" }, { label = \"b\" }} })",
            ReplyAnswer::Labels { labels: vec![] },
            "tostring(#answer.labels)",
            "0",
        ),
        (
            "text_input",
            "host.ask(\"text_input\", { prompt = \"go?\" })",
            ReplyAnswer::Text { text: "hi".into() },
            "answer.text",
            "hi",
        ),
    ];
    for (kind, ask, answered, read, want) in cases {
        let clock = FakeClock::new();
        let (inbox_tx, rx) = mpsc::channel();
        let (_dir, ext) = extension(
            &command(&format!("local answer = {ask} return {read}")),
            &clock,
            inbox_tx,
            true,
        );
        let held = Arc::clone(&ext);
        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _sent = done_tx.send(held.command("go", ""));
        });
        let requested = interaction(&rx, &Deadline::after(MUST_SUCCEED_WITHIN));
        let accepted = answer(
            &ext,
            &rx,
            &Deadline::after(MUST_SUCCEED_WITHIN),
            Reply {
                request_id: requested.request_id,
                answer: answered,
            },
        );
        assert!(Deadline::after(MUST_SUCCEED_WITHIN).recv(&accepted).is_ok());
        assert_eq!(
            Deadline::after(MUST_SUCCEED_WITHIN)
                .recv(&done_rx)
                .expect("the command returns")
                .unwrap(),
            want,
            "{kind} round-trips"
        );
    }
}

#[test]
fn a_form_answer_with_a_note_round_trips() {
    let clock = FakeClock::new();
    let (inbox_tx, rx) = mpsc::channel();
    let (_dir, ext) = extension(
        &command(
            "local answer = host.ask(\"form\", { fields = {\
             { header = \"A\", question = \"First?\", options = {{ label = \"a\" }, { label = \"b\" }} },\
             { header = \"B\", question = \"Second?\", options = {{ label = \"c\" }} } } })\
             return answer.answers[1].labels[1] .. \"/\" .. (answer.answers[1].text or \"-\") .. \"/\" .. \
             tostring(answer.answers[2].skipped) .. \"/\" .. (answer.note or \"-\")",
        ),
        &clock,
        inbox_tx,
        true,
    );
    let held = Arc::clone(&ext);
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _sent = done_tx.send(held.command("go", ""));
    });
    let requested = interaction(&rx, &Deadline::after(MUST_SUCCEED_WITHIN));
    let accepted = answer(
        &ext,
        &rx,
        &Deadline::after(MUST_SUCCEED_WITHIN),
        Reply {
            request_id: requested.request_id,
            answer: ReplyAnswer::Form {
                answers: vec![
                    contract::commands::SentFormAnswer::Answered {
                        labels: vec!["a".into()],
                        text: Some("extra".into()),
                    },
                    contract::commands::SentFormAnswer::Skipped {
                        skipped: contract::shapes::True,
                    },
                ],
                note: Some("n".into()),
            },
        },
    );
    assert!(Deadline::after(MUST_SUCCEED_WITHIN).recv(&accepted).is_ok());
    assert_eq!(
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&done_rx)
            .expect("the command returns")
            .unwrap(),
        "a/extra/true/n"
    );
}

#[test]
fn a_timed_out_ask_is_declined_by_fiber_and_late_answers_hand_back() {
    let clock = FakeClock::new();
    let (inbox_tx, rx) = mpsc::channel();
    let dir = fakes::TempDir::new("fiber-ask");
    std::fs::write(
        dir.path().join("init.lua"),
        "fiber.command(\"go\", { timeout = 200, run = function() return host.ask(\"confirm\", { prompt = \"go?\" }) end })\n",
    )
    .unwrap();
    let ext = Arc::new(LuaExtension::new(
        "ext",
        dir.path(),
        "/nonexistent-fiber-home",
        clocked(&clock),
    ));
    ext.deliver_to(inbox_tx);
    ext.set_answerable(true);
    let held = Arc::clone(&ext);
    let (done_tx, done_rx) = mpsc::channel();
    let caller_handle = std::thread::spawn(move || {
        let _sent = done_tx.send(held.command("go", ""));
    });
    let caller_id = caller_handle.thread().id();
    let requested = interaction(&rx, &Deadline::after(MUST_SUCCEED_WITHIN));
    // The caller waits at the deadline plus the grace once the callback parks;
    // the scheduler parks its wake at the deadline itself.
    let deadline = clock.origin() + Duration::from_millis(200);
    let grace = clock.origin() + Duration::from_millis(1200);
    assert!(
        clock.await_thread_parked(
            caller_id,
            Some(grace),
            fakes::Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        "the caller parks at the command deadline plus the grace"
    );
    let parked = clock
        .mark_parked(deadline, fakes::Deadline::after(MUST_SUCCEED_WITHIN))
        .expect("the scheduler parks at the command deadline");
    let parked = parked.threads();
    assert_eq!(
        parked.len(),
        1,
        "only the scheduler parks at the command deadline"
    );
    let vm = parked.into_iter().next().expect("the scheduler thread");
    clock.advance_when_parked(
        Some(deadline),
        Some(vm),
        Duration::from_millis(200),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    let Delivery::Resolved(resolved, _) = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .expect("the decline arrives")
    else {
        panic!("a decline arrives");
    };
    assert_eq!(resolved.request_id, requested.request_id);
    assert_eq!(resolved.by, ResolvedBy::Fiber);
    let Err(Error::Timeout { .. }) = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&done_rx)
        .expect("the command ends")
    else {
        panic!("the command fails timed out");
    };
    let (tx, _) = mpsc::channel();
    let ack = Ack(Box::new(move |_| {
        let _sent = tx.send(());
    }));
    assert!(
        ext.answer(
            Reply {
                request_id: requested.request_id,
                answer: ReplyAnswer::Confirmed { confirmed: true },
            },
            ack
        )
        .is_some(),
        "a late answer hands back, for the loop's stale_request"
    );
}

#[test]
fn a_timer_that_asks_and_expires_is_declined_the_same_way() {
    let clock = FakeClock::new();
    let (inbox_tx, rx) = mpsc::channel();
    let (_dir, ext) = extension(
        "fiber.command(\"go\", { timeout = 5000, run = function()\n\
         host.after(50, function() host.ask(\"confirm\", { prompt = \"late?\" }) end, { timeout = 100 })\n\
         return \"set\" end })\n",
        &clock,
        inbox_tx,
        true,
    );
    let held = Arc::clone(&ext);
    assert_eq!(
        fakes::within(
            "held.command",
            Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            move || held.command("go", "")
        )
        .unwrap(),
        "set"
    );
    // The first due has only the scheduler parked. Later, an abandonment
    // worker may also park on this clock; advances must follow the scheduler.
    let scheduler = clock
        .mark_parked(
            clock.origin() + Duration::from_millis(50),
            Deadline::after(MUST_SUCCEED_WITHIN),
        )
        .expect("the timer scheduler parks at its first due")
        .threads()
        .into_iter()
        .next()
        .expect("the timer scheduler thread");
    clock.advance_when_parked(
        Some(clock.origin() + Duration::from_millis(50)),
        Some(scheduler),
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    let requested = interaction(&rx, &Deadline::after(MUST_SUCCEED_WITHIN));
    clock.advance_when_parked(
        Some(clock.origin() + Duration::from_millis(150)),
        Some(scheduler),
        Duration::from_millis(100),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    let Delivery::Resolved(resolved, _) = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .expect("the decline arrives")
    else {
        panic!("a decline arrives");
    };
    assert_eq!(resolved.request_id, requested.request_id);
    assert_eq!(resolved.by, ResolvedBy::Fiber);
}

#[test]
fn two_commands_asking_in_sequence_keep_the_stream() {
    let clock = FakeClock::new();
    let (inbox_tx, rx) = mpsc::channel();
    let dir = fakes::TempDir::new("fiber-ask");
    std::fs::write(
        dir.path().join("init.lua"),
        "fiber.command(\"first\", { timeout = 5000, run = function()\n\
         local answer = host.ask(\"confirm\", { prompt = \"one?\" })\n\
         return \"first-\" .. tostring(answer.confirmed) end })\n\
         fiber.command(\"second\", { timeout = 5000, run = function()\n\
         local answer = host.ask(\"confirm\", { prompt = \"two?\" })\n\
         return \"second-\" .. tostring(answer.confirmed) end })\n",
    )
    .unwrap();
    let ext = Arc::new(LuaExtension::new(
        "ext",
        dir.path(),
        "/nonexistent-fiber-home",
        clocked(&clock),
    ));
    ext.deliver_to(inbox_tx);
    ext.set_answerable(true);
    let (first_tx, first_rx) = mpsc::channel();
    let (second_tx, second_rx) = mpsc::channel();
    let first_ext = Arc::clone(&ext);
    std::thread::spawn(move || {
        let _sent = first_tx.send(first_ext.command("first", ""));
    });
    let first = interaction(&rx, &Deadline::after(MUST_SUCCEED_WITHIN));
    assert!(
        matches!(&first.interaction, Interaction::Confirm { prompt } if prompt == "one?"),
        "the first ask's request is observed before the second starts"
    );
    let second_ext = Arc::clone(&ext);
    std::thread::spawn(move || {
        let _sent = second_tx.send(second_ext.command("second", ""));
    });
    assert!(
        Deadline::after(Duration::from_millis(200))
            .recv(&rx)
            .is_err(),
        "the second command does not start while the first is parked"
    );
    let accepted = answer(
        &ext,
        &rx,
        &Deadline::after(MUST_SUCCEED_WITHIN),
        Reply {
            request_id: first.request_id,
            answer: ReplyAnswer::Confirmed { confirmed: true },
        },
    );
    assert!(Deadline::after(MUST_SUCCEED_WITHIN).recv(&accepted).is_ok());
    assert_eq!(
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&first_rx)
            .expect("the first returns")
            .unwrap(),
        "first-true"
    );
    let second = interaction(&rx, &Deadline::after(MUST_SUCCEED_WITHIN));
    let accepted = answer(
        &ext,
        &rx,
        &Deadline::after(MUST_SUCCEED_WITHIN),
        Reply {
            request_id: second.request_id,
            answer: ReplyAnswer::Confirmed { confirmed: false },
        },
    );
    assert!(Deadline::after(MUST_SUCCEED_WITHIN).recv(&accepted).is_ok());
    assert_eq!(
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&second_rx)
            .expect("the second returns")
            .unwrap(),
        "second-false"
    );
}

#[test]
fn disposing_with_an_ask_held_routes_nothing() {
    let clock = FakeClock::new();
    let (inbox_tx, rx) = mpsc::channel();
    let (_dir, ext) = extension(
        &command("return host.ask(\"confirm\", { prompt = \"go?\" })"),
        &clock,
        inbox_tx,
        true,
    );
    let held = Arc::clone(&ext);
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _sent = done_tx.send(held.command("go", ""));
    });
    let _ = interaction(&rx, &Deadline::after(MUST_SUCCEED_WITHIN));
    ext.dispose();
    assert!(
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&done_rx)
            .expect("the command ends")
            .is_err(),
        "the parked command ends with the dispose"
    );
    assert!(rx.try_recv().is_err(), "the decline is dropped");
}

#[test]
fn sealing_declines_new_asks_and_hands_answers_back() {
    let clock = FakeClock::new();
    let (inbox_tx, rx) = mpsc::channel();
    let (_dir, ext) = extension(
        &command("return json.encode(host.ask(\"confirm\", { prompt = \"go?\" }))"),
        &clock,
        inbox_tx,
        true,
    );
    ext.seal();
    let held = Arc::clone(&ext);
    assert_eq!(
        fakes::within(
            "held.command",
            Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            move || held.command("go", "")
        )
        .unwrap(),
        "{\"declined\":true}"
    );
    assert!(rx.try_recv().is_err(), "a sealed ask writes nothing");
    let (tx, _) = mpsc::channel();
    let ack = Ack(Box::new(move |_| {
        let _sent = tx.send(());
    }));
    assert!(
        ext.answer(
            Reply {
                request_id: RequestId("r_held".into()),
                answer: ReplyAnswer::Confirmed { confirmed: true },
            },
            ack
        )
        .is_some(),
        "a sealed answer hands back"
    );
}

#[test]
fn bad_specs_raise_strings_and_nothing_reaches_the_inbox() {
    let clock = FakeClock::new();
    let (inbox_tx, rx) = mpsc::channel();
    let (_dir, ext) = extension(
        "fiber.command(\"go\", { timeout = 5000, run = function()\n\
         local function trial(kind, spec)\n\
         local ok, err = pcall(host.ask, kind, spec)\n\
         return tostring(ok) .. \":\" .. type(err) .. \":\" .. tostring(err)\n\
         end\n\
         return trial(\"approve\", { prompt = \"x\" }) .. \"|\" ..\n\
         trial(\"confirm\", { prompt = \"x\", options = {} }) .. \"|\" ..\n\
         trial(\"select\", { prompt = \"x\", options = {} }) .. \"|\" ..\n\
         trial(\"form\", { fields = {} }) .. \"|\" ..\n\
         trial(\"select\", { prompt = \"x\", options = {{ label = \"a\" }, { label = \"a\" }} }) .. \"|\" ..\n\
         trial(\"confirm\", {})\n\
         end })\n",
        &clock,
        inbox_tx,
        true,
    );
    let held = Arc::clone(&ext);
    let got = fakes::within(
        "held.command",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || held.command("go", ""),
    )
    .unwrap();
    for (part, key) in got
        .split('|')
        .zip(["approve", "options", "option", "field", "\"a\"", "prompt"])
    {
        assert!(
            part.starts_with("false:string:host.ask: "),
            "a bad spec raises a string: {part}"
        );
        assert!(part.contains(key), "the error names {key:?}: {part}");
    }
    assert!(rx.try_recv().is_err(), "nothing reaches the inbox");
}

#[test]
fn host_ask_in_init_lua_raises_not_available() {
    let clock = FakeClock::new();
    let dir = fakes::TempDir::new("fiber-ask");
    std::fs::write(
        dir.path().join("init.lua"),
        "local ok, err = pcall(host.ask, \"confirm\", { prompt = \"go?\" })\n\
         ENTRY = tostring(ok) .. \"/\" .. tostring(err.code) .. \"/\" .. tostring(err)\n\
         fiber.command(\"go\", { timeout = 5000, run = function() return ENTRY end })\n",
    )
    .unwrap();
    let ext = LuaExtension::new(
        "ext",
        dir.path(),
        "/nonexistent-fiber-home",
        clocked(&clock),
    );
    let ext = Arc::new(ext);
    let held = Arc::clone(&ext);
    assert_eq!(
        fakes::within(
            "held.command",
            Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            move || held.command("go", "")
        )
        .unwrap(),
        "false/not_available/host.ask: not available while init.lua runs"
    );
}
