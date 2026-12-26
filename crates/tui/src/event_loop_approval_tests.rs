//! Tests that one click or key answers one request (`docs/tui.md`,
//! "Approvals and questions"): raw terminal bytes in, `reply` lines out.

use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Duration;

use fakes::clock::FakeClock;
use ratatui::backend::TestBackend;
use serde_json::{Value, json};

use super::tests::{feed, new_loop};
use super::{Input, Loop};
use crate::approvals::form::Spot;
use crate::link::Line;
use crate::mouse::{Target, TargetId};

const S_A: &str = "s_aaaaaaaaaaaaaaaa";
const S_B: &str = "s_bbbbbbbbbbbbbbbb";
const S_C: &str = "s_cccccccccccccccc";

const ENTER: &[u8] = b"\r";
const ESC: &[u8] = b"\x1b";
const ALT_A: &[u8] = b"\x1ba";

/// The 500 ms of `docs/tui.md`, "Approvals and questions".
const HOLD: Duration = Duration::from_millis(500);
const ALMOST: Duration = Duration::from_millis(499);
const ONE_MS: Duration = Duration::from_millis(1);

/// A terminal with requests waiting, its clock, and the replies it sends.
struct Terminal {
    lp: Loop<TestBackend>,
    clock: Arc<FakeClock>,
}

impl Terminal {
    /// One showing the first of `requests`.
    fn asked(requests: Vec<Input>) -> Self {
        let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
        let clock = FakeClock::new();
        lp.clock = clock.clone();
        feed(&mut lp, requests);
        Self { lp, clock }
    }

    /// Runs `act` with the hub connected and returns the request each
    /// `reply` it sent answers, a decline marked.
    fn replies(&mut self, act: impl FnOnce(&mut Loop<TestBackend>)) -> Vec<String> {
        // Each run of the loop ends its connection.
        let (ours, theirs) = UnixStream::pair().expect("hub pair");
        self.lp.hub.store(ours);
        self.lp.app.outbox.link = crate::app::Link::Up;
        act(&mut self.lp);
        theirs.set_nonblocking(true).expect("nonblocking");
        BufReader::new(theirs)
            .lines()
            .map_while(Result::ok)
            .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
            .filter(|line| line["command"] == "reply")
            .map(|line| {
                let id = line["args"]["request_id"].as_str().unwrap_or_default();
                if line["args"]["declined"] == true {
                    format!("{id} declined")
                } else {
                    id.to_owned()
                }
            })
            .collect()
    }

    /// Reads `reads`, a frame drawn after each, and returns the replies.
    fn read(&mut self, reads: &[&[u8]]) -> Vec<String> {
        let reads = reads
            .iter()
            .map(|bytes| Input::Bytes(bytes.to_vec()))
            .collect();
        self.replies(|lp| {
            feed(lp, reads);
        })
    }

    /// Takes a line from the hub.
    fn hear(&mut self, line: Input) {
        assert_eq!(
            self.replies(|lp| {
                feed(lp, vec![line]);
            }),
            Vec::<String>::new()
        );
    }

    fn wait(&self, time: Duration) {
        #[allow(
            clippy::disallowed_methods,
            reason = "no code under test waits on the clock (ruling 6179406086)"
        )]
        self.clock.advance(time);
    }

    fn screen(&self) -> String {
        crate::view::text(self.lp.screen.backend().buffer())
    }

    #[track_caller]
    fn shows(&self, text: &str) {
        let screen = self.screen();
        assert!(screen.contains(text), "{text:?} in:\n{screen}");
    }

    /// A click on the first row holding `text`, on its text.
    #[track_caller]
    fn click(&self, text: &str) -> Vec<u8> {
        let screen = self.screen();
        let (row, col) = screen
            .lines()
            .enumerate()
            .find_map(|(row, line)| {
                let at = line.find(text)?;
                Some((row, line[..at].chars().count()))
            })
            .unwrap_or_else(|| panic!("{text:?} in:\n{screen}"));
        click(col, row)
    }

    /// The panel's click targets on screen.
    fn spots(&self) -> Vec<Target> {
        self.lp
            .screen
            .targets()
            .iter()
            .filter(|target| {
                matches!(
                    target.id,
                    TargetId::Form(..) | TargetId::Approval(..) | TargetId::ApprovalTitle(..)
                )
            })
            .copied()
            .collect()
    }
}

/// A left press and release at 0-based `col`, `row`.
fn click(col: usize, row: usize) -> Vec<u8> {
    let (col, row) = (col + 1, row + 1);
    format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m").into_bytes()
}

fn line(session: &str, kind: &str, payload: Value) -> Input {
    Input::Hub(Line::Session(crate::app::testkit::envelope(
        session, kind, payload,
    )))
}

fn approval(session: &str, id: &str) -> Input {
    line(
        session,
        "permission_requested",
        json!({"request_id": id, "effects": ["executes"],
            "reversible": true, "step": "review"}),
    )
}

fn confirm(session: &str, id: &str) -> Input {
    line(
        session,
        "interaction_requested",
        json!({"request_id": id, "kind": "confirm", "prompt": "Continue?"}),
    )
}

/// A form of a multi-choice question, so its tab holds every kind of row.
fn form(session: &str, id: &str) -> Input {
    line(
        session,
        "interaction_requested",
        json!({"request_id": id, "kind": "form", "fields": [
            {"header": "Base", "question": "Which?", "multi_select": true,
                "options": [{"label": "main"}, {"label": "dev"}]}]}),
    )
}

fn exited(session: &str) -> Input {
    line(
        session,
        "fiber_exited",
        json!({"exit_code": 0, "usage": contract::shapes::Usage::default()}),
    )
}

fn two_approvals() -> Terminal {
    Terminal::asked(vec![approval(S_A, "r_1"), approval(S_B, "r_2")])
}

const NONE: [&str; 0] = [];

#[test]
fn a_double_click_or_double_enter_answers_the_first_and_the_second_waits_500_ms() {
    for enter in [false, true] {
        for one_read in [false, true] {
            let case = format!("enter {enter}, one read {one_read}");
            let mut terminal = two_approvals();
            let act = if enter {
                ENTER.to_vec()
            } else {
                terminal.click("Allow once")
            };
            if one_read {
                let twice = [act.clone(), act.clone()].concat();
                assert_eq!(terminal.read(&[&twice]), ["r_1"], "{case}");
            } else {
                assert_eq!(terminal.read(&[&act]), ["r_1"], "{case}");
                terminal.shows(S_B);
            }
            terminal.shows("Approval 1 of 1");
            terminal.shows(S_B);
            // An ignored one does not start the 500 ms again.
            terminal.wait(ALMOST);
            assert_eq!(terminal.read(&[&act]), NONE, "{case}");
            terminal.shows(S_B);
            terminal.wait(ONE_MS);
            assert_eq!(terminal.read(&[&act]), ["r_2"], "{case}");
        }
    }
}

#[test]
fn a_click_on_a_request_since_replaced_does_nothing_after_500_ms() {
    let mut terminal = two_approvals();
    let click = terminal.click("Allow once");
    let clock = Arc::clone(&terminal.clock);
    // No frame is drawn between the first request's end and the click, so
    // the click lands on the first request's target.
    let stale = terminal.replies(|lp| {
        lp.handle(line(
            S_A,
            "permission_resolved",
            json!({"request_id": "r_1"}),
        ))
        .expect("the resolution folds");
        #[allow(
            clippy::disallowed_methods,
            reason = "no code under test waits on the clock (ruling 6179406086)"
        )]
        clock.advance(HOLD * 2);
        lp.handle(Input::Bytes(click.clone()))
            .expect("the click is handled");
    });
    assert_eq!(stale, NONE);
    // The frame drawn for the second request takes the same click.
    terminal.hear(Input::Resize);
    terminal.shows(S_B);
    assert_eq!(terminal.read(&[&click]), ["r_2"]);
}

#[test]
fn a_click_after_alt_a_in_one_read_answers_neither_request() {
    let mut terminal = two_approvals();
    let click = terminal.click("Allow once");
    assert_eq!(terminal.read(&[&[ALT_A, &click].concat()]), NONE);
    terminal.shows("Approval 2 of 2");
    // Alt+A moved on by choice, so the next click works at once.
    assert_eq!(terminal.read(&[&click]), ["r_2"]);
}

#[test]
fn a_double_click_on_an_approval_does_not_answer_the_question_behind_it() {
    for question in [confirm(S_B, "r_2"), form(S_B, "r_2")] {
        let mut terminal = Terminal::asked(vec![approval(S_A, "r_1"), question]);
        let first = terminal.click("Allow once");
        assert_eq!(terminal.read(&[&first]), ["r_1"]);
        terminal.shows("Question from");
        let before = terminal.screen();
        // The second click may land on any of the question's rows.
        let spots = terminal.spots();
        assert!(!spots.is_empty());
        for target in spots {
            let second = click(target.rect.x.into(), target.rect.y.into());
            assert_eq!(terminal.read(&[&second]), NONE, "{target:?}");
            assert_eq!(terminal.screen(), before, "{target:?}");
        }
        assert_eq!(terminal.read(&[ENTER]), NONE);
        assert_eq!(terminal.screen(), before);
    }
}

#[test]
fn a_second_click_on_chat_about_this_does_not_decline_within_500_ms() {
    let mut terminal = Terminal::asked(vec![approval(S_A, "r_1"), confirm(S_B, "r_2")]);
    let first = terminal.click("Allow once");
    assert_eq!(terminal.read(&[&first]), ["r_1"]);
    let chat = terminal
        .spots()
        .into_iter()
        .find(|target| matches!(target.id, TargetId::Form(_, Spot::Chat)))
        .expect("Chat about this is drawn");
    let chat = click(chat.rect.x.into(), chat.rect.y.into());
    assert_eq!(terminal.read(&[&chat]), NONE);
    terminal.wait(HOLD);
    assert_eq!(terminal.read(&[&chat]), ["r_2 declined"]);
}

#[test]
fn declining_a_question_holds_the_next_request() {
    let mut terminal = Terminal::asked(vec![confirm(S_A, "r_1"), approval(S_B, "r_2")]);
    assert_eq!(terminal.read(&[ESC, ENTER]), ["r_1 declined"]);
    terminal.shows("Approval 1 of 1");
    terminal.wait(HOLD);
    assert_eq!(terminal.read(&[ENTER]), ["r_2"]);
}

#[test]
fn esc_and_typing_work_within_500_ms() {
    let mut terminal = two_approvals();
    assert_eq!(terminal.read(&[ENTER, b"wait"]), ["r_1"]);
    terminal.shows("Deny  wait");
    assert_eq!(terminal.read(&[ESC]), NONE);
    assert!(!terminal.screen().contains("Approval 1 of 1"));
    // Put aside, not answered: it opens again with what was typed.
    assert_eq!(terminal.read(&[ALT_A]), NONE);
    terminal.shows("Deny  wait");

    let mut terminal = Terminal::asked(vec![approval(S_A, "r_1"), confirm(S_B, "r_2")]);
    assert_eq!(terminal.read(&[ENTER, ESC]), ["r_1", "r_2 declined"]);
}

#[test]
fn a_request_ended_elsewhere_holds_the_next_one() {
    let resolved = |kind: &str| line(S_A, kind, json!({"request_id": "r_1"}));
    for (case, first, end) in [
        (
            "resolved approval",
            approval(S_A, "r_1"),
            resolved("permission_resolved"),
        ),
        (
            "resolved question",
            confirm(S_A, "r_1"),
            resolved("interaction_resolved"),
        ),
        ("exited session", approval(S_A, "r_1"), exited(S_A)),
    ] {
        let mut terminal = Terminal::asked(vec![first, approval(S_B, "r_2")]);
        terminal.hear(end);
        terminal.shows(S_B);
        let click = terminal.click("Allow once");
        terminal.wait(ALMOST);
        assert_eq!(terminal.read(&[ENTER, &click]), NONE, "{case}");
        terminal.wait(ONE_MS);
        assert_eq!(terminal.read(&[&click]), ["r_2"], "{case}");
    }
}

#[test]
fn the_end_of_a_request_not_shown_holds_nothing() {
    for end in [
        line(S_B, "permission_resolved", json!({"request_id": "r_2"})),
        exited(S_B),
    ] {
        let mut terminal = Terminal::asked(vec![
            approval(S_A, "r_1"),
            approval(S_B, "r_2"),
            approval(S_C, "r_3"),
        ]);
        terminal.hear(end);
        terminal.shows("Approval 1 of 2");
        assert_eq!(terminal.read(&[ENTER]), ["r_1"]);
    }
}

#[test]
fn enter_works_at_once_after_esc_puts_an_approval_aside() {
    let mut terminal = two_approvals();
    assert_eq!(terminal.read(&[ESC, ENTER]), ["r_2"]);
}

#[test]
fn a_request_arriving_after_the_panel_closed_is_not_held() {
    for end in [
        Some(line(
            S_B,
            "permission_resolved",
            json!({"request_id": "r_2"}),
        )),
        Some(exited(S_B)),
        // Esc puts it aside.
        None,
    ] {
        let mut terminal = two_approvals();
        assert_eq!(terminal.read(&[ENTER]), ["r_1"]);
        match end {
            Some(end) => terminal.hear(end),
            None => assert_eq!(terminal.read(&[ESC]), NONE),
        }
        // Nothing is put aside once r_2 has ended, so r_3 opens the panel.
        // After Esc, r_2 waits behind the badge: Alt+A opens it, then moves
        // on to r_3.
        terminal.hear(approval(S_C, "r_3"));
        if !terminal.screen().contains(S_C) {
            assert_eq!(terminal.read(&[ALT_A, ALT_A]), NONE);
        }
        terminal.shows(S_C);
        let replied = terminal.read(&[ENTER]);
        assert_eq!(replied.len(), 1, "{replied:?}");
    }
}

#[test]
fn a_click_on_the_title_row_moves_on_without_a_wait() {
    let mut terminal = two_approvals();
    let title = terminal.click("Approval 1 of 2");
    assert_eq!(terminal.read(&[&title]), NONE);
    terminal.shows("Approval 2 of 2");
    assert_eq!(terminal.read(&[ENTER]), ["r_2"]);
}

#[test]
fn a_click_on_the_title_row_within_500_ms_does_nothing() {
    let mut terminal = Terminal::asked(vec![
        approval(S_A, "r_1"),
        approval(S_B, "r_2"),
        approval(S_C, "r_3"),
    ]);
    assert_eq!(terminal.read(&[ENTER]), ["r_1"]);
    let title = terminal.click("Approval 1 of 2");
    assert_eq!(terminal.read(&[&title]), NONE);
    terminal.shows("Approval 1 of 2");
    terminal.wait(HOLD);
    assert_eq!(terminal.read(&[&title]), NONE);
    terminal.shows("Approval 2 of 2");
}
