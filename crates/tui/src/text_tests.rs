//! Tests for the text helpers.

use super::{
    char_width, controls_to_space, cut, cut_left, paste_clean, printable, strip_controls, to_u16,
    width,
};

#[test]
fn paste_clean_turns_line_ends_into_newlines_and_drops_controls() {
    assert_eq!(paste_clean("a\r\nb\rc\u{1b}\td"), "a\nb\nc\td");
    // `\r\n` is one break and a lone `\r` another: swapping the two
    // replaces would give three.
    assert_eq!(paste_clean("\r\r\n"), "\n\n");
    assert_eq!(paste_clean("x\u{7f}y\u{85}z"), "xyz");
    assert_eq!(paste_clean(""), "");
    assert_eq!(paste_clean("a\tb\n"), "a\tb\n");
}

#[test]
fn paste_clean_is_idempotent() {
    let once = paste_clean("a\r\nb\rc\u{1b}\td\u{7f}");
    assert_eq!(paste_clean(&once), once);
}

#[test]
fn controls_to_space_turns_each_control_into_one_space() {
    assert_eq!(controls_to_space("a\nb\rc\td\x1b[2J"), "a b c d [2J");
    assert_eq!(controls_to_space("\r\n"), "  ");
    assert_eq!(controls_to_space("x\u{7f}y"), "x y");
    assert_eq!(controls_to_space(""), "");
}

#[test]
fn strip_controls_drops_every_control() {
    assert_eq!(strip_controls("a\x1bb\x07c\u{9b}d\u{7f}e\nf"), "abcdef");
    assert_eq!(strip_controls("\r\n"), "");
    assert_eq!(strip_controls("é 語"), "é 語");
}

#[test]
fn printable_is_false_for_c0_c1_and_del() {
    for ch in ['a', ' ', 'é'] {
        assert!(printable(ch), "{ch:?}");
    }
    for ch in ['\t', '\n', '\u{7f}', '\u{85}', '\u{1b}'] {
        assert!(!printable(ch), "{ch:?}");
    }
}

#[test]
fn width_counts_columns() {
    assert_eq!(width("abc"), 3);
    assert_eq!(width("語"), 2);
    assert_eq!(width(""), 0);
    // A control character takes one column, as `cut` and `wrap` count it.
    assert_eq!(width("\u{1b}"), 1);
}

#[test]
fn char_width_counts_columns() {
    assert_eq!(char_width('a'), 1);
    assert_eq!(char_width('語'), 2);
    assert_eq!(char_width('\u{301}'), 0);
}

#[test]
fn cut_without_an_ellipsis_keeps_what_fits() {
    assert_eq!(cut("abcdef", 3, ""), "abc");
    assert_eq!(cut("abc", 2, ""), "ab");
    // A wide grapheme that does not fit is dropped whole.
    assert_eq!(cut("語語", 3, ""), "語");
    assert_eq!(cut("語語", 1, ""), "");
    assert_eq!(cut("", 3, ""), "");
}

#[test]
fn cut_with_an_ellipsis_ends_in_it_only_when_it_cuts() {
    assert_eq!(cut("abcdef", 6, "…"), "abcdef");
    assert_eq!(cut("abcdefg", 6, "…"), "abcde…");
    assert_eq!(cut("abcdefg", 1, "…"), "…");
    assert_eq!(cut("abcdefg", 0, "…"), "");
    assert_eq!(cut("caf\u{e9}x", 5, "…"), "caf\u{e9}x");
    assert_eq!(cut("語語語", 4, "…"), "語…");
    assert_eq!(cut("", 0, "…"), "");
    assert_eq!(cut("abcdef", 7, "…"), "abcdef");
    assert_eq!(cut("caf\u{e9}xy", 4, "…"), "caf…");
    assert_eq!(cut("▣ a.png · 1×1", 40, "…"), "▣ a.png · 1×1");
    assert_eq!(cut("▣ a.png · 1×1", 0, "…"), "");
}

#[test]
fn cut_path_keeps_the_final_component_or_cuts_its_end() {
    use super::cut_path;

    assert_eq!(cut_path("crates/tui/src/lib.rs", 8), "…/lib.rs");
    assert_eq!(cut_path("crates/tui/src/lib.rs", 11), "…/lib.rs");
    assert_eq!(cut_path("crates/tui/src/lib.rs", 12), "…/src/lib.rs");
    assert_eq!(cut_path("a/oversized", 5), "over…");
    assert_eq!(cut_path("a/oversized", 4), "ove…");
    assert_eq!(cut_path("a/oversized", 0), "");
}

#[test]
fn cut_path_keeps_the_parent_at_the_ellipsis_boundary() {
    use super::cut_path;

    // `module/file.rs` plus the `…/` prefix exactly fills 16 columns;
    // at 15 the parent no longer fits and only the basename remains.
    assert_eq!(cut_path("project/module/file.rs", 16), "…/module/file.rs");
    assert_eq!(cut_path("project/module/file.rs", 15), "…/file.rs");
}

#[test]
fn cut_prose_uses_a_word_boundary_except_for_an_oversized_first_word() {
    use super::cut_prose;

    assert_eq!(cut_prose("cost on subscription", 8), "cost on…");
    assert_eq!(cut_prose("cost on subscription", 7), "cost…");
    assert_eq!(cut_prose("supercalifragilistic help", 6), "super…");
    assert_eq!(cut_prose("supercalifragilistic help", 5), "supe…");
}

#[test]
fn cut_prose_can_force_an_ellipsis_when_text_exactly_fills_the_room() {
    use super::cut_prose_with_force;

    assert_eq!(cut_prose_with_force("left", 4, true), "lef…");
    assert_eq!(cut_prose_with_force("left", 4, false), "left");
    assert_eq!(cut_prose_with_force("left", 0, true), "");
}

#[test]
fn cut_prose_spans_keep_the_ellipsis_when_a_later_span_does_not_fit() {
    use super::cut_prose_spans;
    use ratatui::text::Span;

    let spans = [Span::raw("left"), Span::raw(" right")];
    let cut = cut_prose_spans(&spans, 4);
    assert_eq!(
        cut.iter()
            .map(|span| span.content.as_ref())
            .collect::<Vec<_>>(),
        ["lef…"]
    );
}

#[test]
fn cut_prose_spans_stop_after_a_shortened_word_boundary_span() {
    use super::cut_prose_spans;
    use ratatui::text::Span;

    let spans = [Span::raw("a bcdef"), Span::raw("WXYZ")];
    let cut = cut_prose_spans(&spans, 6);
    assert_eq!(
        cut.iter()
            .map(|span| span.content.as_ref())
            .collect::<Vec<_>>(),
        ["a…"]
    );
}

#[test]
fn cut_prose_spans_continue_an_exact_fit_but_stop_after_a_shortened_span() {
    use super::cut_prose_spans;
    use ratatui::text::Span;

    let exact_fit = [Span::raw("ab"), Span::raw("cd")];
    let continued = cut_prose_spans(&exact_fit, 4);
    assert_eq!(
        continued
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<Vec<_>>(),
        ["ab", "cd"]
    );

    let shortened = [Span::raw("a bcd"), Span::raw("xy")];
    let stopped = cut_prose_spans(&shortened, 4);
    assert_eq!(
        stopped
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<Vec<_>>(),
        ["a…"]
    );
}

#[test]
fn cut_left_keeps_the_end_behind_an_ellipsis() {
    assert_eq!(cut_left("abcdef", 4), "…def");
    assert_eq!(cut_left("abc", 3), "abc");
    // A wide character that would cross the edge is left out.
    assert_eq!(cut_left("日本語", 4), "…語");
}

#[test]
fn to_u16_saturates_at_the_largest_coordinate() {
    assert_eq!(to_u16(0), 0);
    assert_eq!(to_u16(65_535), 65_535);
    assert_eq!(to_u16(65_536), 65_535);
    assert_eq!(to_u16(usize::MAX), 65_535);
}
