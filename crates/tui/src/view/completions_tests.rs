//! Tests for the `/` and `@` completion panels' overlay drawing:
//! snapshots, cell colours and input (`docs/tui.md`, "Rules", "Look",
//! "Overlays").

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use std::path::PathBuf;

use super::{cut_left, match_in, range_text};
use crate::app::{App, Effect, Surface, testkit};
use crate::keys::{Key, Mouse, MouseKind};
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

/// Types `text` into the draft.
fn type_text(app: &mut App, text: &str) {
    let now = fakes::clock::FakeClock::new().now();
    for ch in text.chars() {
        let _ = app.on_key(Key::Char(ch), now);
    }
}

/// One session envelope.
fn session_line(session: &str, kind: &str, payload: serde_json::Value) -> crate::link::Line {
    crate::link::Line::Session({
        let mut test_value = crate::app::testkit::envelope("", "", serde_json::json!({}));
        test_value.kind = EventKind::from_name(kind);
        test_value.session_id = contract::SessionId(session.to_owned());
        test_value.ts = 0;
        test_value.schema_version = contract::SCHEMA_VERSION;
        test_value.turn_id = None;
        test_value.action_id = None;
        test_value.seq = None;
        test_value.payload = payload.as_object().cloned().unwrap_or_default();
        test_value
    })
}

/// Answers the `commands` a `reloaded` asks for with skills named
/// `names`, so the `/` list holds them after the built-ins.
fn answer_commands(app: &mut App, names: &[&str]) {
    let asked = app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "reloaded",
        serde_json::json!({"servers": {"kept": [], "restarted": [], "started": [],
            "extensions": []}}),
    ));
    assert_eq!(asked.len(), 1);
    let asked: serde_json::Value = serde_json::from_str(&asked[0]).unwrap_or_default();
    let rows: Vec<serde_json::Value> = names
        .iter()
        .map(|name| serde_json::json!({"name": name, "description": format!("Runs {name}."), "tag": "skill"}))
        .collect();
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "command_accepted",
        serde_json::json!({"command_id": asked["id"], "result": {"commands": rows}}),
    ));
}

/// Renders `app` on a `width` by `height` screen as text.
fn screen(app: &App, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    crate::view::text(&buf)
}

/// Renders `app` on a `width` by `height` screen, returning its buffer.
fn buffer(app: &App, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    buf
}

/// The rows with a cell on the selection bar: the bar covers the whole
/// row in `accent`. The fixtures draw nothing else on `accent`.
fn barred(buf: &Buffer) -> Vec<u16> {
    let area = buf.area;
    (area.top()..area.bottom())
        .filter(|y| (area.left()..area.right()).any(|x| buf[(x, *y)].bg == Role::Accent.color()))
        .collect()
}

/// The fixture session skills behind `slash_list_with_skills()`: one row
/// each after the built-ins.
const FIXTURE_SKILLS: usize = 17;

/// The `/`-query filtered total: every built-in command row plus the
/// fixture extension rows, all of which match the empty query. The
/// below-counts derive from this total; the window bounds stay literal,
/// pinned by the snapshot and the range assertions beside them.
fn slash_total() -> usize {
    crate::app::commands::TABLE.len() + FIXTURE_SKILLS
}

/// An app with a long `/` list: the built-ins and the fixture session skills.
fn slash_list_with_skills() -> App {
    let mut app = attached(160, 48);
    let skills: Vec<String> = (0..FIXTURE_SKILLS)
        .map(|n| format!("skill{n:02}"))
        .collect();
    let refs: Vec<&str> = skills.iter().map(String::as_str).collect();
    answer_commands(&mut app, &refs);
    app
}

#[test]
fn slash_eight_of_long_list() {
    let mut app = slash_list_with_skills();
    type_text(&mut app, "/");
    insta::assert_snapshot!("slash", screen(&app, 160, 48));
    // Eight entries and the range line, with the first match focused.
    let shown = screen(&app, 160, 48);
    // The range counts matching entries, not just visible rows
    // (`docs/tui.md`, "Slash commands"). The total follows the command table
    // and fixture skill rows.
    let total = slash_total();
    assert!(
        shown.contains(&format!(
            "1–8 of {total} · ↓ {} more",
            total - crate::slash::SHOWN
        )),
        "{shown}"
    );
    let buf = buffer(&app, 160, 48);
    let bars = barred(&buf);
    // The first match is focused (`docs/tui.md`, "Rules").
    assert_eq!(bars.len(), 1, "{shown}");
    assert!(testkit::row_text(&buf, bars[0]).contains("home"), "{shown}");
}

#[test]
fn page_keys_move_the_focused_completion_by_the_displayed_body_page() {
    let mut app = slash_list_with_skills();
    type_text(&mut app, "/");
    app.set_size(100, 24);
    let top = screen(&app, 100, 24);
    assert!(!top.contains("skill16"), "{top}");

    let slab = app.frames().slab_of(Surface::Completion).unwrap();
    let page = usize::from(slab.height.saturating_sub(4)).saturating_sub(1);
    assert_eq!(page, 8);
    assert_eq!(
        app.on_key(Key::PageDown, fakes::clock::FakeClock::new().now()),
        Effect::None
    );
    let selected = app.completions().and_then(|rows| {
        rows.selected
            .map(|selected| rows.start.saturating_add(selected))
    });
    assert_eq!(selected, Some(page));
    for _ in 0..12 {
        assert_eq!(
            app.on_key(Key::PageDown, fakes::clock::FakeClock::new().now()),
            Effect::None
        );
    }
    let bottom = screen(&app, 100, 24);
    assert!(bottom.contains("skill16"), "{bottom}");
    assert_eq!(barred(&buffer(&app, 100, 24)).len(), 1, "{bottom}");
}

#[test]
fn page_down_reaches_the_ninth_match_past_the_range_row() {
    let mut app = attached(100, 24);
    let names: Vec<String> = (0..9).map(|n| format!("unique{n:02}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    answer_commands(&mut app, &refs);
    type_text(&mut app, "/unique");
    let _ = screen(&app, 100, 24);

    let before = app.completions().expect("completion panel");
    assert_eq!(before.total, 9);
    assert_eq!(
        before.selected.map(|selected| before.start + selected),
        Some(0)
    );
    let slab = app.frames().slab_of(Surface::Completion).unwrap();
    assert_eq!(usize::from(slab.height.saturating_sub(4)), 9);

    assert_eq!(
        app.on_key(Key::PageDown, fakes::clock::FakeClock::new().now()),
        Effect::None
    );
    let after = app.completions().expect("completion panel");
    assert_eq!(
        after.selected.map(|selected| after.start + selected),
        Some(8)
    );
}

#[test]
fn wheel_over_the_completion_frame_moves_three_rows_and_not_the_conversation() {
    let mut app = slash_list_with_skills();
    type_text(&mut app, "/");
    app.set_size(100, 24);
    let _ = screen(&app, 100, 24);
    let slab = app.frames().slab_of(Surface::Completion).unwrap();
    let before = app
        .completions()
        .and_then(|rows| rows.selected)
        .unwrap_or(0);
    app.on_wheel(&Mouse {
        kind: MouseKind::WheelDown,
        col: slab.x.saturating_add(slab.width / 2),
        row: slab.y.saturating_add(slab.height / 2),
    });
    assert_eq!(
        app.completions().and_then(|rows| rows.selected),
        Some(before + 3)
    );
}

#[test]
fn slash_exit_alias() {
    let mut app = attached(160, 48);
    type_text(&mut app, "/exit");
    insta::assert_snapshot!("slash-exit-alias", screen(&app, 160, 48));
    // The alias query finds exactly the quit entry, carrying `/exit`,
    // with no range line.
    let shown = screen(&app, 160, 48);
    let quit = shown
        .lines()
        .find(|line| line.contains("Quits."))
        .expect("the quit row");
    assert!(quit.contains("/exit"), "{shown}");
    assert!(!shown.contains(" of "), "{shown}");
}

#[test]
fn slash_keys_aliases_render_and_filter_independently() {
    // Each alias, whole or in part, finds exactly the keys row, which
    // carries both aliases on it (`docs/tui.md`, "Slash commands").
    // The row shows `/keybindings` before `/keymap` (`docs/tui.md`, "Slash commands").
    for query in ["keymap", "keybindings", "keyma", "keybind"] {
        let mut app = attached(160, 48);
        type_text(&mut app, &format!("/{query}"));
        let shown = screen(&app, 160, 48);
        let keys = shown
            .lines()
            .find(|line| line.contains("Opens the rebinding screen."))
            .expect("the keys row");
        assert!(keys.contains("keys /keybindings /keymap"), "{shown}");
    }
}

#[test]
fn slash_keys_alias_spans_match_only_the_queried_alias() {
    use super::slash_row;
    // An unfocused row: the focused bar reads bold throughout, so the
    // query's match shows here, where only its own spans are bold.
    let row = crate::slash::Row {
        name: "keys".to_owned(),
        aliases: vec!["keybindings".to_owned(), "keymap".to_owned()],
        description: "Opens the rebinding screen.".to_owned(),
        hint: None,
        tag: "command".to_owned(),
        extension: false,
    };
    for (query, matched, unmatched) in [
        ("keymap", "keymap", "keybindings"),
        ("keybindings", "keybindings", "keymap"),
    ] {
        let drawn = slash_row(&row, query, 4, 150, false);
        let cells: Vec<(char, bool)> = drawn
            .spans
            .iter()
            .flat_map(|span| {
                let bold = span.style.add_modifier.contains(Modifier::BOLD);
                span.content.chars().map(move |ch| (ch, bold))
            })
            .collect();
        let text: String = cells.iter().map(|(ch, _)| ch).collect();
        // Char columns, not byte indices: the gutter holds `›`.
        let cell_at = |byte: usize| text[..byte].chars().count();
        let at = cell_at(text.find(matched).expect("the matched alias"));
        for (n, _) in matched.chars().enumerate() {
            assert!(cells[at + n].1, "the matched alias for {query}");
        }
        let at = cell_at(text.find(unmatched).expect("the quiet alias"));
        for (n, _) in unmatched.chars().enumerate() {
            assert!(!cells[at + n].1, "the quiet alias for {query}");
        }
    }
}

#[test]
fn a_scrolled_slash_list_counts_both_directions() {
    let mut app = slash_list_with_skills();
    type_text(&mut app, "/");
    let now = fakes::clock::FakeClock::new().now();
    for _ in 0..10 {
        assert_eq!(app.on_key(Key::Down, now), Effect::None);
    }
    let shown = screen(&app, 160, 48);
    // The window follows the selection; the total and the count below
    // follow the list. The range counts matching entries, not just visible
    // rows; the total follows the command table and fixture skill rows.
    let total = slash_total();
    assert!(
        shown.contains(&format!(
            "↑ 3 above · 4–11 of {total} · ↓ {} more",
            total - 11
        )),
        "{shown}"
    );
    let buf = buffer(&app, 160, 48);
    assert_eq!(barred(&buf).len(), 1, "{shown}");
}

#[test]
fn slash_filtered() {
    let mut app = attached(160, 48);
    type_text(&mut app, "/re");
    insta::assert_snapshot!("slash-filtered", screen(&app, 160, 48));
    // The whole list fits, so no range line shows.
    let shown = screen(&app, 160, 48);
    assert!(!shown.contains(" of "), "{shown}");
    // The query's letters read bold in an unfocused row's name, past
    // the name the bold ends.
    let buf = buffer(&app, 160, 48);
    let reload = (0..48)
        .find(|y| testkit::row_text(&buf, *y).contains("reload"))
        .expect("the reload row");
    let row = testkit::row_text(&buf, reload);
    let at = row.find("reload").expect("the name");
    for (n, ch) in ["r", "e"].iter().enumerate() {
        let x = u16::try_from(at + n).unwrap_or(u16::MAX);
        assert_eq!(buf[(x, reload)].symbol(), *ch);
        assert!(
            buf[(x, reload)].modifier.contains(Modifier::BOLD),
            "the matched {ch} at ({x}, {reload})"
        );
    }
    let plain = u16::try_from(at + 2).unwrap_or(u16::MAX);
    assert!(!buf[(plain, reload)].modifier.contains(Modifier::BOLD));
}

#[test]
fn slash_hint() {
    let mut app = attached(160, 48);
    type_text(&mut app, "/h");
    insta::assert_snapshot!("slash-hint", screen(&app, 160, 48));
    let buf = buffer(&app, 160, 48);
    // The theme row is past the focused one, so its hint keeps its own
    // colour: the argument hint in `attention`, the tag dim.
    let row = (0..48)
        .find(|y| testkit::row_text(&buf, *y).contains("Opens the theme picker"))
        .expect("the theme row");
    let text = testkit::row_text(&buf, row);
    let hint = text.find("[<name>]").expect("the hint");
    for n in 0.."[<name>]".len() {
        let x = u16::try_from(hint + n).unwrap_or(u16::MAX);
        assert_eq!(
            buf[(x, row)].style().fg,
            Some(Role::Attention.color()),
            "cell {x}"
        );
    }
    let tag = text.find("command").expect("the tag");
    assert!(
        buf[(u16::try_from(tag).unwrap_or(u16::MAX), row)]
            .modifier
            .contains(Modifier::DIM)
    );
}

#[test]
fn the_slash_row_names_share_one_column_and_the_bar_is_black_on_accent() {
    let mut app = attached(160, 48);
    type_text(&mut app, "/h");
    let buf = buffer(&app, 160, 48);
    let shown = screen(&app, 160, 48);
    // The names start in one column on every row.
    let mut starts = Vec::new();
    for name in ["home", "hooks", "help", "thinking"] {
        let row = (0..48)
            .map(|y| testkit::row_text(&buf, y))
            .find(|row| row.contains(name))
            .unwrap_or_else(|| panic!("the {name} row\n{shown}"));
        // Cell columns, not byte indices: the focused row's gutter
        // holds a three-byte `›` in one cell.
        let at = row.find(name).expect("the name");
        starts.push(row[..at].chars().count());
    }
    assert!(starts.windows(2).all(|pair| pair[0] == pair[1]), "{shown}");
    // The focused row sits on the bar in `accent` with black text, bold
    // throughout, across the overlay's width.
    let bars = barred(&buf);
    assert_eq!(bars.len(), 1, "{shown}");
    let y = bars[0];
    assert!(testkit::row_text(&buf, y).contains("home"), "{shown}");
    let across: Vec<u16> = (0..160)
        .filter(|x| buf[(*x, y)].bg == Role::Accent.color())
        .collect();
    assert!(across.len() >= 40, "{shown}");
    assert!(
        across.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "{shown}"
    );
    for x in across {
        assert_eq!(
            buf[(x, y)].style().fg,
            Some(crate::look::BAR_TEXT),
            "cell {x}"
        );
        assert!(buf[(x, y)].modifier.contains(Modifier::BOLD), "cell {x}");
    }
}

#[test]
fn at() {
    let mut app = attached(160, 48);
    type_text(&mut app, "look at @ma");
    let found = ["src/main.rs", "crates/tui/src/main.rs"].map(str::to_owned);
    app.on_files(app.generation(), Ok(found.to_vec()));
    insta::assert_snapshot!("at", screen(&app, 160, 48));
    let buf = buffer(&app, 160, 48);
    let bars = barred(&buf);
    assert_eq!(bars.len(), 1);
    assert!(testkit::row_text(&buf, bars[0]).contains("src/main.rs"));
}

#[test]
fn at_path() {
    let mut app = attached(160, 48);
    type_text(&mut app, "look at @~/proj/");
    let found = ["~/proj/sub/", "~/proj/README.md"].map(str::to_owned);
    app.on_files(app.generation(), Ok(found.to_vec()));
    insta::assert_snapshot!("at-path", screen(&app, 160, 48));
    let buf = buffer(&app, 160, 48);
    let bars = barred(&buf);
    assert_eq!(bars.len(), 1);
    assert!(testkit::row_text(&buf, bars[0]).contains("~/proj/sub/"));
}

#[test]
fn a_long_directory_row_keeps_its_trailing_slash_when_cut() {
    let mut app = attached(40, 24);
    type_text(&mut app, "@~/proj/");
    let long = "~/proj/a-very-long-directory-name-that-keeps-going/";
    app.on_files(app.generation(), Ok(vec![long.to_owned()]));
    let shown = screen(&app, 40, 24);
    let buf = buffer(&app, 40, 24);
    let bars = barred(&buf);
    assert_eq!(bars.len(), 1, "{shown}");
    let row = testkit::row_text(&buf, bars[0]);
    assert!(row.contains('…'), "the row is cut\n{shown}");
    assert!(row.trim_end().ends_with('/'), "{shown}");
}

#[test]
fn at_empty() {
    let mut app = attached(160, 48);
    type_text(&mut app, "@zzz");
    app.on_files(app.generation(), Ok(Vec::new()));
    insta::assert_snapshot!("at-empty", screen(&app, 160, 48));
    // One dim row, with no bar anywhere on screen.
    let shown = screen(&app, 160, 48);
    assert!(shown.contains("no files match"), "{shown}");
    assert!(barred(&buffer(&app, 160, 48)).is_empty(), "{shown}");
}

#[test]
fn an_empty_slash_list_bars_nothing() {
    let mut app = attached(80, 24);
    type_text(&mut app, "/zzz");
    let shown = screen(&app, 80, 24);
    assert!(shown.contains("no matches"), "{shown}");
    assert!(barred(&buffer(&app, 80, 24)).is_empty(), "{shown}");
}

#[test]
fn a_file_error_is_one_dim_row_with_no_bar() {
    let mut app = attached(80, 24);
    type_text(&mut app, "@ma");
    app.on_files(app.generation(), Err("gone".to_owned()));
    let shown = screen(&app, 80, 24);
    assert!(shown.contains("No files: gone"), "{shown}");
    assert!(barred(&buffer(&app, 80, 24)).is_empty(), "{shown}");
}

#[test]
fn narrow_slash() {
    let mut app = slash_list_with_skills();
    app.set_size(100, 40);
    type_text(&mut app, "/");
    // The focused match and range line follow the slash-panel rules
    // (`docs/tui.md`, "Slash commands").
    insta::assert_snapshot!("narrow-slash", screen(&app, 100, 40));
    // The range counts matching entries, not just visible rows; the total
    // follows the command table and fixture skill rows.
    let total = slash_total();
    assert!(screen(&app, 100, 40).contains(&format!(
        "1–8 of {total} · ↓ {} more",
        total - crate::slash::SHOWN
    )));
}

#[test]
fn narrow_at_cuts_from_the_left_so_the_file_name_stays() {
    let mut app = attached(100, 40);
    type_text(&mut app, "@repo");
    let long = format!("crates/{}/name.rs", "x".repeat(100));
    app.on_files(app.generation(), Ok(vec![long]));
    insta::assert_snapshot!("narrow-at", screen(&app, 100, 40));
    let buf = buffer(&app, 100, 40);
    let row = (0..40)
        .map(|y| testkit::row_text(&buf, y))
        .find(|row| row.contains("name.rs"))
        .expect("the cut row");
    assert!(row.contains('…'), "{row}");
    assert!(row.trim_end().ends_with("name.rs"), "{row}");
}

#[test]
fn multibyte_paths_keep_their_match_bold_after_the_cut() {
    let mut app = attached(80, 24);
    type_text(&mut app, "@s");
    app.on_files(
        app.generation(),
        Ok(vec![
            "\u{65e5}\u{672c}\u{8a9e}/notes.rs".to_owned(),
            "src/main.rs".to_owned(),
        ]),
    );
    let buf = buffer(&app, 80, 24);
    let shown = screen(&app, 80, 24);
    // The CJK row draws whole under the bar: its symbols all show.
    assert!(shown.contains('\u{65e5}'), "{shown}");
    assert!(shown.contains("notes.rs"), "{shown}");
    // The second row is past the bar, so its match keeps its own
    // colours: the "s" of "main.rs" bold in `accent`, past the name
    // the bold ends. The row is ASCII, so bytes are columns.
    let row = (0..24)
        .find(|y| testkit::row_text(&buf, *y).contains("main.rs"))
        .expect("the path row");
    let text = testkit::row_text(&buf, row);
    let at = text.find("main.rs").expect("the name") + 6;
    let x = u16::try_from(at).unwrap_or(u16::MAX);
    assert_eq!(buf[(x, row)].symbol(), "s");
    assert!(buf[(x, row)].modifier.contains(Modifier::BOLD), "cell {x}");
    assert_eq!(
        buf[(x, row)].style().fg,
        Some(Role::Accent.color()),
        "cell {x}"
    );
    let plain = x.saturating_add(1);
    assert!(!buf[(plain, row)].modifier.contains(Modifier::BOLD));
}

#[test]
fn path_spans_bold_only_the_shown_part_of_a_match() {
    use super::path_spans;
    use std::ops::Range;
    let accent = ratatui::style::Style::new().fg(Role::Accent.color());
    let bold = accent.add_modifier(Modifier::BOLD);
    // The whole path shows: the match reads bold between accent ends.
    let spans = path_spans(
        "caf\u{e9}/na\u{ef}ve.rs",
        0,
        Some(Range { start: 6, end: 10 }),
        14,
    );
    assert_eq!(
        spans
            .iter()
            .map(|span| span.content.clone())
            .collect::<Vec<_>>(),
        ["caf\u{e9}/", "na\u{ef}", "ve.rs"]
    );
    assert_eq!(spans[0].style, accent);
    assert_eq!(spans[1].style, bold);
    assert_eq!(spans[2].style, accent);
    // Cut inside the match: only the shown part reads bold.
    let spans = path_spans("\u{ef}ve.rs", 7, Some(Range { start: 6, end: 10 }), 14);
    assert_eq!(
        spans
            .iter()
            .map(|span| span.content.clone())
            .collect::<Vec<_>>(),
        ["", "\u{ef}v", "e.rs"]
    );
    assert_eq!(spans[1].style, bold);
    // No overlap: one accent span.
    let spans = path_spans("caf\u{e9}/", 0, Some(Range { start: 6, end: 10 }), 5);
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].style, accent);
    // No match: one accent span.
    let spans = path_spans("src/main.rs", 0, None, 12);
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].style, accent);
}

#[test]
fn alias_spans_bold_only_the_query() {
    use super::alias_spans;
    use ratatui::style::Style;
    let dim = Style::new().add_modifier(Modifier::DIM);
    let bold = dim.add_modifier(Modifier::BOLD);
    // Past the " /" prefix the query reads bold between dim ends.
    let spans = alias_spans("exit", "exi");
    assert_eq!(
        spans
            .iter()
            .map(|span| span.content.clone())
            .collect::<Vec<_>>(),
        [" /", "exi", "t"]
    );
    assert_eq!(spans[0].style, dim);
    assert_eq!(spans[1].style, bold);
    assert_eq!(spans[2].style, dim);
    // No match: one dim span.
    let spans = alias_spans("exit", "zzz");
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].style, dim);
}

#[test]
fn the_panel_draws_over_the_conversation() {
    let mut app = attached(80, 24);
    for n in 1..=6 {
        app.on_line(session_line(
            "s_aaaaaaaaaaaaaaaa",
            "turn_started",
            serde_json::json!({"input": [{"type": "message", "source": "driver",
                "content": [{"type": "text", "text": format!("prompt {n}")}]}]}),
        ));
        app.on_line(session_line(
            "s_aaaaaaaaaaaaaaaa",
            "turn_completed",
            serde_json::json!({"outcome": "completed"}),
        ));
    }
    type_text(&mut app, "/");
    // The panel's cells win over the conversation's: the barred row is
    // a `/` entry, not a transcript row.
    let buf = buffer(&app, 80, 24);
    let shown = screen(&app, 80, 24);
    let bars = barred(&buf);
    assert_eq!(bars.len(), 1, "{shown}");
    assert!(testkit::row_text(&buf, bars[0]).contains("home"), "{shown}");
}

#[test]
fn range_text_counts_bindings_on_both_sides() {
    // The line shows only while the list does not fit.
    assert_eq!(range_text(0, 8, 8), None);
    assert_eq!(range_text(0, 0, 0), None);
    // Neither end hidden: no counts, only where the rows sit.
    assert_eq!(
        range_text(0, 8, 41),
        Some("1–8 of 41 · ↓ 33 more".to_owned())
    );
    // The end shown: no "more" behind it.
    assert_eq!(range_text(0, 8, 9), Some("1–8 of 9 · ↓ 1 more".to_owned()));
    assert_eq!(range_text(1, 8, 9), Some("↑ 1 above · 2–9 of 9".to_owned()));
    // Scrolled: what hides above leads.
    assert_eq!(
        range_text(3, 8, 41),
        Some("↑ 3 above · 4–11 of 41 · ↓ 30 more".to_owned())
    );
    // Fewer drawn than matched, however many fit: the counts follow
    // the entries actually drawn.
    assert_eq!(range_text(0, 7, 8), Some("1–7 of 8 · ↓ 1 more".to_owned()));
    assert_eq!(
        range_text(3, 3, 23),
        Some("↑ 3 above · 4–6 of 23 · ↓ 17 more".to_owned())
    );
}

#[test]
fn cut_left_keeps_the_file_name() {
    // A fitting path keeps every cell and its start.
    assert_eq!(cut_left("a/b.rs", 24), ("a/b.rs".to_owned(), 0));
    assert_eq!(cut_left("ab/cd", 5), ("ab/cd".to_owned(), 0));
    // Past the width, the shared path rule keeps the last component and
    // adds the ellipsis before it when the separator fits.
    assert_eq!(
        cut_left("crates/doors/tests/serve_attach.rs", 24),
        ("/tests/serve_attach.rs".to_owned(), 12)
    );
    // An oversized basename is cut at its end; a fitting basename stays whole.
    assert_eq!(cut_left("ab/cdef", 5), ("cdef".to_owned(), 3));
    assert_eq!(cut_left("abcdef", 5), ("abcd…".to_owned(), 0));
    assert_eq!(
        cut_left("\u{65e5}\u{672c}\u{8a9e}/notes.rs", 8),
        ("notes.rs".to_owned(), 10)
    );
}

#[test]
fn match_in_prefers_the_file_name_then_the_path() {
    use std::ops::Range;
    // The name holds the query: the occurrence in the name.
    assert_eq!(
        match_in("src/main.rs", "main"),
        Some(Range { start: 4, end: 8 })
    );
    assert_eq!(
        match_in("src/main.rs", "MAIN"),
        Some(Range { start: 4, end: 8 })
    );
    // The name holds none of it: the first in the path.
    assert_eq!(match_in("src/main.rs", "sr"), Some(0..2));
    assert_eq!(match_in("src/main.rs", "zzz"), None);
    assert_eq!(match_in("src/main.rs", ""), None);
}

/// Eight windowed `/` rows named `n0` to `n7`.
fn windowed() -> Vec<crate::slash::Row> {
    (0..8)
        .map(|n| crate::slash::Row {
            name: format!("n{n}"),
            aliases: Vec::new(),
            description: format!("Does n{n}."),
            hint: None,
            tag: "skill".to_owned(),
            extension: false,
        })
        .collect()
}

/// A `/` panel of `total` matches with eight entries windowed from
/// `start`, the selection on `selected` among them.
fn panel(start: usize, total: usize, selected: usize) -> crate::completion_rows::Completions {
    crate::completion_rows::Completions {
        selected: Some(selected),
        rows: crate::completion_rows::Rows::Slash(windowed()),
        start,
        total,
        query: String::new(),
    }
}

/// An `@` panel of `total` paths with eight windowed from `start`,
/// the selection on `selected` among them.
fn file_panel(start: usize, total: usize, selected: usize) -> crate::completion_rows::Completions {
    let paths: Vec<String> = (0..8).map(|n| format!("f{n}.rs")).collect();
    crate::completion_rows::Completions {
        selected: Some(selected),
        rows: crate::completion_rows::Rows::Files(paths),
        start,
        total,
        query: String::new(),
    }
}

/// The body rows as text with whether each sits on the bar.
fn texts(rows: &[super::Row]) -> Vec<(String, bool)> {
    rows.iter()
        .map(|row| {
            let mut text: String = row.spans.iter().map(|span| span.content.as_ref()).collect();
            for span in &row.right {
                text.push_str(span.content.as_ref());
            }
            (text, row.barred)
        })
        .collect()
}

/// The fit window keeps the selection visible with exactly one bar,
/// and the range counts the entries actually drawn.
#[test]
fn fit_windows_around_the_selection_with_exactly_one_bar() {
    let bars = |drawn: &[(String, bool)]| drawn.iter().filter(|(_, barred)| *barred).count();
    // Nine body rows hold eight entries and the range.
    let drawn = texts(&super::body(&panel(0, 40, 5), 60, 9));
    assert_eq!(drawn.len(), 9);
    assert_eq!(bars(&drawn), 1, "{drawn:?}");
    assert!(drawn[5].0.contains("n5") && drawn[5].1, "{drawn:?}");
    assert!(drawn[8].0.contains("1–8 of 40 · ↓ 32 more"), "{drawn:?}");
    // Eight hold seven entries: the range keeps its row.
    let drawn = texts(&super::body(&panel(0, 40, 5), 60, 8));
    assert_eq!(drawn.len(), 8);
    assert_eq!(bars(&drawn), 1, "{drawn:?}");
    assert!(drawn[5].0.contains("n5") && drawn[5].1, "{drawn:?}");
    assert!(drawn[7].0.contains("1–7 of 40 · ↓ 33 more"), "{drawn:?}");
    // Seven hold six, still around the selection.
    let drawn = texts(&super::body(&panel(0, 40, 5), 60, 7));
    assert_eq!(drawn.len(), 7);
    assert_eq!(bars(&drawn), 1, "{drawn:?}");
    assert!(drawn[5].0.contains("n5") && drawn[5].1, "{drawn:?}");
    assert!(drawn[6].0.contains("1–6 of 40 · ↓ 34 more"), "{drawn:?}");
    // Room for one: the selection alone, counted where it sits.
    let drawn = texts(&super::body(&panel(0, 40, 5), 60, 1));
    assert_eq!(drawn.len(), 2);
    assert!(drawn[0].0.contains("n5") && drawn[0].1, "{drawn:?}");
    assert!(
        drawn[1].0.contains("↑ 5 above · 6–6 of 40 · ↓ 34 more"),
        "{drawn:?}"
    );
    // No room: still the selection alone; the frame clips the range.
    let floored = texts(&super::body(&panel(0, 40, 5), 60, 0));
    assert_eq!(floored, drawn);
    // All matches fit: every entry, no range.
    let drawn = texts(&super::body(&panel(0, 8, 0), 60, 8));
    assert_eq!(drawn.len(), 8);
    assert!(drawn[0].1, "{drawn:?}");
    assert!(
        drawn.iter().all(|(text, _)| !text.contains(" of ")),
        "{drawn:?}"
    );
    // One match hides: the range shows over seven entries.
    let drawn = texts(&super::body(&panel(0, 9, 0), 60, 8));
    assert_eq!(drawn.len(), 8);
    assert!(drawn[7].0.contains("1–7 of 9 · ↓ 2 more"), "{drawn:?}");
}

/// A short conversation with a long `/` list: the eleventh match stays
/// barred, counted of the whole list.
#[test]
fn short_conversation_slash_keeps_its_selection_barred() {
    let mut app = slash_list_with_skills();
    app.set_size(80, 12);
    type_text(&mut app, "/");
    let now = fakes::clock::FakeClock::new().now();
    for _ in 0..10 {
        assert_eq!(app.on_key(Key::Down, now), Effect::None);
    }
    let buf = buffer(&app, 80, 12);
    let shown = screen(&app, 80, 12);
    let bars = barred(&buf);
    // The selected match stays focused (`docs/tui.md`, "Slash commands").
    assert_eq!(bars.len(), 1, "{shown}");
    // `/hooks` follows `/tools` (`docs/tui.md`, "Slash commands"): ten downs bar `/context`.
    assert!(
        testkit::row_text(&buf, bars[0]).contains("context"),
        "{shown}"
    );
    // The range counts matching entries, not just visible rows; the total
    // follows the command table and fixture skill rows.
    let total = slash_total();
    assert!(shown.contains(&format!("of {total}")), "{shown}");
}

/// A short conversation with an `@` list: the third path stays barred,
/// counted of its list.
#[test]
fn short_at_keeps_its_selection_barred() {
    let mut app = attached(80, 12);
    type_text(&mut app, "@s");
    app.on_files(
        app.generation(),
        Ok(vec![
            "sa.rs".to_owned(),
            "sb.rs".to_owned(),
            "sc.rs".to_owned(),
            "sd.rs".to_owned(),
            "se.rs".to_owned(),
            "sf.rs".to_owned(),
            "sg.rs".to_owned(),
            "sh.rs".to_owned(),
            "si.rs".to_owned(),
            "sj.rs".to_owned(),
        ]),
    );
    let now = fakes::clock::FakeClock::new().now();
    for _ in 0..2 {
        assert_eq!(app.on_key(Key::Down, now), Effect::None);
    }
    let buf = buffer(&app, 80, 12);
    let shown = screen(&app, 80, 12);
    let bars = barred(&buf);
    assert_eq!(bars.len(), 1, "{shown}");
    assert!(
        testkit::row_text(&buf, bars[0]).contains("sc.rs"),
        "{shown}"
    );
    assert!(shown.contains("of 10"), "{shown}");
}

/// The fit window around the selection: its start and length.
#[test]
fn window_fits_around_the_selection() {
    // Everything fits: the whole list from the top.
    assert_eq!(super::window(5, 8, 9), (0, 8));
    // Short: the window ends at the selection's row and keeps it.
    assert_eq!(super::window(5, 8, 4), (2, 4));
    // At the end: the window's last row is the selection's.
    assert_eq!(super::window(9, 10, 2), (8, 2));
    // No room: still the selection alone; the frame clips the range.
    assert_eq!(super::window(5, 8, 0), (5, 1));
    // No entries: no window.
    assert_eq!(super::window(0, 0, 5), (0, 0));
}

/// The name column pads past its width only: exactly as wide means no
/// padding span, one wider means a single blank.
#[test]
fn name_spans_pads_only_past_the_column() {
    let texts = |spans: Vec<ratatui::text::Span<'static>>| {
        spans
            .iter()
            .map(|span| span.content.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(texts(super::name_spans("home", "", 4)), ["home"]);
    assert_eq!(texts(super::name_spans("home", "", 5)), ["home", " "]);
    assert_eq!(texts(super::name_spans("home", "ho", 4)), ["", "ho", "me"]);
}

/// The `@` fit window keeps the selection visible with exactly one
/// bar, and the range counts the entries actually drawn.
#[test]
fn files_fit_windows_around_the_selection_with_exactly_one_bar() {
    let bars = |drawn: &[(String, bool)]| drawn.iter().filter(|(_, barred)| *barred).count();
    // All eight fit: every path, no range.
    let drawn = texts(&super::body(&file_panel(0, 8, 0), 60, 8));
    assert_eq!(drawn.len(), 8);
    assert_eq!(bars(&drawn), 1, "{drawn:?}");
    assert!(drawn[0].1, "{drawn:?}");
    assert!(
        drawn.iter().all(|(text, _)| !text.contains(" of ")),
        "{drawn:?}"
    );
    // One hides: seven paths and the range over them.
    let drawn = texts(&super::body(&file_panel(0, 9, 0), 60, 8));
    assert_eq!(drawn.len(), 8);
    assert_eq!(bars(&drawn), 1, "{drawn:?}");
    assert!(drawn[7].0.contains("1–7 of 9 · ↓ 2 more"), "{drawn:?}");
    // Scrolled past the app window with a short fit: the range starts
    // where the drawn entries sit in the whole list.
    let drawn = texts(&super::body(&file_panel(3, 40, 5), 60, 5));
    assert_eq!(bars(&drawn), 1, "{drawn:?}");
    assert!(drawn[3].0.contains("f5.rs") && drawn[3].1, "{drawn:?}");
    assert!(
        drawn
            .last()
            .is_some_and(|(text, _)| text.contains("↑ 5 above · 6–9 of 40 · ↓ 31 more")),
        "{drawn:?}"
    );
}

/// A scrolled `/` window with a short fit: the range starts where the
/// drawn entries sit in the whole list, with a non-zero app start and
/// a non-zero fit offset whose sum, difference and product all differ.
#[test]
fn slash_range_counts_from_the_entries_actually_drawn() {
    let drawn = texts(&super::body(&panel(3, 40, 5), 60, 5));
    assert_eq!(
        drawn.iter().filter(|(_, barred)| *barred).count(),
        1,
        "{drawn:?}"
    );
    assert!(drawn[3].0.contains("n5") && drawn[3].1, "{drawn:?}");
    assert!(
        drawn
            .last()
            .is_some_and(|(text, _)| text.contains("↑ 5 above · 6–9 of 40 · ↓ 31 more")),
        "{drawn:?}"
    );
}

#[test]
fn slash_replaced() {
    let mut app = attached(160, 48);
    let asked = app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "reloaded",
        serde_json::json!({"servers": {"kept": [], "restarted": [], "started": [],
            "stopped": []}, "extensions": []}),
    ));
    assert_eq!(asked.len(), 1);
    let asked: serde_json::Value = serde_json::from_str(&asked[0]).unwrap_or_default();
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "command_accepted",
        serde_json::json!({"command_id": asked["id"], "result": {"commands": [
            {"name": "model", "description": "Picks a fast model.", "argument_hint": "[speed]",
             "tag": "acme", "extension": true},
            {"name": "model", "description": "The model skill.", "tag": "skill"}]}}),
    ));
    type_text(&mut app, "/mo");
    let shown = screen(&app, 160, 48);
    assert!(
        shown.contains("model") && shown.contains("Picks a fast model."),
        "{shown}"
    );
    assert!(shown.contains("acme"), "{shown}");
    assert!(!shown.contains("The model skill"), "{shown}");
    insta::assert_snapshot!("slash-replaced", shown);
}
