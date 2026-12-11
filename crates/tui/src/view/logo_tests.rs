//! Tests for the pixel logo's bitmaps and the half-block rule.

use super::{B, E, F, I, LETTERS, R, WAVE, cell, pixels};

#[test]
fn the_bitmaps_are_eight_pixels_tall_and_mark_counters_only_inside_b_and_e() {
    for bitmap in [&WAVE, &F, &I, &B, &E, &R] {
        assert_eq!(bitmap.len(), 8, "eight pixel rows tall");
        let width = bitmap[0].len();
        for row in bitmap {
            assert_eq!(row.len(), width, "every row as wide as the first");
            for mark in row.chars() {
                assert!(matches!(mark, '#' | '.' | ' '), "ink, a counter or empty");
            }
        }
    }
    // Counters appear only inside `b` and `e`.
    for bitmap in [&WAVE, &F, &I, &R] {
        for row in bitmap {
            assert!(!row.contains('.'), "no counter outside b and e");
        }
    }
    for bitmap in [&B, &E] {
        assert!(
            bitmap.iter().any(|row| row.contains('.')),
            "b and e shade a counter"
        );
    }
    // The strip is the wave then the five letters: 32 pixel columns of
    // eight rows each.
    let strip = pixels();
    assert_eq!(LETTERS.len(), 5);
    assert_eq!(strip.len(), 32);
    for column in &strip {
        assert_eq!(column.len(), 8);
    }
}

#[test]
fn two_pixels_make_one_cell_by_the_half_block_rule() {
    assert_eq!(cell(' ', ' ', true), ' ');
    assert_eq!(cell('#', '#', true), '█');
    assert_eq!(cell('#', ' ', true), '▀');
    assert_eq!(cell(' ', '#', true), '▄');
    assert_eq!(cell('#', '.', true), '▀');
    assert_eq!(cell('#', '#', false), '▀');
}

#[test]
fn width_cells_counts_only_the_32_pixel_columns() {
    assert_eq!(super::width_cells(), 32);
}

#[test]
fn the_fourth_row_ends_with_the_pixel_letters() {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    let mut buf = Buffer::empty(Rect::new(0, 0, 40, 4));
    super::draw(&mut buf, 0, 0);
    let beyond: String = (32..40).map(|x| buf[(x, 3)].symbol()).collect();
    assert_eq!(beyond, "        ");
}

#[test]
fn full_blocks_carry_no_background_and_two_tone_halves_carry_both() {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Color;

    let wide = u16::try_from(super::width_cells()).unwrap_or(u16::MAX);
    let area = Rect::new(0, 0, wide.saturating_add(2), 4);
    let mut buf = Buffer::empty(area);
    super::draw(&mut buf, 0, 0);
    let mut full = 0;
    let mut half = 0;
    for y in 0..4 {
        for x in 0..wide {
            let cell = &buf[(x, y)];
            if cell.symbol() == "█" {
                // One colour on both halves: the foreground alone.
                assert_eq!(cell.bg, Color::Reset, "a full block at ({x}, {y})");
                full += 1;
            }
            if matches!(cell.symbol(), "▀" | "▄") && cell.bg != Color::Reset {
                // Two colours occupy opposite half-blocks. A muted lower
                // pixel uses the inverse glyph so the dim role stays a
                // foreground and the cell background remains explicit.
                assert_ne!(cell.fg, Color::Reset, "a half block at ({x}, {y})");
                half += 1;
            }
        }
    }
    assert!(full > 0, "the letters draw full blocks");
    assert!(half > 0, "the counters shade two-tone halves");
}

#[test]
fn muted_counter_pixels_keep_an_explicit_cell_background() {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Color;

    use crate::theme::Role;

    let mut buffer = Buffer::empty(Rect::new(0, 0, 32, 4));
    super::draw(&mut buffer, 0, 0);
    let mut counters = 0;
    for y in 0..4 {
        for x in 0..32 {
            let cell = &buffer[(x, y)];
            if cell.symbol() == "▄" && cell.fg == Role::Muted.color() {
                assert_ne!(cell.bg, Color::Reset, "counter cell ({x}, {y})");
                counters += 1;
            }
        }
    }
    assert!(counters > 0, "the b/e counters occupy lower half-blocks");
}

#[test]
fn the_logo_draws_in_the_themes_accents() {
    use super::Pixel;
    use crate::theme::Role;

    assert_eq!(Pixel::Empty.colour(), None);
    assert_eq!(Pixel::Wave.colour(), Some(Role::Accent));
    assert_eq!(Pixel::Counter(1).colour(), Some(Role::Muted));
    let gradient: Vec<Option<Role>> = (0..5).map(|at| Pixel::Ink(at).colour()).collect();
    assert_eq!(
        gradient,
        [
            Role::Heading,
            Role::Accent,
            Role::String,
            Role::Type,
            Role::Keyword
        ]
        .map(Some)
    );
    assert_eq!(Pixel::Ink(5).colour(), None);
}
