//! Tests for the keyboard: the context on screen, actions, and the
//! person's bindings reaching every handler.

use contract::ErrorCode;
use contract::{HubEventKind, events::EventKind};
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::rc::Rc;

use serde_json::{Value, json};

use super::super::commands::commands_testkit::{
    attached as hub_attached, connected, enter, key, turn_starts, type_any,
};
use super::super::items::testkit as item_kit;
use super::super::{App, Effect, Surface};
use crate::app::testkit::{SESSION, attached, hello, home_with, live, now};
use crate::ext::{
    Decision, HandlerResult, Input as RendererInput, RawSpan, Renderer, SessionCtx, SessionVersion,
};
use crate::home::{Launch, Spot};
use crate::keys::{Edit, Key, Mouse, MouseKind};
use crate::keyset::Context;
use crate::link::Line;
use crate::stroke::{Code, Mods, Stroke};

/// The launch description: `/w`, outside git, default shares.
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
        test_value.model = None;
        test_value.thinking = None;
        test_value.logo_glyph = "⌇".to_owned();
        test_value.keys = crate::KeysSetup::default();
        test_value.rail_share = 15.0;
        test_value.panel_share = 21.0;
        test_value.panel_cards = Vec::new();
        test_value
    }
}

/// An app with home state, attached, at `width` by `height`.
fn homed(width: u16, height: u16) -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home(launch());
    app.attach(contract::SessionId(SESSION.to_owned()));
    app.set_size(width, height);
    app
}

/// One session envelope.
fn envelope(kind: &str, payload: Value, action: Option<&str>) -> Line {
    Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::from_name(kind),
            contract::SessionId(SESSION.to_owned()),
            0,
            None,
            action.map(|id| contract::ActionId(id.to_owned())),
            None,
            payload.as_object().cloned().unwrap_or_default(),
        )
    })
}

/// An app with one turn of `count` read groups, closed.
fn groups(count: usize, width: u16, height: u16) -> App {
    let mut app = attached(width, height);
    let input = json!({"input": [{"type": "message", "source": "driver",
        "content": [{"type": "text", "text": "go"}]}]});
    app.on_line(envelope("turn_started", input, None));
    for i in 1..=count {
        app.on_line(envelope(
            "tool_call_requested",
            json!({"name": "read", "arguments": {"path": format!("src/{i}.rs")}}),
            Some(format!("a_{i}").as_str()),
        ));
        app.on_line(envelope(
            "tool_call_completed",
            json!({"status": "completed",
                "content": [{"type": "text", "text": "ok"}]}),
            Some(format!("a_{i}").as_str()),
        ));
        app.on_line(envelope(
            "assistant_message_delta",
            json!({"text": format!("reply {i}")}),
            Some(format!("m_{i}").as_str()),
        ));
        app.on_line(envelope(
            "text_completed",
            json!({"text": format!("reply {i}")}),
            Some(format!("m_{i}").as_str()),
        ));
    }
    app.on_line(envelope(
        "turn_completed",
        json!({"outcome": "completed"}),
        None,
    ));
    app
}

/// Renders `app` and takes the frame's click targets.
fn frame(app: &mut App) {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    let area = Rect::new(0, 0, app.screen.width(), app.screen.height());
    let mut buf = Buffer::empty(area);
    let targets = crate::view::render(app, area, &mut buf, None);
    app.drawn(&targets);
}

/// The screen as text at the app's size.
fn screen(app: &App) -> String {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    let area = Rect::new(0, 0, app.screen.width(), app.screen.height());
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    crate::view::text(&buf)
}

/// Presses the stroke `name` names.
fn press(app: &mut App, name: &str) -> Effect {
    let stroke = Stroke::parse(name).unwrap_or_else(|err| panic!("{name}: {err}"));
    app.on_press(stroke, now())
}

/// Loads `entries` as the app's `keys`.
fn keyed(app: &mut App, entries: &[(&str, Value)]) {
    let mut user = serde_json::Map::new();
    for (id, value) in entries {
        user.insert((*id).to_owned(), value.clone());
    }
    app.set_keys(crate::KeysSetup { user });
}

/// Types `text` into the app, one character per key.
fn type_text(app: &mut App, text: &str) {
    for ch in text.chars() {
        assert_eq!(app.on_key(Key::Char(ch), now()), Effect::None);
    }
}

/// An approval request, which opens the approval panel.
fn approval() -> Line {
    envelope(
        "permission_requested",
        json!({"request_id": "r_1", "effects": ["executes"], "reversible": true,
            "step": "standing_ask",
            "standing_rule": {"scope": "global", "prefix": "npm"}}),
        Some("a_1"),
    )
}

/// An offer of one MCP server, which opens the repository offer's view.
fn offer() -> Line {
    envelope(
        "repository_code_offered",
        json!({"request_id": "r_1", "items": [
            {"kind": "mcp_server", "name": "a", "hash": "h",
             "required": false, "summary": "MCP server: a"},
        ]}),
        None,
    )
}

/// The steering queue with one row.
fn steering_queue() -> Line {
    envelope(
        "steering_queue",
        json!({"messages": [{
            "content": [{"type": "text", "text": "steer me"}],
            "source": "driver",
            "command_id": "c_1",
        }]}),
        None,
    )
}

/// Links a home app: the feed and recent ids.
fn linked(app: &mut App) -> (String, String) {
    let lines: Vec<Value> = app
        .on_line(hello())
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}")))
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

/// Opens the Home-row delete question by answering its cascading preview.
fn ask_delete(app: &mut App, session: &str) {
    let Effect::SendTracked(sents) = app.on_edit(Edit::Delete) else {
        panic!("Delete sends the cascade preview");
    };
    assert_eq!(sents.len(), 1);
    let line: Value = serde_json::from_str(&sents[0].line)
        .unwrap_or_else(|err| panic!("{}: {err}", sents[0].line));
    assert_eq!(line["command"], "delete");
    assert_eq!(
        line["args"],
        json!({"session": session, "cascade": true, "dry_run": true})
    );
    let id = line["id"].as_str().unwrap_or_else(|| panic!("preview id"));
    assert!(
        app.on_line(accepted(id, json!({"sessions": [session], "held": []})))
            .is_empty()
    );
}

/// One exited `recent` row.
fn exited(name: &str) -> Value {
    json!({
        "session_id": SESSION,
        "ts": 0,
        "project": "-w",
        "workspace": "/w",
        "name": name,
        "how": "exited",
    })
}

/// Home with one exited row, its delete question open.
fn delete_question() -> App {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    app.on_line(accepted(&recent, json!({"sessions": [exited("old work")]})));
    let key = app
        .home_screen()
        .and_then(|screen| {
            crate::home::home_test_rows(&screen)
                .first()
                .map(|row| row.0)
        })
        .expect("one row");
    app.focus = Some(crate::mouse::TargetId::Home(Spot::Entry(key)));
    ask_delete(&mut app, SESSION);
    assert_eq!(app.top_surface(), Surface::DeleteQuestion);
    app
}

#[test]
fn the_quit_question_is_an_overlay_on_its_own() {
    let mut app = homed(80, 24);
    app.on_line(live(contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned())));
    app.quit();
    assert!(app.quit_open());
    assert!(app.keymap_top().is_none());
    assert!(app.panel().is_none());
    assert!(!app.offer_open());
    assert!(app.search_panel().is_none());
    assert_eq!(app.top_surface(), Surface::Quit);
    assert_eq!(app.key_context(), Context::Overlay);
}

#[test]
fn the_delete_question_is_an_overlay() {
    let app = delete_question();
    assert_eq!(app.top_surface(), Surface::DeleteQuestion);
    assert_eq!(app.key_context(), Context::Overlay);
}

#[test]
fn the_workspace_picker_is_an_overlay() {
    let mut app = home_with(80, 24, launch());
    assert_eq!(app.home_click(Spot::Workspace), Effect::None);
    assert_eq!(app.top_surface(), Surface::WorkspacePicker);
    assert_eq!(app.key_context(), Context::Overlay);
}

#[test]
fn nothing_open_leaves_the_draft_on_top_of_home_and_a_session() {
    assert_eq!(home_with(80, 24, launch()).top_surface(), Surface::Draft);
    assert_eq!(attached(80, 24).top_surface(), Surface::Draft);
}

#[test]
fn the_key_map_is_an_overlay() {
    let mut app = homed(80, 24);
    assert_eq!(app.on_key(Key::F1, now()), Effect::None);
    assert!(app.keymap_top().is_some());
    assert_eq!(app.key_context(), Context::Overlay);
}

#[test]
fn the_approval_panel_is_an_overlay() {
    let mut app = homed(80, 24);
    app.on_line(approval());
    assert!(app.panel().is_some());
    assert!(!app.offer_open());
    assert!(app.find_bar().is_none());
    assert_eq!(app.key_context(), Context::Overlay);
}

#[test]
fn the_offer_is_an_overlay() {
    let mut app = homed(80, 24);
    app.on_line(offer());
    assert!(app.offer_open());
    assert!(app.panel().is_none());
    assert_eq!(app.key_context(), Context::Overlay);
}

#[test]
fn the_ctrl_r_panel_is_an_overlay_with_the_find_bar_open() {
    let mut app = homed(80, 24);
    assert_eq!(app.on_key(Key::CtrlR, now()), Effect::None);
    assert_eq!(app.on_key(Key::CtrlF, now()), Effect::None);
    assert!(app.search_panel().is_some());
    assert!(app.find_bar().is_some());
    assert_eq!(app.key_context(), Context::Overlay);
}

#[test]
fn the_slash_panel_is_an_overlay() {
    let mut app = homed(80, 24);
    type_text(&mut app, "/");
    assert!(app.completions().is_some());
    assert!(app.search_panel().is_none());
    assert_eq!(app.key_context(), Context::Overlay);
}

#[test]
fn the_open_search_bar_is_search() {
    let mut app = homed(80, 24);
    assert_eq!(app.on_key(Key::CtrlF, now()), Effect::None);
    assert!(app.find_bar().is_some());
    assert_eq!(app.key_context(), Context::Search);
}

#[test]
fn the_results_view_is_search() {
    let mut app = homed(80, 24);
    assert_eq!(app.on_key(Key::CtrlF, now()), Effect::None);
    assert_eq!(app.on_key(Key::CtrlF, now()), Effect::None);
    assert!(app.find_results().is_some());
    assert_eq!(app.key_context(), Context::Search);
}

#[test]
fn the_search_bar_wins_over_focus() {
    let mut app = groups(1, 80, 24);
    assert_eq!(app.on_key(Key::CtrlF, now()), Effect::None);
    frame(&mut app);
    // No key reaches focus while the bar is open, so the selection is
    // made directly: what the context prioritises is under test.
    app.navigate();
    assert!(app.focused().is_some());
    assert!(app.find_bar().is_some());
    assert_eq!(app.key_context(), Context::Search);
}

#[test]
fn focus_in_the_conversation_is_conversation() {
    let mut app = groups(1, 80, 24);
    frame(&mut app);
    assert_eq!(app.on_key(Key::BackTab, now()), Effect::None);
    assert!(app.focused().is_some());
    assert_eq!(app.key_context(), Context::Conversation);
}

#[test]
fn a_steering_selection_is_steering() {
    let mut app = homed(80, 24);
    app.on_line(steering_queue());
    app.select_steering(0);
    assert!(app.focused().is_none());
    assert!(app.completions().is_none());
    assert_eq!(app.key_context(), Context::Steering);
}

#[test]
fn the_plain_input_box_is_input() {
    assert_eq!(homed(80, 24).key_context(), Context::Input);
    assert_eq!(home_with(80, 24, launch()).key_context(), Context::Input);
}

#[test]
fn alt_0_goes_home() {
    let mut app = homed(80, 24);
    type_text(&mut app, "hi");
    assert_eq!(press(&mut app, "alt+0"), Effect::None);
    assert!(app.session().is_none());
    assert_eq!(app.draft(), "");
}

#[test]
fn alt_0_goes_home_on_the_on_screen_sessions_row() {
    let mut app = homed(80, 24);
    app.on_line(live(contract::SessionId(SESSION.to_owned())));
    app.on_line(live(contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned())));
    type_text(&mut app, "hi");
    assert_eq!(press(&mut app, "alt+0"), Effect::None);
    assert!(app.session().is_none());
    frame(&mut app);
    let key = app
        .home
        .sessions
        .row(&contract::SessionId(SESSION.to_owned()))
        .map(|row| row.key)
        .expect("SESSION row");
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(key)))
    );
}

/// A `session_left` hub line for `session`, exited.
fn left(session: &str) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::SessionLeft,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({"session_id": session, "how": "exited"})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    })
}

/// Home left from [`SESSION`] with its live row fed: the back key is
/// live for it.
fn backed() -> App {
    let mut app = homed(80, 24);
    app.on_line(hello());
    app.on_line(live(contract::SessionId(SESSION.to_owned())));
    assert_eq!(press(&mut app, "alt+0"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
    app
}

/// The sent lines parsed.
fn parsed(lines: &[String]) -> Vec<Value> {
    lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{err}")))
        .collect()
}

/// The session `press` attached, from an `Effect::Send` of `lines`.
fn attached_session(lines: &[String]) -> String {
    let lines = parsed(lines);
    assert_eq!(lines[0]["command"], "subscribe");
    assert_eq!(lines[0]["session_id"], SESSION);
    lines[0]["session_id"]
        .as_str()
        .unwrap_or_else(|| panic!("session"))
        .to_owned()
}

#[test]
fn back_right_after_home_goes_back_to_the_session() {
    let mut app = backed();
    let Effect::Send(lines) = press(&mut app, "right") else {
        panic!("→ goes back");
    };
    assert_eq!(attached_session(&lines), SESSION);
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
    assert!(!app.on_home());
}

#[test]
fn back_esc_after_home_goes_back_to_the_session() {
    let mut app = backed();
    let Effect::Send(lines) = press(&mut app, "esc") else {
        panic!("Esc goes back");
    };
    assert_eq!(attached_session(&lines), SESSION);
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
    assert!(!app.on_home());
}

#[test]
fn back_esc_with_the_row_focused_goes_back() {
    let mut app = backed();
    frame(&mut app);
    assert!(matches!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(_)))
    ));
    let Effect::Send(lines) = press(&mut app, "esc") else {
        panic!("Esc goes back");
    };
    assert_eq!(attached_session(&lines), SESSION);
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
}

#[test]
fn back_right_with_the_row_focused_goes_back() {
    let mut app = backed();
    frame(&mut app);
    assert!(matches!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(_)))
    ));
    let Effect::Send(lines) = press(&mut app, "right") else {
        panic!("→ goes back");
    };
    assert_eq!(attached_session(&lines), SESSION);
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
}

#[test]
fn back_esc_with_a_chip_focused_goes_back() {
    let mut app = backed();
    frame(&mut app);
    app.focus = None;
    assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    assert!(matches!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(
            Spot::Workspace | Spot::Worktree | Spot::Model | Spot::Thinking | Spot::Reviewer
        ))
    ));
    let Effect::Send(lines) = press(&mut app, "esc") else {
        panic!("Esc goes back");
    };
    assert_eq!(attached_session(&lines), SESSION);
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
}

#[test]
fn right_with_a_chip_focused_moves_between_chips() {
    let mut app = backed();
    frame(&mut app);
    app.focus = None;
    assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    let first = app.focused().expect("a chip focused");
    assert_eq!(press(&mut app, "right"), Effect::None);
    let moved = app.focused().expect("still focused");
    assert_ne!(moved, first);
    assert!(app.session().is_none());
    assert!(app.on_home());
}

#[test]
fn text_typed_keeps_right_and_esc_from_going_back() {
    let mut app = backed();
    type_text(&mut app, "x");
    assert_eq!(press(&mut app, "right"), Effect::None);
    assert_eq!(app.draft(), "x");
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert_eq!(press(&mut app, "esc"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
}

#[test]
fn open_completions_keep_right_and_esc_from_going_back() {
    let mut app = backed();
    type_text(&mut app, "/");
    assert!(app.completions().is_some());
    assert_eq!(press(&mut app, "right"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert_eq!(press(&mut app, "esc"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
}

#[test]
fn an_open_key_map_keeps_right_and_esc_from_going_back() {
    let mut app = backed();
    assert_eq!(app.on_key(Key::F1, now()), Effect::None);
    assert!(app.keymap_top().is_some());
    assert_eq!(press(&mut app, "right"), Effect::None);
    assert!(app.session().is_none());
    assert_eq!(press(&mut app, "esc"), Effect::None);
    assert!(app.session().is_none());
}

#[test]
fn an_open_workspace_picker_keeps_right_and_esc_from_going_back() {
    let mut app = backed();
    app.home_click(Spot::Workspace);
    assert_eq!(app.top_surface(), Surface::WorkspacePicker);
    assert_eq!(press(&mut app, "right"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert_eq!(press(&mut app, "esc"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
}

#[test]
fn an_open_delete_question_keeps_right_and_esc_from_going_back() {
    let mut app = homed(80, 24);
    let (_, recent) = linked(&mut app);
    app.on_line(live(contract::SessionId(SESSION.to_owned())));
    app.on_line(accepted(
        &recent,
        json!({"sessions": [{
            "session_id": "s_bbbbbbbbbbbbbbbb",
            "ts": 0,
            "project": "-w",
            "workspace": "/w",
            "name": "old work",
            "how": "exited",
        }]}),
    ));
    assert_eq!(press(&mut app, "alt+0"), Effect::None);
    assert!(app.on_home());
    let key = app
        .home_screen()
        .and_then(|screen| {
            crate::home::home_test_rows(&screen)
                .into_iter()
                .find(|(_, text)| text.contains("old work"))
                .map(|row| row.0)
        })
        .expect("the exited row");
    app.focus = Some(crate::mouse::TargetId::Home(Spot::Entry(key)));
    ask_delete(&mut app, "s_bbbbbbbbbbbbbbbb");
    assert_eq!(app.top_surface(), Surface::DeleteQuestion);
    assert_eq!(press(&mut app, "right"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert_eq!(press(&mut app, "esc"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
}

#[test]
fn esc_closes_a_notice_without_going_back() {
    let mut app = backed();
    app.notices
        .push(ErrorCode::ExtensionFailed, "A notice.".to_owned());
    app.open_more_notices();
    assert!(app.notice_overlay().is_some());
    assert_eq!(press(&mut app, "right"), Effect::None);
    assert!(app.notice_overlay().is_some());
    assert!(app.session().is_none());
    assert_eq!(press(&mut app, "esc"), Effect::None);
    assert!(app.notice_overlay().is_none());
    assert!(app.session().is_none());
    assert!(app.on_home());
}

#[test]
fn an_open_workspace_picker_keeps_go_back_empty() {
    let mut app = backed();
    app.home_click(Spot::Workspace);
    assert_eq!(app.top_surface(), Surface::WorkspacePicker);
    assert!(app.completions().is_none());
    assert_eq!(app.draft(), "");
    assert_eq!(app.key_context(), Context::Overlay);
    // The picker takes Esc ahead of the back key, so no press reaches
    // the gate: call it directly. Overlay context with no completions
    // must not go back; `&&` in place of the `||` below would open
    // SESSION here.
    assert!(app.go_back().is_none());
    assert!(app.session().is_none());
    assert!(app.on_home());
}

#[test]
fn a_selected_steering_row_keeps_right_and_esc_from_going_back() {
    let mut app = homed(80, 24);
    app.on_line(live(contract::SessionId(SESSION.to_owned())));
    app.on_line(steering_queue());
    app.select_steering(0);
    assert_eq!(press(&mut app, "alt+0"), Effect::None);
    assert!(app.on_home());
    // The selection returns on home: the rows stayed while leaving.
    app.select_steering(0);
    assert_eq!(app.draft(), "steer me");
    assert_eq!(press(&mut app, "right"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert_eq!(press(&mut app, "esc"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
}

#[test]
fn back_keys_with_an_exited_came_from_do_nothing() {
    let mut app = backed();
    app.on_line(left(SESSION));
    assert_eq!(press(&mut app, "right"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert_eq!(press(&mut app, "esc"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
}

#[test]
fn back_keys_with_no_came_from_row_do_nothing() {
    let mut app = homed(80, 24);
    app.on_line(hello());
    app.on_line(live(contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned())));
    assert_eq!(press(&mut app, "alt+0"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert_eq!(press(&mut app, "right"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert_eq!(press(&mut app, "esc"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
}

#[test]
fn back_keys_with_the_link_down_are_a_no_op() {
    let mut app = backed();
    app.disconnected();
    assert_eq!(press(&mut app, "right"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert_eq!(press(&mut app, "esc"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
}

#[test]
fn back_keys_while_a_start_waits_are_a_no_op() {
    let mut app = backed();
    // With a model on the chip Enter starts instead of opening the
    // picker, as on a launch that names one.
    app.home.launch.model = Some("test/model".to_owned());
    type_text(&mut app, "hi");
    let Effect::SendTracked(_) = app.on_key(Key::Enter, now()) else {
        panic!("Enter starts");
    };
    assert_eq!(press(&mut app, "right"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert_eq!(press(&mut app, "esc"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
}

#[test]
fn a_rebound_back_key_answers_its_new_key() {
    let mut app = backed();
    keyed(&mut app, &[("close_or_interrupt", json!("f5"))]);
    let Effect::Send(lines) = press(&mut app, "f5") else {
        panic!("F5 goes back");
    };
    assert_eq!(attached_session(&lines), SESSION);
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
    let mut app = backed();
    keyed(&mut app, &[("close_or_interrupt", json!("f5"))]);
    assert_eq!(press(&mut app, "esc"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
}

#[test]
fn an_unbound_back_key_still_answers_right() {
    let mut app = backed();
    keyed(&mut app, &[("close_or_interrupt", json!([]))]);
    let Effect::Send(lines) = press(&mut app, "right") else {
        panic!("→ goes back");
    };
    assert_eq!(attached_session(&lines), SESSION);
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
}

#[test]
fn ctrl_n_then_right_returns_to_the_session() {
    let mut app = homed(80, 24);
    app.on_line(hello());
    app.on_line(live(contract::SessionId(SESSION.to_owned())));
    app.on_line(steering_queue());
    app.select_steering(0);
    assert_eq!(press(&mut app, "ctrl+n"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
    let Effect::Send(lines) = press(&mut app, "right") else {
        panic!("→ goes back");
    };
    assert_eq!(attached_session(&lines), SESSION);
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
}

#[test]
fn ctrl_n_then_esc_returns_to_the_session() {
    let mut app = homed(80, 24);
    app.on_line(hello());
    app.on_line(live(contract::SessionId(SESSION.to_owned())));
    app.on_line(steering_queue());
    app.select_steering(0);
    assert_eq!(press(&mut app, "ctrl+n"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.on_home());
    let Effect::Send(lines) = press(&mut app, "esc") else {
        panic!("Esc goes back");
    };
    assert_eq!(attached_session(&lines), SESSION);
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
}

#[test]
fn ctrl_n_from_a_focused_item_then_right_returns_to_the_session() {
    let mut app = groups(1, 80, 24);
    app.set_home(launch());
    app.on_line(hello());
    app.on_line(live(contract::SessionId(SESSION.to_owned())));
    frame(&mut app);
    assert_eq!(app.on_key(Key::BackTab, now()), Effect::None);
    assert!(app.focused().is_some());
    assert_eq!(press(&mut app, "ctrl+n"), Effect::None);
    assert!(app.session().is_none());
    let Effect::Send(lines) = press(&mut app, "right") else {
        panic!("→ goes back");
    };
    assert_eq!(attached_session(&lines), SESSION);
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
}

#[test]
fn an_unknown_action_does_nothing() {
    let mut app = homed(80, 24);
    assert_eq!(app.on_action("no_such_action"), Effect::None);
    assert!(app.session().is_some());
}

#[test]
fn ctrl_n_goes_home_with_an_empty_draft_as_slash_new() {
    let mut app = homed(80, 24);
    type_text(&mut app, "hi");
    assert_eq!(press(&mut app, "ctrl+n"), Effect::None);
    assert!(app.session().is_none());
    assert_eq!(app.draft(), "");
    let mut slash = homed(80, 24);
    type_text(&mut slash, "/new");
    slash.on_key(Key::Enter, now());
    assert!(slash.session().is_none());
    assert_eq!(slash.draft(), "");
}

#[test]
fn an_action_settles_once_from_the_press_entry() {
    let mut app = homed(80, 24);
    // A key settles the attached layout first, so the action below has
    // a stale layout to clear.
    type_text(&mut app, "x");
    assert!(app.chrome().layout().is_some());
    assert_eq!(press(&mut app, "ctrl+n"), Effect::None);
    assert!(app.session().is_none());
    assert_eq!(app.draft(), "");
    // The entry settles the action's `leave`: the layout is home's,
    // not the attached conversation's.
    assert_eq!(app.chrome().layout(), None);
}

#[test]
fn ctrl_n_from_a_focused_item_lands_on_the_entry_bar() {
    let mut app = groups(1, 80, 24);
    app.set_home(launch());
    type_text(&mut app, "hi");
    frame(&mut app);
    assert_eq!(app.on_key(Key::BackTab, now()), Effect::None);
    assert!(app.focused().is_some());
    assert_eq!(press(&mut app, "ctrl+n"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.focused().is_none());
    assert_eq!(app.draft(), "");
}

#[test]
fn ctrl_n_from_a_steering_row_lands_on_the_entry_bar() {
    let mut app = homed(80, 24);
    app.on_line(steering_queue());
    app.select_steering(0);
    assert_eq!(app.draft(), "steer me");
    assert_eq!(press(&mut app, "ctrl+n"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.focused().is_none());
    assert_eq!(app.draft(), "");
}

#[test]
fn ctrl_n_with_the_rail_focused_leaves_nothing_focused() {
    let mut app = homed(80, 24);
    app.on_line(live(contract::SessionId(SESSION.to_owned())));
    let key = app
        .home
        .sessions
        .row(&contract::SessionId(SESSION.to_owned()))
        .map(|row| row.key)
        .expect("SESSION row");
    app.set_rail_focus(crate::app::rail::Spot::Card(key));
    assert_eq!(press(&mut app, "ctrl+n"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.rail_state().focused().is_none());
    assert!(app.focused().is_none());
    assert_eq!(app.draft(), "");
}

#[test]
fn ctrl_n_from_the_conversation_leaves_focus_unset() {
    let mut app = groups(1, 80, 24);
    app.set_home(launch());
    frame(&mut app);
    assert_eq!(app.on_key(Key::BackTab, now()), Effect::None);
    assert!(app.focused().is_some());
    assert_eq!(press(&mut app, "ctrl+n"), Effect::None);
    assert!(app.session().is_none());
    assert!(app.focused().is_none());
    assert_eq!(app.draft(), "");
}

#[test]
fn ctrl_n_from_steering_leaves_no_row_selected() {
    let mut app = homed(80, 24);
    app.on_line(steering_queue());
    app.select_steering(0);
    assert_eq!(app.draft(), "steer me");
    assert_eq!(press(&mut app, "ctrl+n"), Effect::None);
    assert!(app.session().is_none());
    assert_eq!(app.draft(), "");
    app.on_line(steering_queue());
    assert_eq!(app.draft(), "");
}

#[test]
fn ctrl_n_under_an_overlay_does_nothing() {
    let mut app = homed(80, 24);
    assert_eq!(app.on_key(Key::F1, now()), Effect::None);
    assert_eq!(press(&mut app, "ctrl+n"), Effect::None);
    assert!(app.session().is_some());
    assert!(app.keymap_top().is_some());
}

#[test]
fn a_rebound_new_session_answers_its_new_key() {
    let mut app = homed(80, 24);
    keyed(&mut app, &[("new_session", json!("ctrl+t"))]);
    assert_eq!(press(&mut app, "ctrl+n"), Effect::None);
    assert!(app.session().is_some());
    assert_eq!(press(&mut app, "ctrl+t"), Effect::None);
    assert!(app.session().is_none());
    assert_eq!(app.draft(), "");
}

#[test]
fn enter_sends_nothing_once_send_moves_while_ctrl_s_sends() {
    let mut app = homed(80, 24);
    app.on_line(hello());
    keyed(&mut app, &[("send", json!("ctrl+s"))]);
    type_text(&mut app, "hi");
    assert_eq!(press(&mut app, "enter"), Effect::None);
    assert_eq!(app.draft(), "hi");
    assert!(matches!(press(&mut app, "ctrl+s"), Effect::Send(_)));
}

#[test]
fn enter_on_a_focused_item_still_opens_it() {
    let mut app = groups(1, 80, 24);
    keyed(&mut app, &[("send", json!("ctrl+s"))]);
    frame(&mut app);
    assert_eq!(app.on_key(Key::BackTab, now()), Effect::None);
    let before = screen(&app);
    assert_eq!(press(&mut app, "enter"), Effect::None);
    assert_ne!(screen(&app), before);
}

#[test]
fn enter_on_the_delete_question_still_deletes() {
    let mut app = delete_question();
    keyed(&mut app, &[("send", json!("ctrl+s"))]);
    assert_eq!(app.top_surface(), Surface::DeleteQuestion);
    assert!(matches!(press(&mut app, "enter"), Effect::SendTracked(_)));
}

#[test]
fn enter_in_the_slash_panel_still_runs_the_command() {
    let mut app = homed(80, 24);
    keyed(&mut app, &[("send", json!("ctrl+s"))]);
    type_text(&mut app, "/new");
    assert!(app.completions().is_some());
    press(&mut app, "enter");
    assert!(app.session().is_none());
}

#[test]
fn a_rebound_copy_key_copies_in_the_conversation_and_types_in_the_box() {
    let mut app = groups(1, 80, 24);
    keyed(&mut app, &[("copy_focused", json!("c"))]);
    frame(&mut app);
    assert_eq!(app.on_key(Key::BackTab, now()), Effect::None);
    assert!(matches!(press(&mut app, "c"), Effect::Copy(_)));
    let mut boxed = homed(80, 24);
    keyed(&mut boxed, &[("copy_focused", json!("c"))]);
    assert_eq!(press(&mut boxed, "c"), Effect::None);
    assert_eq!(boxed.draft(), "c");
}

#[test]
fn the_moved_off_y_types_in_the_box_and_does_nothing_focused() {
    let mut app = groups(1, 80, 24);
    keyed(&mut app, &[("copy_focused", json!("c"))]);
    frame(&mut app);
    assert_eq!(app.on_key(Key::BackTab, now()), Effect::None);
    assert_eq!(press(&mut app, "y"), Effect::None);
    assert_eq!(app.draft(), "");
    let mut boxed = homed(80, 24);
    keyed(&mut boxed, &[("copy_focused", json!("c"))]);
    assert_eq!(press(&mut boxed, "y"), Effect::None);
    assert_eq!(boxed.draft(), "y");
}

#[test]
fn unbinding_search_results_leaves_both_aliases_closing_nothing() {
    let mut app = homed(80, 24);
    keyed(&mut app, &[("search_results", json!([]))]);
    assert_eq!(press(&mut app, "ctrl+f"), Effect::None);
    assert!(app.find_bar().is_some());
    assert!(app.find_results().is_none());
    assert_eq!(press(&mut app, "ctrl+f"), Effect::None);
    assert!(app.find_results().is_none());
    assert_eq!(press(&mut app, "super+f"), Effect::None);
    assert!(app.find_results().is_none());
}

#[test]
fn a_rebound_search_results_opens_on_its_key_only() {
    let mut app = homed(80, 24);
    keyed(&mut app, &[("search_results", json!("ctrl+s"))]);
    assert_eq!(press(&mut app, "ctrl+f"), Effect::None);
    assert!(app.find_results().is_none());
    assert_eq!(press(&mut app, "ctrl+s"), Effect::None);
    assert!(app.find_results().is_some());
    assert_eq!(press(&mut app, "super+f"), Effect::None);
    assert!(app.find_results().is_some());
    assert_eq!(press(&mut app, "ctrl+f"), Effect::None);
    assert!(app.find_results().is_some());
}

#[test]
fn unbinding_search_leaves_both_aliases_shut() {
    let mut app = homed(80, 24);
    keyed(&mut app, &[("search", json!([]))]);
    assert_eq!(press(&mut app, "ctrl+f"), Effect::None);
    assert_eq!(press(&mut app, "super+f"), Effect::None);
    assert!(app.find_bar().is_none());
}

#[test]
fn an_unbound_drop_key_drops_nothing() {
    let mut app = groups(1, 80, 24);
    app.set_home(launch());
    app.on_line(hello());
    keyed(&mut app, &[("drop_steering", json!([]))]);
    app.on_line(steering_queue());
    frame(&mut app);
    assert_eq!(app.on_key(Key::BackTab, now()), Effect::None);
    assert!(app.focused().is_some());
    assert_eq!(press(&mut app, "alt+x"), Effect::None);
    assert_eq!(app.steering().len(), 1);
}

#[test]
fn a_rebound_drop_key_drops() {
    let mut app = groups(1, 80, 24);
    app.set_home(launch());
    app.on_line(hello());
    keyed(&mut app, &[("drop_steering", json!("ctrl+d"))]);
    app.on_line(steering_queue());
    frame(&mut app);
    assert_eq!(app.on_key(Key::BackTab, now()), Effect::None);
    assert!(app.focused().is_some());
    let effect = press(&mut app, "ctrl+d");
    assert!(matches!(effect, Effect::Send(_)), "{effect:?}");
}

#[test]
fn an_unbound_select_key_selects_nothing() {
    let mut app = homed(80, 24);
    keyed(&mut app, &[("select_steering", json!([]))]);
    app.on_line(steering_queue());
    assert_eq!(press(&mut app, "alt+up"), Effect::None);
    assert_eq!(app.draft(), "");
    let mut bound = homed(80, 24);
    bound.on_line(steering_queue());
    assert_eq!(bound.on_key(Key::AltUp, now()), Effect::None);
    assert_eq!(bound.draft(), "steer me");
}

#[test]
fn an_unbound_navigate_key_leaves_focus_in_the_box() {
    let mut app = groups(1, 80, 24);
    keyed(&mut app, &[("navigate", json!([]))]);
    frame(&mut app);
    assert_eq!(press(&mut app, "shift+tab"), Effect::None);
    assert!(app.focused().is_none());
    let mut bound = groups(1, 80, 24);
    frame(&mut bound);
    assert_eq!(bound.on_key(Key::BackTab, now()), Effect::None);
    assert!(bound.focused().is_some());
}

#[test]
fn rebound_search_steps_move_through_the_matches() {
    let mut app = attached(80, 24);
    keyed(&mut app, &[("search_next_prev", json!(["n", "p"]))]);
    app.on_line(envelope(
        "turn_started",
        json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": "go"}]}]}),
        None,
    ));
    app.on_line(envelope(
        "text_completed",
        json!({"text": "aa aa"}),
        Some("a_m"),
    ));
    app.on_line(envelope(
        "turn_completed",
        json!({"outcome": "completed"}),
        None,
    ));
    assert_eq!(press(&mut app, "ctrl+f"), Effect::None);
    assert!(app.find_bar().is_some());
    let mut generation = 0;
    for ch in "aa".chars() {
        let stroke = Stroke {
            code: Code::Char(ch),
            mods: Mods::NONE,
        };
        let Effect::FindPause {
            generation: next, ..
        } = app.on_press(stroke, now())
        else {
            panic!("typing {ch} started no pause");
        };
        generation = next;
    }
    app.find_due(generation);
    assert_eq!(app.find.current_index(), Some(0));
    assert_eq!(press(&mut app, "n"), Effect::None);
    assert_eq!(app.find.current_index(), Some(1));
    assert_eq!(press(&mut app, "p"), Effect::None);
    assert_eq!(app.find.current_index(), Some(0));
}

#[test]
fn rebound_search_steps_type_into_the_approval_feedback() {
    let mut app = homed(80, 24);
    keyed(&mut app, &[("search_next_prev", json!(["n", "p"]))]);
    app.on_line(approval());
    assert!(app.panel().is_some());
    assert_eq!(press(&mut app, "n"), Effect::None);
    let panel = app.panel().expect("the panel stays open");
    assert!(panel.lines.iter().any(|line| line.contains("Deny  n")));
}

#[test]
fn set_keys_with_a_clashing_entry_shows_the_notice() {
    let mut app = homed(80, 24);
    keyed(&mut app, &[("search", json!("ctrl+o"))]);
    assert_eq!(
        app.notice(),
        Some(
            "keys.search: Ctrl+O is also Open or close the ledgers (toggle_ledgers); search keeps its default."
        )
    );
}

#[test]
fn the_key_map_shows_the_person_lines_and_pages_them() {
    let mut app = homed(80, 24);
    keyed(&mut app, &[("send", json!(["ctrl+s", "alt+s"]))]);
    assert_eq!(app.on_key(Key::F1, now()), Effect::None);
    assert!(screen(&app).contains("Ctrl+S, ⌥S"));
    for _ in 0..80 {
        assert_eq!(app.on_key(Key::PageDown, now()), Effect::None);
    }
    // Paged past the end, the last binding is focused and drawn.
    let map = app.keymap().expect("open");
    let total = map.visible(app.keys()).len();
    assert_eq!(map.focus(), total - 1);
    assert!(
        screen(&app).contains("Open the key map"),
        "{}",
        screen(&app)
    );
}

#[test]
fn the_key_map_over_the_model_picker_is_the_overlay_context() {
    let mut app = home_with(80, 24, launch());
    assert_eq!(app.on_key(Key::CtrlL, now()), Effect::None);
    assert!(app.model_picker_open());
    assert_eq!(app.key_context(), Context::Picker);
    // The key map opens above the picker: Esc closes whatever is on top.
    assert_eq!(app.on_key(Key::F1, now()), Effect::None);
    assert!(app.keymap_top().is_some());
    assert_eq!(app.key_context(), Context::Overlay);
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(app.keymap_top().is_none());
    assert!(app.model_picker_open());
    assert_eq!(app.key_context(), Context::Picker);
}

#[test]
fn slash_question_mark_slash_help_and_f1_open_the_key_map() {
    for open in ["/?", "/help", "F1"] {
        let mut app = connected();
        if open == "F1" {
            assert_eq!(app.on_key(Key::F1, now()), Effect::None);
        } else {
            assert_eq!(enter(&mut app, open), Effect::None, "{open}");
        }
        assert_eq!(app.keymap_top(), Some(0), "{open}");
        assert_eq!(app.draft(), "", "{open}");
        assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
        assert_eq!(app.keymap_top(), None, "{open}");
    }
}

#[test]
fn the_key_map_scrolls_by_binding_and_searches() {
    let mut app = hub_attached();
    app.set_size(80, 24);
    turn_starts(&mut app);
    app.on_key(Key::F1, now());
    // The focus moves by binding; the scroll follows whole bindings.
    assert_eq!(app.keymap_top(), Some(0));
    app.on_key(Key::Up, now());
    let total_bindings = app.keymap().expect("open").visible(app.keys()).len();
    assert_eq!(app.keymap().expect("open").focus(), total_bindings - 1);
    app.on_key(Key::Down, now());
    assert_eq!(app.keymap_top(), Some(0));
    // A page moves by the bindings that fit less one: the smaller
    // overlay fits one binding from the second, so the focus settles
    // one row further down.
    app.on_key(Key::PageDown, now());
    let map = app.keymap().expect("open");
    assert_eq!((map.focus(), map.top()), (1, 0));
    app.on_key(Key::PageUp, now());
    let map = app.keymap().expect("open");
    assert_eq!((map.focus(), map.top()), (0, 0));
    app.on_key(Key::PageUp, now());
    assert_eq!(app.keymap_top(), Some(0));
    // Down past the end wraps to the first binding.
    for _ in 0..80 {
        app.on_key(Key::Down, now());
    }
    let map = app.keymap().expect("open");
    let total = map.visible(app.keys()).len();
    assert_eq!(map.focus(), 80 % total);
    let top = app.keymap_top();
    app.on_key(Key::Down, now());
    // Wrapped tabs reserve more rows for the key map chrome, so this
    // small body need not scroll at this binding boundary
    // (`docs/tui.md`, "Bindings": "the row wraps onto further rows").
    assert_eq!(app.keymap_top(), top);
    // Typing narrows the rows to the query; the draft keeps nothing.
    app.on_key(Key::Esc, now());
    app.on_key(Key::F1, now());
    app.on_key(Key::Char('x'), now());
    let map = app.keymap().expect("open");
    assert_eq!(map.query(), "x");
    assert!(map.visible(app.keys()).len() < total);
    assert_eq!(app.draft(), "");
    app.on_key(Key::Backspace, now());
    assert_eq!(app.keymap().expect("open").query(), "");
    // Enter, Tab, End and F1 do nothing behind the map.
    for key in [Key::Enter, Key::Tab, Key::End, Key::F1] {
        assert_eq!(app.on_key(key, now()), Effect::None);
    }
    assert_eq!(app.draft(), "");
    assert!(app.keymap_top().is_some());
    // Ctrl+C still arms the quit past the map.
    app.on_key(Key::CtrlC, now());
    assert!(app.hint());
    assert!(app.keymap_top().is_some());
}

#[test]
fn editing_keys_do_nothing_while_the_key_map_is_open() {
    let mut app = connected();
    type_any(&mut app, "ab");
    assert_eq!(app.on_key(Key::F1, now()), Effect::None);
    assert!(app.keymap_top().is_some());
    assert_eq!(app.on_edit(Edit::Paste("x".to_owned())), Effect::None);
    assert_eq!(app.on_edit(Edit::Left), Effect::None);
    app.on_key(Key::Esc, now());
    key(&mut app, '!');
    assert_eq!(app.draft(), "ab!");
}
/// The open import report is an overlay: strokes resolve through the
/// overlay context while it is open, so nothing types into the draft,
/// the chip row or the conversation behind it.
#[test]
fn the_open_report_is_an_overlay() {
    let mut app = homed(80, 24);
    assert_eq!(app.key_context(), Context::Input);
    app.open_import_report(None, contract::events::ImportedNames::default(), Vec::new());
    assert!(app.import_report_open());
    assert_eq!(app.key_context(), Context::Overlay);
}

/// A paste and home-owned arrows change neither the draft nor the
/// report while the report is open: the paste never reaches the draft
/// behind it, and the arrows never reach the chip row or the draft.
/// The draft is byte-identical after.
#[test]
fn paste_and_home_arrows_change_neither_the_draft_nor_the_report() {
    let mut app = home_with(80, 24, launch());
    app.home.launch.model = Some("acme/m1".to_owned());
    type_text(&mut app, "ab");
    frame(&mut app);
    assert_eq!(press(&mut app, "down"), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Workspace))
    );
    app.open_import_report(None, contract::events::ImportedNames::default(), Vec::new());
    assert!(app.import_report_open());
    // A paste behind the report changes neither the draft nor the report.
    assert_eq!(app.on_edit(Edit::Paste("XY".to_owned())), Effect::None);
    // Home-owned arrows through the bindings path change neither either.
    assert_eq!(press(&mut app, "left"), Effect::None);
    assert_eq!(press(&mut app, "right"), Effect::None);
    assert_eq!(app.draft(), "ab");
    let report = app.import_report().expect("the report stays open");
    assert_eq!((report.copied_count(), report.left_count()), (0, 0));
    assert_eq!(report.top(), 0);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Workspace))
    );
    assert!(app.notices().is_empty());
}

#[test]
fn ctrl_u_deletes_the_draft_line_back_to_its_start() {
    let mut app = attached(80, 24);
    type_text(&mut app, "first");
    assert_eq!(app.on_edit(Edit::ShiftEnter), Effect::None);
    type_text(&mut app, "second line");
    assert_eq!(press(&mut app, "ctrl+u"), Effect::None);
    assert_eq!(app.draft(), "first\n");
    // Rebound, the old key types nothing and the new one deletes.
    keyed(&mut app, &[("delete_to_line_start", json!("ctrl+k"))]);
    type_text(&mut app, "again");
    assert_eq!(press(&mut app, "ctrl+u"), Effect::None);
    assert_eq!(app.draft(), "first\nagain");
    assert_eq!(press(&mut app, "ctrl+k"), Effect::None);
    assert_eq!(app.draft(), "first\n");
}

#[test]
fn ctrl_u_deletes_in_a_draft_typed_during_a_turn() {
    let mut app = attached(80, 24);
    turn_starts(&mut app);
    type_text(&mut app, "steer this way");
    assert_eq!(press(&mut app, "ctrl+u"), Effect::None);
    assert_eq!(app.draft(), "");
}

/// End with the input editor focused moves the cursor to the line's
/// end (`docs/tui.md`, "Selection and copy"): the guard keeps every
/// other context on the jump-to-end arm below.
#[test]
fn end_with_the_input_focused_moves_the_cursor_to_the_line_end() {
    let mut app = attached(80, 24);
    type_any(&mut app, "ab");
    assert_eq!(app.on_edit(Edit::Left), Effect::None);
    assert_eq!(app.input().position(), 1);
    assert_eq!(app.on_key(Key::End, now()), Effect::None);
    assert_eq!(app.draft(), "ab");
    assert_eq!(app.input().position(), 2);
}

/// End outside the input, steering and conversation contexts only
/// jumps to the end: the draft cursor stays put (`docs/tui.md`,
/// "Selection and copy").
#[test]
fn end_outside_the_input_contexts_leaves_the_draft_cursor() {
    let mut app = attached(80, 24);
    type_any(&mut app, "ab");
    assert_eq!(app.on_edit(Edit::Left), Effect::None);
    // The open notice overlay holds the keyboard past the input box,
    // and takes no key but Esc: End falls through to the jump-to-end
    // arm below the editor's guard.
    app.notices
        .push(ErrorCode::ExtensionFailed, "A notice.".to_owned());
    app.open_notice(0);
    assert_eq!(app.key_context(), Context::Overlay);
    assert_eq!(app.on_key(Key::End, now()), Effect::None);
    assert_eq!(app.draft(), "ab");
    assert_eq!(app.input().position(), 1);
}

/// A canned whole-screen key renderer: records the canonical keys and
/// person flags its key methods see, answers `run` with its outcome
/// (not-handled when person-bound) and `key_action` with its binding
/// (none when person-bound), queueing one person notice per newly
/// person-bound key the way the adapter does.
#[derive(Debug, Default)]
struct Keyed {
    runs: RefCell<Vec<(String, bool)>>,
    actions: RefCell<Vec<(String, bool)>>,
    run_handled: Cell<bool>,
    action_binding: RefCell<Option<(String, Option<String>)>>,
    noticed: RefCell<BTreeSet<String>>,
    pending: RefCell<Vec<(String, String)>>,
}

impl Keyed {
    /// A canned renderer with no binding: `run` falls through.
    fn canned() -> Rc<Self> {
        Rc::new(Keyed::default())
    }

    /// Whether `key` already got its person notice.
    fn already_noticed(&self, key: &str) -> bool {
        !self.noticed.borrow_mut().insert(key.to_owned())
    }

    /// Queues the adapter's person notice for `key`, once per key.
    fn notice_person(&self, key: &str) {
        if !self.already_noticed(key) {
            self.pending.borrow_mut().push((
                "extension_failed".into(),
                format!("keyed binds {key}, which is bound in keys"),
            ));
        }
    }
}

impl Renderer for Keyed {
    fn name(&self) -> &str {
        "keyed"
    }

    fn fills(&self, _slot: &str) -> bool {
        false
    }

    fn key_action(
        &self,
        _ctx: &SessionCtx,
        key: &str,
        person_bound: bool,
    ) -> Option<(String, Option<String>)> {
        self.actions
            .borrow_mut()
            .push((key.to_owned(), person_bound));
        if person_bound {
            self.notice_person(key);
            return None;
        }
        self.action_binding.borrow().clone()
    }

    fn run_key_result(&self, _ctx: &SessionCtx, key: &str, person_bound: bool) -> HandlerResult {
        self.runs.borrow_mut().push((key.to_owned(), person_bound));
        if person_bound {
            self.notice_person(key);
            return HandlerResult::Handled(false);
        }
        if self.run_handled.get() {
            HandlerResult::Handled(true)
        } else {
            HandlerResult::Handled(false)
        }
    }

    fn take_pending(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *self.pending.borrow_mut())
    }

    fn render(
        &self,
        _ctx: &SessionCtx,
        _slot: &str,
        _input: &RendererInput<'_>,
        _width: u16,
        _builtin: &dyn Fn(&RendererInput<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> Decision {
        Decision::NotForSession {
            extension: String::new(),
            tui_version: String::new(),
            half: SessionVersion::Unseen,
        }
    }
}

/// An attached app with `keyed` installed for whole-screen bindings.
fn keyed_app(keyed: &Rc<Keyed>) -> App {
    let mut app = attached(80, 24);
    app.install_renderer(keyed.clone());
    app
}

/// The stroke `name` names, through the same parse the bindings use.
fn stroke(name: &str) -> Stroke {
    Stroke::parse(name).unwrap_or_else(|err| panic!("{name}: {err}"))
}

#[test]
fn a_handled_run_sees_home_before_the_line_edit() {
    let canned = Keyed::canned();
    canned.run_handled.set(true);
    let mut app = keyed_app(&canned);
    type_text(&mut app, "ab");
    assert_eq!(press(&mut app, "home"), Effect::None);
    // The handler kept the cursor fixed: no built-in line edit ran.
    assert_eq!(app.input().position(), 2);
    // `docs/tui.md`, "Input and focus": an eligible run binding runs before every built-in early path; a handled run settles with nothing built in running.
    assert_eq!(*canned.runs.borrow(), vec![("home".to_owned(), false)]);
}

#[test]
fn an_unhandled_run_falls_through_to_the_home_line_edit() {
    let canned = Keyed::canned();
    let mut app = keyed_app(&canned);
    type_text(&mut app, "ab");
    assert_eq!(press(&mut app, "home"), Effect::None);
    assert_eq!(app.input().position(), 0);
    // `docs/tui.md`, "Input and focus": an eligible run binding runs before every built-in early path; a handled run settles with nothing built in running.
    assert_eq!(*canned.runs.borrow(), vec![("home".to_owned(), false)]);
}

#[test]
fn an_unhandled_run_falls_through_and_drains_its_notice_once() {
    let canned = Keyed::canned();
    let mut app = keyed_app(&canned);
    type_text(&mut app, "ab");
    // Queued after the typing: a settle between strokes drains the
    // adapter's queue through the status row's slot.
    canned
        .pending
        .borrow_mut()
        .push(("extension_failed".into(), "keyed lost home".to_owned()));
    assert_eq!(press(&mut app, "home"), Effect::None);
    assert_eq!(app.input().position(), 0);
    assert_eq!(app.notice(), Some("keyed lost home"));
    assert_eq!(press(&mut app, "home"), Effect::None);
    // `docs/tui.md`, "Input and focus": an unhandled run falls through to the key map; drained notices settle before the fallthrough.
    assert_eq!(app.notices().len(), 1);
}

#[test]
fn a_handled_run_drains_its_notice_to_the_screen() {
    let canned = Keyed::canned();
    canned.run_handled.set(true);
    let mut app = keyed_app(&canned);
    type_text(&mut app, "ab");
    // Queued after the typing: a settle between strokes drains the
    // adapter's queue through the status row's slot.
    canned
        .pending
        .borrow_mut()
        .push(("extension_failed".into(), "keyed handled home".to_owned()));
    // `docs/tui.md`, "Input and focus": a handled `run` settles with nothing built in
    // running; its drained notices reach the screen with the handled stroke.
    assert_eq!(press(&mut app, "home"), Effect::None);
    // The handler kept the cursor fixed: no built-in line edit ran, and the
    // queued notice drained to the screen instead of being dropped.
    assert_eq!(app.input().position(), 2);
    assert_eq!(app.notice(), Some("keyed handled home"));
    // `docs/tui.md`, "Input and focus": drained notices settle with the handled stroke.
    assert_eq!(app.notices().len(), 1);
}

#[test]
fn run_skips_bare_typing_in_the_input_box() {
    let canned = Keyed::canned();
    canned.run_handled.set(true);
    let mut app = keyed_app(&canned);
    assert_eq!(press(&mut app, "a"), Effect::None);
    assert_eq!(press(&mut app, "space"), Effect::None);
    assert_eq!(press(&mut app, "shift+space"), Effect::None);
    assert_eq!(press(&mut app, "A"), Effect::None);
    // No binding saw the typing: bare and shifted characters and both
    // space spellings reach the draft instead.
    assert!(canned.runs.borrow().is_empty());
    assert_eq!(app.draft(), "a A");
    // A modified character still reaches the binding first.
    assert_eq!(press(&mut app, "ctrl+y"), Effect::None);
    // `docs/tui.md`, "Input and focus": an eligible run binding runs before every built-in early path; a handled run settles with nothing built in running.
    assert_eq!(*canned.runs.borrow(), vec![("ctrl+y".to_owned(), false)]);
}

#[test]
fn run_skips_the_overlay_picker_and_search() {
    for open in ["overlay", "picker", "search"] {
        let canned = Keyed::canned();
        canned.run_handled.set(true);
        let mut app = keyed_app(&canned);
        match open {
            "overlay" => {
                app.notices
                    .push(ErrorCode::ExtensionFailed, "A notice.".to_owned());
                app.open_notice(0);
                assert_eq!(app.key_context(), Context::Overlay);
            }
            "picker" => {
                assert_eq!(app.on_key(Key::CtrlL, now()), Effect::None);
                assert!(app.model_picker_open());
                assert_eq!(app.key_context(), Context::Picker);
            }
            _ => {
                assert_eq!(app.on_key(Key::CtrlF, now()), Effect::None);
                assert_eq!(app.on_key(Key::CtrlF, now()), Effect::None);
                assert!(app.find_results().is_some());
                assert_eq!(app.key_context(), Context::Search);
            }
        }
        assert_eq!(press(&mut app, "ctrl+o"), Effect::None);
        assert!(canned.runs.borrow().is_empty(), "{open}");
    }
}

#[test]
fn ordinary_keys_screen_presses_never_reach_a_binding() {
    let canned = Keyed::canned();
    canned.run_handled.set(true);
    let mut app = keyed_app(&canned);
    app.open_keys();
    assert_eq!(press(&mut app, "ctrl+o"), Effect::None);
    assert!(canned.runs.borrow().is_empty());
    // Only Ctrl+C reaches the bindings below the screen.
    assert_eq!(press(&mut app, "ctrl+c"), Effect::None);
    // `docs/tui.md`, "Input and focus": an eligible run binding runs before every built-in early path; a handled run settles with nothing built in running.
    assert_eq!(*canned.runs.borrow(), vec![("ctrl+c".to_owned(), false)]);
}

#[test]
fn no_extension_binding_dispatches_on_a_job_pty() {
    let canned = Keyed::canned();
    canned.run_handled.set(true);
    canned
        .action_binding
        .borrow_mut()
        .replace(("toggle_ledgers".to_owned(), None));
    let mut app = {
        let mut app = item_kit::home();
        item_kit::opened(&mut app);
        item_kit::mark_tty(&mut app);
        item_kit::job_started(&mut app, "j_9", "run the editor", 0, "a_1");
        item_kit::opened_item(&mut app, "j_9");
        assert!(app.item_open());
        assert!(app.item_job_target().is_some());
        app.install_renderer(canned.clone());
        app
    };
    // Ordinary strokes go raw to the job, past both binding kinds.
    assert!(matches!(press(&mut app, "ctrl+g"), Effect::Send(_)));
    assert!(matches!(press(&mut app, "ctrl+o"), Effect::Send(_)));
    // Ctrl+L opens the picker and Esc closes the item, as built in.
    assert_eq!(press(&mut app, "ctrl+l"), Effect::None);
    assert!(app.model_picker_open());
    assert_eq!(press(&mut app, "esc"), Effect::None);
    assert!(!app.model_picker_open());
    assert_eq!(press(&mut app, "esc"), Effect::None);
    assert!(!app.item_open());
    assert!(canned.runs.borrow().is_empty());
    assert!(canned.actions.borrow().is_empty());
}

#[test]
fn an_action_key_dispatches_through_on_key_without_settle() {
    let canned = Keyed::canned();
    canned
        .action_binding
        .borrow_mut()
        .replace(("send".to_owned(), None));
    let mut app = keyed_app(&canned);
    let (effect, settle) = app.bindings_press(stroke("ctrl+q"), now());
    assert_eq!(effect, Effect::None);
    assert!(!settle);
    // `docs/tui.md`, "Input and focus": an action binding runs before the built-ins where the Bindings table lists it for the context on screen.
    assert_eq!(*canned.actions.borrow(), vec![("ctrl+q".to_owned(), false)]);
}

#[test]
fn an_action_edit_dispatches_through_on_edit_without_settle() {
    let canned = Keyed::canned();
    canned
        .action_binding
        .borrow_mut()
        .replace(("line_break".to_owned(), None));
    let mut app = keyed_app(&canned);
    let (effect, settle) = app.bindings_press(stroke("ctrl+q"), now());
    assert_eq!(effect, Effect::None);
    assert!(!settle);
    assert_eq!(app.draft(), "\n");
}

#[test]
fn an_action_action_dispatches_through_on_action_with_settle() {
    let canned = Keyed::canned();
    canned
        .action_binding
        .borrow_mut()
        .replace(("go_home".to_owned(), None));
    let mut app = groups(1, 80, 24);
    app.install_renderer(canned.clone());
    let (_, settle) = app.bindings_press(stroke("ctrl+q"), now());
    // The Action arm settles through the entry: only its dispatch sets
    // this flag after the run falls through.
    assert!(settle);
    // `docs/tui.md`, "Input and focus": an action binding runs before the built-ins where the Bindings table lists it for the context on screen.
    assert_eq!(*canned.actions.borrow(), vec![("ctrl+q".to_owned(), false)]);
}

#[test]
fn an_action_outside_its_context_does_not_dispatch() {
    let canned = Keyed::canned();
    canned
        .action_binding
        .borrow_mut()
        .replace(("session_only".to_owned(), None));
    let mut app = keyed_app(&canned);
    // `session_only` acts only with the picker open: here it is only
    // consulted, and the stroke falls through to no binding.
    let (effect, settle) = app.bindings_press(stroke("ctrl+q"), now());
    assert_eq!(effect, Effect::None);
    assert!(!settle);
    // `docs/tui.md`, "Input and focus": an action binding runs before the built-ins where the Bindings table lists it for the context on screen.
    assert_eq!(*canned.actions.borrow(), vec![("ctrl+q".to_owned(), false)]);
}

#[test]
fn a_search_only_action_dispatches_in_search() {
    let canned = Keyed::canned();
    canned
        .action_binding
        .borrow_mut()
        .replace(("search_next_prev".to_owned(), Some("next".to_owned())));
    let mut app = keyed_app(&canned);
    assert_eq!(app.on_key(Key::CtrlF, now()), Effect::None);
    assert_eq!(app.on_key(Key::CtrlF, now()), Effect::None);
    assert_eq!(app.key_context(), Context::Search);
    // `search_next_prev/next` is the checked canonical Down event.
    let (_, settle) = app.bindings_press(stroke("ctrl+q"), now());
    assert!(!settle);
    // `docs/tui.md`, "Input and focus": an action binding runs before the built-ins where the Bindings table lists it for the context on screen.
    assert_eq!(*canned.actions.borrow(), vec![("ctrl+q".to_owned(), false)]);
}

#[test]
fn no_session_skips_both_binding_kinds() {
    let canned = Keyed::canned();
    canned.run_handled.set(true);
    canned
        .action_binding
        .borrow_mut()
        .replace(("send".to_owned(), None));
    let mut app = home_with(80, 24, launch());
    app.install_renderer(canned.clone());
    assert_eq!(press(&mut app, "ctrl+q"), Effect::None);
    // Neither kind acted: the action key does what the default map says.
    assert!(canned.runs.borrow().is_empty());
    assert!(canned.actions.borrow().is_empty());
}

#[test]
fn live_keys_edits_flip_the_owner_per_stroke() {
    let canned = Keyed::canned();
    canned.run_handled.set(true);
    let mut app = keyed_app(&canned);
    assert_eq!(press(&mut app, "ctrl+k"), Effect::None);
    // `docs/tui.md`, "Input and focus": an eligible run binding runs before every built-in early path; a handled run settles with nothing built in running.
    assert_eq!(*canned.runs.borrow(), vec![("ctrl+k".to_owned(), false)]);
    // A `/keys` edit person-binds the key: the adapter's live check sees
    // it from the next stroke, deactivating the binding with one notice.
    keyed(&mut app, &[("line_break", json!("ctrl+k"))]);
    assert_eq!(press(&mut app, "ctrl+k"), Effect::None);
    assert_eq!(app.draft(), "\n");
    // `docs/tui.md`, "Input and focus": an eligible run binding runs before every built-in early path; a handled run settles with nothing built in running.
    assert_eq!(
        *canned.runs.borrow(),
        vec![("ctrl+k".to_owned(), false), ("ctrl+k".to_owned(), true)]
    );
    // `docs/tui.md`, "When two extensions want one slot": a person-bound key stays theirs, with one notice naming the extension; lifting the binding hands the key back at once.
    assert_eq!(app.notices().len(), 1);
    // Removing the binding hands the key back at once.
    keyed(&mut app, &[]);
    assert_eq!(press(&mut app, "ctrl+k"), Effect::None);
    // `docs/tui.md`, "Input and focus": an eligible run binding runs before every built-in early path; a handled run settles with nothing built in running.
    assert_eq!(
        *canned.runs.borrow(),
        vec![
            ("ctrl+k".to_owned(), false),
            ("ctrl+k".to_owned(), true),
            ("ctrl+k".to_owned(), false),
        ]
    );
    // `docs/tui.md`, "When two extensions want one slot": a person-bound key stays theirs, with one notice naming the extension; lifting the binding hands the key back at once.
    assert_eq!(app.notices().len(), 1);
}

#[test]
fn person_ownership_holds_in_the_conversation() {
    let canned = Keyed::canned();
    canned.run_handled.set(true);
    let mut app = groups(1, 80, 24);
    app.install_renderer(canned.clone());
    frame(&mut app);
    assert_eq!(app.on_key(Key::BackTab, now()), Effect::None);
    assert!(app.focused().is_some());
    assert_eq!(app.key_context(), Context::Conversation);
    // `line_break` never acts in the conversation, yet the key stays the
    // person's there too.
    keyed(&mut app, &[("line_break", json!("ctrl+k"))]);
    assert_eq!(press(&mut app, "ctrl+k"), Effect::None);
    // `docs/tui.md`, "Input and focus": an eligible run binding runs before every built-in early path; a handled run settles with nothing built in running.
    assert_eq!(*canned.runs.borrow(), vec![("ctrl+k".to_owned(), true)]);
}

#[test]
fn unchanged_defaults_hold_with_no_renderer() {
    let mut app = attached(80, 24);
    type_text(&mut app, "ab");
    assert_eq!(press(&mut app, "home"), Effect::None);
    assert_eq!(app.input().position(), 0);
    assert_eq!(press(&mut app, "ctrl+q"), Effect::None);
}

/// A renderer that keeps every key default: no `key_action` or `run_key`
/// override, so dispatch through it proves the defaults bind no key.
#[derive(Debug)]
struct Defaulted;

impl Renderer for Defaulted {
    fn name(&self) -> &str {
        "defaulted"
    }

    fn fills(&self, _slot: &str) -> bool {
        false
    }

    fn render(
        &self,
        _ctx: &SessionCtx,
        _slot: &str,
        _input: &RendererInput<'_>,
        _width: u16,
        _builtin: &dyn Fn(&RendererInput<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> Decision {
        Decision::NotForSession {
            extension: String::new(),
            tui_version: String::new(),
            half: SessionVersion::Unseen,
        }
    }
}

#[test]
fn the_default_key_methods_bind_no_key() {
    let defaulted = Rc::new(Defaulted);
    let mut app = attached(80, 24);
    app.install_renderer(defaulted.clone());
    type_text(&mut app, "ab");
    // `docs/tui.md`, "Input and focus": with no binding the stroke falls through to the
    // key map, so the built-in Home line edit still runs.
    assert_eq!(press(&mut app, "home"), Effect::None);
    assert_eq!(app.input().position(), 0);
    // The defaults themselves bind no key, for either person flag.
    let ctx = SessionCtx {
        session_id: Some(contract::SessionId(SESSION.to_owned())),
        halves: None,
    };
    assert_eq!(defaulted.key_action(&ctx, "home", false), None);
    assert_eq!(defaulted.key_action(&ctx, "home", true), None);
    assert_eq!(
        defaulted.run_key_result(&ctx, "home", false),
        HandlerResult::Handled(false)
    );
}

/// A renderer counting focus runs with the session each saw.
#[derive(Debug, Default)]
struct Focused {
    seen: RefCell<Vec<Option<String>>>,
    pending: RefCell<Vec<(String, String)>>,
}

impl Renderer for Focused {
    fn name(&self) -> &str {
        "focused"
    }

    fn fills(&self, _slot: &str) -> bool {
        false
    }

    fn on_focus(&self, ctx: &SessionCtx) {
        self.seen
            .borrow_mut()
            .push(ctx.session_id.as_ref().map(|id| id.0.clone()));
    }

    fn take_pending(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *self.pending.borrow_mut())
    }

    fn render(
        &self,
        _ctx: &SessionCtx,
        _slot: &str,
        _input: &RendererInput<'_>,
        _width: u16,
        _builtin: &dyn Fn(&RendererInput<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> Decision {
        Decision::NotForSession {
            extension: String::new(),
            tui_version: String::new(),
            half: SessionVersion::Unseen,
        }
    }
}

/// An attached app with `focused` installed for focus counting.
fn focused_app(focused: &Rc<Focused>) -> App {
    let mut app = homed(80, 24);
    app.install_renderer(focused.clone());
    app
}

#[test]
fn focus_attach_fires_once_with_the_session() {
    let focused = Rc::new(Focused::default());
    let mut app = focused_app(&focused);
    // `docs/tui.md`, "Input and focus": the session on screen fires once, carrying its id.
    let session = app.session().cloned();
    app.fire_focus_change(session);
    assert_eq!(*focused.seen.borrow(), vec![Some(SESSION.to_owned())]);
}

#[test]
fn focus_home_fires_once_with_no_session() {
    let focused = Rc::new(Focused::default());
    let mut app = focused_app(&focused);
    // Home fires once with the key omitted: no previous session's
    // identity is reused.
    app.fire_focus_change(None);
    assert_eq!(*focused.seen.borrow(), vec![None]);
}

#[test]
fn focus_switch_fires_once_with_the_new_session() {
    let focused = Rc::new(Focused::default());
    let mut app = focused_app(&focused);
    let other = contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned());
    // `docs/tui.md`, "Input and focus": a switch fires once, with the session on screen now.
    app.fire_focus_change(Some(other));
    assert_eq!(
        *focused.seen.borrow(),
        vec![Some("s_bbbbbbbbbbbbbbbb".to_owned())]
    );
}

#[test]
fn focus_drains_failure_notices_to_the_screen() {
    let focused = Rc::new(Focused::default());
    let mut app = focused_app(&focused);
    focused
        .pending
        .borrow_mut()
        .push(("hook_failed".into(), "focus broke".to_owned()));
    focused
        .pending
        .borrow_mut()
        .push(("extension_failed".into(), "focus timed out".to_owned()));
    app.fire_focus_change(app.session().cloned());
    // The run queued both failure kinds, and neither is dropped.
    assert_eq!(app.notices().len(), 2);
    assert_eq!(app.notice(), Some("focus timed out"));
}

#[test]
fn a_focused_input_notice_settles_an_unhandled_stroke() {
    let focused = Rc::new(Focused::default());
    let mut app = focused_app(&focused);
    focused
        .pending
        .borrow_mut()
        .push(("hook_failed".into(), "focused input failed".to_owned()));

    let (effect, settle) = app.on_press_inner(Stroke::parse("f10").unwrap(), now());

    assert_eq!(effect, Effect::None);
    assert!(settle, "the queued notice must be drawn");
    assert_eq!(app.notice(), Some("focused input failed"));
}

#[test]
fn a_key_on_the_keys_screen_does_not_arm_ctrl_c() {
    let mut app = attached(80, 24);
    app.open_keys();
    assert_eq!(press(&mut app, "x"), Effect::None);
    assert_eq!(press(&mut app, "ctrl+c"), Effect::None);
    assert_eq!(press(&mut app, "ctrl+c"), Effect::Quit);
}

#[test]
fn a_rebound_quit_still_arms_ctrl_c_on_a_stroke() {
    let mut app = attached(80, 24);
    keyed(&mut app, &[("quit", json!("ctrl+q"))]);

    assert_eq!(press(&mut app, "ctrl+c"), Effect::None);
    assert_eq!(press(&mut app, "ctrl+c"), Effect::Quit);
}

#[test]
fn an_unrelated_stroke_does_not_arm_ctrl_c() {
    let mut app = attached(80, 24);
    assert_eq!(press(&mut app, "f10"), Effect::None);
    assert_eq!(press(&mut app, "ctrl+c"), Effect::None);
    assert_eq!(press(&mut app, "ctrl+c"), Effect::Quit);
}

#[test]
fn clearing_a_draft_with_ctrl_c_does_not_arm_the_next_press() {
    let mut app = attached(80, 24);
    type_text(&mut app, "draft");

    assert_eq!(press(&mut app, "ctrl+c"), Effect::None);
    assert_eq!(app.draft(), "");
    assert_eq!(press(&mut app, "ctrl+c"), Effect::None);
    assert_eq!(press(&mut app, "ctrl+c"), Effect::Quit);
}

#[test]
fn ctrl_c_twice_quits_through_the_clear_question_on_a_stroke() {
    let mut app = attached(80, 24);
    app.open_clear(
        contract::SessionId(SESSION.to_owned()),
        "session".to_owned(),
        "start".to_owned(),
    );
    let ctrl_c = Stroke::parse("ctrl+c").unwrap();
    let at = now();

    assert_eq!(app.on_press(ctrl_c, at), Effect::None);
    assert_eq!(app.on_press(ctrl_c, at), Effect::Quit);
}

#[test]
fn ctrl_c_inside_quit_overlay_key_event_arms_then_quits() {
    let mut app = hub_attached();
    app.set_size(80, 24);
    turn_starts(&mut app);
    assert_eq!(app.quit(), Effect::None);
    let opened = screen(&app);
    assert!(opened.contains("1 session working"), "{opened}");

    let at = now();
    assert_eq!(app.on_key(Key::CtrlC, at), Effect::None);
    let armed = screen(&app);
    assert!(armed.contains("1 session working"), "{armed}");
    assert!(armed.contains("Press Ctrl+C again to quit"), "{armed}");
    assert_eq!(app.on_key(Key::CtrlC, at), Effect::Quit);
}

#[test]
fn ctrl_c_inside_quit_overlay_physical_stroke_arms_then_quits() {
    let mut app = hub_attached();
    app.set_size(80, 24);
    turn_starts(&mut app);
    assert_eq!(app.quit(), Effect::None);
    let opened = screen(&app);
    assert!(opened.contains("1 session working"), "{opened}");

    let ctrl_c = Stroke::parse("ctrl+c").unwrap();
    let at = now();
    assert_eq!(app.on_press(ctrl_c, at), Effect::None);
    let armed = screen(&app);
    assert!(armed.contains("1 session working"), "{armed}");
    assert!(armed.contains("Press Ctrl+C again to quit"), "{armed}");
    assert_eq!(app.on_press(ctrl_c, at), Effect::Quit);
}

#[test]
fn kitty_dispatch_reaches_both_the_kitty_and_fallback_bindings() {
    let canned = Keyed::canned();
    canned.run_handled.set(true);
    let mut app = keyed_app(&canned);
    // The kitty-protocol bytes and the fallback key each parse to one
    // stroke, and each stroke reaches the fake's `run` binding: the
    // fixture binds both, so every action keeps a key on any terminal.
    for bytes in [b"\x1b[13;2u".as_slice(), b"\r".as_slice()] {
        let mut strokes = Vec::new();
        for event in crate::keys::Parser::default().feed(bytes) {
            if let crate::keys::Event::Stroke(stroke) = event {
                strokes.push(stroke);
            }
        }
        assert_eq!(strokes.len(), 1, "{bytes:?}");
        assert_eq!(app.on_press(strokes.pop().unwrap(), now()), Effect::None);
    }
    // `docs/tui.md`, "Keys": the kitty binding dispatches once detection
    // finishes, and its fallback dispatches without the protocol.
    assert_eq!(
        *canned.runs.borrow(),
        vec![
            ("shift+enter".to_owned(), false),
            ("enter".to_owned(), false)
        ]
    );
}

#[test]
fn workspace_picker_pages_dynamic_recents_and_keeps_the_focused_row_visible() {
    fn recent(index: usize, workspace: &str) -> Line {
        let mut envelope = crate::app::testkit::envelope("", "", json!({}));
        envelope.kind = EventKind::SessionStatus;
        envelope.session_id = contract::SessionId(format!("s_{index:016x}"));
        envelope.payload = json!({
            "name": format!("session-{index}"),
            "workspace": workspace,
            "project": "project",
            "started": 0,
            "calls": 0,
            "since": 0,
            "state": "idle",
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2}, "cost": 0.0,
                "subscription_cost": 0.0},
            "model": "test/model",
            "delegates": 0,
            "jobs": 0,
            "clients": 0,
        })
        .as_object()
        .cloned()
        .unwrap_or_default();
        Line::Session(envelope)
    }

    let mut app = home_with(80, 16, launch());
    for index in 0..9 {
        let _ = app.on_line(recent(index, &format!("/workspace-{index:02}")));
    }
    assert_eq!(app.home_click(Spot::Workspace), Effect::None);

    let top = screen(&app);
    assert!(top.contains("Workspaces"), "{top}");
    assert!(!top.contains("/workspace-08"), "{top}");
    let slab = app.frames().slab_of(Surface::WorkspacePicker).unwrap();
    app.on_wheel(&Mouse {
        kind: MouseKind::WheelDown,
        col: slab.x.saturating_add(slab.width / 2),
        row: slab.y.saturating_add(slab.height / 2),
    });
    let wheeled = screen(&app);
    assert!(wheeled.contains("/workspace-03"), "{wheeled}");

    for _ in 0..10 {
        assert_eq!(app.on_key(Key::PageDown, now()), Effect::None);
    }
    let bottom = screen(&app);
    assert!(bottom.contains("/workspace-08"), "{bottom}");
    assert!(bottom.contains("Workspaces"), "{bottom}");
    assert!(bottom.contains("PgUp/PgDn page"), "{bottom}");
    assert!(bottom.contains("› "), "{bottom}");
}
