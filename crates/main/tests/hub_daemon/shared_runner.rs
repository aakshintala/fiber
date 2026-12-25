//! The shared process runner's readers and waits (`docs/testing.md`, "Waits
//! and timeouts"): what each sends, and what each does when its wait ends
//! without it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::io::Cursor;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use support::Deadline;

/// The panic text of `work`, which must panic.
fn panic_of(work: impl FnOnce()) -> String {
    let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .expect_err("the wait must panic");
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| {
            payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
        })
        .unwrap()
}

#[test]
fn the_readers_send_lines_raw_lines_and_the_whole_text() {
    let deadline = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    let pipe = || Cursor::new("one\ntwo");

    let lines = support::line_channel(pipe(), |line| line);
    let mut got = Vec::new();
    support::rest_of_stdout(deadline, &lines, |line| got.push(line));
    assert_eq!(got, ["one", "two"]);

    let raw = support::raw_line_channel(pipe());
    let mut got = Vec::new();
    support::rest_of_stdout(deadline, &raw, |line| got.push(line));
    assert_eq!(got, [b"one\n".to_vec(), b"two".to_vec()]);

    let text = support::text_channel(pipe());
    assert_eq!(support::whole_stderr(deadline, &text), "one\ntwo");
}

#[test]
fn a_drain_whose_pipe_stays_open_past_the_deadline_panics() {
    let (_open, lines) = mpsc::channel::<()>();
    let message = panic_of(|| {
        support::rest_of_stdout(Deadline::after(Duration::ZERO), &lines, |()| {});
    });
    assert_eq!(message, "waited until the deadline for the rest of stdout");
    let (_open, stderr) = mpsc::channel();
    let message = panic_of(|| {
        support::whole_stderr(Deadline::after(Duration::ZERO), &stderr);
    });
    assert_eq!(
        message,
        "waited until the deadline for the session's stderr"
    );
}

#[test]
fn a_stderr_reader_that_ends_without_its_text_panics() {
    let (_, stderr) = mpsc::channel();
    let message = panic_of(|| {
        support::whole_stderr(Deadline::after(fakes::MUST_SUCCEED_WITHIN), &stderr);
    });
    assert_eq!(message, "the stderr reader ended without its text");
}

#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "no thread is parked on the clock: it advances before the wait starts"
)]
fn an_exit_wait_past_the_deadline_kills_the_group_and_names_the_wait() {
    let mut command = Command::new("sleep");
    command
        .arg("600")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let (mut child, _watchdog) = support::spawn_watched(&mut command);
    let group = child.id();
    // Past the hang guard of the success waits, and short of cleanup's.
    let clock: &'static _ = Box::leak(Box::new(::support::clock::Manual::new()));
    let deadline = Deadline::on(clock.as_ref());
    clock.advance(Duration::from_secs(95));
    let message = panic_of(|| {
        support::exit_within(deadline, group, "the sleeper to exit", move || child.wait()).unwrap();
    });
    assert_eq!(
        message,
        "waited until the deadline for the sleeper to exit (reaped after the kill: true)"
    );
    assert!(!fakes::group_alive(group));
}
