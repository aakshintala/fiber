//! Tests for the message held while the session `fiber resume <id>` or
//! `fiber continue` names is opening (`docs/tui.md`, "Rewind").

use contract::SessionId;
use serde_json::{Value, json};

use crate::OpenAt;
use crate::app::commands::commands_testkit::{
    SESSION, enter, hub_line, image_part, now, paste_image, sent, session_line, type_text,
};
use crate::app::testkit::{envelope, hello, home_with, launch, status};
use crate::app::{App, Effect, NoticeLine};
use crate::keys::Key;
use crate::link::Line;

const OTHER: &str = "s_bbbbbbbbbbbbbbbb";

const STILL_OPENING: &str = "Not sent: the session is still opening.";

/// The first frame's app, launched to open `open_at`, with the hub not
/// reached yet and a model to start sessions on.
fn launched(open_at: OpenAt) -> App {
    let mut launch = launch();
    launch.model = Some("test/model".to_owned());
    launch.open_at = open_at;
    home_with(80, 24, launch)
}

/// `fiber resume` of [`SESSION`], before the hub is reached.
fn resuming() -> App {
    launched(OpenAt::Session(SessionId(SESSION.to_owned()), None))
}

fn parsed(lines: &[String]) -> Vec<Value> {
    lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect()
}

/// The `command` lines among `lines`.
fn only<'a>(lines: &'a [Value], command: &str) -> Vec<&'a Value> {
    lines
        .iter()
        .filter(|line| line["command"] == command)
        .collect()
}

/// Asserts `lines` start nothing and send no message.
fn assert_unsent(lines: &[Value]) {
    for command in ["start", "prompt", "steer", "shell"] {
        assert!(only(lines, command).is_empty(), "{lines:?}");
    }
}

/// The hub speaks: the id of the open's first subscribe.
fn connect(app: &mut App) -> String {
    let lines = parsed(&app.on_line(hello()));
    assert_unsent(&lines);
    subscribe_id(&lines)
}

fn subscribe_id(lines: &[Value]) -> String {
    let subscribes = only(lines, "subscribe");
    assert_eq!(subscribes.len(), 1, "{lines:?}");
    assert_eq!(subscribes[0]["session_id"], SESSION);
    subscribes[0]["id"].as_str().unwrap_or_default().to_owned()
}

/// The first subscribe `ack` is accepted and the frame raises it to `full`:
/// the raise's id.
fn raise(app: &mut App, ack: &str) -> String {
    assert_unsent(&parsed(&app.on_line(session_line(
        "command_accepted",
        json!({"command_id": ack}),
    ))));
    let line = app.take_raise().unwrap_or_default();
    subscribe_id(&parsed(&[line]))
}

/// The `full` subscribe `id` is accepted, its fold ending at `last`.
fn accept_full(app: &mut App, id: &str, last: u64) {
    assert_unsent(&parsed(&app.on_line(session_line(
        "command_accepted",
        json!({"command_id": id, "result": {"last_seq": last}}),
    ))));
}

/// One line of the session's log.
fn logged(seq: u64, kind: &str, payload: Value) -> Line {
    let mut line = envelope(SESSION, kind, payload);
    line.seq = Some(contract::Seq(seq));
    line.turn_id = Some(contract::TurnId("t_1".to_owned()));
    Line::Session(line)
}

fn turn_started(seq: u64) -> Line {
    logged(
        seq,
        "turn_started",
        json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": "earlier"}]}]}),
    )
}

fn turn_completed(seq: u64) -> Line {
    logged(seq, "turn_completed", json!({"outcome": "completed"}))
}

/// Opens the session from the first hello through a log holding one
/// finished turn: what the log's last line sends.
fn open_idle(app: &mut App) -> Vec<Value> {
    let ack = connect(app);
    let full = raise(app, &ack);
    accept_full(app, &full, 1);
    assert_unsent(&parsed(&app.on_line(turn_started(0))));
    parsed(&app.on_line(turn_completed(1)))
}

fn refusal(id: &str, code: &str) -> Line {
    hub_line(
        "command_rejected",
        json!({"command_id": id, "code": code, "message": "Held elsewhere."}),
    )
}

fn has_notice(app: &App, wanted: &str) -> bool {
    app.notices()
        .into_iter()
        .any(|line| matches!(line, NoticeLine::Notice { text, .. } if text == wanted))
}

/// Asserts `lines` hold one message: `text` sent as `command` to
/// [`SESSION`].
fn assert_message(lines: &[Value], command: &str, text: &str) {
    let found = only(lines, command);
    assert_eq!(found.len(), 1, "{lines:?}");
    assert_eq!(found[0]["session_id"], SESSION);
    assert_eq!(
        found[0]["args"]["content"],
        json!([{"type": "text", "text": text}])
    );
    assert!(only(lines, "start").is_empty(), "{lines:?}");
}

#[test]
fn a_message_entered_before_the_attach_goes_to_the_named_session_once() {
    let mut app = resuming();
    assert_eq!(enter(&mut app, "resume please"), Effect::None);
    assert_eq!(app.draft(), "");
    let lines = open_idle(&mut app);
    assert_message(&lines, "prompt", "resume please");
    assert!(only(&lines, "steer").is_empty(), "{lines:?}");
    assert!(app.session().is_some_and(|session| session.0 == SESSION));
    // The wait is over: the next message goes out on its own Enter.
    let next = sent(enter(&mut app, "again"));
    assert_message(&next, "prompt", "again");
    assert_unsent(&parsed(&app.on_line(status(SESSION))));
}

#[test]
fn a_message_entered_between_the_hello_and_the_accept_is_held_too() {
    let mut app = resuming();
    let ack = connect(&mut app);
    assert_eq!(enter(&mut app, "resume please"), Effect::None);
    let full = raise(&mut app, &ack);
    accept_full(&mut app, &full, 1);
    assert_unsent(&parsed(&app.on_line(turn_started(0))));
    let lines = parsed(&app.on_line(turn_completed(1)));
    assert_message(&lines, "prompt", "resume please");
}

#[test]
fn a_held_message_steers_a_session_whose_turn_runs() {
    let mut app = resuming();
    assert_eq!(enter(&mut app, "resume please"), Effect::None);
    let ack = connect(&mut app);
    let full = raise(&mut app, &ack);
    accept_full(&mut app, &full, 0);
    let lines = parsed(&app.on_line(turn_started(0)));
    assert_message(&lines, "steer", "resume please");
    assert!(only(&lines, "prompt").is_empty(), "{lines:?}");
}

#[test]
fn a_closed_session_resumed_by_the_launch_gets_the_held_message() {
    let mut app = resuming();
    assert_eq!(enter(&mut app, "resume please"), Effect::None);
    let ack = connect(&mut app);
    // `docs/invocation.md`, "Lifecycle": `closing` is retried at `full`.
    let retry = parsed(&app.on_line(refusal(&ack, "closing")));
    assert_unsent(&retry);
    let full = subscribe_id(&retry);
    // Its old process's exit is no answer to the open.
    app.on_line(hub_line(
        "session_left",
        json!({"session_id": SESSION, "how": "exited"}),
    ));
    assert_eq!(app.draft(), "");
    accept_full(&mut app, &full, 1);
    assert_eq!(app.tail_due(), Some(SessionId(SESSION.to_owned())));
    app.tail_ended(None);
    app.install_tail();
    let raise = app.take_raise().expect("full raise after tail read");
    let raise = subscribe_id(&parsed(&[raise]));
    accept_full(&mut app, &raise, 1);
    assert_unsent(&parsed(&app.on_line(turn_started(0))));
    let lines = parsed(&app.on_line(turn_completed(1)));
    assert_message(&lines, "prompt", "resume please");
}

#[test]
fn a_refused_open_puts_the_held_message_ahead_of_newer_text() {
    let mut app = resuming();
    assert_eq!(enter(&mut app, "held"), Effect::None);
    let ack = connect(&mut app);
    type_text(&mut app, "newer");
    assert_unsent(&parsed(&app.on_line(refusal(&ack, "session_held"))));
    assert_eq!(app.draft(), "held\nnewer");
    assert!(app.on_home());
    assert!(has_notice(&app, "Held elsewhere."));
    // The open is over, so home's Enter starts a session again.
    let lines = sent(app.on_key(Key::Enter, now()));
    assert_eq!(only(&lines, "start").len(), 1, "{lines:?}");
}

#[test]
fn a_refused_open_the_launch_did_not_make_clears_the_box() {
    let mut app = launched(OpenAt::Home);
    app.on_line(hello());
    app.on_line(status(OTHER));
    let row = app.home.sessions.row(&SessionId(OTHER.to_owned()));
    let key = row.map(|row| row.key).unwrap_or_default();
    let lines = sent(app.open_entry(key));
    let subscribes = only(&lines, "subscribe");
    let ack = subscribes[0]["id"].as_str().unwrap_or_default().to_owned();
    type_text(&mut app, "for that session");
    app.on_line(refusal(&ack, "session_held"));
    assert!(app.on_home());
    assert_eq!(app.draft(), "");
}

#[test]
fn text_typed_and_not_entered_survives_the_attach_and_a_refusal() {
    let mut app = resuming();
    type_text(&mut app, "half a tho");
    assert_unsent(&open_idle(&mut app));
    assert_eq!(app.draft(), "half a tho");
    type_text(&mut app, "ught");
    let lines = sent(app.on_key(Key::Enter, now()));
    assert_message(&lines, "prompt", "half a thought");

    let mut app = resuming();
    type_text(&mut app, "half");
    let ack = connect(&mut app);
    app.on_line(refusal(&ack, "session_held"));
    assert_eq!(app.draft(), "half");
}

#[test]
fn a_second_message_a_run_and_a_session_command_stay_in_the_box() {
    for connected in [false, true] {
        for typed in [
            "two",
            "!ls",
            "!!ls",
            "/compact",
            "/name other",
            "/clear",
            "/cd ../x",
            // The session's own commands are not known yet.
            "/deploy now",
        ] {
            let mut app = resuming();
            if connected {
                connect(&mut app);
            }
            assert_eq!(enter(&mut app, "one"), Effect::None);
            assert!(!has_notice(&app, STILL_OPENING));
            assert_eq!(enter(&mut app, typed), Effect::None, "{typed}");
            assert_eq!(app.draft(), typed);
            assert!(has_notice(&app, STILL_OPENING), "{typed}");
        }
    }
}

#[test]
fn a_run_stays_in_the_box_with_no_message_held() {
    let mut app = resuming();
    assert_eq!(enter(&mut app, "!ls"), Effect::None);
    assert_eq!(app.draft(), "!ls");
    assert!(has_notice(&app, STILL_OPENING));
    assert_unsent(&open_idle(&mut app));
    assert_eq!(app.draft(), "!ls");
    let lines = sent(app.on_key(Key::Enter, now()));
    assert_eq!(only(&lines, "shell").len(), 1, "{lines:?}");
}

#[test]
fn a_delete_entered_before_the_open_ends_stays_and_asks_on_the_next_enter() {
    let mut app = resuming();
    let ack = connect(&mut app);
    let full = raise(&mut app, &ack);
    assert_eq!(enter(&mut app, "/delete"), Effect::None);
    assert_eq!(app.draft(), "/delete");
    assert!(has_notice(&app, STILL_OPENING));
    accept_full(&mut app, &full, 1);
    app.on_line(turn_started(0));
    app.on_line(turn_completed(1));
    let lines = sent(app.on_key(Key::Enter, now()));
    let deletes = only(&lines, "delete");
    assert_eq!(deletes.len(), 1, "{lines:?}");
    assert_eq!(deletes[0]["args"]["dry_run"], true);
}

#[test]
fn an_empty_enter_holds_nothing_and_an_image_alone_is_a_message() {
    let mut app = resuming();
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert!(!has_notice(&app, STILL_OPENING));
    paste_image(&mut app);
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert!(app.input().is_empty());
    let lines = open_idle(&mut app);
    let prompts = only(&lines, "prompt");
    assert_eq!(prompts.len(), 1, "{lines:?}");
    assert_eq!(prompts[0]["args"]["content"], json!([image_part()]));
}

#[test]
fn an_amended_queued_message_waits_for_the_open() {
    let mut app = resuming();
    let ack = connect(&mut app);
    let full = raise(&mut app, &ack);
    accept_full(&mut app, &full, 1);
    app.on_line(session_line(
        "steering_queue",
        json!({"messages": [{"content": [{"type": "text", "text": "queued"}],
            "source": "driver", "command_id": "c_1"}]}),
    ));
    app.select_steering(0);
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert_eq!(app.draft(), "queued");
    assert!(has_notice(&app, STILL_OPENING));
}

#[test]
fn a_lost_connection_returns_the_held_message_and_keeps_the_wait() {
    const LOST: &str =
        "The connection was lost before your message was sent. It is back in the input box.";
    let mut app = resuming();
    connect(&mut app);
    assert_eq!(enter(&mut app, "held"), Effect::None);
    type_text(&mut app, "newer");
    app.disconnected();
    assert_eq!(app.draft(), "held\nnewer");
    assert!(has_notice(&app, LOST));
    // With the link down Enter holds nothing and leaves the text.
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert_eq!(app.draft(), "held\nnewer");
    app.next_retry();
    let ack = connect(&mut app);
    assert_eq!(app.draft(), "held\nnewer");
    // The launch's session is opening again, so Enter holds again.
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert_eq!(app.draft(), "");
    let full = raise(&mut app, &ack);
    accept_full(&mut app, &full, 1);
    app.on_line(turn_started(0));
    let lines = parsed(&app.on_line(turn_completed(1)));
    assert_message(&lines, "prompt", "held\nnewer");

    let mut app = resuming();
    assert_eq!(enter(&mut app, "held"), Effect::None);
    app.connect_failed("Could not reach the hub.".to_owned());
    assert_eq!(app.draft(), "held");
    assert!(has_notice(&app, LOST));
    assert_unsent(&open_idle(&mut app));
    assert_eq!(app.draft(), "held");
}

#[test]
fn a_read_only_open_returns_the_held_message() {
    let mut app = resuming();
    assert_eq!(enter(&mut app, "held"), Effect::None);
    let ack = connect(&mut app);
    let gone = format!("Session {SESSION} could not resume: /w no longer exists");
    let retry = parsed(&app.on_line(hub_line(
        "command_rejected",
        json!({"command_id": ack, "code": "io_failed", "message": gone}),
    )));
    let full = subscribe_id(&retry);
    let lines = parsed(&app.on_line(hub_line(
        "command_accepted",
        json!({"command_id": full, "result": {"last_seq": 1, "workspace_gone": "/w"}}),
    )));
    assert_unsent(&lines);
    assert_eq!(app.unwritable(), Some("/w"));
    assert_eq!(app.draft(), "held");
    assert!(has_notice(
        &app,
        "The session is read only, so your message was not sent. It is back in the input box."
    ));
    assert_unsent(&parsed(&app.on_line(turn_started(0))));
    assert_unsent(&parsed(&app.on_line(turn_completed(1))));
}

const LEFT: &str =
    "You left the session before your message was sent. It is back in the input box.";

#[test]
fn leaving_for_home_returns_the_held_message() {
    let mut app = resuming();
    let ack = connect(&mut app);
    assert_eq!(enter(&mut app, "held"), Effect::None);
    type_text(&mut app, "newer");
    app.on_action("go_home");
    assert!(app.on_home());
    assert_eq!(app.draft(), "held\nnewer");
    assert!(has_notice(&app, LEFT));
    // The open's late answer sends nothing.
    assert_unsent(&parsed(&app.on_line(session_line(
        "command_accepted",
        json!({"command_id": ack}),
    ))));
    assert_eq!(app.draft(), "held\nnewer");
    let lines = sent(app.on_key(Key::Enter, now()));
    assert_eq!(only(&lines, "start").len(), 1, "{lines:?}");
}

#[test]
fn a_typed_command_that_leaves_is_not_kept_with_the_held_message() {
    for typed in ["/new", "/home", "/resume"] {
        let mut app = resuming();
        connect(&mut app);
        assert_eq!(enter(&mut app, "held"), Effect::None);
        enter(&mut app, typed);
        assert!(app.on_home(), "{typed}");
        assert_eq!(app.draft(), "held", "{typed}");
    }
}

#[test]
fn leaving_with_nothing_held_clears_the_box() {
    let mut app = resuming();
    connect(&mut app);
    type_text(&mut app, "newer");
    app.on_action("go_home");
    assert_eq!(app.draft(), "");
    assert!(!has_notice(&app, LEFT));
}

#[test]
fn switching_to_another_session_returns_the_held_message() {
    for card in [false, true] {
        let mut app = resuming();
        connect(&mut app);
        app.on_line(status(OTHER));
        assert_eq!(enter(&mut app, "held"), Effect::None);
        type_text(&mut app, "newer");
        if card {
            // The digit is the card's, whichever number it was given.
            for digit in 1..=9 {
                assert_unsent(&sent(app.on_key(Key::AltDigit(digit), now())));
                if app.session().is_some_and(|session| session.0 == OTHER) {
                    break;
                }
            }
        } else {
            let row = app.home.sessions.row(&SessionId(OTHER.to_owned()));
            let key = row.map(|row| row.key).unwrap_or_default();
            assert_unsent(&sent(app.open_entry(key)));
        }
        assert!(app.session().is_some_and(|session| session.0 == OTHER));
        assert_eq!(app.draft(), "held\nnewer");
        assert!(has_notice(&app, LEFT));
    }
}

#[test]
fn an_attach_elsewhere_sends_the_held_message_nowhere() {
    let mut app = resuming();
    connect(&mut app);
    assert_eq!(enter(&mut app, "held"), Effect::None);
    app.attach(SessionId(OTHER.to_owned()));
    assert_unsent(&parsed(&app.on_line(status(OTHER))));
    assert_eq!(app.draft(), "held");
    assert!(has_notice(&app, LEFT));
}

#[test]
fn a_stream_that_ends_before_the_status_is_known_returns_the_held_message() {
    for kind in ["stream_closed", "session_left"] {
        let mut app = resuming();
        assert_eq!(enter(&mut app, "held"), Effect::None);
        let ack = connect(&mut app);
        let full = raise(&mut app, &ack);
        accept_full(&mut app, &full, 1);
        app.on_line(turn_started(0));
        // Another session's end changes nothing.
        app.on_line(hub_line(
            kind,
            json!({"session_id": OTHER, "how": "exited"}),
        ));
        assert_eq!(app.draft(), "", "{kind}");
        let lines = parsed(&app.on_line(hub_line(
            kind,
            json!({"session_id": SESSION, "how": "exited"}),
        )));
        assert_unsent(&lines);
        assert_eq!(app.draft(), "held", "{kind}");
        assert!(has_notice(
            &app,
            "The session closed before your message was sent. It is back in the input box."
        ));
    }
}

#[test]
fn a_launch_naming_no_session_still_starts_one() {
    for open_at in [OpenAt::Home, OpenAt::List] {
        let mut app = launched(open_at);
        assert_eq!(enter(&mut app, "new work"), Effect::None);
        let lines = parsed(&app.on_line(hello()));
        assert_eq!(only(&lines, "start").len(), 1, "{lines:?}");
    }
}

#[test]
fn a_settings_command_starts_no_session_while_the_launch_opens() {
    let mut app = resuming();
    app.config_views.after_start_command = Some("/mcp".to_owned());
    assert_eq!(app.start_session_for_settings(), Effect::None);
    assert!(has_notice(&app, STILL_OPENING));
    assert!(!app.has_after_start_command());
    assert_unsent(&parsed(&app.on_line(hello())));
}

#[test]
fn a_first_run_holds_the_message_instead_of_opening_the_login() {
    let mut app = resuming();
    app.first_run_no_credential = true;
    assert_eq!(enter(&mut app, "resume please"), Effect::None);
    assert_eq!(app.draft(), "");
    assert_message(&open_idle(&mut app), "prompt", "resume please");
}

#[test]
fn a_message_after_new_before_the_hello_does_not_go_to_the_named_session() {
    let mut app = resuming();
    let _ = enter(&mut app, "/new");
    let _ = enter(&mut app, "for a new session");
    let lines = parsed(&app.on_line(hello()));
    assert!(
        !lines.iter().any(|line| line["session_id"] == SESSION),
        "{lines:?}"
    );
    assert_eq!(app.session(), None);
}
