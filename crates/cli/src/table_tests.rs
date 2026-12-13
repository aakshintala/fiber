//! Tests for the text table: padding to the widest cell, two spaces
//! between columns, trailing spaces trimmed.

use super::pad;

fn row(cells: &[&str]) -> Vec<String> {
    cells.iter().map(|cell| (*cell).to_owned()).collect()
}

#[test]
fn columns_pad_to_their_widest_cell_two_spaces_apart_with_no_trailing_space() {
    let rows = [row(&["id", "state", "name"]), row(&["s_1", "é", ""])];
    assert_eq!(pad(&rows), ["id   state  name", "s_1  é"]);
}

#[test]
fn a_wider_later_cell_widens_its_whole_column() {
    let rows = [row(&["a", "b"]), row(&["longer", "c"])];
    assert_eq!(pad(&rows), ["a       b", "longer  c"]);
}

fn assert_output_eq(actual: &str, expected: &str) {
    let first_difference = actual
        .bytes()
        .zip(expected.bytes())
        .position(|(actual, expected)| actual != expected)
        .unwrap_or_else(|| actual.len().min(expected.len()));
    assert!(
        actual == expected,
        "first differing byte {first_difference}; expected {} bytes, got {} bytes",
        expected.len(),
        actual.len(),
    );
}

fn assert_column_width(cell_len: usize, expected_width: usize) {
    let name = "x".repeat(cell_len);
    let rows = [row(&[&name, "end"]), row(&["", "end"])];
    let lines = pad(&rows);
    let expected_name = "x".repeat(cell_len.min(expected_width));
    let expected_short = format!("{}  end", " ".repeat(expected_width));
    assert_output_eq(&lines[0], &format!("{expected_name}  end"));
    assert_output_eq(&lines[1], &expected_short);
}

#[test]
fn columns_below_and_at_the_format_width_limit_are_preserved() {
    assert_column_width(65_534, 65_534);
    assert_column_width(65_535, 65_535);
}

#[test]
fn a_column_above_the_format_width_limit_is_cut_to_the_limit() {
    assert_column_width(65_536, 65_535);
}

#[test]
fn long_ascii_names_are_preserved_and_columns_remain_aligned() {
    let name = "session-".repeat(512);
    let rows = [row(&[&name, "long"]), row(&["id", "short"])];
    let expected_short = format!("id{}  short", " ".repeat(name.len() - 2));
    let lines = pad(&rows);
    assert_output_eq(&lines[0], &format!("{name}  long"));
    assert_output_eq(&lines[1], &expected_short);
}

#[test]
fn cjk_and_emoji_names_align_by_character_count() {
    let rows = [
        row(&["name", "value"]),
        row(&["東京", "cjk"]),
        row(&["😀", "emoji"]),
    ];
    assert_eq!(pad(&rows), ["name  value", "東京    cjk", "😀     emoji"]);
}

#[test]
fn newline_tabs_and_ansi_escapes_are_counted_and_preserved_as_characters() {
    let newline = [row(&["a\nb", "end"]), row(&["x", "end"])];
    assert_eq!(
        pad(&newline),
        ["a\nb  end".to_owned(), format!("x{}end", " ".repeat(4))]
    );

    let tab = [row(&["a\tb", "end"]), row(&["x", "end"])];
    assert_eq!(
        pad(&tab),
        ["a\tb  end".to_owned(), format!("x{}end", " ".repeat(4))]
    );

    let ansi = [row(&["\x1b[31mred\x1b[0m", "end"]), row(&["x", "end"])];
    assert_eq!(
        pad(&ansi),
        [
            "\x1b[31mred\x1b[0m  end".to_owned(),
            format!("x{}end", " ".repeat(13)),
        ]
    );
}

#[test]
fn no_rows_is_no_lines() {
    assert!(pad(&[]).is_empty());
}
