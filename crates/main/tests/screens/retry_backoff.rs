//! The terminal reports bounded provider failure and an interrupted retry.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test failures")]

use std::fs;
use std::time::Duration;

use crate::support::{self, Setup};
use fakes::{ProviderServer, Response};
use serde_json::json;
use support::journey::{provider_full, shows};
use support::moved_clock::MovedClock;
use support::pty::{KITTY_PUSH, Run};

#[test]
fn retry_exhaustion_and_cancellation_are_visible_on_the_terminal() {
    for cancel in [false, true] {
        let setup = Setup::new();
        let clock = MovedClock::new(setup.root.path());
        let server = ProviderServer::start((0..4).map(|_| Response::status(503, "{}"))).unwrap();
        provider_full(
            &setup,
            &json!({}),
            &server,
            &json!({
                "retry": {"attempts": 3, "initial_delay_ms": 60000, "max_delay_ms": 60000},
                "hub": {"idle_exit_ms": 60000}
            }),
        );
        let (key, value) = clock.env();
        let mut run = Run::spawn_debug_build(
            &setup,
            120,
            32,
            &[],
            &[(key, value), ("FIBER_TEST_FAKE_KEY", "sk-test")],
        );
        run.wait_screen_any("the prompt", |screen| shows(screen, "›"));
        run.ready();
        run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags");
        let mark = clock.mark("session.retry");
        let sent = run.write(b"hello\r");
        let parked = clock.wait_parked(mark, setup.deadline);
        run.wait_screen(sent, "the scheduled retry", |screen| {
            shows(screen, "Retrying in") && shows(screen, "provider_unavailable")
        });
        if cancel {
            let interrupted = run.write(b"\x1b[27u");
            run.wait_screen(interrupted, "the interrupted retry", |screen| {
                shows(screen, "▣ interrupted")
            });
            assert_eq!(server.requests().len(), 1);
        } else {
            let mut parked = parked;
            for n in 0..3 {
                let next = clock.mark("session.retry");
                clock.advance(&[&parked], Duration::from_secs(60));
                if n < 2 {
                    parked = clock.wait_parked(next, setup.deadline);
                }
            }
            run.wait_screen(sent, "the failed turn", |screen| {
                shows(screen, "▣ failed") && shows(screen, "provider_unavailable")
            });
            assert_eq!(server.requests().len(), 4);
        }
        // The durable record must not acquire an extra attempted call after
        // cancellation, even if that call never reaches the provider.
        let id = support::journey::only_session(&setup);
        let log =
            fs::read_to_string(support::session_dir(&setup, &id).join("events.jsonl")).unwrap();
        let lines = support::complete_lines(&log);
        let mut expected = vec![
            "session_started",
            "fiber_started",
            "extensions_loaded",
            "preamble_built",
            "opening_message",
            "turn_started",
            "step_started",
            "assistant_message_started",
            "usage_recorded",
            "assistant_message_completed",
            "turn_completed",
        ];
        if !cancel {
            for _ in 0..3 {
                expected.extend_from_slice(&[
                    "assistant_message_started",
                    "usage_recorded",
                    "assistant_message_completed",
                ]);
            }
        }
        support::assert_kinds_multiset(&lines, &expected, &[], None, support::COUNT_DOC);
        let idle = clock.mark("hub.idle");
        let quit = run.write(b"\x03\x03\r");
        run.wait_screen(quit, "the restored terminal", |screen| {
            !screen.alternate_screen && !screen.hide_cursor
        });
        let parked = clock.wait_parked(idle, setup.deadline);
        clock.advance(&[&parked], Duration::from_secs(60));
        assert_eq!(run.wait().status.code(), Some(0));
    }
}
