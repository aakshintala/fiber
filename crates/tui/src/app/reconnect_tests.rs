//! Tests for the dropped connection: the backoff, the banner and its
//! attempt number, which failure is a notice, and what a new connection
//! sends again (`docs/tui.md`, "A dropped connection").

use std::path::PathBuf;
use std::time::Duration;

use contract::clock::Clock;
use contract::{HubEventKind, events::EventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::{Value, json};

use super::super::{App, Effect, Link, Phase};
use super::UNANSWERED;
use crate::app::commands::commands_testkit::paste_image;
use crate::app::testkit::home_rows as rows;
use crate::home::Spot;
use crate::keys::Key;
use crate::link::Line;

const S_A: &str = "s_aaaaaaaaaaaaaaaa";
const S_B: &str = "s_bbbbbbbbbbbbbbbb";

/// An app on home at 80x24.
fn home() -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        };
        test_value.model = Some("test/model".to_owned());
        test_value.version = "0.0.1".to_owned();
        test_value.logo_glyph = "⌇".to_owned();
        test_value.rail_share = 15.0;
        test_value.panel_share = 21.0;
        test_value
    });
    app.set_size(80, 24);
    app
}

/// A `hub_hello` at `schema`.
fn hello_at(schema: u32) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: schema,
        payload: serde_json::Map::new(),
    })
}

/// A `hub_hello` this terminal reads.
fn hello() -> Line {
    hello_at(contract::SCHEMA_VERSION)
}

/// A `hub_hello` for a schema newer than this terminal reads.
fn newer() -> Line {
    hello_at(contract::SCHEMA_VERSION + 1)
}

/// The banner for attempt `n`.
fn banner(n: u64) -> Option<String> {
    Some(format!("Connection lost · reconnecting (attempt {n})…"))
}

/// One failed connect, as the loop handles it: the notice, then the
/// permit's delay.
fn failed_connect(app: &mut App, error: &str) -> Option<Duration> {
    app.connect_failed(format!("Could not reach the hub: {error}"));
    app.next_retry()
}

#[test]
fn retry_after_doubles_from_half_a_second_and_caps_at_thirty() {
    let mut app = App::new(PathBuf::from("/w"));
    let delays: Vec<Option<Duration>> = (1..=8).map(|_| app.next_retry()).collect();
    let want: Vec<Option<Duration>> = [500, 1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000]
        .into_iter()
        .map(|ms| Some(Duration::from_millis(ms)))
        .collect();
    assert_eq!(delays, want);
}

#[test]
fn failures_saturate_at_the_maximum() {
    let mut app = App::new(PathBuf::from("/w"));
    app.reconnect.failures = u32::MAX;
    assert_eq!(app.next_retry(), Some(Duration::from_secs(30)));
    assert_eq!(app.reconnect.failures, u32::MAX);
    // Never up: the attempt number saturates too.
    app.outbox.link = Link::Down;
    assert_eq!(app.banner(), banner(u64::from(u32::MAX)));
}

#[test]
fn a_hub_hello_resets_the_count() {
    let mut app = App::new(PathBuf::from("/w"));
    for _ in 0..3 {
        failed_connect(&mut app, "refused");
    }
    app.on_line(hello());
    assert_eq!(app.reconnect.failures, 0);
    app.disconnected();
    assert_eq!(app.next_retry(), Some(Duration::from_millis(500)));
}

#[test]
fn a_refused_schema_never_retries() {
    let mut app = App::new(PathBuf::from("/w"));
    app.on_line(newer());
    assert_eq!(app.outbox.link, Link::Refused);
    assert_eq!(app.next_retry(), None);
    assert_eq!(app.reconnect.failures, 0);
    // The reader's end of the refused stream changes nothing.
    app.disconnected();
    assert_eq!(app.next_retry(), None);
    assert_eq!(app.banner(), None);
}

#[test]
fn a_refused_schema_after_failed_attempts_still_says_why() {
    let mut app = App::new(PathBuf::from("/w"));
    failed_connect(&mut app, "refused");
    failed_connect(&mut app, "refused again");
    assert_eq!(app.notice(), Some("Could not reach the hub: refused"));
    app.on_line(newer());
    assert_eq!(
        app.notice(),
        Some(
            format!(
                "The hub runs schema version {}; this terminal reads {}.",
                contract::SCHEMA_VERSION + 1,
                contract::SCHEMA_VERSION
            )
            .as_str()
        )
    );
}

#[test]
fn the_banner_after_a_drop_names_attempt_one_then_two() {
    let mut app = App::new(PathBuf::from("/w"));
    app.on_line(hello());
    app.disconnected();
    app.next_retry();
    assert_eq!(app.banner(), banner(1));
    failed_connect(&mut app, "refused");
    assert_eq!(app.banner(), banner(2));
}

#[test]
fn before_the_first_connection_the_banner_starts_at_attempt_two() {
    let mut app = App::new(PathBuf::from("/w"));
    failed_connect(&mut app, "refused");
    assert_eq!(app.banner(), banner(2));
    failed_connect(&mut app, "refused");
    assert_eq!(app.banner(), banner(3));
}

#[test]
fn no_banner_while_waiting_up_or_refused() {
    let mut waiting = App::new(PathBuf::from("/w"));
    waiting.reconnect.failures = 1;
    assert_eq!(waiting.outbox.link, Link::Waiting);
    assert_eq!(waiting.banner(), None);
    let mut up = App::new(PathBuf::from("/w"));
    up.on_line(hello());
    up.reconnect.failures = 1;
    assert_eq!(up.banner(), None);
    let mut refused = App::new(PathBuf::from("/w"));
    refused.on_line(newer());
    refused.reconnect.failures = 1;
    assert_eq!(refused.banner(), None);
    // The same count while down shows it.
    let mut down = App::new(PathBuf::from("/w"));
    down.on_line(hello());
    down.disconnected();
    down.reconnect.failures = 1;
    assert_eq!(down.banner(), banner(1));
}

#[test]
fn no_banner_at_zero_failures_while_down() {
    let mut app = App::new(PathBuf::from("/w"));
    app.on_line(hello());
    // A failed write: the link is down before the reader's end arrives.
    app.write_failed(&[]);
    assert_eq!(app.outbox.link, Link::Down);
    assert_eq!(app.banner(), None);
    app.next_retry();
    assert_eq!(app.banner(), banner(1));
}

#[test]
fn only_the_first_failure_is_a_notice() {
    let mut app = App::new(PathBuf::from("/w"));
    failed_connect(&mut app, "first");
    assert_eq!(app.notice(), Some("Could not reach the hub: first"));
    failed_connect(&mut app, "second");
    assert_eq!(app.notice(), Some("Could not reach the hub: first"));
}

#[test]
fn enter_while_refused_keeps_the_draft_and_holds_nothing() {
    let mut app = App::new(PathBuf::from("/w"));
    app.on_line(newer());
    let now = fakes::clock::FakeClock::new().now();
    for ch in "hi".chars() {
        app.on_key(Key::Char(ch), now);
    }
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(app.draft(), "hi");
    assert!(app.outbox.held.is_empty());
    assert!(app.outbox.pending.is_empty());
}

/// The banner row's y and the conversation's top row, drawn at the app's
/// size.
fn drawn(app: &App) -> (usize, usize) {
    let area = Rect::new(0, 0, app.screen.width(), app.screen.height());
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    let text = crate::view::text(&buf);
    let row = text
        .lines()
        .position(|line| line.contains("reconnecting (attempt 1)"))
        .unwrap_or_else(|| panic!("the banner is drawn:\n{text}"));
    let layout = app
        .chrome()
        .layout()
        .unwrap_or_else(|| panic!("the session screen's layout"));
    (row, usize::from(layout.column().y))
}

#[test]
fn the_banner_row_is_counted_in_conversation_height() {
    for (width, height) in [(160, 40), (100, 30)] {
        let mut app = home();
        app.on_line(hello());
        app.attach(contract::SessionId(S_A.to_owned()));
        app.set_size(width, height);
        let before = app.conversation_height();
        app.disconnected();
        app.next_retry();
        // The banner takes one row, and the dropped connection's notice
        // takes one above the working line.
        assert_eq!(app.conversation_height(), before - 2, "{width}x{height}");
        // The conversation ends on the rows above the notice, which
        // sits above the banner.
        let (banner, top) = drawn(&app);
        assert_eq!(
            app.conversation_height(),
            banner - top - 1,
            "{width}x{height}"
        );
    }
}

/// A hub answer of `kind` with `payload`.
fn hub(kind: &str, payload: Value) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::from(kind.to_owned()),
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: payload.as_object().cloned().unwrap_or_default(),
    })
}

/// A line from `session` of `kind` with `payload` at `seq`.
fn from(session: &str, kind: &str, seq: Option<u64>, payload: Value) -> Line {
    Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::from_name(kind),
            contract::SessionId(session.to_owned()),
            0,
            None,
            seq.map(|_| contract::ActionId("a_m".to_owned())),
            seq.map(contract::Seq),
            payload.as_object().cloned().unwrap_or_default(),
        )
    })
}

/// `session`'s `command_accepted` for `id`.
fn accepted(session: &str, id: &str) -> Line {
    from(session, "command_accepted", None, json!({"command_id": id}))
}

/// `session`'s `command_accepted` for `id` with the opening fold's
/// boundary: the real raise acknowledgement carries `last_seq`, and
/// the pass opens on it. A held reconnect keeps the screen's rows,
/// so only the pass keeps the replay from folding twice.
fn lasted(session: &str, id: &str, last: u64) -> Line {
    from(
        session,
        "command_accepted",
        None,
        json!({"command_id": id, "result": {"last_seq": last}}),
    )
}

/// `session`'s `command_rejected` for `id` with `code` and `message`.
fn refused(session: &str, id: &str, code: &str, message: &str) -> Line {
    from(
        session,
        "command_rejected",
        None,
        json!({"command_id": id, "code": code, "message": message}),
    )
}

/// A live `session_status` for `session`, named `name`.
fn live(session: &str, name: &str) -> Line {
    from(
        session,
        "session_status",
        None,
        json!({
            "name": name, "workspace": "/w", "project": "-w", "state": "idle",
            "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0, "cache_write": {}, "output": 2},
                "cost": 0.0, "subscription_cost": 0.0},
            "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
        }),
    )
}

/// Parses command lines.
fn parsed(lines: &[String]) -> Vec<Value> {
    lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}")))
        .collect()
}

/// Each line's `command`.
fn names(lines: &[Value]) -> Vec<String> {
    lines
        .iter()
        .map(|line| line["command"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// A line's `id`.
fn id_of(line: &Value) -> String {
    line["id"]
        .as_str()
        .unwrap_or_else(|| panic!("an id: {line}"))
        .to_owned()
}

/// The `full` raise the first frame releases, parsed to its id: the
/// staged open's second subscribe, whose answer ends the gate.
fn raise_id(app: &mut App) -> String {
    let line = app.take_raise().unwrap_or_else(|| panic!("a raise"));
    serde_json::from_str::<Value>(&line).unwrap_or_else(|err| panic!("{line}: {err}"))["id"]
        .as_str()
        .unwrap_or_else(|| panic!("a raise id"))
        .to_owned()
}

/// Writes `lines` as the loop does once each write succeeds.
fn write(app: &mut App, lines: Vec<String>) -> Vec<String> {
    for line in &lines {
        app.outbox.wrote(line);
    }
    lines
}

/// What `act` sends, written.
fn sent(app: &mut App, act: impl FnOnce(&mut App) -> Effect) -> Vec<String> {
    let effect = act(app);
    let lines = crate::app::testkit::sent_lines(effect)
        .unwrap_or_else(|_| panic!("expected lines to send"))
        .into_iter()
        .map(|(_, line)| line)
        .collect();
    write(app, lines)
}

/// Opens a Home-row delete question after accepting the cascading preview.
fn ask_delete(app: &mut App, session: &str) {
    let discovery = parsed(&sent(app, |app| app.on_edit(crate::keys::Edit::Delete)));
    assert_eq!(names(&discovery), ["delete"]);
    assert_eq!(
        discovery[0]["args"],
        json!({"session": session, "cascade": true, "dry_run": true})
    );
    let id = id_of(&discovery[0]);
    let answer = hub(
        "command_accepted",
        json!({"command_id": id, "result": {"sessions": [session], "held": []}}),
    );
    assert!(fold(app, answer).is_empty());
}

/// Folds `line` and writes what it sends.
fn fold(app: &mut App, line: Line) -> Vec<String> {
    let lines = app.on_line(line);
    write(app, lines)
}

/// The first `hub_hello`: home's feed and first `recent` page, written.
fn linked(app: &mut App) -> Vec<Value> {
    let lines = parsed(&fold(app, hello()));
    assert_eq!(names(&lines), ["feed", "recent"]);
    lines
}

/// The connection drops and a new one says `hub_hello`: what goes out,
/// written.
fn reconnect(app: &mut App) -> Vec<String> {
    app.disconnected();
    app.next_retry();
    fold(app, hello())
}

/// Types `text` and presses Enter.
fn enter(app: &mut App, text: &str) -> Effect {
    let now = fakes::clock::FakeClock::new().now();
    for ch in text.chars() {
        app.on_key(Key::Char(ch), now);
    }
    app.on_key(Key::Enter, now)
}

/// Starts `session` with the prompt "hi" on a linked home: the subscribe,
/// `commands` and prompt lines, written.
fn started(app: &mut App, session: &str) -> Vec<Value> {
    let start = parsed(&sent(app, |app| enter(app, "hi")));
    assert_eq!(names(&start), ["start"]);
    let lines = parsed(&fold(
        app,
        hub(
            "command_accepted",
            json!({"command_id": start[0]["id"], "result": {"session_id": session}}),
        ),
    ));
    assert_eq!(names(&lines), ["subscribe", "commands", "prompt"]);
    lines
}

/// The key of the row home draws first.
fn first_key(app: &App) -> u64 {
    app.home_screen()
        .and_then(|screen| {
            crate::home::home_test_rows(&screen)
                .first()
                .map(|(key, _)| *key)
        })
        .unwrap_or_else(|| panic!("a row"))
}

#[test]
fn the_first_hub_hello_reopens_nothing() {
    let mut app = home();
    app.attach(contract::SessionId(S_A.to_owned()));
    app.outbox.wrote(
        &json!({"id": "c_1", "command": "prompt", "session_id": S_A, "args": {}}).to_string(),
    );
    let lines = parsed(&app.on_line(hello()));
    assert_eq!(names(&lines), ["feed", "recent"]);
}

#[test]
fn sessions_answer_reaches_its_handler_and_takes_its_tag() {
    for accepted in [false, true] {
        let mut app = home();
        linked(&mut app);
        app.on_line(live(S_A, "stale session"));
        let requests = parsed(&reconnect(&mut app));
        let request = requests
            .iter()
            .find(|line| line["command"] == "sessions")
            .unwrap();
        let id = id_of(request);
        assert_eq!(app.outbox.waiting(&id), Some(crate::app::Waiting::Sessions));
        let answer = if accepted {
            hub(
                "command_accepted",
                json!({"command_id":id,"result":{"live":[]}}),
            )
        } else {
            hub(
                "command_rejected",
                json!({"command_id":id,"code":"busy","message":"refused"}),
            )
        };
        app.on_line(answer);
        assert_eq!(app.outbox.waiting(&id), None);
        let has_row = rows(&app).iter().any(|row| row.contains("stale session"));
        assert_eq!(has_row, !accepted);
    }
}

#[test]
fn reconnecting_sends_feed_and_recent_again() {
    let mut app = home();
    let before = linked(&mut app);
    let after = parsed(&reconnect(&mut app));
    assert_eq!(names(&after), ["feed", "recent", "sessions"]);
    assert_ne!(after[0]["id"], before[0]["id"]);
    assert_ne!(after[1]["id"], before[1]["id"]);
}

/// A reconnect's summary acceptance releases its fresh commands request.
fn accept_reopen(app: &mut App, subscribe: &Value) -> Value {
    let sent = parsed(&app.on_line(accepted(S_A, &id_of(subscribe))));
    assert_eq!(names(&sent), ["commands"]);
    assert_eq!(sent[0]["session_id"], S_A);
    sent[0].clone()
}

#[test]
fn reconnecting_reopens_the_attached_session_and_keeps_the_draft() {
    let mut app = home();
    linked(&mut app);
    started(&mut app, S_A);
    let now = fakes::clock::FakeClock::new().now();
    for ch in "half typed".chars() {
        app.on_key(Key::Char(ch), now);
    }
    let lines = parsed(&reconnect(&mut app));
    assert_eq!(lines[0]["command"], "subscribe");
    assert_eq!(lines[0]["session_id"], S_A);
    assert_eq!(lines[0]["args"]["level"], "summary");
    assert_eq!(lines[1]["command"], "prompt");
    assert_eq!(app.session().map(|session| session.0.as_str()), Some(S_A));
    assert_eq!(app.draft(), "half typed");
    accept_reopen(&mut app, &lines[0]);
}

#[test]
fn the_wire_after_hub_hello_gates_commands_after_subscribe_kept_feed_recent() {
    let mut app = home();
    linked(&mut app);
    started(&mut app, S_A);
    let prompt = app
        .outbox
        .kept
        .first()
        .map(|kept| kept.line.clone())
        .unwrap_or_else(|| panic!("the prompt is kept"));
    let lines = reconnect(&mut app);
    let values = parsed(&lines);
    assert_eq!(
        names(&values),
        ["subscribe", "prompt", "feed", "recent", "sessions"]
    );
    // The attached session's kept line needs no subscribe of its own.
    assert_eq!(lines[1], prompt);
    accept_reopen(&mut app, &values[0]);
}

/// A turn of `session`: its prompt and its reply, durable.
fn turn(session: &str) -> [Line; 2] {
    [
        from(
            session,
            "turn_started",
            Some(0),
            json!({"input": [{"type": "message", "source": "driver",
                "content": [{"type": "text", "text": "hi"}]}]}),
        ),
        from(session, "text_completed", Some(1), json!({"text": "hello"})),
    ]
}

#[test]
fn explicit_stop_is_final_only_for_the_attached_session() {
    let mut app = home();
    linked(&mut app);
    app.attach(contract::SessionId(S_A.to_owned()));
    for line in turn(S_A) {
        fold(&mut app, line);
    }
    let before = conversation(&app);
    let now = fakes::clock::FakeClock::new().now();
    for ch in "draft text".chars() {
        app.on_key(Key::Char(ch), now);
    }

    fold(&mut app, exited(S_A));
    app.disconnected();

    assert_eq!(
        app.banner().as_deref(),
        Some("Fiber was stopped · send a prompt to start it again")
    );
    assert_eq!(app.next_retry(), None, "an explicit stop grants no retry");
    assert_eq!(app.draft(), "draft text");
    assert_eq!(conversation(&app), before);
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert!(
        app.take_stopped_resume_request(),
        "the event loop receives one pending reconnect intent"
    );
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert!(
        !app.take_stopped_resume_request(),
        "a repeated prompt grants no second attempt"
    );
    assert_eq!(app.draft(), "draft text", "a draft until the hub answers");

    let reopened = parsed(&fold(&mut app, hello()));
    assert!(reopened.iter().any(|line| line["command"] == "subscribe"));
    assert_eq!(app.session().map(|session| session.0.as_str()), Some(S_A));
    assert!(
        reopened.iter().any(|line| line["command"] == "prompt"),
        "the one Enter sends the draft after the session reopens"
    );
    assert_eq!(app.draft(), "");

    let mut unrelated = home();
    linked(&mut unrelated);
    unrelated.attach(contract::SessionId(S_A.to_owned()));
    fold(&mut unrelated, exited(S_B));
    unrelated.disconnected();
    assert_eq!(
        unrelated.next_retry(),
        Some(Duration::from_millis(500)),
        "another session's exit does not suppress reconnect"
    );
}

#[test]
fn a_draft_edited_after_enter_is_not_sent_by_the_reconnect() {
    let mut app = home();
    linked(&mut app);
    app.attach(contract::SessionId(S_A.to_owned()));
    fold(&mut app, exited(S_A));
    app.disconnected();
    assert_eq!(enter(&mut app, "hi"), Effect::None);
    let now = fakes::clock::FakeClock::new().now();
    app.on_key(Key::Char('!'), now);

    let reopened = parsed(&fold(&mut app, hello()));

    assert!(reopened.iter().all(|line| line["command"] != "prompt"));
    assert_eq!(app.draft(), "hi!");
}

#[test]
fn an_image_replaced_after_enter_is_not_sent_by_the_reconnect() {
    let mut app = home();
    linked(&mut app);
    app.attach(contract::SessionId(S_A.to_owned()));
    fold(&mut app, exited(S_A));
    app.disconnected();
    paste_image(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    // The same label, `[Image #1]`, over other bytes.
    app.on_key(Key::Backspace, now);
    assert_eq!(app.on_key(Key::CtrlV, now), Effect::ReadImage(1));
    app.on_image(1, Ok("BBB".to_owned()));

    let reopened = parsed(&fold(&mut app, hello()));

    assert!(reopened.iter().all(|line| line["command"] != "prompt"));
    assert_eq!(app.draft(), "[Image #1]");
}

#[test]
fn another_sessions_fiber_started_does_not_clear_the_attached_sessions_stop() {
    let mut app = home();
    linked(&mut app);
    app.attach(contract::SessionId(S_A.to_owned()));
    fold(&mut app, exited(S_A));
    fold(
        &mut app,
        from(
            S_B,
            "fiber_started",
            Some(3),
            json!({"version": "0.0.1", "resumed": true}),
        ),
    );

    app.disconnected();

    assert_eq!(
        app.banner().as_deref(),
        Some("Fiber was stopped · send a prompt to start it again")
    );
    assert_eq!(app.next_retry(), None, "an explicit stop grants no retry");
}

#[test]
fn a_resumed_fiber_started_clears_explicit_stop_before_a_later_drop() {
    let mut app = home();
    linked(&mut app);
    app.attach(contract::SessionId(S_A.to_owned()));
    fold(&mut app, exited(S_A));
    assert!(app.reconnect.stopped);

    let prompt = parsed(&sent(&mut app, |app| enter(app, "hi")));
    assert_eq!(
        names(&prompt),
        ["prompt"],
        "the prompt resumes the stopped session"
    );
    fold(
        &mut app,
        from(
            S_A,
            "fiber_started",
            Some(3),
            json!({"version": "0.0.1", "resumed": true}),
        ),
    );
    assert!(
        !app.reconnect.stopped,
        "a resumed process clears explicit-stop state"
    );

    app.disconnected();
    assert_eq!(app.next_retry(), Some(Duration::from_millis(500)));
    assert_eq!(app.banner(), banner(1));
    let now = fakes::clock::FakeClock::new().now();
    for ch in "again".chars() {
        app.on_key(Key::Char(ch), now);
    }
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert!(
        !app.take_stopped_resume_request(),
        "a later prompt after an accidental drop does not request stop recovery"
    );
    assert_eq!(app.draft(), "again");
}

#[test]
fn explicit_stop_requires_a_nonempty_prompt_not_a_shell_command() {
    let mut empty = home();
    linked(&mut empty);
    empty.attach(contract::SessionId(S_A.to_owned()));
    fold(&mut empty, exited(S_A));
    empty.disconnected();
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(empty.on_key(Key::Enter, now), Effect::None);

    let mut shell = home();
    linked(&mut shell);
    shell.attach(contract::SessionId(S_A.to_owned()));
    fold(&mut shell, exited(S_A));
    shell.disconnected();
    for ch in "!echo hi".chars() {
        shell.on_key(Key::Char(ch), now);
    }
    assert_eq!(shell.on_key(Key::Enter, now), Effect::None);
    assert_eq!(shell.draft(), "!echo hi");
}

#[test]
fn an_accidental_disconnect_still_retries_and_reopens_the_attached_session() {
    let mut app = home();
    linked(&mut app);
    app.attach(contract::SessionId(S_A.to_owned()));
    for line in turn(S_A) {
        fold(&mut app, line);
    }
    let before = conversation(&app);
    let now = fakes::clock::FakeClock::new().now();
    for ch in "draft text".chars() {
        app.on_key(Key::Char(ch), now);
    }

    app.disconnected();
    assert_eq!(app.next_retry(), Some(Duration::from_millis(500)));
    assert_eq!(
        app.banner().as_deref(),
        Some("Connection lost · reconnecting (attempt 1)…")
    );
    let lines = parsed(&fold(&mut app, hello()));
    assert_eq!(lines[0]["command"], "subscribe");
    assert_eq!(lines[0]["session_id"], S_A);
    assert_eq!(lines[0]["args"]["level"], "summary");
    assert_eq!(app.session().map(|session| session.0.as_str()), Some(S_A));
    assert_eq!(app.draft(), "draft text");
    assert_eq!(conversation(&app), before);
}

/// A valid final process-boundary line for `session`.
fn exited(session: &str) -> Line {
    from(
        session,
        "fiber_exited",
        Some(2),
        json!({
            "exit_code": 0,
            "usage": contract::shapes::Usage::default(),
        }),
    )
}

/// The conversation's lines as text.
fn conversation(app: &App) -> Vec<String> {
    app.lines().iter().map(ToString::to_string).collect()
}

#[test]
fn lines_from_before_the_drop_are_not_folded_twice() {
    let mut app = home();
    linked(&mut app);
    let opening = started(&mut app, S_A);
    fold(&mut app, accepted(S_A, &id_of(&opening[0])));
    for line in turn(S_A) {
        fold(&mut app, line);
    }
    let once = conversation(&app);
    assert!(once.iter().any(|line| line.contains("hello")), "{once:?}");
    let lines = parsed(&reconnect(&mut app));
    fold(&mut app, accepted(S_A, &id_of(&lines[0])));
    // The first frame releases the raise; its answer ends the gate
    // and opens the pass, so the replay folds once into the fresh
    // fold and lands.
    let raise = raise_id(&mut app);
    fold(&mut app, lasted(S_A, &raise, 1));
    for line in turn(S_A) {
        fold(&mut app, line);
    }
    assert_eq!(conversation(&app), once);
}

#[test]
fn the_open_gate_holds_after_a_reconnect() {
    let mut app = home();
    linked(&mut app);
    let opening = started(&mut app, S_A);
    fold(&mut app, accepted(S_A, &id_of(&opening[0])));
    let lines = parsed(&reconnect(&mut app));
    // Before the subscribes' answers, the session's lines are dropped.
    for line in turn(S_A) {
        fold(&mut app, line);
    }
    assert!(conversation(&app).is_empty());
    // The first answer keeps the gate; the raise's ends it.
    fold(&mut app, accepted(S_A, &id_of(&lines[0])));
    for line in turn(S_A) {
        fold(&mut app, line);
    }
    assert!(conversation(&app).is_empty());
    let raise = raise_id(&mut app);
    fold(&mut app, accepted(S_A, &raise));
    for line in turn(S_A) {
        fold(&mut app, line);
    }
    assert!(!conversation(&app).is_empty());
}

/// The kept prompt's id after [`started`].
fn prompt_id(lines: &[Value]) -> String {
    id_of(&lines[2])
}

#[test]
fn an_accepted_command_is_not_resent() {
    let mut app = home();
    linked(&mut app);
    let opening = started(&mut app, S_A);
    fold(&mut app, accepted(S_A, &prompt_id(&opening)));
    let lines = parsed(&reconnect(&mut app));
    assert_eq!(names(&lines), ["subscribe", "feed", "recent", "sessions"]);
    accept_reopen(&mut app, &lines[0]);
}

#[test]
fn a_rejected_command_is_not_resent() {
    let mut app = home();
    linked(&mut app);
    let opening = started(&mut app, S_A);
    fold(
        &mut app,
        refused(S_A, &prompt_id(&opening), "busy", "Busy."),
    );
    let lines = parsed(&reconnect(&mut app));
    assert_eq!(names(&lines), ["subscribe", "feed", "recent", "sessions"]);
    accept_reopen(&mut app, &lines[0]);
}

#[test]
fn an_answer_for_another_id_keeps_the_line() {
    let mut app = home();
    linked(&mut app);
    started(&mut app, S_A);
    fold(&mut app, accepted(S_A, "c_0000000000000000"));
    let lines = parsed(&reconnect(&mut app));
    assert_eq!(
        names(&lines),
        ["subscribe", "prompt", "feed", "recent", "sessions"]
    );
    accept_reopen(&mut app, &lines[0]);
}

#[test]
fn subscribe_and_commands_are_not_resent() {
    let mut app = home();
    linked(&mut app);
    let opening = started(&mut app, S_A);
    let lines = parsed(&reconnect(&mut app));
    assert_eq!(
        names(&lines)
            .iter()
            .filter(|name| *name == "subscribe")
            .count(),
        1
    );
    assert_eq!(
        names(&lines)
            .iter()
            .filter(|name| *name == "commands")
            .count(),
        0
    );
    // Commands goes out only after this subscribe is accepted, with a fresh id.
    assert_ne!(lines[0]["id"], opening[0]["id"]);
    let commands = accept_reopen(&mut app, &lines[0]);
    assert_ne!(commands["id"], opening[1]["id"]);
}

#[test]
fn a_hub_command_is_not_resent() {
    let mut app = home();
    linked(&mut app);
    app.outbox
        .wrote(&json!({"id": "c_1", "command": "delete", "args": {"session": S_B}}).to_string());
    let lines = parsed(&reconnect(&mut app));
    assert_eq!(names(&lines), ["feed", "recent", "sessions"]);
}

#[test]
fn two_drops_without_an_answer_resend_the_line_once_each_time() {
    let mut app = home();
    linked(&mut app);
    let opening = started(&mut app, S_A);
    for _ in 0..2 {
        let lines = parsed(&reconnect(&mut app));
        let prompts: Vec<&Value> = lines
            .iter()
            .filter(|line| line["command"] == "prompt")
            .collect();
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0]["id"], opening[2]["id"]);
    }
}

/// A `cancel` for `session` with id `id`, as written.
fn cancel(id: &str, session: &str) -> String {
    json!({"id": id, "command": "cancel", "session_id": session}).to_string()
}

#[test]
fn a_kept_command_for_another_session_follows_a_summary_subscribe() {
    let mut app = home();
    linked(&mut app);
    app.outbox.wrote(&cancel("c_1", S_B));
    let lines = reconnect(&mut app);
    let values = parsed(&lines);
    assert_eq!(
        names(&values),
        ["subscribe", "cancel", "feed", "recent", "sessions"]
    );
    assert_eq!(values[0]["session_id"], S_B);
    assert_eq!(values[0]["args"]["level"], "summary");
    assert_eq!(lines[1], cancel("c_1", S_B));
}

#[test]
fn two_kept_commands_for_one_other_session_share_one_subscribe() {
    let mut app = home();
    linked(&mut app);
    started(&mut app, S_A);
    app.outbox.wrote(&cancel("c_1", S_B));
    app.outbox.wrote(&cancel("c_2", S_B));
    let values = parsed(&reconnect(&mut app));
    assert_eq!(
        names(&values),
        [
            "subscribe",
            "prompt",
            "subscribe",
            "cancel",
            "cancel",
            "feed",
            "recent",
            "sessions"
        ]
    );
    assert_eq!(values[0]["session_id"], S_A);
    assert_eq!(values[2]["session_id"], S_B);
    assert_eq!(values[2]["args"]["level"], "summary");
    assert_eq!(values[3]["id"], "c_1");
    assert_eq!(values[4]["id"], "c_2");
    accept_reopen(&mut app, &values[0]);
}

#[test]
fn a_written_close_then_home_then_reconnect_resends_it_and_its_answer_settles() {
    let mut app = home();
    linked(&mut app);
    started(&mut app, S_A);
    let close = parsed(&sent(&mut app, |app| enter(app, "/close")));
    assert_eq!(names(&close), ["close"]);
    assert!(app.session().is_none());
    let lines = parsed(&reconnect(&mut app));
    assert_eq!(
        names(&lines),
        ["subscribe", "prompt", "close", "feed", "recent", "sessions"]
    );
    assert_eq!(lines[0]["session_id"], S_A);
    assert_eq!(lines[0]["args"]["level"], "summary");
    assert_eq!(lines[2]["id"], close[0]["id"]);
    fold(&mut app, accepted(S_A, &id_of(&close[0])));
    assert!(
        app.outbox
            .kept
            .iter()
            .all(|kept| kept.id != id_of(&close[0]))
    );
    assert!(
        !app.outbox.pending.contains_key(&id_of(&close[0])),
        "the resent close's answer settles its pending entry"
    );
    let again = parsed(&reconnect(&mut app));
    assert!(!names(&again).contains(&"close".to_owned()));
}

#[test]
fn a_rejected_resent_close_from_another_session_notes_and_settles() {
    let mut app = home();
    linked(&mut app);
    started(&mut app, S_A);
    let close = parsed(&sent(&mut app, |app| enter(app, "/close")));
    assert!(app.session().is_none());
    let lines = parsed(&reconnect(&mut app));
    assert_eq!(lines[2]["id"], close[0]["id"]);
    fold(&mut app, refused(S_A, &id_of(&close[0]), "busy", "Busy."));
    assert!(!app.outbox.pending.contains_key(&id_of(&close[0])));
    assert!(
        app.outbox
            .kept
            .iter()
            .all(|kept| kept.id != id_of(&close[0]))
    );
    assert_eq!(app.notice(), Some("Busy."));
    let again = parsed(&reconnect(&mut app));
    assert!(!names(&again).contains(&"close".to_owned()));
}

#[test]
fn a_stop_ask_is_resent_and_its_refusal_notes_the_row() {
    let mut app = home();
    linked(&mut app);
    fold(&mut app, live(S_B, "tidy docs"));
    let stop = parsed(&sent(&mut app, |app| {
        app.home_click(Spot::Stop(first_key(app)))
    }));
    assert_eq!(names(&stop), ["subscribe", "close"]);
    let lines = parsed(&reconnect(&mut app));
    // The reconnect resends the stop, then asks feed, an unscoped recent,
    // scoped refetches, and sessions: assert only presence, not the
    // outgoing order or count, since no `docs/<area>.md` line promises it.
    let got = names(&lines);
    for want in ["subscribe", "close", "feed", "recent", "sessions"] {
        assert!(got.iter().any(|g| g == want), "missing {want}: {got:?}");
    }
    // The scoped refetch covers the project (`docs/tui.md`, "The session list").
    assert!(
        lines
            .iter()
            .any(|l| l["command"] == "recent" && l["args"]["project"] == "-w")
    );
    // The resent close keeps its id.
    let close_id = stop[1]["id"].clone();
    assert!(lines.iter().any(|l| l["id"] == close_id));
    fold(
        &mut app,
        refused(S_B, &id_of(&stop[1]), "session_held", "Held."),
    );
    assert_eq!(rows(&app), ["✓  tidy docs  Held."]);
    assert_eq!(app.notice(), Some("Held."));
}

#[test]
fn a_delete_ask_settles_as_unanswered_on_reconnect() {
    let mut app = home();
    let first = linked(&mut app);
    fold(
        &mut app,
        hub(
            "command_accepted",
            json!({"command_id": first[1]["id"], "result": {"sessions": [{
                "session_id": S_B, "ts": 0, "project": "-w", "workspace": "/w",
                "name": "old work", "how": "exited",
            }]}}),
        ),
    );
    app.focus = Some(crate::mouse::TargetId::Home(Spot::Entry(first_key(&app))));
    ask_delete(&mut app, S_B);
    let now = fakes::clock::FakeClock::new().now();
    let delete = parsed(&sent(&mut app, |app| app.on_key(Key::Enter, now)));
    assert_eq!(names(&delete), ["delete"]);
    let lines = parsed(&reconnect(&mut app));
    // The reconnect asks feed, an unscoped recent, a scoped refetch, and
    // sessions: assert only presence, not the outgoing order or count.
    let got = names(&lines);
    for want in ["feed", "recent", "sessions"] {
        assert!(got.iter().any(|g| g == want), "missing {want}: {got:?}");
    }
    // The scoped refetch covers the project (`docs/tui.md`, "The session list").
    assert!(
        lines
            .iter()
            .any(|l| l["command"] == "recent" && l["args"]["project"] == "-w")
    );
    assert_eq!(rows(&app), [format!("○  old work  {UNANSWERED}")]);
    assert_eq!(
        app.home
            .sessions
            .row(&contract::SessionId(S_B.to_owned()))
            .and_then(|row| row.note.as_deref()),
        Some(UNANSWERED)
    );
    assert_eq!(app.notice(), Some(UNANSWERED));
}

#[test]
fn a_pending_start_returns_to_the_draft_on_reconnect() {
    let mut app = home();
    linked(&mut app);
    let start = parsed(&sent(&mut app, |app| enter(app, "hi")));
    assert_eq!(names(&start), ["start"]);
    let lines = parsed(&reconnect(&mut app));
    assert_eq!(names(&lines), ["feed", "recent", "sessions"]);
    assert_eq!(app.phase, Phase::Starting);
    assert_eq!(app.draft(), "hi");
    assert_eq!(app.notice(), Some(UNANSWERED));
    assert!(app.outbox.pending.is_empty());
}

#[test]
fn a_duplicate_command_rejection_closes_the_entry_silently() {
    let mut app = home();
    linked(&mut app);
    let opening = started(&mut app, S_A);
    let lines = parsed(&reconnect(&mut app));
    fold(&mut app, accepted(S_A, &id_of(&lines[0])));
    // The kept prompt's refusal lands after the gate ends.
    let raise = raise_id(&mut app);
    fold(&mut app, accepted(S_A, &raise));
    fold(
        &mut app,
        refused(S_A, &prompt_id(&opening), "duplicate_command", "Seen."),
    );
    assert!(app.outbox.pending.is_empty());
    // The reconnect ended the drop's cause: its notice goes with it.
    assert_eq!(app.notice(), None);
    assert_eq!(app.draft(), "");
}

#[test]
fn another_rejection_still_returns_the_draft() {
    let mut app = home();
    linked(&mut app);
    let opening = started(&mut app, S_A);
    let lines = parsed(&reconnect(&mut app));
    fold(&mut app, accepted(S_A, &id_of(&lines[0])));
    // The kept prompt's refusal lands after the gate ends.
    let raise = raise_id(&mut app);
    fold(&mut app, accepted(S_A, &raise));
    fold(
        &mut app,
        refused(S_A, &prompt_id(&opening), "busy", "Busy."),
    );
    assert!(app.outbox.pending.is_empty());
    assert_eq!(app.notice(), Some("Busy."));
    assert_eq!(app.draft(), "hi");
}

#[test]
fn an_unwritten_line_still_fails_back_to_the_draft() {
    let mut app = home();
    linked(&mut app);
    let start = parsed(&sent(&mut app, |app| enter(app, "hi")));
    // The prompt is never written: the write fails.
    let lines = app.on_line(hub(
        "command_accepted",
        json!({"command_id": start[0]["id"], "result": {"session_id": S_A}}),
    ));
    write(&mut app, lines.get(..2).unwrap_or_default().to_vec());
    app.write_failed(lines.get(2..).unwrap_or_default());
    assert_eq!(app.draft(), "hi");
    let again = parsed(&reconnect(&mut app));
    assert_eq!(names(&again), ["subscribe", "feed", "recent", "sessions"]);
    accept_reopen(&mut app, &again[0]);
}

#[test]
fn a_failed_resend_keeps_the_line_and_leaves_the_draft() {
    let mut app = home();
    linked(&mut app);
    let opening = started(&mut app, S_A);
    let id = prompt_id(&opening);
    let resent = reconnect(&mut app)
        .into_iter()
        .find(|line| {
            serde_json::from_str::<Value>(line)
                .map(|line| line["id"] == id)
                .unwrap_or(false)
        })
        .unwrap_or_else(|| panic!("the prompt is resent"));
    // The resend never goes out: the write fails.
    app.write_failed(&[resent]);
    assert_eq!(app.draft(), "");
    assert!(app.outbox.pending.contains_key(&id));
    assert!(app.outbox.kept.iter().any(|kept| kept.id == id));
    let again = parsed(&reconnect(&mut app));
    let prompts: Vec<&Value> = again
        .iter()
        .filter(|line| line["command"] == "prompt")
        .collect();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0]["id"], id);
    assert_eq!(app.draft(), "");
}

#[test]
fn a_feed_answer_from_before_the_drop_is_ignored() {
    let mut app = home();
    let before = linked(&mut app);
    reconnect(&mut app);
    fold(
        &mut app,
        hub(
            "command_rejected",
            json!({"command_id": before[0]["id"], "code": "internal", "message": "old feed"}),
        ),
    );
    // The reconnect ended the drop's cause: its notice goes with it.
    assert_eq!(app.notice(), None);
}

#[test]
fn a_recent_answer_from_before_the_drop_is_ignored() {
    let mut app = home();
    let before = linked(&mut app);
    reconnect(&mut app);
    fold(
        &mut app,
        hub(
            "command_accepted",
            json!({"command_id": before[1]["id"], "result": {"sessions": [{
                "session_id": S_B, "ts": 0, "project": "-w", "workspace": "/w",
                "name": "old work", "how": "exited",
            }]}}),
        ),
    );
    assert!(rows(&app).is_empty());
}

#[test]
fn subs_start_empty_after_a_reconnect() {
    let mut app = home();
    linked(&mut app);
    fold(&mut app, live(S_B, "tidy docs"));
    // Opened at `full`, then left on home without lowering.
    let open = parsed(&sent(&mut app, |app| {
        app.home_click(Spot::Entry(first_key(app)))
    }));
    assert_eq!(names(&open), ["subscribe"]);
    let commands = parsed(&fold(&mut app, accepted(S_B, &id_of(&open[0]))));
    assert_eq!(names(&commands), ["commands"]);
    app.go_home();
    reconnect(&mut app);
    // The new connection holds nothing for it: the stop subscribes first.
    let stop = parsed(&sent(&mut app, |app| {
        app.home_click(Spot::Stop(first_key(app)))
    }));
    assert_eq!(names(&stop), ["subscribe", "close"]);
    assert_eq!(stop[0]["args"]["level"], "summary");
}

#[test]
fn an_open_left_before_its_answer_gates_nothing_after_a_reconnect() {
    let mut app = home();
    linked(&mut app);
    fold(&mut app, live(S_B, "tidy docs"));
    sent(&mut app, |app| app.home_click(Spot::Entry(first_key(app))));
    app.go_home();
    reconnect(&mut app);
    // A request from that session reaches the approval queue.
    fold(
        &mut app,
        from(
            S_B,
            "permission_requested",
            None,
            json!({"request_id": "r_1", "effects": ["executes"], "reversible": true,
                "step": "review", "rule": {"subject": "npm test", "prefix": "npm test"}}),
        ),
    );
    assert!(app.badge().is_some() || app.panel().is_some());
}

#[test]
fn a_reconnect_after_an_accepted_open_carries_no_credential() {
    let mut app = home();
    linked(&mut app);
    let open = started(&mut app, S_A);
    fold(&mut app, accepted(S_A, &id_of(&open[0])));
    let lines = parsed(&reconnect(&mut app));
    let subscribe = lines
        .iter()
        .find(|line| line["command"] == "subscribe")
        .unwrap_or_else(|| panic!("a fresh subscribe: {lines:?}"));
    assert_eq!(subscribe["session_id"], S_A);
    assert_eq!(
        subscribe["args"],
        json!({"level": "summary"}),
        "a reconnect carries no earlier asked label"
    );
}

#[test]
fn a_reconnect_before_the_open_is_answered_carries_no_credential() {
    let mut app = home();
    linked(&mut app);
    let open = started(&mut app, S_A);
    let prompt = open[2].clone();
    // The opening subscribe is still in flight: it was never kept, so the
    // new connection subscribes afresh, and the kept prompt goes out
    // unchanged behind it.
    let lines = parsed(&reconnect(&mut app));
    let subscribe = lines
        .iter()
        .find(|line| line["command"] == "subscribe")
        .unwrap_or_else(|| panic!("a fresh subscribe: {lines:?}"));
    assert_eq!(subscribe["session_id"], S_A);
    assert_eq!(
        subscribe["args"],
        json!({"level": "summary"}),
        "an unanswered opening subscribe is not replayed with a label"
    );
    assert!(
        lines.contains(&prompt),
        "the ordinary kept prompt goes out unchanged"
    );
}

#[test]
fn a_reset_after_reconnect_leaves_no_untagged_feature_id() {
    let mut app = home();
    let before = linked(&mut app);
    let old_feed = id_of(&before[0]);
    let old_recent = id_of(&before[1]);
    // A scoped ask goes out for the live row's project and waits.
    let live_out = parsed(&fold(&mut app, live(S_B, "tidy docs")));
    let old_scoped = live_out
        .iter()
        .find(|line| line["command"] == "recent")
        .map(id_of)
        .unwrap_or_else(|| panic!("a scoped ask: {live_out:?}"));
    assert!(matches!(
        app.outbox.waiting(&old_scoped),
        Some(crate::app::Waiting::Recent(_))
    ));
    let after = parsed(&reconnect(&mut app));
    // The replaced entries' tags are gone, so their late answers match
    // nothing.
    for old in [&old_feed, &old_recent, &old_scoped] {
        assert_eq!(app.outbox.waiting(old), None);
    }
    // Every feed, recent and subscribe the reset sent carries its tag.
    for line in &after {
        let id = id_of(line);
        match line["command"].as_str().unwrap_or_default() {
            "feed" => assert_eq!(app.outbox.waiting(&id), Some(crate::app::Waiting::Feed)),
            "recent" => assert!(matches!(
                app.outbox.waiting(&id),
                Some(crate::app::Waiting::Recent(_))
            )),
            "subscribe" => {
                assert!(matches!(
                    app.outbox.waiting(&id),
                    Some(crate::app::Waiting::Subscribe { .. })
                ))
            }
            _ => {}
        }
    }
    assert!(after.iter().any(|line| line["command"] == "feed"));
    assert!(after.iter().any(|line| line["command"] == "recent"));
}

#[test]
fn a_failed_sessions_fold_settles_by_its_carried_id() {
    let mut app = home();
    linked(&mut app);
    // A close the quit question asked: its resume line must survive a
    // failure the close never rode.
    app.park_closing(contract::SessionId("s_9".to_owned()), "c_close".to_owned());
    // The reconnect's hello carries the sessions snapshot, paired on
    // the fold's tail.
    let mut lines = reconnect(&mut app);
    let at = lines
        .iter()
        .position(|line| line.contains("\"sessions\""))
        .expect("a sessions line");
    let carried: String = serde_json::from_str::<Value>(&lines[at])
        .ok()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .expect("sessions id");
    // Tamper with the sessions line's JSON id, then pair the tampered
    // line as a builder whose line and id diverge would: settlement
    // must follow the carried id, never the line's JSON.
    let tampered = lines[at].replacen(&carried, "c_close", 1);
    assert_ne!(tampered, lines[at]);
    app.outbox
        .note_hub_sent(&contract::CommandId(carried), &tampered);
    lines[at] = tampered;
    app.write_failed(&lines);
    assert!(app.closing_sessions().contains(&"s_9".to_owned()));
}

#[test]
fn a_failed_sessions_write_ignores_the_forged_line_id() {
    let mut app = home();
    linked(&mut app);
    // A live steer wait with a pending entry: settling by the forged
    // line id would wrongly settle and fail it, while the carried
    // sessions id settles nothing.
    app.outbox.wait("c_live", crate::app::Waiting::Steer);
    app.outbox.insert(
        "c_live".to_owned(),
        crate::app::Kind::Prompt,
        crate::input::Draft::default(),
    );
    // The reconnect's hello carries the sessions snapshot, paired on
    // the fold's tail.
    let mut lines = reconnect(&mut app);
    let at = lines
        .iter()
        .position(|line| line.contains("\"sessions\""))
        .expect("a sessions line");
    let carried: String = serde_json::from_str::<Value>(&lines[at])
        .ok()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .expect("sessions id");
    // Forge the sessions line's JSON id to the live command's: the
    // disconnect below purges the carried pair with its wait, so only
    // the id captured before the disconnect may settle.
    let tampered = lines[at].replacen(&carried, "c_live", 1);
    assert_ne!(tampered, lines[at]);
    app.outbox
        .note_hub_sent(&contract::CommandId(carried), &tampered);
    lines[at] = tampered;
    app.write_failed(&lines);
    // Settlement followed the carried sessions id: the live command
    // keeps its wait and its pending entry.
    assert_eq!(
        app.outbox.waiting("c_live"),
        Some(crate::app::Waiting::Steer)
    );
    assert!(app.outbox.pending.contains_key("c_live"));
}

#[test]
fn a_flushed_held_start_leaves_no_registry_entry_once_answered() {
    let mut app = home();
    // Enter before the hub connects: the start is held, paired in the
    // registry once at flush time with the line as flushed.
    assert_eq!(enter(&mut app, "hi"), Effect::None);
    // The hello flushes the held start with that single note.
    let out = fold(&mut app, hello());
    let start = out
        .iter()
        .find(|line| line.contains("\"start\""))
        .expect("a held start")
        .clone();
    let id: String = serde_json::from_str::<Value>(&start)
        .ok()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .expect("start id");
    // The accept answers the start and purges its pair ...
    fold(
        &mut app,
        hub(
            "command_accepted",
            json!({"command_id": id, "result": {"session_id": S_A}}),
        ),
    );
    // ... so a second disconnect retains no completed line.
    app.disconnected();
    assert_eq!(app.outbox.hub_id(&start), None);
}

/// The feed's `session_left` for `session`, ended `how`.
fn left(session: &str, how: &str) -> Line {
    hub(
        "session_left",
        json!({"session_id": session, "how": how, "project": "-w"}),
    )
}

/// An app attached to `S_A` whose feed folds `line` before the link drops.
fn dropped_after(line: Line) -> App {
    let mut app = home();
    linked(&mut app);
    app.attach(contract::SessionId(S_A.to_owned()));
    fold(&mut app, line);
    app.disconnected();
    app
}

#[test]
fn session_left_exited_for_the_attached_session_is_an_explicit_stop() {
    let mut app = dropped_after(left(S_A, "exited"));
    assert_eq!(
        app.banner().as_deref(),
        Some("Fiber was stopped · send a prompt to start it again")
    );
    assert_eq!(app.next_retry(), None, "an explicit stop grants no retry");
}

#[test]
fn session_left_crashed_keeps_the_ordinary_reconnect() {
    let mut app = dropped_after(left(S_A, "crashed"));
    assert_eq!(app.next_retry(), Some(Duration::from_millis(500)));
    assert_eq!(app.banner(), banner(1));
}

#[test]
fn session_left_exited_for_another_session_keeps_the_ordinary_reconnect() {
    let mut app = dropped_after(left(S_B, "exited"));
    assert_eq!(app.next_retry(), Some(Duration::from_millis(500)));
    assert_eq!(app.banner(), banner(1));
}

#[test]
fn explicit_stop_ignores_an_exit_the_opening_fold_replays() {
    let mut app = home();
    linked(&mut app);
    let lines = started(&mut app, S_A);
    // The subscribe's boundary: lines up to seq 5 are the log's replay.
    fold(&mut app, lasted(S_A, &id_of(&lines[0]), 5));
    fold(&mut app, exited(S_A));
    app.disconnected();
    assert_eq!(
        app.next_retry(),
        Some(Duration::from_millis(500)),
        "an earlier run's exit is not this stop"
    );
    assert_eq!(app.banner(), banner(1));
}
