//! Tests for the input box's surface: its tint, its edges, its cursor and
//! short screens (`docs/tui.md`, "Look").

use std::path::PathBuf;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line;

use super::draw;
use super::status_left;
use crate::app::App;
use crate::keys::{Edit, Key};
use crate::stroke::{Code, Mods, Stroke};
use crate::theme::Role;
use contract::clock::Clock;

/// An attached app `width` by `height` with `draft` typed.
fn typed(width: u16, height: u16, draft: &str) -> App {
    let mut app = App::new(PathBuf::from("/w"));
    // The Chrome floor (40 by 10) would replace the box and hide the
    // cursor; the draw area sets the box's height.
    app.set_size(width, height.max(10));
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    // The layout follows the attach on the next settle, which a key
    // would run.
    app.settle();
    let now = fakes::clock::FakeClock::new().now();
    for ch in draft.chars() {
        app.on_key(Key::Char(ch), now);
    }
    app
}

/// Renders `app` whole on a `width` by `height` screen as text.
fn screen(app: &App, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    crate::view::text(&buf)
}

#[test]
fn input_box_on_its_surface_80x12() {
    insta::assert_snapshot!(
        "input_box_on_its_surface_80x12",
        screen(&typed(80, 12, "hi"), 80, 12)
    );
}

#[test]
fn input_box_with_completions_above_its_edge() {
    insta::assert_snapshot!(
        "input_box_with_completions_above_its_edge",
        screen(&typed(80, 12, "/h"), 80, 12)
    );
}

#[test]
fn every_cell_of_the_box_rows_is_surface() {
    let app = typed(80, 12, "hi");
    let area = Rect::new(0, 0, 80, 12);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    // One draft row in a room of 11: the box is five rows at the
    // bottom, with the rule and the status row under the draft.
    let edge = Role::Surface.color();
    for x in 1..80 {
        assert_eq!(buf[(x, 7)].fg, edge, "top edge at {x}");
        assert_eq!(buf[(x, 11)].fg, edge, "bottom edge at {x}");
        assert_eq!(buf[(x, 8)].bg, edge, "text row at {x}");
    }
    assert_eq!(buf[(1, 8)].symbol(), "▌");
    assert_eq!(buf[(1, 8)].fg, Role::Accent.color());
    assert_eq!(buf[(3, 8)].symbol(), "›");
    assert_eq!(buf[(5, 8)].symbol(), "h");
    assert_eq!(buf[(6, 8)].symbol(), "i");
}

#[test]
fn the_prompt_is_info_and_the_cursor_is_a_reversed_space() {
    let app = typed(80, 12, "hi");
    let area = Rect::new(0, 0, 80, 12);
    let mut buf = Buffer::empty(area);
    buf.set_style(
        area,
        ratatui::style::Style::new()
            .fg(Role::Text.color())
            .bg(crate::theme::Role::Background.color()),
    );
    crate::view::render(&app, area, &mut buf, None);
    // The prompt in `info`, the draft after it, and a reversed blank
    // after the text on the slab, all above the rule and the row
    // (`docs/tui.md`, "The input box").
    for x in [3, 4] {
        assert_eq!(buf[(x, 8)].style().fg, Some(Role::Info.color()), "cell {x}");
    }
    assert_eq!(buf[(3, 8)].symbol(), "›");
    assert_eq!(buf[(7, 8)].symbol(), " ");
    assert_eq!(buf[(7, 8)].style().fg, Some(Role::Text.color()));
    assert_eq!(buf[(7, 8)].bg, Role::Surface.color());
    assert!(
        buf[(7, 8)]
            .style()
            .add_modifier
            .contains(ratatui::style::Modifier::REVERSED)
    );
    assert!(
        !buf[(7, 8)]
            .style()
            .add_modifier
            .contains(ratatui::style::Modifier::DIM),
        "no dim marks the cursor"
    );
}

#[test]
fn the_cursor_reverses_the_covered_character() {
    let mut app = typed(80, 12, "hi");
    app.on_edit(crate::keys::Edit::Left);
    let area = Rect::new(0, 0, 80, 12);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    // The caret on `i`: the covered character stays, keeping the draft
    // cell's own colours and inverting them, with no dim (`docs/tui.md`,
    // "The input box"). The taller box lifts the draft two rows above
    // main's.
    assert_eq!(buf[(6, 8)].symbol(), "i");
    assert_eq!(
        buf[(6, 8)].style().fg,
        buf[(5, 8)].style().fg,
        "the covered cell keeps its neighbours' colours"
    );
    assert_eq!(
        buf[(6, 8)].bg,
        buf[(5, 8)].bg,
        "the covered cell keeps its neighbours' colours"
    );
    assert!(
        buf[(6, 8)]
            .style()
            .add_modifier
            .contains(ratatui::style::Modifier::REVERSED),
        "the covered cell inverts"
    );
    assert!(
        !buf[(6, 8)]
            .style()
            .add_modifier
            .contains(ratatui::style::Modifier::DIM),
        "no dim marks the cursor"
    );
}

#[test]
fn the_cursor_draws_over_a_backward_selection() {
    use crate::keys::{Button, Mouse, MouseKind};

    let mut app = typed(80, 12, "hi");
    let area = Rect::new(0, 0, 80, 12);
    let mut buf = Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    // Press past the draft's end, then drag back onto `h`: a backward
    // selection covering the caret's cell. The taller box lifts the
    // draft two rows above main's.
    app.on_select(
        &Mouse {
            kind: MouseKind::Press(Button::Left),
            col: 7,
            row: 8,
        },
        &targets,
    );
    app.on_select(
        &Mouse {
            kind: MouseKind::Drag(Button::Left),
            col: 5,
            row: 8,
        },
        &targets,
    );
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    // The caret's cell draws last, over the selection: the covered `h`
    // stays, reversing whatever the selection painted under it
    // (`docs/tui.md`, "The input box").
    assert_eq!(buf[(5, 8)].symbol(), "h");
    assert!(
        buf[(5, 8)]
            .style()
            .add_modifier
            .contains(ratatui::style::Modifier::REVERSED),
        "the covered cell inverts over the selection"
    );
}

#[test]
fn the_box_fill_covers_empty_and_wrapped_drafts() {
    // Every cell from the ▄ row to the ▀ row is the surface tint edge
    // to edge, past the placeholder or the written text (`docs/tui.md`,
    // "The input box").
    for draft in ["", "hi", &"w".repeat(200)] {
        let app = typed(80, 12, draft);
        let area = Rect::new(0, 0, 80, 12);
        let mut buf = Buffer::empty(area);
        buf.set_style(
            area,
            ratatui::style::Style::new()
                .fg(Role::Text.color())
                .bg(crate::theme::Role::Background.color()),
        );
        crate::view::render(&app, area, &mut buf, None);
        let edge = Role::Surface.color();
        // The box's text rows sit between its edge rows at the bottom.
        let bottom = 11;
        let top = (0..=bottom)
            .rev()
            .find(|y| (0..80).any(|x| buf[(x, *y)].symbol() == "▄"))
            .expect("the top edge");
        assert_eq!(buf[(1, bottom)].symbol(), "▀");
        for y in top + 1..bottom {
            for x in 1..80 {
                assert_eq!(buf[(x, y)].bg, edge, "draft {draft:?} at ({x}, {y})");
            }
        }
        for x in 1..80 {
            assert_eq!(buf[(x, top)].fg, edge, "top edge at {x}");
            assert_eq!(buf[(x, bottom)].fg, edge, "bottom edge at {x}");
        }
        // The cursor marks the caret on the draft's last row, above the
        // rule and the status row: past the end it is a reversed space
        // with the text and slab roles.
        let inner = crate::surface::inset(79);
        let shown = app.input().rows(inner);
        let (cursor_row, cursor_col) = app.input().cursor(inner);
        assert_eq!(cursor_row, shown.len() - 1);
        let y = bottom - 3;
        let x = 3 + cursor_col;
        assert_eq!(buf[(x, y)].symbol(), " ", "draft {draft:?}");
        assert_eq!(
            buf[(x, y)].style().fg,
            Some(Role::Text.color()),
            "draft {draft:?}"
        );
        assert_eq!(buf[(x, y)].bg, Role::Surface.color(), "draft {draft:?}");
        assert!(
            buf[(x, y)]
                .style()
                .add_modifier
                .contains(ratatui::style::Modifier::REVERSED),
            "draft {draft:?}"
        );
    }
}

#[test]
fn the_cursor_hides_with_search_open() {
    let mut app = typed(80, 12, "hi");
    app.on_key(
        crate::keys::Key::CtrlF,
        fakes::clock::FakeClock::new().now(),
    );
    assert!(app.find_bar().is_some());
    let area = Rect::new(0, 0, 80, 12);
    let mut buf = Buffer::empty(area);
    buf.set_style(
        area,
        ratatui::style::Style::new()
            .fg(Role::Text.color())
            .bg(crate::theme::Role::Background.color()),
    );
    crate::view::render(&app, area, &mut buf, None);
    // Typing goes to the search box: the draft shows without a cursor,
    // and the bar's cursor is a reversed blank with no dim
    // (`docs/tui.md`, "The input box").
    let cursors: Vec<_> = buf
        .content
        .iter()
        .filter(|cell| cell.modifier.contains(ratatui::style::Modifier::REVERSED))
        .collect();
    assert_eq!(cursors.len(), 1, "only the bar cursor shows");
    let cursor = cursors[0];
    assert_eq!(cursor.symbol(), " ");
    assert_eq!(cursor.fg, Role::Text.color());
    assert_eq!(cursor.bg, Role::Surface.color());
    assert!(!cursor.modifier.contains(ratatui::style::Modifier::DIM));
}

/// The launch description: `/w`, outside git, default cards.
fn launch() -> crate::home::Launch {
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
        test_value
    }
}

/// An app with home state, attached, at `width` by `height`, holding a
/// preamble naming `model` with `thinking`, `window` and `trigger` and a
/// status naming `workspace` with `tokens` of `window`.
fn row_app(
    width: u16,
    height: u16,
    workspace: &str,
    model: &str,
    thinking: &str,
    tokens: u64,
) -> App {
    let window = 1_000_000;
    let trigger = 400_000;
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home(launch());
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app.set_size(width, height);
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "preamble_built",
        serde_json::json!({
            "reason": "start", "model": model, "context_window": window,
            "trigger_at": trigger, "thinking": thinking,
            "tool_choice": "auto", "cache_lifetime": "5m",
            "system_prompt": "", "tools": [],
        }),
    ));
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "session_status",
        serde_json::json!({
            "name": "one", "workspace": workspace, "project": "-w",
            "state": "idle", "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2},
                "cost": 0.0, "subscription_cost": 0.0},
            "model": model, "delegates": 0, "jobs": 0, "clients": 0,
            "context": {"tokens": tokens, "window": window},
        }),
    ));
    app
}

/// A full-data app at `width` by `height`: workspace `/w/fiber`, model
/// `test/model`, thinking `high`, 268000 of 1000000 with a trigger.
fn full(width: u16, height: u16) -> App {
    row_app(width, height, "/w/fiber", "test/model", "high", 268_000)
}

/// The rule row's index on `screen`: the first row of `─` past the
/// draft's prompt row, past the slab's stripe cell.
fn rule_row(screen: &str) -> usize {
    screen
        .lines()
        .position(|row| {
            let trimmed: String = row
                .chars()
                .filter(|cell| !matches!(cell, ' ' | '▌' | '│'))
                .collect();
            !trimmed.is_empty() && trimmed.chars().all(|cell| cell == '─')
        })
        .expect("a rule row")
}

/// One session envelope for the box's keyboard tests.
fn session_line(session: &str, kind: &str, payload: serde_json::Value) -> crate::link::Line {
    crate::link::Line::Session({
        crate::app::testkit::envelope_with_metadata(
            contract::events::EventKind::from_name(kind),
            contract::SessionId(session.to_owned()),
            0,
            None,
            None,
            None,
            payload.as_object().cloned().unwrap_or_default(),
        )
    })
}

/// The box draws no cursor while each state below holds the keyboard:
/// every other gate stays true, so flipping any `&&` in the cursor
/// test to `||` would show it (`docs/tui.md`, "The input box",
/// "Keys").
#[test]
fn the_cursor_hides_where_the_box_loses_the_keyboard() {
    // Below the floor the box never draws through the screen: drawn
    // directly, no cursor shows.
    let mut floored = App::new(PathBuf::from("/w"));
    floored.set_home({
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
        test_value
    });
    floored.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    floored.set_size(30, 8);
    assert!(floored.chrome().floor_line().is_some());
    let area = Rect::new(0, 0, 30, 8);
    let mut buf = Buffer::empty(area);
    let mut bottom = 8;
    draw(&floored, area, &mut bottom, &mut buf, &mut Vec::new());
    assert!(
        buf.content
            .iter()
            .all(|cell| !cell.modifier.contains(ratatui::style::Modifier::REVERSED))
    );
    // An open approval panel takes the keys: drawn directly, the box
    // keeps its draft but shows no cursor.
    let mut panel = typed(60, 12, "hi");
    panel.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "permission_requested",
        serde_json::json!({"request_id": "r_1", "effects": ["executes"],
            "reversible": true, "step": "review"}),
    ));
    assert!(panel.panel().is_some());
    assert!(panel.focused().is_none());
    let area = Rect::new(0, 0, 60, 12);
    let mut buf = Buffer::empty(area);
    let mut bottom = 12;
    draw(&panel, area, &mut bottom, &mut buf, &mut Vec::new());
    assert!(
        buf.content
            .iter()
            .all(|cell| !cell.modifier.contains(ratatui::style::Modifier::REVERSED))
    );
    // The model picker, the key map screen, the usage view, the
    // repository offer and a focused stop each take the keyboard.
    let mut picker = typed(60, 12, "hi");
    picker.on_key(Key::CtrlL, fakes::clock::FakeClock::new().now());
    assert!(picker.model_picker_open());
    assert!(picker.focused().is_none());
    assert!(!super::cursor_shown(&picker));
    let mut keys = typed(60, 12, "hi");
    keys.open_keys();
    assert!(keys.keys_screen_open());
    assert!(keys.focused().is_none());
    assert!(!super::cursor_shown(&keys));
    let mut usage = App::new(PathBuf::from("/w"));
    usage.set_size(60, 12);
    usage.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    usage.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "turn_started",
        serde_json::json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": "go"}]}]}),
    ));
    usage.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "usage_recorded",
        serde_json::json!({"generation_id": "g_1", "model": "a/b",
            "tokens": {"input": 12, "cache_read": 3,
                "cache_write": {"5m": 4}, "output": 5},
            "input_bytes": 0, "cost": 0.25}),
    ));
    usage.on_edit(Edit::Paste("/usage".to_owned()));
    usage.on_key(Key::Enter, fakes::clock::FakeClock::new().now());
    assert!(usage.session_view_open());
    assert!(usage.focused().is_none());
    assert!(!super::cursor_shown(&usage));
    let mut offer = typed(60, 12, "hi");
    offer.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "repository_code_offered",
        serde_json::json!({"request_id": "r_1", "items": [
            {"kind": "mcp_server", "name": "a", "hash": "h",
                "required": false, "summary": "MCP server: a"}]}),
    ));
    assert!(offer.offer_open());
    assert!(offer.focused().is_none());
    assert!(!super::cursor_shown(&offer));
    // A focused stop takes the keyboard with everything else open.
    let mut focused = typed(60, 12, "hi");
    focused.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "turn_started",
        serde_json::json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": "go"}]}]}),
    ));
    focused.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "text_completed",
        serde_json::json!({"text": "reply"}),
    ));
    focused.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "turn_completed",
        serde_json::json!({"outcome": "completed"}),
    ));
    focused.on_key(Key::BackTab, fakes::clock::FakeClock::new().now());
    assert!(focused.focused().is_some());
    assert!(!super::cursor_shown(&focused));
}

#[test]
fn only_the_first_draft_row_takes_the_prompt_style() {
    // Exactly one operand of the prompt test is false in each case:
    // past the first draft row in a scrolled box, and past the first
    // shown row in a box at the top (`docs/tui.md`, "The input box").
    fn typed_lines(width: u16, height: u16, lines: &[&str]) -> App {
        let mut app = App::new(PathBuf::from("/w"));
        app.set_size(width, height);
        app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
        let now = fakes::clock::FakeClock::new().now();
        for (at, line) in lines.iter().enumerate() {
            if at > 0 {
                app.on_edit(Edit::ShiftEnter);
            }
            for ch in line.chars() {
                app.on_key(Key::Char(ch), now);
            }
        }
        app
    }
    // Six rows in a four-row box: the first shown row is the third
    // draft row, past the prompt, and keeps the default foreground.
    let app = typed_lines(60, 12, &["l1", "l2", "l3", "l4", "l5", "l6"]);
    let area = Rect::new(0, 0, 60, 12);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    // The rule and the status row sit under the draft.
    for x in [2, 3] {
        assert_eq!(buf[(x, 5)].symbol(), " ", "cell {x}");
        assert_eq!(buf[(x, 5)].fg, ratatui::style::Color::Reset, "cell {x}");
    }
    // Two rows at the top: the second shown row is past the prompt.
    let app = typed_lines(60, 12, &["hi", "there"]);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    for x in [2, 3] {
        assert_eq!(buf[(x, 8)].symbol(), " ", "cell {x}");
        assert_eq!(buf[(x, 8)].fg, ratatui::style::Color::Reset, "cell {x}");
    }
}

#[test]
fn edges_at_the_areas_top_row_draw() {
    // Squeezed to one row of room, each edge takes the top row: the
    // row guards keep rows at the area's top.
    let app = typed(60, 12, "hi");
    let area = Rect::new(0, 0, 60, 12);
    for (bottom, edge) in [(1, "▀"), (3, "▄")] {
        let mut buf = Buffer::empty(area);
        let mut bottom = bottom;
        draw(&app, area, &mut bottom, &mut buf, &mut Vec::new());
        assert_eq!(buf[(0, 0)].symbol(), edge, "bottom {bottom}");
    }
}

#[test]
fn the_cursor_sits_in_the_same_column_as_without_edges() {
    // No edges fit a body of 2; they draw in a body of 11. The column
    // counts the stripe and gap in both.
    let app = typed(60, 12, "hi");
    let (_, edged) = super::cursor_row(&app, 60, 11);
    let (_, plain) = super::cursor_row(&app, 60, 2);
    assert_eq!((edged, plain), (6, 6));
}

#[test]
fn a_screen_too_short_for_the_edges_keeps_the_input_row() {
    // One draft row: the edges draw only when the row plus 2 fits, and
    // the rule with the status row only when the draft, both edges and
    // both fit. Cut short, the box keeps the draft with its edges, and
    // the chrome sheds first (`docs/tui.md`, "The input box").
    for (height, edges) in [(1, false), (2, false), (3, true), (5, true)] {
        let app = typed(20, height, "hi");
        let area = Rect::new(0, 0, 20, height);
        let mut buf = Buffer::empty(area);
        let mut bottom = height;
        draw(&app, area, &mut bottom, &mut buf, &mut Vec::new());
        let edge = Role::Surface.color();
        let text = (0..height).find(|y| (0..20).any(|x| buf[(x, *y)].symbol() == "h"));
        // The rule and the row take two rows under the draft: five rows
        // hold the draft, both edges and both.
        let chrome = height >= 5;
        assert_eq!(
            text,
            Some(height.saturating_sub(if !edges {
                1
            } else if !chrome {
                2
            } else {
                4
            }))
        );
        let edge_rows = if !edges {
            Vec::new()
        } else if !chrome {
            vec![height.saturating_sub(3), height.saturating_sub(1)]
        } else {
            vec![height.saturating_sub(5), height.saturating_sub(1)]
        };
        for y in 0..height {
            for x in 0..20 {
                assert_eq!(
                    buf[(x, y)].fg == edge,
                    edge_rows.contains(&y),
                    "height {height}, column {x}, row {y}"
                );
            }
        }
    }
}

#[test]
fn the_cursor_counts_the_bottom_edge_only_where_it_draws() {
    let app = typed(60, 12, "hi");
    // One draft row: no edges fit a body of 2, two fit a body of 5,
    // with the rule and the status row under the draft in both.
    assert_eq!(super::cursor_row(&app, 60, 2), (3, 6));
    assert_eq!(super::cursor_row(&app, 60, 5), (4, 6));
}

#[test]
fn the_box_rows_start_past_the_stripe_and_gap() {
    // The draft wraps past the stripe and gap: `▌`, a space, `› `, then
    // the draft (`docs/tui.md`, "Look", "The input box").
    let app = typed(60, 12, "hi");
    let area = Rect::new(0, 0, 60, 12);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    assert_eq!(buf[(1, 8)].symbol(), "▌");
    assert_eq!(buf[(1, 8)].fg, Role::Accent.color());
    assert_eq!(buf[(1, 8)].bg, Role::Surface.color());
    assert_eq!(buf[(2, 8)].symbol(), " ");
    assert_eq!(buf[(2, 8)].bg, Role::Surface.color());
    assert_eq!(buf[(3, 8)].symbol(), "›");
    let row: String = (1..7).map(|x| buf[(x, 8)].symbol().to_owned()).collect();
    assert_eq!(row, "▌ › hi");
}

#[test]
fn the_box_follows_its_area_x() {
    // Beside a rail the box starts at the area's x: stripe, gap and text
    // shift together, and no cell outside the area changes.
    let app = typed(40, 6, "hi");
    let area = Rect::new(5, 0, 40, 6);
    let mut buf = Buffer::empty(Rect::new(0, 0, 50, 6));
    let mut bottom = 6;
    draw(&app, area, &mut bottom, &mut buf, &mut Vec::new());
    // The rule and the status row sit under the draft.
    assert_eq!(buf[(5, 2)].symbol(), "▌");
    assert_eq!(buf[(7, 2)].symbol(), "›");
    for x in 5..45 {
        assert_eq!(buf[(x, 1)].symbol(), "▄", "top edge at {x}");
        assert_eq!(buf[(x, 5)].symbol(), "▀", "bottom edge at {x}");
    }
    for y in 0..6 {
        for x in (0..5).chain(45..50) {
            assert_eq!(buf[(x, y)].symbol(), " ", "({x}, {y})");
        }
    }
}

#[test]
fn a_box_three_columns_wide_has_its_stripe_and_two_has_none() {
    // Below three columns there is no stripe and the text keeps the
    // width (`docs/tui.md`, "Look").
    for (width, striped, prompt_x) in [(3, true, 2), (2, false, 0)] {
        let app = typed(width, 8, "h");
        let area = Rect::new(0, 0, width, 8);
        let mut buf = Buffer::empty(area);
        let mut bottom = 8;
        draw(&app, area, &mut bottom, &mut buf, &mut Vec::new());
        let stripes = buf
            .content
            .iter()
            .filter(|cell| cell.symbol() == "▌")
            .count();
        assert_eq!(stripes > 0, striped, "width {width}");
        let prompt = buf
            .content
            .iter()
            .position(|cell| cell.symbol() == "›")
            .map(|index| index % usize::from(width));
        assert_eq!(prompt, Some(prompt_x), "width {width}");
    }
}

#[test]
fn a_token_target_starts_past_the_stripe() {
    use crate::keys::Edit;
    use crate::mouse::TargetId;

    let mut app = typed(40, 6, "see ");
    let pasted: Vec<String> = (1..=12).map(|n| format!("line {n}")).collect();
    app.on_edit(Edit::Paste(pasted.join("\n")));
    let area = Rect::new(5, 0, 40, 6);
    let mut buf = Buffer::empty(Rect::new(0, 0, 50, 6));
    let mut bottom = 6;
    let mut targets = Vec::new();
    draw(&app, area, &mut bottom, &mut buf, &mut targets);
    // "see " is four columns past the `> ` prompt, itself past the
    // stripe and gap.
    let token = targets
        .iter()
        .find(|target| matches!(target.id, TargetId::Token(1)))
        .expect("a token target");
    assert_eq!(token.rect.x, 5 + 2 + 6);
    // The rule and the status row sit under the draft.
    assert_eq!(token.rect.y, 2);
    assert!(token.rect.right() <= 5 + 40, "{:?}", token.rect);
}

#[test]
fn the_cursor_column_counts_the_stripe_and_gap() {
    let app = typed(60, 12, "hi");
    // The rule and the status row sit under the draft.
    assert_eq!(super::cursor_row(&app, 60, 11), (4, 6));
    let narrow = typed(2, 12, "hi");
    assert_eq!(super::cursor_row(&narrow, 2, 11), (4, 2));
}

/// The NO_COLOR look: every role paints to the terminal's default.
fn no_color_look() -> crate::look::Look {
    let (look, notice) = crate::look::Look::new(crate::look::ThemeSetting::Dark, &|name: &str| {
        (name == "NO_COLOR").then(|| "1".to_owned())
    });
    assert_eq!(notice, None);
    look
}

/// The input box drawn and painted without colour, with its targets and
/// the box's top-edge row.
fn no_color_drawn(app: &App, area: Rect) -> (Buffer, Vec<crate::mouse::Target>, u16) {
    crate::surface::init(&|name: &str| (name == "NO_COLOR").then(|| "1".to_owned()));
    let mut buf = Buffer::empty(area);
    let mut bottom = area.bottom();
    let mut targets = Vec::new();
    let top = draw(app, area, &mut bottom, &mut buf, &mut targets);
    no_color_look().paint(&mut buf);
    (buf, targets, top)
}

/// An app `width` by `height` with two queued steering rows.
fn queued(width: u16, height: u16) -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_size(width, height.max(10));
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "turn_started",
        serde_json::json!({"input": [{
            "type": "message",
            "source": "driver",
            "content": [{"type": "text", "text": "hi"}],
        }]}),
    ));
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "steering_queue",
        serde_json::json!({"messages": [
            {"content": [{"type": "text", "text": "use the parser"}], "source": "driver", "command_id": "c_1"},
            {"content": [{"type": "text", "text": "and test it"}], "source": "driver"},
        ]}),
    ));
    app
}

#[test]
fn no_color_draws_the_editing_hint_inside_the_sides() {
    // While a queued message is edited the hint ends at the box's
    // right end, dim, never covering the draft, the caret or the
    // borders (`docs/tui.md`, "Steering").
    let hint = "editing a queued message · Enter amends · ⌥X drops · Esc stops";
    let mut app = queued(80, 12);
    app.select_steering(0);
    // One step left: the caret leaves the hint's first cell free.
    app.on_edit(crate::keys::Edit::Left);
    let area = Rect::new(0, 0, 80, 12);
    let (buf, _, _) = no_color_drawn(&app, area);
    let y = (0..12)
        .find(|y| {
            (0..80)
                .map(|x| buf[(x, *y)].symbol().to_owned())
                .collect::<String>()
                .contains("Esc stops")
        })
        .expect("the hint row");
    // Right-aligned, ending at the last interior column.
    let start = 79 - u16::try_from(crate::format::width(hint)).expect("hint width");
    let mut x = start;
    for ch in hint.chars() {
        let wide = u16::try_from(crate::format::width(&ch.to_string())).expect("char width");
        assert_eq!(buf[(x, y)].symbol(), ch.to_string().as_str(), "cell {x}");
        x = x.saturating_add(wide.max(1));
    }
    assert_eq!(x, 79);
    // The draft, the caret and both sides keep their cells: the caret
    // keeps its covered `r`, drawn by the cursor.
    assert_eq!(buf[(1, y)].symbol(), "›");
    assert_eq!(buf[(16, y)].symbol(), "r");
    assert_eq!(buf[(0, y)].symbol(), "│");
    assert_eq!(buf[(79, y)].symbol(), "│");
}

#[test]
fn no_color_clips_the_editing_hint_before_the_side() {
    // Eight columns with the draft cleared: the hint starts at the
    // first free cell and never reaches the box's right side, which
    // keeps its column (`docs/tui.md`, "Steering").
    let mut app = queued(8, 12);
    app.select_steering(0);
    let now = fakes::clock::FakeClock::new().now();
    for _ in 0..14 {
        app.on_key(Key::Backspace, now);
    }
    assert_eq!(app.input().expand(), "");
    // The floor hides the cursor below 40 columns; the area, not the
    // app's size, sets the box's width.
    app.set_size(40, 12);
    let area = Rect::new(0, 0, 8, 12);
    let (buf, _, _) = no_color_drawn(&app, area);
    let y = (0..12)
        .find(|y| buf[(1, *y)].symbol() == "›")
        .expect("the text row");
    // Past the prompt: the caret keeps its cell, the hint takes the
    // free cells after it, and the side keeps its column.
    let row: String = (0..8).map(|x| buf[(x, y)].symbol().to_owned()).collect();
    assert_eq!(row, "│›  ing│");
    assert_eq!(buf[(7, y)].symbol(), "│");
    assert_eq!(buf[(0, y)].symbol(), "│");
}

#[test]
fn no_color_boxes_the_input_box_around_the_draft() {
    use ratatui::style::{Color, Modifier};
    let app = typed(40, 6, "hi");
    let area = Rect::new(0, 0, 40, 6);
    let (buf, _, _) = no_color_drawn(&app, area);
    // One draft row: the box is five rows at the bottom, as with
    // colour but thin, with the rule and the status row under it.
    for x in 0..40 {
        let top = &buf[(x, 1)];
        assert_eq!(
            top.symbol(),
            if x == 0 {
                "┌"
            } else if x == 39 {
                "┐"
            } else {
                "─"
            }
        );
        assert_eq!((top.fg, top.bg), (Color::Reset, Color::Reset));
        assert_eq!(top.modifier, Modifier::DIM);
        let bottom = &buf[(x, 5)];
        assert_eq!(
            bottom.symbol(),
            if x == 0 {
                "└"
            } else if x == 39 {
                "┘"
            } else {
                "─"
            }
        );
        assert_eq!(bottom.modifier, Modifier::DIM);
    }
    // The text row sits between │ sides: the prompt and draft one
    // column in, the final text character surviving before the side.
    assert_eq!(buf[(0, 2)].symbol(), "│");
    assert_eq!(buf[(39, 2)].symbol(), "│");
    assert_eq!(buf[(1, 2)].symbol(), "›");
    assert_eq!(buf[(2, 2)].symbol(), " ");
    assert_eq!(buf[(3, 2)].symbol(), "h");
    assert_eq!(buf[(4, 2)].symbol(), "i");
    // The drawn cursor sits on the interior's last draft cell, never on
    // a border.
    assert_eq!(buf[(5, 2)].symbol(), " ");
    assert!(
        buf[(5, 2)]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED)
    );
    for y in 1..=5 {
        for x in 0..40 {
            assert_eq!(
                (buf[(x, y)].fg, buf[(x, y)].bg),
                (Color::Reset, Color::Reset),
                "({x}, {y})"
            );
        }
    }
}

#[test]
fn no_color_wraps_a_full_width_draft_inside_the_sides() {
    // A draft filling the interior but one: the caret takes the last
    // interior cell, and the side keeps its column. The prompt is the
    // renderer's own first two cells. The box fills the conversation
    // column, so the wrap and the draw agree.
    let column = typed(40, 12, "")
        .chrome()
        .layout()
        .map_or(Rect::new(0, 0, 40, 12), |layout| layout.column());
    let area = Rect::new(column.x, 0, column.width, 12);
    let inner = usize::from(crate::surface::inset(area.width));
    let digits = |n: usize| -> String {
        (0..n)
            .map(|i| char::from(b'0' + u8::try_from(i % 10).unwrap_or(0)))
            .collect()
    };
    let (left, right) = (area.x, area.right() - 1);
    let app = typed(40, 12, &digits(inner - 3));
    let (buf, _, top) = no_color_drawn(&app, area);
    // The rule and the status row sit under the draft.
    let row = top + 1;
    assert_eq!(buf[(left, row)].symbol(), "│");
    assert_eq!(buf[(right, row)].symbol(), "│");
    assert_eq!(buf[(left + 1, row)].symbol(), "›");
    let last = digits(inner - 3)
        .pop()
        .map(String::from)
        .unwrap_or_default();
    assert_eq!(buf[(right - 2, row)].symbol(), last.as_str());
    assert_eq!(buf[(right - 1, row)].symbol(), " ");
    assert!(
        buf[(right - 1, row)]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED)
    );
    // A draft past the interior wraps at the boxed width: the overflow
    // row draws above, between the same sides.
    let long = typed(40, 12, &digits(inner - 2));
    let (wide, _, top) = no_color_drawn(&long, area);
    let first: String = (left..=right)
        .map(|x| wide[(x, top + 1)].symbol())
        .collect();
    let second: String = (left..=right)
        .map(|x| wide[(x, top + 2)].symbol())
        .collect();
    assert_eq!(first, format!("│› {}│", digits(inner - 2)));
    assert_eq!(second, format!("│   {}│", " ".repeat(inner - 3)));
}

#[test]
fn no_color_token_targets_keep_clear_of_the_borders() {
    use crate::keys::Edit;
    use crate::mouse::TargetId;

    let mut app = typed(40, 6, "see ");
    let pasted: Vec<String> = (1..=12).map(|n| format!("line {n}")).collect();
    app.on_edit(Edit::Paste(pasted.join("\n")));
    let area = Rect::new(5, 0, 40, 6);
    let (buf, targets, _) = no_color_drawn(&app, area);
    let token = targets
        .iter()
        .find(|target| matches!(target.id, TargetId::Token(1)))
        .expect("a token target");
    // Past the prompt, one column in from the colour columns: the text
    // rect starts at the box's left side plus one.
    assert_eq!(token.rect.x, 5 + 1 + 6);
    assert!(token.rect.right() < 5 + 40, "{token:?}");
    // The final text character survives beside the right side.
    let y = token.rect.y;
    assert_eq!(buf[(5 + 40 - 1, y)].symbol(), "│");
}

#[test]
fn no_color_cursor_column_counts_one_side() {
    crate::surface::init(&|name: &str| (name == "NO_COLOR").then(|| "1".to_owned()));
    let app = typed(60, 12, "hi");
    // The text sits one column in, past the box's left side.
    // The rule and the status row sit under the draft.
    assert_eq!(super::cursor_row(&app, 60, 11), (4, 5));
    // Too narrow for two sides plus text: the text-first fallback keeps
    // the colour columns.
    let narrow = typed(2, 12, "hi");
    assert_eq!(super::cursor_row(&narrow, 2, 11), (4, 2));
}

#[test]
fn an_open_search_panel_reserves_no_rows() {
    let mut open = typed(80, 12, "hi");
    let now = fakes::clock::FakeClock::new().now();
    open.on_key(Key::CtrlR, now);
    assert!(open.completions().is_some());
    let closed = typed(80, 12, "hi");
    let area = Rect::new(0, 0, 80, 12);
    let mut buf = Buffer::empty(area);
    let mut bottom = area.bottom();
    let top = draw(&open, area, &mut bottom, &mut buf, &mut Vec::new());
    let mut plain = Buffer::empty(area);
    let mut bottomed = area.bottom();
    let topped = draw(&closed, area, &mut bottomed, &mut plain, &mut Vec::new());
    assert_eq!((top, bottom), (topped, bottomed));
}

/// An attached app `width` by `height` with one live session, home set
/// so the rail lays out, and `draft` typed.
fn with_card(width: u16, height: u16) -> App {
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
        test_value.rail_share = 15.0;
        test_value.panel_share = 21.0;
        test_value
    });
    app.set_size(width, height);
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app.on_line(crate::app::testkit::status("s_aaaaaaaaaaaaaaaa"));
    app
}

/// Types `draft` into the box.
fn type_draft(app: &mut App, draft: &str) {
    let now = fakes::clock::FakeClock::new().now();
    for ch in draft.chars() {
        app.on_key(Key::Char(ch), now);
    }
}

/// The box prompt's cell: the \u{203a} in the bottom five rows, above
/// the rule and the status row.
fn box_prompt(buf: &Buffer, area: Rect) -> (u16, u16) {
    for y in area.bottom().saturating_sub(5)..area.bottom() {
        for x in area.left()..area.right() {
            if buf[(x, y)].symbol() == "\u{203a}" {
                return (x, y);
            }
        }
    }
    panic!("a box prompt")
}

/// Presses ← through the bindings.
fn press_left(app: &mut App) {
    let now = fakes::clock::FakeClock::new().now();
    app.on_press(
        Stroke {
            code: Code::Left,
            mods: Mods::NONE,
        },
        now,
    );
}

#[test]
fn the_box_goes_muted_and_dim_while_the_rail_is_focused() {
    use ratatui::style::Modifier;
    let mut app = with_card(200, 40);
    press_left(&mut app);
    assert!(app.rail_state().focused().is_some());
    // Typing into the box keeps the rail's focus.
    type_draft(&mut app, "hi");
    assert!(app.rail_state().focused().is_some());
    let area = Rect::new(0, 0, 200, 40);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let (x, y) = box_prompt(&buf, area);
    assert_eq!(buf[(x.saturating_sub(2), y)].symbol(), "▌");
    assert_eq!(
        buf[(x.saturating_sub(2), y)].fg,
        Role::Muted.color(),
        "the stripe"
    );
    assert!(buf[(x, y)].modifier.contains(Modifier::DIM), "the prompt");
    assert_eq!(buf[(x.saturating_add(2), y)].symbol(), "h");
    assert!(
        buf[(x.saturating_add(2), y)]
            .modifier
            .contains(Modifier::DIM),
        "the text"
    );
}

#[test]
fn the_box_keeps_its_accent_stripe_without_focus() {
    use ratatui::style::Modifier;
    let mut app = with_card(200, 40);
    type_draft(&mut app, "hi");
    assert_eq!(app.rail_state().focused(), None);
    let area = Rect::new(0, 0, 200, 40);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let (x, y) = box_prompt(&buf, area);
    assert_eq!(buf[(x.saturating_sub(2), y)].symbol(), "▌");
    assert_eq!(
        buf[(x.saturating_sub(2), y)].fg,
        Role::Accent.color(),
        "the stripe"
    );
    assert!(
        !buf[(x.saturating_add(2), y)]
            .modifier
            .contains(Modifier::DIM),
        "the text"
    );
}

#[test]
fn no_color_the_text_stays_dim_while_the_rail_is_focused() {
    use ratatui::style::Modifier;
    let mut app = with_card(200, 40);
    press_left(&mut app);
    assert!(app.rail_state().focused().is_some());
    type_draft(&mut app, "hi");
    assert!(app.rail_state().focused().is_some());
    let area = Rect::new(0, 0, 200, 40);
    let (buf, _, _) = no_color_drawn(&app, area);
    let (x, y) = box_prompt(&buf, area);
    let mut text = 0;
    for at in x..area.right() {
        if buf[(at, y)].symbol() == "h" || buf[(at, y)].symbol() == "i" {
            assert!(
                buf[(at, y)].modifier.contains(Modifier::DIM),
                "the text at {at}"
            );
            text += 1;
        }
    }
    assert_eq!(text, 2, "the draft");
}

/// The attached session every item fixture opens.
const ITEM_SESSION: &str = "s_aaaaaaaaaaaaaaaa";
/// One delegate session.
const ITEM_DELEGATE: &str = "s_dddddddddddddddd";

/// An app on home at 80x24, drawing the default cards.
fn item_home() -> App {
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
        test_value.rail_share = 15.0;
        test_value.panel_share = 21.0;
        test_value.panel_cards = ["session", "changed_files", "delegates", "jobs", "quota"]
            .map(str::to_owned)
            .to_vec();
        test_value
    });
    app.set_size(80, 24);
    app
}

/// A live `session_status` for `session`, merged over the defaults.
fn item_live(session: &str, state: serde_json::Value) -> crate::link::Line {
    let mut payload = serde_json::json!({
        "name": "fix the parser", "workspace": "/w", "project": "-w",
        "started": 0, "calls": 0, "since": 0,
        "spend": {"tokens": {"input": 1, "cache_read": 0,
            "cache_write": {}, "output": 2},
            "cost": 0.0, "subscription_cost": 0.0},
        "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
    });
    for (key, value) in state.as_object().cloned().unwrap_or_default() {
        payload[key] = value;
    }
    session_line(session, "session_status", payload)
}

/// Links the app and opens the attached session through home.
fn item_opened(app: &mut App) {
    use contract::SessionId;
    let lines: Vec<serde_json::Value> = app
        .on_line(crate::link::Line::Hub(contract::HubLine {
            kind: contract::HubEventKind::HubHello,
            ts: 0,
            schema_version: contract::SCHEMA_VERSION,
            payload: serde_json::Map::new(),
        }))
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}")))
        .collect();
    assert_eq!(lines.len(), 2);
    app.on_line(item_live(
        ITEM_SESSION,
        serde_json::json!({"state": "streaming"}),
    ));
    let key = app
        .home_screen()
        .map(|screen| {
            crate::home::home_test_rows(&screen)
                .into_iter()
                .map(|(key, _)| key)
                .collect::<Vec<_>>()
        })
        .and_then(|keys| keys.into_iter().next())
        .unwrap_or_else(|| panic!("a row"));
    let out: Vec<serde_json::Value> = match app
        .on_click(crate::mouse::TargetId::Home(crate::home::Spot::Entry(key)))
    {
        crate::app::Effect::Send(lines) => lines
            .iter()
            .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}")))
            .collect(),
        crate::app::Effect::SendTracked(sents) => sents
            .iter()
            .map(|sent| {
                let line = &sent.line;
                serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}"))
            })
            .collect(),
        crate::app::Effect::None
        | crate::app::Effect::Quit
        | crate::app::Effect::ListFiles
        | crate::app::Effect::FindPause { .. }
        | crate::app::Effect::Search { .. }
        | crate::app::Effect::Editor { .. }
        | crate::app::Effect::ExitTracked(_)
        | crate::app::Effect::Copy(_)
        | crate::app::Effect::OpenLink(_)
        | crate::app::Effect::OpenFile(_)
        | crate::app::Effect::ReadImage(_)
        | crate::app::Effect::Feedback { .. } => panic!("opening sends"),
    };
    let id = out
        .iter()
        .rfind(|line| line["command"] == "subscribe")
        .and_then(|line| line["id"].as_str())
        .unwrap_or_else(|| panic!("a subscribe"))
        .to_owned();
    let mut payload = serde_json::Map::new();
    payload.insert(
        "command_id".to_owned(),
        serde_json::Value::String(id.clone()),
    );
    app.on_line(crate::link::Line::Session({
        crate::app::testkit::envelope_with_metadata(
            contract::events::EventKind::CommandAccepted,
            SessionId(ITEM_SESSION.to_owned()),
            0,
            None,
            None,
            None,
            payload.clone(),
        )
    }));
    let line = app.take_raise().unwrap_or_else(|| panic!("a raise"));
    let raise: serde_json::Value =
        serde_json::from_str(&line).unwrap_or_else(|err| panic!("{line}: {err}"));
    let raise_id = raise["id"]
        .as_str()
        .unwrap_or_else(|| panic!("a raise id"))
        .to_owned();
    payload.insert("command_id".to_owned(), serde_json::Value::String(raise_id));
    app.on_line(crate::link::Line::Session({
        crate::app::testkit::envelope_with_metadata(
            contract::events::EventKind::CommandAccepted,
            SessionId(ITEM_SESSION.to_owned()),
            0,
            None,
            None,
            None,
            payload,
        )
    }));
}

/// Folds a Fiber delegate as `j_1`.
fn fold_delegate(app: &mut App) {
    app.on_line(session_line(
        ITEM_SESSION,
        "job_started",
        serde_json::json!({"job_id": "j_1", "description": "review the parser",
            "output_path": "/tmp/out"}),
    ));
    app.on_line(session_line(
        ITEM_SESSION,
        "delegate_started",
        serde_json::json!({"job_id": "j_1",
            "delegate_session_id": ITEM_DELEGATE,
            "harness": "fiber", "model": "test/model", "workspace": "/w"}),
    ));
}

/// Folds a plain job as `j_2`.
fn fold_job(app: &mut App) {
    app.on_line(session_line(
        ITEM_SESSION,
        "job_started",
        serde_json::json!({"job_id": "j_2", "description": "build the workspace",
            "output_path": "/tmp/out"}),
    ));
}

/// Opens `j_1`'s delegate view through the panel.
fn open_delegate(app: &mut App) {
    use crate::mouse::TargetId;
    let serial = app
        .serial_of_job(&contract::JobId("j_1".to_owned()))
        .unwrap_or_else(|| panic!("a serial"));
    let _ = app.on_click(TargetId::Panel(crate::app::panel::Spot::Delegate(serial)));
    assert!(app.item_open());
}

/// Opens `j_2`'s job view through the panel.
fn open_job(app: &mut App) {
    use crate::mouse::TargetId;
    let serial = app
        .serial_of_job(&contract::JobId("j_2".to_owned()))
        .unwrap_or_else(|| panic!("a serial"));
    let _ = app.on_click(TargetId::Panel(crate::app::panel::Spot::Job(serial)));
    assert!(app.item_open());
}

/// The buffer's row holding `needle`.
fn hint_row(buf: &Buffer, needle: &str) -> u16 {
    crate::view::text(buf)
        .lines()
        .enumerate()
        .find_map(|(y, row)| {
            row.contains(needle)
                .then(|| u16::try_from(y).unwrap_or(u16::MAX))
        })
        .unwrap_or_else(|| panic!("a row with {needle}"))
}

/// The hint's cells are dim and never cover the caret.
fn assert_hint(buf: &Buffer, y: u16, hint: &str) {
    let start = 80u16.saturating_sub(u16::try_from(crate::format::width(hint)).unwrap_or(u16::MAX));
    let caret = (0..80)
        .find(|x| {
            buf[(*x, y)]
                .modifier
                .contains(ratatui::style::Modifier::REVERSED)
        })
        .unwrap_or_else(|| panic!("the caret"));
    assert_eq!(buf[(caret, y)].symbol(), " ");
    assert!(caret < start, "the hint never covers the caret");
    let mut x = start;
    for ch in hint.chars() {
        let wide = u16::try_from(crate::format::width(&ch.to_string())).unwrap_or(1);
        assert_eq!(buf[(x, y)].symbol(), ch.to_string().as_str(), "cell {x}");
        assert_eq!(buf[(x, y)].fg, Role::Muted.color(), "dim hint {x}");
        x = x.saturating_add(wide.max(1));
    }
}

#[test]
fn delegate_view_hints_that_steering_goes_to_the_delegate() {
    let mut app = item_home();
    item_opened(&mut app);
    fold_delegate(&mut app);
    open_delegate(&mut app);
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let hint = "steering goes to ◆ review the parser";
    let y = hint_row(&buf, hint);
    // The box's last text row carries the hint at its right end.
    assert!(
        crate::view::text(&buf)
            .lines()
            .nth(usize::from(y))
            .unwrap_or_default()
            .trim_end()
            .ends_with(hint),
        "the hint ends the row"
    );
    assert_hint(&buf, y, hint);
}

#[test]
fn job_view_hints_to_type_into_the_job() {
    let mut app = item_home();
    item_opened(&mut app);
    fold_job(&mut app);
    open_job(&mut app);
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let hint = "type into the job";
    let y = hint_row(&buf, hint);
    assert!(
        crate::view::text(&buf)
            .lines()
            .nth(usize::from(y))
            .unwrap_or_default()
            .trim_end()
            .ends_with(hint),
        "the hint ends the row"
    );
    assert_hint(&buf, y, hint);
}

#[test]
fn a_non_empty_draft_draws_no_item_hint() {
    let mut app = item_home();
    item_opened(&mut app);
    fold_delegate(&mut app);
    open_delegate(&mut app);
    type_draft(&mut app, "hi");
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let text = crate::view::text(&buf);
    assert!(
        !text.lines().any(|row| row.contains("steering goes to")),
        "no delegate hint with a draft"
    );
    assert!(
        !text.lines().any(|row| row.contains("type into the job")),
        "no job hint with a draft"
    );
}

#[test]
fn an_edit_selection_draws_the_editing_hint_in_an_item_view() {
    let mut app = item_home();
    item_opened(&mut app);
    fold_delegate(&mut app);
    open_delegate(&mut app);
    app.on_line(session_line(
        ITEM_DELEGATE,
        "steering_queue",
        serde_json::json!({"messages": [
            {"content": [{"type": "text", "text": "use the parser"}], "source": "driver", "command_id": "c_1"},
        ]}),
    ));
    app.select_steering(0);
    assert!(app.steering_selected().is_some());
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let text = crate::view::text(&buf);
    assert!(
        text.lines().any(|row| row.contains("queued message")),
        "the editing hint wins"
    );
    assert!(
        !text.lines().any(|row| row.contains("steering goes to")),
        "no item hint while editing"
    );
}

#[test]
fn no_item_view_draws_no_item_hint() {
    let app = typed(80, 24, "");
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let text = crate::view::text(&buf);
    assert!(
        !text.lines().any(|row| row.contains("steering goes to")),
        "no delegate hint outside an item view"
    );
    assert!(
        !text.lines().any(|row| row.contains("type into the job")),
        "no job hint outside an item view"
    );
}

#[test]
fn steering_selected_hides_the_item_hint_itself() {
    let mut app = item_home();
    item_opened(&mut app);
    fold_delegate(&mut app);
    open_delegate(&mut app);
    app.on_line(session_line(
        ITEM_DELEGATE,
        "steering_queue",
        serde_json::json!({"messages": [
            {"content": [{"type": "text", "text": "use the parser"}], "source": "driver", "command_id": "c_1"},
        ]}),
    ));
    app.select_steering(0);
    assert!(app.steering_selected().is_some());
    // Selecting loads the row's text, so clear it with Backspace: that
    // empties the draft while the selection stays, isolating the first
    // `||`'s steering arm (`!open` false, draft empty).
    let now = fakes::clock::FakeClock::new().now();
    while !app.input().expand().is_empty() {
        app.on_key(Key::Backspace, now);
    }
    assert!(
        app.steering_selected().is_some(),
        "the selection survives clearing the draft"
    );
    assert!(app.input().expand().is_empty(), "the draft is empty");
    assert!(app.item_open());
    assert!(app.item_view().is_some());
    // The first `||` matters alone here: not-open is false, the draft
    // is empty and the item view exists, so only steering hides the
    // hint. The draw keeps the editing hint, but the guard itself must
    // already be `None`.
    assert_eq!(super::item_hint(&app), None);
}

/// The status row at a fitting width: the working directory and the
/// permission mode on the left, the model, the thinking level and the
/// ctx segment right-aligned, each side joined by a dim `  │  ` with at
/// least two columns between them (`docs/tui.md`, "The input box").
#[test]
fn the_status_row_holds_both_sides_with_a_dim_joiner() {
    let app = full(100, 30);
    let area = Rect::new(0, 0, 100, 30);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let shown = crate::view::text(&buf);
    let y = u16::try_from(rule_row(&shown) + 1).expect("a row under the rule");
    let column = app
        .chrome()
        .layout()
        .map(|layout| layout.column())
        .expect("a column");
    let left = "/w/fiber  │  auto";
    let right = "test/model high  │  ctx ▆▆▆▆▆▆▆▆ 268k · 26%";
    // The left side starts in the stripe's next column; the right side
    // ends one column short of the slab's edge.
    let start = usize::from(column.x.saturating_add(1));
    let end = usize::from(column.right().saturating_sub(1));
    let row: String = (start..end)
        .map(|x| {
            buf[(u16::try_from(x).expect("a cell"), y)]
                .symbol()
                .to_owned()
        })
        .collect();
    assert!(row.starts_with(left), "{row:?}");
    assert!(row.ends_with(right), "{row:?}");
    // The two sides keep at least two columns between them.
    let middle = &row[left.len()..row.len() - right.len()];
    assert!(middle.chars().all(|cell| cell == ' '), "{row:?}");
    assert!(crate::format::width(middle) >= 2, "{row:?}");
    // The row says nothing about compaction: the compaction point lives in
    // the Session status card and the context breakdown.
    assert!(!row.contains("compaction"), "{row:?}");
}

/// The rule above the status row: `─` in `rule` from the stripe's next
/// column to one column short of the slab's right edge
/// (`docs/tui.md`, "The input box").
#[test]
fn the_rule_sits_above_the_row_in_rule() {
    let app = full(100, 30);
    let area = Rect::new(0, 0, 100, 30);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let shown = crate::view::text(&buf);
    let at = rule_row(&shown);
    let y = u16::try_from(at).expect("a rule row");
    let column = app
        .chrome()
        .layout()
        .map(|layout| layout.column())
        .expect("a column");
    let start = column.x.saturating_add(1);
    let end = column.right().saturating_sub(1);
    for x in column.x..column.right() {
        let cell = &buf[(x, y)];
        if x >= start && x < end {
            assert_eq!(cell.symbol(), "─", "rule cell {x}");
            assert_eq!(cell.fg, Role::Rule.color(), "rule cell {x}");
        } else {
            assert_ne!(cell.symbol(), "─", "no rule past the slab at {x}");
        }
    }
}

/// The row's cells between the slab's columns on `buf`'s row `y`.
fn row_cells(buf: &Buffer, app: &App, y: u16) -> String {
    let column = app
        .chrome()
        .layout()
        .map(|layout| layout.column())
        .expect("a column");
    let start = usize::from(column.x.saturating_add(1));
    let end = usize::from(column.right().saturating_sub(1));
    (start..end)
        .map(|x| {
            buf[(u16::try_from(x).expect("a cell"), y)]
                .symbol()
                .to_owned()
        })
        .collect()
}

/// The working directory is cut from the left at a `/`, keeping its last
/// component whole when it fits (`docs/tui.md`, "The input box"). The exact
/// fit shows the full directory; longer paths keep the last component behind
/// an ellipsis, while the right side stays whole.
#[test]
fn the_working_directory_is_cut_from_the_left_first() {
    // At 100x30 the rail and the panel hide, leaving a one-column grip:
    // the column is 99 wide, the row 97.
    let probe = full(100, 30);
    let column = probe
        .chrome()
        .layout()
        .map(|layout| layout.column())
        .expect("a column");
    assert_eq!((column.x, column.width), (1, 99));
    let avail = usize::from(column.width) - 2;
    // The exact fit shows the full directory. Longer paths keep the
    // final component whole behind an ellipsis.
    let head = "w".repeat(avail - 60);
    let right = "test/model high  │  ctx ▆▆▆▆▆▆▆▆ 268k · 26%";
    assert_eq!(crate::format::width(right), 43);
    for (ws, left) in [
        (format!("{head}/fiber"), format!("{head}/fiber  │  auto")),
        (format!("w{head}/fiber"), "…/fiber  │  auto".to_owned()),
        (
            format!("{head}/longer/repos/fiber"),
            "…/longer/repos/fiber  │  auto".to_owned(),
        ),
    ] {
        let app = row_app(100, 30, &ws, "test/model", "high", 268_000);
        let area = Rect::new(0, 0, 100, 30);
        let mut buf = Buffer::empty(area);
        crate::view::render(&app, area, &mut buf, None);
        let shown = crate::view::text(&buf);
        let y = u16::try_from(rule_row(&shown) + 1).expect("a row under the rule");
        let row = row_cells(&buf, &app, y);
        assert!(row.starts_with(&left), "{row:?} for {ws:?}");
        assert!(row.ends_with(right), "{row:?} for {ws:?}");
        assert_eq!(crate::format::width(&row), avail, "{row:?} for {ws:?}");
    }
}

/// Past the working directory the left side is cut at its right end:
/// at columns 48 through 51 the room leaves one through four cells,
/// while the right side stays whole (`docs/tui.md`, "The input box").
#[test]
fn the_left_side_is_cut_at_its_right_end() {
    let right = "test/model high  │  ctx ▆▆▆▆▆▆▆▆ 268k · 26%";
    for (screen, width, left) in [
        (49, 48, "…"),
        (50, 49, "a…"),
        (51, 50, "au…"),
        (52, 51, "auto"),
    ] {
        let app = full(screen, 30);
        let column = app
            .chrome()
            .layout()
            .map(|layout| layout.column())
            .expect("a column");
        assert_eq!((column.x, column.width), (1, width), "screen {screen}");
        let area = Rect::new(0, 0, screen, 30);
        let mut buf = Buffer::empty(area);
        crate::view::render(&app, area, &mut buf, None);
        let shown = crate::view::text(&buf);
        let y = u16::try_from(rule_row(&shown) + 1).expect("a row under the rule");
        let row = row_cells(&buf, &app, y);
        assert!(row.starts_with(left), "{row:?} at {screen}");
        assert!(row.ends_with(right), "{row:?} at {screen}");
        assert_eq!(
            crate::format::width(&row),
            usize::from(width) - 2,
            "{row:?}"
        );
    }
}

/// The right side is cut only when the slab is narrower than it: at
/// columns 43 and 44 the row keeps the cut right side alone, at 45 the
/// whole right side with no left (`docs/tui.md`, "The input box").
#[test]
fn the_right_side_is_cut_only_when_the_slab_is_narrower() {
    // A 43-cell right side: cut at 41 and 42, whole from 43 on, with the
    // left side dropped until room for it past the two-column gap.
    for (screen, width, start, end) in [
        (44, 43, "test/model high  │  ctx ▆▆▆▆▆▆▆▆ 268k · …", "…"),
        (45, 44, "test/model high  │  ctx ▆▆▆▆▆▆▆▆ 268k · 2…", "…"),
        (46, 45, "test/model high  │  ctx ▆▆▆▆▆▆▆▆ 268k · 26%", "26%"),
        (48, 47, "test/model high  │  ctx ▆▆▆▆▆▆▆▆ 268k · 26%", "26%"),
    ] {
        let app = full(screen, 30);
        let column = app
            .chrome()
            .layout()
            .map(|layout| layout.column())
            .expect("a column");
        assert_eq!((column.x, column.width), (1, width), "screen {screen}");
        let area = Rect::new(0, 0, screen, 30);
        let mut buf = Buffer::empty(area);
        crate::view::render(&app, area, &mut buf, None);
        let shown = crate::view::text(&buf);
        let y = u16::try_from(rule_row(&shown) + 1).expect("a row under the rule");
        let row = row_cells(&buf, &app, y);
        // A dropped left side leaves its gap cells blank; the right
        // side stays right-aligned.
        assert!(row.trim_start().starts_with(start), "{row:?} at {screen}");
        assert!(row.ends_with(end), "{row:?} at {screen}");
        assert_eq!(
            crate::format::width(&row),
            usize::from(width) - 2,
            "{row:?}"
        );
        assert!(!row.contains("auto"), "{row:?} at {screen}");
    }
}

/// The fill boundaries: the full fixture's right side is 43 cells, so
/// sweeping narrow screens parks the cut, the exact fill and the
/// zero-room window (`docs/tui.md`, "The input box"). Below 43 the
/// right side cuts at the slab's edge with the left side dropped; at
/// exactly 43 it draws whole with the left side dropped, cell-for-cell
/// like the cut narrower; just above, the room hits zero and the left
/// side still drops while the right draws whole.
#[test]
fn narrow_slabs_pin_the_fill_boundaries() {
    let mut saw_cut = false;
    let mut saw_exact = false;
    let mut saw_zero_room = false;
    for screen in 44u16..=50 {
        let app = full(screen, 30);
        let area = Rect::new(0, 0, screen, 30);
        let mut buf = Buffer::empty(area);
        crate::view::render(&app, area, &mut buf, None);
        let shown = crate::view::text(&buf);
        let y = u16::try_from(rule_row(&shown) + 1).expect("a row under the rule");
        let row = row_cells(&buf, &app, y);
        let avail = usize::from(
            app.chrome()
                .layout()
                .map(|layout| layout.column().width)
                .expect("a column"),
        ) - 2;
        assert_eq!(crate::format::width(&row), avail, "{row:?} at {screen}");
        if avail < 43 {
            // Narrower than the right side: cut at the slab's edge.
            saw_cut = true;
            assert!(row.ends_with('…'), "{row:?} at {screen}");
            assert!(!row.contains("fiber"), "{row:?} at {screen}");
        } else if avail == 43 {
            // Exactly full: whole right side, dropped left side.
            saw_exact = true;
            assert!(!row.contains("fiber"), "{row:?} at {screen}");
            assert!(row.ends_with("26%"), "{row:?} at {screen}");
        } else if avail <= 45 {
            // No room: the left side still drops, the right draws whole.
            saw_zero_room = true;
            assert!(!row.contains("fiber"), "{row:?} at {screen}");
            assert!(row.ends_with("26%"), "{row:?} at {screen}");
        }
    }
    assert!(saw_cut && saw_exact && saw_zero_room);
}

/// The tail-cut guard is strict: when the shed exactly fills the
/// workspace the side is cut at its right end (mode only) instead of
/// cutting a zero-keep tail (`docs/tui.md`, "The input box").
#[test]
fn exact_workspace_fill_skips_the_tail_cut() {
    // "/w/fiber" is 8 cells, "auto" 4, and the joiner 5: the full
    // side is 17, so room 10 sheds 7 (the tail cut runs), room 9
    // sheds exactly 8 (no cut), room 8 sheds 9.
    let cut = status_left("/w/fiber", 10);
    let cut_text: String = spans_text(&cut.line);
    assert!(cut_text.contains('…'), "{cut_text:?}");
    let plain = status_left("/w/fiber", 8);
    let plain_text: String = spans_text(&plain.line);
    assert!(!plain_text.contains("fiber"), "{plain_text:?}");
    // The edge itself: no ellipsis, the mode draws whole. Under `<=`
    // the tail cut runs with zero keep and the row starts with `…`.
    let row = status_left("/w/fiber", 9);
    let text: String = spans_text(&row.line);
    assert!(!text.contains('…'), "{text:?}");
    assert!(text.starts_with("auto"), "{text:?}");
}

/// The joined spans' text, for unit tests that call the row builders
/// directly instead of rendering a screen.
fn spans_text(line: &Line) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

/// A wide slab keeps the working directory: with room past the gap the
/// left side draws (`docs/tui.md`, "The input box").
#[test]
fn a_wide_slab_keeps_the_working_directory() {
    let app = full(110, 30);
    let area = Rect::new(0, 0, 110, 30);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let shown = crate::view::text(&buf);
    let y = u16::try_from(rule_row(&shown) + 1).expect("a row under the rule");
    let row = row_cells(&buf, &app, y);
    let avail = usize::from(
        app.chrome()
            .layout()
            .map(|layout| layout.column().width)
            .expect("a column"),
    ) - 2;
    assert!(row.contains("fiber"), "{row:?}");
    assert_eq!(crate::format::width(&row), avail, "{row:?}");
}

/// Before the preamble names the model or the first status lands, the
/// row keeps both sides fixed: the mode on the left, the model slot
/// blank, and the ctx segment with an empty 8-cell bar and dashes for
/// size and share (`docs/tui.md`, "The input box").
#[test]
fn unknown_figures_keep_both_sides_fixed() {
    // Attached with home state but no events yet: no preamble names a
    // model and no status names a workspace or a context.
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home(launch());
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app.set_size(100, 30);
    let area = Rect::new(0, 0, 100, 30);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let shown = crate::view::text(&buf);
    let y = u16::try_from(rule_row(&shown) + 1).expect("a row under the rule");
    let row = row_cells(&buf, &app, y);
    assert!(row.starts_with("auto"), "{row:?}");
    assert!(!row.contains("test/model"), "{row:?}");
    let ctx = "ctx ▆▆▆▆▆▆▆▆ — · —";
    assert!(row.ends_with(ctx), "{row:?}");
}

/// The two sides keep at least two columns between them wherever both
/// draw, and a cut right side ends in an ellipsis: a sweep over narrow
/// widths (`docs/tui.md`, "The input box").
#[test]
fn the_sides_keep_two_columns_across_widths() {
    for screen in 46..=110 {
        let app = full(screen, 30);
        let area = Rect::new(0, 0, screen, 30);
        let mut buf = Buffer::empty(area);
        crate::view::render(&app, area, &mut buf, None);
        let shown = crate::view::text(&buf);
        let y = u16::try_from(rule_row(&shown) + 1).expect("a row under the rule");
        let row = row_cells(&buf, &app, y);
        let avail = usize::from(
            app.chrome()
                .layout()
                .map(|layout| layout.column().width)
                .expect("a column"),
        ) - 2;
        assert!(
            crate::format::width(&row) <= avail,
            "{row:?} at {screen} with {avail}"
        );
        if row.contains("26%") {
            // The right side is whole: either the left side dropped or
            // two columns part them.
            if let Some(at) = row.find("test/model") {
                let prefix = &row[..at];
                let left = prefix.trim();
                if !left.is_empty() {
                    assert!(
                        left.ends_with("auto") || left.ends_with('…'),
                        "{row:?} at {screen}"
                    );
                    let gap = prefix.len() - prefix.trim_end().len();
                    assert!(gap >= 2, "{row:?} at {screen}");
                }
            }
        } else {
            // The right side is cut at the slab's right edge.
            assert!(row.ends_with('…'), "{row:?} at {screen}");
        }
    }
}

/// The row's clickable segments: the model and the thinking level open
/// the model picker, the ctx segment opens the context breakdown. The
/// working directory and the permission mode keep no target until the
/// Session-status spot lands (`docs/tui.md`, "The input box").
#[test]
fn the_row_aims_its_segments_at_the_picker_and_the_breakdown() {
    use crate::app::panel::Spot;
    use crate::mouse::TargetId;

    let app = full(100, 30);
    let area = Rect::new(0, 0, 100, 30);
    let mut buf = Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    let shown = crate::view::text(&buf);
    let y = u16::try_from(rule_row(&shown) + 1).expect("a row under the rule");
    let row: String = (0..100).map(|x| buf[(x, y)].symbol().to_owned()).collect();
    let cells = |text: &str| -> (u16, u16) {
        let (at, _) = row.match_indices(text).next().expect(text);
        let start = u16::try_from(crate::format::width(&row[..at])).expect("a cell");
        let wide = u16::try_from(crate::format::width(text)).expect("cells");
        (start, wide)
    };
    let cover = |spot: Spot| -> Vec<ratatui::layout::Rect> {
        targets
            .iter()
            .filter(|target| target.id == TargetId::Panel(spot))
            .filter(|target| target.rect.y == y)
            .map(|target| target.rect)
            .collect()
    };
    // The model and the thinking level share one picker target.
    let (start, wide) = cells("test/model high");
    assert_eq!(
        cover(Spot::Model),
        vec![Rect::new(start, y, wide, 1)],
        "the picker target"
    );
    // The ctx segment opens the context breakdown across its whole
    // segment.
    let (start, wide) = cells("ctx ▆▆▆▆▆▆▆▆ 268k · 26%");
    assert_eq!(
        cover(Spot::Context),
        vec![Rect::new(start, y, wide, 1)],
        "the breakdown target"
    );
    // The working directory and the permission mode each open the
    // Session status card's view (`docs/tui.md`, "The input box").
    let (ws_start, ws_wide) = cells("/w/fiber");
    let (mode_start, mode_wide) = cells("auto");
    assert_eq!(
        cover(Spot::Status),
        vec![
            Rect::new(ws_start, y, ws_wide, 1),
            Rect::new(mode_start, y, mode_wide, 1),
        ],
        "the status targets"
    );
}

/// The status row's roles: the model in `accent`, the permission mode
/// and the thinking level in `attention`, the working directory in the
/// default foreground, the joiners and the ctx figures dim, and the bar
/// filled in `info` over `rule` (`docs/tui.md`, "The input box").
#[test]
fn the_status_row_roles() {
    let app = full(100, 30);
    let area = Rect::new(0, 0, 100, 30);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let shown = crate::view::text(&buf);
    let at = rule_row(&shown);
    let y = u16::try_from(at + 1).expect("a row under the rule");
    let row: String = (0..100).map(|x| buf[(x, y)].symbol().to_owned()).collect();
    let cell = |text: &str| {
        let (at, _): (usize, &str) = row.match_indices(text).next().expect(text);
        crate::format::width(&row[..at])
    };
    let accent = Role::Accent.color();
    let attention = Role::Attention.color();
    // The model in accent, the mode and the thinking level in
    // attention, the working directory plain.
    for (text, fg) in [
        ("test/model", accent),
        ("high", attention),
        ("auto", attention),
        ("/w/fiber", ratatui::style::Color::Reset),
    ] {
        let x = u16::try_from(cell(text)).expect("a cell");
        assert_eq!(buf[(x, y)].fg, fg, "{text}");
    }
    // Dim joiners on each side and dim ctx figures.
    for text in ["  │  ", "ctx", "268k", "·", "26%"] {
        let x = u16::try_from(cell(text)).expect("a cell");
        assert_eq!(buf[(x, y)].fg, Role::Muted.color(), "{text}");
    }
    // The bar: eight cells of fill in info over track in rule.
    let bar: String = "▆".repeat(8);
    let x = u16::try_from(cell(&bar)).expect("the bar");
    assert_eq!(buf[(x, y)].fg, Role::Info.color(), "bar fill");
}

/// A renderer filling `slots` with `script`, installed on `app`.
fn slot_app(
    app: &mut App,
    slots: &[&str],
    script: crate::ext::tests::SlotScript,
) -> std::rc::Rc<crate::ext::tests::SlotRenderer> {
    use std::rc::Rc;
    let fake = Rc::new(crate::ext::tests::SlotRenderer::filling(slots, script));
    let renderer: Rc<dyn crate::ext::Renderer> = fake.clone();
    app.install_renderer(renderer);
    fake
}

/// The input_status slot draws the row: a replacement's line in place
/// of the built-in row, with the rule staying above it
/// (`docs/tui.md`, "Extension seams").
#[test]
fn input_status_replacement_draws_its_line_for_the_row() {
    use crate::ext::tests::{SlotScript, raw};
    let mut app = full(100, 30);
    slot_app(
        &mut app,
        &["input_status"],
        SlotScript::Replace(vec![vec![raw("custom")]]),
    );
    let shown = screen(&app, 100, 30);
    let at = rule_row(&shown);
    let row = shown.lines().nth(at + 1).expect("a row under the rule");
    assert!(row.contains("custom"), "the replacement line shows: {row}");
    assert!(!row.contains("test/model"), "the built-in row goes: {row}");
}

/// The input_status slot drops further lines: a replacement owns
/// exactly one row (`docs/tui.md`, "Extension seams").
#[test]
fn input_status_replacement_drops_further_lines() {
    use crate::ext::tests::{SlotScript, raw};
    let mut app = full(100, 30);
    slot_app(
        &mut app,
        &["input_status"],
        SlotScript::Replace(vec![vec![raw("first")], vec![raw("second")]]),
    );
    let shown = screen(&app, 100, 30);
    assert!(shown.contains("first"), "the first line shows");
    assert!(!shown.contains("second"), "further lines drop");
}

/// A replacement keeps one target, the Session status view, over the
/// row's full width: a click anywhere on the row opens the Session
/// status card's view, as the working directory and the mode do
/// (`docs/tui.md`, "Extension seams").
#[test]
fn input_status_replacement_keeps_a_whole_row_session_status_target() {
    use crate::app::panel::Spot;
    use crate::ext::tests::{SlotScript, raw};
    use crate::mouse::TargetId;

    let mut app = full(100, 30);
    slot_app(
        &mut app,
        &["input_status"],
        SlotScript::Replace(vec![vec![raw("custom")]]),
    );
    let area = Rect::new(0, 0, 100, 30);
    let mut buf = Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    let shown = crate::view::text(&buf);
    let y = u16::try_from(rule_row(&shown) + 1).expect("a row under the rule");
    let row: String = (0..100).map(|x| buf[(x, y)].symbol().to_owned()).collect();
    assert!(
        row.contains("custom"),
        "the replacement line shows: {row:?}"
    );
    // The row's full width: past the stripe and gap, to the slab's
    // edge, derived from the layout column like the paint.
    let column = app
        .chrome()
        .layout()
        .map(|layout| layout.column())
        .expect("a column");
    let status: Vec<Rect> = targets
        .iter()
        .filter(|target| target.id == TargetId::Panel(Spot::Status))
        .filter(|target| target.rect.y == y)
        .map(|target| target.rect)
        .collect();
    assert_eq!(
        status,
        vec![Rect::new(
            column.x.saturating_add(1),
            y,
            column.width.saturating_sub(1),
            1
        )],
        "the whole-row Session-status target"
    );
}

/// An empty input_status replacement leaves the row blank: the rule
/// stays, the built-in figures go, and the row keeps its row
/// (`docs/tui.md`, "Extension seams").
#[test]
fn input_status_empty_replacement_leaves_the_row_blank() {
    use crate::ext::tests::SlotScript;
    let mut app = full(100, 30);
    let plain = screen(&full(100, 30), 100, 30);
    slot_app(&mut app, &["input_status"], SlotScript::Replace(vec![]));
    let shown = screen(&app, 100, 30);
    // The rule stays on its row.
    let at = rule_row(&shown);
    assert_eq!(at, rule_row(&plain), "the rule keeps its row");
    // The row under it is blank but present.
    let row = shown.lines().nth(at + 1).expect("a row under the rule");
    let blank: String = row
        .chars()
        .filter(|cell| !matches!(cell, ' ' | '▌'))
        .collect();
    assert!(blank.is_empty(), "the row reads blank: {row:?}");
    assert!(!shown.contains("test/model"), "the built-in row goes");
}

/// Neither slot runs while the input box itself is not built in: an
/// open approval panel draws instead of the box, so no replacement
/// paints and the rule never draws (`docs/tui.md`, "Extension seams").
#[test]
fn no_slot_runs_while_the_approval_panel_replaces_the_box() {
    use crate::ext::tests::{SlotScript, raw};
    let mut app = typed(160, 30, "hi");
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "permission_requested",
        serde_json::json!({"request_id": "r_1", "effects": ["executes"],
            "reversible": true, "step": "review"}),
    ));
    assert!(app.panel().is_some());
    let fake = slot_app(
        &mut app,
        &["input_status", "status_rows"],
        SlotScript::Replace(vec![vec![raw("custom")]]),
    );
    let shown = screen(&app, 160, 30);
    assert!(fake.calls.borrow().is_empty(), "neither slot runs");
    assert!(!shown.contains("custom"), "no replacement paints");
}

/// The status_rows slot draws the line: a replacement's lines in place
/// of the kept built-in rows under the status row, with no built-in
/// target (`docs/tui.md`, "Extension seams").
#[test]
fn status_rows_replacement_draws_its_lines_under_the_row() {
    use crate::ext::tests::{SlotScript, raw};
    let mut app = full(100, 30);
    app.on_key(Key::AltP, fakes::clock::FakeClock::new().now());
    slot_app(
        &mut app,
        &["status_rows"],
        SlotScript::Replace(vec![vec![raw("custom line")]]),
    );
    let shown = screen(&app, 100, 30);
    let at = rule_row(&shown);
    let under: Vec<&str> = shown.lines().skip(at + 2).collect();
    assert!(
        under.iter().any(|row| row.contains("custom line")),
        "the replacement line shows under the row"
    );
    assert!(!shown.contains("cache"), "the built-in line goes: {shown}");
}

/// A renderer recording the context figures the input_status slot is
/// handed on every call, `None` where the row shows dashes.
#[derive(Debug, Default)]
struct ContextRecorder {
    seen: std::cell::RefCell<Vec<Option<(u64, u64)>>>,
}

impl crate::ext::Renderer for ContextRecorder {
    fn name(&self) -> &str {
        "context-recorder"
    }

    fn fills(&self, slot: &str) -> bool {
        slot == "input_status"
    }

    fn render(
        &self,
        _ctx: &crate::ext::SessionCtx,
        _slot: &str,
        input: &crate::ext::Input<'_>,
        _width: u16,
        _builtin: &dyn Fn(&crate::ext::Input<'_>, u16) -> Vec<Vec<crate::ext::RawSpan>>,
    ) -> crate::ext::Decision {
        if let crate::ext::Input::InputStatus(row) = input {
            self.seen.borrow_mut().push(
                row.context
                    .as_ref()
                    .map(|context| (context.tokens, context.window)),
            );
        }
        crate::ext::tests::decide("context-recorder", || Ok(Vec::new()))
    }
}

/// The input_status slot is handed the context figures, and a zero window
/// names none: the row shows dashes (`docs/tui.md`, "The input box").
#[test]
fn the_input_status_input_drops_a_zero_window() {
    use std::rc::Rc;
    let mut app = full(100, 30);
    let fake = Rc::new(ContextRecorder::default());
    let renderer: Rc<dyn crate::ext::Renderer> = fake.clone();
    app.install_renderer(renderer);
    let _ = screen(&app, 100, 30);
    let seen = fake.seen.take();
    assert_eq!(seen.last(), Some(&Some((268_000, 1_000_000))));
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "preamble_built",
        serde_json::json!({
            "reason": "start", "model": "test/model", "context_window": 0,
            "trigger_at": 0, "thinking": "high", "tool_choice": "auto",
            "cache_lifetime": "5m", "system_prompt": "", "tools": [],
        }),
    ));
    let _ = screen(&app, 100, 30);
    let seen = fake.seen.take();
    assert_eq!(seen.last(), Some(&None));
}

/// The shell-mode marker's rows in a whole screen: the box's top-edge
/// row and the first draft row, found from the rule between the draft
/// and the chrome.
fn marker_rows(shown: &str) -> (String, String) {
    let rule = rule_row(shown);
    let edge = shown
        .lines()
        .nth(rule - 2)
        .expect("a top-edge row")
        .to_owned();
    // The draft row without the grip column at x = 0.
    let draft = shown
        .lines()
        .nth(rule - 1)
        .expect("a first draft row")
        .chars()
        .skip(1)
        .collect();
    (edge, draft)
}

#[test]
fn a_bang_draft_shows_the_shell_marker() {
    let app = typed(80, 12, "!ls");
    let (edge, draft) = marker_rows(&screen(&app, 80, 12));
    assert!(edge.ends_with("shell"), "top-edge label, got {edge:?}");
    assert!(
        draft.starts_with("▌ ! !ls"),
        "shell prompt before the draft, got {draft:?}"
    );
}

#[test]
fn a_bare_bang_shows_the_shell_marker() {
    let app = typed(80, 12, "!");
    let (edge, draft) = marker_rows(&screen(&app, 80, 12));
    assert!(edge.ends_with("shell"), "top-edge label, got {edge:?}");
    assert!(
        draft.starts_with("▌ ! !"),
        "shell prompt on a bare bang, got {draft:?}"
    );
}

#[test]
fn backspacing_the_bang_clears_the_marker_step_by_step() {
    let mut app = typed(80, 12, "!ls");
    let now = fakes::clock::FakeClock::new().now();
    app.on_key(Key::Backspace, now);
    let (edge, draft) = marker_rows(&screen(&app, 80, 12));
    assert!(
        edge.ends_with("shell"),
        "still marked at '!l', got {edge:?}"
    );
    assert!(
        draft.starts_with("▌ ! !l"),
        "shell prompt at '!l', got {draft:?}"
    );
    app.on_key(Key::Backspace, now);
    let (edge, draft) = marker_rows(&screen(&app, 80, 12));
    assert!(edge.ends_with("shell"), "still marked at '!', got {edge:?}");
    assert!(
        draft.starts_with("▌ ! !"),
        "shell prompt at '!', got {draft:?}"
    );
    app.on_key(Key::Backspace, now);
    let (edge, draft) = marker_rows(&screen(&app, 80, 12));
    assert!(!edge.contains("shell"), "no label past '!', got {edge:?}");
    assert!(
        draft.starts_with("▌ ›"),
        "plain prompt past '!', got {draft:?}"
    );
}

#[test]
fn a_double_bang_draft_shows_the_not_sent_label() {
    let app = typed(80, 12, "!!echo hi");
    let (edge, draft) = marker_rows(&screen(&app, 80, 12));
    assert!(
        edge.ends_with("shell · not sent"),
        "not-sent label, got {edge:?}"
    );
    assert!(
        draft.starts_with("▌ ! !!echo hi"),
        "shell prompt before the draft, got {draft:?}"
    );
}

#[test]
fn an_image_draft_shows_no_shell_marker() {
    let mut app = typed(80, 12, "!ls");
    let now = fakes::clock::FakeClock::new().now();
    app.on_key(Key::CtrlV, now);
    app.on_image_inner(0, Ok("AAA".to_owned()));
    let (edge, draft) = marker_rows(&screen(&app, 80, 12));
    assert!(
        !edge.contains("shell"),
        "no label with an image, got {edge:?}"
    );
    assert!(
        draft.starts_with("▌ ›"),
        "plain prompt with an image, got {draft:?}"
    );
}

#[test]
fn no_color_shell_marker_reads_as_text() {
    let app = typed(80, 12, "!ls");
    let area = Rect::new(0, 0, 80, 12);
    let (buf, _, top) = no_color_drawn(&app, area);
    let edge: String = (0..80).map(|x| buf[(x, top)].symbol()).collect();
    assert!(
        edge.contains("shell"),
        "label reads without colour, got {edge:?}"
    );
    assert!(edge.ends_with("┐"), "label keeps the corner, got {edge:?}");
    let draft: String = (0..80).map(|x| buf[(x, top + 1)].symbol()).collect();
    assert!(
        draft.starts_with("│! !ls"),
        "glyph reads without colour, got {draft:?}"
    );
}

#[test]
fn a_narrow_box_keeps_the_shell_label_clear_of_the_draft() {
    let app = typed(40, 10, "!!echo hi");
    let (edge, draft) = marker_rows(&screen(&app, 40, 10));
    assert!(
        edge.ends_with("shell · not sent"),
        "not-sent label at 40 columns, got {edge:?}"
    );
    assert!(
        draft.starts_with("▌ ! !!echo hi"),
        "draft clear of the label, got {draft:?}"
    );
}

#[test]
fn a_cut_short_box_sheds_the_shell_label_but_keeps_the_prompt() {
    // Three rows hold the draft with both edges but no chrome: the
    // label sheds with it, while the `! ` prompt stays on the draft.
    let app = typed(20, 3, "!ls");
    let area = Rect::new(0, 0, 20, 3);
    let mut buf = Buffer::empty(area);
    let mut bottom = area.bottom();
    draw(&app, area, &mut bottom, &mut buf, &mut Vec::new());
    let shown = crate::view::text(&buf);
    assert!(
        !shown.contains("shell"),
        "label sheds with chrome, got {shown:?}"
    );
    assert!(
        shown.contains("! !ls"),
        "prompt stays on the draft, got {shown:?}"
    );
}

#[test]
fn a_shell_label_too_wide_for_its_row_is_cut() {
    let area = Rect::new(0, 0, 10, 3);
    let mut buf = Buffer::empty(area);
    super::put_shell_label(&mut buf, area, 0, "shell · not sent");
    let row: String = (0..10).map(|x| buf[(x, 0)].symbol()).collect();
    assert_eq!(row, "shell · no");
}

#[test]
fn the_cursor_column_is_unchanged_in_shell_mode() {
    // The `! ` swap keeps the prompt's two cells, so the caret sits
    // where the plain prompt puts it: past `!ls` as past `!` plus `ls`.
    let app = typed(60, 12, "!ls");
    assert_eq!(super::cursor_row(&app, 60, 11), (4, 7));
}

/// A decorating renderer on the input_status slot is handed the built-in
/// row, so the row's figures reach the screen (`docs/tui.md`, "Extension
/// seams").
#[test]
fn the_input_status_builtin_row_reaches_a_decorating_renderer() {
    use crate::ext::tests::SlotScript;
    let mut app = full(100, 30);
    slot_app(
        &mut app,
        &["input_status"],
        SlotScript::Decorate {
            badge: Vec::new(),
            trim: 0,
        },
    );
    let shown = screen(&app, 100, 30);
    let at = rule_row(&shown);
    let row = shown.lines().nth(at + 1).expect("a row under the rule");
    assert!(row.contains("test/model"), "{row:?}");
}

/// The drawn status row with an optional preamble model and an
/// optional `session_status` model folded, for the model-fallback
/// edges.
fn edge_row(preamble: Option<&str>, status: Option<&str>) -> String {
    let window = 1_000_000;
    let trigger = 400_000;
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home(launch());
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app.set_size(100, 30);
    if let Some(model) = preamble {
        app.on_line(session_line(
            "s_aaaaaaaaaaaaaaaa",
            "preamble_built",
            serde_json::json!({
                "reason": "start", "model": model, "context_window": window,
                "trigger_at": trigger, "thinking": "high",
                "tool_choice": "auto", "cache_lifetime": "5m",
                "system_prompt": "", "tools": [],
            }),
        ));
    }
    if let Some(model) = status {
        app.on_line(session_line(
            "s_aaaaaaaaaaaaaaaa",
            "session_status",
            serde_json::json!({
                "name": "one", "workspace": "/w/fiber", "project": "-w",
                "state": "idle", "started": 0, "calls": 0, "since": 0,
                "spend": {"tokens": {"input": 1, "cache_read": 0,
                    "cache_write": {}, "output": 2},
                    "cost": 0.0, "subscription_cost": 0.0},
                "model": model, "delegates": 0, "jobs": 0, "clients": 0,
                "context": {"tokens": 268_000, "window": window},
            }),
        ));
    }
    let shown = screen(&app, 100, 30);
    let at = rule_row(&shown);
    shown
        .lines()
        .nth(at + 1)
        .expect("a row under the rule")
        .to_owned()
}

/// The status row names the model the session runs on: a preamble
/// naming the configured default with a `session_status` naming the
/// session-only choice still draws the choice (`docs/tui.md`, "The
/// input box").
#[test]
fn the_status_row_names_the_session_status_model_over_the_preamble() {
    let row = edge_row(Some("default/model"), Some("chosen/model"));
    assert!(row.contains("chosen/model"), "{row:?}");
    assert!(!row.contains("default/model"), "{row:?}");
}

/// With no preamble the row still names the `session_status` model:
/// the status arm needs no preamble beside it (`docs/tui.md`, "The
/// input box").
#[test]
fn the_status_row_names_a_status_model_with_no_preamble() {
    let row = edge_row(None, Some("chosen/model"));
    assert!(row.contains("chosen/model"), "{row:?}");
}

/// With no status the row keeps the preamble model: the fallback arm
/// covers a session whose status has not landed (`docs/tui.md`, "The
/// input box").
#[test]
fn the_status_row_falls_back_to_the_preamble_with_no_status() {
    let row = edge_row(Some("default/model"), None);
    assert!(row.contains("default/model"), "{row:?}");
}

/// With neither landed the model slot stays blank while the row still
/// draws its context side (`docs/tui.md`, "The input box").
#[test]
fn the_status_row_leaves_the_model_blank_with_neither_landed() {
    let row = edge_row(None, None);
    assert!(row.contains("ctx"), "{row:?}");
    assert!(!row.contains("high"), "{row:?}");
}

/// A delegate session id, distinct from every attached fixture.
const DELEGATE: &str = "s_dddddddddddddddd";

/// Folds job `j_1` as a Fiber delegate with session `DELEGATE` on the
/// attached session.
fn delegate_job(app: &mut App) {
    app.on_line(session_line(
        ITEM_SESSION,
        "job_started",
        serde_json::json!({"job_id": "j_1", "description": "review the parser",
            "output_path": "/tmp/out"}),
    ));
    app.on_line(session_line(
        ITEM_SESSION,
        "delegate_started",
        serde_json::json!({"job_id": "j_1",
            "delegate_session_id": DELEGATE,
            "harness": "fiber", "model": "delegate/model", "workspace": "/w"}),
    ));
}

/// A delegate `preamble_built` naming `model` with a window, trigger
/// and thinking level.
fn delegate_preamble(model: &str, thinking: &str) -> crate::link::Line {
    session_line(
        DELEGATE,
        "preamble_built",
        serde_json::json!({
            "reason": "start", "model": model, "context_window": 4000,
            "trigger_at": 3200, "thinking": thinking,
            "tool_choice": "auto", "cache_lifetime": "5m",
            "system_prompt": "", "tools": [],
        }),
    )
}

/// A delegate `session_status` in `workspace` naming `model`, with a
/// context fill.
fn delegate_status(workspace: &str, model: &str) -> crate::link::Line {
    delegate_status_window(workspace, model, 4000)
}

/// A delegate `session_status` in `workspace` naming `model`, with a
/// chosen context `window`.
fn delegate_status_window(workspace: &str, model: &str, window: u64) -> crate::link::Line {
    session_line(
        DELEGATE,
        "session_status",
        serde_json::json!({
            "name": "delegate work", "workspace": workspace, "project": "-w",
            "state": "streaming", "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 10, "cache_read": 4,
                "cache_write": {}, "output": 5},
                "cost": 0.02, "subscription_cost": 0.01},
            "model": model, "delegates": 0, "jobs": 0, "clients": 0,
            "context": {"tokens": 1500, "window": window},
        }),
    )
}

/// Closes the open item view through its header target.
fn close_item_view(app: &mut App) {
    use crate::mouse::TargetId;
    let _ = app.on_click(TargetId::Item(crate::app::items::Spot::Close));
    assert!(!app.item_open());
}

/// The input box's status row text on a `width` by `height` screen.
fn status_row_text(app: &App, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    let shown = crate::view::text(&buf);
    let y = u16::try_from(rule_row(&shown) + 1).expect("a row under the rule");
    row_cells(&buf, app, y)
}

/// While a Fiber delegate's view is open the input box's status row
/// shows its model, thinking level and context, with the working
/// directory still the parent's; Esc restores the parent's row
/// (`docs/tui.md`, "Swapped views").
#[test]
fn delegate_input_status_wide_row_shows_the_delegate_model_and_context() {
    let mut app = full(80, 30);
    delegate_job(&mut app);
    open_delegate(&mut app);
    app.on_line(delegate_preamble("two/model", "medium"));
    app.on_line(delegate_status("/two", "two/model"));
    let row = status_row_text(&app, 80, 30);
    assert!(row.contains("two/model"), "the delegate model: {row:?}");
    assert!(row.contains("medium"), "the delegate level: {row:?}");
    assert!(row.contains(" 2k "), "the delegate context: {row:?}");
    assert!(!row.contains("test/model"), "no parent model: {row:?}");
    assert!(
        row.contains("/w/fiber"),
        "the parent directory stays: {row:?}"
    );
    close_item_view(&mut app);
    let row = status_row_text(&app, 80, 30);
    assert!(
        row.contains("test/model"),
        "the parent model is back: {row:?}"
    );
    assert!(!row.contains("two/model"), "no delegate model: {row:?}");
}

/// The narrow row keeps the delegate's right side under the same cut
/// rules, then restores the parent's after Esc.
#[test]
fn delegate_input_status_narrow_row_keeps_the_delegate_right_side() {
    let mut app = full(48, 30);
    delegate_job(&mut app);
    open_delegate(&mut app);
    app.on_line(delegate_preamble("two/model", "medium"));
    app.on_line(delegate_status("/two", "two/model"));
    let row = status_row_text(&app, 48, 30);
    assert!(row.contains("two/model"), "the delegate model: {row:?}");
    assert!(!row.contains("test/model"), "no parent model: {row:?}");
    close_item_view(&mut app);
    let row = status_row_text(&app, 48, 30);
    assert!(
        row.contains("test/model"),
        "the parent model is back: {row:?}"
    );
}

/// With the parent seeded but no delegate line folded, the row shows
/// unknown model and context forms, never the parent's.
#[test]
fn delegate_input_status_unknown_values_show_dashes_never_the_parent() {
    let mut app = full(80, 30);
    delegate_job(&mut app);
    open_delegate(&mut app);
    let row = status_row_text(&app, 80, 30);
    assert!(!row.contains("test/model"), "no parent model: {row:?}");
    assert!(!row.contains("268k"), "no parent context: {row:?}");
    assert!(row.contains("—"), "unknown context forms: {row:?}");
    assert!(
        row.contains("/w/fiber"),
        "the parent directory stays: {row:?}"
    );
}

/// A zero context window on the delegate names no context: the row
/// keeps its dashes rather than drawing its figures
/// (`docs/tui.md`, "Swapped views").
#[test]
fn delegate_input_status_zero_window_shows_dashes_never_figures() {
    let mut app = full(80, 30);
    delegate_job(&mut app);
    open_delegate(&mut app);
    app.on_line(delegate_status_window("/two", "two/model", 0));
    let row = status_row_text(&app, 80, 30);
    // The status folded: the model is the delegate's, so the dashes
    // below are about the window.
    assert!(
        row.contains("two/model"),
        "the delegate model folded: {row:?}"
    );
    assert!(!row.contains(" 2k "), "no delegate context: {row:?}");
    assert!(row.contains("—"), "unknown context forms: {row:?}");
    assert!(!row.contains("▆│"), "no compaction marker: {row:?}");
}

/// The input_status slot is handed the followed context, and a zero
/// delegate window names none (`docs/tui.md`, "Swapped views").
#[test]
fn delegate_row_input_zero_window_names_no_context() {
    use std::rc::Rc;
    let mut app = full(100, 30);
    let fake = Rc::new(ContextRecorder::default());
    let renderer: Rc<dyn crate::ext::Renderer> = fake.clone();
    app.install_renderer(renderer);
    delegate_job(&mut app);
    open_delegate(&mut app);
    app.on_line(delegate_status("/two", "two/model"));
    let _ = screen(&app, 100, 30);
    let seen = fake.seen.take();
    assert_eq!(seen.last(), Some(&Some((1500, 4000))));
    app.on_line(delegate_status_window("/two", "two/model", 0));
    let _ = screen(&app, 100, 30);
    let seen = fake.seen.take();
    assert_eq!(seen.last(), Some(&None));
}

#[test]
fn a_finished_delegate_is_read_only_and_keeps_figures_for_a_late_terminal() {
    use crate::mouse::TargetId;
    let mut app = item_home();
    item_opened(&mut app);
    app.set_size(160, 40);
    // Only the parent's log replays: no status of the delegate ever arrives.
    for (ts, kind, payload) in [
        (
            2_000,
            "job_started",
            serde_json::json!({"job_id": "j_1", "description": "review the parser",
                "output_path": "/tmp/out"}),
        ),
        (
            2_000,
            "delegate_started",
            serde_json::json!({"job_id": "j_1", "delegate_session_id": ITEM_DELEGATE,
                "harness": "fiber", "model": "test/model", "workspace": "/w"}),
        ),
        (
            50_000,
            "delegate_finished",
            serde_json::json!({"job_id": "j_1", "text": "done",
                "usage": {"tokens": {"input": 1, "cache_read": 0, "cache_write": {},
                    "output": 2}, "cost": 0.5, "subscription_cost": 0.0}}),
        ),
        (
            50_000,
            "job_completed",
            serde_json::json!({"job_id": "j_1", "status": "completed"}),
        ),
    ] {
        let mut line = session_line(ITEM_SESSION, kind, payload);
        if let crate::link::Line::Session(envelope) = &mut line {
            envelope.ts = ts;
        }
        app.on_line(line);
    }
    app.on_click(TargetId::Panel(crate::app::panel::Spot::DelegateFold));
    let card = screen(&app, 160, 40);
    open_delegate(&mut app);
    let view = screen(&app, 160, 40);
    let wrong: Vec<&str> = [
        (
            !card.contains("48s · $0.50 · done"),
            "card lost time and spend",
        ),
        (view.contains("autocompleted"), "title parts run together"),
        (view.contains("steering goes to"), "view offers steering"),
    ]
    .into_iter()
    .filter_map(|(bad, what)| bad.then_some(what))
    .collect();
    assert!(wrong.is_empty(), "{wrong:?}\ncard:\n{card}\nview:\n{view}");
}

#[test]
fn an_input_box_replacement_draws_or_raises_a_notice() {
    #[derive(Debug)]
    struct Replaces;
    impl crate::ext::Renderer for Replaces {
        fn name(&self) -> &str {
            "replaces"
        }
        fn fills(&self, slot: &str) -> bool {
            slot == "input_box"
        }
        fn render(
            &self,
            _: &crate::ext::SessionCtx,
            _: &str,
            _: &crate::ext::Input<'_>,
            _: u16,
            _: &dyn Fn(&crate::ext::Input<'_>, u16) -> Vec<Vec<crate::ext::RawSpan>>,
        ) -> crate::ext::Decision {
            crate::ext::Decision::Draw {
                extension: "replaces".into(),
                lines: vec![vec![crate::ext::RawSpan {
                    text: "REPLACED".into(),
                    ..Default::default()
                }]],
            }
        }
    }
    let mut app = typed(80, 12, "hi");
    app.install_renderer(std::rc::Rc::new(Replaces));
    screen(&app, 80, 12);
    app.settle();
    let shown = screen(&app, 80, 12);
    assert!(
        shown.contains("REPLACED") || shown.contains("input_box"),
        "neither the replacement nor a notice naming the slot:\n{shown}"
    );
}
