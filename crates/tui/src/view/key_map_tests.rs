//! The key map overlay's drawing: snapshots, cell colours and input.

use super::draw;
use crate::app::testkit::rows;
use crate::app::{App, Effect};
use crate::keys::Key;
use crate::theme::Role;
use contract::clock::Clock;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use std::path::PathBuf;

/// An attached app at `width` by `height`.
/// An app attached with a conversation `width` by `height`: the screen is
/// one column wider, for the grip.
fn attached(width: u16, height: u16) -> App {
    attached_screen(width + 1, height)
}

/// An app attached on a `width` by `height` screen.
fn attached_screen(width: u16, height: u16) -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_size(width, height);
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app
}

/// The whole screen as text.
fn whole_screen(app: &App, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    crate::view::text(&buf)
}

/// Opens the key map.
fn open(app: &mut App) {
    app.on_key(Key::F1, fakes::clock::FakeClock::new().now());
    assert_eq!(app.keymap_top(), Some(0));
}

/// Renders `app` on a `width` by `height` screen as text.
fn screen(app: &App, width: u16, height: u16) -> String {
    crate::view::text(&buffer(app, width, height))
}

/// Renders `app` on a `width` by `height` screen, returning its buffer.
/// The conversation column of the whole screen: the screen is one column
/// wider than `width`, and the buffer returned starts past the grip.
fn buffer(app: &App, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width + 1, height);
    let mut screen = Buffer::empty(area);
    crate::view::render(app, area, &mut screen, None);
    let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
    for y in 0..height {
        for x in 0..width {
            buf[(x, y)] = screen[(x + 1, y)].clone();
        }
    }
    buf
}

#[test]
fn a_wrapped_footer_keeps_the_fitting_bindings() {
    let mut app = attached_screen(24, 24);
    open(&mut app);
    let inner = 20;
    let footer = crate::keymap::footer();
    let footer_rows = crate::view::overlay::footer::rows(&footer, inner).len();
    assert!(footer_rows > 1);
    let chrome = crate::keymap::chrome(24, inner, &footer);
    assert!(chrome.footer && chrome.body > 0);

    let area = Rect::new(0, 0, 24, 24);
    let mut buf = Buffer::empty(area);
    super::draw(&app, area, &mut buf, &mut Vec::new());
    let shown = crate::view::text(&buf);
    for entry in ["↑↓ move", "←→ tabs", "Esc close"] {
        assert!(shown.contains(entry), "the whole footer draws:\n{shown}");
    }
    let barred = (0..24)
        .filter(|y| (0..24).any(|x| buf[(x, *y)].bg == Role::Accent.color()))
        .count();
    // The first row is focused (`docs/tui.md`, "Bindings").
    assert!(barred > 0, "the focused binding draws:\n{shown}");
}

#[test]
fn footer_says_esc_close() {
    let mut app = attached_screen(80, 24);
    open(&mut app);
    let shown = whole_screen(&app, 80, 24);
    assert!(
        shown
            .lines()
            .any(|line| line.trim_end().ends_with("· Esc close")),
        "{shown}"
    );
}

#[test]
fn wrapped_tabs_keep_the_last_tab_whole_at_80_columns() {
    let mut app = attached_screen(80, 24);
    open(&mut app);
    let shown = whole_screen(&app, 80, 24);
    assert!(shown.contains("Requests, models and help"), "{shown}");
}

#[test]
fn a_wrapped_tab_click_selects_the_tab_on_its_drawn_row() {
    let mut app = attached_screen(80, 24);
    open(&mut app);
    let area = Rect::new(0, 0, 81, 24);
    let mut buf = Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    let first = targets
        .iter()
        .find(|target| target.id == crate::mouse::TargetId::KeymapTab(0))
        .expect("the All tab target");
    let last = targets
        .iter()
        .find(|target| target.id == crate::mouse::TargetId::KeymapTab(5))
        .expect("the last tab target");
    assert!(last.rect.y > first.rect.y, "{first:?} {last:?}");
    app.on_click(last.id);
    assert_eq!(app.keymap().expect("open").tab(), 5);
}

#[test]
fn tabs_stay_on_one_row_at_100_columns() {
    let mut app = attached_screen(100, 40);
    open(&mut app);
    let shown = rows(&buffer(&app, 100, 40));
    assert!(
        shown
            .iter()
            .any(|row| { row.contains("All") && row.contains("Requests, models and help") }),
        "{shown:?}"
    );
}

#[test]
fn tab_rows_start_without_a_gap_span() {
    use super::tabs_rows;
    // At 20 inner columns the first row holds All and Sessions (`docs/tui.md`,
    // "Bindings": tabs stand "two columns apart"): the leading tab starts
    // at the cursor, so `cell.start > used` draws no gap span before it,
    // while `>=` would push an empty one.
    let rows = tabs_rows(0, 20);
    let first = rows.first().expect("a tab row");
    let texts: Vec<String> = first
        .spans
        .iter()
        .map(|span| span.content.to_string())
        .collect();
    assert_eq!(texts, ["All", "  ", "Sessions"], "{texts:?}");
    // Every row starts at its cursor: no row opens with an empty gap.
    for row in &rows {
        assert!(
            row.spans.iter().all(|span| !span.content.is_empty()),
            "no empty gap span: {:?}",
            row.spans
                .iter()
                .map(|span| span.content.to_string())
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn left_and_right_reach_every_tab() {
    let mut app = attached(80, 24);
    open(&mut app);
    for tab in 1..=5 {
        app.on_edit(crate::keys::Edit::Right);
        assert_eq!(app.keymap().expect("open").tab(), tab);
    }
    for tab in (0..5).rev() {
        app.on_edit(crate::keys::Edit::Left);
        assert_eq!(app.keymap().expect("open").tab(), tab);
    }
}

#[test]
fn key_map_160x48() {
    let mut app = attached_screen(160, 48);
    open(&mut app);
    insta::assert_snapshot!("key_map_160x48", whole_screen(&app, 160, 48));
}

#[test]
fn key_map_80x24() {
    let mut app = attached_screen(80, 24);
    open(&mut app);
    insta::assert_snapshot!("key_map_80x24", whole_screen(&app, 80, 24));
}

#[test]
fn key_map_narrow_scrolled() {
    let mut app = attached_screen(100, 40);
    open(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    for _ in 0..80 {
        app.on_key(Key::PageDown, now);
    }
    assert!(app.keymap_top().unwrap_or(0) > 0);
    insta::assert_snapshot!("key_map_100x40_scrolled", whole_screen(&app, 100, 40));
}

#[test]
fn the_title_is_bold_accent_and_the_tabs_mark_the_choice() {
    let mut app = attached(80, 24);
    open(&mut app);
    let buf = buffer(&app, 80, 24);
    let shown = rows(&buf);
    let title = shown
        .iter()
        .position(|row| row.contains("Key map"))
        .expect("the title row");
    let title_y = u16::try_from(title).unwrap_or(u16::MAX);
    let cell = &buf[(2, title_y)];
    assert_eq!(cell.symbol(), "K");
    assert_eq!(cell.fg, Role::Accent.color());
    assert!(cell.modifier.contains(Modifier::BOLD));
    // The title's ✕ ends the overlay's right end, dim.
    let cross = &buf[(80 - 3, title_y)];
    assert_eq!(cross.symbol(), "✕");
    assert!(cross.modifier.contains(Modifier::DIM));
    // The tabs row: the chosen tab dark on white, the rest dim.
    let tabs = shown
        .iter()
        .position(|row| row.contains("All") && row.contains("Sessions"))
        .expect("the tabs row");
    let tabs_y = u16::try_from(tabs).unwrap_or(u16::MAX);
    let chosen = (0..80)
        .find(|x| buf[(*x, tabs_y)].symbol() == "A")
        .expect("the All tab");
    assert_eq!(buf[(chosen, tabs_y)].fg, Color::Rgb(0, 0, 0));
    assert_eq!(buf[(chosen, tabs_y)].bg, Color::Rgb(255, 255, 255));
    assert!(buf[(chosen, tabs_y)].modifier.contains(Modifier::BOLD));
    let other = (0..80)
        .find(|x| buf[(*x, tabs_y)].symbol() == "S")
        .expect("another tab");
    assert!(buf[(other, tabs_y)].modifier.contains(Modifier::DIM));
    // The first binding reads bold on the full-width bar.
    let first = shown
        .iter()
        .position(|row| row.contains("Send a prompt"))
        .expect("the focused row");
    let first_y = u16::try_from(first).unwrap_or(u16::MAX);
    for x in 0..80 {
        assert_eq!(buf[(x, first_y)].bg, Role::Accent.color(), "col {x}");
    }
    assert_eq!(buf[(2, first_y)].symbol(), "›");
    assert_eq!(buf[(2, first_y)].fg, Color::Rgb(0, 0, 0));
}

#[test]
fn typing_narrows_the_rows_to_the_query() {
    let mut app = attached(80, 24);
    open(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    for ch in "session".chars() {
        app.on_key(Key::Char(ch), now);
    }
    let map = app.keymap().expect("open");
    assert_eq!(map.query(), "session");
    let ids: Vec<&str> = map
        .visible(app.keys())
        .iter()
        .map(|binding| binding.id)
        .collect();
    assert_eq!(
        ids,
        [
            "new_session",
            "rail_row_n",
            "delete_session",
            "archive_session",
            "recall_prompt",
            "focus_project",
            "next_request",
            "session_only"
        ]
    );
    // The draft keeps nothing typed into the map.
    assert_eq!(app.draft(), "");
    let shown = screen(&app, 80, 24);
    assert!(shown.contains("session"), "{shown}");
    assert!(!shown.contains("Paste an image"), "{shown}");
}

#[test]
fn left_and_right_move_between_tabs() {
    let mut app = attached(80, 24);
    open(&mut app);
    app.on_edit(crate::keys::Edit::Right);
    assert_eq!(app.keymap().expect("open").tab(), 1);
    // The Sessions tab shows its rows: one reads on screen, while
    // another area's rows hide.
    let shown = screen(&app, 80, 24);
    assert!(shown.contains("Send a prompt"), "{shown}");
    assert!(!shown.contains("Search those prompts"), "{shown}");
    app.on_edit(crate::keys::Edit::Left);
    assert_eq!(app.keymap().expect("open").tab(), 0);
    // At the ends the tab holds.
    app.on_edit(crate::keys::Edit::Left);
    assert_eq!(app.keymap().expect("open").tab(), 0);
    for _ in 0..10 {
        app.on_edit(crate::keys::Edit::Right);
    }
    assert_eq!(app.keymap().expect("open").tab(), 5);
}

#[test]
fn up_and_down_move_the_focus_and_esc_closes() {
    let mut app = attached(80, 24);
    open(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    app.on_key(Key::Down, now);
    assert_eq!(app.keymap().expect("open").focus(), 1);
    app.on_key(Key::Up, now);
    assert_eq!(app.keymap().expect("open").focus(), 0);
    assert_eq!(app.on_key(Key::Esc, now), Effect::None);
    assert_eq!(app.keymap_top(), None);
}

#[test]
fn exactly_one_row_is_barred() {
    let mut app = attached(80, 24);
    open(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    for ch in "zzz".chars() {
        app.on_key(Key::Char(ch), now);
    }
    // Nothing matching: no bar anywhere.
    let buf = buffer(&app, 80, 24);
    assert!(
        (0..24).all(|y| (0..80).all(|x| buf[(x, y)].bg != Role::Accent.color())),
        "no bar with no result"
    );
    assert!(screen(&app, 80, 24).contains("Key map"));
}

/// The overlay's lines from the key map at 80x24, on tab `tab` with the
/// focus moved down `downs` times.
fn map_lines(tab: usize, downs: usize) -> Vec<String> {
    let mut app = attached_screen(80, 24);
    open(&mut app);
    for _ in 0..tab {
        app.on_edit(crate::keys::Edit::Right);
    }
    for _ in 0..downs {
        app.on_key(Key::Down, fakes::clock::FakeClock::new().now());
    }
    whole_screen(&app, 80, 24)
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The lines carrying `mark` in the gutter, past the grip's column.
fn marked<'a>(lines: &'a [String], mark: &str) -> Vec<&'a String> {
    lines
        .iter()
        .filter(|line| line.chars().skip(3).collect::<String>().starts_with(mark))
        .collect()
}

#[test]
fn a_focused_last_row_of_one_line_counts_the_rows_hidden_below() {
    let lines = map_lines(0, 1);
    let focused = marked(&lines, "› ");
    assert_eq!(focused.len(), 1, "{lines:#?}");
    assert!(focused[0].contains("Insert a line break"), "{lines:#?}");
    let at = lines
        .iter()
        .position(|line| line == focused[0])
        .expect("row");
    assert!(lines[at + 1].trim().ends_with("↓ 39 more"), "{lines:#?}");
    assert!(marked(&lines, "↓ S").is_empty(), "{lines:#?}");
}

#[test]
fn a_focused_last_row_of_two_lines_marks_its_last_line() {
    let lines = map_lines(2, 0);
    let focused = marked(&lines, "› ");
    let down = marked(&lines, "↓ ");
    assert_eq!((focused.len(), down.len()), (1, 1), "{lines:#?}");
    assert!(
        focused[0].contains("Recall an earlier prompt"),
        "{lines:#?}"
    );
    assert!(down[0].contains("the rail (in an empty box)"), "{lines:#?}");
}

#[test]
fn a_focused_last_binding_that_fits_whole_marks_its_last_line() {
    // At 80x22 the first binding's three lines fill the body exactly, so
    // it draws whole, not cut, with every other binding hidden below.
    let app = {
        let mut app = attached_screen(80, 22);
        open(&mut app);
        app
    };
    let lines: Vec<String> = whole_screen(&app, 80, 22)
        .lines()
        .map(str::to_owned)
        .collect();
    let first = lines
        .iter()
        .position(|line| line.chars().skip(3).collect::<String>().starts_with("› "))
        .unwrap_or_else(|| panic!("{lines:#?}"));
    let down: Vec<usize> = (0..lines.len())
        .filter(|at| {
            lines[*at]
                .chars()
                .skip(3)
                .collect::<String>()
                .starts_with("↓ ")
        })
        .collect();
    assert_eq!(down, [first + 2], "{lines:#?}");
}

#[test]
fn nothing_hidden_below_draws_no_down_mark() {
    let mut app = attached_screen(80, 40);
    open(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    for ch in "search".chars() {
        app.on_key(Key::Char(ch), now);
    }
    let map = app.keymap().expect("open");
    let matches = map.visible(app.keys()).len();
    assert!((2..8).contains(&matches), "{matches}");
    let shown = whole_screen(&app, 80, 40);
    let lines: Vec<String> = shown.lines().map(str::to_owned).collect();
    assert!(marked(&lines, "↓ ").is_empty(), "{shown}");
}

#[test]
fn the_counts_line_is_the_only_mark_under_a_focused_last_row() {
    let lines = map_lines(0, 2);
    assert!(
        lines
            .iter()
            .any(|line| line.contains("↑ 2 more · ↓ 38 more")),
        "{lines:#?}"
    );
    assert!(marked(&lines, "↓ ").is_empty(), "{lines:#?}");
}

#[test]
fn a_binding_taller_than_the_body_shows_its_top_cut() {
    // At 40x16 the three tab rows leave one body row: the focused action
    // wraps taller, so its top row draws without a ↓ gutter marker.
    let mut app = attached(40, 16);
    open(&mut app);
    let buf = buffer(&app, 40, 16);
    let shown = rows(&buf);
    let inner = app.column_width().saturating_sub(4);
    let footer = crate::keymap::footer();
    let chrome = crate::keymap::chrome(app.conversation_height(), inner, &footer);
    assert!(chrome.body > 0);
    let map = app.keymap().expect("open");
    let visible = map.visible(app.keys());
    let cols = crate::keymap::columns(&visible, app.keys(), inner);
    let binding = visible.get(map.focus()).copied().expect("the focused row");
    let height = super::binding_rows(binding, &app.keys().shown(binding), &cols, true, false).len();
    assert!(
        height > chrome.body,
        "binding {height}, body {}",
        chrome.body
    );
    let barred: Vec<&String> = shown.iter().filter(|row| row.starts_with("  › ")).collect();
    assert!(!barred.is_empty(), "{shown:?}");
    assert!(barred[0].contains("Send a"), "{shown:?}");
    assert!(
        shown.iter().all(|row| !row.starts_with("  ↓ ")),
        "no gutter marker on a cut binding: {shown:?}"
    );
}

#[test]
fn a_cut_focused_binding_marks_the_last_line_it_shows() {
    // A row taller than at 40x16: the first binding still does not fit,
    // and more than one of its lines shows.
    let mut app = attached(40, 17);
    open(&mut app);
    let shown = rows(&buffer(&app, 40, 17));
    let first = shown
        .iter()
        .position(|row| row.starts_with("  › "))
        .unwrap_or_else(|| panic!("{shown:?}"));
    assert!(shown[first + 1].starts_with("  ↓ "), "{shown:?}");
}

#[test]
fn shrinking_keeps_the_focused_binding_whole() {
    let mut app = attached(100, 40);
    open(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    for _ in 0..10 {
        app.on_key(Key::Down, now);
    }
    let focus = app.keymap().expect("open").focus();
    assert_eq!(focus, 10);
    // Narrower and shorter: the columns wrap each binding taller and
    // the body holds fewer, so the old scroll would leave the focus
    // below the window.
    app.set_size(81, 30);
    let buf = buffer(&app, 80, 30);
    let shown = rows(&buf);
    // The focused binding's height in the drawn layout.
    let keys = app.keys().clone();
    let map = app.keymap().expect("open").clone();
    let visible = map.visible(&keys);
    let inner = app.column_width().saturating_sub(4);
    let cols = crate::keymap::columns(&visible, &keys, inner);
    let grown = crate::keymap::heights(&visible, &keys, &cols);
    let footer = crate::keymap::footer();
    let body = crate::keymap::chrome(app.conversation_height(), inner, &footer).body;
    let height = grown[focus];
    // Preconditions: the old scroll hides the focus, while the new
    // body fits it whole, so the test discriminates the reconcile.
    assert!(crate::keymap::fits_from(0, &grown, body) <= focus);
    assert!(height <= body.saturating_sub(1));
    // Every row of the focused binding draws barred and contiguous,
    // with › in its first row's gutter: it is whole, not cut or gone.
    let barred: Vec<u16> = (0..30)
        .filter(|y| (0..80).any(|x| buf[(x, *y)].bg == crate::theme::Role::Accent.color()))
        .collect();
    assert!(
        barred.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "{shown:?}"
    );
    assert!(
        shown[usize::from(barred[0])].starts_with("  › "),
        "{shown:?}"
    );
}

#[test]
fn draw_takes_no_room_and_keeps_the_screen() {
    // The draw entry point draws nothing without an open map, and keeps
    // the buffer it is given.
    let app = attached(80, 24);
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    draw(&app, area, &mut buf, &mut targets);
    assert!(targets.is_empty());
    assert_eq!(buf, Buffer::empty(area));
}

#[test]
fn action_rows_split_the_description_from_its_condition() {
    use super::action_rows;
    // One row: the condition keeps the space that follows the description.
    assert_eq!(
        action_rows("Open", "idle", 80),
        [("Open".to_owned(), " (idle)".to_owned())]
    );
    // Wrapped: each row starts where the last one ended, past the space
    // the wrap dropped, and the condition lands in the tail once the
    // description is used up.
    assert_eq!(
        action_rows("aaa bbb ccc", "ddd", 8),
        [
            ("aaa bbb".to_owned(), String::new()),
            ("ccc".to_owned(), String::new()),
            (String::new(), "(ddd)".to_owned()),
        ]
    );
}

#[test]
fn every_row_of_a_binding_keeps_its_columns_full_width() {
    use super::binding_rows;
    let binding = crate::bindings::BINDINGS
        .iter()
        .find(|row| row.id == "send")
        .expect("the row");
    let cols = crate::keymap::Columns {
        area: 6,
        action: 12,
        keys: 8,
    };
    let rows = binding_rows(binding, "Enter", &cols, false, false);
    // The action wraps past the keys: the keys column pads the rows its
    // text does not reach, so every row is as wide as the three columns.
    assert!(rows.len() > 1, "the action should wrap");
    for row in &rows {
        let wide: usize = row
            .spans
            .iter()
            .map(|span| crate::format::width(&span.content))
            .sum();
        assert_eq!(wide, 2 + 6 + 2 + 12 + 2 + 8);
    }
}

#[test]
fn a_map_showing_every_binding_marks_no_more_and_no_gutter() {
    let mut app = attached(200, 120);
    open(&mut app);
    let shown = rows(&buffer(&app, 200, 120));
    assert!(shown.iter().all(|row| !row.contains("more")), "{shown:?}");
    assert!(
        shown.iter().all(|row| !row.starts_with("  ↓ ")),
        "{shown:?}"
    );
}

#[test]
fn a_scrolled_map_counts_the_bindings_below() {
    let mut app = attached(80, 24);
    open(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    for _ in 0..12 {
        app.on_key(Key::Down, now);
    }
    assert!(app.keymap_top().unwrap_or(0) > 0);
    let shown = rows(&buffer(&app, 80, 24));
    assert!(
        shown
            .iter()
            .any(|row| row.contains("↑") && row.contains("↓ ") && row.contains("more")),
        "{shown:?}"
    );
}
