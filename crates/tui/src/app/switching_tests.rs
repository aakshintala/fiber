//! Tests for the message held while `/fork`, `/clear` or `/cd` waits for
//! its answer (`docs/tui.md`, "Rewind").

use serde_json::{Value, json};

use crate::app::commands::commands_testkit::{
    SESSION, answer_rows, attached, enter, hub_line, image_part, now, paste_image, sent,
    session_line, type_text,
};
use crate::app::{App, Effect, NoticeLine};
use crate::keys::{Edit, Key};
use crate::link::Line;

const NEW: &str = "s_bbbbbbbbbbbbbbbb";

const STILL_FORKING: &str = "Not sent: the fork is still opening.";

fn parsed(lines: &[String]) -> Vec<Value> {
    lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect()
}

/// Sends `/fork`: its `rewind` line.
fn fork(app: &mut App) -> Value {
    let lines = sent(enter(app, "/fork"));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "rewind");
    lines.into_iter().next().unwrap_or_default()
}

/// The session accepts `command`, moving to [`NEW`].
fn accept(app: &mut App, command: &Value) -> Vec<Value> {
    parsed(&app.on_line(session_line(
        "command_accepted",
        json!({"command_id": command["id"], "result": {"new_session_id": NEW}}),
    )))
}

fn refusal(command: &Value) -> Line {
    session_line(
        "command_rejected",
        json!({"command_id": command["id"], "code": "busy", "message": "Not now."}),
    )
}

/// The prompts and steers among `lines`.
fn messages(lines: &[Value]) -> Vec<&Value> {
    lines
        .iter()
        .filter(|line| line["command"] == "prompt" || line["command"] == "steer")
        .collect()
}

fn has_notice(app: &App, wanted: &str) -> bool {
    app.notices()
        .into_iter()
        .any(|line| matches!(line, NoticeLine::Notice { text, .. } if text == wanted))
}

fn on_original(app: &App) -> bool {
    app.session().is_some_and(|session| session.0 == SESSION)
}

fn text_part(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

/// Asserts `lines` holds one message: the `prompt` of `text` to [`NEW`],
/// after its subscribe.
fn assert_sent_to_new(lines: &[Value], text: &str) {
    let found = messages(lines);
    assert_eq!(found.len(), 1, "{lines:?}");
    assert_eq!(found[0]["command"], "prompt");
    assert_eq!(found[0]["session_id"], NEW);
    assert_eq!(found[0]["args"]["content"], json!([text_part(text)]));
    assert_eq!(lines[0]["command"], "subscribe");
}

#[test]
fn a_held_message_reaches_the_fork_exactly_once() {
    let mut app = attached();
    let rewind = fork(&mut app);
    assert_eq!(enter(&mut app, "after the fork"), Effect::None);
    assert_eq!(app.draft(), "");
    let lines = accept(&mut app, &rewind);
    assert_sent_to_new(&lines, "after the fork");
    // A repeated answer finds nothing held.
    assert!(messages(&accept(&mut app, &rewind)).is_empty());
}

#[test]
fn a_hub_relayed_accept_sends_the_held_message_too() {
    let mut app = attached();
    let rewind = fork(&mut app);
    assert_eq!(enter(&mut app, "after the fork"), Effect::None);
    let lines = parsed(&app.on_line(hub_line(
        "command_accepted",
        json!({"command_id": rewind["id"], "result": {"new_session_id": NEW}}),
    )));
    assert_sent_to_new(&lines, "after the fork");
}

#[test]
fn a_skill_is_a_message_and_is_held() {
    let mut app = attached();
    answer_rows(
        &mut app,
        json!([{"name": "tidy", "description": "Tidies.", "tag": "skill"}]),
    );
    let rewind = fork(&mut app);
    assert_eq!(enter(&mut app, "/tidy the docs"), Effect::None);
    assert_sent_to_new(&accept(&mut app, &rewind), "/tidy the docs");
}

#[test]
fn a_prompt_template_and_an_mcp_prompt_are_held_for_the_fork() {
    for (row, typed) in [
        (
            json!({"name": "fix", "description": "Fixes.", "tag": "template"}),
            "/fix the docs",
        ),
        (
            json!({"name": "summarize", "description": "Summarizes.",
                "argument_hint": "<topic>", "tag": "acme"}),
            "/summarize the docs",
        ),
    ] {
        let mut app = attached();
        answer_rows(&mut app, json!([row]));
        let rewind = fork(&mut app);
        assert_eq!(enter(&mut app, typed), Effect::None, "{typed}");
        assert_eq!(app.draft(), "", "{typed}");
        assert_sent_to_new(&accept(&mut app, &rewind), typed);
        assert!(messages(&accept(&mut app, &rewind)).is_empty(), "{typed}");
    }
}

#[test]
fn a_refused_fork_puts_the_held_message_back_and_sends_nothing() {
    for hub in [false, true] {
        let mut app = attached();
        let rewind = fork(&mut app);
        assert_eq!(enter(&mut app, "after the fork"), Effect::None);
        let line = if hub {
            hub_line(
                "command_rejected",
                json!({"command_id": rewind["id"], "code": "busy", "message": "Not now."}),
            )
        } else {
            refusal(&rewind)
        };
        assert!(app.on_line(line).is_empty());
        assert_eq!(app.draft(), "after the fork");
        assert!(has_notice(&app, "Not now."));
        assert!(on_original(&app));
        // The fork is over: Enter sends to the session again.
        let lines = sent(app.on_key(Key::Enter, now()));
        assert_eq!(lines[0]["command"], "prompt");
        assert_eq!(lines[0]["session_id"], SESSION);
    }
}

#[test]
fn a_refused_fork_keeps_the_held_message_ahead_of_newer_text() {
    let long = |word: &str| format!("{word}\n").repeat(12);
    let mut app = attached();
    let rewind = fork(&mut app);
    type_text(&mut app, "held ");
    app.on_edit(Edit::Paste(long("first")));
    paste_image(&mut app);
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    type_text(&mut app, "newer ");
    app.on_edit(Edit::Paste(long("second")));
    app.on_line(refusal(&rewind));
    // The cursor stays at the end of the newer text.
    type_text(&mut app, "!");
    assert_eq!(
        app.input()
            .rows(80)
            .join("\n")
            .matches("[Pasted text #1 ·")
            .count(),
        1
    );
    assert!(
        app.input()
            .rows(80)
            .join("\n")
            .contains("[Pasted text #2 ·")
    );
    let lines = sent(app.on_key(Key::Enter, now()));
    assert_eq!(
        lines[0]["args"]["content"],
        json!([
            text_part(&format!("held {}", long("first"))),
            image_part(),
            text_part(&format!("\nnewer {}!", long("second"))),
        ])
    );
}

#[test]
fn a_second_message_stays_in_the_box_and_goes_to_the_fork_on_the_next_enter() {
    let mut app = attached();
    let rewind = fork(&mut app);
    assert_eq!(enter(&mut app, "one"), Effect::None);
    assert_eq!(enter(&mut app, "two"), Effect::None);
    assert_eq!(app.draft(), "two");
    assert!(has_notice(&app, STILL_FORKING));
    assert_sent_to_new(&accept(&mut app, &rewind), "one");
    assert_eq!(app.draft(), "two");
    let lines = sent(app.on_key(Key::Enter, now()));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["session_id"], NEW);
    assert_eq!(lines[0]["args"]["content"], json!([text_part("two")]));
}

#[test]
fn commands_for_the_session_being_left_stay_in_the_box() {
    for typed in [
        "!ls",
        "!!ls",
        "/compact",
        "/name other",
        "/rename other",
        "/reload",
        "/fork",
        "/tools",
        "/quota",
        "/diff",
        "/rewind",
        "/thinking high",
        "/add-dir ../x",
        "/cd ../x",
        "/sandbox on",
        "/import",
        "/close",
        "/clear",
        "/delete",
        "/archive",
        "/deploy now",
    ] {
        let mut app = attached();
        answer_rows(
            &mut app,
            json!([{"name": "deploy", "description": "Deploys.", "tag": "acme",
                "extension": true}]),
        );
        let rewind = fork(&mut app);
        assert_eq!(enter(&mut app, typed), Effect::None, "{typed}");
        assert_eq!(app.draft(), typed);
        assert!(has_notice(&app, STILL_FORKING), "{typed}");
        assert!(messages(&accept(&mut app, &rewind)).is_empty(), "{typed}");
        assert_eq!(app.draft(), typed);
    }
}

#[test]
fn a_command_that_sends_the_session_nothing_works_while_a_fork_is_pending() {
    let mut app = attached();
    fork(&mut app);
    assert_eq!(enter(&mut app, "/help"), Effect::None);
    assert_eq!(app.draft(), "");
    assert!(app.keymap().is_some());
    assert!(!has_notice(&app, STILL_FORKING));
}

#[test]
fn close_all_asks_while_a_fork_is_pending() {
    for typed in ["/close all", "/stop all"] {
        let mut app = attached();
        app.on_line(crate::app::testkit::status(SESSION));
        fork(&mut app);
        assert_eq!(enter(&mut app, typed), Effect::None, "{typed}");
        assert!(app.close_all_question().is_some(), "{typed}");
        assert!(!has_notice(&app, STILL_FORKING), "{typed}");
    }
}

#[test]
fn amending_a_queued_message_waits_for_the_fork() {
    let mut app = attached();
    app.on_line(session_line(
        "steering_queue",
        json!({"messages": [{"content": [text_part("queued")], "source": "driver",
            "command_id": "c_1"}]}),
    ));
    let rewind = fork(&mut app);
    app.select_steering(0);
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert_eq!(app.draft(), "queued");
    assert!(has_notice(&app, STILL_FORKING));
    assert!(messages(&accept(&mut app, &rewind)).is_empty());
}

#[test]
fn a_lost_connection_returns_the_held_message_and_keeps_the_fork() {
    let mut app = attached();
    let rewind = fork(&mut app);
    app.outbox.wrote(&rewind.to_string());
    assert_eq!(enter(&mut app, "held"), Effect::None);
    app.disconnected();
    assert_eq!(app.draft(), "held");
    assert!(has_notice(
        &app,
        "The connection was lost before your message was sent. It is back in the input box."
    ));
    // With the link down Enter holds nothing and leaves the text.
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert_eq!(app.draft(), "held");
    app.next_retry();
    let lines = parsed(&app.on_line(hub_line("hub_hello", json!({}))));
    assert!(lines.iter().any(|line| line["id"] == rewind["id"]));
    assert!(messages(&lines).is_empty(), "{lines:?}");
    // The resent fork's answer still switches, though the session is still
    // reopening, and sends nothing held.
    assert!(messages(&accept(&mut app, &rewind)).is_empty());
    assert!(!on_original(&app));
    assert_eq!(app.draft(), "held");
    let lines = sent(app.on_key(Key::Enter, now()));
    assert_eq!(lines[0]["session_id"], NEW);
}

#[test]
fn a_fork_never_written_is_no_longer_pending() {
    let mut app = attached();
    let rewind = fork(&mut app);
    assert_eq!(enter(&mut app, "held"), Effect::None);
    app.write_failed(&[rewind.to_string()]);
    assert_eq!(app.draft(), "held");
    app.next_retry();
    app.on_line(hub_line("hub_hello", json!({})));
    let lines = sent(app.on_key(Key::Enter, now()));
    assert_eq!(messages(&lines).len(), 1);
    assert_eq!(lines[0]["session_id"], SESSION);
    // The fork's wait ended too, so `/fork` sends again.
    fork(&mut app);
}

/// An attached app whose status has folded, so `/clear` can start.
fn clearable() -> App {
    let mut app = attached();
    let mut status = crate::app::testkit::status(SESSION);
    if let Line::Session(envelope) = &mut status {
        envelope.payload.insert("workspace".to_owned(), json!("/w"));
    }
    app.on_line(status);
    app
}

/// Sends `/clear`: its `start` line.
fn clear(app: &mut App) -> Value {
    let lines = sent(enter(app, "/clear"));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "start");
    lines.into_iter().next().unwrap_or_default()
}

#[test]
fn a_message_sent_while_clear_is_pending_goes_to_the_new_session() {
    let mut app = clearable();
    let start = clear(&mut app);
    assert_eq!(enter(&mut app, "fresh"), Effect::None);
    assert_eq!(enter(&mut app, "/compact"), Effect::None);
    assert_eq!(app.draft(), "/compact");
    assert!(has_notice(
        &app,
        "Not sent: the new session is still opening."
    ));
    let lines = parsed(&app.on_line(hub_line(
        "command_accepted",
        json!({"command_id": start["id"], "result": {"session_id": NEW}}),
    )));
    assert_sent_to_new(&lines, "fresh");
}

#[test]
fn a_refused_or_lost_clear_returns_the_held_message() {
    for lost in [false, true] {
        let mut app = clearable();
        let start = clear(&mut app);
        assert_eq!(enter(&mut app, "fresh"), Effect::None);
        if lost {
            app.disconnected();
            app.next_retry();
            app.on_line(hub_line("hub_hello", json!({})));
        } else {
            app.on_line(hub_line(
                "command_rejected",
                json!({"command_id": start["id"], "code": "busy", "message": "No."}),
            ));
        }
        assert_eq!(app.draft(), "fresh");
        // Nothing is pending: Enter sends to the session on screen.
        let lines = sent(app.on_key(Key::Enter, now()));
        assert_eq!(messages(&lines).len(), 1, "{lines:?}");
        assert_eq!(lines[0]["session_id"], SESSION);
    }
}

#[test]
fn a_held_message_follows_a_clear_start_resent_after_the_hooks_question() {
    let mut app = clearable();
    let start = clear(&mut app);
    assert_eq!(enter(&mut app, "fresh"), Effect::None);
    let refused = start["id"].as_str().unwrap_or_default();
    assert!(app.retry_clear_start(refused, "c_retry".to_owned()));
    app.outbox.insert(
        "c_retry".to_owned(),
        crate::app::Kind::Start,
        crate::input::Draft::default(),
    );
    let lines = parsed(&app.on_line(hub_line(
        "command_accepted",
        json!({"command_id": "c_retry", "result": {"session_id": NEW}}),
    )));
    assert_sent_to_new(&lines, "fresh");
}

/// Sends `/cd ../x`: its `change_workspace` line.
fn cd(app: &mut App) -> Value {
    let lines = sent(enter(app, "/cd ../x"));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "change_workspace");
    lines.into_iter().next().unwrap_or_default()
}

#[test]
fn a_message_sent_while_a_move_is_pending_goes_to_the_new_session() {
    let mut app = attached();
    let change = cd(&mut app);
    assert_eq!(enter(&mut app, "moved"), Effect::None);
    assert_eq!(enter(&mut app, "!ls"), Effect::None);
    assert!(has_notice(&app, "Not sent: the session is still moving."));
    app.on_edit(Edit::DeleteToLineStart);
    assert_sent_to_new(&accept(&mut app, &change), "moved");
}

#[test]
fn a_repeated_move_goes_out_and_still_one_message_is_held() {
    let mut app = attached();
    let first = cd(&mut app);
    assert_eq!(enter(&mut app, "one"), Effect::None);
    cd(&mut app);
    assert_eq!(enter(&mut app, "two"), Effect::None);
    assert_eq!(app.draft(), "two");
    assert_sent_to_new(&accept(&mut app, &first), "one");
}

#[test]
fn a_refused_move_returns_the_held_message_not_the_command() {
    for hub in [false, true] {
        let mut app = attached();
        let change = cd(&mut app);
        assert_eq!(enter(&mut app, "moved"), Effect::None);
        let line = if hub {
            hub_line(
                "command_rejected",
                json!({"command_id": change["id"], "code": "busy", "message": "Not now."}),
            )
        } else {
            refusal(&change)
        };
        app.on_line(line);
        assert_eq!(app.draft(), "moved");
    }
}

/// Drops the connection and opens a new one, which resends `command`.
fn reconnect(app: &mut App, command: &Value) {
    app.outbox.wrote(&command.to_string());
    app.disconnected();
    app.next_retry();
    let lines = parsed(&app.on_line(hub_line("hub_hello", json!({}))));
    assert!(lines.iter().any(|line| line["id"] == command["id"]));
}

/// The session's, or the hub's, refusal of `command` as a resent copy.
fn duplicate(command: &Value, hub: bool) -> Line {
    let payload = json!({"command_id": command["id"], "code": "duplicate_command",
        "message": "Already accepted."});
    if hub {
        hub_line("command_rejected", payload)
    } else {
        session_line("command_rejected", payload)
    }
}

#[test]
fn a_resent_move_refused_as_a_duplicate_still_keeps_messages_from_the_old_session() {
    for hub in [false, true] {
        let mut app = attached();
        let change = cd(&mut app);
        reconnect(&mut app, &change);
        assert_eq!(enter(&mut app, "early"), Effect::None);
        assert_eq!(app.draft(), "");
        // The first answer may have gone with the old connection, so the
        // held message does not wait for it.
        assert!(app.on_line(duplicate(&change, hub)).is_empty());
        assert_eq!(app.draft(), "early");
        assert!(has_notice(
            &app,
            "The move may not answer, so your message was not sent. It is back in the input box."
        ));
        assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
        assert_eq!(app.draft(), "early");
        assert!(has_notice(&app, "Not sent: the session is still moving."));
        assert!(messages(&accept(&mut app, &change)).is_empty());
        assert!(!on_original(&app));
        let lines = sent(app.on_key(Key::Enter, now()));
        assert_eq!(lines[0]["session_id"], NEW);
    }
}

#[test]
fn a_move_that_may_not_answer_ends_when_its_session_leaves() {
    let left = || {
        hub_line(
            "session_left",
            json!({"session_id": SESSION, "how": "exited"}),
        )
    };
    let mut app = attached();
    let change = cd(&mut app);
    reconnect(&mut app, &change);
    app.on_line(duplicate(&change, false));
    app.on_line(left());
    let lines = sent(enter(&mut app, "after the move"));
    assert_eq!(messages(&lines).len(), 1, "{lines:?}");
    assert_eq!(messages(&lines)[0]["session_id"], SESSION);

    // A move still to answer keeps its message past the session leaving.
    let mut app = attached();
    let change = cd(&mut app);
    assert_eq!(enter(&mut app, "moved"), Effect::None);
    app.on_line(left());
    assert_sent_to_new(&accept(&mut app, &change), "moved");
}

#[test]
fn a_move_answered_after_leaving_the_session_returns_the_held_message() {
    let mut app = attached();
    let change = cd(&mut app);
    assert_eq!(enter(&mut app, "moved"), Effect::None);
    app.attach(contract::SessionId("s_cccccccccccccccc".to_owned()));
    assert!(messages(&accept(&mut app, &change)).is_empty());
    assert_eq!(app.draft(), "moved");
}

#[test]
fn a_fork_answered_after_leaving_the_session_returns_the_held_message() {
    let mut app = attached();
    let rewind = fork(&mut app);
    assert_eq!(enter(&mut app, "held"), Effect::None);
    app.attach(contract::SessionId("s_cccccccccccccccc".to_owned()));
    assert!(messages(&accept(&mut app, &rewind)).is_empty());
    assert_eq!(app.draft(), "held");
    assert!(has_notice(
        &app,
        "You left the session before your message was sent. It is back in the input box."
    ));
    // Back on the original, the fork is over: Enter sends there.
    app.attach(contract::SessionId(SESSION.to_owned()));
    let lines = sent(app.on_key(Key::Enter, now()));
    assert_eq!(lines[0]["session_id"], SESSION);
}

/// `/rewind` has no such gap: its view takes Enter until the answer.
#[test]
fn enter_while_a_rewind_is_pending_sends_no_message() {
    let mut app = attached();
    let history = sent(enter(&mut app, "/rewind"));
    app.on_line(session_line(
        "command_accepted",
        json!({"command_id": history[0]["id"], "result": {"lines": [
            {"session_id": SESSION, "kind": "session_started", "ts": 0, "seq": 1,
                "schema_version": contract::SCHEMA_VERSION,
                "payload": {"workspace": "/w", "variables": {}, "reason": "new"}},
            {"session_id": SESSION, "kind": "turn_started", "ts": 0, "seq": 2,
                "turn_id": "t_1", "schema_version": contract::SCHEMA_VERSION,
                "payload": {"input": [{"type": "message", "source": "driver",
                    "content": [text_part("hi")]}]}},
        ]}}),
    ));
    for _ in 0..2 {
        type_text(&mut app, "x");
        let lines = sent(app.on_key(Key::Enter, now()));
        assert!(messages(&lines).is_empty(), "{lines:?}");
    }
}

#[test]
fn a_resent_fork_refused_as_a_duplicate_still_keeps_messages_from_the_old_session() {
    for hub in [false, true] {
        let mut app = attached();
        let rewind = fork(&mut app);
        reconnect(&mut app, &rewind);
        assert!(app.on_line(duplicate(&rewind, hub)).is_empty());
        assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
        assert_eq!(enter(&mut app, "early"), Effect::None);
        assert_eq!(app.draft(), "early");
        assert!(has_notice(&app, STILL_FORKING));
        // The first answer still switches the terminal.
        assert!(messages(&accept(&mut app, &rewind)).is_empty());
        assert!(!on_original(&app));
        let lines = sent(app.on_key(Key::Enter, now()));
        assert_eq!(lines[0]["session_id"], NEW);
    }
}

#[test]
fn a_fork_that_may_not_answer_ends_when_its_session_leaves() {
    let mut app = attached();
    let rewind = fork(&mut app);
    reconnect(&mut app, &rewind);
    app.on_line(duplicate(&rewind, false));
    app.on_line(hub_line(
        "session_left",
        json!({"session_id": SESSION, "how": "exited"}),
    ));
    let again = sent(enter(&mut app, "/fork"));
    assert_eq!(again[0]["command"], "rewind", "{again:?}");
}

#[test]
fn another_session_leaving_keeps_a_pending_fork_to_send_again() {
    let mut app = attached();
    let rewind = fork(&mut app);
    app.outbox.wrote(&rewind.to_string());
    app.on_line(hub_line(
        "session_left",
        json!({"session_id": "s_cccccccccccccccc", "how": "exited"}),
    ));
    app.disconnected();
    app.next_retry();
    let lines = parsed(&app.on_line(hub_line("hub_hello", json!({}))));
    assert!(
        lines.iter().any(|line| line["id"] == rewind["id"]),
        "{lines:?}"
    );
}

#[test]
fn a_hub_relayed_fork_answer_after_leaving_the_session_does_not_move() {
    let other = "s_cccccccccccccccc";
    let mut app = attached();
    let rewind = fork(&mut app);
    assert_eq!(enter(&mut app, "held"), Effect::None);
    app.attach(contract::SessionId(other.to_owned()));
    assert!(
        app.on_line(hub_line(
            "command_accepted",
            json!({"command_id": rewind["id"], "result": {"new_session_id": NEW}}),
        ))
        .is_empty()
    );
    assert!(app.session().is_some_and(|session| session.0 == other));
    assert_eq!(app.draft(), "held");
}

#[test]
fn a_fork_answer_after_leaving_and_reopening_the_session_does_not_move() {
    let other = "s_cccccccccccccccc";
    for home in [false, true] {
        let mut app = attached();
        let rewind = fork(&mut app);
        assert_eq!(enter(&mut app, "held"), Effect::None);
        if home {
            app.go_home();
        } else {
            app.attach(contract::SessionId(other.to_owned()));
        }
        app.attach(contract::SessionId(SESSION.to_owned()));
        assert!(accept(&mut app, &rewind).is_empty());
        assert!(on_original(&app));
        assert_eq!(app.draft(), "held");
    }
}
