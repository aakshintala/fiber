//! [`super::hub_exit_window`]'s tests that pass the close grace on a moved
//! clock.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;
use std::time::Duration;

use serde_json::json;
use support::moved_clock::{Mark, MovedClock};
use support::{Socket, connect_detached_hub_with_serve, subscribe_as, until, until_after};

use super::hub_exit_window::{
    World, answers, assert_closing, close, command, import, is_answer, started,
};

impl World {
    /// [`World::new`], with the hub and its sessions on a moved clock.
    fn moved(turns: usize) -> Self {
        let mut world = Self::new(turns);
        world.clock = Some(MovedClock::new(world.setup.root.path()));
        world
    }

    /// Moves the clock past the grace of the teardown's wait for a reader
    /// still in a command. `mark` is taken before the close.
    fn pass_teardown_grace(&self, mark: Mark) {
        let clock = self.clock.as_ref().unwrap();
        let parked = clock.wait_parked(mark, self.setup.deadline);
        clock.advance(&[&parked], Duration::from_secs(3));
    }

    /// Closes the session through `send`, and moves the clock past the grace
    /// of the close's wait for the held command's answer.
    fn close_past_answer_grace<T>(&self, send: impl FnOnce() -> T) -> T {
        self.past_grace("session.close_answers", send)
    }

    /// Runs `act`, waits for the session to wait on `limit`, and moves the
    /// clock past that limit's 2 s grace and flush margin.
    fn past_grace<T>(&self, limit: &'static str, act: impl FnOnce() -> T) -> T {
        let clock = self.clock.as_ref().unwrap();
        let mark = clock.mark(limit);
        let result = act();
        let parked = clock.wait_parked(mark, self.setup.deadline);
        clock.advance(&[&parked], Duration::from_secs(3));
        result
    }

    /// [`World::client`], with the hub and its sessions on the moved clock.
    fn moved_client(&self) -> Socket {
        let mut serve = self.setup.fiber_debug_build(&["hub", "serve"]);
        let (key, value) = self.clock.as_ref().unwrap().env();
        serve.env(key, value);
        connect_detached_hub_with_serve(&self.setup, &self.hub, serve, true).pumped()
    }
}

#[test]
fn a_command_held_past_the_close_grace_is_rejected_indeterminate_once_and_not_rerouted() {
    let world = World::moved(2);
    let id = world.id.clone();
    let first = world.moved_client();
    subscribe_as(&first, "c_sub", &id);
    world.hold_imports();
    first.send(&import("c_q", &id));
    let writer = world.await_import();
    let held = world.session_pids();

    let second = world.moved_client();
    subscribe_as(&second, "c_sub2", &id);
    let teardown = world.clock.as_ref().unwrap().mark("session.close_teardown");
    world.close_past_answer_grace(|| {
        second.send(&close(&id));
        let close_ack = support::recv_answer(&second, "c_close", "the accepted close");
        assert_eq!(close_ack["kind"], "command_accepted", "{close_ack}");
    });
    // Never released: the grace passes with the command still running.
    let lines = until(&first, "the cut answer for c_q", |line| {
        is_answer(line, "c_q")
    });
    let cut = answers(&lines, "c_q");
    assert_eq!(cut.len(), 1, "{lines:?}");
    assert_eq!(cut[0]["kind"], "command_rejected", "{lines:?}");
    assert_eq!(cut[0]["payload"]["code"], "indeterminate", "{lines:?}");
    // The teardown waits its grace again for the reader held in the command.
    world.pass_teardown_grace(teardown);
    // The reader is still inside the command, and the process ends anyway.
    world.await_exit(&held);
    drop(writer);

    first.send(&command("c_after", &id, "tools", &json!({})));
    let after = until(&first, "c_after's acknowledgement", |line| {
        is_answer(line, "c_after")
    });
    assert!(
        answers(&after, "c_q").is_empty(),
        "no second answer for the command before c_after's: {after:?}"
    );
    assert_closing(&after, "c_after");
    let written = world.diagnostics();
    assert_eq!(written.len(), 1, "{written:?}");
    assert_eq!(written[0]["level"], "warn", "{written:?}");
    assert_eq!(written[0]["code"], "timeout", "{written:?}");
    let log = world.log();
    assert_eq!(
        started(&log),
        2,
        "the ask and held run; c_after is rejected while closing: {log:?}"
    );
    drop((first, second));
    world.finish();
}

#[test]
fn a_full_subscribe_in_the_post_close_exit_window_resumes_while_the_log_exists() {
    // A hub subscribe naming an exited session resumes it; only a
    // vanished log is refused `session_not_found` (`docs/invocation.md`,
    // "Driver commands", `subscribe`). The close below exits the session
    // while its import is still held, so the subscribe lands in the
    // post-close exit/retirement window: the log is present and ends in
    // `fiber_exited`, and the answer must resume, not refuse.
    let world = World::moved(2);
    let id = world.id.clone();
    let first = world.moved_client();
    subscribe_as(&first, "c_sub", &id);
    world.hold_imports();
    first.send(&import("c_q", &id));
    let writer = world.await_import();
    let held = world.session_pids();
    assert!(!held.is_empty(), "the held run is a session process");

    let second = world.moved_client();
    let second_sub = subscribe_as(&second, "c_sub2", &id);
    let teardown = world.clock.as_ref().unwrap().mark("session.close_teardown");
    world.close_past_answer_grace(|| second.send(&close(&id)));
    // Both signals are collected as a set: no doc orders the close
    // acknowledgement against `fiber_exited` (`docs/testing.md`,
    // "Event streams"), so the wait ends when both have arrived,
    // whichever comes first. The fold may replay the ask run's own exit
    // before the close is answered; the socket-absent, process-exit and
    // log checks below prove the close-caused teardown happened.
    let mut saw_ack = false;
    let mut saw_exited = false;
    let both = until_after(
        &second,
        &second_sub,
        "the close acknowledgement and the close-caused exit",
        |line| {
            if is_answer(line, "c_close") {
                saw_ack = true;
            }
            if line["kind"] == "fiber_exited" {
                saw_exited = true;
            }
            saw_ack && saw_exited
        },
    );
    let ack = answers(&both, "c_close")
        .pop()
        .expect("the close acknowledgement arrives");
    assert_eq!(ack["kind"], "command_accepted", "{ack}");
    assert!(
        both.iter().any(|line| line["kind"] == "fiber_exited"),
        "the close-caused exit arrives: {both:?}"
    );
    world.await_socket_absent();
    world.pass_teardown_grace(teardown);
    world.await_exit(&held);

    // The held import never finishes, so the close grace cuts it: the
    // cut answer proves the command was answered and will never be
    // re-routed (`docs/invocation.md`, "What the hub speaks").
    let cut = support::recv_answer(&first, "c_q", "the cut answer for the held import");
    assert_eq!(cut["kind"], "command_rejected", "{cut:?}");
    assert_eq!(cut["payload"]["code"], "indeterminate", "{cut:?}");

    // The durable log is present and ends in the exit: the only log a
    // subscribe may refuse as `session_not_found` is a vanished one, so
    // this read lays the refusal's alibi before the subscribe is sent.
    let text = fs::read_to_string(support::session_dir(&world.setup, &id).join("events.jsonl"))
        .expect("the exited session's log is present for the window subscribe");
    let log = support::complete_lines(&text);
    let last = log
        .last()
        .expect("the exited session's log holds the close-caused exit");
    assert_eq!(
        last["kind"], "fiber_exited",
        "the log ends in the close-caused exit: {log:?}"
    );

    // One full subscribe in the retirement window, while the unreleased
    // import still holds the teardown: the cut left nothing to re-route,
    // and the log exists, so the hub resumes. A `session_not_found` here
    // is the product race, not an already-exited session.
    let third = world.moved_client();
    third.send(&command(
        "c_window_sub",
        &id,
        "subscribe",
        &json!({"level": "full"}),
    ));
    let ack = support::recv_answer(&third, "c_window_sub", "the window subscribe's answer");
    assert_eq!(
        ack["kind"],
        "command_accepted",
        "a full subscribe with the log present resumes the session: {ack} (hub log tail:\n{})",
        support::hub_log_tail(&world.setup.hub_log())
    );

    // Deterministic teardown: the cut proved no reader will ever park
    // in the receipt, so the writer is dropped unanswered, and the run
    // the window subscribe resumed idles. The shared finish then
    // subscribes onto the running session and closes it, instead of
    // racing a resume.
    drop(writer);
    drop((first, second, third));
    world.finish();
}
