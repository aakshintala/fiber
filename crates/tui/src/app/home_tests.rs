//! Tests for home's state on the app: when home draws, and what `start`
//! names.

use super::{App, Effect};
use crate::app::Waiting;
use crate::app::outbox::RecentAsk;
use crate::app::testkit::home_rows as rows;
use crate::app::testkit::{SENDER, hello, home_with, sender_status};
use crate::home::{Chip, Header, Launch, ListLine, PickerScreen, Spot, TypedScreen};
use crate::keys::{Edit, Key};
use crate::keys::{Mouse, MouseKind};
use crate::link::Line;
use crate::local_time::{new_york, turn_started_at};
use contract::ErrorCode;
use contract::SessionId;
use contract::clock::Clock;
use contract::{HubEventKind, events::EventKind};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

use crate::Configure;
use crate::configure_fake::Fake;

/// The launch home opens: local /w with the model chip set.
fn launch() -> Launch {
    crate::app::testkit::launch()
}

/// A `permission_requested` review, which opens the approval panel.
fn review() -> Line {
    Line::Session({
        let mut envelope = crate::app::testkit::envelope(
            "s_aaaaaaaaaaaaaaaa",
            "permission_requested",
            serde_json::json!({
                "request_id": "r_1", "effects": ["executes"], "reversible": true,
                "step": "review", "rule": {"subject": "npm test", "prefix": "npm test"},
            }),
        );
        envelope.action_id = Some(contract::ActionId("a_1".to_owned()));
        envelope
    })
}

#[test]
fn home_renderer_input_projects_source_values_without_terminal_state() {
    let app = home_with(80, 24, launch());
    let mut screen = app.home_screen().unwrap();

    let initial = screen.renderer_input(false, 0).value;
    assert!(initial.get("picker").is_none());
    assert!(initial.get("question").is_none());
    assert!(initial["header"].get("spend").is_none());

    screen.header = Header {
        counts: vec![(crate::theme::Role::Muted, "2 idle".into())],
        spend: Some("$3.00".into()),
    };
    screen.chips = vec![Chip {
        spot: Some(Spot::Workspace),
        dim: false,
        text: "[/w]".into(),
        session_mark: false,
    }];
    screen.list = vec![ListLine::Live {
        key: 7,
        number: Some(2),
        glyph: "⠋".into(),
        name: "worker".into(),
        word: "working",
        tone: crate::theme::Role::Muted,
        since: "must not reach Lua".into(),
        stop: true,
        id: "s_123".into(),
        turns: Some(4),
        branch: Some("main".into()),
        spend: "$1.00".into(),
        context: Some(50),
        wait: None,
    }];
    screen.picker = Some(PickerScreen {
        forking: false,
        escapes: true,
        recents: vec!["/recent".into()],
        focus: None,
        typed: Some(TypedScreen {
            text: "/rec".into(),
            completions: vec!["/recent".into()],
            missing: false,
        }),
    });
    screen.question = Some("delete worker?".into());
    screen.question_import = true;
    screen.question_scroll = 3;
    screen.logo = crate::graphics::logo::Shown::Kitty;

    let input = screen.renderer_input(true, 0);
    let value = &input.value;
    assert!(input.flat);
    assert_eq!(value["flat"], true);
    assert_eq!(
        value["header"]["counts"][0],
        json!({"role":"muted", "text":"2 idle"})
    );
    assert_eq!(value["header"]["spend"], "$3.00");
    assert_eq!(value["chips"][0]["spot"], "workspace");
    assert_eq!(value["list"][0]["number"], 2);
    assert!(value["list"][0].get("age").is_none());
    assert!(value["list"][0].get("since").is_none());
    assert!(value.get("logo").is_none());
    assert!(value["picker"].get("focus").is_none());
    assert_eq!(value["picker"]["typed"]["text"], "/rec");
    assert_eq!(value["question_import"], true);
    assert_eq!(value["question_scroll"], 3);
    let original_key = input.key("home");
    let ListLine::Live { since, .. } = &mut screen.list[0] else {
        panic!("the renderer input has one live row")
    };
    *since = "a later elapsed value".into();
    let refreshed = screen.renderer_input(true, 0);
    assert_eq!(refreshed.value, input.value);
    assert_ne!(refreshed.key("home"), original_key);
}

#[test]
fn remote_home_ignores_the_launch_project_in_sections_and_row_text() {
    let mut app = home_with(80, 24, launch());
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Remote {
            hub: "box".to_owned(),
        };
        test_value
    });
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "first",
        "/a",
        "other",
        json!({"state":"idle"}),
    ));
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        "second",
        "/b",
        "sentinel-project",
        json!({"state":"idle"}),
    ));
    let screen = app.home_screen().unwrap();
    let heads: Vec<_> = screen
        .list
        .iter()
        .filter_map(|line| {
            if let crate::home::ListLine::Head { name, .. } = line {
                Some(name.as_str())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(heads, ["a", "b"]);
    let row = app.home.sessions.all()[1].key;
    let text = app.home_text(Spot::Entry(row)).unwrap();
    assert!(text.ends_with("  b"), "{text}");
    assert!(!text.contains("sentinel-project"));
}

#[test]
fn remote_project_of_uses_newest_status_then_first_row_on_ties() {
    for (first_since, second_since, expected) in [(1, 2, "q"), (2, 1, "p"), (2, 2, "p")] {
        let mut app = home_with(80, 24, launch());
        for (id, project, since) in [
            ("s_aaaaaaaaaaaaaaaa", "p", first_since),
            ("s_bbbbbbbbbbbbbbbb", "q", second_since),
        ] {
            let mut row = live(id, project, "/remote", project, json!({"state":"idle"}));
            if let Line::Session(envelope) = &mut row {
                envelope.payload.insert("since".to_owned(), json!(since));
            }
            app.on_line(row);
        }
        let sessions = &app.home.sessions;
        assert_eq!(sessions.project_of("/remote"), Some(expected));
        assert_eq!(sessions.project_of("/elsewhere"), None);
    }
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    app.on_line(accepted(
        &recent,
        json!({"sessions":[exited_in("s_aaaaaaaaaaaaaaaa", "old", "/remote", "p")]}),
    ));
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        "new",
        "/remote",
        "q",
        json!({"state":"idle"}),
    ));
    assert_eq!(app.home.sessions.project_of("/remote"), Some("q"));
    for absent_first in [false, true] {
        let mut sessions = crate::home::Sessions::default();
        let make = |id: &str, project: &str| {
            let Line::Session(envelope) =
                live(id, project, "/remote", project, json!({"state":"idle"}))
            else {
                unreachable!()
            };
            crate::home::from_status(&envelope)
        };
        let mut absent = make("s_aaaaaaaaaaaaaaaa", "absent");
        absent.status = None;
        let present = make("s_bbbbbbbbbbbbbbbb", "present");
        if absent_first {
            sessions.status(absent);
            sessions.status(present);
        } else {
            sessions.status(present);
            sessions.status(absent);
        }
        assert_eq!(sessions.project_of("/remote"), Some("present"));
    }
}

#[test]
fn a_new_app_with_a_session_draws_the_conversation_screen() {
    let mut app = App::new(PathBuf::from("/w"));
    assert!(app.on_home());
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    assert!(!app.on_home());
    assert!(app.home_screen().is_none());
}

#[test]
fn an_attached_app_draws_the_conversation_screen() {
    let mut app = home_with(80, 24, launch());
    assert!(app.on_home());
    assert!(app.home_screen().is_some());
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    assert!(!app.on_home());
    assert!(app.home_screen().is_none());
}

#[test]
fn the_zone_survives_a_session_switch() {
    let mut app = home_with(80, 24, launch());
    app.set_zone(new_york());
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app.go_home();
    app.attach(contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned()));
    // 2026-10-08T14:15Z, 10:15 in New York.
    app.on_line(turn_started_at("s_bbbbbbbbbbbbbbbb", "go", 1791468900000));
    let texts: Vec<String> = app.lines().iter().map(ToString::to_string).collect();
    assert_eq!(
        texts,
        vec![
            "".to_owned(),
            "▄▄▄▄▄".to_owned(),
            " go ▐".to_owned(),
            "▀▀▀▀▀".to_owned(),
            "you 10:15 ".to_owned(),
            "".to_owned()
        ]
    );
}

#[test]
fn a_named_recent_row_seeds_the_sender_label_and_a_statusless_row_keeps_it() {
    let mut app = home_with(80, 24, launch());
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    let lines: Vec<Value> = commands(app.on_line(hello()));
    let recent = lines
        .iter()
        .find(|line| line["command"] == "recent")
        .and_then(|line| line["id"].as_str())
        .unwrap_or_else(|| panic!("recent id: {lines:?}"))
        .to_owned();
    // The unscoped `recent` answer's row carries the sender's last
    // status, which named it: an exited sender still labels by its
    // actual name (`docs/tui.md`, "Turns").
    let named_row = json!({
        "session_id": "s_bbbbbbbbbbbbbbbb", "ts": 0, "project": "other",
        "workspace": "/o", "name": "worker", "how": "exited",
        "status": {
            "name": "worker", "named": true, "workspace": "/o", "project": "other",
            "state": "idle",
            "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2},
                "cost": 0.0, "subscription_cost": 0.0},
            "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
        },
    });
    let out = app.on_line(accepted(&recent, json!({"sessions": [named_row]})));
    let scoped: Vec<Value> = commands(out)
        .into_iter()
        .filter(|line| line["command"] == "recent" && !is_archived(line))
        .collect();
    // A project that first appears earns one scoped `recent` ask
    // (`docs/tui.md`, "Home", "The session list"); the archived ask
    // rides beside it.
    assert_eq!(scoped.len(), 1, "the new project earns one scoped ask");
    app.on_line(turn_with_sender_message("s_aaaaaaaaaaaaaaaa"));
    let texts: Vec<String> = app.lines().iter().map(ToString::to_string).collect();
    assert!(
        texts.iter().any(|line| line.contains("worker · ")),
        "the seeded name labels the message: {texts:?}"
    );
    // The scoped answer's row carries no status: the learned name stays.
    let id = scoped[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("scoped id: {scoped:?}"))
        .to_owned();
    let bare_row = json!({
        "session_id": "s_bbbbbbbbbbbbbbbb", "ts": 0, "project": "other",
        "workspace": "/o", "name": "worker", "how": "exited",
    });
    app.on_line(accepted(&id, json!({"sessions": [bare_row], "total": 1})));
    let texts: Vec<String> = app.lines().iter().map(ToString::to_string).collect();
    assert!(
        texts.iter().any(|line| line.contains("worker · ")),
        "the learned name survives a statusless row: {texts:?}"
    );
}

#[test]
fn a_feed_status_names_the_sender_only_when_it_is_named() {
    let mut app = home_with(80, 24, launch());
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app.on_line(hello());
    app.on_line(turn_with_sender_message("s_aaaaaaaaaaaaaaaa"));
    let texts =
        |app: &App| -> Vec<String> { app.lines().iter().map(ToString::to_string).collect() };
    // Home lists the sender by its first prompt, which never labels it.
    app.on_line(sender_status("first prompt row", false));
    let shown = texts(&app);
    assert!(
        shown
            .iter()
            .any(|line| line.contains(&format!("{SENDER} · "))),
        "an unnamed status labels by id: {shown:?}"
    );
    assert!(
        !shown.iter().any(|line| line.contains("first prompt row")),
        "{shown:?}"
    );
    app.on_line(sender_status("worker", true));
    let shown = texts(&app);
    assert!(
        shown.iter().any(|line| line.contains("worker · ")),
        "a named status labels by name: {shown:?}"
    );
    // The latest status wins: one that is no longer named drops it.
    app.on_line(sender_status("first prompt row", false));
    let shown = texts(&app);
    assert!(
        shown
            .iter()
            .any(|line| line.contains(&format!("{SENDER} · "))),
        "the id labels again: {shown:?}"
    );
}

#[test]
fn an_unnamed_home_row_with_a_display_name_still_labels_by_sender_id() {
    let mut app = home_with(80, 24, launch());
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    let lines: Vec<Value> = commands(app.on_line(hello()));
    let recent = lines
        .iter()
        .find(|line| line["command"] == "recent")
        .and_then(|line| line["id"].as_str())
        .unwrap_or_else(|| panic!("recent id: {lines:?}"))
        .to_owned();
    // The row's status carries a display name but does not name the
    // sender: only an actual name labels it, so the message falls back
    // to the sender id (`docs/tui.md`, "Turns").
    let unnamed_row = json!({
        "session_id": "s_bbbbbbbbbbbbbbbb", "ts": 0, "project": "other",
        "workspace": "/o", "name": "worker", "how": "exited",
        "status": {
            "name": "first prompt row", "named": false, "workspace": "/o", "project": "other",
            "state": "idle",
            "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2},
                "cost": 0.0, "subscription_cost": 0.0},
            "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
        },
    });
    let out = app.on_line(accepted(&recent, json!({"sessions": [unnamed_row]})));
    let scoped: Vec<Value> = commands(out)
        .into_iter()
        .filter(|line| line["command"] == "recent" && !is_archived(line))
        .collect();
    // A project that first appears earns one scoped `recent` ask
    // (`docs/tui.md`, "Home", "The session list"); the archived ask
    // rides beside it.
    assert_eq!(scoped.len(), 1, "the new project earns one scoped ask");
    app.on_line(turn_with_sender_message("s_aaaaaaaaaaaaaaaa"));
    let texts: Vec<String> = app.lines().iter().map(ToString::to_string).collect();
    assert!(
        texts
            .iter()
            .any(|line| line.contains(&format!("{SENDER} · "))),
        "the sender id labels the message: {texts:?}"
    );
    assert!(
        !texts.iter().any(|line| line.contains("first prompt row")),
        "an unnamed status names nothing: {texts:?}"
    );
}

/// A `turn_started` in `session` carrying the sender's message beside
/// the driver's.
fn turn_with_sender_message(session: &str) -> Line {
    Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::TurnStarted,
            contract::SessionId(session.to_owned()),
            0,
            None,
            None,
            None,
            serde_json::json!({"input": [
                        {"type": "message", "source": "driver", "content": [{"type": "text", "text": "go"}]},
                        {"type": "message", "source": "session", "from_session_id": "s_bbbbbbbbbbbbbbbb",
                         "content": [{"type": "text", "text": "please check"}]},
                    ]})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
        )
    })
}

#[test]
fn the_key_map_draws_over_home() {
    let mut app = home_with(80, 24, launch());
    app.open_keymap();
    assert!(!app.on_home());
    assert!(app.home_screen().is_none());
}

#[test]
fn an_approval_panel_draws_over_home() {
    let mut app = home_with(80, 24, launch());
    app.on_line(review());
    assert!(app.panel().is_some());
    assert!(!app.on_home());
    assert!(app.home_screen().is_none());
}

/// A hub `command_accepted` for `id` with `result`.
fn accepted(id: &str, result: serde_json::Value) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandAccepted,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: [
            (
                "command_id".to_owned(),
                serde_json::Value::String(id.to_owned()),
            ),
            ("result".to_owned(), result),
        ]
        .into_iter()
        .collect(),
    })
}

/// A hub `command_rejected` for `id` with `message`.
fn refused(id: &str, message: &str) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: [
            (
                "command_id".to_owned(),
                serde_json::Value::String(id.to_owned()),
            ),
            (
                "code".to_owned(),
                serde_json::Value::String("invalid_arguments".to_owned()),
            ),
            (
                "message".to_owned(),
                serde_json::Value::String(message.to_owned()),
            ),
        ]
        .into_iter()
        .collect(),
    })
}

/// A `session_status` for `session`, idle and named.
fn status(session: &str) -> Line {
    crate::app::testkit::status(session)
}

/// A `session_status` for `session` whose hub accepted `close`: the row
/// stays live until its turn finishes.
fn closing(session: &str) -> Line {
    let mut line = status(session);
    let Line::Session(envelope) = &mut line else {
        panic!("session line");
    };
    envelope
        .payload
        .insert("closing".to_owned(), serde_json::Value::Bool(true));
    line
}

/// A `turn_started` for `session` with one message.
fn turn_started(session: &str) -> Line {
    Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::TurnStarted,
            contract::SessionId(session.to_owned()),
            0,
            None,
            None,
            None,
            serde_json::json!({"input": [{"type": "message",
                        "source": "driver",
                        "content": [{"type": "text", "text": "hi"}]}]})
            .as_object()
            .cloned()
            .unwrap_or_default(),
        )
    })
}

/// A `turn_started` for `session`, answering the `commands` it asks for
/// with no rows: a turn start may change the runnable set, so the
/// terminal asks again at each one.
fn turn_started_answered(app: &mut App, session: &str) {
    let asked = commands(app.on_line(turn_started(session)));
    // `docs/tui.md`, "Slash commands": one `commands` request per `turn_started` (`docs/testing.md`, "Event streams").
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["command"], "commands");
    let id = asked[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("commands id"));
    let answer = Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::CommandAccepted,
            contract::SessionId(session.to_owned()),
            0,
            None,
            None,
            None,
            serde_json::json!({"command_id": id, "result": {"commands": []}})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        )
    });
    assert!(app.on_line(answer).is_empty());
}

/// Parses outgoing command lines.
fn commands(lines: Vec<String>) -> Vec<serde_json::Value> {
    lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}")))
        .collect()
}

/// Every listed row's line, drawn or not: what the feed and `recent` folded.
fn listed(app: &App) -> Vec<String> {
    app.home
        .sessions
        .all()
        .iter()
        .map(|row| crate::home::line(row, app.home.launch_project()))
        .collect()
}

#[test]
fn home_screen_header_counts_follow_the_state_order() {
    let mut app = home_with(80, 24, launch());
    app.on_line(live("s_wait", "waiting", "/w", "-w", json!({"state":"waiting", "waiting":{"request_id":"r_1", "kind":"approval", "summary":"approve"}})));
    app.on_line(live(
        "s_work",
        "working",
        "/other",
        "-other",
        json!({"state":"streaming"}),
    ));
    app.on_line(live(
        "s_retry",
        "retrying",
        "/w",
        "-w",
        json!({"state":"retrying"}),
    ));
    app.on_line(live(
        "s_crash",
        "crashed",
        "/w",
        "-w",
        json!({"state":"idle"}),
    ));
    app.on_line(left("s_crash", "crashed"));
    app.on_line(live(
        "s_ready",
        "ready",
        "/w",
        "-w",
        json!({"state":"idle"}),
    ));
    let screen = app.home_screen().unwrap();
    assert_eq!(
        screen
            .header
            .counts
            .iter()
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>(),
        [
            "1 waiting on you",
            "1 working",
            "1 retrying",
            "1 crashed",
            "1 ready"
        ]
    );
    assert_eq!(screen.header.spend.as_deref(), Some("$0.00 live"));
}

#[test]
fn a_recent_crashed_row_counts_in_the_header() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    app.on_line(accepted(
        &recent,
        json!({"sessions": [crashed("s_aaaaaaaaaaaaaaaa", "dead work")]}),
    ));

    let screen = app.home_screen().unwrap();
    assert_eq!(
        screen
            .header
            .counts
            .iter()
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>(),
        ["1 crashed"]
    );
    assert!(screen.list.iter().any(|line| matches!(
        line,
        ListLine::Exited { id, .. } if id == "s_aaaaaaaaaaaaaaaa"
    )));
}

#[test]
fn home_screen_header_says_no_sessions_yet_without_live_rows() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    answer_recent(&mut app, &recent, &[("s_old", "exited")]);
    let screen = app.home_screen().unwrap();
    assert!(screen.header.counts.is_empty());
    assert_eq!(screen.header.spend, None);
    assert!(!screen.empty);
}

#[test]
fn section_header_counts_live_spend_and_waiting() {
    let mut app = home_with(80, 24, launch());
    app.on_line(live("s_wait", "waiting", "/w", "-w", json!({"state":"waiting", "waiting":{"request_id":"r_1", "kind":"approval", "summary":"approve"}, "spend":{"tokens":{"input":1,"cache_read":0,"cache_write":{},"output":2},"cost":1.25,"subscription_cost":0.0}})));
    app.on_line(live("s_other", "other", "/w", "-w", json!({"state":"streaming", "spend":{"tokens":{"input":1,"cache_read":0,"cache_write":{},"output":2},"cost":0.10,"subscription_cost":0.0}})));
    let screen = app.home_screen().unwrap();
    let crate::home::ListLine::Head {
        live,
        spend,
        waiting,
        ..
    } = &screen.list[0]
    else {
        panic!("project head")
    };
    assert_eq!((*live, spend.as_str(), *waiting), (2, "$1.35", 1));
}

#[test]
fn the_header_spend_is_the_sum_of_the_live_rows() {
    let mut app = home_with(80, 24, launch());
    app.on_line(live("s_a", "a", "/w", "-w", json!({"state":"streaming", "spend":{"tokens":{"input":1,"cache_read":0,"cache_write":{},"output":2},"cost":1.25,"subscription_cost":0.0}})));
    app.on_line(live("s_b", "b", "/other", "-other", json!({"state":"idle", "spend":{"tokens":{"input":1,"cache_read":0,"cache_write":{},"output":2},"cost":2.10,"subscription_cost":0.0}})));
    assert_eq!(
        app.home_screen().unwrap().header.spend.as_deref(),
        Some("$3.35 live")
    );
}

#[test]
fn hello_sends_feed_then_recent_once() {
    let mut app = home_with(80, 24, launch());
    let lines = commands(app.on_line(hello()));
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["command"], "feed");
    assert_eq!(lines[1]["command"], "recent");
    assert_eq!(lines[1]["args"], json!({}));
    assert_ne!(lines[0]["id"], lines[1]["id"]);
}

#[test]
fn no_feed_before_hello_and_none_on_a_refused_schema() {
    let mut app = home_with(80, 24, launch());
    assert!(app.on_line(status("s_aaaaaaaaaaaaaaaa")).is_empty());
    let mut newer = hello();
    if let Line::Hub(hello) = &mut newer {
        hello.schema_version = contract::SCHEMA_VERSION + 1;
    }
    assert!(app.on_line(newer).is_empty());
    assert_eq!(rows(&app), ["✓  fix the parser"]);
}

#[test]
fn a_status_after_hello_queues_one_scoped_ask() {
    let mut app = home_with(80, 24, launch());
    app.on_line(hello());
    let lines = commands(app.on_line(status("s_aaaaaaaaaaaaaaaa")));
    // `docs/tui.md`, "The session list" (one ask of each in flight per
    // project); this test pins the exited ask's shape.
    let lines: Vec<Value> = lines
        .into_iter()
        .filter(|line| !is_archived(line))
        .collect();
    assert_eq!(lines.len(), 1);
    // `docs/invocation.md`, "What the hub speaks" (recent command).
    assert_eq!(lines[0]["command"], "recent");
    // `docs/tui.md`, "The session list" (scoped ask carries the project's key).
    assert_eq!(lines[0]["args"]["project"], "-w");
    assert!(lines[0]["args"].get("before").is_none());
    assert_eq!(rows(&app), ["✓  fix the parser"]);
}

#[test]
fn a_recent_answer_for_an_older_id_changes_nothing() {
    let mut app = home_with(80, 24, launch());
    let lines = commands(app.on_line(hello()));
    let recent = lines[1]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("recent id"));
    // An answer for an id that is not the latest `recent`: nothing folds.
    assert!(
        app.on_line(accepted("c_deadbeefdeadbeef", json!({"sessions": []})))
            .is_empty()
    );
    assert!(rows(&app).is_empty());
    app.on_line(accepted(
        recent,
        json!({"sessions": [{
            "session_id": "s_aaaaaaaaaaaaaaaa",
            "ts": 0,
            "project": "-w",
            "workspace": "/w",
            "name": "old work",
            "how": "exited",
        }]}),
    ));
    assert_eq!(rows(&app), ["○  old work"]);
}

#[test]
fn a_rejected_feed_is_one_notice() {
    let mut app = home_with(80, 24, launch());
    let lines = commands(app.on_line(hello()));
    let feed = lines[0]["id"].as_str().unwrap_or_else(|| panic!("feed id"));
    assert!(app.on_line(refused(feed, "no feed")).is_empty());
    assert_eq!(app.notice(), Some("no feed"));
    assert!(rows(&app).is_empty());
}

#[test]
fn session_status_for_the_attached_session_still_reaches_the_conversation() {
    let mut app = home_with(80, 24, launch());
    app.on_line(hello());
    let now = fakes::clock::FakeClock::new().now();
    for ch in "hi".chars() {
        app.on_key(Key::Char(ch), now);
    }
    let crate::app::Effect::SendTracked(sents) = app.on_key(Key::Enter, now) else {
        panic!("Enter sends the start");
    };
    let start = commands(sents.into_iter().map(|sent| sent.line).collect());
    let id = start[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("start id"));
    app.on_line(accepted(id, json!({"session_id": "s_aaaaaaaaaaaaaaaa"})));
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some("s_aaaaaaaaaaaaaaaa")
    );
    // The status folds into the rows, and passes through to the
    // conversation below, queuing its project's scoped asks beside it.
    let queued = commands(app.on_line(status("s_aaaaaaaaaaaaaaaa")));
    // `docs/tui.md`, "The session list" (one ask of each in flight per
    // project); this test pins the exited ask.
    let queued: Vec<Value> = queued
        .into_iter()
        .filter(|line| !is_archived(line))
        .collect();
    assert_eq!(queued.len(), 1);
    // `docs/tui.md`, "The session list" (scoped ask carries the project's key).
    assert_eq!(queued[0]["args"]["project"], "-w");
    assert_eq!(listed(&app), ["✓  fix the parser"]);
    turn_started_answered(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert!(
        app.lines()
            .iter()
            .any(|line| line.to_string().contains("hi"))
    );
}

#[test]
fn an_attention_line_changes_nothing() {
    let mut app = home_with(80, 24, launch());
    app.on_line(hello());
    let attention = Line::Hub(contract::HubLine {
        kind: HubEventKind::Attention,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({"session_id": "s_aaaaaaaaaaaaaaaa"})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    });
    assert!(app.on_line(attention).is_empty());
    assert!(rows(&app).is_empty());
    assert_eq!(app.notice(), None);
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

#[test]
fn answers_and_a_left_fill_and_mark_the_list() {
    let mut app = home_with(80, 24, launch());
    let lines = commands(app.on_line(hello()));
    let feed = lines[0]["id"].as_str().unwrap_or_else(|| panic!("feed id"));
    let recent = lines[1]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("recent id"));
    // The feed's own answer carries no rows.
    assert!(app.on_line(accepted(feed, json!({}))).is_empty());
    assert!(rows(&app).is_empty());
    app.on_line(status("s_aaaaaaaaaaaaaaaa"));
    assert_eq!(rows(&app), ["✓  fix the parser"]);
    // `session_left` marks the row in place; one for an unknown session
    // changes nothing.
    assert!(app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited")).is_empty());
    assert!(
        app.on_line(left("s_bbbbbbbbbbbbbbbb", "crashed"))
            .is_empty()
    );
    assert_eq!(rows(&app), ["○  fix the parser"]);
    // The recent page fills the exited rows after the feed rows.
    app.on_line(accepted(
        recent,
        json!({"sessions": [{
            "session_id": "s_bbbbbbbbbbbbbbbb",
            "ts": 0,
            "project": "-w",
            "workspace": "/w",
            "name": "old work",
            "how": "crashed",
        }]}),
    ));
    assert_eq!(rows(&app), ["○  fix the parser", "○  old work"]);
}

#[test]
fn a_left_with_an_unknown_how_changes_nothing() {
    let mut app = home_with(80, 24, launch());
    app.on_line(hello());
    app.on_line(status("s_aaaaaaaaaaaaaaaa"));
    let left = Line::Hub(contract::HubLine {
        kind: HubEventKind::SessionLeft,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({
            "session_id": "s_aaaaaaaaaaaaaaaa", "how": "vanished"})
        .as_object()
        .cloned()
        .unwrap_or_default(),
    });
    assert!(app.on_line(left).is_empty());
    assert_eq!(rows(&app), ["✓  fix the parser"]);
}

/// A resumed session folds its log, so its first status can carry the
/// same `since` as the one it held when it crashed. That status, written
/// later by a new process, still means the session is live
/// (`docs/tui.md`, "The rail").
#[test]
fn a_resumed_crashed_session_is_live_before_its_next_turn() {
    let mut app = home_with(80, 24, launch());
    app.on_line(hello());
    app.on_line(status("s_aaaaaaaaaaaaaaaa"));
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "crashed"));
    assert_eq!(rows(&app), ["✗  fix the parser"]);
    let mut resumed = crate::app::testkit::status_with_state("s_aaaaaaaaaaaaaaaa", "idle");
    resumed.ts = 1;
    app.on_line(Line::Session(resumed));
    assert_eq!(rows(&app), ["✓  fix the parser"]);
}

/// The `full` subscription's copy of a status written before the crash can
/// arrive after the hub's `session_left`: the session is still dead.
#[test]
fn a_late_copy_of_a_status_leaves_the_crashed_session_crashed() {
    let mut app = home_with(80, 24, launch());
    app.on_line(hello());
    app.on_line(status("s_aaaaaaaaaaaaaaaa"));
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "crashed"));
    app.on_line(status("s_aaaaaaaaaaaaaaaa"));
    assert_eq!(rows(&app), ["✗  fix the parser"]);
}

/// A resume the hub refuses sends no status, so the row stays crashed.
#[test]
fn a_crashed_session_whose_resume_fails_stays_crashed() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(status("s_aaaaaaaaaaaaaaaa"));
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "crashed"));
    let lines = open_first(&mut app);
    assert_eq!(lines[0]["command"], "subscribe");
    let id = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("summary id"));
    app.on_line(hub_refused(id, "io_failed", "the session could not start"));
    assert_eq!(
        rows(&app),
        ["✗  fix the parser  the session could not start"]
    );
}

/// A live row whose latest status accepted `close` stays on home as a
/// CLOSING row with no ⌥N, while other live rows keep their start order
/// and numbers (`docs/tui.md`, "The session list").
#[test]
fn a_closing_row_shows_closing_with_no_number() {
    let mut app = home_with(80, 24, launch());
    app.on_line(hello());
    app.on_line(status("s_aaaaaaaaaaaaaaaa"));
    app.on_line(closing("s_bbbbbbbbbbbbbbbb"));
    let mut live = app
        .home_screen()
        .unwrap_or_else(|| panic!("home screen"))
        .list
        .into_iter()
        .filter_map(|line| match line {
            ListLine::Live {
                word,
                tone,
                number,
                id,
                ..
            } => Some((id, word, tone, number)),
            ListLine::Head { .. }
            | ListLine::ExitedHead { .. }
            | ListLine::Exited { .. }
            | ListLine::More { .. }
            | ListLine::ArchivedHead { .. } => None,
        });
    assert_eq!(
        live.next(),
        Some((
            "s_aaaaaaaaaaaaaaaa".to_owned(),
            "READY",
            crate::theme::Role::Muted,
            Some(1)
        )),
        "the live row keeps its number"
    );
    assert_eq!(
        live.next(),
        Some((
            "s_bbbbbbbbbbbbbbbb".to_owned(),
            "CLOSING",
            crate::theme::Role::Muted,
            None
        )),
        "the closing row reads CLOSING with no number"
    );
    assert!(live.next().is_none());
}

#[test]
fn start_names_the_launch_workspace() {
    let mut app = home_with(80, 24, launch());
    app.on_line(hello());
    let now = fakes::clock::FakeClock::new().now();
    for ch in "hi".chars() {
        app.on_key(Key::Char(ch), now);
    }
    let crate::app::Effect::SendTracked(sents) = app.on_key(Key::Enter, now) else {
        panic!("Enter sends the start");
    };
    assert_eq!(sents.len(), 1);
    let line: serde_json::Value =
        serde_json::from_str(&sents[0].line).unwrap_or_else(|err| panic!("start: {err}"));
    assert_eq!(line["command"], "start");
    assert_eq!(line["args"]["workspace"], "/w");
    assert!(line["args"].get("content").is_none());
    // The placeholder goes with the first prompt.
    assert!(app.home_screen().is_some_and(|screen| !screen.placeholder));
}

/// The keys of the rows home draws, in order.
fn keys(app: &App) -> Vec<u64> {
    app.home_screen()
        .map(|screen| {
            crate::home::home_test_rows(&screen)
                .into_iter()
                .map(|(key, _)| key)
                .collect()
        })
        .unwrap_or_default()
}

/// The drawn `More` row's key for `project`: the first hidden loaded
/// row when one hides, else the key the total path assigned.
fn more_key(app: &App, project: &str) -> Option<u64> {
    let home = &app.home;
    app.home_screen()?
        .list
        .into_iter()
        .find_map(|line| match line {
            ListLine::More { key, .. } => {
                (home.sessions.by_key(key)?.project == project).then_some(key)
            }
            ListLine::Head { .. }
            | ListLine::Live { .. }
            | ListLine::ExitedHead { .. }
            | ListLine::Exited { .. }
            | ListLine::ArchivedHead { .. } => None,
        })
}

/// Opens the row with `key`, with the parsed lines going out.
fn open(app: &mut App, key: u64) -> Vec<Value> {
    match app.home_click(Spot::Entry(key)) {
        Effect::Send(lines) => lines
            .iter()
            .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}")))
            .collect(),
        Effect::SendTracked(sents) => sents
            .iter()
            .map(|sent| {
                let line = &sent.line;
                serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}"))
            })
            .collect(),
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
        | Effect::OpenFile(_) => panic!("opening sends"),
    }
}

/// A live `session_status` for `session`, named `name`, in `workspace` of
/// `project`, in `state`.
fn live(session: &str, name: &str, workspace: &str, project: &str, state: Value) -> Line {
    let mut payload = json!({
        "name": name,
        "workspace": workspace,
        "project": project,
        "started": 0, "calls": 0, "since": 0,
        "spend": {"tokens": {"input": 1, "cache_read": 0,
            "cache_write": {}, "output": 2},
            "cost": 0.0, "subscription_cost": 0.0},
        "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
    });
    for (key, value) in state.as_object().cloned().unwrap_or_default() {
        payload[key] = value;
    }
    Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::SessionStatus,
            contract::SessionId(session.to_owned()),
            0,
            None,
            None,
            None,
            payload.as_object().cloned().unwrap_or_default(),
        )
    })
}

/// A session `command_accepted` for `id` from `session`.
fn session_accepted(session: &str, id: &str) -> Line {
    Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::CommandAccepted,
            contract::SessionId(session.to_owned()),
            0,
            None,
            None,
            None,
            [("command_id".to_owned(), Value::String(id.to_owned()))]
                .into_iter()
                .collect(),
        )
    })
}

/// A session `command_rejected` for `id` from `session`, with `code` and
/// `message`.
fn session_refused(session: &str, id: &str, code: &str, message: &str) -> Line {
    Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::CommandRejected,
            contract::SessionId(session.to_owned()),
            0,
            None,
            None,
            None,
            [
                ("command_id".to_owned(), Value::String(id.to_owned())),
                ("code".to_owned(), Value::String(code.to_owned())),
                ("message".to_owned(), Value::String(message.to_owned())),
            ]
            .into_iter()
            .collect(),
        )
    })
}

/// A hub `command_rejected` for `id`, with `code` and `message`.
fn hub_refused(id: &str, code: &str, message: &str) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: [
            ("command_id".to_owned(), Value::String(id.to_owned())),
            ("code".to_owned(), Value::String(code.to_owned())),
            ("message".to_owned(), Value::String(message.to_owned())),
        ]
        .into_iter()
        .collect(),
    })
}

/// One exited `recent` row for `session`.
fn exited(session: &str, name: &str) -> Value {
    json!({
        "session_id": session,
        "ts": 0,
        "project": "-w",
        "workspace": "/w",
        "name": name,
        "how": "exited",
    })
}

/// One exited recent row in `workspace` and `project`.
fn exited_in(session: &str, name: &str, workspace: &str, project: &str) -> Value {
    json!({
        "session_id": session,
        "ts": 0,
        "project": project,
        "workspace": workspace,
        "name": name,
        "how": "exited",
    })
}

/// Answers `recent` with exited rows for `sessions`: the scoped fan-out
/// lines, if any.
fn answer_recent(app: &mut App, recent: &str, sessions: &[(&str, &str)]) -> Vec<String> {
    let result = json!({"sessions": sessions
        .iter()
        .map(|(session, name)| exited(session, name))
        .collect::<Vec<_>>()});
    app.on_line(accepted(recent, result))
}

/// Links the app: the feed and recent ids, both waiting for their
/// answers. An open picker's listing goes out beside them.
fn linked(app: &mut App) -> (String, String) {
    let lines: Vec<Value> = commands(app.on_line(hello()))
        .into_iter()
        .filter(|line| line["command"] != "directories")
        .collect();
    assert_eq!(lines.len(), 2);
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

/// Types `text` without pressing Enter.
fn type_text(app: &mut App, text: &str) {
    let now = fakes::clock::FakeClock::new().now();
    for ch in text.chars() {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
}

/// Types `text` and presses Enter.
fn enter_text(app: &mut App, text: &str) -> Effect {
    let now = fakes::clock::FakeClock::new().now();
    for ch in text.chars() {
        app.on_key(Key::Char(ch), now);
    }
    app.on_key(Key::Enter, now)
}

/// Opens the first row home draws, with the parsed lines going out.
fn open_first(app: &mut App) -> Vec<Value> {
    let key = keys(app)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("a row"));
    open(app, key)
}

/// Accepts the opening summary and checks the commands line it releases.
fn accept_summary(app: &mut App, session: &str, ack: &str) {
    let sent = app.on_line(session_accepted(session, ack));
    assert_eq!(sent.len(), 1);
    let commands: Value = serde_json::from_str(&sent[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(commands["command"], "commands");
    assert_eq!(commands["session_id"], session);
}

/// Starts a session from the draft and accepts the start for `session`:
/// the app attached, its `full` subscribe in flight.
fn start_session(app: &mut App, session: &str) -> Vec<Value> {
    let Effect::SendTracked(sents) = enter_text(app, "hi") else {
        panic!("Enter sends the start");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    assert_eq!(lines.len(), 1);
    let start: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("{err}"));
    let out: Vec<Value> = app
        .on_line(accepted(
            start["id"].as_str().unwrap_or_else(|| panic!("start id")),
            json!({"session_id": session}),
        ))
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{err}")))
        .collect();
    assert_eq!(out.len(), 3);
    assert_eq!(out[0]["command"], "subscribe");
    assert_eq!(out[2]["command"], "prompt");
    out
}

#[test]
fn enter_on_a_focused_live_row_subscribes_summary_asks_commands_and_attaches() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        "tidy docs",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    app.drawn(&targets);
    // Focus the second row directly: keyboard traversal now ends at the
    // chip row, while this test checks Enter on a focused live row.
    let row = keys(&app)[1];
    app.focus = Some(crate::mouse::TargetId::Home(Spot::Entry(row)));
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(row)))
    );
    let now = fakes::clock::FakeClock::new().now();
    let Effect::Send(lines) = app.on_key(Key::Enter, now) else {
        panic!("Enter opens the row");
    };
    let lines: Vec<Value> = lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}")))
        .collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "subscribe");
    assert_eq!(lines[0]["session_id"], "s_bbbbbbbbbbbbbbbb");
    assert_eq!(lines[0]["args"]["level"], "summary");
    let ack = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("summary id"));
    accept_summary(&mut app, "s_bbbbbbbbbbbbbbbb", ack);
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some("s_bbbbbbbbbbbbbbbb")
    );
    assert!(!app.on_home());
}

#[test]
fn opening_an_exited_row_sends_the_same_and_the_hub_resumes() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    answer_recent(&mut app, &recent, &[("s_aaaaaaaaaaaaaaaa", "old work")]);
    let lines = open_first(&mut app);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "subscribe");
    assert_eq!(lines[0]["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(lines[0]["args"]["level"], "summary");
    let ack = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("summary id"));
    accept_summary(&mut app, "s_aaaaaaaaaaaaaaaa", ack);
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some("s_aaaaaaaaaaaaaaaa")
    );
}

#[test]
fn a_started_session_is_recorded_full_and_leaving_lowers_it() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    start_session(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    let Effect::Send(lines) = enter_text(&mut app, "/home") else {
        panic!("/home leaves");
    };
    assert_eq!(lines.len(), 1);
    let line: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(line["command"], "subscribe");
    assert_eq!(line["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(line["args"]["level"], "summary");
    assert!(app.on_home());
}

#[test]
fn opening_a_summary_session_sends_no_subscribe_then_raises() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    let started = start_session(&mut app, "s_aaaaaaaaaaaaaaaa");
    let full = started[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("full id"));
    assert!(
        app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", full))
            .is_empty()
    );
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    let Effect::Send(lowering) = enter_text(&mut app, "/home") else {
        panic!("home lowers");
    };
    let lowering: Value = serde_json::from_str(&lowering[0]).unwrap_or_else(|err| panic!("{err}"));
    let ack = lowering["id"]
        .as_str()
        .unwrap_or_else(|| panic!("lowering id"));
    assert!(
        app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", ack))
            .is_empty()
    );
    // The connection holds accepted `summary`, so no subscribe goes out; the
    // `full` raise follows the first frame instead.
    let lines = open_first(&mut app);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "commands");
    let raise: Value = serde_json::from_str(&app.take_raise().unwrap_or_else(|| panic!("a raise")))
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(raise["command"], "subscribe");
    assert_eq!(raise["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(raise["args"]["level"], "full");
    let ack = raise["id"].as_str().unwrap_or_else(|| panic!("raise id"));
    assert!(
        app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", ack))
            .is_empty()
    );
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some("s_aaaaaaaaaaaaaaaa")
    );
}

#[test]
fn opening_a_full_session_sends_summary_then_full() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    answer_recent(&mut app, &recent, &[("s_aaaaaaaaaaaaaaaa", "old work")]);
    let first = open_first(&mut app);
    assert_eq!(first[0]["args"]["level"], "summary");
    // Home during the open, before any answer: the row is not live, so no
    // lowering goes out.
    assert_eq!(enter_text(&mut app, "/home"), Effect::None);
    // The earlier summary is still in flight: commands waits for its
    // acceptance, and a refusal must send no commands.
    let lines = open_first(&mut app);
    assert!(lines.is_empty());
    assert!(app.take_raise().is_none());
    let ack = first[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("summary id"));
    let sent = app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", ack));
    assert_eq!(sent.len(), 1);
    let commands: Value = serde_json::from_str(&sent[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(commands["command"], "commands");
    assert_eq!(commands["session_id"], "s_aaaaaaaaaaaaaaaa");
    let raise: Value = serde_json::from_str(&app.take_raise().unwrap_or_else(|| panic!("a raise")))
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(raise["command"], "subscribe");
    assert_eq!(raise["args"]["level"], "full");
    assert_ne!(first[0]["id"], raise["id"]);
}

#[test]
fn a_screen_coordinate_click_on_a_home_row_opens_it() {
    use crate::keys::{Button, Mouse, MouseKind};
    use crate::mouse::{Pointer, TargetId};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    let mut app = home_with(80, 24, launch());
    app.set_size(160, 48);
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
    let key = keys(&app)[0];
    // A focused ✕ normalizes to its row for drawing (`docs/tui.md`,
    // "The session list"); clicking the drawn row opens that session.
    app.focus = Some(TargetId::Home(Spot::Stop(key)));
    let area = Rect::new(0, 0, 160, 48);
    let mut buf = Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    app.drawn(&targets);
    let row = targets
        .iter()
        .find(|target| target.id == TargetId::Home(Spot::Entry(key)))
        .copied()
        .unwrap_or_else(|| panic!("the home row draws a click target"));
    assert_eq!(
        buf[(row.rect.x, row.rect.y)].bg,
        crate::theme::Role::Selection.color(),
        "Spot::Stop focuses its list row"
    );

    let col = row.rect.x.saturating_add(1);
    let row_y = row.rect.y;
    assert_eq!(
        crate::mouse::hit(&targets, col, row_y),
        Some(TargetId::Home(Spot::Entry(key)))
    );
    let now = fakes::clock::FakeClock::new().now();
    let mut pointer = Pointer::default();
    let press = Mouse {
        kind: MouseKind::Press(Button::Left),
        col,
        row: row_y,
    };
    assert_eq!(
        app.on_mouse(&press, &targets, &mut pointer, true, now),
        Effect::None
    );
    let effect = app.on_mouse(
        &Mouse {
            kind: MouseKind::Release,
            ..press
        },
        &targets,
        &mut pointer,
        true,
        now,
    );
    let Effect::Send(lines) = effect else {
        panic!("clicking the home row opens its session");
    };
    let subscribe: Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(subscribe["command"], "subscribe");
    assert_eq!(subscribe["session_id"], "s_aaaaaaaaaaaaaaaa");
}

#[test]
fn a_click_on_a_row_opens_it() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
    let key = keys(&app)[0];
    match app.on_click(crate::mouse::TargetId::Home(Spot::Entry(key))) {
        Effect::Send(lines) => {
            assert_eq!(lines.len(), 1, "commands waits for subscribe acceptance");
            let subscribe: Value =
                serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("{err}"));
            assert_eq!(subscribe["command"], "subscribe");
            let ack = subscribe["id"]
                .as_str()
                .unwrap_or_else(|| panic!("subscribe id"));
            let sent = app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", ack));
            assert_eq!(sent.len(), 1);
            let commands: Value =
                serde_json::from_str(&sent[0]).unwrap_or_else(|err| panic!("{err}"));
            assert_eq!(commands["command"], "commands");
            assert_eq!(commands["session_id"], "s_aaaaaaaaaaaaaaaa");
        }
        Effect::SendTracked(_)
        | Effect::None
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
        | Effect::OpenFile(_) => panic!("a click opens the row"),
    }
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some("s_aaaaaaaaaaaaaaaa")
    );
}

#[test]
fn a_click_on_a_key_with_no_row_does_nothing() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    assert_eq!(
        app.on_click(crate::mouse::TargetId::Home(Spot::Entry(9999))),
        Effect::None
    );
    assert!(app.session().is_none());
    assert!(app.on_home());
}

#[test]
fn opening_requires_home() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    let key = keys(&app).into_iter().next().unwrap_or(9999);
    assert_eq!(app.home_click(Spot::Entry(key)), Effect::None);
    assert!(app.home_screen().is_none());
}

#[test]
fn opening_needs_the_link_up() {
    let mut app = home_with(80, 24, launch());
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
    let key = keys(&app)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("a row"));
    assert_eq!(app.home_click(Spot::Entry(key)), Effect::None);
    assert!(app.session().is_none());
}

#[test]
fn opening_while_a_start_waits_does_nothing() {
    let mut app = home_with(80, 24, launch());
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
    let now = fakes::clock::FakeClock::new().now();
    for ch in "hi".chars() {
        app.on_key(Key::Char(ch), now);
    }
    app.on_key(Key::Enter, now);
    let key = keys(&app)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("a row"));
    assert_eq!(app.home_click(Spot::Entry(key)), Effect::None);
    assert!(app.session().is_none());
}

#[test]
fn an_unreadable_row_does_not_open_and_says_so() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    let mut newer = live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    );
    if let Line::Session(envelope) = &mut newer {
        envelope.schema_version = contract::SCHEMA_VERSION + 1;
    }
    app.on_line(newer);
    let key = keys(&app)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("a row"));
    assert_eq!(app.home_click(Spot::Entry(key)), Effect::None);
    assert!(app.session().is_none());
    assert_eq!(
        app.notice(),
        Some("Cannot attach: its status did not parse.")
    );
    assert!(app.notices().iter().any(|line| matches!(
        line,
        crate::app::NoticeLine::Notice { code, text, .. }
        if *code == ErrorCode::SessionHeld
            && text == "Cannot attach: its status did not parse."
    )));
}

#[test]
fn lines_before_the_acknowledgement_fold_the_row_and_skip_the_conversation() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    open_first(&mut app);
    assert!(
        app.on_line(live(
            "s_aaaaaaaaaaaaaaaa",
            "tidy docs",
            "/w",
            "-w",
            json!({"state": "streaming"}),
        ))
        .is_empty()
    );
    // The session is not attached yet, so its turn start sends nothing.
    assert!(app.on_line(turn_started("s_aaaaaaaaaaaaaaaa")).is_empty());
    assert!(app.on_line(review()).is_empty());
    assert_eq!(listed(&app), ["●  tidy docs"]);
    assert!(app.lines().is_empty());
    assert!(app.badge().is_none());
    assert!(app.panel().is_none());
}

#[test]
fn the_acknowledgement_and_lines_after_it_reach_the_conversation() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    let lines = open_first(&mut app);
    let summary = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("summary id"));
    accept_summary(&mut app, "s_aaaaaaaaaaaaaaaa", summary);
    // The staged open raises `full` after the first frame; only the
    // raise's acknowledgement ends the gate.
    let raise: Value = serde_json::from_str(&app.take_raise().unwrap_or_else(|| panic!("a raise")))
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(raise["args"]["level"], "full");
    let ack = raise["id"].as_str().unwrap_or_else(|| panic!("ack id"));
    assert!(
        app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", ack))
            .is_empty()
    );
    turn_started_answered(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert!(
        app.lines()
            .iter()
            .any(|line| line.to_string().contains("hi"))
    );
}

#[test]
fn an_approval_before_the_acknowledgement_is_not_queued() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    open_first(&mut app);
    assert!(app.on_line(review()).is_empty());
    assert!(app.badge().is_none());
    assert!(app.panel().is_none());
}

#[test]
fn a_refused_open_goes_home_with_a_note_and_a_notice() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    let lines = open_first(&mut app);
    let ack = lines[0]["id"].as_str().unwrap_or_else(|| panic!("ack id"));
    assert!(
        app.on_line(hub_refused(ack, "session_held", "held by another process"))
            .is_empty()
    );
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert_eq!(listed(&app), ["●  fix the parser  held by another process"]);
    assert_eq!(app.notice(), Some("held by another process"));
}

#[test]
fn a_session_rejection_of_the_full_subscribe_does_the_same() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    let lines = open_first(&mut app);
    let ack = lines[0]["id"].as_str().unwrap_or_else(|| panic!("ack id"));
    assert!(
        app.on_line(session_refused(
            "s_aaaaaaaaaaaaaaaa",
            ack,
            "session_held",
            "held by another process"
        ))
        .is_empty()
    );
    assert!(app.session().is_none());
    assert_eq!(listed(&app), ["●  fix the parser  held by another process"]);
    assert_eq!(app.notice(), Some("held by another process"));
}

#[test]
fn a_refused_open_after_going_home_keeps_the_draft() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    let lines = open_first(&mut app);
    let ack = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("ack id"))
        .to_owned();
    // Leaving mid-open lowers nothing: only `summary` is in flight.
    assert_eq!(enter_text(&mut app, "/home"), Effect::None);
    assert!(app.on_home());
    type_text(&mut app, "keep me");
    assert!(
        app.on_line(session_refused(
            "s_aaaaaaaaaaaaaaaa",
            &ack,
            "session_held",
            "held by another process"
        ))
        .is_empty()
    );
    assert_eq!(app.input().expand(), "keep me");
    assert_eq!(app.notice(), Some("held by another process"));
}

#[test]
fn a_refusal_of_the_pending_subscribe_fails_the_reopen() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    let first = open_first(&mut app);
    let stale = first[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"))
        .to_owned();
    // Leaving mid-open lowers nothing: only `summary` is in flight.
    assert_eq!(enter_text(&mut app, "/home"), Effect::None);
    assert!(app.on_home());
    // The reopen waits on the existing subscribe; its refusal sends no commands.
    assert!(open_first(&mut app).is_empty());
    assert!(app.take_raise().is_none());
    assert!(
        app.on_line(session_refused(
            "s_aaaaaaaaaaaaaaaa",
            &stale,
            "session_held",
            "held by another process"
        ))
        .is_empty()
    );
    assert!(app.on_home());
    assert!(app.session().is_none());
    assert_eq!(app.notice(), Some("held by another process"));
    assert!(app.take_raise().is_none());
}

#[test]
fn a_refused_first_stage_leaves_the_level_and_the_next_open_sends_summary_again() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    answer_recent(&mut app, &recent, &[("s_aaaaaaaaaaaaaaaa", "old work")]);
    let first = open_first(&mut app);
    let ack = first[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("ack id"))
        .to_owned();
    assert!(
        app.on_line(session_refused(
            "s_aaaaaaaaaaaaaaaa",
            &ack,
            "session_held",
            "held by another process"
        ))
        .is_empty()
    );
    assert!(app.session().is_none());
    let second = open_first(&mut app);
    assert_eq!(second.len(), 1);
    assert_eq!(second[0]["args"]["level"], "summary");
    let ack = second[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("summary id"));
    accept_summary(&mut app, "s_aaaaaaaaaaaaaaaa", ack);
}

#[test]
fn a_rejected_pending_summary_fails_the_reopen() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    answer_recent(&mut app, &recent, &[("s_aaaaaaaaaaaaaaaa", "old work")]);
    let first = open_first(&mut app);
    let summary = first[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("summary id"))
        .to_owned();
    assert_eq!(enter_text(&mut app, "/home"), Effect::None);
    // The reopen waits on the existing subscribe; its refusal sends no commands.
    assert!(open_first(&mut app).is_empty());
    assert!(app.take_raise().is_none());
    assert!(
        app.on_line(session_refused(
            "s_aaaaaaaaaaaaaaaa",
            &summary,
            "invalid_arguments",
            "already at summary"
        ))
        .is_empty()
    );
    assert!(app.on_home());
    assert!(app.session().is_none());
    assert_eq!(app.notice(), Some("already at summary"));
    assert!(app.take_raise().is_none());
}

#[test]
fn a_refused_two_step_open_fails_the_open() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    answer_recent(&mut app, &recent, &[("s_aaaaaaaaaaaaaaaa", "old work")]);
    let first = open_first(&mut app);
    assert_eq!(enter_text(&mut app, "/home"), Effect::None);
    let lines = open_first(&mut app);
    assert!(lines.is_empty());
    assert!(app.take_raise().is_none());
    let ack = first[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("summary id"));
    accept_summary(&mut app, "s_aaaaaaaaaaaaaaaa", ack);
    // The raise is the open's subscribe in flight: refusing it fails
    // the open.
    let raise: Value = serde_json::from_str(&app.take_raise().unwrap_or_else(|| panic!("a raise")))
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(raise["args"]["level"], "full");
    let ack = raise["id"]
        .as_str()
        .unwrap_or_else(|| panic!("ack id"))
        .to_owned();
    assert!(
        app.on_line(session_refused(
            "s_aaaaaaaaaaaaaaaa",
            &ack,
            "invalid_arguments",
            "already at full"
        ))
        .is_empty()
    );
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert_eq!(app.notice(), Some("already at full"));
}

#[test]
fn a_refused_one_step_open_fails_without_a_retry() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    answer_recent(&mut app, &recent, &[("s_aaaaaaaaaaaaaaaa", "old work")]);
    let first = open_first(&mut app);
    assert_eq!(first.len(), 1);
    let first_stage = first[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first stage id"))
        .to_owned();
    assert!(
        app.on_line(session_refused(
            "s_aaaaaaaaaaaaaaaa",
            &first_stage,
            "invalid_arguments",
            "already at full"
        ))
        .is_empty()
    );
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert_eq!(listed(&app), ["○  old work  already at full"]);
    assert_eq!(app.notice(), Some("already at full"));
}

#[test]
fn after_a_refused_open_the_next_open_sends_summary_raises_and_attaches() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    answer_recent(&mut app, &recent, &[("s_aaaaaaaaaaaaaaaa", "old work")]);
    let first = open_first(&mut app);
    let first_stage = first[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first stage id"))
        .to_owned();
    assert!(
        app.on_line(session_refused(
            "s_aaaaaaaaaaaaaaaa",
            &first_stage,
            "invalid_arguments",
            "the log cannot be read"
        ))
        .is_empty()
    );
    assert!(app.session().is_none());
    assert!(app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited")).is_empty());
    let second = open_first(&mut app);
    assert_eq!(second.len(), 1);
    assert_eq!(second[0]["command"], "subscribe");
    assert_eq!(second[0]["args"]["level"], "summary");

    let again = second[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("again id"))
        .to_owned();
    accept_summary(&mut app, "s_aaaaaaaaaaaaaaaa", &again);
    // The raise ends the gate; the replay then folds.
    let raise: Value = serde_json::from_str(&app.take_raise().unwrap_or_else(|| panic!("a raise")))
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(raise["args"]["level"], "full");
    let raised = raise["id"].as_str().unwrap_or_else(|| panic!("raised id"));
    assert!(
        app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", raised))
            .is_empty()
    );
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some("s_aaaaaaaaaaaaaaaa")
    );
    turn_started_answered(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert!(
        app.lines()
            .iter()
            .any(|line| line.to_string().contains("hi"))
    );
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "old work",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
    // Held at full, leaving lowers it.
    let Effect::Send(lines) = enter_text(&mut app, "/home") else {
        panic!("/home lowers");
    };
    assert_eq!(lines.len(), 1);
    let line: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(line["command"], "subscribe");
    assert_eq!(line["args"]["level"], "summary");
}

#[test]
fn leaving_a_session_that_left_sends_no_subscribe() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    start_session(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    assert!(app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited")).is_empty());
    assert_eq!(enter_text(&mut app, "/home"), Effect::None);
    assert!(app.on_home());
}

#[test]
fn leaving_with_the_link_down_sends_nothing() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    start_session(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    app.disconnected();
    assert_eq!(enter_text(&mut app, "/home"), Effect::None);
    assert!(app.on_home());
}

#[test]
fn slash_close_sends_close_now_and_no_subscribe() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    let Effect::Send(lines) = enter_text(&mut app, "/close") else {
        panic!("/close sends");
    };
    assert_eq!(lines.len(), 1);
    let line: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(line["command"], "close");
    assert_eq!(line["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(line["args"], json!({"now": true}));
    assert!(app.on_home());
}

#[test]
fn leaving_a_fresh_home_sends_nothing() {
    let mut app = App::new(PathBuf::from("/w"));
    assert_eq!(app.leave(), Effect::None);
}

#[test]
fn home_during_an_open_of_a_resuming_session_sends_no_lowering() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    answer_recent(&mut app, &recent, &[("s_aaaaaaaaaaaaaaaa", "old work")]);
    let first = open_first(&mut app);
    assert_eq!(first[0]["args"]["level"], "summary");
    assert_eq!(enter_text(&mut app, "/home"), Effect::None);
    let ack = first[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("ack id"))
        .to_owned();
    accept_summary(&mut app, "s_aaaaaaaaaaaaaaaa", &ack);
    // Nothing is held at `full`, so the live status lowers nothing.
    let out = app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "old work",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
    assert!(out.is_empty());
    assert!(app.session().is_none());
}

#[test]
fn an_accepted_full_for_the_attached_session_sends_nothing() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    let lines = open_first(&mut app);
    let ack = lines[0]["id"].as_str().unwrap_or_else(|| panic!("ack id"));
    accept_summary(&mut app, "s_aaaaaaaaaaaaaaaa", ack);
}

#[test]
fn no_summary_while_a_subscribe_is_in_flight() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    start_session(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    let Effect::Send(lowered) = enter_text(&mut app, "/home") else {
        panic!("/home lowers");
    };
    assert_eq!(lowered.len(), 1);
    assert!(
        app.on_line(live(
            "s_aaaaaaaaaaaaaaaa",
            "fix the parser",
            "/w",
            "-w",
            json!({"state": "streaming"}),
        ))
        .is_empty()
    );
}

#[test]
fn no_summary_for_a_left_row() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    answer_recent(&mut app, &recent, &[("s_aaaaaaaaaaaaaaaa", "old work")]);
    let first = open_first(&mut app);
    assert_eq!(enter_text(&mut app, "/home"), Effect::None);
    let ack = first[0]["id"].as_str().unwrap_or_else(|| panic!("ack id"));
    accept_summary(&mut app, "s_aaaaaaaaaaaaaaaa", ack);
    assert!(app.session().is_none());
}

#[test]
fn the_file_listing_follows_an_opened_row_outside_the_launch_workspace() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "lens work",
        "/other",
        "-other",
        json!({"state": "streaming"}),
    ));
    let lines = open_first(&mut app);
    assert_eq!(app.workspace(), Some(PathBuf::from("/other")));
    let ack = lines[0]["id"].as_str().unwrap_or_else(|| panic!("ack id"));
    accept_summary(&mut app, "s_aaaaaaaaaaaaaaaa", ack);
    assert_eq!(app.workspace(), Some(PathBuf::from("/other")));
}

#[test]
fn a_new_apps_workspace_is_the_launch_directory() {
    let app = App::new(PathBuf::from("/w"));
    assert_eq!(app.workspace(), Some(PathBuf::from("/w")));
}

/// Renders home at 80x24 and takes its targets, so keys move among drawn
/// stops.
fn drawn(app: &mut App) {
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    app.reselect_after_removal();
    let targets = crate::view::render(app, area, &mut buf, None);
    app.drawn(&targets);
}

/// Two live rows, the first streaming and the second idle.
fn two_rows(app: &mut App) {
    linked(app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        "tidy docs",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
}

#[test]
fn home_arrows_focus_the_list_and_entry_bar() {
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Workspace))
    );
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Workspace))
    );
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(app.focused(), None);
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(keys(&app)[1])))
    );
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(keys(&app)[0])))
    );
    assert_eq!(app.on_key(Key::Esc, now), Effect::None);
    assert_eq!(app.focused(), None);
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(keys(&app)[1])))
    );
}

/// Two live rows in the launch project and one live row in "other".
fn two_projects(app: &mut App) {
    linked(app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        "tidy docs",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
    app.on_line(live(
        "s_cccccccccccccccc",
        "other work",
        "/o",
        "other",
        json!({"state": "idle"}),
    ));
}

/// Focuses the home row of `session`.
fn focus_session(app: &mut App, session: &str) {
    let key = row_key(app, session);
    app.focus = Some(crate::mouse::TargetId::Home(Spot::Entry(key)));
}

#[test]
fn shift_down_from_a_projects_middle_row_lands_on_the_next_projects_first_row() {
    let mut app = home_with(80, 24, launch());
    two_projects(&mut app);
    drawn(&mut app);
    focus_session(&mut app, "s_bbbbbbbbbbbbbbbb");
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::ShiftDown, now), Effect::None);
    drawn(&mut app);
    // `docs/tui.md`, "The session list" (launch project first, then others in the order their first session started).
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(row_key(
            &app,
            "s_cccccccccccccccc"
        ))))
    );
    assert_eq!(app.on_key(Key::ShiftUp, now), Effect::None);
    drawn(&mut app);
    // `docs/tui.md`, "The session list" (launch project first, then others in the order their first session started).
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(row_key(
            &app,
            "s_aaaaaaaaaaaaaaaa"
        ))))
    );
}

#[test]
fn shift_keys_hold_at_the_first_and_last_project() {
    let mut app = home_with(80, 24, launch());
    two_projects(&mut app);
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    focus_session(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(app.on_key(Key::ShiftUp, now), Effect::None);
    drawn(&mut app);
    // `docs/tui.md`, "The session list" (launch project first, then others in the order their first session started).
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(row_key(
            &app,
            "s_aaaaaaaaaaaaaaaa"
        ))))
    );
    focus_session(&mut app, "s_cccccccccccccccc");
    assert_eq!(app.on_key(Key::ShiftDown, now), Effect::None);
    drawn(&mut app);
    // `docs/tui.md`, "The session list" (launch project first, then others in the order their first session started).
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(row_key(
            &app,
            "s_cccccccccccccccc"
        ))))
    );
}

#[test]
fn shift_keys_keep_focus_with_one_project() {
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    focus_session(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(app.on_key(Key::ShiftDown, now), Effect::None);
    drawn(&mut app);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(row_key(
            &app,
            "s_aaaaaaaaaaaaaaaa"
        ))))
    );
    assert_eq!(app.on_key(Key::ShiftUp, now), Effect::None);
    drawn(&mut app);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(row_key(
            &app,
            "s_aaaaaaaaaaaaaaaa"
        ))))
    );
}

#[test]
fn shift_down_lands_on_the_first_exited_row_with_no_live_rows() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_cccccccccccccccc", "old work", "/o", "other")]}),
    );
    let scoped = fanout
        .iter()
        .find(|line| !is_archived(line) && line["args"]["project"] == "other")
        .map(line_id)
        .unwrap_or_else(|| panic!("the other project's scoped ask: {fanout:?}"))
        .to_owned();
    assert!(
        app.on_line(accepted(
            &scoped,
            json!({"sessions": [exited_in("s_cccccccccccccccc", "old work", "/o", "other")], "total": 1}),
        ))
        .is_empty()
    );
    drawn(&mut app);
    focus_session(&mut app, "s_aaaaaaaaaaaaaaaa");
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::ShiftDown, now), Effect::None);
    drawn(&mut app);
    // `docs/tui.md`, "The session list" (launch project first, then others in the order their first session started).
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(row_key(
            &app,
            "s_cccccccccccccccc"
        ))))
    );
}

#[test]
fn shift_down_expands_a_more_collapsed_project() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_cccccccccccccccc", "old work", "/o", "other")]}),
    );
    let scoped = fanout
        .iter()
        .find(|line| !is_archived(line) && line["args"]["project"] == "other")
        .map(line_id)
        .unwrap_or_else(|| panic!("the other project's scoped ask: {fanout:?}"))
        .to_owned();
    assert!(
        app.on_line(accepted(
            &scoped,
            json!({"sessions": [
                exited_in("s_dddddddddddddddd", "second old", "/o", "other"),
                exited_in("s_eeeeeeeeeeeeeeee", "third old", "/o", "other"),
                exited_in("s_ffffffffffffffff", "fourth old", "/o", "other"),
            ], "total": 4}),
        ))
        .is_empty()
    );
    drawn(&mut app);
    let stops = app.all_list_stops();
    assert!(
        stops.iter().any(|stop| matches!(stop, Spot::More(_))),
        "{stops:?}"
    );
    assert!(
        !stops.contains(&Spot::Entry(row_key(&app, "s_ffffffffffffffff"))),
        "{stops:?}"
    );
    focus_session(&mut app, "s_aaaaaaaaaaaaaaaa");
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::ShiftDown, now), Effect::None);
    assert!(
        app.all_list_stops()
            .contains(&Spot::Entry(row_key(&app, "s_cccccccccccccccc"))),
    );
    drawn(&mut app);
    // `docs/tui.md`, "The session list" (launch project first, then others in the order their first session started).
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(row_key(
            &app,
            "s_cccccccccccccccc"
        ))))
    );
    assert!(
        app.all_list_stops()
            .contains(&Spot::Entry(row_key(&app, "s_ffffffffffffffff"))),
    );
}

#[test]
fn shift_down_opens_an_archived_only_project() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_cccccccccccccccc", "old work", "/o", "other")]}),
    );
    let scoped = fanout
        .iter()
        .find(|line| !is_archived(line) && line["args"]["project"] == "other")
        .map(line_id)
        .unwrap_or_else(|| panic!("the other project's scoped ask: {fanout:?}"))
        .to_owned();
    let archived = fanout
        .iter()
        .find(|line| is_archived(line) && line["args"]["project"] == "other")
        .map(line_id)
        .unwrap_or_else(|| panic!("the other project's archived ask: {fanout:?}"))
        .to_owned();
    assert!(
        app.on_line(accepted(&scoped, json!({"sessions": [], "total": 1})))
            .is_empty()
    );
    assert!(
        app.on_line(accepted(
            &archived,
            json!({"sessions": [exited_in("s_cccccccccccccccc", "filed work", "/o", "other")], "total": 1}),
        ))
        .is_empty()
    );
    assert!(!app.home.sessions.is_archived_open("other"));
    drawn(&mut app);
    focus_session(&mut app, "s_aaaaaaaaaaaaaaaa");
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::ShiftDown, now), Effect::None);
    drawn(&mut app);
    // `docs/tui.md`, "The session list" (launch project first, then others in the order their first session started).
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(row_key(
            &app,
            "s_cccccccccccccccc"
        ))))
    );
    assert!(app.home.sessions.is_archived_open("other"));
}

#[test]
fn shift_down_with_a_home_question_open_keeps_the_question() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_aaaaaaaaaaaaaaaa", "old work");
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    // Delete starts with the shared dry run and opens its accepted question.
    delete_first_row(&mut app);
    let before = question(&app);
    assert!(before.contains("Delete old work"), "{before}");
    assert_eq!(app.on_key(Key::ShiftDown, now), Effect::None);
    assert_eq!(question(&app), before);
}

#[test]
fn shift_down_from_the_entry_bar_routes_on() {
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.focused(), None);
    assert_eq!(app.on_key(Key::ShiftDown, now), Effect::None);
    assert_eq!(app.focused(), None);
}

#[test]
fn up_on_a_home_with_nothing_open_focuses_the_last_row_and_esc_drops_it() {
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.top_surface(), crate::app::Surface::Draft);
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(keys(&app)[1])))
    );
    assert_eq!(app.on_key(Key::Esc, now), Effect::None);
    assert_eq!(app.focused(), None);
}

#[test]
fn typing_into_the_empty_draft_inserts_text_with_rows_present() {
    // Printable keys reach the draft while the box has focus: only ↓
    // enters the list, and j and k move only while it has focus.
    for key in ['j', 'k', 'c', 'x'] {
        let mut app = home_with(80, 24, launch());
        two_rows(&mut app);
        drawn(&mut app);
        let now = fakes::clock::FakeClock::new().now();
        assert_eq!(app.on_key(Key::Char(key), now), Effect::None);
        assert_eq!(app.focused(), None, "{key} keeps the box focused");
        assert_eq!(app.input().expand(), key.to_string());
    }
}

#[test]
fn down_with_a_draft_moves_in_the_draft() {
    // A one-line draft keeps its text while ↓ focuses the chip row.
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    type_text(&mut app, "x");
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Workspace))
    );
    assert_eq!(app.input().expand(), "x");
    // A two-line draft's ↓ moves the cursor first.
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    type_text(&mut app, "a");
    assert_eq!(app.on_edit(crate::keys::Edit::ShiftEnter), Effect::None);
    type_text(&mut app, "b");
    drawn(&mut app);
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(app.focused(), None);
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(app.focused(), None);
    assert_eq!(app.input().expand(), "a\nb");
}

#[test]
fn down_with_the_search_panel_open_moves_its_selection() {
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let _ = app.on_key(Key::CtrlR, now);
    assert!(app.completions().is_some());
    drawn(&mut app);
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(app.focused(), None);
    assert!(app.completions().is_some());
}

#[test]
fn down_with_no_rows_does_nothing() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    // ↓ focuses the chip row, and a second ↓ changes nothing.
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Workspace))
    );
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Workspace))
    );
}

#[test]
fn down_on_the_conversation_screen_is_unchanged() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(app.focused(), None);
}

#[test]
fn up_and_j_walk_the_row_stops() {
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(keys(&app)[1])))
    );
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(keys(&app)[0])))
    );
    // Every click target is a focus stop: the row's ✕ comes next.
    assert_eq!(app.on_key(Key::Char('j'), now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Stop(keys(&app)[0])))
    );
    assert_eq!(app.on_key(Key::Char('j'), now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(keys(&app)[1])))
    );
}

#[test]
fn j_steps_onto_the_focused_exited_rows_cross() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let rows = [
        exited_in("s_aaaaaaaaaaaaaaaa", "alpha", "/work/alpha", "alpha"),
        exited_in("s_bbbbbbbbbbbbbbbb", "beta", "/work/beta", "beta"),
        exited_in("s_cccccccccccccccc", "gamma", "/work/gamma", "gamma"),
    ];
    // The unscoped answer fans out one scoped ask of each kind per
    // project; this test pins the exited asks.
    let fanout: Vec<Value> = commands(app.on_line(accepted(&recent, json!({"sessions": rows}))))
        .into_iter()
        .filter(|line| !is_archived(line))
        .collect();
    // `docs/tui.md`, "The session list" (one ask in flight per project).
    assert_eq!(fanout.len(), 3);
    let (_, targets) = drawn_frame(&app);
    let entries: Vec<u64> = targets
        .iter()
        .filter_map(|target| {
            if let crate::mouse::TargetId::Home(Spot::Entry(key)) = target.id {
                Some(key)
            } else {
                None
            }
        })
        .collect();
    // `docs/tui.md`, "The session list" (up to three exited rows draw).
    assert_eq!(entries.len(), 3, "all three exited rows draw");
    app.drawn(&targets);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(entries[2])))
    );
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(entries[1])))
    );
    // An exited row draws its ✕, so j steps onto it instead of leaving
    // the row.
    assert_eq!(app.on_key(Key::Char('j'), now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Stop(entries[1])))
    );
}

#[test]
fn j_from_the_last_list_row_clears_focus_without_skipping() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    for (session, name, workspace, project) in [
        ("s_aaaaaaaaaaaaaaaa", "alpha", "/work/alpha", "alpha"),
        ("s_bbbbbbbbbbbbbbbb", "beta", "/work/beta", "beta"),
        ("s_cccccccccccccccc", "gamma", "/work/gamma", "gamma"),
    ] {
        app.on_line(live(
            session,
            name,
            workspace,
            project,
            json!({"state": "idle"}),
        ));
        app.on_line(left(session, "crashed"));
    }
    let (_, targets) = drawn_frame(&app);
    let mut entries: Vec<u64> = targets
        .iter()
        .filter_map(|target| {
            if let crate::mouse::TargetId::Home(Spot::Entry(key)) = target.id {
                Some(key)
            } else {
                None
            }
        })
        .collect();
    entries.dedup();
    assert_eq!(entries.len(), 3, "all three crashed rows draw");
    app.drawn(&targets);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(entries[2])))
    );
    assert_eq!(app.on_key(Key::Char('j'), now), Effect::None);
    assert_eq!(app.focused(), None);
}

#[test]
fn up_focuses_the_last_loaded_row_and_scrolls() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    for n in 0..15u8 {
        let session = format!("s_{n:016x}");
        app.on_line(live(
            &session,
            "fix the parser",
            "/w",
            "-w",
            json!({"state": "idle"}),
        ));
    }
    let all = keys(&app);
    assert_eq!(all.len(), 15);
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(all[14])))
    );
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    let drawn: Vec<u64> = targets
        .iter()
        .filter_map(|target| {
            if let crate::mouse::TargetId::Home(Spot::Entry(key)) = target.id {
                Some(key)
            } else {
                None
            }
        })
        .collect();
    assert!(drawn.contains(&all[14]));
    assert!(!drawn.contains(&all[0]));
}

#[test]
fn down_on_the_last_row_of_the_list_focuses_the_entry_bar() {
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(keys(&app)[1])))
    );
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(app.focused(), None);
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Workspace))
    );
}

#[test]
fn slash_resume_from_a_session_focuses_the_first_exited_row_after_the_home_frame() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    start_session(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "current work",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    answer_recent(&mut app, &recent, &[("s_bbbbbbbbbbbbbbbb", "old work")]);
    // The conversation frame first, as the loop draws it.
    drawn(&mut app);
    assert!(matches!(enter_text(&mut app, "/resume"), Effect::Send(_)));
    assert!(app.on_home());
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    app.drawn(&targets);
    let exited = *keys(&app)
        .get(1)
        .expect("the exited row follows the live row");
    let row = app
        .home
        .sessions
        .by_key(exited)
        .unwrap_or_else(|| panic!("the exited row is present"));
    assert_eq!(row.left, Some(crate::home::Left::Exited));
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(exited)))
    );
    let now = fakes::clock::FakeClock::new().now();
    let Effect::Send(lines) = app.on_key(Key::Enter, now) else {
        panic!("Enter opens the focused row");
    };
    let lines: Vec<Value> = lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}")))
        .collect();
    assert_eq!(lines[0]["command"], "subscribe");
    assert_eq!(lines[0]["session_id"], "s_bbbbbbbbbbbbbbbb");
}

#[test]
fn slash_resume_with_no_rows_leaves_the_box_focused() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    start_session(&mut app, "s_aaaaaaaaaaaaaaaa");
    drawn(&mut app);
    assert_eq!(enter_text(&mut app, "/resume"), Effect::None);
    assert!(app.on_home());
    drawn(&mut app);
    assert_eq!(app.focused(), None);
}

#[test]
fn y_on_a_focused_row_copies_its_line() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(
        app.on_key(Key::Char('y'), now),
        Effect::Copy("✓  fix the parser".to_owned())
    );
}

/// The chips home draws, as text left to right.
fn chips(app: &App) -> Vec<String> {
    app.home_screen()
        .map(|screen| screen.chips.into_iter().map(|chip| chip.text).collect())
        .unwrap_or_default()
}

/// Clicks the workspace chip: the picker opens browsing the chip's
/// workspace, asking for its one listing. Answers it with no
/// subdirectories and moves down onto the first recent.
fn open_on_recents(app: &mut App) {
    let Effect::Send(lines) = app.home_click(Spot::Workspace) else {
        panic!("the picker asks for its root's listing");
    };
    let asks = commands(lines);
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0]["command"], "directories");
    let id = asks[0]["id"].as_str().unwrap_or_else(|| panic!("id"));
    app.on_line(accepted(id, json!({"directories": [], "path": "/listed"})));
    app.on_key(Key::Down, fakes::clock::FakeClock::new().now());
}

/// The workspace picker home draws: its list and the selected index.
fn picker(app: &App) -> Option<(Vec<String>, usize)> {
    app.home_screen().and_then(|screen| {
        screen
            .picker
            .map(|picker| (picker.recents, picker.focus.unwrap_or(0)))
    })
}

/// Three live rows: one in the launch directory, two elsewhere, one
/// workspace twice.
fn three_workspaces(app: &mut App) {
    linked(app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "here",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        "away",
        "/other",
        "-w",
        json!({"state": "streaming"}),
    ));
    app.on_line(live(
        "s_cccccccccccccccc",
        "again",
        "/other",
        "-w",
        json!({"state": "idle"}),
    ));
    app.on_line(live(
        "s_dddddddddddddddd",
        "third",
        "/third",
        "-w",
        json!({"state": "idle"}),
    ));
}

#[test]
fn the_chip_defaults_to_the_launch_directory() {
    let app = home_with(80, 24, launch());
    assert_eq!(
        chips(&app),
        [
            "[w]",
            "[test/model]",
            "[thinking: default]",
            "[reviewer: auto]",
            "Enter starts a session",
        ]
    );
}

/// A session-only choice of `reference` at `level`, as Ctrl+S folds it.
fn session_only_choice(reference: &str, level: Option<&str>) -> crate::model_picker::Choice {
    crate::model_picker::Choice {
        reference: reference.to_owned(),
        level: level.map(str::to_owned),
        level_chosen: true,
        save_model: false,
        session_only: true,
    }
}

/// A pending session-only choice marks the model chip `[ⓢ <model>]`
/// with the session-only thinking level, through the same `choose`
/// path Ctrl+S drives (`docs/tui.md`, "Home").
#[test]
fn the_model_chip_marks_a_pending_session_only_choice() {
    let mut app = home_with(80, 24, launch());
    assert_eq!(
        app.choose(session_only_choice("acme/m1", Some("high"))),
        Effect::None
    );
    assert_eq!(
        chips(&app),
        [
            "[w]",
            "[ⓢ acme/m1]",
            "[thinking: high]",
            "[reviewer: auto]",
            "Enter starts a session",
        ]
    );
    // Only the mark dims: the model name stays bright.
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let mut marks = 0;
    for y in 0..24 {
        for x in 0..80 {
            if buf[(x, y)].symbol() == "ⓢ" {
                marks += 1;
                assert!(
                    buf[(x, y)].modifier.contains(ratatui::style::Modifier::DIM),
                    "mark dims at ({x}, {y})"
                );
                assert_eq!(buf[(x + 1, y)].symbol(), " ");
                assert!(
                    !buf[(x + 1, y)]
                        .modifier
                        .contains(ratatui::style::Modifier::DIM)
                );
                assert_eq!(buf[(x + 2, y)].symbol(), "a");
                assert!(
                    !buf[(x + 2, y)]
                        .modifier
                        .contains(ratatui::style::Modifier::DIM),
                    "model name stays bright at ({x}, {y})"
                );
            }
        }
    }
    assert_eq!(marks, 1, "one session-only mark");
}

/// A saved model write supersedes the pending session-only choice:
/// the mark is gone and the chips name the saved model
/// (`docs/tui.md`, "Home").
#[test]
fn a_saved_model_pick_clears_the_pending_session_only_mark() {
    let mut app = home_with(80, 24, launch());
    app.set_configure(Arc::new(Fake::new(vec![])) as Arc<dyn Configure>);
    assert_eq!(
        app.choose(session_only_choice("acme/m1", Some("high"))),
        Effect::None
    );
    assert_eq!(chips(&app)[1], "[ⓢ acme/m1]");
    assert_eq!(
        app.choose(crate::model_picker::Choice {
            reference: "acme/m2".to_owned(),
            level: None,
            level_chosen: false,
            save_model: true,
            session_only: false,
        }),
        Effect::None
    );
    assert_eq!(
        chips(&app),
        [
            "[w]",
            "[acme/m2]",
            "[thinking: default]",
            "[reviewer: auto]",
            "Enter starts a session",
        ]
    );
}

/// A pending choice's level follows the thinking chip while the model
/// chip keeps its mark (`docs/tui.md`, "Home").
#[test]
fn a_pending_choice_level_follows_the_thinking_chip() {
    let mut app = home_with(80, 24, launch());
    assert_eq!(
        app.choose(session_only_choice("acme/m1", Some("low"))),
        Effect::None
    );
    assert_eq!(
        chips(&app),
        [
            "[w]",
            "[ⓢ acme/m1]",
            "[thinking: low]",
            "[reviewer: auto]",
            "Enter starts a session",
        ]
    );
}

/// With no launch model the thinking chip still names the configured
/// level, and no pending choice changes that (`docs/tui.md`, "Home").
#[test]
fn the_thinking_chip_names_the_configured_level_with_no_launch_model() {
    let app = home_with(80, 24, {
        let mut test_value = launch();
        test_value.model = None;
        test_value.thinking = Some("high".to_owned());
        test_value
    });
    assert_eq!(
        chips(&app),
        [
            "[w]",
            "[no model]",
            "[thinking: high]",
            "[reviewer: auto]",
            "Enter starts a session",
        ]
    );
}

#[test]
fn the_picker_lists_the_launch_directory_then_row_workspaces_once_each() {
    let mut app = home_with(80, 24, launch());
    three_workspaces(&mut app);
    open_on_recents(&mut app);
    assert_eq!(
        picker(&app),
        Some((
            vec!["/w".to_owned(), "/other".to_owned(), "/third".to_owned(),],
            0,
        ))
    );
}

#[test]
fn the_picker_holds_at_most_ten() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    for n in 0..12u8 {
        let session = format!("s_{n:016x}");
        let workspace = format!("/w{n}");
        app.on_line(live(
            &session,
            "fix the parser",
            &workspace,
            "-w",
            json!({"state": "idle"}),
        ));
    }
    open_on_recents(&mut app);
    let (list, selected) = picker(&app).unwrap_or_else(|| panic!("the picker"));
    assert_eq!(selected, 0);
    assert_eq!(list.len(), 10);
    assert_eq!(list[0], "/w");
    assert_eq!(list[9], "/w8");
}

#[test]
fn picker_keys_move_choose_and_close() {
    let mut app = home_with(80, 24, launch());
    three_workspaces(&mut app);
    open_on_recents(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(picker(&app).map(|(_, selected)| selected), Some(1));
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(picker(&app).map(|(_, selected)| selected), Some(2));
    // The selection wraps at either end.
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(picker(&app).map(|(_, selected)| selected), Some(0));
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(picker(&app).map(|(_, selected)| selected), Some(2));
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(picker(&app).map(|(_, selected)| selected), Some(0));
    // Enter chooses the selected workspace for the next start.
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(picker(&app), None);
    assert_eq!(chips(&app)[0], "[other]");
    // Esc closes the picker, keeping the workspace as it was.
    open_on_recents(&mut app);
    assert!(picker(&app).is_some());
    assert_eq!(app.on_key(Key::Esc, now), Effect::None);
    assert_eq!(picker(&app), None);
    assert_eq!(chips(&app)[0], "[other]");
}

#[test]
fn other_keys_do_nothing_in_the_picker() {
    let mut app = home_with(80, 24, launch());
    three_workspaces(&mut app);
    open_on_recents(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Char('x'), now), Effect::None);
    assert_eq!(app.on_key(Key::PageDown, now), Effect::None);
    assert!(app.input().expand().is_empty());
    assert_eq!(picker(&app).map(|(_, selected)| selected), Some(0));
    assert_eq!(app.focused(), None);
}

#[test]
fn ctrl_c_passes_through_the_picker() {
    let mut app = home_with(80, 24, launch());
    three_workspaces(&mut app);
    open_on_recents(&mut app);
    assert_eq!(app.picker_key(&Key::CtrlC), None);
    assert!(picker(&app).is_some());
}

#[test]
fn clicking_plus_chooses_that_projects_workspace_and_focuses_the_entry_bar() {
    let mut app = git_home();
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "other project work",
        "/other",
        "-other",
        json!({"state": "idle", "git": {"branch": "main"}}),
    ));
    let key = app
        .home_screen()
        .and_then(|screen| {
            screen.list.into_iter().find_map(|line| match line {
                crate::home::ListLine::Head {
                    name,
                    start: Some(key),
                    ..
                } if name == "other" => Some(key),
                crate::home::ListLine::Head { .. }
                | crate::home::ListLine::Live { .. }
                | crate::home::ListLine::ExitedHead { .. }
                | crate::home::ListLine::Exited { .. }
                | crate::home::ListLine::More { .. }
                | crate::home::ListLine::ArchivedHead { .. } => None,
            })
        })
        .unwrap_or_else(|| panic!("the other project's plus target"));
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    assert!(
        targets
            .iter()
            .any(|target| { target.id == crate::mouse::TargetId::Home(Spot::Start(key)) })
    );
    app.drawn(&targets);
    assert_eq!(app.home_click(Spot::Worktree), Effect::None);
    assert!(chips(&app).contains(&"[x] new worktree".to_owned()));
    app.focus = Some(crate::mouse::TargetId::Home(Spot::Worktree));
    assert_eq!(
        app.on_click(crate::mouse::TargetId::Home(Spot::Start(key))),
        Effect::None
    );
    assert_eq!(app.focused(), None, "the entry bar has focus");
    assert!(chips(&app).contains(&"[ ] new worktree".to_owned()));

    let Effect::SendTracked(sents) = enter_text(&mut app, "hi") else {
        panic!("Enter sends the start");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let start = commands(lines)[0].clone();
    assert_eq!(start["command"], "start");
    assert_eq!(start["args"]["workspace"], "/other");
    assert!(start["args"].get("worktree").is_none());
}

#[test]
fn start_names_the_chosen_workspace() {
    let mut app = home_with(80, 24, launch());
    three_workspaces(&mut app);
    open_on_recents(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    for ch in "hi".chars() {
        app.on_key(Key::Char(ch), now);
    }
    let crate::app::Effect::SendTracked(sents) = app.on_key(Key::Enter, now) else {
        panic!("Enter sends the start");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    assert_eq!(lines.len(), 1);
    let line: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("start: {err}"));
    assert_eq!(line["command"], "start");
    assert_eq!(line["args"]["workspace"], "/other");
}

#[test]
fn a_click_on_a_picker_row_chooses_it() {
    let mut app = home_with(80, 24, launch());
    three_workspaces(&mut app);
    open_on_recents(&mut app);
    assert_eq!(app.home_click(Spot::Pick(2)), Effect::None);
    assert_eq!(picker(&app), None);
    assert_eq!(chips(&app)[0], "[third]");
}

#[test]
fn a_click_past_the_picker_list_does_nothing() {
    let mut app = home_with(80, 24, launch());
    three_workspaces(&mut app);
    open_on_recents(&mut app);
    assert_eq!(app.home_click(Spot::Pick(99)), Effect::None);
    assert!(picker(&app).is_some());
    assert_eq!(chips(&app)[0], "[w]");
}

#[test]
fn the_file_listing_follows_the_picked_workspace() {
    let mut app = home_with(80, 24, launch());
    three_workspaces(&mut app);
    assert_eq!(app.workspace(), Some(PathBuf::from("/w")));
    open_on_recents(&mut app);
    assert_eq!(app.home_click(Spot::Pick(1)), Effect::None);
    assert_eq!(app.workspace(), Some(PathBuf::from("/other")));
}

/// An app on home inside git: scoped to the launch project.
fn git_home() -> App {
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
            git: true,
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
    });
    app.set_size(80, 24);
    app
}

/// A waiting `session_status` for `session` in `workspace` of `project`.
fn waiting(session: &str, name: &str, workspace: &str, project: &str) -> Line {
    live(
        session,
        name,
        workspace,
        project,
        json!({"state": "waiting", "waiting": {"request_id": "r_1",
            "kind": "approval", "summary": "shell"}}),
    )
}

#[test]
fn the_first_recent_page_names_no_project() {
    let mut app = git_home();
    let lines = commands(app.on_line(hello()));
    let id = lines[1]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("recent id"));
    assert_eq!(lines[1], json!({"id": id, "command": "recent", "args": {}}));
}

#[test]
fn down_from_the_last_row_asks_the_next_page_before_the_last_loaded_recent_row() {
    let mut app = git_home();
    let (_, recent) = linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    answer_recent(&mut app, &recent, &[("s_bbbbbbbbbbbbbbbb", "old work")]);
    focus_last(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    // ↓ on the last row asks the next page at once.
    let Effect::SendTracked(sents) = app.on_key(Key::Down, now) else {
        panic!("the last row asks the next page");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    assert_eq!(lines.len(), 1);
    let line: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(line["command"], "recent");
    assert_eq!(line["args"]["before"], "s_bbbbbbbbbbbbbbbb");
    assert!(line["args"].get("project").is_none());
    // Focus stays on the last row's line, never its ✕.
    let row = keys(&app)[1];
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(row)))
    );
}

#[test]
fn no_page_is_asked_from_a_feed_row() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
    // The `recent` page names only the feed row, so nothing lists, but
    // the answer was not empty.
    app.on_line(accepted(
        &recent,
        json!({"sessions": [exited("s_aaaaaaaaaaaaaaaa", "fix the parser")]}),
    ));
    assert!(app.home.sessions.more());
    focus_last(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
}

#[test]
fn down_from_the_last_row_asks_nothing_after_an_empty_page() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
    answer_recent(&mut app, &recent, &[("s_bbbbbbbbbbbbbbbb", "old work")]);
    focus_last(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let Effect::SendTracked(sents) = app.on_key(Key::Down, now) else {
        panic!("the last row asks the next page");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let page: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("{err}"));
    // An empty older page ends paging.
    assert!(
        app.on_line(accepted(
            page["id"].as_str().unwrap_or_else(|| panic!("page id")),
            json!({"sessions": []})
        ))
        .is_empty()
    );
    assert!(!app.home.sessions.more());
    // ↓ returns nothing with focus on the row's line.
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(app.focused(), None);
}

#[test]
fn enter_on_more_expands_in_place_and_focuses_the_first_revealed_row() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    answer_recent(
        &mut app,
        &recent,
        &[
            ("s_aaaaaaaaaaaaaaaa", "newest"),
            ("s_bbbbbbbbbbbbbbbb", "second"),
            ("s_cccccccccccccccc", "third"),
            ("s_dddddddddddddddd", "fourth"),
        ],
    );
    let key = more_key(&app, "-w").expect("the fourth row is hidden");
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    assert!(
        targets
            .iter()
            .any(|target| { target.id == crate::mouse::TargetId::Home(Spot::More(key)) })
    );
    app.drawn(&targets);
    app.focus = Some(crate::mouse::TargetId::Home(Spot::More(key)));
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(key)))
    );
    let screen = app.home_screen().unwrap();
    assert!(screen.list.iter().any(|line| matches!(
        line,
        crate::home::ListLine::Exited { key: shown, .. } if *shown == key
    )));
    assert!(
        !screen
            .list
            .iter()
            .any(|line| matches!(line, crate::home::ListLine::More { .. }))
    );
}

#[test]
fn a_click_on_more_expands_the_same_project_only() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let rows = [
        ("s_aaaaaaaaaaaaaaaa", "a1", "/w", "-w"),
        ("s_bbbbbbbbbbbbbbbb", "a2", "/w", "-w"),
        ("s_cccccccccccccccc", "a3", "/w", "-w"),
        ("s_dddddddddddddddd", "a4", "/w", "-w"),
        ("s_eeeeeeeeeeeeeeee", "b1", "/other", "-other"),
        ("s_ffffffffffffffff", "b2", "/other", "-other"),
        ("s_1111111111111111", "b3", "/other", "-other"),
        ("s_2222222222222222", "b4", "/other", "-other"),
    ]
    .into_iter()
    .map(|(id, name, workspace, project)| exited_in(id, name, workspace, project))
    .collect::<Vec<_>>();
    // The unscoped answer fans out one scoped ask of each kind per
    // project; this test follows the exited asks.
    let fanout: Vec<Value> = commands(app.on_line(accepted(&recent, json!({"sessions": rows}))))
        .into_iter()
        .filter(|line| !is_archived(line))
        .collect();
    // `docs/tui.md`, "The session list" (one ask in flight per project).
    assert_eq!(fanout.len(), 2);
    let first_hidden = more_key(&app, "-w").expect("first project has more");
    let second_hidden = more_key(&app, "-other").expect("second project has more");
    assert_eq!(app.home_click(Spot::More(first_hidden)), Effect::None);
    let screen = app.home_screen().unwrap();
    let shown = screen
        .list
        .iter()
        .filter_map(|line| match line {
            crate::home::ListLine::Head { .. }
            | crate::home::ListLine::Live { .. }
            | crate::home::ListLine::ExitedHead { .. }
            | crate::home::ListLine::More { .. }
            | crate::home::ListLine::ArchivedHead { .. } => None,
            crate::home::ListLine::Exited { key, .. } => Some(*key),
        })
        .collect::<Vec<_>>();
    assert!(shown.contains(&first_hidden));
    assert!(!shown.contains(&second_hidden));
    assert_eq!(
        screen
            .list
            .iter()
            .filter_map(|line| match line {
                crate::home::ListLine::Head { .. }
                | crate::home::ListLine::Live { .. }
                | crate::home::ListLine::ExitedHead { .. }
                | crate::home::ListLine::Exited { .. }
                | crate::home::ListLine::ArchivedHead { .. } => None,
                crate::home::ListLine::More { key, .. } => Some(*key),
            })
            .collect::<Vec<_>>(),
        [second_hidden]
    );
}

#[test]
fn y_on_more_copies_its_label() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    answer_recent(
        &mut app,
        &recent,
        &[
            ("s_aaaaaaaaaaaaaaaa", "newest"),
            ("s_bbbbbbbbbbbbbbbb", "second"),
            ("s_cccccccccccccccc", "third"),
            ("s_dddddddddddddddd", "fourth"),
        ],
    );
    let key = more_key(&app, "-w").expect("the fourth row is hidden");
    drawn(&mut app);
    app.focus = Some(crate::mouse::TargetId::Home(Spot::More(key)));
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(
        app.on_key(Key::Char('y'), now),
        Effect::Copy("… 1 more".to_owned())
    );
}

#[test]
fn y_on_more_copies_a_positive_count_but_not_zero() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    answer_recent(
        &mut app,
        &recent,
        &[
            ("s_aaaaaaaaaaaaaaaa", "newest"),
            ("s_bbbbbbbbbbbbbbbb", "second"),
            ("s_cccccccccccccccc", "third"),
            ("s_dddddddddddddddd", "fourth"),
            ("s_eeeeeeeeeeeeeeee", "fifth"),
        ],
    );
    let key = more_key(&app, "-w").expect("two rows are hidden");
    drawn(&mut app);
    app.focus = Some(crate::mouse::TargetId::Home(Spot::More(key)));
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(
        app.on_key(Key::Char('y'), now),
        Effect::Copy("… 2 more".to_owned())
    );

    app.home.sessions.expand("-w");
    app.focus = Some(crate::mouse::TargetId::Home(Spot::More(key)));
    assert_eq!(app.on_key(Key::Char('y'), now), Effect::None);
}

#[test]
fn slash_resume_with_live_rows_but_no_exited_rows_leaves_the_box_focused() {
    let mut app = git_home();
    linked(&mut app);
    start_session(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.on_line(waiting("s_bbbbbbbbbbbbbbbb", "away", "/lens", "-other"));
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "here",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    drawn(&mut app);
    assert!(matches!(enter_text(&mut app, "/resume"), Effect::Send(_)));
    assert!(app.on_home());
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    app.drawn(&targets);
    assert_eq!(app.focused(), None);
}

/// The blocker lines home draws above the box.
fn blockers(app: &App) -> Vec<String> {
    app.home_screen()
        .map(|screen| screen.blockers)
        .unwrap_or_default()
}

/// Sends `text` as a `start` and answers it with `session`.
fn start_rejected(app: &mut App, id: &str, message: &str) {
    assert!(
        app.on_line(hub_refused(id, "start_failed", message))
            .is_empty()
    );
}

#[test]
fn first_run_login_escape_restores_blocker_and_key_only_click_reopens_login() {
    // `docs/tui.md`, "First run": Esc leaves home with the blocker lines;
    // clicking a credential blocker line opens `/login`, and a keyless
    // one never reopens.
    let mut app = home_with(80, 24, launch());
    app.set_configure(Arc::new(Fake::new(Vec::new())));
    app.set_doctor_blocker(Some(Arc::new(|| {
        Some((
            "No provider key. Run `fiber login` to fix it.".to_owned(),
            true,
        ))
    })));
    app.open_first_run_login();
    app.on_key(Key::Esc, fakes::clock::FakeClock::new().now());
    assert_eq!(
        blockers(&app),
        ["No provider key. Run `fiber login` to fix it."]
    );
    assert_eq!(app.home.blocker_keys, vec![true]);
    app.home_click(crate::home::Spot::Blocker(0));
    assert!(app.config_view_open());

    let mut no_model = home_with(80, 24, launch());
    no_model.set_configure(Arc::new(Fake::new(Vec::new())));
    no_model.set_doctor_blocker(Some(Arc::new(|| {
        Some((
            "No model was chosen. Set `model` in configuration.".to_owned(),
            false,
        ))
    })));
    no_model.open_first_run_login();
    no_model.on_key(Key::Esc, fakes::clock::FakeClock::new().now());
    assert_eq!(
        blockers(&no_model),
        ["No model was chosen. Set `model` in configuration."]
    );
    assert!(!no_model.home.blocker_keys[0]);
    no_model.home_click(crate::home::Spot::Blocker(0));
    assert!(!no_model.config_view_open());
}

#[test]
fn a_rejected_start_sets_the_blocker_lines() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let Effect::SendTracked(sents) = enter_text(&mut app, "hi") else {
        panic!("Enter sends the start");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let start: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("start: {err}"));
    let id = start["id"].as_str().unwrap_or_else(|| panic!("start id"));
    let message = "No provider key.\nRun fiber login to fix it.";
    start_rejected(&mut app, id, message);
    assert_eq!(
        blockers(&app),
        ["No provider key.", "Run fiber login to fix it."]
    );
    // The refusal stays a notice as today.
    assert_eq!(app.notice(), Some(message));
    // Answering `recent` fills the list around the blockers.
    app.on_line(accepted(
        &recent,
        json!({"sessions": [exited("s_aaaaaaaaaaaaaaaa", "old work")]}),
    ));
    assert_eq!(
        blockers(&app),
        ["No provider key.", "Run fiber login to fix it."]
    );
    assert_eq!(rows(&app), ["○  old work"]);
}

#[test]
fn a_rejected_prompt_sets_none() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    start_session(&mut app, "s_aaaaaaaaaaaaaaaa");
    let Effect::Send(lines) = enter_text(&mut app, "yo") else {
        panic!("Enter sends the prompt");
    };
    let prompt: Value =
        serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("prompt: {err}"));
    let id = prompt["id"].as_str().unwrap_or_else(|| panic!("prompt id"));
    assert!(
        app.on_line(hub_refused(id, "invalid_arguments", "bad prompt"))
            .is_empty()
    );
    assert!(app.home.blockers.is_empty());
}

#[test]
fn the_next_start_clears_them() {
    let mut app = home_with(80, 24, launch());
    app.on_line(hello());
    let Effect::SendTracked(sents) = enter_text(&mut app, "hi") else {
        panic!("Enter sends the start");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let start: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("start: {err}"));
    start_rejected(
        &mut app,
        start["id"].as_str().unwrap_or_else(|| panic!("start id")),
        "No provider key.",
    );
    assert_eq!(blockers(&app), ["No provider key."]);
    let Effect::SendTracked(_) = enter_text(&mut app, "again") else {
        panic!("Enter tries again");
    };
    assert!(blockers(&app).is_empty());
}

#[test]
fn the_feed_arriving_keeps_them() {
    let mut app = home_with(80, 24, launch());
    let (feed, recent) = linked(&mut app);
    let Effect::SendTracked(sents) = enter_text(&mut app, "hi") else {
        panic!("Enter sends the start");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let start: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("start: {err}"));
    start_rejected(
        &mut app,
        start["id"].as_str().unwrap_or_else(|| panic!("start id")),
        "No provider key.",
    );
    assert!(app.on_line(accepted(&feed, json!({}))).is_empty());
    app.on_line(status("s_aaaaaaaaaaaaaaaa"));
    app.on_line(accepted(
        &recent,
        json!({"sessions": [exited("s_bbbbbbbbbbbbbbbb", "old work")]}),
    ));
    assert_eq!(blockers(&app), ["No provider key."]);
}

#[test]
fn x_on_an_unsubscribed_live_row_sends_summary_then_close_now() {
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    let lines = stop(&mut app);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["command"], "subscribe");
    assert_eq!(lines[0]["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(lines[0]["args"]["level"], "summary");
    assert_eq!(lines[1]["command"], "close");
    assert_eq!(lines[1]["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(lines[1]["args"], json!({"now": true}));
    assert_ne!(lines[0]["id"], lines[1]["id"]);
}

#[test]
fn x_on_a_subscribed_row_sends_close_now_only() {
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    let first = stop(&mut app);
    let summary = first[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("summary id"));
    assert!(
        app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", summary))
            .is_empty()
    );
    let lines = stop(&mut app);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "close");
    assert_eq!(lines[0]["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(lines[0]["args"], json!({"now": true}));
}

#[test]
fn an_accepted_stop_drops_its_kept_line() {
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    let lines = stop(&mut app);
    let close = lines
        .iter()
        .find(|line| line["command"] == "close")
        .unwrap_or_else(|| panic!("the ✕ closes: {lines:?}"));
    let id = close["id"].as_str().unwrap_or_else(|| panic!("an id"));
    // The loop writes the close: a reconnect would send it again.
    app.outbox.wrote(&close.to_string());
    assert!(app.outbox.is_kept(id));
    app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", id));
    assert!(!app.outbox.is_kept(id));
}

#[test]
fn take_ask_for_an_unknown_command_keeps_its_pending_entry() {
    // Every command answer passes `take_ask` on its way through home:
    // only a taken ask settles anything.
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    app.outbox.insert(
        "c_1".to_owned(),
        crate::app::Kind::Start,
        crate::input::Draft::default(),
    );
    assert!(app.take_ask("c_1").is_none());
    assert!(app.outbox.pending.contains_key("c_1"));
}

#[test]
fn the_foot_names_the_key_maps_bound_key() {
    let mut app = home_with(80, 24, launch());
    let mut user = serde_json::Map::new();
    user.insert("key_map".to_owned(), json!("f2"));
    app.set_keys(crate::KeysSetup { user });
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · F2 keys · Ctrl+C quit"
    );
}

#[test]
fn the_foot_leaves_the_key_map_out_when_unbound() {
    let mut app = home_with(80, 24, launch());
    let mut user = serde_json::Map::new();
    user.insert("key_map".to_owned(), json!([]));
    app.set_keys(crate::KeysSetup { user });
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · Ctrl+C quit"
    );
}

#[test]
fn x_with_the_link_down_sends_nothing() {
    let mut app = home_with(80, 24, launch());
    app.connect_failed("gone".to_owned());
    app.on_line(status("s_aaaaaaaaaaaaaaaa"));
    assert_eq!(click_stop(&mut app), Effect::None);
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · F1 keys · Ctrl+C quit"
    );
}

#[test]
fn a_refused_close_notes_the_row() {
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    let lines = stop(&mut app);
    let close = lines[1]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("close id"));
    let message = "Session `s_aaaaaaaaaaaaaaaa` is held.";
    assert!(
        app.on_line(session_refused(
            "s_aaaaaaaaaaaaaaaa",
            close,
            "session_held",
            message
        ))
        .is_empty()
    );
    assert_eq!(
        listed(&app),
        [
            format!("●  fix the parser  {message}"),
            "✓  tidy docs".to_owned(),
        ]
    );
    assert_eq!(app.notice(), Some(message));
}

#[test]
fn stop_click_on_an_exited_row_archives_without_a_question() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_aaaaaaaaaaaaaaaa", "old work");
    let Effect::Send(lines) = click_stop(&mut app) else {
        panic!("the ✕ archives");
    };
    assert_eq!(lines.len(), 1);
    let line: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(line["command"], "archive");
    assert_eq!(line["args"]["session"], "s_aaaaaaaaaaaaaaaa");
    assert!(app.home.questions.prompt().is_none());
}

#[test]
fn delete_or_shift_backspace_on_an_exited_row_asks() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_aaaaaaaaaaaaaaaa", "old work");
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    // The Delete key arrives as the delete edit.
    delete_first_row(&mut app);
    assert_eq!(
        question(&app),
        "Delete old work (s_aaaaaaaaaaaaaaaa)? It cannot be undone · Enter delete · Esc keep"
    );
    assert_eq!(app.on_key(Key::Esc, now), Effect::None);
    // With the kitty protocol Shift+Backspace arrives shifted, and the
    // key map reads it as the same delete edit.
    let stroke =
        crate::stroke::Stroke::parse("shift+backspace").unwrap_or_else(|err| panic!("{err}"));
    let effect = app.on_press(stroke, now);
    accept_row_delete_preview(
        &mut app,
        effect,
        "s_aaaaaaaaaaaaaaaa",
        &["s_aaaaaaaaaaaaaaaa"],
    );
    assert_eq!(
        question(&app),
        "Delete old work (s_aaaaaaaaaaaaaaaa)? It cannot be undone · Enter delete · Esc keep"
    );
}

#[test]
fn delete_on_an_archived_row_deletes_it() {
    let mut app = home_with_archived_row();
    drawn(&mut app);
    let key = row_key(&app, "s_bbbbbbbbbbbbbbbb");
    ask_row_delete(&mut app, key, &["s_bbbbbbbbbbbbbbbb"]);
    assert_eq!(
        question(&app),
        "Delete filed work (s_bbbbbbbbbbbbbbbb)? It cannot be undone · Enter delete · Esc keep"
    );
    let now = fakes::clock::FakeClock::new().now();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, now) else {
        panic!("Enter deletes");
    };
    let lines = commands(sents.into_iter().map(|sent| sent.line).collect());
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "delete");
    assert_eq!(lines[0]["args"]["session"], "s_bbbbbbbbbbbbbbbb");
    app.on_line(forgot("session_deleted", "s_bbbbbbbbbbbbbbbb", "-w"));
    let id = contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned());
    assert!(!app.home.sessions.is_archived(&id));
    assert!(app.home.sessions.by_key(key).is_none());
}

#[test]
fn backspace_on_an_archived_row_does_nothing() {
    let mut app = home_with_archived_row();
    drawn(&mut app);
    let key = row_key(&app, "s_bbbbbbbbbbbbbbbb");
    app.focus = Some(crate::mouse::TargetId::Home(Spot::Entry(key)));
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Backspace, now), Effect::None);
    assert!(app.home.questions.prompt().is_none());
}

#[test]
fn backspace_on_a_focused_exited_row_archives_without_a_question() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_aaaaaaaaaaaaaaaa", "old work");
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    let Effect::Send(lines) = app.on_key(Key::Backspace, now) else {
        panic!("Backspace archives");
    };
    assert_eq!(lines.len(), 1);
    let line: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(line["command"], "archive");
    assert_eq!(line["args"]["session"], "s_aaaaaaaaaaaaaaaa");
    assert!(app.home.questions.prompt().is_none());
}

#[test]
fn delete_on_a_focused_crashed_row_asks() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    app.on_line(accepted(
        &recent,
        json!({"sessions": [crashed("s_aaaaaaaaaaaaaaaa", "dead work")]}),
    ));
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    delete_first_row(&mut app);
    assert_eq!(
        question(&app),
        "Delete dead work (s_aaaaaaaaaaaaaaaa)? It cannot be undone · Enter delete · Esc keep"
    );
}

#[test]
fn backspace_on_a_focused_crashed_row_archives_without_a_question() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    app.on_line(accepted(
        &recent,
        json!({"sessions": [crashed("s_aaaaaaaaaaaaaaaa", "dead work")]}),
    ));
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    let Effect::Send(lines) = app.on_key(Key::Backspace, now) else {
        panic!("Backspace archives a crashed row");
    };
    let lines = commands(lines);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "archive");
    assert_eq!(lines[0]["args"]["session"], "s_aaaaaaaaaaaaaaaa");
    assert!(app.home.questions.prompt().is_none());
}

#[test]
fn backspace_on_a_focused_live_row_does_nothing() {
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(app.on_key(Key::Backspace, now), Effect::None);
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · Delete stop · F1 keys · Ctrl+C quit"
    );
}

#[test]
fn backspace_on_a_focused_exited_row_with_the_link_down_sends_nothing() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_aaaaaaaaaaaaaaaa", "old work");
    drawn(&mut app);
    // The link drops with the exited row focused: with nowhere to send,
    // Backspace must not queue an archive behind the outage.
    app.disconnected();
    let key = row_key(&app, "s_aaaaaaaaaaaaaaaa");
    app.focus = Some(crate::mouse::TargetId::Home(Spot::Entry(key)));
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Backspace, now), Effect::None);
    assert!(app.home.questions.prompt().is_none());
}

#[test]
fn backspace_on_a_focused_unreadable_exited_row_sends_nothing() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    let mut envelope = status("s_aaaaaaaaaaaaaaaa");
    if let crate::link::Line::Session(status) = &mut envelope {
        status.schema_version = contract::SCHEMA_VERSION + 1;
    }
    app.on_line(envelope);
    // The row exits after its status stopped parsing: still unreadable,
    // so Backspace must not archive what the terminal cannot read.
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    drawn(&mut app);
    let key = row_key(&app, "s_aaaaaaaaaaaaaaaa");
    app.focus = Some(crate::mouse::TargetId::Home(Spot::Entry(key)));
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Backspace, now), Effect::None);
    assert!(app.home.questions.prompt().is_none());
}

#[test]
fn backspace_with_focus_on_another_stop_is_still_swallowed() {
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    drawn(&mut app);
    app.focus = Some(crate::mouse::TargetId::Home(Spot::Workspace));
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Backspace, now), Effect::None);
    assert_eq!(app.on_edit(crate::keys::Edit::Delete), Effect::None);
    assert!(!app.quit_open());
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · F1 keys · Ctrl+C quit"
    );
    assert!(app.input().expand().is_empty());
}

#[test]
fn enter_sends_delete_without_cascade() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_aaaaaaaaaaaaaaaa", "old work");
    delete_first_row(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let crate::app::Effect::SendTracked(sents) = app.on_key(Key::Enter, now) else {
        panic!("Enter deletes");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let lines = commands(lines);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "delete");
    assert_eq!(
        lines[0]["args"],
        json!({
            "session": "s_aaaaaaaaaaaaaaaa",
            "cascade": true,
            "expect": ["s_aaaaaaaaaaaaaaaa"]
        })
    );
}

#[test]
fn esc_sends_nothing() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_aaaaaaaaaaaaaaaa", "old work");
    delete_first_row(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Esc, now), Effect::None);
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · Delete delete · Backspace archive · F1 keys · Ctrl+C quit"
    );
}

/// Draws `app` at 80x24, returning its text and targets.
fn drawn_frame(app: &App) -> (String, Vec<crate::mouse::Target>) {
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let targets = crate::view::render(app, area, &mut buf, None);
    (crate::view::text(&buf), targets)
}

#[test]
fn clicking_the_drawn_cross_keeps_the_session() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_aaaaaaaaaaaaaaaa", "old work");
    delete_first_row(&mut app);
    // The draw holds exactly one ✕ target, ending the title row.
    let (text, targets) = drawn_frame(&app);
    let title = text
        .lines()
        .position(|row| row.contains("Delete session"))
        .unwrap_or_else(|| panic!("a title row"));
    let keep: Vec<_> = targets
        .iter()
        .filter(|target| target.id == crate::mouse::TargetId::Home(Spot::Keep))
        .collect();
    assert_eq!(keep.len(), 1, "one ✕ target");
    assert_eq!(keep[0].rect.y, u16::try_from(title).unwrap_or(u16::MAX));
    assert_eq!((keep[0].rect.width, keep[0].rect.height), (1, 1));
    let row = text
        .lines()
        .nth(title)
        .unwrap_or_else(|| panic!("a title row"));
    let before: String = row.chars().take(keep[0].rect.x as usize).collect();
    assert!(
        before.contains("Delete session"),
        "the ✕ ends the title: {row}"
    );
    assert_eq!(
        row.chars().nth(keep[0].rect.x as usize),
        Some('✕'),
        "the target is the ✕: {row}"
    );
    // Clicking it closes the question without sending a command.
    assert_eq!(
        app.on_click(crate::mouse::TargetId::Home(Spot::Keep)),
        Effect::None
    );
    assert!(question(&app).is_empty(), "the question closes");
    assert_eq!(
        app.home_screen()
            .map(|screen| crate::home::home_test_rows(&screen).len())
            .unwrap_or_default(),
        1,
        "the session row remains"
    );
}

#[test]
fn clicking_the_cross_on_the_cascade_question_keeps_everything() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_0123456789abcdef", "fix the parser");
    let key = keys(&app)[0];
    ask_row_delete(
        &mut app,
        key,
        &[
            "s_0123456789abcdef",
            "s_1111111111111111",
            "s_2222222222222222",
        ],
    );
    let (_, targets) = drawn_frame(&app);
    assert_eq!(
        targets
            .iter()
            .filter(|target| target.id == crate::mouse::TargetId::Home(Spot::Keep))
            .count(),
        1,
        "one ✕ target"
    );
    assert_eq!(
        app.on_click(crate::mouse::TargetId::Home(Spot::Keep)),
        Effect::None
    );
    assert!(question(&app).is_empty(), "the question closes");
    assert_eq!(
        app.home_screen()
            .map(|screen| crate::home::home_test_rows(&screen).len())
            .unwrap_or_default(),
        1,
        "the session row remains"
    );
}

#[test]
fn a_stale_keep_click_changes_nothing() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_aaaaaaaaaaaaaaaa", "old work");
    assert!(question(&app).is_empty(), "no question is open");
    assert_eq!(
        app.on_click(crate::mouse::TargetId::Home(Spot::Keep)),
        Effect::None
    );
    assert!(question(&app).is_empty(), "no question opens");
}

#[test]
fn a_keep_click_leaves_the_quit_question_open() {
    let mut app = home_with(80, 24, launch());
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        "busy work",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    app.quit();
    assert!(app.quit_open(), "the quit question is open");
    assert_eq!(
        app.on_click(crate::mouse::TargetId::Home(Spot::Keep)),
        Effect::None
    );
    assert!(app.quit_open(), "the quit question stays open");
}

#[test]
fn clicks_on_the_delete_frame_do_nothing() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_aaaaaaaaaaaaaaaa", "old work");
    delete_first_row(&mut app);
    let asked = question(&app);
    assert!(!asked.is_empty(), "the question is open");
    let (text, targets) = drawn_frame(&app);
    // One slab-wide target over every frame row, under the ✕.
    let slabs: Vec<_> = targets
        .iter()
        .filter(|target| target.id == crate::mouse::TargetId::Home(Spot::Question))
        .collect();
    assert_eq!(slabs.len(), 1, "one slab target");
    let slab = slabs[0].rect;
    let rows: Vec<&str> = text.lines().collect();
    let title = u16::try_from(
        rows.iter()
            .position(|row| row.contains("Delete session"))
            .unwrap_or_else(|| panic!("a title row")),
    )
    .unwrap_or(u16::MAX);
    let body = u16::try_from(
        rows.iter()
            .position(|row| row.contains("Delete old work"))
            .unwrap_or_else(|| panic!("a body row")),
    )
    .unwrap_or(u16::MAX);
    let footer = u16::try_from(
        rows.iter()
            .position(|row| row.contains("Enter delete · Esc keep"))
            .unwrap_or_else(|| panic!("a footer row")),
    )
    .unwrap_or(u16::MAX);
    // The title row away from the ✕, both edge rows, a pad row, a
    // body row and the footer row all hit the slab, and clicking
    // opens nothing and replaces no question.
    for (col, row) in [
        (slab.x.saturating_add(2), title),
        (slab.x.saturating_add(5), slab.y),
        (slab.x.saturating_add(5), slab.y.saturating_add(1)),
        (slab.x.saturating_add(5), body),
        (slab.x.saturating_add(5), footer),
        (slab.x.saturating_add(5), slab.bottom().saturating_sub(1)),
    ] {
        assert_eq!(
            crate::mouse::hit(&targets, col, row),
            Some(crate::mouse::TargetId::Home(Spot::Question)),
            "a frame cell at {col},{row} hits the slab"
        );
        assert_eq!(
            app.on_click(crate::mouse::TargetId::Home(Spot::Question)),
            Effect::None
        );
    }
    assert_eq!(question(&app), asked, "the question stays");
    assert!(app.session().is_none(), "no session opens");
}

#[test]
fn hovering_the_delete_slab_tints_nothing() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_aaaaaaaaaaaaaaaa", "old work");
    delete_first_row(&mut app);
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut plain = ratatui::buffer::Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut plain, None);
    let slab = targets
        .iter()
        .find(|target| target.id == crate::mouse::TargetId::Home(Spot::Question))
        .unwrap_or_else(|| panic!("a slab target"))
        .rect;
    let keep = targets
        .iter()
        .find(|target| target.id == crate::mouse::TargetId::Home(Spot::Keep))
        .unwrap_or_else(|| panic!("a ✕ target"))
        .rect;
    // A body cell under the pointer draws as without one.
    let mut hovered = ratatui::buffer::Buffer::empty(area);
    crate::view::render(
        &app,
        area,
        &mut hovered,
        Some((slab.x.saturating_add(5), slab.y.saturating_add(4))),
    );
    assert_eq!(hovered, plain, "no lift on the slab");
    // The ✕ still lifts, so the comparison above is sensitive.
    let mut crossed = ratatui::buffer::Buffer::empty(area);
    crate::view::render(&app, area, &mut crossed, Some((keep.x, keep.y)));
    assert_ne!(crossed, plain, "the ✕ lifts");
}

#[test]
fn other_keys_do_nothing_in_the_question() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_aaaaaaaaaaaaaaaa", "old work");
    delete_first_row(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Char('x'), now), Effect::None);
    assert!(app.input().expand().is_empty());
    assert_eq!(
        question(&app),
        "Delete old work (s_aaaaaaaaaaaaaaaa)? It cannot be undone · Enter delete · Esc keep"
    );
}

#[test]
fn ctrl_c_passes_through_the_question() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_aaaaaaaaaaaaaaaa", "old work");
    delete_first_row(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::CtrlC, now), Effect::None);
    assert!(app.hint());
}

#[test]
fn up_and_down_scroll_the_delete_question() {
    let mut app = home_with(80, 24, launch());
    // A small screen: the cascade question wraps past what fits, so the
    // offset scrolls by one row.
    app.set_size(60, 12);
    exited_row(&mut app, "s_0123456789abcdef", "fix the parser");
    let key = keys(&app)[0];
    ask_row_delete(
        &mut app,
        key,
        &[
            "s_0123456789abcdef",
            "s_1111111111111111",
            "s_2222222222222222",
        ],
    );
    let now = fakes::clock::FakeClock::new().now();
    // Down and Up scroll the wrapped rows past the screen: Down toward
    // the later rows, holding at the last one, Up back toward the
    // first, holding at the top.
    assert_eq!(question_scroll(&app), 0);
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(question_scroll(&app), 1);
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(question_scroll(&app), 1);
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(question_scroll(&app), 0);
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(question_scroll(&app), 0);
    assert!(!question(&app).is_empty(), "the question stays open");
}

#[test]
fn an_accepted_delete_removes_the_row_and_asks_recent_again() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    app.on_line(accepted(
        &recent,
        json!({"sessions": [
            exited("s_aaaaaaaaaaaaaaaa", "old work"),
            exited("s_bbbbbbbbbbbbbbbb", "older work"),
        ]}),
    ));
    delete_first_row(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let crate::app::Effect::SendTracked(sents) = app.on_key(Key::Enter, now) else {
        panic!("Enter deletes");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let delete = commands(lines)[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"))
        .to_owned();
    let lines = commands(app.on_line(accepted(&delete, json!({}))));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "recent");
    assert_eq!(lines[0]["args"], json!({}));
    assert_eq!(rows(&app), ["○  older work"]);
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · F1 keys · Ctrl+C quit"
    );
}

#[test]
fn a_stale_delete_refusal_notes_the_row_without_asking_again() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_0123456789abcdef", "fix the parser");
    delete_first_row(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let crate::app::Effect::SendTracked(sents) = app.on_key(Key::Enter, now) else {
        panic!("Enter deletes");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let delete = commands(lines)[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"))
        .to_owned();
    let message = "The sessions this delete would remove are now `s_0123456789abcdef`, \
        `s_1111111111111111`, `s_3333333333333333`. Nothing was deleted.";
    assert!(
        app.on_line(hub_refused(&delete, "stale_request", message))
            .is_empty()
    );
    let noted = message;
    assert_eq!(listed(&app), [format!("○  fix the parser  {noted}")]);
    assert_eq!(app.notice(), Some(noted));
    assert!(app.home.questions.prompt().is_none());
}

#[test]
fn a_dependents_refusal_with_no_other_ids_notes_the_row() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_0123456789abcdef", "fix the parser");
    delete_first_row(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let crate::app::Effect::SendTracked(sents) = app.on_key(Key::Enter, now) else {
        panic!("Enter deletes");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let delete = commands(lines)[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"))
        .to_owned();
    let message = "Session `s_0123456789abcdef` has sessions that continue it: \
        `s_0123456789abcdef`. `--cascade` deletes them too.";
    assert!(
        app.on_line(hub_refused(&delete, "session_has_dependents", message))
            .is_empty()
    );
    assert_eq!(listed(&app), [format!("○  fix the parser  {message}")]);
    assert_eq!(app.notice(), Some(message));
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · Delete delete · Backspace archive · F1 keys · Ctrl+C quit"
    );
    // The notice carries the refusal's own code, not a default.
    assert!(app.notices().iter().any(|line| matches!(
        line,
        crate::app::NoticeLine::Notice { code, text, .. }
        if *code == ErrorCode::SessionHasDependents && text == message
    )));
}

#[test]
fn a_refusal_code_is_the_payload_code_or_malformed() {
    // An empty code is no code: the notice then reads `malformed`.
    let payload = |value: Value| value.as_object().cloned().unwrap_or_default();
    assert_eq!(
        super::refusal_code(&payload(json!({"code": "session_held"}))),
        ErrorCode::SessionHeld
    );
    assert_eq!(
        super::refusal_code(&payload(json!({"code": ""}))),
        ErrorCode::Malformed
    );
    assert_eq!(
        super::refusal_code(&payload(json!({}))),
        ErrorCode::Malformed
    );
}

#[test]
fn a_refused_cascade_delete_notes_the_row() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_0123456789abcdef", "fix the parser");
    delete_first_row(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let crate::app::Effect::SendTracked(sents) = app.on_key(Key::Enter, now) else {
        panic!("Enter deletes");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let delete = commands(lines)[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"))
        .to_owned();
    let message = "Session `s_0123456789abcdef` is held.";
    assert!(
        app.on_line(hub_refused(&delete, "session_held", message))
            .is_empty()
    );
    assert_eq!(listed(&app), [format!("○  fix the parser  {message}")]);
    assert_eq!(app.notice(), Some(message));
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · Delete delete · Backspace archive · F1 keys · Ctrl+C quit"
    );
}

#[test]
fn unreadable_rows_have_no_x() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    let mut envelope = live(
        "s_bbbbbbbbbbbbbbbb",
        "tidy docs",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    );
    if let crate::link::Line::Session(status) = &mut envelope {
        status.schema_version = contract::SCHEMA_VERSION + 1;
    }
    app.on_line(envelope);
    app.on_line(accepted(
        &recent,
        json!({"sessions": [exited("s_cccccccccccccccc", "old work")]}),
    ));
    // A readable live row ends in a ✕; exited and unreadable rows have
    // none.
    let screen = app.home_screen().unwrap_or_else(|| panic!("home screen"));
    let rows = crate::home::home_test_rows(&screen);
    let has_x: Vec<bool> = screen
        .list
        .iter()
        .filter_map(|line| match line {
            crate::home::ListLine::Live { stop, .. } => Some(*stop),
            crate::home::ListLine::Exited { .. } => Some(false),
            crate::home::ListLine::Head { .. }
            | crate::home::ListLine::ExitedHead { .. }
            | crate::home::ListLine::More { .. }
            | crate::home::ListLine::ArchivedHead { .. } => None,
        })
        .collect();
    assert_eq!(rows.len(), 3);
    assert!(has_x[0]);
    assert!(!has_x[1]);
    assert!(!has_x[2]);
}

#[test]
fn x_on_an_unreadable_row_says_so() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    let mut envelope = status("s_aaaaaaaaaaaaaaaa");
    if let crate::link::Line::Session(status) = &mut envelope {
        status.schema_version = contract::SCHEMA_VERSION + 1;
    }
    app.on_line(envelope);
    assert_eq!(click_stop(&mut app), Effect::None);
    assert_eq!(
        app.notice(),
        Some("Cannot attach: its status did not parse.")
    );
    assert!(app.notices().iter().any(|line| matches!(
        line,
        crate::app::NoticeLine::Notice { code, text, .. }
        if *code == ErrorCode::SessionHeld
            && text == "Cannot attach: its status did not parse."
    )));
}

#[test]
fn enter_with_the_link_down_keeps_the_question() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_aaaaaaaaaaaaaaaa", "old work");
    delete_first_row(&mut app);
    app.disconnected();
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(
        question(&app),
        "Delete old work (s_aaaaaaaaaaaaaaaa)? It cannot be undone · Enter delete · Esc keep"
    );
}

#[test]
fn an_accepted_close_changes_nothing() {
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    let lines = stop(&mut app);
    let close = lines[1]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("close id"));
    assert!(
        app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", close))
            .is_empty()
    );
    assert_eq!(listed(&app), ["●  fix the parser", "✓  tidy docs"]);
    assert_eq!(app.notice(), None);
}

#[test]
fn backspace_with_the_box_focused_edits_the_draft() {
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    drawn(&mut app);
    type_text(&mut app, "x");
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Backspace, now), Effect::None);
    assert!(app.input().expand().is_empty());
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · F1 keys · Ctrl+C quit"
    );
}

#[test]
fn delete_edit_in_the_question_does_nothing() {
    let mut app = home_with(80, 24, launch());
    exited_row(&mut app, "s_aaaaaaaaaaaaaaaa", "old work");
    delete_first_row(&mut app);
    assert_eq!(app.on_edit(crate::keys::Edit::Delete), Effect::None);
    assert_eq!(
        question(&app),
        "Delete old work (s_aaaaaaaaaaaaaaaa)? It cannot be undone · Enter delete · Esc keep"
    );
}

#[test]
fn stop_on_a_key_with_no_row_does_nothing() {
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    assert_eq!(app.home_click(Spot::Stop(999)), Effect::None);
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · F1 keys · Ctrl+C quit"
    );
}

#[test]
fn y_on_a_focused_x_copies_nothing() {
    let mut app = home_with(80, 24, launch());
    two_rows(&mut app);
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    // ↑ focuses the last row, then another ↑ reaches the first; j steps
    // onto its ✕.
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(keys(&app)[0])))
    );
    assert_eq!(app.on_key(Key::Char('j'), now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Stop(keys(&app)[0])))
    );
    assert_eq!(app.on_key(Key::Char('y'), now), Effect::None);
}

#[test]
fn a_crashed_left_marks_the_known_row_crashed() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        "tidy docs",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
    // A crash marks the known row in place; the other row keeps working.
    assert!(
        app.on_line(left("s_aaaaaaaaaaaaaaaa", "crashed"))
            .is_empty()
    );
    assert_eq!(rows(&app), ["✗  fix the parser", "✓  tidy docs"]);
}

#[test]
fn an_accepted_hub_acknowledgement_ends_the_open() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    let lines = open_first(&mut app);
    let ack = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("ack id"))
        .to_owned();
    // Accepting the open's last subscribe ends the gate: the session
    // stays attached, with no note and no notice.
    assert!(app.on_line(accepted(&ack, json!({}))).is_empty());
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some("s_aaaaaaaaaaaaaaaa")
    );
    assert!(!app.on_home());
    assert!(app.notice().is_none());
}

#[test]
fn statuses_gate_only_the_opening_session() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        "tidy docs",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    open_first(&mut app);
    // While the first row opens, its statuses fold into its row and are
    // dropped; another session's statuses still reach the conversation.
    assert!(
        app.home_line(&live(
            "s_aaaaaaaaaaaaaaaa",
            "renamed",
            "/w",
            "-w",
            json!({"state": "streaming"}),
        ))
        .is_some()
    );
    assert!(
        app.home_line(&live(
            "s_bbbbbbbbbbbbbbbb",
            "renamed",
            "/w",
            "-w",
            json!({"state": "streaming"}),
        ))
        .is_none()
    );
}

#[test]
fn a_rejected_lower_while_home_sends_no_subscribe() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        "tidy docs",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    // The second row opens at `summary`, then raises to `full`;
    // going home lowers it, with the lowering subscribe in flight.
    let second = keys(&app)[1];
    let lines = open(&mut app, second);
    let first_stage = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first stage id"))
        .to_owned();
    accept_summary(&mut app, "s_bbbbbbbbbbbbbbbb", &first_stage);
    let raise: Value = serde_json::from_str(&app.take_raise().unwrap_or_else(|| panic!("a raise")))
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(raise["args"]["level"], "full");
    let raised = raise["id"].as_str().unwrap_or_else(|| panic!("raised id"));
    assert!(
        app.on_line(session_accepted("s_bbbbbbbbbbbbbbbb", raised))
            .is_empty()
    );
    let Effect::Send(lines) = enter_text(&mut app, "/home") else {
        panic!("going home lowers");
    };
    assert_eq!(lines.len(), 1);
    let lower: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(lower["command"], "subscribe");
    assert_eq!(lower["args"]["level"], "summary");
    let lowering = lower["id"]
        .as_str()
        .unwrap_or_else(|| panic!("lowering id"))
        .to_owned();
    // Refusing the lowering while home sends nothing more: the accepted
    // level stays `full` without another subscribe.
    assert!(
        app.on_line(session_refused(
            "s_bbbbbbbbbbbbbbbb",
            &lowering,
            "session_held",
            "held by another process"
        ))
        .is_empty()
    );
}

#[test]
fn home_rows_include_an_unscoped_project_below_the_fold() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    for n in 0..9u8 {
        let session = format!("s_{n:016x}");
        app.on_line(live(
            &session,
            "fix the parser",
            "/w",
            "-w",
            json!({"state": "idle"}),
        ));
    }
    // The tenth row lives in another project: outside git it still
    // lists, below the fold.
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "away",
        "/lens",
        "-other",
        json!({"state": "idle"}),
    ));
    for n in 9..14u8 {
        let session = format!("s_{n:016x}");
        app.on_line(live(
            &session,
            "fix the parser",
            "/w",
            "-w",
            json!({"state": "idle"}),
        ));
    }
    let screen = app
        .home_screen()
        .unwrap_or_else(|| panic!("the home screen"));
    assert_eq!(crate::home::home_test_rows(&screen).len(), 15);
    assert!(
        crate::home::home_test_rows(&screen)
            .iter()
            .any(|(_, row)| row.contains("away")),
        "the other project's session remains visible"
    );
}

#[test]
fn an_accepted_delete_closes_its_question() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    app.on_line(accepted(
        &recent,
        json!({"sessions": [
            exited("s_aaaaaaaaaaaaaaaa", "old work"),
            exited("s_bbbbbbbbbbbbbbbb", "older work"),
        ]}),
    ));
    delete_first_row(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let crate::app::Effect::SendTracked(sents) = app.on_key(Key::Enter, now) else {
        panic!("Enter deletes");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let delete = commands(lines)[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"))
        .to_owned();
    app.on_line(accepted(&delete, json!({})));
    assert_eq!(rows(&app), ["○  older work"]);
    // Its answer closes the question it asked about: the prompt clears,
    // so the drawn question goes with it.
    assert!(app.home.questions.prompt().is_none());
    assert!(
        app.home_screen()
            .is_some_and(|screen| screen.question.is_none())
    );
}

#[test]
fn an_answer_for_another_delete_keeps_the_newer_question() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    app.on_line(accepted(
        &recent,
        json!({"sessions": [
            exited("s_aaaaaaaaaaaaaaaa", "old work"),
            exited("s_bbbbbbbbbbbbbbbb", "older work"),
        ]}),
    ));
    delete_first_row(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let crate::app::Effect::SendTracked(sents) = app.on_key(Key::Enter, now) else {
        panic!("Enter deletes");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let delete = commands(lines)[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"))
        .to_owned();
    // Esc closes the question without settling its ask: the hub still
    // answers the sent delete. A newer question asks about the second
    // row; the first row's answer leaves it open.
    assert_eq!(app.on_key(Key::Esc, now), Effect::None);
    let second = keys(&app)[1];
    ask_row_delete(&mut app, second, &["s_bbbbbbbbbbbbbbbb"]);
    app.on_line(accepted(&delete, json!({})));
    assert_eq!(rows(&app), ["○  older work"]);
    assert!(
        question(&app).contains("s_bbbbbbbbbbbbbbbb"),
        "the newer question stays open"
    );
}

#[test]
fn an_accepted_delete_asks_the_first_page_unscoped() {
    let mut app = git_home();
    let (_, recent) = linked(&mut app);
    app.on_line(accepted(
        &recent,
        json!({"sessions": [
            exited("s_aaaaaaaaaaaaaaaa", "old work"),
            exited("s_bbbbbbbbbbbbbbbb", "older work"),
        ]}),
    ));
    delete_first_row(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let crate::app::Effect::SendTracked(sents) = app.on_key(Key::Enter, now) else {
        panic!("Enter deletes");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let delete = commands(lines)[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"))
        .to_owned();
    let lines = commands(app.on_line(accepted(&delete, json!({}))));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "recent");
    assert_eq!(lines[0]["args"], json!({}));
}

#[test]
fn the_next_page_in_git_is_unscoped() {
    let mut app = git_home();
    let (_, recent) = linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    answer_recent(&mut app, &recent, &[("s_bbbbbbbbbbbbbbbb", "old work")]);
    focus_last(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let Effect::SendTracked(sents) = app.on_key(Key::Down, now) else {
        panic!("the last row asks the next page");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    assert_eq!(lines.len(), 1);
    let line: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(line["command"], "recent");
    assert_eq!(line["args"], json!({"before": "s_bbbbbbbbbbbbbbbb"}));
}

/// A live `session_status` for `session` in `workspace`, in git on
/// `main`.
fn git_live(session: &str, name: &str, workspace: &str) -> Line {
    live(
        session,
        name,
        workspace,
        "-w",
        json!({"state": "idle", "git": {"branch": "main"}}),
    )
}

/// Whether home draws the new worktree switch.
fn shows_switch(app: &App) -> bool {
    chips(app).iter().any(|chip| chip.contains("new worktree"))
}

#[test]
fn the_switch_is_hidden_outside_git() {
    // Even with a git row in the launch workspace: outside git the
    // launch directory decides, and it is not in git.
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(git_live("s_aaaaaaaaaaaaaaaa", "fix the parser", "/w"));
    assert!(!shows_switch(&app));
    assert_eq!(
        chips(&app),
        [
            "[w]",
            "[test/model]",
            "[thinking: default]",
            "[reviewer: auto]",
            "Enter starts a session",
        ]
    );
}

#[test]
fn a_chosen_row_workspace_takes_its_git_flag() {
    let mut app = git_home();
    linked(&mut app);
    app.on_line(git_live("s_aaaaaaaaaaaaaaaa", "git work", "/git-ws"));
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        "plain work",
        "/plain-ws",
        "-w",
        json!({"state": "idle"}),
    ));
    // The launch directory is in git, so the switch shows, off.
    assert_eq!(
        chips(&app),
        [
            "[w]",
            "[ ] new worktree",
            "[test/model]",
            "[thinking: default]",
            "[reviewer: auto]",
            "Enter starts a session",
        ]
    );
    // Turning it on, then choosing the workspace without git: hidden,
    // and the choice turns the switch off.
    assert_eq!(app.home_click(Spot::Worktree), Effect::None);
    assert_eq!(chips(&app)[1], "[x] new worktree");
    open_on_recents(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(chips(&app)[0], "[plain-ws]");
    assert!(!shows_switch(&app));
    // Choosing the workspace with git shows the switch again, off: the
    // earlier choice turned it off.
    open_on_recents(&mut app);
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(chips(&app)[0], "[git-ws]");
    assert_eq!(chips(&app)[1], "[ ] new worktree");
}

#[test]
fn choosing_the_launch_workspace_with_no_rows_keeps_the_switch() {
    // No row names the launch directory, so reading the feed would
    // lose the flag: the choice keeps the launch flag.
    let mut app = git_home();
    linked(&mut app);
    assert!(shows_switch(&app));
    open_on_recents(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(chips(&app)[0], "[w]");
    assert!(shows_switch(&app));
}

#[test]
fn a_chosen_workspace_keeps_the_switch_after_its_row_leaves() {
    // The flag is read when the workspace is chosen, so dropping its
    // backing row keeps the switch.
    let mut app = git_home();
    linked(&mut app);
    app.on_line(git_live("s_aaaaaaaaaaaaaaaa", "git work", "/git-ws"));
    open_on_recents(&mut app);
    assert_eq!(app.home_click(Spot::Pick(1)), Effect::None);
    assert_eq!(chips(&app)[0], "[git-ws]");
    assert!(shows_switch(&app));
    app.home
        .sessions
        .remove(&contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    assert!(rows(&app).is_empty());
    assert_eq!(chips(&app)[0], "[git-ws]");
    assert!(shows_switch(&app));
}

#[test]
fn outside_git_choosing_a_plain_workspace_hides_the_switch() {
    // The launch directory is outside git, and a git row elsewhere
    // must not leak its flag into the chosen workspace.
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(git_live("s_aaaaaaaaaaaaaaaa", "git work", "/git-ws"));
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        "plain work",
        "/plain-ws",
        "-w",
        json!({"state": "idle"}),
    ));
    assert!(!shows_switch(&app));
    open_on_recents(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(chips(&app)[0], "[plain-ws]");
    assert!(!shows_switch(&app));
}

#[test]
fn clicking_a_picker_row_resets_the_switch_off() {
    let mut app = git_home();
    linked(&mut app);
    app.on_line(git_live("s_aaaaaaaaaaaaaaaa", "git work", "/git-ws"));
    assert_eq!(app.home_click(Spot::Worktree), Effect::None);
    assert_eq!(chips(&app)[1], "[x] new worktree");
    open_on_recents(&mut app);
    assert_eq!(app.home_click(Spot::Pick(1)), Effect::None);
    assert_eq!(chips(&app)[0], "[git-ws]");
    assert_eq!(chips(&app)[1], "[ ] new worktree");
}

#[test]
fn clicking_the_switch_toggles_it() {
    let mut app = git_home();
    assert_eq!(chips(&app)[1], "[ ] new worktree");
    assert_eq!(
        app.on_click(crate::mouse::TargetId::Home(Spot::Worktree)),
        Effect::None
    );
    assert_eq!(chips(&app)[1], "[x] new worktree");
    assert_eq!(
        app.on_click(crate::mouse::TargetId::Home(Spot::Worktree)),
        Effect::None
    );
    assert_eq!(chips(&app)[1], "[ ] new worktree");
    // The switch copies and opens nothing.
    assert_eq!(app.home_text(Spot::Worktree), None);
}

#[test]
fn enter_on_the_focused_switch_toggles_it() {
    let mut app = git_home();
    drawn(&mut app);
    app.focus = Some(crate::mouse::TargetId::Home(Spot::Worktree));
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(chips(&app)[1], "[x] new worktree");
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(chips(&app)[1], "[ ] new worktree");
}

#[test]
fn session_start_uses_the_selected_reviewer_mode() {
    for (effective, selected, expected) in [
        (true, "yolo", "reviewer.enabled=false"),
        (false, "auto", "reviewer.enabled=true"),
    ] {
        let mut launch = launch();
        launch.reviewer_enabled = effective;
        let mut app = home_with(80, 24, launch);
        app.on_line(hello());
        let initial = if effective { "auto" } else { "yolo" };
        assert!(chips(&app).contains(&format!("[reviewer: {initial}]")));

        assert_eq!(app.home_click(Spot::Reviewer), Effect::None);
        assert!(chips(&app).contains(&format!("[reviewer: {selected}]")));

        let inherited = format!("reviewer.enabled={effective}");
        app.set_launch_overrides(vec![inherited.clone()]);

        let now = fakes::clock::FakeClock::new().now();
        for ch in "hi".chars() {
            app.on_key(Key::Char(ch), now);
        }
        let Effect::SendTracked(lines) = app.on_key(Key::Enter, now) else {
            panic!("Enter sends the start");
        };
        let line: Value = serde_json::from_str(&lines[0].line).unwrap();
        assert_eq!(line["command"], "start");
        assert_eq!(
            line["args"]["overrides"].as_array().unwrap(),
            &[json!(inherited), json!(expected)]
        );
    }
}

#[test]
fn start_sends_worktree_only_when_the_switch_is_on_and_shown() {
    // Shown and on: the key goes out with the picked workspace.
    let mut app = git_home();
    app.on_line(hello());
    assert_eq!(app.home_click(Spot::Worktree), Effect::None);
    let now = fakes::clock::FakeClock::new().now();
    for ch in "hi".chars() {
        app.on_key(Key::Char(ch), now);
    }
    let Effect::SendTracked(lines) = app.on_key(Key::Enter, now) else {
        panic!("Enter sends the start");
    };
    let line: Value =
        serde_json::from_str(&lines[0].line).unwrap_or_else(|err| panic!("start: {err}"));
    assert_eq!(line["command"], "start");
    assert_eq!(line["args"]["workspace"], "/w");
    assert_eq!(line["args"]["worktree"], true);
    // Shown and off: the key is absent.
    let mut app = git_home();
    assert_eq!(app.start_args().unwrap().worktree, None);
    // Hidden, even with the switch on: the key is absent.
    let mut app = home_with(80, 24, launch());
    assert_eq!(app.home_click(Spot::Worktree), Effect::None);
    let args = app.start_args().unwrap();
    assert_eq!(args.workspace, "/w");
    assert_eq!(args.worktree, None);
}

#[test]
fn start_carries_the_terminal_layer_in_overrides() {
    // No inherited layer, but the selected mode is still explicit.
    let mut app = home_with(80, 24, launch());
    let bare = app.start_args().unwrap();
    assert_eq!(bare.workspace, "/w");
    assert_eq!(
        bare.overrides,
        Some(vec!["reviewer.enabled=true".to_owned()])
    );
    // The layer rides in order, beside the workspace.
    app.set_launch_overrides(vec![
        "model=acme/m".to_owned(),
        "retry.attempts=2".to_owned(),
    ]);
    let args = app.start_args().unwrap();
    assert_eq!(args.workspace, "/w");
    assert_eq!(
        args.overrides,
        Some(vec![
            "model=acme/m".to_owned(),
            "retry.attempts=2".to_owned(),
            "reviewer.enabled=true".to_owned(),
        ])
    );
    assert_eq!(args.worktree, None);
    // Beside the worktree switch: both keys ride.
    let mut app = git_home();
    app.launch_overrides = vec!["model=acme/m".to_owned()];
    assert_eq!(app.home_click(Spot::Worktree), Effect::None);
    let args = app.start_args().unwrap();
    assert_eq!(
        args.overrides,
        Some(vec![
            "model=acme/m".to_owned(),
            "reviewer.enabled=true".to_owned(),
        ])
    );
    assert_eq!(args.worktree, Some(true));
}

/// Focuses the last list stop from the entry bar.
fn focus_last(app: &mut App) {
    drawn(app);
    let last = keys(app)
        .into_iter()
        .last()
        .unwrap_or_else(|| panic!("a row"));
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(last)))
    );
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

/// The delete question home draws, unwrapped.
fn question(app: &App) -> String {
    app.home_screen()
        .and_then(|screen| screen.question)
        .unwrap_or_default()
}

/// The delete question's scroll offset: Up shows earlier rows, Down
/// later ones.
fn question_scroll(app: &App) -> usize {
    app.home_screen()
        .map(|screen| screen.question_scroll)
        .unwrap_or_default()
}

/// Clicks the first row's ✕, with the parsed lines going out.
fn stop(app: &mut App) -> Vec<Value> {
    let key = keys(app)[0];
    match app.home_click(Spot::Stop(key)) {
        Effect::Send(lines) => lines
            .iter()
            .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}")))
            .collect(),
        Effect::SendTracked(sents) => sents
            .iter()
            .map(|sent| {
                let line = &sent.line;
                serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}"))
            })
            .collect(),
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
        | Effect::OpenFile(_) => panic!("the ✕ sends"),
    }
}

/// Clicks the first row's ✕.
fn click_stop(app: &mut App) -> Effect {
    let key = keys(app)[0];
    app.home_click(Spot::Stop(key))
}

/// Starts the row's cascading preview and accepts its exact session set.
fn ask_row_delete(app: &mut App, key: u64, sessions: &[&str]) {
    let target = app
        .home
        .sessions
        .by_key(key)
        .map(|row| row.id.0.clone())
        .unwrap_or_else(|| panic!("row {key}"));
    app.focus = Some(crate::mouse::TargetId::Home(Spot::Entry(key)));
    let effect = app.on_edit(Edit::Delete);
    accept_row_delete_preview(app, effect, &target, sessions);
    assert!(app.home_question_open(), "the delete question is open");
}

/// Accepts a row delete's cascading dry-run answer.
fn accept_row_delete_preview(app: &mut App, effect: Effect, target: &str, sessions: &[&str]) {
    let Effect::SendTracked(sents) = effect else {
        panic!("Delete starts a cascading dry run");
    };
    let discovery = commands(sents.into_iter().map(|sent| sent.line).collect());
    assert_eq!(discovery.len(), 1);
    assert_eq!(discovery[0]["command"], "delete");
    assert_eq!(
        discovery[0]["args"],
        json!({
            "session": target,
            "cascade": true,
            "dry_run": true
        })
    );
    let id = discovery[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("dry-run id"));
    assert!(
        app.on_line(accepted(id, json!({"sessions": sessions, "held": []})))
            .is_empty()
    );
}

/// Opens the delete question for the first row with the Delete key,
/// accepting the hub's cascading dry-run answer.
fn delete_first_row(app: &mut App) {
    let key = keys(app)[0];
    let target = app
        .home
        .sessions
        .by_key(key)
        .map(|row| row.id.0.clone())
        .unwrap_or_else(|| panic!("first row"));
    ask_row_delete(app, key, &[&target]);
}

/// One crashed `recent` row for `session`.
fn crashed(session: &str, name: &str) -> Value {
    json!({
        "session_id": session,
        "ts": 0,
        "project": "-w",
        "workspace": "/w",
        "name": name,
        "how": "crashed",
    })
}

/// An exited row from `recent`, by `session`.
fn exited_row(app: &mut App, session: &str, name: &str) {
    let (_, recent) = linked(app);
    app.on_line(accepted(
        &recent,
        json!({"sessions": [exited(session, name)]}),
    ));
}

#[test]
fn the_foot_names_the_default_keys() {
    let app = home_with(80, 24, launch());
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · F1 keys · Ctrl+C quit"
    );
}

#[test]
fn the_foot_bolds_each_key_and_dims_the_rest() {
    let app = home_with(80, 24, launch());
    let screen = app.home_screen().expect("home draws");
    let foot_line = screen.foot.line();
    let bold: Vec<String> = foot_line
        .spans
        .iter()
        .filter(|span| {
            span.style
                .add_modifier
                .contains(ratatui::style::Modifier::BOLD)
        })
        .map(|span| span.content.to_string())
        .collect();
    // `docs/tui.md`, "Home" (the foot names the keys in this order, each bold with the rest dim).
    assert_eq!(bold, ["Enter", "↑↓", "Shift+↑↓", "F1", "Ctrl+C"]);

    for span in &foot_line.spans {
        if bold.contains(&span.content.to_string()) {
            assert!(
                !span
                    .style
                    .add_modifier
                    .contains(ratatui::style::Modifier::DIM),
                "keys are bold, not dim: {}",
                span.content
            );
        } else {
            assert!(
                span.style
                    .add_modifier
                    .contains(ratatui::style::Modifier::DIM),
                "labels and joiners are dim: {}",
                span.content
            );
            assert!(
                !span
                    .style
                    .add_modifier
                    .contains(ratatui::style::Modifier::BOLD),
                "only keys are bold: {}",
                span.content
            );
        }
    }
}

#[test]
fn the_foot_uses_rebound_labels_in_their_slots() {
    let mut app = home_with(80, 24, launch());
    let mut user = serde_json::Map::new();
    user.insert("key_map".to_owned(), json!("f2"));
    user.insert("open_focused".to_owned(), json!("ctrl+o"));
    user.insert("toggle_ledgers".to_owned(), json!([]));
    user.insert("delete_session".to_owned(), json!("x"));
    app.set_keys(crate::KeysSetup { user });
    assert_eq!(
        foot(&app),
        "Ctrl+O open · ↑↓ move · Shift+↑↓ project · F2 keys · Ctrl+C quit"
    );
    let screen = app.home_screen().expect("home draws");
    let foot_line = screen.foot.line();
    let bold: Vec<String> = foot_line
        .spans
        .iter()
        .filter(|span| {
            span.style
                .add_modifier
                .contains(ratatui::style::Modifier::BOLD)
        })
        .map(|span| span.content.to_string())
        .collect();
    // `docs/tui.md`, "Home" (the foot names the keys in this order, each bold with the rest dim).
    assert_eq!(bold, ["Ctrl+O", "↑↓", "Shift+↑↓", "F2", "Ctrl+C"]);
}

#[test]
fn the_foot_lists_only_the_first_key_of_a_multi_key_list() {
    let mut app = home_with(80, 24, launch());
    let mut user = serde_json::Map::new();
    user.insert("delete_session".to_owned(), json!(["f7", "f8"]));
    app.set_keys(crate::KeysSetup { user });
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · F1 keys · Ctrl+C quit"
    );
}

#[test]
fn the_foot_leaves_open_focused_out_when_unbound() {
    let mut app = home_with(80, 24, launch());
    let mut user = serde_json::Map::new();
    user.insert("open_focused".to_owned(), json!([]));
    app.set_keys(crate::KeysSetup { user });
    assert_eq!(
        foot(&app),
        "↑↓ move · Shift+↑↓ project · F1 keys · Ctrl+C quit"
    );
}

#[test]
fn the_foot_leaves_delete_session_out_when_unbound() {
    let mut app = home_with(80, 24, launch());
    let mut user = serde_json::Map::new();
    user.insert("delete_session".to_owned(), json!([]));
    app.set_keys(crate::KeysSetup { user });
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · F1 keys · Ctrl+C quit"
    );
}

#[test]
fn the_foot_leaves_archive_session_out_when_unbound() {
    let mut app = home_with(80, 24, launch());
    let mut user = serde_json::Map::new();
    user.insert("archive_session".to_owned(), json!([]));
    app.set_keys(crate::KeysSetup { user });
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · F1 keys · Ctrl+C quit"
    );
}

#[test]
fn the_foot_leaves_unbound_pairs_out_without_stray_joiners() {
    let mut app = home_with(80, 24, launch());
    let mut user = serde_json::Map::new();
    user.insert("key_map".to_owned(), json!([]));
    user.insert("open_focused".to_owned(), json!([]));
    app.set_keys(crate::KeysSetup { user });
    assert_eq!(foot(&app), "↑↓ move · Shift+↑↓ project · Ctrl+C quit");
    let mut user = serde_json::Map::new();
    user.insert("key_map".to_owned(), json!([]));
    user.insert("delete_session".to_owned(), json!([]));
    app.set_keys(crate::KeysSetup { user });
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · Ctrl+C quit"
    );
    let mut user = serde_json::Map::new();
    user.insert("open_focused".to_owned(), json!([]));
    user.insert("delete_session".to_owned(), json!([]));
    app.set_keys(crate::KeysSetup { user });
    assert_eq!(
        foot(&app),
        "↑↓ move · Shift+↑↓ project · F1 keys · Ctrl+C quit"
    );
    let mut user = serde_json::Map::new();
    user.insert("delete_session".to_owned(), json!([]));
    user.insert("archive_session".to_owned(), json!([]));
    app.set_keys(crate::KeysSetup { user });
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · F1 keys · Ctrl+C quit"
    );
}

#[test]
fn the_foot_with_nothing_bound_shows_only_move_and_quit() {
    let mut app = home_with(80, 24, launch());
    let mut user = serde_json::Map::new();
    user.insert("key_map".to_owned(), json!([]));
    user.insert("open_focused".to_owned(), json!([]));
    user.insert("focus_project".to_owned(), json!([]));
    user.insert("delete_session".to_owned(), json!([]));
    user.insert("archive_session".to_owned(), json!([]));
    app.set_keys(crate::KeysSetup { user });
    assert_eq!(foot(&app), "↑↓ move · Ctrl+C quit");
}

#[test]
fn the_foot_leaves_focus_project_out_when_unbound() {
    let mut app = home_with(80, 24, launch());
    let mut user = serde_json::Map::new();
    user.insert("focus_project".to_owned(), json!([]));
    app.set_keys(crate::KeysSetup { user });
    assert_eq!(foot(&app), "Enter open · ↑↓ move · F1 keys · Ctrl+C quit");
}

#[test]
fn the_foot_keeps_the_project_wording_on_rebound_keys() {
    let mut app = home_with(80, 24, launch());
    let mut user = serde_json::Map::new();
    user.insert("focus_project".to_owned(), json!(["f9", "f10"]));
    app.set_keys(crate::KeysSetup { user });
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · F1 keys · Ctrl+C quit"
    );
}

#[test]
fn the_foot_shows_the_plain_quit_hint_while_armed() {
    let mut app = home_with(80, 24, launch());
    let now = fakes::clock::FakeClock::new().now();
    app.on_key(Key::CtrlC, now);
    let screen = app.home_screen().expect("home draws");
    let foot_line = screen.foot.line();
    assert_eq!(foot_line.spans.len(), 1);
    let span = &foot_line.spans[0];
    assert_eq!(span.content.as_ref(), crate::app::QUIT_HINT);
    assert!(
        !span
            .style
            .add_modifier
            .contains(ratatui::style::Modifier::BOLD)
    );
    assert!(
        !span
            .style
            .add_modifier
            .contains(ratatui::style::Modifier::DIM)
    );
}

/// Attaches `session` with its live row fed, then goes `/home`: the
/// back key is live for it.
fn home_from(app: &mut App, session: &str) {
    start_session(app, session);
    app.on_line(live(
        session,
        "current work",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    assert!(matches!(enter_text(app, "/home"), Effect::Send(_)));
    assert!(app.on_home());
}

#[test]
fn the_foot_names_the_back_key_after_home_from_a_live_session() {
    // `docs/tui.md`, "Home": the back hint precedes project movement in the ruled live form.
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    home_from(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · → or Esc back · Shift+↑↓ project · F1 keys · Ctrl+C quit"
    );
}

#[test]
fn the_foot_names_the_rebound_back_key() {
    let mut app = home_with(80, 24, launch());
    let mut user = serde_json::Map::new();
    user.insert("close_or_interrupt".to_owned(), json!("f5"));
    app.set_keys(crate::KeysSetup { user });
    linked(&mut app);
    home_from(&mut app, "s_aaaaaaaaaaaaaaaa");
    // `docs/tui.md`, "Home": the back hint precedes project movement in the ruled live form.
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · → or F5 back · Shift+↑↓ project · F1 keys · Ctrl+C quit"
    );
}

#[test]
fn the_foot_leaves_the_back_key_out_when_unbound() {
    let mut app = home_with(80, 24, launch());
    let mut user = serde_json::Map::new();
    user.insert("close_or_interrupt".to_owned(), json!([]));
    app.set_keys(crate::KeysSetup { user });
    linked(&mut app);
    home_from(&mut app, "s_aaaaaaaaaaaaaaaa");
    // `docs/tui.md`, "Home": the back hint precedes project movement in the ruled live form.
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · → back · Shift+↑↓ project · F1 keys · Ctrl+C quit"
    );
}

#[test]
fn the_foot_keeps_quit_named_when_the_key_map_is_unbound() {
    let mut app = home_with(80, 24, launch());
    let mut user = serde_json::Map::new();
    user.insert("key_map".to_owned(), json!([]));
    user.insert("close_or_interrupt".to_owned(), json!([]));
    app.set_keys(crate::KeysSetup { user });
    linked(&mut app);
    home_from(&mut app, "s_aaaaaaaaaaaaaaaa");
    // `docs/tui.md`, "Home": the back hint precedes project movement in the ruled live form.
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · → back · Shift+↑↓ project · Ctrl+C quit"
    );
}

#[test]
fn the_launch_home_foot_names_no_back_key() {
    let app = home_with(80, 24, launch());
    assert!(!foot(&app).contains(" back"));
}

#[test]
fn opening_a_row_then_closing_names_no_back_key() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    home_from(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert!(foot(&app).contains("→ or Esc back"));
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        "other work",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
    let key = app
        .home
        .sessions
        .row(&contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned()))
        .map(|row| row.key)
        .expect("row B");
    open(&mut app, key);
    let Effect::Send(_) = enter_text(&mut app, "/close") else {
        panic!("/close sends");
    };
    assert!(app.on_home());
    assert_eq!(
        foot(&app),
        "Enter open · ↑↓ move · Shift+↑↓ project · F1 keys · Ctrl+C quit"
    );
}

#[test]
fn a_card_switch_then_closing_names_no_back_key() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    home_from(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert!(foot(&app).contains("→ or Esc back"));
    app.on_line(live(
        "s_bbbbbbbbbbbbbbbb",
        "other work",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
    // A card switch: the session on screen left, then the card's
    // session opens as one from home does.
    let _ = app.leave();
    let key = app
        .home
        .sessions
        .row(&contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned()))
        .map(|row| row.key)
        .expect("row B");
    app.open_entry(key);
    let Effect::Send(_) = enter_text(&mut app, "/close") else {
        panic!("/close sends");
    };
    assert!(app.on_home());
    assert!(!foot(&app).contains(" back"));
}

#[test]
fn closing_straight_from_a_session_names_no_back_key() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    let Effect::Send(_) = enter_text(&mut app, "/close") else {
        panic!("/close sends");
    };
    assert!(app.on_home());
    assert!(!foot(&app).contains(" back"));
}

#[test]
fn home_on_home_keeps_the_back_key() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    home_from(&mut app, "s_aaaaaaaaaaaaaaaa");
    let _ = enter_text(&mut app, "/home");
    assert!(app.on_home());
    assert!(foot(&app).contains("→ or Esc back"));
}

#[test]
fn new_on_home_keeps_the_back_key() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    home_from(&mut app, "s_aaaaaaaaaaaaaaaa");
    let _ = enter_text(&mut app, "/new");
    assert!(app.on_home());
    assert!(foot(&app).contains("→ or Esc back"));
}

#[test]
fn the_back_hint_bolds_the_key_and_dims_the_rest() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    home_from(&mut app, "s_aaaaaaaaaaaaaaaa");
    let screen = app.home_screen().expect("home draws");
    let foot_line = screen.foot.line();
    let span = |content: &str| {
        foot_line
            .spans
            .iter()
            .find(|span| span.content.as_ref() == content)
            .unwrap_or_else(|| panic!("{content} draws"))
    };
    for key in ["→", "Esc"] {
        let style = span(key).style;
        assert!(
            style.add_modifier.contains(ratatui::style::Modifier::BOLD),
            "{key} is bold"
        );
        assert!(
            !style.add_modifier.contains(ratatui::style::Modifier::DIM),
            "{key} is not dim"
        );
    }
    for label in [" or ", " back"] {
        let style = span(label).style;
        assert!(
            style.add_modifier.contains(ratatui::style::Modifier::DIM),
            "{label} is dim"
        );
        assert!(
            !style.add_modifier.contains(ratatui::style::Modifier::BOLD),
            "{label} is not bold"
        );
    }
}

/// A steering queue with one row for `session`.
fn steering_queue(session: &str) -> Line {
    Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::SteeringQueue,
            contract::SessionId(session.to_owned()),
            0,
            None,
            None,
            None,
            json!({"messages": [{
                "content": [{"type": "text", "text": "steer me"}],
                "source": "driver",
                "command_id": "c_1",
            }]})
            .as_object()
            .cloned()
            .unwrap_or_default(),
        )
    })
}

#[test]
fn slash_new_from_a_session_with_a_focused_steering_row_lands_on_the_entry_bar() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    start_session(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "current work",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    app.on_line(steering_queue("s_aaaaaaaaaaaaaaaa"));
    app.select_steering(0);
    assert_eq!(app.draft(), "steer me");
    // Esc returns to the box, clearing the steering selection, so
    // `/new` can be typed.
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Esc, now), Effect::None);
    assert_eq!(app.draft(), "");
    assert!(matches!(enter_text(&mut app, "/new"), Effect::Send(_)));
    assert!(app.on_home());
    drawn(&mut app);
    assert_eq!(app.focused(), None);
    assert_eq!(app.draft(), "");
}

#[test]
fn a_left_with_no_ask_in_flight_sends_one_scoped_ask() {
    let mut app = home_with(80, 24, launch());
    app.on_line(hello());
    // An unknown session names no row: no trigger.
    assert!(app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited")).is_empty());
    // A live session's status queues its scoped asks, drained at once
    // (`docs/tui.md`, "The session list": one ask of each in flight per
    // project); this test follows the exited ask.
    let queued = commands(app.on_line(status("s_aaaaaaaaaaaaaaaa")));
    // `docs/tui.md`, "The session list" (one ask of each in flight per project).
    let queued: Vec<Value> = queued
        .into_iter()
        .filter(|line| !is_archived(line))
        .collect();
    assert_eq!(queued.len(), 1);
    let first = line_id(&queued[0]).to_owned();
    // While in flight, the left marks dirty and sends nothing, keeping
    // the held fallback.
    assert!(app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited")).is_empty());
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), None);
    // `docs/tui.md`, "The session list" (newest first) and `docs/tui.md`, "The session list" (sections order).
    assert_eq!(listed(&app), ["○  fix the parser"]);
    // The answer folds the total and sends exactly one follow-up.
    let follow = answer_value(
        &mut app,
        &first,
        json!({"sessions": [exited("s_aaaaaaaaaaaaaaaa", "old")], "total": 1}),
    );
    // `docs/tui.md`, "The session list" (one ask per project; request order is open).
    assert_eq!(fanout_projects(&follow), ["-w"]);
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(1));
    let second = line_id(&follow[0]).to_owned();
    assert!(
        app.on_line(accepted(&second, json!({"sessions": [], "total": 1}),))
            .is_empty()
    );
}

#[test]
fn a_reconnect_drops_totals_and_refetches_every_project() {
    let mut app = home_with(80, 24, launch());
    let (feed, recent) = linked(&mut app);
    assert!(app.on_line(accepted(&feed, json!({}))).is_empty());
    let lines = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [
            exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w"),
            exited_in("s_bbbbbbbbbbbbbbbb", "b", "/other", "-other"),
        ]}),
    );
    let own_id = lines
        .iter()
        .find(|line| line["args"]["project"] == "-w")
        .map(line_id)
        .unwrap_or_else(|| panic!("the launch project's scoped ask"))
        .to_owned();
    assert!(
        app.on_line(accepted(
            &own_id,
            json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")], "total": 7}),
        ))
        .is_empty()
    );
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(7));
    // The drop and the second hello reset the connection state.
    app.disconnected();
    let lines = commands(app.on_line(hello()));
    let kinds: Vec<&str> = lines
        .iter()
        .map(|line| {
            line["command"]
                .as_str()
                .unwrap_or_else(|| panic!("a command: {line}"))
        })
        .collect();
    // The reconnect asks feed, an unscoped recent, scoped refetches, and
    // sessions: assert only presence, not the outgoing order or count, since
    // no `docs/<area>.md` line promises the order.
    assert!(kinds.contains(&"feed"));
    assert!(kinds.contains(&"recent"));
    assert!(kinds.contains(&"sessions"));
    // The scoped refetches cover both projects; request order is open.
    // The archived refetch lines carry a project too, and filter out.
    let scoped: Vec<Value> = lines
        .iter()
        .filter(|line| {
            line.get("args")
                .is_some_and(|args| args.get("project").is_some() && args.get("archived").is_none())
        })
        .cloned()
        .collect();
    let mut projects = fanout_projects(&scoped);
    projects.sort_unstable();
    // `docs/tui.md`, "The session list" (one ask per project).
    assert_eq!(projects, ["-other", "-w"]);
    // The reconnect refetches the archived count beside the exited one
    // (`docs/tui.md`, "The session list": one ask of each in flight per
    // project).
    let mut archived: Vec<&str> = lines
        .iter()
        .filter(|line| is_archived(line))
        .map(|line| {
            line["args"]["project"]
                .as_str()
                .unwrap_or_else(|| panic!("a scoped archived ask: {line}"))
        })
        .collect();
    archived.sort_unstable();
    assert_eq!(archived, ["-other", "-w"]);
    // Totals are empty but rows stay for the refetch.
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), None);
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-other"), None);
    assert_eq!(archived_stored(&app, "-w"), None);
    assert_eq!(archived_stored(&app, "-other"), None);
    // The rows tie on recency, so no `docs/<area>.md` line promises
    // their order: assert the rows as a set.
    let mut rows = listed(&app);
    rows.sort_unstable();
    assert_eq!(rows, ["○  a", "○  b  other"]);
    // The stale scoped answer matches nothing and folds nothing.
    assert!(
        app.on_line(accepted(
            &own_id,
            json!({"sessions": [exited_in("s_z", "z", "/w", "-w")], "total": 9}),
        ))
        .is_empty()
    );
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), None);
    // The rows tie on recency, so no `docs/<area>.md` line promises
    // their order: assert the rows as a set.
    let mut rows = listed(&app);
    rows.sort_unstable();
    assert_eq!(rows, ["○  a", "○  b  other"]);
    // The refetched unscoped page triggers nothing new: both projects
    // already have asks in flight.
    let recent_id = lines
        .iter()
        .find(|line| line["command"] == "recent" && line.get("args") == Some(&json!({})))
        .and_then(|line| line["id"].as_str())
        .unwrap_or_else(|| panic!("recent id"));
    assert!(
        app.on_line(accepted(
            recent_id,
            json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
        ))
        .is_empty()
    );
}

#[test]
fn replayed_status_then_left_only_retriggers_without_counting() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let lines = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    let first = line_id(&lines[0]).to_owned();
    assert!(
        app.on_line(accepted(
            &first,
            json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")], "total": 1}),
        ))
        .is_empty()
    );
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(1));
    // A replayed status for a known section queues nothing and keeps
    // the total.
    assert!(app.on_line(status("s_aaaaaaaaaaaaaaaa")).is_empty());
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(1));
    // A replayed left retriggers one ask without incrementing.
    let queued = commands(app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited")));
    // `docs/tui.md`, "The session list" (one ask per project; request order is open).
    assert_eq!(fanout_projects(&queued), ["-w"]);
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(1));
    // A second replayed left while in flight only marks dirty.
    assert!(app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited")).is_empty());
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(1));
    // Only a fresh scoped answer moves the total, sending the one
    // follow-up the dirty replay earned.
    let second = line_id(&queued[0]).to_owned();
    let follow = answer_value(
        &mut app,
        &second,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")], "total": 2}),
    );
    // `docs/tui.md`, "The session list" (one ask per project; request order is open).
    assert_eq!(fanout_projects(&follow), ["-w"]);
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(2));
    assert!(
        app.on_line(accepted(
            line_id(&follow[0]),
            json!({"sessions": [], "total": 2}),
        ))
        .is_empty()
    );
}

#[test]
fn an_accepted_delete_asks_the_deleted_projects_scoped_page() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let lines = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [
            exited("s_aaaaaaaaaaaaaaaa", "old work"),
            exited_in("s_bbbbbbbbbbbbbbbb", "other", "/other", "-other"),
        ]}),
    );
    let own_id = lines
        .iter()
        .find(|line| line["args"]["project"] == "-w")
        .map(line_id)
        .unwrap_or_else(|| panic!("the launch project's scoped ask"))
        .to_owned();
    let other_id = lines
        .iter()
        .find(|line| line["args"]["project"] == "-other")
        .map(line_id)
        .unwrap_or_else(|| panic!("the other project's scoped ask"))
        .to_owned();
    assert!(
        app.on_line(hub_refused(&other_id, "gone", "no recent"))
            .is_empty()
    );
    assert!(
        app.on_line(accepted(&own_id, json!({"sessions": [], "total": 1})))
            .is_empty()
    );
    delete_first_row(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, now) else {
        panic!("Enter deletes");
    };
    let sent: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let delete = commands(sent)[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"))
        .to_owned();
    let outgoing = commands(app.on_line(accepted(&delete, json!({}))));
    let refill = outgoing
        .iter()
        .find(|line| line["command"] == "recent" && line.get("args") == Some(&json!({})))
        .unwrap_or_else(|| panic!("the unscoped refill"));
    let refill_id = line_id(refill).to_owned();
    let scoped: Vec<Value> = outgoing
        .iter()
        .filter(|line| {
            line.get("args")
                .is_some_and(|args| args.get("project").is_some())
        })
        .cloned()
        .collect();
    // `docs/tui.md`, "The session list" (the delete directly refreshes its project's total).
    assert_eq!(fanout_projects(&scoped), ["-w"]);
    // `docs/tui.md`, "The session list" (newest first) and `docs/tui.md`, "The session list" (sections order).
    assert_eq!(listed(&app), ["○  other  other"]);
    // The refill returns the already-seen project whose scoped ask was
    // refused. It must not retry it without a new trigger.
    assert!(
        answer_value(
            &mut app,
            &refill_id,
            json!({"sessions": [exited_in("s_bbbbbbbbbbbbbbbb", "other", "/other", "-other")]})
        )
        .is_empty()
    );
}

#[test]
fn an_accepted_delete_while_scoped_in_flight_marks_dirty() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let lines = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [
            exited("s_aaaaaaaaaaaaaaaa", "old work"),
            exited_in("s_bbbbbbbbbbbbbbbb", "other", "/other", "-other"),
        ]}),
    );
    let own_id = lines
        .iter()
        .find(|line| line["args"]["project"] == "-w")
        .map(line_id)
        .unwrap_or_else(|| panic!("the launch project's scoped ask"))
        .to_owned();
    delete_first_row(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, now) else {
        panic!("Enter deletes");
    };
    let sent: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let delete = commands(sent)[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("delete id"))
        .to_owned();
    // The scoped ask is still in flight: the refresh keeps the unscoped
    // refill only, marking the project dirty.
    let lines = commands(app.on_line(accepted(&delete, json!({}))));
    // The refresh keeps an unscoped refill with no scoped ask while one is
    // already in flight.
    assert!(
        lines
            .iter()
            .any(|line| line["command"] == "recent" && line.get("args") == Some(&json!({}))),
        "an unscoped refill went out: {lines:?}"
    );
    assert!(
        lines.iter().all(|line| line
            .get("args")
            .and_then(|args| args.get("project"))
            .is_none()),
        "no scoped ask while one is in flight: {lines:?}"
    );
    // Its answer folds and schedules exactly one fresh scoped ask.
    let follow = answer_value(
        &mut app,
        &own_id,
        json!({"sessions": [exited_in("s_cccccccccccccccc", "new", "/w", "-w")], "total": 1}),
    );
    // `docs/tui.md`, "The session list" (one ask per project; request order is open).
    assert_eq!(fanout_projects(&follow), ["-w"]);
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(1));
    // The rows tie on recency, so no `docs/<area>.md` line promises
    // their order: assert the rows as a set.
    let mut rows = listed(&app);
    rows.sort_unstable();
    assert_eq!(rows, ["○  new", "○  other  other"]);
}

#[test]
fn a_new_section_status_queues_one_scoped_ask_for_home_outgoing() {
    let mut app = home_with(80, 24, launch());
    app.on_line(hello());
    // `home_line` returns `None`, so the status reaches the session.
    assert_eq!(app.home_line(&status("s_aaaaaaaaaaaaaaaa")), None);
    // `home_outgoing` drains the queued scoped asks, one of each kind.
    let lines = commands(app.home_outgoing());
    // `docs/tui.md`, "The session list" (one ask of each in flight per
    // project); this test pins the exited ask's shape.
    let lines: Vec<Value> = lines
        .into_iter()
        .filter(|line| !is_archived(line))
        .collect();
    assert_eq!(lines.len(), 1);
    // `docs/invocation.md`, "What the hub speaks" (recent command).
    assert_eq!(lines[0]["command"], "recent");
    assert_eq!(lines[0]["args"]["project"], "-w");
    assert!(lines[0]["args"].get("before").is_none());
    // No duplicate while in flight: the trigger marks dirty instead.
    assert_eq!(app.home_line(&status("s_aaaaaaaaaaaaaaaa")), None);
    assert!(app.home_outgoing().is_empty());
}

#[test]
fn triggers_send_nothing_while_the_link_is_down() {
    let mut app = home_with(80, 24, launch());
    assert_eq!(app.home_line(&status("s_aaaaaaaaaaaaaaaa")), None);
    assert!(app.home_outgoing().is_empty());
    assert_eq!(
        app.home_line(&left("s_aaaaaaaaaaaaaaaa", "exited")),
        Some(Vec::new())
    );
}

/// The `(section head, exited head, more)` counts in draw order: the
/// section's workspace tail, its exited header count, and its More
/// count, skipping rows.
fn list_shapes(app: &App) -> Vec<String> {
    app.home_screen()
        .map(|screen| {
            screen
                .list
                .into_iter()
                .map(|line| match line {
                    ListLine::Head { name, .. } => format!("section {name}"),
                    ListLine::ExitedHead { count } => format!("head {count}"),
                    ListLine::More { count, .. } => format!("more {count}"),
                    ListLine::ArchivedHead { count, .. } => {
                        format!("archived {count}")
                    }
                    ListLine::Exited { .. } | ListLine::Live { .. } => "row".to_owned(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Answers each scoped ask in `lines` with `total` and no rows.
fn answer_scoped_empty(app: &mut App, lines: &[Value], total: usize) {
    // Only the exited asks answer: the archived asks stay in flight, so
    // no archived head draws in these exited-shape tests.
    for line in lines.iter().filter(|line| !is_archived(line)) {
        assert!(
            app.on_line(accepted(
                line_id(line),
                json!({"sessions": [], "total": total})
            ))
            .is_empty()
        );
    }
}

#[test]
fn home_counts_come_from_the_held_total() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [
            exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w"),
            exited_in("s_bbbbbbbbbbbbbbbb", "b", "/other", "-other"),
        ]}),
    );
    let launch_id = fanout
        .iter()
        .find(|line| line["args"]["project"] == "-w")
        .map(line_id)
        .unwrap_or_else(|| panic!("the launch project's scoped ask"))
        .to_owned();
    let other_id = fanout
        .iter()
        .find(|line| line["args"]["project"] == "-other")
        .map(line_id)
        .unwrap_or_else(|| panic!("the other project's scoped ask"))
        .to_owned();
    assert!(
        app.on_line(accepted(&launch_id, json!({"sessions": [], "total": 7})))
            .is_empty()
    );
    assert!(
        app.on_line(accepted(&other_id, json!({"sessions": [], "total": 1})))
            .is_empty()
    );
    // `docs/tui.md`, "The session list" (sections order, exited rows and More, counts from scoped totals).
    assert_eq!(
        list_shapes(&app),
        [
            "section w",
            "head 7",
            "row",
            "more 6",
            "section other",
            "head 1",
            "row",
        ]
    );
    // `More` carries its section's project through its key.
    let key = more_key(&app, "-w").expect("a more row");
    assert_eq!(row_key(&app, "s_aaaaaaaaaaaaaaaa"), key);
    // `docs/tui.md`, "The session list" (More counts from the scoped total).
    assert_eq!(app.home_text(Spot::More(key)).as_deref(), Some("… 6 more"));
}

#[test]
fn home_draws_no_exited_head_at_total_zero() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    answer_scoped_empty(&mut app, &fanout, 0);
    // `docs/tui.md`, "The session list" (exited rows and More, count from the scoped total).
    assert_eq!(list_shapes(&app), ["section w", "row"]);
    // `docs/tui.md`, "The session list" (newest first) and `docs/tui.md`, "The session list" (sections order).
    assert_eq!(listed(&app), ["○  a"]);
}

#[test]
fn home_draws_no_more_when_the_total_meets_the_loaded_rows() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [
            exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w"),
            exited_in("s_bbbbbbbbbbbbbbbb", "b", "/w", "-w"),
        ]}),
    );
    answer_scoped_empty(&mut app, &fanout, 2);
    // `docs/tui.md`, "The session list" (More when rows remain, More counts from the scoped total).
    assert_eq!(list_shapes(&app), ["section w", "head 2", "row", "row"]);
    // The rows tie on recency, so no `docs/<area>.md` line promises
    // their order: assert the rows as a set.
    let mut rows = listed(&app);
    rows.sort_unstable();
    assert_eq!(rows, ["○  a", "○  b"]);
}

#[test]
fn home_more_draws_one_more_at_total_one_above_shown() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [
            exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w"),
            exited_in("s_bbbbbbbbbbbbbbbb", "b", "/w", "-w"),
        ]}),
    );
    answer_scoped_empty(&mut app, &fanout, 3);
    // `docs/tui.md`, "The session list" (exited rows and More, More counts from the scoped total).
    assert_eq!(
        list_shapes(&app),
        ["section w", "head 3", "row", "row", "more 1"]
    );
    let key = more_key(&app, "-w").expect("a more row");
    // `docs/tui.md`, "The session list" (More counts from the scoped total).
    assert_eq!(app.home_text(Spot::More(key)).as_deref(), Some("… 1 more"));
}

#[test]
fn home_draws_no_more_when_the_total_falls_below_loaded() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [
            exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w"),
            exited_in("s_bbbbbbbbbbbbbbbb", "b", "/w", "-w"),
        ]}),
    );
    answer_scoped_empty(&mut app, &fanout, 1);
    // Below loaded rows the count never goes negative and no `More`
    // draws.
    // `docs/tui.md`, "The session list" (More when rows remain, More counts from the scoped total).
    assert_eq!(list_shapes(&app), ["section w", "head 1", "row", "row"]);
}

#[test]
fn enter_on_more_with_more_held_asks_the_next_scoped_page() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    answer_scoped_empty(&mut app, &fanout, 3);
    let key = more_key(&app, "-w").expect("a more row");
    let Effect::SendTracked(sents) = app.home_click(Spot::More(key)) else {
        panic!("More opens the next scoped page");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    // `docs/tui.md`, "The session list" (opening it pages the project's `recent`).
    assert_eq!(lines.len(), 1);
    let page: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(page["command"], "recent");
    assert_eq!(page["args"]["project"], "-w");
    assert_eq!(page["args"]["before"], "s_aaaaaaaaaaaaaaaa");
    // The answer appends the next page under the same total.
    assert!(
        app.on_line(accepted(
            page["id"].as_str().unwrap_or_else(|| panic!("page id")),
            json!({"sessions": [exited_in("s_cccccccccccccccc", "c", "/w", "-w")], "total": 3}),
        ))
        .is_empty()
    );
    // `docs/tui.md`, "The session list" (exited rows and More, counts from the scoped total).
    assert_eq!(
        list_shapes(&app),
        ["section w", "head 3", "row", "row", "more 1"]
    );
}

#[test]
fn enter_on_more_at_or_below_the_total_sends_nothing() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [
            exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w"),
            exited_in("s_bbbbbbbbbbbbbbbb", "b", "/w", "-w"),
        ]}),
    );
    answer_scoped_empty(&mut app, &fanout, 2);
    // The second row's key still resolves the project, but the held
    // total says nothing more: no page goes out (`docs/tui.md`, "The session list").
    let key = row_key(&app, "s_bbbbbbbbbbbbbbbb");
    assert_eq!(app.home_click(Spot::More(key)), Effect::None);
}

#[test]
fn down_on_the_last_row_pages_the_project_while_it_holds_more() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    answer_scoped_empty(&mut app, &fanout, 3);
    // The `More` row is the last drawn stop: Enter opens the project's
    // next scoped page past its last loaded row.
    let key = more_key(&app, "-w").expect("a more row");
    drawn(&mut app);
    app.focus = Some(crate::mouse::TargetId::Home(Spot::More(key)));
    let now = fakes::clock::FakeClock::new().now();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, now) else {
        panic!("Enter on More pages the project");
    };
    let lines: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    // `docs/tui.md`, "The session list" (opening it pages the project's `recent`).
    assert_eq!(lines.len(), 1);
    let page: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(page["command"], "recent");
    assert_eq!(page["args"]["project"], "-w");
    assert_eq!(page["args"]["before"], "s_aaaaaaaaaaaaaaaa");
}

/// The row key of `session` on home.
fn row_key(app: &App, session: &str) -> u64 {
    app.home
        .sessions
        .row(&contract::SessionId(session.to_owned()))
        .map(|row| row.key)
        .unwrap_or_else(|| panic!("row {session}"))
}

#[test]
fn slash_home_from_a_session_focuses_the_on_screen_sessions_row() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "first work",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    home_from(&mut app, "s_bbbbbbbbbbbbbbbb");
    drawn(&mut app);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(row_key(
            &app,
            "s_bbbbbbbbbbbbbbbb"
        ))))
    );
}

#[test]
fn slash_home_focuses_an_exited_row_hidden_behind_more() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    answer_recent(
        &mut app,
        &recent,
        &[
            ("s_aaaaaaaaaaaaaaaa", "newest"),
            ("s_bbbbbbbbbbbbbbbb", "second"),
            ("s_cccccccccccccccc", "third"),
            ("s_dddddddddddddddd", "fourth"),
        ],
    );
    // The fourth row hides behind more; opening it attaches its
    // exited session.
    let key = more_key(&app, "-w").expect("the fourth row is hidden");
    open(&mut app, key);
    let _ = enter_text(&mut app, "/home");
    assert!(app.on_home());
    drawn(&mut app);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(key)))
    );
}

#[test]
fn slash_home_with_no_row_for_the_session_leaves_the_box_focused() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    let _ = enter_text(&mut app, "/home");
    assert!(app.on_home());
    drawn(&mut app);
    assert_eq!(app.focused(), None);
}

#[test]
fn slash_home_on_home_leaves_focus_unchanged() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    home_from(&mut app, "s_aaaaaaaaaaaaaaaa");
    drawn(&mut app);
    // The entry bar focused, with a live came-from row behind it:
    // `/home` must not refocus that row.
    app.focus = None;
    let _ = enter_text(&mut app, "/home");
    assert!(app.on_home());
    drawn(&mut app);
    assert_eq!(app.focused(), None);
}

#[test]
fn an_exited_came_from_session_hides_the_back_hint() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    home_from(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert!(foot(&app).contains("→ or Esc back"));
    assert!(app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited")).is_empty());
    assert!(!foot(&app).contains(" back"));
}

#[test]
fn slash_new_then_right_returns_to_the_session_left() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    home_from(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(enter_text(&mut app, "/new"), Effect::None);
    assert!(app.on_home());
    drawn(&mut app);
    assert_eq!(app.focused(), None);
    let Effect::Send(_) = app.on_edit(Edit::Right) else {
        panic!("→ goes back");
    };
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some("s_aaaaaaaaaaaaaaaa")
    );
    assert!(!app.on_home());
}

#[test]
fn slash_new_then_esc_returns_to_the_session_left() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    home_from(&mut app, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(enter_text(&mut app, "/new"), Effect::None);
    assert!(app.on_home());
    drawn(&mut app);
    assert_eq!(app.focused(), None);
    let now = fakes::clock::FakeClock::new().now();
    let Effect::Send(_) = app.on_key(Key::Esc, now) else {
        panic!("Esc goes back");
    };
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some("s_aaaaaaaaaaaaaaaa")
    );
    assert!(!app.on_home());
}

#[test]
fn slash_resume_then_right_returns_to_the_session_left() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    start_session(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "current work",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    answer_recent(&mut app, &recent, &[("s_bbbbbbbbbbbbbbbb", "old work")]);
    drawn(&mut app);
    assert!(matches!(enter_text(&mut app, "/resume"), Effect::Send(_)));
    assert!(app.on_home());
    drawn(&mut app);
    let exited = *keys(&app)
        .get(1)
        .expect("the exited row follows the live row");
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(exited)))
    );
    let Effect::Send(_) = app.on_edit(Edit::Right) else {
        panic!("→ goes back");
    };
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some("s_aaaaaaaaaaaaaaaa")
    );
    assert!(!app.on_home());
}

#[test]
fn slash_resume_then_esc_returns_to_the_session_left() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    start_session(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "current work",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    answer_recent(&mut app, &recent, &[("s_bbbbbbbbbbbbbbbb", "old work")]);
    drawn(&mut app);
    assert!(matches!(enter_text(&mut app, "/resume"), Effect::Send(_)));
    assert!(app.on_home());
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let Effect::Send(_) = app.on_key(Key::Esc, now) else {
        panic!("Esc goes back");
    };
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some("s_aaaaaaaaaaaaaaaa")
    );
    assert!(!app.on_home());
}

/// An app on home with `seam` answering configuration reads.
fn offered(seam: Arc<Fake>) -> App {
    let mut app = home_with(80, 24, launch());
    app.set_configure(seam as Arc<dyn Configure>);
    app
}

/// The seam's pending answer, as the startup resolve reads it.
fn resolve(app: &mut App, seam: &Fake) {
    let pending = seam.import_pending();
    app.set_import_offer(pending);
}

/// The offer's sent line, parsed: pressing `key` with no session, on
/// a linked app.
fn press(app: &mut App, key: Key) -> Value {
    let now = fakes::clock::FakeClock::new().now();
    let Effect::SendTracked(sents) = app.on_key(key, now) else {
        panic!("the key sends");
    };
    assert_eq!(sents.len(), 1);
    serde_json::from_str(&sents[0].line).unwrap_or_else(|err| panic!("{err}"))
}

/// A hub `command_accepted` carrying the offer's import `result`.
fn hub_accepted(id: &str, result: Value) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandAccepted,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: json!({"command_id": id, "result": result})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    })
}

/// A hub `command_rejected` for the offer's import.
fn hub_rejected(id: &str) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: json!({
            "command_id": id,
            "code": "invalid_arguments",
            "message": "No.",
        })
        .as_object()
        .cloned()
        .unwrap_or_default(),
    })
}

/// The import report the hub answers with: names and reasons only.
fn import_result() -> Value {
    json!({
        "imported": {
            "mcp_servers": ["alpha"],
            "skills": ["lint"],
            "commands": ["plan"],
            "instructions": ["AGENTS.md"],
        },
        "left_behind": [{"item": "auth.json", "reason": "credentials are never imported"}],
    })
}

/// The offer's notices, oldest first, capped like the box shows.
fn offer_notices(app: &App) -> Vec<String> {
    app.notices()
        .iter()
        .map(|line| match line {
            crate::app::NoticeLine::Notice { code, text, .. } => format!("{} {text}", code.name()),
            crate::app::NoticeLine::More(n) => format!("+{n} more"),
        })
        .collect()
}

#[test]
fn the_offer_shows_iff_the_seam_says_pending() {
    let seam = Arc::new(Fake::new(Vec::new()));
    if let Ok(mut pending) = seam.pending.lock() {
        *pending = true;
    }
    let mut app = offered(Arc::clone(&seam));
    resolve(&mut app, &seam);
    let screen = app.home_screen().unwrap();
    assert!(screen.question_import);
    assert!(
        screen
            .question
            .as_deref()
            .unwrap()
            .contains("Bring settings"),
    );
    let mut app = offered(seam);
    resolve(&mut app, &Fake::new(Vec::new()));
    let screen = app.home_screen().unwrap();
    assert!(!screen.question_import);
    assert_eq!(screen.question, None);
}

#[test]
fn a_late_import_offer_leaves_a_typed_digit_in_the_prompt() {
    let seam = Arc::new(Fake::new(Vec::new()));
    let mut app = offered(seam);
    let _ = linked(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert!(matches!(app.on_key(Key::Char('a'), now), Effect::None));
    assert_eq!(app.input().expand(), "a");

    app.set_import_offer(true);
    let effect = app.on_key(Key::Char('1'), now);
    assert_eq!(
        app.input().expand(),
        "a1",
        "a late offer must not take a prompt digit; effect: {effect:?}"
    );
    assert!(
        matches!(effect, Effect::None),
        "no import may be sent: {effect:?}"
    );
}

#[test]
fn typing_over_the_import_offer_reaches_the_prompt() {
    let seam = Arc::new(Fake::new(Vec::new()));
    let mut app = offered(seam);
    let _ = linked(&mut app);
    app.set_import_offer(true);
    let now = fakes::clock::FakeClock::new().now();
    for ch in "step 1".chars() {
        let effect = app.on_key(Key::Char(ch), now);
        assert!(
            matches!(effect, Effect::None),
            "typed {ch:?} may not import: {effect:?}"
        );
    }
    assert_eq!(app.input().expand(), "step 1");
}

#[test]
fn a_paste_over_the_import_offer_reaches_the_prompt() {
    let seam = Arc::new(Fake::new(Vec::new()));
    let mut app = offered(seam);
    app.set_import_offer(true);
    app.on_edit(Edit::Paste("step 1".to_owned()));
    assert_eq!(app.input().expand(), "step 1");
}

#[test]
fn an_offer_arriving_over_a_focused_row_takes_typing_and_paste_into_the_prompt() {
    let now = fakes::clock::FakeClock::new().now();
    for paste in [false, true] {
        let mut app = home_with(80, 24, launch());
        two_rows(&mut app);
        drawn(&mut app);
        assert_eq!(app.on_key(Key::Up, now), Effect::None);
        assert!(app.focused().is_some(), "a list row holds the focus");

        app.set_import_offer(true);
        if paste {
            app.on_edit(Edit::Paste("job 1".to_owned()));
        } else {
            for ch in "job 1".chars() {
                assert_eq!(app.on_key(Key::Char(ch), now), Effect::None, "{ch:?}");
            }
        }
        assert_eq!(app.input().expand(), "job 1", "paste: {paste}");
    }
}

#[test]
fn the_offer_keys_send_the_named_source_with_no_session() {
    let seam = Arc::new(Fake::new(Vec::new()));
    if let Ok(mut pending) = seam.pending.lock() {
        *pending = true;
    }
    let mut app = offered(Arc::clone(&seam));
    resolve(&mut app, &seam);
    let _ = linked(&mut app);
    let line = press(&mut app, Key::Char('1'));
    assert_eq!(line["command"], "import");
    assert_eq!(line["args"], json!({"source": "claude-code"}));
    assert_eq!(line.get("session_id"), None);
    let line = press(&mut app, Key::Char('2'));
    assert_eq!(line["args"], json!({"source": "codex"}));
    assert_eq!(line.get("session_id"), None);
}

#[test]
fn the_offer_press_before_the_link_holds_until_hello() {
    let seam = Arc::new(Fake::new(Vec::new()));
    if let Ok(mut pending) = seam.pending.lock() {
        *pending = true;
    }
    let mut app = offered(Arc::clone(&seam));
    resolve(&mut app, &seam);
    // The link is down: the press queues the import instead of
    // dropping it, and the offer stays open for its answer.
    let now = fakes::clock::FakeClock::new().now();
    let Effect::None = app.on_key(Key::Char('1'), now) else {
        panic!("the early press holds");
    };
    assert!(app.home_screen().unwrap().question_import);
    let lines: Vec<Value> = commands(app.on_line(hello()));
    let import = lines
        .iter()
        .find(|line| line["command"] == "import")
        .unwrap_or_else(|| panic!("the held import goes out on hello"));
    assert_eq!(import["args"], json!({"source": "claude-code"}));
    assert_eq!(import.get("session_id"), None);
}

#[test]
fn the_offer_swallows_enter_and_arrows() {
    let seam = Arc::new(Fake::new(Vec::new()));
    if let Ok(mut pending) = seam.pending.lock() {
        *pending = true;
    }
    let mut app = offered(Arc::clone(&seam));
    resolve(&mut app, &seam);
    let _ = linked(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    for key in [Key::Enter, Key::Up, Key::Down] {
        assert!(
            matches!(app.on_key(key.clone(), now), Effect::None),
            "{key:?} is swallowed"
        );
    }
    assert!(app.home_screen().unwrap().question_import);
}

#[test]
fn the_offer_sends_nothing_with_the_link_down() {
    let seam = Arc::new(Fake::new(Vec::new()));
    if let Ok(mut pending) = seam.pending.lock() {
        *pending = true;
    }
    let mut app = offered(Arc::clone(&seam));
    resolve(&mut app, &seam);
    let now = fakes::clock::FakeClock::new().now();
    assert!(matches!(app.on_key(Key::Char('1'), now), Effect::None));
    assert!(app.home_screen().unwrap().question_import);
}

#[test]
fn an_accepted_offer_answer_opens_the_report_and_closes_the_offer() {
    let seam = Arc::new(Fake::new(Vec::new()));
    if let Ok(mut pending) = seam.pending.lock() {
        *pending = true;
    }
    let mut app = offered(Arc::clone(&seam));
    resolve(&mut app, &seam);
    let _ = linked(&mut app);
    let line = press(&mut app, Key::Char('2'));
    let id = line["id"].as_str().unwrap().to_owned();
    assert!(app.on_line(hub_accepted(&id, import_result())).is_empty());
    // The offer closes with no notices, and the report names the
    // source the offer sent with both counts.
    let report = app
        .import_report()
        .expect("the offer's accept opens the report");
    assert_eq!(report.title(), "Imported from Codex");
    assert_eq!((report.copied_count(), report.left_count()), (4, 1));
    assert!(app.notices().is_empty());
    assert!(!app.home_screen().unwrap().question_import);
    assert!(!app.home.import_offer);
    // Esc closes the report and leaves no notices behind.
    let now = fakes::clock::FakeClock::new().now();
    assert!(matches!(app.on_key(Key::Esc, now), Effect::None));
    assert!(app.import_report().is_none());
    assert!(app.notices().is_empty());
}

#[test]
fn a_malformed_offer_answer_notices_and_leaves_the_offer_open() {
    let seam = Arc::new(Fake::new(Vec::new()));
    if let Ok(mut pending) = seam.pending.lock() {
        *pending = true;
    }
    let mut app = offered(Arc::clone(&seam));
    resolve(&mut app, &seam);
    let _ = linked(&mut app);
    let line = press(&mut app, Key::Char('1'));
    let id = line["id"].as_str().unwrap().to_owned();
    // The hub answers what the terminal cannot read as a command
    // answer: the refused path with the offer open.
    assert!(
        app.on_line(hub_accepted(&id, json!({"bogus": true})))
            .is_empty()
    );
    assert!(app.import_report().is_none());
    assert_eq!(app.notice(), Some("rejected"));
    assert_eq!(offer_notices(&app), ["malformed rejected"]);
    assert!(app.home_screen().unwrap().question_import);
    // The malformed answer drops the source entry, so a second answer
    // for the id changes nothing.
    assert!(app.on_line(hub_accepted(&id, import_result())).is_empty());
    assert!(app.import_report().is_none());
    assert_eq!(offer_notices(&app), ["malformed rejected"]);
    // The taken ask is gone, so the offer sends again for a retry.
    let retry = press(&mut app, Key::Char('1'));
    assert_ne!(retry["id"], line["id"]);
}

#[test]
fn a_rejected_offer_answer_notices_and_leaves_the_offer_open() {
    let seam = Arc::new(Fake::new(Vec::new()));
    if let Ok(mut pending) = seam.pending.lock() {
        *pending = true;
    }
    let mut app = offered(Arc::clone(&seam));
    resolve(&mut app, &seam);
    let _ = linked(&mut app);
    let line = press(&mut app, Key::Char('1'));
    let id = line["id"].as_str().unwrap().to_owned();
    assert!(app.on_line(hub_rejected(&id)).is_empty());
    assert_eq!(app.notice(), Some("No."));
    assert!(app.home_screen().unwrap().question_import);
    // The taken ask is gone, so the offer sends again for a retry.
    let retry = press(&mut app, Key::Char('1'));
    assert_ne!(retry["id"], line["id"]);
}

#[test]
fn an_accepted_offer_answer_with_a_null_result_notices_and_leaves_the_offer_open() {
    let seam = Arc::new(Fake::new(Vec::new()));
    if let Ok(mut pending) = seam.pending.lock() {
        *pending = true;
    }
    let mut app = offered(Arc::clone(&seam));
    resolve(&mut app, &seam);
    let _ = linked(&mut app);
    let line = press(&mut app, Key::Char('1'));
    let id = line["id"].as_str().unwrap().to_owned();
    // The hub accepts without the import's report: the refused path
    // with the offer open, as for an unparseable payload.
    assert!(app.on_line(hub_accepted(&id, Value::Null)).is_empty());
    assert!(app.import_report().is_none());
    assert_eq!(app.notice(), Some("rejected"));
    assert_eq!(offer_notices(&app), ["malformed rejected"]);
    assert!(app.home_screen().unwrap().question_import);
}

#[test]
fn esc_dismisses_for_the_run_only() {
    let seam = Arc::new(Fake::new(Vec::new()));
    if let Ok(mut pending) = seam.pending.lock() {
        *pending = true;
    }
    let mut app = offered(Arc::clone(&seam));
    resolve(&mut app, &seam);
    let _ = linked(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert!(matches!(app.on_key(Key::Esc, now), Effect::None));
    assert!(!app.home_screen().unwrap().question_import);
    // The next run resolves again: still no receipt means the offer
    // fires again.
    resolve(&mut app, &seam);
    assert!(app.home_screen().unwrap().question_import);
}

#[test]
fn a_receipt_landing_mid_run_neither_retracts_nor_blocks_the_offer() {
    let seam = Arc::new(Fake::new(Vec::new()));
    if let Ok(mut pending) = seam.pending.lock() {
        *pending = true;
    }
    let mut app = offered(Arc::clone(&seam));
    resolve(&mut app, &seam);
    // The receipt lands mid-run: the seam now says no offer, but the
    // shown offer stays, and its answer still folds.
    if let Ok(mut pending) = seam.pending.lock() {
        *pending = false;
    }
    assert!(app.home_screen().unwrap().question_import);
    let _ = linked(&mut app);
    let line = press(&mut app, Key::Char('1'));
    let id = line["id"].as_str().unwrap().to_owned();
    assert!(app.on_line(hub_accepted(&id, import_result())).is_empty());
    // The answer still folds: the offer closes into the report naming
    // the pressed source, with no notices.
    let report = app
        .import_report()
        .expect("the offer's accept opens the report");
    assert_eq!(report.title(), "Imported from Claude Code");
    assert_eq!((report.copied_count(), report.left_count()), (4, 1));
    assert!(app.notices().is_empty());
    assert!(!app.home_screen().unwrap().question_import);
}

#[test]
fn an_accept_arriving_while_its_session_reopens_falls_through_the_gate() {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    let started = start_session(&mut app, "s_aaaaaaaaaaaaaaaa");
    let full = started[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("full id"))
        .to_owned();
    assert!(
        app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", &full))
            .is_empty()
    );
    app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "old work",
        "/w",
        "-w",
        json!({"state": "streaming"}),
    ));
    // The import goes out while attached.
    let Effect::Send(import) = enter_text(&mut app, "/import codex") else {
        panic!("the import sends");
    };
    assert_eq!(import.len(), 1);
    let import: Value = serde_json::from_str(&import[0]).unwrap_or_else(|err| panic!("{err}"));
    let id = import["id"]
        .as_str()
        .unwrap_or_else(|| panic!("import id"))
        .to_owned();
    // Leaving lowers the connection; accepting the lowering, then
    // reopening, leaves the raise in flight, so the session is gated.
    let Effect::Send(lowering) = enter_text(&mut app, "/home") else {
        panic!("leaving lowers");
    };
    assert_eq!(lowering.len(), 1);
    let lowering: Value = serde_json::from_str(&lowering[0]).unwrap_or_else(|err| panic!("{err}"));
    let ack = lowering["id"]
        .as_str()
        .unwrap_or_else(|| panic!("lowering id"))
        .to_owned();
    assert!(
        app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", &ack))
            .is_empty()
    );
    let lines = open_first(&mut app);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "commands");
    let raise: Value = serde_json::from_str(&app.take_raise().unwrap_or_else(|| panic!("a raise")))
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(raise["args"]["level"], "full");
    // The import's accept arrives while gated: it still opens the
    // report, with no notices, closing the pending entry.
    let accepted = Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::CommandAccepted,
            contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
            0,
            None,
            None,
            None,
            json!({"command_id": id, "result": import_result()})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        )
    });
    assert!(app.on_line(accepted).is_empty());
    let report = app
        .import_report()
        .expect("the gated accept opens the report");
    assert_eq!(report.title(), "Imported from Codex");
    assert_eq!((report.copied_count(), report.left_count()), (4, 1));
    assert!(app.notices().is_empty());
    assert!(!app.outbox.pending.contains_key(&id));
}

/// Answers `id` with `result`: the outgoing lines, parsed.
fn answer_value(app: &mut App, id: &str, result: Value) -> Vec<Value> {
    app.on_line(accepted(id, result))
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}")))
        .collect()
}

/// The `project` arg of each outgoing `recent` line, in order.
fn fanout_projects(lines: &[Value]) -> Vec<&str> {
    lines
        .iter()
        .filter(|line| !is_archived(line))
        .map(|line| {
            // `docs/invocation.md`, "What the hub speaks" (each fanout line is a scoped `recent`; the archived asks ride beside these).
            assert_eq!(line["command"], "recent");
            line["args"]["project"]
                .as_str()
                .unwrap_or_else(|| panic!("a scoped ask: {line}"))
        })
        .collect()
}

/// The outgoing line's id.
fn line_id(line: &Value) -> &str {
    line["id"]
        .as_str()
        .unwrap_or_else(|| panic!("an id: {line}"))
}

/// The stored scoped total for `project`.
fn stored(app: &App, project: &str) -> Option<usize> {
    app.home.sessions.total_for(project)
}

/// The stored archived scoped total for `project`.
fn archived_stored(app: &App, project: &str) -> Option<usize> {
    app.home.sessions.archived_total_for(project)
}

/// Whether `line` is an archived scoped `recent` ask.
fn is_archived(line: &Value) -> bool {
    line["command"] == "recent"
        && line["args"]
            .get("archived")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

#[test]
fn an_unscoped_answer_fans_out_one_scoped_ask_per_new_project() {
    let mut app = home_with(80, 24, launch());
    let (feed, recent) = linked(&mut app);
    assert!(app.on_line(accepted(&feed, json!({}))).is_empty());
    let lines = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [
            exited_in("s_aaaaaaaaaaaaaaaa", "old", "/w", "-w"),
            exited_in("s_bbbbbbbbbbbbbbbb", "other", "/other", "-other"),
        ]}),
    );
    let mut projects = fanout_projects(&lines);
    projects.sort_unstable();
    // `docs/tui.md`, "The session list" (one ask per project; request order is open).
    assert_eq!(projects, ["-other", "-w"]);
    for line in &lines {
        assert!(line["args"].get("before").is_none());
    }
    // `docs/tui.md`, "The session list" (one ask per project): the two new projects'
    // exited asks carry distinct ids; request order is open.
    let mut ids: Vec<&str> = lines
        .iter()
        .filter(|line| !is_archived(line))
        .map(line_id)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 2);
    // A stale unscoped id answers nothing more.
    assert!(
        app.on_line(accepted("c_deadbeefdeadbeef", json!({"sessions": []})))
            .is_empty()
    );
}

#[test]
fn an_unscoped_answer_carrying_a_total_stores_nothing() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let lines = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "old", "/w", "-w")], "total": 12}),
    );
    // `docs/tui.md`, "The session list" (one ask per project; request order is open).
    assert_eq!(fanout_projects(&lines), ["-w"]);
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), None);
}

#[test]
fn scoped_answers_key_rows_and_total_by_project() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let lines = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [
            exited_in("s_aaaaaaaaaaaaaaaa", "old", "/w", "-w"),
            exited_in("s_bbbbbbbbbbbbbbbb", "other", "/other", "-other"),
        ]}),
    );
    let other_id = lines
        .iter()
        .find(|line| line["args"]["project"] == "-other")
        .map(line_id)
        .unwrap_or_else(|| panic!("the other project's scoped ask"))
        .to_owned();
    let own_id = lines
        .iter()
        .find(|line| line["args"]["project"] == "-w")
        .map(line_id)
        .unwrap_or_else(|| panic!("the launch project's scoped ask"))
        .to_owned();
    // Out of order: `-other` first.
    assert!(
        app.on_line(accepted(
            &other_id,
            json!({"sessions": [exited_in("s_o2", "o2", "/other", "-other")], "total": 2}),
        ))
        .is_empty()
    );
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-other"), Some(2));
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), None);
    // `-w` next, with a duplicate and a new row: pages append.
    assert!(
        app.on_line(accepted(
            &own_id,
            json!({"sessions": [
                exited_in("s_aaaaaaaaaaaaaaaa", "old", "/w", "-w"),
                exited_in("s_cccccccccccccccc", "new", "/w", "-w"),
            ], "total": 3}),
        ))
        .is_empty()
    );
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(3));
    // The rows tie on recency, so no `docs/<area>.md` line promises
    // their order: assert the rows as a set.
    let mut rows = listed(&app);
    rows.sort_unstable();
    assert_eq!(
        rows,
        ["○  new", "○  o2  other", "○  old", "○  other  other",]
    );
    // A stale scoped id drops without touching rows or totals.
    assert!(
        app.on_line(accepted(
            &own_id,
            json!({"sessions": [exited_in("s_z", "z", "/w", "-w")], "total": 9}),
        ))
        .is_empty()
    );
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(3));
    // A stale scoped id leaves the rows as they were: same rows,
    // whatever their order, since ties promise none.
    let mut rows = listed(&app);
    rows.sort_unstable();
    assert_eq!(
        rows,
        ["○  new", "○  o2  other", "○  old", "○  other  other",]
    );
}

#[test]
fn a_dirty_answer_sends_exactly_one_follow_up() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let lines = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "old", "/w", "-w")]}),
    );
    let first = line_id(&lines[0]).to_owned();
    // A trigger arrived while the ask was in flight.
    app.home.sessions.mark_dirty("-w");
    let follow = answer_value(
        &mut app,
        &first,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "old", "/w", "-w")], "total": 5}),
    );
    // `docs/tui.md`, "The session list" (one ask in flight per project).
    assert_eq!(follow.len(), 1);
    // `docs/tui.md`, "The session list" (one ask per project; request order is open).
    assert_eq!(fanout_projects(&follow), ["-w"]);
    assert_ne!(line_id(&follow[0]), first);
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(5));
    // The follow-up answers with no further trigger: nothing more.
    let second = line_id(&follow[0]).to_owned();
    assert!(
        app.on_line(accepted(&second, json!({"sessions": [], "total": 5}),))
            .is_empty()
    );
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(5));
}

#[test]
fn a_scoped_refusal_keeps_the_total_notices_once_and_sends_nothing() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let lines = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "old", "/w", "-w")]}),
    );
    let first = line_id(&lines[0]).to_owned();
    app.home.sessions.mark_dirty("-w");
    assert!(
        app.on_line(hub_refused(&first, "gone", "no recent"))
            .is_empty()
    );
    assert_eq!(app.notice(), Some("no recent"));
    assert!(app.notices().iter().any(|line| matches!(
        line,
        crate::app::NoticeLine::Notice { code, .. } if code.name() == "gone"
    )));
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), None);
    // `docs/tui.md`, "The session list" (newest first) and `docs/tui.md`, "The session list" (sections order).
    assert_eq!(listed(&app), ["○  old"]);
    // Pending and dirty cleared: the same id matches nothing, and no
    // follow-up went out.
    assert!(
        app.on_line(accepted(&first, json!({"sessions": []})))
            .is_empty()
    );
    assert!(app.notices().iter().any(|line| matches!(
        line,
        crate::app::NoticeLine::Notice { code, .. } if code.name() == "gone"
    )));
    assert!(!app.home.sessions.is_dirty("-w"));
}

#[test]
fn a_scoped_malformed_answer_keeps_the_total_notices_once_and_sends_nothing() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let lines = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "old", "/w", "-w")]}),
    );
    let first = line_id(&lines[0]).to_owned();
    app.home.sessions.mark_dirty("-w");
    let follow = answer_value(
        &mut app,
        &first,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "old", "/w", "-w")], "total": 5}),
    );
    let second = line_id(&follow[0]).to_owned();
    let before = listed(&app);
    assert!(
        app.on_line(accepted(&second, json!({"sessions": {}})))
            .is_empty()
    );
    assert_eq!(app.notice(), Some("rejected"));
    assert!(app.notices().iter().any(|line| matches!(
        line,
        crate::app::NoticeLine::Notice { code, .. } if *code == ErrorCode::Malformed
    )));
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(5));
    // `docs/tui.md`, "The session list" (newest first) and `docs/tui.md`, "The session list" (sections order).
    assert_eq!(listed(&app), before);
}

#[test]
fn a_scoped_answer_missing_sessions_or_total_notices_once_and_folds_nothing() {
    // Both `sessions` and `total` are required by the hub contract
    // (`docs/invocation.md`, "The hub" and `docs/events.md`,
    // "`command_accepted`"): a missing `total` or a missing `sessions`
    // takes the `malformed` notice path with no retry. Each case runs in a
    // fresh app so the two `malformed` notices (same text, deduped while
    // stacked per `docs/tui.md`, "Notices") do not collapse into one.
    for (result, label) in [
        (
            json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "old", "/w", "-w")]}),
            "missing total",
        ),
        (json!({"total": 5}), "missing sessions"),
    ] {
        let mut app = home_with(80, 24, launch());
        let (_, recent) = linked(&mut app);
        let lines = answer_value(
            &mut app,
            &recent,
            json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "old", "/w", "-w")]}),
        );
        let first = line_id(&lines[0]).to_owned();
        app.home.sessions.mark_dirty("-w");
        let follow = answer_value(
            &mut app,
            &first,
            json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "old", "/w", "-w")], "total": 5}),
        );
        let second = line_id(&follow[0]).to_owned();
        let before = listed(&app);
        // An incomplete answer would fold rows without a count on the old path.
        assert!(app.on_line(accepted(&second, result)).is_empty(), "{label}");
        assert_eq!(app.notice(), Some("rejected"), "{label}");
        assert!(
            app.notices().iter().any(|line| matches!(
                line,
                crate::app::NoticeLine::Notice { code, .. } if *code == ErrorCode::Malformed
            )),
            "{label}"
        );
        // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
        assert_eq!(stored(&app, "-w"), Some(5), "{label}");
        // `docs/tui.md`, "The session list" (newest first) and `docs/tui.md`, "The session list" (sections order).
        assert_eq!(listed(&app), before, "{label}");
        assert!(!app.home.sessions.is_dirty("-w"), "{label}");
    }
}

#[test]
fn an_unscoped_older_page_after_a_scoped_refusal_sends_nothing() {
    // A scoped refusal keeps no total with no retry: ordinary pagination
    // must not retry the already-seen project without a new trigger
    // (`docs/tui.md`, "The session list", one ask in flight per project).
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let lines = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "old", "/w", "-w")]}),
    );
    let first = line_id(&lines[0]).to_owned();
    assert!(
        app.on_line(hub_refused(&first, "gone", "no recent"))
            .is_empty()
    );
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), None);
    // The older unscoped page holds the same project: no scoped retry.
    focus_last(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let Effect::SendTracked(sents) = app.on_key(Key::Down, now) else {
        panic!("the last row asks the next page");
    };
    let page: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let page: Value = serde_json::from_str(&page[0]).unwrap_or_else(|err| panic!("{err}"));
    let page_id = page["id"].as_str().unwrap_or_else(|| panic!("page id"));
    assert!(page["args"].get("project").is_none());
    let fanout = answer_value(
        &mut app,
        page_id,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "old", "/w", "-w")]}),
    );
    assert!(fanout.is_empty());
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), None);
}

#[test]
fn unknown_before_on_an_unscoped_page_leaves_totals_alone() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let lines = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "old", "/w", "-w")]}),
    );
    let first = line_id(&lines[0]).to_owned();
    assert!(
        app.on_line(accepted(
            &first,
            json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "old", "/w", "-w")], "total": 1}),
        ))
        .is_empty()
    );
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(1));
    // The project's loaded rows already match its total, so the next
    // page stays unscoped.
    focus_last(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let Effect::SendTracked(sents) = app.on_key(Key::Down, now) else {
        panic!("the last row asks the next page");
    };
    let page: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let page: Value = serde_json::from_str(&page[0]).unwrap_or_else(|err| panic!("{err}"));
    let page_id = page["id"].as_str().unwrap_or_else(|| panic!("page id"));
    assert_eq!(page["args"]["before"], "s_aaaaaaaaaaaaaaaa");
    assert!(
        app.on_line(hub_refused(page_id, "unknown_before", "too old"))
            .is_empty()
    );
    assert_eq!(app.notice(), Some("too old"));
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(1));
    // `docs/tui.md`, "The session list" (newest first) and `docs/tui.md`, "The session list" (sections order).
    assert_eq!(listed(&app), ["○  old"]);
}

#[test]
fn out_of_order_scoped_answers_leave_the_unscoped_cursor() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let lines = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [
            exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w"),
            exited_in("s_bbbbbbbbbbbbbbbb", "b", "/other", "-other"),
        ]}),
    );
    let own_id = lines
        .iter()
        .find(|line| line["args"]["project"] == "-w")
        .map(line_id)
        .unwrap_or_else(|| panic!("the launch project's scoped ask"))
        .to_owned();
    let other_id = lines
        .iter()
        .find(|line| line["args"]["project"] == "-other")
        .map(line_id)
        .unwrap_or_else(|| panic!("the other project's scoped ask"))
        .to_owned();
    assert!(
        app.on_line(accepted(
            &other_id,
            json!({"sessions": [exited_in("s_o2", "o2", "/other", "-other")], "total": 2}),
        ))
        .is_empty()
    );
    assert!(
        app.on_line(accepted(
            &own_id,
            json!({"sessions": [exited_in("s_cccccccccccccccc", "c", "/w", "-w")], "total": 2}),
        ))
        .is_empty()
    );
    // Both projects hold exactly their loaded rows, so paging stays on
    // the unscoped cursor: the last unscoped row.
    let key = row_key(&app, "s_bbbbbbbbbbbbbbbb");
    let Some(Effect::SendTracked(sents)) = app.page_recent(key) else {
        panic!("the unscoped cursor pages");
    };
    assert_eq!(sents.len(), 1);
    let page: Value = serde_json::from_str(&sents[0].line).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(page["command"], "recent");
    assert_eq!(page["args"]["before"], "s_bbbbbbbbbbbbbbbb");
    assert!(page["args"].get("project").is_none());
}

/// A wheel report at (`col`, `row`): down steps toward the tail, up away
/// from it, over home's session list.
fn wheel(col: u16, row: u16, down: bool) -> Mouse {
    Mouse {
        kind: if down {
            MouseKind::WheelDown
        } else {
            MouseKind::WheelUp
        },
        col,
        row,
    }
}

/// The wheel over the open key map on home is the map's: the home
/// session list keeps its scroll, while the same wheel with the map
/// closed scrolls the list three rows (`docs/tui.md`, "The session list"; see #3578).
#[test]
fn wheel_over_keymap_on_home_leaves_the_session_list() {
    let mut app = home_with(80, 24, launch());
    // Twenty live rows, taller than the list's window.
    for n in 0..20 {
        app.on_line(live(
            &format!("s_{n:016x}"),
            &format!("work {n}"),
            "/w",
            "-w",
            json!({"state": "idle"}),
        ));
    }
    assert_eq!(app.home_list_scroll(), 0);
    // The baseline: with the map closed the wheel scrolls the list.
    assert_eq!(app.on_wheel(&wheel(10, 10, true)), Effect::None);
    assert_eq!(app.home_list_scroll(), 3, "the wheel scrolls the home list");
    assert_eq!(app.on_wheel(&wheel(10, 10, false)), Effect::None);
    assert_eq!(app.home_list_scroll(), 0);
    // With the map open the same wheel is swallowed.
    app.open_keymap();
    assert!(app.keymap_top().is_some(), "the key map opened");
    assert_eq!(app.on_wheel(&wheel(10, 10, true)), Effect::None);
    assert_eq!(app.on_wheel(&wheel(10, 10, false)), Effect::None);
    assert_eq!(
        app.home_list_scroll(),
        0,
        "the wheel left the home session list"
    );
    assert!(app.keymap_top().is_some(), "the key map stays open");
}

#[test]
fn feed_and_recent_register_tags_settled_by_their_answers() {
    use crate::app::Waiting;
    let mut app = home_with(80, 24, launch());
    let lines = commands(app.on_line(hello()));
    let feed = lines[0]["id"].as_str().unwrap_or_else(|| panic!("feed id"));
    let recent = lines[1]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("recent id"));
    assert_eq!(app.outbox.waiting(feed), Some(Waiting::Feed));
    assert_eq!(
        app.outbox.waiting(recent),
        Some(Waiting::Recent(crate::app::outbox::RecentAsk::First))
    );
    app.on_line(accepted(feed, json!({"sessions": []})));
    assert_eq!(app.outbox.waiting(feed), None);
    assert!(rows(&app).is_empty());
    app.on_line(accepted(recent, json!({"sessions": []})));
    assert_eq!(app.outbox.waiting(recent), None);
}

#[test]
fn feed_and_recent_refusals_settle_their_tags() {
    use crate::app::Waiting;
    let mut app = home_with(80, 24, launch());
    let lines = commands(app.on_line(hello()));
    let feed = lines[0]["id"].as_str().unwrap_or_else(|| panic!("feed id"));
    let recent = lines[1]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("recent id"));
    assert_eq!(app.outbox.waiting(feed), Some(Waiting::Feed));
    assert_eq!(
        app.outbox.waiting(recent),
        Some(Waiting::Recent(crate::app::outbox::RecentAsk::First))
    );
    assert!(app.on_line(refused(feed, "no feed")).is_empty());
    assert_eq!(app.outbox.waiting(feed), None);
    assert!(app.on_line(refused(recent, "no recent")).is_empty());
    assert_eq!(app.outbox.waiting(recent), None);
    assert!(app.notice().is_some());
    assert!(rows(&app).is_empty());
}

#[test]
fn a_second_recent_answer_changes_nothing() {
    use crate::app::Waiting;
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    assert_eq!(
        app.outbox.waiting(&recent),
        Some(Waiting::Recent(crate::app::outbox::RecentAsk::First))
    );
    app.on_line(accepted(
        &recent,
        json!({"sessions": [{
            "session_id": "s_aaaaaaaaaaaaaaaa",
            "ts": 0,
            "project": "-w",
            "workspace": "/w",
            "name": "old work",
            "how": "exited",
        }]}),
    ));
    assert_eq!(app.outbox.waiting(&recent), None);
    assert_eq!(rows(&app), ["○  old work"]);
    app.on_line(accepted(&recent, json!({"sessions": []})));
    assert_eq!(rows(&app), ["○  old work"]);
}

#[test]
fn a_feed_id_answered_by_a_recent_payload_changes_no_row() {
    use crate::app::Waiting;
    let mut app = home_with(80, 24, launch());
    let (feed, recent) = linked(&mut app);
    // The tag names the entry, never the payload's shape: a feed id
    // folds as the feed even with recent rows in its result.
    app.on_line(accepted(
        &feed,
        json!({"sessions": [{
            "session_id": "s_aaaaaaaaaaaaaaaa",
            "ts": 0,
            "project": "-w",
            "workspace": "/w",
            "name": "old work",
            "how": "exited",
        }]}),
    ));
    assert_eq!(app.outbox.waiting(&feed), None);
    assert!(rows(&app).is_empty());
    assert_eq!(
        app.outbox.waiting(&recent),
        Some(Waiting::Recent(crate::app::outbox::RecentAsk::First))
    );
}

#[test]
fn an_unscoped_recent_id_answered_by_a_scoped_payload_folds_unscoped() {
    use crate::app::Waiting;
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    assert_eq!(
        app.outbox.waiting(&recent),
        Some(Waiting::Recent(crate::app::outbox::RecentAsk::First))
    );
    // The unscoped total is never stored: even with a total in its
    // payload, the new project still fans out its scoped ask.
    let out = commands(app.on_line(accepted(
        &recent,
        json!({"sessions": [{
            "session_id": "s_aaaaaaaaaaaaaaaa",
            "ts": 0,
            "project": "-w",
            "workspace": "/w",
            "name": "old work",
            "how": "exited",
        }], "total": 5}),
    )));
    assert_eq!(app.outbox.waiting(&recent), None);
    assert_eq!(rows(&app), ["○  old work"]);
    assert!(
        out.iter()
            .any(|line| line["command"] == "recent" && line["args"]["project"] == "-w"),
        "{out:?}"
    );
}

/// The tags out, as `(id, tag)` in send order.
fn tags_out(app: &App) -> Vec<(String, crate::app::Waiting)> {
    app.outbox
        .tags()
        .map(|(id, waiting)| (id.to_owned(), waiting.clone()))
        .collect()
}

/// The ids of the scoped `recent` tags out for `project`.
fn scoped_tag_ids(app: &App, project: &str) -> Vec<String> {
    tags_out(app)
        .into_iter()
        .filter(|(_, tag)| {
            matches!(tag, crate::app::Waiting::Recent(RecentAsk::Scoped(asked)) if asked == project)
        })
        .map(|(id, _)| id)
        .collect()
}

#[test]
fn the_feed_tag_is_the_only_record() {
    // With its tag live, a refused feed folds as one notice.
    let mut live = home_with(80, 24, launch());
    let (feed, _) = linked(&mut live);
    assert!(live.on_line(refused(&feed, "no feed")).is_empty());
    assert!(live.notice().is_some());
    // The tag settles out of band: the same answer changes nothing, with
    // no row, no notice and no other feed state.
    let mut gone = home_with(80, 24, launch());
    let (feed, _) = linked(&mut gone);
    gone.outbox.settled(&feed);
    assert!(gone.on_line(refused(&feed, "no feed")).is_empty());
    assert_eq!(gone.notice(), None);
    assert!(rows(&gone).is_empty());
    assert!(
        gone.on_line(accepted(&feed, json!({"sessions": []})))
            .is_empty()
    );
    assert_eq!(gone.notice(), None);
}

#[test]
fn the_recent_tags_are_the_only_record() {
    let mut app = home_with(80, 24, launch());
    let (feed, recent) = linked(&mut app);
    // `Recent` holds no id: the tags are one `Feed` and one first page.
    assert_eq!(
        tags_out(&app),
        [
            (feed, Waiting::Feed),
            (recent.clone(), Waiting::Recent(RecentAsk::First)),
        ]
    );
    app.on_line(accepted(
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    ));
    let key = row_key(&app, "s_aaaaaaaaaaaaaaaa");
    let Some(Effect::SendTracked(sents)) = app.page_recent(key) else {
        panic!("the last row asks the next page");
    };
    assert_eq!(sents.len(), 1);
    let page: Value = serde_json::from_str(&sents[0].line).unwrap_or_else(|err| panic!("{err}"));
    let page_id = line_id(&page).to_owned();
    assert_eq!(
        app.outbox.waiting(&page_id),
        Some(Waiting::Recent(RecentAsk::Page))
    );
    // A page is out: no second one goes out beside it.
    assert_eq!(app.page_recent(key), None);
    // Its tag settles out of band, and the next ask goes out.
    app.outbox.settled(&page_id);
    assert!(matches!(app.page_recent(key), Some(Effect::SendTracked(_))));
}

#[test]
fn a_page_ask_is_not_a_first_ask() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    app.on_line(accepted(
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    ));
    let key = row_key(&app, "s_aaaaaaaaaaaaaaaa");
    let Some(Effect::SendTracked(sents)) = app.page_recent(key) else {
        panic!("the last row asks the next page");
    };
    assert_eq!(sents.len(), 1);
    let page: Value = serde_json::from_str(&sents[0].line).unwrap_or_else(|err| panic!("{err}"));
    app.on_line(accepted(
        line_id(&page),
        json!({"sessions": [exited_in("s_bbbbbbbbbbbbbbbb", "b", "/w", "-w")]}),
    ));
    // An older page appends; a first page would have replaced the rows.
    assert_eq!(rows(&app), ["○  a", "○  b"]);
}

#[test]
fn one_scoped_ask_per_project_comes_from_the_tags() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    app.on_line(accepted(
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    ));
    let ids = scoped_tag_ids(&app, "-w");
    assert_eq!(ids.len(), 1);
    // A second ask for the project marks it dirty and sends nothing.
    assert!(app.scoped_first("-w").is_empty());
    assert!(app.home.sessions.is_dirty("-w"));
    assert_eq!(scoped_tag_ids(&app, "-w"), ids);
    // The tag settles out of band: the project is asked again.
    app.outbox.settled(&ids[0]);
    let sent = commands(
        app.scoped_first("-w")
            .into_iter()
            .map(|sent| sent.line)
            .collect(),
    );
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["args"]["project"], "-w");
    assert_eq!(scoped_tag_ids(&app, "-w").len(), 1);
}

#[test]
fn a_reconnect_settles_scoped_tags_and_keeps_the_unscoped_ones() {
    let mut app = home_with(80, 24, launch());
    let (feed, recent) = linked(&mut app);
    app.on_line(accepted(
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    ));
    let key = row_key(&app, "s_aaaaaaaaaaaaaaaa");
    let Some(Effect::SendTracked(sents)) = app.page_recent(key) else {
        panic!("the last row asks the next page");
    };
    assert_eq!(sents.len(), 1);
    let page: Value = serde_json::from_str(&sents[0].line).unwrap_or_else(|err| panic!("{err}"));
    let page_id = line_id(&page).to_owned();
    let old_scoped = scoped_tag_ids(&app, "-w");
    assert_eq!(old_scoped.len(), 1);
    app.home_reset();
    // The old scoped tag is gone, a new one stands in its place, and the
    // feed's and the page's tags stay.
    assert_eq!(app.outbox.waiting(&old_scoped[0]), None);
    let new_scoped = scoped_tag_ids(&app, "-w");
    assert_eq!(new_scoped.len(), 1);
    assert_ne!(new_scoped, old_scoped);
    assert_eq!(app.outbox.waiting(&feed), Some(Waiting::Feed));
    assert_eq!(
        app.outbox.waiting(&page_id),
        Some(Waiting::Recent(RecentAsk::Page))
    );
}

#[test]
fn a_stale_scoped_answer_after_reset_matches_nothing() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    app.on_line(accepted(
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    ));
    let old = scoped_tag_ids(&app, "-w");
    assert_eq!(old.len(), 1);
    app.home_reset();
    let before = rows(&app);
    // The reconnect's own re-asks ride out on this pass; the stale
    // answer folds nothing of its own.
    app.on_line(accepted(
        &old[0],
        json!({"sessions": [exited_in("s_cccccccccccccccc", "c", "/w", "-w")], "total": 2}),
    ));
    assert_eq!(rows(&app), before);
    assert_eq!(stored(&app, "-w"), None);
}

#[test]
fn an_early_import_registers_its_tag_at_queue_time() {
    use crate::app::Waiting;
    let seam = Arc::new(Fake::new(Vec::new()));
    if let Ok(mut pending) = seam.pending.lock() {
        *pending = true;
    }
    let mut app = offered(Arc::clone(&seam));
    resolve(&mut app, &seam);
    // The link is down: the press queues the import instead of
    // dropping it, and the offer stays open for its answer.
    let now = fakes::clock::FakeClock::new().now();
    assert!(matches!(app.on_key(Key::Char('1'), now), Effect::None));
    let held: Vec<Value> = app
        .outbox
        .held
        .iter()
        .map(|sent| serde_json::from_str(&sent.line).unwrap_or_else(|err| panic!("{err}")))
        .collect();
    let import = held
        .iter()
        .find(|line| line["command"] == "import")
        .unwrap_or_else(|| panic!("the held import"));
    let id = import["id"].as_str().unwrap_or_else(|| panic!("import id"));
    assert_eq!(app.outbox.waiting(id), Some(Waiting::OfferImport));
    let lines: Vec<Value> = commands(app.on_line(hello()));
    let import = lines
        .iter()
        .find(|line| line["command"] == "import")
        .unwrap_or_else(|| panic!("the held import goes out on hello"));
    assert_eq!(import["id"], id);
    assert!(app.on_line(hub_accepted(id, import_result())).is_empty());
    assert_eq!(app.outbox.waiting(id), None);
    assert!(app.import_report().is_some());
}

#[test]
fn a_gated_opening_session_still_hands_an_import_answer_to_its_handler() {
    use crate::app::Waiting;
    let seam = Arc::new(Fake::new(Vec::new()));
    if let Ok(mut pending) = seam.pending.lock() {
        *pending = true;
    }
    let mut app = offered(Arc::clone(&seam));
    resolve(&mut app, &seam);
    let _ = linked(&mut app);
    let line = press(&mut app, Key::Char('1'));
    let id = line["id"]
        .as_str()
        .unwrap_or_else(|| panic!("import id"))
        .to_owned();
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::OfferImport));
    // The session opens and its gate holds while the import waits.
    let session = contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned());
    app.open_session(session.clone(), None, None, false);
    assert!(app.gated(&session));
    // The import's answer arrives on the opening session's stream
    // while gated: the ask consumes it, opening no report here, and
    // the gate still holds for the subscribe's own answer.
    let answer = Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::CommandAccepted,
            session.clone(),
            0,
            None,
            None,
            None,
            json!({"command_id": id, "result": import_result()})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        )
    });
    app.on_line(answer);
    assert_eq!(app.outbox.waiting(&id), None);
    assert!(app.import_report().is_none());
    assert!(app.gated(&session));
    // The taken ask is gone, so the offer sends again for a retry once
    // the terminal is back home.
    app.go_home();
    let retry = press(&mut app, Key::Char('1'));
    assert_ne!(retry["id"], line["id"]);
}

/// The `command` field of each line, in order.
fn command_names(lines: Vec<String>) -> Vec<String> {
    commands(lines)
        .iter()
        .map(|line| line["command"].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[test]
fn a_new_app_draws_the_home_screen_with_no_guard() {
    for (workspace, chip_reads_no_workspace) in [(Some(PathBuf::from("/w")), false), (None, true)] {
        let mut app = App::new(workspace);
        app.set_size(80, 24);
        assert!(app.on_home());
        assert!(app.home_screen().is_some());
        let area = ratatui::layout::Rect::new(0, 0, 80, 24);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        crate::view::render(&app, area, &mut buf, None);
        assert_eq!(
            crate::view::text(&buf).contains("no workspace"),
            chip_reads_no_workspace
        );
    }
}

#[test]
fn a_new_app_seeds_the_launch_directory_and_opens_the_picker_only_without_one() {
    let app = App::new(PathBuf::from("/w"));
    assert_eq!(app.home_workspace(), Some(PathBuf::from("/w")));
    assert!(!app.home_picker_open());
    for none in [App::new(None), App::new(PathBuf::new())] {
        assert_eq!(none.home_workspace(), None);
        assert!(none.home_picker_open());
    }
}

#[test]
fn hub_hello_sends_homes_startup_reads() {
    let mut local = App::new(PathBuf::from("/w"));
    assert_eq!(command_names(local.on_line(hello())), ["feed", "recent"]);
    let mut bare = App::new(None);
    let lines = bare.on_line(hello());
    assert_eq!(
        command_names(lines.clone()),
        ["feed", "recent", "directories"]
    );
    assert_eq!(commands(lines)[2]["args"]["path"], "~/");
}

#[test]
fn only_a_remote_launch_owes_the_hubs_import_offer() {
    // A local launch ignores the debt through the offer read (a local
    // terminal has no hub home to read), so the field is the proof.
    let mut app = App::new(PathBuf::from("/w"));
    assert!(!app.home.import_owed);
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Remote {
            hub: "box".to_owned(),
        };
        test_value
    });
    assert!(app.home.import_owed);
    app.set_home(launch());
    assert!(!app.home.import_owed);
}

#[test]
fn set_home_replaces_the_seeded_home() {
    let mut app = App::new(None);
    // The seed queues nothing before a hub line arrives.
    assert!(app.home_outgoing().is_empty());
    assert!(app.home_picker_open());
    app.set_home(launch());
    assert!(!app.home_picker_open());
    assert_eq!(app.home_workspace(), Some(PathBuf::from("/w")));
    // The replaced home keys prompt history by its project.
    app.attach(contract::SessionId(SENDER.to_owned()));
    app.set_size(160, 40);
    app.on_line(hello());
    let asked = match app.on_key(Key::Up, crate::app::testkit::now()) {
        Effect::Send(lines) => commands(lines),
        Effect::SendTracked(sents) => commands(sents.into_iter().map(|sent| sent.line).collect()),
        Effect::None
        | Effect::Quit
        | Effect::ExitTracked(_)
        | Effect::ListFiles
        | Effect::Search { .. }
        | Effect::Editor { .. }
        | Effect::Copy(_)
        | Effect::FindPause { .. }
        | Effect::OpenLink(_)
        | Effect::ReadImage(_)
        | Effect::Feedback { .. }
        | Effect::OpenFile(_) => Vec::new(),
    };
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0]["command"], "prompt_history");
    assert_eq!(asked[0]["args"]["project"], "-w");
    // A launch that saved the rail hidden hides it; one that did not, does not.
    assert!(app.chrome().layout().expect("a layout").rail.is_some());
    app.set_home({
        let mut test_value = launch();
        test_value.rail_hidden = true;
        test_value
    });
    app.settle();
    assert_eq!(app.chrome().layout().expect("a layout").rail, None);
}

/// A hub `session_deleted` or `session_archived` wire line, as the hub
/// sends it: before the fix it parses as `Unknown` and is ignored, so
/// the stale row stays and no line goes out.
fn forgot(kind: &str, session: &str, project: &str) -> Line {
    crate::link::parse_line(&format!(
        r#"{{"kind":"{kind}","ts":0,"schema_version":1,"payload":{{"session_id":"{session}","project":"{project}"}}}}"#
    ))
    .unwrap_or_else(|| panic!("the forgot line parses"))
}

/// The home view's drawn text, one string per row.
fn rendered(app: &App) -> Vec<String> {
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    (0..24)
        .map(|y| {
            (0..80)
                .map(|x| buf[(x, y)].symbol().to_owned())
                .collect::<String>()
        })
        .collect()
}

/// Loads one exited row for `session`: the status-triggered and the
/// exit-triggered scoped asks are asked and settled, so the next
/// trigger queues exactly one ask of each kind.
fn load_exited(app: &mut App, session: &str, name: &str) {
    let lines = commands(app.on_line(hello()));
    let feed = lines[0]["id"].as_str().unwrap_or_else(|| panic!("feed id"));
    assert!(app.on_line(accepted(feed, json!({}))).is_empty());
    let asked: Vec<Value> = commands(app.on_line(status(session)))
        .into_iter()
        .filter(|line| line["command"] == "recent")
        .collect();
    // (`docs/tui.md`, "The session list"): a new project's counts are
    // asked when it first appears, with one ask of each in flight: the
    // exited scoped page and the archived scoped page.
    assert_eq!(asked.len(), 2, "{asked:?}");
    let scoped = exited_ask_id(&asked);
    let archived = archived_ask_id(&asked);
    app.on_line(accepted(&scoped, json!({"sessions": [], "total": 0})));
    app.on_line(accepted(&archived, json!({"sessions": [], "total": 0})));
    let reasked: Vec<Value> = commands(app.on_line(left(session, "exited")));
    // (`docs/tui.md`, "The session list"): the counts are re-asked when
    // one of the project's sessions leaves, with one ask of each in
    // flight.
    assert_eq!(reasked.len(), 2, "{reasked:?}");
    let scoped = exited_ask_id(&reasked);
    let archived = archived_ask_id(&reasked);
    app.on_line(accepted(
        &scoped,
        json!({"sessions": [exited(session, name)], "total": 1}),
    ));
    app.on_line(accepted(&archived, json!({"sessions": [], "total": 0})));
}

/// The forgot line drops the loaded exited row and re-asks that
/// project's counts (`docs/tui.md`, "The session list"): one exited
/// scoped and one archived scoped `recent` first page, no unscoped
/// refill. The view renders without the forgotten row.
fn forgot_drops_the_loaded_exited_row(kind: &str) {
    let mut app = home_with(80, 24, launch());
    load_exited(&mut app, "s_aaaaaaaaaaaaaaaa", "fix the parser");
    assert_eq!(rows(&app), ["○  fix the parser"]);
    let sent = commands(app.on_line(forgot(kind, "s_aaaaaaaaaaaaaaaa", "-w")));
    // (`docs/tui.md`, "The session list"): a delete or an archive can
    // move either count, so the forgot line re-asks both, with one ask
    // of each in flight.
    assert_eq!(sent.len(), 2, "{sent:?}");
    let exited = sent
        .iter()
        .find(|line| !is_archived(line))
        .unwrap_or_else(|| panic!("the exited ask: {sent:?}"));
    let archived = sent
        .iter()
        .find(|line| is_archived(line))
        .unwrap_or_else(|| panic!("the archived ask: {sent:?}"));
    for line in [exited, archived] {
        assert_eq!(line["command"], "recent");
        assert_eq!(line["args"]["project"], "-w");
        assert!(line["args"].get("before").is_none());
    }
    assert!(rows(&app).is_empty(), "{:?}", rows(&app));
    let drawn = rendered(&app);
    assert!(
        drawn.iter().all(|row| !row.contains("fix the parser")),
        "{drawn:?}"
    );
}

#[test]
fn forgot_deleted_drops_the_exited_row_and_reasks_its_project() {
    forgot_drops_the_loaded_exited_row("session_deleted");
}

#[test]
fn forgot_archived_drops_the_exited_row_and_reasks_its_project() {
    forgot_drops_the_loaded_exited_row("session_archived");
}

#[test]
fn forgot_archived_drops_an_exited_row_with_empty_project() {
    let mut app = home_with(80, 24, launch());
    load_exited(&mut app, "s_aaaaaaaaaaaaaaaa", "fix the parser");
    assert_eq!(rows(&app), ["○  fix the parser"]);
    let sent = commands(app.on_line(forgot("session_archived", "s_aaaaaaaaaaaaaaaa", "")));
    assert!(sent.is_empty(), "{sent:?}");
    assert!(rows(&app).is_empty(), "{:?}", rows(&app));
    let drawn = rendered(&app);
    assert!(
        drawn.iter().all(|row| !row.contains("fix the parser")),
        "{drawn:?}"
    );
}

#[test]
fn forgot_for_an_unknown_session_still_reasks_its_project() {
    let mut app = home_with(80, 24, launch());
    let lines = commands(app.on_line(hello()));
    let feed = lines[0]["id"].as_str().unwrap_or_else(|| panic!("feed id"));
    assert!(app.on_line(accepted(feed, json!({}))).is_empty());
    // No row is loaded, and no scoped ask is in flight: the unknown id
    // drops nothing but still re-asks its project's counts
    // (`docs/tui.md`, "The session list"), one ask of each.
    let sent = commands(app.on_line(forgot("session_deleted", "s_dddddddddddddddd", "-w")));
    assert_eq!(sent.len(), 2, "{sent:?}");
    for line in &sent {
        assert_eq!(line["command"], "recent");
        assert_eq!(line["args"]["project"], "-w");
    }
    assert!(sent.iter().any(|line| !is_archived(line)), "{sent:?}");
    assert!(sent.iter().any(is_archived), "{sent:?}");
    assert!(rows(&app).is_empty());
}

#[test]
fn forgot_without_a_project_changes_nothing_and_sends_nothing() {
    let mut app = home_with(80, 24, launch());
    load_exited(&mut app, "s_aaaaaaaaaaaaaaaa", "fix the parser");
    assert_eq!(rows(&app), ["○  fix the parser"]);
    {
        let text = r#"{"kind":"session_deleted","ts":0,"schema_version":1,"payload":{"session_id":"s_aaaaaaaaaaaaaaaa"}}"#;
        let line = crate::link::parse_line(text).unwrap_or_else(|| panic!("parses"));
        assert!(app.on_line(line).is_empty());
    }
    assert_eq!(rows(&app), ["○  fix the parser"]);
    let drawn = rendered(&app);
    assert!(
        drawn.iter().any(|row| row.contains("fix the parser")),
        "{drawn:?}"
    );
}

#[test]
fn a_failed_feed_fold_settles_by_its_carried_id() {
    let mut app = home_with(80, 24, launch());
    // A close the quit question asked: its resume line must survive a
    // failure the close never rode.
    app.park_closing(contract::SessionId("s_9".to_owned()), "c_close".to_owned());
    // Hello's feed and first page cruise the fold, paired as built.
    let lines: Vec<String> = app.on_line(hello());
    let at = lines
        .iter()
        .position(|line| line.contains("\"feed\""))
        .expect("a feed line");
    let carried: String = serde_json::from_str::<Value>(&lines[at])
        .ok()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .expect("feed id");
    // Tamper with the feed line's JSON id, then pair the tampered line
    // as a builder whose line and id diverge would: settlement must
    // follow the carried id, never the line's JSON.
    let tampered = lines[at].replacen(&carried, "c_close", 1);
    assert_ne!(tampered, lines[at]);
    app.outbox
        .note_hub_sent(&contract::CommandId(carried), &tampered);
    let mut failed = lines;
    failed[at] = tampered;
    app.write_failed(&failed);
    assert!(app.closing_sessions().contains(&"s_9".to_owned()));
}

/// The archived scoped ask's id among outgoing `recent` lines.
fn archived_ask_id(lines: &[Value]) -> String {
    lines
        .iter()
        .find(|line| is_archived(line))
        .map(line_id)
        .unwrap_or_else(|| panic!("an archived ask: {lines:?}"))
        .to_owned()
}

/// The exited scoped ask's id among outgoing `recent` lines.
fn exited_ask_id(lines: &[Value]) -> String {
    lines
        .iter()
        .filter(|line| !is_archived(line) && line["args"].get("project").is_some())
        .map(line_id)
        .next()
        .unwrap_or_else(|| panic!("an exited scoped ask: {lines:?}"))
        .to_owned()
}

/// Home with one archived row ("filed work") in `-w` and both counts
/// held: the unscoped answer carries one exited row, the exited scoped
/// answer is empty, and the archived scoped answer carries the
/// archived row.
fn home_with_archived_row() -> App {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited("s_aaaaaaaaaaaaaaaa", "old work")]}),
    );
    let scoped = exited_ask_id(&fanout);
    let archived = archived_ask_id(&fanout);
    assert!(
        app.on_line(accepted(&scoped, json!({"sessions": [], "total": 1})))
            .is_empty()
    );
    assert!(
        app.on_line(accepted(
            &archived,
            json!({"sessions": [exited("s_bbbbbbbbbbbbbbbb", "filed work")], "total": 1}),
        ))
        .is_empty()
    );
    app
}

#[test]
fn reconnect_removes_archived_sessions_deleted_elsewhere() {
    let mut app = home_with_archived_row();
    app.disconnected();
    let lines = commands(app.on_line(hello()));
    let archived = archived_ask_id(&lines);
    app.on_line(accepted(&archived, json!({"sessions": [], "total": 0})));
    let deleted = contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned());
    assert!(app.home.sessions.row(&deleted).is_none());
    assert!(!app.home.sessions.has_archived());
}

#[test]
fn reconnect_keeps_archived_row_keys_and_replaces_the_first_page() {
    let mut app = home_with_archived_row();
    let key = row_key(&app, "s_bbbbbbbbbbbbbbbb");
    let rows = crate::home::recent_rows(&json!({"sessions": [
        exited("s_cccccccccccccccc", "deleted elsewhere")
    ]}))
    .0;
    app.home.sessions.archived_scoped("-w", rows);
    app.disconnected();
    let lines = commands(app.on_line(hello()));
    let archived = archived_ask_id(&lines);
    app.on_line(accepted(
        &archived,
        json!({
            "sessions": [exited("s_bbbbbbbbbbbbbbbb", "filed work")], "total": 1
        }),
    ));
    assert_eq!(row_key(&app, "s_bbbbbbbbbbbbbbbb"), key);
    assert_eq!(app.home.sessions.archived_loaded("-w"), 1);
    assert!(
        app.home
            .sessions
            .row(&contract::SessionId("s_cccccccccccccccc".to_owned()))
            .is_none()
    );
}

#[test]
fn archived_status_unarchives_the_row_without_duplicating_it() {
    let mut app = home_with_archived_row();
    let id = contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned());
    assert!(app.home.sessions.is_archived(&id));
    // A live status for the archived id unarchives it locally: the row
    // leaves the archived map and folds live, keeping its key, so no id
    // ever shows in both lists.
    assert!(
        app.on_line(live(
            "s_bbbbbbbbbbbbbbbb",
            "resumed work",
            "/w",
            "-w",
            json!({"state": "idle"}),
        ))
        .is_empty()
    );
    // Deleting the archived-map eviction lists the row twice, once live
    // and once archived: the archived half fails this assertion.
    assert!(!app.home.sessions.is_archived(&id));
    let row = app
        .home
        .sessions
        .row(&id)
        .unwrap_or_else(|| panic!("the unarchived row"));
    assert!(row.left.is_none());
    assert!(
        app.home
            .sessions
            .feed_row(&id)
            .is_some_and(|row| row.left.is_none()),
        "the row folds live"
    );
    assert_eq!(listed(&app), ["✓  resumed work", "○  old work"]);
}

#[test]
fn archived_opening_an_archived_row_sends_the_subscribe_sequence() {
    let mut app = home_with_archived_row();
    // Opening an archived row resumes it the same way as an exited one:
    // the same subscribe sequence goes out (`docs/tui.md`, "The session
    // list"), with no pointer coordinates anywhere.
    let key = row_key(&app, "s_bbbbbbbbbbbbbbbb");
    let lines = open(&mut app, key);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "subscribe");
    assert_eq!(lines[0]["session_id"], "s_bbbbbbbbbbbbbbbb");
    assert_eq!(lines[0]["args"]["level"], "summary");
    let ack = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("summary id"));
    accept_summary(&mut app, "s_bbbbbbbbbbbbbbbb", ack);
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some("s_bbbbbbbbbbbbbbbb")
    );
}

#[test]
fn archived_resumed_exit_returns_the_row_under_exited() {
    let mut app = home_with_archived_row();
    let key = row_key(&app, "s_bbbbbbbbbbbbbbbb");
    let lines = open(&mut app, key);
    let ack = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("summary id"));
    accept_summary(&mut app, "s_bbbbbbbbbbbbbbbb", ack);
    // The resumed session exits: both counts refetch, and its exit
    // appends a row without `archived`, so the next scoped answers move
    // it back under "exited" (`docs/invocation.md`, "Archiving").
    let retrigger: Vec<Value> = commands(app.on_line(left("s_bbbbbbbbbbbbbbbb", "exited")));
    assert_eq!(retrigger.len(), 2);
    let scoped = exited_ask_id(&retrigger);
    let archived = archived_ask_id(&retrigger);
    assert!(
        app.on_line(accepted(
            &scoped,
            json!({"sessions": [exited("s_bbbbbbbbbbbbbbbb", "filed work")], "total": 1}),
        ))
        .is_empty()
    );
    assert!(
        app.on_line(accepted(&archived, json!({"sessions": [], "total": 0})))
            .is_empty()
    );
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(1));
    assert_eq!(archived_stored(&app, "-w"), Some(0));
    assert!(
        !app.home
            .sessions
            .is_archived(&contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned()))
    );
    // The scoped page appends the returned row past the loaded one.
    assert_eq!(listed(&app), ["○  old work", "○  filed work"]);
}

#[test]
fn archived_a_missing_workspace_refusal_retries_then_renders_verbatim() {
    let mut app = home_with_archived_row();
    let key = row_key(&app, "s_bbbbbbbbbbbbbbbb");
    let lines = open(&mut app, key);
    let ack = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("summary id"));
    let message = "Session s_bbbbbbbbbbbbbbbb could not resume: /w no longer exists";
    // The exact missing-workspace shape retries once, with a fresh id,
    // instead of failing the open.
    let retry: Vec<Value> = commands(app.on_line(session_refused(
        "s_bbbbbbbbbbbbbbbb",
        ack,
        "io_failed",
        message,
    )));
    assert_eq!(retry.len(), 1, "exactly one retry goes out: {retry:?}");
    assert_eq!(retry[0]["command"], "subscribe", "{retry:?}");
    assert_eq!(retry[0]["args"], json!({"level": "full"}), "{retry:?}");
    let second = retry[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("retry id"));
    assert_ne!(second, ack, "the retry mints a fresh id");
    assert!(!app.on_home(), "the open holds through the retry");
    // An archived log ends in the marker, never `fiber_exited`, so the
    // hub refuses the retry too: the open fails home with the message
    // verbatim, and the row stays archived (`docs/tui.md`, "The session
    // list").
    assert!(
        app.on_line(session_refused(
            "s_bbbbbbbbbbbbbbbb",
            second,
            "io_failed",
            message
        ))
        .is_empty()
    );
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert_eq!(app.notice(), Some(message), "{message}");
    let id = contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned());
    assert!(
        app.home.sessions.is_archived(&id),
        "the archived row stays: {message}"
    );
    let row = app
        .home
        .sessions
        .row(&id)
        .unwrap_or_else(|| panic!("the row stays: {message}"));
    assert_eq!(
        row.note.as_deref(),
        Some(message),
        "the row's note renders verbatim: {message}"
    );
    assert!(
        app.home.sessions.cards().is_empty(),
        "no rail card: {message}"
    );
}

#[test]
fn archived_head_keys_and_text_follow_their_own_project() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [
            exited_in("s_1111111111111111", "w1", "/w", "-w"),
            exited_in("s_2222222222222222", "w2", "/w", "-w"),
            exited_in("s_3333333333333333", "o1", "/other", "-other"),
        ]}),
    );
    // One scoped and one archived ask per project.
    let ask_id = |project: &str, archived: bool| {
        fanout
            .iter()
            .filter(|line| is_archived(line) == archived)
            .find(|line| line["args"]["project"] == project)
            .map(line_id)
            .unwrap_or_else(|| panic!("an ask for {project} archived={archived}"))
            .to_owned()
    };
    assert!(
        app.on_line(accepted(
            &ask_id("-w", false),
            json!({"sessions": [], "total": 2})
        ))
        .is_empty()
    );
    assert!(
        app.on_line(accepted(
            &ask_id("-other", false),
            json!({"sessions": [], "total": 1})
        ))
        .is_empty()
    );
    assert!(
        app.on_line(accepted(
            &ask_id("-w", true),
            json!({"sessions": [exited_in("s_4444444444444444", "aw", "/w", "-w")], "total": 1}),
        ))
        .is_empty()
    );
    assert!(
        app.on_line(accepted(
            &ask_id("-other", true),
            json!({"sessions": [
                exited_in("s_5555555555555555", "ao1", "/other", "-other"),
                exited_in("s_6666666666666666", "ao2", "/other", "-other"),
            ], "total": 2}),
        ))
        .is_empty()
    );
    // The archived rows took fresh keys past the three unscoped rows,
    // so neither head key is 0 or 1: replacing the head key with 0 or 1
    // fails the equalities below.
    let heads: Vec<(u64, String)> = app
        .home_screen()
        .unwrap_or_else(|| panic!("a screen"))
        .list
        .into_iter()
        .filter_map(|line| match line {
            ListLine::ArchivedHead { key, .. } => {
                let project = app.home.sessions.by_key(key)?.project.clone();
                Some((key, project))
            }
            ListLine::Head { .. }
            | ListLine::Live { .. }
            | ListLine::ExitedHead { .. }
            | ListLine::Exited { .. }
            | ListLine::More { .. } => None,
        })
        .collect();
    assert_eq!(heads.len(), 2);
    for (key, project) in &heads {
        // `==` keeps each head on its own project: `!=` swaps the
        // sections and fails the count below.
        let expected = if project == "-w" { 1 } else { 2 };
        assert_eq!(
            app.home_text(Spot::Archived(*key)).as_deref(),
            Some(&format!("archived · {expected}")[..]),
            "text for {project}",
        );
        let first = if project == "-w" {
            "s_4444444444444444"
        } else {
            "s_5555555555555555"
        };
        assert_eq!(*key, row_key(&app, first), "head key for {project}");
    }
}

/// Renders the attached screen at 80x24 and returns its text, one row
/// per line.
fn screen_text(app: &mut App) -> String {
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let targets = crate::view::render(app, area, &mut buf, None);
    app.drawn(&targets);
    crate::view::text(&buf)
}

/// Opens the exited row read only: the first-stage refusal retries
/// once, and the hub accept carrying the missing path attaches without
/// resuming.
fn open_read_only(app: &mut App, session: &str, path: &str) {
    let lines = open_first(app);
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("summary id"));
    let message = format!("Session {session} could not resume: {path} no longer exists");
    let retry: Vec<Value> =
        commands(app.on_line(session_refused(session, first, "io_failed", &message)));
    assert_eq!(retry.len(), 1, "exactly one retry goes out");
    assert_eq!(retry[0]["args"], json!({"level": "full"}));
    let second = retry[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("retry id"));
    assert!(
        app.on_line(accepted(
            second,
            json!({"last_seq": 3, "workspace_gone": path})
        ))
        .is_empty()
    );
    assert_eq!(app.unwritable(), Some(path));
}

#[test]
fn read_only_open_shows_the_bar_with_no_input_box_or_card() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    answer_recent(&mut app, &recent, &[("s_aaaaaaaaaaaaaaaa", "old work")]);
    open_read_only(&mut app, "s_aaaaaaaaaaaaaaaa", "/w");
    assert!(!app.on_home());
    assert!(app.pass_open(), "the fold boundary is recorded");
    let text = screen_text(&mut app);
    // The one-row bar replaces the input box: the missing path and the
    // note, dim, with no draft rows and no cursor.
    assert!(
        text.contains("`/w` no longer exists. Read only."),
        "the bar row: {text}"
    );
    assert!(
        text.contains("Fork to continue ›"),
        "the fork action: {text}"
    );
    assert!(
        app.input().expand().is_empty(),
        "no draft rows behind the bar"
    );
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    assert!(
        crate::view::cursor(&app, area).is_none(),
        "no cursor over the bar"
    );
    // No rail card appears for the read-only session.
    assert!(app.home.sessions.cards().is_empty(), "no rail card");
    // The row keeps its place and its exited mark, with no note.
    assert_eq!(listed(&app), ["○  old work"]);
    let row = app
        .home
        .sessions
        .row(&contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()))
        .unwrap_or_else(|| panic!("the row stays"));
    assert!(
        matches!(row.left, Some(crate::home::Left::Exited)),
        "the row stays under exited"
    );
    assert!(row.note.is_none(), "no row note");
    assert!(row.status.is_none(), "no folded status yet");
    // A replayed status reaches the conversation but never touches the
    // rows: the archived-or-exited row stays put with no status folded.
    let before = listed(&app);
    let _ = app.on_line(live(
        "s_aaaaaaaaaaaaaaaa",
        "old work",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
    assert_eq!(listed(&app), before, "the row keeps its place");
    let row = app
        .home
        .sessions
        .row(&contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()))
        .unwrap_or_else(|| panic!("the row stays"));
    assert!(
        matches!(row.left, Some(crate::home::Left::Exited)),
        "no left clearing"
    );
    assert!(row.status.is_none(), "no row-status fold");
    // Esc returns home with the row in place.
    let now = fakes::clock::FakeClock::new().now();
    app.on_key(crate::keys::Key::Esc, now);
    assert!(app.session().is_none(), "Esc leaves the session");
    assert!(app.on_home(), "Esc goes home");
    assert_eq!(listed(&app), ["○  old work"], "the row stays home");
}

#[test]
fn read_only_fork_action_opens_picker_and_esc_cancels() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    answer_recent(&mut app, &recent, &[("s_aaaaaaaaaaaaaaaa", "old work")]);
    open_read_only(&mut app, "s_aaaaaaaaaaaaaaaa", "/w");

    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buffer, None);
    let fork = targets
        .iter()
        .find(|target| target.id == crate::mouse::TargetId::Home(crate::home::Spot::Workspace))
        .unwrap_or_else(|| panic!("the fork action has a click target"));
    assert_eq!(
        fork.rect.right(),
        area.right(),
        "the action is right aligned"
    );
    assert_eq!(
        buffer[(fork.rect.x, fork.rect.y)].fg,
        crate::theme::Role::Secondary.color(),
        "the action uses secondary style"
    );

    assert!(
        matches!(app.on_click(fork.id), crate::app::Effect::Send(_)),
        "clicking the action opens the picker and sends its initial listing",
    );
    assert!(
        app.home.chooser.picker().is_some(),
        "click opens the picker"
    );
    let mut picker_buffer = ratatui::buffer::Buffer::empty(area);
    let picker_targets = crate::view::render(&app, area, &mut picker_buffer, None);
    let shown = crate::view::text(&picker_buffer);
    assert!(
        shown.contains("Fork to continue"),
        "fork picker title: {shown}"
    );
    assert!(
        !shown.contains("Workspaces"),
        "fork picker replaces the title"
    );
    let press = crate::keys::Mouse {
        kind: crate::keys::MouseKind::Press(crate::keys::Button::Left),
        col: 0,
        row: 0,
    };
    let mut pointer = crate::mouse::Pointer::default();
    app.on_mouse(
        &press,
        &picker_targets,
        &mut pointer,
        false,
        fakes::clock::FakeClock::new().now(),
    );
    assert!(app.home.chooser.picker().is_none(), "outside click cancels");
    assert_eq!(
        app.unwritable(),
        Some("/w"),
        "outside click stays read only"
    );
    let now = fakes::clock::FakeClock::new().now();
    app.on_key(crate::keys::Key::Enter, now);
    assert!(
        app.home.chooser.picker().is_some(),
        "Enter opens the picker"
    );
    let now = fakes::clock::FakeClock::new().now();
    app.on_key(crate::keys::Key::Esc, now);
    assert!(
        app.home.chooser.picker().is_none(),
        "Esc cancels the picker"
    );
    assert_eq!(app.unwritable(), Some("/w"), "cancellation stays read only");
}

#[test]
fn read_only_alt_zero_keeps_its_home_action() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    answer_recent(&mut app, &recent, &[("s_aaaaaaaaaaaaaaaa", "old work")]);
    open_read_only(&mut app, "s_aaaaaaaaaaaaaaaa", "/w");
    let now = fakes::clock::FakeClock::new().now();
    app.on_key(crate::keys::Key::AltDigit(0), now);
    assert!(app.on_home(), "Alt+0 still goes home");
    assert_eq!(listed(&app), ["○  old work"], "the exited row stays listed");
}

#[test]
fn read_only_archived_row_stays_archived_out_of_the_feed() {
    let mut app = home_with_archived_row();
    let key = row_key(&app, "s_bbbbbbbbbbbbbbbb");
    let lines = open(&mut app, key);
    let ack = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("summary id"));
    let message = "Session s_bbbbbbbbbbbbbbbb could not resume: /w no longer exists";
    let retry: Vec<Value> = commands(app.on_line(session_refused(
        "s_bbbbbbbbbbbbbbbb",
        ack,
        "io_failed",
        message,
    )));
    assert_eq!(retry.len(), 1, "exactly one retry goes out");
    let second = retry[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("retry id"));
    assert!(
        app.on_line(session_refused(
            "s_bbbbbbbbbbbbbbbb",
            second,
            "io_failed",
            message
        ))
        .is_empty()
    );
    assert!(app.on_home());
    let id = contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned());
    assert!(
        app.home.sessions.is_archived(&id),
        "the archived row stays archived"
    );
    // The archived row never enters the feed.
    assert_eq!(listed(&app), ["○  old work"]);
    assert!(
        !listed(&app).iter().any(|line| line.contains("filed work")),
        "stays out of the feed: {:?}",
        listed(&app)
    );
    let text = screen_text(&mut app);
    assert!(
        !text.contains("filed work"),
        "the archived row draws nowhere: {text}"
    );
}

/// A linked home attached to `s_aaaaaaaaaaaaaaaa` with `/delete`'s question
/// open over it; `s_bbbbbbbbbbbbbbbb` is live beside it.
fn attached_delete_question() -> App {
    let mut app = home_with(80, 24, launch());
    app.on_line(hello());
    app.on_line(status("s_aaaaaaaaaaaaaaaa"));
    app.on_line(status("s_bbbbbbbbbbbbbbbb"));
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    let now = fakes::clock::FakeClock::new().now();
    for ch in "/delete".chars() {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    let lines = crate::app::testkit::sent(app.on_key(Key::Enter, now));
    assert_eq!(lines.len(), 1, "`/delete` asks the hub for its set");
    let id = lines[0]["id"].as_str().unwrap_or_default().to_owned();
    app.on_line(accepted(
        &id,
        json!({"sessions": ["s_aaaaaaaaaaaaaaaa"], "held": ["s_aaaaaaaaaaaaaaaa"]}),
    ));
    assert!(app.home_question_open(), "the delete question is open");
    app
}

#[test]
fn session_left_exit_closes_the_attached_delete_question() {
    let mut app = attached_delete_question();
    app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited"));
    assert!(
        !app.home_question_open(),
        "the gone session's question closes"
    );
}

#[test]
fn session_left_exit_of_another_session_keeps_the_delete_question() {
    let mut app = attached_delete_question();
    app.on_line(left("s_bbbbbbbbbbbbbbbb", "exited"));
    assert!(app.home_question_open(), "another session's exit keeps it");
}

#[test]
fn session_left_exit_by_the_attached_fiber_exited_closes_the_delete_question() {
    let mut app = attached_delete_question();
    app.on_line(Line::Session(crate::app::testkit::envelope(
        "s_aaaaaaaaaaaaaaaa",
        "fiber_exited",
        json!({"exit_code": 0, "usage": contract::shapes::Usage::default()}),
    )));
    assert!(
        !app.home_question_open(),
        "the attached session's own exit closes its question"
    );
}

const OLD: &str = "s_aaaaaaaaaaaaaaaa";
const REWOUND: &str = "s_bbbbbbbbbbbbbbbb";

/// An app attached to `OLD` through the ordinary open, with this connection
/// holding `full` there when `full` is set and `summary` otherwise.
fn attached_at(full: bool) -> App {
    let mut app = home_with(80, 24, launch());
    linked(&mut app);
    app.on_line(live(
        OLD,
        "fix the parser",
        "/w",
        "-w",
        json!({"state": "idle"}),
    ));
    let first = open_first(&mut app);
    let ack = first[0]["id"].as_str().unwrap_or_else(|| panic!("ack id"));
    accept_summary(&mut app, OLD, ack);
    if full {
        let raise: Value =
            serde_json::from_str(&app.take_raise().unwrap_or_else(|| panic!("a raise")))
                .unwrap_or_else(|err| panic!("{err}"));
        app.on_line(session_accepted(
            OLD,
            raise["id"].as_str().unwrap_or_default(),
        ));
    }
    app
}

/// Rewinds `app`'s attachment onto `REWOUND` and runs its open up to the
/// `full` raise, which it returns with `REWOUND`'s first stage answered.
fn rewound_raise(app: &mut App) -> Value {
    let lines = app.open_rewound_session(SessionId(REWOUND.to_owned()));
    // Held at `summary`, the first stage is skipped: `commands` goes out.
    let first: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("{err}"));
    if first["command"] == "subscribe" {
        assert_eq!(first["args"]["level"], "summary");
        accept_summary(app, REWOUND, first["id"].as_str().unwrap_or_default());
    } else {
        assert_eq!(first["command"], "commands");
    }
    let raise: Value = serde_json::from_str(&app.take_raise().unwrap_or_else(|| panic!("a raise")))
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(raise["args"]["level"], "full");
    raise
}

fn refuse_as_held(app: &mut App, id: &Value) -> Vec<String> {
    app.on_line(session_refused(
        REWOUND,
        id.as_str().unwrap_or_default(),
        "invalid_arguments",
        "This connection is already subscribed at this level.",
    ))
}

#[test]
fn a_refusal_of_either_rewind_retry_fails_the_open() {
    let mut app = attached_at(true);
    let raise = rewound_raise(&mut app);
    let retry = refuse_as_held(&mut app, &raise["id"]);
    let summary: Value = serde_json::from_str(&retry[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(summary["args"]["level"], "summary");
    assert!(
        app.opening_session().is_some(),
        "the summary retry is in flight"
    );
    assert_eq!(app.session().map(|s| s.0.as_str()), Some(REWOUND));

    assert!(
        app.on_line(session_refused(
            REWOUND,
            summary["id"].as_str().unwrap_or_default(),
            "invalid_arguments",
            "summary retry refused",
        ))
        .is_empty()
    );
    assert!(
        app.opening_session().is_none(),
        "the summary refusal fails the open"
    );
    assert!(app.session().is_none(), "the summary refusal returns home");
    assert!(app.notice().is_some());

    let mut app = attached_at(true);
    let raise = rewound_raise(&mut app);
    let retry = refuse_as_held(&mut app, &raise["id"]);
    let summary: Value = serde_json::from_str(&retry[0]).unwrap_or_else(|err| panic!("{err}"));
    let full = app.on_line(session_accepted(
        REWOUND,
        summary["id"].as_str().unwrap_or_default(),
    ));
    assert_eq!(full.len(), 1);
    let full: Value = serde_json::from_str(&full[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(full["args"]["level"], "full");
    assert!(
        app.opening_session().is_some(),
        "the full retry is in flight"
    );
    assert_eq!(app.session().map(|s| s.0.as_str()), Some(REWOUND));

    assert!(
        app.on_line(session_refused(
            REWOUND,
            full["id"].as_str().unwrap_or_default(),
            "invalid_arguments",
            "full retry refused",
        ))
        .is_empty()
    );
    assert!(
        app.opening_session().is_none(),
        "the full refusal fails the open"
    );
    assert!(app.session().is_none(), "the full refusal returns home");
    assert!(app.notice().is_some());
}

#[test]
fn a_rewind_keeps_child_opening_lines_across_the_tail_and_raise() {
    let mut app = attached_at(true);
    let child = SessionId(REWOUND.to_owned());
    let line = |session: &str, seq, kind: &str, payload: Value| {
        crate::app::testkit::envelope_with_metadata(
            EventKind::from_name(kind),
            SessionId(session.to_owned()),
            0,
            None,
            None,
            Some(contract::Seq(seq)),
            payload.as_object().cloned().unwrap_or_default(),
        )
    };
    let conversation_line = |seq, kind: &str, action: Option<&str>, payload: Value| {
        crate::app::testkit::envelope_with_metadata(
            EventKind::from_name(kind),
            child.clone(),
            0,
            Some(contract::TurnId("t_post_tail".to_owned())),
            action.map(|id| contract::ActionId(id.to_owned())),
            Some(contract::Seq(seq)),
            payload.as_object().cloned().unwrap_or_default(),
        )
    };

    let opening = app.open_rewound_session(child.clone());
    let summary: Value = serde_json::from_str(&opening[0]).unwrap_or_default();
    assert_eq!(summary["command"], "subscribe");
    assert_eq!(summary["args"]["level"], "summary");

    let started = line(
        REWOUND,
        0,
        "session_started",
        json!({
            "workspace": "/w",
            "variables": {"path": "/usr/bin:/bin", "names": [], "source": "inherited"},
            "forked_from": {"session_id": OLD, "seq": 0},
            "rewind": {"summary": null, "note": "rewound"}
        }),
    );
    // The tail contains this line even when the live stream delivered it
    // before the summary acknowledgement.
    assert!(app.on_line(Line::Session(started.clone())).is_empty());

    let commands = app.on_line(session_accepted(
        REWOUND,
        summary["id"].as_str().unwrap_or_default(),
    ));
    assert_eq!(
        commands.len(),
        1,
        "the summary acknowledgement releases commands"
    );
    let commands: Value = serde_json::from_str(&commands[0]).unwrap_or_default();
    assert_eq!(commands["command"], "commands");
    assert!(
        app.on_line(session_accepted(
            REWOUND,
            commands["id"].as_str().unwrap_or_default(),
        ))
        .is_empty()
    );

    assert_eq!(app.tail_due(), Some(child.clone()), "the tail read starts");
    assert!(app.tail_next().is_some(), "the child tail is requested");
    let named = line(
        REWOUND,
        1,
        "session_named",
        json!({"name": "rewound child", "by": "person"}),
    );
    let reviewer_disabled = line(REWOUND, 2, "reviewer_disabled", json!({}));
    for envelope in [&named, &reviewer_disabled] {
        assert!(
            app.on_line(Line::Session(envelope.clone())).is_empty(),
            "the opening gate holds lines written during the tail read"
        );
    }
    app.tail_lines(vec![started.clone()]);
    let parent = app.tail_next().expect("the child history names its parent");
    assert_eq!(parent.session_id, Some(SessionId(OLD.to_owned())));
    app.tail_lines(vec![line(
        OLD,
        0,
        "session_started",
        json!({
            "workspace": "/w",
            "variables": {"path": "/usr/bin:/bin", "names": [], "source": "inherited"}
        }),
    )]);
    assert!(
        app.tail_next().is_none(),
        "the history chain reaches its root"
    );
    app.install_tail();

    let preamble = line(
        REWOUND,
        3,
        "preamble_built",
        json!({
            "reason": "start", "model": "fake/m", "context_window": 100000,
            "trigger_at": 80000, "thinking": "high", "tool_choice": "auto",
            "cache_lifetime": "5m", "system_prompt": "", "tools": []
        }),
    );
    assert!(
        app.on_line(Line::Session(preamble.clone())).is_empty(),
        "the child can finish its preamble before the raise is acknowledged"
    );

    let changed_during_raise = line(
        REWOUND,
        4,
        "model_changed",
        json!({
            "before": {"model": "fake/m", "thinking": "high", "cache_lifetime": "5m"},
            "after": {"model": "fake/raised", "thinking": "medium", "cache_lifetime": "5m"},
            "source": "driver"
        }),
    );
    assert!(
        app.on_line(Line::Session(changed_during_raise.clone()))
            .is_empty()
    );

    // The tail is already installed; these later lines are lost behind
    // the raise gate until the retrying full replay restores them.
    let user = conversation_line(
        5,
        "turn_started",
        None,
        json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": "post-tail prompt"}]}]}),
    );
    let step = conversation_line(6, "step_started", None, json!({}));
    let assistant_started = conversation_line(
        7,
        "assistant_message_started",
        Some("a_post_tail"),
        json!({}),
    );
    let assistant_text = conversation_line(
        8,
        "text_completed",
        Some("a_post_tail"),
        json!({"text": "post-tail reply"}),
    );
    let assistant_completed = conversation_line(
        9,
        "assistant_message_completed",
        Some("a_post_tail"),
        json!({"outcome": "completed"}),
    );
    let turn_completed =
        conversation_line(10, "turn_completed", None, json!({"outcome": "completed"}));
    for envelope in [
        user.clone(),
        step.clone(),
        assistant_started.clone(),
        assistant_text.clone(),
        assistant_completed.clone(),
        turn_completed.clone(),
    ] {
        assert!(app.on_line(Line::Session(envelope)).is_empty());
    }
    assert_eq!(app.panel_state().session_model(), None);
    assert!(!app.panel_state().reviewer_disabled());

    let raise: Value =
        serde_json::from_str(&app.take_raise().expect("the tail installs before raise"))
            .unwrap_or_default();
    assert_eq!(raise["args"]["level"], "full");
    let retry = refuse_as_held(&mut app, &raise["id"]);
    assert_eq!(
        retry.len(),
        1,
        "the held full refusal retries summary first"
    );
    let retry_summary: Value =
        serde_json::from_str(&retry[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(retry_summary["command"], "subscribe");
    assert_eq!(retry_summary["args"]["level"], "summary");
    assert_ne!(retry_summary["id"], raise["id"]);
    let retry_full = app.on_line(session_accepted(
        REWOUND,
        retry_summary["id"].as_str().unwrap_or_default(),
    ));
    assert_eq!(retry_full.len(), 1, "summary acceptance raises full again");
    let retry_full: Value =
        serde_json::from_str(&retry_full[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(retry_full["command"], "subscribe");
    assert_eq!(retry_full["args"]["level"], "full");
    assert_ne!(retry_full["id"], retry_summary["id"]);

    let full_accept = crate::app::testkit::envelope_with_metadata(
        EventKind::CommandAccepted,
        child.clone(),
        0,
        None,
        None,
        None,
        [
            (
                "command_id".to_owned(),
                Value::String(retry_full["id"].as_str().unwrap_or_default().to_owned()),
            ),
            ("result".to_owned(), json!({"last_seq": 10})),
        ]
        .into_iter()
        .collect(),
    );
    assert!(
        app.on_line(Line::Session(full_accept)).is_empty(),
        "the accepted full retry starts the replay fold at the hub boundary"
    );
    for envelope in [
        started,
        named,
        reviewer_disabled,
        preamble,
        changed_during_raise,
        user,
        step,
        assistant_started,
        assistant_text,
        assistant_completed,
        turn_completed,
    ] {
        app.on_line(Line::Session(envelope));
    }

    assert!(
        app.opening_session().is_none(),
        "the full replay ends the gate"
    );
    assert_eq!(
        app.accepted_subscribed_level(&child),
        Some(contract::commands::SubscribeLevel::Full),
        "the retry leaves the connection at full"
    );
    assert!(
        app.panel_state().reviewer_disabled(),
        "the replay restores reviewer mode"
    );
    assert_eq!(app.panel_state().session_model(), Some("fake/raised"));
    assert_eq!(app.panel_state().thinking(), Some("medium"));
    assert_eq!(app.title(), "rewound child · fiber");
    let screen = screen_text(&mut app);
    assert_eq!(
        screen.matches("post-tail prompt").count(),
        1,
        r#"one user line (`docs/tui.md`, "Turns"; `docs/tui.md`, "Rewind")"#
    );
    assert_eq!(
        screen.matches("post-tail reply").count(),
        1,
        r#"one assistant line (`docs/tui.md`, "Turns"; `docs/tui.md`, "Rewind")"#
    );
    assert_eq!(
        screen.matches('⟲').count(),
        1,
        r#"the opening is applied once (`docs/tui.md`, "Turns"; `docs/tui.md`, "Rewind")"#
    );
}

#[test]
fn a_rewind_held_at_full_retries_summary_then_full() {
    let mut app = attached_at(true);
    let raise = rewound_raise(&mut app);
    let retry = refuse_as_held(&mut app, &raise["id"]);
    assert_eq!(retry.len(), 1, "the refused raise starts summary retry");
    let summary: Value = serde_json::from_str(&retry[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(summary["args"]["level"], "summary");
    assert_eq!(app.session().map(|s| s.0.as_str()), Some(REWOUND));
    assert_eq!(app.notice(), None);
    assert_eq!(
        app.accepted_subscribed_level(&SessionId(REWOUND.to_owned())),
        Some(contract::commands::SubscribeLevel::Summary),
        "the original summary acknowledgement is still the recorded level"
    );
    assert!(app.opening_session().is_some(), "the retry keeps the gate");

    let retry_full = app.on_line(session_accepted(
        REWOUND,
        summary["id"].as_str().unwrap_or_default(),
    ));
    assert_eq!(retry_full.len(), 1, "summary acceptance sends full retry");
    let retry_full: Value =
        serde_json::from_str(&retry_full[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(retry_full["args"]["level"], "full");
    assert_eq!(
        app.accepted_subscribed_level(&SessionId(REWOUND.to_owned())),
        Some(contract::commands::SubscribeLevel::Summary)
    );
    assert!(
        app.on_line(session_accepted(
            REWOUND,
            retry_full["id"].as_str().unwrap_or_default(),
        ))
        .is_empty()
    );
    assert_eq!(app.session().map(|s| s.0.as_str()), Some(REWOUND));
    assert_eq!(app.notice(), None);
    assert_eq!(
        app.accepted_subscribed_level(&SessionId(REWOUND.to_owned())),
        Some(contract::commands::SubscribeLevel::Full)
    );
    assert!(
        app.opening_session().is_none(),
        "the full retry ends the gate"
    );
}

#[test]
fn a_rewind_retries_only_on_the_exact_already_held_refusal() {
    for (code, message) in [
        (
            "io_failed",
            "This connection is already subscribed at this level.",
        ),
        (
            "invalid_arguments",
            "This connection is already subscribed at this level",
        ),
    ] {
        let mut app = attached_at(true);
        let raise = rewound_raise(&mut app);
        assert!(
            app.on_line(session_refused(
                REWOUND,
                raise["id"].as_str().unwrap_or_default(),
                code,
                message,
            ))
            .is_empty(),
            "a refusal with a different code or message does not retry"
        );
        assert!(
            app.session().is_none(),
            "the ordinary refusal fails the open"
        );
    }
}

#[test]
fn a_rewind_held_at_summary_goes_home_on_the_refused_raise() {
    let mut app = attached_at(false);
    let raise = rewound_raise(&mut app);
    assert!(refuse_as_held(&mut app, &raise["id"]).is_empty());
    assert!(app.session().is_none());
    assert!(app.notice().is_some());
}

/// Attaches through `/fork` from a `summary` attachment and refuses the
/// fork's `full` subscribe with `code` and `message`.
fn forked_with_refused_full(code: &str, message: &str) -> App {
    const FORK: &str = "s_cccccccccccccccc";
    let mut app = attached_at(false);
    let Effect::Send(sent) = enter_text(&mut app, "/fork") else {
        panic!("/fork sends");
    };
    let rewind: Value = serde_json::from_str(&sent[0]).unwrap_or_else(|err| panic!("{err}"));
    let lines = app.on_line(Line::Session(crate::app::testkit::envelope_with_metadata(
        EventKind::CommandAccepted,
        SessionId(OLD.to_owned()),
        0,
        None,
        None,
        None,
        [
            ("command_id".to_owned(), rewind["id"].clone()),
            ("result".to_owned(), json!({"new_session_id": FORK})),
        ]
        .into_iter()
        .collect(),
    )));
    let full: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(full["args"]["level"], "full");
    app.on_line(session_refused(
        FORK,
        full["id"].as_str().unwrap_or_default(),
        code,
        message,
    ));
    app
}

#[test]
fn a_rewind_after_a_fork_refused_as_held_stays_on_the_child() {
    let mut app = forked_with_refused_full(
        "invalid_arguments",
        "This connection is already subscribed at this level.",
    );
    let raise = rewound_raise(&mut app);
    let retry = refuse_as_held(&mut app, &raise["id"]);
    assert_eq!(retry.len(), 1, "the refused raise starts the summary retry");
    let summary: Value = serde_json::from_str(&retry[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(summary["args"]["level"], "summary");
    assert_eq!(app.session().map(|s| s.0.as_str()), Some(REWOUND));
}

#[test]
fn a_fork_refused_otherwise_records_no_level_for_a_later_rewind() {
    for (code, message) in [
        (
            "io_failed",
            "This connection is already subscribed at this level.",
        ),
        ("invalid_arguments", "refused"),
    ] {
        let mut app = forked_with_refused_full(code, message);
        let raise = rewound_raise(&mut app);
        assert!(refuse_as_held(&mut app, &raise["id"]).is_empty());
        assert!(app.session().is_none(), "{code}: {message}");
    }
}

#[test]
fn a_rewind_held_at_full_goes_home_when_its_first_stage_is_refused() {
    let mut app = attached_at(true);
    let lines = app.open_rewound_session(SessionId(REWOUND.to_owned()));
    let summary: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("{err}"));
    app.on_line(session_refused(
        REWOUND,
        summary["id"].as_str().unwrap_or_default(),
        "invalid_arguments",
        "refused",
    ));
    assert!(app.session().is_none());
}

#[test]
fn a_later_open_of_the_rewound_session_goes_home_on_the_refused_raise() {
    let mut app = attached_at(true);
    let first = rewound_raise(&mut app);
    refuse_as_held(&mut app, &first["id"]);
    let lines = app.open_session(SessionId(REWOUND.to_owned()), None, None, false);
    let summary: Value = serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("{err}"));
    accept_summary(
        &mut app,
        REWOUND,
        summary["id"].as_str().unwrap_or_default(),
    );
    let raise: Value = serde_json::from_str(&app.take_raise().unwrap_or_else(|| panic!("a raise")))
        .unwrap_or_else(|err| panic!("{err}"));
    refuse_as_held(&mut app, &raise["id"]);
    assert!(app.session().is_none());
}

#[test]
fn up_in_the_entry_bar_keeps_the_column_of_wrapped_text() {
    let mut app = home_with(80, 24, launch());
    // One unbroken word, so where rows wrap does not depend on words.
    type_text(&mut app, &"a".repeat(150));
    let end = crate::app::testkit::rendered_rows(&app)
        .iter()
        .rev()
        .find(|row| row.contains("aaaa"))
        .map(|row| row.trim_end().chars().count())
        .unwrap_or_else(|| panic!("the draft draws"));
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    type_text(&mut app, "X");
    // `docs/tui.md`, "The input box": ↑ moves a row up in the same column.
    let landed = crate::app::testkit::rendered_rows(&app)
        .iter()
        .find_map(|row| row.chars().position(|ch| ch == 'X'));
    assert_eq!(landed, Some(end));
}

/// Home with three exited rows, listed `one`, `two`, `three`, drawn.
fn three_exited() -> App {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    app.on_line(accepted(
        &recent,
        json!({"sessions": [
            exited("s_aaaaaaaaaaaaaaaa", "one"),
            exited("s_bbbbbbbbbbbbbbbb", "two"),
            exited("s_cccccccccccccccc", "three"),
        ]}),
    ));
    drawn(&mut app);
    app
}

fn focus_on(app: &mut App, session: &str) {
    app.focus = Some(crate::mouse::TargetId::Home(Spot::Entry(row_key(
        app, session,
    ))));
    drawn(app);
}

fn focused_session(app: &App) -> Option<String> {
    let Some(crate::mouse::TargetId::Home(Spot::Entry(key))) = app.focused() else {
        return None;
    };
    app.row_by_key(key).map(|row| row.id.0.clone())
}

/// Presses Backspace and returns the `archive` command's id.
fn press_archive(app: &mut App) -> String {
    let now = fakes::clock::FakeClock::new().now();
    let Effect::Send(lines) = app.on_key(Key::Backspace, now) else {
        panic!("Backspace archives");
    };
    commands(lines)[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("archive id"))
        .to_owned()
}

fn answered(app: &mut App, command: &str) {
    app.on_line(accepted(command, json!({})));
    drawn(app);
}

#[test]
fn deleting_a_fold_key_selects_the_renamed_header_before_another_project() {
    for (old_fold, new_fold) in [
        (Spot::More(3), Spot::More(2)),
        (Spot::Archived(3), Spot::Archived(2)),
    ] {
        let before = [
            Spot::Entry(1),
            Spot::Entry(2),
            Spot::Entry(3),
            old_fold,
            Spot::Entry(4),
        ];
        let now = [Spot::Entry(1), Spot::Entry(2), new_fold, Spot::Entry(4)];
        assert_eq!(super::renamed_fold_after_removal(&before, &now, 2), Some(2));
    }
}

#[test]
fn deleting_the_first_archived_row_selects_the_next_session() {
    let mut app = home_with_archived_row();
    let rows = crate::home::recent_rows(&json!({"sessions": [
        exited("s_cccccccccccccccc", "more filed work")
    ]}))
    .0;
    app.home.sessions.archived_scoped("-w", rows);
    app.home.sessions.open_archived("-w");
    drawn(&mut app);
    focus_on(&mut app, "s_bbbbbbbbbbbbbbbb");
    let key = row_key(&app, "s_bbbbbbbbbbbbbbbb");
    ask_row_delete(&mut app, key, &["s_bbbbbbbbbbbbbbbb"]);
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, now) else {
        panic!("Enter deletes");
    };
    answered(&mut app, &sents[0].id.0);
    assert_eq!(focused_session(&app).as_deref(), Some("s_cccccccccccccccc"));
}

#[test]
fn an_archived_row_hands_the_selection_to_the_row_in_its_place() {
    let mut app = three_exited();
    focus_on(&mut app, "s_bbbbbbbbbbbbbbbb");
    let command = press_archive(&mut app);
    answered(&mut app, &command);
    assert_eq!(focused_session(&app).as_deref(), Some("s_cccccccccccccccc"));
}

#[test]
fn one_screen_draw_after_an_archive_focuses_the_next_row_in_view() {
    let mut app = three_exited();
    focus_on(&mut app, "s_bbbbbbbbbbbbbbbb");
    // Twelve rows high, the list is clipped above the third row.
    app.set_size(80, 12);
    let mut screen = crate::screen::Screen::new(ratatui::backend::TestBackend::new(80, 12), 80, 12)
        .unwrap_or_else(|err| panic!("screen: {err}"));
    let next = Some(crate::mouse::TargetId::Home(Spot::Entry(row_key(
        &app,
        "s_cccccccccccccccc",
    ))));
    screen
        .draw(&mut app, None)
        .unwrap_or_else(|err| panic!("draw: {err}"));
    assert!(
        !screen
            .targets()
            .iter()
            .any(|target| Some(target.id) == next)
    );
    let command = press_archive(&mut app);
    app.on_line(accepted(&command, json!({})));
    screen
        .draw(&mut app, None)
        .unwrap_or_else(|err| panic!("draw: {err}"));
    assert_eq!(app.focused(), next);
    assert!(
        screen
            .targets()
            .iter()
            .any(|target| Some(target.id) == next),
        "the newly selected row is drawn"
    );
}

#[test]
fn removing_the_last_row_selects_the_previous_one_then_the_input_box() {
    let mut app = three_exited();
    focus_on(&mut app, "s_cccccccccccccccc");
    let command = press_archive(&mut app);
    answered(&mut app, &command);
    assert_eq!(focused_session(&app).as_deref(), Some("s_bbbbbbbbbbbbbbbb"));
    let command = press_archive(&mut app);
    answered(&mut app, &command);
    let command = press_archive(&mut app);
    answered(&mut app, &command);
    assert_eq!(app.focused(), None);
}

#[test]
fn a_selection_moved_before_the_row_went_stays() {
    let mut app = three_exited();
    focus_on(&mut app, "s_bbbbbbbbbbbbbbbb");
    let command = press_archive(&mut app);
    focus_on(&mut app, "s_aaaaaaaaaaaaaaaa");
    answered(&mut app, &command);
    assert_eq!(focused_session(&app).as_deref(), Some("s_aaaaaaaaaaaaaaaa"));
}

#[test]
fn a_delete_of_several_rows_selects_the_first_remaining_one_after() {
    let mut app = three_exited();
    focus_on(&mut app, "s_aaaaaaaaaaaaaaaa");
    let key = row_key(&app, "s_aaaaaaaaaaaaaaaa");
    ask_row_delete(&mut app, key, &["s_aaaaaaaaaaaaaaaa", "s_bbbbbbbbbbbbbbbb"]);
    drawn(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, now) else {
        panic!("Enter deletes");
    };
    let command = sents[0].id.0.clone();
    answered(&mut app, &command);
    assert_eq!(focused_session(&app).as_deref(), Some("s_cccccccccccccccc"));
}

#[test]
fn live_rows_from_the_tenth_on_show_a_bare_number() {
    let mut app = home_with(80, 48, launch());
    linked(&mut app);
    for n in 0..11 {
        app.on_line(live(
            &format!("s_{n:016}"),
            &format!("task{n}"),
            "/w",
            "-w",
            json!({"state": "idle"}),
        ));
    }
    let drawn = crate::app::testkit::rendered_rows(&app);
    let row = |name: &str| {
        drawn
            .iter()
            .find(|row| row.contains(&format!("✓ {name} ")))
            .unwrap_or_else(|| panic!("{name}: {drawn:?}"))
            .trim_start()
            .to_owned()
    };
    assert!(row("task8").starts_with("⌥9 "), "{}", row("task8"));
    assert!(row("task9").starts_with("10 "), "{}", row("task9"));
    assert!(row("task10").starts_with("11 "), "{}", row("task10"));
}

#[test]
fn a_refused_removal_leaves_the_other_one_handing_the_selection_on() {
    let mut app = three_exited();
    focus_on(&mut app, "s_aaaaaaaaaaaaaaaa");
    let first = press_archive(&mut app);
    focus_on(&mut app, "s_bbbbbbbbbbbbbbbb");
    let second = press_archive(&mut app);
    app.on_line(refused(&first, "the hub is busy"));
    drawn(&mut app);
    answered(&mut app, &second);
    assert_eq!(focused_session(&app).as_deref(), Some("s_cccccccccccccccc"));
}

/// Presses Backspace on `first`, then on `second`; returns both ids.
fn archive_two(app: &mut App, first: &str, second: &str) -> (String, String) {
    focus_on(app, first);
    let one = press_archive(app);
    focus_on(app, second);
    let two = press_archive(app);
    (one, two)
}

#[test]
fn a_removal_answered_while_a_session_is_open_leaves_home_on_the_input_box() {
    let mut app = three_exited();
    focus_on(&mut app, "s_bbbbbbbbbbbbbbbb");
    let command = press_archive(&mut app);
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    drawn(&mut app);
    answered(&mut app, &command);
    let _ = app.leave();
    drawn(&mut app);
    assert!(app.on_home());
    assert_eq!(app.focused(), None);
}

#[test]
fn a_selected_row_that_leaves_by_another_route_hands_nothing_on() {
    let mut app = three_exited();
    focus_on(&mut app, "s_aaaaaaaaaaaaaaaa");
    press_archive(&mut app);
    focus_on(&mut app, "s_bbbbbbbbbbbbbbbb");
    app.on_line(forgot("session_archived", "s_bbbbbbbbbbbbbbbb", "-w"));
    drawn(&mut app);
    assert_eq!(app.focused(), None);
}

#[test]
fn archiving_the_third_of_four_rows_selects_the_fourth() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    answer_recent(
        &mut app,
        &recent,
        &[
            ("s_aaaaaaaaaaaaaaaa", "one"),
            ("s_bbbbbbbbbbbbbbbb", "two"),
            ("s_cccccccccccccccc", "three"),
            ("s_dddddddddddddddd", "four"),
        ],
    );
    drawn(&mut app);
    focus_on(&mut app, "s_cccccccccccccccc");
    let command = press_archive(&mut app);
    answered(&mut app, &command);
    assert_eq!(focused_session(&app).as_deref(), Some("s_dddddddddddddddd"));
}

#[test]
fn a_refused_archive_is_forgotten_while_another_still_waits() {
    let mut app = three_exited();
    let (first, _) = archive_two(&mut app, "s_aaaaaaaaaaaaaaaa", "s_bbbbbbbbbbbbbbbb");
    app.on_line(refused(&first, "the hub is busy"));
    focus_on(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.on_line(forgot("session_archived", "s_aaaaaaaaaaaaaaaa", "-w"));
    drawn(&mut app);
    assert_eq!(app.focused(), None);
}
