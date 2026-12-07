//! Tests for the repository offer's state.

use contract::events::OfferDecision;
use contract::{Envelope, SessionId};
use contract::{HubEventKind, events::EventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line as TextLine, Span};
use serde_json::{Value, json};
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use super::{HINT, Offer, OfferKey, Row, Spot, TUI_FILES};
use crate::app::{App, Effect};
use crate::ext::tests::{click_span, raw};
use crate::ext::{
    Decision, Input as RendererInput, KeyOutcome, RawSpan, Renderer, SessionCtx, ValueInput,
};
use crate::keys::{Button, Edit, Key, Mouse, MouseKind};
use crate::link::Line;
use crate::mouse::{Pointer, Target, TargetId};
use crate::theme::{Role, style};

const SESSION: &str = "s_aaaaaaaaaaaaaaaa";

/// One envelope of `kind` from [`SESSION`].
fn envelope(kind: &str, payload: Value) -> Envelope {
    crate::app::testkit::envelope_with_metadata(
        EventKind::from_name(kind),
        SessionId(SESSION.to_owned()),
        0,
        None,
        None,
        None,
        payload.as_object().cloned().unwrap_or_default(),
    )
}

/// An offer `id` of `count` MCP servers named `a`, `b`, ...
fn offered(id: &str, count: u8) -> Envelope {
    let items: Vec<Value> = (0..count)
        .map(|at| {
            let name = char::from(b'a'.saturating_add(at)).to_string();
            json!({"kind": "mcp_server", "name": name, "hash": "h", "required": false,
                "summary": format!("MCP server: {name}")})
        })
        .collect();
    envelope(
        "repository_code_offered",
        json!({"request_id": id, "items": items}),
    )
}

/// A resolution of offer `id`.
fn resolved(id: &str) -> Envelope {
    envelope(
        "repository_code_resolved",
        json!({"request_id": id, "decisions": ["skip"]}),
    )
}

/// An offer holding `count` items under `r_1`.
fn holding(count: u8) -> Offer {
    let mut offer = Offer::default();
    offer.fold(&offered("r_1", count));
    offer
}

/// An offer of `items` under `r_1`.
fn with_items(items: Value) -> Offer {
    let mut offer = Offer::default();
    offer.fold(&envelope(
        "repository_code_offered",
        json!({"request_id": "r_1", "items": items}),
    ));
    offer
}

/// One item of `kind` named `name`, with `version`, `summary` and `diff`.
fn item(kind: &str, name: &str, version: Option<&str>, summary: &str, diff: Option<&str>) -> Value {
    let mut item = json!({"kind": kind, "name": name, "hash": "h",
        "required": false, "summary": summary});
    if let Some(version) = version {
        item["version"] = json!(version);
    }
    if let Some(diff) = diff {
        item["diff"] = json!(diff);
    }
    item
}

#[derive(Debug)]
struct RepositoryOfferSlotRenderer {
    calls: Cell<usize>,
    clicks: Cell<usize>,
    wrong_count: bool,
}

impl RepositoryOfferSlotRenderer {
    fn new(wrong_count: bool) -> Rc<Self> {
        Rc::new(Self {
            calls: Cell::new(0),
            clicks: Cell::new(0),
            wrong_count,
        })
    }
}

impl Renderer for RepositoryOfferSlotRenderer {
    fn name(&self) -> &str {
        "repository-offer-test"
    }

    fn fills(&self, slot: &str) -> bool {
        slot == "repository_offer"
    }

    fn render(
        &self,
        _ctx: &SessionCtx,
        _slot: &str,
        input: &RendererInput<'_>,
        width: u16,
        builtin: &dyn Fn(&RendererInput<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> Decision {
        self.calls.set(self.calls.get().saturating_add(1));
        let RendererInput::RepositoryOffer(ValueInput { value, .. }) = input else {
            panic!("repository_offer slot received {input:?}");
        };
        let mut lines = vec![vec![raw("offer replacement")]; builtin(input, width).len()];
        if self.wrong_count {
            lines.pop();
        } else {
            let choices = value["choices"].as_array().expect("choice table");
            let count = lines.len();
            for (at, choice) in choices.iter().enumerate() {
                let id = choice["id"].as_str().expect("choice id");
                let label = choice["label"].as_str().expect("choice label");
                lines[(at + 1) % count] = vec![click_span(label, id)];
            }
        }
        Decision::Draw {
            extension: self.name().to_owned(),
            lines,
        }
    }

    fn on_click(&self, _ctx: &SessionCtx, _slot: &str, _id: &str) -> KeyOutcome {
        self.clicks.set(self.clicks.get().saturating_add(1));
        KeyOutcome::Handled
    }
}

/// A connected offer app at a short height; long summaries make the
/// built-in scroll offset include wrapped visual rows.
fn slot_offer_app(count: u8, height: u16) -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.on_line(Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }));
    app.attach(SessionId(SESSION.to_owned()));
    app.set_size(81, height);
    let items: Vec<_> = (0..count)
        .map(|at| {
            let name = format!("item-{at}");
            json!({
                "kind": "mcp_server",
                "name": name,
                "hash": "h",
                "required": false,
                "summary": if count > 2 {
                    format!("MCP server {name} has a deliberately long summary that wraps at the current width\nAdditional details for {name}\nA third summary line for {name}")
                } else {
                    format!("MCP server: {name}")
                },
                "files": []
            })
        })
        .collect();
    app.on_line(Line::Session(envelope(
        "repository_code_offered",
        json!({"request_id": "r_1", "items": items}),
    )));
    app
}

fn slot_frame(app: &App, height: u16) -> (Buffer, Vec<Target>) {
    let area = Rect::new(0, 0, 81, height);
    let mut buffer = Buffer::empty(area);
    let targets = crate::view::render(app, area, &mut buffer, None);
    (buffer, targets)
}

fn slot_target(app: &App, targets: &[Target], id: &str) -> Target {
    let area = app.conversation_area();
    let (rows, _) = app.offer_rows(area.width).unwrap();
    let slot = app.offer_draw_only(area.width, false, &rows).unwrap();
    let index = slot.input.value["choices"]
        .as_array()
        .expect("choice table")
        .iter()
        .position(|choice| choice["id"] == id)
        .unwrap_or_else(|| panic!("no offer choice {id:?}"));
    let row = area
        .y
        .saturating_add(u16::try_from(index.saturating_add(1)).unwrap_or(u16::MAX));
    targets
        .iter()
        .find(|target| matches!(target.id, TargetId::Extension(_)) && target.rect.y == row)
        .copied()
        .unwrap_or_else(|| panic!("no offer target for {id:?} at row {row}"))
}

fn slot_offer_input(app: &App) -> Value {
    let area = app.conversation_area();
    let (rows, _) = app.offer_rows(area.width).unwrap();
    app.offer_draw_only(area.width, false, &rows)
        .unwrap()
        .input
        .value
}

/// The text in each projected renderer row.
fn draw_only_texts(lines: &[Vec<RawSpan>]) -> Vec<String> {
    lines
        .iter()
        .map(|line| {
            line.iter().fold(String::new(), |mut text, span| {
                text.push_str(&span.text);
                text
            })
        })
        .collect()
}

/// Each row's spans at `width`: every span's text and style.
fn spans(offer: &Offer, width: u16) -> Vec<Vec<(String, Style)>> {
    offer
        .rows(width)
        .map(|(rows, _)| {
            rows.iter()
                .map(|row| {
                    row.line
                        .spans
                        .iter()
                        .map(|span| (span.content.to_string(), span.style))
                        .collect()
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The dim style the install lines, the footer and the hunk `@@` lines
/// use.
fn dim() -> Style {
    style(Role::Muted)
}

/// Bold on the default colour, as the top row's name and a chosen
/// answer's label draw.
fn bold() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

/// The cursor row's style.
fn secondary() -> Style {
    style(Role::Secondary)
}

/// The swapped views' top-row tint.
fn surface() -> Style {
    Style::new().bg(Role::Surface.color())
}

/// Bold on the `surface` tint, as the top row's name draws.
fn bold_on_surface() -> Style {
    Style::new()
        .add_modifier(Modifier::BOLD)
        .bg(Role::Surface.color())
}

/// Dim on the `surface` tint, as the top row's command draws.
fn dim_on_surface() -> Style {
    style(Role::Muted).bg(Role::Surface.color())
}

/// The production conversation renderer's buffer for an offer with `items`.
fn buffer(items: Value, width: u16) -> Buffer {
    let height = 60;
    let mut app = App::new(PathBuf::from("/w"));
    app.on_line(Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }));
    app.attach(SessionId(SESSION.to_owned()));
    // The screen is one column wider than the conversation: the grip
    // takes column 0, and the buffer returned starts past it.
    app.set_size(width + 1, height);
    app.on_line(Line::Session(envelope(
        "repository_code_offered",
        json!({"request_id": "r_1", "items": items}),
    )));
    assert!(app.offer_open());

    let area = Rect::new(0, 0, width + 1, height);
    let mut screen = Buffer::empty(area);
    crate::view::render(&app, area, &mut screen, None);
    let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
    for y in 0..height {
        for x in 0..width {
            buf[(x, y)] = screen[(x + 1, y)].clone();
        }
    }
    buf
}

/// A buffer row's text, trailing spaces kept.
fn row_text(buf: &Buffer, y: u16, width: u16) -> String {
    (0..width)
        .map(|x| buf[(x, y)].symbol().to_owned())
        .collect::<String>()
}

/// The first rendered row containing `needle`.
fn row_with(buf: &Buffer, needle: &str, width: u16) -> u16 {
    (0..buf.area.height)
        .find(|y| row_text(buf, *y, width).contains(needle))
        .unwrap_or_else(|| panic!("row containing {needle:?} draws"))
}

/// A count as a screen coordinate.
fn col(value: usize) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

/// Presses `key` at 80 columns and `height` rows.
fn press(offer: &mut Offer, key: &Key, height: usize) -> Option<OfferKey> {
    offer.on_key(key, 80, height)
}

/// The reply line answering the offer, parsed.
fn reply(offer: &mut Offer) -> Value {
    let line = offer
        .answer("c_1", &SessionId(SESSION.to_owned()))
        .unwrap_or_default();
    serde_json::from_str(&line).unwrap_or_default()
}

/// The decisions the reply carries.
fn decisions(offer: &mut Offer) -> Value {
    reply(offer)["args"]["decisions"].clone()
}

/// The rows' text at `width`, trailing spaces trimmed.
fn texts(offer: &Offer, width: u16) -> Vec<String> {
    offer
        .rows(width)
        .map(|(rows, _)| {
            rows.iter()
                .map(|row| row.line.to_string().trim_end().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// The top row.
fn top(offer: &Offer) -> usize {
    offer.rows(80).map_or(0, |(_, top)| top)
}

#[test]
fn a_new_offer_is_open() {
    let offer = holding(1);
    assert!(offer.open());
    assert!(!offer.aside());
    assert!(!Offer::default().open());
}

#[test]
fn a_payload_that_does_not_parse_is_skipped() {
    let mut offer = Offer::default();
    offer.fold(&envelope("repository_code_offered", json!({"items": 3})));
    assert!(!offer.open());
}

#[test]
fn a_repeated_offer_keeps_the_choices() {
    let mut offer = holding(2);
    offer.on_edit(&Edit::Left);
    offer.fold(&offered("r_1", 2));
    assert_eq!(decisions(&mut offer), json!(["approve", "skip"]));
}

#[test]
fn a_new_offer_replaces_the_held_one() {
    let mut offer = holding(2);
    offer.on_edit(&Edit::Left);
    offer.fold(&offered("r_2", 1));
    let line = reply(&mut offer);
    assert_eq!(line["command"], "reply");
    assert_eq!(line["session_id"], SESSION);
    assert_eq!(
        line["args"],
        json!({"request_id": "r_2", "decisions": ["skip"]})
    );
}

#[test]
fn its_resolution_closes_the_offer() {
    let mut offer = holding(1);
    offer.fold(&resolved("r_1"));
    assert!(!offer.open());
    assert!(offer.rows(80).is_none());
}

#[test]
fn another_resolution_keeps_it() {
    let mut offer = holding(1);
    offer.fold(&resolved("r_9"));
    assert!(offer.open());
}

#[test]
fn put_aside_closes_it() {
    let mut offer = holding(1);
    offer.put_aside();
    assert!(!offer.open());
    assert!(offer.aside());
    assert!(offer.rows(80).is_none());
    assert_eq!(press(&mut offer, &Key::Down, 20), None);
    assert!(!offer.on_edit(&Edit::Left));
}

#[test]
fn answered_closes_it() {
    let mut offer = holding(1);
    assert!(
        offer
            .answer("c_1", &SessionId(SESSION.to_owned()))
            .is_some()
    );
    assert!(!offer.open());
    assert!(
        offer
            .answer("c_2", &SessionId(SESSION.to_owned()))
            .is_none()
    );
}

#[test]
fn the_badge_skips_it_while_answered() {
    let mut offer = holding(1);
    offer.answer("c_1", &SessionId(SESSION.to_owned()));
    assert!(!offer.aside());
}

#[test]
fn every_item_starts_at_skip() {
    let mut offer = holding(3);
    assert_eq!(decisions(&mut offer), json!(["skip", "skip", "skip"]));
}

#[test]
fn an_offer_of_no_items_sends_an_empty_list() {
    let mut offer = holding(0);
    assert_eq!(press(&mut offer, &Key::Enter, 20), Some(OfferKey::Send));
    assert_eq!(decisions(&mut offer), json!([]));
}

#[test]
fn down_stops_at_send() {
    let mut offer = holding(2);
    for _ in 0..5 {
        press(&mut offer, &Key::Down, 40);
    }
    assert_eq!(press(&mut offer, &Key::Enter, 40), Some(OfferKey::Send));
    press(&mut offer, &Key::Up, 40);
    assert_eq!(press(&mut offer, &Key::Enter, 40), Some(OfferKey::Source));
}

#[test]
// Up/Down wrap past either end (`docs/tui.md`, "Swapped views").
fn arrows_wrap_between_items_and_send() {
    let mut offer = holding(2);
    assert_eq!(press(&mut offer, &Key::Up, 40), Some(OfferKey::Handled));
    assert_eq!(press(&mut offer, &Key::Enter, 40), Some(OfferKey::Send));
    assert_eq!(press(&mut offer, &Key::Down, 40), Some(OfferKey::Handled));
    assert_eq!(press(&mut offer, &Key::Enter, 40), Some(OfferKey::Source));
}

#[test]
fn up_wraps_to_send_and_down_returns_to_the_first_item() {
    let mut offer = holding(2);
    press(&mut offer, &Key::Up, 40);
    press(&mut offer, &Key::Down, 40);
    offer.on_edit(&Edit::Right);
    assert_eq!(decisions(&mut offer), json!(["never", "skip"]));
}

#[test]
fn enter_on_an_item_asks_for_its_source() {
    let mut offer = holding(2);
    assert_eq!(press(&mut offer, &Key::Enter, 40), Some(OfferKey::Source));
    assert!(offer.ask_file("c", &SessionId(SESSION.into())).is_none());
    offer.on_edit(&Edit::Left);
    assert_eq!(decisions(&mut offer), json!(["approve", "skip"]));
}

#[test]
fn enter_on_send_sends() {
    let mut offer = holding(1);
    assert_eq!(press(&mut offer, &Key::Down, 40), Some(OfferKey::Handled));
    assert_eq!(press(&mut offer, &Key::Enter, 40), Some(OfferKey::Send));
}

#[test]
fn space_uses_the_enter_action_for_an_item_and_send() {
    let mut item = holding(1);
    assert_eq!(
        press(&mut item, &Key::Char(' '), 40),
        Some(OfferKey::Source)
    );
    let mut send = holding(1);
    press(&mut send, &Key::Down, 40);
    assert_eq!(press(&mut send, &Key::Char(' '), 40), Some(OfferKey::Send));
}

#[test]
fn clicking_an_item_selects_it_and_opens_its_source() {
    let mut offer = holding(2);
    assert_eq!(offer.click(Spot::Item(1)), OfferKey::Source);
    assert_eq!(press(&mut offer, &Key::Enter, 40), Some(OfferKey::Source));
    assert_eq!(offer.click(Spot::Item(2)), OfferKey::Handled);
}

fn source_offer() -> Offer {
    let mut item = item("hook", "db", None, "hook", None);
    item["files"] = json!(["tools/db.sh", "tools/b.sh"]);
    with_items(json!([item]))
}

#[test]
fn source_rows_and_close_keep_the_lists_choices_cursor_and_scroll() {
    let mut offer = source_offer();
    offer.on_edit(&Edit::Left);
    let before = offer.rows(80).unwrap();
    let line = offer.ask_file("c1", &SessionId(SESSION.into())).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap()["args"]["path"],
        "tools/db.sh"
    );
    assert!(offer.source_open());
    let rows = texts(&offer, 80);
    assert!(rows[0].contains("Offer"));
    assert_eq!(rows[1], "Hook db · tools/db.sh · 1/2");
    assert_eq!(rows[3], "Loading…");
    offer.on_edit(&Edit::Right);
    assert!(offer.close_source());
    assert!(!offer.close_source());
    assert_eq!(offer.rows(80).unwrap(), before);
    assert_eq!(decisions(&mut offer), json!(["approve"]));
}

#[test]
fn source_lifetime_follows_its_offer() {
    let session = SessionId(SESSION.into());
    let mut offer = source_offer();
    offer.ask_file("c1", &session);
    offer.fold(&offered("r_1", 1));
    assert!(offer.source_open());
    assert_eq!(offer.click(Spot::Close), OfferKey::Handled);
    assert!(!offer.source_open());
    assert!(offer.open());
    offer.ask_file("c2", &session);
    offer.put_aside();
    assert!(!offer.source_open());
    offer.reopen();
    assert!(!offer.source_open());
    offer.ask_file("c3", &session);
    offer.answer("reply", &session);
    assert!(!offer.source_open());
    offer.restore("reply");
    offer.ask_file("c4", &session);
    offer.fold(&offered("r_new", 1));
    assert!(!offer.source_open());
    let accepted = contract::events::CommandAccepted {
        command_id: contract::CommandId("c4".into()),
        result: Some(contract::events::CommandResult::OfferedFile {
            text: "late".into(),
        }),
    };
    assert!(!offer.file_answered(&accepted));
    offer.fold(&resolved("r_new"));
    assert!(!offer.open());
    let mut offer = source_offer();
    offer.ask_file("c5", &session);
    offer.fold(&resolved("r_1"));
    assert!(!offer.source_open());
    assert!(!offer.open());
}

#[test]
fn left_stops_at_approve() {
    let mut offer = holding(1);
    assert!(offer.on_edit(&Edit::Left));
    assert!(offer.on_edit(&Edit::Left));
    assert_eq!(decisions(&mut offer), json!(["approve"]));
}

#[test]
fn right_stops_at_never() {
    let mut offer = holding(1);
    offer.on_edit(&Edit::Right);
    offer.on_edit(&Edit::Right);
    assert_eq!(decisions(&mut offer), json!(["never"]));
}

#[test]
fn left_right_on_send_do_nothing() {
    let mut offer = holding(1);
    press(&mut offer, &Key::Down, 40);
    assert!(offer.on_edit(&Edit::Left));
    assert!(offer.on_edit(&Edit::Right));
    assert_eq!(decisions(&mut offer), json!(["skip"]));
}

#[test]
fn other_edits_are_swallowed() {
    let mut offer = holding(1);
    assert!(offer.on_edit(&Edit::Paste("x".to_owned())));
    assert!(offer.on_edit(&Edit::Delete));
    assert_eq!(decisions(&mut offer), json!(["skip"]));
}

#[test]
fn esc_f1_alt_a_and_ctrl_c_pass_and_the_rest_is_swallowed() {
    let mut offer = holding(1);
    for key in [Key::Esc, Key::F1, Key::AltA, Key::CtrlC] {
        assert_eq!(press(&mut offer, &key, 20), None, "{key:?}");
    }
    for key in [Key::Char('x'), Key::Tab, Key::BackTab, Key::End, Key::CtrlR] {
        assert_eq!(
            press(&mut offer, &key, 20),
            Some(OfferKey::Handled),
            "{key:?}"
        );
    }
    assert!(offer.open());
}

#[test]
fn moving_down_scrolls_send_into_view() {
    // Three items of four rows each, under two header rows and over five
    // footer rows, are taller than five rows.
    let mut offer = holding(3);
    for _ in 0..3 {
        press(&mut offer, &Key::Down, 5);
    }
    let send = texts(&offer, 80)
        .iter()
        .position(|row| row.contains("Send ·"))
        .unwrap_or(0);
    assert_eq!(send, 17);
    assert_eq!(top(&offer), 14);
}

#[test]
fn moving_up_scrolls_back() {
    let mut offer = holding(3);
    for _ in 0..3 {
        press(&mut offer, &Key::Down, 5);
    }
    press(&mut offer, &Key::Up, 5);
    // The third item's header is row 10, still shown.
    assert_eq!(top(&offer), 10);
    press(&mut offer, &Key::Up, 5);
    assert_eq!(top(&offer), 6);
    press(&mut offer, &Key::Up, 5);
    assert_eq!(top(&offer), 2);
}

#[test]
fn wrapping_to_send_with_zero_height_moves_top_to_send() {
    let mut offer = holding(1);
    for _ in 0..3 {
        press(&mut offer, &Key::PageDown, 0);
    }
    assert_eq!(top(&offer), 3);

    press(&mut offer, &Key::Up, 0);
    assert_eq!(top(&offer), 11, "the wrapped cursor is the Send row");
}

#[test]
fn wrapping_to_send_from_above_with_zero_height_moves_top_to_send() {
    let mut offer = holding(1);
    for _ in 0..4 {
        press(&mut offer, &Key::PageDown, 0);
    }
    assert_eq!(top(&offer), 4);

    press(&mut offer, &Key::Up, 0);
    assert_eq!(top(&offer), 11, "the wrapped cursor is the Send row");
}

#[test]
fn page_down_stops_at_the_end() {
    let mut offer = holding(3);
    let total = offer
        .rows(80)
        .expect("offer is open")
        .0
        .iter()
        .map(|row| row.height(80))
        .sum::<usize>();
    press(&mut offer, &Key::PageDown, 5);
    assert_eq!(top(&offer), 4);
    for _ in 0..10 {
        press(&mut offer, &Key::PageDown, 5);
    }
    assert_eq!(top(&offer), total.saturating_sub(5));
}

#[test]
fn page_up_stops_at_the_top() {
    let mut offer = holding(3);
    press(&mut offer, &Key::PageDown, 5);
    press(&mut offer, &Key::PageDown, 5);
    press(&mut offer, &Key::PageUp, 5);
    assert_eq!(top(&offer), 4);
    for _ in 0..3 {
        press(&mut offer, &Key::PageUp, 5);
    }
    assert_eq!(top(&offer), 0);
}

#[test]
fn restore_reopens_it_with_its_choices() {
    let mut offer = holding(1);
    offer.on_edit(&Edit::Right);
    offer.answer("c_1", &SessionId(SESSION.to_owned()));
    offer.restore("c_1");
    assert!(offer.open());
    assert_eq!(decisions(&mut offer), json!(["never"]));
}

#[test]
fn restore_ignores_another_id() {
    let mut offer = holding(1);
    offer.answer("c_1", &SessionId(SESSION.to_owned()));
    offer.restore("c_2");
    assert!(!offer.open());
}

#[test]
fn restore_while_aside_does_nothing() {
    let mut offer = holding(1);
    offer.put_aside();
    offer.restore("c_1");
    assert!(offer.aside());
    assert!(!offer.open());
}

#[test]
fn reopen_opens_it_after_put_aside() {
    let mut offer = holding(1);
    offer.put_aside();
    assert!(offer.reopen());
    assert!(offer.open());
    assert!(!offer.reopen());
}

#[test]
fn reopen_while_answered_does_nothing() {
    let mut offer = holding(1);
    offer.answer("c_1", &SessionId(SESSION.to_owned()));
    assert!(!offer.reopen());
    assert!(!offer.open());
    assert!(!Offer::default().reopen());
}

#[test]
fn a_chip_click_sets_the_decision_and_moves_the_cursor() {
    let mut offer = holding(2);
    let spot = Spot::Choice {
        item: 1,
        decision: OfferDecision::Never,
    };
    assert_eq!(offer.click(spot), OfferKey::Handled);
    // ← now steps the second item, from never to skip.
    offer.on_edit(&Edit::Left);
    assert_eq!(decisions(&mut offer), json!(["skip", "skip"]));
}

#[test]
fn send_and_close_clicks() {
    let mut offer = holding(1);
    assert_eq!(offer.click(Spot::Send), OfferKey::Send);
    assert_eq!(offer.click(Spot::Close), OfferKey::Handled);
    assert!(offer.aside());
    // Closed, a click does nothing.
    assert_eq!(offer.click(Spot::Send), OfferKey::Handled);
}

#[test]
fn the_rows_show_each_item_and_the_tui_files_line() {
    let mut offer = Offer::default();
    offer.fold(&envelope(
        "repository_code_offered",
        json!({"request_id": "r_1", "items": [
            {"kind": "extension", "name": "lint", "hash": "h", "required": true,
             "summary": "extension lint\nruns: node", "version": "1.2.0",
             "diff": "-old\n+new"},
            {"kind": "hook", "name": "fmt", "hash": "h", "required": false, "summary": "hook fmt"},
        ]}),
    ));
    offer.on_edit(&Edit::Left);
    assert_eq!(
        texts(&offer, 40),
        [
            " Offer  repository code",
            "",
            "▸ Extension lint · 1.2.0",
            "  extension lint",
            "  runs: node",
            "  the declaration changed",
            "    -old",
            "    +new",
            "  (•) approve   ( ) skip for this session   ( ) never",
            "",
            "  Hook fmt",
            "  hook fmt",
            "  ( ) approve   (•) skip for this session   ( ) never",
            "",
            TUI_FILES,
            "",
            HINT,
            "  Send · 1 approve, 1 skip, 0 never",
        ]
        .map(str::to_owned)
    );
}

#[test]
fn the_top_row_names_the_offer_with_its_command_and_no_esc() {
    let offer = holding(1);
    let pad = " ".repeat(80 - 6 - 17);
    assert_eq!(
        spans(&offer, 80)[0],
        [
            (" ".to_owned(), surface()),
            ("Offer".to_owned(), bold_on_surface()),
            ("  repository code".to_owned(), dim_on_surface()),
            (pad, surface()),
        ]
    );
    // A click anywhere on the top row puts the offer aside.
    let spots = offer
        .rows(80)
        .map(|(rows, _)| rows[0].spots.clone())
        .unwrap_or_default();
    assert_eq!(spots, [(0, 80, Spot::Close)]);
}

#[test]
fn a_narrow_top_row_drops_the_command_when_it_does_not_fit() {
    let offer = holding(1);
    // `" Offer"` is 6 cells and `"  repository code"` is 17.
    assert_eq!(texts(&offer, 35)[0], " Offer  repository code");
    assert_eq!(texts(&offer, 34)[0], " Offer  repository code");
    assert_eq!(texts(&offer, 23)[0], " Offer  repository code");
    assert_eq!(texts(&offer, 22)[0], " Offer");
    assert_eq!(texts(&offer, 18)[0], " Offer");
    assert_eq!(texts(&offer, 17)[0], " Offer");
}

#[test]
fn a_narrow_top_row_pads_the_tint_to_the_width() {
    let offer = holding(1);
    let row = &spans(&offer, 34)[0];
    let joined: String = row.iter().map(|(text, _)| text.as_str()).collect();
    assert_eq!(crate::format::width(&joined), 34);
    assert_eq!(row.last(), Some(&(" ".repeat(11), surface())));
}

#[test]
fn a_name_filling_the_row_pads_nothing() {
    let offer = holding(1);
    // `" Offer"` is 6 cells: at width 6 the name fills the row, so
    // no padding span draws. With `>=` the row would carry an empty
    // one, which the spans show even though the text does not.
    assert_eq!(
        spans(&offer, 6)[0],
        [
            (" ".to_owned(), surface()),
            ("Offer".to_owned(), bold_on_surface()),
        ]
    );
}

#[test]
fn a_tiny_top_row_keeps_the_name_without_an_esc_reserve() {
    let offer = holding(1);
    assert_eq!(texts(&offer, 20)[0], " Offer");
    assert_eq!(texts(&offer, 6)[0], " Offer");
    assert_eq!(texts(&offer, 5)[0], " Offe");
    assert_eq!(texts(&offer, 4)[0], " Off");
}

#[test]
fn a_target_starting_at_the_width_is_dropped() {
    let width = 10;
    let row = super::clipped(
        ratatui::text::Line::raw("abcdefghijk"),
        vec![
            (width - 1, width + 2, Spot::Close),
            (width, width + 1, Spot::Send),
        ],
        width,
    );

    assert_eq!(row.spots, [(width - 1, width, Spot::Close)]);
}

#[test]
fn a_narrow_view_drops_the_clipped_targets() {
    let offer = holding(1);
    let Some((rows, _)) = offer.rows(12) else {
        panic!("open");
    };
    // "  ( ) approve   (•) skip ...": approve covers 2..13, cut at 12.
    let choice = rows.get(4).map(|row| row.spots.clone()).unwrap_or_default();
    assert_eq!(
        choice,
        [(
            2,
            12,
            Spot::Choice {
                item: 0,
                decision: OfferDecision::Approve
            }
        )]
    );
    let header = rows
        .first()
        .map(|row| row.line.to_string())
        .unwrap_or_default();
    // Too narrow for the command: the name draws.
    assert_eq!(header, format!(" Offer{}", " ".repeat(6)));
    assert_eq!(crate::format::width(&header), 12);
}

#[test]
fn a_changed_item_draws_its_hunk_as_changed_files_does() {
    let offer = with_items(json!([item(
        "extension",
        "lint",
        Some("1.0.0"),
        "name: lint",
        Some("--- a/index.ts\n+++ b/index.ts\n@@ -1 +1 @@\n-old()\n+new()\n context")
    )]));
    let rows = spans(&offer, 80);
    // After the header and its install line: the marker, then the hunk
    // without the diff's own headers.
    let hunk = &rows[4..9];
    let plain = || ("    ".to_owned(), Style::new());
    let gutter = || {
        (
            "1 ".to_owned(),
            Style::new()
                .fg(Role::Muted.color())
                .add_modifier(Modifier::DIM),
        )
    };
    let marked = |text: &str, role: Role| {
        (
            text.to_owned(),
            Style::new()
                .fg(role.color())
                .add_modifier(Modifier::REVERSED),
        )
    };
    assert_eq!(hunk[0], [("  the declaration changed".to_owned(), dim())]);
    assert_eq!(
        hunk[1],
        [
            plain(),
            (
                "  ".to_owned(),
                Style::new()
                    .fg(Role::Muted.color())
                    .add_modifier(Modifier::DIM)
            ),
            (
                "@@ -1 +1 @@".to_owned(),
                Style::new()
                    .fg(Role::Muted.color())
                    .add_modifier(Modifier::DIM)
            ),
        ]
    );
    assert_eq!(
        hunk[2],
        [plain(), gutter(), marked("-old()", Role::Removed)]
    );
    assert_eq!(hunk[3], [plain(), gutter(), marked("+new()", Role::Added)]);
    assert_eq!(
        hunk[4],
        [
            plain(),
            (
                "2 ".to_owned(),
                Style::new()
                    .fg(Role::Muted.color())
                    .add_modifier(Modifier::DIM)
            ),
            (" context".to_owned(), Style::new()),
        ]
    );
}

#[test]
fn the_choices_row_marks_the_chosen_answer() {
    // Every item starts at skip.
    let offer = holding(1);
    assert_eq!(
        spans(&offer, 80)[4],
        [
            ("  ".to_owned(), Style::new()),
            ("( ) ".to_owned(), dim()),
            ("approve".to_owned(), Style::new()),
            ("   ".to_owned(), Style::new()),
            ("(•) ".to_owned(), secondary()),
            ("skip for this session".to_owned(), bold()),
            ("   ".to_owned(), Style::new()),
            ("( ) ".to_owned(), dim()),
            ("never".to_owned(), Style::new()),
        ]
    );
}

#[test]
fn approve_chosen_marks_approve() {
    let mut offer = holding(1);
    offer.on_edit(&Edit::Left);
    assert_eq!(
        spans(&offer, 80)[4],
        [
            ("  ".to_owned(), Style::new()),
            ("(•) ".to_owned(), secondary()),
            ("approve".to_owned(), bold()),
            ("   ".to_owned(), Style::new()),
            ("( ) ".to_owned(), dim()),
            ("skip for this session".to_owned(), Style::new()),
            ("   ".to_owned(), Style::new()),
            ("( ) ".to_owned(), dim()),
            ("never".to_owned(), Style::new()),
        ]
    );
}

#[test]
fn never_chosen_marks_never() {
    let mut offer = holding(1);
    offer.on_edit(&Edit::Right);
    offer.on_edit(&Edit::Right);
    let row = &spans(&offer, 80)[4];
    assert_eq!(row[7], ("(•) ".to_owned(), secondary()));
    assert_eq!(row[8], ("never".to_owned(), bold()));
    assert_eq!(row[1], ("( ) ".to_owned(), dim()));
    assert_eq!(row[2], ("approve".to_owned(), Style::new()));
}

#[test]
fn each_choice_keeps_its_click_target() {
    let offer = holding(1);
    let spots = offer
        .rows(80)
        .map(|(rows, _)| rows[4].spots.clone())
        .unwrap_or_default();
    let choice = |decision| Spot::Choice { item: 0, decision };
    assert_eq!(
        spots,
        [
            (2, 13, choice(OfferDecision::Approve)),
            (16, 41, choice(OfferDecision::Skip)),
            (44, 53, choice(OfferDecision::Never)),
        ]
    );
}

#[test]
fn the_chosen_item_marks_its_header_in_secondary() {
    let offer = holding(2);
    let rows = spans(&offer, 80);
    assert_eq!(
        rows[2],
        [
            ("▸ ".to_owned(), secondary()),
            ("MCP server a".to_owned(), secondary()),
        ]
    );
    assert_eq!(
        rows[6],
        [
            ("  ".to_owned(), Style::new()),
            ("MCP server b".to_owned(), Style::new()),
        ]
    );
}

#[test]
fn moving_down_moves_the_mark_and_the_secondary_row() {
    let mut offer = holding(2);
    press(&mut offer, &Key::Down, 40);
    let rows = spans(&offer, 80);
    assert_eq!(rows[2][0], ("  ".to_owned(), Style::new()));
    assert_eq!(rows[2][1].1, Style::new());
    assert_eq!(rows[6][0], ("▸ ".to_owned(), secondary()));
    assert_eq!(rows[6][1].1, secondary());
}

#[test]
fn an_extension_header_carries_its_version_verbatim() {
    let offer = with_items(json!([item(
        "extension",
        "notes",
        Some("v0.3"),
        "name: notes",
        None
    )]));
    assert_eq!(texts(&offer, 80)[2], "▸ Extension notes · v0.3");
}

#[test]
fn an_extension_without_a_version_names_kind_and_name() {
    let offer = with_items(json!([item("extension", "lint", None, "name: lint", None)]));
    assert_eq!(texts(&offer, 80)[2], "▸ Extension lint");
}

#[test]
fn a_hook_header_carries_its_declaration_path() {
    let offer = with_items(json!([item(
        "hook",
        "tidy",
        None,
        "Hook: tidy\ndeclared in: .fiber/hooks.json\nruns: scripts/tidy.sh",
        None
    )]));
    assert_eq!(
        texts(&offer, 80)[2],
        "▸ Hook tidy · declared in .fiber/hooks.json"
    );
}

#[test]
fn an_item_without_a_declaration_path_names_kind_and_name() {
    let offer = with_items(json!([item(
        "mcp_server",
        "db",
        None,
        "MCP server: db",
        None
    )]));
    assert_eq!(texts(&offer, 80)[2], "▸ MCP server db");
}

#[test]
fn a_bare_declared_in_line_names_kind_and_name() {
    let offer = with_items(json!([item(
        "mcp_server",
        "db",
        None,
        "MCP server: db\ndeclared in:",
        None
    )]));
    assert_eq!(texts(&offer, 80)[2], "▸ MCP server db");
}

#[test]
fn install_lines_are_dim_and_indented() {
    let offer = with_items(json!([item(
        "mcp_server",
        "db",
        None,
        "MCP server: db\ndeclared in: .fiber/mcp.json",
        None
    )]));
    let rows = spans(&offer, 80);
    assert_eq!(rows[3], [("  MCP server: db".to_owned(), dim())]);
    assert_eq!(
        rows[4],
        [("  declared in: .fiber/mcp.json".to_owned(), dim())]
    );
}

#[test]
fn the_footer_names_every_offer_key_and_action() {
    assert_eq!(
        HINT,
        "↑↓ choose an item · ←→ its answer · Enter/Space open source or send answers · PageUp/PageDown scroll · Esc puts it aside"
    );
}

#[test]
fn the_footer_is_the_tui_files_sentence_then_the_hint_both_dim() {
    let offer = holding(1);
    let rows = spans(&offer, 80);
    assert_eq!(rows[6], [(TUI_FILES.to_owned(), dim())]);
    assert!(rows[7].is_empty());
    assert_eq!(rows[8], [(HINT.to_owned(), dim())]);
}

#[test]
fn the_send_row_marks_the_cursor_in_secondary() {
    let mut offer = holding(1);
    let last = spans(&offer, 80).len().saturating_sub(1);
    assert_eq!(
        spans(&offer, 80)[last],
        [
            (" ".to_owned(), Style::new()),
            (
                " Send · 0 approve, 1 skip, 0 never".to_owned(),
                Style::new()
            ),
        ]
    );
    press(&mut offer, &Key::Down, 40);
    assert_eq!(
        spans(&offer, 80)[last],
        [
            ("▸".to_owned(), secondary()),
            (" Send · 0 approve, 1 skip, 0 never".to_owned(), secondary()),
        ]
    );
}

#[test]
fn the_header_row_carries_the_surface_tint_across_its_width() {
    let buf = buffer(
        json!([{"kind": "mcp_server", "name": "a", "hash": "h", "required": false,
            "summary": "MCP server: a"}]),
        80,
    );
    let y = row_with(&buf, "Offer  repository code", 80);
    assert_eq!(
        row_text(&buf, y, 80),
        format!(" Offer  repository code{}", " ".repeat(80 - 6 - 17))
    );
    // The tint runs the whole row, padding included.
    for x in 0..80u16 {
        assert_eq!(buf[(x, y)].bg, Role::Surface.color(), "no tint at {x}");
    }
    // The name is bold from column 1; the command follows it, dim.
    for (i, ch) in "Offer".chars().enumerate() {
        let cell = &buf[(col(1 + i), y)];
        assert_eq!(cell.symbol(), ch.to_string().as_str());
        assert!(cell.modifier.contains(Modifier::BOLD), "not bold at {i}");
    }
    for (i, ch) in "  repository code".chars().enumerate() {
        let cell = &buf[(col(6 + i), y)];
        assert_eq!(cell.symbol(), ch.to_string().as_str());
        assert_eq!(cell.fg, Role::Muted.color(), "not dim at {i}");
    }
    assert!(!row_text(&buf, y, 80).contains("Esc"));
}

#[test]
fn the_selected_item_row_draws_in_secondary_on_the_buffer() {
    let buf = buffer(
        json!([
            {"kind": "mcp_server", "name": "a", "hash": "h", "required": false,
                "summary": "MCP server: a"},
            {"kind": "mcp_server", "name": "b", "hash": "h", "required": false,
                "summary": "MCP server: b"}
        ]),
        80,
    );
    let selected = row_with(&buf, "▸ MCP server a", 80);
    assert!(row_text(&buf, selected, 80).starts_with("▸ MCP server a"));
    for x in 0..14u16 {
        assert_eq!(
            buf[(x, selected)].fg,
            Role::Secondary.color(),
            "not secondary at {x}"
        );
    }
    let unselected = row_with(&buf, "  MCP server b", 80);
    assert!(row_text(&buf, unselected, 80).starts_with("  MCP server b"));
    for x in 0..14u16 {
        assert_ne!(
            buf[(x, unselected)].fg,
            Role::Secondary.color(),
            "unselected row in secondary at {x}"
        );
    }
}

#[test]
fn the_choices_row_marks_the_chosen_answer_on_the_buffer() {
    let buf = buffer(
        json!([{"kind": "mcp_server", "name": "a", "hash": "h", "required": false,
            "summary": "MCP server: a"}]),
        80,
    );
    let y = row_with(&buf, "(•) skip for this session", 80);
    let row = row_text(&buf, y, 80);
    assert!(row.contains("(•) skip for this session"), "{row}");
    let mark = col(row.find("(•)").expect("chosen mark draws"));
    for x in mark..mark.saturating_add(3) {
        assert_eq!(
            buf[(x, y)].fg,
            Role::Secondary.color(),
            "mark not secondary at {x}"
        );
    }
    let label = col(row.find("skip for this session").expect("label draws"));
    assert!(
        buf[(label, y)].modifier.contains(Modifier::BOLD),
        "chosen label not bold"
    );
    let unchosen = col(row.find("( ) approve").expect("unchosen mark draws"));
    for x in unchosen..unchosen.saturating_add(3) {
        assert_eq!(
            buf[(x, y)].fg,
            Role::Muted.color(),
            "unchosen mark not dim at {x}"
        );
    }
    assert!(
        !buf[(unchosen.saturating_add(4), y)]
            .modifier
            .contains(Modifier::BOLD),
        "unchosen label bold"
    );
}

#[test]
fn the_diff_colours_draw_on_the_buffer() {
    let buf = buffer(
        json!([item(
            "extension",
            "lint",
            Some("1.0.0"),
            "name: lint",
            Some("@@ -1 +1 @@\n-old()\n+new()")
        )]),
        80,
    );
    let marker = row_with(&buf, "the declaration changed", 80);
    let cell = &buf[(2, marker)];
    assert_eq!(cell.fg, Role::Muted.color(), "marker not dim");
    // The indent, then the dim gutter, then the hunk.
    let hunk = row_with(&buf, "@@ -1 +1 @@", 80);
    assert!(row_text(&buf, hunk, 80).contains("@@ -1 +1 @@"));
    let gutter = &buf[(4, hunk)];
    assert_eq!(gutter.fg, Role::Muted.color(), "gutter not dim");
    assert!(gutter.modifier.contains(Modifier::DIM), "gutter not dim");
    let head = &buf[(6, hunk)];
    assert_eq!(head.fg, Role::Muted.color(), "@@ not dim");
    assert!(head.modifier.contains(Modifier::DIM), "@@ not dim");
    // The pair differs wholly, so each line draws reversed in its
    // colour after its gutter.
    let removed = row_with(&buf, "-old()", 80);
    assert!(row_text(&buf, removed, 80).contains("-old()"));
    for x in 6..12 {
        let cell = &buf[(x, removed)];
        assert_eq!(cell.fg, Role::Removed.color(), "- not removed");
        assert!(cell.modifier.contains(Modifier::REVERSED), "- not marked");
    }
    let added = row_with(&buf, "+new()", 80);
    assert!(row_text(&buf, added, 80).contains("+new()"));
    for x in 6..12 {
        let cell = &buf[(x, added)];
        assert_eq!(cell.fg, Role::Added.color(), "+ not added");
        assert!(cell.modifier.contains(Modifier::REVERSED), "+ not marked");
    }
}

#[test]
fn the_footer_rows_draw_dim_on_the_buffer() {
    let buf = buffer(
        json!([{"kind": "mcp_server", "name": "a", "hash": "h", "required": false,
            "summary": "MCP server: a"}]),
        80,
    );
    let files = row_with(&buf, TUI_FILES, 80);
    assert_eq!(buf[(0, files)].fg, Role::Muted.color(), "files not dim");
    let hint = row_with(&buf, "↑↓ choose an item", 80);
    let last = row_with(&buf, "Esc puts it aside", 80);
    for y in hint..=last {
        assert_eq!(buf[(0, y)].fg, Role::Muted.color(), "hint not dim at {y}");
    }
}

/// A wheel with no height, or over a closed offer, moves nothing and keeps
/// the cursor and the choices (`docs/tui.md`, "Swapped views").
#[test]
fn wheel_with_no_height_or_closed_keeps_everything() {
    let mut offer = holding(10);
    let (top, cursor, choices) = {
        let held = offer.held.as_ref().expect("open");
        (held.top, held.cursor, held.decisions.clone())
    };
    // Each direction asserts alone: a down-then-up pair would cancel a
    // mutant step and hide it (`docs/tui.md`, "Swapped views").
    offer.wheel(false, 80, 0);
    {
        let held = offer.held.as_ref().expect("open");
        assert_eq!(
            (held.top, held.cursor),
            (top, cursor),
            "no height moves nothing down"
        );
        assert_eq!(held.decisions, choices, "no height keeps the choices");
    }
    offer.wheel(true, 80, 0);
    {
        let held = offer.held.as_ref().expect("open");
        assert_eq!(
            (held.top, held.cursor),
            (top, cursor),
            "no height moves nothing up"
        );
        assert_eq!(held.decisions, choices, "no height keeps the choices");
    }
    let mut closed = Offer::default();
    closed.wheel(false, 80, 10);
    closed.wheel(true, 80, 10);
    assert!(!closed.open(), "a closed offer stays closed");
}

/// A wheel that carries the cursor above the window clamps to the first
/// position ending past the top, excluding one ending exactly there, and
/// never changes the choices (`docs/tui.md`, "Swapped views").
#[test]
fn wheel_from_above_clamps_past_an_exact_top_edge() {
    let mut offer = holding(10);
    {
        let held = offer.held.as_mut().expect("open");
        held.top = 3;
        held.cursor = 0;
    }
    let choices = offer.held.as_ref().expect("open").decisions.clone();
    offer.wheel(false, 80, 24);
    let (top, cursor, kept) = {
        let held = offer.held.as_ref().expect("open");
        (held.top, held.cursor, held.decisions.clone())
    };
    assert_eq!(top, 6, "one step down moves three rows");
    assert_eq!(
        cursor, 1,
        "a position ending exactly at the top stays above"
    );
    assert_eq!(kept, choices, "the wheel keeps the choices");
}

/// A wheel that carries the cursor below the window clamps to the last
/// position starting before the bottom, excluding one starting exactly
/// there, and never changes the choices (`docs/tui.md`, "Swapped views").
#[test]
fn wheel_from_below_clamps_before_an_exact_bottom_edge() {
    let mut offer = holding(10);
    {
        let held = offer.held.as_mut().expect("open");
        held.top = 3;
        held.cursor = 9;
    }
    let choices = offer.held.as_ref().expect("open").decisions.clone();
    offer.wheel(false, 80, 24);
    let (top, cursor, kept) = {
        let held = offer.held.as_ref().expect("open");
        (held.top, held.cursor, held.decisions.clone())
    };
    assert_eq!(top, 6, "one step down moves three rows");
    assert_eq!(
        cursor, 6,
        "a position starting exactly at the bottom stays below"
    );
    assert_eq!(kept, choices, "the wheel keeps the choices");
}

#[test]
// Fixed offer ids route to terminal actions, never `on_click` (`docs/tui.md`, "The slots").
fn slot_choice_ids_route_to_native_offer_actions() {
    for (id, decision) in [
        ("choice:1:approve", "approve"),
        ("choice:1:skip", "skip"),
        ("choice:1:never", "never"),
        ("choice:2:approve", "approve"),
    ] {
        let mut app = slot_offer_app(2, 40);
        let renderer = RepositoryOfferSlotRenderer::new(false);
        app.install_renderer(renderer.clone());
        if decision == "skip" {
            let (_, targets) = slot_frame(&app, 40);
            let approve = slot_target(&app, &targets, "choice:1:approve");
            assert_eq!(click_slot_target(&mut app, &targets, approve), Effect::None);
        }
        let (_, targets) = slot_frame(&app, 40);
        let target = slot_target(&app, &targets, id);
        assert!(matches!(target.id, TargetId::Extension(_)));
        let item = if id.starts_with("choice:2:") { 1 } else { 0 };
        let before = slot_offer_input(&app);
        assert_ne!(before["decisions"][item], decision, "{id} changes state");
        assert_eq!(
            click_slot_target(&mut app, &targets, target),
            Effect::None,
            "{id}"
        );
        let input = slot_offer_input(&app);
        assert_eq!(input["decisions"][item], decision, "{id}");
        assert_eq!(renderer.clicks.get(), 0, "choice ids bypass on_click");
    }

    let mut app = slot_offer_app(2, 40);
    let renderer = RepositoryOfferSlotRenderer::new(false);
    app.install_renderer(renderer.clone());
    assert_eq!(
        app.on_key(Key::Down, crate::app::testkit::now()),
        Effect::None
    );
    let (_, targets) = slot_frame(&app, 40);
    let item = slot_target(&app, &targets, "item:1");
    assert_eq!(click_slot_target(&mut app, &targets, item), Effect::None);
    let area = app.conversation_area();
    let (rows, _) = app.offer_rows(area.width).unwrap();
    assert_eq!(
        app.offer_draw_only(area.width, false, &rows)
            .unwrap()
            .input
            .value["cursor"],
        1
    );
    assert_eq!(renderer.clicks.get(), 0, "item ids bypass on_click");

    let mut app = slot_offer_app(2, 40);
    let renderer = RepositoryOfferSlotRenderer::new(false);
    app.install_renderer(renderer.clone());
    let (_, targets) = slot_frame(&app, 40);
    let send = slot_target(&app, &targets, "send");
    assert!(matches!(
        click_slot_target(&mut app, &targets, send),
        Effect::Send(_) | Effect::SendTracked(_)
    ));
    assert_eq!(renderer.clicks.get(), 0);

    let mut app = slot_offer_app(2, 40);
    let renderer = RepositoryOfferSlotRenderer::new(false);
    app.install_renderer(renderer.clone());
    let (_, targets) = slot_frame(&app, 40);
    let close = slot_target(&app, &targets, "close");
    assert_eq!(click_slot_target(&mut app, &targets, close), Effect::None);
    assert!(!app.offer_open(), "close puts the offer aside");
    assert_eq!(renderer.clicks.get(), 0);
}

#[test]
fn slot_offer_draw_only_projects_exact_choice_labels_and_builtin_rows() {
    let offer = with_items(json!([item(
        "mcp_server",
        "a",
        None,
        "MCP server: a",
        None
    )]));
    let (rows, _) = offer.rows(80).expect("open offer");
    let frame = offer.draw_only(80, false, &rows).expect("draw-only frame");
    let choices = frame.input.value["choices"]
        .as_array()
        .expect("choice table");
    for (id, label) in [
        ("item:1", "▸ MCP server a"),
        ("choice:1:approve", "( ) approve"),
        ("choice:1:skip", "(•) skip for this session"),
        ("choice:1:never", "( ) never"),
        ("send", "  Send · 0 approve, 1 skip, 0 never"),
    ] {
        let choice = choices
            .iter()
            .find(|choice| choice["id"] == id)
            .unwrap_or_else(|| panic!("missing choice {id:?}"));
        assert_eq!(choice["label"], label, "{id}");
    }
    // The draw-only builtin carries visual rows, so the hint names its
    // wrapped rows at this width while the source rows keep one line.
    let mut expected: Vec<String> = rows.iter().map(|row| row.line.to_string()).collect();
    let hint_at = expected
        .iter()
        .position(|line| line == HINT)
        .expect("hint row");
    expected.splice(
        hint_at..=hint_at,
        [
            "↑↓ choose an item · ←→ its answer · Enter/Space open source or send answers ·"
                .to_owned(),
            "PageUp/PageDown scroll · Esc puts it aside".to_owned(),
        ],
    );
    assert_eq!(draw_only_texts(&frame.builtin), expected);
}

#[test]
fn slot_offer_draw_only_keeps_wrapped_clipped_and_styled_builtin_rows() {
    let offer = holding(1);
    let clipped = Row {
        line: TextLine::raw("abcdef"),
        spots: Vec::new(),
        clip: true,
    };
    let wrapped = Row::text(TextLine::raw("abcdef"));
    let frame = offer
        .draw_only(3, false, &[clipped, wrapped])
        .expect("draw-only frame");
    assert_eq!(draw_only_texts(&frame.builtin), ["abc", "abc", "def"]);

    let plain = Style::new();
    let styles = [
        (
            "foreground",
            plain.fg(Role::Alert.color()),
            plain.fg(Role::Muted.color()),
        ),
        (
            "background",
            plain.bg(Role::Alert.color()),
            plain.bg(Role::Muted.color()),
        ),
        ("bold", plain.add_modifier(Modifier::BOLD), plain),
        ("dim", plain.add_modifier(Modifier::DIM), plain),
        ("italic", plain.add_modifier(Modifier::ITALIC), plain),
        ("underline", plain.add_modifier(Modifier::UNDERLINED), plain),
    ];
    for (name, first, second) in styles {
        let row = Row::text(TextLine::from(vec![
            Span::styled("a", first),
            Span::styled("b", second),
        ]));
        let frame = offer.draw_only(80, false, &[row]).expect("draw-only frame");
        assert_eq!(
            frame.builtin[0].len(),
            2,
            "{name} change keeps a style boundary"
        );
        assert_eq!(
            frame.builtin[0]
                .iter()
                .map(|span| span.text.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"],
            "{name} change keeps both spans"
        );
    }

    let same = Style::new().fg(Role::Secondary.color());
    let row = Row::text(TextLine::from(vec![
        Span::styled("a", same),
        Span::styled("b", same),
    ]));
    let frame = offer.draw_only(80, false, &[row]).expect("draw-only frame");
    assert_eq!(frame.builtin[0].len(), 1, "equal styles coalesce");
    assert_eq!(frame.builtin[0][0].text, "ab");
}

#[test]
fn slot_offer_draw_only_projects_cursor_focus_and_leaves_source_views_builtin() {
    let mut offer = holding(2);
    let input = |offer: &Offer| {
        let (rows, _) = offer.rows(80).expect("open offer");
        offer
            .draw_only(80, false, &rows)
            .expect("draw-only frame")
            .input
            .value
    };
    assert_eq!(input(&offer)["cursor"], 1);
    assert_eq!(input(&offer)["focus"], "choice:1:skip");
    press(&mut offer, &Key::Down, 40);
    assert_eq!(input(&offer)["cursor"], 2);
    assert_eq!(input(&offer)["focus"], "choice:2:skip");
    press(&mut offer, &Key::Down, 40);
    assert_eq!(input(&offer)["cursor"], "send");
    assert_eq!(input(&offer)["focus"], "send");

    let mut source = source_offer();
    let (rows, _) = source.rows(80).expect("open offer");
    assert!(source.draw_only(80, false, &rows).is_some());
    source.ask_file("c1", &SessionId(SESSION.to_owned()));
    let (rows, _) = source.rows(80).expect("source view");
    assert!(
        source.draw_only(80, false, &rows).is_none(),
        "a source-file view stays terminal-owned"
    );
}

#[test]
fn slot_replacement_selection_copies_body_but_not_title() {
    let mut app = slot_offer_app(2, 40);
    app.install_renderer(RepositoryOfferSlotRenderer::new(false));
    let (_, targets) = slot_frame(&app, 40);
    let area = app.conversation_area();
    let item = slot_target(&app, &targets, "item:1");
    let copy = |app: &mut App, from: (u16, u16), to: (u16, u16), targets: &[Target]| {
        use crate::keys::Mouse;
        app.on_select(
            &Mouse {
                kind: MouseKind::Press(Button::Left),
                col: from.0,
                row: from.1,
            },
            targets,
        );
        app.on_select(
            &Mouse {
                kind: MouseKind::Drag(Button::Left),
                col: to.0,
                row: to.1,
            },
            targets,
        );
        app.on_select(
            &Mouse {
                kind: MouseKind::Release,
                col: to.0,
                row: to.1,
            },
            targets,
        )
    };
    let copied = copy(
        &mut app,
        (item.rect.x, item.rect.y),
        (item.rect.right().saturating_sub(1), item.rect.y),
        &targets,
    );
    assert_eq!(copied, Effect::Copy("▸ MCP server item-0".to_owned()));

    let title = copy(
        &mut app,
        (area.x.saturating_add(1), area.y),
        (area.x.saturating_add(5), area.y),
        &targets,
    );
    assert_eq!(
        title,
        Effect::None,
        "the replacement title is not selectable"
    );
}

#[test]
// Offer rows use the built-in scroll offset, which is not input; unchanged input is cached
// (`docs/tui.md`, "The slots" and "How a TUI extension runs").
fn slot_scroll_windows_replacement_lines_without_a_renderer_call() {
    let height = 20;
    let mut app = slot_offer_app(10, height);
    assert_eq!(
        app.on_key(Key::Down, crate::app::testkit::now()),
        Effect::None
    );
    let renderer = RepositoryOfferSlotRenderer::new(false);
    app.install_renderer(renderer.clone());
    let (before, targets) = slot_frame(&app, height);
    assert_eq!(renderer.calls.get(), 1);
    let area = app.conversation_area();
    let (rows, top) = app.offer_rows(area.width).unwrap();
    assert_eq!(top, 0);
    let before_input = app
        .offer_draw_only(area.width, false, &rows)
        .unwrap()
        .input
        .value;
    app.drawn(&targets);
    let mut pointer = Pointer::default();
    assert_eq!(
        app.on_mouse_inner(
            &Mouse {
                kind: MouseKind::WheelDown,
                col: area.x.saturating_add(1),
                row: area.y.saturating_add(1),
            },
            &targets,
            &mut pointer,
            true,
            crate::app::testkit::now(),
        ),
        Effect::None
    );
    let (rows, top) = app.offer_rows(area.width).unwrap();
    assert!(top > 0, "the built-in wheel advances its scroll offset");
    assert_eq!(
        app.offer_draw_only(area.width, false, &rows)
            .unwrap()
            .input
            .value,
        before_input,
        "scroll position is not part of the slot input"
    );
    let (after, _) = slot_frame(&app, height);
    assert_eq!(
        renderer.calls.get(),
        1,
        "scrolling an unchanged input is cached"
    );
    assert_ne!(
        crate::app::testkit::rows(&before),
        crate::app::testkit::rows(&after),
        "the replacement is windowed at the new built-in offset"
    );
}

#[test]
// Wrong line counts fall back (`docs/tui.md`, "The slots") and cache one notice
// (`docs/tui.md`, "When an extension fails").
fn slot_wrong_line_count_falls_back_with_one_cached_notice() {
    let mut app = slot_offer_app(2, 40);
    let renderer = RepositoryOfferSlotRenderer::new(true);
    app.install_renderer(renderer.clone());
    let (buffer, targets) = slot_frame(&app, 40);
    app.drawn(&targets);
    let screen = crate::app::testkit::rows(&buffer).join("\n");
    assert!(!screen.contains("offer replacement"), "{screen}");
    assert!(screen.contains("Offer  repository code"), "{screen}");
    assert_eq!(renderer.calls.get(), 1);
    assert_eq!(app.notices.lines().len(), 1);
    let _second = slot_frame(&app, 40);
    assert_eq!(renderer.calls.get(), 1, "the failed input is cached");
    assert_eq!(app.notices.lines().len(), 1);
}

/// Clicks a target in the drawn offer frame.
fn click_slot_target(app: &mut App, targets: &[Target], target: Target) -> Effect {
    let now = crate::app::testkit::now();
    let mut pointer = Pointer::default();
    let press = Mouse {
        kind: MouseKind::Press(Button::Left),
        col: target.rect.x,
        row: target.rect.y,
    };
    app.on_mouse_inner(&press, targets, &mut pointer, true, now);
    app.on_mouse_inner(
        &Mouse {
            kind: MouseKind::Release,
            ..press
        },
        targets,
        &mut pointer,
        true,
        now,
    )
}
