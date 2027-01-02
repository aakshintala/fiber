//! Tests for quitting with sessions working: what counts, the question
//! on the foot, and closing all.

use super::super::super::{App, Effect};
use crate::app::testkit::{hello, home_with};
use crate::home::Launch;
use crate::keys::Key;
use crate::link::Line;
use contract::HubEventKind;
use contract::SessionId;
use contract::clock::Clock;
use contract::events::ImportedNames;
use serde_json::{Value, json};
use std::path::PathBuf;

/// The launch home opens: local /w with no model chip.
pub(super) fn launch() -> Launch {
    let mut launch = crate::app::testkit::launch();
    launch.model = None;
    launch
}

/// Links the app: the feed and recent ids, both waiting for their
/// answers.
fn linked(app: &mut App) -> (String, String) {
    let lines: Vec<Value> = app
        .on_line(hello())
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}")))
        .collect();
    // The third asks the hub for its home.
    assert_eq!(lines.len(), if app.on_remote_hub() { 3 } else { 2 });
    (
        lines[0]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("feed id"))
            .to_owned(),
        lines[1]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("recent id"))
            .to_owned(),
    )
}

/// A live `session_status` for `session` in `state`, with `clients`,
/// `jobs` and `delegates`.
fn live(session: &str, state: Value, clients: u32, jobs: u32, delegates: u32) -> Line {
    let mut payload = json!({
        "name": "fix the parser",
        "workspace": "/w",
        "project": "-w",
        "started": 0, "calls": 0, "since": 0,
        "spend": {"tokens": {"input": 1, "cache_read": 0,
            "cache_write": {}, "output": 2},
            "cost": 0.0, "subscription_cost": 0.0},
        "model": "test/model",
        "delegates": delegates,
        "jobs": jobs,
        "clients": clients,
    });
    for (key, value) in state.as_object().cloned().unwrap_or_default() {
        payload[key] = value;
    }
    Line::Session(crate::app::testkit::envelope(
        session,
        "session_status",
        payload,
    ))
}

/// A hub `session_left` for `session`, ending `how`.
fn left(session: &str, how: &str) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::SessionLeft,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({"session_id": session, "how": how})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    })
}

/// Parses outgoing command lines.
pub(super) fn commands(lines: Vec<String>) -> Vec<Value> {
    lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}")))
        .collect()
}

/// The foot home draws.
fn foot(app: &App) -> String {
    app.home_screen()
        .map(|screen| {
            screen
                .foot
                .line()
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .unwrap_or_default()
}

/// Ctrl+C twice: the quit question opens, or the app quits.
fn ctrl_c(app: &mut App) -> Effect {
    let clock = fakes::clock::FakeClock::new();
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::None);
    app.on_key(Key::CtrlC, clock.now())
}

/// One working row, streaming.
fn working(app: &mut App, session: &str) {
    app.on_line(live(session, json!({"state": "streaming"}), 0, 0, 0));
}

/// The working sessions, in list order.
fn working_now(app: &App) -> Vec<String> {
    app.home
        .sessions
        .live()
        .iter()
        .map(|row| row.id.0.clone())
        .collect()
}

#[test]
fn quit_with_nothing_working_quits() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        json!({"state": "idle"}),
        0,
        0,
        0,
    ));
    assert_eq!(ctrl_c(&mut app), Effect::Quit);
}

#[test]
fn a_new_app_arms_then_quits_on_two_ctrl_c() {
    let mut app = App::new(PathBuf::from("/w"));
    let clock = fakes::clock::FakeClock::new();
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::None);
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::Quit);
}

#[test]
fn each_working_state_counts() {
    let states = [
        json!({"state": "streaming"}),
        json!({"state": "tool", "tool": "shell"}),
        json!({"state": "retrying"}),
        json!({"state": "waiting", "waiting": {"request_id": "r_1",
            "kind": "approval", "summary": "shell"}}),
        json!({"state": "jobs"}),
    ];
    for state in states {
        let mut app = home_with(80, 24, launch());
        linked(&mut app);
        app.on_line(live("s_aaaaaaaaaaaaaaaa", state, 0, 0, 0));
        assert_eq!(ctrl_c(&mut app), Effect::None);
        assert_eq!(app.quit_question(), Some((1, 0)));
    }
}

#[test]
fn an_idle_row_with_a_job_or_a_delegate_counts() {
    for (jobs, delegates) in [(1, 0), (0, 2)] {
        let mut app = home_with(80, 24, launch());
        linked(&mut app);
        app.on_line(live(
            "s_aaaaaaaaaaaaaaaa",
            json!({"state": "idle"}),
            0,
            jobs,
            delegates,
        ));
        assert_eq!(ctrl_c(&mut app), Effect::None);
        assert_eq!(app.quit_question(), Some((1, 0)));
    }
}

#[test]
fn an_idle_row_with_neither_does_not() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        json!({"state": "idle"}),
        0,
        0,
        0,
    ));
    assert_eq!(ctrl_c(&mut app), Effect::Quit);
}

#[test]
fn left_and_unreadable_rows_never_count() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    // A row that left while streaming keeps its waiting text, but never
    // counts as working.
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        json!({"state": "streaming"}),
        0,
        0,
        0,
    ));
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    // A status this terminal cannot read never counts either.
    let mut envelope = live("s_bbbbbbbbbbbbbbbb", json!({"state": "streaming"}), 0, 0, 0);
    if let Line::Session(status) = &mut envelope {
        status.schema_version = contract::SCHEMA_VERSION + 1;
    }
    app.on_line(envelope);
    assert_eq!(ctrl_c(&mut app), Effect::Quit);
}

#[test]
fn the_attached_busy_session_counts_once() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app.phase = crate::app::Phase::Attached {
        session: SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
        busy: true,
    };
    assert_eq!(working_now(&app), ["s_aaaaaaaaaaaaaaaa"]);
    let clock = fakes::clock::FakeClock::new();
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::None);
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::None);
    assert_eq!(app.quit_question(), Some((1, 0)));
}

#[test]
fn the_attached_busy_session_counts_without_the_feed() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app.phase = crate::app::Phase::Attached {
        session: SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
        busy: true,
    };
    let clock = fakes::clock::FakeClock::new();
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::None);
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::None);
    assert_eq!(app.quit_question(), Some((1, 0)));
}

#[test]
fn the_prompt_names_sessions_working() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    assert_eq!(ctrl_c(&mut app), Effect::None);
    assert_eq!(app.quit_question(), Some((2, 0)));
}

#[test]
fn clients_two_held_full_is_open_elsewhere() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        json!({"state": "streaming"}),
        2,
        0,
        0,
    ));
    // This connection holds the session at `full`: one of the two.
    let session = SessionId("s_aaaaaaaaaaaaaaaa".to_owned());
    app.home
        .subs
        .accept(session, contract::commands::SubscribeLevel::Full);
    assert_eq!(ctrl_c(&mut app), Effect::None);
    assert_eq!(app.quit_question(), Some((1, 1)));
}

#[test]
fn clients_one_held_full_is_not() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        json!({"state": "streaming"}),
        1,
        0,
        0,
    ));
    let session = SessionId("s_aaaaaaaaaaaaaaaa".to_owned());
    app.home
        .subs
        .accept(session, contract::commands::SubscribeLevel::Full);
    assert_eq!(ctrl_c(&mut app), Effect::None);
    assert_eq!(app.quit_question(), Some((1, 0)));
}

#[test]
fn clients_one_not_held_full_is() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        json!({"state": "streaming"}),
        1,
        0,
        0,
    ));
    assert_eq!(ctrl_c(&mut app), Effect::None);
    assert_eq!(app.quit_question(), Some((1, 1)));
}

#[test]
fn enter_leaves_them_running() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(ctrl_c(&mut app), Effect::None);
    let clock = fakes::clock::FakeClock::new();
    assert_eq!(app.on_key(Key::Enter, clock.now()), Effect::Quit);
}

#[test]
fn c_subscribes_where_needed_and_closes_each_now() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    // The second session this connection already holds at `full`: no
    // subscribe goes out for it.
    let held = SessionId("s_bbbbbbbbbbbbbbbb".to_owned());
    app.home
        .subs
        .accept(held, contract::commands::SubscribeLevel::Full);
    assert_eq!(ctrl_c(&mut app), Effect::None);
    let clock = fakes::clock::FakeClock::new();
    let Effect::ExitTracked(sents) = app.on_key(Key::Char('c'), clock.now()) else {
        panic!("`c` closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let lines = commands(lines);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["command"], "subscribe");
    assert_eq!(lines[0]["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(lines[0]["args"]["level"], "summary");
    assert_eq!(lines[1]["command"], "close");
    assert_eq!(lines[1]["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(lines[1]["args"], json!({"now": true}));
    assert_eq!(lines[2]["command"], "close");
    assert_eq!(lines[2]["session_id"], "s_bbbbbbbbbbbbbbbb");
    assert_eq!(lines[2]["args"], json!({"now": true}));
    assert_ne!(lines[0]["id"], lines[1]["id"]);
    assert_ne!(lines[1]["id"], lines[2]["id"]);
}

#[test]
fn close_all_holds_the_question_until_each_close_is_answered() {
    use crate::home::{QuitChoice, Spot};
    use crate::mouse::TargetId;
    let drawn = |app: &App| {
        let area = ratatui::layout::Rect::new(0, 0, 80, 24);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        crate::view::render(app, area, &mut buf, None);
        crate::view::text(&buf)
    };
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    assert_eq!(ctrl_c(&mut app), Effect::None);
    assert!(
        !drawn(&app).contains("closing…"),
        "nothing closes before `c`: {}",
        drawn(&app)
    );
    let clock = fakes::clock::FakeClock::new();
    let Effect::ExitTracked(sents) = app.on_key(Key::Char('c'), clock.now()) else {
        panic!("`c` closes all");
    };
    let closes: Vec<String> = commands(sents.into_iter().map(|sent| sent.line).collect())
        .into_iter()
        .filter(|line| line["command"] == "close")
        .map(|line| line["id"].as_str().unwrap_or_default().to_owned())
        .collect();
    // `docs/tui.md`, "Quit": Close all sends one `close` to each working session.
    assert_eq!(closes.len(), 2);
    assert!(drawn(&app).contains("closing…"), "{}", drawn(&app));
    // While closing, a key or a click does nothing and the question stays.
    for key in [Key::Esc, Key::Enter, Key::Char('c')] {
        assert_eq!(app.on_key(key, clock.now()), Effect::None);
    }
    for choice in [QuitChoice::Stay, QuitChoice::Leave, QuitChoice::CloseAll] {
        assert_eq!(
            app.on_click(TargetId::Home(Spot::Quit(choice))),
            Effect::None
        );
    }
    assert!(app.quit_question().is_some());
    // One answer leaves the other waiting; the second settles them all.
    app.on_line(accepted(&closes[0], json!({})));
    assert!(drawn(&app).contains("closing…"), "{}", drawn(&app));
    app.on_line(accepted(&closes[1], json!({})));
    assert!(!drawn(&app).contains("closing…"), "{}", drawn(&app));
}

#[test]
fn esc_stays_and_shows_no_hint() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(ctrl_c(&mut app), Effect::None);
    let clock = fakes::clock::FakeClock::new();
    assert_eq!(app.on_key(Key::Esc, clock.now()), Effect::None);
    assert!(!app.hint());
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · F1 keys · Ctrl+C quit"
    );
}

#[test]
fn other_keys_and_ctrl_c_do_nothing_while_it_is_open() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(ctrl_c(&mut app), Effect::None);
    assert_eq!(app.quit_question(), Some((1, 0)));
    let clock = fakes::clock::FakeClock::new();
    let at = clock.now();
    let shown = foot(&app);
    assert_eq!(app.on_key(Key::Char('x'), at), Effect::None);
    assert_eq!(foot(&app), shown);
    assert_eq!(app.on_key(Key::CtrlC, at), Effect::None);
    assert!(app.hint());
    assert_eq!(foot(&app), "Press Ctrl+C again to quit");
    assert_eq!(app.on_key(Key::CtrlC, at), Effect::Quit);
    assert!(app.input().expand().is_empty());
}

#[test]
fn slash_quit_goes_through_the_same_prompt() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    let clock = fakes::clock::FakeClock::new();
    for ch in "/quit".chars() {
        assert_eq!(app.on_key(Key::Char(ch), clock.now()), Effect::None);
    }
    assert_eq!(app.on_key(Key::Enter, clock.now()), Effect::None);
    assert_eq!(app.quit_question(), Some((1, 0)));
}

#[test]
fn hint_text_is_the_quit_hint_and_the_question_is_an_overlay() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(app.hint_text(), crate::app::QUIT_HINT);
    assert!(!app.hint());
    assert_eq!(ctrl_c(&mut app), Effect::None);
    // The question draws as an overlay: opening it clears the arming,
    // so no hint shows, and the counts read through the question.
    assert!(!app.hint());
    assert_eq!(app.hint_text(), crate::app::QUIT_HINT);
    assert_eq!(app.quit_question(), Some((1, 0)));
    let clock = fakes::clock::FakeClock::new();
    assert_eq!(app.on_key(Key::Esc, clock.now()), Effect::None);
    assert_eq!(app.hint_text(), crate::app::QUIT_HINT);
    assert!(!app.hint());
    assert_eq!(app.quit_question(), None);
}

#[test]
fn a_session_that_leaves_while_the_question_shows_gets_no_close() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    assert_eq!(ctrl_c(&mut app), Effect::None);
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    assert_eq!(app.quit_question(), Some((1, 0)));
    let clock = fakes::clock::FakeClock::new();
    let Effect::ExitTracked(sents) = app.on_key(Key::Char('c'), clock.now()) else {
        panic!("`c` closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let lines = commands(lines);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["command"], "subscribe");
    assert_eq!(lines[0]["session_id"], "s_bbbbbbbbbbbbbbbb");
    assert_eq!(lines[1]["command"], "close");
    assert_eq!(lines[1]["session_id"], "s_bbbbbbbbbbbbbbbb");
}

#[test]
fn a_session_that_goes_idle_gets_no_close() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    assert_eq!(ctrl_c(&mut app), Effect::None);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        json!({"state": "idle"}),
        0,
        0,
        0,
    ));
    let clock = fakes::clock::FakeClock::new();
    let Effect::ExitTracked(sents) = app.on_key(Key::Char('c'), clock.now()) else {
        panic!("`c` closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let lines = commands(lines);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[1]["session_id"], "s_bbbbbbbbbbbbbbbb");
}

#[test]
fn a_newly_working_session_shows_in_the_question_and_gets_a_close() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        json!({"state": "idle"}),
        0,
        0,
        0,
    ));
    assert_eq!(ctrl_c(&mut app), Effect::None);
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        json!({"state": "streaming"}),
        0,
        0,
        0,
    ));
    assert_eq!(app.quit_question(), Some((2, 0)));
    let clock = fakes::clock::FakeClock::new();
    let Effect::ExitTracked(sents) = app.on_key(Key::Char('c'), clock.now()) else {
        panic!("`c` closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let lines = commands(lines);
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[1]["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(lines[3]["session_id"], "s_bbbbbbbbbbbbbbbb");
}

#[test]
fn c_with_nothing_working_left_quits() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(ctrl_c(&mut app), Effect::None);
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    let clock = fakes::clock::FakeClock::new();
    assert_eq!(app.on_key(Key::Char('c'), clock.now()), Effect::Quit);
}

#[test]
fn c_with_the_link_down_quits_and_closes_nothing() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(ctrl_c(&mut app), Effect::None);
    app.disconnected();
    let clock = fakes::clock::FakeClock::new();
    assert_eq!(app.on_key(Key::Char('c'), clock.now()), Effect::Quit);
}

#[test]
fn an_unsent_close_keeps_its_session_out_of_closing() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    assert_eq!(ctrl_c(&mut app), Effect::None);
    let clock = fakes::clock::FakeClock::new();
    let Effect::ExitTracked(sents) = app.on_key(Key::Char('c'), clock.now()) else {
        panic!("`c` closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    // The first session's `close` is never written: it keeps its resume
    // line, while the written one does not.
    let close = lines
        .iter()
        .find(|line| line.contains("s_aaaaaaaaaaaaaaaa") && line.contains("close"))
        .cloned()
        .unwrap_or_else(|| panic!("a close line"));
    app.write_failed(std::slice::from_ref(&close));
    let closing: Vec<String> = app
        .home
        .questions
        .closing
        .iter()
        .map(|(session, _)| session.0.clone())
        .collect();
    assert_eq!(closing, ["s_bbbbbbbbbbbbbbbb"]);
}

#[test]
fn an_unsent_close_settles_only_its_tag() {
    use crate::app::Waiting;
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    assert_eq!(ctrl_c(&mut app), Effect::None);
    let clock = fakes::clock::FakeClock::new();
    let Effect::ExitTracked(sents) = app.on_key(Key::Char('c'), clock.now()) else {
        panic!("`c` closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let parsed = commands(lines.clone());
    let unsent_id = parsed
        .iter()
        .find(|line| line["command"] == "close" && line["session_id"] == "s_aaaaaaaaaaaaaaaa")
        .and_then(|line| line["id"].as_str())
        .unwrap_or_else(|| panic!("unsent close id: {parsed:?}"));
    let sent_id = parsed
        .iter()
        .find(|line| line["command"] == "close" && line["session_id"] == "s_bbbbbbbbbbbbbbbb")
        .and_then(|line| line["id"].as_str())
        .unwrap_or_else(|| panic!("sent close id: {parsed:?}"));
    assert_eq!(app.outbox.waiting(unsent_id), Some(Waiting::Close));
    assert_eq!(app.outbox.waiting(sent_id), Some(Waiting::Close));
    // Only the never-written close settles: the written one still waits
    // for its answer.
    let close = lines
        .iter()
        .find(|line| line.contains("s_aaaaaaaaaaaaaaaa") && line.contains("close"))
        .cloned()
        .unwrap_or_else(|| panic!("a close line"));
    app.write_failed(std::slice::from_ref(&close));
    assert_eq!(app.outbox.waiting(unsent_id), None);
    assert_eq!(app.outbox.waiting(sent_id), Some(Waiting::Close));
}

#[test]
fn remote_exit_lines_keep_the_hub_for_live_and_attached_sessions() {
    let mut app = home_with(80, 24, launch());
    app.home.launch.location = crate::LaunchLocation::Remote {
        hub: "box".to_owned(),
    };
    linked(&mut app);
    app.on_line(live("s_aaaaaaaaaaaaaaaa", json!("idle"), 0, 0, 0));
    assert_eq!(
        app.exit_lines(),
        ["s_aaaaaaaaaaaaaaaa  fiber resume s_aaaaaaaaaaaaaaaa --hub box"]
    );
    app.attach(contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned()));
    assert_eq!(
        app.exit_lines(),
        [
            "s_aaaaaaaaaaaaaaaa  fiber resume s_aaaaaaaaaaaaaaaa --hub box",
            "s_bbbbbbbbbbbbbbbb  fiber resume s_bbbbbbbbbbbbbbbb --hub box"
        ]
    );
}

#[test]
fn exit_lines_name_each_live_session() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    assert_eq!(
        app.exit_lines(),
        [
            "s_aaaaaaaaaaaaaaaa  fiber resume s_aaaaaaaaaaaaaaaa",
            "s_bbbbbbbbbbbbbbbb  fiber resume s_bbbbbbbbbbbbbbbb",
        ]
    );
}

#[test]
fn closing_sessions_get_no_line() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    assert_eq!(ctrl_c(&mut app), Effect::None);
    let clock = fakes::clock::FakeClock::new();
    let Effect::ExitTracked(_) = app.on_key(Key::Char('c'), clock.now()) else {
        panic!("`c` closes all");
    };
    assert!(app.exit_lines().is_empty());
}

#[test]
fn left_rows_get_no_line() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    assert_eq!(
        app.exit_lines(),
        ["s_bbbbbbbbbbbbbbbb  fiber resume s_bbbbbbbbbbbbbbbb"]
    );
}

#[test]
fn the_attached_session_gets_a_line_without_the_feed() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    assert_eq!(
        app.exit_lines(),
        ["s_aaaaaaaaaaaaaaaa  fiber resume s_aaaaaaaaaaaaaaaa"]
    );
}

#[test]
fn a_new_app_has_no_exit_lines() {
    let app = App::new(PathBuf::from("/w"));
    assert!(app.exit_lines().is_empty());
}

#[test]
fn the_attached_idle_session_without_a_row_does_not_count() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    let clock = fakes::clock::FakeClock::new();
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::None);
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::Quit);
}

#[test]
fn the_attached_session_with_a_row_gets_one_line() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    assert_eq!(
        app.exit_lines(),
        ["s_aaaaaaaaaaaaaaaa  fiber resume s_aaaaaaaaaaaaaaaa"]
    );
}

#[test]
fn the_attached_session_with_an_exited_row_gets_its_line() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    // A resumed session's row still reads exited until the feed update
    // marks it live: quitting before that update lands still owes the
    // attached session its line.
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    assert_eq!(
        app.exit_lines(),
        ["s_aaaaaaaaaaaaaaaa  fiber resume s_aaaaaaaaaaaaaaaa"]
    );
}

#[test]
fn an_attached_session_that_exits_gets_no_line() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    // The session exits after it was attached: dead, so quitting owes
    // it no resume line.
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    assert!(app.exit_lines().is_empty());
}

#[test]
fn a_live_status_for_another_session_restores_no_line() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    // A live update for another session changes nothing about the
    // attached one: still dead, still no line.
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    assert_eq!(
        app.exit_lines(),
        ["s_bbbbbbbbbbbbbbbb  fiber resume s_bbbbbbbbbbbbbbbb"]
    );
}

#[test]
fn reattaching_after_the_exit_restores_the_line() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    // Opening the exited session resumes it: the fresh attachment
    // supersedes the exit, and quitting before the live update lands
    // owes the line again.
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    assert_eq!(
        app.exit_lines(),
        ["s_aaaaaaaaaaaaaaaa  fiber resume s_aaaaaaaaaaaaaaaa"]
    );
}

#[test]
fn a_closing_attached_session_with_an_exited_row_gets_no_line() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app.phase = crate::app::Phase::Attached {
        session: SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
        busy: true,
    };
    assert_eq!(ctrl_c(&mut app), Effect::None);
    let clock = fakes::clock::FakeClock::new();
    let Effect::ExitTracked(_) = app.on_key(Key::Char('c'), clock.now()) else {
        panic!("`c` closes all");
    };
    assert!(app.exit_lines().is_empty());
}

#[test]
fn a_closing_attached_session_gets_no_line() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app.phase = crate::app::Phase::Attached {
        session: SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
        busy: true,
    };
    assert_eq!(ctrl_c(&mut app), Effect::None);
    let clock = fakes::clock::FakeClock::new();
    let Effect::ExitTracked(_) = app.on_key(Key::Char('c'), clock.now()) else {
        panic!("`c` closes all");
    };
    assert!(app.exit_lines().is_empty());
}

#[test]
fn an_attached_busy_session_with_an_idle_row_counts_once() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    // The attached session's feed row still reads idle, with no jobs:
    // its turn still runs, so quitting asks.
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        json!({"state": "idle"}),
        0,
        0,
        0,
    ));
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app.phase = crate::app::Phase::Attached {
        session: SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
        busy: true,
    };
    let clock = fakes::clock::FakeClock::new();
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::None);
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::None);
    assert_eq!(app.quit_question(), Some((1, 0)));
}

/// The quit question takes every key while the import report is open:
/// Ctrl+C opens it over the report, Esc closes it with the report
/// still open and no notices, and Enter answers it per its keys.
#[test]
fn the_quit_question_takes_every_key_over_the_open_report() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.open_import_report(None, ImportedNames::default(), Vec::new());
    assert!(app.import_report_open());
    // Ctrl+C twice opens the quit question over the report.
    let clock = fakes::clock::FakeClock::new();
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::None);
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::None);
    assert!(app.quit_open());
    assert!(app.import_report_open());
    // Esc closes the quit question with the report still open, and no
    // notices: the report resumes behind the closed question.
    assert_eq!(app.on_key(Key::Esc, clock.now()), Effect::None);
    assert!(!app.quit_open());
    assert!(app.import_report_open());
    assert!(app.notices().is_empty());
    // Enter answers the reopened question per its keys: leaving quits
    // with the report still open behind it.
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::None);
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::None);
    assert!(app.quit_open());
    assert_eq!(app.on_key(Key::Enter, clock.now()), Effect::Quit);
    assert!(app.import_report_open());
}

/// Types `text` into the box and presses Enter, returning the effect.
fn slash(app: &mut App, text: &str) -> Effect {
    let clock = fakes::clock::FakeClock::new();
    for ch in text.chars() {
        assert_eq!(app.on_key(Key::Char(ch), clock.now()), Effect::None);
    }
    app.on_key(Key::Enter, clock.now())
}

/// A hub `command_accepted` for `id` with `result`.
pub(super) fn accepted(id: &str, result: Value) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandAccepted,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: [
            ("command_id".to_owned(), Value::String(id.to_owned())),
            ("result".to_owned(), result),
        ]
        .into_iter()
        .collect(),
    })
}

#[test]
fn slash_close_all_on_home_opens_the_question_and_sends_nothing() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        json!({"state": "idle"}),
        0,
        0,
        0,
    ));
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    assert!(app.quit_open());
    // `docs/tui.md`, "Quit": "N sessions, M working, K open elsewhere" dim (live top-level sessions, how many working, how many elsewhere).
    assert_eq!(app.close_all_question(), Some((2, 1, 0, 0)));
}

#[test]
fn close_all_with_nothing_live_opens_nothing() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    assert!(!app.quit_open());
    assert_eq!(app.close_all_question(), None);
    assert_eq!(app.notice(), Some("No sessions to close."));
}

#[test]
fn close_all_with_the_link_down_opens_nothing_and_keeps_the_draft() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.disconnected();
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    assert!(!app.quit_open());
    assert_eq!(app.close_all_question(), None);
    assert_eq!(app.draft(), "/close all");
}

#[test]
fn quit_question_is_none_while_close_all_is_open() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    assert!(app.quit_open());
    assert_eq!(app.quit_question(), None);
    // `docs/tui.md`, "Quit": "N sessions, M working, K open elsewhere" dim (live top-level sessions, how many working, how many elsewhere).
    assert_eq!(app.close_all_question(), Some((1, 1, 0, 0)));
    // Under the quit prompt the close-all question is none.
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(ctrl_c(&mut app), Effect::None);
    assert_eq!(app.close_all_question(), None);
    assert_eq!(app.quit_question(), Some((1, 0)));
}

#[test]
fn close_all_replaces_an_open_delete_question_and_its_ask_still_answers() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        json!({"state": "idle"}),
        0,
        0,
        0,
    ));
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    // The delete question opens with the Delete key: the row's ✕
    // archives an exited row.
    let key = app
        .home
        .sessions
        .all()
        .iter()
        .find(|row| row.id.0 == "s_aaaaaaaaaaaaaaaa")
        .map(|row| row.key)
        .expect("exited row");
    app.focus = Some(crate::mouse::TargetId::Home(crate::home::Spot::Entry(key)));
    let Effect::SendTracked(sents) = app.on_edit(crate::keys::Edit::Delete) else {
        panic!("Delete starts a cascading dry run");
    };
    let discovery = commands(sents.into_iter().map(|sent| sent.line).collect());
    assert_eq!(discovery.len(), 1);
    assert_eq!(discovery[0]["command"], "delete");
    assert_eq!(
        discovery[0]["args"],
        json!({
            "session": "s_aaaaaaaaaaaaaaaa",
            "cascade": true,
            "dry_run": true
        })
    );
    let discovery_id = discovery[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("dry-run id"))
        .to_owned();
    assert!(
        app.on_line(accepted(
            &discovery_id,
            json!({
                "sessions": ["s_aaaaaaaaaaaaaaaa"],
                "held": []
            })
        ))
        .is_empty()
    );
    assert!(app.home_question_open());
    // Enter sends the confirmed exact-set delete; its ask waits for the hub.
    let clock = fakes::clock::FakeClock::new();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, clock.now()) else {
        panic!("Enter deletes the validated set");
    };
    let final_delete = commands(sents.into_iter().map(|sent| sent.line).collect());
    assert_eq!(final_delete.len(), 1);
    assert_eq!(final_delete[0]["command"], "delete");
    assert_eq!(
        final_delete[0]["args"],
        json!({
            "session": "s_aaaaaaaaaaaaaaaa",
            "cascade": true,
            "expect": ["s_aaaaaaaaaaaaaaaa"]
        })
    );
    let delete = final_delete[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"))
        .to_owned();

    // `/close all` replaces the delete question; the delete ask survives.
    assert_eq!(app.ask_close_all(), Effect::None);
    assert!(app.quit_open());
    // `docs/tui.md`, "Quit": "N sessions, M working, K open elsewhere" dim (live top-level sessions, how many working, how many elsewhere).
    assert_eq!(app.close_all_question(), Some((1, 1, 0, 0)));
    // The hub accepts the delete: the row drops and recent is asked again.
    let lines = commands(app.on_line(accepted(&delete, json!({}))));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "recent");
}

/// A hub `command_rejected` for command `id`.
pub(super) fn rejected(id: &str, code: &str, message: &str) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: json!({"command_id": id, "code": code, "message": message})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    })
}

/// Every listed row's line: what the feed and `recent` folded.
fn listed(app: &App) -> Vec<String> {
    app.home
        .sessions
        .all()
        .iter()
        .map(|row| crate::home::line(row, app.home.launch_project()))
        .collect()
}

/// The `close` lines among the outgoing commands: the ticket promises
/// `close` with `now` for each counted session still live (`docs/tui.md`,
/// "Quit"), and nothing about the subscribes the connection needs
/// first, so tests pin only the closes.
pub(super) fn closes(lines: Vec<Value>) -> Vec<Value> {
    lines
        .into_iter()
        .filter(|line| line["command"] == "close")
        .collect()
}

/// Every close carries `now` and names one of `sessions`, once each.
fn assert_closes(lines: &[Value], sessions: &[&str]) {
    // `docs/tui.md`, "Quit": "Enter sends each live top-level session
    // `close` with `now`".
    assert_eq!(lines.len(), sessions.len());
    let mut seen: Vec<&str> = Vec::new();
    for line in lines {
        assert_eq!(line["args"]["now"], json!(true));
        let session = line["session_id"]
            .as_str()
            .unwrap_or_else(|| panic!("close session"));
        assert!(sessions.contains(&session), "{session}");
        seen.push(session);
    }
    seen.sort();
    let mut expected = sessions.to_vec();
    expected.sort();
    assert_eq!(seen, expected);
}

#[test]
fn enter_closes_every_live_session_now_and_stays_home() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        json!({"state": "idle"}),
        0,
        0,
        0,
    ));
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    // `docs/tui.md`, "Quit": "2 sessions, 1 working, 0 open elsewhere"
    // dim (live top-level sessions, how many working, how many elsewhere).
    assert_eq!(app.close_all_question(), Some((2, 1, 0, 0)));
    let clock = fakes::clock::FakeClock::new();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, clock.now()) else {
        panic!("Enter closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    assert_closes(
        &closes(commands(lines)),
        &["s_aaaaaaaaaaaaaaaa", "s_bbbbbbbbbbbbbbbb"],
    );
    // Nothing went to `closing`: the exit lines still name both.
    assert!(app.home.questions.closing.is_empty());
    let resumed = app.exit_lines().join("\n");
    assert!(resumed.contains("s_aaaaaaaaaaaaaaaa"), "{resumed}");
    assert!(resumed.contains("s_bbbbbbbbbbbbbbbb"), "{resumed}");
    assert!(!app.quit_open());
    assert!(app.session().is_none());
}

#[test]
fn esc_cancels_and_sends_nothing() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    let clock = fakes::clock::FakeClock::new();
    assert_eq!(app.on_key(Key::Esc, clock.now()), Effect::None);
    assert!(!app.quit_open());
    assert_eq!(app.close_all_question(), None);
    assert_eq!(app.draft(), "/close all");
}

#[test]
fn other_keys_and_ctrl_c_do_nothing_while_close_all_is_open() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    let clock = fakes::clock::FakeClock::new();
    for key in [
        Key::Char('x'),
        Key::Char('c'),
        Key::Up,
        Key::Down,
        Key::CtrlC,
    ] {
        assert_eq!(app.on_key(key, clock.now()), Effect::None);
    }
    assert!(app.quit_open());
    // `docs/tui.md`, "Quit": "N sessions, M working, K open elsewhere" dim (live top-level sessions, how many working, how many elsewhere).
    assert_eq!(app.close_all_question(), Some((1, 1, 0, 0)));
    assert_eq!(app.draft(), "/close all");
}

#[test]
fn a_refused_close_becomes_the_rows_note() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    let clock = fakes::clock::FakeClock::new();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, clock.now()) else {
        panic!("Enter closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let lines = commands(lines);
    let close = lines
        .iter()
        .find(|line| line["command"] == "close" && line["session_id"] == "s_aaaaaaaaaaaaaaaa")
        .and_then(|line| line["id"].as_str())
        .unwrap_or_else(|| panic!("close id"))
        .to_owned();
    assert!(app.on_line(rejected(&close, "busy", "Busy.")).is_empty());
    assert_eq!(listed(&app)[0], "●  fix the parser  Busy.");
    assert_eq!(app.notice(), Some("Busy."));
}

#[test]
fn a_session_that_leaves_while_close_all_shows_gets_no_close() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    // The overlay never live-updates: it still names both sessions.
    // `docs/tui.md`, "Quit": "N sessions, M working, K open elsewhere" dim (live top-level sessions, how many working, how many elsewhere).
    assert_eq!(app.close_all_question(), Some((2, 2, 0, 0)));
    let clock = fakes::clock::FakeClock::new();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, clock.now()) else {
        panic!("Enter closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let lines = closes(commands(lines));
    assert_closes(&lines, &["s_bbbbbbbbbbbbbbbb"]);
}

#[test]
fn a_session_that_goes_live_while_close_all_shows_gets_no_close() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    // The overlay never live-updates: the new session is not counted.
    // `docs/tui.md`, "Quit": "N sessions, M working, K open elsewhere" dim (live top-level sessions, how many working, how many elsewhere).
    assert_eq!(app.close_all_question(), Some((1, 1, 0, 0)));
    let clock = fakes::clock::FakeClock::new();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, clock.now()) else {
        panic!("Enter closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let lines = closes(commands(lines));
    assert_closes(&lines, &["s_aaaaaaaaaaaaaaaa"]);
}

#[test]
fn a_session_attached_then_left_after_attach_gets_no_close() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    // `docs/tui.md`, "Quit": "N sessions, M working, K open elsewhere" dim (live top-level sessions, how many working, how many elsewhere).
    assert_eq!(app.close_all_question(), Some((1, 1, 0, 0)));
    let clock = fakes::clock::FakeClock::new();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, clock.now()) else {
        panic!("Enter closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let lines = closes(commands(lines));
    assert_closes(&lines, &["s_bbbbbbbbbbbbbbbb"]);
}

#[test]
fn enter_clears_the_draft_and_builds_the_lines_before_going_home() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        json!({"state": "idle"}),
        0,
        0,
        0,
    ));
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    let clock = fakes::clock::FakeClock::new();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, clock.now()) else {
        panic!("Enter closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    // The close lines exist before the trip home.
    let lines = closes(commands(lines));
    assert_closes(&lines, &["s_aaaaaaaaaaaaaaaa", "s_bbbbbbbbbbbbbbbb"]);
    assert_eq!(app.draft(), "");
    assert!(app.session().is_none());
}

#[test]
fn a_session_that_is_idle_still_gets_a_close() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        json!({"state": "idle"}),
        0,
        0,
        0,
    ));
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    // `docs/tui.md`, "Quit": "N sessions, M working, K open elsewhere" dim (live top-level sessions, how many working, how many elsewhere).
    assert_eq!(app.close_all_question(), Some((2, 1, 0, 0)));
    let clock = fakes::clock::FakeClock::new();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, clock.now()) else {
        panic!("Enter closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let lines = closes(commands(lines));
    assert_closes(&lines, &["s_aaaaaaaaaaaaaaaa", "s_bbbbbbbbbbbbbbbb"]);
}

#[test]
fn an_unreadable_row_is_counted_and_closed() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    let mut envelope = live("s_bbbbbbbbbbbbbbbb", json!({"state": "streaming"}), 0, 0, 0);
    if let Line::Session(status) = &mut envelope {
        status.schema_version = contract::SCHEMA_VERSION + 1;
    }
    app.on_line(envelope);
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    // `docs/tui.md`, "Quit": the count names live top-level sessions;
    // an unreadable row is still a live session (see #2962).
    assert_eq!(app.close_all_question(), Some((2, 1, 0, 0)));
    let clock = fakes::clock::FakeClock::new();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, clock.now()) else {
        panic!("Enter closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let lines = closes(commands(lines));
    assert_closes(&lines, &["s_aaaaaaaaaaaaaaaa", "s_bbbbbbbbbbbbbbbb"]);
}

#[test]
fn the_attached_session_with_no_row_counts_and_gets_a_close_and_the_terminal_goes_home() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app.phase = crate::app::Phase::Attached {
        session: SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
        busy: true,
    };
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    // `docs/tui.md`, "Quit": "N sessions, M working, K open elsewhere" dim (live top-level sessions, how many working, how many elsewhere).
    assert_eq!(app.close_all_question(), Some((1, 1, 0, 0)));
    let clock = fakes::clock::FakeClock::new();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, clock.now()) else {
        panic!("Enter closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let lines = closes(commands(lines));
    assert_closes(&lines, &["s_aaaaaaaaaaaaaaaa"]);
    assert_eq!(app.draft(), "");
    assert!(app.session().is_none());
}

#[test]
fn link_down_at_enter_closes_the_question_and_sends_nothing() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    app.disconnected();
    let clock = fakes::clock::FakeClock::new();
    assert_eq!(app.on_key(Key::Enter, clock.now()), Effect::None);
    assert!(!app.quit_open());
    assert_eq!(app.close_all_question(), None);
}

#[test]
fn slash_quit_after_close_all_exits_without_asking_once_the_sessions_left() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    let clock = fakes::clock::FakeClock::new();
    let Effect::SendTracked(_) = app.on_key(Key::Enter, clock.now()) else {
        panic!("Enter closes all");
    };
    // Quit itself is unchanged (`docs/tui.md`, "Quit"): while the
    // sessions still work, quit still asks.
    assert_eq!(slash(&mut app, "/quit"), Effect::None);
    assert!(app.quit_open());
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    app.on_line(left("s_bbbbbbbbbbbbbbbb", "exited"));
    // A fresh draft after the answered quit: the hub's lines leave
    // nothing working, so quit still asks nothing.
    app.draft.clear();
    assert_eq!(slash(&mut app, "/quit"), Effect::Quit);
}

#[test]
fn the_close_all_count_reads_sessions_working_and_elsewhere() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        json!({"state": "streaming"}),
        2,
        0,
        0,
    ));
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        json!({"state": "idle"}),
        1,
        0,
        0,
    ));
    app.on_line(live(
        "s_cccccccccccccccc",
        json!({"state": "idle"}),
        0,
        0,
        0,
    ));
    // This connection holds the second session at `full`: one client
    // less its own leaves none elsewhere.
    let held = SessionId("s_bbbbbbbbbbbbbbbb".to_owned());
    app.home
        .subs
        .accept(held, contract::commands::SubscribeLevel::Full);
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    // `docs/tui.md`, "Quit": "N sessions, M working, K open elsewhere" dim (live top-level sessions, how many working, how many elsewhere).
    assert_eq!(app.close_all_question(), Some((3, 1, 1, 0)));
    assert_eq!(
        crate::home::close_all_count(3, 1, 1, 0),
        "3 sessions, 1 working, 1 open elsewhere"
    );
}

#[test]
fn the_close_all_count_holds_singular_below_and_plural_above_one() {
    // `docs/tui.md`, "Quit": "N sessions, M working, K open elsewhere" dim (live top-level sessions, how many working, how many elsewhere);
    // "Stopping every session" pins the same count line on the close-all question.
    assert_eq!(
        crate::home::close_all_count(0, 0, 0, 0),
        "0 sessions, 0 working, 0 open elsewhere"
    );
    assert_eq!(
        crate::home::close_all_count(1, 0, 1, 0),
        "1 session, 0 working, 1 open elsewhere"
    );
    assert_eq!(
        crate::home::close_all_count(2, 2, 2, 0),
        "2 sessions, 2 working, 2 open elsewhere"
    );
}

#[test]
fn the_close_all_elsewhere_boundary_holds_both_sides() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    // Two clients past this connection's own `full` hold: elsewhere.
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        json!({"state": "streaming"}),
        2,
        0,
        0,
    ));
    let held = SessionId("s_aaaaaaaaaaaaaaaa".to_owned());
    app.home
        .subs
        .accept(held, contract::commands::SubscribeLevel::Full);
    // One client is this connection's own hold: nowhere else.
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        json!({"state": "streaming"}),
        1,
        0,
        0,
    ));
    let held = SessionId("s_bbbbbbbbbbbbbbbb".to_owned());
    app.home
        .subs
        .accept(held, contract::commands::SubscribeLevel::Full);
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    // `docs/tui.md`, "Quit": "N sessions, M working, K open elsewhere" dim (live top-level sessions, how many working, how many elsewhere).
    assert_eq!(app.close_all_question(), Some((2, 2, 1, 0)));
}

#[test]
fn quit_closes_register_a_close_tag_each() {
    use crate::app::Waiting;
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(ctrl_c(&mut app), Effect::None);
    let clock = fakes::clock::FakeClock::new();
    let Effect::ExitTracked(sents) = app.on_key(Key::Char('c'), clock.now()) else {
        panic!("`c` closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let lines = commands(lines);
    let closes: Vec<&Value> = lines
        .iter()
        .filter(|line| line["command"] == "close")
        .collect();
    assert_eq!(closes.len(), 1);
    for close in closes {
        let id = close["id"].as_str().unwrap_or_default();
        assert_eq!(app.outbox.waiting(id), Some(Waiting::Close));
    }
}

#[test]
fn quit_close_session_answer_settles_its_tag() {
    use crate::app::Waiting;
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(ctrl_c(&mut app), Effect::None);
    let clock = fakes::clock::FakeClock::new();
    let Effect::ExitTracked(sents) = app.on_key(Key::Char('c'), clock.now()) else {
        panic!("`c` closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let lines = commands(lines);
    let close = lines
        .iter()
        .find(|line| line["command"] == "close")
        .unwrap_or_else(|| panic!("close line: {lines:?}"));
    let id = close["id"].as_str().unwrap_or_else(|| panic!("close id"));
    let session = close["session_id"]
        .as_str()
        .unwrap_or_else(|| panic!("close session"));
    assert_eq!(app.outbox.waiting(id), Some(Waiting::Close));
    let answer = Line::Session(crate::app::testkit::envelope(
        session,
        "command_accepted",
        json!({"command_id": id}),
    ));
    assert!(app.on_line(answer).is_empty());
    assert_eq!(app.outbox.waiting(id), None);
}

/// A hub `keepers` line naming `ids`: what the feed publishes for the
/// keepers of gone sessions.
fn keepers(ids: &[&str]) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::Keepers,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: json!({"keepers": ids})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    })
}

/// The `stop_keepers` line among the outgoing commands: the ticket
/// promises one hub command naming the counted keepers
/// (`docs/tui.md`, "Quit").
fn keeper_stops(lines: Vec<Value>) -> Vec<Value> {
    lines
        .into_iter()
        .filter(|line| line["command"] == "stop_keepers")
        .collect()
}

#[test]
fn close_all_with_no_live_session_but_a_keeper_opens_the_question() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    // No live session, one keeper the feed counted: no notice, the
    // question opens instead (`docs/tui.md`, "Quit").
    assert!(app.on_line(keepers(&["s_cccccccccccccccc"])).is_empty());
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    assert!(app.quit_open());
    assert_eq!(app.close_all_question(), Some((0, 0, 0, 1)));
    assert_eq!(app.notice(), None);
}

#[test]
fn close_all_counts_folded_keepers_beside_sessions() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert!(
        app.on_line(keepers(&["s_cccccccccccccccc", "s_dddddddddddddddd"]))
            .is_empty()
    );
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    // `docs/tui.md`, "Quit": one live session working, two keepers.
    assert_eq!(app.close_all_question(), Some((1, 1, 0, 2)));
}

#[test]
fn enter_sends_the_counted_keepers_stop_and_closes_the_session() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert!(app.on_line(keepers(&["s_cccccccccccccccc"])).is_empty());
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    assert_eq!(app.close_all_question(), Some((1, 1, 0, 1)));
    let clock = fakes::clock::FakeClock::new();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, clock.now()) else {
        panic!("Enter closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    // The session closes as today...
    let lines = commands(lines);
    assert_closes(&closes(lines.clone()), &["s_aaaaaaaaaaaaaaaa"]);
    // ...and the counted keepers go out as one hub command, never as
    // session lines.
    let stops = keeper_stops(lines);
    assert_eq!(stops.len(), 1);
    assert_eq!(stops[0]["args"], json!({"keepers": ["s_cccccccccccccccc"]}));
    assert_eq!(app.close_all_question(), None);
}

#[test]
fn enter_with_only_keepers_sends_only_their_stop() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    assert!(app.on_line(keepers(&["s_cccccccccccccccc"])).is_empty());
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    let clock = fakes::clock::FakeClock::new();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, clock.now()) else {
        panic!("Enter stops the keepers");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let lines = commands(lines);
    assert!(closes(lines.clone()).is_empty());
    let stops = keeper_stops(lines);
    assert_eq!(stops.len(), 1);
    assert_eq!(stops[0]["args"], json!({"keepers": ["s_cccccccccccccccc"]}));
    assert_eq!(app.close_all_question(), None);
}

#[test]
fn enter_with_no_keepers_ever_folded_sends_closes_alone() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    // The hub never named a keeper: the unknown set reads empty, so
    // the hub gets no `stop_keepers` line at all.
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    assert_eq!(app.close_all_question(), Some((1, 1, 0, 0)));
    let clock = fakes::clock::FakeClock::new();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, clock.now()) else {
        panic!("Enter closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let lines = commands(lines);
    assert_closes(&closes(lines.clone()), &["s_aaaaaaaaaaaaaaaa"]);
    assert!(keeper_stops(lines).is_empty());
    assert_eq!(app.close_all_question(), None);
}

#[test]
fn a_malformed_keepers_line_keeps_the_current_set() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    assert!(app.on_line(keepers(&["s_cccccccccccccccc"])).is_empty());
    // Not an id: the fold keeps the counted set, never clears it, so
    // Enter still names the counted keeper, never the malformed one.
    assert!(app.on_line(keepers(&["nope"])).is_empty());
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    assert_eq!(app.close_all_question(), Some((0, 0, 0, 1)));
    let clock = fakes::clock::FakeClock::new();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, clock.now()) else {
        panic!("Enter stops the keepers");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let stops = keeper_stops(commands(lines));
    assert_eq!(stops.len(), 1);
    assert_eq!(stops[0]["args"], json!({"keepers": ["s_cccccccccccccccc"]}));
}

#[test]
fn a_rejected_keeper_stop_keeps_the_sessions_and_names_the_refusal() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert!(app.on_line(keepers(&["s_cccccccccccccccc"])).is_empty());
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    let clock = fakes::clock::FakeClock::new();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, clock.now()) else {
        panic!("Enter closes all");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let stops = keeper_stops(commands(lines));
    assert_eq!(stops.len(), 1);
    let id = stops[0]["id"].as_str().unwrap().to_owned();
    // The hub refuses the keeper stop: the sessions stay open with
    // the terminal, and the refusal names its sessions and keepers.
    let message = "Keeper s_cccccccccccccccc is still running.";
    assert!(app.on_line(rejected(&id, "io_failed", message)).is_empty());
    assert_eq!(app.notice(), Some(message));
    assert!(!app.quit_open());
    assert!(app.session().is_none());
}

#[test]
fn close_all_with_the_link_down_and_a_keeper_opens_nothing() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert!(app.on_line(keepers(&["s_cccccccccccccccc"])).is_empty());
    app.disconnected();
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    assert!(!app.quit_open());
    assert_eq!(app.close_all_question(), None);
    assert_eq!(app.draft(), "/close all");
}

#[test]
fn a_failed_quit_close_all_settles_closes_by_their_carried_ids() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(ctrl_c(&mut app), Effect::None);
    let clock = fakes::clock::FakeClock::new();
    let Effect::ExitTracked(sents) = app.on_key(Key::Char('c'), clock.now()) else {
        panic!("`c` closes all");
    };
    assert!(!sents.is_empty());
    assert!(!app.home.questions.closing.is_empty());
    // Tamper with every close's JSON id: the failure must settle by
    // the carried ids, never by parsing the tampered lines.
    let tampered: Vec<crate::app::Sent> = sents
        .into_iter()
        .map(|sent| {
            let line = sent.line.replacen(&sent.id.0, "c_tampered", 1);
            assert_ne!(line, sent.line);
            crate::app::Sent { id: sent.id, line }
        })
        .collect();
    app.write_failed_tracked(&tampered);
    assert!(app.home.questions.closing.is_empty());
    assert!(app.outbox.pending.is_empty());
    assert!(app.outbox.waiting("c_tampered").is_none());
}

#[test]
fn delete_on_a_focused_unreadable_exited_row_asks_nothing() {
    let mut app = unreadable_exited_row();
    assert_eq!(app.on_edit(crate::keys::Edit::Delete), Effect::None);
    assert!(app.home.questions.prompt().is_none());
}

#[test]
fn shift_backspace_on_a_focused_unreadable_exited_row_asks_nothing() {
    let mut app = unreadable_exited_row();
    let stroke =
        crate::stroke::Stroke::parse("shift+backspace").unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        app.on_press(stroke, fakes::clock::FakeClock::new().now()),
        Effect::None
    );
    assert!(app.home.questions.prompt().is_none());
}

/// An exited row whose status cannot be read, focused for Delete routing.
fn unreadable_exited_row() -> App {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    let mut status = live("s_aaaaaaaaaaaaaaaa", json!({"state": "idle"}), 0, 0, 0);
    if let Line::Session(envelope) = &mut status {
        envelope.schema_version = contract::SCHEMA_VERSION + 1;
    }
    app.on_line(status);
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    let key = app
        .home
        .sessions
        .all()
        .iter()
        .find(|row| row.id.0 == "s_aaaaaaaaaaaaaaaa")
        .map(|row| row.key)
        .expect("unreadable exited row");
    app.focus = Some(crate::mouse::TargetId::Home(crate::home::Spot::Entry(key)));
    app
}

/// Opens the stop question for the live row of `session`.
fn stop_question_for(app: &mut App, session: &str) {
    let key = app
        .home
        .sessions
        .live()
        .iter()
        .find(|row| row.id.0 == session)
        .map(|row| row.key)
        .unwrap_or_else(|| panic!("{session} is live"));
    assert_eq!(app.ask_stop(key), Effect::None);
    assert!(app.stop_question().is_some(), "the stop question is open");
}

#[test]
fn session_left_exited_closes_the_stop_question_for_the_attached_session() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    stop_question_for(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    assert_eq!(
        app.stop_question(),
        None,
        "the stopped view shows uncovered"
    );
    assert!(!app.quit_open());
}

#[test]
fn session_left_exited_keeps_the_stop_question_for_a_session_not_attached() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    stop_question_for(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    assert!(
        app.stop_question().is_some(),
        "Enter closes it, sending nothing"
    );
}

#[test]
fn session_left_for_another_session_keeps_the_stop_question() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    stop_question_for(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.on_line(left("s_bbbbbbbbbbbbbbbb", "exited"));
    assert!(
        app.stop_question().is_some(),
        "another session's exit keeps it"
    );
}

#[test]
fn session_left_keeps_an_open_close_all_question() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    working(&mut app, "s_aaaaaaaaaaaaaaaa");
    working(&mut app, "s_bbbbbbbbbbbbbbbb");
    app.attach(SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    assert_eq!(slash(&mut app, "/close all"), Effect::None);
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    assert_eq!(
        app.close_all_question(),
        Some((2, 2, 0, 0)),
        "the close-all question never live-updates"
    );
}
