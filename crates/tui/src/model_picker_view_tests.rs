//! Tests for the model picker's frame: what it draws attached and on
//! home, the scope line, the status lines, scrolling, its targets and the
//! hidden cursor (`docs/tui.md`, "Swapped views").

use crate::app::{App, Effect};
use crate::catalogue::{Catalogue, ModelEntry};
use crate::keys::Key;
use crate::link::Line;
use crate::mouse::{Target, TargetId};
use crate::swapped::Spot;
use contract::clock::Clock;
use contract::events::EventKind;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use std::path::PathBuf;
use std::time::Instant;

const SESSION: &str = "s_aaaaaaaaaaaaaaaa";

/// The injected clock's now.
fn now() -> Instant {
    fakes::clock::FakeClock::new().now()
}

/// An app on home at `width` by `height`.
fn home(width: u16, height: u16) -> App {
    home_with_model(width, height, None)
}

/// An app on home with `model` in its launch chips.
fn home_with_model(width: u16, height: u16, model: Option<&str>) -> App {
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
        test_value.model = model.map(str::to_owned);
        test_value
    });
    app.set_size(width, height);
    app
}

/// An app attached to [`SESSION`] at `width` by `height`.
fn attached(width: u16, height: u16) -> App {
    let mut app = home(width, height);
    app.attach(contract::SessionId(SESSION.to_owned()));
    app
}

/// An app on home at 80x24 showing `scoped`.
fn scoped_home(scoped: &[&str]) -> App {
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
        test_value.scoped_models = scoped.iter().map(|name| (*name).to_owned()).collect();
        test_value
    });
    app.set_size(80, 24);
    app
}

/// Four models over two providers: `acme/m1` with two levels and roles,
/// `acme/m2` with none, `zeta/z1` with one, `zeta/z2` with two.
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
                price: None,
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
                price: None,
            },
        ],
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    }
}

/// One switched-off provider in the catalogue.
fn logged_out(provider: &str, login: bool, hint: &str) -> crate::catalogue::LoggedOutProvider {
    crate::catalogue::LoggedOutProvider {
        provider: provider.to_owned(),
        login,
        hint: hint.to_owned(),
    }
}

/// One envelope on [`SESSION`].
fn session_line(kind: &str, payload: serde_json::Value) -> Line {
    Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::from_name(kind),
            contract::SessionId(SESSION.to_owned()),
            0,
            None,
            Some(contract::ActionId("a_1".to_owned())),
            None,
            payload.as_object().cloned().unwrap_or_default(),
        )
    })
}

/// Renders `app` on a `width` by `height` screen as text.
fn screen(app: &App, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    crate::view::text(&buf)
}

/// Renders `app` on a `width` by `height` screen, returning its targets.
fn drawn(app: &App, width: u16, height: u16) -> Vec<Target> {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None)
}

/// The rectangle occupied by one footer action in the rendered screen.
fn footer_action_rect(text: &str, action: &str) -> Rect {
    let mut lines = text
        .lines()
        .enumerate()
        .filter(|(_, line)| line.trim_end().ends_with(action));
    let (y, line) = lines
        .next()
        .unwrap_or_else(|| panic!("no footer action {action:?}: {text}"));
    assert!(
        lines.next().is_none(),
        "more than one footer action {action:?}: {text}"
    );
    let line = line.trim_end();
    let start = line.len().saturating_sub(action.len());
    Rect::new(
        u16::try_from(crate::format::width(&line[..start])).unwrap_or(u16::MAX),
        u16::try_from(y).unwrap_or(u16::MAX),
        u16::try_from(crate::format::width(action)).unwrap_or(u16::MAX),
        1,
    )
}

/// The shared Esc target covers exactly the visible footer action.
fn assert_esc_target(text: &str, targets: &[Target], action: &str) {
    let mut matching = targets
        .iter()
        .filter(|target| target.id == TargetId::View(Spot::Esc));
    let target = matching.next().expect("the footer Esc action is clickable");
    assert!(
        matching.next().is_none(),
        "multiple Esc targets: {targets:?}"
    );
    assert_eq!(target.rect, footer_action_rect(text, action));
    assert!(
        targets
            .iter()
            .all(|target| target.id != TargetId::View(Spot::Close)),
        "{targets:?}"
    );
}

/// Opens the picker.
fn open(app: &mut App) {
    assert_eq!(app.on_key(Key::CtrlL, now()), Effect::None);
    assert!(app.model_picker_open());
}

#[test]
fn model_picker_attached_80x24() {
    let mut app = attached(80, 24);
    app.on_line(session_line(
        "preamble_built",
        serde_json::json!({
            "reason": "start", "model": "acme/m1", "context_window": 200000,
            "trigger_at": 150000, "thinking": "high",
            "tool_choice": "auto", "cache_lifetime": "5m",
            "system_prompt": "", "tools": [],
        }),
    ));
    app.on_line(session_line(
        "usage_recorded",
        serde_json::json!({"generation_id": "g_1", "model": "acme/m1",
            "tokens": {"input": 1000, "cache_read": 200000,
                "cache_write": {"1h": 34}, "output": 5},
            "input_bytes": 1, "cost": null}),
    ));
    app.on_models(Ok(catalogue()));
    open(&mut app);
    insta::assert_snapshot!("model_picker_attached_80x24", screen(&app, 80, 24));
}

#[test]
fn model_picker_scoped_with_the_toggle_line() {
    let mut app = scoped_home(&["acme/m1", "zeta/z2"]);
    app.on_models(Ok(catalogue()));
    open(&mut app);
    insta::assert_snapshot!(
        "model_picker_scoped_with_the_toggle_line",
        screen(&app, 80, 24)
    );
}

#[test]
fn model_picker_on_home() {
    let mut app = home(80, 24);
    app.on_models(Ok(catalogue()));
    open(&mut app);
    insta::assert_snapshot!("model_picker_on_home", screen(&app, 80, 24));
}

#[test]
fn model_picker_reading() {
    let mut app = attached(80, 24);
    open(&mut app);
    insta::assert_snapshot!("model_picker_reading", screen(&app, 80, 24));
}

#[test]
fn model_picker_no_models() {
    let mut app = attached(80, 24);
    open(&mut app);
    assert_eq!(app.take_reads(), Some(crate::catalogue::Refresh::Stale));
    app.on_models(Ok(Catalogue::default()));
    insta::assert_snapshot!("model_picker_no_models", screen(&app, 80, 24));
}

#[test]
fn model_picker_long_list_scrolls_to_the_selection() {
    let mut app = attached(80, 24);
    app.on_models(Ok(Catalogue {
        installable: Vec::new(),
        models: (0..30)
            .map(|at| {
                let provider = ["acme", "zeta", "apex"][at % 3];
                ModelEntry {
                    recommended: false,
                    reference: format!("{provider}/m{at:02}"),
                    provider: provider.to_owned(),
                    id: format!("m{at:02}"),
                    levels: vec!["low".to_owned(), "high".to_owned()],
                    default_level: Some("high".to_owned()),
                    configured: None,
                    roles: Vec::new(),
                    is_new: false,
                    name: None,
                    price: None,
                }
            })
            .collect(),
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    }));
    open(&mut app);
    for _ in 0..25 {
        assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    }
    let text = screen(&app, 80, 24);
    assert!(text.contains("m25"), "{text}");
    insta::assert_snapshot!("model_picker_long_list_scrolls_to_the_selection", text);
}

#[test]
fn model_picker_targets_cover_rows_chips_and_buttons() {
    let mut app = attached(80, 24);
    app.on_models(Ok(catalogue()));
    open(&mut app);
    let ids: Vec<TargetId> = drawn(&app, 80, 24).iter().map(|target| target.id).collect();
    // The footer's Esc action, rows, refresh button and a chip all take
    // clicks. Frame rows: 0 the filter, 1 the buttons, 2 the `acme`
    // heading, 3 `acme/m1` with its name, roles and two chips.
    assert!(ids.contains(&TargetId::View(Spot::Esc)));
    assert!(!ids.contains(&TargetId::View(Spot::Close)));
    assert!(ids.contains(&TargetId::View(Spot::Row(3))));
    assert!(ids.contains(&TargetId::View(Spot::Cell(1, 0))));
    assert!(ids.contains(&TargetId::View(Spot::Cell(3, 0))));
    assert!(ids.contains(&TargetId::View(Spot::Cell(3, 1))));
    assert!(ids.contains(&TargetId::View(Spot::Cell(3, 2))));
    // The filter and the heading take none of their own.
    assert!(ids.iter().all(|id| *id != TargetId::View(Spot::Cell(0, 0))));
    assert!(ids.iter().all(|id| *id != TargetId::View(Spot::Cell(2, 0))));
    assert!(ids.iter().all(|id| *id != TargetId::View(Spot::Cell(2, 1))));
    assert_eq!(app.on_click(TargetId::View(Spot::Esc)), Effect::None);
    assert!(!app.model_picker_open());
}

#[test]
fn the_picker_esc_target_covers_only_its_drawn_action() {
    let mut app = attached(80, 60);
    app.on_models(Ok(catalogue()));
    open(&mut app);
    let text = screen(&app, 80, 60);
    let targets = drawn(&app, 80, 60);
    assert_esc_target(&text, &targets, "Esc close");
}

#[test]
fn the_picker_hides_the_cursor() {
    for mut app in [home(80, 24), attached(80, 24)] {
        app.on_models(Ok(catalogue()));
        let area = Rect::new(0, 0, 80, 24);
        assert!(crate::view::cursor(&app, area).is_some());
        open(&mut app);
        assert_eq!(crate::view::cursor(&app, area), None);
        assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
        assert!(crate::view::cursor(&app, area).is_some());
    }
}

/// The screen row holding `needle`, and its text.
fn find_mark_row(text: &str, needle: &str) -> (u16, String) {
    let (at, line) = text
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(needle))
        .unwrap_or_else(|| panic!("no row holds {needle:?}: {text}"));
    (u16::try_from(at).unwrap_or(u16::MAX), (*line).to_owned())
}

/// The cell column of `needle` in `line`: byte indexes and cell
/// columns part on multibyte text.
fn mark_x(line: &str, needle: &str) -> u16 {
    let byte = line
        .find(needle)
        .unwrap_or_else(|| panic!("no {needle:?} in {line:?}"));
    u16::try_from(crate::format::width(&line[..byte])).unwrap_or(u16::MAX)
}

#[test]
fn fresh_home_shows_logged_out_rows_instead_of_model_rows() {
    use ratatui::style::Modifier;

    let mut app = home(80, 24);
    open(&mut app);
    assert_eq!(app.take_reads(), Some(crate::catalogue::Refresh::Stale));
    app.on_models(Ok(Catalogue {
        logged_out: vec![
            logged_out("bedrock", false, "AWS_TOKEN"),
            logged_out("openai", true, ""),
        ],
        ..Default::default()
    }));
    assert_eq!(app.on_key(Key::Down, now()), Effect::None);

    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let text = crate::view::text(&buf);
    insta::assert_snapshot!("model_picker_logged_out_fresh_home", text);
    assert!(
        text.contains("› bedrock · set AWS_TOKEN to log in"),
        "{text}"
    );
    assert!(text.contains("openai · not logged in"), "{text}");
    assert!(!text.contains("m1"), "{text}");
    assert!(!text.contains("No models match"), "{text}");
    assert_eq!(
        app.model_picker_view().expect("open").status,
        vec!["No models. Install a provider: fiber extension install <name>.".to_owned()],
    );
    assert_eq!(text.matches("· not logged in").count(), 1, "{text}");

    let (y, line) = find_mark_row(&text, "bedrock");
    assert!(line.contains("› bedrock"), "{line}");
    let name_x = mark_x(&line, "bedrock");
    assert_eq!(buf[(name_x, y)].bg, crate::theme::Role::Accent.color());
    let hint_x = mark_x(&line, "set AWS_TOKEN to log in");
    assert!(buf[(hint_x, y)].modifier.contains(Modifier::DIM));
    let (y, line) = find_mark_row(&text, "openai");
    let name_x = mark_x(&line, "openai");
    assert_eq!(buf[(name_x, y)].fg, crate::theme::Role::Accent.color());
    let suffix_x = mark_x(&line, "not logged in");
    assert!(buf[(suffix_x, y)].modifier.contains(Modifier::DIM));
}

#[test]
fn logged_out_rows_follow_models_and_filter_by_provider_name() {
    let mut app = home(80, 24);
    let mut data = catalogue();
    data.logged_out = vec![
        logged_out("bedrock", false, "AWS_TOKEN"),
        logged_out("zed", true, ""),
    ];
    app.on_models(Ok(data));
    open(&mut app);
    let text = screen(&app, 80, 24);
    let model_at = text.find("m1").expect("model row");
    let provider_at = text.find("bedrock").expect("logged-out row");
    assert!(model_at < provider_at, "{text}");
    assert!(!text.contains("absent"), "{text}");

    type_filter(&mut app, "zed");
    let view = app.model_picker_view().expect("open");
    assert_eq!(view.logged_out.len(), 1);
    assert_eq!(view.logged_out[0].hits, [true, true, true]);
    assert!(!view.no_match);
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let filtered = crate::view::text(&buf);
    let (y, line) = find_mark_row(&filtered, "zed · not logged in");
    let x = mark_x(&line, "zed");
    assert!(
        buf[(x, y)]
            .modifier
            .contains(ratatui::style::Modifier::BOLD)
    );
    assert!(
        buf[(x, y)]
            .modifier
            .contains(ratatui::style::Modifier::UNDERLINED)
    );
    assert!(filtered.contains("zed · not logged in"), "{filtered}");
    assert!(!filtered.contains("bedrock"), "{filtered}");
    assert!(!filtered.contains("m1"), "{filtered}");

    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    type_filter(&mut app, "absent");
    let view = app.model_picker_view().expect("open");
    assert!(view.no_match);
    assert!(screen(&app, 80, 24).contains("No models match"));
}

#[test]
fn logged_out_hints_replace_control_characters_with_spaces() {
    let mut app = home(80, 24);
    open(&mut app);
    assert_eq!(app.take_reads(), Some(crate::catalogue::Refresh::Stale));
    app.on_models(Ok(Catalogue {
        logged_out: vec![logged_out("bedrock", false, "AWS_TOKEN\nPWN\u{1b}[31m")],
        ..Default::default()
    }));

    let view = app.model_picker_view().expect("open");
    assert_eq!(
        view.logged_out[0].hint.as_deref(),
        Some("AWS_TOKEN PWN [31m")
    );
}

#[test]
fn logged_out_rows_are_absent_from_thinking_and_scope_screens() {
    use crate::model_picker::Mode;

    let mut data = catalogue();
    data.logged_out = vec![logged_out("zed", true, "")];

    let mut thinking = home_with_model(80, 24, Some("acme/m1"));
    thinking.on_models(Ok(data.clone()));
    assert_eq!(thinking.open_model_picker(Mode::Thinking), Effect::None);
    assert!(!screen(&thinking, 80, 24).contains("zed"));

    let mut scope = home(80, 24);
    scope.on_models(Ok(data));
    assert_eq!(scope.scoped_models_command(), Effect::None);
    assert!(!screen(&scope, 80, 24).contains("zed"));
}

#[test]
fn logged_out_rows_keep_focus_visible_in_a_short_viewport() {
    let mut app = home(80, 10);
    app.on_models(Ok(Catalogue {
        logged_out: (0..12)
            .map(|at| logged_out(&format!("p{at:02}"), true, ""))
            .collect(),
        ..Default::default()
    }));
    open(&mut app);
    for _ in 0..11 {
        assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    }

    let text = screen(&app, 80, 10);
    assert!(text.contains("› p10 · not logged in"), "{text}");
}

#[test]
fn model_picker_marking() {
    use ratatui::style::Modifier;

    let mut app = scoped_home(&["acme/m1", "zeta/z2"]);
    app.on_models(Ok(catalogue()));
    // Type the command rather than Ctrl+L: the checklist opens from it.
    for ch in "/scoped-models".chars() {
        assert_eq!(app.on_key(Key::Char(ch), now()), Effect::None);
    }
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert!(app.model_picker_open());
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let text = crate::view::text(&buf);
    // Each row draws its mark; there are no level chips here.
    assert!(text.contains("[x] m1"), "{text}");
    assert!(text.contains("[ ] m2"), "{text}");
    assert!(text.contains("[x] z2"), "{text}");
    assert!(!text.contains("[low]"), "{text}");
    assert!(!text.contains("ⓢ"), "{text}");
    assert!(
        text.contains("↑↓ move · PgUp/PgDn page · Enter toggle · Type filter · Backspace erase"),
        "{text}"
    );
    assert!(
        text.contains("Ctrl+S save · Ctrl+R refresh · Esc close"),
        "{text}"
    );
    // The focused mark is bold and black on `accent`; an unfocused
    // marked mark is neither bold nor dim, and an unmarked mark is dim.
    // The bar bolds the whole focused row, so only other rows must
    // carry no bold anywhere.
    let (y, line) = find_mark_row(&text, "[x] m1");
    let x = mark_x(&line, "[x]");
    assert!(buf[(x, y)].modifier.contains(Modifier::BOLD));
    assert!(!buf[(x, y)].modifier.contains(Modifier::DIM));
    assert_eq!(buf[(x, y)].fg, crate::look::BAR_TEXT);
    assert_eq!(buf[(x, y)].bg, crate::theme::Role::Accent.color());
    let (y, line) = find_mark_row(&text, "[x] z2");
    let x = mark_x(&line, "[x]");
    assert!(!buf[(x, y)].modifier.contains(Modifier::BOLD));
    assert!(!buf[(x, y)].modifier.contains(Modifier::DIM));
    for needle in ["[ ] m2", "[ ] z1"] {
        let (y, line) = find_mark_row(&text, needle);
        let x = mark_x(&line, &needle[..3]);
        assert!(buf[(x, y)].modifier.contains(Modifier::DIM));
        assert!(!buf[(x, y)].modifier.contains(Modifier::BOLD));
    }
    insta::assert_snapshot!("model_picker_marking", text);
}

/// Types `text` into the picker's filter through the bindings.
fn type_filter(app: &mut App, text: &str) {
    for ch in text.chars() {
        let stroke = crate::stroke::Stroke::parse(&ch.to_string()).unwrap();
        assert_eq!(app.on_press(stroke, now()), Effect::None);
    }
}

#[test]
fn the_filter_row_draws_the_query_bold_with_its_count() {
    use ratatui::style::Modifier;

    let mut app = attached(80, 24);
    app.on_models(Ok(catalogue()));
    open(&mut app);
    // An empty query draws the dim prompt, and the count names every
    // model.
    let view = app.model_picker_view().expect("open");
    assert_eq!(view.filter, "");
    assert_eq!(view.count, "4 models");
    // Typing narrows the list to `acme/m1`: the view names the query,
    // and the buttons count the shown rows of every model.
    type_filter(&mut app, "m1");
    let view = app.model_picker_view().expect("open");
    assert_eq!(view.filter, "m1");
    assert_eq!(view.count, "1 of 4 models");
    assert_eq!(
        view.footer,
        [
            ("↑↓", "move"),
            ("PgUp/PgDn", "page"),
            ("←→", "levels"),
            ("Enter", "choose"),
            ("Type", "filter"),
            ("Backspace", "erase"),
            ("Ctrl+S", "session"),
            ("Ctrl+R", "refresh"),
            ("Esc", "close"),
        ]
    );
    // The drawn query reads bold after "› ".
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let text = crate::view::text(&buf);
    let row = text
        .lines()
        .position(|line| line.contains("› m1"))
        .expect("filter row");
    let line = text.lines().nth(row).unwrap();
    let byte = line.find("m1").unwrap();
    let x = u16::try_from(crate::format::width(&line[..byte])).unwrap_or(u16::MAX);
    let y = u16::try_from(row).unwrap_or(u16::MAX);
    assert!(buf[(x, y)].modifier.contains(Modifier::BOLD));
    let cursor = &buf[(x + 2, y)];
    assert_eq!(cursor.symbol(), " ");
    assert!(cursor.modifier.contains(ratatui::style::Modifier::REVERSED));
    assert_eq!(cursor.bg, crate::theme::Role::Surface.color());
    assert!(!cursor.modifier.contains(ratatui::style::Modifier::DIM));
}

#[test]
fn footer_names_what_tab_does_next() {
    // With no scope Tab does nothing, so the footer names no Tab entry.
    let mut app = attached(80, 24);
    app.on_models(Ok(catalogue()));
    open(&mut app);
    let view = app.model_picker_view().expect("open");
    assert_eq!(
        view.footer,
        [
            ("↑↓", "move"),
            ("PgUp/PgDn", "page"),
            ("←→", "levels"),
            ("Enter", "choose"),
            ("Type", "filter"),
            ("Backspace", "erase"),
            ("Ctrl+S", "session"),
            ("Ctrl+R", "refresh"),
            ("Esc", "close"),
        ]
    );
    let text = screen(&app, 80, 24);
    assert!(text.contains("Enter choose"), "{text}");
    assert!(!text.contains("Tab"), "{text}");

    // With a scope only scoped models show, so Tab offers every model.
    let mut app = scoped_home(&["acme/m1", "zeta/z2"]);
    app.on_models(Ok(catalogue()));
    open(&mut app);
    let view = app.model_picker_view().expect("open");
    // Count row contract (`docs/tui.md`, "The model picker"): "scoped · 5 of 12" under scoped_models.
    assert_eq!(view.count, "scoped · 2 of 4");
    assert!(view.footer.contains(&("Tab", "show all")));
    let text = screen(&app, 80, 24);
    assert!(text.contains("Tab show all"), "{text}");

    // After Tab every model shows, so the footer offers the way back.
    assert_eq!(app.on_key(Key::Tab, now()), Effect::None);
    let view = app.model_picker_view().expect("open");
    // Count row contract (`docs/tui.md`, "The model picker"): "12 models" when every model shows.
    assert_eq!(view.count, "4 models");
    assert_eq!(
        view.footer,
        [
            ("↑↓", "move"),
            ("PgUp/PgDn", "page"),
            ("←→", "levels"),
            ("Enter", "choose"),
            ("Type", "filter"),
            ("Backspace", "erase"),
            ("Tab", "show scoped"),
            ("Ctrl+S", "session"),
            ("Ctrl+R", "refresh"),
            ("Esc", "close"),
        ]
    );
    let text = screen(&app, 80, 24);
    assert!(text.contains("Tab show scoped"), "{text}");
}

#[test]
fn matched_id_runs_draw_bold_and_underlined_on_and_off_the_selection() {
    use ratatui::style::Modifier;

    let mut app = attached(80, 24);
    app.on_models(Ok(catalogue()));
    open(&mut app);
    // "m" matches `acme/m1` and `acme/m2` through their ids: the
    // selection stays on `acme/m1`, leaving `acme/m2` off it.
    type_filter(&mut app, "m");
    let view = app.model_picker_view().expect("open");
    assert_eq!(view.focused, Some(3));
    assert_eq!(view.sections[0].models[0].hits, [true, false]);
    assert_eq!(view.sections[0].models[1].hits, [true, false]);
    // The drawn runs underline the matches on both rows. The bar bolds
    // the focused row throughout, so only off it is the rest plain.
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let text = crate::view::text(&buf);
    for id in ["m1", "m2"] {
        let row = text
            .lines()
            .position(|line| line.contains(id))
            .expect("model row");
        let line = text.lines().nth(row).unwrap();
        let byte = line.find(id).unwrap();
        let x = u16::try_from(crate::format::width(&line[..byte])).unwrap_or(u16::MAX);
        let y = u16::try_from(row).unwrap_or(u16::MAX);
        assert!(buf[(x, y)].modifier.contains(Modifier::BOLD));
        assert!(buf[(x, y)].modifier.contains(Modifier::UNDERLINED));
        assert!(
            !buf[(x.saturating_add(1), y)]
                .modifier
                .contains(Modifier::UNDERLINED)
        );
        if id == "m2" {
            assert!(
                !buf[(x.saturating_add(1), y)]
                    .modifier
                    .contains(Modifier::BOLD)
            );
        }
    }
    // A role-less id matched whole underlines every letter.
    type_filter(&mut app, "2");
    let view = app.model_picker_view().expect("open");
    assert_eq!(view.sections[0].models[0].hits, [true, true]);
}

#[test]
fn a_query_matching_through_the_provider_marks_no_hits() {
    let mut app = attached(80, 24);
    app.on_models(Ok(catalogue()));
    open(&mut app);
    // "acme" matches two rows through the provider alone: neither id
    // marks a hit.
    type_filter(&mut app, "acme");
    let view = app.model_picker_view().expect("open");
    let hits: Vec<&[bool]> = view
        .sections
        .iter()
        .flat_map(|section| section.models.iter().map(|model| model.hits.as_slice()))
        .collect();
    assert_eq!(
        hits,
        [vec![false, false].as_slice(), vec![false, false].as_slice()]
    );
}

#[test]
fn model_picker_filtered() {
    let mut app = attached(80, 24);
    app.on_models(Ok(catalogue()));
    open(&mut app);
    type_filter(&mut app, "m1");
    let text = screen(&app, 80, 24);
    assert!(text.contains("› m1 "), "{text}");
    assert!(text.contains("1 of 4 models"), "{text}");
    insta::assert_snapshot!("model_picker_filtered", text);
}

#[test]
fn model_picker_filtered_empty() {
    let mut app = attached(80, 24);
    app.on_models(Ok(catalogue()));
    open(&mut app);
    type_filter(&mut app, "qqq");
    let view = app.model_picker_view().expect("open");
    // The query hides every row: one dim line, no sections, no focus.
    assert!(view.no_match);
    assert!(view.sections.is_empty());
    assert_eq!(view.focused, None);
    assert_eq!(view.count, "0 of 4 models");
    let text = screen(&app, 80, 24);
    assert!(text.contains("No models match"), "{text}");
    assert!(text.contains("0 of 4 models"), "{text}");
    insta::assert_snapshot!("model_picker_filtered_empty", text);
}

#[test]
fn a_query_over_an_empty_catalogue_shows_the_no_match_row() {
    let mut app = attached(80, 24);
    open(&mut app);
    assert_eq!(app.take_reads(), Some(crate::catalogue::Refresh::Stale));
    app.on_models(Ok(Catalogue::default()));
    type_filter(&mut app, "q");
    let view = app.model_picker_view().expect("open");
    // The doc: a query matching no model and no row shows the line,
    // whatever the catalogue holds. The status still names it empty.
    assert!(view.no_match);
    assert!(view.status.iter().any(|line| line.contains("No models")));
}

/// `acme` with `m1`, `m2`, `m3`, its `m3` and `m1` recommended, and `zeta`
/// with `z1` and `z2`, recommending nothing.
fn recommending_catalogue() -> Catalogue {
    let mut models = vec![
        crate::model_picker::fixtures::entry("acme/m1", &[]),
        crate::model_picker::fixtures::entry("acme/m2", &[]),
        crate::model_picker::fixtures::entry("acme/m3", &[]),
        crate::model_picker::fixtures::entry("zeta/z1", &[]),
        crate::model_picker::fixtures::entry("zeta/z2", &[]),
    ];
    models[0].recommended = true;
    models[2].recommended = true;
    Catalogue {
        models,
        ..Catalogue::default()
    }
}

/// The ids each shown section lists, in order.
fn section_ids(app: &App) -> Vec<(String, Vec<String>)> {
    app.model_picker_view()
        .expect("open")
        .sections
        .iter()
        .map(|section| {
            (
                section.provider.clone(),
                section.models.iter().map(|row| row.id.clone()).collect(),
            )
        })
        .collect()
}

fn ids(provider: &str, ids: &[&str]) -> (String, Vec<String>) {
    (
        provider.to_owned(),
        ids.iter().map(|id| (*id).to_owned()).collect(),
    )
}

#[test]
fn the_picker_lists_recommended_models_then_other_per_provider() {
    // Row order and count: `docs/model-routing.md`, "Recommended models", and
    // `docs/tui.md`, "The model picker".
    let mut app = attached(80, 24);
    app.on_models(Ok(recommending_catalogue()));
    open(&mut app);
    // `acme` splits: its two recommended rows, then Other. `zeta`
    // recommends nothing, so its models list flat with no Other.
    assert_eq!(
        section_ids(&app),
        [ids("acme", &["m1", "m3"]), ids("zeta", &["z1", "z2"])]
    );
    // `Other…` holds three models back, and the count says so.
    assert_eq!(
        app.model_picker_view().expect("open").count,
        "4 of 5 models"
    );
    let text = screen(&app, 80, 30);
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("no {needle:?}: {text}"))
    };
    assert!(at("m1") < at("m3"), "{text}");
    assert!(at("m3") < at("Other… (type to filter)"), "{text}");
    assert!(at("Other… (type to filter)") < at("zeta"), "{text}");
    assert_eq!(text.matches("Other…").count(), 1, "{text}");
    assert!(!text.contains("m2"), "{text}");
}

#[test]
fn typing_opens_the_full_list_with_recommended_rows_first() {
    // Row order and count: `docs/model-routing.md`, "Recommended models", and
    // `docs/tui.md`, "The model picker".
    let mut app = attached(80, 24);
    app.on_models(Ok(recommending_catalogue()));
    open(&mut app);
    // A query reaches models behind Other.
    type_filter(&mut app, "m2");
    assert_eq!(section_ids(&app), [ids("acme", &["m2"])]);
    assert!(!screen(&app, 80, 30).contains("Other…"));
    assert_eq!(
        app.model_picker_view().expect("open").count,
        "1 of 5 models"
    );
    // A query every acme model matches lists them recommended first.
    app.on_press(crate::stroke::Stroke::parse("backspace").unwrap(), now());
    app.on_press(crate::stroke::Stroke::parse("backspace").unwrap(), now());
    type_filter(&mut app, "acme");
    assert_eq!(section_ids(&app), [ids("acme", &["m1", "m3", "m2"])]);
    // Erasing the query closes the full list again.
    for _ in 0..4 {
        app.on_press(crate::stroke::Stroke::parse("backspace").unwrap(), now());
    }
    assert_eq!(
        section_ids(&app),
        [ids("acme", &["m1", "m3"]), ids("zeta", &["z1", "z2"])]
    );
}

#[test]
fn the_model_on_screen_keeps_its_row_behind_a_split() {
    // Row order and count: `docs/model-routing.md`, "Recommended models", and
    // `docs/tui.md`, "The model picker".
    // The session's own model is not recommended: it still shows, after
    // the recommended rows.
    let mut app = home_with_model(80, 24, Some("acme/m2"));
    app.on_models(Ok(recommending_catalogue()));
    open(&mut app);
    assert_eq!(
        section_ids(&app),
        [ids("acme", &["m1", "m3", "m2"]), ids("zeta", &["z1", "z2"])]
    );
}

/// The layout index of `acme`'s "Other…" line.
fn other_at(app: &App) -> usize {
    app.model_picker_view()
        .expect("open")
        .sections
        .first()
        .and_then(|section| section.other.as_ref())
        .expect("acme shows its Other line")
        .at
}

/// What `docs/tui.md`, "The model picker", promises of "Other…": a stop
/// that focus walks onto after its provider's recommended rows, whose Enter
/// lists every model of that provider, recommended ones first, and chooses
/// nothing.
#[test]
fn enter_on_other_opens_the_full_list_and_chooses_nothing() {
    let mut app = attached(80, 24);
    app.on_models(Ok(recommending_catalogue()));
    open(&mut app);
    // `docs/tui.md`, "The model picker": focus walks m1, m3, then Other.
    assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    let at = other_at(&app);
    assert_eq!(app.model_picker_view().expect("open").focused, Some(at));
    let text = screen(&app, 80, 30);
    assert!(text.contains("›   Other… (type to filter)"), "{text}");
    // Enter opens the list in place: Other goes, the held model shows
    // after the recommended rows and takes the focus, and the picker
    // stays open with nothing chosen.
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert!(app.model_picker_open());
    assert_eq!(
        section_ids(&app),
        [ids("acme", &["m1", "m3", "m2"]), ids("zeta", &["z1", "z2"])]
    );
    let view = app.model_picker_view().expect("open");
    assert!(view.sections.iter().all(|section| section.other.is_none()));
    assert_eq!(view.count, "5 models");
    let held = view.sections[0].models[2].at;
    assert_eq!(view.focused, Some(held));
    // The full list stays after the walk reaches the next provider.
    assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    assert_eq!(
        section_ids(&app)[0],
        ids("acme", &["m1", "m3", "m2"]),
        "the list does not close again"
    );
}

#[test]
fn other_focuses_the_first_model_it_held_back_not_the_one_on_screen() {
    // `docs/tui.md`, "The model picker": focus moves to the first model
    // the line held back, so the on-screen model, already shown, is skipped.
    let mut models = vec![
        crate::model_picker::fixtures::entry("acme/m1", &[]),
        crate::model_picker::fixtures::entry("acme/m2", &[]),
        crate::model_picker::fixtures::entry("acme/m4", &[]),
    ];
    models[0].recommended = true;
    let mut app = home_with_model(80, 24, Some("acme/m2"));
    app.on_models(Ok(Catalogue {
        models,
        ..Catalogue::default()
    }));
    open(&mut app);
    assert_eq!(section_ids(&app), [ids("acme", &["m1", "m2"])]);
    let at = other_at(&app);
    assert_eq!(app.model_picker_click(Spot::Cell(at, 0)), Effect::None);
    assert_eq!(section_ids(&app), [ids("acme", &["m1", "m2", "m4"])]);
    let view = app.model_picker_view().expect("open");
    assert_eq!(view.focused, Some(view.sections[0].models[2].at));
}

#[test]
fn a_click_on_other_opens_the_full_list_and_a_row_click_only_focuses_it() {
    // Row order and count: `docs/model-routing.md`, "Recommended models", and
    // `docs/tui.md`, "The model picker".
    let mut app = attached(80, 24);
    app.on_models(Ok(recommending_catalogue()));
    open(&mut app);
    let at = other_at(&app);
    // The frame offers the whole line as a click.
    let targets = drawn(&app, 80, 30);
    assert!(
        targets
            .iter()
            .any(|target| target.id == TargetId::View(Spot::Cell(at, 0)))
    );
    // A row select focuses the line and lists nothing more.
    assert_eq!(app.model_picker_click(Spot::Row(at)), Effect::None);
    assert_eq!(app.model_picker_view().expect("open").focused, Some(at));
    assert_eq!(
        section_ids(&app),
        [ids("acme", &["m1", "m3"]), ids("zeta", &["z1", "z2"])]
    );
    // The click opens the list, and Other is gone.
    assert_eq!(app.model_picker_click(Spot::Cell(at, 0)), Effect::None);
    assert!(app.model_picker_open());
    assert_eq!(
        section_ids(&app),
        [ids("acme", &["m1", "m3", "m2"]), ids("zeta", &["z1", "z2"])]
    );
    assert!(!screen(&app, 80, 30).contains("Other…"));
}

#[test]
fn up_from_the_first_row_walks_back_onto_the_other_line() {
    // Row order and count: `docs/model-routing.md`, "Recommended models", and
    // `docs/tui.md`, "The model picker".
    let mut app = attached(80, 24);
    app.on_models(Ok(recommending_catalogue()));
    open(&mut app);
    let at = other_at(&app);
    // ↑ from the first row wraps to the last stop, z2; two more reach
    // z1, then the line between acme's recommended rows and zeta.
    for _ in 0..3 {
        assert_eq!(app.on_key(Key::Up, now()), Effect::None);
    }
    assert_eq!(app.model_picker_view().expect("open").focused, Some(at));
}

#[test]
fn a_refresh_keeps_the_focus_on_the_other_line() {
    // Row order and count: `docs/model-routing.md`, "Recommended models", and
    // `docs/tui.md`, "The model picker".
    let mut app = attached(80, 24);
    app.on_models(Ok(recommending_catalogue()));
    open(&mut app);
    let at = other_at(&app);
    assert_eq!(app.model_picker_click(Spot::Row(at)), Effect::None);
    // A list answering while the line is focused leaves the focus on it.
    app.on_models(Ok(recommending_catalogue()));
    assert_eq!(app.model_picker_view().expect("open").focused, Some(at));
}
