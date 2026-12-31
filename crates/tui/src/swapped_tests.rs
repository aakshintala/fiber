//! Tests for the views' frame: the selection's keys and scrolling, and
//! what the frame draws (`docs/tui.md`, "Swapped views").

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use super::{
    Chrome, FRAME_INSET, Frame, Ink, Inline, List, SplitBody, Spot, TitleAccessory, about,
    body_width, compact, draw_footer, render, rows_height, step_target, wheel_targets_window,
    wheel_window, wrap_cursor, wrap_step,
};
use crate::keys::Key;
use crate::mouse::TargetId;
use crate::rows::Join;
use crate::theme::Role;

// The frame's shared body width keeps its two-column inset on each side.
#[test]
fn frame_inset_and_body_width_are_shared() {
    assert_eq!(body_width(80), 76);
    assert_eq!(body_width(3), 0);
    assert_eq!(body_width(0), 0);
    assert_eq!(FRAME_INSET, 4);
}

// Up/Down wrap past either end (`docs/tui.md`, "Swapped views").
#[test]
fn wrap_step_handles_empty_single_and_both_directions() {
    assert_eq!(wrap_step(7, 0, 1), 7);
    assert_eq!(wrap_step(0, 1, 1), 0);
    assert_eq!(wrap_step(0, 1, -1), 0);
    assert_eq!(wrap_step(0, 4, -1), 3);
    assert_eq!(wrap_step(3, 4, 1), 0);
    assert_eq!(wrap_step(1, 4, 6), 3);
    assert_eq!(wrap_step(1, 4, -6), 3);
}

// Up/Down wrap past either end (`docs/tui.md`, "Swapped views").
#[test]
fn wrap_cursor_wraps_and_keeps_empty_rows() {
    assert_eq!(wrap_cursor::<usize>(&[], 3, true), 3);
    assert_eq!(wrap_cursor(&[2, 5, 9], 2, false), 9);
    assert_eq!(wrap_cursor(&[2, 5, 9], 9, true), 2);
}

// Up/Down wrap past either end (`docs/tui.md`, "Swapped views").
#[test]
fn step_target_wraps_sparse_targets_and_keeps_empty() {
    assert_eq!(step_target(&[], 4, true), 4);
    assert_eq!(step_target(&[2], 2, true), 2);
    assert_eq!(step_target(&[1, 4, 8], 8, true), 1);
    assert_eq!(step_target(&[1, 4, 8], 1, false), 8);
    assert_eq!(step_target(&[1, 4, 8], 4, true), 8);
    assert_eq!(step_target(&[1, 4, 8], 4, false), 1);
}

/// A list after pressing `keys` over `rows` rows shown `height` at a time.
fn pressed(keys: &[Key], rows: usize, height: usize) -> List {
    let mut list = List::default();
    for key in keys {
        list.key(key, rows, height);
    }
    list
}

/// Wheel steps shift three displayed rows; focus lands on the nearest
/// shown target (`docs/tui.md`, "Swapped views").
#[test]
fn wheel_targets_window_moves_three_rows_and_clamps_to_targets() {
    assert_eq!(
        wheel_targets_window(false, 2, 0, 20, 6, &[0, 2, 5, 7, 9]),
        (5, 3)
    );
    // A stale stored top steps from what is visible: keyboard focus on
    // row 15 renders at top 10, so one step down reaches top 13 with the
    // focus still on screen (`docs/tui.md`, "Swapped views").
    assert_eq!(
        wheel_targets_window(false, 15, 3, 20, 6, &[0, 2, 5, 7, 9]),
        (15, 13)
    );
    assert_eq!(wheel_targets_window(false, 1, 0, 20, 6, &[]), (1, 3));
    assert_eq!(wheel_targets_window(false, 1, 0, 20, 0, &[1, 2]), (1, 0));
}

/// ↓ on the last row focuses the first, ↑ on the first focuses the
/// last (`docs/tui.md`, "Swapped views").
#[test]
fn selection_wraps_past_either_end() {
    // ↑ on the first row goes to the last, and the key says so.
    let mut list = List::default();
    assert!(list.key(&Key::Up, 5, 10));
    assert_eq!(list.selected(), 4);
    // ↓ on the last row goes to the first, and the key says so.
    assert!(list.key(&Key::Down, 5, 10));
    assert_eq!(list.selected(), 0);
    // Just inside either end still steps to the neighbour.
    let list = pressed(&vec![Key::Down; 4], 5, 10);
    assert_eq!(list.selected(), 4);
    let list = pressed(&[Key::Down, Key::Up], 5, 10);
    assert_eq!(list.selected(), 0);
    // A full turn down five rows lands back on the first.
    let list = pressed(&vec![Key::Down; 5], 5, 10);
    assert_eq!(list.selected(), 0);
    // A two-position list wraps like a pair of tabs.
    let list = pressed(&[Key::Up], 2, 10);
    assert_eq!(list.selected(), 1);
    let list = pressed(&vec![Key::Down; 2], 2, 10);
    assert_eq!(list.selected(), 0);
    // Pages still clamp at both ends.
    let list = pressed(&[Key::PageDown, Key::PageDown], 5, 3);
    assert_eq!(list.selected(), 4);
    let list = pressed(&[Key::Down, Key::PageUp], 5, 3);
    assert_eq!(list.selected(), 0);
    // A zero-height window moves nothing.
    let mut list = List::default();
    assert!(!list.key(&Key::Up, 5, 0));
    assert!(!list.key(&Key::Down, 5, 0));
    assert_eq!((list.selected(), list.top()), (0, 0));
}

#[test]
fn page_moves_by_the_height_less_one() {
    let mut list = List::default();
    assert!(list.key(&Key::PageDown, 100, 10));
    assert_eq!(list.selected(), 9);
    assert!(list.key(&Key::PageUp, 100, 10));
    assert_eq!(list.selected(), 0);
    // At the top a page still stops, and the key says so.
    assert!(!list.key(&Key::PageUp, 100, 10));
    // At the top ↑ wraps to the last row, and the key says so.
    assert!(list.key(&Key::Up, 100, 10));
    assert_eq!(list.selected(), 99);
    // A one-row view still moves by one.
    let mut list = List::default();
    assert!(list.key(&Key::PageDown, 100, 1));
    assert_eq!(list.selected(), 1);
    // Any other key leaves it.
    assert!(!list.key(&Key::Enter, 100, 10));
    assert_eq!(list.selected(), 1);
}

#[test]
fn scroll_keeps_the_selection_in_view() {
    for height in [1, 3, 10] {
        let mut list = List::default();
        for _ in 0..19 {
            list.key(&Key::Down, 20, height);
            assert!(list.top() <= list.selected(), "height {height}");
            assert!(list.selected() < list.top() + height, "height {height}");
        }
        assert_eq!(list.selected(), 19, "height {height}");
        assert_eq!(list.top(), 20 - height, "height {height}");
        // One more ↓ wraps to the first row, still in view.
        assert!(list.key(&Key::Down, 20, height), "height {height}");
        assert_eq!((list.selected(), list.top()), (0, 0), "height {height}");
        for _ in 0..20 {
            list.key(&Key::Up, 20, height);
            assert!(list.top() <= list.selected(), "height {height}");
            assert!(list.selected() < list.top() + height, "height {height}");
        }
        assert_eq!((list.selected(), list.top()), (0, 0), "height {height}");
    }
}

/// ↑ and ↓ wrap past either end of the entries that take a key, in
/// both directions; pages never reach this path (`docs/tui.md`, "Swapped views").
#[test]
fn key_over_wraps_past_either_end_of_takes() {
    let takes = vec![0, 3, 6];
    let mut list = List::default();
    list.select(0, 9, 4);
    // ↑ on the first entry goes to the last, and the key says so.
    assert!(list.key_over(&Key::Up, 9, 4, &takes));
    assert_eq!(list.selected(), 6);
    // ↓ on the last entry goes to the first, and the key says so.
    assert!(list.key_over(&Key::Down, 9, 4, &takes));
    assert_eq!(list.selected(), 0);
    // Between entries it still steps to the neighbour.
    assert!(list.key_over(&Key::Down, 9, 4, &takes));
    assert_eq!(list.selected(), 3);
    assert!(list.key_over(&Key::Up, 9, 4, &takes));
    assert_eq!(list.selected(), 0);
    // A two-entry list wraps like a pair of tabs.
    let pair = vec![0, 1];
    let mut list = List::default();
    assert!(list.key_over(&Key::Up, 2, 10, &pair));
    assert_eq!(list.selected(), 1);
    assert!(list.key_over(&Key::Down, 2, 10, &pair));
    assert_eq!(list.selected(), 0);
    // With no entries it moves as `key` does, which wraps too.
    let mut list = List::default();
    assert!(list.key_over(&Key::Up, 5, 10, &[]));
    assert_eq!(list.selected(), 4);
    // Any other key leaves it.
    let mut list = List::default();
    list.select(3, 9, 4);
    assert!(!list.key_over(&Key::Enter, 9, 4, &takes));
    assert_eq!(list.selected(), 3);
}

/// The line window sets the selection and the top independently: a
/// selected line may sit above the first shown one, which `select`
/// never produces since it keeps the top at or below the selection
/// (`docs/tui.md`, "Swapped views").
#[test]
fn line_window_sets_selection_and_top_independently() {
    let mut list = List::gutter();
    list.set_line_window(2, 3);
    assert_eq!((list.selected(), list.top()), (2, 3));
    assert!(list.is_gutter());
    // `select` on the same selected line keeps the top below it.
    let mut selected = List::gutter();
    selected.select(2, 10, 4);
    assert_eq!(selected.selected(), 2);
    assert!(selected.top() <= selected.selected());
    assert!(selected.is_gutter());
}

#[test]
fn an_empty_list_ignores_every_key() {
    for key in [Key::Up, Key::Down, Key::PageUp, Key::PageDown] {
        let mut list = List::default();
        assert!(!list.key(&key, 0, 10));
        assert_eq!((list.selected(), list.top()), (0, 0));
    }
}

#[test]
fn a_cell_with_a_spot_gets_a_target_over_its_text() {
    let area = Rect::new(0, 0, 20, 4);
    let mut buf = Buffer::empty(area);
    let mut shown = frame(0);
    shown.below.clear();
    shown.rows = vec![vec![
        ("ab".to_owned(), None, Ink::Plain),
        (
            "[x]".to_owned(),
            Some(Spot::Switch { row: 0, at: 0 }),
            Ink::Plain,
        ),
    ]];
    let mut targets = Vec::new();
    render(&shown, area, &mut buf, &mut targets);
    let switch = targets
        .iter()
        .find(|target| target.id == TargetId::View(Spot::Switch { row: 0, at: 0 }))
        .unwrap_or_else(|| panic!("no switch target in {targets:?}"));
    assert_eq!(switch.rect.x, 4);
    assert_eq!(switch.rect.width, 3);
}

#[test]
fn zero_height_keeps_the_selection() {
    let mut list = List::default();
    list.key(&Key::Down, 5, 3);
    assert!(!list.key(&Key::Down, 5, 0));
    assert_eq!((list.selected(), list.top()), (1, 0));
}

#[test]
fn a_shrunk_list_clamps_on_select() {
    let mut list = List::default();
    list.select(9, 10, 3);
    list.select(list.selected(), 4, 3);
    assert_eq!(list.selected(), 3);
    assert!(list.top() <= 3);
}

#[test]
fn compact_counts_stay_exact_under_a_thousand() {
    for (tokens, said) in [(0, "0"), (1, "1"), (999, "999")] {
        assert_eq!(compact(tokens), said);
    }
}

#[test]
fn compact_counts_round_half_up_to_whole_thousands() {
    for (tokens, said) in [
        (1000, "1k"),
        (1499, "1k"),
        (1500, "2k"),
        (15_000, "15k"),
        (120_000, "120k"),
        (268_000, "268k"),
        (400_000, "400k"),
        (999_499, "999k"),
    ] {
        assert_eq!(compact(tokens), said, "{tokens}");
    }
}

#[test]
fn compact_counts_past_a_million_read_in_millions() {
    for (tokens, said) in [(999_500, "1M"), (1_000_000, "1M")] {
        assert_eq!(compact(tokens), said, "{tokens}");
    }
}

#[test]
fn about_groups_thousands() {
    for (tokens, said) in [
        (0, "0"),
        (999, "999"),
        (1000, "1,000"),
        (180_000, "180,000"),
        (1_234_567, "1,234,567"),
    ] {
        assert_eq!(about(tokens), said);
    }
}

/// A frame of `rows` one-cell rows, one line below and a footer.
fn frame(rows: usize) -> Frame {
    Frame {
        footer_action: false,
        joins: Vec::new(),
        title: "Settings".to_owned(),
        command: "/settings".to_owned(),
        rows: (0..rows)
            .map(|at| vec![(format!("row {at}"), None, Ink::Plain)])
            .collect(),
        list: List::default(),
        gutter_mark: Style::default(),
        below: vec!["below".to_owned()],
        field: None,
        footer: "keys".to_owned(),
        split_body: None,
        title_accessory: None,
        chrome: None,
        narrow: None,
    }
}

/// The text of row `y` of `buf`, trailing spaces trimmed.
fn text(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width)
        .map(|x| buf[(x, y)].symbol())
        .collect::<String>()
        .trim_end()
        .to_owned()
}

fn picker_view_for_esc_target() -> crate::model_picker::PickerView {
    crate::model_picker::PickerView {
        filter: String::new(),
        count: String::new(),
        toggle: None,
        buttons_at: 0,
        sections: Vec::new(),
        no_match: false,
        status: Vec::new(),
        footer: vec![("Esc", "close")],
        refresh: false,
        spinner: String::new(),
        focused: None,
        top: 0,
        logged_out: Vec::new(),
        installs: Vec::new(),
        outcomes: Vec::new(),
    }
}

#[test]
fn model_picker_footer_esc_target_includes_the_slab_top_row() {
    let slab = Rect::new(0, 1, 20, 3);
    let mut buf = Buffer::empty(Rect::new(0, 0, 40, 8));
    buf.set_stringn(2, slab.y, "Esc close", 9, Style::default());
    let mut targets = Vec::new();

    super::target_model_picker_esc(&picker_view_for_esc_target(), slab, &buf, &mut targets);

    assert_eq!(
        targets
            .iter()
            .find(|target| target.id == TargetId::View(Spot::Esc))
            .map(|target| target.rect),
        Some(Rect::new(2, slab.y, 9, 1)),
        "a footer on the slab's top row remains clickable"
    );
}

#[test]
fn model_picker_esc_target_is_added_after_an_unrelated_target() {
    // `docs/tui.md`, "Swapped views": the visible Esc label is clickable.
    let slab = Rect::new(0, 1, 20, 3);
    let mut buf = Buffer::empty(Rect::new(0, 0, 40, 8));
    buf.set_stringn(2, slab.y, "Esc close", 9, Style::default());
    let unrelated = crate::mouse::Target {
        id: TargetId::Badge,
        rect: Rect::new(0, 0, 1, 1),
    };
    let mut targets = vec![unrelated];

    super::target_model_picker_esc(&picker_view_for_esc_target(), slab, &buf, &mut targets);

    assert_eq!(targets.len(), 2, "an unrelated target does not block Esc");
    assert_eq!(targets[0], unrelated);
    assert_eq!(
        targets[1],
        crate::mouse::Target {
            id: TargetId::View(Spot::Esc),
            rect: Rect::new(2, slab.y, 9, 1),
        }
    );
}

#[test]
fn model_picker_esc_target_skips_a_row_beyond_the_buffer() {
    // Only the buffer-bound check holds; replacing `||` with `&&` reads
    // the footer row past the buffer instead of returning.
    let slab = Rect::new(0, 0, 20, 4);
    let buf = Buffer::empty(Rect::new(0, 0, 40, 1));
    let mut targets = Vec::new();

    super::target_model_picker_esc(&picker_view_for_esc_target(), slab, &buf, &mut targets);

    assert!(targets.is_empty(), "no target lies beyond the buffer");
}

#[test]
fn swapped_body_uses_shared_inset_and_blank_row_at_narrow_widths() {
    for (width, body_width, body_text) in [(4, 0, ""), (5, 1, "  a"), (6, 2, "  ab")] {
        let area = Rect::new(0, 0, width, 6);
        let mut shown = frame(2);
        shown.rows = vec![vec![("abcdef".to_owned(), None, Ink::Plain)]];
        let mut buf = Buffer::empty(area);
        let mut targets = Vec::new();
        render(&shown, area, &mut buf, &mut targets);

        assert_eq!(text(&buf, 1), "", "one blank row follows the title");
        assert_eq!(
            text(&buf, 2),
            body_text,
            "the body is clipped to its available width"
        );
        let row = targets
            .iter()
            .find(|target| target.id == TargetId::View(Spot::Row(0)))
            .expect("drawn body row has a hit target");
        assert_eq!(row.rect, Rect::new(area.x + 2, area.y + 2, body_width, 1));
    }
}

#[test]
fn swapped_body_row_is_cut_on_one_display_line_at_the_inset_edge() {
    let area = Rect::new(0, 0, 10, 6);
    let mut shown = frame(1);
    shown.rows = vec![vec![("abcdefghijklmnop".to_owned(), None, Ink::Plain)]];
    let mut buf = Buffer::empty(area);
    render(&shown, area, &mut buf, &mut Vec::new());

    assert_eq!(text(&buf, 1), "");
    assert_eq!(text(&buf, 2), "  abcdef");
    assert_eq!(text(&buf, 3), "  below");
}

#[test]
fn surface_selection_separates_action_controls_without_focusing_the_gap() {
    let area = Rect::new(0, 0, 40, 8);
    let mut shown = frame(3);
    shown.list = List::default().gutter_surface();
    shown.list.select(1, 3, 3);
    shown.rows[1][0].1 = Some(Spot::Cell(1, 0));
    assert_eq!(rows_height(&shown, 8), 3);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    render(&shown, area, &mut buf, &mut targets);
    assert_eq!(text(&buf, 2), "    row 0");
    assert_eq!(text(&buf, 3), "");
    assert_eq!(text(&buf, 4), "  › row 1");
    let row_target = targets
        .iter()
        .find(|target| target.id == TargetId::View(Spot::Row(1)))
        .expect("the control row remains actionable");
    assert_eq!(row_target.rect.y, 4);

    let mut plain = frame(3);
    plain.rows[1][0].1 = Some(Spot::Cell(1, 0));
    assert_eq!(rows_height(&plain, 8), 4);
    let mut plain_buf = Buffer::empty(area);
    render(&plain, area, &mut plain_buf, &mut Vec::new());
    assert_eq!(text(&plain_buf, 3), "  row 1");
}

#[test]
fn the_frame_draws_the_header_rows_below_and_footer() {
    let area = Rect::new(0, 0, 40, 6);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    let mut shown = frame(5);
    shown.list.select(1, 5, rows_height(&shown, 6));
    render(&shown, area, &mut buf, &mut targets);
    assert_eq!(rows_height(&shown, 6), 2);
    assert_eq!(text(&buf, 0), " Settings  /settings");
    assert_eq!(text(&buf, 1), "");
    assert_eq!(text(&buf, 2), "  row 0");
    assert_eq!(text(&buf, 3), "  row 1");
    assert_eq!(text(&buf, 4), "  below");
    assert_eq!(text(&buf, 5), "keys · Esc close");
    assert!(buf[(2, 3)].modifier.contains(Modifier::REVERSED));
    assert!(!buf[(2, 2)].modifier.contains(Modifier::REVERSED));
    let ids: Vec<TargetId> = targets.iter().map(|target| target.id).collect();
    assert_eq!(
        ids,
        [
            TargetId::View(Spot::Row(0)),
            TargetId::View(Spot::Row(1)),
            TargetId::View(Spot::Esc),
        ]
    );
}

/// The title row's cells at `width`: name bold and command dim, both on
/// the `surface` tint, with no Esc label.
fn top_row(title: &str, command: &'static str, width: u16) -> Buffer {
    let area = Rect::new(0, 0, width, 3);
    let mut buf = Buffer::empty(area);
    let frame = Frame {
        footer_action: false,
        joins: Vec::new(),
        title: title.to_owned(),
        command: command.to_owned(),
        rows: Vec::new(),
        list: List::default(),
        gutter_mark: Style::default(),
        below: Vec::new(),
        field: None,
        footer: String::new(),
        split_body: None,
        title_accessory: None,
        chrome: None,
        narrow: None,
    };
    render(&frame, area, &mut buf, &mut Vec::new());
    buf
}

#[test]
fn the_title_row_names_the_view_with_its_command_and_no_esc() {
    let buf = top_row("Context", "/context", 40);
    assert_eq!(text(&buf, 0), " Context  /context");
    // The whole row sits on the `surface` tint.
    for x in 0..40 {
        assert_eq!(buf[(x, 0)].bg, Role::Surface.color(), "no tint at {x}");
    }
    // The name is bold from column 1; the command follows it, dim.
    for (at, cell) in "Context".chars().enumerate() {
        let x = u16::try_from(at + 1).expect("a column");
        assert_eq!(buf[(x, 0)].symbol(), cell.to_string().as_str());
        assert!(
            buf[(x, 0)].modifier.contains(Modifier::BOLD),
            "not bold at {x}"
        );
    }
    for (at, cell) in "  /context".chars().enumerate() {
        let x = u16::try_from(at + 8).expect("a column");
        assert_eq!(buf[(x, 0)].symbol(), cell.to_string().as_str());
        assert!(
            buf[(x, 0)].modifier.contains(Modifier::DIM),
            "not dim at {x}"
        );
    }
    assert!(!text(&buf, 0).contains("Esc"));
}

#[test]
fn the_title_row_is_not_clickable_and_the_footer_esc_cells_are() {
    for width in [21, 22, 40] {
        let area = Rect::new(0, 0, width, 3);
        let mut buf = Buffer::empty(area);
        let mut targets = Vec::new();
        render(&frame(1), area, &mut buf, &mut targets);
        let esc = targets
            .iter()
            .find(|target| target.id == TargetId::View(Spot::Esc))
            .expect("footer Esc target");
        assert_eq!(esc.rect, Rect::new(7, 2, 9, 1));
        assert!(
            targets
                .iter()
                .all(|target| target.id != TargetId::View(Spot::Close)),
            "the title no longer closes the view"
        );
        for x in 0..width {
            assert_eq!(
                crate::mouse::hit(&targets, x, 0),
                None,
                "title hit at width {width}, x {x}"
            );
            assert_eq!(
                crate::mouse::hit(&targets, x, 2),
                (7..16).contains(&x).then_some(TargetId::View(Spot::Esc)),
                "footer hit at width {width}, x {x}"
            );
        }
    }
}

#[test]
fn a_narrow_title_row_uses_the_space_freed_from_esc_for_its_command() {
    for width in [40, 32, 31, 22, 21, 20] {
        assert_eq!(
            text(&top_row("Settings", "/settings", width), 0),
            " Settings  /settings",
            "width {width}"
        );
    }
    assert_eq!(text(&top_row("Settings", "/settings", 19), 0), " Settings");
    assert_eq!(text(&top_row("Settings", "/settings", 9), 0), " Settings");
    assert_eq!(text(&top_row("Settings", "/settings", 8), 0), " Setting");
}

#[test]
fn a_heading_cell_is_bold_and_a_muted_cell_is_muted() {
    let frame = Frame {
        footer_action: false,
        joins: Vec::new(),
        title: "Models".to_owned(),
        command: "/model".to_owned(),
        rows: vec![
            vec![("acme".to_owned(), None, Ink::Heading)],
            vec![("non-heading".to_owned(), None, Ink::Strong)],
            vec![
                ("m1  ".to_owned(), Some(Spot::Cell(2, 0)), Ink::Plain),
                (
                    " · review   ".to_owned(),
                    Some(Spot::Cell(2, 1)),
                    Ink::Muted,
                ),
            ],
        ],
        list: List::default(),
        gutter_mark: Style::default(),
        below: Vec::new(),
        field: None,
        footer: "keys".to_owned(),
        split_body: None,
        title_accessory: None,
        chrome: None,
        narrow: None,
    };
    let area = Rect::new(0, 0, 20, 6);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    render(&frame, area, &mut buf, &mut targets);
    // The heading draws bold in accent; Strong keeps bold without a colour.
    assert!(buf[(2, 2)].modifier.contains(Modifier::BOLD));
    assert_eq!(buf[(2, 2)].fg, Role::Accent.color());
    assert!(buf[(2, 3)].modifier.contains(Modifier::BOLD));
    assert_eq!(buf[(2, 3)].fg, Color::Reset);
    assert!(!buf[(2, 4)].modifier.contains(Modifier::BOLD));
    assert!(!buf[(7, 4)].modifier.contains(Modifier::BOLD));
    // The muted cell draws in the muted role's colour; the plain cells
    // keep the default colour.
    assert_eq!(buf[(7, 4)].fg, Role::Muted.color());
    assert_eq!(buf[(2, 2)].fg, Role::Accent.color());
    assert_eq!(buf[(2, 4)].fg, Color::Reset);
    // Each cell with a target of its own pushes it after its row's.
    let ids: Vec<TargetId> = targets.iter().map(|target| target.id).collect();
    assert_eq!(
        ids,
        [
            TargetId::View(Spot::Row(0)),
            TargetId::View(Spot::Row(1)),
            TargetId::View(Spot::Row(2)),
            TargetId::View(Spot::Cell(2, 0)),
            TargetId::View(Spot::Cell(2, 1)),
            TargetId::View(Spot::Esc),
        ]
    );
}

#[test]
fn a_role_cell_draws_its_role_and_a_muted_cell_is_faint() {
    let frame = Frame {
        footer_action: false,
        joins: Vec::new(),
        title: "Context".to_owned(),
        command: "/context".to_owned(),
        rows: vec![
            vec![("■ ".to_owned(), None, Ink::Role(Role::Error))],
            vec![("tail".to_owned(), None, Ink::Muted)],
        ],
        list: List::default(),
        gutter_mark: Style::default(),
        below: Vec::new(),
        field: None,
        footer: String::new(),
        split_body: None,
        title_accessory: None,
        chrome: None,
        narrow: None,
    };
    let area = Rect::new(0, 0, 20, 5);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    render(&frame, area, &mut buf, &mut targets);
    // The role cell draws its role's colour; the muted cell is faint
    // in the muted colour.
    assert_eq!(buf[(2, 2)].fg, Role::Error.color());
    assert_eq!(buf[(2, 3)].fg, Role::Muted.color());
    assert!(buf[(2, 3)].modifier.contains(Modifier::DIM));
    assert!(!buf[(2, 2)].modifier.contains(Modifier::DIM));
}

#[test]
fn footer_keys_are_bold_and_descriptions_are_dim() {
    let area = Rect::new(0, 0, 20, 5);
    let mut buf = Buffer::empty(area);
    render(&frame(1), area, &mut buf, &mut Vec::new());
    for x in 2..7 {
        let cell = &buf[(x, 3)];
        assert!(cell.modifier.contains(Modifier::DIM), "below at {x}");
        assert_eq!(cell.fg, Role::Muted.color(), "below at {x}");
    }
    for x in 0..4 {
        assert!(buf[(x, 4)].modifier.contains(Modifier::BOLD), "key at {x}");
    }
    for x in 11..16 {
        let cell = &buf[(x, 4)];
        assert!(cell.modifier.contains(Modifier::DIM), "close at {x}");
        assert_eq!(cell.fg, Role::Muted.color(), "close at {x}");
    }
    // A row stays as its ink draws it.
    assert!(!buf[(2, 2)].modifier.contains(Modifier::DIM));
}

/// The gutter mark draws with the frame's `gutter_mark` style; a
/// frame that leaves the default draws it plain.
#[test]
fn the_gutter_mark_draws_with_the_frames_style() {
    let area = Rect::new(0, 0, 40, 6);
    let mut buf = Buffer::empty(area);
    let mut shown = frame(5);
    shown.list = List::gutter();
    shown.list.select(1, 5, rows_height(&shown, 6));
    shown.gutter_mark = Style::new()
        .fg(Role::Accent.color())
        .add_modifier(Modifier::BOLD);
    render(&shown, area, &mut buf, &mut Vec::new());
    assert_eq!(text(&buf, 3), "  › row 1");
    assert_eq!(buf[(2, 3)].fg, Role::Accent.color());
    assert!(buf[(2, 3)].modifier.contains(Modifier::BOLD));
    // The default frame keeps the mark plain.
    let mut buf = Buffer::empty(area);
    let mut shown = frame(5);
    shown.list = List::gutter();
    shown.list.select(1, 5, rows_height(&shown, 6));
    render(&shown, area, &mut buf, &mut Vec::new());
    assert_eq!(text(&buf, 3), "  › row 1");
    assert_eq!(buf[(2, 3)].fg, Color::Reset);
    assert!(!buf[(2, 3)].modifier.contains(Modifier::BOLD));
}

#[test]
fn a_gutter_list_marks_its_selected_row_and_draws_no_bar() {
    let area = Rect::new(0, 0, 40, 6);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    let mut shown = frame(5);
    shown.list = List::gutter();
    shown.rows[1][0].1 = Some(Spot::Revoke(1));
    shown.list.select(1, 5, rows_height(&shown, 6));
    render(&shown, area, &mut buf, &mut targets);
    assert!(shown.list.is_gutter());
    assert!(!List::default().is_gutter());
    assert_eq!(text(&buf, 2), "    row 0");
    assert_eq!(text(&buf, 3), "  › row 1");
    assert_eq!(text(&buf, 4), "  below");
    for y in 2..4 {
        for x in 0..40 {
            assert!(
                !buf[(x, y)].modifier.contains(Modifier::REVERSED),
                "bar at {x},{y}"
            );
        }
    }
    // A cell's target starts after the gutter; the row's covers the line.
    let revoke = targets
        .iter()
        .find(|target| target.id == TargetId::View(Spot::Revoke(1)))
        .expect("a revoke target");
    assert_eq!((revoke.rect.x, revoke.rect.y), (4, 3));
    let row = targets
        .iter()
        .find(|target| target.id == TargetId::View(Spot::Row(1)))
        .expect("a row target");
    assert_eq!((row.rect.x, row.rect.width), (2, 36));
}

#[test]
fn a_surface_gutter_tints_only_the_selected_row_without_reverse_video() {
    let area = Rect::new(0, 0, 40, 6);
    let mut buf = Buffer::empty(area);
    let mut shown = frame(3);
    shown.list = List::default().gutter_surface();
    shown.list.select(1, 3, rows_height(&shown, 6));
    shown.gutter_mark = Style::new()
        .fg(Role::Accent.color())
        .add_modifier(Modifier::BOLD);
    render(&shown, area, &mut buf, &mut Vec::new());
    assert!(shown.list.has_surface_selection());
    assert_eq!(buf[(2, 3)].fg, Role::Accent.color());
    assert!(buf[(2, 3)].modifier.contains(Modifier::BOLD));
    assert_eq!(buf[(4, 3)].bg, Role::Surface.color());
    assert!(!buf[(4, 3)].modifier.contains(Modifier::REVERSED));
    assert_eq!(buf[(4, 2)].bg, Color::Reset);

    let mut plain = frame(3);
    plain.list.select(1, 3, rows_height(&plain, 6));
    let mut plain_buf = Buffer::empty(area);
    render(&plain, area, &mut plain_buf, &mut Vec::new());
    assert!(plain_buf[(2, 3)].modifier.contains(Modifier::REVERSED));
}

#[test]
fn a_blurred_gutter_list_marks_no_row() {
    let area = Rect::new(0, 0, 40, 6);
    let mut buf = Buffer::empty(area);
    let mut shown = frame(3);
    shown.list = List::gutter().blur();
    render(&shown, area, &mut buf, &mut Vec::new());
    assert_eq!(text(&buf, 2), "    row 0");
    assert_eq!(text(&buf, 3), "    row 1");
    assert_eq!(text(&buf, 4), "  below");
    assert!(!buf[(0, 1)].modifier.contains(Modifier::REVERSED));
    assert_eq!(shown.list.top(), 0);
}

#[test]
fn a_gutter_in_a_one_column_area_does_not_overrun() {
    let area = Rect::new(0, 0, 1, 4);
    let mut buf = Buffer::empty(area);
    let mut shown = frame(2);
    shown.list = List::gutter();
    shown.footer.clear();
    render(&shown, area, &mut buf, &mut Vec::new());
    assert_eq!(text(&buf, 2), "");
}

/// A list after pressing `keys` over `rows` rows shown `height` at a
/// time, moving only onto `takes`; its selection after each key.
fn stepped(keys: &[Key], rows: usize, height: usize, takes: &[usize]) -> Vec<usize> {
    let mut list = List::default();
    list.select(takes[0], rows, height);
    keys.iter()
        .map(|key| {
            list.key_over(key, rows, height, takes);
            list.selected()
        })
        .collect()
}

#[test]
fn arrows_move_only_between_the_rows_that_take_a_key() {
    let takes = [1, 2, 5];
    assert_eq!(
        stepped(
            &[Key::Down, Key::Down, Key::Down, Key::Up, Key::Up, Key::Up],
            8,
            8,
            &takes
        ),
        [2, 5, 1, 5, 2, 1]
    );
    let mut list = List::default();
    list.select(1, 8, 8);
    assert!(list.key_over(&Key::Down, 8, 8, &takes));
    assert!(!list.key_over(&Key::Enter, 8, 8, &takes));
    // Past the last take ↓ wraps to the first.
    list.select(5, 8, 8);
    assert!(list.key_over(&Key::Down, 8, 8, &takes));
    assert_eq!(list.selected(), 1);
    // Past the first take ↑ wraps to the last.
    list.select(1, 8, 8);
    assert!(list.key_over(&Key::Up, 8, 8, &takes));
    assert_eq!(list.selected(), 5);
}

#[test]
fn a_page_key_moves_as_the_plain_list_does() {
    // Only ↑ and ↓ skip: a page lands where the plain list puts it.
    let takes = [1, 3];
    let mut list = List::default();
    list.select(1, 10, 4);
    assert!(list.key_over(&Key::PageDown, 10, 4, &takes));
    assert_eq!(list.selected(), 4);
    assert!(list.key_over(&Key::PageUp, 10, 4, &takes));
    assert_eq!(list.selected(), 1);
}

#[test]
fn rest_on_keeps_a_taking_row_else_the_next_else_the_last() {
    let takes = [2, 5];
    for (from, to) in [(0, 2), (2, 2), (3, 5), (5, 5), (6, 5)] {
        let mut list = List::default();
        list.select(from, 8, 8);
        list.rest_on(&takes, 8, 8);
        assert_eq!(list.selected(), to, "from {from}");
    }
    // With none that take a key, the selection stays.
    let mut list = List::default();
    list.select(3, 8, 8);
    list.rest_on(&[], 8, 8);
    assert_eq!(list.selected(), 3);
    // The window follows: from row 6 the three-row window starts at 4,
    // and row 5 is still in it.
    let mut list = List::default();
    list.select(6, 8, 3);
    list.rest_on(&takes, 8, 3);
    assert_eq!((list.selected(), list.top()), (5, 4));
    // From row 0 to row 2 the window stays at the top.
    let mut list = List::default();
    list.rest_on(&takes, 8, 3);
    assert_eq!((list.selected(), list.top()), (2, 0));
}

#[test]
fn with_no_taking_rows_a_key_moves_as_the_plain_list_does() {
    let mut list = List::default();
    assert!(list.key_over(&Key::Down, 5, 5, &[]));
    assert_eq!(list.selected(), 1);
}

#[test]
fn a_footerless_frame_shows_only_esc_close() {
    let area = Rect::new(0, 0, 20, 4);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    let mut shown = frame(1);
    shown.footer = String::new();
    render(&shown, area, &mut buf, &mut targets);
    assert_eq!(text(&buf, 2), "  below");
    assert_eq!(text(&buf, 3), "Esc close");
    assert!(targets.iter().any(|target| {
        target.id == TargetId::View(Spot::Esc) && target.rect == Rect::new(0, 3, 9, 1)
    }));
}

#[test]
fn the_field_scrolls_to_show_its_caret() {
    let area = Rect::new(0, 0, 10, 4);
    let mut buf = Buffer::empty(area);
    let mut shown = frame(0);
    shown.below.clear();
    shown.footer.clear();
    shown.field = Some(("abcdefghijkl".to_owned(), 12));
    render(&shown, area, &mut buf, &mut Vec::new());
    // Seven columns of text fit beside `> ` and the caret's cell.
    assert_eq!(text(&buf, 2), "  > jkl");
    assert!(buf[(7, 2)].modifier.contains(Modifier::REVERSED));
}

#[test]
fn the_field_takes_a_line_from_the_rows() {
    let mut shown = frame(0);
    shown.below.clear();
    assert_eq!(rows_height(&shown, 6), 3);
    shown.field = Some(("x".to_owned(), 0));
    assert_eq!(rows_height(&shown, 6), 2);
}

#[test]
fn a_field_never_draws_over_the_footer() {
    let area = Rect::new(0, 0, 20, 3);
    let mut buf = Buffer::empty(area);
    let mut shown = frame(0);
    shown.below = vec!["one".to_owned(), "two".to_owned()];
    shown.field = Some(("abcdef".to_owned(), 6));
    render(&shown, area, &mut buf, &mut Vec::new());
    assert_eq!(text(&buf, 1), "  one");
    assert_eq!(text(&buf, 2), "keys · Esc close");
}

#[test]
fn a_one_row_view_draws_no_footer_over_its_header() {
    let area = Rect::new(0, 0, 20, 1);
    let mut buf = Buffer::empty(area);
    render(&frame(0), area, &mut buf, &mut Vec::new());
    // The title fits with the command; the footer has no row to draw on.
    assert_eq!(text(&buf, 0), " Settings  /settings");
}

#[test]
fn a_title_only_top_row_uses_the_space_for_its_command() {
    let area = Rect::new(0, 0, 20, 2);
    let mut buf = Buffer::empty(area);
    super::draw_top_row_title_only(&mut buf, area, "Settings", "/settings");
    assert_eq!(text(&buf, 0), " Settings  /settings");

    // One column short leaves the title visible without a cut command.
    let narrow = Rect::new(0, 0, 19, 1);
    let mut narrow_buf = Buffer::empty(narrow);
    super::draw_top_row_title_only(&mut narrow_buf, narrow, "Settings", "/settings");
    assert_eq!(text(&narrow_buf, 0), " Settings");
}

#[test]
fn shared_footer_targets_cover_only_the_visible_esc_suffix_in_plain_and_styled_footers() {
    let area = Rect::new(0, 0, 40, 4);
    let expected = Rect::new(35, 3, 5, 1);

    let mut plain = frame(0);
    plain.below.clear();
    plain.footer = format!("{}Esc close", "x".repeat(35));
    let mut plain_buf = Buffer::empty(area);
    let mut plain_targets = Vec::new();
    render(&plain, area, &mut plain_buf, &mut plain_targets);
    assert_eq!(text(&plain_buf, 3), format!("{}Esc c", "x".repeat(35)));
    assert_eq!(
        plain_targets
            .iter()
            .find(|target| target.id == TargetId::View(Spot::Esc))
            .map(|target| target.rect),
        Some(expected)
    );

    let styled = [
        ("x".repeat(35), Style::default()),
        ("Esc".to_owned(), Style::new().add_modifier(Modifier::BOLD)),
        (" close".to_owned(), Ink::Muted.style()),
    ];
    let mut styled_buf = Buffer::empty(area);
    let mut styled_targets = Vec::new();
    super::draw_footer(
        &mut styled_buf,
        area,
        styled.iter().map(|(text, style)| (text.as_str(), *style)),
        TargetId::View(Spot::Esc),
        &mut styled_targets,
    );
    assert_eq!(text(&styled_buf, 3), format!("{}Esc c", "x".repeat(35)));
    assert_eq!(
        styled_targets
            .iter()
            .find(|target| target.id == TargetId::View(Spot::Esc))
            .map(|target| target.rect),
        Some(expected)
    );

    let no_suffix_area = Rect::new(0, 0, 35, 1);
    let no_suffix = format!("{}Esc close", "x".repeat(35));
    let mut no_suffix_buf = Buffer::empty(no_suffix_area);
    let mut no_suffix_targets = Vec::new();
    super::draw_footer(
        &mut no_suffix_buf,
        no_suffix_area,
        std::iter::once((no_suffix.as_str(), Style::default())),
        TargetId::View(Spot::Esc),
        &mut no_suffix_targets,
    );
    assert!(no_suffix_targets.is_empty());

    for x in 0..area.width {
        let hit = crate::mouse::hit(&styled_targets, x, 3);
        assert_eq!(hit, (x >= 35).then_some(TargetId::View(Spot::Esc)));
    }
}

#[test]
fn a_frame_with_its_own_footer_action_targets_only_the_visible_esc_cells() {
    let area = Rect::new(0, 0, 40, 4);
    let mut shown = frame(0);
    shown.below.clear();
    shown.footer_action = true;
    shown.footer = format!("{}Esc close", "x".repeat(35));
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();

    render(&shown, area, &mut buf, &mut targets);

    assert_eq!(text(&buf, 0), " Settings  /settings");
    for x in 0..area.width {
        assert_eq!(crate::mouse::hit(&targets, x, 0), None);
    }
    assert_eq!(text(&buf, 3), format!("{}Esc c", "x".repeat(35)));
    assert_eq!(
        targets
            .iter()
            .find(|target| target.id == TargetId::View(Spot::Esc))
            .map(|target| target.rect),
        Some(Rect::new(35, 3, 5, 1))
    );
    for x in 0..area.width {
        assert_eq!(
            crate::mouse::hit(&targets, x, 3),
            (x >= 35).then_some(TargetId::View(Spot::Esc))
        );
    }
}

#[test]
fn a_caret_past_the_field_is_not_drawn() {
    // The two-column body inset consumes this area's full width.
    let mut buf = Buffer::empty(Rect::new(0, 0, 6, 4));
    let mut shown = frame(0);
    shown.below.clear();
    shown.footer.clear();
    shown.field = Some(("abc".to_owned(), 0));
    render(&shown, Rect::new(0, 0, 2, 4), &mut buf, &mut Vec::new());
    assert_eq!(text(&buf, 2), "");
}

#[test]
fn marked_ink_draws_the_role_colour_reversed() {
    let style = Ink::Marked(Role::Added).style();
    assert_eq!(style.fg, Some(Role::Added.color()));
    assert!(style.add_modifier.contains(Modifier::REVERSED));
}

/// A drag over a frame's rows for the selection: press, drag and
/// release over `area`, mapping through the frame `select_frame` notes
/// (`docs/tui.md`, "Selection and copy").
fn drag_over(
    app: &mut crate::app::App,
    frame: &Frame,
    width: u16,
    height: u16,
    from: (u16, u16),
    to: (u16, u16),
) -> crate::app::Effect {
    use crate::keys::{Button, Mouse, MouseKind};
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    super::select_frame(app, frame, area, &mut buf);
    let targets = Vec::new();
    let _ = app.on_select(
        &Mouse {
            kind: MouseKind::Press(Button::Left),
            col: from.0,
            row: from.1,
        },
        &targets,
    );
    let _ = app.on_select(
        &Mouse {
            kind: MouseKind::Drag(Button::Left),
            col: to.0,
            row: to.1,
        },
        &targets,
    );
    app.on_select(
        &Mouse {
            kind: MouseKind::Release,
            col: to.0,
            row: to.1,
        },
        &targets,
    )
}

fn made_frame(rows: &[&str], below: &[&str], field: Option<(&str, usize)>) -> Frame {
    Frame {
        footer_action: false,
        joins: Vec::new(),
        title: "Keys".to_owned(),
        command: "/keys".to_owned(),
        rows: rows
            .iter()
            .map(|row| vec![((*row).to_owned(), None, Ink::Plain)])
            .collect(),
        list: List::gutter(),
        gutter_mark: Style::default(),
        below: below.iter().map(|line| (*line).to_owned()).collect(),
        field: field.map(|(text, caret)| (text.to_owned(), caret)),
        footer: "move".to_owned(),
        split_body: None,
        title_accessory: None,
        chrome: None,
        narrow: None,
    }
}

fn app() -> crate::app::App {
    let mut app = crate::app::App::new(std::path::PathBuf::from("/w"));
    app.set_size(80, 24);
    app
}

/// A drag over a frame's rows copies their text, the gutter left out:
/// the title and footer never copy (`docs/tui.md`, "Selection and
/// copy").
#[test]
fn a_drag_over_a_frame_copies_its_rows() {
    use crate::app::{Effect, SurfaceId};
    let mut app = app();
    let frame = made_frame(&["alpha", "beta", "gamma"], &[], None);
    let area = Rect::new(0, 0, 80, 24);
    let effect = drag_over(&mut app, &frame, 80, 24, (4, 2), (8, 4));
    assert_eq!(effect, Effect::Copy("alpha\nbeta\ngamma".to_owned()));
    // The drag's highlight sits over the rows it covered.
    assert!(!app.selection_cells(SurfaceId::Swapped, area).is_empty());
}

/// A drag over the lines below a frame's rows copies them too: what a
/// write said reads as its own rows (`docs/tui.md`, "Selection and
/// copy").
#[test]
fn a_drag_over_below_lines_copies_them() {
    use crate::app::Effect;
    let mut app = app();
    let frame = made_frame(&["alpha"], &["note one"], None);
    let effect = drag_over(&mut app, &frame, 80, 24, (2, 22), (9, 22));
    assert_eq!(effect, Effect::Copy("note one".to_owned()));
}

/// A frame too short to show its lines below notes none: the rows stop
/// at the footer (`docs/tui.md`, "Selection and copy").
#[test]
fn a_cramped_frame_skips_below_at_the_footer() {
    use crate::app::Effect;
    let mut app = app();
    let frame = made_frame(&["alpha", "beta"], &["note one"], None);
    let effect = drag_over(&mut app, &frame, 80, 2, (0, 1), (7, 1));
    assert_eq!(effect, Effect::None);
}

/// A drag over a frame's field copies its text past the prompt: the
/// field reads as the input box reads past its own (`docs/tui.md`,
/// "Selection and copy").
#[test]
fn a_drag_over_a_frame_field_copies_its_text() {
    use crate::app::Effect;
    let mut app = app();
    let frame = made_frame(&["alpha"], &[], Some(("query text", 10)));
    let effect = drag_over(&mut app, &frame, 80, 24, (4, 22), (8, 22));
    assert_eq!(effect, Effect::Copy("query".to_owned()));
}

/// A frame too short to show its field notes none: the field stops at
/// the footer (`docs/tui.md`, "Selection and copy").
#[test]
fn a_cramped_frame_skips_the_field_at_the_footer() {
    use crate::app::Effect;
    let mut app = app();
    let frame = made_frame(&["alpha"], &[], Some(("query text", 10)));
    let effect = drag_over(&mut app, &frame, 80, 2, (2, 1), (6, 1));
    assert_eq!(effect, Effect::None);
}

/// One wheel step moves the window three rows, clamped at either end
/// (`docs/tui.md`, "Swapped views").
#[test]
fn wheel_moves_the_window_three_rows() {
    let (selected, top) = wheel_window(false, 0, 0, 20, 6, 3);
    assert_eq!((selected, top), (3, 3));
    let (selected, top) = wheel_window(false, 3, 3, 20, 6, 3);
    assert_eq!((selected, top), (6, 6));
    let (selected, top) = wheel_window(true, 6, 6, 20, 6, 3);
    assert_eq!((selected, top), (6, 3));
    // Clamped at either end: the last window starts at rows less height.
    let (selected, top) = wheel_window(false, 14, 14, 20, 6, 3);
    assert_eq!((selected, top), (14, 14));
    let (selected, top) = wheel_window(false, 10, 10, 20, 6, 3);
    assert_eq!((selected, top), (13, 13));
    let (selected, top) = wheel_window(true, 3, 2, 20, 6, 3);
    assert_eq!((selected, top), (3, 0));
}

/// A selection still on screen stays where it was; one that leaves the
/// window moves to the nearest shown row (`docs/tui.md`, "Swapped views").
#[test]
fn wheel_keeps_a_visible_selection_and_clamps_a_leaving_one() {
    // In the middle, at the first row, and at the last row: all stay.
    assert_eq!(wheel_window(false, 7, 3, 20, 6, 3), (7, 6));
    assert_eq!(wheel_window(false, 6, 3, 20, 6, 3), (6, 6));
    assert_eq!(wheel_window(false, 10, 3, 20, 6, 3), (10, 6));
    assert_eq!(wheel_window(false, 11, 3, 20, 6, 3), (11, 6));
    // Just above the window clamps down to the new top; just below it
    // clamps up to the new bottom row.
    assert_eq!(wheel_window(false, 5, 3, 20, 6, 3), (6, 6));
    assert_eq!(wheel_window(false, 12, 3, 20, 6, 3), (11, 6));
    assert_eq!(wheel_window(true, 2, 6, 20, 6, 3), (3, 3));
    assert_eq!(wheel_window(true, 8, 6, 20, 6, 3), (8, 3));
}

/// An empty or short list, or a zero-height window, does not move, and a
/// blurred selection stays blurred (`docs/tui.md`, "Swapped views").
#[test]
fn wheel_leaves_empty_short_and_zero_height_lists() {
    assert_eq!(wheel_window(false, 0, 0, 0, 6, 3), (0, 0));
    assert_eq!(wheel_window(false, 0, 4, 0, 6, 3), (0, 4));
    assert_eq!(wheel_window(true, 2, 4, 5, 6, 3), (2, 0));
    assert_eq!(wheel_window(false, 2, 0, 5, 6, 3), (2, 0));
    assert_eq!(wheel_window(false, 2, 0, 5, 0, 3), (2, 0));
    // A blurred list keeps no selection, whatever the window does.
    assert_eq!(
        wheel_window(false, usize::MAX, 0, 20, 6, 3),
        (usize::MAX, 3)
    );
    assert_eq!(wheel_window(true, usize::MAX, 6, 20, 6, 3), (usize::MAX, 3));
}

/// `List::wheel` moves the window the shared helper computes: a stale
/// top clamps into range before stepping (`docs/tui.md`, "Swapped views").
#[test]
fn list_wheel_shifts_the_window_and_clamps_the_selection() {
    let mut list = List::default();
    list.select(10, 20, 6);
    list.wheel(false, 20, 6, 3);
    assert_eq!(list.top(), 8);
    assert_eq!(list.selected(), 10);
    list.wheel(false, 20, 6, 3);
    assert_eq!(list.top(), 11);
    assert_eq!(list.selected(), 11);
    list.wheel(true, 20, 6, 3);
    assert_eq!(list.top(), 8);
    assert_eq!(list.selected(), 11);
    // A stale top past the end clamps before the step runs.
    let mut stale = List::default();
    stale.select(19, 20, 6);
    stale.wheel(false, 20, 6, 3);
    assert_eq!(stale.top(), 14);
    assert_eq!(stale.selected(), 19);
}

/// A past-end selection stays past the last row while the window still
/// steps three rows (`docs/tui.md`, "Swapped views").
#[test]
fn wheel_window_keeps_a_past_end_selection() {
    assert_eq!(wheel_window(false, 20, 0, 20, 6, 3), (20, 3));
    assert_eq!(wheel_window(true, 20, 6, 20, 6, 3), (20, 3));
}

/// The rebinding screen notes how each display line joins the one
/// before: the first line of a wrapped action breaks, its
/// continuations wrap, and every other row breaks
/// (`docs/tui.md`, "Selection and copy").
#[test]
fn rebind_continuations_note_wrap_joins_while_first_lines_break() {
    use crate::keyset::Keyset;
    let keys = Keyset::default();
    let screen = crate::rebind::KeysScreen::default();
    let frame = screen.frame(&keys, 80, 24);
    let grown = crate::rebind::heights(&keys, 80);
    // The delete_session action wraps its keys after the comma and its
    // description across three display lines.
    let at: usize = (0..7).map(|action| grown[action]).sum();
    assert_eq!(
        &frame.joins[at..at + 3],
        &[Join::Break, Join::WrapSpace, Join::WrapSpace]
    );
    // A single-line action notes one break.
    let single: usize = (0..3).map(|action| grown[action]).sum();
    assert_eq!(&frame.joins[single..single + 1], &[Join::Break]);
}

/// A drag over a wrapped rebinding action copies it whole: the
/// continuation joins onto the first line with no newline
/// (`docs/tui.md`, "Selection and copy").
#[test]
fn a_drag_over_a_wrapped_rebind_action_copies_it_whole() {
    use crate::app::Effect;
    use crate::keyset::Keyset;
    let keys = Keyset::default();
    let screen = crate::rebind::KeysScreen::default();
    let frame = screen.frame(&keys, 80, 24);
    let grown = crate::rebind::heights(&keys, 80);
    let start: usize = (0..7).map(|action| grown[action]).sum();
    let top = u16::try_from(2 + start).expect("a row");
    let mut app = app();
    let effect = drag_over(
        &mut app,
        &frame,
        80,
        24,
        (4, top),
        (79, top.saturating_add(1)),
    );
    // The two display lines join with the dropped space and no newline.
    let first: String = frame.rows[start]
        .iter()
        .map(|(text, _, _)| text.as_str())
        .collect();
    let second: String = frame.rows[start + 1]
        .iter()
        .map(|(text, _, _)| text.as_str())
        .collect();
    assert_eq!(
        effect,
        Effect::Copy(format!("{} {}", first.trim_end(), second.trim_end()))
    );
}

/// A wrapped focused action reads barred on every display line, with
/// the gutter mark on the first only; the next action reads plain
/// (`docs/tui.md`, "Bindings").
#[test]
fn the_focused_wrapped_action_reads_barred_on_every_line() {
    use crate::keyset::Keyset;
    let keys = Keyset::default();
    let screen = crate::rebind::KeysScreen::default();
    let frame = screen.frame(&keys, 80, 24);
    let grown = crate::rebind::heights(&keys, 80);
    assert!(grown[0] > 1, "send wraps at 80 wide");
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    render(&frame, area, &mut buf, &mut Vec::new());
    for line in 0..grown[0] {
        let y = u16::try_from(2 + line).expect("a row");
        for x in 2..78 {
            assert!(
                buf[(x, y)].modifier.contains(Modifier::REVERSED),
                "bar at {x},{y}"
            );
        }
    }
    assert!(text(&buf, 2).starts_with("  › "));
    assert!(text(&buf, 3).starts_with("    "));
    let rest = u16::try_from(2 + grown[0]).expect("a row");
    for x in 0..80 {
        assert!(
            !buf[(x, rest)].modifier.contains(Modifier::REVERSED),
            "no bar at {x},{rest}"
        );
    }
}

/// The lines below the rows and the field note breaks of their own:
/// after a wrapped row they start new lines (`docs/tui.md`,
/// "Selection and copy").
#[test]
fn below_and_field_note_breaks_after_a_wrap() {
    use crate::app::Effect;
    let mut frame = made_frame(&["a", "b"], &["note one"], None);
    frame.joins = vec![Join::Break, Join::Wrap];
    let mut noted = app();
    let effect = drag_over(&mut noted, &frame, 80, 24, (2, 2), (79, 22));
    assert_eq!(effect, Effect::Copy("ab\nnote one".to_owned()));
    let mut fielded = made_frame(&["a", "b"], &[], Some(("query text", 10)));
    fielded.joins = vec![Join::Break, Join::Wrap];
    let mut other = app();
    let effect = drag_over(&mut other, &fielded, 80, 24, (4, 22), (8, 22));
    assert_eq!(effect, Effect::Copy("query".to_owned()));
}

/// Selecting with an unknown height never adds: a scrolled list keeps
/// its top, and the window's edge scrolls exactly onto the selection.
#[test]
fn select_with_an_unknown_height_never_adds() {
    // A scrolled list: down a short list with a small height first.
    let mut list = List::default();
    list.select(30, 40, 6);
    assert_eq!((list.selected(), list.top()), (30, 25));
    // The rewind view's unknown height: the selection moves and the top
    // stays, instead of overflowing `top + height`.
    list.select(30, 40, usize::MAX);
    assert_eq!((list.selected(), list.top()), (30, 25));
    // Just below the edge the top stays.
    let mut list = List::default();
    list.select(5, 10, 3);
    assert_eq!((list.selected(), list.top()), (5, 3));
    list.select(5, 10, 3);
    assert_eq!((list.selected(), list.top()), (5, 3));
    // Exactly on the edge the window scrolls onto the selection.
    list.select(6, 10, 3);
    assert_eq!((list.selected(), list.top()), (6, 4));
    // Past the edge it scrolls the same way.
    list.select(8, 10, 3);
    assert_eq!((list.selected(), list.top()), (8, 6));
}

/// A selection exactly on the new top stays, and a target exactly on the
/// exclusive bottom stays outside: the window still moves three rows
/// (`docs/tui.md`, "Swapped views").
#[test]
fn wheel_targets_window_holds_exact_edges() {
    // Selected target 0 sits exactly on the new top 0 after a wheel-up
    // that cannot move: it stays.
    assert_eq!(
        wheel_targets_window(true, 0, 0, 20, 6, &[0, 2, 5, 7, 9]),
        (0, 0)
    );
    // Selected row 3 sits exactly on the new top 3 after one step down
    // from a stale top: it stays, while a `<=` outside check would jump
    // it to the next target 5.
    assert_eq!(
        wheel_targets_window(false, 3, 0, 20, 6, &[0, 2, 5, 7, 9]),
        (3, 3)
    );
    // Target 7 sits exactly on the exclusive bottom of the new window
    // [1, 7): it stays outside, so a focus above clamps to 5, not 7.
    assert_eq!(
        wheel_targets_window(true, 9, 0, 20, 6, &[0, 2, 5, 7, 9]),
        (5, 1)
    );
}

/// A re-flow that leaves the selection or the first row shown past the
/// last row brings them onto it; a list in range stays put.
#[test]
fn clamp_moves_a_list_only_when_it_is_past_the_last_row() {
    // Selection 9, top 5: the last row is 9 at ten rows.
    let list = pressed(&vec![Key::Down; 9], 20, 5);
    assert_eq!((list.selected(), list.top()), (9, 5));
    let mut at_edge = list;
    at_edge.clamp(10);
    assert_eq!(at_edge, list, "the last row is in range");
    let mut past = list;
    past.clamp(9);
    assert_eq!((past.selected(), past.top()), (8, 5));
    let mut both = list;
    both.clamp(5);
    assert_eq!((both.selected(), both.top()), (4, 4));
    let mut none = list;
    none.clamp(0);
    assert_eq!((none.selected(), none.top()), (0, 0));
}

// What `Chrome` adds: fixed rows under the title, a field drawn in a row
// and a footer with styled keys.

/// `frame(rows)` with `top` fixed rows, each the text `top N` in bold.
fn chromed(rows: usize, top: usize) -> Frame {
    let mut shown = frame(rows);
    shown.list = List::gutter();
    shown.chrome = Some(Chrome {
        top: (0..top)
            .map(|at| {
                vec![(
                    format!("top {at}"),
                    Style::new().add_modifier(Modifier::BOLD),
                )]
            })
            .collect(),
        top_placement: crate::swapped::ChromeTopPlacement::AfterTitleGap,
        draft: None,
        footer: Vec::new(),
    });
    shown
}

#[test]
fn fixed_rows_take_height_from_the_body_one_for_one() {
    // 6 rows high: the title, blank row, footer and one line below leave 2.
    for (top, body) in [(0, 2), (1, 1), (2, 0), (3, 0), (9, 0)] {
        assert_eq!(rows_height(&chromed(8, top), 6), body, "{top} fixed rows");
    }
}

#[test]
fn fixed_rows_draw_under_the_title_before_the_body_in_their_style() {
    let area = Rect::new(0, 0, 40, 8);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    render(&chromed(5, 2), area, &mut buf, &mut targets);
    assert_eq!(text(&buf, 2), "top 0");
    assert_eq!(text(&buf, 3), "top 1");
    assert_eq!(text(&buf, 4), "  › row 0");
    assert!(buf[(0, 2)].modifier.contains(Modifier::BOLD));
    assert!(!buf[(4, 4)].modifier.contains(Modifier::BOLD));
    // A body row's target sits on the row it is drawn on.
    let row_0 = targets
        .iter()
        .find(|target| target.id == TargetId::View(Spot::Row(0)))
        .map(|target| target.rect.y);
    assert_eq!(row_0, Some(4));
}

#[test]
fn fixed_rows_never_reach_the_footer_row() {
    let area = Rect::new(0, 0, 40, 4);
    let mut buf = Buffer::empty(area);
    render(&chromed(5, 9), area, &mut buf, &mut Vec::new());
    assert_eq!(text(&buf, 2), "tobelow");
    // The footer is whole.
    assert_eq!(text(&buf, 3), "keys · Esc close");
}

/// `chromed(rows, 0)` with a field in `row` at `column`.
fn drafting(rows: usize, row: usize, column: usize, text: &str, caret: usize) -> Frame {
    let mut shown = chromed(rows, 0);
    if let Some(chrome) = &mut shown.chrome {
        chrome.draft = Some(Inline {
            row,
            column,
            text: text.to_owned(),
            caret,
        });
    }
    shown
}

#[test]
fn an_inline_field_draws_in_its_row_at_its_column_with_the_caret_reversed() {
    let area = Rect::new(0, 0, 40, 8);
    let mut buf = Buffer::empty(area);
    // The gutter is two columns; the field starts six further in, just
    // past the row's own text.
    render(
        &drafting(5, 1, 6, "abc", 3),
        area,
        &mut buf,
        &mut Vec::new(),
    );
    assert_eq!(text(&buf, 3), "    row 1 abc");
    assert!(buf[(13, 3)].modifier.contains(Modifier::REVERSED));
    assert!(!buf[(12, 3)].modifier.contains(Modifier::REVERSED));
}

#[test]
fn an_inline_field_in_a_row_scrolled_away_or_past_the_shown_rows_is_not_drawn() {
    let area = Rect::new(0, 0, 40, 6);
    // Two body rows fit after the title, blank row and footer, with the
    // inline field on row 1 last shown and row 2 first hidden.
    for (row, drawn) in [(1, true), (2, false)] {
        let mut buf = Buffer::empty(area);
        render(
            &drafting(8, row, 6, "zz", 0),
            area,
            &mut buf,
            &mut Vec::new(),
        );
        let any = (0..6).any(|y| text(&buf, y).contains("zz"));
        assert_eq!(any, drawn, "row {row}");
    }
    // Scrolled so the list starts at row 3, a field in row 2 is above it
    // and one in row 3 is the first shown.
    for (row, drawn) in [(2, false), (3, true)] {
        let mut scrolled = drafting(8, row, 6, "zz", 0);
        scrolled.list.select(5, 8, 3);
        assert_eq!(scrolled.list.top(), 3);
        let mut buf = Buffer::empty(area);
        render(&scrolled, area, &mut buf, &mut Vec::new());
        let any = (0..6).any(|y| text(&buf, y).contains("zz"));
        assert_eq!(any, drawn, "scrolled, row {row}");
    }
}

#[test]
fn a_long_inline_field_scrolls_to_keep_the_caret_in_view() {
    let area = Rect::new(0, 0, 16, 6);
    let mut buf = Buffer::empty(area);
    // Four cells precede the caret in the right-aligned text window.
    render(
        &drafting(2, 0, 6, "abcdefghijklmnopqrst", 20),
        area,
        &mut buf,
        &mut Vec::new(),
    );
    assert_eq!(text(&buf, 2), "  › row 0 pqrst");
}

#[test]
fn a_styled_footer_replaces_the_plain_one_and_gets_a_shared_esc_target() {
    let area = Rect::new(0, 0, 40, 6);
    let key = Style::new().fg(Color::Red);
    let mut styled = chromed(2, 0);
    if let Some(chrome) = &mut styled.chrome {
        chrome.footer = vec![
            ("Enter".to_owned(), key),
            (" save".to_owned(), Style::new()),
        ];
    }
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    render(&styled, area, &mut buf, &mut targets);
    assert_eq!(text(&buf, 5), "Enter save · Esc close");
    assert_eq!(buf[(0, 5)].fg, Color::Red);
    assert_ne!(buf[(6, 5)].fg, Color::Red);
    assert!(targets.iter().any(|target| {
        target.id == TargetId::View(Spot::Esc) && target.rect == Rect::new(13, 5, 9, 1)
    }));

    let mut plain = Buffer::empty(area);
    render(&chromed(2, 0), area, &mut plain, &mut Vec::new());
    assert_eq!(text(&plain, 5), "keys · Esc close");
}

#[test]
fn a_styled_cancel_footer_keeps_its_verb_and_targets_it() {
    let area = Rect::new(0, 0, 40, 6);
    let mut frame = chromed(2, 0);
    if let Some(chrome) = &mut frame.chrome {
        chrome.footer = vec![
            ("Esc".to_owned(), Style::new().add_modifier(Modifier::BOLD)),
            (" cancel".to_owned(), Ink::Muted.style()),
        ];
    }
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    render(&frame, area, &mut buf, &mut targets);
    assert_eq!(text(&buf, 5), "Esc cancel");
    assert!(targets.iter().any(|target| {
        target.id == TargetId::View(Spot::Esc) && target.rect == Rect::new(0, 5, 10, 1)
    }));
}

#[test]
fn a_title_back_suffix_moves_to_the_footer() {
    let area = Rect::new(0, 0, 40, 4);
    let mut frame = frame(0);
    frame.title = "Cards         Esc back".to_owned();
    frame.footer = "Enter choose".to_owned();
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    render(&frame, area, &mut buf, &mut targets);
    assert_eq!(text(&buf, 0), " Cards  /settings");
    assert_eq!(text(&buf, 3), "Enter choose · Esc back");
    assert!(targets.iter().any(|target| {
        target.id == TargetId::View(Spot::Esc) && target.rect == Rect::new(15, 3, 8, 1)
    }));
}

/// What a drag from the top-left of the body to the bottom-right of an
/// `area`-sized frame copies.
fn copied_from(frame: &Frame, width: u16, height: u16) -> String {
    let mut app = app();
    let effect = drag_over(
        &mut app,
        frame,
        width,
        height,
        (4, 2),
        (width - 3, height.saturating_sub(3)),
    );
    assert!(
        matches!(effect, crate::app::Effect::Copy(_)),
        "no copy: {effect:?}"
    );
    if let crate::app::Effect::Copy(text) = effect {
        text
    } else {
        String::new()
    }
}

#[test]
fn a_drag_copies_an_inline_field_only_from_a_shown_row() {
    // Six rows high: the fixed title, blank row, footer and one line below
    // leave two body rows. The field's row 1 is last shown, row 2 hidden.
    let shown = copied_from(&drafting(8, 1, 6, "zz", 0), 40, 6);
    assert!(shown.contains("zz"), "{shown:?}");
    let hidden = copied_from(&drafting(8, 2, 6, "zz", 0), 40, 6);
    assert!(!hidden.contains("zz"), "{hidden:?}");
}

#[test]
fn a_drag_copies_the_inline_field_as_drawn_scrolled_to_its_caret() {
    // The drag starts at the guttered body-text x: inset 2 + gutter 2.
    // At width 16 the inline field begins at x 10 and keeps its four-cell
    // window after the inset and gutter.
    let copied = copied_from(&drafting(2, 0, 6, "abcdefghijklmnopqrst", 20), 16, 6);
    assert!(copied.contains("rst"), "{copied:?}");
    assert!(!copied.contains("qrst"), "{copied:?}");
    assert!(!copied.contains("abc"), "{copied:?}");
}

#[test]
fn swapped_page_uncovered_cells_use_background() {
    use crate::look::{Look, ThemeSetting};
    use ratatui::backend::TestBackend;

    for setting in [ThemeSetting::Dark, ThemeSetting::Light] {
        let mut app = crate::app::testkit::attached(80, 24);
        assert_eq!(
            app.open_session_view(crate::app::SessionView::Jobs),
            crate::app::Effect::None
        );
        let mut screen = crate::screen::Screen::new(TestBackend::new(80, 24), 80, 24)
            .unwrap_or_else(|err| panic!("screen: {err}"));
        let (look, notice) = Look::new(setting.clone(), &|name| {
            (name == "COLORTERM").then(|| "truecolor".to_owned())
        });
        assert_eq!(notice, None);
        screen.set_look(look);
        screen
            .draw_with(&mut app, None, crate::view::render)
            .unwrap_or_else(|err| panic!("draw: {err}"));

        let frame = &screen.last().expect("a drawn frame").0;
        assert_eq!(
            frame[(79, 23)].bg,
            Role::Background.color(),
            "uncovered bottom-right cell in {setting:?}; bottom row: {:?}",
            text(frame, 23)
        );
    }
}

#[test]
fn a_wrapped_footer_skips_rows_above_a_one_row_area() {
    // `docs/tui.md`, "Swapped views": only drawn Esc cells are clickable.
    let area = Rect::new(2, 2, 4, 1);
    let mut buf = Buffer::empty(Rect::new(0, 0, 10, 5));
    let mut targets = Vec::new();

    draw_footer(
        &mut buf,
        area,
        [("aa · b · Esc close", Style::default())],
        TargetId::View(Spot::Esc),
        &mut targets,
    );

    for y in 0..area.y {
        for x in area.x..area.right() {
            assert_eq!(buf[(x, y)].symbol(), " ", "out-of-area cell at ({x}, {y})");
        }
    }
    let visible: String = (area.x..area.right())
        .map(|x| buf[(x, area.y)].symbol())
        .collect();
    assert_eq!(visible, "Esc ");
    assert_eq!(
        targets,
        [crate::mouse::Target {
            id: TargetId::View(Spot::Esc),
            rect: Rect::new(area.x, area.y, area.width, 1),
        }]
    );
}

#[test]
fn split_renderer_uses_panes_and_falls_back_below_its_minimum_width() {
    let area = Rect::new(0, 0, 100, 7);
    let mut split = frame(1);
    split.below.clear();
    split.rows = vec![vec![("skill".to_owned(), Some(Spot::Row(0)), Ink::Plain)]];
    split.list = List::default().gutter_surface();
    split.split_body = Some(SplitBody {
        minimum_width: 80,
        right_header: vec![vec![("Details".to_owned(), None, Style::default())]],
        right_body: ["first", "second", "third"]
            .into_iter()
            .map(|line| vec![(line.to_owned(), None, Style::default())])
            .collect(),
        right_scroll: 1,
    });
    split.title_accessory = Some(TitleAccessory {
        text: "2 skills · 1 off".to_owned(),
        style: Ink::Muted.style(),
    });

    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    render(&split, area, &mut buf, &mut targets);

    assert!(text(&buf, 2).contains("› skill"));
    assert_eq!(buf[(4, 2)].symbol(), "s");
    assert_eq!(buf[(52, 2)].symbol(), "D");
    assert_eq!(buf[(52, 3)].symbol(), "s");
    assert!(!text(&buf, 3).contains("first"));
    let action = targets
        .iter()
        .find(|target| target.id == TargetId::View(Spot::Row(0)))
        .expect("the drawn action cell has a click target");
    assert_eq!(action.rect, Rect::new(4, 2, 5, 1));
    assert_eq!(text(&buf, 0).find("2 skills · 1 off"), Some(83));
    assert_eq!(buf[(83, 0)].fg, Role::Muted.color());

    let narrow = Rect::new(0, 0, 79, 7);
    let mut fallback = Buffer::empty(narrow);
    let mut fallback_targets = Vec::new();
    render(&split, narrow, &mut fallback, &mut fallback_targets);
    assert!(text(&fallback, 2).contains("skill"));
    assert_eq!(fallback[(4, 2)].symbol(), "s");
    assert!(!text(&fallback, 2).contains("Details"));
}

#[test]
fn split_renderer_never_focuses_or_targets_a_row_without_an_action() {
    let area = Rect::new(0, 0, 100, 7);
    let mut split = frame(1);
    split.below.clear();
    split.rows = vec![vec![("Repo".to_owned(), None, Ink::Heading)]];
    split.list = List::default().gutter_surface();
    split.split_body = Some(SplitBody {
        minimum_width: 80,
        right_header: Vec::new(),
        right_body: Vec::new(),
        right_scroll: 0,
    });

    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    render(&split, area, &mut buf, &mut targets);

    assert_eq!(text(&buf, 2), "    Repo");
    assert!(
        !targets
            .iter()
            .any(|target| target.id == TargetId::View(Spot::Row(0)))
    );
    assert!(!buf[(2, 2)].modifier.contains(Modifier::BOLD));
    assert_ne!(buf[(2, 2)].bg, Role::Surface.color());
}

#[test]
fn a_default_frame_keeps_its_existing_screen_and_targets() {
    let area = Rect::new(0, 0, 30, 7);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();

    render(&frame(1), area, &mut buf, &mut targets);

    assert_eq!(text(&buf, 0), " Settings  /settings");
    assert_eq!(text(&buf, 1), "");
    assert_eq!(text(&buf, 2), "  row 0");
    assert_eq!(text(&buf, 3), "");
    assert_eq!(text(&buf, 4), "");
    assert_eq!(text(&buf, 5), "  below");
    assert_eq!(text(&buf, 6), "keys · Esc close");
    assert!(buf[(2, 2)].modifier.contains(Modifier::REVERSED));
    assert_eq!(
        targets,
        [
            crate::mouse::Target {
                id: TargetId::View(Spot::Row(0)),
                rect: Rect::new(2, 2, 26, 1),
            },
            crate::mouse::Target {
                id: TargetId::View(Spot::Esc),
                rect: Rect::new(7, 6, 9, 1),
            },
        ]
    );
}

#[test]
fn swapped_footer_wraps_up_and_targets_only_the_drawn_esc_cells() {
    // `docs/tui.md`, "Swapped views": a footer that doesn't fit wraps as an
    // overlay's does, and its Esc action ends the last row.
    let area = Rect::new(2, 3, 12, 5);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    let parts = [
        ("A · B · ", Style::default()),
        ("Esc close", Style::default()),
    ];
    draw_footer(
        &mut buf,
        area,
        parts,
        TargetId::View(Spot::Esc),
        &mut targets,
    );

    let row = |y| {
        (area.x..area.right())
            .map(|x| buf[(x, y)].symbol())
            .collect::<String>()
            .trim_end()
            .to_owned()
    };
    assert_eq!(row(6), "A · B");
    assert_eq!(row(7), "Esc close");
    assert_eq!(
        targets,
        [crate::mouse::Target {
            id: TargetId::View(Spot::Esc),
            rect: Rect::new(2, 7, 9, 1),
        }]
    );

    let fit = [("A · Esc close", Style::default())];
    let mut fitted = Buffer::empty(Rect::new(0, 0, 20, 2));
    let mut fit_targets = Vec::new();
    draw_footer(
        &mut fitted,
        Rect::new(0, 0, 20, 2),
        fit,
        TargetId::View(Spot::Esc),
        &mut fit_targets,
    );
    assert_eq!(text(&fitted, 1), "A · Esc close");
    assert_eq!(fit_targets[0].rect, Rect::new(4, 1, 9, 1));

    let wide = [("abcdefghijklm · Esc close", Style::default())];
    let mut cut = Buffer::empty(Rect::new(0, 0, 10, 3));
    let mut cut_targets = Vec::new();
    draw_footer(
        &mut cut,
        Rect::new(0, 0, 10, 3),
        wide,
        TargetId::View(Spot::Esc),
        &mut cut_targets,
    );
    assert_eq!(text(&cut, 1), "abcdefghij");
    assert_eq!(text(&cut, 2), "Esc close");
    assert_eq!(cut_targets[0].rect, Rect::new(0, 2, 9, 1));
}

/// A split view frame with simple detail rows and no content below the list.
fn split_test_frame() -> Frame {
    let mut shown = frame(0);
    shown.below.clear();
    shown.split_body = Some(SplitBody {
        minimum_width: 80,
        right_header: Vec::new(),
        right_body: Vec::new(),
        right_scroll: 0,
    });
    shown
}

/// Render a split-view frame and return the consumer-visible buffer and targets.
fn rendered_split(shown: &Frame, area: Rect) -> (Buffer, Vec<crate::mouse::Target>) {
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    render(shown, area, &mut buf, &mut targets);
    (buf, targets)
}

#[test]
fn split_cells_target_only_visible_text_and_esc_is_not_a_row_action() {
    let area = Rect::new(0, 0, 100, 8);
    let mut shown = split_test_frame();
    shown.list = List::default().gutter_surface();
    shown.rows = vec![
        vec![("Esc-only".to_owned(), Some(Spot::Esc), Ink::Plain)],
        vec![
            (String::new(), Some(Spot::Item(7)), Ink::Plain),
            ("action".to_owned(), Some(Spot::Row(1)), Ink::Plain),
        ],
    ];
    shown.split_body = Some(SplitBody {
        minimum_width: 80,
        right_header: vec![vec![
            (String::new(), Some(Spot::Cell(0, 0)), Style::default()),
            (
                "visible".to_owned(),
                Some(Spot::Switch { row: 0, at: 0 }),
                Style::default(),
            ),
        ]],
        right_body: Vec::new(),
        right_scroll: 0,
    });
    let (buf, targets) = rendered_split(&shown, area);
    assert!(
        text(&buf, 2).starts_with("    Esc-only"),
        "Esc does not make a selectable row: {}",
        text(&buf, 2)
    );
    assert!(!buf[(2, 2)].modifier.contains(Modifier::BOLD));
    assert_ne!(buf[(2, 2)].bg, Role::Surface.color());
    assert!(
        !targets
            .iter()
            .any(|target| target.id == TargetId::View(Spot::Item(7)))
    );
    assert!(
        targets
            .iter()
            .any(|target| target.id == TargetId::View(Spot::Row(1)))
    );
    assert!(
        targets
            .iter()
            .any(|target| { target.id == TargetId::View(Spot::Switch { row: 0, at: 0 }) })
    );
    assert!(
        !targets
            .iter()
            .any(|target| target.id == TargetId::View(Spot::Cell(0, 0)))
    );

    shown.list.select(
        1,
        shown.rows.len(),
        rows_height(&shown, usize::from(area.height)),
    );
    let (selected, _) = rendered_split(&shown, area);
    assert!(text(&selected, 3).starts_with("  › action"));
}

#[test]
fn split_rows_reserve_one_control_gap_and_keep_action_targets_on_the_drawn_lines() {
    let area = Rect::new(0, 0, 100, 10);
    let mut shown = split_test_frame();
    shown.list = List::default().gutter_surface();
    shown.rows = vec![
        vec![("row zero".to_owned(), Some(Spot::Row(0)), Ink::Plain)],
        vec![("shadow one".to_owned(), Some(Spot::Cell(0, 0)), Ink::Plain)],
        vec![("shadow two".to_owned(), Some(Spot::Cell(0, 1)), Ink::Plain)],
    ];
    let (buf, targets) = rendered_split(&shown, area);
    assert!(text(&buf, 2).contains("row zero"));
    assert_eq!(
        text(&buf, 3),
        "",
        "the detail controls have a blank spacer before them"
    );
    assert!(text(&buf, 4).contains("shadow one"));
    assert!(text(&buf, 5).contains("shadow two"));
    for (spot, y) in [
        (Spot::Row(0), 2),
        (Spot::Cell(0, 0), 4),
        (Spot::Cell(0, 1), 5),
    ] {
        let target = targets
            .iter()
            .find(|target| target.id == TargetId::View(spot))
            .unwrap();
        assert_eq!(
            target.rect.y, y,
            "target follows the rendered cell {spot:?}"
        );
    }
}

#[test]
fn split_detail_body_distinguishes_exact_fit_from_overflow_and_empty_space() {
    let area = Rect::new(0, 0, 100, 6);
    let mut exact = split_test_frame();
    exact.split_body = Some(SplitBody {
        minimum_width: 80,
        right_header: vec![vec![("Details".to_owned(), None, Style::default())]],
        right_body: ["first detail", "last detail"]
            .into_iter()
            .map(|line| vec![(line.to_owned(), None, Style::default())])
            .collect(),
        right_scroll: 0,
    });
    let (fit, _) = rendered_split(&exact, area);
    assert!(text(&fit, 3).contains("first detail"));
    assert!(text(&fit, 4).contains("last detail"));
    assert_eq!(
        text(&fit, 5),
        "keys · Esc close",
        "the first row below an exact-fit body stays free of a zero-lines marker"
    );

    let mut header_fills_body = split_test_frame();
    if let Some(split) = &mut header_fills_body.split_body {
        split.right_header = ["Details", "Description", "Settings"]
            .into_iter()
            .map(|line| vec![(line.to_owned(), None, Style::default())])
            .collect();
        split.right_body = vec![vec![("leftover detail".to_owned(), None, Style::default())]];
    }
    let (header_only, _) = rendered_split(&header_fills_body, area);
    assert!(text(&header_only, 2).contains("Details"));
    assert!(text(&header_only, 3).contains("Description"));
    assert!(text(&header_only, 4).contains("Settings"));
    assert!(
        !(0..area.height).any(|row| text(&header_only, row).contains("more lines")),
        "leftover body lines do not draw a marker when the header fills all shown rows"
    );
    assert_eq!(
        text(&header_only, 5),
        "keys · Esc close",
        "the footer remains intact when the header fills all shown rows"
    );

    let mut short = split_test_frame();
    if let Some(split) = &mut short.split_body {
        split.right_header = vec![vec![("Details".to_owned(), None, Style::default())]];
        split.right_body = vec![vec![("first detail".to_owned(), None, Style::default())]];
    }
    let (spare, _) = rendered_split(&short, area);
    assert!(text(&spare, 3).contains("first detail"));
    assert!(
        !text(&spare, 4).contains("0 more lines"),
        "unused body space has no overflow label"
    );

    let mut overflow = split_test_frame();
    if let Some(split) = &mut overflow.split_body {
        split.right_header = vec![vec![("Details".to_owned(), None, Style::default())]];
        split.right_body = ["first detail", "last detail", "extra detail"]
            .into_iter()
            .map(|line| vec![(line.to_owned(), None, Style::default())])
            .collect();
    }
    let (scrolled, _) = rendered_split(&overflow, area);
    assert!(text(&scrolled, 3).contains("first detail"));
    assert!(text(&scrolled, 4).contains("2 more lines"));
    assert!(
        !text(&scrolled, 5).contains("more lines"),
        "the marker never covers the footer"
    );
}

#[test]
fn split_chrome_and_notes_stop_at_the_footer_boundary() {
    let area = Rect::new(0, 0, 100, 3);
    let mut shown = split_test_frame();
    shown.chrome = Some(Chrome {
        top: vec![vec![("too low".to_owned(), Style::default())]],
        top_placement: crate::swapped::ChromeTopPlacement::AfterTitleGap,
        draft: None,
        footer: Vec::new(),
    });
    shown.below = vec!["note one".to_owned(), "note two".to_owned()];
    let (buf, _) = rendered_split(&shown, area);
    assert_eq!(
        text(&buf, 1),
        "  note one",
        "the first note renders above the footer"
    );
    assert_eq!(
        text(&buf, 2),
        "keys · Esc close",
        "fixed rows and later notes do not overwrite the footer"
    );

    let mut fits = split_test_frame();
    fits.chrome = Some(Chrome {
        top: vec![vec![("top row".to_owned(), Style::default())]],
        top_placement: crate::swapped::ChromeTopPlacement::AfterTitleGap,
        draft: None,
        footer: Vec::new(),
    });
    fits.below.clear();
    let (buf, _) = rendered_split(&fits, Rect::new(0, 0, 100, 4));
    assert_eq!(text(&buf, 2), "top row");
    assert_eq!(text(&buf, 3), "keys · Esc close");
}

#[test]
fn split_inline_fields_draw_on_the_last_shown_row_but_not_at_or_after_the_boundary() {
    let area = Rect::new(0, 0, 100, 6);
    for (row, visible) in [(2, true), (3, false), (4, false)] {
        let mut shown = split_test_frame();
        shown.chrome = Some(Chrome {
            top: Vec::new(),
            top_placement: crate::swapped::ChromeTopPlacement::AfterTitleGap,
            draft: Some(Inline {
                row,
                column: 6,
                text: "draft-marker".to_owned(),
                caret: 4,
            }),
            footer: Vec::new(),
        });
        let (buf, _) = rendered_split(&shown, area);
        let draft_drawn = (0..area.height).any(|y| text(&buf, y).contains("draft-marker"));
        assert_eq!(draft_drawn, visible, "inline row {row}");
        assert!(
            text(&buf, 5).contains("keys"),
            "the footer remains visible: {}",
            text(&buf, 5)
        );
        if row == rows_height(&shown, usize::from(area.height)) {
            assert_eq!(
                text(&buf, 5),
                "keys · Esc close",
                "a draft exactly one row past the body is absent and leaves the footer intact"
            );
        }
    }

    let mut field = split_test_frame();
    field.field = Some(("visible field".to_owned(), 5));
    let (visible, _) = rendered_split(&field, Rect::new(0, 0, 100, 3));
    assert!(text(&visible, 1).contains("visible field"));
    let (hidden, _) = rendered_split(&field, Rect::new(0, 0, 100, 2));
    assert_eq!(
        text(&hidden, 1),
        "keys · Esc close",
        "a field at the footer boundary is not drawn"
    );

    let (title_only, _) = rendered_split(&split_test_frame(), Rect::new(0, 0, 100, 1));
    assert!(text(&title_only, 0).starts_with(" Settings"));
    assert!(
        !text(&title_only, 0).contains("keys"),
        "a footer with no row cannot cover the title"
    );
}
