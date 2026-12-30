//! Tests for the model picker's overlay drawing: snapshots, cell
//! colours, the bar, and the scroll window (`docs/tui.md`, "Swapped
//! views", "Look", "Overlays").

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use std::path::PathBuf;

use super::{
    Item, body, compact_model_item, compact_model_rows, display_rows, focus_window_top,
    footerless_fit, id_spans, items, keep_focus_visible_top, model_first_row, model_fit, page_step,
    picker_wheel_window, rows_for, short_model_fit, window,
};
use crate::app::{App, Effect};
use crate::catalogue::{Catalogue, LeftOutGroup, LeftOutModel, ModelEntry, Price};
use crate::keys::{Edit, Key, Mouse, MouseKind};
use crate::model_picker::{
    Fresh, InstallRow, LeftOutRow, LoggedOutRow, ModelRow, PickerView, Progress, Section,
};
use crate::mouse::TargetId;
use crate::swapped::Spot;
use crate::theme::Role;
use contract::clock::Clock;
use contract::{HubEventKind, events::EventKind};

/// An app at `width` by `height`, connected to the hub and attached to
/// a session.
fn attached(width: u16, height: u16) -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_size(width, height);
    app.on_line(crate::link::Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }));
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app
}

/// Sets the attached session's current model.
fn current_model(app: &mut App, reference: &str) {
    app.on_line(crate::link::Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::PreambleBuilt,
            contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
            0,
            None,
            None,
            None,
            serde_json::json!({
                "reason": "start", "model": reference, "context_window": 200000,
                "trigger_at": 150000, "thinking": null, "tool_choice": "auto",
                "cache_lifetime": "5m", "system_prompt": "", "tools": [],
            })
            .as_object()
            .cloned()
            .unwrap_or_default(),
        )
    }));
}

/// Four models over two providers: `acme/m1` with two levels, roles and
/// a price, `acme/m2` with none, `zeta/z1` with one, `zeta/z2` with two
/// and a tiered price. No list times: every section reads unknown.
fn catalogue() -> Catalogue {
    Catalogue {
        installable: Vec::new(),
        models: vec![
            ModelEntry {
                recommended: false,
                reference: "acme/m1".to_owned(),
                provider: "acme".to_owned(),
                id: "m1".to_owned(),
                levels: vec!["low".to_owned(), "high".to_owned()],
                default_level: Some("high".to_owned()),
                configured: None,
                roles: vec!["deep".to_owned(), "review".to_owned()],
                is_new: false,
                name: None,
                price: Some(Price {
                    micros_per_mtok: 3_750_000,
                    input: 3_000_000,
                    output: 15_000_000,
                    tiers: Vec::new(),
                }),
            },
            ModelEntry {
                recommended: false,
                reference: "acme/m2".to_owned(),
                provider: "acme".to_owned(),
                id: "m2".to_owned(),
                levels: Vec::new(),
                default_level: None,
                configured: None,
                roles: Vec::new(),
                is_new: false,
                name: None,
                price: None,
            },
            ModelEntry {
                recommended: false,
                reference: "zeta/z1".to_owned(),
                provider: "zeta".to_owned(),
                id: "z1".to_owned(),
                levels: vec!["low".to_owned()],
                default_level: None,
                configured: Some("low".to_owned()),
                roles: Vec::new(),
                is_new: false,
                name: None,
                price: None,
            },
            ModelEntry {
                recommended: false,
                reference: "zeta/z2".to_owned(),
                provider: "zeta".to_owned(),
                id: "z2".to_owned(),
                levels: vec!["low".to_owned(), "high".to_owned()],
                default_level: Some("low".to_owned()),
                configured: Some("high".to_owned()),
                roles: vec!["chat".to_owned()],
                is_new: false,
                name: None,
                price: Some(Price {
                    micros_per_mtok: 2_000_000,
                    input: 2_000_000,
                    output: 8_000_000,
                    tiers: vec![crate::catalogue::PriceTier {
                        input_tokens_above: 100_000,
                        micros_per_mtok: 3_000_000,
                        input: 3_000_000,
                        output: 12_000_000,
                    }],
                }),
            },
        ],
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    }
}

/// Opens the picker.
fn open(app: &mut App) {
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::CtrlL, now), Effect::None);
    assert!(app.model_picker_open());
}

/// Renders `app` on a `width` by `height` screen as text.
fn screen(app: &App, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    crate::view::text(&buf)
}

/// Renders `app` on a `width` by `height` screen.
fn buffer(app: &App, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    buf
}

/// Draws the picker overlay on a `width` by `height` area as text.
fn picker_screen(view: &PickerView, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    super::draw(view, area, &mut buf, &mut Vec::new());
    crate::view::text(&buf)
}

/// Compares every observable part of a picker body row.
fn assert_picker_row_eq(actual: &crate::view::overlay::Row, expected: &crate::view::overlay::Row) {
    assert_eq!(actual.spans, expected.spans);
    assert_eq!(actual.right, expected.right);
    assert_eq!(actual.targets, expected.targets);
    assert_eq!(actual.barred, expected.barred);
}

/// The rows with a cell on the selection bar: the bar covers the whole
/// row in `accent`.
fn barred(buf: &Buffer) -> Vec<u16> {
    let area = buf.area;
    (area.top()..area.bottom())
        .filter(|y| (area.left()..area.right()).any(|x| buf[(x, *y)].bg == Role::Accent.color()))
        .collect()
}

/// The screen row holding `needle`, and its text.
fn find_row(text: &str, needle: &str) -> (u16, String) {
    let (at, line) = text
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(needle))
        .unwrap_or_else(|| panic!("no row holds {needle:?}: {text}"));
    (u16::try_from(at).unwrap_or(u16::MAX), (*line).to_owned())
}

/// The cell column of `needle` in `line`: byte indexes and cell
/// columns part on multibyte text.
fn cell_x(line: &str, needle: &str) -> u16 {
    let byte = line
        .find(needle)
        .unwrap_or_else(|| panic!("no {needle:?} in {line:?}"));
    u16::try_from(crate::format::width(&line[..byte])).unwrap_or(u16::MAX)
}

/// A choosing app with the catalogue read and the picker open.
fn choosing(width: u16, height: u16) -> App {
    let mut app = attached(width, height);
    app.on_models(Ok(catalogue()));
    open(&mut app);
    app
}

#[test]
fn an_overwide_bedrock_model_id_has_an_ellipsis() {
    let mut app = attached(80, 24);
    let mut models = catalogue();
    models.models.truncate(1);
    let model = &mut models.models[0];
    model.provider = "bedrock".to_owned();
    model.id = "us.anthropic.claude-sonnet-4-5-20250929-v1:0-with-a-long-inference-profile-name"
        .to_owned();
    model.reference = format!("bedrock/{}", model.id);
    app.on_models(Ok(models.clone()));
    open(&mut app);
    let shown = screen(&app, 80, 24);
    let (_, row) = find_row(&shown, "us.anthropic");
    assert!(
        row.contains('…'),
        "truncated model row needs an ellipsis:\n{shown}"
    );

    let mut app = attached(80, 24);
    app.on_models(Ok(models));
    assert_eq!(app.scoped_models_command(), Effect::None);
    let shown = screen(&app, 80, 24);
    let (_, row) = find_row(&shown, "us.anthropic");
    assert!(
        row.contains('…'),
        "truncated checklist row needs an ellipsis:\n{shown}"
    );
}

/// An open picker whose session model is the supplied catalogue entry.
fn choosing_current(reference: &str) -> PickerView {
    let mut app = attached(80, 24);
    current_model(&mut app, reference);
    app.on_models(Ok(catalogue()));
    open(&mut app);
    app.model_picker_view().expect("open")
}

/// Priced, free, unpriced and tiered models with no role or level cells.
fn priced() -> Catalogue {
    let fixture = catalogue();
    let prices = [
        fixture.models[0].price.clone(),
        Some(Price {
            micros_per_mtok: 0,
            input: 0,
            output: 0,
            tiers: vec![],
        }),
        None,
        fixture.models[3].price.clone(),
    ];
    Catalogue {
        models: prices
            .into_iter()
            .enumerate()
            .map(|(at, price)| {
                let id = format!("p{}", at + 1);
                ModelEntry {
                    recommended: false,
                    reference: format!("acme/{id}"),
                    provider: "acme".to_owned(),
                    id,
                    name: None,
                    levels: vec![],
                    default_level: None,
                    configured: None,
                    roles: vec![],
                    is_new: false,
                    price,
                }
            })
            .collect(),
        ..Default::default()
    }
}

/// An attached session with a last call only when `usage` names its input.
fn priced_session(usage: Option<u64>) -> App {
    priced_session_with(usage, priced())
}

fn priced_session_with(usage: Option<u64>, catalogue: Catalogue) -> App {
    let mut app = attached(160, 48);
    let mut event = {
        crate::app::testkit::envelope_with_metadata(
            EventKind::PreambleBuilt,
            contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
            0,
            None,
            None,
            None,
            serde_json::json!({
                "reason": "start", "model": "acme/p1", "context_window": 200000,
                "trigger_at": 150000, "thinking": null, "tool_choice": "auto",
                "cache_lifetime": "5m", "system_prompt": "", "tools": [],
            })
            .as_object()
            .unwrap()
            .clone(),
        )
    };
    app.on_line(crate::link::Line::Session(event.clone()));
    if let Some(input) = usage {
        event.kind = EventKind::UsageRecorded;
        event.payload = serde_json::json!({
            "generation_id": "g_1", "model": "acme/p1",
            "tokens": {"input": input, "cache_read": 0, "cache_write": {}, "output": 0},
            "input_bytes": 1, "cost": null,
        })
        .as_object()
        .unwrap()
        .clone();
        app.on_line(crate::link::Line::Session(event));
    }
    app.on_models(Ok(catalogue));
    open(&mut app);
    app
}

#[test]
fn a_vendor_only_model_shows_its_new_marker_without_a_price() {
    let mut catalogue = priced();
    catalogue.models[2].is_new = true;
    let app = priced_session_with(Some(84_000), catalogue);

    let text = screen(&app, 160, 48);
    let (_, new_model) = find_row(&text, "p3");
    let (_, known_model) = find_row(&text, "p1");
    assert!(new_model.contains("· new"), "{new_model}");
    assert!(!new_model.contains("/M"), "{new_model}");
    assert!(!new_model.contains("free"), "{new_model}");
    assert!(new_model.contains("switch ~84k tokens"), "{new_model}");
    assert!(!new_model.contains('$'), "{new_model}");
    assert!(!known_model.contains("· new"), "{known_model}");
    insta::assert_snapshot!("vendor-only-model", text);
}

#[test]
fn no_conversation_shows_prices_and_no_switch_cost() {
    let app = priced_session(None);
    let text = screen(&app, 160, 48);
    let (_, p1) = find_row(&text, "p1");
    let (_, p2) = find_row(&text, "p2");
    let (_, p3) = find_row(&text, "p3");
    let (_, p4) = find_row(&text, "p4");
    assert!(p1.contains("$3.00 in · $15.00 out /M"), "{p1}");
    assert!(p2.contains("free"), "{p2}");
    assert!(!p2.contains("/M"), "{p2}");
    assert!(!p3.contains("/M"), "{p3}");
    assert!(!p3.contains("free"), "{p3}");
    assert!(p4.contains("$2.00 in · $8.00 out /M"), "{p4}");
    assert!(!p4.contains("tier"), "{p4}");
    for row in [p1, p2, p3, p4] {
        assert!(!row.contains("switch"), "{row}");
        assert!(!row.contains('—'), "{row}");
    }
    insta::assert_snapshot!("prices-empty", text);
}

#[test]
fn a_conversation_labels_the_switch_cost() {
    let app = priced_session(Some(84_000));
    let text = screen(&app, 160, 48);
    let (_, p1) = find_row(&text, "p1");
    let (_, p2) = find_row(&text, "p2");
    let (_, p3) = find_row(&text, "p3");
    let (_, p4) = find_row(&text, "p4");
    assert!(p1.ends_with('—'), "{p1}");
    assert!(!p1.contains("switch"), "{p1}");
    assert!(p1.contains("$3.00 in · $15.00 out /M"), "{p1}");
    assert!(p2.contains("free"), "{p2}");
    assert!(p2.contains("switch ~84k tokens · $0.00"), "{p2}");
    assert!(p3.contains("switch ~84k tokens"), "{p3}");
    assert!(!p3.contains('$'), "{p3}");
    assert!(p4.contains("$2.00 in · $8.00 out /M"), "{p4}");
    assert!(p4.contains("switch ~84k tokens · $0.17"), "{p4}");
    insta::assert_snapshot!("prices", text);
}

#[test]
fn an_eighty_column_picker_keeps_price_and_switch_cost_separate() {
    let mut app = priced_session_with(Some(84_000), catalogue());
    app.set_size(80, 24);
    let buf = buffer(&app, 80, 24);
    let text = crate::view::text(&buf);
    let (y, row) = find_row(&text, "m1");
    let price_end = cell_x(&row, "/M") + 2;
    let switch_at = cell_x(&row, "switch");
    assert_eq!(
        switch_at,
        price_end + 1,
        "price and switch must have one blank: {row}"
    );
    assert_eq!(buf[(switch_at - 1, y)].symbol(), " ");
}

#[test]
fn an_eighty_column_checklist_keeps_price_and_switch_cost_separate() {
    let mut catalogue = priced();
    catalogue.models[1].roles = vec!["r".repeat(34)];
    let mut app = priced_session_with(Some(84_000), catalogue);
    assert_eq!(app.scoped_models_command(), Effect::None);
    app.set_size(80, 24);
    let buf = buffer(&app, 80, 24);
    let text = crate::view::text(&buf);
    let (y, row) = find_row(&text, "p2");
    let switch_at = cell_x(&row, "switch");
    assert_eq!(
        buf[(switch_at - 1, y)].symbol(),
        " ",
        "checklist gap: {row}"
    );
}

#[test]
fn the_tier_in_force_turns_over_past_its_threshold() {
    for usage in [99_999, 100_000, 100_001] {
        let app = priced_session(Some(usage));
        let (_, row) = find_row(&screen(&app, 160, 48), "p4");
        if usage == 100_001 {
            assert!(
                row.contains("$3.00 in · $12.00 out /M · tier 100k+"),
                "{row}"
            );
            assert!(row.contains("switch ~100k · $0.30"), "{row}");
        } else {
            assert!(row.contains("$2.00 in · $8.00 out /M"), "{row}");
            assert!(!row.contains("tier"), "{row}");
            assert!(row.contains("switch ~100k tokens · $0.20"), "{row}");
        }
    }
}

#[test]
fn a_narrow_screen_drops_the_prices_whole() {
    let app = priced_session(Some(84_000));
    let view = app.model_picker_view().unwrap();
    for (width, priced) in [(63, false), (64, true), (65, true)] {
        let rows = body(&view, width, 48);
        let text: String = rows
            .iter()
            .flat_map(|row| row.spans.iter().chain(&row.right))
            .map(|span| span.content.as_ref())
            .collect();
        for id in ["p1", "p2", "p3", "p4"] {
            assert!(text.contains(id), "{text}");
        }
        assert!(text.contains("switch"), "{text}");
        assert_eq!(text.contains("/M"), priced, "{text}");
        assert_eq!(text.contains("free"), priced, "{text}");
    }
}

#[test]
fn the_prices_cell_takes_no_click_target() {
    let app = priced_session(Some(84_000));
    let view = app.model_picker_view().unwrap();
    for model in [&view.sections[0].models[0], &view.sections[0].models[2]] {
        let row = super::model_first_row(model, false, true);
        assert_eq!(
            row.targets,
            [
                (0, u16::MAX, TargetId::View(Spot::Row(model.at))),
                (2, 4, TargetId::View(Spot::Cell(model.at, 0))),
            ]
        );
    }
}

#[test]
fn checklist_rows_carry_prices_and_the_switch_label() {
    let mut app = priced_session(Some(84_000));
    assert_eq!(app.scoped_models_command(), Effect::None);
    let text = screen(&app, 160, 48);
    let (_, p2) = find_row(&text, "p2");
    assert!(p2.contains("free"), "{p2}");
    assert!(p2.contains("switch ~84k tokens · $0.00"), "{p2}");
    let (_, p1) = find_row(&text, "p1");
    assert!(p1.ends_with('—'), "{p1}");
    assert!(p1.contains("$3.00 in · $15.00 out /M"), "{p1}");
    let view = app.model_picker_view().unwrap();
    let narrow = body(&view, 63, 48);
    let text: String = narrow
        .iter()
        .flat_map(|row| &row.spans)
        .map(|span| span.content.as_ref())
        .collect();
    assert!(!text.contains("/M"), "{text}");
    assert!(!text.contains("free"), "{text}");
}

#[test]
fn list() {
    let app = choosing(160, 48);
    insta::assert_snapshot!("list", screen(&app, 160, 48));
}

#[test]
fn narrow_list() {
    let app = choosing(100, 40);
    insta::assert_snapshot!("narrow-list", screen(&app, 100, 40));
}

#[test]
fn levels_current_and_saved() {
    let mut app = attached(160, 48);
    app.on_line(crate::link::Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::PreambleBuilt,
            contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
            0,
            None,
            None,
            None,
            serde_json::json!({
                "reason": "start", "model": "acme/m1", "context_window": 200000,
                "trigger_at": 150000, "thinking": "high",
                "tool_choice": "auto", "cache_lifetime": "5m",
                "system_prompt": "", "tools": [],
            })
            .as_object()
            .cloned()
            .unwrap_or_default(),
        )
    }));
    app.on_line(crate::link::Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::UsageRecorded,
            contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
            0,
            None,
            None,
            None,
            serde_json::json!({
                "generation_id": "g_1", "model": "acme/m1",
                "tokens": {"input": 1000, "cache_read": 200000,
                    "cache_write": {"1h": 34}, "output": 5},
                "input_bytes": 1, "cost": null,
            })
            .as_object()
            .cloned()
            .unwrap_or_default(),
        )
    }));
    app.on_models(Ok(catalogue()));
    open(&mut app);
    insta::assert_snapshot!("levels", screen(&app, 160, 48));
}

#[test]
fn narrow_levels() {
    let mut app = choosing(100, 40);
    for _ in 0..3 {
        let now = fakes::clock::FakeClock::new().now();
        assert_eq!(app.on_key(Key::Down, now), Effect::None);
    }
    insta::assert_snapshot!("narrow-levels", screen(&app, 100, 40));
}

#[test]
fn scoped() {
    let mut app = attached(160, 48);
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
        test_value.scoped_models = vec!["acme/m1".to_owned(), "zeta/z2".to_owned()];
        test_value
    });
    app.on_models(Ok(catalogue()));
    open(&mut app);
    insta::assert_snapshot!("scoped", screen(&app, 160, 48));
}

#[test]
fn narrow_scoped() {
    let mut app = attached(100, 40);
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
        test_value.scoped_models = vec!["acme/m1".to_owned(), "zeta/z2".to_owned()];
        test_value
    });
    app.on_models(Ok(catalogue()));
    open(&mut app);
    insta::assert_snapshot!("narrow-scoped", screen(&app, 100, 40));
}

#[test]
fn scoped_all() {
    let mut app = attached(160, 48);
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
        test_value.scoped_models = vec!["acme/m1".to_owned(), "zeta/z2".to_owned()];
        test_value
    });
    app.on_models(Ok(catalogue()));
    open(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Tab, now), Effect::None);
    let text = screen(&app, 160, 48);
    insta::assert_snapshot!("scoped-all", text);
    // `docs/tui.md`, "The model picker": Esc is the final footer action.
    let (_, footer) = find_row(&text, "Esc close");
    assert!(footer.trim_end().ends_with("Esc close"), "{footer}");
}

#[test]
fn a_plain_list_footer_wraps_between_entries_at_80_columns() {
    // `docs/tui.md`, "The model picker" promises this footer order.
    let app = choosing(80, 24);
    let text = screen(&app, 80, 24);
    let entries = [
        "↑↓ move",
        "←→ levels",
        "Enter choose",
        "Ctrl+S session",
        "Ctrl+R refresh",
        "Esc close",
    ];
    let footer_rows: Vec<_> = text
        .lines()
        .filter(|line| entries.iter().any(|entry| line.contains(entry)))
        .collect();
    assert_eq!(footer_rows.len(), 2, "{text}");

    let mut positions = Vec::new();
    for entry in entries {
        let (row, line) = footer_rows
            .iter()
            .enumerate()
            .find(|(_, line)| line.contains(entry))
            .unwrap_or_else(|| panic!("missing footer entry {entry:?}: {text}"));
        positions.push((row, cell_x(line, entry)));
    }
    assert!(
        positions.windows(2).all(|pair| pair[0] <= pair[1]),
        "{positions:?}"
    );
    for line in &footer_rows {
        let trimmed = line.trim();
        assert!(!trimmed.starts_with('·'), "{line:?}");
        assert!(!trimmed.ends_with('·'), "{line:?}");
    }
    let (_, body) = find_row(&text, "Type to search");
    let body_x = cell_x(&body, "Type to search");
    assert_eq!(cell_x(footer_rows[0], "↑↓ move"), body_x, "{text}");
    assert_eq!(cell_x(footer_rows[1], "Backspace erase"), body_x, "{text}");
}

#[test]
fn picker_footer_rows_follow_the_tab_label_at_100_columns() {
    let footer_width = |view: &PickerView| {
        crate::view::overlay::legend(&view.footer)
            .spans
            .iter()
            .map(|span| crate::format::width(&span.content))
            .sum::<usize>()
    };
    let footer_height = |view: &PickerView| {
        crate::view::overlay::footer::height(&crate::view::overlay::legend(&view.footer), 100)
    };

    let mut all = choosing(100, 40).model_picker_view().expect("open");
    all.footer = vec![
        ("↑↓", "move"),
        ("←→", "levels"),
        ("Enter", "choose"),
        ("Tab", "show all"),
        ("Ctrl+S", "session"),
        ("Ctrl+R", "refresh"),
        ("Esc", "close"),
    ];
    assert_eq!(footer_width(&all), 95);
    assert_eq!(footer_height(&all), 1);

    let mut scoped = all;
    scoped.footer[3] = ("Tab", "show scoped");
    assert_eq!(footer_width(&scoped), 98);
    assert_eq!(footer_height(&scoped), 2);

    let plain = choosing(100, 40).model_picker_view().expect("open");
    assert_eq!(footer_width(&plain), 129);
    assert_eq!(footer_height(&plain), 2);
}

#[test]
fn model_fit_reserves_one_more_footer_row_at_80_than_160_columns() {
    let mut view = choosing(160, 48).model_picker_view().expect("open");
    view.footer = vec![
        ("↑↓", "move"),
        ("←→", "levels"),
        ("Enter", "choose"),
        ("Tab", "show scoped"),
        ("Ctrl+S", "session"),
        ("Ctrl+R", "refresh"),
        ("Esc", "close"),
    ];
    let footer = crate::view::overlay::legend(&view.footer);
    assert_eq!(crate::view::overlay::footer::height(&footer, 74), 2);
    assert_eq!(crate::view::overlay::footer::height(&footer, 98), 2);
    let narrow = model_fit(&view, 80, 24);
    let wide = model_fit(&view, 160, 24);
    assert_eq!(wide - narrow, 1);
}

#[test]
fn a_scoped_all_footer_widens_the_refresh_row_to_the_inner_right_edge() {
    let mut view = choosing(160, 48).model_picker_view().expect("open");
    view.footer = vec![
        ("↑↓", "move"),
        ("←→", "levels"),
        ("Enter", "choose"),
        ("Tab", "show scoped"),
        ("Ctrl+S", "session"),
        ("Ctrl+R", "refresh"),
        ("Esc", "close"),
    ];
    let area = Rect::new(0, 0, 160, 48);
    let mut buf = Buffer::empty(area);
    let slab = super::draw(&view, area, &mut buf, &mut Vec::new());
    assert_eq!(slab.width, 102);
    let text = crate::view::text(&buf);
    let (_, row) = find_row(&text, "⟳ refresh all");
    assert_eq!(
        cell_x(&row, "⟳ refresh all")
            + u16::try_from(crate::format::width("⟳ refresh all")).unwrap_or(u16::MAX),
        slab.right() - 2,
        "{row}"
    );
}

#[test]
fn page_down_at_80_by_24_keeps_focus_on_a_drawn_model_row() {
    let mut app = choosing(80, 24);
    assert_eq!(
        app.on_key(Key::PageDown, fakes::clock::FakeClock::new().now()),
        Effect::None
    );
    let view = app.model_picker_view().expect("open");
    let focused = view.focused.expect("a focused model");
    let model = view
        .sections
        .iter()
        .flat_map(|section| section.models.iter())
        .find(|model| model.at == focused)
        .expect("the focused model is shown");
    let text = screen(&app, 80, 24);
    assert!(
        text.lines()
            .any(|line| line.contains(&format!("› {}", model.id))),
        "{text}"
    );
}

#[test]
fn refreshing() {
    let mut app = choosing(160, 48);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::CtrlR, now), Effect::None);
    assert_eq!(app.take_reads(), Some(crate::catalogue::Refresh::Every));
    insta::assert_snapshot!("refreshing", screen(&app, 160, 48));
}

#[test]
fn narrow_refreshing() {
    let mut app = choosing(100, 40);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::CtrlR, now), Effect::None);
    assert_eq!(app.take_reads(), Some(crate::catalogue::Refresh::Every));
    insta::assert_snapshot!("narrow-refreshing", screen(&app, 100, 40));
}

/// Chooses the selected row for this session only, answering its
/// command, and reopens: the row draws its third row.
fn choose_session_only(app: &mut App) {
    assert!(app.model_picker_open());
    let now = fakes::clock::FakeClock::new().now();
    let pressed = crate::stroke::Stroke::parse("ctrl+s").unwrap();
    let Effect::Send(lines) = app.on_press(pressed, now) else {
        panic!("a session-only choice sends one line");
    };
    assert_eq!(lines.len(), 1);
    let line: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
    let id = line["id"].as_str().expect("a command id").to_owned();
    app.on_line(crate::link::Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::CommandAccepted,
            contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
            0,
            None,
            None,
            None,
            [("command_id".to_owned(), serde_json::json!(id))]
                .into_iter()
                .collect(),
        )
    }));
    open(app);
}

#[test]
fn session_only() {
    let mut app = choosing(160, 48);
    choose_session_only(&mut app);
    insta::assert_snapshot!("session-only", screen(&app, 160, 48));
}

#[test]
fn narrow_session_only() {
    let mut app = choosing(100, 40);
    let now = fakes::clock::FakeClock::new().now();
    for _ in 0..3 {
        assert_eq!(app.on_key(Key::Down, now), Effect::None);
    }
    choose_session_only(&mut app);
    insta::assert_snapshot!("narrow-session-only", screen(&app, 100, 40));
}

#[test]
fn filtered() {
    let mut app = choosing(160, 48);
    let now = fakes::clock::FakeClock::new().now();
    for ch in ['m', '1'] {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    insta::assert_snapshot!("filtered", screen(&app, 160, 48));
}

#[test]
fn narrow_filtered() {
    let mut app = choosing(100, 40);
    let now = fakes::clock::FakeClock::new().now();
    for ch in ['m', '1'] {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    insta::assert_snapshot!("narrow-filtered", screen(&app, 100, 40));
}

#[test]
fn filtered_empty() {
    let mut app = choosing(160, 48);
    let now = fakes::clock::FakeClock::new().now();
    for ch in ['q', 'q', 'q'] {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    insta::assert_snapshot!("filtered-empty", screen(&app, 160, 48));
}

#[test]
fn narrow_filtered_empty() {
    let mut app = choosing(100, 40);
    let now = fakes::clock::FakeClock::new().now();
    for ch in ['q', 'q', 'q'] {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    insta::assert_snapshot!("narrow-filtered-empty", screen(&app, 100, 40));
}

#[test]
fn scope() {
    let mut app = attached(160, 48);
    app.on_models(Ok(catalogue()));
    assert_eq!(app.scoped_models_command(), Effect::None);
    let view = app.model_picker_view().expect("open");
    assert_eq!(
        view.footer,
        [
            ("↑↓", "move"),
            ("PgUp/PgDn", "page"),
            ("Enter", "toggle"),
            ("Type", "filter"),
            ("Backspace", "erase"),
            ("Ctrl+S", "save"),
            ("Ctrl+R", "refresh"),
            ("Esc", "close")
        ]
    );
    insta::assert_snapshot!("scope", screen(&app, 160, 48));
}

#[test]
fn narrow_scope() {
    let mut app = attached(100, 40);
    app.on_models(Ok(catalogue()));
    assert_eq!(app.scoped_models_command(), Effect::None);
    insta::assert_snapshot!("narrow-scope", screen(&app, 100, 40));
}

#[test]
fn exactly_one_row_bars_while_a_model_shows() {
    let app = choosing(160, 48);
    let view = app.model_picker_view().expect("open");
    assert_eq!(view.focused, Some(3));
    let bars = body(&view, 160, 48).iter().filter(|row| row.barred).count();
    assert_eq!(bars, 1);
    // Moving the selection moves the bar with it.
    let mut app = choosing(160, 48);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    let view = app.model_picker_view().expect("open");
    assert_eq!(view.focused, Some(4));
    let bars: Vec<usize> = body(&view, 160, 48)
        .iter()
        .enumerate()
        .filter(|(_, row)| row.barred)
        .map(|(at, _)| at)
        .collect();
    assert_eq!(bars.len(), 1);
    // On screen the bar covers exactly one row.
    assert_eq!(barred(&buffer(&app, 160, 48)).len(), 1);
}

#[test]
fn no_bar_with_only_a_message() {
    let mut app = choosing(80, 24);
    let now = fakes::clock::FakeClock::new().now();
    for ch in ['q', 'q', 'q'] {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    let view = app.model_picker_view().expect("open");
    assert!(view.no_match);
    assert_eq!(
        body(&view, 80, 24).iter().filter(|row| row.barred).count(),
        0
    );
    assert!(barred(&buffer(&app, 80, 24)).is_empty());
}

#[test]
fn the_window_keeps_the_focused_model_whole() {
    let mut app = attached(80, 10);
    app.on_models(Ok(catalogue()));
    open(&mut app);
    let view = app.model_picker_view().expect("open");
    // Ten rows hold the filter, the buttons, the heading and one model:
    // the first, focused one.
    assert_eq!(view.focused, Some(3));
    let (start, end) = window(&view, 3);
    assert_eq!((start, end), (0, 1));
    // Past the first model the window follows the focus: `z1` with its
    // heading is all three rows hold.
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    let view = app.model_picker_view().expect("open");
    let (start, end) = window(&view, 3);
    assert_eq!((start, end), (2, 3));
}

#[test]
fn page_steps_cover_the_window_less_one() {
    let app = choosing(160, 48);
    let view = app.model_picker_view().expect("open");
    // Four models fit: a page holds four. At 160 columns the footer fits
    // on one row.
    assert_eq!(page_step(&view, 160, 48), 4);
    // A short screen fits one model: a page moves one.
    assert_eq!(page_step(&view, 160, 10), 1);
}

#[test]
fn failed_install_error_rows_take_space_in_the_focus_window() {
    // A failed install keeps its error row below the provider (`docs/tui.md`, "The model picker").
    let view = PickerView {
        filter: String::new(),
        count: String::new(),
        toggle: None,
        buttons_at: 1,
        sections: Vec::new(),
        no_match: false,
        status: Vec::new(),
        footer: Vec::new(),
        refresh: true,
        spinner: String::new(),
        focused: Some(2),
        top: 0,
        logged_out: Vec::new(),
        installs: vec![
            InstallRow {
                at: 2,
                provider: "failed".to_owned(),
                hits: Vec::new(),
                progress: Some(Progress::Failed("no network".to_owned())),
            },
            InstallRow {
                at: 3,
                provider: "next".to_owned(),
                hits: Vec::new(),
                progress: None,
            },
        ],
        outcomes: Vec::new(),
    };

    assert_eq!(window(&view, 2), (0, 1));
}

#[test]
fn logged_out_separator_takes_space_after_a_model_section() {
    // A blank separates logged-out rows from model sections (`docs/tui.md`, "The model picker").
    let mut view = PickerView {
        filter: String::new(),
        count: String::new(),
        toggle: None,
        buttons_at: 1,
        sections: vec![Section {
            other: None,
            provider: "acme".to_owned(),
            state: Fresh::Unknown,
            models: vec![ModelRow {
                at: 0,
                id: "m1".to_owned(),
                hits: vec![false; 2],
                roles: Vec::new(),
                current: false,
                scoped: false,
                is_new: false,
                price: None,
                cost: None,
                levels: Vec::new(),
                saved: None,
                chip: None,
                mark: None,
                session_only: false,
            }],
            left_out: Vec::new(),
        }],
        no_match: false,
        status: Vec::new(),
        footer: Vec::new(),
        refresh: true,
        spinner: String::new(),
        focused: Some(0),
        top: 0,
        logged_out: vec![LoggedOutRow {
            at: 1,
            provider: "zed".to_owned(),
            hits: vec![false; 3],
            hint: None,
        }],
        installs: Vec::new(),
        outcomes: Vec::new(),
    };

    let (start, end) = window(&view, 5);
    assert_eq!((start, end), (0, 2));
    assert_eq!(rows_for(&view, &items(&view), start, end), 5);

    // When focus starts on the logged-out row, the off-window model adds no separator.
    view.focused = Some(1);
    let (start, end) = window(&view, 1);
    assert_eq!((start, end), (1, 2));
    assert_eq!(rows_for(&view, &items(&view), start, end), 1);
}

#[test]
fn ids_draw_in_accent_with_the_query_bold() {
    let mut app = choosing(80, 24);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Char('z'), now), Effect::None);
    let buf = buffer(&app, 80, 24);
    let text = crate::view::text(&buf);
    let (y, line) = find_row(&text, "z2");
    // Off the bar the id reads in `accent`: the hit bold, the rest
    // plain. (`z1` holds the bar, which bolds its whole row.)
    let x = cell_x(&line, "z2");
    assert_eq!(buf[(x, y)].fg, Role::Accent.color());
    assert!(buf[(x, y)].modifier.contains(Modifier::BOLD));
    assert_eq!(buf[(x.saturating_add(1), y)].fg, Role::Accent.color());
    assert!(
        !buf[(x.saturating_add(1), y)]
            .modifier
            .contains(Modifier::BOLD)
    );
}

#[test]
fn current_levels_and_refreshing_draw_in_their_colours() {
    let mut app = attached(80, 24);
    app.on_models(Ok(catalogue()));
    open(&mut app);
    // The focused model's levels draw in `attention`, its chip bold.
    let buf = buffer(&app, 80, 24);
    let text = crate::view::text(&buf);
    let (y, line) = find_row(&text, "thinking");
    let x = cell_x(&line, "low");
    assert_eq!(buf[(x, y)].fg, Role::Attention.color());
    // `m1` preselects `high`: the chip reads bold in brackets.
    let x = cell_x(&line, "[high]");
    assert!(buf[(x, y)].modifier.contains(Modifier::BOLD));
    // A refreshing provider reads in `attention`.
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::CtrlR, now), Effect::None);
    assert_eq!(app.take_reads(), Some(crate::catalogue::Refresh::Every));
    let buf = buffer(&app, 80, 24);
    let text = crate::view::text(&buf);
    let (y, line) = find_row(&text, "⟳ refreshing");
    let x = cell_x(&line, "⟳");
    assert_eq!(buf[(x, y)].fg, Role::Attention.color());
}

#[test]
fn clicks_cover_the_buttons_chips_and_marks() {
    let app = choosing(80, 24);
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    let ids: Vec<TargetId> = crate::view::render(&app, area, &mut buf, None)
        .iter()
        .map(|target| target.id)
        .collect();
    // The footer's Esc action, the refresh button, the name, roles and
    // chips take clicks. Layout rows: 0 the filter, 1 the buttons, 2 the
    // `acme` heading, 3 `acme/m1` with its name, roles and two chips.
    assert!(ids.contains(&TargetId::View(Spot::Esc)));
    assert!(!ids.contains(&TargetId::View(Spot::Close)));
    assert!(ids.contains(&TargetId::View(Spot::Cell(1, 0))));
    assert!(ids.contains(&TargetId::View(Spot::Cell(3, 0))));
    assert!(ids.contains(&TargetId::View(Spot::Cell(3, 1))));
    assert!(ids.contains(&TargetId::View(Spot::Cell(3, 2))));
    assert!(ids.contains(&TargetId::View(Spot::Cell(3, 3))));
    // The filter and the heading take none of their own.
    assert!(ids.iter().all(|id| *id != TargetId::View(Spot::Cell(0, 0))));
    assert!(ids.iter().all(|id| *id != TargetId::View(Spot::Cell(2, 0))));
    assert!(ids.iter().all(|id| *id != TargetId::View(Spot::Cell(2, 1))));
}

#[test]
fn choice_rows_open_with_a_gutter() {
    let app = choosing(80, 24);
    let buf = buffer(&app, 80, 24);
    let text = crate::view::text(&buf);
    // The barred row carries "› " in its gutter...
    let (_, m1) = find_row(&text, "m1");
    assert!(m1.contains("› m1"), "{m1}");
    // ...every other choice row two blank columns, with the levels hung
    // under the id.
    let (_, m2) = find_row(&text, "m2");
    let at = m2.find("m2").unwrap();
    assert!(m2[..at].ends_with("  "), "{m2}");
    assert!(
        text.lines().any(|line| line.contains("      thinking")),
        "{text}"
    );
    // A click on the id still selects its row.
    let area = Rect::new(0, 0, 80, 24);
    let mut scratch = Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut scratch, None);
    let (y, line) = find_row(&text, "m2");
    let x = cell_x(&line, "m2");
    assert_eq!(
        crate::mouse::hit(&targets, x, y),
        Some(TargetId::View(Spot::Cell(4, 0)))
    );
}

/// Each span's text, in order.
fn texts(spans: &[ratatui::text::Span<'_>]) -> Vec<String> {
    spans.iter().map(|span| span.content.to_string()).collect()
}

#[test]
fn a_hit_after_plain_text_keeps_the_text_order() {
    let spans = id_spans("m1", &[false, true]);
    assert_eq!(texts(&spans), ["m", "1"]);
    assert_eq!(
        spans[1].style,
        Style::new()
            .fg(Role::Accent.color())
            .add_modifier(Modifier::BOLD)
            .add_modifier(Modifier::UNDERLINED)
    );
}

#[test]
fn a_plain_run_between_two_hits_splits_them() {
    let spans = id_spans("a1b", &[true, false, true]);
    assert_eq!(texts(&spans), ["a", "1", "b"]);
    let accent = Style::new().fg(Role::Accent.color());
    let bold = accent
        .add_modifier(Modifier::BOLD)
        .add_modifier(Modifier::UNDERLINED);
    assert_eq!(spans[0].style, bold);
    assert_eq!(spans[1].style, accent);
    assert_eq!(spans[2].style, bold);
}

#[test]
fn a_long_id_puts_the_roles_cell_after_its_name() {
    let mut cat = catalogue();
    cat.models[0].id = "longname1".to_owned();
    let mut app = attached(80, 24);
    app.on_models(Ok(cat));
    open(&mut app);
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    let text = crate::view::text(&buf);
    let (y, line) = find_row(&text, "longname1");
    let roles_at = cell_x(&line, " [deep]");
    assert_eq!(
        crate::mouse::hit(&targets, roles_at - 1, y),
        Some(TargetId::View(Spot::Cell(3, 0)))
    );
    assert_eq!(
        crate::mouse::hit(&targets, roles_at, y),
        Some(TargetId::View(Spot::Cell(3, 1)))
    );
}

#[test]
fn the_level_chips_take_clicks_past_the_thinking_label() {
    let app = choosing(80, 24);
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    let text = crate::view::text(&buf);
    let (y, line) = find_row(&text, "thinking");
    let low = cell_x(&line, "low");
    let high = cell_x(&line, "[high]");
    assert_eq!(
        crate::mouse::hit(&targets, low, y),
        Some(TargetId::View(Spot::Cell(3, 2)))
    );
    assert_eq!(
        crate::mouse::hit(&targets, high, y),
        Some(TargetId::View(Spot::Cell(3, 3)))
    );
}

#[test]
fn an_unfocused_row_draws_its_saved_level_dim() {
    let app = choosing(80, 26);
    let buf = buffer(&app, 80, 26);
    let text = crate::view::text(&buf);
    let (y, _) = find_row(&text, "z2 [chat]");
    let below = text
        .lines()
        .nth(usize::from(y) + 1)
        .expect("z2's second row");
    let x = cell_x(below, "[high]");
    let cell = &buf[(x, y + 1)];
    assert_ne!(cell.fg, Role::Attention.color());
    assert!(!cell.modifier.contains(Modifier::BOLD));
}

#[test]
fn the_focused_saved_level_is_bold_when_another_chip_is_chosen() {
    let mut app = choosing(80, 26);
    let now = fakes::clock::FakeClock::new().now();
    for _ in 0..3 {
        assert_eq!(app.on_key(Key::Down, now), Effect::None);
    }
    app.on_edit(Edit::Left);
    let buf = buffer(&app, 80, 26);
    let text = crate::view::text(&buf);
    let (y, line) = find_row(&text, "[low] high");
    let x = cell_x(&line, "high");
    assert!(buf[(x, y)].modifier.contains(Modifier::BOLD));
    assert_eq!(buf[(x, y)].fg, Role::Attention.color());
}

#[test]
fn a_checklist_row_cuts_its_id_from_the_roles_cell() {
    let mut app = attached(160, 48);
    app.on_models(Ok(catalogue()));
    assert_eq!(app.scoped_models_command(), Effect::None);
    let area = Rect::new(0, 0, 160, 48);
    let mut buf = Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    let text = crate::view::text(&buf);
    let (y, line) = find_row(&text, "m1 [deep]");
    let id_at = cell_x(&line, "m1");
    let roles_at = cell_x(&line, " [deep]");
    assert_eq!(
        crate::mouse::hit(&targets, id_at, y),
        Some(TargetId::View(Spot::Cell(3, 1)))
    );
    assert_eq!(
        crate::mouse::hit(&targets, roles_at, y),
        Some(TargetId::View(Spot::Cell(3, 2)))
    );
}

#[test]
fn a_window_starting_on_a_heading_takes_one_row_for_it() {
    let mut app = choosing(160, 48);
    let now = fakes::clock::FakeClock::new().now();
    for _ in 0..2 {
        assert_eq!(app.on_key(Key::Down, now), Effect::None);
    }
    let view = app.model_picker_view().expect("open");
    let z1 = view
        .sections
        .iter()
        .flat_map(|section| section.models.iter())
        .find(|model| model.id == "z1")
        .expect("z1 is shown")
        .at;
    assert_eq!(view.focused, Some(z1));
    assert_eq!(window(&view, 5), (2, 4));
}

#[test]
fn a_session_only_model_takes_three_rows_in_the_window() {
    let mut app = choosing(160, 48);
    choose_session_only(&mut app);
    let view = app.model_picker_view().expect("open");
    assert_eq!(view.focused, Some(3));
    assert_eq!(window(&view, 5), (0, 1));
    assert_eq!(window(&view, 6), (0, 2));
}

/// The wheel moves the picker top by three body rows, as `docs/tui.md`, "Swapped views" states.
#[test]
fn wheel_moves_the_picker_top_by_three_body_rows() {
    let mut app = attached(100, 18);
    let mut catalogue = catalogue();
    catalogue.models = (0..20)
        .map(|at| ModelEntry {
            recommended: false,
            reference: format!("acme/m{at}"),
            provider: "acme".to_owned(),
            id: format!("m{at}"),
            levels: vec!["low".to_owned()],
            default_level: Some("low".to_owned()),
            configured: None,
            is_new: false,
            roles: Vec::new(),
            name: None,
            price: None,
        })
        .collect();
    app.on_models(Ok(catalogue.clone()));
    open(&mut app);
    assert_eq!(app.model_picker_view().unwrap().top, 0);

    app.on_wheel(&Mouse {
        kind: MouseKind::WheelDown,
        col: 50,
        row: 8,
    });

    assert_eq!(app.model_picker_view().unwrap().top, 3);

    // The renderer and top clamp keep the first row of a focused
    // multi-row model visible when it touches either viewport edge.
    let mut view = app.model_picker_view().unwrap();
    let height = u16::try_from(app.conversation_area_height())
        .unwrap_or(u16::MAX)
        .saturating_sub(1);
    let fit = model_fit(&view, 160, height);
    assert!(fit > 0);
    let display = display_rows(&view, false);
    let first = view.sections[0].models.first().expect("first model").at;
    let first_row = display
        .rows
        .iter()
        .position(|row| row.focus == Some(first))
        .expect("first model row");
    view.focused = Some(first);
    view.top = first_row;
    assert_eq!(keep_focus_visible_top(&view, 160, height), first_row);

    let last = view.sections[0].models.last().expect("last model").at;
    let last_row = display
        .rows
        .iter()
        .position(|row| row.focus == Some(last))
        .expect("last model row");
    view.focused = Some(last);
    view.top = last_row + 1 - fit;
    assert_eq!(keep_focus_visible_top(&view, 160, height), view.top);

    // With more body rows, navigation and a catalogue refresh retain a
    // still-valid wheel top; changing the query resets to the focus window.
    app.set_size(100, 24);
    assert_eq!(
        app.on_key(Key::Down, fakes::clock::FakeClock::new().now()),
        Effect::None
    );
    assert_eq!(app.model_picker_view().unwrap().top, 3);
    app.on_models(Ok(catalogue));
    assert_eq!(app.model_picker_view().unwrap().top, 3);
    assert_eq!(
        app.on_key(Key::Char('m'), fakes::clock::FakeClock::new().now()),
        Effect::None
    );
    let view = app.model_picker_view().unwrap();
    let height = u16::try_from(app.conversation_area_height())
        .unwrap_or(u16::MAX)
        .saturating_sub(1);
    assert_eq!(
        view.top,
        focus_window_top(&view, 160, height),
        "filter changes restore the focus-derived window"
    );
}

#[test]
fn a_refreshing_empty_filter_reserves_its_status_and_message_rows() {
    let mut app = choosing(160, 48);
    let now = fakes::clock::FakeClock::new().now();
    for ch in ['q', 'q', 'q'] {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    assert_eq!(app.on_key(Key::CtrlR, now), Effect::None);
    assert_eq!(app.take_reads(), Some(crate::catalogue::Refresh::Every));
    let view = app.model_picker_view().expect("open");
    assert!(view.no_match);
    assert_eq!(view.status.len(), 1);
    // The wrapped footer takes a second row, leaving one fewer body row.
    // The filter row, the buttons row, the status line and the no-match line.
    assert_eq!(
        model_fit(&view, 160, 24),
        usize::from(24 - super::CHROME - 2) - 5
    );
}

#[test]
fn the_checklist_mark_is_bold_on_focus_and_dim_unmarked() {
    let mut app = attached(80, 24);
    app.on_models(Ok(catalogue()));
    assert_eq!(app.scoped_models_command(), Effect::None);
    let now = fakes::clock::FakeClock::new().now();
    // Mark `m2`: the focused `m1` stays unmarked.
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    let buf = buffer(&app, 80, 24);
    let text = crate::view::text(&buf);
    // The focused mark is bold and black on `accent`, and dim while
    // unmarked: the bar keeps a span's dim.
    let (y, line) = find_row(&text, "[ ] m1");
    let x = cell_x(&line, "[ ]");
    assert!(buf[(x, y)].modifier.contains(Modifier::BOLD));
    assert!(buf[(x, y)].modifier.contains(Modifier::DIM));
    assert_eq!(buf[(x, y)].fg, crate::look::BAR_TEXT);
    assert_eq!(buf[(x, y)].bg, Role::Accent.color());
    // The focused id reads bold in black on `accent`.
    let x = cell_x(&line, "m1");
    assert_eq!(buf[(x, y)].fg, crate::look::BAR_TEXT);
    assert!(buf[(x, y)].modifier.contains(Modifier::BOLD));
    // An unfocused marked mark is neither bold nor dim.
    let (y, line) = find_row(&text, "[x] m2");
    let x = cell_x(&line, "[x]");
    assert!(!buf[(x, y)].modifier.contains(Modifier::BOLD));
    assert!(!buf[(x, y)].modifier.contains(Modifier::DIM));
    // An unfocused unmarked mark is dim and not bold, and so is its id.
    let (y, line) = find_row(&text, "[ ] z1");
    let x = cell_x(&line, "[ ]");
    assert!(buf[(x, y)].modifier.contains(Modifier::DIM));
    assert!(!buf[(x, y)].modifier.contains(Modifier::BOLD));
    let x = cell_x(&line, "z1");
    assert_eq!(buf[(x, y)].fg, Role::Accent.color());
    assert!(!buf[(x, y)].modifier.contains(Modifier::BOLD));
}

#[test]
fn the_checklist_thinking_row_is_dim_with_no_chip_targets() {
    let mut app = attached(80, 24);
    app.on_models(Ok(catalogue()));
    assert_eq!(app.scoped_models_command(), Effect::None);
    let view = app.model_picker_view().expect("open");
    let at = view.sections[0].models[0].at;
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    let text = crate::view::text(&buf);
    // `m1` is focused, yet its thinking row reads dim throughout, with
    // no bracketed chip.
    let (y, line) = find_row(&text, "thinking low high");
    assert!(!line.contains('['), "{line}");
    for needle in ["low", "high"] {
        let x = cell_x(&line, needle);
        assert!(buf[(x, y)].modifier.contains(Modifier::DIM), "{line}");
    }
    // Every level's first column selects the row: no chip cell sits
    // there.
    for needle in ["low", "high"] {
        let x = cell_x(&line, needle);
        assert_eq!(
            crate::mouse::hit(&targets, x, y),
            Some(TargetId::View(Spot::Row(at)))
        );
    }
    // No session-only row is drawn on the checklist.
    assert!(!text.contains("ⓢ"), "{text}");
}

#[test]
fn a_long_checklist_draws_no_refresh_button() {
    let mut app = attached(160, 48);
    app.on_models(Ok(catalogue()));
    assert_eq!(app.scoped_models_command(), Effect::None);
    let view = app.model_picker_view().expect("open");
    assert!(!view.refresh);
    assert_eq!(view.buttons_at, 1);
    let area = Rect::new(0, 0, 160, 48);
    let mut buf = Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    let text = crate::view::text(&buf);
    assert!(!text.contains("⟳ refresh all"), "{text}");
    let ids: Vec<TargetId> = targets.iter().map(|target| target.id).collect();
    assert!(
        ids.iter().all(|id| *id != TargetId::View(Spot::Cell(1, 0))),
        "a refresh target is drawn"
    );
}

#[test]
fn scope_filtered() {
    let mut app = attached(160, 48);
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
        test_value.scoped_models = vec!["acme/m1".to_owned(), "zeta/z2".to_owned()];
        test_value
    });
    app.on_models(Ok(catalogue()));
    assert_eq!(app.scoped_models_command(), Effect::None);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Char('z'), now), Effect::None);
    let view = app.model_picker_view().expect("open");
    assert_eq!(view.count, " 2 of 4 models · 2 marked ");
    assert_eq!(
        view.footer,
        [
            ("↑↓", "move"),
            ("PgUp/PgDn", "page"),
            ("Enter", "toggle"),
            ("Type", "filter"),
            ("Backspace", "erase"),
            ("Ctrl+S", "save"),
            ("Ctrl+R", "refresh"),
            ("Esc", "close")
        ]
    );
    let text = screen(&app, 160, 48);
    assert!(text.contains("[ ] z1"), "{text}");
    assert!(text.contains("[x] z2"), "{text}");
    insta::assert_snapshot!("scope-filtered", text);
}

#[test]
fn scope_filtered_empty() {
    let mut app = attached(160, 48);
    app.on_models(Ok(catalogue()));
    assert_eq!(app.scoped_models_command(), Effect::None);
    let now = fakes::clock::FakeClock::new().now();
    for ch in ['q', 'q', 'q'] {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    let view = app.model_picker_view().expect("open");
    assert_eq!(view.count, " 0 of 4 models · 0 marked ");
    assert!(view.no_match);
    assert!(view.sections.is_empty());
    let text = screen(&app, 160, 48);
    assert!(text.contains("No models match"), "{text}");
    insta::assert_snapshot!("scope-filtered-empty", text);
}

#[test]
fn a_huge_checklist_id_saturates_its_click_targets() {
    let mut cat = catalogue();
    cat.models.truncate(1);
    cat.models[0].id = "x".repeat(65_530);
    cat.models[0].roles = vec!["chat".to_owned()];
    let mut app = attached(160, 48);
    app.on_models(Ok(cat));
    assert_eq!(app.scoped_models_command(), Effect::None);
    let view = app.model_picker_view().expect("open");
    assert_eq!(view.sections[0].models[0].id.len(), 65_530);
    // Rendering the rows never overflows: every endpoint saturates.
    let rows = body(&view, 160, 48);
    let barred: Vec<_> = rows.iter().filter(|row| row.barred).collect();
    assert_eq!(barred.len(), 1);
    let at = view.sections[0].models[0].at;
    assert_eq!(
        barred[0].targets,
        vec![
            (0, u16::MAX, TargetId::View(Spot::Row(at))),
            (2, 6, TargetId::View(Spot::Cell(at, 0))),
            (6, u16::MAX, TargetId::View(Spot::Cell(at, 1))),
            (u16::MAX, u16::MAX, TargetId::View(Spot::Cell(at, 2))),
        ]
    );
    for row in &rows {
        for (start, end, _) in &row.targets {
            assert!(start <= end);
        }
    }
    // The whole frame renders too, within its 160 columns.
    let area = Rect::new(0, 0, 160, 48);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    for line in crate::view::text(&buf).lines() {
        assert!(crate::format::width(line) <= 160, "{line:.80}...");
    }
}

/// The non-blank body lines hold `needles` in order; every other
/// assertion reads the same text.
fn body_lines(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_short_overlay_keeps_the_focused_model_row() {
    // `docs/tui.md`, "The model picker" specifies the filter/count/provider/model order
    // and requires the model with its provider heading to outlast the footer.
    // A Choose open and the checklist open, each with the first model
    // focused over `catalogue()`. At 80x11 the wrapped footer leaves
    // two list rows: the provider heading and model. The docs do not
    // promise the additional thinking detail row.
    for (choose, count) in [(true, "4 models"), (false, "0 of 4 marked")] {
        let viewports = if choose {
            [
                (10u16, true, Some(true)),
                (11, true, Some(false)),
                (9, true, Some(true)),
            ]
        } else {
            [
                (10u16, true, None),
                (11, true, Some(false)),
                (9, true, Some(true)),
            ]
        };
        for (height, heading, thinking) in viewports {
            let mut app = attached(80, height);
            app.on_models(Ok(catalogue()));
            if choose {
                open(&mut app);
            } else {
                assert_eq!(app.scoped_models_command(), Effect::None);
            }
            let view = app.model_picker_view().expect("open");
            let area = Rect::new(0, 0, 80, height);
            let mut buf = Buffer::empty(area);
            super::draw(&view, area, &mut buf, &mut Vec::new());
            let text = crate::view::text(&buf);
            let lines = body_lines(&text);
            let mut at = 0;
            for needle in ["Type to search", count, "m1"] {
                let pos = lines
                    .iter()
                    .skip(at)
                    .position(|line| line.contains(needle))
                    .unwrap_or_else(|| panic!("{needle:?} missing in order: {text}"));
                at += pos + 1;
            }
            assert_eq!(
                lines.iter().any(|line| line.contains("acme")),
                heading,
                "{text}"
            );
            if let Some(thinking) = thinking {
                assert_eq!(
                    lines.iter().any(|line| line.contains("thinking")),
                    thinking,
                    "height={height}, choose={choose}: {text}"
                );
            }
            if height == 9 {
                assert!(!text.contains("Enter choose"), "footer remains: {text}");
            }
            // The focused row sits on the bar.
            let (y, _) = find_row(&text, "m1");
            assert!(
                (0..area.width).any(|x| buf[(x, y)].bg == Role::Accent.color()),
                "no bar on {text}"
            );
        }
    }
}

#[test]
fn a_zero_fit_open_keeps_the_session_model_with_its_heading_before_the_footer() {
    // `docs/tui.md`, "The model picker": the session model and provider heading stay
    // visible on open, with the footer yielding first.
    let mut app = attached(80, 8);
    current_model(&mut app, "acme/m1");
    app.on_models(Ok(catalogue()));
    open(&mut app);
    let view = app.model_picker_view().expect("open");
    assert_eq!(model_fit(&view, 160, 8), 0);

    let text = picker_screen(&view, 80, 8);
    let (model_y, model) = find_row(&text, "m1");
    assert!(model.contains("● current"), "{model}");
    assert!(
        text.lines()
            .nth(usize::from(model_y).saturating_sub(1))
            .is_some_and(|line| line.contains("acme")),
        "the provider heading must precede the current model: {text}"
    );
    assert!(!text.contains("Enter choose"), "footer remains: {text}");
}

#[test]
fn a_wheel_on_the_short_picker_keeps_the_next_model_with_its_heading() {
    // `docs/tui.md`, "The model picker": after scrolling, focus stays on a model with
    // its provider heading in the compact window.
    let mut app = attached(120, 14);
    current_model(&mut app, "acme/m1");
    app.on_models(Ok(catalogue()));
    open(&mut app);
    let first = app.model_picker_view().expect("open");
    assert!(first.focused.is_some(), "the current model has focus");
    let _ = screen(&app, 120, 14);
    let slab = app
        .frames()
        .slab_of(crate::app::Surface::Picker)
        .expect("the picker notes a slab");

    app.on_wheel(&Mouse {
        kind: MouseKind::WheelDown,
        col: slab.x + 1,
        row: slab.y + 1,
    });

    let view = app.model_picker_view().expect("still open");
    // `docs/tui.md`, "Swapped views": "The mouse wheel over a view moves its visible rows 3
    // a step and never the conversation under it."
    assert_eq!(
        view.top,
        3,
        "wheel did not shift the window; conversation rows={}, slab={slab:?}",
        app.conversation_area_height()
    );
    let next = view.sections[0]
        .models
        .iter()
        .find(|model| model.id == "m2")
        .expect("the next model");
    assert_eq!(view.focused, Some(next.at));
    let text = screen(&app, 120, 14);
    let (model_y, model) = find_row(&text, "m2");
    assert!(model.contains("› m2"), "{text}");
    assert!(
        text.lines()
            .nth(usize::from(model_y).saturating_sub(1))
            .is_some_and(|line| line.contains("acme")),
        "the provider heading must precede the focused model: {text}"
    );
    assert!(!text.contains("m1 ● current"), "{text}");
}

#[test]
fn a_zero_fit_down_keeps_the_focused_model_with_its_heading_before_the_footer() {
    // `docs/tui.md`, "The model picker": the focused model and provider heading stay
    // visible after Down, with the footer yielding first.
    let mut app = attached(80, 8);
    current_model(&mut app, "acme/m1");
    app.on_models(Ok(catalogue()));
    open(&mut app);
    assert_eq!(
        app.on_key(Key::Down, fakes::clock::FakeClock::new().now()),
        Effect::None
    );

    let view = app.model_picker_view().expect("open");
    let text = picker_screen(&view, 80, 8);
    let (model_y, model) = find_row(&text, "m2");
    assert!(
        model.contains("› m2"),
        "the focused row is not shown: {model}"
    );
    assert!(
        text.lines()
            .nth(usize::from(model_y).saturating_sub(1))
            .is_some_and(|line| line.contains("acme")),
        "the provider heading must precede the focused model: {text}"
    );
    assert!(!text.contains("Enter choose"), "footer remains: {text}");
}

#[test]
fn a_one_footerless_row_yields_controls_for_the_provider_heading() {
    // `docs/tui.md`, "The model picker": when the ordinary list and footer cannot hold
    // the heading and session model, both stay visible in the compact view.
    let mut app = attached(80, 7);
    current_model(&mut app, "acme/m1");
    app.on_models(Ok(catalogue()));
    open(&mut app);
    let view = app.model_picker_view().expect("open");
    assert_eq!(footerless_fit(&view, 7), 1);

    let text = picker_screen(&view, 80, 7);
    let (model_y, model) = find_row(&text, "m1");
    assert!(model.contains("● current"), "{model}");
    assert!(
        text.lines()
            .nth(usize::from(model_y).saturating_sub(1))
            .is_some_and(|line| line.contains("acme")),
        "the provider heading must precede the current model: {text}"
    );
    assert!(!text.contains("Type to search"), "controls remain: {text}");
    assert!(!text.contains("Enter choose"), "footer remains: {text}");
}

#[test]
fn compact_model_item_uses_the_scrolled_first_model_only_after_top_is_positive() {
    let mut view = choosing_current("zeta/z1");
    view.focused = None;
    let m1 = view.sections[0].models[0].at;
    let m2 = view.sections[0].models[1].at;
    let z1 = view.sections[1].models[0].at;

    // The boundary is zero: top 0 uses the session model, while positive
    // tops use the first model row at or after the stored display-row top.
    // Top 2 starts on m1's detail row, so m2 is the first selectable row.
    for (top, expected, case) in [
        (0, z1, "unscrolled falls back to the session model"),
        (1, m1, "the first scrolled row selects m1"),
        (2, m2, "a detail-row top advances to m2"),
    ] {
        view.top = top;
        let shown = items(&view);
        let display = display_rows(&view, false);
        let selected = compact_model_item(&view, &shown, &display)
            .and_then(|at| shown.get(at))
            .map(|item| item.at());
        assert_eq!(selected, Some(expected), "{case}");
    }
}

#[test]
fn short_model_fit_boundaries_keep_footer_and_window_terms_distinct() {
    let mut view = choosing_current("zeta/z1");
    view.focused = None;
    let display = display_rows(&view, false);
    let z1 = view.sections[1].models[0].at;
    let model = display
        .rows
        .iter()
        .position(|row| row.focus == Some(z1))
        .expect("z1 display row");
    let heading = (0..model)
        .rev()
        .find(|at| {
            display.rows[*at]
                .row
                .spans
                .first()
                .is_some_and(|span| display.rows[*at].focus.is_none() && span.content == "zeta")
        })
        .expect("zeta heading row");

    // Each table row checks the complete predicate state as well as its
    // result. The heading-only row detects either earlier `||` becoming
    // `&&`; the exclusive-end row detects the final `||` becoming `&&`.
    // Layout prevents isolating two terms: with fit < 2, either the model
    // is outside the window or its heading is; and model < top implies
    // heading < top because the heading is found in 0..model. The model
    // comparison's <= and == mutants therefore have no observable effect.
    let cases = [
        (
            "fit exactly two, nothing else needs compacting",
            11u16,
            heading,
            [false, false, false, false],
            None,
        ),
        (
            "only the heading is above the window",
            11,
            model,
            [false, true, false, false],
            Some(5),
        ),
        (
            "the model meets the exclusive end",
            11,
            heading - 1,
            [false, false, false, true],
            Some(5),
        ),
        (
            "heading and model both precede a clamped top",
            11,
            display.rows.len(),
            [false, true, true, false],
            Some(5),
        ),
        (
            "one ordinary row still fits",
            10,
            heading,
            [true, false, false, true],
            Some(4),
        ),
        (
            "footerless fit is exactly two",
            8,
            heading,
            [true, false, false, true],
            Some(2),
        ),
    ];

    for (label, height, stored_top, expected_terms, expected_fit) in cases {
        view.top = stored_top;
        let fit = model_fit(&view, 160, height);
        let selected = compact_model_item(&view, &items(&view), &display_rows(&view, false))
            .expect("a compact model");
        let shown = items(&view);
        let Item::Model(flat) = &shown[selected] else {
            panic!("the compact item is a model");
        };
        let rows = display_rows(&view, false);
        let model_row = rows
            .rows
            .iter()
            .position(|row| row.focus == Some(flat.row.at))
            .expect("compact model row");
        let heading_row = (0..model_row)
            .rev()
            .find(|at| {
                rows.rows[*at].focus.is_none()
                    && rows.rows[*at]
                        .row
                        .spans
                        .first()
                        .is_some_and(|span| span.content == flat.provider)
            })
            .expect("provider heading");
        let top = keep_focus_visible_top(&view, 160, height);
        let visible = fit.max(usize::from(view.focused.is_some()));
        let end = top.saturating_add(visible);
        let terms = [
            fit < 2,
            heading_row < top,
            model_row < top,
            model_row >= end,
        ];
        assert_eq!(terms, expected_terms, "{label}: predicate terms");
        assert_eq!(short_model_fit(&view, 160, height), expected_fit, "{label}");
    }
}

#[test]
fn a_count_only_list_keeps_a_one_row_footer_with_one_body_row() {
    // `docs/tui.md`, "Swapped views": a swapped view's Esc footer stays clickable.
    let mut catalogue = left_out_catalogue();
    catalogue.models.clear();
    let mut app = attached(80, 9);
    app.on_models(Ok(catalogue));
    open(&mut app);
    let mut view = app.model_picker_view().expect("open");
    view.footer = vec![("Esc", "close")];

    assert!(
        view.sections
            .iter()
            .all(|section| section.models.is_empty())
    );
    assert!(
        view.sections
            .iter()
            .any(|section| !section.left_out.is_empty())
    );
    assert!(model_fit(&view, 80, 9) < 2);
    assert_eq!(super::picker_footer_rows(&view, 80), 1);
    assert_eq!(short_model_fit(&view, 80, 9), None);

    let text = picker_screen(&view, 80, 9);
    assert!(
        text.contains("Esc close"),
        "the footer remains visible: {text}"
    );
}

#[test]
fn a_count_keeps_the_wrapped_footer_when_two_body_rows_fit() {
    let mut catalogue = left_out_catalogue();
    catalogue.models.clear();
    let mut app = attached(80, 12);
    app.on_models(Ok(catalogue));
    open(&mut app);
    let view = app.model_picker_view().expect("open");
    let footer = crate::view::overlay::legend(&view.footer);

    // Two list rows keep the provider heading and count while the footer wraps.
    assert_eq!(model_fit(&view, 80, 12), 2);
    assert!(crate::view::overlay::footer::height(&footer, 80) > 1);
    assert_eq!(short_model_fit(&view, 80, 12), None);

    let text = picker_screen(&view, 80, 12);
    for entry in [
        "↑↓ move",
        "←→ levels",
        "Enter choose",
        "Ctrl+S session",
        "Ctrl+R refresh",
        "Esc close",
    ] {
        assert!(text.contains(entry), "missing {entry:?}: {text}");
    }
}

#[test]
fn a_non_heading_row_cannot_stand_in_for_the_provider_heading() {
    let mut view = choosing_current("acme/m2");
    view.focused = None;
    view.top = 2; // m1's detail row; m2 is the first model at or after it.

    // `docs/tui.md`, "The model picker": the compact view keeps the selected model
    // with its actual provider heading, not a preceding detail row.
    assert_eq!(model_fit(&view, 160, 14), 5);
    assert_eq!(short_model_fit(&view, 160, 14), Some(8));
}

#[test]
fn compact_model_rows_keep_the_whole_row_for_both_focus_states() {
    let mut view = choosing_current("acme/m1");
    let m1 = view.sections[0].models[0].at;

    for (focused, expected_bar) in [(None, false), (Some(m1), true)] {
        view.focused = focused;
        let rows = compact_model_rows(&view, false, 1).expect("one compact row");
        let expected = model_first_row(&view.sections[0].models[0], expected_bar, false);

        assert_eq!(rows.len(), 1);
        assert_picker_row_eq(&rows[0], &expected);
    }
}

#[test]
fn the_wheel_uses_the_short_window_only_below_two_rows() {
    // The wheel shares the displayed-row movement contract (`docs/tui.md`, "Swapped views").
    let mut view = choosing_current("acme/m2");
    let m2 = view.sections[0].models[1].at;
    let display = display_rows(&view, false);
    let m2_row = display
        .rows
        .iter()
        .position(|row| row.focus == Some(m2))
        .expect("m2 display row");
    view.focused = Some(m2);
    view.top = 1;
    assert_eq!(
        model_fit(&view, 160, 11),
        2,
        "height 11 is the exact boundary"
    );
    assert_eq!(keep_focus_visible_top(&view, 160, 11), 2);

    let (top, nearest) = picker_wheel_window(&view, false, 160, 11);
    assert_eq!(top, 5, "a two-row fit advances from the focus-visible top");
    assert_eq!(
        nearest, None,
        "the new two-row window has no selectable row"
    );
    assert_eq!(
        m2_row, 3,
        "the stored focus starts just above the new window"
    );
}

#[test]
fn the_window_extends_upward_to_exactly_the_rows_that_fit() {
    let mut app = choosing(160, 48);
    let now = fakes::clock::FakeClock::new().now();
    for _ in 0..2 {
        assert_eq!(app.on_key(Key::Down, now), Effect::None);
    }
    let view = app.model_picker_view().expect("open");
    // `m2` continues its provider with no heading and `z1` opens one:
    // 2 + 2 + 2 is six rows, exactly what fits, so `m2` stays in.
    assert_eq!(window(&view, 6), (1, 3));
    // One row fewer drops `m2`.
    assert_eq!(window(&view, 5), (2, 4));
}

/// A drag over a chosen chip copies the level without its brackets: a
/// span that is nothing but `[text]` is a chosen chip, and any other
/// brackets stay as drawn (`docs/tui.md`, "Selection and copy").
#[test]
fn a_drag_over_a_chosen_chip_copies_the_level_without_brackets() {
    use crate::keys::{Button, Mouse, MouseKind};
    let mut app = choosing(80, 24);
    let area = Rect::new(0, 0, 80, 24);
    let text = crate::view::text(&buffer(&app, 80, 24));
    let (y, line) = find_row(&text, "[high]");
    let x = cell_x(&line, "[high]");
    let mut pointer = crate::mouse::Pointer::default();
    let now = fakes::clock::FakeClock::new().now();
    let mut report = |kind: MouseKind, col: u16, row: u16| {
        let mut buf = Buffer::empty(area);
        let targets = crate::view::render(&app, area, &mut buf, None);
        app.on_mouse(&Mouse { kind, col, row }, &targets, &mut pointer, true, now)
    };
    let _ = report(MouseKind::Press(Button::Left), x, y);
    let _ = report(MouseKind::Drag(Button::Left), x + 5, y);
    assert_eq!(
        report(MouseKind::Release, x + 5, y),
        crate::app::Effect::Copy("high".to_owned())
    );
}

/// The fixture catalogue with left-out groups: `acme` counts two
/// models under its credential label, `opencode` counts one behind a
/// login and lists nothing.
fn left_out_catalogue() -> Catalogue {
    let mut catalogue = catalogue();
    catalogue.left_out = vec![
        LeftOutGroup {
            provider: "acme".to_owned(),
            extension: "acme-ext".to_owned(),
            file: "config/acme-ext.json".to_owned(),
            setting: "api_key".to_owned(),
            login: false,
            models: vec![
                LeftOutModel {
                    id: "m9".to_owned(),
                    name: Some("Acme Nine".to_owned()),
                },
                LeftOutModel {
                    id: "m10".to_owned(),
                    name: None,
                },
            ],
        },
        LeftOutGroup {
            provider: "opencode".to_owned(),
            extension: "github.com/aakshintala/fiber/providers/opencode".to_owned(),
            file: "config/opencode.json".to_owned(),
            setting: "workspace".to_owned(),
            login: true,
            models: vec![LeftOutModel {
                id: "o1".to_owned(),
                name: None,
            }],
        },
    ];
    catalogue
}

/// A choosing app with the left-out catalogue read and the picker open.
fn choosing_left_out(width: u16, height: u16) -> App {
    let mut app = attached(width, height);
    app.on_models(Ok(left_out_catalogue()));
    open(&mut app);
    app
}

#[test]
fn count_rows_draw_dim_with_a_four_column_indent_and_no_targets() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let app = choosing_left_out(160, 48);
    let view = app.model_picker_view().expect("open");
    let body = body(&view, 160, 48);
    let rows: Vec<_> = body
        .iter()
        .filter(|row| {
            row.spans
                .iter()
                .any(|span| span.content.contains("api_key") || span.content.contains("workspace"))
        })
        .collect();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert!(row.targets.is_empty());
        assert!(!row.barred);
        assert_eq!(row.spans.len(), 2);
        assert_eq!(row.spans[0].content.as_ref(), "    ");
        assert_eq!(row.spans[0].style, Style::new());
        for span in &row.spans[1..] {
            assert_eq!(span.style, Style::new().add_modifier(Modifier::DIM));
        }
    }
}

#[test]
fn count_rows_name_the_supplied_files() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let app = choosing_left_out(160, 48);
    let text = screen(&app, 160, 48);
    let (_, api) = find_row(&text, "api_key");
    assert!(
        api.contains("2 models need api_key: set it in `config/acme-ext.json`"),
        "{api}"
    );
    let (_, workspace) = find_row(&text, "needs workspace");
    assert!(
        workspace.contains("1 model needs workspace: run `fiber login opencode`"),
        "{workspace}"
    );
    // The row never derives a path from the full extension name.
    assert!(!text.contains("github.com"), "{text}");
}

#[test]
fn count_rows_scroll_with_their_sections_window() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let app = choosing_left_out(160, 48);
    let view = app.model_picker_view().expect("open");
    // Items in draw order: the `acme` count, its two models, the
    // `opencode` count, then the two `zeta` models. The focus sits on
    // `acme/m1`.
    assert_eq!(view.focused, Some(4));
    assert_eq!(window(&view, 2), (1, 2));
    assert_eq!(window(&view, 4), (0, 2));
    assert_eq!(window(&view, 6), (0, 3));
    // Headings, counts, model rows and blanks sum exactly: 6 + 1 + 5
    // + 1 + 2, past the filter and the buttons.
    assert_eq!(body(&view, 160, 48).len(), 2 + 15);
}

/// Wheel offsets count headings and blank rows as displayed rows.
#[test]
fn wheel_offsets_count_headings_and_blank_rows_as_displayed_rows() {
    let mut app = choosing_left_out(160, 18);
    let view = app.model_picker_view().expect("open");
    let height = u16::try_from(app.conversation_area_height())
        .unwrap_or(u16::MAX)
        .saturating_sub(1);
    let display = display_rows(&view, false);
    assert!(
        display.rows[1]
            .row
            .spans
            .iter()
            .any(|span| span.content.contains("api_key"))
    );
    // The wheel advances three displayed rows per step;
    // headings, counts and models all count as displayed rows here.
    let (top, _) = picker_wheel_window(&view, false, 160, height);
    assert_eq!(
        top,
        3, // (`docs/tui.md`, "The model picker")
        "heading, count and model rows each consume an offset"
    );
    app.model_picker_wheel(false);
    assert_eq!(app.model_picker_view().unwrap().top, top);
}

#[test]
fn a_wheel_with_no_focus_keeps_focus_absent() {
    let mut app = attached(80, 18);
    app.on_models(Ok(Catalogue::default()));
    open(&mut app);
    assert_eq!(app.model_picker_view().unwrap().focused, None);
    app.model_picker_wheel(false);
    let view = app.model_picker_view().expect("picker stays open");
    assert_eq!(view.focused, None);
    assert_eq!(view.top, 0);
}

#[test]
fn an_all_left_out_section_stays_visible_in_a_short_viewport() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let catalogue = Catalogue {
        left_out: vec![LeftOutGroup {
            provider: "opencode".to_owned(),
            extension: "github.com/aakshintala/fiber/providers/opencode".to_owned(),
            file: "config/opencode.json".to_owned(),
            setting: "workspace".to_owned(),
            login: true,
            models: vec![LeftOutModel {
                id: "o1".to_owned(),
                name: None,
            }],
        }],
        ..Catalogue::default()
    };
    let mut app = attached(80, 10);
    app.on_models(Ok(catalogue.clone()));
    open(&mut app);
    // The opening read answered: the status below is the catalogue's
    // own, not the loading line.
    assert_eq!(app.take_reads(), Some(crate::catalogue::Refresh::Stale));
    app.on_models(Ok(catalogue));
    let view = app.model_picker_view().expect("open");
    assert_eq!(window(&view, 2), (0, 1));
    // The windowed body keeps the heading and its count row: the
    // section is not dropped from the viewport accounting.
    let lines: Vec<String> = body(&view, 80, 10)
        .iter()
        .map(|row| row.spans.iter().map(|span| span.content.as_ref()).collect())
        .collect();
    assert!(
        lines.iter().any(|line| line.contains("opencode")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("1 model needs workspace: run `fiber login opencode`")),
        "{lines:?}"
    );
    // End to end, the count row renders under its heading. The layout is
    // the app's own size, so the full screen is set on it first.
    app.set_size(80, 24);
    app.settle();
    let text = screen(&app, 80, 24);
    assert!(text.contains("opencode"), "{text}");
    assert!(
        text.contains("1 model needs workspace: run `fiber login opencode`"),
        "{text}"
    );
}

#[test]
fn paging_moves_across_count_rows_and_sections() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let mut app = choosing_left_out(160, 10);
    // Six windowed items, two of them count rows: four focusable stops
    // make the page step four, not six.
    let view = app.model_picker_view().expect("open");
    assert_eq!(page_step(&view, 160, 48), 4);
    // A short screen fits one model: a page moves one.
    assert_eq!(page_step(&view, 160, 10), 1);
    // The opening read answered, so the loading line takes no row.
    let catalogue = left_out_catalogue();
    assert_eq!(app.take_reads(), Some(crate::catalogue::Refresh::Stale));
    app.on_models(Ok(catalogue));
    // Two steps down lands on `zeta/z1`: the `acme` count row scrolled
    // out with its section.
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    assert_eq!(app.on_key(Key::Down, now), Effect::None);
    let view = app.model_picker_view().expect("open");
    assert_eq!(window(&view, 2), (4, 5));
    // The windowed body keeps `zeta/z1` and drops the `acme` count row
    // with its section.
    let lines: Vec<String> = body(&view, 160, 12)
        .iter()
        .map(|row| row.spans.iter().map(|span| span.content.as_ref()).collect())
        .collect();
    assert!(
        lines.iter().all(|line| !line.contains("api_key")),
        "{lines:?}"
    );
    assert!(lines.iter().any(|line| line.contains("z1")), "{lines:?}");
}

#[test]
fn page_keys_jump_over_count_rows() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let mut app = choosing_left_out(160, 48);
    let catalogue = left_out_catalogue();
    assert_eq!(app.take_reads(), Some(crate::catalogue::Refresh::Stale));
    app.on_models(Ok(catalogue));
    // Four focusable stops under two count rows: a full page holds
    // four, so PageDown moves by three stops and PageUp moves back.
    let view = app.model_picker_view().expect("open");
    assert_eq!(page_step(&view, 160, 48), 4);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::PageDown, now), Effect::None);
    let view = app.model_picker_view().expect("open");
    let z2 = view
        .sections
        .iter()
        .flat_map(|section| section.models.iter())
        .find(|model| model.id == "z2")
        .expect("z2 is shown")
        .at;
    assert_eq!(view.focused, Some(z2));
    assert_eq!(app.on_key(Key::PageUp, now), Effect::None);
    let view = app.model_picker_view().expect("open");
    let m1 = view
        .sections
        .iter()
        .flat_map(|section| section.models.iter())
        .find(|model| model.id == "m1")
        .expect("m1 is shown")
        .at;
    assert_eq!(view.focused, Some(m1));
}

#[test]
fn a_first_count_row_needs_two_body_rows() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let catalogue = Catalogue {
        left_out: vec![LeftOutGroup {
            provider: "opencode".to_owned(),
            extension: "github.com/aakshintala/fiber/providers/opencode".to_owned(),
            file: "config/opencode.json".to_owned(),
            setting: "workspace".to_owned(),
            login: true,
            models: vec![LeftOutModel {
                id: "o1".to_owned(),
                name: None,
            }],
        }],
        ..Catalogue::default()
    };
    let mut app = attached(80, 10);
    app.on_models(Ok(catalogue.clone()));
    open(&mut app);
    assert_eq!(app.take_reads(), Some(crate::catalogue::Refresh::Stale));
    app.on_models(Ok(catalogue));
    let view = app.model_picker_view().expect("open");
    // Two body rows keep the heading and its count.
    let kept: Vec<String> = body(&view, 160, 10)
        .iter()
        .map(|row| row.spans.iter().map(|span| span.content.as_ref()).collect())
        .collect();
    assert!(
        kept.iter().any(|line| line.contains("opencode")),
        "{kept:?}"
    );
    assert!(
        kept.iter()
            .any(|line| line.contains("1 model needs workspace: run `fiber login opencode`")),
        "{kept:?}"
    );
    // The wrapped footer yields when needed, but the count still stays with its provider heading.
    let compact: Vec<String> = body(&view, 160, 9)
        .iter()
        .map(|row| row.spans.iter().map(|span| span.content.as_ref()).collect())
        .collect();
    assert!(
        compact.iter().any(|line| line.contains("opencode")),
        "{compact:?}"
    );
    assert!(
        compact
            .iter()
            .any(|line| line.contains("1 model needs workspace: run `fiber login opencode`")),
        "{compact:?}"
    );
}

#[test]
fn a_first_party_file_row_names_its_config_file() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let catalogue = Catalogue {
        models: Vec::new(),
        installable: Vec::new(),
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: vec![LeftOutGroup {
            provider: "opencode".to_owned(),
            extension: "github.com/aakshintala/fiber/providers/opencode".to_owned(),
            file: "config/opencode.json".to_owned(),
            setting: "api_key".to_owned(),
            login: false,
            models: vec![LeftOutModel {
                id: "o1".to_owned(),
                name: None,
            }],
        }],
        ..Default::default()
    };
    let mut app = attached(160, 48);
    app.on_models(Ok(catalogue));
    open(&mut app);
    let text = screen(&app, 160, 48);
    assert!(
        text.contains("1 model needs api_key: set it in `config/opencode.json`"),
        "{text}"
    );
    assert!(!text.contains("github.com"), "{text}");
}

#[test]
fn a_filtered_count_row_renders_through_the_screen() {
    // The filtered count shows only the matched count (`docs/tui.md`, "The model picker"),
    // one count row per group after its heading, before its models
    // (`docs/tui.md`, "The model picker").
    let mut app = choosing_left_out(160, 48);
    let now = fakes::clock::FakeClock::new().now();
    for ch in ['m', '9'] {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    let view = app.model_picker_view().expect("open");
    assert_eq!(view.sections.len(), 1);
    assert_eq!(view.sections[0].provider, "acme");
    let text = screen(&app, 160, 48);
    assert!(
        text.contains("1 model needs api_key: set it in `config/acme-ext.json`"),
        "{text}"
    );
    assert!(!text.contains("2 models need api_key"), "{text}");
    assert!(!text.contains("needs workspace"), "{text}");
}

#[test]
fn a_query_matching_no_count_row_renders_no_match_through_the_screen() {
    // No row shows when none matches (`docs/tui.md`, "The model picker"); a query
    // matching no model, no count row and no not-installed row shows one
    // "No models match" line and no provider sections
    // (`docs/tui.md`, "The model picker"), with the count row placed after its heading
    // (`docs/tui.md`, "The model picker").
    let catalogue = Catalogue {
        left_out: vec![LeftOutGroup {
            provider: "opencode".to_owned(),
            extension: "github.com/aakshintala/fiber/providers/opencode".to_owned(),
            file: "config/opencode.json".to_owned(),
            setting: "workspace".to_owned(),
            login: true,
            models: vec![LeftOutModel {
                id: "o1".to_owned(),
                name: None,
            }],
        }],
        ..Catalogue::default()
    };
    let mut app = attached(160, 48);
    app.on_models(Ok(catalogue.clone()));
    open(&mut app);
    assert_eq!(app.take_reads(), Some(crate::catalogue::Refresh::Stale));
    app.on_models(Ok(catalogue));
    let now = fakes::clock::FakeClock::new().now();
    for ch in ['z', 'z', 'z'] {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    let view = app.model_picker_view().expect("open");
    assert!(view.no_match);
    assert!(view.sections.is_empty());
    let text = screen(&app, 160, 48);
    assert!(text.contains("No models match"), "{text}");
    assert!(!text.contains("needs workspace"), "{text}");
    assert!(!text.contains("opencode"), "{text}");
}

/// A chip is `[text]` with a non-empty spaceless middle: `[]`, open
/// brackets, spaced middles and bare text all copy as drawn
/// (`docs/tui.md`, "Selection and copy").
#[test]
fn chips_need_a_spaceless_middle() {
    assert!(super::is_chip("[high]"));
    assert!(!super::is_chip("[]"));
    assert!(!super::is_chip("[a b]"));
    assert!(!super::is_chip("high"));
    assert!(!super::is_chip("["));
    assert!(!super::is_chip("]"));
}

/// A headed model never trims with its heading, while a headed count does
/// (`docs/tui.md`, "The model picker").
#[test]
fn trim_count_only_for_headed_counts() {
    let app = choosing(160, 48);
    let view = app.model_picker_view().expect("open");
    let display = display_rows(&view, false);
    let mut headings = 0;
    for row in &display.rows {
        let is_heading = row.focus.is_none()
            && row.row.spans.first().is_some_and(|span| {
                span.content.as_ref() == "acme" || span.content.as_ref() == "zeta"
            });
        if is_heading {
            headings += 1;
            assert!(
                !row.trim_count,
                "a headed model never trims with its heading"
            );
        }
    }
    assert!(headings > 0, "the catalogue has provider headings");
    let app = choosing_left_out(160, 48);
    let view = app.model_picker_view().expect("open");
    let display = display_rows(&view, false);
    assert!(
        display.rows.iter().any(|row| row.trim_count),
        "a headed count trims"
    );
}

/// A list under two rows with no model draws a count and its heading
/// together or not at all (`docs/tui.md`, "The model picker").
#[test]
fn a_short_count_only_list_keeps_controls_and_drops_its_footer() {
    // One count row per group after its heading, before its models (`docs/tui.md`, "The model picker").
    let catalogue = Catalogue {
        left_out: vec![LeftOutGroup {
            provider: "opencode".to_owned(),
            extension: "github.com/aakshintala/fiber/providers/opencode".to_owned(),
            file: "config/opencode.json".to_owned(),
            setting: "workspace".to_owned(),
            login: true,
            models: vec![LeftOutModel {
                id: "o1".to_owned(),
                name: None,
            }],
        }],
        ..Catalogue::default()
    };
    let mut app = attached(80, 16);
    app.on_models(Ok(catalogue.clone()));
    open(&mut app);
    assert_eq!(app.take_reads(), Some(crate::catalogue::Refresh::Stale));
    app.on_models(Ok(catalogue.clone()));
    // The picker draws below the swapped-view header: the conversation
    // area less one row, 10 rows kept and 9 rows cut.
    assert_eq!(
        app.conversation_area_height().saturating_sub(1),
        10,
        "the keep screen leaves ten picker rows"
    );
    let view = app.model_picker_view().expect("open");
    // The two-row footer leaves one ordinary body row, so the count-only fallback yields it.
    assert_eq!(model_fit(&view, 80, 10), 1);
    assert!(short_model_fit(&view, 80, 10).is_some());
    assert_count_and_controls_without_footer(&screen(&app, 80, 16));
    insta::assert_snapshot!("trim-keep", screen(&app, 80, 16));
    app.set_size(80, 15);
    assert_eq!(
        app.conversation_area_height().saturating_sub(1),
        9,
        "the cut screen leaves nine picker rows"
    );
    assert_count_and_controls_without_footer(&screen(&app, 80, 15));
    insta::assert_snapshot!("trim-cut", screen(&app, 80, 15));
}

fn assert_count_and_controls_without_footer(text: &str) {
    for entry in [
        "Type to search",
        "0 models",
        "⟳ refresh all",
        "opencode",
        "1 model needs workspace: run `fiber login opencode`",
    ] {
        assert!(text.contains(entry), "missing {entry:?}: {text}");
    }
    assert!(!text.contains("↑↓ move"), "wrapped footer remains: {text}");
}

#[test]
fn focus_window_keeps_the_top_when_model_meets_the_exclusive_bottom() {
    // `docs/tui.md`, "The model picker": keep the focused model when its heading cannot fit.
    let mut view = choosing_current("acme/m2");
    let model_at = view.sections[0].models[1].at;
    view.focused = Some(model_at);
    view.footer = vec![("Esc", "close")];

    let width = 160;
    let height = 11;
    let fit = model_fit(&view, width, height);
    assert_eq!(fit, 3);
    let display = display_rows(&view, false);
    let model = display
        .rows
        .iter()
        .position(|row| row.focus == Some(model_at))
        .expect("the focused model row");
    let heading = (0..model)
        .rev()
        .find(|at| {
            display.rows[*at].focus.is_none()
                && display.rows[*at]
                    .row
                    .spans
                    .first()
                    .is_some_and(|span| span.content == "acme")
        })
        .expect("the provider heading");
    assert_eq!(model, heading + fit, "the model is at the exclusive end");

    let top = focus_window_top(&view, width, height);

    assert!(heading < top, "the heading precedes the candidate window");
    assert_eq!(top, model, "the window remains below the exclusive end");
}

#[test]
fn focus_window_keeps_the_heading_when_model_fits_below_it() {
    // `docs/tui.md`, "The model picker": keep the focused model when its heading still fits.
    let mut view = choosing_current("acme/m2");
    let model_at = view.sections[0].models[1].at;
    view.focused = Some(model_at);
    view.footer = vec![("Esc", "close")];

    let width = 160;
    let height = 12;
    let fit = model_fit(&view, width, height);
    assert_eq!(fit, 4);
    let display = display_rows(&view, false);
    let model = display
        .rows
        .iter()
        .position(|row| row.focus == Some(model_at))
        .expect("the focused model row");
    let heading = (0..model)
        .rev()
        .find(|at| {
            display.rows[*at].focus.is_none()
                && display.rows[*at]
                    .row
                    .spans
                    .first()
                    .is_some_and(|span| span.content == "acme")
        })
        .expect("the provider heading");
    let (start, _) = window(&view, fit);
    let candidate_top = display.item_starts[start];
    assert!(
        heading < candidate_top,
        "the heading precedes the candidate window"
    );
    assert!(
        model >= candidate_top,
        "the model remains in the candidate window"
    );
    assert!(
        model < candidate_top + fit,
        "the model is inside its exclusive end"
    );

    assert_eq!(focus_window_top(&view, width, height), heading);
}

/// A far focus resets to a nonzero window offset (`docs/tui.md`, "The model picker").
#[test]
fn focus_window_top_is_nonzero_for_a_far_focus() {
    let mut app = choosing(160, 10);
    let now = fakes::clock::FakeClock::new().now();
    app.on_key(Key::Up, now);
    let view = app.model_picker_view().expect("open");
    assert!(view.focused.is_some(), "a far focus is set");
    let top = focus_window_top(&view, 160, 10);
    assert_ne!(top, 0, "a far focus resets past the start");
}

/// An up wheel that lands the focus exactly on the new exclusive bottom
/// keeps it offscreen and clamps to the nearest visible row, never the
/// row at the edge (`docs/tui.md`, "The model picker").
#[test]
fn wheel_up_with_focus_on_the_new_exclusive_bottom_clamps_inside() {
    let mut app = attached(160, 12);
    let mut catalogue = catalogue();
    catalogue.models = (0..20)
        .map(|at| ModelEntry {
            recommended: false,
            reference: format!("acme/m{at}"),
            provider: "acme".to_owned(),
            id: format!("m{at}"),
            levels: vec!["low".to_owned()],
            default_level: Some("low".to_owned()),
            configured: None,
            is_new: false,
            roles: Vec::new(),
            name: None,
            price: None,
        })
        .collect();
    app.on_models(Ok(catalogue));
    open(&mut app);
    let height = 12u16;
    let view = app.model_picker_view().expect("open");
    let fit = model_fit(&view, 160, height);
    assert_eq!(fit, 3, "height 12 fits exactly three body rows");
    let display = display_rows(&view, false);
    let focusables: Vec<usize> = display
        .rows
        .iter()
        .enumerate()
        .filter_map(|(at, row)| row.focus.map(|_| at))
        .collect();
    // Focus a row with room above it, then park the window far below so
    // the focus sits above: one up step lands it exactly on the new end.
    let target = focusables[2];
    assert!(target >= 3, "the focused row has room above it");
    let mut view = app.model_picker_view().expect("open");
    view.focused = display.rows[target].focus;
    view.top = display.rows.len();
    let effective = keep_focus_visible_top(&view, 160, height);
    assert_eq!(effective, target, "an above focus pulls the window to it");
    let (top, focus) = picker_wheel_window(&view, true, 160, height);
    assert_eq!(top, target.saturating_sub(3), "one step up moves three"); // (`docs/tui.md`, "The model picker")
    let end = top.saturating_add(fit);
    let current = display
        .rows
        .iter()
        .position(|row| row.focus == view.focused);
    assert_eq!(current, Some(end), "the focus sits exactly on the new end");
    let nearest = focus.expect("an offscreen focus clamps to a visible row");
    assert_ne!(
        nearest,
        view.focused.expect("focused"),
        "the edge row stays outside"
    );
    let nearest_row = display
        .rows
        .iter()
        .position(|row| row.focus == Some(nearest))
        .expect("nearest is displayed");
    assert!(
        nearest_row >= top && nearest_row < end,
        "the clamp lands inside the new window"
    );
    // A focus strictly below the new end also clamps inside, never to the
    // row past the edge.
    let mut below = app.model_picker_view().expect("open");
    let last = *focusables.last().expect("a last focusable row");
    below.focused = display.rows[last].focus;
    below.top = 0;
    let _effective = keep_focus_visible_top(&below, 160, height);
    let (top, focus) = picker_wheel_window(&below, true, 160, height);
    let end = top.saturating_add(fit);
    let current = display
        .rows
        .iter()
        .position(|row| row.focus == below.focused);
    assert!(
        current.is_some_and(|row| row > end),
        "the focus sits strictly below the new end"
    );
    let nearest = focus.expect("a below focus clamps to a visible row");
    let nearest_row = display
        .rows
        .iter()
        .position(|row| row.focus == Some(nearest))
        .expect("nearest is displayed");
    assert!(
        nearest_row >= top && nearest_row < end,
        "the below clamp lands inside the new window"
    );
}

/// An up wheel that resets the window to the start while the focus sits
/// just past the new end clamps to the nearest visible row: row zero can
/// never stand in for the focus, since only an exact focus match counts
/// (`docs/tui.md`, "The model picker").
#[test]
fn wheel_up_resetting_to_zero_clamps_past_a_nonmatching_first_row() {
    let mut app = attached(160, 12);
    let mut catalogue = catalogue();
    catalogue.models = (0..20)
        .map(|at| ModelEntry {
            recommended: false,
            reference: format!("acme/m{at}"),
            provider: "acme".to_owned(),
            id: format!("m{at}"),
            levels: vec!["low".to_owned()],
            default_level: Some("low".to_owned()),
            configured: None,
            is_new: false,
            roles: Vec::new(),
            name: None,
            price: None,
        })
        .collect();
    app.on_models(Ok(catalogue));
    open(&mut app);
    let height = 12u16;
    let view = app.model_picker_view().expect("open");
    let fit = model_fit(&view, 160, height);
    assert_eq!(fit, 3, "height 12 fits exactly three body rows");
    let display = display_rows(&view, false);
    let focusables: Vec<usize> = display
        .rows
        .iter()
        .enumerate()
        .filter_map(|(at, row)| row.focus.map(|_| at))
        .collect();
    // Focus display row 5 with the stored window at 3: the focus-derived
    // start stays 3, so one up step resets the window to zero with the
    // focus just past its end. Rows 0 and 2 are blanks no model focuses.
    let target = focusables[2];
    assert_eq!(target, 5, "the third focusable row sits at display row 5");
    let mut view = app.model_picker_view().expect("open");
    view.focused = display.rows[target].focus;
    view.top = 3;
    let effective = keep_focus_visible_top(&view, 160, height);
    assert_eq!(effective, 3, "the stored window already shows the focus");
    let (top, focus) = picker_wheel_window(&view, true, 160, height);
    assert_eq!(top, 0, "one step up resets the window to zero"); // (`docs/tui.md`, "The model picker")
    let end = top.saturating_add(fit);
    // Row zero never matches the focus, so it must not count as found:
    // the clamp is the nearest visible focusable row, row 1.
    assert_eq!(
        focus, display.rows[1].focus,
        "the clamp passes row zero for the nearest visible row"
    );
    let nearest_row = display
        .rows
        .iter()
        .position(|row| row.focus == focus)
        .expect("nearest is displayed");
    assert!(
        nearest_row >= top && nearest_row < end,
        "the clamp lands inside the new window"
    );
}

/// A wheel step that exposes a focusable row moves focus to the nearest one
/// (`docs/tui.md`, "The model picker").
#[test]
fn a_wheel_step_moves_focus_to_the_nearest_row_in_the_expanded_window() {
    let mut app = choosing(160, 15);
    let now = fakes::clock::FakeClock::new().now();
    // The picker draws below the swapped-view header: the conversation
    // area less one row, nine picker rows with no ordinary body budget.
    assert_eq!(
        app.conversation_area_height().saturating_sub(1),
        9,
        "the screen leaves nine picker rows"
    );
    let view = app.model_picker_view().expect("open");
    assert_eq!(
        model_fit(&view, 160, 9),
        0,
        "the wrapped footer and fixed rows leave no ordinary body rows"
    );
    // Three Downs walk past acme's models onto zeta's last model: m2 is
    // the second model of the first provider, z1 the first row of the
    // next provider past the blank.
    for _ in 0..3 {
        assert_eq!(app.on_key(Key::Down, now), Effect::None);
    }
    let view = app.model_picker_view().expect("open");
    let display = display_rows(&view, false);
    assert_eq!(view.focused, Some(7), "three Downs focus zeta z2");
    assert_eq!(
        view.top, 9,
        "three Downs park the one-row window on zeta z2"
    );
    assert_eq!(
        display.rows[3].focus,
        Some(4),
        "m2 is the second model of the first provider"
    );
    assert_eq!(
        display.rows[7].focus,
        Some(6),
        "z1 is the first row of the next provider"
    );
    assert!(
        display.rows[5].row.spans.is_empty(),
        "a blank separates acme's last model from zeta"
    );
    assert!(
        display.rows[6]
            .row
            .spans
            .iter()
            .any(|span| span.content.as_ref() == "zeta"),
        "zeta heads the section past the blank"
    );
    // One step up from the one-row z2 window exposes zeta's heading and
    // z1 under the footerless four-row fallback; focus moves to z1, now
    // the nearest focusable row in view.
    assert_eq!(
        picker_wheel_window(&view, true, 160, 9),
        (5, Some(6)),
        "the expanded window includes z1 and moves focus to it"
    );
    assert_eq!(app.model_picker_wheel(true), Effect::None);
    let view = app.model_picker_view().expect("open");
    assert_eq!(view.top, 5, "one wheel-up step moves three rows");
    assert_eq!(
        view.focused,
        Some(6),
        "the window contains z1, so focus moves from z2 to z1"
    );
    // ... and one step up from z1 reaches m2 with its detail row, moving
    // the focus to the nearest focusable row in the new window.
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    let view = app.model_picker_view().expect("open");
    assert_eq!(view.focused, Some(4), "one Up focuses acme m2");
    assert_eq!(view.top, 3, "one Up parks the one-row window on m2");
    assert_eq!(
        picker_wheel_window(&view, true, 160, 9),
        (0, Some(3)),
        "the next up step moves three rows and focuses the nearest visible model"
    );
    assert_eq!(app.model_picker_wheel(true), Effect::None);
    let view = app.model_picker_view().expect("open");
    assert_eq!(view.top, 0, "the second wheel-up step moves three rows");
    assert_eq!(
        view.focused,
        Some(3),
        "the window contains m1, so focus moves to the nearest visible model"
    );
}

/// One model in a `layout_view` section: its id, whether it draws the
/// session-only third row, and the checklist mark (`Some` only there).
struct ModelSpec {
    id: &'static str,
    session_only: bool,
    mark: Option<bool>,
}

/// A plain choosing model with no third row and no checklist mark.
fn plain(id: &'static str) -> ModelSpec {
    ModelSpec {
        id,
        session_only: false,
        mark: None,
    }
}

/// A `layout_view` section: its provider, its models, and how many
/// count rows stand after its heading and before its models.
struct SectionSpec {
    provider: &'static str,
    models: Vec<ModelSpec>,
    counts: usize,
}

/// One section with plain models and `counts` count rows.
fn sec(provider: &'static str, ids: &[&'static str], counts: usize) -> SectionSpec {
    SectionSpec {
        provider,
        models: ids.iter().map(|id| plain(id)).collect(),
        counts,
    }
}

/// A picker view built from a spec, with layout indexes assigned in
/// item order from 2: each section's counts, then its models, then the
/// logged-out rows, then the installs. `installs` holds one flag per
/// install: whether it failed and so draws its error row.
fn layout_view(
    sections: Vec<SectionSpec>,
    logged_out: usize,
    installs: Vec<bool>,
    focused: Option<usize>,
) -> PickerView {
    let mut at = 2;
    let mut out = Vec::new();
    for section in &sections {
        let mut models = Vec::new();
        let mut left_out = Vec::new();
        for n in 0..section.counts {
            left_out.push(LeftOutRow {
                at,
                text: format!("{} count {n}", section.provider),
            });
            at += 1;
        }
        for model in &section.models {
            models.push(ModelRow {
                at,
                id: model.id.to_owned(),
                hits: vec![false; model.id.len()],
                roles: Vec::new(),
                current: false,
                scoped: false,
                is_new: false,
                price: None,
                cost: None,
                levels: Vec::new(),
                saved: None,
                chip: None,
                mark: model.mark,
                session_only: model.session_only,
            });
            at += 1;
        }
        out.push(Section {
            other: None,
            provider: section.provider.to_owned(),
            state: Fresh::Unknown,
            models,
            left_out,
        });
    }
    let mut logged = Vec::new();
    for n in 0..logged_out {
        let provider = format!("logged{n}");
        logged.push(LoggedOutRow {
            at,
            hits: vec![false; provider.len()],
            provider,
            hint: None,
        });
        at += 1;
    }
    let mut not_installed = Vec::new();
    for (n, failed) in installs.iter().enumerate() {
        let provider = format!("install{n}");
        not_installed.push(InstallRow {
            at,
            hits: vec![false; provider.len()],
            provider,
            progress: failed.then(|| Progress::Failed("boom".to_owned())),
        });
        at += 1;
    }
    PickerView {
        filter: String::new(),
        count: String::new(),
        toggle: None,
        buttons_at: 1,
        sections: out,
        no_match: false,
        status: Vec::new(),
        footer: Vec::new(),
        refresh: true,
        spinner: String::new(),
        focused,
        top: 0,
        logged_out: logged,
        installs: not_installed,
        outcomes: Vec::new(),
    }
}

/// Fixture A: sections `acme[m1, m2]` and `zeta[z1]`, logged-out rows
/// `L1` and `L2`, installs `I1` (failed) and `I2`. Items 0..=4 are the
/// models and logged-out rows, installs are 5 and 6, and the full
/// range walks 16 rows. Layout indexes run from 2 in item order, so
/// `m1` is 2, `m2` is 3, `z1` is 4, `L1` is 5, `L2` is 6, `I1` is 7
/// and `I2` is 8.
fn layout_fixture_a() -> PickerView {
    layout_view(
        vec![sec("acme", &["m1", "m2"], 0), sec("zeta", &["z1"], 0)],
        2,
        vec![true, false],
        Some(4),
    )
}

/// The prediction and the renderer agree by construction: the full
/// range walks exactly the rows the display emits, and every item and
/// install takes exactly one start offset.
#[test]
fn rows_for_the_full_range_matches_the_displayed_rows() {
    let session_only = ModelSpec {
        id: "m1",
        session_only: true,
        mark: None,
    };
    let scope_mode = ModelSpec {
        id: "m1",
        session_only: false,
        mark: Some(true),
    };
    let mixes: Vec<(&str, PickerView)> = vec![
        ("empty", layout_view(vec![], 0, vec![], None)),
        (
            "one model",
            layout_view(vec![sec("acme", &["m1"], 0)], 0, vec![], Some(2)),
        ),
        (
            "two models one section",
            layout_view(vec![sec("acme", &["m1", "m2"], 0)], 0, vec![], Some(2)),
        ),
        (
            "two sections",
            layout_view(
                vec![sec("acme", &["m1"], 0), sec("zeta", &["z1"], 0)],
                0,
                vec![],
                Some(2),
            ),
        ),
        (
            "section with count then model",
            layout_view(vec![sec("acme", &["m1"], 1)], 0, vec![], Some(3)),
        ),
        (
            "count only",
            layout_view(vec![sec("acme", &[], 1)], 0, vec![], None),
        ),
        (
            "models and one logged-out",
            layout_view(vec![sec("acme", &["m1", "m2"], 0)], 1, vec![], Some(2)),
        ),
        (
            "two logged-out only",
            layout_view(vec![], 2, vec![], Some(2)),
        ),
        (
            "models, logged-out and installs",
            layout_view(
                vec![sec("acme", &["m1", "m2"], 0), sec("zeta", &["z1"], 0)],
                2,
                vec![true, false],
                Some(4),
            ),
        ),
        (
            "two installs only",
            layout_view(vec![], 0, vec![false, false], Some(2)),
        ),
        (
            "logged-out and installs, no models",
            layout_view(vec![], 1, vec![false], Some(2)),
        ),
        (
            "scope-mode model",
            layout_view(
                vec![SectionSpec {
                    provider: "acme",
                    models: vec![scope_mode],
                    counts: 0,
                }],
                0,
                vec![],
                Some(2),
            ),
        ),
        (
            "session-only model",
            layout_view(
                vec![SectionSpec {
                    provider: "acme",
                    models: vec![session_only],
                    counts: 0,
                }],
                0,
                vec![],
                Some(2),
            ),
        ),
    ];
    for (label, view) in &mixes {
        let shown = items(view);
        let total = shown.len() + view.installs.len();
        let display = display_rows(view, false);
        assert_eq!(
            rows_for(view, &shown, 0, total),
            display.rows.len(),
            "{label}: the full range walks the displayed rows"
        );
        assert_eq!(
            display.item_starts.len(),
            total,
            "{label}: every item and install takes one start"
        );
    }
    for (label, view) in [
        (
            "choosing",
            choosing(160, 48).model_picker_view().expect("open"),
        ),
        (
            "choosing_left_out",
            choosing_left_out(160, 48)
                .model_picker_view()
                .expect("open"),
        ),
    ] {
        let shown = items(&view);
        let total = shown.len() + view.installs.len();
        let display = display_rows(&view, false);
        assert_eq!(
            rows_for(&view, &shown, 0, total),
            display.rows.len(),
            "{label}: the full range walks the displayed rows"
        );
        assert_eq!(
            display.item_starts.len(),
            total,
            "{label}: every item and install takes one start"
        );
    }
}

/// Every window rule priced by value on fixture A: a heading opens a
/// section with a blank only mid-window, the logged-out and install
/// groups open with a blank only when an in-window row precedes them,
/// and a window starting inside a section continues it with no heading.
#[test]
fn rows_for_counts_each_window_rule_by_value() {
    let view = layout_fixture_a();
    let shown = items(&view);
    let cases = [
        ((0, 0), 0, "empty at the start"),
        ((0, 1), 3, "heading at the window start takes no blank"),
        ((1, 2), 2, "a continued section takes its model rows only"),
        (
            (2, 3),
            3,
            "a new section at the window start takes no blank",
        ),
        (
            (1, 3),
            6,
            "a new section mid-window takes blank and heading",
        ),
        (
            (2, 4),
            5,
            "a group preceded by an in-window item takes a blank",
        ),
        (
            (3, 4),
            1,
            "the group start at the window start takes no blank",
        ),
        ((3, 5), 2, "two logged-out rows take two rows"),
        ((4, 5), 1, "a mid-group row takes no blank"),
        (
            (5, 6),
            2,
            "a failed install at the window start takes two rows",
        ),
        ((6, 7), 1, "an install without an error takes one row"),
        ((5, 7), 3, "two installs take three rows"),
        (
            (4, 6),
            4,
            "a logged-out row and a failed install take four rows",
        ),
        ((0, 7), 16, "the full range walks sixteen rows"),
        ((3, 3), 0, "an empty range walks no rows"),
        ((7, 7), 0, "an empty range at the total walks no rows"),
        ((5, 3), 0, "an inverted range walks no rows"),
        ((9, 12), 0, "a range past the total walks no rows"),
        ((0, 8), 16, "an end past the total stops at the total"),
        ((6, 100), 1, "a far end past the total stops at the total"),
        (
            (0, 6),
            15,
            "the range ending one before the total drops one row",
        ),
        ((0, 7), 16, "the range ending at the total walks every row"),
    ];
    for ((start, end), expected, label) in cases {
        assert_eq!(
            rows_for(&view, &shown, start, end),
            expected,
            "{label}: rows_for({start}, {end})"
        );
    }
}

/// One model variant each: a session-only choice takes a third row, a
/// scope-mode model takes two whatever its third-row flag says, and a
/// count takes one under its heading.
#[test]
fn rows_for_prices_one_model_variant_each() {
    let session_only = layout_view(
        vec![SectionSpec {
            provider: "acme",
            models: vec![ModelSpec {
                id: "m1",
                session_only: true,
                mark: None,
            }],
            counts: 0,
        }],
        0,
        vec![],
        Some(2),
    );
    let shown = items(&session_only);
    assert_eq!(rows_for(&session_only, &shown, 0, 1), 4);
    assert_eq!(
        display_rows(&session_only, false).rows.len(),
        4,
        "a session-only model draws its third row"
    );
    let scope_mode = layout_view(
        vec![SectionSpec {
            provider: "acme",
            models: vec![ModelSpec {
                id: "m1",
                session_only: false,
                mark: Some(true),
            }],
            counts: 0,
        }],
        0,
        vec![],
        Some(2),
    );
    let shown = items(&scope_mode);
    assert_eq!(rows_for(&scope_mode, &shown, 0, 1), 3);
    assert_eq!(
        display_rows(&scope_mode, false).rows.len(),
        3,
        "a scope-mode model draws two rows"
    );
    let count_only = layout_view(vec![sec("acme", &[], 1)], 0, vec![], None);
    let shown = items(&count_only);
    assert_eq!(rows_for(&count_only, &shown, 0, 1), 2);
    let count_then_model = layout_view(vec![sec("acme", &["m1"], 1)], 0, vec![], Some(3));
    let shown = items(&count_then_model);
    assert_eq!(
        rows_for(&count_then_model, &shown, 1, 2),
        2,
        "a model continuing its section takes its rows only"
    );
}

/// The group offsets on fixture A: headed items start at their blank
/// or heading, while the first logged-out and install rows start after
/// their blank, so the scroll top reads past it.
#[test]
fn item_starts_pin_the_group_offsets() {
    let view = layout_fixture_a();
    let display = display_rows(&view, false);
    assert_eq!(display.item_starts, vec![0, 3, 5, 10, 11, 13, 15]);
}

/// The window caps one row below, at, and above what fits, and a short
/// fit keeps the focused item whole.
#[test]
fn window_caps_at_cap_minus_one_cap_and_cap_plus_one() {
    let view = layout_fixture_a();
    assert_eq!(window(&view, 4), (2, 3));
    assert_eq!(window(&view, 5), (2, 4));
    assert_eq!(window(&view, 6), (1, 3));
    assert_eq!(window(&view, 0), (2, 3));
    let mut view = layout_fixture_a();
    // `L1` is layout index 5.
    view.focused = Some(5);
    assert_eq!(window(&view, 1), (3, 4));
    assert_eq!(window(&view, 2), (3, 5));
    assert_eq!(window(&view, 3), (3, 5));
    // `I1` is layout index 7: a failed install is two rows.
    view.focused = Some(7);
    assert_eq!(window(&view, 1), (5, 6));
    assert_eq!(window(&view, 2), (5, 6));
    assert_eq!(window(&view, 3), (5, 7));
    let empty = layout_view(vec![], 0, vec![], None);
    assert_eq!(window(&empty, 0), (0, 0));
    assert_eq!(window(&empty, 5), (0, 0));
    let tall = layout_view(
        vec![SectionSpec {
            provider: "acme",
            models: vec![ModelSpec {
                id: "m1",
                session_only: true,
                mark: None,
            }],
            counts: 0,
        }],
        0,
        vec![],
        Some(2),
    );
    assert_eq!(window(&tall, 0), (0, 1));
}

#[test]
fn window_offsets_a_focused_second_install_after_all_items() {
    let mut view = layout_fixture_a();
    // `I2` is install index 1, after five windowed items.
    view.focused = Some(8);
    assert_eq!(window(&view, 2), (6, 7));
}

/// Every display row's trim flag and focus: no fixture-A blank trims,
/// while a count-headed section trims its blank, its heading and its
/// count row. Focus is the row's own layout index.
#[test]
fn trim_count_flags_pin_the_blanks() {
    let view = layout_fixture_a();
    let display = display_rows(&view, false);
    let focus: Vec<Option<usize>> = display.rows.iter().map(|row| row.focus).collect();
    assert_eq!(
        focus,
        vec![
            None,
            Some(2),
            None,
            Some(3),
            None,
            None,
            None,
            Some(4),
            None,
            None,
            Some(5),
            Some(6),
            None,
            Some(7),
            None,
            Some(8),
        ]
    );
    assert!(
        display.rows.iter().all(|row| !row.trim_count),
        "no fixture-A blank trims"
    );
    let app = choosing_left_out(160, 48);
    let view = app.model_picker_view().expect("open");
    let display = display_rows(&view, false);
    let focus: Vec<Option<usize>> = display.rows.iter().map(|row| row.focus).collect();
    assert_eq!(
        focus,
        vec![
            None,
            None,
            Some(4),
            None,
            Some(5),
            None,
            None,
            None,
            None,
            None,
            None,
            Some(9),
            None,
            Some(10),
            None,
        ]
    );
    let trim: Vec<bool> = display.rows.iter().map(|row| row.trim_count).collect();
    assert_eq!(
        trim,
        vec![
            true, true, false, false, false, false, true, true, true, false, false, false, false,
            false, false,
        ]
    );
}

/// The clamp: an end past the total stops at the total, even at the
/// widest `usize`.
#[test]
fn rows_for_clamps_an_end_past_the_total() {
    let view = layout_fixture_a();
    let shown = items(&view);
    let total = shown.len() + view.installs.len();
    assert_eq!(
        rows_for(&view, &shown, 0, usize::MAX),
        rows_for(&view, &shown, 0, total)
    );
    assert_eq!(rows_for(&view, &shown, 0, usize::MAX), 16);
    assert_eq!(
        rows_for(&view, &shown, 4, usize::MAX),
        rows_for(&view, &shown, 4, total)
    );
}

/// A scope-mode model that is also session-only draws two rows: the
/// walk counts the parts the display emits, never the third-row flag.
#[test]
fn scope_mode_with_session_only_stays_two_rows() {
    let both = layout_view(
        vec![SectionSpec {
            provider: "acme",
            models: vec![
                plain("m1"),
                ModelSpec {
                    id: "m2",
                    session_only: true,
                    mark: Some(true),
                },
            ],
            counts: 0,
        }],
        0,
        vec![],
        Some(3),
    );
    let shown = items(&both);
    assert_eq!(
        rows_for(&both, &shown, 1, 2),
        2,
        "the second model takes its two rows only"
    );
    assert_eq!(rows_for(&both, &shown, 0, 2), 5);
    assert_eq!(
        display_rows(&both, false).rows.len(),
        5,
        "the heading, two plain rows and two scope rows"
    );
}

#[test]
fn a_logged_out_row_too_long_for_80_columns_ends_in_an_ellipsis() {
    // `docs/tui.md`, "Swapped views": cut long values with "…".
    let view = PickerView {
        filter: String::new(),
        count: String::new(),
        toggle: None,
        buttons_at: 0,
        sections: Vec::new(),
        no_match: false,
        status: Vec::new(),
        footer: Vec::new(),
        refresh: true,
        spinner: String::new(),
        focused: None,
        top: 0,
        logged_out: vec![LoggedOutRow {
            at: 0,
            provider: "bedrock".to_owned(),
            hits: vec![false; 7],
            hint: Some(format!(
                "{} ~/.aws/sso/cache",
                "AWS_ACCESS_KEY_ID, ".repeat(5)
            )),
        }],
        installs: Vec::new(),
        outcomes: Vec::new(),
    };
    let text = picker_screen(&view, 80, 24);
    let (_, line) = find_row(&text, "bedrock");
    let drawn = line.trim_end_matches([' ', '│']);
    assert!(drawn.ends_with('…'), "{line:?}");
}
