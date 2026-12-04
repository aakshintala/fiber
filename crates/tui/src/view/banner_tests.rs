//! The reconnect banner: above the steering queue, and cut at the column.

use std::path::PathBuf;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::{Value, json};

use crate::app::App;
use crate::link::Line;
use contract::{HubEventKind, events::EventKind};

const S_A: &str = "s_aaaaaaaaaaaaaaaa";

/// A session line of `kind`.
fn session_line(kind: &str, payload: Value) -> Line {
    Line::Session({
        let mut test_value = crate::app::testkit::envelope("", "", serde_json::json!({}));
        test_value.kind = EventKind::from_name(kind);
        test_value.session_id = contract::SessionId(S_A.to_owned());
        test_value.ts = 0;
        test_value.schema_version = contract::SCHEMA_VERSION;
        test_value.turn_id = None;
        test_value.action_id = None;
        test_value.seq = None;
        test_value.payload = payload.as_object().cloned().unwrap_or_default();
        test_value
    })
}

/// An app attached at `width` by 12 in a turn with two steering rows,
/// whose connection dropped once.
fn dropped(width: u16) -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.on_line(Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }));
    app.attach(contract::SessionId(S_A.to_owned()));
    app.set_size(width, 12);
    app.on_line(session_line(
        "turn_started",
        json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": "hi"}]}]}),
    ));
    app.on_line(session_line(
        "steering_queue",
        json!({"messages": [
            {"content": [{"type": "text", "text": "use the parser"}], "source": "driver", "command_id": "c_1"},
            {"content": [{"type": "text", "text": "and test it"}], "source": "driver", "command_id": "c_2"},
        ]}),
    ));
    app.disconnected();
    app.next_retry();
    app
}

/// The screen's text at `width` by 12.
fn screen(app: &App, width: u16) -> String {
    let area = Rect::new(0, 0, width, 12);
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    crate::view::text(&buf)
}

#[test]
fn banner_above_the_steering_queue() {
    let app = dropped(60);
    insta::assert_snapshot!("banner_above_the_steering_queue", screen(&app, 60));
}

/// The input box, the steering queue and the banner drawn into a column
/// `width` wide, as the screen's draw stacks them: the column is narrower
/// than the screen's floor, so the screen cannot hold it.
fn column(app: &App, width: u16) -> String {
    let area = Rect::new(0, 0, width, 12);
    let mut buf = Buffer::empty(area);
    let mut bottom = area.bottom();
    let mut targets = Vec::new();
    crate::view::input_box::draw(app, area, &mut bottom, &mut buf, &mut targets);
    crate::view::steering_queue::draw(app, area, &mut bottom, &mut buf, &mut targets);
    super::draw(app, area, &mut buf, &mut bottom);
    crate::view::text(&buf)
}

#[test]
fn banner_cut_at_the_column() {
    let app = dropped(60);
    insta::assert_snapshot!("banner_cut_at_the_column", column(&app, 24));
}
