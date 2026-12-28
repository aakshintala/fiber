//! Tests for `/delete` on the session on screen: the discovery dry
//! run, the immutable question, cancellation, and the confirmed
//! stop/delete correlation (`docs/tui.md`, "Slash commands").

use super::super::super::{App, Effect};
use super::State;
use crate::app::testkit::{hello, home_with, sent};
use crate::home::{Launch, Spot};
use crate::keys::{Button, Edit, Key, Mouse, MouseKind};
use crate::link::Line;
use crate::mouse::{Pointer, TargetId};
use contract::SessionId;
use contract::clock::Clock;
use contract::{HubEventKind, events::EventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::{Value, json};
use std::path::PathBuf;

const A: &str = "s_aaaaaaaaaaaaaaaa";
const B: &str = "s_bbbbbbbbbbbbbbbb";
const C: &str = "s_cccccccccccccccc";
const D: &str = "s_dddddddddddddddd";

fn launch() -> Launch {
    {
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
        test_value.hover = true;
        test_value.version = "0.0.1".to_owned();
        test_value.model = Some("test/model".to_owned());
        test_value.thinking = None;
        test_value.logo_glyph = "⌇".to_owned();
        test_value.keys = crate::KeysSetup::default();
        test_value.rail_share = 15.0;
        test_value.panel_share = 21.0;
        test_value.panel_cards = Vec::new();
        test_value
    }
}

/// Folds `hub_hello`: the feed and recent lines go out, both waiting
/// for their answers.
fn linked(app: &mut App) {
    let _lines: Vec<String> = app.on_line(hello());
}

/// A live `session_status` for `session` named `name`.
fn live(session: &str, name: &str) -> Line {
    live_since(session, name, 0)
}

/// A live `session_status` at an explicit watermark.
fn live_since(session: &str, name: &str, since: u64) -> Line {
    Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::SessionStatus,
            SessionId(session.to_owned()),
            0,
            None,
            None,
            None,
            json!({
                "name": name,
                "workspace": "/w",
                "project": "-w",
                "state": "idle",
                "started": 0, "calls": 0, "since": since,
                "spend": {"tokens": {"input": 1, "cache_read": 0,
                    "cache_write": {}, "output": 2},
                    "cost": 0.0, "subscription_cost": 0.0},
                "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
            })
            .as_object()
            .cloned()
            .unwrap_or_default(),
        )
    })
}

/// A live status reporting active output.
fn working(session: &str, name: &str) -> Line {
    let mut status = live(session, name);
    if let Line::Session(envelope) = &mut status {
        envelope
            .payload
            .insert("state".to_owned(), Value::String("streaming".to_owned()));
    }
    status
}

/// Adds an exited row only to `recent`, not to the live feed.
fn recent_only(app: &mut App, session: &str, name: &str) {
    let Line::Session(envelope) = live(session, name) else {
        panic!("status envelope");
    };
    let mut row = crate::home::from_status(&envelope);
    row.left = Some(crate::home::Left::Exited);
    app.home.sessions.recent(vec![row], true);
}

/// A hub `session_left` for `session`, ending `how`.
fn left(session: &str, how: &str) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::SessionLeft,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: json!({"session_id": session, "how": how})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    })
}

/// A hub `command_accepted` for `id` with `result`.
fn accepted(id: &str, result: Value) -> Line {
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

/// A hub `command_rejected` for `id` with `code` and `message`.
fn rejected(id: &str, code: &str, message: &str) -> Line {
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

/// A delete refusal carrying its ordered busy ids.
fn rejected_with_held(id: &str, message: &str, held: &[&str]) -> Line {
    rejected_with_held_value(id, message, json!(held))
}

/// A delete refusal carrying an arbitrary structured `held` value.
fn rejected_with_held_value(id: &str, message: &str, held: Value) -> Line {
    let mut payload = json!({
        "command_id": id,
        "code": "session_held",
        "message": message
    })
    .as_object()
    .cloned()
    .unwrap_or_default();
    payload.insert("held".to_owned(), held);
    Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload,
    })
}

/// Types `text` and presses Enter, returning the effect.
fn slash(app: &mut App, text: &str) -> Effect {
    let now = fakes::clock::FakeClock::new().now();
    for ch in text.chars() {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    app.on_key(Key::Enter, now)
}

/// A linked home attached to `A`, with a live row naming it.
fn attached() -> App {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(A, "old work"));
    app.attach(SessionId(A.to_owned()));
    app
}

/// The dry-run command id `slash` sent, after pinning its shape.
fn discovery(app: &mut App) -> String {
    let lines = sent(slash(app, "/delete"));
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["command"], "delete");
    assert_eq!(
        lines[0]["args"],
        json!({"session": A, "cascade": true, "dry_run": true})
    );
    assert_eq!(app.draft(), "");
    lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("discovery id"))
        .to_owned()
}

/// Answers the discovery with the accepted `sessions` and `held`, and
/// returns what folding it sent.
fn answer_discovery(app: &mut App, command: &str, sessions: &[&str], held: &[&str]) -> Vec<String> {
    app.on_line(accepted(
        command,
        json!({"sessions": sessions, "held": held}),
    ))
}

/// The command's stored question, while one shows.
fn question(app: &App) -> String {
    let State::Asked { question, .. } = &app.home.questions.delete_command.state else {
        panic!("no open command question");
    };
    question.clone()
}

/// Whether the command's delete question draws.
fn open(app: &App) -> bool {
    app.home_question_open()
}

/// The frame at 80x24, with the targets it drew.
fn drawn(app: &App) -> (String, Vec<crate::mouse::Target>) {
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    let targets = crate::view::render(app, area, &mut buf, None);
    (crate::view::text(&buf), targets)
}

/// The frame's text at 80x24.
fn frame(app: &App) -> String {
    drawn(app).0
}

/// The `close` lines among the outgoing commands.
fn closes(lines: &[Value]) -> Vec<Value> {
    lines
        .iter()
        .filter(|line| line["command"] == "close")
        .cloned()
        .collect()
}

/// The `delete` lines among the outgoing commands.
fn deletes(lines: &[Value]) -> Vec<Value> {
    lines
        .iter()
        .filter(|line| line["command"] == "delete")
        .cloned()
        .collect()
}

/// Confirms the open question, returning the raw lines going out.
fn confirm(app: &mut App) -> Vec<String> {
    let now = fakes::clock::FakeClock::new().now();
    match app.on_key(Key::Enter, now) {
        Effect::Send(lines) => lines,
        Effect::SendTracked(sents) => sents.into_iter().map(|sent| sent.line).collect(),
        Effect::None
        | Effect::Quit
        | Effect::ListFiles
        | Effect::ReadImage(_)
        | Effect::Feedback { .. }
        | Effect::FindPause { .. }
        | Effect::Search { .. }
        | Effect::Editor { .. }
        | Effect::ExitTracked(_)
        | Effect::Copy(_)
        | Effect::OpenLink(_)
        | Effect::OpenFile(_) => panic!("Enter confirms"),
    }
}

/// The dry-run command from deleting a Home row, after checking its shape.
fn row_discovery(app: &mut App, session: &str) -> String {
    let key = app
        .home
        .sessions
        .row(&SessionId(session.to_owned()))
        .unwrap_or_else(|| panic!("the row for {session}"))
        .key;
    app.focus = Some(TargetId::Home(Spot::Entry(key)));
    let lines = sent(app.on_edit(Edit::Delete));
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["command"], "delete");
    assert_eq!(
        lines[0]["args"],
        json!({"session": session, "cascade": true, "dry_run": true})
    );
    lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("row discovery id"))
        .to_owned()
}

/// Answers the discovery for `sessions` held by `held`, and confirms.
fn asked(app: &mut App, sessions: &[&str], held: &[&str]) -> Vec<String> {
    let command = discovery(app);
    assert!(answer_discovery(app, &command, sessions, held).is_empty());
    assert!(open(app));
    confirm(app)
}

#[test]
fn delete_sends_only_the_cascading_dry_run() {
    let mut app = attached();
    let command = discovery(&mut app);
    // Nothing draws until the hub answers: the conversation stays.
    assert!(!open(&app));
    assert!(!frame(&app).contains("Delete old work"));
    let _ = command;
}

#[test]
fn delete_with_no_session_says_so_and_clears_the_draft() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    assert_eq!(slash(&mut app, "/delete"), Effect::None);
    assert_eq!(app.notice(), Some("No session on screen."));
    assert_eq!(app.draft(), "");
}

#[test]
fn delete_with_the_link_down_shows_nothing_deleted_and_keeps_the_draft() {
    let mut app = attached();
    app.disconnected();
    assert_eq!(slash(&mut app, "/delete"), Effect::None);
    assert_eq!(app.draft(), "/delete");
    assert_eq!(
        app.notice(),
        Some("Not deleted: the hub link is down. Nothing was deleted.")
    );
    let shown = frame(&app);
    let notice_rows = shown
        .lines()
        .filter(|line| line.contains("connection_failed") || line.contains("Not deleted"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        shown.contains("Not deleted: the hub link is down"),
        "notice rows:\n{notice_rows}"
    );
}

#[test]
fn offline_repeat_during_lost_discovery_reports_link_down_and_keeps_the_first_state() {
    let mut app = attached();
    let _first = discovery(&mut app);
    app.disconnected();
    assert_eq!(slash(&mut app, "/delete"), Effect::None);
    assert_eq!(app.draft(), "/delete");
    assert_eq!(
        app.notice(),
        Some("Not deleted: the hub link is down. Nothing was deleted.")
    );
    assert!(!open(&app), "disconnect closes the pending preview");
}

#[test]
fn accepted_discovery_opens_the_question_naming_every_cascade_id() {
    let mut app = attached();
    let command = discovery(&mut app);
    assert!(
        answer_discovery(&mut app, &command, &[A, B, C], &[A]).is_empty(),
        "the answer sends nothing"
    );
    assert!(open(&app));
    // The target keeps its row title; cascade ids appear without rows.
    assert_eq!(
        question(&app),
        format!(
            "Delete old work ({A}) and 2 sessions that continue it: {B}, {C}? \
             They will be stopped and permanently deleted. It cannot be undone · Enter delete all · Esc keep"
        )
    );
    let shown = frame(&app);
    for id in [A, B, C] {
        assert!(shown.contains(id), "every candidate draws");
    }
    assert!(shown.contains("permanently deleted"), "{shown}");
    assert!(shown.contains("It cannot be undone."), "{shown}");
    insta::assert_snapshot!("cascade", frame(&app));
}

const UNFINISHED: &str = "Keep this unfinished message";

/// Home with `UNFINISHED` typed into the box while the first `recent`
/// reply is still due, then answered with one exited row, A, focused.
fn home_with_unfinished_draft_and_first_row() -> App {
    let mut setup = launch();
    setup.open_at = crate::OpenAt::List;
    let mut app = home_with(80, 24, setup);
    let lines: Vec<Value> = app
        .on_line(hello())
        .iter()
        .map(|line| serde_json::from_str(line).expect("hub command"))
        .collect();
    let recent = lines
        .iter()
        .find(|line| line["command"] == "recent")
        .and_then(|line| line["id"].as_str())
        .expect("initial recent command");
    let now = fakes::clock::FakeClock::new().now();
    for ch in UNFINISHED.chars() {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    app.on_line(accepted(
        recent,
        json!({"sessions": [{
            "session_id": A, "ts": 0, "project": "-w",
            "workspace": "/w", "name": "old work", "how": "exited"
        }], "total": 1}),
    ));
    let (_, targets) = drawn(&app);
    app.drawn(&targets);
    assert_eq!(app.draft(), UNFINISHED, "the recent reply keeps the draft");
    app
}

#[test]
fn home_row_delete_cancel_preserves_draft_after_first_recent_reply() {
    let mut app = home_with_unfinished_draft_and_first_row();
    let now = fakes::clock::FakeClock::new().now();
    let draft = UNFINISHED;
    let lines = sent(app.on_edit(Edit::Delete));
    let draft_after_delete = app.draft().to_owned();
    let command = lines
        .iter()
        .find(|line| line["command"] == "delete")
        .and_then(|line| line["id"].as_str())
        .expect("Delete on the initially focused row sends a preview");
    assert!(answer_discovery(&mut app, command, &[A], &[]).is_empty());
    assert!(open(&app));
    let draft_after_preview = app.draft().to_owned();
    assert_eq!(app.on_key(Key::Esc, now), Effect::None);
    assert!(!open(&app));
    let draft_after_cancel = app.draft();
    assert_eq!(
        (
            draft_after_delete.as_str(),
            draft_after_preview.as_str(),
            draft_after_cancel.as_str(),
        ),
        (draft, draft, draft),
        "row deletion keeps the draft at Delete, preview, and cancellation"
    );
}

#[test]
fn home_row_delete_confirm_preserves_draft() {
    let mut app = home_with_unfinished_draft_and_first_row();
    let command = row_discovery(&mut app, A);
    assert!(answer_discovery(&mut app, &command, &[A], &[]).is_empty());
    assert!(open(&app));
    let raw = confirm(&mut app);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).expect("hub command"))
        .collect();
    assert_eq!(deletes(&lines).len(), 1, "the confirmed delete goes out");
    assert_eq!(
        app.draft(),
        UNFINISHED,
        "the confirmed row delete keeps the draft"
    );
}

#[test]
fn home_row_delete_ignores_a_second_enter_while_waiting() {
    let mut app = home_with_unfinished_draft_and_first_row();
    let command = row_discovery(&mut app, A);
    assert!(answer_discovery(&mut app, &command, &[A], &[]).is_empty());
    let first = confirm(&mut app);
    assert_eq!(first.len(), 1);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(app.draft(), UNFINISHED);
    app.on_line(accepted(
        serde_json::from_str::<Value>(&first[0]).unwrap()["id"]
            .as_str()
            .unwrap(),
        json!({}),
    ));
    assert!(app.notice().is_none());
    assert!(app.home.sessions.row(&SessionId(A.to_owned())).is_none());
}

#[test]
fn slash_delete_clears_its_own_command_from_the_box() {
    let mut app = attached();
    let _command = discovery(&mut app);
    assert_eq!(app.draft(), "", "/delete clears its command once it starts");
}

#[test]
fn home_row_delete_previews_and_names_every_validated_id() {
    let mut app = attached();
    app.on_line(live(B, "live child"));
    app.on_line(live(D, "live grandchild"));
    app.on_line(left(A, "exited"));
    app.go_home();

    let command = row_discovery(&mut app, A);
    assert!(!open(&app), "the row waits for its real dry-run answer");
    let names = json!({B: "live child", C: "old exit", D: "live grandchild"});
    let result = json!({"sessions": [A, B, C, D], "held": [B, D], "names": names});
    assert!(app.on_line(accepted(&command, result)).is_empty());
    assert!(open(&app));
    assert_eq!(
        question(&app),
        format!(
            "Delete old work ({A}) and 3 sessions that continue it: live child ({B}), old exit ({C}), live grandchild ({D})? \
             It cannot be undone · Enter delete all · Esc keep"
        )
    );
    let shown = frame(&app);
    for id in [A, B, C, D] {
        assert!(shown.contains(id), "the question names the dry-run id {id}");
    }
}

#[test]
fn home_row_confirmation_deletes_exact_preview_set() {
    let mut app = attached();
    app.on_line(live(B, "live child"));
    recent_only(&mut app, C, "exited child");
    app.on_line(live(D, "live grandchild"));
    app.on_line(left(A, "exited"));
    app.go_home();

    let command = row_discovery(&mut app, A);
    assert!(answer_discovery(&mut app, &command, &[A, B, C, D], &[B, D]).is_empty());
    assert!(open(&app));
    let raw = confirm(&mut app);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert!(
        closes(&lines).is_empty(),
        "a row delete never stops sessions"
    );
    let deletion = deletes(&lines);
    assert_eq!(deletion.len(), 1, "the confirmed set deletes at once");
    assert_eq!(
        deletion[0]["args"],
        json!({"session": A, "cascade": true, "expect": [A, B, C, D]})
    );

    let id = deletion[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"));
    let _refresh = fold_lines(&mut app, accepted(id, json!({})));
    for session in [A, B, C, D] {
        assert!(
            app.home
                .sessions
                .row(&SessionId(session.to_owned()))
                .is_none(),
            "accepted cascade removes {session} from Home"
        );
    }
}

#[test]
fn home_row_delete_with_a_live_child_is_refused_without_stopping_it() {
    let mut app = attached();
    app.on_line(live(B, "live child"));
    app.on_line(left(A, "exited"));
    app.go_home();

    let command = row_discovery(&mut app, A);
    assert!(answer_discovery(&mut app, &command, &[A, B], &[B]).is_empty());
    let raw = confirm(&mut app);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert!(closes(&lines).is_empty(), "the row delete sends no close");
    let deletion = deletes(&lines);
    assert_eq!(deletion.len(), 1);
    assert_eq!(
        deletion[0]["args"],
        json!({"session": A, "cascade": true, "expect": [A, B]})
    );

    let message = "Session `s_bbbbbbbbbbbbbbbb` is held by another process.";
    let id = deletion[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"));
    assert!(
        app.on_line(rejected_with_held(id, message, &[B]))
            .is_empty()
    );
    assert_eq!(
        app.home
            .sessions
            .row(&SessionId(A.to_owned()))
            .and_then(|row| row.note.as_deref()),
        Some(message)
    );
    assert_eq!(app.notice(), Some(message));
    assert!(!open(&app));
    assert!(app.home.sessions.row(&SessionId(A.to_owned())).is_some());
    assert!(app.home.sessions.row(&SessionId(B.to_owned())).is_some());
}

#[test]
fn row_delete_refusal_keeps_another_session_on_screen() {
    let mut app = attached();
    app.on_line(live(B, "other work"));
    app.on_line(left(A, "exited"));
    app.go_home();

    let command = row_discovery(&mut app, A);
    assert!(answer_discovery(&mut app, &command, &[A], &[]).is_empty());
    let raw = confirm(&mut app);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let deletion = deletes(&lines);
    assert_eq!(deletion.len(), 1);
    let id = deletion[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"));

    app.attach(SessionId(B.to_owned()));
    let message = "Session `s_aaaaaaaaaaaaaaaa` is held by another process.";
    assert!(
        app.on_line(rejected(id, "session_held", message))
            .is_empty()
    );
    assert_eq!(app.session(), Some(&SessionId(B.to_owned())));
    assert_eq!(app.notice(), Some(message));
    assert_eq!(
        app.home
            .sessions
            .row(&SessionId(A.to_owned()))
            .and_then(|row| row.note.as_deref()),
        Some(message)
    );
}

#[test]
fn childless_home_row_delete_asks_once() {
    let mut app = attached();
    app.on_line(left(A, "exited"));
    app.go_home();

    let command = row_discovery(&mut app, A);
    assert!(answer_discovery(&mut app, &command, &[A], &[]).is_empty());
    assert!(open(&app));
    assert_eq!(
        question(&app),
        format!("Delete old work ({A})? It cannot be undone · Enter delete · Esc keep")
    );
}

#[test]
fn esc_cancels_home_row_delete_without_deleting() {
    let mut app = attached();
    app.on_line(left(A, "exited"));
    app.go_home();

    let command = row_discovery(&mut app, A);
    assert!(answer_discovery(&mut app, &command, &[A], &[]).is_empty());
    assert!(open(&app));
    assert_eq!(
        app.on_key(Key::Esc, fakes::clock::FakeClock::new().now()),
        Effect::None
    );
    assert!(!open(&app));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Idle
    ));
    assert!(
        app.home.sessions.row(&SessionId(A.to_owned())).is_some(),
        "Esc keeps the exited Home row"
    );
}

#[test]
fn home_row_delete_refusal_says_nothing_was_deleted() {
    let mut app = attached();
    app.on_line(left(A, "exited"));
    app.go_home();
    let command = row_discovery(&mut app, A);
    let outgoing = app.on_line(rejected(
        &command,
        "session_held",
        "Session `s_aaaaaaaaaaaaaaaa` is held by another process.",
    ));
    assert!(outgoing.is_empty(), "a refusal sends no delete");
    assert!(!open(&app));
    let notice = app.notice().unwrap_or_else(|| panic!("a notice"));
    assert!(notice.contains("Nothing was deleted"), "{notice}");
    let shown = frame(&app);
    assert!(shown.contains("Nothing was deleted"), "{shown}");
}

#[test]
fn home_row_preview_refusal_puts_the_hub_message_on_the_row() {
    let mut app = attached();
    app.on_line(left(A, "exited"));
    app.go_home();
    let command = row_discovery(&mut app, A);
    let message = "Session `s_aaaaaaaaaaaaaaaa` was not found.";

    let outgoing = app.on_line(rejected(&command, "session_not_found", message));

    assert!(outgoing.is_empty(), "a refusal sends no delete");
    assert!(!open(&app));
    assert_eq!(
        app.home
            .sessions
            .row(&SessionId(A.to_owned()))
            .and_then(|row| row.note.as_deref()),
        Some(message)
    );
    let notice = app.notice().unwrap_or_else(|| panic!("a notice"));
    assert!(notice.contains(message), "{notice}");
}

#[test]
fn home_row_preview_answered_after_leaving_home_asks_nothing() {
    let mut app = attached();
    app.on_line(live(B, "other work"));
    app.on_line(left(A, "exited"));
    app.go_home();
    let command = row_discovery(&mut app, A);

    app.attach(SessionId(B.to_owned()));
    let outgoing = answer_discovery(&mut app, &command, &[A], &[]);

    assert!(outgoing.is_empty(), "no delete without a question");
    assert!(!open(&app));
    assert_eq!(app.session(), Some(&SessionId(B.to_owned())));
    let notice = app.notice().unwrap_or_else(|| panic!("a notice"));
    assert!(notice.contains("Nothing was deleted"), "{notice}");
}

#[test]
fn target_only_set_asks_the_single_form() {
    let mut app = attached();
    let command = discovery(&mut app);
    assert!(answer_discovery(&mut app, &command, &[A], &[]).is_empty());
    assert!(open(&app));
    assert_eq!(
        question(&app),
        format!(
            "Delete old work ({A})? It will be stopped and permanently deleted. \
             It cannot be undone · Enter delete · Esc keep"
        )
    );
    insta::assert_snapshot!("single", frame(&app));
}

#[test]
fn long_cascade_keeps_the_permanence_warning_on_the_first_frame() {
    let mut app = attached();
    let command = discovery(&mut app);
    let ids: Vec<String> = (0..20u8).map(|n| format!("s_{n:016x}")).collect();
    let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let mut sessions = vec![A];
    sessions.extend(refs.iter().take(20).copied());
    assert!(answer_discovery(&mut app, &command, &sessions, &[A]).is_empty());
    assert!(open(&app));
    // Twenty cascade ids wrap past the frame: the warning still shows
    // before any key, outside the scrolled list.
    let shown = frame(&app);
    assert!(shown.contains("It cannot be undone."), "{shown}");
    insta::assert_snapshot!("clipped", frame(&app));
}

#[test]
fn held_sessions_follow_the_original_preview_order() {
    let target = SessionId(A.to_owned());
    let result = json!({"sessions": [A, B], "held": [A, B]});
    let (sessions, held) = super::validated_sets(&result, &target).unwrap();
    assert_eq!(
        sessions,
        vec![SessionId(A.to_owned()), SessionId(B.to_owned())]
    );
    assert_eq!(held, vec![SessionId(A.to_owned()), SessionId(B.to_owned())]);
}

/// A `held` array in a different relative order than `sessions` is not
/// the preview the hub checked: it is malformed like any other invalid
/// answer, and opens no question.
#[test]
fn held_out_of_preview_order_is_rejected() {
    for held in [json!([B, A]), json!([C, A, B]), json!([C, B, A])] {
        let target = SessionId(A.to_owned());
        let result = json!({"sessions": [A, B, C], "held": held});
        assert!(
            super::validated_sets(&result, &target).is_none(),
            "out-of-order held is malformed: {held}"
        );
    }
    let mut app = attached();
    app.on_line(live(B, "forked"));
    let command = discovery(&mut app);
    assert!(
        app.on_line(accepted(
            &command,
            json!({"sessions": [A, B], "held": [B, A]})
        ))
        .is_empty()
    );
    assert_eq!(
        app.notice(),
        Some("Not deleted: the hub's preview was invalid. Nothing was deleted.")
    );
    assert!(!open(&app));
    assert!(!frame(&app).contains("Delete "));
}

#[test]
fn malformed_answers_show_a_notice_and_open_no_question() {
    for (sessions, held) in [
        (vec![A, A], vec![]),
        (vec![B], vec![]),
        (vec![], vec![]),
        (vec![A], vec![B]),
        (vec![A], vec![A, A]),
        (vec![A, "bogus"], vec![]),
        (vec![A, "s_123"], vec![]),
        (vec![A, "s_gggggggggggggggg"], vec![]),
        (vec![A], vec!["bogus"]),
    ] {
        let mut app = attached();
        let command = discovery(&mut app);
        let result = json!({"sessions": sessions, "held": held});
        assert!(app.on_line(accepted(&command, result)).is_empty());
        let notice = app.notice().unwrap_or_else(|| panic!("a notice"));
        assert_eq!(
            notice,
            "Not deleted: the hub's preview was invalid. Nothing was deleted."
        );
        assert!(!open(&app));
        assert!(!frame(&app).contains("Delete "));
    }
    // A missing `held` array is malformed the same way.
    let mut app = attached();
    let command = discovery(&mut app);
    assert!(
        app.on_line(accepted(&command, json!({"sessions": [A]})))
            .is_empty()
    );
    assert!(
        app.notice()
            .is_some_and(|notice| notice.contains("Nothing was deleted"))
    );
    assert!(!open(&app));
}

#[test]
fn rejected_discovery_shows_the_refusal_not_a_question() {
    let mut app = attached();
    let command = discovery(&mut app);
    assert!(
        app.on_line(rejected(
            &command,
            "session_held",
            "Session `s_aaaaaaaaaaaaaaaa` is held by another process."
        ))
        .is_empty()
    );
    assert_eq!(
        app.notice(),
        Some("Nothing was deleted: Session `s_aaaaaaaaaaaaaaaa` is held by another process.")
    );
    assert!(!open(&app));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Idle
    ));
}

#[test]
fn esc_cancels_and_keeps_the_attached_session() {
    let mut app = attached();
    let command = discovery(&mut app);
    assert!(answer_discovery(&mut app, &command, &[A, B], &[A]).is_empty());
    assert!(open(&app));
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Esc, now), Effect::None);
    assert!(!open(&app));
    // The same session stays attached: no close, delete or subscribe.
    assert_eq!(app.session(), Some(&SessionId(A.to_owned())));
    assert!(!frame(&app).contains("Delete old work"));
    // The command was consumed: the box takes new text.
    for ch in "/pwd".chars() {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    assert_eq!(app.draft(), "/pwd");
}

#[test]
fn the_cross_cancels_through_esc() {
    let mut app = attached();
    let command = discovery(&mut app);
    assert!(answer_discovery(&mut app, &command, &[A], &[]).is_empty());
    assert!(open(&app));
    let (_, targets) = drawn(&app);
    assert!(
        targets
            .iter()
            .any(|target| target.id == TargetId::Home(Spot::Keep)),
        "the ✕ draws"
    );
    assert_eq!(app.on_click(TargetId::Home(Spot::Keep)), Effect::None);
    assert!(!open(&app));
    assert_eq!(app.session(), Some(&SessionId(A.to_owned())));
}

#[test]
fn a_press_outside_cancels_through_esc() {
    let mut app = attached();
    let command = discovery(&mut app);
    assert!(answer_discovery(&mut app, &command, &[A], &[]).is_empty());
    assert!(open(&app));
    let (before, targets) = drawn(&app);
    assert!(before.contains("Delete old work"));
    let slab = crate::view::frame_of(&app, crate::app::Surface::DeleteQuestion);
    assert!(!slab.is_empty(), "the question draws its frame");
    assert!(!slab.contains(ratatui::layout::Position::new(0, 0)));
    let press = Mouse {
        kind: MouseKind::Press(Button::Left),
        col: 0,
        row: 0,
    };
    let mut pointer = Pointer::default();
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(
        app.on_mouse(&press, &targets, &mut pointer, true, now),
        Effect::None
    );
    assert!(!open(&app));
    assert_eq!(app.session(), Some(&SessionId(A.to_owned())));
}

#[test]
fn a_late_discovery_reply_after_cancel_opens_nothing() {
    let mut app = attached();
    let command = discovery(&mut app);
    assert!(answer_discovery(&mut app, &command, &[A], &[]).is_empty());
    assert!(open(&app));
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Esc, now), Effect::None);
    assert!(!open(&app));
    // The hub's late duplicate answers nothing new: no revived question,
    // no notice, nothing sent.
    assert!(
        app.on_line(accepted(&command, json!({"sessions": [A], "held": []})))
            .is_empty()
    );
    assert!(!open(&app));
    assert!(app.notice().is_none());
    assert!(!frame(&app).contains("Delete "));
}

#[test]
fn a_repeat_during_discovery_keeps_the_first_command() {
    let mut app = attached();
    let first = discovery(&mut app);
    for ch in "/delete".chars() {
        assert_eq!(
            app.on_key(Key::Char(ch), fakes::clock::FakeClock::new().now()),
            Effect::None
        );
    }
    let second = sent(app.on_key(Key::Enter, fakes::clock::FakeClock::new().now()));
    assert!(second.is_empty(), "no second dry run is sent");
    assert_eq!(app.draft(), "/delete");
    assert_eq!(app.notice(), Some("`/delete` is already in progress."));
    assert!(answer_discovery(&mut app, &first, &[A, B], &[A]).is_empty());
    assert!(open(&app), "the first discovery still opens its question");
    assert!(question(&app).contains(B));
}

#[test]
fn confirm_stops_every_held_id_with_now_and_nothing_else() {
    let mut app = attached();
    app.on_line(live(B, "forked"));
    app.on_line(live(D, "elsewhere"));
    let raw = asked(&mut app, &[A, B], &[A, B]);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    // One `close` with `now` per held id, and a summary subscribe where
    // this connection held nothing.
    let died = closes(&lines);
    assert_eq!(died.len(), 2);
    for (line, id) in died.iter().zip([A, B]) {
        assert_eq!(line["command"], "close");
        assert_eq!(line["args"], json!({"now": true}));
        assert_eq!(line["session_id"], id);
    }
    let mut subscribed: Vec<&str> = lines
        .iter()
        .filter(|line| line["command"] == "subscribe")
        .filter_map(|line| line["session_id"].as_str())
        .collect();
    subscribed.sort();
    assert_eq!(subscribed, [A, B]);
    // No delete goes out before every held id reports its exit.
    assert!(deletes(&lines).is_empty());
    assert!(app.on_home(), "confirmation returns Home before the stops");
    // The unrelated live session is never stopped.
    assert!(
        lines.iter().all(|line| line["session_id"] != D),
        "{lines:?}"
    );
}

#[test]
fn a_repeat_while_stopping_leaves_the_first_sequence_intact() {
    let mut app = attached();
    let _raw = asked(&mut app, &[A], &[A]);
    app.draft.paste("/delete");
    assert_eq!(app.delete_on_screen(), Effect::None);
    assert_eq!(app.draft(), "/delete");
    assert_eq!(app.notice(), Some("`/delete` is already in progress."));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Stopping { .. }
    ));
    let lines = fold_lines(&mut app, left(A, "exited"));
    assert_eq!(deletes(&lines).len(), 1);
}

#[test]
fn no_feed_delegate_is_not_closed_and_does_not_gate_delete() {
    let mut app = attached();
    // B represents a live delegate that is absent from the session feed.
    let raw = asked(&mut app, &[A, B], &[A, B]);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let stopped = closes(&lines);
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0]["session_id"], A);
    assert!(deletes(&lines).is_empty());

    // A hypothetical delegate exit is not feed evidence and cannot gate
    // or trigger the exact-set delete.
    assert!(deletes(&fold_lines(&mut app, left(B, "exited"))).is_empty());
    let deletion = deletes(&fold_lines(&mut app, left(A, "exited")));
    assert_eq!(deletion.len(), 1);
    assert_eq!(
        deletion[0]["args"],
        json!({"session": A, "cascade": true, "expect": [A, B]})
    );
    assert!(deletes(&fold_lines(&mut app, left(A, "exited"))).is_empty());
}

#[test]
fn a_feed_row_already_left_at_confirmation_needs_no_close_or_wait() {
    let mut app = attached();
    app.on_line(live(B, "forked"));
    app.on_line(left(B, "exited"));
    let raw = asked(&mut app, &[A, B], &[A, B]);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let stopped = closes(&lines);
    assert_eq!(stopped.len(), 1, "the already-left feed row is not closed");
    assert_eq!(stopped[0]["session_id"], A);
    assert!(deletes(&lines).is_empty());

    let deletion = deletes(&fold_lines(&mut app, left(A, "exited")));
    assert_eq!(
        deletion.len(),
        1,
        "A's exit completes without waiting for B"
    );
    assert_eq!(
        deletion[0]["args"],
        json!({"session": A, "cascade": true, "expect": [A, B]})
    );
}

#[test]
fn recent_only_held_id_gets_no_close_or_wait() {
    let mut app = attached();
    recent_only(&mut app, B, "forked from recent");
    let raw = asked(&mut app, &[A, B], &[A, B]);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let stopped = closes(&lines);
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0]["session_id"], A);
    assert!(deletes(&lines).is_empty());
    let deletion = deletes(&fold_lines(&mut app, left(A, "exited")));
    assert_eq!(deletion.len(), 1);
    assert_eq!(
        deletion[0]["args"],
        json!({"session": A, "cascade": true, "expect": [A, B]})
    );
    assert!(deletes(&fold_lines(&mut app, left(B, "exited"))).is_empty());
}

#[test]
fn an_exit_after_discovery_and_before_confirm_needs_no_close() {
    let mut app = attached();
    app.on_line(live(B, "forked"));
    let command = discovery(&mut app);
    assert!(answer_discovery(&mut app, &command, &[A, B], &[A, B]).is_empty());
    assert!(fold_lines(&mut app, left(B, "exited")).is_empty());

    let raw = confirm(&mut app);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let stopped = closes(&lines);
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0]["session_id"], A);
    assert!(deletes(&lines).is_empty());
    let deletion = deletes(&fold_lines(&mut app, left(A, "exited")));
    assert_eq!(deletion.len(), 1);
    assert_eq!(
        deletion[0]["args"],
        json!({"session": A, "cascade": true, "expect": [A, B]})
    );
}

/// A `session_status` after the post-discovery exit resumes the feed
/// row, so confirmation no longer trusts the stale exit and closes the
/// session again before the exact-set delete.
#[test]
fn a_resume_after_the_fresh_exit_needs_a_close_again() {
    let mut app = attached();
    app.on_line(live(B, "forked"));
    let command = discovery(&mut app);
    assert!(answer_discovery(&mut app, &command, &[A, B], &[A, B]).is_empty());
    assert!(fold_lines(&mut app, left(B, "exited")).is_empty());
    // The fork resumes before the person confirms, with a newer status
    // timestamp that makes the marked exit stale.
    assert!(fold_lines(&mut app, live_since(B, "forked", 1)).is_empty());

    let raw = confirm(&mut app);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let stopped = closes(&lines);
    assert_eq!(stopped.len(), 2, "the resumed fork gets a close-now again");
    assert!(stopped.iter().any(|line| line["session_id"] == B));
    assert!(deletes(&lines).is_empty());
    let deletion = deletes(&fold_lines(&mut app, left(B, "exited")));
    assert!(deletion.is_empty(), "the parent is still live");
    let deletion = deletes(&fold_lines(&mut app, left(A, "exited")));
    assert_eq!(deletion.len(), 1);
    assert_eq!(
        deletion[0]["args"],
        json!({"session": A, "cascade": true, "expect": [A, B]})
    );
}

#[test]
fn unheld_ids_get_no_close() {
    let mut app = attached();
    app.on_line(live(B, "forked"));
    app.on_line(live(C, "gone"));
    app.on_line(left(C, "exited"));
    let raw = asked(&mut app, &[A, B, C], &[A]);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    // The live-but-unheld session and the exited one need no stop.
    let died = closes(&lines);
    assert_eq!(died.len(), 1);
    assert_eq!(died[0]["session_id"], A);
    assert_eq!(died[0]["args"], json!({"now": true}));
}

#[test]
fn held_empty_confirms_straight_to_the_exact_delete() {
    let mut app = attached();
    let raw = asked(&mut app, &[A], &[]);
    assert!(app.on_home(), "confirmation returns Home before deleting");
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert!(closes(&lines).is_empty(), "{lines:?}");
    let gone = deletes(&lines);
    assert_eq!(gone.len(), 1);
    assert_eq!(gone[0]["command"], "delete");
    assert_eq!(
        gone[0]["args"],
        json!({"session": A, "cascade": true, "expect": [A]})
    );
}

#[test]
fn finishing_stops_preserves_a_quit_prompt_opened_in_the_meantime() {
    let mut app = attached();
    let _lines: Vec<String> = app.on_line(working(A, "a"));
    let _raw = asked(&mut app, &[A], &[A]);
    assert_eq!(app.quit(), Effect::None);
    assert!(app.quit_open());

    let deletion = deletes(&fold_lines(&mut app, left(A, "exited")));
    assert_eq!(deletion.len(), 1);
    assert_eq!(
        deletion[0]["args"],
        json!({"session": A, "cascade": true, "expect": [A]})
    );
    assert!(
        app.quit_open(),
        "sending delete must not replace the quit prompt"
    );
}

#[test]
fn close_accepted_alone_never_deletes() {
    let mut app = attached();
    let raw = asked(&mut app, &[A], &[A]);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let close = closes(&lines).into_iter().next().expect("the close");
    let id = close["id"].as_str().unwrap_or_else(|| panic!("close id"));
    assert!(app.on_line(accepted(id, json!({}))).is_empty());
    // Only the feed's exit evidence permits the delete.
    assert!(!open(&app));
}

#[test]
fn session_left_before_the_close_answer_still_deletes_once() {
    let mut app = attached();
    let raw = asked(&mut app, &[A], &[A]);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let close = closes(&lines).into_iter().next().expect("the close");
    let close_id = close["id"].as_str().unwrap_or_else(|| panic!("close id"));
    // The exit lands first: the delete goes out with the confirmed set.
    let lines: Vec<Value> = app
        .on_line(left(A, "exited"))
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let gone = deletes(&lines);
    assert_eq!(gone.len(), 1);
    assert_eq!(
        gone[0]["args"],
        json!({"session": A, "cascade": true, "expect": [A]})
    );
    let delete = gone[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"));
    // The late close answer is no second delete.
    assert!(app.on_line(accepted(close_id, json!({}))).is_empty());
    let _ = delete;
}

#[test]
fn crashed_exit_counts_as_stopped_and_permits_the_exact_delete() {
    let mut app = attached();
    let _raw = asked(&mut app, &[A], &[A]);
    let lines: Vec<Value> = app
        .on_line(left(A, "crashed"))
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let deletion = deletes(&lines);
    assert_eq!(deletion.len(), 1);
    assert_eq!(
        deletion[0]["args"],
        json!({"session": A, "cascade": true, "expect": [A]})
    );
}

#[test]
fn stop_refused_deletes_nothing_and_names_the_session() {
    let mut app = attached();
    app.on_line(live(B, "forked"));
    let raw = asked(&mut app, &[A, B], &[A, B]);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let closes = closes(&lines);
    assert_eq!(closes.len(), 2);
    let refused = closes
        .iter()
        .find(|line| line["session_id"] == B)
        .unwrap_or_else(|| panic!("the fork's close"));
    let id = refused["id"].as_str().unwrap_or_else(|| panic!("close id"));
    assert!(
        app.on_line(rejected(
            id,
            "session_not_found",
            "Session `s_bbbbbbbbbbbbbbbb` does not exist."
        ))
        .is_empty()
    );
    let notice = app.notice().unwrap_or_else(|| panic!("a notice"));
    assert!(notice.contains(B), "{notice}");
    assert!(notice.contains("Nothing was deleted"), "{notice}");
    assert!(!open(&app));
    // The later exit of the other session deletes nothing either.
    let lines: Vec<Value> = app
        .on_line(left(A, "exited"))
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert!(deletes(&lines).is_empty());
}

/// The lines a fold sends, parsed, with only the command lines kept.
fn fold_lines(app: &mut App, line: Line) -> Vec<Value> {
    app.on_line(line)
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect()
}

#[test]
fn unanswered_close_is_uncertain_and_sends_no_delete() {
    for (sessions, held, names) in [
        (vec![A], vec![A], "old work"),
        (vec![A, B], vec![A, B], "old work and 1 more"),
    ] {
        let mut app = attached();
        if held.contains(&B) {
            app.on_line(live(B, "forked"));
        }
        let _raw = asked(&mut app, &sessions, &held);
        app.disconnected();
        let notice = app.notice().unwrap_or_else(|| panic!("a notice"));
        assert!(
            notice.contains(&format!(
                "Not deleted: the hub link dropped before {names} stopped. Nothing was deleted."
            )),
            "{notice}"
        );
        // The stops may or may not have landed: no delete follows.
        assert!(deletes(&fold_lines(&mut app, left(A, "exited"))).is_empty());
    }
}

#[test]
fn write_failure_is_uncertain_and_sends_no_delete() {
    let mut app = attached();
    let raw = asked(&mut app, &[A], &[A]);
    app.write_failed(&raw);
    // A failed stop write is treated as link loss: no delete follows.
    assert!(app.notices.lines().iter().any(|line| matches!(
        line,
        crate::app::NoticeLine::Notice { text, .. }
            if text.contains("Not deleted: the hub link dropped")
    )));
    assert!(deletes(&fold_lines(&mut app, left(A, "exited"))).is_empty());
}

#[test]
fn post_stop_session_held_absent_or_empty_uses_the_single_notice() {
    let mut app = attached();
    // There is no `held` field. The notice falls back to target A instead
    // of parsing B from the message.
    let _raw = asked(&mut app, &[A, B], &[A, B]);
    let mut out = fold_lines(&mut app, left(A, "exited"));
    out.extend(fold_lines(&mut app, left(B, "exited")));
    let gone = deletes(&out);
    assert_eq!(gone.len(), 1);
    let delete = gone[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"));
    // A resume sneaks in between: the delete is refused, never retried.
    assert!(
        app.on_line(rejected(
            delete,
            "session_held",
            "Session `s_bbbbbbbbbbbbbbbb` is held by another process."
        ))
        .is_empty()
    );
    assert_eq!(
        app.notice(),
        Some("Not deleted: old work is running again. Nothing was deleted.")
    );
    // Confirmation already moved Home; no retry or re-question.
    assert!(app.on_home());
    assert_eq!(app.session(), None);
    assert!(!open(&app));

    let mut empty = attached();
    let _raw = asked(&mut empty, &[A, B], &[A, B]);
    let mut out = fold_lines(&mut empty, left(A, "exited"));
    out.extend(fold_lines(&mut empty, left(B, "exited")));
    let gone = deletes(&out);
    assert_eq!(gone.len(), 1);
    let delete = gone[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"));
    assert!(
        empty
            .on_line(rejected_with_held(
                delete,
                "Session `s_bbbbbbbbbbbbbbbb` is held by another process.",
                &[],
            ))
            .is_empty()
    );
    assert_eq!(
        empty.notice(),
        Some("Not deleted: old work is running again. Nothing was deleted.")
    );
    assert!(empty.on_home());
    assert!(!open(&empty));
}

#[test]
fn post_stop_session_held_uses_structured_ids_for_name_and_count() {
    let mut app = attached();
    app.on_line(live(B, "forked"));
    let _raw = asked(&mut app, &[A, B], &[A, B]);
    let mut out = fold_lines(&mut app, left(A, "exited"));
    out.extend(fold_lines(&mut app, left(B, "exited")));
    let gone = deletes(&out);
    assert_eq!(gone.len(), 1);
    let delete = gone[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"));
    assert!(
        app.on_line(rejected_with_held(
            delete,
            "Session `s_aaaaaaaaaaaaaaaa` is held by another process.",
            &[A, B],
        ))
        .is_empty()
    );
    assert_eq!(
        app.notice(),
        Some("Not deleted: old work is running again and 1 more. Nothing was deleted.")
    );
    assert!(app.on_home());
    assert!(!open(&app));
}

#[test]
fn post_stop_held_array_is_validated_in_full_before_using_it() {
    for held in [
        json!([B, "not-a-session-id"]),
        json!([B, B]),
        json!([C]),
        json!([B, 17]),
        json!([]),
        json!("not-an-array"),
    ] {
        let mut app = attached();
        let raw = asked(&mut app, &[A, B], &[]);
        let deletion: Vec<Value> = raw
            .iter()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(deletes(&deletion).len(), 1);
        let delete = deletion[0]["id"].as_str().unwrap();
        assert!(
            app.on_line(rejected_with_held_value(
                delete,
                "Session `s_bbbbbbbbbbbbbbbb` and 99 more are held.",
                held,
            ))
            .is_empty()
        );
        assert_eq!(
            app.notice(),
            Some("Not deleted: old work is running again. Nothing was deleted.")
        );
    }
}

#[test]
fn a_valid_held_id_without_any_row_uses_the_captured_target_name() {
    let mut app = attached();
    let _raw = asked(&mut app, &[A, B], &[A, B]);
    let out = fold_lines(&mut app, left(A, "exited"));
    let gone = deletes(&out);
    assert_eq!(gone.len(), 1);
    let delete = gone[0]["id"].as_str().unwrap();
    assert!(
        app.on_line(rejected_with_held(delete, "held", &[B]))
            .is_empty()
    );
    assert_eq!(
        app.notice(),
        Some("Not deleted: old work is running again. Nothing was deleted.")
    );
    assert!(!app.notice().unwrap().contains(B));
}

#[test]
fn stale_set_after_stop_returns_home_with_stopped_rows() {
    let mut app = attached();
    let _raw = asked(&mut app, &[A], &[A]);
    let out = fold_lines(&mut app, left(A, "exited"));
    let gone = deletes(&out);
    assert_eq!(gone.len(), 1);
    let delete = gone[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"));
    // A fork made while the question was open rejects the delete: home
    // with stopped rows, no re-question, the refusal explained.
    let refused = "The sessions this delete would remove are now `s_aaaaaaaaaaaaaaaa`, `s_bbbbbbbbbbbbbbbb`. Nothing was deleted.";
    let lines = fold_lines(&mut app, rejected(delete, "stale_request", refused));
    assert!(app.on_home());
    assert!(!open(&app));
    let notice = format!("{refused} The sessions remain stopped.");
    assert_eq!(app.notice(), Some(notice.as_str()));
    assert!(lines.iter().any(|line| line["command"] == "recent"));
    insta::assert_snapshot!("stale_set", frame(&app));
    assert!(
        app.home.sessions.row(&SessionId(A.to_owned())).is_some(),
        "the stopped row stays for a retry"
    );
}

#[test]
fn dependent_set_after_stop_explains_without_requestion() {
    let mut app = attached();
    let _raw = asked(&mut app, &[A], &[A]);
    let out = fold_lines(&mut app, left(A, "exited"));
    let gone = deletes(&out);
    assert_eq!(gone.len(), 1);
    let delete = gone[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"));
    let refused = "Session `s_aaaaaaaaaaaaaaaa` has sessions that continue it: `s_bbbbbbbbbbbbbbbb`. `--cascade` deletes them too.";
    let lines = fold_lines(
        &mut app,
        rejected(delete, "session_has_dependents", refused),
    );
    assert!(app.on_home());
    assert!(!open(&app));
    assert_eq!(
        app.notice(),
        Some(format!("Delete failed: {refused}").as_str())
    );
    assert!(lines.iter().any(|line| line["command"] == "recent"));
    insta::assert_snapshot!("dependent_set", frame(&app));
}

#[test]
fn io_failed_after_stop_notes_and_returns_home() {
    let mut app = attached();
    let _raw = asked(&mut app, &[A], &[A]);
    let out = fold_lines(&mut app, left(A, "exited"));
    let gone = deletes(&out);
    assert_eq!(gone.len(), 1);
    let delete = gone[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"));
    // A partial removal never claims nothing was deleted.
    let failed = "Session `s_aaaaaaaaaaaaaaaa` could not be deleted: broken pipe.";
    let lines = fold_lines(&mut app, rejected(delete, "io_failed", failed));
    assert!(app.on_home());
    assert_eq!(
        app.notice(),
        Some(format!("Delete failed: {failed}").as_str())
    );
    assert!(lines.iter().any(|line| line["command"] == "recent"));
    assert!(!frame(&app).contains("Nothing was deleted"));
}

#[test]
fn unanswered_delete_is_uncertain_and_is_not_retried() {
    let mut app = attached();
    let _raw = asked(&mut app, &[A], &[A]);
    let out = fold_lines(&mut app, left(A, "exited"));
    let gone = deletes(&out);
    assert_eq!(gone.len(), 1);
    let delete_id = gone[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"))
        .to_owned();
    // The connection drops with the delete in flight: its answer never
    // arrives, so nothing confirms the removal.
    app.disconnected();
    app.home_reset();
    assert_eq!(app.notice(), Some("Delete status unknown"));
    assert!(app.on_home());
    assert_eq!(app.session(), None);
    // The lost command no longer owns the state, and reconnect does not
    // resend or retry the destructive line.
    assert!(!app.outbox.is_kept(&delete_id));
    assert!(!app.home.questions.asks.contains_key(&delete_id));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Idle
    ));
}

#[test]
fn delete_accepted_goes_home_with_a_fresh_page() {
    // The attached target lives in project `-w` (`live`). Its first
    // status already put one scoped ask for `-w` in flight; answer it
    // here so the asks below are the delete's own. The setup keeps the
    // live fold's lines instead of using `attached`, which drops them.
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    let live_out: Vec<Value> = app
        .on_line(live(A, "old work"))
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    app.attach(SessionId(A.to_owned()));
    let live_scoped = live_out
        .iter()
        .find(|line| {
            line["command"] == "recent"
                && line
                    .get("args")
                    .and_then(|args| args.get("project"))
                    .and_then(Value::as_str)
                    == Some("-w")
        })
        .unwrap_or_else(|| panic!("the live scoped ask: {live_out:?}"));
    let live_id = live_scoped["id"]
        .as_str()
        .unwrap_or_else(|| panic!("live scoped ask id: {live_scoped:?}"));
    let quiet: Vec<Value> = app
        .on_line(accepted(live_id, json!({"sessions": [], "total": 0})))
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert!(
        quiet.is_empty(),
        "a clean scoped answer sends no follow-up: {quiet:?}"
    );
    let _raw = asked(&mut app, &[A], &[A]);
    let out = fold_lines(&mut app, left(A, "exited"));
    // The stop's project refresh goes out while the delete waits; the
    // hub may answer it before the delete does, so answer it here.
    // That leaves no `-w` ask in flight and nothing dirty, and the
    // accept below re-asks the project's page itself.
    let stop_scoped = out
        .iter()
        .find(|line| {
            line["command"] == "recent"
                && line
                    .get("args")
                    .and_then(|args| args.get("project"))
                    .and_then(Value::as_str)
                    == Some("-w")
        })
        .unwrap_or_else(|| panic!("the stop-time scoped ask: {out:?}"));
    let stop_id = stop_scoped["id"]
        .as_str()
        .unwrap_or_else(|| panic!("stop scoped ask id: {stop_scoped:?}"));
    let quiet: Vec<Value> = app
        .on_line(accepted(stop_id, json!({"sessions": [], "total": 0})))
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert!(
        quiet.is_empty(),
        "a clean scoped answer sends no follow-up: {quiet:?}"
    );
    let gone = deletes(&out);
    assert_eq!(gone.len(), 1);
    let delete = gone[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"));
    let lines: Vec<Value> = app
        .on_line(accepted(delete, json!({})))
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert!(app.on_home());
    // The accepted delete refills the unscoped page and the attached
    // target's own project page. A `None` project sends no scoped ask
    // and an empty one is dropped by `scoped_first`, so either mutant
    // fails the scoped assertion while the unscoped refresh holds; a
    // wrong project asks for a page this terminal never shows.
    assert!(
        lines
            .iter()
            .any(|line| line["command"] == "recent" && line.get("args") == Some(&json!({}))),
        "the unscoped page refreshes: {lines:?}"
    );
    assert!(
        lines.iter().any(|line| line["command"] == "recent"
            && line
                .get("args")
                .and_then(|args| args.get("project"))
                .and_then(Value::as_str)
                == Some("-w")),
        "the attached target's project page refreshes: {lines:?}"
    );
    assert!(
        !lines.iter().any(|line| line["command"] == "recent"
            && line
                .get("args")
                .and_then(|args| args.get("project"))
                .and_then(Value::as_str)
                .is_some_and(|project| project != "-w")),
        "no other project's page refreshes on accept: {lines:?}"
    );
    // The connection is neither released nor replaced.
    assert!(app.outbox.is_up());
}

#[test]
fn discovery_does_not_replace_another_sessions_screen_or_question() {
    for switch_session in [true, false] {
        let mut app = attached();
        let command = discovery(&mut app);
        if switch_session {
            app.on_line(live(B, "other work"));
            app.attach(SessionId(B.to_owned()));
        } else {
            app.on_line(working(A, "old work"));
            assert_eq!(app.quit(), Effect::None);
            assert!(app.quit_open());
        }
        assert!(answer_discovery(&mut app, &command, &[A], &[]).is_empty());
        assert!(!frame(&app).contains("Delete session"));
        if switch_session {
            assert_eq!(app.session(), Some(&SessionId(B.to_owned())));
        } else {
            assert!(app.quit_open());
        }
        let notice = app.notice().unwrap_or_else(|| panic!("a notice"));
        assert!(notice.starts_with("Not deleted:"), "{notice}");
        assert!(notice.ends_with("Nothing was deleted."), "{notice}");
    }
}

#[test]
fn command_question_draws_only_over_its_attached_session() {
    let mut app = attached();
    let command = discovery(&mut app);
    answer_discovery(&mut app, &command, &[A, B, C], &[]);
    let attached = frame(&app);
    for id in [A, B, C] {
        assert!(attached.contains(id), "attached question names {id}");
    }
    app.on_line(live(B, "other work"));
    app.attach(SessionId(B.to_owned()));
    assert!(!frame(&app).contains("Delete session"));
    app.go_home();
    let home = frame(&app);
    for id in [A, B, C] {
        assert!(home.contains(id), "Home question names {id}: {home}");
    }
    assert!(app.home_question_open());
    let sent = sent(app.on_key(Key::Enter, fakes::clock::FakeClock::new().now()));
    assert!(
        closes(&sent).is_empty(),
        "home Enter must not send an attached-session key"
    );
    assert_eq!(
        deletes(&sent).len(),
        1,
        "home Enter confirms the captured exact set"
    );
}

#[test]
fn an_attached_target_without_a_feed_row_still_shows_the_captured_question() {
    let mut app = attached();
    app.home.sessions.remove(&SessionId(A.to_owned()));
    app.name = Some("old work".to_owned());
    let command = discovery(&mut app);
    answer_discovery(&mut app, &command, &[A], &[]);
    assert!(frame(&app).contains("Delete old work"));
    assert!(open(&app));
    let lines = confirm(&mut app);
    assert_eq!(
        deletes(
            &lines
                .iter()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect::<Vec<_>>()
        )
        .len(),
        1
    );
    assert!(app.on_home());
}

#[test]
fn cancelling_does_not_turn_a_later_row_delete_into_a_stop() {
    let mut app = attached();
    let command = discovery(&mut app);
    answer_discovery(&mut app, &command, &[A, B], &[A, B]);
    app.on_key(Key::Esc, fakes::clock::FakeClock::new().now());
    app.on_line(left(A, "exited"));
    app.go_home();
    let command = row_discovery(&mut app, A);
    assert!(answer_discovery(&mut app, &command, &[A], &[]).is_empty());
    assert!(open(&app), "the row has its own validated delete question");
    let lines: Vec<Value> = confirm(&mut app)
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert!(closes(&lines).is_empty(), "an exited row is not stopped");
    assert_eq!(
        deletes(&lines)[0]["args"],
        json!({"session": A, "cascade": true, "expect": [A]})
    );
}

#[test]
fn stopped_sessions_drop_their_resume_suppression_but_pending_stops_keep_it() {
    let mut app = attached();
    app.on_line(live(B, "forked"));
    app.on_line(live(D, "unrelated"));
    let raw = asked(&mut app, &[A, B], &[A, B]);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let close_b = closes(&lines)
        .into_iter()
        .find(|line| line["session_id"] == B)
        .unwrap();
    assert!(fold_lines(&mut app, left(A, "exited")).is_empty());
    // A can resume while B's stop still waits. The status is strictly
    // newer than the exit evidence, so A needs a resume line on exit.
    app.on_line(live_since(A, "old work", 1));
    let resumes = app.exit_lines();
    assert!(resumes.iter().any(|line| line.contains(A)), "{resumes:?}");
    assert!(resumes.iter().any(|line| line.contains(D)), "{resumes:?}");
    assert!(!resumes.iter().any(|line| line.contains(B)), "{resumes:?}");
    app.on_line(rejected(
        close_b["id"].as_str().unwrap(),
        "io_failed",
        "Stop refused.",
    ));
    let resumes = app.exit_lines();
    assert!(resumes.iter().any(|line| line.contains(B)), "{resumes:?}");
    assert!(resumes.iter().any(|line| line.contains(D)), "{resumes:?}");
}

#[test]
fn actual_disconnect_reports_first_still_waiting_name_and_count_without_deleting() {
    let mut app = attached();
    app.on_line(live(B, "beta"));
    app.on_line(live(C, "gamma"));
    // The preview's held order is deliberately different from lexical ID order.
    let raw = asked(&mut app, &[A, C, B], &[A, C, B]);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert_eq!(closes(&lines).len(), 3);
    assert!(deletes(&lines).is_empty());

    // A retires first, leaving B then C in the confirmed-set order.
    assert!(deletes(&fold_lines(&mut app, left(A, "exited"))).is_empty());
    app.disconnected();
    assert_eq!(
        app.notice(),
        Some(
            "Not deleted: the hub link dropped before gamma and 1 more stopped. Nothing was deleted."
        )
    );
    assert!(app.on_home());
    assert!(!open(&app));
    assert!(deletes(&fold_lines(&mut app, left(B, "exited"))).is_empty());
}

#[test]
fn disconnect_uses_single_waiting_session_wording() {
    let mut app = attached();
    let _raw = asked(&mut app, &[A], &[A]);
    app.disconnected();
    assert_eq!(
        app.notice(),
        Some("Not deleted: the hub link dropped before old work stopped. Nothing was deleted.")
    );
}

#[test]
fn a_stale_row_delete_refusal_leaves_the_slash_question_open() {
    let mut app = attached();
    let command = discovery(&mut app);
    answer_discovery(&mut app, &command, &[A], &[A]);
    app.go_home();
    assert!(open(&app));
    app.home.questions.asks.insert(
        "stale-row-delete".to_owned(),
        super::super::Ask::Delete {
            id: SessionId(A.to_owned()),
            sessions: vec![SessionId(A.to_owned())],
        },
    );
    app.outbox
        .wait("stale-row-delete", crate::app::Waiting::Delete);

    let message =
        "The sessions this delete would remove are now `s_aaaaaaaaaaaaaaaa`, `s_bbbbbbbbbbbbbbbb`.";
    app.on_line(rejected("stale-row-delete", "stale_request", message));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Asked { .. }
    ));
    assert!(matches!(
        app.home.questions.prompt(),
        Some(super::super::Prompt::Delete {
            expect: Some(expect),
            ..
        }) if expect == &[SessionId(A.to_owned())]
    ));
    assert_eq!(
        app.notice(),
        Some(
            "The sessions this delete would remove are now `s_aaaaaaaaaaaaaaaa`, `s_bbbbbbbbbbbbbbbb`. Nothing was deleted."
        )
    );
    assert_eq!(
        app.home
            .sessions
            .row(&SessionId(A.to_owned()))
            .and_then(|row| row.note.as_deref()),
        Some(
            "The sessions this delete would remove are now `s_aaaaaaaaaaaaaaaa`, `s_bbbbbbbbbbbbbbbb`. Nothing was deleted."
        )
    );
    assert!(app.home_question_open());
}

#[test]
fn another_rows_delete_answer_does_not_finish_the_command() {
    let mut app = attached();
    let raw = asked(&mut app, &[A], &[]);
    let deletion: Value = serde_json::from_str(&raw[0]).unwrap();
    let slash_id = deletion["id"].as_str().unwrap();
    app.home.questions.asks.insert(
        "other-row-delete".to_owned(),
        super::super::Ask::Delete {
            id: SessionId(B.to_owned()),
            sessions: vec![SessionId(B.to_owned())],
        },
    );
    app.outbox
        .wait("other-row-delete", crate::app::Waiting::Delete);
    app.on_line(accepted("other-row-delete", json!({})));
    assert!(app.on_home());
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Deleting { .. }
    ));
    let refresh = fold_lines(&mut app, accepted(slash_id, json!({})));
    assert!(app.on_home());
    assert!(refresh.iter().any(|line| line["command"] == "recent"));
}

#[test]
fn same_target_row_delete_answer_does_not_settle_slash_delete() {
    let mut app = attached();
    let raw = asked(&mut app, &[A], &[]);
    let slash_delete: Value = serde_json::from_str(&raw[0]).unwrap();
    let slash_id = slash_delete["id"].as_str().unwrap();
    app.home.questions.asks.insert(
        "row-delete".to_owned(),
        super::super::Ask::Delete {
            id: SessionId(A.to_owned()),
            sessions: vec![SessionId(A.to_owned())],
        },
    );
    // A sent row delete carries its tag beside its ask, as `send_delete`
    // registers; the fixture inserts both halves of that production state.
    app.outbox.wait("row-delete", crate::app::Waiting::Delete);

    app.on_line(accepted("row-delete", json!({})));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Deleting { .. }
    ));
    assert!(app.on_home());
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Deleting { .. }
    ));

    app.on_line(accepted(slash_id, json!({})));
    assert!(app.on_home());
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Idle
    ));
}

#[test]
fn quit_replacing_the_unconfirmed_question_cancels_the_delete() {
    let mut app = attached();
    app.set_import_offer(true);
    app.on_line(working(A, "old work"));
    let command = discovery(&mut app);
    answer_discovery(&mut app, &command, &[A], &[A]);
    assert!(open(&app));

    assert_eq!(app.quit(), Effect::None);
    assert!(app.quit_open());
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Idle
    ));
    assert_eq!(
        app.on_key(Key::Esc, fakes::clock::FakeClock::new().now()),
        Effect::None
    );
    assert!(!app.quit_open());
    app.go_home();
    assert!(app.import_offer_open());
    let shown = frame(&app);
    assert!(
        shown.contains("Claude Code") && shown.contains("Codex"),
        "{shown}"
    );
}

#[test]
fn replacing_the_slash_question_with_close_all_stop_or_clear_cancels_it() {
    for replacement in ["close all", "stop", "clear"] {
        let mut app = attached();
        app.set_import_offer(true);
        let command = discovery(&mut app);
        answer_discovery(&mut app, &command, &[A], &[A]);
        app.go_home();
        assert!(open(&app));

        match replacement {
            "close all" => assert_eq!(app.ask_close_all(), Effect::None),
            "stop" => {
                let key = app.home.sessions.row(&SessionId(A.to_owned())).unwrap().key;
                assert_eq!(app.ask_stop(key), Effect::None);
            }
            "clear" => assert_eq!(
                app.open_clear(
                    SessionId(A.to_owned()),
                    "old work".to_owned(),
                    "approval".to_owned()
                ),
                Effect::None
            ),
            _ => unreachable!(),
        }

        assert!(matches!(
            app.home.questions.delete_command.state,
            State::Idle
        ));
        let prompt = app.home.questions.prompt();
        let replaced_with_expected_prompt = match replacement {
            "close all" => matches!(prompt, Some(super::super::Prompt::CloseAll { .. })),
            "stop" => matches!(prompt, Some(super::super::Prompt::Stop { .. })),
            "clear" => matches!(prompt, Some(super::super::Prompt::Clear { .. })),
            _ => unreachable!(),
        };
        assert!(replaced_with_expected_prompt);
        assert_eq!(
            app.on_key(Key::Esc, fakes::clock::FakeClock::new().now()),
            Effect::None,
            "Esc dismisses the {replacement} prompt"
        );
        assert!(app.import_offer_open(), "the offer survives {replacement}");
        let shown = frame(&app);
        assert!(
            shown.contains("Claude Code") && shown.contains("Codex"),
            "{shown}"
        );
    }
}

#[test]
fn a_stale_same_target_row_delete_answer_cancels_the_open_slash_question() {
    let mut app = attached();
    let command = discovery(&mut app);
    answer_discovery(&mut app, &command, &[A], &[A]);
    assert!(open(&app));
    app.home.questions.asks.insert(
        "stale-row-delete".to_owned(),
        super::super::Ask::Delete {
            id: SessionId(A.to_owned()),
            sessions: vec![SessionId(A.to_owned())],
        },
    );
    // A sent row delete carries its tag beside its ask, as `send_delete`
    // registers; the fixture inserts both halves of that production state.
    app.outbox
        .wait("stale-row-delete", crate::app::Waiting::Delete);

    app.on_line(accepted("stale-row-delete", json!({})));
    assert!(!open(&app));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Idle
    ));
}

#[test]
fn the_pinned_warning_can_be_selected_and_copied() {
    let mut app = attached();
    let command = discovery(&mut app);
    answer_discovery(&mut app, &command, &[A, B, C], &[]);
    let (shown, targets) = drawn(&app);
    let warning = "It cannot be undone.";
    let (row, text) = shown
        .lines()
        .enumerate()
        .find(|(_, text)| text.contains(warning))
        .unwrap();
    let col = text[..text.find(warning).unwrap()].chars().count();
    let col = u16::try_from(col).unwrap();
    let row = u16::try_from(row).unwrap();
    let end = col + u16::try_from(warning.len()).unwrap();
    for (kind, x) in [
        (MouseKind::Press(Button::Left), col),
        (MouseKind::Drag(Button::Left), end),
    ] {
        assert_eq!(
            app.on_select(&Mouse { kind, col: x, row }, &targets),
            Effect::None
        );
    }
    assert_eq!(
        app.on_select(
            &Mouse {
                kind: MouseKind::Release,
                col: end,
                row
            },
            &targets
        ),
        Effect::Copy(warning.to_owned())
    );
}

#[test]
fn exit_lines_exclude_sessions_whose_close_was_sent() {
    let mut app = attached();
    app.on_line(live(B, "forked"));
    let _raw = asked(&mut app, &[A, B], &[A, B]);
    let gone: Vec<String> = app
        .exit_lines()
        .iter()
        .filter(|line| line.contains(A) || line.contains(B))
        .cloned()
        .collect();
    assert!(gone.is_empty(), "{gone:?}");
}

/// Home draws the slash-owned question from the captured data, with its
/// scroll, and Enter confirms the exact set: the screen is the command's
/// question, not the row's delete rendering.
#[test]
fn slash_home_screen_shows_the_captured_question_and_its_scroll() {
    let mut app = attached();
    let ids: Vec<String> = (0..60u8).map(|n| format!("s_{n:016x}")).collect();
    let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let mut sessions = vec![A];
    sessions.extend(refs.iter().take(60).copied());
    let command = discovery(&mut app);
    assert!(answer_discovery(&mut app, &command, &sessions, &[A]).is_empty());
    app.go_home();
    assert!(open(&app));
    let screen = app.home_screen().unwrap_or_else(|| panic!("a home screen"));
    assert_eq!(screen.question, Some(question(&app)));
    assert_eq!(screen.question_scroll, 0);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    let scrolled = app.home_screen().unwrap_or_else(|| panic!("a home screen"));
    assert_eq!(scrolled.question_scroll, 1);
    assert_eq!(scrolled.question, Some(question(&app)));
    let sent = sent(app.on_key(Key::Enter, now));
    // Home Enter confirms the captured exact set: one stop for the held
    // session, and the delete goes out once its exit lands.
    let stopped = closes(&sent);
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0]["session_id"], A);
    let out: Vec<Value> = app
        .on_line(left(A, "exited"))
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let gone = deletes(&out);
    assert_eq!(gone.len(), 1, "home Enter confirms the captured exact set");
    assert_eq!(
        gone[0]["args"],
        json!({"session": A, "cascade": true, "expect": sessions})
    );
}

/// No slash question is returned or rendered once ownership is absent:
/// off Home the command's frame stays hidden, and after another prompt
/// replaces it on Home the screen shows no question.
#[test]
fn no_slash_home_question_without_ownership_or_after_replacement() {
    let mut app = attached();
    let command = discovery(&mut app);
    answer_discovery(&mut app, &command, &[A], &[]);
    assert!(app.delete_command_home_question().is_none());
    app.go_home();
    let shown = app
        .delete_command_home_question()
        .expect("the open question on home");
    assert_eq!(shown.0, question(&app));
    assert_eq!(
        app.home_screen()
            .unwrap_or_else(|| panic!("a home screen"))
            .question,
        Some(shown.0.clone())
    );
    app.on_line(working(A, "old work"));
    assert_eq!(app.quit(), Effect::None);
    assert!(app.quit_open());
    assert!(app.delete_command_home_question().is_none());
    assert_eq!(
        app.home_screen()
            .unwrap_or_else(|| panic!("a home screen"))
            .question,
        None
    );
}

/// An accepted row-delete answer for another session clears only its own
/// prompt: the slash-owned question stays open and the command still runs
/// to its exact-set delete.
#[test]
fn an_unrelated_accepted_row_delete_leaves_the_slash_question_running() {
    let mut app = attached();
    let command = discovery(&mut app);
    answer_discovery(&mut app, &command, &[A], &[A]);
    assert!(open(&app));
    app.home.questions.asks.insert(
        "row-delete".to_owned(),
        super::super::Ask::Delete {
            id: SessionId(D.to_owned()),
            sessions: vec![SessionId(D.to_owned())],
        },
    );
    // A sent row delete carries its tag beside its ask, as `send_delete`
    // registers; the fixture inserts both halves of that production state.
    app.outbox.wait("row-delete", crate::app::Waiting::Delete);
    let _lines: Vec<String> = app.on_line(accepted("row-delete", json!({})));
    assert!(open(&app));
    assert!(frame(&app).contains("Delete old work"));
    assert!(
        matches!(app.home.questions.delete_command.state, State::Asked { .. }),
        "the command was not cancelled"
    );
    let raw = confirm(&mut app);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert_eq!(closes(&lines).len(), 1);
    let gone = deletes(&fold_lines(&mut app, left(A, "exited")));
    assert_eq!(gone.len(), 1);
    assert_eq!(
        gone[0]["args"],
        json!({"session": A, "cascade": true, "expect": [A]})
    );
}

/// A discovery answer for another command id changes nothing: no
/// question, no stop or delete, and the real discovery still waits.
#[test]
fn a_discovery_answer_for_another_command_id_changes_nothing() {
    let mut app = attached();
    let command = discovery(&mut app);
    assert!(
        app.on_line(rejected(
            "not-the-discovery",
            "session_held",
            "Session `s_aaaaaaaaaaaaaaaa` is held by another process."
        ))
        .is_empty()
    );
    assert!(!open(&app));
    assert!(app.notice().is_none());
    assert!(!frame(&app).contains("Delete "));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Discovering { .. }
    ));
    assert_eq!(
        app.outbox.waiting(&command),
        Some(crate::app::Waiting::DeleteDiscovery(generation(&app)))
    );
    assert!(answer_discovery(&mut app, &command, &[A], &[]).is_empty());
    assert!(open(&app));
}

/// A connected confirmation sends exactly one exact-set delete and keeps
/// an unrelated closing marker; the confirmed sessions leave `closing`.
#[test]
fn connected_confirm_sends_one_exact_delete_and_keeps_unrelated_closing() {
    let mut app = attached();
    app.on_line(live(B, "forked"));
    let command = discovery(&mut app);
    assert!(answer_discovery(&mut app, &command, &[A, B], &[A]).is_empty());
    app.home
        .questions
        .closing
        .push((SessionId(D.to_owned()), "close-unrelated".to_owned()));
    let raw = confirm(&mut app);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert!(deletes(&lines).is_empty());
    let gone = deletes(&fold_lines(&mut app, left(A, "exited")));
    assert_eq!(gone.len(), 1);
    assert_eq!(
        gone[0]["args"],
        json!({"session": A, "cascade": true, "expect": [A, B]})
    );
    assert_eq!(
        app.home.questions.closing,
        vec![(SessionId(D.to_owned()), "close-unrelated".to_owned())]
    );
}

/// An offline confirmation sends nothing and keeps the question: the
/// command waits for the link to return.
#[test]
fn offline_confirm_sends_nothing_and_keeps_the_question() {
    let mut app = attached();
    let command = discovery(&mut app);
    assert!(answer_discovery(&mut app, &command, &[A], &[A]).is_empty());
    assert!(open(&app));
    app.disconnected();
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert!(open(&app));
    assert!(frame(&app).contains("Delete old work"));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Asked { .. }
    ));
}

/// Link loss during stopping suppresses the stopped session's resume
/// line but restores the still-waiting sessions': the stopped row stays
/// excluded from `closing`, while live rows outside it resume on exit.
#[test]
fn link_loss_during_stopping_suppresses_stopped_but_restores_waiting() {
    let mut app = attached();
    app.on_line(live(B, "forked"));
    app.on_line(live(C, "other"));
    let command = discovery(&mut app);
    assert!(answer_discovery(&mut app, &command, &[A], &[A]).is_empty());
    let _raw = confirm(&mut app);
    // B left with a quit marker that no exit path removes; C's quit
    // marker names a live row. Neither belongs to the command.
    assert!(fold_lines(&mut app, left(B, "exited")).is_empty());
    app.home
        .questions
        .closing
        .push((SessionId(B.to_owned()), "close-quit-b".to_owned()));
    app.home
        .questions
        .closing
        .push((SessionId(C.to_owned()), "close-quit-c".to_owned()));
    app.disconnected();
    assert_eq!(
        app.notice(),
        Some("Not deleted: the hub link dropped before old work stopped. Nothing was deleted.")
    );
    assert_eq!(
        app.home.questions.closing,
        vec![(SessionId(B.to_owned()), "close-quit-b".to_owned())]
    );
    let resumes = app.exit_lines();
    assert!(resumes.iter().any(|line| line.contains(A)), "{resumes:?}");
    assert!(resumes.iter().any(|line| line.contains(C)), "{resumes:?}");
    assert!(deletes(&fold_lines(&mut app, left(A, "exited"))).is_empty());
}

/// A stop refusal names the row's title, and a row without one the id:
/// no raw id leaks when a title exists, and no empty name leaks without one.
#[test]
fn stop_refusal_names_the_row_title_or_the_id_without_a_row() {
    for (name, display) in [("forked", "forked"), ("", B)] {
        let mut app = attached();
        app.on_line(live(B, name));
        let raw = asked(&mut app, &[A, B], &[A, B]);
        let lines: Vec<Value> = raw
            .iter()
            .map(|line| serde_json::from_str(line).unwrap_or_default())
            .collect();
        let refused = closes(&lines)
            .into_iter()
            .find(|line| line["session_id"] == B)
            .unwrap_or_else(|| panic!("the fork's close"));
        let id = refused["id"].as_str().unwrap_or_else(|| panic!("close id"));
        assert!(
            app.on_line(rejected(
                id,
                "session_not_found",
                "Session `s_bbbbbbbbbbbbbbbb` does not exist"
            ))
            .is_empty()
        );
        assert_eq!(
            app.notice(),
            Some(
                format!(
                    "Stop refused for {display}: Session `s_bbbbbbbbbbbbbbbb` does not exist. Nothing was deleted."
                )
                .as_str()
            )
        );
        assert!(!open(&app));
    }
}

/// An unsent delete command id settles the exact delete as indeterminate
/// exactly once: a repeat adds no second notice, an unrelated id settles
/// nothing, and an ordinary row-delete ask stays pending.
#[test]
fn unsent_delete_command_id_settles_indeterminate_exactly_once() {
    let mut app = attached();
    let raw = asked(&mut app, &[A], &[]);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let delete = deletes(&lines)
        .into_iter()
        .next()
        .expect("the exact delete");
    let delete_id = delete["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"))
        .to_owned();
    let line = raw
        .iter()
        .find(|line| line.contains(&delete_id))
        .unwrap_or_else(|| panic!("the delete line"))
        .clone();
    app.home.questions.asks.insert(
        "row-delete".to_owned(),
        super::super::Ask::Delete {
            id: SessionId(D.to_owned()),
            sessions: vec![SessionId(D.to_owned())],
        },
    );
    // A sent row delete carries its tag beside its ask, as `send_delete`
    // registers; the fixture inserts both halves of that production state.
    app.outbox.wait("row-delete", crate::app::Waiting::Delete);
    let other = json!({"id": "other", "command": "delete", "args": {}}).to_string();
    app.home_unsent(&[other]);
    assert!(
        matches!(
            app.home.questions.delete_command.state,
            State::Deleting { .. }
        ),
        "an unrelated id settles nothing"
    );
    assert!(app.notice().is_none());
    app.home_unsent(std::slice::from_ref(&line));
    assert_eq!(app.notice(), Some("Delete status unknown"));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Idle
    ));
    assert!(
        !app.home.questions.asks.contains_key(&delete_id),
        "the settled ask is gone"
    );
    app.home_unsent(&[line]);
    let unknown = app
        .notices
        .lines()
        .iter()
        .filter(|line| {
            matches!(
                line,
                crate::app::NoticeLine::Notice { text, .. } if text == "Delete status unknown"
            )
        })
        .count();
    assert_eq!(unknown, 1, "the settlement never retries");
    assert!(
        app.home.questions.asks.contains_key("row-delete"),
        "the ordinary row-delete ask stays pending"
    );
}

/// An unsent close id reports the ordered link-loss notice with no delete;
/// an unrelated unsent id leaves the stopping sequence alone.
#[test]
fn unsent_close_id_reports_link_loss_without_a_delete() {
    let mut app = attached();
    let raw = asked(&mut app, &[A], &[A]);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let close = closes(&lines).into_iter().next().expect("the stop");
    let close_id = close["id"]
        .as_str()
        .unwrap_or_else(|| panic!("close id"))
        .to_owned();
    let line = raw
        .iter()
        .find(|line| line.contains(&close_id))
        .unwrap_or_else(|| panic!("the close line"))
        .clone();
    let other = json!({"id": "other", "command": "close", "args": {}}).to_string();
    app.home_unsent(&[other]);
    assert!(
        matches!(
            app.home.questions.delete_command.state,
            State::Stopping { .. }
        ),
        "an unrelated id settles nothing"
    );
    assert!(app.notice().is_none());
    app.home_unsent(&[line]);
    assert_eq!(
        app.notice(),
        Some("Not deleted: the hub link dropped before old work stopped. Nothing was deleted.")
    );
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Idle
    ));
    assert!(deletes(&fold_lines(&mut app, left(A, "exited"))).is_empty());
}

/// A refusal without usable `held` keeps the name captured when the
/// question opened: a rename, or a `held` id outside the confirmed set,
/// never changes it.
#[test]
fn refusal_without_usable_held_keeps_the_name_captured_at_the_question() {
    // A rename between the question and the refusal.
    let mut app = attached();
    let _raw = asked(&mut app, &[A], &[A]);
    let out = fold_lines(&mut app, left(A, "exited"));
    let gone = deletes(&out);
    assert_eq!(gone.len(), 1);
    let delete = gone[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"))
        .to_owned();
    app.on_line(live_since(A, "new work", 1));
    assert!(
        app.on_line(rejected(
            &delete,
            "session_held",
            "Session `s_aaaaaaaaaaaaaaaa` is held by another process."
        ))
        .is_empty()
    );
    assert_eq!(
        app.notice(),
        Some("Not deleted: old work is running again. Nothing was deleted.")
    );
    // A `held` id outside the confirmed set, naming a live row.
    let mut app = attached();
    app.on_line(live(B, "forked"));
    let _raw = asked(&mut app, &[A], &[A]);
    let out = fold_lines(&mut app, left(A, "exited"));
    let gone = deletes(&out);
    assert_eq!(gone.len(), 1);
    let delete = gone[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"));
    assert!(
        app.on_line(rejected_with_held(delete, "held", &[B]))
            .is_empty()
    );
    assert_eq!(
        app.notice(),
        Some("Not deleted: old work is running again. Nothing was deleted.")
    );
}

/// The generation of the current `/delete` command.
fn generation(app: &App) -> u64 {
    app.home.questions.delete_command.generation
}

#[test]
fn discovery_answers_register_a_tag_and_settle_it() {
    use crate::app::Waiting;
    let mut app = attached();
    let command = discovery(&mut app);
    assert_eq!(
        app.outbox.waiting(&command),
        Some(Waiting::DeleteDiscovery(generation(&app)))
    );
    answer_discovery(&mut app, &command, &[A], &[]);
    assert_eq!(app.outbox.waiting(&command), None);
    assert!(open(&app));
}

#[test]
fn a_refused_discovery_settles_its_tag() {
    use crate::app::Waiting;
    let mut app = attached();
    let command = discovery(&mut app);
    assert_eq!(
        app.outbox.waiting(&command),
        Some(Waiting::DeleteDiscovery(generation(&app)))
    );
    app.on_line(rejected(&command, "stale_request", "Stale."));
    assert_eq!(app.outbox.waiting(&command), None);
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Idle
    ));
    assert!(!open(&app));
}

#[test]
fn disconnect_during_discovery_reports_nothing_deleted() {
    let mut app = attached();
    let command = discovery(&mut app);
    app.disconnected();

    assert_eq!(app.outbox.waiting(&command), None);
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Idle
    ));
    assert!(!open(&app));
    let notice = app.notice().unwrap_or_else(|| panic!("a notice"));
    assert!(notice.starts_with("Not deleted:"), "{notice}");
    assert!(notice.ends_with("Nothing was deleted."), "{notice}");
}

#[test]
fn discovery_answer_cannot_open_question_reports_nothing_deleted() {
    use crate::app::Waiting;
    let mut app = attached();
    let command = discovery(&mut app);
    assert_eq!(
        app.outbox.waiting(&command),
        Some(Waiting::DeleteDiscovery(generation(&app)))
    );
    app.on_line(left(A, "exited"));
    app.go_home();
    let outgoing = answer_discovery(&mut app, &command, &[A], &[]);
    assert!(
        outgoing.is_empty(),
        "a late preview sends no delete command"
    );
    assert_eq!(app.outbox.waiting(&command), None);
    assert!(!open(&app));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Idle
    ));
    let notice = app.notice().unwrap_or_else(|| panic!("a notice"));
    assert!(notice.contains("session changed"), "{notice}");
    assert!(notice.contains("Nothing was deleted"), "{notice}");
    let shown = frame(&app);
    assert!(shown.contains("Not deleted:"), "{shown}");
    assert!(shown.contains("Nothing was deleted"), "{shown}");
}

#[test]
fn resumed_delete_answer_keeps_the_import_offer_for_home_and_esc_dismisses_it() {
    let mut app = attached();
    app.set_import_offer(true);
    let command = discovery(&mut app);
    assert!(answer_discovery(&mut app, &command, &[A], &[A]).is_empty());
    assert!(open(&app));

    let stops = confirm(&mut app);
    let stopped: Vec<Value> = stops
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert_eq!(closes(&stopped).len(), 1);
    let deletion = deletes(&fold_lines(&mut app, left(A, "exited")));
    assert_eq!(deletion.len(), 1);
    let delete_id = deletion[0]["id"].as_str().unwrap_or_default();
    let refresh = fold_lines(&mut app, accepted(delete_id, json!({})));
    assert!(
        refresh.iter().any(|line| line["command"] == "recent"),
        "the accepted delete refreshes the Home list"
    );
    assert!(app.on_home());
    assert!(
        app.import_offer_open(),
        "the unseen offer returns after delete"
    );
    let shown = frame(&app);
    assert!(
        shown.contains("Claude Code") && shown.contains("Codex"),
        "{shown}"
    );

    assert_eq!(
        app.on_key(Key::Esc, fakes::clock::FakeClock::new().now()),
        Effect::None
    );
    assert!(!app.import_offer_open(), "Esc dismisses it for this run");
    let dismissed = frame(&app);
    assert!(
        !dismissed.contains("Claude Code") && !dismissed.contains("Codex"),
        "{dismissed}"
    );
}

/// Opens a session through the launch path used by `fiber resume`, then
/// returns whether the accepted dry-run's delete question is on that
/// attached session screen.
fn resumed_delete_question_visible(pending_import: bool, sessions: &[&str], held: &[&str]) -> bool {
    let session = SessionId(A.to_owned());
    let mut app = home_with(80, 24, launch());
    app.set_import_offer(pending_import);
    app.home.launch.open_at = crate::OpenAt::Session(session.clone(), None);
    let lines: Vec<String> = app.on_line(hello());
    let resume: Value = lines
        .iter()
        .filter_map(|line| serde_json::from_str(line).ok())
        .find(|line: &Value| line["command"] == "subscribe" && line["session_id"] == session.0)
        .unwrap_or_else(|| panic!("fiber resume sends a subscribe: {lines:?}"));
    assert_eq!(resume["command"], "subscribe");
    assert_eq!(
        app.session(),
        Some(&session),
        "fiber resume attaches the session"
    );
    // `/delete` waits for the open (`docs/tui.md`, "Rewind"), so both of
    // its subscribes are accepted first.
    let accept = |app: &mut App, subscribe: &Value| {
        app.on_line(Line::Session(crate::app::testkit::envelope(
            A,
            "command_accepted",
            json!({"command_id": subscribe["id"]}),
        )));
    };
    accept(&mut app, &resume);
    let raise = app
        .take_raise()
        .unwrap_or_else(|| panic!("the open raises to full"));
    let raise: Value = serde_json::from_str(&raise).unwrap_or_else(|err| panic!("{raise}: {err}"));
    accept(&mut app, &raise);

    let command = discovery(&mut app);
    assert!(answer_discovery(&mut app, &command, sessions, held).is_empty());
    // settled: folding the accepted discovery synchronously updated the
    // attached session screen before this frame is read.
    frame(&app).contains("It cannot be undone.")
}

#[test]
fn resumed_delete_question_survives_pending_import_offer() {
    let pending_with_child = resumed_delete_question_visible(true, &[A, B], &[A]);
    let pending_childless = resumed_delete_question_visible(true, &[A], &[]);
    let no_offer_control = resumed_delete_question_visible(false, &[A, B], &[A]);
    assert!(
        pending_with_child && pending_childless && no_offer_control,
        "resumed delete question: pending with child={pending_with_child}; pending childless={pending_childless}; no-offer control={no_offer_control}"
    );
}

#[test]
fn delete_stop_answers_settle_their_tags() {
    use crate::app::Waiting;
    let mut app = attached();
    let command = discovery(&mut app);
    answer_discovery(&mut app, &command, &[A], &[A]);
    assert!(open(&app));
    let raw = confirm(&mut app);
    let parsed: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let close = closes(&parsed);
    assert_eq!(close.len(), 1);
    let close_id = close[0]["id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(
        app.outbox.waiting(&close_id),
        Some(Waiting::DeleteStop {
            generation: generation(&app),
            session: SessionId(A.to_owned()),
        })
    );
    assert!(app.on_line(accepted(&close_id, json!({}))).is_empty());
    assert_eq!(app.outbox.waiting(&close_id), None);
    // The stop still waits on the feed's `session_left`; the delete
    // goes out once it reports the exit.
    let deletion = deletes(&fold_lines(&mut app, left(A, "exited")));
    assert_eq!(deletion.len(), 1);
    let delete_id = deletion[0]["id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(
        app.outbox.waiting(&delete_id),
        Some(Waiting::DeleteFinal(generation(&app)))
    );
}

#[test]
fn delete_final_answer_settles_its_tag() {
    use crate::app::Waiting;
    let mut app = attached();
    let raw = asked(&mut app, &[A], &[]);
    let deletion: Value = serde_json::from_str(&raw[0]).unwrap_or_else(|err| panic!("{err}"));
    let id = deletion["id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(
        app.outbox.waiting(&id),
        Some(Waiting::DeleteFinal(generation(&app)))
    );
    let refresh = fold_lines(&mut app, accepted(&id, json!({})));
    assert_eq!(app.outbox.waiting(&id), None);
    assert!(refresh.iter().any(|line| line["command"] == "recent"));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Idle
    ));
}

/// The delete tags out, as `(id, tag)` in send order.
fn delete_tags(app: &App) -> Vec<(String, crate::app::Waiting)> {
    use crate::app::Waiting;
    app.outbox
        .tags()
        .filter(|(_, tag)| {
            matches!(
                tag,
                Waiting::DeleteDiscovery(_) | Waiting::DeleteStop { .. } | Waiting::DeleteFinal(_)
            )
        })
        .map(|(id, tag)| (id.to_owned(), tag.clone()))
        .collect()
}

#[test]
fn the_delete_tags_are_the_only_record() {
    use crate::app::Waiting;
    // Discovery: the tag is the one record, and settling it out of band
    // makes the answer fall through.
    let mut app = attached();
    let command = discovery(&mut app);
    assert_eq!(
        delete_tags(&app),
        [(command.clone(), Waiting::DeleteDiscovery(generation(&app)))]
    );
    app.outbox.settled(&command);
    assert!(answer_discovery(&mut app, &command, &[A], &[]).is_empty());
    assert!(!open(&app));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Discovering { .. }
    ));

    // Stops: one tag per close, naming its session.
    let mut app = attached();
    let raw = asked(&mut app, &[A], &[A]);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let close_id = closes(&lines)[0]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert_eq!(
        delete_tags(&app),
        [(
            close_id.clone(),
            Waiting::DeleteStop {
                generation: generation(&app),
                session: SessionId(A.to_owned()),
            }
        )]
    );
    app.outbox.settled(&close_id);
    let notice = app.notice().map(str::to_owned);
    app.on_line(rejected(&close_id, "io_failed", "late"));
    assert_eq!(app.notice(), notice.as_deref());
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Stopping { .. }
    ));

    // The delete: the tag is the one record.
    let mut app = attached();
    let raw = asked(&mut app, &[A], &[]);
    let deletion: Value = serde_json::from_str(&raw[0]).unwrap_or_else(|err| panic!("{err}"));
    let id = deletion["id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(
        delete_tags(&app),
        [(id.clone(), Waiting::DeleteFinal(generation(&app)))]
    );
    app.outbox.settled(&id);
    fold_lines(&mut app, accepted(&id, json!({})));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Deleting { .. }
    ));
}

#[test]
fn a_late_discovery_answer_after_cancel_and_a_new_delete_changes_nothing() {
    let mut app = attached();
    let first = discovery(&mut app);
    app.delete_command_cancel();
    let second = discovery(&mut app);
    assert_ne!(first, second);
    assert!(answer_discovery(&mut app, &first, &[A], &[]).is_empty());
    assert!(!open(&app));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Discovering { .. }
    ));
    // The running command's own answer still opens its question.
    assert!(answer_discovery(&mut app, &second, &[A], &[]).is_empty());
    assert!(open(&app));
}

#[test]
fn a_late_stop_answer_from_an_earlier_command_is_ignored() {
    let mut app = attached();
    app.on_line(live(B, "forked"));
    let raw = asked(&mut app, &[A, B], &[A, B]);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let stops: Vec<(String, String)> = closes(&lines)
        .iter()
        .map(|close| {
            (
                close["id"].as_str().unwrap_or_default().to_owned(),
                close["session_id"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    assert_eq!(stops.len(), 2);
    // One stop is refused: the first command ends, its other stop's tag
    // stays.
    app.on_line(rejected(&stops[1].0, "io_failed", "No."));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Idle
    ));
    // A second command reaches its own stops.
    app.attach(SessionId(A.to_owned()));
    let second = discovery(&mut app);
    assert!(answer_discovery(&mut app, &second, &[A, B], &[A, B]).is_empty());
    confirm(&mut app);
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Stopping { .. }
    ));
    // The first command's other stop answers late: it changes nothing of
    // the second.
    let notice = app.notice().map(str::to_owned);
    app.on_line(rejected(&stops[0].0, "io_failed", "Late."));
    assert_eq!(app.notice(), notice.as_deref());
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Stopping { .. }
    ));
}

#[test]
fn an_unsent_delete_settles_the_tagged_command() {
    use crate::app::Waiting;
    let mut app = attached();
    let raw = asked(&mut app, &[A], &[]);
    let deletion: Value = serde_json::from_str(&raw[0]).unwrap_or_else(|err| panic!("{err}"));
    let id = deletion["id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(
        app.outbox.waiting(&id),
        Some(Waiting::DeleteFinal(generation(&app)))
    );
    app.home_unsent(&[raw[0].clone()]);
    assert_eq!(app.notice(), Some("Delete status unknown"));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Idle
    ));
    assert_eq!(app.outbox.waiting(&id), None);
}

#[test]
fn a_link_loss_forgets_the_stop_tags() {
    use crate::app::Waiting;
    let mut app = attached();
    asked(&mut app, &[A], &[A]);
    assert!(
        delete_tags(&app)
            .iter()
            .any(|(_, tag)| matches!(tag, Waiting::DeleteStop { .. }))
    );
    app.disconnected();
    assert!(delete_tags(&app).is_empty());
    assert_eq!(
        app.notice(),
        Some("Not deleted: the hub link dropped before old work stopped. Nothing was deleted.")
    );
}

#[test]
fn a_final_answer_tagged_for_another_generation_is_ignored() {
    use crate::app::Waiting;
    let mut app = attached();
    let raw = asked(&mut app, &[A], &[]);
    assert_eq!(raw.len(), 1);
    // An earlier command's delete tag answers while this one deletes.
    let earlier = generation(&app).wrapping_sub(1);
    app.outbox.wait("c_earlier", Waiting::DeleteFinal(earlier));
    fold_lines(&mut app, accepted("c_earlier", json!({})));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Deleting { .. }
    ));
    assert!(app.home.sessions.row(&SessionId(A.to_owned())).is_some());
}

/// An app whose next `/delete` is the second command: the first was
/// cancelled, so the running generation is 2 and no tag reads 1 by luck.
fn attached_second_command() -> App {
    let mut app = attached();
    discovery(&mut app);
    app.delete_command_cancel();
    app
}

#[test]
fn a_reset_during_discovery_settles_the_running_commands_discovery_tag() {
    let mut app = attached_second_command();
    let command = discovery(&mut app);
    assert_eq!(generation(&app), 2);
    app.home_reset();
    assert_eq!(app.outbox.waiting(&command), None);
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Idle
    ));
}

#[test]
fn a_reset_leaves_an_open_delete_question_alone() {
    let mut app = attached();
    let command = discovery(&mut app);
    answer_discovery(&mut app, &command, &[A], &[]);
    assert!(open(&app));
    app.home_reset();
    assert!(open(&app));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Asked { .. }
    ));
}

#[test]
fn an_unsent_delete_of_the_second_command_settles_it() {
    let mut app = attached_second_command();
    let raw = asked(&mut app, &[A], &[]);
    assert_eq!(generation(&app), 2);
    app.home_unsent(&[raw[0].clone()]);
    assert_eq!(app.notice(), Some("Delete status unknown"));
    assert!(matches!(
        app.home.questions.delete_command.state,
        State::Idle
    ));
}

#[test]
fn a_reset_during_the_second_commands_delete_takes_its_ask() {
    let mut app = attached_second_command();
    let raw = asked(&mut app, &[A], &[]);
    let deletion: Value = serde_json::from_str(&raw[0]).unwrap_or_else(|err| panic!("{err}"));
    let id = deletion["id"].as_str().unwrap_or_default().to_owned();
    assert!(app.home.questions.asks.contains_key(&id));
    app.home_reset();
    assert_eq!(app.notice(), Some("Delete status unknown"));
    assert!(!app.home.questions.asks.contains_key(&id));
    assert_eq!(app.outbox.waiting(&id), None);
}

#[test]
fn the_second_commands_close_ids_are_its_stop_tags() {
    let mut app = attached_second_command();
    let raw = asked(&mut app, &[A], &[A]);
    let lines: Vec<Value> = raw
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let close_id = closes(&lines)[0]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert_eq!(generation(&app), 2);
    assert_eq!(app.delete_waiting_close_ids(), Some(vec![close_id]));
}

#[test]
fn a_failed_delete_fold_settles_by_its_carried_id() {
    let mut app = attached();
    let _raw = asked(&mut app, &[A], &[A]);
    // The exit lands: the delete goes out with the confirmed set, its
    // id paired at the mixer.
    let lines: Vec<String> = app.on_line(left(A, "exited"));
    assert_eq!(lines.len(), 1);
    let carried: String = serde_json::from_str::<Value>(&lines[0])
        .ok()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .expect("delete id");
    // Tamper with the delete's JSON id, then pair the tampered line as
    // a builder whose line and id diverge would: settlement must follow
    // the carried id, never the line's JSON.
    let tampered = lines[0].replacen(&carried, "c_tampered", 1);
    assert_ne!(tampered, lines[0]);
    app.outbox
        .note_hub_sent(&contract::CommandId(carried), &tampered);
    app.write_failed(&[tampered]);
    let texts: Vec<String> = app
        .notices()
        .into_iter()
        .map(|line| match line {
            crate::app::NoticeLine::Notice { text, .. } => text,
            crate::app::NoticeLine::More(count) => format!("{count} more"),
        })
        .collect();
    assert!(
        texts.iter().any(|text| text == "Delete status unknown"),
        "{texts:?}"
    );
}

#[test]
fn a_failed_delete_confirm_settles_by_its_carried_id() {
    let mut app = attached();
    // The question confirms with nothing held: the delete goes out
    // tracked, and the delete waits for its answer.
    let lines = asked(&mut app, &[A], &[]);
    assert_eq!(lines.len(), 1);
    let carried: String = serde_json::from_str::<Value>(&lines[0])
        .ok()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .expect("delete id");
    // Tamper with the delete's JSON id: the failure must settle by the
    // carried id, never by parsing the tampered line.
    let tampered = lines[0].replacen(&carried, "c_tampered", 1);
    assert_ne!(tampered, lines[0]);
    let sent = crate::app::Sent {
        id: contract::CommandId(carried),
        line: tampered,
    };
    app.write_failed_tracked(std::slice::from_ref(&sent));
    let texts: Vec<String> = app
        .notices()
        .into_iter()
        .map(|line| match line {
            crate::app::NoticeLine::Notice { text, .. } => text,
            crate::app::NoticeLine::More(count) => format!("{count} more"),
        })
        .collect();
    assert!(
        texts.iter().any(|text| text == "Delete status unknown"),
        "{texts:?}"
    );
}
