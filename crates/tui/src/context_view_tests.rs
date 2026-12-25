//! Tests for the context breakdown's fold, estimates, bar and frame
//! (`docs/tui.md`, "Swapped views").

use super::{Category, Compaction, ContextFold, LARGEST_SHOWN, Page, Sized, bar, categories};
use crate::mouse::TargetId;
use crate::swapped::{Ink, List, Spot, render};
use crate::theme::Role;
use contract::Envelope;
use contract::events::EventKind;
use contract::{ActionId, SessionId};
use diag::{Rate, RateFold};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::{Value, json};

fn envelope(kind: &str, action: Option<&str>, payload: Value) -> Envelope {
    {
        crate::app::testkit::envelope_with_metadata(
            EventKind::from_name(kind),
            SessionId("s_1".to_owned()),
            0,
            None,
            action.map(|id| ActionId(id.to_owned())),
            None,
            payload.as_object().cloned().unwrap_or_default(),
        )
    }
}

fn preamble(system: &str, tools: Vec<Value>, trigger: Option<u64>) -> Envelope {
    let mut payload = json!({
        "reason": "start", "model": "model/m", "context_window": 100,
        "system_prompt": system, "tools": tools,
        "tool_choice": "auto", "cache_lifetime": "5m",
    });
    if let Some(trigger) = trigger {
        payload["trigger_at"] = json!(trigger);
    }
    envelope("preamble_built", None, payload)
}

fn tool(name: &str, definition: Value, deferred: bool) -> Value {
    json!({"name": name, "definition": definition, "deferred": deferred})
}

fn requested(action: &str, name: &str) -> Envelope {
    envelope(
        "tool_call_requested",
        Some(action),
        json!({"name": name, "arguments": {}}),
    )
}

fn completed(action: Option<&str>, content: Vec<Value>) -> Envelope {
    envelope(
        "tool_call_completed",
        action,
        json!({"status": "completed", "content": content}),
    )
}

fn text_part(text: String) -> Value {
    json!({"type": "text", "text": text})
}

fn rate() -> Rate {
    let mut fold = RateFold::default();
    fold.fold(&envelope(
        "preamble_built",
        None,
        json!({"model": "model/m"}),
    ));
    fold.fold(&envelope(
        "assistant_message_started",
        Some("rate-action"),
        json!({}),
    ));
    fold.fold(&envelope(
        "usage_recorded",
        Some("rate-action"),
        json!({
            "generation_id": "g_1", "model": "model/m",
            "tokens": {"input": 1, "cache_read": 0, "cache_write": {}, "output": 0},
            "input_bytes": 1, "cost": 0.0,
        }),
    ));
    fold.rate()
}

fn fold_with_sizes(system: usize, tool_definition_bytes: usize, results: usize) -> ContextFold {
    let mut fold = ContextFold::default();
    fold.fold(&preamble(&"s".repeat(system), Vec::new(), Some(80)));
    // Use the fold's byte totals directly here so the category cap cases do
    // not depend on JSON object formatting.
    fold.system = u64::try_from(system).unwrap();
    fold.tools = u64::try_from(tool_definition_bytes).unwrap();
    fold.results = u64::try_from(results).unwrap();
    fold
}

/// The page with every body row filled.
fn frame(
    fold: &ContextFold,
    rate: Rate,
    sized: Option<Sized>,
    list: List,
    width: u16,
) -> crate::swapped::Frame {
    super::frame(fold, rate, sized, list, width, usize::MAX)
}

fn row(frame: &crate::swapped::Frame, prefix: &str) -> Option<String> {
    frame.rows.iter().find_map(|row| {
        let text = row
            .iter()
            .map(|(text, _, _)| text.as_str())
            .collect::<String>();
        text.starts_with(prefix).then_some(text)
    })
}

fn text(fold: &ContextFold, rate: Rate, sized: Option<Sized>, width: u16) -> String {
    let frame = frame(fold, rate, sized, List::default(), width);
    frame
        .rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|(text, _, _)| text.as_str())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_doc_numbers_draw_bold_sizes_a_role_bar_and_an_attention_label() {
    // 268,000 of a 1,000,000 window with the compaction at 400,000: the
    // bar spans to the compaction point, so the marker sits on its end.
    let fold = fold_with_sizes(100_000, 50_000, 118_000);
    let sized = Sized {
        total: 268_000,
        window: 1_000_000,
        trigger: Compaction::At(400_000),
    };
    let frame = frame(&fold, rate(), Some(sized), List::default(), 80);
    // The body is indented two columns: "268k tokens" bold, then the
    // percentage and automatic-compaction text dim; the bar leaves the indent's two columns.
    assert_eq!(
        frame.rows[0][1],
        ("268k tokens".to_owned(), None, Ink::Heading)
    );
    assert_eq!(
        frame.rows[0][2],
        (" · 26% of the 1M window".to_owned(), None, Ink::Muted)
    );
    assert_eq!(
        frame.rows[0][3],
        (
            " · automatic compaction at 400k".to_owned(),
            None,
            Ink::Muted
        )
    );
    // One █ run per non-empty category in its role, ▁ for the rest,
    // one │ in attention on the last cell.
    let runs: Vec<(usize, Ink)> = frame.rows[1]
        .iter()
        .skip(1)
        .map(|(text, _, ink)| (text.chars().count(), *ink))
        .collect();
    assert_eq!(
        runs,
        [
            (18, Ink::Role(Role::Accent)),
            (9, Ink::Role(Role::Info)),
            (22, Ink::Role(Role::Error)),
            (24, Ink::Role(Role::Rule)),
            (1, Ink::Role(Role::Attention)),
        ]
    );
    let bar: String = frame.rows[1]
        .iter()
        .map(|(text, _, _)| text.as_str())
        .collect();
    assert_eq!(
        bar,
        format!(
            "  {}{}{}{}│",
            "█".repeat(18),
            "█".repeat(9),
            "█".repeat(22),
            "▁".repeat(24)
        )
    );
    // The label ends under the marker, in attention.
    assert_eq!(
        frame.rows[2]
            .iter()
            .map(|(text, _, _)| text.as_str())
            .collect::<String>(),
        format!("{}compaction 400k", " ".repeat(61))
    );
    assert_eq!(
        frame.rows[2].last(),
        Some(&(
            "compaction 400k".to_owned(),
            None,
            Ink::Role(Role::Attention)
        ))
    );
    // One row per category: the mark in its colour, the padded name,
    // the size and its share dim.
    let categories: Vec<String> = frame.rows[3..7]
        .iter()
        .map(|row| {
            row.iter()
                .map(|(text, _, _)| text.as_str())
                .collect::<String>()
        })
        .collect();
    assert_eq!(
        categories,
        [
            format!("  ■ {:<20}~100k 37%", "system prompt"),
            format!("  ■ {:<20}~50k 18%", "tool definitions"),
            format!("  ■ {:<20}~118k 44%", "tool results"),
            format!("  ■ {:<20}~0 0%", "messages"),
        ]
    );
    assert_eq!(frame.rows[3][1].2, Ink::Role(Role::Accent));
    assert_eq!(frame.rows[4][1].2, Ink::Role(Role::Info));
    assert_eq!(frame.rows[5][1].2, Ink::Role(Role::Error));
    assert_eq!(frame.rows[6][1].2, Ink::Role(Role::Text));
    assert_eq!(frame.rows[3][3].2, Ink::Muted);
    // Then the bold largest heading.
    assert_eq!(
        frame.rows[7][1],
        ("Largest tool results".to_owned(), None, Ink::Heading)
    );
}

#[test]
fn categories_sum_to_the_total_with_messages_as_the_remainder() {
    let fold = fold_with_sizes(4, 5, 6);
    assert_eq!(
        categories(&fold, rate(), 20),
        Some([
            (Category::SystemPrompt, 4),
            (Category::ToolDefinitions, 5),
            (Category::ToolResults, 6),
            (Category::Messages, 5),
        ])
    );
}

#[test]
fn system_estimate_past_the_total_is_capped_and_leaves_no_other_tokens() {
    let fold = fold_with_sizes(12, 5, 6);
    assert_eq!(
        categories(&fold, rate(), 5),
        Some([
            (Category::SystemPrompt, 5),
            (Category::ToolDefinitions, 0),
            (Category::ToolResults, 0),
            (Category::Messages, 0),
        ])
    );
}

#[test]
fn tool_estimate_past_the_remainder_is_capped_before_results() {
    let fold = fold_with_sizes(3, 10, 5);
    assert_eq!(
        categories(&fold, rate(), 8),
        Some([
            (Category::SystemPrompt, 3),
            (Category::ToolDefinitions, 5),
            (Category::ToolResults, 0),
            (Category::Messages, 0),
        ])
    );
}

#[test]
fn result_estimate_past_the_remainder_is_capped_before_messages() {
    let fold = fold_with_sizes(3, 2, 10);
    assert_eq!(
        categories(&fold, rate(), 8),
        Some([
            (Category::SystemPrompt, 3),
            (Category::ToolDefinitions, 2),
            (Category::ToolResults, 3),
            (Category::Messages, 0),
        ])
    );
}

#[test]
fn categories_are_absent_until_a_rate_is_available() {
    let fold = fold_with_sizes(4, 5, 6);
    assert_eq!(categories(&fold, Rate::default(), 20), None);
}

#[test]
fn categories_are_absent_without_a_preamble_even_with_a_rate() {
    // A continuation with no `preamble_built` of its own (see #3756):
    // once its prompt supplies a rate, the empty fold's unknown sizes
    // must not render as zero-valued categories.
    let fold = ContextFold::default();
    assert_eq!(categories(&fold, rate(), 20), None);
    let sized = Some(Sized {
        total: 20,
        window: 100,
        trigger: Compaction::Unknown,
    });
    let shown = text(&fold, rate(), sized, 80);
    assert!(!shown.contains("system prompt"), "{shown}");
    assert!(!shown.contains("tool definitions"), "{shown}");
    // No category row draws: each one starts with its "■ " glyph, which
    // the "Largest tool results" heading never carries.
    assert!(!shown.contains("■ "), "{shown}");
}

#[test]
fn an_empty_preamble_draws_known_zero_categories() {
    // The other side of the unknown-sizes gate: a `preamble_built`
    // with empty sizes is known zero, so the breakdown still draws.
    let mut fold = ContextFold::default();
    fold.fold(&envelope(
        "preamble_built",
        None,
        json!({"model": "model/m"}),
    ));
    let sized = Some(Sized {
        total: 20,
        window: 100,
        trigger: Compaction::Off,
    });
    let shown = text(&fold, rate(), sized, 80);
    assert!(shown.contains("system prompt"), "{shown}");
    assert!(shown.contains("automatic compaction off"), "{shown}");
}

#[test]
fn preamble_sizes_use_utf8_bytes_and_only_non_deferred_definitions() {
    let mut fold = ContextFold::default();
    fold.fold(&preamble(
        "é",
        vec![
            tool("read", json!({"a": 1}), false),
            tool("deferred", json!({"b": 2}), true),
        ],
        Some(80),
    ));
    assert_eq!(fold.system, 2);
    assert_eq!(fold.tools, 7);
}

#[test]
fn a_zero_width_bar_is_empty() {
    assert!(bar(&[], 100, None, 0).is_empty());
}

#[test]
fn a_total_past_the_window_fills_every_cell() {
    let fill = [(Category::Messages, 5)];
    assert_eq!(bar(&fill, 3, None, 4), [("████".to_owned(), Role::Text)]);
}

#[test]
fn a_zero_total_leaves_every_cell_free() {
    let fill = [(Category::Messages, 0)];
    assert_eq!(bar(&fill, 100, None, 4), [("▁▁▁▁".to_owned(), Role::Rule)]);
}

#[test]
fn a_zero_window_draws_no_bar_or_marker() {
    let fill = [(Category::Messages, 100)];
    assert!(bar(&fill, 0, Some(50), 4).is_empty());
}

#[test]
fn the_compaction_marker_uses_the_trigger_cell() {
    let fill = [(Category::Messages, 100)];
    assert_eq!(
        bar(&fill, 100, Some(25), 8),
        [
            ("██".to_owned(), Role::Text),
            ("│".to_owned(), Role::Attention),
            ("█████".to_owned(), Role::Text),
        ]
    );
}

#[test]
fn a_trigger_past_the_window_marks_the_last_cell() {
    let fill = [(Category::Messages, 100)];
    assert_eq!(
        bar(&fill, 4, Some(5), 3),
        [
            ("██".to_owned(), Role::Text),
            ("│".to_owned(), Role::Attention),
        ]
    );
}

#[test]
fn no_trigger_draws_no_compaction_marker() {
    let fill = [(Category::Messages, 50)];
    assert_eq!(
        bar(&fill, 100, None, 4),
        [("██".to_owned(), Role::Text), ("▁▁".to_owned(), Role::Rule),]
    );
}

#[test]
fn a_nonzero_category_keeps_one_cell() {
    // Too small to round to a cell still draws one, so every
    // non-empty category keeps its run.
    let fill = [(Category::SystemPrompt, 1), (Category::Messages, 1000)];
    assert_eq!(
        bar(&fill, 140_000, None, 80),
        [
            ("█".to_owned(), Role::Accent),
            ("█".to_owned(), Role::Text),
            ("▁".repeat(78), Role::Rule),
        ]
    );
}

#[test]
fn a_category_boundary_on_a_cell_edge_ends_before_the_next_cell() {
    let fill = [
        (Category::SystemPrompt, 1),
        (Category::ToolDefinitions, 3),
        (Category::ToolResults, 0),
        (Category::Messages, 0),
    ];
    assert_eq!(
        bar(&fill, 4, None, 4),
        [
            ("█".to_owned(), Role::Accent),
            ("███".to_owned(), Role::Info),
        ]
    );
}

#[test]
fn largest_results_show_five_largest_and_keep_arrival_order_for_ties() {
    let mut fold = ContextFold::default();
    for (at, bytes) in [10, 9, 8, 7, 6, 11, 11].into_iter().enumerate() {
        let action = format!("a{at}");
        fold.fold(&requested(&action, &format!("tool-{at}")));
        fold.fold(&completed(
            Some(&action),
            vec![text_part("x".repeat(bytes))],
        ));
    }
    assert_eq!(LARGEST_SHOWN, 5);
    let shown = text(
        &fold,
        Rate::default(),
        Some(Sized {
            total: 100,
            window: 100,
            trigger: Compaction::At(80),
        }),
        80,
    );
    let positions: Vec<usize> = ["tool-5", "tool-6", "tool-0", "tool-1", "tool-2"]
        .iter()
        .map(|tool| shown.find(tool).expect("largest tool is shown"))
        .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(!shown.contains("tool-3"));
    assert!(!shown.contains("tool-4"));
}

#[test]
fn tool_results_page_shows_every_post_compaction_result_by_size_and_content() {
    let mut fold = ContextFold::default();
    fold.fold(&requested("old", "old-tool"));
    fold.fold(&completed(
        Some("old"),
        vec![text_part("before".to_owned())],
    ));
    fold.fold(&envelope(
        "compaction_completed",
        None,
        json!({"outcome": "completed"}),
    ));
    for (action, name, content) in [
        (
            "first-large",
            "first-large",
            vec![text_part("x".repeat(10))],
        ),
        ("small", "small", vec![text_part("s".to_owned())]),
        ("tie-first", "tie-first", vec![text_part("t".repeat(6))]),
        (
            "second-large",
            "second-large",
            vec![
                text_part("y".repeat(10)),
                json!({"type": "image", "path": "i.png"}),
            ],
        ),
        ("empty", "empty", Vec::new()),
        ("tie-second", "tie-second", vec![text_part("u".repeat(6))]),
    ] {
        fold.fold(&requested(action, name));
        fold.fold(&completed(Some(action), content));
    }
    fold.page = Page::ToolResults;

    let shown = text(&fold, Rate::default(), None, 80);
    let positions: Vec<usize> = [
        "first-large",
        "second-large",
        "tie-first",
        "tie-second",
        "small",
        "empty",
    ]
    .iter()
    .map(|name| shown.find(name).expect("result row is visible"))
    .collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "{shown}"
    );
    assert!(!shown.contains("old-tool"), "{shown}");
    assert!(shown.contains("[image]"), "{shown}");
    assert!(shown.contains("(empty)"), "{shown}");
}

#[test]
fn paging_residency_paging_traffic_stays_below_a_third_of_baseline() {
    let mut fold = ContextFold::default();
    for line in crate::paging_session(1).lines() {
        let event: Envelope = serde_json::from_str(line).expect("paging event parses");
        fold.fold(&event);
    }

    assert_eq!(
        std::mem::size_of::<super::Largest>(),
        std::mem::size_of::<(String, String, Option<String>, u64)>(),
        "largest entries keep only their metadata"
    );
    let plain_sizes: Vec<usize> = fold
        .results_history
        .iter()
        .filter_map(|result| match &result.content {
            super::StoredContent::Plain(content) => Some(
                serde_json::to_vec(content)
                    .expect("plain result content serializes")
                    .len(),
            ),
            super::StoredContent::Compressed(..) | super::StoredContent::Empty => None,
        })
        .collect();
    assert!(
        !plain_sizes.is_empty(),
        "the paging fixture exercises the compression floor"
    );
    assert!(
        plain_sizes.iter().all(|bytes| *bytes < 1_024),
        "plain paging content must be below the floor: {plain_sizes:?}"
    );
    fold.page = Page::ToolResults;
    drop(frame(&fold, Rate::default(), None, List::default(), 160));

    let resident_bytes: usize = fold
        .results_history
        .iter()
        .map(|result| {
            result
                .content
                .resident_bytes()
                .expect("stored content has a resident size")
        })
        .sum();
    assert!(
        resident_bytes <= 3_235_447 / 3,
        "all resident result content uses {resident_bytes} bytes"
    );
}

#[test]
fn paging_residency_slot_history_keeps_content_parts_unchanged() {
    let mut fold = ContextFold::default();
    fold.fold(&requested("a1", "read"));
    fold.fold(&completed(
        Some("a1"),
        vec![
            text_part("alpha".to_owned()),
            json!({"type": "image", "path": "image.png"}),
        ],
    ));
    fold.fold(&requested("a2", "empty"));
    fold.fold(&completed(Some("a2"), Vec::new()));

    assert!(
        matches!(
            &fold.results_history[0].content,
            super::StoredContent::Plain(_)
        ),
        "sub-floor result content stays plain"
    );
    assert_eq!(
        fold.results_history[1].content.resident_bytes(),
        Some(0),
        "empty result content needs no resident bytes"
    );

    let actual = serde_json::to_vec(&fold.slot_value()).expect("slot value encodes");
    let expected = serde_json::to_vec(&json!({
        "preamble": false,
        "system_prompt": null,
        "tool_definitions": [],
        "system": 0,
        "tools": 0,
        "results": 5,
        "results_history": [{
            "tool": "read",
            "summary": "",
            "action": "a1",
            "content": [
                {"type": "text", "text": "alpha"},
                {"type": "image", "path": "image.png"}
            ],
            "bytes": 5
        }, {
            "tool": "empty",
            "summary": "",
            "action": "a2",
            "content": [],
            "bytes": 0
        }],
        "largest": [{
            "tool": "read",
            "summary": "",
            "action": "a1",
            "bytes": 5
        }, {
            "tool": "empty",
            "summary": "",
            "action": "a2",
            "bytes": 0
        }],
        "names": {},
        "summaries": {},
        "forked": false
    }))
    .expect("expected slot value encodes");
    assert_eq!(actual, expected);

    fold.results_history[0].content = super::StoredContent::Plain(vec![
        text_part("alpha".to_owned()),
        json!({"type": "image", "path": "image.png"}),
    ]);
    assert_eq!(
        serde_json::to_vec(&fold.slot_value()).expect("plain slot value encodes"),
        expected,
        "plain fallback content keeps the slot bytes unchanged"
    );
}

#[test]
fn deferred_tool_definition_marker_uses_muted_ink() {
    let mut fold = ContextFold::default();
    fold.fold(&preamble(
        "prompt",
        vec![tool("deferred-tool", json!({"type": "object"}), true)],
        Some(80),
    ));
    fold.page = Page::ToolDefinitions;
    let frame = frame(&fold, rate(), None, List::default(), 80);

    let deferred = frame
        .rows
        .iter()
        .flatten()
        .find(|(text, _, _)| text == "deferred")
        .expect("deferred marker");
    assert_eq!(deferred.2, Ink::Muted);
}

#[test]
fn result_rows_are_actionable_only_when_the_call_was_observed() {
    let mut fold = ContextFold::default();
    fold.fold(&requested("known", "read"));
    fold.fold(&completed(
        Some("known"),
        vec![text_part("output".to_owned())],
    ));
    fold.fold(&completed(
        Some("unknown"),
        vec![text_part("orphan".to_owned())],
    ));
    fold.page = Page::ToolResults;

    let frame = frame(&fold, Rate::default(), None, List::default().blur(), 80);
    let result_row = |name: &str| {
        frame
            .rows
            .iter()
            .position(|row| {
                row.iter()
                    .map(|(text, _, _)| text.as_str())
                    .collect::<String>()
                    .contains(name)
            })
            .expect("result row")
    };
    let known = result_row("read");
    let unknown = result_row("tool");
    assert_eq!(
        frame.rows[known].iter().find_map(|(_, spot, _)| *spot),
        Some(Spot::Row(known))
    );
    assert!(
        frame.rows[unknown]
            .iter()
            .all(|(_, spot, _)| spot.is_none())
    );
    assert_eq!(frame.footer, "↑↓/PgUp/PgDn move · Esc back");

    let mut list = List::default();
    list.select(known, frame.rows.len(), frame.rows.len());
    assert_eq!(
        super::frame(&fold, Rate::default(), None, list, 80, usize::MAX).footer,
        "↑↓/PgUp/PgDn move · Enter/Space open · Esc back"
    );
    list.select(unknown, frame.rows.len(), frame.rows.len());
    let unknown_frame = super::frame(&fold, Rate::default(), None, list, 80, usize::MAX);
    assert_eq!(
        unknown_frame.footer, "↑↓/PgUp/PgDn move · Esc back",
        "{:?}",
        unknown_frame.rows
    );
}

#[test]
fn a_completed_compaction_clears_tool_results_and_the_largest_list() {
    let mut fold = ContextFold::default();
    fold.fold(&requested("a1", "read"));
    fold.fold(&completed(Some("a1"), vec![text_part("result".to_owned())]));
    fold.fold(&envelope(
        "compaction_completed",
        None,
        json!({"outcome": "completed"}),
    ));
    assert_eq!(fold.results, 0);
    assert!(fold.results_history.is_empty());
    assert!(fold.largest.is_empty());
}

#[test]
fn failed_and_cancelled_compactions_keep_tool_results_and_the_largest_list() {
    for outcome in ["failed", "cancelled"] {
        let mut fold = ContextFold::default();
        fold.fold(&requested("a1", "read"));
        fold.fold(&completed(Some("a1"), vec![text_part("result".to_owned())]));
        fold.fold(&envelope(
            "compaction_completed",
            None,
            json!({"outcome": outcome}),
        ));
        assert_eq!(fold.results, 6, "{outcome}");
        assert_eq!(fold.results_history.len(), 1, "{outcome}");
        assert_eq!(fold.largest.len(), 1, "{outcome}");
    }
}

#[test]
fn result_names_come_from_the_request_and_unseen_requests_are_tools() {
    let mut fold = ContextFold::default();
    fold.fold(&requested("known", "read"));
    fold.fold(&completed(
        Some("known"),
        vec![text_part("first".to_owned())],
    ));
    fold.fold(&completed(
        Some("unseen"),
        vec![text_part("second".to_owned())],
    ));
    let shown = text(
        &fold,
        Rate::default(),
        Some(Sized {
            total: 100,
            window: 100,
            trigger: Compaction::Unknown,
        }),
        80,
    );
    assert!(shown.contains("read  5 bytes"));
    assert!(shown.contains("tool  6 bytes"));
}

#[test]
fn image_parts_add_no_bytes_to_tool_results() {
    let mut fold = ContextFold::default();
    fold.fold(&completed(
        None,
        vec![
            text_part("abc".to_owned()),
            json!({"type": "image", "path": "artifacts/i.png", "mime_type": "image/png",
                "width": 20, "height": 20}),
        ],
    ));
    assert_eq!(fold.results, 3);
}

#[test]
fn no_preamble_or_context_total_says_when_context_appears() {
    let no_preamble = ContextFold::default();
    let mut with_preamble = ContextFold::default();
    with_preamble.fold(&preamble("system", Vec::new(), Some(80)));
    for fold in [&no_preamble, &with_preamble] {
        let frame = frame(fold, Rate::default(), None, List::default(), 80);
        assert_eq!(
            frame.rows,
            [vec![
                ("  ".to_owned(), None, Ink::Plain),
                (
                    "The context shows after the session's first request.".to_owned(),
                    None,
                    Ink::Muted
                )
            ]]
        );
    }
}

#[test]
fn without_a_rate_the_view_draws_one_fill_and_says_when_to_break_down() {
    let mut fold = fold_with_sizes(4, 5, 6);
    fold.fold(&requested("a1", "read"));
    fold.fold(&completed(Some("a1"), vec![text_part("123456".to_owned())]));
    let frame = frame(
        &fold,
        Rate::default(),
        Some(Sized {
            total: 20,
            window: 100,
            trigger: Compaction::At(80),
        }),
        List::default(),
        12,
    );
    assert!(row(&frame, "  20 tokens").is_some());
    assert_eq!(
        frame
            .rows
            .iter()
            .find(|row| row.iter().any(|(_, _, ink)| matches!(ink, Ink::Role(_))))
            .map(|row| row
                .iter()
                .map(|(text, _, _)| text.as_str())
                .collect::<String>()),
        Some("  █▁▁▁▁│".to_owned())
    );
    assert_eq!(frame.below, ["Breakdown after a request without images."]);
    assert!(
        text(
            &fold,
            Rate::default(),
            Some(Sized {
                total: 20,
                window: 100,
                trigger: Compaction::At(80),
            }),
            80
        )
        .contains("6 bytes")
    );
}

#[test]
fn with_a_rate_the_view_shows_each_category_and_sizes_results_in_tokens() {
    let mut fold = fold_with_sizes(4, 5, 6);
    fold.fold(&requested("a1", "read"));
    fold.fold(&completed(Some("a1"), vec![text_part("123456".to_owned())]));
    let frame = frame(
        &fold,
        rate(),
        Some(Sized {
            total: 20,
            window: 100,
            trigger: Compaction::At(80),
        }),
        List::default(),
        80,
    );
    let shown = text(
        &fold,
        rate(),
        Some(Sized {
            total: 20,
            window: 100,
            trigger: Compaction::At(80),
        }),
        80,
    );
    for category in [
        "system prompt",
        "tool definitions",
        "tool results",
        "messages",
    ] {
        assert!(shown.contains(category), "{shown}");
    }
    assert!(shown.contains("~4 20%"), "{shown}");
    assert!(shown.contains("~5 25%"), "{shown}");
    assert!(shown.contains("~11 55%"), "{shown}");
    assert!(shown.contains("read  ~6 tokens"), "{shown}");
    assert_eq!(frame.title, "Context");
    assert_eq!(frame.command, "/context");
    assert_eq!(frame.footer, "↑↓/PgUp/PgDn move · Esc close");
    assert_eq!(
        frame.below,
        ["Sizes are approximate: bytes at the session's own tokens-per-byte rate."]
    );
}

#[test]
fn tool_results_draw_in_error() {
    // The only coverage of the tool-result `error` colour: no pty case
    // can reach it, because the scripted provider reports no rate.
    let fold = fold_with_sizes(4, 5, 6);
    let frame = frame(
        &fold,
        rate(),
        Some(Sized {
            total: 20,
            window: 100,
            trigger: Compaction::At(80),
        }),
        List::default(),
        80,
    );
    let results = frame
        .rows
        .iter()
        .find(|row| {
            row.iter()
                .map(|(text, _, _)| text.as_str())
                .collect::<String>()
                .contains("tool results")
        })
        .expect("the tool results row");
    assert_eq!(results[1], ("■ ".to_owned(), None, Ink::Role(Role::Error)));
}

#[test]
fn a_missing_trigger_says_automatic_compaction_is_off() {
    let fold = fold_with_sizes(4, 5, 6);
    let shown = text(
        &fold,
        rate(),
        Some(Sized {
            total: 20,
            window: 100,
            trigger: Compaction::Off,
        }),
        80,
    );
    assert!(shown.contains("automatic compaction off"));
    assert!(!shown.contains("compaction at"));
}

#[test]
fn context_over_window_notice_appears_only_above_the_window() {
    let fold = ContextFold::default();
    let area = Rect::new(0, 0, 120, 24);
    let segment = " · over the window";
    let compaction = " · automatic compaction at 90";
    for (total, notice) in [(99, false), (100, false), (101, true)] {
        let view = frame(
            &fold,
            Rate::default(),
            Some(Sized {
                total,
                window: 100,
                trigger: Compaction::At(90),
            }),
            List::default(),
            area.width,
        );
        let mut buffer = Buffer::empty(area);
        render(&view, area, &mut buffer, &mut Vec::new());
        let shown = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        let (y, line) = shown
            .iter()
            .enumerate()
            .find(|(_, line)| line.contains(&format!("{total}% of the 100 window")))
            .expect("context percentage on the screen");
        assert_eq!(line.contains(segment), notice, "{line}");
        let assert_color = |span: &str, role: Role| {
            let start = line.find(span).expect("context segment");
            let x = u16::try_from(line[..start].chars().count()).unwrap();
            assert_eq!(
                line.chars()
                    .skip(usize::from(x))
                    .take(span.chars().count())
                    .collect::<String>(),
                span
            );
            for offset in 0..u16::try_from(span.chars().count()).unwrap() {
                assert_eq!(
                    buffer[(x + offset, u16::try_from(y).unwrap())].fg,
                    role.color(),
                    "{span} cell {offset}"
                );
            }
        };
        assert_color(&format!(" · {total}% of the 100 window"), Role::Muted);
        assert_color(compaction, Role::Muted);
        if notice {
            let percentage_start = line
                .find(&format!(" · {total}% of the 100 window"))
                .expect("context percentage");
            let segment_start = line.find(segment).expect("over-window segment");
            let compaction_start = line.find(compaction).expect("automatic compaction segment");
            assert!(percentage_start < segment_start && segment_start < compaction_start);
            assert_color(segment, Role::Attention);
        }
    }
}

#[test]
fn an_unknown_compaction_draws_the_window_with_no_marker_and_no_off_row() {
    // A continuation with no `preamble_built` of its own (see #3756):
    // the total draws against the inherited window, with no compaction
    // tail, no marker label and no off row.
    let fold = ContextFold::default();
    let sized = Some(Sized {
        total: 50,
        window: 200,
        trigger: Compaction::Unknown,
    });
    let frame = frame(&fold, Rate::default(), sized, List::default(), 80);
    let shown = text(&fold, Rate::default(), sized, 80);
    assert!(
        shown.contains("50 tokens · 25% of the 200 window"),
        "{shown}"
    );
    // No tail, no marker label and no off row: each carries "compaction "
    // with a trailing word, which the largest-results row never has.
    assert!(!shown.contains("compaction "), "{shown}");
    assert!(
        !shown.contains("The context shows after the session's first request."),
        "{shown}"
    );
    // The bar still draws against the window, and the total alone.
    assert!(shown.contains('█'), "{shown}");
    assert!(!shown.contains("system prompt"), "{shown}");
    assert_eq!(frame.below, ["Breakdown after a request without images."]);
    assert!(shown.contains("none since the last compaction"), "{shown}");
}

#[test]
fn the_bar_row_stays_present_and_row_count_does_not_depend_on_width() {
    let fold = fold_with_sizes(4, 5, 6);
    let sized = Some(Sized {
        total: 20,
        window: 100,
        trigger: Compaction::At(80),
    });
    let zero = frame(&fold, rate(), sized, List::default(), 0);
    let wide = frame(&fold, rate(), sized, List::default(), 80);
    assert_eq!(zero.rows.len(), wide.rows.len());
    assert_eq!(
        zero.rows.get(1).map(|cells| cells
            .iter()
            .map(|(text, _, _)| text.as_str())
            .collect::<String>()),
        Some("  ".to_owned())
    );
    assert!(wide.rows.iter().any(|cells| {
        cells
            .iter()
            .map(|(text, _, _)| text.as_str())
            .collect::<String>()
            .contains('█')
    }));
}

#[test]
fn a_fork_notes_that_inherited_history_counts_under_messages() {
    let mut fold = ContextFold::default();
    fold.fold(&envelope(
        "session_started",
        None,
        json!({"workspace": "/w", "variables": {},
            "forked_from": {"session_id": "s_parent", "seq": 8}}),
    ));
    fold.fold(&preamble("system", Vec::new(), Some(80)));
    let shown = text(
        &fold,
        rate(),
        Some(Sized {
            total: 100,
            window: 100,
            trigger: Compaction::At(80),
        }),
        80,
    );
    assert!(shown.contains("history before the fork counts under messages"));
}

#[test]
fn the_context_view_snapshot_is_rendered_through_the_shared_frame() {
    let mut fold = ContextFold::default();
    fold.fold(&preamble(
        "system prompt",
        vec![tool("read", json!({"type": "object"}), false)],
        Some(80),
    ));
    fold.fold(&requested("a1", "read"));
    fold.fold(&completed(
        Some("a1"),
        vec![text_part("tool result".to_owned())],
    ));
    let view = frame(
        &fold,
        rate(),
        Some(Sized {
            total: 61_234,
            window: 200_000,
            trigger: Compaction::At(140_000),
        }),
        List::default(),
        80,
    );
    assert_eq!(view.footer, "↑↓/PgUp/PgDn move · Esc close");
    assert!(view.footer_action);

    let area = Rect::new(0, 0, 80, 24);
    let mut buffer = Buffer::empty(area);
    let mut targets = Vec::new();
    render(&view, area, &mut buffer, &mut targets);
    let esc_targets: Vec<_> = targets
        .iter()
        .filter(|target| target.id == TargetId::View(Spot::Esc))
        .collect();
    assert_eq!(esc_targets.len(), 1);
    assert_eq!(
        esc_targets.first().map(|target| target.rect),
        Some(Rect::new(20, 23, 9, 1))
    );
    let screen = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n");
    insta::assert_snapshot!("context_80x24", screen);
}

#[test]
fn root_breakdown_actions_exclude_messages_and_the_footer_tracks_the_selection() {
    let fold = fold_with_sizes(4, 5, 6);
    let sized = Some(Sized {
        total: 20,
        window: 100,
        trigger: Compaction::Unknown,
    });
    let initial = frame(&fold, rate(), sized, List::default(), 80);
    let category_at = |name: &str| {
        initial
            .rows
            .iter()
            .position(|row| {
                row.iter()
                    .map(|(text, _, _)| text.as_str())
                    .collect::<String>()
                    .contains(name)
            })
            .expect("category row")
    };
    let action_rows = [
        category_at("system prompt"),
        category_at("tool definitions"),
        category_at("tool results"),
    ];
    for at in action_rows {
        assert_eq!(
            initial.rows[at].iter().find_map(|(_, spot, _)| *spot),
            Some(Spot::Row(at)),
            "action row {at} must map to its visible row"
        );
        let mut list = List::default();
        list.select(at, initial.rows.len(), initial.rows.len());
        assert_eq!(
            frame(&fold, rate(), sized, list, 80).footer,
            "↑↓/PgUp/PgDn move · Enter/Space open · Esc close"
        );
    }
    let messages = category_at("messages");
    assert!(
        initial.rows[messages]
            .iter()
            .all(|(_, spot, _)| spot.is_none())
    );
    let mut list = List::default();
    list.select(messages, initial.rows.len(), initial.rows.len());
    let messages_frame = frame(&fold, rate(), sized, list, 80);
    assert_eq!(messages_frame.footer, "↑↓/PgUp/PgDn move · Esc close");
    assert_eq!(messages_frame.list.selected(), usize::MAX);
}

#[test]
fn largest_shell_results_show_distinct_command_summaries() {
    let mut fold = ContextFold::default();
    for (at, command) in [
        "cargo test -p tui",
        "git status --short",
        "cat crates/tui/Cargo.toml",
        "ls crates/tui/src",
    ]
    .into_iter()
    .enumerate()
    {
        let action = format!("shell-{at}");
        fold.fold(&envelope(
            "tool_call_requested",
            Some(&action),
            json!({"name": "shell", "arguments": {"command": command}}),
        ));
        fold.fold(&completed(
            Some(&action),
            vec![text_part("x".repeat(10 + at))],
        ));
    }
    let shown = text(
        &fold,
        Rate::default(),
        Some(Sized {
            total: 100,
            window: 100,
            trigger: Compaction::Unknown,
        }),
        100,
    );
    for command in [
        "cargo test -p tui",
        "git status --short",
        "cat crates/tui/Cargo.toml",
        "ls crates/tui/src",
    ] {
        assert!(shown.contains(command), "missing {command:?} in {shown}");
    }
}

fn rendered_screen(
    view: &crate::swapped::Frame,
    width: u16,
    height: u16,
) -> (String, Vec<TargetId>) {
    let area = Rect::new(0, 0, width, height);
    let mut buffer = Buffer::empty(area);
    let mut targets = Vec::new();
    render(view, area, &mut buffer, &mut targets);
    let screen = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n");
    (
        screen,
        targets.into_iter().map(|target| target.id).collect(),
    )
}

#[test]
fn tool_definition_groups_classify_owners_on_the_rendered_screen() {
    let mut fold = ContextFold::default();
    fold.fold(&preamble(
        "prompt",
        vec![
            json!({"name": "shell", "registered_by": "builtin", "deferred": false,
                "definition": {"type": "function"}}),
            json!({"name": "mcp__fx__peek", "registered_by": "fx", "deferred": false,
                "definition": {"type": "object"}}),
            json!({"name": "local_tool", "registered_by": "fixture", "deferred": false,
                "definition": {}}),
            json!({"name": "unknown_missing", "deferred": false, "definition": {}}),
            json!({"name": "unknown_empty", "registered_by": "", "deferred": false,
                "definition": {}}),
        ],
        Some(80),
    ));
    fold.page = Page::ToolDefinitions;
    let view = frame(&fold, rate(), None, List::default(), 80);
    let (screen, _) = rendered_screen(&view, 80, 24);
    let headings = ["Built-in", "MCP · fx", "Extension · fixture", "Unknown"];
    let positions: Vec<usize> = headings
        .iter()
        .map(|heading| screen.find(heading).expect("classification heading"))
        .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    let unknown = view
        .rows
        .iter()
        .flatten()
        .find(|(text, _, _)| text == "Unknown")
        .expect("Unknown heading");
    assert_eq!(unknown.2, Ink::Muted);
    assert!(screen.contains("unknown_missing"), "{screen}");
    assert!(screen.contains("unknown_empty"), "{screen}");
    insta::assert_snapshot!("context_definition_owner_groups_80x24", screen);
}

#[test]
fn definition_actions_resolve_to_their_flat_definition_position() {
    let mut fold = ContextFold::default();
    fold.fold(&preamble(
        "prompt",
        vec![
            tool(
                "first",
                json!({"description": "a longer definition"}),
                false,
            ),
            tool("second", json!({"type": "string"}), false),
        ],
        Some(80),
    ));

    assert_eq!(fold.definition_at_action(1), Some(1));
}

#[test]
fn empty_pages_and_equal_size_rows_keep_their_screen_content() {
    let mut fold = ContextFold::default();
    fold.fold(&preamble(
        "",
        vec![
            json!({"name": "first", "registered_by": "builtin", "deferred": false,
                "definition": {"type": "object"}}),
            json!({"name": "second", "registered_by": "builtin", "deferred": false,
                "definition": {"type": "object"}}),
            json!({"name": "empty-definition", "registered_by": "builtin",
                "deferred": false, "definition": {}}),
        ],
        Some(80),
    ));

    fold.page = Page::SystemPrompt;
    let prompt = frame(&fold, rate(), None, List::default(), 80);
    let empty_prompt = prompt
        .rows
        .iter()
        .flatten()
        .find(|(text, _, _)| text == "(empty)")
        .expect("empty prompt placeholder");
    assert_eq!(empty_prompt.2, Ink::Muted);
    let (prompt_screen, _) = rendered_screen(&prompt, 80, 24);
    insta::assert_snapshot!("context_empty_prompt_80x24", prompt_screen);

    fold.page = Page::ToolDefinitions;
    let definitions = frame(&fold, rate(), None, List::default(), 80);
    let definition_row = |name: &str| {
        definitions
            .rows
            .iter()
            .position(|row| {
                row.iter()
                    .map(|(text, _, _)| text.as_str())
                    .collect::<String>()
                    .contains(name)
            })
            .expect("definition row")
    };
    assert!(definition_row("first") < definition_row("second"));

    fold.page = Page::ToolDefinition(2);
    let empty_definition = frame(&fold, rate(), None, List::default(), 80);
    let (definition_screen, _) = rendered_screen(&empty_definition, 80, 24);
    assert!(definition_screen.contains("{}"), "{definition_screen}");
    insta::assert_snapshot!("context_empty_definition_80x24", definition_screen);

    fold.fold(&requested("first-result", "first-result"));
    fold.fold(&completed(
        Some("first-result"),
        vec![text_part("same".to_owned())],
    ));
    fold.fold(&requested("second-result", "second-result"));
    fold.fold(&completed(
        Some("second-result"),
        vec![text_part("same".to_owned())],
    ));
    fold.fold(&completed(Some("empty-result"), Vec::new()));
    fold.fold(&completed(
        Some("image-result"),
        vec![json!({"type": "image", "path": "image.png"})],
    ));
    fold.page = Page::ToolResults;
    let results = frame(&fold, rate(), None, List::default(), 80);
    let result_row = |name: &str| {
        results
            .rows
            .iter()
            .position(|row| {
                row.iter()
                    .map(|(text, _, _)| text.as_str())
                    .collect::<String>()
                    .contains(name)
            })
            .expect("result row")
    };
    assert!(result_row("first-result") < result_row("second-result"));
    for placeholder in ["(empty)", "[image]"] {
        let cell = results
            .rows
            .iter()
            .flatten()
            .find(|(text, _, _)| text == placeholder)
            .expect("muted result placeholder");
        assert_eq!(cell.2, Ink::Muted, "{placeholder}");
    }
    let image_row = results
        .rows
        .iter()
        .find(|row| row.iter().any(|(text, _, _)| text == "[image]"))
        .expect("image placeholder row");
    let image_text = image_row
        .iter()
        .map(|(text, _, _)| text.as_str())
        .collect::<String>();
    assert!(!image_text.contains("bytes"), "{image_text}");
    assert!(!image_text.contains("tokens"), "{image_text}");
    let (results_screen, _) = rendered_screen(&results, 80, 24);
    insta::assert_snapshot!(
        "context_equal_empty_and_non_text_results_80x24",
        results_screen
    );
}

#[test]
fn a_result_without_a_call_has_no_action_target_or_enter_action() {
    let mut fold = ContextFold::default();
    fold.fold(&preamble("prompt", Vec::new(), Some(80)));
    fold.fold(&completed(
        Some("orphan-result"),
        vec![text_part("orphan output".to_owned())],
    ));
    fold.page = Page::ToolResults;
    let view = frame(&fold, rate(), None, List::default(), 80);
    assert_eq!(view.footer, "↑↓/PgUp/PgDn move · Esc back");
    assert!(
        view.rows
            .iter()
            .flatten()
            .all(|(_, spot, _)| spot.is_none())
    );
    let result_row = view
        .rows
        .iter()
        .position(|row| {
            row.iter()
                .map(|(text, _, _)| text.as_str())
                .collect::<String>()
                .contains("tool")
        })
        .expect("orphan result row");
    assert!(
        fold.result_action_at_row(result_row, rate(), None, 80)
            .is_none()
    );
    let (screen, _targets) = rendered_screen(&view, 80, 24);
    assert!(screen.contains("orphan output"), "{screen}");
    assert!(!screen.contains("Enter open"), "{screen}");
    insta::assert_snapshot!("context_result_without_call_80x24", screen);
}

#[test]
fn paging_tool_results_frames_show_compressed_content() {
    let content = format!("compressed result marker {}", "x".repeat(1_400));
    let mut fold = ContextFold::default();
    fold.fold(&requested("large", "read"));
    fold.fold(&completed(Some("large"), vec![text_part(content)]));
    assert!(matches!(
        &fold.results_history[0].content,
        super::StoredContent::Compressed(..)
    ));
    fold.page = Page::ToolResults;

    let first = text(&fold, Rate::default(), None, 160);
    let second = text(&fold, Rate::default(), None, 160);
    assert_eq!(first, second, "redrawing keeps the same result rows");
    assert!(first.contains("compressed result marker"), "{first}");
}

#[test]
fn stored_content_stays_plain_below_the_one_kibibyte_floor() {
    for (serialized_len, expected_plain) in [(1_023_usize, true), (1_024, false), (1_025, false)] {
        let empty = vec![text_part(String::new())];
        let fixed_len = serde_json::to_vec(&empty)
            .expect("empty text result serializes")
            .len();
        let text_len = serialized_len
            .checked_sub(fixed_len)
            .expect("target length includes the JSON wrapper");
        let content = vec![text_part("x".repeat(text_len))];
        assert_eq!(
            serde_json::to_vec(&content)
                .expect("sized result serializes")
                .len(),
            serialized_len,
            "fixture has the exact serialized boundary size"
        );

        let stored = super::StoredContent::compress(content);
        assert_eq!(
            matches!(&stored, super::StoredContent::Plain(_)),
            expected_plain,
            "serialized result length: {serialized_len}"
        );
    }
}

/// Each compressed result is deflated by one shared compressor: building a
/// compressor per result costs more than compressing a small result, and
/// every folded tool result pays it while a session opens.
#[test]
fn storing_results_builds_one_compressor_not_one_per_result() {
    let mut fold = ContextFold::default();
    super::reset_stored_content_encoder_builds();
    for at in 0..5 {
        let action = format!("a{at}");
        fold.fold(&requested(&action, "read"));
        fold.fold(&completed(
            Some(&action),
            vec![text_part(format!("result {at} {}", "x".repeat(1_400)))],
        ));
    }
    assert!(
        fold.results_history
            .iter()
            .all(|result| matches!(&result.content, super::StoredContent::Compressed(..))),
        "every fixture result is above the compression floor"
    );
    assert!(
        super::stored_content_encoder_builds() <= 1,
        "five compressed results built {} compressors",
        super::stored_content_encoder_builds()
    );
}

/// Results that barely compress still round-trip, and the shared compressor
/// carries nothing from one result into the next.
#[test]
fn compressed_results_round_trip_through_the_shared_compressor() {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut noise = |len: usize| -> String {
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                char::from(b'!' + u8::try_from(state % 90).unwrap_or(0))
            })
            .collect()
    };
    let contents = [
        vec![text_part(noise(8_192))],
        vec![text_part("y".repeat(3_000)), json!({"type": "image"})],
        vec![text_part(noise(1_500))],
    ];
    for content in contents {
        let stored = super::StoredContent::compress(content.clone());
        assert!(
            matches!(&stored, super::StoredContent::Compressed(..)),
            "the fixture is above the compression floor"
        );
        assert_eq!(stored.decode(), content);
    }
}

/// A finished turn drops the shared compressor: an idle session holds no
/// deflate state, and the next turn's results build it again. Two results in
/// one turn build one compressor; the next turn's first result builds the
/// second.
#[test]
fn a_completed_turn_releases_the_shared_compressor() {
    let held = || super::ENCODER.with_borrow(Option::is_some);
    let result = |fold: &mut ContextFold, action: &str| {
        fold.fold(&requested(action, "read"));
        fold.fold(&completed(
            Some(action),
            vec![text_part(format!("{action} {}", "x".repeat(1_400)))],
        ));
    };
    let mut fold = ContextFold::default();
    fold.fold(&envelope("turn_completed", None, json!({})));
    assert!(!held(), "no turn is running");
    super::reset_stored_content_encoder_builds();
    result(&mut fold, "a1");
    assert!(held(), "a stored result builds the shared compressor");
    result(&mut fold, "a2");
    assert_eq!(
        super::stored_content_encoder_builds(),
        1,
        "two compressed results in one turn share one compressor"
    );
    fold.fold(&envelope(
        "turn_completed",
        None,
        json!({"outcome": "completed"}),
    ));
    assert!(!held(), "a finished turn drops the compressor");
    result(&mut fold, "a3");
    assert!(held(), "the next turn builds it again");
    assert_eq!(
        super::stored_content_encoder_builds(),
        2,
        "the next turn's first result builds a second compressor"
    );
}

/// Compressed results of several body shapes, on the Tool results page:
/// sizes repeat, so ties keep arrival order.
fn many_results(count: usize) -> ContextFold {
    let mut fold = ContextFold::default();
    for at in 0..count {
        add_result(&mut fold, at);
    }
    fold.page = Page::ToolResults;
    fold
}

fn add_result(fold: &mut ContextFold, at: usize) {
    let action = format!("a{at}");
    fold.fold(&requested(&action, &format!("tool{at}")));
    let lines = format!("result {at}\n{}", "x".repeat(1_200 + (at % 3) * 100));
    let content = match at % 4 {
        0 => vec![text_part(lines)],
        1 => vec![text_part(lines), json!({"type": "image"})],
        2 => vec![text_part(String::new()), text_part(lines)],
        _ => vec![text_part(lines), text_part("tail".to_owned())],
    };
    fold.fold(&completed(Some(&action), content));
}

/// The header rows of a page: the rows naming a `tool`.
fn headers(frame: &crate::swapped::Frame) -> Vec<usize> {
    frame
        .rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.iter().any(|(_, spot, _)| spot.is_some()))
        .map(|(at, _)| at)
        .collect()
}

/// The results with a body row from `top` for `height` rows.
fn in_window(headers: &[usize], rows: usize, top: usize, height: usize) -> usize {
    let ends = headers.iter().skip(1).copied().chain([rows]);
    headers
        .iter()
        .zip(ends)
        .filter(|(header, end)| (**header + 1).max(top) < (*end).min(top + height))
        .count()
}

fn scrolled(rows: usize, height: usize, top: usize) -> List {
    let mut list = List::default();
    list.wheel(false, rows, height, top);
    list
}

#[test]
fn a_window_fills_and_decodes_only_its_own_rows() {
    let fold = many_results(40);
    for width in [40, 80] {
        let full = frame(&fold, rate(), None, List::default(), width);
        let rows = full.rows.len();
        let heads = headers(&full);
        assert_eq!(heads.len(), 40);
        let height = 12;
        for top in [0, 1, rows / 2, rows - height] {
            let list = scrolled(rows, height, top);
            assert_eq!(list.top(), top);
            let full = frame(&fold, rate(), None, list, width);
            super::reset_stored_content_decodes();
            let windowed = super::frame(&fold, rate(), None, list, width, height);
            assert_eq!(
                super::stored_content_decodes(),
                in_window(&heads, rows, top, height),
                "width {width}, top {top}"
            );
            assert_eq!(windowed.rows.len(), rows);
            assert_eq!(windowed.footer, full.footer);
            assert_eq!(windowed.list, full.list);
            for (at, (shown, built)) in windowed.rows.iter().zip(&full.rows).enumerate() {
                if heads.contains(&at) || (top..top + height).contains(&at) {
                    assert_eq!(shown, built, "row {at}, width {width}, top {top}");
                } else {
                    assert!(shown.is_empty(), "row {at}, width {width}, top {top}");
                }
            }
        }
        super::reset_stored_content_decodes();
        let none = super::frame(&fold, rate(), None, List::default(), width, 0);
        assert_eq!(headers(&none), heads);
        for (at, header) in heads.iter().enumerate() {
            assert!(
                fold.result_action_at_row(*header, rate(), None, width)
                    .is_some(),
                "header {at}"
            );
            assert_eq!(
                fold.result_action_at_row(header + 1, rate(), None, width),
                None
            );
        }
        assert_eq!(super::stored_content_decodes(), 0);
    }
}

#[test]
fn header_actions_follow_the_page_order() {
    let mut fold = ContextFold::default();
    for (action, bytes) in [("small", 2), ("large", 9), ("tie", 2)] {
        fold.fold(&requested(action, "read"));
        fold.fold(&completed(Some(action), vec![text_part("x".repeat(bytes))]));
    }
    fold.page = Page::ToolResults;
    let actions: Vec<_> = (0..6)
        .map(|row| fold.result_action_at_row(row, rate(), None, 80))
        .collect();
    let some = |action: &str| Some(action.to_owned());
    assert_eq!(
        actions,
        [some("large"), None, some("small"), None, some("tie"), None]
    );
}

#[test]
fn row_counts_follow_new_results_compactions_resets_and_widths() {
    let rows = |fold: &ContextFold, width| {
        super::frame(fold, rate(), None, List::default(), width, 0)
            .rows
            .len()
    };
    let add = |fold: &mut ContextFold, action: &str| {
        fold.fold(&requested(action, "read"));
        fold.fold(&completed(Some(action), vec![text_part("w".repeat(200))]));
    };
    let mut fold = ContextFold {
        page: Page::ToolResults,
        ..ContextFold::default()
    };
    // The empty state draws its one row.
    assert_eq!(rows(&fold, 250), 1);
    add(&mut fold, "a1");
    assert_eq!(rows(&fold, 250), 2);
    add(&mut fold, "a2");
    assert_eq!(rows(&fold, 250), 4);
    // Two hundred cells wrap onto more lines at a narrower width, and back.
    let narrow = rows(&fold, 60);
    assert!(narrow > 4, "{narrow}");
    assert_eq!(rows(&fold, 250), 4);
    for outcome in ["failed", "cancelled"] {
        fold.fold(&envelope(
            "compaction_completed",
            None,
            json!({"outcome": outcome}),
        ));
        assert_eq!(rows(&fold, 250), 4);
    }
    fold.fold(&envelope(
        "compaction_completed",
        None,
        json!({"outcome": "completed"}),
    ));
    assert_eq!(rows(&fold, 250), 1);
    add(&mut fold, "a3");
    assert_eq!(rows(&fold, 250), 2);
    fold.fold(&envelope("session_started", None, json!({})));
    fold.page = Page::ToolResults;
    assert_eq!(rows(&fold, 250), 1);
}
