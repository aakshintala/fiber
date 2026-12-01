//! The cursor cell: the covered character drawn reversed, or a reversed
//! space past the last character
//! (`docs/tui.md`, "The input box").

use ratatui::style::{Modifier, Style};

use crate::theme::Role;

/// The cursor's symbol and style for `covered`, the complete cell symbol
/// under the caret, or for the past-end position: the covered symbol
/// reversed over its own colours, or a reversed space. The slab role
/// stays for arity so the call sites compile unchanged; the covered arm
/// inverts the cell's own colours and reads no role.
pub(crate) fn cursor_cell(covered: Option<&str>, _slab: Role, _text: Role) -> (String, Style) {
    match covered {
        Some(symbol) => (
            symbol.to_owned(),
            Style::new().add_modifier(Modifier::REVERSED),
        ),
        None => (
            " ".to_owned(),
            Style::new().add_modifier(Modifier::REVERSED),
        ),
    }
}

/// The complete cell symbol `row` draws at display column `col`: every
/// grapheme whole, so a combining mark or a wide character survives. `None`
/// past the row's last column, where the block draws instead.
pub(crate) fn covered_symbol(row: &str, col: usize) -> Option<String> {
    let mut at: usize = 0;
    let mut found = None;
    crate::text::each_piece(row, |piece, _| {
        let end = at.saturating_add(crate::text::width(piece));
        if col >= at && col < end {
            found = Some(piece.to_owned());
            return false;
        }
        at = end;
        true
    });
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covered_is_exactly_the_reversal_with_no_explicit_pair() {
        let (symbol, style) = cursor_cell(Some("b"), Role::Surface, Role::Text);
        assert_eq!(symbol, "b");
        assert_eq!(style, Style::new().add_modifier(Modifier::REVERSED));
    }

    #[test]
    fn painted_past_end_cursor_is_text_coloured_in_both_themes() {
        use crate::look::{Look, ThemeSetting};
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let vars = |name: &str| match name {
            "COLORTERM" => Some("truecolor".to_owned()),
            _ => None,
        };
        for setting in [ThemeSetting::Dark, ThemeSetting::Light] {
            let look = Look::new(setting, &vars).0;
            let mut buf = Buffer::empty(Rect::new(0, 0, 1, 1));
            buf[(0, 0)].set_style(
                Style::new()
                    .fg(Role::Text.color())
                    .bg(Role::Background.color()),
            );
            let (symbol, style) = cursor_cell(None, Role::Surface, Role::Text);
            buf.set_string(0, 0, &symbol, style);
            Look::paint(&look, &mut buf);
            let cell = &buf[(0, 0)];
            assert_eq!(cell.symbol(), " ");
            assert!(cell.modifier.contains(Modifier::REVERSED));
            assert_eq!(cell.fg, look.colour(Role::Text));
        }
    }

    #[test]
    fn covered_keeps_a_whole_grapheme() {
        // A combining mark rides with its base, and an emoji ZWJ
        // sequence stays one symbol: the helper never splits what the
        // terminal draws as one cell run.
        let (symbol, _) = cursor_cell(Some("e\u{301}"), Role::Surface, Role::Text);
        assert_eq!(symbol, "e\u{301}");
        let (symbol, _) = cursor_cell(Some("👨‍👩‍👧"), Role::Surface, Role::Text);
        assert_eq!(symbol, "👨‍👩‍👧");
    }

    #[test]
    fn covered_symbol_walks_display_columns() {
        assert_eq!(covered_symbol("abc", 0).as_deref(), Some("a"));
        assert_eq!(covered_symbol("abc", 1).as_deref(), Some("b"));
        assert_eq!(covered_symbol("abc", 3), None);
        assert_eq!(covered_symbol("", 0), None);
    }

    #[test]
    fn covered_symbol_covers_whole_wide_graphemes() {
        assert_eq!(covered_symbol("Ｗx", 0).as_deref(), Some("Ｗ"));
        assert_eq!(covered_symbol("Ｗx", 1).as_deref(), Some("Ｗ"));
        assert_eq!(covered_symbol("Ｗx", 2).as_deref(), Some("x"));
        assert_eq!(covered_symbol("Ｗx", 3), None);
    }

    #[test]
    fn covered_symbol_keeps_a_combining_mark_with_its_base() {
        assert_eq!(covered_symbol("e\u{301}x", 0).as_deref(), Some("e\u{301}"));
        assert_eq!(covered_symbol("e\u{301}x", 1).as_deref(), Some("x"));
    }
}
