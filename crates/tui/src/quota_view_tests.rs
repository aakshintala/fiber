//! The `/quota` view draws one row per entry of the `quota` answer, in
//! its order, with the panel card's figures and bars.

use contract::events::{QuotaInfo, QuotaWindow};
use serde_json::json;

use super::{frame, pace, resets_in};
use crate::swapped::{Ink, List};
use crate::theme::Role;

const NOW_MS: u64 = 1_700_000_000_000;
const NOTICE_AT: f64 = 80.0;

fn quota(value: serde_json::Value) -> Vec<QuotaInfo> {
    serde_json::from_value(value).unwrap()
}

fn window(name: &str, used: f64, resets_in_min: u64) -> serde_json::Value {
    json!({"name": name, "percent_used": used,
        "resets_at": NOW_MS + resets_in_min * 60_000})
}

fn rows() -> Vec<QuotaInfo> {
    quota(json!([
        {"provider": "codex", "credential": "default", "windows": [
            window("5h", 38.0, 192),
            window("weekly", 69.0, 3120),
        ]},
        {"provider": "claude", "credential": "default",
            "windows": [window("weekly", 35.0, 0)], "unreachable": true},
        {"provider": "gone", "credential": "default", "unreachable": true},
    ]))
}

/// The frame's text rows: each row's cells joined.
fn text(frame: &crate::swapped::Frame) -> Vec<String> {
    frame
        .rows
        .iter()
        .map(|cells| {
            cells
                .iter()
                .map(|(text, _, _)| text.as_str())
                .collect::<String>()
        })
        .collect()
}

fn show(rows: &[QuotaInfo], fetching: bool) -> crate::swapped::Frame {
    frame(rows, NOTICE_AT, fetching, List::default(), 160, NOW_MS)
}

fn timed_frame(
    used: f64,
    window_ms: Option<u64>,
    resets_at: Option<u64>,
    width: u16,
) -> crate::swapped::Frame {
    named_frame("weekly", used, window_ms, resets_at, width)
}

fn named_frame(
    name: &str,
    used: f64,
    window_ms: Option<u64>,
    resets_at: Option<u64>,
    width: u16,
) -> crate::swapped::Frame {
    let mut timed = json!({"name": name, "percent_used": used});
    if let Some(window_ms) = window_ms {
        timed["window_ms"] = json!(window_ms);
    }
    if let Some(resets_at) = resets_at {
        timed["resets_at"] = json!(resets_at);
    }
    let rows = quota(json!([{
        "provider": "codex",
        "credential": "work",
        "windows": [timed],
    }]));
    frame(&rows, NOTICE_AT, false, List::default(), width, NOW_MS)
}

fn frame_row<'a>(
    frame: &'a crate::swapped::Frame,
    contains: &str,
) -> &'a [(String, Option<crate::swapped::Spot>, Ink)] {
    frame
        .rows
        .iter()
        .find(|row| row.iter().any(|(text, _, _)| text.contains(contains)))
        .map(Vec::as_slice)
        .unwrap()
}

fn joined(row: &[(String, Option<crate::swapped::Spot>, Ink)]) -> String {
    row.iter().map(|(text, _, _)| text.as_str()).collect()
}

fn styled_chars(row: &[(String, Option<crate::swapped::Spot>, Ink)]) -> Vec<(char, Ink)> {
    row.iter()
        .flat_map(|(text, _, ink)| text.chars().map(|character| (character, *ink)))
        .collect()
}

fn pace_at(remaining: f64, window_ms: u64, remaining_ms: u64) -> (f64, String, Ink) {
    let window: QuotaWindow = serde_json::from_value(json!({
        "name": "weekly",
        "window_ms": window_ms,
        "resets_at": NOW_MS + remaining_ms,
    }))
    .unwrap();
    pace(&window, remaining, NOW_MS).unwrap()
}

#[test]
fn pace_arithmetic_handles_zero_used_all_used_and_a_past_reset() {
    for (used, reset_at, expected) in [
        (0.0, NOW_MS + 900_000, "100% left"),
        (100.0, NOW_MS + 900_000, "0% left"),
        (20.0, NOW_MS - 1, "80% left"),
    ] {
        let frame = timed_frame(used, Some(1_000_000), Some(reset_at), 160);
        let row = frame_row(&frame, "weekly");
        let line = joined(row);
        assert!(line.contains(expected), "{line}");
        assert!(line.contains("┃"), "{line}");
        assert!(
            line.contains(if used == 100.0 {
                "over pace, out in ~0m"
            } else {
                "under pace"
            }),
            "{line}"
        );
        if reset_at < NOW_MS {
            assert!(line.contains("resets in 0m"), "{line}");
        }
    }
}

#[test]
fn pace_arithmetic_handles_elapsed_rate_equality_and_zero_elapsed_time() {
    let usable = timed_frame(50.0, Some(1_000_000), Some(NOW_MS + 750_000), 160);
    let usable_line = joined(frame_row(&usable, "weekly"));
    assert!(
        usable_line.contains("over pace, out in ~4m"),
        "{usable_line}"
    );

    let exhausted = timed_frame(50.0, Some(1_000_000), Some(NOW_MS + 1_000_000), 160);
    let exhausted_line = joined(frame_row(&exhausted, "weekly"));
    assert!(exhausted_line.contains("over pace"), "{exhausted_line}");
    assert!(!exhausted_line.contains("out in"), "{exhausted_line}");

    let equal = timed_frame(50.0, Some(1_000_000), Some(NOW_MS + 500_000), 160);
    let equal_line = joined(frame_row(&equal, "weekly"));
    assert!(equal_line.contains("under pace"), "{equal_line}");
    assert!(!equal_line.contains("over pace"), "{equal_line}");
}

#[test]
fn pace_requires_both_window_length_and_reset_time() {
    for (window_ms, resets_at) in [
        (None, Some(NOW_MS + 500_000)),
        (Some(0), Some(NOW_MS + 500_000)),
        (Some(1_000_000), None),
    ] {
        let frame = timed_frame(50.0, window_ms, resets_at, 160);
        let line = joined(frame_row(&frame, "weekly"));
        assert!(!line.contains("┃"), "{line}");
        assert!(!line.contains("pace"), "{line}");
    }
}

#[test]
fn view_bar_colors_use_exact_remaining_share_tiers() {
    for (used, expected) in [
        (75.0, Ink::Role(Role::Accent)),
        (75.1, Ink::Role(Role::Warning)),
        (90.0, Ink::Role(Role::Warning)),
        (90.1, Ink::Role(Role::Error)),
    ] {
        let frame = timed_frame(used, None, None, 160);
        let row = frame_row(&frame, "▆");
        let fill = row
            .iter()
            .find(|(text, _, ink)| text.contains('▆') && *ink != Ink::Role(Role::Rule))
            .unwrap();
        assert_eq!(fill.2, expected, "{used}% used: {}", joined(row));
    }
}

#[test]
fn rendered_narrow_pace_labels_use_an_indented_second_row() {
    for (used, reset_after_ms, pace_label, out_in) in [
        (10.0, 500_000, "under pace", false),
        (90.0, 500_000, "over pace", true),
        (90.0, 1_000_000, "over pace", false),
    ] {
        let frame = timed_frame(used, Some(1_000_000), Some(NOW_MS + reset_after_ms), 72);
        let area = ratatui::layout::Rect::new(0, 0, 72, 8);
        let mut buffer = ratatui::buffer::Buffer::empty(area);
        let mut targets = Vec::new();
        crate::swapped::render_with_view(&frame, None, area, &mut buffer, &mut targets);
        let lines = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        let bar_y =
            u16::try_from(lines.iter().position(|line| line.contains('▆')).unwrap()).unwrap();
        let pace_y = u16::try_from(
            lines
                .iter()
                .position(|line| line.contains(pace_label))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(pace_y, bar_y + 1, "{used}% used: {lines:?}");
        let bar_x = (0..area.width)
            .find(|x| buffer[(*x, bar_y)].symbol() == "▆")
            .unwrap();
        let pace_x = (0..area.width)
            .find(|x| buffer[(*x, pace_y)].symbol() == "·")
            .unwrap();
        assert_eq!(pace_x, bar_x + 1, "{used}% used: {lines:?}");
        assert_eq!(lines.join("\n").contains("out in"), out_in, "{used}% used");
    }
}

#[test]
fn pace_mark_is_bold_text_at_half_the_window() {
    let frame = timed_frame(50.0, Some(1_000_000), Some(NOW_MS + 500_000), 160);
    let row = frame_row(&frame, "weekly");
    let mark = row.iter().find(|(text, _, _)| text.contains('┃')).unwrap();
    assert_eq!(mark.2, Ink::Bold(Role::Text));
    let bar = row
        .iter()
        .flat_map(|(text, _, _)| text.chars())
        .filter(|ch| *ch == '▆' || *ch == '┃')
        .collect::<String>();
    assert_eq!(bar.chars().count(), 24);
    assert_eq!(bar.chars().filter(|ch| *ch == '┃').count(), 1);
    assert_eq!(bar.chars().nth(12), Some('┃'));
}

#[test]
fn the_reset_time_rounds_minutes_down() {
    assert_eq!(resets_in(59), "59m");
    assert_eq!(resets_in(60), "1h0m");
    assert_eq!(resets_in(61), "1h1m");
    assert_eq!(resets_in(192), "3h12m");
    assert_eq!(resets_in(1439), "23h59m");
    assert_eq!(resets_in(1440), "1d0h");
    assert_eq!(resets_in(1441), "1d0h");
    assert_eq!(resets_in(3120), "2d4h");
}

#[test]
fn empty_names_what_is_missing() {
    let frame = show(&[], false);
    assert_eq!(frame.title, "Quota");
    assert_eq!(frame.command, "/quota");
    assert_eq!(text(&frame), ["No provider reports quota"]);
    assert_eq!(
        frame.rows[0][0],
        ("No provider reports quota".to_owned(), None, Ink::Muted)
    );
}

#[test]
fn fetching_marks_the_header_over_the_cached_answer() {
    let frame = show(&rows()[..1], true);
    assert_eq!(frame.title, "Quota");
    assert_eq!(frame.command, "/quota · fetching");
    let lines = text(&frame);
    assert!(lines[0].contains("codex · default"), "{lines:?}");
    assert!(
        !lines.iter().any(|line| line.contains("fetching")),
        "{lines:?}"
    );
}

#[test]
fn entries_read_provider_then_credential_with_their_windows() {
    let frame = show(&rows(), false);
    let lines = text(&frame);
    assert_eq!(frame.title, "Quota");
    assert_eq!(frame.command, "/quota");
    assert!(
        !lines.iter().any(|line| line.contains("fetching")),
        "{lines:?}"
    );
    let codex = lines
        .iter()
        .position(|line| line == "codex · default")
        .unwrap();
    assert_eq!(frame.rows[codex][0].2, Ink::Heading);
    assert_eq!(frame.rows[codex][1].2, Ink::Muted);
    let five = frame_row(&frame, "5h");
    assert!(joined(five).contains("62% left"), "{five:?}");
    assert!(joined(five).contains("resets in 3h12m"), "{five:?}");
    assert!(joined(five).contains('▆'), "{five:?}");
    assert!(five.iter().any(|(_, _, ink)| *ink == Ink::Bold(Role::Text)));
    let weekly = frame_row(&frame, "weekly");
    assert!(joined(weekly).contains("31% left"), "{weekly:?}");
    assert!(joined(weekly).contains("resets in 2d4h"), "{weekly:?}");
    assert!(joined(weekly).contains('▆'), "{weekly:?}");
    let claude = lines
        .iter()
        .position(|line| line == "claude · default")
        .unwrap();
    assert_eq!(lines[claude - 1], "");
    let mark = lines
        .iter()
        .position(|line| line.contains("unreachable"))
        .unwrap();
    assert!(lines[mark].contains("65% left"), "{lines:?}");
    assert_eq!(frame.rows[mark].last().unwrap().2, Ink::Role(Role::Error));
    let gone = lines
        .iter()
        .position(|line| line == "gone · default")
        .unwrap();
    assert_eq!(lines[gone + 1], "unreachable");
    assert_eq!(frame.rows[gone + 1][0].2, Ink::Role(Role::Error));
}

#[test]
fn little_left_reads_in_error() {
    let rows = quota(json!([
        {"provider": "codex", "credential": "default",
            "windows": [window("weekly", 95.0, 0)]},
    ]));
    let frame = show(&rows, false);
    let row = frame_row(&frame, "weekly");
    assert!(joined(row).contains("5% left"), "{row:?}");
    assert!(
        row.iter()
            .any(|(text, _, ink)| { text.contains("5%") && *ink == Ink::Bold(Role::Error) })
    );
    assert!(
        row.iter()
            .any(|(text, _, ink)| text.contains('▆') && *ink == Ink::Role(Role::Error))
    );
}

#[test]
fn the_bar_caps_at_24_cells() {
    for (width, cells) in [(23, 23), (24, 24), (25, 24)] {
        let row = super::bar_row(100.0, None, width);
        let drawn = joined(&row);
        assert_eq!(drawn.chars().count(), cells, "width {width}");
    }
}

#[test]
fn a_reset_window_reads_reset_with_a_full_bar() {
    let rows = quota(json!([
        {"provider": "codex", "credential": "default",
            "windows": [{"name": "weekly", "reset": true}]},
    ]));
    let frame = show(&rows, false);
    let row = frame_row(&frame, "weekly");
    let line = joined(row);
    assert!(line.contains("reset"), "{line}");
    assert_eq!(
        line.chars().filter(|ch| *ch == '▆' || *ch == '┃').count(),
        24
    );
    assert!(!line.contains("resets in"), "{line}");
}

#[test]
fn credit_reads_its_amount_and_bar_on_one_row() {
    let rows = quota(json!([
        {"provider": "codex", "credential": "default",
            "credit": {"remaining": 12.4, "limit": 20.0}},
    ]));
    let frame = show(&rows, false);
    let row = frame_row(&frame, "credit");
    let line = joined(row);
    assert!(line.contains("$12.40 left of $20.00"), "{line}");
    assert!(line.contains('▆'), "{line}");
    assert_eq!(frame.rows.len(), 2);
}

#[test]
fn a_zero_credit_limit_reads_amount_and_no_bar() {
    let rows = quota(json!([
        {"provider": "codex", "credential": "default",
            "credit": {"remaining": 4.2, "limit": 0.0}},
    ]));
    let frame = show(&rows, false);
    let lines = text(&frame);
    assert_eq!(lines.len(), 2);
    assert!(lines[1].contains("$4.20 left of $0.00"), "{lines:?}");
    assert!(!lines[1].contains('▆'), "{lines:?}");
    assert!(
        frame.rows[1]
            .iter()
            .any(|(_, _, ink)| *ink == Ink::Bold(Role::Text))
    );
}

#[test]
fn credit_low_reads_error_at_the_notice_line() {
    // Half used against a notice line of half: exactly little left.
    let rows = quota(json!([
        {"provider": "codex", "credential": "default",
            "credit": {"remaining": 5.0, "limit": 10.0}},
    ]));
    let frame = frame(&rows, 50.0, false, List::default(), 160, NOW_MS);
    let row = frame_row(&frame, "credit");
    assert!(joined(row).contains("$5.00 left of $10.00"));
    assert!(
        row.iter()
            .any(|(text, _, ink)| text.contains("$5.00") && *ink == Ink::Bold(Role::Error))
    );
    assert!(
        row.iter()
            .any(|(text, _, ink)| text.contains('▆') && *ink == Ink::Role(Role::Accent))
    );
}

#[test]
fn credit_with_most_left_reads_plain() {
    // Five percent used against a notice line of eighty: not little left.
    let rows = quota(json!([
        {"provider": "codex", "credential": "default",
            "credit": {"remaining": 9.5, "limit": 10.0}},
    ]));
    let frame = show(&rows, false);
    let row = frame_row(&frame, "credit");
    assert!(joined(row).contains("$9.50 left of $10.00"));
    assert!(
        row.iter()
            .any(|(text, _, ink)| text.contains("$9.50") && *ink == Ink::Bold(Role::Text))
    );
    assert!(
        row.iter()
            .any(|(text, _, ink)| text.contains('▆') && *ink == Ink::Role(Role::Accent))
    );
}

#[test]
fn credit_half_used_reads_error_above_a_low_line() {
    // Half used against a notice line of forty: little left, where a
    // quotient in place of the difference would read plenty.
    let rows = quota(json!([
        {"provider": "codex", "credential": "default",
            "credit": {"remaining": 5.0, "limit": 10.0}},
    ]));
    let frame = frame(&rows, 40.0, false, List::default(), 160, NOW_MS);
    let row = frame_row(&frame, "credit");
    assert!(joined(row).contains("$5.00 left of $10.00"));
    assert!(
        row.iter()
            .any(|(text, _, ink)| text.contains("$5.00") && *ink == Ink::Bold(Role::Error))
    );
    assert!(
        row.iter()
            .any(|(text, _, ink)| text.contains('▆') && *ink == Ink::Role(Role::Accent))
    );
}

#[test]
fn a_row_narrower_than_its_figures_keeps_the_bar_and_whole_values() {
    // `docs/tui.md`, "The narrow layout": the name cuts first with `…`,
    // then whole elements drop from the right, never part of one. Below
    // the PTY minimum the frame still draws at the width it is given, so
    // the sub-40 fit check lives here at the deterministic render seam.
    let rows = quota(json!([
        {"provider": "test", "credential": "work", "windows": [
            {"name": "weekly quota window with a long name", "percent_used": 42.0,
                "resets_at": NOW_MS + 190 * 60_000},
        ]},
    ]));
    let frame = frame(&rows, NOTICE_AT, false, List::default(), 36, NOW_MS);
    let area = ratatui::layout::Rect::new(0, 0, 36, 6);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let mut targets = Vec::new();
    crate::swapped::render_with_view(&frame, None, area, &mut buf, &mut targets);
    let mut drawn = String::new();
    for x in 0..36 {
        drawn.push_str(buf[(x, 3)].symbol());
    }
    assert!(drawn.contains('…'), "{drawn:?}");
    assert!(!drawn.contains("resets in"), "{drawn:?}");
    assert!(
        drawn.contains("58% left") || !drawn.contains("58%"),
        "{drawn:?}"
    );
    assert_eq!(
        drawn.chars().filter(|ch| *ch == '▆').count(),
        24,
        "{drawn:?}"
    );
}

#[test]
fn a_past_reset_time_reads_zero_minutes_not_negative() {
    let rows = quota(json!([
        {"provider": "codex", "credential": "default", "windows": [
            {"name": "weekly", "percent_used": 38.0,
                "resets_at": NOW_MS - 60_000},
        ]},
    ]));
    let lines = text(&show(&rows, false));
    assert!(
        lines.iter().any(|line| line.contains("resets in 0m")),
        "{lines:?}"
    );
}

#[test]
fn pace_eta_is_not_shown_at_or_after_the_reset() {
    let window_ms = 235_000_129_725_144_937;
    let remaining_ms = 18_490_041_960_078_797;
    let time_left = remaining_ms as f64 / window_ms as f64 * 100.0;
    let remaining = f64::from_bits(time_left.to_bits() - 1);
    let eta_ms = remaining / (100.0 - remaining) * (window_ms - remaining_ms) as f64;
    assert!(remaining < time_left);
    assert_eq!(eta_ms, remaining_ms as f64);
    let (_, equal_eta, _) = pace_at(remaining, window_ms, remaining_ms);
    assert!(equal_eta.contains("over pace"), "{equal_eta}");
    assert!(!equal_eta.contains("out in"), "{equal_eta}");

    let window_ms = 793_089_049_989_726_771;
    let remaining_ms = 707_689_609_659_131_866;
    let time_left = remaining_ms as f64 / window_ms as f64 * 100.0;
    let remaining = f64::from_bits(time_left.to_bits() - 1);
    let eta_ms = remaining / (100.0 - remaining) * (window_ms - remaining_ms) as f64;
    assert!(remaining < time_left);
    assert!(eta_ms > remaining_ms as f64);
    let (_, late_eta, _) = pace_at(remaining, window_ms, remaining_ms);
    assert!(late_eta.contains("over pace"), "{late_eta}");
    assert!(!late_eta.contains("out in"), "{late_eta}");
}

#[test]
fn pace_annotation_uses_error_only_below_ten_percent_remaining() {
    for (used, expected) in [
        (89.9, Ink::Role(Role::Warning)),
        (90.0, Ink::Role(Role::Warning)),
        (90.1, Ink::Role(Role::Error)),
    ] {
        let frame = timed_frame(used, Some(1_000_000), Some(NOW_MS + 500_000), 160);
        let row = frame_row(&frame, "weekly");
        let annotation = row
            .iter()
            .find(|(text, _, _)| text.contains("over pace"))
            .unwrap();
        assert_eq!(annotation.2, expected, "{used}% used: {}", joined(row));
    }
}

#[test]
fn bar_cells_separate_filled_cells_from_the_track_at_the_boundary() {
    let row = super::bar_row(50.0, None, 4);
    assert_eq!(
        styled_chars(&row),
        [
            ('▆', Ink::Role(Role::Accent)),
            ('▆', Ink::Role(Role::Accent)),
            ('▆', Ink::Role(Role::Rule)),
            ('▆', Ink::Role(Role::Rule)),
        ]
    );
}

#[test]
fn window_line_width_counts_cells_spaces_and_wide_annotations() {
    let annotation = vec![
        super::cell(" · pace".to_owned(), Ink::Plain),
        super::cell(" · reason".to_owned(), Ink::Muted),
    ];
    assert_eq!(super::cells_width(&annotation), 16);
    assert_eq!(super::window_line_width(0, 0, None, None, None, false), 0);
    assert_eq!(super::window_line_width(1, 0, None, None, None, false), 2);
    assert_eq!(
        super::window_line_width(
            3,
            24,
            Some("50% left"),
            Some("resets in 1m"),
            Some(&annotation),
            false,
        ),
        68
    );
    assert_eq!(
        super::window_line_width(
            3,
            24,
            Some("50% left"),
            Some("resets in 1m"),
            Some(&annotation),
            true,
        ),
        52
    );
}

#[test]
fn pace_annotations_move_to_a_second_row_below_eighty_columns() {
    let narrow = timed_frame(50.0, Some(1_000_000), Some(NOW_MS + 500_000), 79);
    let narrow_window = frame_row(&narrow, "weekly");
    assert!(!joined(narrow_window).contains("under pace"));
    assert!(
        narrow
            .rows
            .iter()
            .any(|row| joined(row).contains("under pace"))
    );
    assert_eq!(narrow.rows.len(), 3);

    let wide = timed_frame(50.0, Some(1_000_000), Some(NOW_MS + 500_000), 80);
    let wide_window = frame_row(&wide, "weekly");
    assert!(joined(wide_window).contains("under pace"));
    assert_eq!(wide.rows.len(), 2);
}

#[test]
fn a_reset_fits_at_the_exact_line_width_after_name_truncation() {
    let frame = named_frame(
        "abcdefghijklmnopqrstu",
        50.0,
        None,
        Some(NOW_MS + 60_000),
        73,
    );
    let row = frame_row(&frame, "abcdef");
    assert!(joined(row).contains("resets in 1m"), "{}", joined(row));
}

#[test]
fn the_figure_fits_when_it_uses_the_last_body_cell() {
    let frame = named_frame(&"x".repeat(33), 50.0, None, None, 72);
    let row = frame_row(&frame, "xxx");
    assert!(joined(row).contains("50% left"), "{}", joined(row));
}

#[test]
fn unreachable_reason_omits_empty_text_and_keeps_nonempty_text() {
    let rows = quota(json!([
        {"provider": "empty", "credential": "work", "unreachable": true, "reason": ""},
        {"provider": "failed", "credential": "work", "unreachable": true,
            "reason": "network failed"},
    ]));
    let frame = show(&rows, false);
    let empty = frame_row(&frame, "unreachable");
    assert_eq!(joined(empty), "unreachable");
    assert_eq!(empty[0].2, Ink::Role(Role::Error));
    let reason = frame
        .rows
        .iter()
        .find(|row| joined(row).contains("network failed"))
        .unwrap();
    assert_eq!(joined(reason), "unreachable · network failed");
    assert_eq!(reason[0].2, Ink::Role(Role::Error));
    assert_eq!(reason[1].2, Ink::Muted);
}
