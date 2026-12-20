//! Tests for the overlay frame: edges, padding, titles, bars, widths,
//! placement and clipping.

use crate::app::testkit::rows;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier};
use ratatui::text::Span;

use super::{Place, Row, bar, choices, draw, height, hint, inner, legend, width};
use crate::mouse::{Target, TargetId};
use crate::theme::Role;

const SURFACE: Color = Color::Indexed(25);
const ACCENT: Color = Color::Indexed(2);
const BLACK: Color = Color::Rgb(0, 0, 0);

/// An overlay with a title, two body rows and a footer.
fn overlay() -> super::Overlay {
    super::Overlay {
        title: Some(("Title".to_owned(), Some(Span::raw("✕")))),
        close: None,
        body: vec![
            Row {
                spans: vec![Span::raw("first")],
                right: Vec::new(),
                targets: Vec::new(),
                barred: false,
            },
            Row {
                spans: vec![Span::raw("second")],
                right: Vec::new(),
                targets: Vec::new(),
                barred: false,
            },
        ],
        footer: Some(hint("foot")),
        prefer: 71,
    }
}

/// Draws `overlay` in `area`, returning the buffer, the slab and the targets.
fn drawn(overlay: &super::Overlay, area: Rect, place: Place) -> (Buffer, Rect, Vec<Target>) {
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    let slab = draw(&mut buf, area, overlay, place, &mut targets);
    (buf, slab, targets)
}

#[test]
fn edges_pad_title_body_and_footer() {
    let area = Rect::new(0, 0, 80, 24);
    let (buf, slab, _) = drawn(&overlay(), area, Place::Centre);
    let shown = rows(&buf);
    // The slab is the content plus four columns: "second" is 6, the
    // footer 4, the title 5 with its ✕, so 40, centred at column 20.
    assert_eq!(slab, Rect::new(20, 7, 40, 10));
    // The ▄ edge above and the ▀ edge below, in `surface` with the
    // background untouched.
    for x in 20u16..60 {
        assert_eq!(shown[7].chars().nth(x.into()).unwrap(), '▄', "col {x}");
        assert_eq!(buf[(x, 7)].fg, SURFACE);
        assert_eq!(buf[(x, 7)].bg, Color::Reset);
        assert_eq!(shown[16].chars().nth(x.into()).unwrap(), '▀', "col {x}");
        assert_eq!(buf[(x, 16)].fg, SURFACE);
        assert_eq!(buf[(x, 16)].bg, Color::Reset);
    }
    // One blank row inside each edge, tinted and empty.
    for y in [8u16, 15u16] {
        for x in 20u16..60 {
            assert_eq!(
                shown[usize::from(y)].chars().nth(x.into()).unwrap(),
                ' ',
                "row {y} col {x}"
            );
            assert_eq!(buf[(x, y)].bg, SURFACE);
        }
    }
    // The title, one blank row, the body, one blank row, the footer.
    assert!(shown[9].contains("Title"), "{}", shown[9]);
    assert!(shown[11].contains("first"), "{}", shown[11]);
    assert!(shown[12].contains("second"), "{}", shown[12]);
    assert!(shown[14].contains("foot"), "{}", shown[14]);
    assert!(shown[10].trim().is_empty(), "{}", shown[10]);
    assert!(shown[13].trim().is_empty(), "{}", shown[13]);
    assert_eq!(height(&overlay()), 10);
}

#[test]
fn text_rows_open_and_close_with_two_blank_columns_and_no_stripe() {
    let area = Rect::new(0, 0, 80, 24);
    let (buf, slab, _) = drawn(&overlay(), area, Place::Centre);
    let shown = rows(&buf);
    for y in [9, 11, 12, 14] {
        let row = &shown[y];
        let cells: Vec<char> = row.chars().collect();
        assert_eq!(cells[20], ' ', "row {y}");
        assert_eq!(cells[21], ' ', "row {y}");
        assert_eq!(cells[58], ' ', "row {y}");
        assert_eq!(cells[59], ' ', "row {y}");
        assert_eq!(slab, Rect::new(20, 7, 40, 10));
    }
    for (y, row) in shown.iter().enumerate() {
        assert!(!row.contains('▌'), "row {y}: {row}");
    }
    // Outside the slab the screen behind reads: no tint, symbols kept.
    assert_eq!(buf[(0, 9)].bg, Color::Reset);
    assert_eq!(buf[(79, 9)].bg, Color::Reset);
}

#[test]
fn the_title_is_bold_accent_with_its_end_dim_at_the_right() {
    let area = Rect::new(0, 0, 80, 24);
    let (buf, slab, _) = drawn(&overlay(), area, Place::Centre);
    let title = &buf[(slab.x + 2, slab.y + 2)];
    assert_eq!(title.fg, Role::Accent.color());
    assert!(title.modifier.contains(Modifier::BOLD));
    // The ✕ ends the content's right end, dim.
    let cross = &buf[(slab.right() - 3, slab.y + 2)];
    assert_eq!(cross.symbol(), "✕");
    assert!(cross.modifier.contains(Modifier::DIM));
}

#[test]
fn the_barred_row_is_black_on_accent_with_its_gutter() {
    let picked = super::Overlay {
        title: None,
        close: None,
        body: choices(
            &[("Enter", "leave them running"), ("c", "close all")],
            0,
            36,
        ),
        footer: None,
        prefer: 71,
    };
    let area = Rect::new(0, 0, 80, 24);
    let (buf, slab, _) = drawn(&picked, area, Place::Centre);
    // Every cell of the overlay's width carries the bar's tint on the
    // focused row, and the surface tint on the other.
    let wide = usize::from(slab.width);
    for dx in 0..wide {
        let x = slab.x.saturating_add(u16::try_from(dx).unwrap_or(u16::MAX));
        assert_eq!(buf[(x, slab.y + 2)].bg, ACCENT, "bar col {dx}");
        assert_eq!(buf[(x, slab.y + 3)].bg, SURFACE, "plain col {dx}");
    }
    // The focused row's text is black and bold, with "› " in its gutter
    // past the frame's two blank columns.
    let gutter: String = (0..2)
        .map(|dx| buf[(slab.x + 2 + dx, slab.y + 2)].symbol().to_owned())
        .collect();
    assert_eq!(gutter, "› ");
    for dx in 0..wide {
        let x = slab.x.saturating_add(u16::try_from(dx).unwrap_or(u16::MAX));
        let cell = &buf[(x, slab.y + 2)];
        if cell.symbol() != " " {
            assert_eq!(cell.fg, BLACK, "col {dx}");
            assert!(cell.modifier.contains(Modifier::BOLD), "col {dx}");
        }
    }
    // Exactly one barred row: the focused choice.
    let barred = picked.body.iter().filter(|row| row.barred).count();
    assert_eq!(barred, 1);
}

#[test]
fn the_legend_is_keys_bold_labels_dim() {
    let foot = legend(&[("↑↓", "move"), ("Esc", "closes")]);
    let area = Rect::new(0, 0, 80, 24);
    let framed = super::Overlay {
        title: None,
        close: None,
        body: Vec::new(),
        footer: Some(foot),
        prefer: 71,
    };
    let (buf, slab, _) = drawn(&framed, area, Place::Centre);
    let row = slab.y + 2;
    let text: String = (slab.x..slab.right())
        .map(|x| buf[(x, row)].symbol().to_owned())
        .collect();
    assert!(text.contains("↑↓ move · Esc closes"), "{text}");
    let key = &buf[(slab.x + 2, row)];
    assert_eq!(key.symbol(), "↑");
    assert!(key.modifier.contains(Modifier::BOLD));
    assert!(!key.modifier.contains(Modifier::DIM));
    let label_at = text.find("move").unwrap_or_else(|| panic!("{text}")) + usize::from(slab.x);
    let label = &buf[(u16::try_from(label_at).unwrap_or(u16::MAX), row)];
    assert!(label.modifier.contains(Modifier::DIM));
    assert!(!label.modifier.contains(Modifier::BOLD));
}

#[test]
fn width_boundaries() {
    assert_eq!(width(35, 71, 80), 40);
    assert_eq!(width(36, 71, 80), 40);
    assert_eq!(width(146, 200, 200), 150);
    assert_eq!(width(147, 200, 200), 150);
    // Capped at the screen, and the preference shrinks on a narrow one.
    assert_eq!(width(100, 96, 50), 50);
    assert_eq!(width(52, 71, 60), 56);
    assert_eq!(inner(0), 0);
    assert_eq!(inner(4), 0);
    assert_eq!(inner(5), 1);
}

#[test]
fn centring_at_odd_and_even_margins() {
    let framed = super::Overlay {
        title: None,
        close: None,
        body: vec![Row {
            spans: vec![Span::raw("x".repeat(36))],
            right: Vec::new(),
            targets: Vec::new(),
            barred: false,
        }],
        footer: None,
        prefer: 71,
    };
    // Content 36 gives width 40.
    let (_, even, _) = drawn(&framed, Rect::new(0, 0, 80, 24), Place::Centre);
    assert_eq!(even, Rect::new(20, 9, 40, 5));
    let (_, odd, _) = drawn(&framed, Rect::new(0, 0, 81, 24), Place::Centre);
    assert_eq!(odd.x, 20);
    assert_eq!(odd.width, 40);
}

#[test]
fn dock_is_full_width_at_the_bottom() {
    let area = Rect::new(0, 0, 80, 24);
    let (buf, slab, _) = drawn(&overlay(), area, Place::Dock);
    assert_eq!(slab, Rect::new(0, 14, 80, 10));
    assert_eq!(buf.area, area);
    let shown = rows(&buf);
    assert!(shown[23].chars().all(|ch| ch == '▀'), "{}", shown[23]);
}

#[test]
fn targets_shift_by_the_frame_and_clip_to_the_area() {
    let framed = super::Overlay {
        title: Some(("Title".to_owned(), None)),
        close: Some(TargetId::CloseOverlay),
        body: vec![Row {
            spans: vec![Span::raw("first")],
            right: Vec::new(),
            targets: vec![(0, 5, TargetId::Badge), (30, 90, TargetId::NewBelow)],
            barred: false,
        }],
        footer: None,
        prefer: 71,
    };
    let area = Rect::new(10, 5, 80, 24);
    let (_, slab, targets) = drawn(&framed, area, Place::Centre);
    // The ✕ target sits on the title row's right end.
    assert!(
        targets
            .iter()
            .any(|target| target.id == TargetId::CloseOverlay
                && target.rect == Rect::new(slab.right() - 3, slab.y + 2, 1, 1)),
        "{targets:?}"
    );
    // The row target shifts past the frame's two blank columns.
    assert!(
        targets.iter().any(|target| target.id == TargetId::Badge
            && target.rect == Rect::new(slab.x + 2, slab.y + 4, 5, 1)),
        "{targets:?}"
    );
    // Past the content's right end it clips to the inner width.
    let clipped = targets
        .iter()
        .find(|target| target.id == TargetId::NewBelow)
        .expect("the clipped target");
    assert_eq!(clipped.rect.right(), slab.right() - 2, "{targets:?}");
    assert!(clipped.rect.width > 0, "{targets:?}");
    for target in &targets {
        assert!(
            slab.contains(Position::new(target.rect.x, target.rect.y)),
            "{target:?}"
        );
        assert!(
            area.contains(Position::new(target.rect.x, target.rect.y)),
            "{target:?}"
        );
    }
}

/// A buffer full of text, as a conversation behind an overlay.
fn full_of_text(area: Rect) -> Buffer {
    let mut buf = Buffer::empty(area);
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            buf[(x, y)].set_symbol("x");
        }
    }
    buf
}

#[test]
fn pad_and_gap_rows_blank_the_screen_behind() {
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = full_of_text(area);
    let mut targets = Vec::new();
    let slab = draw(&mut buf, area, &overlay(), Place::Centre, &mut targets);
    assert_eq!(slab, Rect::new(20, 7, 40, 10));
    let shown = rows(&buf);
    // The pad rows inside the edges and the gaps between sections
    // blank the conversation behind them instead of tinting its text.
    for y in [8u16, 10, 13, 15] {
        for x in 20u16..60 {
            assert_eq!(
                shown[usize::from(y)].chars().nth(x.into()).unwrap(),
                ' ',
                "row {y} col {x}"
            );
        }
    }
    // The content rows still draw their text.
    assert!(shown[9].contains("Title"), "{}", shown[9]);
    assert!(shown[11].contains("first"), "{}", shown[11]);
}

#[test]
fn short_areas_write_no_edge_outside_the_area() {
    for height in [1u16, 2] {
        let area = Rect::new(0, 5, 80, height);
        let mut buf = full_of_text(Rect::new(0, 0, 80, 24));
        let mut targets = Vec::new();
        let slab = draw(&mut buf, area, &overlay(), Place::Centre, &mut targets);
        assert_eq!(slab.height, height, "height {height}");
        // Above and below the area the buffer keeps its text: no ▄
        // or ▀ edge spills out of a trimmed stack.
        for y in [4u16, 7] {
            for x in 0u16..80 {
                assert_eq!(buf[(x, y)].symbol(), "x", "height {height} row {y} col {x}");
            }
        }
        // The area itself keeps the title.
        let shown: String = (0..80).map(|x| buf[(x, 5)].symbol().to_owned()).collect();
        assert!(shown.contains("Title"), "height {height}: {shown}");
    }
}

#[test]
fn an_empty_area_draws_nothing() {
    let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
    let mut targets = Vec::new();
    let slab = draw(
        &mut buf,
        Rect::new(5, 5, 0, 0),
        &overlay(),
        Place::Centre,
        &mut targets,
    );
    assert!(slab.is_empty());
    assert!(targets.is_empty());
}

#[test]
fn short_areas_give_way_in_order() {
    let framed = || super::Overlay {
        title: Some(("Title".to_owned(), None)),
        close: None,
        body: vec![
            Row {
                spans: vec![Span::raw("first")],
                right: Vec::new(),
                targets: Vec::new(),
                barred: false,
            },
            Row {
                spans: vec![Span::raw("second")],
                right: Vec::new(),
                targets: Vec::new(),
                barred: false,
            },
        ],
        footer: None,
        prefer: 71,
    };
    let shown_at = |height: u16| {
        let area = Rect::new(0, 0, 80, height);
        let (buf, slab, _) = drawn(&framed(), area, Place::Centre);
        (rows(&buf), slab)
    };
    // At 1 a single row, the title, with no edges.
    let (shown, _) = shown_at(1);
    assert_eq!(shown.len(), 1);
    assert!(shown[0].contains("Title"), "{shown:?}");
    assert!(
        !shown[0].contains('▄') && !shown[0].contains('▀'),
        "{shown:?}"
    );
    // At 2 that row and the ▀ edge.
    let (shown, _) = shown_at(2);
    assert!(shown[0].contains("Title"), "{shown:?}");
    assert!(shown[1].trim().chars().all(|ch| ch == '▀'), "{shown:?}");
    // At 3 both edges.
    let (shown, _) = shown_at(3);
    assert!(shown[0].trim().chars().all(|ch| ch == '▄'), "{shown:?}");
    assert!(shown[1].contains("Title"), "{shown:?}");
    assert!(shown[2].trim().chars().all(|ch| ch == '▀'), "{shown:?}");
    // At 4 the top pad row too, at 5 both pad rows.
    let (shown, _) = shown_at(4);
    assert!(shown[1].trim().is_empty(), "{shown:?}");
    assert!(shown[2].contains("Title"), "{shown:?}");
    let (shown, _) = shown_at(5);
    assert!(
        shown[1].trim().is_empty() && shown[3].trim().is_empty(),
        "{shown:?}"
    );
    assert!(shown[2].contains("Title"), "{shown:?}");
    // At 6 the title gap.
    let (shown, _) = shown_at(6);
    assert!(shown[2].contains("Title"), "{shown:?}");
    assert!(shown[3].trim().is_empty(), "{shown:?}");
}

#[test]
fn a_short_body_only_area_keeps_its_first_row() {
    let framed = super::Overlay {
        title: None,
        close: None,
        body: vec![
            Row {
                spans: vec![Span::raw("first")],
                right: Vec::new(),
                targets: Vec::new(),
                barred: false,
            },
            Row {
                spans: vec![Span::raw("second")],
                right: Vec::new(),
                targets: Vec::new(),
                barred: false,
            },
        ],
        footer: None,
        prefer: 71,
    };
    let area = Rect::new(0, 0, 80, 1);
    let (buf, _, _) = drawn(&framed, area, Place::Centre);
    assert!(rows(&buf)[0].contains("first"), "{:?}", rows(&buf));
    let area = Rect::new(0, 0, 80, 6);
    let (buf, _, _) = drawn(&framed, area, Place::Centre);
    let shown = rows(&buf).join("\n");
    assert!(shown.contains("second"), "{shown}");
}

#[test]
fn choices_keep_the_key_column_and_hang_wrapped_text() {
    let made = choices(
        &[("Enter", "leave them running"), ("c", "close all")],
        1,
        40,
    );
    assert_eq!(made.len(), 2);
    assert!(!made[0].barred);
    assert!(made[1].barred);
    let first: String = made[0]
        .spans
        .iter()
        .map(|span| span.content.to_string())
        .collect();
    let second: String = made[1]
        .spans
        .iter()
        .map(|span| span.content.to_string())
        .collect();
    assert_eq!(first, "  Enter  leave them running");
    assert_eq!(second, "› c      close all");
    // A long description wraps under its own start.
    let wrapped = choices(&[("c", "close all the sessions now please")], 0, 20);
    assert_eq!(wrapped.len(), 3);
    let hang: String = wrapped[1]
        .spans
        .iter()
        .map(|span| span.content.to_string())
        .collect();
    assert!(hang.starts_with("  "), "{hang}");
    assert!(hang.contains("sessions"), "{hang}");
    assert!(wrapped[1].barred);
}

#[test]
fn bar_marks_the_focused_row() {
    let row = Row {
        spans: vec![Span::raw("enter")],
        right: Vec::new(),
        targets: Vec::new(),
        barred: false,
    };
    assert!(bar(row).barred);
}

#[test]
fn an_overwide_footer_entry_gets_its_own_cut_row() {
    let entry = "x".repeat(41);
    let framed = super::Overlay {
        title: None,
        close: None,
        body: Vec::new(),
        footer: Some(hint(&format!("ok · {entry}"))),
        prefer: 71,
    };
    let area = Rect::new(0, 0, 30, 20);
    let (buf, slab, _) = drawn(&framed, area, Place::Centre);
    assert_eq!(slab.width, 30);
    let inner_left = slab.x + 2;
    let inner_right = slab.right() - 2;
    let footer_rows: Vec<_> = (slab.y + 1..slab.bottom() - 1)
        .filter_map(|y| {
            let text: String = (inner_left..inner_right)
                .map(|x| buf[(x, y)].symbol().to_owned())
                .collect();
            (!text.trim().is_empty()).then_some((y, text))
        })
        .collect();
    assert_eq!(footer_rows.len(), 2, "{footer_rows:?}");
    assert_eq!(footer_rows[0].1.trim_end(), "ok");
    assert_eq!(footer_rows[1].1, "x".repeat(26));
    for (y, _) in &footer_rows {
        assert_eq!(buf[(inner_right, *y)].symbol(), " ");
        assert_eq!(buf[(inner_right + 1, *y)].symbol(), " ");
    }
    assert!(matches!(buf[(slab.x, slab.y)].symbol(), "▄" | "┌"));
    assert!(matches!(
        buf[(slab.right() - 1, slab.y)].symbol(),
        "▄" | "┐"
    ));
    assert!(matches!(
        buf[(slab.x, slab.bottom() - 1)].symbol(),
        "▀" | "└"
    ));
    assert!(matches!(
        buf[(slab.right() - 1, slab.bottom() - 1)].symbol(),
        "▀" | "┘"
    ));
}

#[test]
fn a_long_footer_widens_past_the_preferred_overlay_width() {
    let framed = super::Overlay {
        title: None,
        close: None,
        body: vec![one_row()],
        footer: Some(hint(&"x".repeat(98))),
        prefer: 96,
    };
    let (_, slab, _) = drawn(&framed, Rect::new(0, 0, 160, 24), Place::Centre);
    assert_eq!(slab.width, 102);
}

#[test]
fn wrapped_footer_rows_start_at_the_body_text_column() {
    let framed = super::Overlay {
        title: None,
        close: None,
        body: vec![one_row()],
        footer: Some(hint(&format!("first · {}", "x".repeat(40)))),
        prefer: 71,
    };
    let (buf, slab, _) = drawn(&framed, Rect::new(0, 0, 40, 20), Place::Centre);
    let text_x = slab.x + 2;
    let (body_y, _) = super::body_rows(&framed, Rect::new(0, 0, 40, 20), Place::Centre).1[0];
    let footer_rows: Vec<_> = (slab.y..slab.bottom())
        .filter(|y| {
            (text_x..slab.right() - 2)
                .any(|x| buf[(x, *y)].symbol() == "f" || buf[(x, *y)].symbol() == "x")
        })
        .collect();
    assert_eq!(footer_rows.len(), 2);
    assert_eq!(buf[(text_x, body_y)].symbol(), "r");
    assert_eq!(buf[(text_x, footer_rows[0])].symbol(), "f");
    assert_eq!(buf[(text_x, footer_rows[1])].symbol(), "x");
}

#[test]
fn a_short_area_drops_all_wrapped_footer_rows_with_their_gap() {
    let framed = super::Overlay {
        title: None,
        close: None,
        body: vec![one_row()],
        footer: Some(hint(&format!("a · {}", "x".repeat(40)))),
        prefer: 71,
    };
    let area = Rect::new(0, 0, 40, 6);
    let (buf, slab, _) = drawn(&framed, area, Place::Centre);
    assert_eq!(slab.height, 5);
    let shown = rows(&buf).join("\n");
    assert!(shown.contains("row"), "{shown}");
    assert!(!shown.contains('a'), "{shown}");
    assert!(!shown.contains('x'), "{shown}");
}

#[test]
fn layout_height_counts_every_wrapped_footer_row() {
    let footer = |text: &str| super::Overlay {
        title: None,
        close: None,
        body: vec![one_row()],
        footer: Some(hint(text)),
        prefer: 71,
    };
    let area = Rect::new(0, 0, 40, 20);
    let (_, one, _) = drawn(&footer("ok"), area, Place::Centre);
    let (_, two, _) = drawn(
        &footer(&format!("first · {}", "x".repeat(40))),
        area,
        Place::Centre,
    );
    assert_eq!(one.height + 1, two.height);
}

#[test]
fn the_right_end_keeps_priority_when_cut() {
    let framed = super::Overlay {
        title: None,
        close: None,
        body: vec![Row {
            spans: vec![Span::raw("a very long left text that overflows")],
            right: vec![Span::raw("tag")],
            targets: Vec::new(),
            barred: false,
        }],
        footer: None,
        prefer: 71,
    };
    let area = Rect::new(0, 0, 40, 24);
    let (buf, slab, _) = drawn(&framed, area, Place::Centre);
    assert_eq!(slab.width, 40);
    let row = slab.y + 2;
    let text: String = (slab.x..slab.right())
        .map(|x| buf[(x, row)].symbol().to_owned())
        .collect();
    assert!(text.ends_with("tag  "), "{text}");
}

/// A body row of one plain span.
fn one_row() -> Row {
    Row {
        spans: vec![Span::raw("row")],
        right: Vec::new(),
        targets: Vec::new(),
        barred: false,
    }
}

#[test]
fn height_counts_the_title_its_gap_and_the_footer() {
    let overlay = |title: bool, body: usize, footer: bool| super::Overlay {
        title: title.then(|| ("Title".to_owned(), None)),
        close: None,
        body: (0..body).map(|_| one_row()).collect(),
        footer: footer.then(|| hint("foot")),
        prefer: 71,
    };
    assert_eq!(height(&overlay(false, 0, false)), 4);
    // The title is a row; its gap comes only with a body or footer.
    assert_eq!(height(&overlay(true, 0, false)), 5);
    assert_eq!(height(&overlay(false, 1, false)), 5);
    assert_eq!(height(&overlay(true, 1, false)), 7);
    assert_eq!(height(&overlay(false, 0, true)), 5);
    assert_eq!(height(&overlay(true, 0, true)), 7);
    assert_eq!(height(&overlay(false, 1, true)), 7);
}

#[test]
fn choices_wrap_at_the_width_left_after_the_key_column() {
    // A four-wide key column and two columns of gutter put the
    // description eight columns in: an inner width of 18 leaves ten.
    let made = choices(&[("abcd", "one two three four")], 0, 18);
    assert_eq!(made.len(), 2);
    let text: String = made[1]
        .spans
        .iter()
        .map(|span| span.content.to_string())
        .collect();
    assert_eq!(text, format!("{}three four", " ".repeat(8)));
}

#[test]
fn across_and_under_centre_the_slab_across_the_width() {
    let framed = super::Overlay {
        title: None,
        close: None,
        body: vec![Row {
            spans: vec![Span::raw("x".repeat(36))],
            right: Vec::new(),
            targets: Vec::new(),
            barred: false,
        }],
        footer: None,
        prefer: 71,
    };
    // Content 36 gives width 40: a margin of 40 splits to 20 a side.
    let area = Rect::new(0, 0, 80, 24);
    let (_, across, _) = drawn(&framed, area, Place::Across { bottom: 20 });
    assert_eq!(across.x, 20);
    let (_, under, _) = drawn(&framed, area, Place::Under { top: 5 });
    assert_eq!(under.x, 20);
}

#[test]
fn no_color_draws_no_box_without_text_rows() {
    // With no title, body or footer, a two-row area keeps its two edge
    // slots and no text row between them: no box draws, so both rows
    // stay blank (`docs/tui.md`, "Look").
    crate::surface::init(&|name: &str| (name == "NO_COLOR").then(|| "1".to_owned()));
    let bare = super::Overlay {
        title: None,
        close: None,
        body: Vec::new(),
        footer: None,
        prefer: 71,
    };
    let (buf, _, _) = drawn(&bare, Rect::new(0, 0, 40, 2), Place::Dock);
    let shown = rows(&buf);
    assert!(
        shown.iter().all(|row| row.chars().all(|ch| ch == ' ')),
        "{shown:?}"
    );
}

#[test]
fn a_lone_bottom_edge_draws_no_tint() {
    // With no title, body or footer, a two-row area keeps its two edge
    // slots and no text row between them: nothing is tinted.
    let bare = super::Overlay {
        title: None,
        close: None,
        body: Vec::new(),
        footer: None,
        prefer: 71,
    };
    let (buf, _, _) = drawn(&bare, Rect::new(0, 0, 40, 2), Place::Dock);
    let shown = rows(&buf);
    assert!(
        shown.iter().all(|row| row.chars().all(|ch| ch == ' ')),
        "{shown:?}"
    );
}

/// An overlay with a barred choice row, drawn and painted without colour.
fn no_color_drawn(area: Rect) -> (Buffer, Rect) {
    crate::surface::init(&|name: &str| (name == "NO_COLOR").then(|| "1".to_owned()));
    let mut overlay = overlay();
    overlay.body.push(Row {
        spans: vec![Span::raw("choice")],
        right: Vec::new(),
        targets: Vec::new(),
        barred: true,
    });
    let mut buf = Buffer::empty(area);
    let slab = draw(&mut buf, area, &overlay, Place::Centre, &mut Vec::new());
    let (look, notice) = crate::look::Look::new(crate::look::ThemeSetting::Dark, &|name: &str| {
        (name == "NO_COLOR").then(|| "1".to_owned())
    });
    assert_eq!(notice, None);
    look.paint(&mut buf);
    (buf, slab)
}

#[test]
fn no_color_boxes_the_overlay_and_keeps_its_cells() {
    let area = Rect::new(0, 0, 80, 24);
    let (buf, slab) = no_color_drawn(area);
    let shown = rows(&buf);
    // The slab keeps its centred rect: the box takes the kept edge rows
    // and side columns, never extra rows.
    assert_eq!(slab, Rect::new(20, 6, 40, 11));
    // ┌─┐ above and └─┘ below, dim, on the default colours.
    for x in 20u16..60 {
        let top = &buf[(x, 6)];
        assert_eq!(
            top.symbol(),
            if x == 20 {
                "┌"
            } else if x == 59 {
                "┐"
            } else {
                "─"
            },
            "col {x}"
        );
        assert_eq!((top.fg, top.bg), (Color::Reset, Color::Reset), "col {x}");
        assert_eq!(top.modifier, Modifier::DIM, "col {x}");
        let bottom = &buf[(x, 16)];
        assert_eq!(
            bottom.symbol(),
            if x == 20 {
                "└"
            } else if x == 59 {
                "┘"
            } else {
                "─"
            },
            "col {x}"
        );
        assert_eq!(bottom.modifier, Modifier::DIM, "col {x}");
    }
    // │ on the slab's columns over the text rows, dim. A barred row's
    // bar reaches the sides: its border cells take the side after the
    // interior paints, keeping bold on the text inside.
    for y in 7u16..16 {
        for x in [20u16, 59u16] {
            let cell = &buf[(x, y)];
            assert_eq!(cell.symbol(), "│", "({x}, {y}): {:?}", shown[y as usize]);
            assert_eq!(
                (cell.fg, cell.bg),
                (Color::Reset, Color::Reset),
                "({x}, {y})"
            );
            assert!(
                cell.modifier.contains(Modifier::DIM),
                "({x}, {y}): {:?}",
                cell.modifier
            );
        }
    }
    // The title, the body, the padding and the barred row keep their
    // cells: text readable, the barred row bold.
    let flat: String = shown.join("\n");
    for word in ["Title", "first", "second", "choice", "foot"] {
        assert!(flat.contains(word), "{word}: {flat:?}");
    }
    let barred = shown
        .iter()
        .position(|row| row.contains("choice"))
        .expect("the barred row");
    let cell = &buf[(22, u16::try_from(barred).expect("a row"))];
    assert!(cell.modifier.contains(Modifier::BOLD), "{cell:?}");
    assert_eq!((cell.fg, cell.bg), (Color::Reset, Color::Reset));
    // The padding blanks keep no tint: blanks between the sides, on
    // the default colours.
    for y in [7u16, 15u16] {
        assert_eq!(shown[y as usize].chars().nth(20).unwrap(), '│');
        assert_eq!(shown[y as usize].chars().nth(59).unwrap(), '│');
        for x in 21u16..59 {
            assert_eq!(buf[(x, y)].symbol(), " ", "({x}, {y})");
            assert_eq!(
                (buf[(x, y)].fg, buf[(x, y)].bg),
                (Color::Reset, Color::Reset)
            );
        }
    }
}

/// A body row with the focused choice's gutter.
fn guttered(left: &[&str], right: &[&str]) -> Row {
    Row {
        spans: left
            .iter()
            .map(|text| Span::raw((*text).to_owned()))
            .collect(),
        right: right
            .iter()
            .map(|text| Span::raw((*text).to_owned()))
            .collect(),
        targets: Vec::new(),
        barred: false,
    }
}

/// The choice's gutter never copies: the focus mark and the indent it
/// replaces stay out of the selection's text (`docs/tui.md`,
/// "Selection and copy").
#[test]
fn body_text_drops_the_choice_gutter() {
    assert_eq!(
        super::body_text(&guttered(&["› ", "choice"], &[]), 20),
        "choice"
    );
    assert_eq!(
        super::body_text(&guttered(&["  ", "choice"], &[]), 20),
        "choice"
    );
}

/// The gutter's padding goes with it: a continuation row's padding
/// stays, but the padding after a gutter never copies (`docs/tui.md`,
/// "Selection and copy").
#[test]
fn body_text_drops_the_gutter_padding() {
    assert_eq!(
        super::body_text(&guttered(&["› ", "  ", "choice"], &[]), 20),
        "choice"
    );
}

/// Text after a gutter with no padding keeps every word: only the
/// gutter and its padding go, never the row's own cells
/// (`docs/tui.md`, "Selection and copy").
#[test]
fn body_text_keeps_text_after_the_gutter() {
    assert_eq!(
        super::body_text(&guttered(&["  ", "choice"], &[]), 20),
        "choice"
    );
    assert_eq!(
        super::body_text(&guttered(&["› ", "two words"], &[]), 20),
        "two words"
    );
}

/// The right end follows after the drawn gap, keeping priority when
/// the row is cut: a copy reads what the row shows (`docs/tui.md`,
/// "Selection and copy").
#[test]
fn body_text_keeps_the_right_end() {
    assert_eq!(
        super::body_text(&guttered(&["name"], &["$1"]), 10),
        "name    $1"
    );
    assert_eq!(super::body_text(&guttered(&["name"], &[]), 10), "name");
    assert_eq!(
        super::body_text(&guttered(&["left"], &["end"]), 8),
        "left end"
    );
    assert_eq!(
        super::body_text(&guttered(&["left"], &["end"]), 7),
        "lef end"
    );
}

#[test]
fn overlay_rows_keep_one_column_between_both_ends_when_cut() {
    let framed = super::Overlay {
        title: None,
        close: None,
        body: vec![guttered(&["left"], &["end"])],
        footer: None,
        prefer: 96,
    };
    for (width, expected) in [(12, "left end"), (11, "lef end")] {
        let area = Rect::new(0, 0, width, 8);
        let (buf, slab, _) = drawn(&framed, area, Place::Dock);
        assert_eq!(overlay_body_text(&buf, slab, slab.y + 2), expected);
    }
    let right_only = super::Overlay {
        body: vec![guttered(&[], &["end"])],
        ..framed
    };
    let area = Rect::new(0, 0, 12, 8);
    let (buf, slab, _) = drawn(&right_only, area, Place::Dock);
    assert_eq!(overlay_body_text(&buf, slab, slab.y + 2), "     end");
}

/// A titled overlay with numbered rows and a short footer.
fn numbered_overlay(count: usize, footer: &str) -> super::Overlay {
    super::Overlay {
        title: Some(("Title".to_owned(), None)),
        close: None,
        body: (0..count)
            .map(|at| Row {
                spans: vec![Span::raw(format!("row {at}"))],
                right: Vec::new(),
                targets: Vec::new(),
                barred: false,
            })
            .collect(),
        footer: Some(hint(footer)),
        prefer: 71,
    }
}

fn overlay_body_text(buf: &Buffer, slab: Rect, y: u16) -> String {
    (slab.x + 2..slab.right() - 2)
        .map(|x| buf[(x, y)].symbol().to_owned())
        .collect::<String>()
        .trim_end()
        .to_owned()
}

#[test]
fn exact_fit_ignores_the_offset_and_the_first_overflow_adds_scroll_keys() {
    let framed = numbered_overlay(3, "Esc close");
    let exact = Rect::new(0, 0, 80, 11);
    let (buf, slab, _) = drawn_from(&framed, exact, usize::MAX);
    let (_, placed) = super::body_rows_from(&framed, exact, Place::Centre, usize::MAX);
    assert_eq!(
        placed.iter().map(|(_, at)| *at).collect::<Vec<_>>(),
        [0, 1, 2]
    );
    assert!(!rows(&buf).join("\n").contains("PgUp/PgDn"));
    assert!(
        placed
            .iter()
            .all(|(y, _)| buf[(slab.right() - 1, *y)].symbol() == " ")
    );

    let first_overflow = Rect::new(0, 0, 80, 10);
    let (buf, slab, _) = drawn_from(&framed, first_overflow, 0);
    let (_, placed) = super::body_rows_from(&framed, first_overflow, Place::Centre, 0);
    assert_eq!(placed.len(), 1);
    assert_eq!(placed.iter().map(|(_, at)| *at).collect::<Vec<_>>(), [0]);
    let (last_y, _) = placed[0];
    assert_eq!(buf[(slab.right() - 1, last_y)].symbol(), "↓");
    let footer_text = rows(&buf).join("\n");
    assert!(footer_text.contains("PgUp/PgDn page"));
    assert!(footer_text.contains("↑↓ scroll"));
}

#[test]
fn footer_choices_suppress_arrow_scroll_labels() {
    let mut framed = numbered_overlay(7, "Enter run");
    if let Some(footer) = framed.footer.as_mut() {
        footer.targets.push((0, u16::MAX, TargetId::Badge));
    }
    let (buf, _, _) = drawn_from(&framed, Rect::new(0, 0, 80, 11), 0);
    let text = rows(&buf).join("\n");
    assert!(text.contains("PgUp/PgDn page"), "{text}");
    assert!(text.contains("wheel scroll"), "{text}");
    assert!(!text.contains("↑↓ scroll"), "{text}");
}

#[test]
fn scrolling_clips_both_ends_and_keeps_the_title_and_footer_fixed() {
    let framed = numbered_overlay(7, "Esc close");
    let area = Rect::new(0, 0, 80, 11);

    let (top_buf, top_slab, _) = drawn_from(&framed, area, 0);
    let (_, top_rows) = super::body_rows_from(&framed, area, Place::Centre, 0);
    assert_eq!(
        top_rows.iter().map(|(_, at)| *at).collect::<Vec<_>>(),
        [0, 1]
    );
    assert_eq!(top_buf[(top_slab.right() - 1, top_rows[0].0)].symbol(), " ");
    assert_eq!(top_buf[(top_slab.right() - 1, top_rows[1].0)].symbol(), "↓");

    let (middle_buf, middle_slab, _) = drawn_from(&framed, area, 2);
    let (_, middle_rows) = super::body_rows_from(&framed, area, Place::Centre, 2);
    assert_eq!(
        middle_rows.iter().map(|(_, at)| *at).collect::<Vec<_>>(),
        [2, 3]
    );
    assert_eq!(
        middle_buf[(middle_slab.right() - 1, middle_rows[0].0)].symbol(),
        "↑"
    );
    assert_eq!(
        middle_buf[(middle_slab.right() - 1, middle_rows[1].0)].symbol(),
        "↓"
    );

    let (bottom_buf, bottom_slab, _) = drawn_from(&framed, area, usize::MAX);
    let (_, bottom_rows) = super::body_rows_from(&framed, area, Place::Centre, usize::MAX);
    assert_eq!(
        bottom_rows.iter().map(|(_, at)| *at).collect::<Vec<_>>(),
        [5, 6]
    );
    assert_eq!(
        bottom_buf[(bottom_slab.right() - 1, bottom_rows[0].0)].symbol(),
        "↑"
    );
    assert_eq!(
        bottom_buf[(bottom_slab.right() - 1, bottom_rows[1].0)].symbol(),
        " "
    );

    assert_eq!(top_slab, bottom_slab);
    for (buf, slab) in [(&top_buf, top_slab), (&bottom_buf, bottom_slab)] {
        assert_eq!(slab.height, 11);
        assert!(overlay_body_text(buf, slab, slab.y + 2).contains("Title"));
        assert!(overlay_body_text(buf, slab, slab.bottom() - 4).contains("PgUp/PgDn page"));
        assert!(overlay_body_text(buf, slab, slab.bottom() - 3).contains("wheel scroll"));
    }
}

#[test]
fn the_scroll_legend_gives_way_before_it_hides_the_last_body_row() {
    let framed = numbered_overlay(4, "Esc close");
    let area = Rect::new(0, 0, 80, 9);
    let (buf, slab, _) = drawn_from(&framed, area, 0);
    let (_, placed) = super::body_rows_from(&framed, area, Place::Centre, 0);

    assert_eq!(placed.iter().map(|(_, at)| *at).collect::<Vec<_>>(), [0]);
    assert_eq!(buf[(slab.right() - 1, placed[0].0)].symbol(), "↓");
    let shown = rows(&buf).join("\n");
    assert!(shown.contains("Esc close"), "{shown}");
    assert!(!shown.contains("PgUp/PgDn page"), "{shown}");
}

#[test]
fn a_fixed_body_row_stays_above_the_scrolling_window() {
    let framed = numbered_overlay(7, "Esc close");
    let area = Rect::new(0, 0, 80, 11);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    let slab =
        super::draw_from_fixed_body(&mut buf, area, &framed, Place::Centre, 3, 1, &mut targets);
    let (_, placed) = super::body_rows_from_fixed_body(&framed, area, Place::Centre, 3, 1);

    assert_eq!(placed.iter().map(|(_, at)| *at).collect::<Vec<_>>(), [0, 4]);
    assert_eq!(buf[(slab.right() - 1, placed[0].0)].symbol(), " ");
    assert_eq!(buf[(slab.right() - 2, placed[1].0)].symbol(), "↑");
    assert_eq!(buf[(slab.right() - 1, placed[1].0)].symbol(), "↓");
    assert!(rows(&buf).join("\n").contains("PgUp/PgDn page"));
}

#[test]
fn a_scrolled_fixed_only_window_marks_both_clipped_ends() {
    let area = Rect::new(0, 0, 80, 3);
    let fully_fixed = super::Overlay {
        title: None,
        close: None,
        body: vec![Row {
            spans: vec![Span::raw("fixed row")],
            right: Vec::new(),
            targets: Vec::new(),
            barred: false,
        }],
        footer: None,
        prefer: 71,
    };
    let mut fixed_buf = Buffer::empty(area);
    let fixed_slab = super::draw_from_fixed_body(
        &mut fixed_buf,
        area,
        &fully_fixed,
        Place::Centre,
        0,
        1,
        &mut Vec::new(),
    );
    let (_, fixed_rows) = super::body_rows_from_fixed_body(&fully_fixed, area, Place::Centre, 0, 1);
    assert_eq!(fixed_rows.len(), 1);
    assert_eq!(
        fixed_buf[(fixed_slab.right() - 1, fixed_rows[0].0)].symbol(),
        " "
    );

    let framed = super::Overlay {
        title: Some(("Title".to_owned(), None)),
        close: None,
        body: (0..4)
            .map(|at| Row {
                spans: vec![Span::raw(format!("row {at}"))],
                right: Vec::new(),
                targets: Vec::new(),
                barred: false,
            })
            .collect(),
        footer: None,
        prefer: 71,
    };
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    let slab =
        super::draw_from_fixed_body(&mut buf, area, &framed, Place::Centre, 1, 1, &mut targets);
    let (_, placed) = super::body_rows_from_fixed_body(&framed, area, Place::Centre, 1, 1);

    assert_eq!(placed.len(), 1, "the title makes keep zero");
    assert_eq!(placed[0].1, 0);
    assert!(placed[0].0 < area.bottom());
    assert_eq!(buf[(slab.right() - 2, placed[0].0)].symbol(), "↑");
    assert_eq!(buf[(slab.right() - 1, placed[0].0)].symbol(), "↓");

    // The fallback needs an unfinished body; equality must not add a marker.
    let mut no_overflow = super::Layout {
        slab: area,
        placed: vec![(super::Slot::FixedBody(0), 1)],
        footer_rows: Vec::new(),
        markers: Vec::new(),
    };
    super::mark_overflow(&mut no_overflow, &fully_fixed, 1, 0);
    assert!(no_overflow.markers.is_empty());

    // With a scrollable body, a window containing only its fixed row marks below.
    let mut clipped_below = super::Layout {
        slab: area,
        placed: vec![(super::Slot::FixedBody(0), 1)],
        footer_rows: Vec::new(),
        markers: Vec::new(),
    };
    super::mark_overflow(&mut clipped_below, &framed, 1, 0);
    assert_eq!(
        clipped_below
            .markers
            .iter()
            .map(|marker| (marker.symbol, marker.y, marker.right_offset))
            .collect::<Vec<_>>(),
        [('↓', 1, 1)]
    );
}

#[test]
fn an_overflow_frame_without_visible_body_rows_keeps_its_tiny_layout() {
    let framed = numbered_overlay(4, "Esc close");
    let area = Rect::new(0, 0, 80, 8);
    let (buf, _, _) = drawn_from(&framed, area, 0);

    assert!(
        !rows(&buf).join("\n").contains("Esc close"),
        "the scroll footer gives way when no body row fits"
    );
}

#[test]
fn a_missing_footer_gets_no_separator_before_scroll_labels() {
    let scrolling = hint("PgUp/PgDn page");
    let appended = super::append_footer(None, &scrolling);
    let text: String = appended
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();

    assert_eq!(text, "PgUp/PgDn page");
}

#[test]
fn overflow_markers_are_not_written_outside_the_buffer() {
    let framed = numbered_overlay(7, "Esc close");
    let area = Rect::new(0, 0, 80, 11);
    let mut buf = Buffer::empty(Rect::new(0, 0, 40, 11));

    let slab = super::draw_from(&mut buf, area, &framed, Place::Centre, 2, &mut Vec::new());

    assert!(!slab.is_empty());
}

#[test]
fn wrapped_scroll_legend_reduces_the_window_and_keeps_the_last_row_reachable() {
    let framed = numbered_overlay(7, "Esc close");
    let area = Rect::new(0, 0, 40, 11);
    let (buf, slab, _) = drawn_from(&framed, area, usize::MAX);
    let (_, placed) = super::body_rows_from(&framed, area, Place::Centre, usize::MAX);

    assert_eq!(slab, Rect::new(0, 0, 40, 11));
    assert_eq!(placed.iter().map(|(_, at)| *at).collect::<Vec<_>>(), [5, 6]);
    assert_eq!(overlay_body_text(&buf, slab, placed[0].0), "row 5");
    assert_eq!(overlay_body_text(&buf, slab, placed[1].0), "row 6");
    assert_eq!(buf[(slab.right() - 1, placed[0].0)].symbol(), "↑");
    assert_eq!(buf[(slab.right() - 1, placed[1].0)].symbol(), " ");
    assert!(overlay_body_text(&buf, slab, slab.y + 2).contains("Title"));
    assert!(overlay_body_text(&buf, slab, slab.bottom() - 4).contains("PgUp/PgDn page"));
    assert!(overlay_body_text(&buf, slab, slab.bottom() - 3).contains("wheel scroll"));
}

#[test]
fn a_scroll_legend_wraps_without_widening_the_overlay() {
    let framed = numbered_overlay(7, "Esc close");
    let (buf, slab, _) = drawn_from(&framed, Rect::new(0, 0, 80, 11), usize::MAX);

    assert_eq!(slab.width, 40);
    let shown = rows(&buf).join("\n");
    assert!(shown.contains("PgUp/PgDn page"), "{shown}");
    assert!(shown.contains("wheel scroll"), "{shown}");
}

#[test]
fn scroll_markers_leave_choice_gutters_and_targets_untouched() {
    let mut framed = numbered_overlay(7, "Esc close");
    framed.body = (0..7)
        .map(|at| Row {
            spans: vec![Span::raw("› "), Span::raw(format!("choice {at}"))],
            right: Vec::new(),
            targets: (at == 1)
                .then_some((0, 2, TargetId::Badge))
                .into_iter()
                .collect(),
            barred: at == 1,
        })
        .collect();
    let area = Rect::new(0, 0, 80, 11);
    let (buf, slab, targets) = drawn_from_with_targets(&framed, area, 1);
    let (_, placed) = super::body_rows_from(&framed, area, Place::Centre, 1);
    let first_y = placed[0].0;

    assert_eq!(placed[0].1, 1);
    assert_eq!(buf[(slab.x + 2, first_y)].symbol(), "›");
    assert_eq!(buf[(slab.right() - 1, first_y)].symbol(), "↑");
    assert!(targets.iter().any(|target| {
        target.id == TargetId::Badge && target.rect == Rect::new(slab.x + 2, first_y, 2, 1)
    }));
    assert!(!rows(&buf).join("\n").contains("↑↓ scroll"));
}

#[test]
fn both_clipping_markers_fit_when_only_one_body_row_is_visible() {
    let framed = super::Overlay {
        title: None,
        close: None,
        body: (0..5)
            .map(|at| Row {
                spans: vec![Span::raw(format!("row {at}"))],
                right: Vec::new(),
                targets: Vec::new(),
                barred: false,
            })
            .collect(),
        footer: None,
        prefer: 71,
    };
    let area = Rect::new(0, 0, 80, 1);
    let (buf, slab, _) = drawn_from(&framed, area, 2);
    let (_, placed) = super::body_rows_from(&framed, area, Place::Centre, 2);

    assert_eq!(placed, [(0, 2)]);
    assert_eq!(buf[(slab.right() - 2, 0)].symbol(), "↑");
    assert_eq!(buf[(slab.right() - 1, 0)].symbol(), "↓");
}

#[test]
fn a_resize_clamps_the_old_offset_to_the_new_last_window() {
    let framed = numbered_overlay(9, "Esc close");
    let short = Rect::new(0, 0, 80, 10);
    let (_, short_rows) = super::body_rows_from(&framed, short, Place::Centre, usize::MAX);
    assert_eq!(short_rows.last().map(|(_, at)| *at), Some(8));

    let taller = Rect::new(0, 0, 80, 13);
    let (_, taller_rows) = super::body_rows_from(&framed, taller, Place::Centre, usize::MAX);
    assert_eq!(taller_rows.last().map(|(_, at)| *at), Some(8));
    assert!(taller_rows.len() > short_rows.len());
}

#[test]
fn offset_paths_preserve_the_width_footer_and_body_mapping() {
    let framed = numbered_overlay(7, "Esc close");
    let width_footer = hint(&"w".repeat(80));
    let area = Rect::new(0, 0, 140, 11);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    let slab = super::draw_with_width_footer_from(
        &mut buf,
        area,
        &framed,
        Place::Centre,
        Some(&width_footer),
        5,
        &mut targets,
    );
    let (mapped_slab, mapped) = super::body_rows_with_width_footer_from(
        &framed,
        area,
        Place::Centre,
        Some(&width_footer),
        5,
    );

    assert_eq!(mapped_slab, slab);
    assert!(slab.width > super::footer::width(&width_footer, area.width));
    assert!(slab.width <= area.width);
    assert_eq!(
        mapped.iter().map(|(_, at)| *at).collect::<Vec<_>>(),
        [4, 5, 6]
    );
    assert_eq!(overlay_body_text(&buf, slab, mapped[0].0), "row 4");

    let mut legacy_buf = Buffer::empty(area);
    let mut legacy_targets = Vec::new();
    let legacy_slab = super::draw_with_width_footer(
        &mut legacy_buf,
        area,
        &framed,
        Place::Centre,
        Some(&width_footer),
        &mut legacy_targets,
    );
    let (legacy_mapped_slab, legacy_mapped) =
        super::body_rows_with_width_footer(&framed, area, Place::Centre, Some(&width_footer));
    assert_eq!(legacy_mapped_slab, legacy_slab);
    assert!(legacy_slab.width > super::footer::width(&width_footer, area.width));
    assert_eq!(legacy_mapped.first().map(|(_, at)| *at), Some(0));
    assert_eq!(
        overlay_body_text(&legacy_buf, legacy_slab, legacy_mapped[0].0),
        "row 0"
    );
}

fn drawn_from(overlay: &super::Overlay, area: Rect, top: usize) -> (Buffer, Rect, Vec<Target>) {
    drawn_from_with_targets(overlay, area, top)
}

fn drawn_from_with_targets(
    overlay: &super::Overlay,
    area: Rect,
    top: usize,
) -> (Buffer, Rect, Vec<Target>) {
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    let slab = super::draw_from(&mut buf, area, overlay, Place::Centre, top, &mut targets);
    (buf, slab, targets)
}

#[test]
fn only_a_trailing_esc_action_in_a_legend_is_clickable() {
    use crate::swapped::Spot;

    let footer = legend(&[("↑↓", "move"), ("Enter", "save"), ("Esc", "back")]);
    let text = footer
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    let start = crate::format::width(&text[..text.find("Esc back").expect("Esc entry")]);
    assert_eq!(
        footer.targets,
        [(
            u16::try_from(start).expect("footer start fits"),
            u16::try_from(start + crate::format::width("Esc back")).expect("footer end fits"),
            TargetId::View(Spot::Esc),
        )]
    );
    assert!(
        legend(&[("Esc", "back"), ("Enter", "save")])
            .targets
            .is_empty()
    );
    assert!(
        legend(&[("↑↓", "move"), ("Enter", "save")])
            .targets
            .is_empty()
    );

    let compact = legend(&[("↑↓/PgUp/PgDn", "move/page"), ("Enter/Space, Esc", "close")]);
    let compact_text = compact
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    let compact_start =
        crate::format::width(&compact_text[..compact_text.find("Esc close").expect("Esc entry")]);
    assert_eq!(
        compact.targets,
        [(
            u16::try_from(compact_start).expect("compact footer start fits"),
            u16::try_from(compact_start + crate::format::width("Esc close"))
                .expect("compact footer end fits"),
            TargetId::View(Spot::Esc),
        )]
    );
    assert!(
        legend(&[("Enter/Space, Esc", "close"), ("Enter", "save"),])
            .targets
            .is_empty()
    );
}

#[test]
fn a_wrapped_esc_target_covers_only_its_drawn_label_cells() {
    use crate::swapped::Spot;

    let footer = legend(&[("Enter", "confirm"), ("Esc", "back")]);
    let framed = super::Overlay {
        title: Some(("Confirm".to_owned(), Some(Span::raw("✕")))),
        close: None,
        body: vec![Row {
            spans: vec![Span::raw("Delete item?")],
            right: Vec::new(),
            targets: Vec::new(),
            barred: false,
        }],
        footer: Some(footer),
        prefer: 71,
    };

    for (width, expected) in [(11, false), (12, true), (13, true)] {
        let area = Rect::new(0, 0, width, 18);
        let (buf, _, targets) = drawn(&framed, area, Place::Centre);
        let esc: Vec<_> = targets
            .iter()
            .filter(|target| target.id == TargetId::View(Spot::Esc))
            .collect();
        assert_eq!(esc.len() == 1, expected, "area width {width}");
        if let Some(target) = esc.first() {
            assert_eq!(target.rect.width, 8);
            assert_eq!(
                (target.rect.x..target.rect.right())
                    .map(|x| buf[(x, target.rect.y)].symbol())
                    .collect::<String>(),
                "Esc back"
            );
        }
        assert_eq!(targets.len(), esc.len(), "other legend entries stay hints");
    }
}

#[test]
fn a_compact_list_footer_only_targets_its_drawn_esc_label() {
    use crate::swapped::Spot;

    let footer = legend(&[("↑↓", "move/PgUp/PgDn page"), ("Enter/Space, Esc", "close")]);
    let framed = super::Overlay {
        title: Some(("Log in".to_owned(), Some(Span::raw("✕")))),
        close: None,
        body: vec![Row {
            spans: vec![Span::raw("Provider")],
            right: Vec::new(),
            targets: Vec::new(),
            barred: false,
        }],
        footer: Some(footer),
        prefer: 71,
    };

    for (width, expected) in [(25, false), (26, true), (27, true)] {
        let area = Rect::new(0, 0, width, 18);
        let (buf, _, targets) = drawn(&framed, area, Place::Centre);
        let esc: Vec<_> = targets
            .iter()
            .filter(|target| target.id == TargetId::View(Spot::Esc))
            .collect();
        assert_eq!(esc.len() == 1, expected, "area width {width}");
        if let Some(target) = esc.first() {
            assert_eq!(target.rect.width, 9);
            assert_eq!(
                (target.rect.x..target.rect.right())
                    .map(|x| buf[(x, target.rect.y)].symbol())
                    .collect::<String>(),
                "Esc close"
            );
        }
        assert_eq!(targets.len(), esc.len(), "other list keys stay hints");
    }
}

#[test]
fn overflow_legend_does_not_repeat_a_footer_page_hint() {
    let overflow = |footer| {
        super::scroll_legend(&super::Overlay {
            title: None,
            close: None,
            body: Vec::new(),
            footer: Some(footer),
            prefer: 71,
        })
    };
    let text = |row: Row| {
        row.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>()
    };

    let page_already_named = text(overflow(legend(&[("PgUp/PgDn", "page"), ("Esc", "close")])));
    assert!(!page_already_named.contains("PgUp/PgDn page"));
    assert!(page_already_named.contains("wheel scroll"));

    let page_not_named = text(overflow(legend(&[("Esc", "close")])));
    assert!(page_not_named.contains("PgUp/PgDn page"));
    assert!(page_not_named.contains("wheel scroll"));
}
