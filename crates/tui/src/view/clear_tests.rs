//! The clear overlay's drawing: the title, the dim wait line, the
//! choices with Enter's focused, and their clicks.

use super::draw;
use crate::app::{App, Effect};
use crate::home::Launch;
use crate::keys::{Button, Key, Mouse, MouseKind};
use crate::link::Line;
use crate::mouse::{Pointer, TargetId};
use contract::clock::Clock;
use contract::{HubEventKind, events::EventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use std::path::PathBuf;

/// An app on home at `width` by `height`, attached to `session`.
fn home(width: u16, height: u16, session: &str) -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home({
        let mut __fiber_test_value = crate::app::testkit::launch();
        __fiber_test_value = Default::default();
        __fiber_test_value.location = crate::LaunchLocation::Local {
            workspace: PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        };
        __fiber_test_value.hover = true;
        __fiber_test_value.version = "0.0.1".to_owned();
        __fiber_test_value.model = None;
        __fiber_test_value.thinking = None;
        __fiber_test_value.logo_glyph = "⌇".to_owned();
        __fiber_test_value.keys = crate::KeysSetup::default();
        __fiber_test_value.rail_share = 15.0;
        __fiber_test_value.panel_share = 21.0;
        __fiber_test_value.panel_cards = Vec::new();
        __fiber_test_value
    });
    app.set_size(width, height);
    app.on_line(Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }));
    app.attach(contract::SessionId(session.to_owned()));
    app
}

/// A `session_status` for `session` waiting on an approval.
fn waiting(session: &str) -> Line {
    Line::Session({
        let mut __fiber_test_value = crate::app::testkit::envelope("", "", serde_json::json!({}));
        __fiber_test_value.kind = EventKind::SessionStatus;
        __fiber_test_value.session_id = contract::SessionId(session.to_owned());
        __fiber_test_value.ts = 0;
        __fiber_test_value.schema_version = contract::SCHEMA_VERSION;
        __fiber_test_value.turn_id = None;
        __fiber_test_value.action_id = None;
        __fiber_test_value.seq = None;
        __fiber_test_value.payload = serde_json::json!({
            "name": "review #688", "workspace": "/w", "project": "-w",
            "state": "waiting",
            "waiting": {"request_id": "r_1", "kind": "approval",
                "summary": "npm test"},
            "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2},
                "cost": 0.0, "subscription_cost": 0.0},
            "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
        })
        .as_object()
        .cloned()
        .unwrap_or_default();
        __fiber_test_value
    })
}

/// Types `text`, then Enter.
fn enter(app: &mut App, text: &str) {
    let now = fakes::clock::FakeClock::new().now();
    for ch in text.chars() {
        let _ = app.on_key(Key::Char(ch), now);
    }
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
}

/// Renders `app` at `width` by `height` as text.
fn screen(app: &App, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    crate::view::text(&buf)
}

/// The drawn rows of `buf`, and whether each non-blank cell is `modifier`.
fn row_text(buf: &Buffer, y: u16, width: u16) -> String {
    (0..width)
        .map(|x| buf[(x, y)].symbol().to_owned())
        .collect()
}

/// Enter is the single focused choice (`docs/tui.md`, "Clearing").
#[test]
fn clear_names_the_approval_wait_with_enter_barred() {
    let mut app = home(80, 24, "s_aaaaaaaaaaaaaaaa");
    app.on_line(waiting("s_aaaaaaaaaaaaaaaa"));
    enter(&mut app, "/clear");
    assert!(app.clear_open());
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    draw(&app, area, &mut buf, &mut Vec::new());
    let shown = crate::view::text(&buf);
    assert!(shown.contains("Clear"), "{shown}");
    assert!(
        shown.contains("review #688 waits on an approval."),
        "{shown}"
    );
    assert!(shown.contains("clear anyway"), "{shown}");
    assert!(shown.contains("stay"), "{shown}");
    assert!(shown.contains("click a choice"), "{shown}");
    // The wait line stays dim.
    let wait = (0..24)
        .map(|y| row_text(&buf, y, 80))
        .find(|row| row.contains("waits on an approval"))
        .expect("the wait line draws");
    let y = (0..24)
        .find(|y| row_text(&buf, *y, 80).contains("waits on an approval"))
        .expect("the wait line draws");
    assert!(
        (0..80)
            .filter(|x| buf[(*x, y)].symbol() != " ")
            .all(|x| buf[(x, y)].modifier.contains(Modifier::DIM)),
        "{wait}"
    );
    // Exactly one row keeps the bar: Enter's, reading bold; the other
    // choice reads dim.
    let mut barred = 0;
    for y in 0..24 {
        let row = row_text(&buf, y, 80);
        if row.contains("› ") {
            barred += 1;
            assert!(row.contains("Enter"), "{row}");
            assert!(row.contains("clear anyway"), "{row}");
            assert!(
                (0..80)
                    .filter(|x| buf[(*x, y)].symbol() != " ")
                    .all(|x| buf[(x, y)].modifier.contains(Modifier::BOLD)),
                "{row}"
            );
        }
        if row.contains("Esc") && row.contains("stay") {
            assert!(!row.contains("› "), "{row}");
            let at = row.find("stay").expect("the stay label");
            assert!(
                (u16::try_from(at).unwrap_or(u16::MAX)
                    ..u16::try_from(at + "stay".len()).unwrap_or(0))
                    .all(|x| buf[(x, y)].modifier.contains(Modifier::DIM)),
                "{row}"
            );
        }
    }
    assert_eq!(barred, 1);
}

/// Clicking the drawn clear choice routes through its screen coordinates
/// and sends the staged start.
#[test]
fn clear_choice_click_uses_the_drawn_screen_target() {
    let session = "s_aaaaaaaaaaaaaaaa";
    let mut app = home(80, 24, session);
    app.on_line(waiting(session));
    enter(&mut app, "/clear");
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    draw(&app, area, &mut buf, &mut targets);
    let target = targets
        .iter()
        .find(|target| {
            target.id == TargetId::Home(crate::home::Spot::Clear(crate::home::ClearChoice::Clear))
        })
        .copied()
        .unwrap_or_else(|| panic!("the drawn clear choice has a target"));
    let mouse = Mouse {
        kind: MouseKind::Press(Button::Left),
        col: target.rect.x + target.rect.width / 2,
        row: target.rect.y + target.rect.height / 2,
    };
    let mut pointer = Pointer::default();
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(
        app.on_mouse(&mouse, &targets, &mut pointer, true, now),
        Effect::None
    );
    let effect = app.on_mouse(
        &Mouse {
            kind: MouseKind::Release,
            ..mouse
        },
        &targets,
        &mut pointer,
        true,
        now,
    );
    let Effect::SendTracked(sents) = effect else {
        panic!("clicking clear sends the start");
    };
    assert!(sents[0].line.contains("\"command\":\"start\""));
    assert!(!app.clear_open());
}

#[test]
fn clear_draws_over_the_session_screen() {
    let mut app = home(160, 48, "s_aaaaaaaaaaaaaaaa");
    app.on_line(waiting("s_aaaaaaaaaaaaaaaa"));
    enter(&mut app, "/clear");
    let shown = screen(&app, 160, 48);
    assert!(shown.contains("Clear"), "{shown}");
    assert!(
        shown.contains("review #688 waits on an approval."),
        "{shown}"
    );
}

/// A drag over the Clear question selects its visible wait text and
/// copies it on release through the full-screen renderer.
#[test]
fn clear_wait_text_can_be_drag_selected_and_copied() {
    let session = "s_aaaaaaaaaaaaaaaa";
    let mut app = home(80, 24, session);
    app.on_line(waiting(session));
    enter(&mut app, "/clear");

    let area = Rect::new(0, 0, 80, 24);
    let text = "review #688 waits on an approval.";
    let mut initial = Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut initial, None);
    let row = (0..24)
        .find(|y| row_text(&initial, *y, 80).contains(text))
        .expect("the Clear wait text is drawn");
    let line = row_text(&initial, row, 80);
    let col =
        u16::try_from(line.find(text).expect("the wait text column")).expect("a screen column");
    let end = col.saturating_add(u16::try_from(text.len()).expect("text width")) - 1;
    let now = fakes::clock::FakeClock::new().now();
    let mut pointer = Pointer::default();

    let press = Mouse {
        kind: MouseKind::Press(Button::Left),
        col,
        row,
    };
    assert_eq!(
        app.on_mouse(&press, &targets, &mut pointer, true, now),
        Effect::None
    );
    let drag = Mouse {
        kind: MouseKind::Drag(Button::Left),
        col: end,
        row,
    };
    assert_eq!(
        app.on_mouse(&drag, &targets, &mut pointer, true, now),
        Effect::None
    );

    let mut selected = Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut selected, None);
    assert_eq!(
        selected[(col, row)].bg,
        crate::theme::Role::Selection.color(),
        "the full-screen Clear renderer paints the selected wait text"
    );
    assert_eq!(
        app.on_mouse(
            &Mouse {
                kind: MouseKind::Release,
                ..drag
            },
            &targets,
            &mut pointer,
            true,
            now,
        ),
        Effect::Copy(text.to_owned())
    );
}
