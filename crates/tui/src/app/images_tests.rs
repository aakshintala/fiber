//! Tests for opening an image in the system viewer: the `read_file`
//! wire, the queued view, the notices, and forgetting across sessions.

use std::path::PathBuf;

use serde_json::{Value, json};

use super::super::{App, Effect};
use crate::app::Target;
use crate::event_loop::kitty_writer::Item;
use crate::keys::Key;
use crate::link::Line;
use crate::mouse::{self, TargetId};

const SESSION: &str = "s_aaaaaaaaaaaaaaaa";
const OTHER: &str = "s_bbbbbbbbbbbbbbbb";

#[test]
fn image_fetch_answer_reaches_its_handler_and_settles_its_tag() {
    use crate::app::Waiting;
    for accepted in [false, true] {
        let mut app = app();
        started_with_image(&mut app, "picture.png");
        let request: Value = serde_json::from_str(&click(&mut app)).unwrap();
        let id = request["id"].as_str().unwrap();
        assert_eq!(
            app.outbox.waiting(id),
            Some(Waiting::ImageFetch {
                id: 1,
                session: SESSION.to_owned(),
                path: "picture.png".to_owned(),
            })
        );
        if accepted {
            accept(&mut app, id, json!({"data":"bytes"}));
            let views = app.take_image_views();
            assert_eq!(views[0].data, "bytes");
        } else {
            app.on_line(crate::app::commands::commands_testkit::hub_line(
                "command_rejected",
                json!({"command_id":id,"code":"io_failed","message":"image refused"}),
            ));
            assert_eq!(
                app.notice(),
                Some("Could not open picture.png: image refused.")
            );
        }
        assert_eq!(app.outbox.waiting(id), None);
    }
}

#[test]
fn a_display_image_second_answer_takes_the_untagged_path() {
    let mut app = inline_app();
    started_with_image(&mut app, "picture.png");
    let image = image_id(&app, SESSION, "picture.png");
    app.images_drawn(&drawn(image));
    let out = app.take_image_out();
    let request: Value = serde_json::from_str(&out.display[0]).unwrap();
    let id = request["id"].as_str().unwrap();
    assert_eq!(
        app.outbox.waiting(id),
        Some(crate::app::Waiting::ImageDisplay {
            session: SESSION.to_owned(),
            path: "picture.png".to_owned(),
        })
    );
    accept(
        &mut app,
        id,
        json!({"data":"bytes", "mime_type":"image/png"}),
    );
    assert_eq!(app.outbox.waiting(id), None);
    assert!(!app.take_image_out().items.is_empty());
    accept(
        &mut app,
        id,
        json!({"data":"different", "mime_type":"image/png"}),
    );
    assert!(app.take_image_out().items.is_empty());
}

/// An answer or rejection for an unknown id returns false with no tag
/// touched: the live fetch still waits on its own tag.
#[test]
fn an_answer_or_rejection_for_an_unknown_id_returns_false() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    let id = asked(&mut app, 1);
    assert!(!app.image_answered(
        "c_unknown",
        Some(&accepted("c_unknown", "QUJD", "image/png"))
    ));
    assert!(!app.image_rejected("c_unknown", "no such file."));
    assert!(matches!(
        app.outbox.waiting(&id),
        Some(crate::app::Waiting::ImageDisplay { .. })
    ));
    assert_eq!(app.notice(), None);
    // The live fetch still answers.
    assert!(app.image_answered(&id, Some(&accepted(&id, "QUJD", "image/png"))));
    assert!(!app.take_image_out().items.is_empty());
}

/// The Kitty bytes `out` queues, in order: each image's transmit chunks
/// then its place.
fn kitty_bytes(out: &crate::image::Out) -> Vec<u8> {
    let mut bytes = Vec::new();
    for item in &out.items {
        match item {
            Item::Image { chunks, place, .. } => {
                for chunk in chunks {
                    bytes.extend_from_slice(chunk);
                }
                bytes.extend_from_slice(place);
            }
            Item::Delete(delete) => bytes.extend_from_slice(&delete.bytes),
        }
    }
    bytes
}

/// An app attached to [`SESSION`] with the link up, 60 columns wide.
fn app() -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_size(60, 24);
    app.on_line(Line::Hub(contract::HubLine {
        kind: contract::HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }));
    app.attach(contract::SessionId(SESSION.to_owned()));
    app
}

/// Folds a turn whose prompt carried an image at `path`.
fn started_with_image(app: &mut App, path: &str) {
    started_with_image_in(app, SESSION, path);
}

/// Folds a turn on `session` whose prompt carried an image at `path`.
fn started_with_image_in(app: &mut App, session: &str, path: &str) {
    app.on_line(Line::Session({
        let mut test_value = crate::app::testkit::envelope("", "", serde_json::json!({}));
        test_value.kind = contract::events::EventKind::TurnStarted;
        test_value.session_id = contract::SessionId(session.to_owned());
        test_value.ts = 0;
        test_value.schema_version = contract::SCHEMA_VERSION;
        test_value.turn_id = None;
        test_value.action_id = None;
        test_value.seq = None;
        test_value.payload = json!({"input": [{
            "type": "message", "source": "driver",
            "content": [
                {"type": "text", "text": "look"},
                {"type": "image", "path": path,
                    "mime_type": "image/png",
                    "width": 1280, "height": 800},
            ],
        }]})
        .as_object()
        .cloned()
        .unwrap_or_default();
        test_value
    }));
}

/// An app with inline images on: home carries the flag and graphics
/// were detected, so the images size to the placeholder grid.
fn inline_app() -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_size(60, 24);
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
        test_value.inline_images = true;
        test_value
    });
    app.on_line(Line::Hub(contract::HubLine {
        kind: contract::HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }));
    app.set_graphics();
    app.attach(contract::SessionId(SESSION.to_owned()));
    app
}

/// The drawn targets naming image `id`: what `drawn` queues from.
fn drawn(id: u32) -> Vec<mouse::Target> {
    vec![mouse::Target {
        id: TargetId::Line(Target::Image(id)),
        rect: ratatui::layout::Rect::new(0, 0, 60, 12),
    }]
}

/// Finds the registry id for a known session and path.
fn image_id(app: &App, session: &str, path: &str) -> u32 {
    (1..=u32::from(u8::MAX))
        .find(|id| {
            app.screen
                .pages()
                .image(*id)
                .is_some_and(|part| part.session.0 == session && part.path == path)
        })
        .expect("the image has an id")
}

/// The command lines `effect` sends, panicking for any other effect.
fn sent(effect: Effect) -> Vec<String> {
    match effect {
        Effect::Send(lines) => lines,
        Effect::SendTracked(sents) => sents.into_iter().map(|sent| sent.line).collect(),
        Effect::None
        | Effect::Quit
        | Effect::ExitTracked(_)
        | Effect::ListFiles
        | Effect::ReadImage(_)
        | Effect::Feedback { .. }
        | Effect::FindPause { .. }
        | Effect::Search { .. }
        | Effect::Editor { .. }
        | Effect::OpenFile(_)
        | Effect::Copy(_)
        | Effect::OpenLink(_) => panic!("expected a send"),
    }
}

/// Clicks the first image and returns its `read_file` line's id.
fn click(app: &mut App) -> String {
    let lines = sent(app.view_image(1));
    assert_eq!(lines.len(), 1);
    lines[0].clone()
}

/// Answers `read_file` `id` with `result`.
fn accept(app: &mut App, id: &str, result: Value) -> Vec<String> {
    app.on_line(Line::Hub(contract::HubLine {
        kind: contract::HubEventKind::CommandAccepted,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: json!({"command_id": id, "result": result})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    }))
}

/// Rejects `read_file` `id` with `message`.
fn reject(app: &mut App, id: &str, message: &str) -> Vec<String> {
    app.on_line(Line::Hub(contract::HubLine {
        kind: contract::HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: json!({"command_id": id, "code": "not_found", "message": message})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    }))
}

#[test]
fn a_click_on_an_unknown_image_sends_nothing() {
    let mut app = app();
    started_with_image(&mut app, "artifacts/shot.png");
    assert_eq!(app.view_image(7), Effect::None);
}

#[test]
fn a_click_sends_read_file_with_the_logged_path() {
    let mut app = app();
    started_with_image(&mut app, "artifacts/shot.png");
    let line = click(&mut app);
    let value: Value = serde_json::from_str(&line).unwrap_or_else(|err| panic!("a line: {err}"));
    assert_eq!(value.get("command"), Some(&json!("read_file")));
    // The path stays as logged, `artifacts/` prefix and all.
    assert_eq!(
        value.get("args"),
        Some(&json!({"session": SESSION, "path": "artifacts/shot.png"}))
    );
    assert!(value.get("session_id").is_none());
}

#[test]
fn a_second_click_while_one_is_out_does_nothing() {
    let mut app = app();
    started_with_image(&mut app, "artifacts/shot.png");
    let _ = click(&mut app);
    assert_eq!(app.view_image(1), Effect::None);
}

#[test]
fn the_answer_queues_a_view_with_the_bytes() {
    use base64::Engine as _;
    let mut app = app();
    started_with_image(&mut app, "artifacts/shot.png");
    let line = click(&mut app);
    let id = serde_json::from_str::<Value>(&line)
        .ok()
        .and_then(|line| line.get("id").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    let bytes = base64::engine::general_purpose::STANDARD.encode(b"png");
    assert!(
        accept(
            &mut app,
            &id,
            json!({"data": bytes, "mime_type": "image/png"})
        )
        .is_empty()
    );
    let mut out = app.take_image_out();
    assert_eq!(out.view.len(), 1);
    let view = out.view.pop().unwrap_or_else(|| panic!("a view"));
    assert_eq!(view.id, 1);
    assert_eq!(view.name, "shot.png");
    assert_eq!(view.session, SESSION);
    assert_eq!(view.data, bytes);
    assert_eq!(view.generation, app.images.generation);
}

#[test]
fn a_rejection_is_a_notice_and_nothing_retries() {
    let mut app = app();
    started_with_image(&mut app, "artifacts/shot.png");
    let line = click(&mut app);
    let id = serde_json::from_str::<Value>(&line)
        .ok()
        .and_then(|line| line.get("id").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    assert!(reject(&mut app, &id, "no such file.").is_empty());
    assert_eq!(app.notice(), Some("Could not open shot.png: no such file."));
    // The refusal stands: a new click asks nothing again.
    assert_eq!(app.view_image(1), Effect::None);
}

#[test]
fn an_answer_without_data_is_a_notice() {
    let mut app = app();
    started_with_image(&mut app, "artifacts/shot.png");
    let line = click(&mut app);
    let id = serde_json::from_str::<Value>(&line)
        .ok()
        .and_then(|line| line.get("id").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    assert!(accept(&mut app, &id, json!({"mime_type": "image/png"})).is_empty());
    assert_eq!(
        app.notice(),
        Some("Could not open shot.png: the answer carried no file.")
    );
    assert!(app.take_image_out().view.is_empty());
}

#[test]
fn a_click_with_the_link_down_sends_nothing() {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_size(60, 24);
    app.attach(contract::SessionId(SESSION.to_owned()));
    started_with_image(&mut app, "artifacts/shot.png");
    assert_eq!(app.view_image(1), Effect::None);
}

#[test]
fn enter_on_the_focused_image_opens_it() {
    let mut app = app();
    started_with_image(&mut app, "artifacts/shot.png");
    app.focus = Some(TargetId::Line(Target::Image(1)));
    match app.focus_key(&Key::Enter) {
        Some(Effect::SendTracked(sents)) => assert_eq!(sents.len(), 1),
        Some(Effect::Send(_)) => panic!("expected a tracked send"),
        Some(
            Effect::None
            | Effect::Quit
            | Effect::ExitTracked(_)
            | Effect::ListFiles
            | Effect::ReadImage(_)
            | Effect::Feedback { .. }
            | Effect::FindPause { .. }
            | Effect::Search { .. }
            | Effect::Editor { .. }
            | Effect::OpenFile(_)
            | Effect::Copy(_)
            | Effect::OpenLink(_),
        )
        | None => panic!("expected a send"),
    }
}

#[test]
fn y_on_an_image_copies_its_line() {
    let mut app = app();
    started_with_image(&mut app, "artifacts/shot.png");
    app.focus = Some(TargetId::Line(Target::Image(1)));
    assert_eq!(
        app.focus_key(&Key::Char('y')),
        Some(Effect::Copy("▣ shot.png · 1280×800".to_owned()))
    );
}

#[test]
fn a_session_change_forgets_the_viewer_fetch() {
    let mut app = app();
    started_with_image(&mut app, "artifacts/shot.png");
    let line = click(&mut app);
    let id = serde_json::from_str::<Value>(&line)
        .ok()
        .and_then(|line| line.get("id").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    // Home, then another session: the answer arrives too late.
    app.go_home();
    app.attach(contract::SessionId(OTHER.to_owned()));
    assert!(
        accept(
            &mut app,
            &id,
            json!({"data": "eA==", "mime_type": "image/png"})
        )
        .is_empty()
    );
    assert!(app.take_image_out().view.is_empty());
    assert_eq!(app.notice(), None);
}

#[test]
fn a_stale_viewer_completion_is_dropped() {
    let mut app = app();
    started_with_image(&mut app, "artifacts/shot.png");
    let generation = app.images.generation;
    app.attach(contract::SessionId(OTHER.to_owned()));
    app.image_viewed(1, "shot.png", generation, Err("boom".to_owned()));
    assert_eq!(app.notice(), None);
}

#[test]
fn a_failed_viewer_completion_refuses_the_image() {
    let mut app = app();
    started_with_image(&mut app, "artifacts/shot.png");
    let generation = app.images.generation;
    app.image_viewed(1, "shot.png", generation, Err("boom".to_owned()));
    assert_eq!(app.notice(), Some("Could not open shot.png: boom."));
    assert_eq!(app.view_image(1), Effect::None);
}

#[test]
fn a_stale_viewer_failure_does_not_refuse() {
    let mut app = app();
    started_with_image(&mut app, "artifacts/shot.png");
    let generation = app.images.generation;
    app.image_viewed(1, "shot.png", generation + 1, Err("boom".to_owned()));
    assert_eq!(app.notice(), None);
    assert!(matches!(app.view_image(1), Effect::SendTracked(_)));
}

#[test]
fn disconnect_drops_the_fetch() {
    let mut app = app();
    started_with_image(&mut app, "artifacts/shot.png");
    let line = click(&mut app);
    let id = serde_json::from_str::<Value>(&line)
        .ok()
        .and_then(|line| line.get("id").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    app.disconnected();
    assert!(
        accept(
            &mut app,
            &id,
            json!({"data": "eA==", "mime_type": "image/png"})
        )
        .is_empty()
    );
    assert!(app.take_image_out().view.is_empty());
    // Only the dropped connection shows: the late answer changed nothing.
    assert_eq!(app.notice(), Some("Connection lost."));
}

/// A fetch blocks only its own `(session, path)`: the same path in
/// another segment, and another path in the same session, still ask.
/// Kills the `&&` to `||` mutant on the in-flight check, which would
/// refuse either half-match.
#[test]
fn a_fetch_blocks_only_its_own_session_and_path() {
    let mut app = app();
    ancestor_image(&mut app, "artifacts/a.png");
    started_with_image(&mut app, "artifacts/a.png");
    started_with_image(&mut app, "artifacts/b.png");
    // The own fetch for `a.png` is out: ids are per segment path, so
    // the ancestor's `a.png` is 1, the own run's `a.png` is 2 and its
    // `b.png` is 3.
    let _ = sent(app.view_image(2));
    // The ancestor's same path is another segment's fetch: it asks
    // under the ancestor's session.
    let lines = sent(app.view_image(1));
    let value: Value =
        serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("a line: {err}"));
    assert_eq!(
        value.get("args"),
        Some(&json!({"session": OTHER, "path": "artifacts/a.png"}))
    );
    // The own run's other path is another fetch: it asks too.
    let lines = sent(app.view_image(3));
    let value: Value =
        serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("a line: {err}"));
    assert_eq!(
        value.get("args"),
        Some(&json!({"session": SESSION, "path": "artifacts/b.png"}))
    );
    // While both are out, the same session and path asks nothing.
    assert_eq!(app.view_image(1), Effect::None);
    assert_eq!(app.view_image(2), Effect::None);
}

/// Folds an ancestor turn whose prompt carried an image at `path`.
/// The ancestor never streams live, so it applies straight to the
/// pages, as paged history would.
fn ancestor_image(app: &mut App, path: &str) {
    let envelope = {
        let mut test_value = crate::app::testkit::envelope("", "", serde_json::json!({}));
        test_value.kind = contract::events::EventKind::TurnStarted;
        test_value.session_id = contract::SessionId(OTHER.to_owned());
        test_value.ts = 0;
        test_value.schema_version = contract::SCHEMA_VERSION;
        test_value.turn_id = None;
        test_value.action_id = None;
        test_value.seq = None;
        test_value.payload = json!({"input": [{
            "type": "message", "source": "driver",
            "content": [
                {"type": "text", "text": "look back"},
                {"type": "image", "path": path,
                    "mime_type": "image/png",
                    "width": 1280, "height": 800},
            ],
        }]})
        .as_object()
        .cloned()
        .unwrap_or_default();
        test_value
    };
    app.attached_screen_mut().pages_mut().apply(&envelope);
}

#[test]
fn an_ancestor_image_read_runs_under_its_session() {
    let mut app = app();
    ancestor_image(&mut app, "artifacts/shot.png");
    started_with_image(&mut app, "artifacts/shot.png");
    // The ancestor's click reads under the ancestor's session, not the
    // attached one: the same path notes twice, the ancestor first.
    let lines = sent(app.view_image(1));
    assert_eq!(lines.len(), 1);
    let value: Value =
        serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("a line: {err}"));
    assert_eq!(value.get("command"), Some(&json!("read_file")));
    assert_eq!(
        value.get("args"),
        Some(&json!({"session": OTHER, "path": "artifacts/shot.png"}))
    );
}

#[test]
fn a_refusal_in_one_segment_still_asks_in_the_other() {
    let mut app = app();
    ancestor_image(&mut app, "artifacts/shot.png");
    started_with_image(&mut app, "artifacts/shot.png");
    let line = sent(app.view_image(1));
    let id = serde_json::from_str::<Value>(&line[0])
        .ok()
        .and_then(|line| line.get("id").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    assert!(reject(&mut app, &id, "no such file.").is_empty());
    assert_eq!(app.notice(), Some("Could not open shot.png: no such file."));
    // The ancestor's refusal stands, but the own segment's same path
    // still asks: the refusal lands per (session, path).
    assert_eq!(app.view_image(1), Effect::None);
    let lines = sent(app.view_image(2));
    let value: Value =
        serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("a line: {err}"));
    assert_eq!(
        value.get("args"),
        Some(&json!({"session": SESSION, "path": "artifacts/shot.png"}))
    );
}

#[test]
fn graphics_and_the_flag_size_images_inline() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    assert_eq!(
        app.screen.pages().image_sizing(),
        crate::image::Sizing::Inline {
            cell: (10, 20),
            converts: false
        }
    );
}

#[test]
fn without_graphics_images_stay_their_one_line() {
    // The flag is on, but the probe never answered.
    let mut app = app();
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
        test_value.inline_images = true;
        test_value
    });
    started_with_image(&mut app, "artifacts/shot.png");
    assert_eq!(
        app.screen.pages().image_sizing(),
        crate::image::Sizing::Text
    );
}

#[test]
fn without_the_flag_images_stay_their_one_line() {
    // Graphics were detected, but the flag is off: the default launch
    // carries it false.
    let mut app = app();
    app.set_graphics();
    started_with_image(&mut app, "artifacts/shot.png");
    assert_eq!(
        app.screen.pages().image_sizing(),
        crate::image::Sizing::Text
    );
}

#[test]
fn flat_stays_text() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    app.attached_screen_mut().pages_mut().set_flat(true);
    app.refresh_image_sizing();
    assert_eq!(
        app.screen.pages().image_sizing(),
        crate::image::Sizing::Text
    );
}

#[test]
fn a_repeated_draw_queues_the_display_request() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    let targets = drawn(1);
    // `Screen::draw_with` may draw twice: the hook's output still names
    // the image's display request.
    app.images_drawn(&targets);
    app.images_drawn(&targets);
    let out = app.take_image_out();
    assert!(!out.display.is_empty());
    let value: Value =
        serde_json::from_str(&out.display[0]).unwrap_or_else(|err| panic!("a line: {err}"));
    assert_eq!(value.get("command"), Some(&json!("read_file")));
    assert_eq!(
        value.get("args"),
        Some(&json!({"session": SESSION, "path": "artifacts/shot.png"}))
    );
    // An unknown id draws nothing to ask for.
    app.images_drawn(&drawn(7));
    assert!(app.take_image_out().display.is_empty());
}

#[test]
fn a_draw_past_the_placeholder_range_queues_no_display_fetch() {
    // 255 distinct images fill the placeholder colours, so the last
    // keeps a unique viewer-only id past the range.
    let mut app = inline_app();
    for n in 0..255 {
        started_with_image(&mut app, &format!("artifacts/pic-{n:03}.png"));
    }
    let id = (1..=300)
        .find(|id| {
            app.screen
                .pages()
                .image(*id)
                .is_some_and(|part| part.path == "artifacts/pic-254.png")
        })
        .expect("the past-range image is noted");
    assert!(id > 255, "the past-range image keeps a viewer-only id");
    // Its draw queues no display fetch, while an in-range id still
    // fetches (`docs/tui.md`, "Images").
    app.images_drawn(&drawn(id));
    assert!(
        app.take_image_out().display.is_empty(),
        "viewer-only ids never enter the display path"
    );
    app.images_drawn(&drawn(1));
    assert!(!app.take_image_out().display.is_empty());
}

#[test]
fn a_click_past_the_placeholder_range_opens_its_viewer() {
    // 255 distinct images fill the placeholder colours, so the last
    // keeps a unique viewer-only id past the range.
    let mut app = inline_app();
    for n in 0..255 {
        started_with_image(&mut app, &format!("artifacts/pic-{n:03}.png"));
    }
    let id = (1..=300)
        .find(|id| {
            app.screen
                .pages()
                .image(*id)
                .is_some_and(|part| part.path == "artifacts/pic-254.png")
        })
        .expect("the past-range image is noted");
    assert!(id > 255, "the past-range image keeps a viewer-only id");
    // Its draw queues no display fetch: a viewer-only id never enters
    // the display path, so no placeholder grid draws above its caption
    // (`docs/tui.md`, "Images").
    app.images_drawn(&drawn(id));
    assert!(
        app.take_image_out().display.is_empty(),
        "viewer-only ids never enter the display path"
    );
    // A click on its caption opens the viewer on its path.
    let lines = sent(app.view_image(id));
    let value: Value =
        serde_json::from_str(&lines[0]).unwrap_or_else(|err| panic!("a line: {err}"));
    assert_eq!(value.get("command"), Some(&json!("read_file")));
    assert_eq!(
        value.get("args"),
        Some(&json!({"session": SESSION, "path": "artifacts/pic-254.png"}))
    );
}

#[test]
fn a_draw_with_the_link_down_asks_nothing() {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_size(60, 24);
    app.attach(contract::SessionId(SESSION.to_owned()));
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
        test_value.inline_images = true;
        test_value
    });
    app.set_graphics();
    started_with_image(&mut app, "artifacts/shot.png");
    // Inline sizing holds, but the link is down: the loop would drop
    // the command, so the draw queues nothing.
    assert_eq!(
        app.screen.pages().image_sizing(),
        crate::image::Sizing::Inline {
            cell: (10, 20),
            converts: false
        }
    );
    app.images_drawn(&drawn(1));
    assert!(app.take_image_out().display.is_empty());
}

#[test]
fn a_rejected_display_answer_notices_and_keeps_the_line() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    let targets = drawn(1);
    app.images_drawn(&targets);
    let out = app.take_image_out();
    assert!(!out.display.is_empty());
    let id = serde_json::from_str::<Value>(&out.display[0])
        .ok()
        .and_then(|line| line.get("id").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    // The rejection lands on the display fetch: one notice says why, and
    // the one clickable line stays.
    assert!(reject(&mut app, &id, "no such file.").is_empty());
    assert_eq!(app.notice(), Some("Could not show shot.png: no such file."));
    assert!(app.take_image_out().display.is_empty());
    // A failed image is not fetched again while its session's layout
    // lives: the draw finds it asked and failed.
    app.images_drawn(&targets);
    assert!(app.take_image_out().display.is_empty());
    assert_eq!(
        app.notice(),
        Some("Could not show shot.png: no such file."),
        "no second notice"
    );
    // A duplicate rejection takes the untagged path: its tag settled with
    // the first, so it posts nothing more.
    assert!(!app.image_rejected(&id, "no such file."));
    assert_eq!(
        app.notice(),
        Some("Could not show shot.png: no such file."),
        "no second notice"
    );
}

/// Queues the display fetch for image `id` and returns its command id.
fn asked(app: &mut App, id: u32) -> String {
    app.images_drawn(&drawn(id));
    let out = app.take_image_out();
    assert!(!out.display.is_empty());
    serde_json::from_str::<Value>(&out.display[0])
        .ok()
        .and_then(|line| line.get("id").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default()
}

/// The hub's accepted answer carrying `data` as `mime`.
fn accepted(id: &str, data: &str, mime: &str) -> Value {
    json!({"data": data, "mime_type": mime, "command_id": id})
}

#[test]
fn an_accepted_png_answer_transmits_and_places() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    let id = asked(&mut app, 1);
    assert!(app.image_answered(&id, Some(&accepted(&id, "QUJD", "image/png"))));
    let out = app.take_image_out();
    // The answer queues its transmit before its place, so the writer sends
    // the transmit first (`docs/tui.md`, "Images").
    match &out.items[0] {
        Item::Image { id, place, .. } => {
            assert_eq!(*id, 1);
            assert!(place.starts_with(b"\x1b_Ga=p,U=1,i=1,"));
        }
        Item::Delete(_) => panic!("the answer queues its transmit, not a delete"),
    }
    let kitty = String::from_utf8(kitty_bytes(&out)).expect("escapes are text");
    // The transmit posts the PNG bytes over the grid the answer sizes,
    // and the place binds the placeholders under the image's id: a
    // 56-column conversation holds 22 columns, and the height follows at
    // 6 rows.
    assert!(
        kitty.contains("\x1b_Ga=t,f=100,i=1,q=2,m=0;QUJD\x1b\\"),
        "the transmit posts the bytes: {kitty:?}"
    );
    assert!(
        kitty.contains("\x1b_Ga=p,U=1,i=1,c=22,r=6\x1b\\"),
        "the place binds the placeholders: {kitty:?}"
    );
    assert_eq!(app.notice(), None);
    // The terminal holds the image, and Fiber sends nothing again on a
    // scroll (`docs/tui.md`, "Images"): after the transmit, this redraw
    // writes no more Kitty bytes.
    app.images_drawn(&drawn(1));
    let out = app.take_image_out();
    assert!(out.items.is_empty());
}

#[test]
fn a_second_answer_for_a_shown_image_posts_nothing() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    let id = asked(&mut app, 1);
    let answer = accepted(&id, "QUJD", "image/png");
    assert!(app.image_answered(&id, Some(&answer)));
    assert!(!app.take_image_out().items.is_empty());
    // The duplicate answer takes the untagged path: its tag settled with
    // the first answer, so it draws nowhere.
    assert!(!app.image_answered(&id, Some(&answer)));
    assert!(app.take_image_out().items.is_empty());
    assert_eq!(app.notice(), None);
    // The terminal holds the image, and Fiber sends nothing again on a
    // scroll (`docs/tui.md`, "Images"): after the transmit, this redraw
    // writes no more Kitty bytes.
    app.images_drawn(&drawn(1));
    let out = app.take_image_out();
    assert!(out.items.is_empty());
}

#[test]
fn a_display_answer_without_png_bytes_notices_and_keeps_the_line() {
    for (name, result, reason) in [
        ("missing", None, "the answer carried no file"),
        (
            "empty",
            Some(json!({"data": "", "mime_type": "image/png"})),
            "the answer carried no file",
        ),
        (
            "non-png",
            Some(json!({"data": "QUJD", "mime_type": "image/jpeg"})),
            "the answer was not a PNG image",
        ),
    ] {
        let mut app = inline_app();
        started_with_image(&mut app, "artifacts/shot.png");
        let id = asked(&mut app, 1);
        let result = result.clone();
        assert!(
            app.image_answered(&id, result.as_ref()),
            "{name}: the answer is ours"
        );
        assert_eq!(
            app.notice(),
            Some(format!("Could not show shot.png: {reason}.").as_str()),
            "{name}: one notice says why"
        );
        let out = app.take_image_out();
        assert!(out.items.is_empty(), "{name}: nothing posts");
        // A failed image is not asked for again while its session's
        // layout lives.
        app.images_drawn(&drawn(1));
        assert!(
            app.take_image_out().display.is_empty(),
            "{name}: no refetch"
        );
    }
}

#[test]
fn a_stale_generation_answer_posts_nothing() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    let id = asked(&mut app, 1);
    let answer = accepted(&id, "QUJD", "image/png");
    app.images.generation = app.images.generation.saturating_add(1);
    assert!(app.image_answered(&id, Some(&answer)));
    assert!(app.take_image_out().items.is_empty());
    assert_eq!(app.notice(), None);
}

/// The display command asking for `path`.
fn command_for(lines: &[String], path: &str) -> String {
    lines
        .iter()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|line| {
            line.get("args")
                .and_then(|args| args.get("path"))
                .and_then(Value::as_str)
                == Some(path)
        })
        .and_then(|line| line.get("id").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default()
}

#[test]
fn set_cell_resizes_inline_images() {
    let mut app = inline_app();
    app.set_cell((40, 80));
    assert_eq!(
        app.screen.pages().image_sizing(),
        crate::image::Sizing::Inline {
            cell: (40, 80),
            converts: false
        }
    );
}

#[test]
fn a_kitty_error_fails_only_its_image() {
    let mut app = inline_app();
    ancestor_image(&mut app, "artifacts/old.png");
    started_with_image(&mut app, "artifacts/shot.png");
    app.images_drawn(&[drawn(1), drawn(2)].concat());
    let out = app.take_image_out();
    assert!(!out.display.is_empty());
    // Both answers land and transmit: a kitty error answers a transmit,
    // never an asked fetch.
    let old = command_for(&out.display, "artifacts/old.png");
    let shot = command_for(&out.display, "artifacts/shot.png");
    assert!(app.image_answered(&old, Some(&accepted(&old, "QUJD", "image/png"))));
    assert!(app.image_answered(&shot, Some(&accepted(&shot, "QUJD", "image/png"))));
    let kitty = String::from_utf8(kitty_bytes(&app.take_image_out())).expect("escapes are text");
    assert!(
        kitty.contains("Ga=t,f=100,i=1,"),
        "the first image transmits"
    );
    assert!(
        kitty.contains("Ga=t,f=100,i=2,"),
        "the second image transmits"
    );
    // The ancestor's image errors: its id is the one noting old.png.
    let failed = [1, 2]
        .into_iter()
        .find(|id| {
            app.screen
                .pages()
                .image(*id)
                .is_some_and(|part| part.path == "artifacts/old.png")
        })
        .expect("the ancestor's id");
    app.fail_display_image(failed);
    // The kitty error fails only its image, with one notice naming it.
    assert_eq!(
        app.notice(),
        Some("Could not show old.png: the terminal reported an error.")
    );
    assert!(
        app.screen
            .pages()
            .image_failed(&contract::SessionId(OTHER.to_owned()), "artifacts/old.png")
    );
    assert!(
        app.images.display.values().any(|display| {
            display.id == failed && display.state == super::DisplayState::Failed
        })
    );
    assert!(!app.screen.pages().image_failed(
        &contract::SessionId(SESSION.to_owned()),
        "artifacts/shot.png"
    ));
    // The failed image is not fetched again while its session's layout
    // lives.
    app.images_drawn(&drawn(1));
    assert!(
        app.take_image_out().display.is_empty(),
        "no refetch after error"
    );
    // The terminal holds the shown image, and Fiber sends nothing again
    // on a scroll (`docs/tui.md`, "Images"): this redraw writes no more
    // Kitty bytes.
    app.images_drawn(&drawn(2));
    assert!(app.take_image_out().items.is_empty(), "nothing retransmits");
}

#[test]
fn a_delayed_error_for_a_retired_id_spares_a_transmitted_new_session_image() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    let old_id = image_id(&app, SESSION, "artifacts/shot.png");
    let id = asked(&mut app, old_id);
    assert!(app.image_answered(&id, Some(&accepted(&id, "QUJD", "image/png"))));
    assert!(!app.take_image_out().items.is_empty());
    // A fresh layout for the next session uses the app's same id source.
    app.attached_screen_mut().pages_mut().clear();
    app.attach(contract::SessionId(OTHER.to_owned()));
    started_with_image_in(&mut app, OTHER, "artifacts/next.png");
    let new_id = image_id(&app, OTHER, "artifacts/next.png");
    app.images_drawn(&drawn(new_id));
    let out = app.take_image_out();
    let next = command_for(&out.display, "artifacts/next.png");
    assert!(!next.is_empty(), "the new image asks");
    assert!(app.image_answered(&next, Some(&accepted(&next, "QUJD", "image/png"))));
    let kitty = String::from_utf8(kitty_bytes(&app.take_image_out())).expect("escapes are text");
    assert!(kitty.contains("Ga=t,"), "the new image transmits");
    assert!(kitty.contains("Ga=p,"), "the new image places");
    // Even after the new image transmitted, an old error names only the
    // retired id and cannot fail the new image.
    app.fail_display_image(old_id);
    assert_eq!(app.notice(), None);
    assert!(
        !app.attached_screen()
            .pages()
            .image_failed(&contract::SessionId(OTHER.to_owned()), "artifacts/next.png")
    );
    assert_ne!(old_id, new_id, "different sessions never reuse an image id");
}

/// The delegate session showing while the attached screen is stashed.
const DELEGATE: &str = "s_dddddddddddddddd";

/// Folds a fiber delegate job `job` with session `delegate` on the
/// attached session.
fn start_fiber_delegate(app: &mut App, job: &str, delegate: &str) {
    for (kind, payload) in [
        (
            "job_started",
            json!({"job_id": job, "description": format!("task {job}"),
                "output_path": "/tmp/out"}),
        ),
        (
            "delegate_started",
            json!({"job_id": job, "delegate_session_id": delegate,
                "harness": "fiber", "model": "test/model", "workspace": "/w"}),
        ),
    ] {
        app.on_line(Line::Session({
            let mut test_value = crate::app::testkit::envelope("", "", serde_json::json!({}));
            test_value.kind = contract::events::EventKind::from_name(kind);
            test_value.session_id = contract::SessionId(SESSION.to_owned());
            test_value.ts = 0;
            test_value.schema_version = contract::SCHEMA_VERSION;
            test_value.turn_id = None;
            test_value.action_id = None;
            test_value.seq = None;
            test_value.payload = payload.as_object().cloned().unwrap_or_default();
            test_value
        }));
    }
}

#[test]
fn a_failure_while_swapped_fails_the_owning_pages() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    let id = asked(&mut app, 1);
    // Swap in a transcript: the attached screen is stashed.
    let stashed = std::mem::replace(
        app.attached_screen_mut(),
        super::super::screen::Screen::new(),
    );
    app.items.open = Some(super::super::items::Open {
        job_id: contract::JobId("j_1".to_owned()),
        stashed: Some(stashed),
        message: None,
    });
    // The attached image fails while swapped: the owner is the stashed
    // screen, not the shown transcript, so settling back keeps the one
    // clickable line with no refetch.
    assert!(reject(&mut app, &id, "no such file.").is_empty());
    assert_eq!(app.notice(), Some("Could not show shot.png: no such file."));
    let owner = contract::SessionId(SESSION.to_owned());
    assert!(
        app.attached_screen()
            .pages()
            .image_failed(&owner, "artifacts/shot.png")
    );
    assert!(
        !app.screen
            .pages()
            .image_failed(&owner, "artifacts/shot.png")
    );
    app.close_item();
    assert!(
        app.screen
            .pages()
            .image_failed(&owner, "artifacts/shot.png")
    );
    app.images_drawn(&drawn(1));
    assert!(app.take_image_out().display.is_empty());
}

#[test]
fn a_delegate_failure_while_swapped_fails_the_shown_transcript() {
    let mut app = inline_app();
    start_fiber_delegate(&mut app, "j_1", DELEGATE);
    let _ = app.open_item(&contract::JobId("j_1".to_owned()));
    app.refresh_image_sizing();
    // The delegate's image folds into the shown transcript and draws
    // under the shown layout's id.
    started_with_image_in(&mut app, DELEGATE, "artifacts/d.png");
    let id = asked(&mut app, 1);
    // The delegate image fails while swapped: its owner is the shown
    // transcript, and the stashed screen stays clean.
    assert!(reject(&mut app, &id, "no such file.").is_empty());
    let owner = contract::SessionId(DELEGATE.to_owned());
    assert!(app.screen.pages().image_failed(&owner, "artifacts/d.png"));
    assert!(
        !app.attached_screen()
            .pages()
            .image_failed(&owner, "artifacts/d.png")
    );
}

#[test]
fn a_kitty_error_for_an_unknown_id_posts_nothing() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    // No fetch is out: the error names no display image.
    app.fail_display_image(7);
    assert_eq!(app.notice(), None);
    assert!(app.take_image_out().items.is_empty());
    // The drawn image still fetches: nothing failed.
    app.images_drawn(&drawn(1));
    assert!(!app.take_image_out().display.is_empty());
}

#[test]
fn forgetting_a_shown_image_deletes_it() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    let id = asked(&mut app, 1);
    assert!(app.image_answered(&id, Some(&accepted(&id, "QUJD", "image/png"))));
    assert!(!app.take_image_out().items.is_empty());
    // Attaching a new session deletes the shown image before its id
    // returns, and drops the old fetch.
    app.attach(contract::SessionId("s_bbbbbbbbbbbbbbbbbbbb".to_owned()));
    // The shown image's delete goes out before the next session draws,
    // under its own id (`docs/tui.md`, "Images"): the session change
    // deletes the previous session's placements.
    let deletes = app.take_image_deletes();
    assert_eq!(deletes.len(), 1);
    assert_eq!(deletes[0].id, 1);
    assert_eq!(deletes[0].bytes, crate::graphics::delete(1));
    assert!(app.take_image_out().items.is_empty());
}

#[test]
fn forgetting_without_a_shown_image_deletes_nothing() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    asked(&mut app, 1);
    // Asked but never shown: nothing reached the terminal.
    app.attach(contract::SessionId("s_bbbbbbbbbbbbbbbbbbbb".to_owned()));
    assert!(app.take_image_deletes().is_empty());
    assert!(app.take_image_out().items.is_empty());
}

#[test]
fn forgetting_purges_queued_payloads_and_takes_no_new_ones() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    let id = asked(&mut app, 1);
    assert!(app.image_answered(&id, Some(&accepted(&id, "QUJD", "image/png"))));
    assert!(!app.take_image_out().items.is_empty());
    // The session changes: the purge goes before any later item, and the
    // forgotten transmit never leaves the queue.
    app.attach(contract::SessionId("s_bbbbbbbbbbbbbbbbbbbb".to_owned()));
    let out = app.take_image_out();
    assert!(out.purge);
    assert!(out.items.is_empty());
    // The purge is one compaction: the next drain carries nothing.
    let out = app.take_image_out();
    assert!(!out.purge);
    assert!(out.items.is_empty());
}

#[test]
fn handover_keeps_retained_and_reasks_dropped() {
    let mut app = inline_app();
    ancestor_image(&mut app, "artifacts/old.png");
    started_with_image(&mut app, "artifacts/shot.png");
    app.images_drawn(&[drawn(1), drawn(2)].concat());
    let out = app.take_image_out();
    let old = command_for(&out.display, "artifacts/old.png");
    let shot = command_for(&out.display, "artifacts/shot.png");
    assert!(app.image_answered(&old, Some(&accepted(&old, "QUJD", "image/png"))));
    assert!(app.image_answered(&shot, Some(&accepted(&shot, "QUJD", "image/png"))));
    assert!(!app.take_image_out().items.is_empty());
    // The writer still holds the ancestor's image: it stays shown and is
    // sent again whole, while the dropped image goes back to asked with a
    // fresh request, even though no frame drew it again (`docs/tui.md`,
    // "Images"): handing the terminal over sends every on-screen image
    // again whole.
    let kept = image_id(&app, OTHER, "artifacts/old.png");
    app.images_after_handover(vec![kept]);
    let out = app.take_image_out();
    assert_eq!(out.display.len(), 1);
    let value: Value =
        serde_json::from_str(&out.display[0]).unwrap_or_else(|err| panic!("a line: {err}"));
    assert_eq!(
        value.get("args"),
        Some(&json!({"session": SESSION, "path": "artifacts/shot.png"}))
    );
    // A redraw still finds the retained image shown and asks nothing for
    // it, while the re-asked image fetches once.
    app.images_drawn(&drawn(kept));
    assert!(app.take_image_out().display.is_empty());
}

#[test]
fn handover_with_nothing_retained_reasks_every_shown_image() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    let id = asked(&mut app, 1);
    assert!(app.image_answered(&id, Some(&accepted(&id, "QUJD", "image/png"))));
    assert!(!app.take_image_out().items.is_empty());
    // The writer holds nothing: the shown image goes back to asked with a
    // fresh request (`docs/tui.md`, "Images"): handing the terminal over
    // sends every on-screen image again whole.
    app.images_after_handover(Vec::new());
    let out = app.take_image_out();
    assert_eq!(out.display.len(), 1);
    let value: Value =
        serde_json::from_str(&out.display[0]).unwrap_or_else(|err| panic!("a line: {err}"));
    assert_eq!(value.get("command"), Some(&json!("read_file")));
    assert_eq!(
        value.get("args"),
        Some(&json!({"session": SESSION, "path": "artifacts/shot.png"}))
    );
}

/// A handover re-ask registers exactly one tag for its new id: the
/// settled old id stays tagless, and the new id's answer transmits.
#[test]
fn a_handover_reask_registers_one_tag_for_its_new_id() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    let id = asked(&mut app, 1);
    assert!(app.image_answered(&id, Some(&accepted(&id, "QUJD", "image/png"))));
    assert!(!app.take_image_out().items.is_empty());
    app.images_after_handover(Vec::new());
    let out = app.take_image_out();
    assert_eq!(out.display.len(), 1);
    let value: Value =
        serde_json::from_str(&out.display[0]).unwrap_or_else(|err| panic!("a line: {err}"));
    let new_id = value["id"]
        .as_str()
        .unwrap_or_else(|| panic!("the re-ask has an id"));
    assert_ne!(new_id, id);
    assert_eq!(
        app.outbox.waiting(new_id),
        Some(crate::app::Waiting::ImageDisplay {
            session: SESSION.to_owned(),
            path: "artifacts/shot.png".to_owned(),
        })
    );
    assert_eq!(app.outbox.waiting(&id), None);
    assert!(app.image_answered(new_id, Some(&accepted(new_id, "QUJD", "image/png"))));
    assert!(!app.take_image_out().items.is_empty());
}

/// A draw after the sizing dropped a transmit re-asks with exactly one
/// tag for its new id: the answer transmits under the new id.
#[test]
fn a_redraw_after_a_dropped_transmit_reasks_with_one_tag() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    let id = asked(&mut app, 1);
    // The answer lands while the sizing is text: the transmit drops, the
    // entry with it, and the tag settles with no notice.
    app.attached_screen_mut().pages_mut().set_flat(true);
    app.refresh_image_sizing();
    assert!(app.image_answered(&id, Some(&accepted(&id, "QUJD", "image/png"))));
    assert!(app.take_image_out().items.is_empty());
    assert_eq!(app.outbox.waiting(&id), None);
    // Inline again, the next draw re-asks once with a fresh id and tag.
    app.attached_screen_mut().pages_mut().set_flat(false);
    app.refresh_image_sizing();
    app.images_drawn(&drawn(1));
    let out = app.take_image_out();
    assert_eq!(out.display.len(), 1);
    let value: Value =
        serde_json::from_str(&out.display[0]).unwrap_or_else(|err| panic!("a line: {err}"));
    let new_id = value["id"]
        .as_str()
        .unwrap_or_else(|| panic!("the re-ask has an id"));
    assert_ne!(new_id, id);
    assert_eq!(
        app.outbox.waiting(new_id),
        Some(crate::app::Waiting::ImageDisplay {
            session: SESSION.to_owned(),
            path: "artifacts/shot.png".to_owned(),
        })
    );
    assert!(app.image_answered(new_id, Some(&accepted(new_id, "QUJD", "image/png"))));
    assert!(!app.take_image_out().items.is_empty());
}

#[test]
fn a_non_png_draw_asks_for_no_bytes() {
    let mut app = inline_app();
    app.on_line(Line::Session({
        let mut test_value = crate::app::testkit::envelope("", "", serde_json::json!({}));
        test_value.kind = contract::events::EventKind::TurnStarted;
        test_value.session_id = contract::SessionId(SESSION.to_owned());
        test_value.ts = 0;
        test_value.schema_version = contract::SCHEMA_VERSION;
        test_value.turn_id = None;
        test_value.action_id = None;
        test_value.seq = None;
        test_value.payload = json!({"input": [{
            "type": "message", "source": "driver",
            "content": [
                {"type": "image", "path": "artifacts/shot.jpg",
                    "mime_type": "image/jpeg",
                    "width": 1280, "height": 800},
            ],
        }]})
        .as_object()
        .cloned()
        .unwrap_or_default();
        test_value
    }));
    app.images_drawn(&drawn(1));
    assert!(app.take_image_out().display.is_empty());
}

/// An app with inline images and the converter's executable path, so a
/// stored JPEG or WebP converts before Kitty transmission.
fn converting_app() -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_size(60, 24);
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
        test_value.inline_images = true;
        test_value.fiber = Some(PathBuf::from("/fiber"));
        test_value
    });
    app.on_line(Line::Hub(contract::HubLine {
        kind: contract::HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }));
    app.set_graphics();
    app.attach(contract::SessionId(SESSION.to_owned()));
    app
}

/// Folds a turn on `session` whose prompt carried a JPEG image at `path`.
fn started_with_jpeg_in(app: &mut App, session: &str, path: &str) {
    app.on_line(Line::Session({
        let mut test_value = crate::app::testkit::envelope("", "", serde_json::json!({}));
        test_value.kind = contract::events::EventKind::TurnStarted;
        test_value.session_id = contract::SessionId(session.to_owned());
        test_value.ts = 0;
        test_value.schema_version = contract::SCHEMA_VERSION;
        test_value.turn_id = None;
        test_value.action_id = None;
        test_value.seq = None;
        test_value.payload = json!({"input": [{
            "type": "message", "source": "driver",
            "content": [
                {"type": "text", "text": "look"},
                {"type": "image", "path": path,
                    "mime_type": "image/jpeg",
                    "width": 1280, "height": 800},
            ],
        }]})
        .as_object()
        .cloned()
        .unwrap_or_default();
        test_value
    }));
}

/// Folds a turn whose prompt carried a JPEG image at `path`.
fn started_with_jpeg(app: &mut App, path: &str) {
    started_with_jpeg_in(app, SESSION, path);
}

#[test]
fn sizing_carries_no_converter_without_an_executable() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    assert_eq!(
        app.screen.pages().image_sizing(),
        crate::image::Sizing::Inline {
            cell: (10, 20),
            converts: false
        }
    );
}

#[test]
fn sizing_carries_the_converter_with_an_executable() {
    let mut app = converting_app();
    started_with_image(&mut app, "artifacts/shot.png");
    assert_eq!(
        app.screen.pages().image_sizing(),
        crate::image::Sizing::Inline {
            cell: (10, 20),
            converts: true
        }
    );
}

#[test]
fn a_jpeg_draw_asks_for_its_bytes_when_converting() {
    let mut app = converting_app();
    started_with_jpeg(&mut app, "artifacts/shot.jpg");
    app.images_drawn(&drawn(1));
    let out = app.take_image_out();
    assert!(!out.display.is_empty());
    let value: Value =
        serde_json::from_str(&out.display[0]).unwrap_or_else(|err| panic!("a line: {err}"));
    assert_eq!(value.get("command"), Some(&json!("read_file")));
    assert_eq!(
        value.get("args"),
        Some(&json!({"session": SESSION, "path": "artifacts/shot.jpg"}))
    );
}

#[test]
fn a_jpeg_answer_queues_a_conversion_not_a_transmit() {
    use base64::Engine as _;
    let mut app = converting_app();
    started_with_jpeg(&mut app, "artifacts/shot.jpg");
    let id = asked(&mut app, 1);
    let bytes = base64::engine::general_purpose::STANDARD.encode(b"jpeg-bytes");
    assert!(app.image_answered(&id, Some(&accepted(&id, &bytes, "image/jpeg"))));
    // No transmit yet: the conversion worker runs first.
    assert!(app.take_image_out().items.is_empty());
    assert_eq!(app.notice(), None);
    // The queue holds the answer's base64 until the child starts.
    assert_eq!(app.images.convert_queue.len(), 1);
    let convert = app.take_next_convert().expect("the queued conversion");
    assert_eq!(
        (convert.generation, convert.id, convert.data),
        (app.images.generation, 1, bytes)
    );
    assert!(app.images.convert_busy);
    assert!(app.take_next_convert().is_none());
}

#[test]
fn a_duplicate_jpeg_answer_starts_no_second_conversion() {
    use base64::Engine as _;
    let mut app = converting_app();
    started_with_jpeg(&mut app, "artifacts/shot.jpg");
    let id = asked(&mut app, 1);
    let bytes = base64::engine::general_purpose::STANDARD.encode(b"jpeg-bytes");
    let answer = accepted(&id, &bytes, "image/jpeg");
    assert!(app.image_answered(&id, Some(&answer)));
    // The duplicate answer takes the untagged path: its tag settled with
    // the first answer, so it queues nothing more.
    assert!(!app.image_answered(&id, Some(&answer)));
    assert_eq!(app.images.convert_queue.len(), 1);
    assert_eq!(app.notice(), None);
}

#[test]
fn one_conversion_runs_at_a_time_and_the_next_starts_when_one_ends() {
    let mut app = converting_app();
    started_with_jpeg(&mut app, "artifacts/shot.jpg");
    started_with_jpeg(&mut app, "artifacts/old.jpg");
    app.images_drawn(&[drawn(1), drawn(2)].concat());
    let out = app.take_image_out();
    assert!(!out.display.is_empty());
    let first = command_for(&out.display, "artifacts/shot.jpg");
    let second = command_for(&out.display, "artifacts/old.jpg");
    assert!(app.image_answered(&first, Some(&accepted(&first, "QUJD", "image/jpeg"))));
    assert!(app.image_answered(&second, Some(&accepted(&second, "QUJD", "image/jpeg"))));
    assert_eq!(app.images.convert_queue.len(), 2);
    let convert = app.take_next_convert().expect("the first conversion");
    assert_eq!(convert.id, 1);
    // While the first child runs, the second waits.
    assert!(app.take_next_convert().is_none());
    app.image_converted(app.images.generation, 1, Ok("QUJD".to_owned()));
    let kitty = String::from_utf8(kitty_bytes(&app.take_image_out())).expect("escapes are text");
    assert!(
        kitty.contains("Ga=t,f=100,i=1,"),
        "the converted PNG transmits: {kitty:?}"
    );
    // The slot freed, so the next queued conversion starts.
    let convert = app.take_next_convert().expect("the second conversion");
    assert_eq!(convert.id, 2);
    app.image_converted(app.images.generation, 2, Ok("QUJD".to_owned()));
    assert!(!app.take_image_out().items.is_empty());
    assert!(!app.images.convert_busy);
}

#[test]
fn a_conversion_failure_fails_the_image_and_frees_the_slot() {
    let mut app = converting_app();
    started_with_jpeg(&mut app, "artifacts/shot.jpg");
    let id = asked(&mut app, 1);
    assert!(app.image_answered(&id, Some(&accepted(&id, "QUJD", "image/jpeg"))));
    assert!(app.take_next_convert().is_some());
    app.image_converted(
        app.images.generation,
        1,
        Err("the child refused".to_owned()),
    );
    assert_eq!(
        app.notice(),
        Some("Could not show shot.jpg: the child refused.")
    );
    assert!(app.take_image_out().items.is_empty());
    assert!(!app.images.convert_busy);
    assert!(app.images.convert_queue.is_empty());
    // A failed conversion is not asked for again while its session's
    // layout lives.
    app.images_drawn(&drawn(1));
    assert!(app.take_image_out().display.is_empty());
}

#[test]
fn a_late_rejection_cannot_fail_a_converting_image() {
    let mut app = converting_app();
    started_with_jpeg(&mut app, "artifacts/shot.jpg");
    let id = asked(&mut app, 1);
    assert!(app.image_answered(&id, Some(&accepted(&id, "QUJD", "image/jpeg"))));
    // The rejection lands on a converting image: it changes nothing.
    assert!(reject(&mut app, &id, "gone.").is_empty());
    assert_eq!(app.notice(), None);
    assert!(
        app.images
            .display
            .values()
            .any(|display| display.id == 1 && display.state == super::DisplayState::Converting)
    );
    // The worker's completion still decides.
    app.image_converted(app.images.generation, 1, Ok("QUJD".to_owned()));
    assert!(!app.take_image_out().items.is_empty());
}

#[test]
fn a_session_change_drops_the_queue_but_keeps_the_slot_busy() {
    let mut app = converting_app();
    started_with_jpeg(&mut app, "artifacts/shot.jpg");
    let id = asked(&mut app, 1);
    assert!(app.image_answered(&id, Some(&accepted(&id, "QUJD", "image/jpeg"))));
    let generation = app.images.generation;
    assert!(app.take_next_convert().is_some());
    // The session changes while the child runs: the queued request goes,
    // but the running child keeps the slot until its completion frees it.
    app.attach(contract::SessionId(OTHER.to_owned()));
    assert!(app.images.convert_queue.is_empty());
    assert!(app.images.convert_busy);
    assert!(app.take_next_convert().is_none());
    app.image_converted(generation, 1, Ok("QUJD".to_owned()));
    assert!(!app.images.convert_busy);
    assert!(app.take_image_out().items.is_empty());
    assert_eq!(app.notice(), None);
}

#[test]
fn a_completion_from_an_earlier_session_frees_the_slot_but_touches_nothing() {
    let mut app = converting_app();
    started_with_jpeg(&mut app, "artifacts/shot.jpg");
    let id = asked(&mut app, 1);
    assert!(app.image_answered(&id, Some(&accepted(&id, "QUJD", "image/jpeg"))));
    let generation = app.images.generation;
    assert!(app.take_next_convert().is_some());
    // Session B holds its own JPEG under its own id and answers while
    // A's child still runs.
    app.attach(contract::SessionId(OTHER.to_owned()));
    started_with_jpeg_in(&mut app, OTHER, "artifacts/next.jpg");
    let next = image_id(&app, OTHER, "artifacts/next.jpg");
    app.images_drawn(&drawn(next));
    let out = app.take_image_out();
    let command = command_for(&out.display, "artifacts/next.jpg");
    assert!(!command.is_empty(), "the new image asks");
    assert!(app.image_answered(&command, Some(&accepted(&command, "QUJD", "image/jpeg"))));
    // A's completion frees the slot but transmits nothing: B's entry
    // stays converting-queued, and B's child starts next.
    app.image_converted(generation, 1, Ok("QUJD".to_owned()));
    assert!(!app.images.convert_busy);
    assert!(app.take_image_out().items.is_empty());
    assert_eq!(app.notice(), None);
    assert!(
        app.images
            .display
            .values()
            .any(|display| display.id == next && display.state == super::DisplayState::Converting)
    );
    let convert = app.take_next_convert().expect("B's conversion starts");
    assert_eq!(convert.id, next);
}

#[test]
fn a_completion_for_a_retired_generation_posts_nothing() {
    let mut app = converting_app();
    started_with_jpeg(&mut app, "artifacts/shot.jpg");
    let id = asked(&mut app, 1);
    assert!(app.image_answered(&id, Some(&accepted(&id, "QUJD", "image/jpeg"))));
    let generation = app.images.generation;
    assert!(app.take_next_convert().is_some());
    app.images.generation = generation.saturating_add(1);
    app.image_converted(generation, 1, Ok("QUJD".to_owned()));
    assert!(!app.images.convert_busy);
    assert!(app.take_image_out().items.is_empty());
    assert_eq!(app.notice(), None);
}

#[test]
fn the_image_tags_are_the_only_record() {
    use crate::app::Waiting;
    // A viewer fetch: the tag carries the view's id, session and path,
    // and settling it out of band sends its answer down the untagged path.
    let mut app = app();
    started_with_image(&mut app, "picture.png");
    let request: Value = serde_json::from_str(&click(&mut app)).unwrap();
    let id = request["id"].as_str().unwrap();
    assert_eq!(
        app.outbox.waiting(id),
        Some(Waiting::ImageFetch {
            id: 1,
            session: SESSION.to_owned(),
            path: "picture.png".to_owned(),
        })
    );
    app.outbox.settled(id);
    assert!(!app.image_answered(id, Some(&json!({"data":"bytes"}))));
    assert!(!app.image_rejected(id, "image refused"));
    assert!(app.take_image_views().is_empty());
    assert_eq!(app.notice(), None);

    // A display fetch: the same, keyed by its session and path.
    let mut app = inline_app();
    started_with_image(&mut app, "picture.png");
    let id = asked(&mut app, 1);
    assert_eq!(
        app.outbox.waiting(&id),
        Some(Waiting::ImageDisplay {
            session: SESSION.to_owned(),
            path: "picture.png".to_owned(),
        })
    );
    app.outbox.settled(&id);
    assert!(!app.image_answered(&id, Some(&accepted(&id, "QUJD", "image/png"))));
    assert!(app.take_image_out().items.is_empty());
}

#[test]
fn a_viewer_dedupe_comes_from_the_tag() {
    let mut app = app();
    started_with_image(&mut app, "picture.png");
    let first: Value = serde_json::from_str(&click(&mut app)).unwrap();
    // A second open of the same file while its fetch is out sends nothing.
    assert_eq!(app.view_image(1), Effect::None);
    // The tag settles out of band: the file is asked for again.
    app.outbox.settled(first["id"].as_str().unwrap());
    let again: Value = serde_json::from_str(&click(&mut app)).unwrap();
    assert_ne!(again["id"], first["id"]);
}

#[test]
fn a_late_display_answer_under_an_old_id_after_a_reask_changes_nothing() {
    use crate::app::Waiting;
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    let id = asked(&mut app, 1);
    assert!(app.image_answered(&id, Some(&accepted(&id, "QUJD", "image/png"))));
    assert!(!app.take_image_out().items.is_empty());
    // An earlier ask of the same file still holds its tag when a handover
    // asks again.
    app.outbox.wait(
        "c_old",
        Waiting::ImageDisplay {
            session: SESSION.to_owned(),
            path: "artifacts/shot.png".to_owned(),
        },
    );
    app.images_after_handover(Vec::new());
    let out = app.take_image_out();
    assert_eq!(out.display.len(), 1);
    let request: Value = serde_json::from_str(&out.display[0]).unwrap();
    let new_id = request["id"].as_str().unwrap();
    assert_eq!(app.outbox.waiting("c_old"), None);
    // The old id's answer matches nothing; the new id's still transmits.
    assert!(!app.image_answered("c_old", Some(&accepted("c_old", "QUJD", "image/png"))));
    assert!(app.take_image_out().items.is_empty());
    assert!(app.image_answered(new_id, Some(&accepted(new_id, "QUJD", "image/png"))));
    assert!(!app.take_image_out().items.is_empty());
}

#[test]
fn a_click_after_a_disconnect_makes_a_fresh_viewer_request() {
    let mut app = app();
    started_with_image(&mut app, "picture.png");
    let first: Value = serde_json::from_str(&click(&mut app)).unwrap();
    let first_id = first["id"].as_str().unwrap();
    app.images_disconnected();
    assert_eq!(app.outbox.waiting(first_id), None);
    // Drawing the image asks nothing: a viewer open is a click.
    app.images_drawn(&drawn(1));
    assert!(app.take_image_out().display.is_empty());
    // Another click sends a new `read_file` under a new id.
    let again: Value = serde_json::from_str(&click(&mut app)).unwrap();
    assert_eq!(again["command"], "read_file");
    assert_ne!(again["id"].as_str().unwrap(), first_id);
    // The old id's late answer opens nothing.
    assert!(!app.image_answered(first_id, Some(&json!({"data":"bytes"}))));
    assert!(app.take_image_views().is_empty());
}

#[test]
fn a_redraw_reask_settles_the_old_tag_of_its_key() {
    let mut app = inline_app();
    started_with_image(&mut app, "artifacts/shot.png");
    let id = asked(&mut app, 1);
    app.attached_screen_mut().pages_mut().set_flat(true);
    app.refresh_image_sizing();
    assert!(app.image_answered(&id, Some(&accepted(&id, "QUJD", "image/png"))));
    // An earlier ask of the same file still holds its tag when the next
    // draw asks again.
    app.outbox.wait(
        "c_old",
        crate::app::Waiting::ImageDisplay {
            session: SESSION.to_owned(),
            path: "artifacts/shot.png".to_owned(),
        },
    );
    app.attached_screen_mut().pages_mut().set_flat(false);
    app.refresh_image_sizing();
    app.images_drawn(&drawn(1));
    assert_eq!(app.take_image_out().display.len(), 1);
    assert_eq!(app.outbox.waiting("c_old"), None);
}
