//! Tests for shared overlay footer fitting.

use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use super::{height, rows, width};
use crate::view::overlay::{Row, hint, legend};

fn text(row: &Row) -> String {
    row.spans.iter().map(|span| span.content.as_ref()).collect()
}

#[test]
fn separators_split_across_spans_without_losing_cell_styles() {
    let key = Style::new().add_modifier(Modifier::BOLD);
    let label = Style::new().add_modifier(Modifier::DIM);
    let footer = Row {
        spans: vec![
            Span::styled("a ".to_owned(), key),
            Span::styled("· b".to_owned(), label),
        ],
        right: Vec::new(),
        targets: Vec::new(),
        barred: false,
    };
    let fitted = rows(&footer, 1);
    assert_eq!(fitted.iter().map(text).collect::<Vec<_>>(), ["a", "b"]);
    assert_eq!(fitted[0].spans[0].style, key);
    assert_eq!(fitted[1].spans[0].style, label);
}

#[test]
fn empty_entries_from_leading_trailing_and_repeated_separators_make_no_rows() {
    let footer = hint(" · a · · b · ");
    assert_eq!(
        rows(&footer, 2).iter().map(text).collect::<Vec<_>>(),
        ["a", "b"]
    );
}

#[test]
fn a_fitting_footer_keeps_its_spans_and_styles_unchanged() {
    let footer = legend(&[("↑↓", "move"), ("Esc", "close")]);
    let fitted = rows(&footer, 80);
    assert_eq!(fitted.len(), 1);
    assert_eq!(fitted[0].spans, footer.spans);
    assert_eq!(fitted[0].right, footer.right);
    assert_eq!(fitted[0].targets, footer.targets);
    assert_eq!(fitted[0].barred, footer.barred);
}

#[test]
fn the_separator_stays_at_the_boundary_and_drops_at_a_break() {
    let footer = hint("a · b");
    assert_eq!(
        rows(&footer, 5).iter().map(text).collect::<Vec<_>>(),
        ["a · b"]
    );
    assert_eq!(
        rows(&footer, 4).iter().map(text).collect::<Vec<_>>(),
        ["a", "b"]
    );
}

#[test]
fn a_separator_inside_one_span_splits_and_keeps_legend_styles() {
    let footer = legend(&[("A", "first"), ("B", "second")]);
    let fitted = rows(&footer, 7);
    assert_eq!(
        fitted.iter().map(text).collect::<Vec<_>>(),
        ["A first", "B second"]
    );
    let key = fitted[0]
        .spans
        .iter()
        .find(|span| span.content == "A")
        .expect("the first key");
    let label = fitted[0]
        .spans
        .iter()
        .find(|span| span.content == "first")
        .expect("the first label");
    assert!(key.style.add_modifier.contains(Modifier::BOLD));
    assert!(label.style.add_modifier.contains(Modifier::DIM));
}

#[test]
fn a_kept_separator_keeps_its_dim_style_when_a_later_entry_wraps() {
    let footer = legend(&[("A", "a"), ("B", "b"), ("C", "c")]);
    let fitted = rows(&footer, 9);
    assert_eq!(
        fitted.iter().map(text).collect::<Vec<_>>(),
        ["A a · B b", "C c"]
    );
    let separator = fitted[0]
        .spans
        .iter()
        .find(|span| span.content == " · ")
        .expect("the separator within the first row");
    assert!(separator.style.add_modifier.contains(Modifier::DIM));
}

#[test]
fn an_overwide_entry_gets_a_row_to_itself() {
    let footer = hint("a · 123456 · b");
    assert_eq!(
        rows(&footer, 4).iter().map(text).collect::<Vec<_>>(),
        ["a", "123456", "b"]
    );
}

#[test]
fn footer_height_counts_wrapped_rows_at_the_area_and_width_caps() {
    let footer = hint("a · b");
    assert_eq!(height(&footer, 9), 1);
    assert_eq!(height(&footer, 8), 2);
    assert_eq!(height(&hint(&format!("{} · y", "x".repeat(143))), 200), 2);
}

#[test]
fn footer_width_widens_to_fit_within_the_screen_and_frame_caps() {
    let footer = hint(&"x".repeat(98));
    assert_eq!(width(&footer, 160), 102);
    assert_eq!(width(&footer, 100), 100);
    assert_eq!(width(&hint(&"x".repeat(200)), 160), 150);
}

#[test]
fn trailing_alignment_spaces_do_not_wrap_a_visible_one_row_footer() {
    let mut footer = legend(&[("↑↓", "move"), ("Enter", "log in"), ("Esc", "close")]);
    footer.spans.push(Span::raw(" ".repeat(22)));
    assert_eq!(height(&footer, 58), 1);
    let fitted = rows(&footer, 54);
    assert_eq!(fitted.len(), 1);
    assert_eq!(fitted[0].spans, footer.spans);
}

#[test]
fn the_right_entry_contributes_to_the_preferred_footer_width() {
    let mut footer = hint(&"x".repeat(36));
    footer.right = vec![Span::raw("R".to_owned())];

    assert_eq!(width(&footer, 160), 42);
}

#[test]
fn a_wrapping_footer_keeps_its_right_entry_on_the_last_row() {
    let mut footer = hint("a · b · c");
    footer.right = vec![Span::raw("R".to_owned())];

    let fitted = rows(&footer, 5);

    assert_eq!(fitted.iter().map(text).collect::<Vec<_>>(), ["a · b", "c"]);
    assert!(fitted[0].right.is_empty());
    assert_eq!(fitted[1].right, footer.right);
}

#[test]
fn widest_wrapped_row_keeps_its_right_entry() {
    let mut footer = hint("aa · b");
    footer.right = vec![Span::raw("R".to_owned())];

    let fitted = crate::view::overlay::footer_width_row(&footer, 4);

    assert_eq!(text(&fitted), "b");
    assert_eq!(fitted.right, footer.right);
}

#[test]
fn a_span_boundary_keeps_a_variation_selector_with_its_source_width() {
    let footer = Row {
        spans: vec![Span::raw("❤".to_owned()), Span::raw("️ · b".to_owned())],
        right: Vec::new(),
        targets: Vec::new(),
        barred: false,
    };
    let inner =
        u16::try_from(crate::format::width("❤").saturating_add(crate::format::width("️ · b")))
            .unwrap_or(u16::MAX);
    assert!(crate::format::width("❤️ · b") > usize::from(inner));

    assert_eq!(
        rows(&footer, inner).iter().map(text).collect::<Vec<_>>(),
        ["❤️ · b"]
    );
}

#[test]
fn wrapped_esc_target_follows_its_entry_to_the_last_row() {
    use crate::swapped::Spot;

    let footer = legend(&[("Enter", "confirm"), ("Esc", "back")]);
    // "Enter confirm" is 13 columns and "Esc back" is 8: inner 8 keeps
    // each entry on its own row without changing the wrap points.
    let fitted = rows(&footer, 8);
    assert_eq!(
        fitted.iter().map(text).collect::<Vec<_>>(),
        ["Enter confirm", "Esc back"]
    );
    assert!(fitted[0].targets.is_empty());
    assert_eq!(
        fitted[1].targets,
        [(0, 8, crate::mouse::TargetId::View(Spot::Esc))]
    );
}

#[test]
fn wrapped_middle_target_stays_on_its_own_row() {
    let mut footer = hint("a · b · c");
    footer.targets.push((4, 5, crate::mouse::TargetId::Badge));
    let fitted = rows(&footer, 4);
    assert_eq!(fitted.iter().map(text).collect::<Vec<_>>(), ["a", "b", "c"]);
    assert!(fitted[0].targets.is_empty());
    assert_eq!(fitted[1].targets, [(0, 1, crate::mouse::TargetId::Badge)]);
    assert!(fitted[2].targets.is_empty());
}

#[test]
fn wrapped_whole_footer_target_clips_to_each_drawn_row() {
    let mut footer = hint("a · b");
    footer
        .targets
        .push((0, u16::MAX, crate::mouse::TargetId::Badge));
    let fitted = rows(&footer, 4);
    assert_eq!(fitted.iter().map(text).collect::<Vec<_>>(), ["a", "b"]);
    assert_eq!(fitted[0].targets, [(0, 1, crate::mouse::TargetId::Badge)]);
    assert_eq!(fitted[1].targets, [(0, 1, crate::mouse::TargetId::Badge)]);
}

#[test]
fn a_target_covering_only_zero_width_cells_carries_no_target() {
    // Below the edge, an empty target carries nothing
    // (`empty_target_does_not_appear_on_wrapped_rows`); above it, one
    // drawn cell keeps its target
    // (`wrapped_middle_target_stays_on_its_own_row`). At the edge, the
    // target spans columns but no drawn cell: the zero-width space takes
    // no column, so the first wrapped row keeps no target either.
    // "a\u{200b}" is one column wide and "bb" two, so inner 2 wraps
    // each entry onto its own row.
    let mut footer = hint("a\u{200b} · bb");
    assert_eq!(crate::format::width("a\u{200b}"), 1);
    footer.targets.push((1, 2, crate::mouse::TargetId::Badge));
    let fitted = rows(&footer, 2);
    assert_eq!(
        fitted.iter().map(text).collect::<Vec<_>>(),
        ["a\u{200b}", "bb"]
    );
    assert!(fitted[0].targets.is_empty());
    assert!(fitted[1].targets.is_empty());
}

#[test]
fn empty_target_does_not_appear_on_wrapped_rows() {
    let mut footer = hint("a · b");
    footer.targets.push((2, 2, crate::mouse::TargetId::Badge));
    let fitted = rows(&footer, 4);
    assert_eq!(fitted.iter().map(text).collect::<Vec<_>>(), ["a", "b"]);
    assert!(fitted.iter().all(|row| row.targets.is_empty()));
}

#[test]
fn overwide_esc_entry_carries_no_target_when_clipped() {
    let footer = legend(&[("Enter", "confirm"), ("Esc", "back")]);
    // Inner 7 fits neither 13-wide "Enter confirm" nor 8-wide "Esc back":
    // each entry still takes its own row, but the Esc target cannot fit.
    let fitted = rows(&footer, 7);
    assert_eq!(
        fitted.iter().map(text).collect::<Vec<_>>(),
        ["Enter confirm", "Esc back"]
    );
    assert!(fitted.iter().all(|row| row.targets.is_empty()));
}
