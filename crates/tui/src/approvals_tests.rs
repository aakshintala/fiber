//! Tests for the approval queue: folding, the panel, keys and answers.

use super::{Mark, Panel, PanelKey, Queue};
use crate::app::{App, Effect};
use crate::ext::tests::{click_span, raw};
use crate::ext::{
    Decision, Input as RendererInput, KeyOutcome, RawSpan, Renderer, SessionCtx, ValueInput,
};
use crate::keys::{Button, Edit, Key, Mouse, MouseKind};
use crate::link::Line;
use crate::mouse::{Pointer, Target};
use crate::theme::Role;
use contract::clock::Clock;
use contract::events::EventKind;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use serde_json::{Value, json};
use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

const S_A: &str = "s_aaaaaaaaaaaaaaaa";
const S_B: &str = "s_bbbbbbbbbbbbbbbb";

const HINT: &str = "↑↓ choose · Enter confirms · typing goes to the feedback · click a choice";

/// One session envelope.
fn envelope(
    session: &str,
    kind: &str,
    payload: serde_json::Value,
    action: &str,
) -> contract::Envelope {
    {
        crate::app::testkit::envelope_with_metadata(
            EventKind::from_name(kind),
            contract::SessionId(session.to_owned()),
            0,
            None,
            Some(contract::ActionId(action.to_owned())),
            None,
            payload.as_object().cloned().unwrap_or_default(),
        )
    }
}

/// A `tool_call_requested` for `action`.
fn call(
    session: &str,
    action: &str,
    name: &str,
    arguments: serde_json::Value,
) -> contract::Envelope {
    envelope(
        session,
        "tool_call_requested",
        serde_json::json!({"name": name, "arguments": arguments}),
        action,
    )
}

/// A `permission_requested` with `keys` beside its request id.
fn request(session: &str, action: &str, id: &str, keys: serde_json::Value) -> contract::Envelope {
    let mut payload =
        serde_json::json!({"request_id": id, "effects": ["executes"], "reversible": true});
    if let (Some(into), Some(from)) = (payload.as_object_mut(), keys.as_object()) {
        into.extend(from.clone());
    }
    envelope(session, "permission_requested", payload, action)
}

/// A standing ask by a global rule on `prefix`.
fn standing_ask(session: &str, action: &str, id: &str, prefix: &str) -> contract::Envelope {
    request(
        session,
        action,
        id,
        serde_json::json!({"step": "standing_ask",
            "standing_rule": {"scope": "global", "prefix": prefix}}),
    )
}

/// A review request with `extra` keys (`escalation`, `rule`).
fn review(session: &str, id: &str, extra: serde_json::Value) -> contract::Envelope {
    let mut keys = serde_json::json!({"step": "review"});
    if let (Some(into), Some(from)) = (keys.as_object_mut(), extra.as_object()) {
        into.extend(from.clone());
    }
    request(session, "a_9", id, keys)
}

/// A review request offering the rule `npm test`.
fn offering(session: &str, id: &str) -> contract::Envelope {
    review(
        session,
        id,
        serde_json::json!({"rule": {"subject": "npm test --watch", "prefix": "npm test"}}),
    )
}

/// A `permission_resolved` for `id`.
fn resolved(session: &str, id: &str) -> contract::Envelope {
    envelope(
        session,
        "permission_resolved",
        serde_json::json!({"request_id": id, "decision": "deny", "decided_by": "cancel"}),
        "a_1",
    )
}

/// A queue holding `lines`, folded in order.
fn folded(lines: &[contract::Envelope]) -> Queue {
    let mut queue = Queue::default();
    for line in lines {
        queue.fold(line);
    }
    queue
}

/// The open panel at width 80.
fn rendered(queue: &Queue) -> Panel {
    queue.panel(80).expect("the panel is open")
}

/// The open panel with the session name from `name`.
fn named(queue: &Queue, name: Option<&str>) -> Panel {
    queue
        .panel_with(80, &|_| name.map(str::to_owned))
        .expect("the panel is open")
}

/// The panel's lines, or none when it is closed.
fn panel(queue: &Queue) -> Vec<String> {
    queue.panel(80).map(|panel| panel.lines).unwrap_or_default()
}

/// The panel's line at `row`.
fn row(queue: &Queue, row: usize) -> String {
    panel(queue).get(row).cloned().unwrap_or_default()
}

/// The panel's header line.
fn header(queue: &Queue) -> String {
    row(queue, 0)
}

/// The header for `k` of `n` from `session` at width 80: the left part,
/// spaces, and right-aligned "Esc puts it aside".
fn header_text(k: usize, n: usize, session: &str) -> String {
    header_at(k, n, session, 80)
}

/// The header for `k` of `n` from `session` at `width` columns.
fn header_at(k: usize, n: usize, session: &str, width: usize) -> String {
    let left = format!("Approval {k} of {n} · {session}");
    let pad = width
        .saturating_sub(crate::format::width(&left).saturating_add("Esc puts it aside".len()))
        .max(1);
    format!("{left}{}{}", " ".repeat(pad), "Esc puts it aside")
}

/// "Approval k of n": bold in `attention`.
fn head_style() -> Style {
    Style::new()
        .fg(Role::Attention.color())
        .add_modifier(Modifier::BOLD)
}

/// The asking session: in `attention`.
fn session_style() -> Style {
    Style::new().fg(Role::Attention.color())
}

/// "irreversible": bold in `error`.
fn loud_style() -> Style {
    Style::new()
        .fg(Role::Error.color())
        .add_modifier(Modifier::BOLD)
}

/// A dim run.
fn dim_style() -> Style {
    Style::new().add_modifier(Modifier::DIM)
}

/// A focused label.
fn bold_style() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

/// A focused label over a dim run.
fn dim_bold_style() -> Style {
    Style::new()
        .add_modifier(Modifier::DIM)
        .add_modifier(Modifier::BOLD)
}

/// A focused label over an `info` run.
fn remember_bold_style() -> Style {
    Style::new()
        .fg(Role::Info.color())
        .add_modifier(Modifier::BOLD)
}

/// The tool's name: bold in `info`.
fn tool_style() -> Style {
    Style::new()
        .fg(Role::Info.color())
        .add_modifier(Modifier::BOLD)
}

/// The focused choice's mark: in `attention`.
fn focus_style() -> Style {
    Style::new().fg(Role::Attention.color())
}

/// A remembering choice's rule prefix: in `info`.
fn remember_style() -> Style {
    Style::new().fg(Role::Info.color())
}

/// One expected styled run.
fn mark(line: usize, bytes: Range<usize>, style: Style) -> Mark {
    Mark { line, bytes, style }
}

/// Presses `key` `times` times on the open panel.
fn press(queue: &mut Queue, key: Key, times: usize) {
    for _ in 0..times {
        assert_eq!(queue.on_key(&key), Some(PanelKey::Handled), "{key:?}");
    }
}

/// Answers the shown request as `c_1`, returning the parsed line.
fn answer(queue: &mut Queue) -> serde_json::Value {
    assert_eq!(queue.on_key(&Key::Enter), Some(PanelKey::Answer));
    let line = queue.answer("c_1").unwrap_or_default();
    serde_json::from_str(&line).unwrap_or_default()
}

#[test]
fn a_standing_ask_shows_two_choices_with_marks() {
    let queue = folded(&[
        call(
            S_A,
            "a_1",
            "shell",
            serde_json::json!({"command": "echo hi"}),
        ),
        standing_ask(S_A, "a_1", "r_1", "echo hi"),
    ]);
    let shown = rendered(&queue);
    let facts = "runs a command · asked by the global rule echo hi";
    assert_eq!(
        shown.lines,
        vec![
            header_text(1, 1, S_A),
            "shell echo hi".to_owned(),
            facts.to_owned(),
            String::new(),
            "▸ 1 Allow once".to_owned(),
            "  2 Deny  type to add feedback".to_owned(),
            String::new(),
            HINT.to_owned(),
        ]
    );
    assert!(!shown.alert);
    assert_eq!(shown.caret, None);
    assert_eq!(
        shown.marks,
        vec![
            mark(0, 0..15, head_style()),
            mark(0, 15..37, session_style()),
            mark(0, 64..81, dim_style()),
            mark(1, 0..5, tool_style()),
            mark(1, 6..13, bold_style()),
            mark(2, 0..facts.len(), dim_style()),
            mark(4, 0..4, focus_style()),
            mark(4, 4..5, dim_style()),
            mark(4, 6..16, bold_style()),
            mark(5, 2..3, dim_style()),
            mark(5, 8..30, dim_style()),
            mark(7, 0..HINT.len(), dim_style()),
        ]
    );
}

#[test]
fn a_request_offering_a_rule_shows_both_remembering_rows() {
    let queue = folded(&[offering(S_A, "r_1")]);
    let shown = rendered(&queue);
    let facts = "runs a command · no rule allows this call";
    assert_eq!(
        shown.lines,
        vec![
            header_text(1, 1, S_A),
            facts.to_owned(),
            String::new(),
            "▸ 1 Allow once".to_owned(),
            "  2 Allow for this session npm test *".to_owned(),
            "  3 Always allow in this project npm test *".to_owned(),
            "  4 Deny  type to add feedback".to_owned(),
            String::new(),
            HINT.to_owned(),
        ]
    );
    assert!(!shown.alert);
    assert_eq!(shown.caret, None);
    assert_eq!(
        shown.marks,
        vec![
            mark(0, 0..15, head_style()),
            mark(0, 15..37, session_style()),
            mark(0, 64..81, dim_style()),
            mark(1, 0..facts.len(), dim_style()),
            mark(3, 0..4, focus_style()),
            mark(3, 4..5, dim_style()),
            mark(3, 6..16, bold_style()),
            mark(4, 2..3, dim_style()),
            mark(4, 27..37, remember_style()),
            mark(5, 2..3, dim_style()),
            mark(5, 33..43, remember_style()),
            mark(6, 2..3, dim_style()),
            mark(6, 8..30, dim_style()),
            mark(8, 0..HINT.len(), dim_style()),
        ]
    );
}

#[test]
fn a_tool_mandated_approval_shows_its_reason_without_remembering_choices() {
    let mut queue = folded(&[request(
        S_A,
        "a_1",
        "r_1",
        serde_json::json!({"step": "approval"}),
    )]);
    assert_eq!(
        panel(&queue),
        vec![
            header_text(1, 1, S_A),
            "runs a command · the tool requires person approval".to_owned(),
            String::new(),
            "▸ 1 Allow once".to_owned(),
            "  2 Deny  type to add feedback".to_owned(),
            String::new(),
            HINT.to_owned(),
        ]
    );
    assert_eq!(
        queue.click_approval(crate::approvals::Choice::Session),
        None
    );
    assert_eq!(
        queue.click_approval(crate::approvals::Choice::Project),
        None
    );
}

#[test]
fn a_review_without_a_rule_shows_two_choices() {
    let queue = folded(&[review(S_A, "r_1", serde_json::json!({}))]);
    assert_eq!(
        panel(&queue),
        vec![
            header_text(1, 1, S_A),
            "runs a command · no rule allows this call".to_owned(),
            String::new(),
            "▸ 1 Allow once".to_owned(),
            "  2 Deny  type to add feedback".to_owned(),
            String::new(),
            HINT.to_owned(),
        ]
    );
    assert!(!rendered(&queue).alert);
}

#[test]
fn the_facts_line_words_effects_paths_and_reasons() {
    // Each declared effect in words.
    for (effect, words) in [
        ("executes", "runs a command"),
        ("writes", "writes files"),
        ("reads", "reads files"),
        ("network", "uses the network"),
    ] {
        let queue = folded(&[request(
            S_A,
            "a_1",
            "r_1",
            serde_json::json!({"effects": [effect],
                "step": "standing_ask",
                "standing_rule": {"scope": "global", "prefix": "echo hi"}}),
        )]);
        assert_eq!(
            row(&queue, 1),
            format!("{words} · asked by the global rule echo hi"),
            "{effect}"
        );
    }
    // Two effects join with ", ".
    let queue = folded(&[request(
        S_A,
        "a_1",
        "r_1",
        serde_json::json!({"effects": ["reads", "network"],
            "step": "standing_ask",
            "standing_rule": {"scope": "global", "prefix": "echo hi"}}),
    )]);
    assert_eq!(
        row(&queue, 1),
        "reads files, uses the network · asked by the global rule echo hi"
    );
    // Paths join with ", " after the effects.
    let queue = folded(&[request(
        S_A,
        "a_1",
        "r_1",
        serde_json::json!({"paths": ["a/b", "c.txt"],
            "step": "standing_ask",
            "standing_rule": {"scope": "global", "prefix": "echo hi"}}),
    )]);
    assert_eq!(
        row(&queue, 1),
        "runs a command · a/b, c.txt · asked by the global rule echo hi"
    );
    // No effects and no paths: the line starts at why it asked.
    let queue = folded(&[request(
        S_A,
        "a_1",
        "r_1",
        serde_json::json!({"effects": [],
            "step": "standing_ask",
            "standing_rule": {"scope": "global", "prefix": "echo hi"}}),
    )]);
    assert_eq!(row(&queue, 1), "asked by the global rule echo hi");
    // No effects with paths: the line starts at the paths.
    let queue = folded(&[request(
        S_A,
        "a_1",
        "r_1",
        serde_json::json!({"effects": [], "paths": ["notes.md"],
            "step": "standing_ask",
            "standing_rule": {"scope": "global", "prefix": "echo hi"}}),
    )]);
    assert_eq!(
        row(&queue, 1),
        "notes.md · asked by the global rule echo hi"
    );
}

#[test]
fn the_session_name_comes_from_the_lookup() {
    let queue = folded(&[standing_ask(S_A, "a_1", "r_1", "echo hi")]);
    assert_eq!(
        named(&queue, Some("main")).lines[0],
        header_text(1, 1, "main")
    );
    // No name, or an empty one, falls back to the id.
    assert_eq!(named(&queue, None).lines[0], header_text(1, 1, S_A));
    assert_eq!(named(&queue, Some("")).lines[0], header_text(1, 1, S_A));
    // Control characters in a name become spaces.
    assert_eq!(
        named(&queue, Some("ma\nin")).lines[0],
        header_text(1, 1, "ma in")
    );
}

#[test]
fn the_header_pads_esc_to_the_right_and_wraps_past_the_width() {
    let queue = folded(&[standing_ask(S_A, "a_1", "r_1", "echo hi")]);
    let left = format!("Approval 1 of 1 · {S_A}");
    let right = "Esc puts it aside";
    let at = |width: u16| {
        queue
            .panel(width)
            .map(|panel| panel.lines)
            .unwrap_or_default()
            .into_iter()
            .next()
            .unwrap_or_default()
    };
    // Left and right alone: one space, past the width, so the line wraps.
    assert_eq!(at(53), format!("{left} {right}"));
    // One column more: one space, ending in the last column.
    assert_eq!(at(54), format!("{left} {right}"));
    assert_eq!(crate::format::width(&at(54)), 54);
    // Two columns more: two spaces, ending in the last column.
    assert_eq!(at(55), format!("{left}  {right}"));
    assert_eq!(crate::format::width(&at(55)), 55);
}

#[test]
fn two_requests_move_to_the_next_on_answer_or_put_aside() {
    let mut queue = folded(&[
        standing_ask(S_A, "a_1", "r_1", "one"),
        standing_ask(S_A, "a_2", "r_2", "two"),
    ]);
    assert_eq!(header(&queue), header_text(1, 2, S_A));
    answer(&mut queue);
    assert_eq!(header(&queue), header_text(1, 1, S_A));
    assert_eq!(
        row(&queue, 1),
        "runs a command · asked by the global rule two"
    );
    // Esc on the first of two shows the second, still counted behind it.
    let mut queue = folded(&[
        standing_ask(S_A, "a_1", "r_1", "one"),
        standing_ask(S_A, "a_2", "r_2", "two"),
    ]);
    press(&mut queue, Key::Esc, 1);
    assert_eq!(header(&queue), header_text(2, 2, S_A));
    press(&mut queue, Key::Esc, 1);
    assert!(queue.panel(80).is_none());
    assert_eq!(
        queue.badge(0).as_deref(),
        Some("  ⚠ 2 approvals waiting · click to reopen")
    );
}

#[test]
fn digits_type_feedback_instead_of_choosing() {
    // Two choices: "2" is feedback, and the panel stays open.
    let mut queue = folded(&[standing_ask(S_A, "a_1", "r_1", "echo hi")]);
    assert_eq!(queue.on_key(&Key::Char('2')), Some(PanelKey::Handled));
    assert_eq!(row(&queue, 4), "▸ 2 Deny  2");
    assert_eq!(rendered(&queue).caret, Some((4, 11)));
    assert!(queue.badge(0).is_none());
    // Enter denies with the feedback.
    assert_eq!(queue.on_key(&Key::Enter), Some(PanelKey::Answer));
    let line = queue.answer("c_1").unwrap_or_default();
    let reply: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
    assert_eq!(
        reply["args"],
        serde_json::json!({"request_id": "r_1", "decision": "deny", "feedback": "2"})
    );
    // Four choices: "3" is feedback too.
    let mut queue = folded(&[offering(S_A, "r_1")]);
    assert_eq!(queue.on_key(&Key::Char('3')), Some(PanelKey::Handled));
    assert_eq!(row(&queue, 6), "▸ 4 Deny  3");
    assert_eq!(queue.on_key(&Key::Enter), Some(PanelKey::Answer));
    let line = queue.answer("c_1").unwrap_or_default();
    let reply: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
    assert_eq!(
        reply["args"],
        serde_json::json!({"request_id": "r_1", "decision": "deny", "feedback": "3"})
    );
}

#[test]
fn delete_to_line_start_clears_the_feedback() {
    let mut queue = folded(&[standing_ask(S_A, "a_1", "r_1", "echo hi")]);
    for ch in "one two three".chars() {
        press(&mut queue, Key::Char(ch), 1);
    }
    assert_eq!(row(&queue, 4), "▸ 2 Deny  one two three");
    // Ghostty sends ⌘Backspace as `\x15`, the `delete_to_line_start` key.
    queue.on_edit(&Edit::DeleteToLineStart);
    assert_eq!(row(&queue, 4), "▸ 2 Deny  type to add feedback");
}

#[test]
fn delete_word_deletes_the_previous_feedback_word() {
    let mut queue = folded(&[standing_ask(S_A, "a_1", "r_1", "echo hi")]);
    for ch in "one two".chars() {
        press(&mut queue, Key::Char(ch), 1);
    }
    assert_eq!(row(&queue, 4), "▸ 2 Deny  one two");
    queue.on_edit(&Edit::DeleteWord);
    assert_eq!(row(&queue, 4), "▸ 2 Deny  one ");
}

#[test]
fn the_caret_shows_only_with_feedback_on_deny() {
    let mut queue = folded(&[standing_ask(S_A, "a_1", "r_1", "echo hi")]);
    assert_eq!(rendered(&queue).caret, None);
    press(&mut queue, Key::Char('a'), 1);
    assert_eq!(row(&queue, 4), "▸ 2 Deny  a");
    assert_eq!(rendered(&queue).caret, Some((4, 11)));
    // Backspace to empty clears the caret and the prompt returns.
    press(&mut queue, Key::Backspace, 1);
    assert_eq!(row(&queue, 4), "▸ 2 Deny  type to add feedback");
    assert_eq!(rendered(&queue).caret, None);
    // Away from deny there is no caret even with feedback kept.
    press(&mut queue, Key::Char('b'), 1);
    press(&mut queue, Key::Up, 1);
    assert_eq!(row(&queue, 3), "▸ 1 Allow once");
    assert_eq!(rendered(&queue).caret, None);
}

#[test]
fn the_badge_counts_waiting_and_extra() {
    // Nothing waiting: no badge.
    assert_eq!(Queue::default().badge(0), None);
    // The panel open: no badge even with extra held elsewhere.
    let mut queue = folded(&[standing_ask(S_A, "a_1", "r_1", "one")]);
    assert_eq!(queue.badge(1), None);
    press(&mut queue, Key::Esc, 1);
    assert_eq!(
        queue.badge(0).as_deref(),
        Some("  ⚠ 1 approvals waiting · click to reopen")
    );
    // Extra held elsewhere counts with the waiting ones.
    assert_eq!(
        queue.badge(2).as_deref(),
        Some("  ⚠ 3 approvals waiting · click to reopen")
    );
    // Two waiting: N = 2.
    let mut queue = folded(&[
        standing_ask(S_A, "a_1", "r_1", "one"),
        standing_ask(S_A, "a_2", "r_2", "two"),
    ]);
    press(&mut queue, Key::Esc, 2);
    assert_eq!(
        queue.badge(0).as_deref(),
        Some("  ⚠ 2 approvals waiting · click to reopen")
    );
}

#[test]
fn focusing_a_choice_bolds_its_label_and_tail() {
    let mut queue = folded(&[offering(S_A, "r_1")]);
    press(&mut queue, Key::Down, 1);
    assert_eq!(row(&queue, 4), "▸ 2 Allow for this session npm test *");
    assert_eq!(
        rendered(&queue).marks,
        vec![
            mark(0, 0..15, head_style()),
            mark(0, 15..37, session_style()),
            mark(0, 64..81, dim_style()),
            mark(1, 0..42, dim_style()),
            mark(3, 2..3, dim_style()),
            mark(4, 0..4, focus_style()),
            mark(4, 4..5, dim_style()),
            mark(4, 6..29, bold_style()),
            mark(4, 29..39, remember_bold_style()),
            mark(5, 2..3, dim_style()),
            mark(5, 33..43, remember_style()),
            mark(6, 2..3, dim_style()),
            mark(6, 8..30, dim_style()),
            mark(8, 0..HINT.len(), dim_style()),
        ]
    );
    // Deny focused with no feedback: the prompt is dim and bold.
    press(&mut queue, Key::Down, 2);
    assert_eq!(row(&queue, 6), "▸ 4 Deny  type to add feedback");
    let marks = rendered(&queue).marks;
    assert!(marks.contains(&mark(6, 6..10, bold_style())), "{marks:?}");
    assert!(
        marks.contains(&mark(6, 10..32, dim_bold_style())),
        "{marks:?}"
    );
}

#[test]
fn long_feedback_scrolls_to_its_end_so_the_row_never_wraps() {
    let mut queue = folded(&[standing_ask(S_A, "a_1", "r_1", "echo hi")]);
    for ch in "y".repeat(96).chars().chain("END!".chars()) {
        press(&mut queue, Key::Char(ch), 1);
    }
    // The prefix takes 8 cells, so 72 stay for the tail: the row shows
    // the feedback's end on one 80-cell row, with the cursor after it.
    let deny = row(&queue, 4);
    assert_eq!(crate::format::width(&deny), 80);
    assert!(deny.ends_with("END!"), "{deny}");
    assert_eq!(rendered(&queue).caret, Some((4, 80)));
    // Away from deny the row stays scrolled, with no caret.
    press(&mut queue, Key::Up, 1);
    assert_eq!(crate::format::width(&row(&queue, 4)), 80);
    assert_eq!(rendered(&queue).caret, None);
}

#[test]
fn feedback_that_exactly_fits_shows_whole_and_one_cell_more_scrolls() {
    // The prefix takes 8 cells: a 70-character feedback with its two
    // spaces fits 80 exactly and shows whole.
    let mut queue = folded(&[standing_ask(S_A, "a_1", "r_1", "echo hi")]);
    for _ in 0..70 {
        press(&mut queue, Key::Char('x'), 1);
    }
    assert_eq!(row(&queue, 4), format!("▸ 2 Deny  {}", "x".repeat(70)));
    assert_eq!(rendered(&queue).caret, Some((4, 80)));
    // One cell more: the leading space gives way to the feedback's end.
    let mut queue = folded(&[standing_ask(S_A, "a_1", "r_1", "echo hi")]);
    for _ in 0..71 {
        press(&mut queue, Key::Char('x'), 1);
    }
    assert_eq!(row(&queue, 4), format!("▸ 2 Deny {}", "x".repeat(71)));
    assert_eq!(rendered(&queue).caret, Some((4, 80)));
}

#[test]
fn a_long_rule_prefix_stays_complete_on_remembering_rows() {
    let prefix = "p".repeat(100);
    let queue = folded(&[review(
        S_A,
        "r_1",
        serde_json::json!({"rule": {"subject": "npm test --watch", "prefix": prefix}}),
    )]);
    let shown = rendered(&queue);
    // Scrolling is Deny feedback only: the remembering rows keep the
    // whole prefix, past the width if needed.
    for head in ["Allow for this session", "Always allow in this project"] {
        let row = shown
            .lines
            .iter()
            .find(|row| row.contains(head))
            .cloned()
            .unwrap_or_default();
        assert!(row.contains(&format!("{prefix} *")), "{row}");
        assert!(crate::format::width(&row) > 80, "{row}");
    }
}

#[test]
fn each_choice_sends_its_answer() {
    let cases = [
        (
            0,
            serde_json::json!({"request_id": "r_1", "decision": "allow"}),
        ),
        (
            1,
            serde_json::json!({"request_id": "r_1", "decision": "allow",
            "remember": {"scope": "session", "prefix": "npm test"}}),
        ),
        (
            2,
            serde_json::json!({"request_id": "r_1", "decision": "allow",
            "remember": {"scope": "project", "prefix": "npm test"}}),
        ),
        (
            3,
            serde_json::json!({"request_id": "r_1", "decision": "deny"}),
        ),
    ];
    for (downs, args) in cases {
        let mut queue = folded(&[offering(S_A, "r_1")]);
        press(&mut queue, Key::Down, downs);
        assert_eq!(
            answer(&mut queue),
            serde_json::json!({"id": "c_1", "command": "reply", "session_id": S_A, "args": args}),
            "{downs} down"
        );
        assert!(queue.panel(80).is_none());
        assert!(queue.badge(0).is_none());
    }
}

#[test]
fn feedback_goes_with_deny_only_when_it_has_text() {
    let mut queue = folded(&[offering(S_A, "r_1")]);
    press(&mut queue, Key::Char(' '), 3);
    assert_eq!(
        answer(&mut queue)["args"],
        serde_json::json!({"request_id": "r_1", "decision": "deny"})
    );
    queue.fold(&offering(S_A, "r_2"));
    for ch in "use pnpmx".chars() {
        press(&mut queue, Key::Char(ch), 1);
    }
    press(&mut queue, Key::Backspace, 1);
    assert_eq!(row(&queue, 6), "▸ 4 Deny  use pnpm");
    assert_eq!(
        answer(&mut queue)["args"],
        serde_json::json!({"request_id": "r_2", "decision": "deny", "feedback": "use pnpm"})
    );
}

#[test]
fn typing_or_backspace_moves_the_cursor_to_deny() {
    let mut queue = folded(&[offering(S_A, "r_1")]);
    press(&mut queue, Key::Char('x'), 1);
    assert!(row(&queue, 6).starts_with("▸"));
    press(&mut queue, Key::Up, 3);
    assert_eq!(row(&queue, 3), "▸ 1 Allow once");
    press(&mut queue, Key::Backspace, 1);
    assert_eq!(row(&queue, 6), "▸ 4 Deny  type to add feedback");
}

#[test]
fn up_and_down_stop_at_the_ends() {
    // A standing ask offers no rule: one Down reaches deny, and more stay.
    let mut queue = folded(&[standing_ask(S_A, "a_1", "r_1", "echo hi")]);
    press(&mut queue, Key::Down, 5);
    assert_eq!(answer(&mut queue)["args"]["decision"], "deny");
    queue.fold(&offering(S_A, "r_2"));
    press(&mut queue, Key::Down, 4);
    press(&mut queue, Key::Up, 3);
    assert_eq!(answer(&mut queue)["args"]["remember"]["scope"], "session");
    queue.fold(&offering(S_A, "r_3"));
    press(&mut queue, Key::Down, 1);
    press(&mut queue, Key::Up, 5);
    assert_eq!(
        answer(&mut queue)["args"],
        serde_json::json!({"request_id": "r_3", "decision": "allow"})
    );
}

#[test]
fn the_panel_says_why_it_asked_and_tints_an_escalation() {
    let cases = [
        (
            serde_json::json!({"escalation": {"cause": "consecutive_blocks", "reason": "rm -rf"}}),
            "runs a command · the reviewer blocked the last calls: rm -rf",
        ),
        (
            serde_json::json!({"escalation": {"cause": "session_blocks", "reason": "too many"}}),
            "runs a command · the reviewer has blocked too many calls: too many",
        ),
        (
            serde_json::json!({"escalation": {"cause": "reviewer_failed",
                "error": {"code": "io_failed", "message": "no model"}}}),
            "runs a command · the reviewer failed",
        ),
    ];
    for (extra, facts) in cases {
        let queue = folded(&[review(S_A, "r_1", extra)]);
        assert_eq!(row(&queue, 1), facts);
        assert_eq!(
            queue.panel(80).map(|panel| panel.alert),
            Some(true),
            "{facts}"
        );
    }
    let queue = folded(&[review(S_A, "r_1", serde_json::json!({}))]);
    assert_eq!(row(&queue, 1), "runs a command · no rule allows this call");
    assert_eq!(queue.panel(80).map(|panel| panel.alert), Some(false));
    let queue = folded(&[request(
        S_A,
        "a_1",
        "r_1",
        serde_json::json!({"step": "standing_ask",
            "standing_rule": {"scope": "project", "prefix": "git push"}}),
    )]);
    assert_eq!(
        row(&queue, 1),
        "runs a command · asked by the project rule git push"
    );
}

#[test]
fn an_irreversible_call_says_so_in_the_header_only_when_not_reversible() {
    let irreversible = folded(&[request(
        S_A,
        "a_1",
        "r_1",
        serde_json::json!({"reversible": false, "step": "review"}),
    )]);
    let left = format!("Approval 1 of 1 · {S_A} · irreversible");
    let pad = 80_usize
        .saturating_sub(crate::format::width(&left).saturating_add("Esc puts it aside".len()))
        .max(1);
    assert_eq!(
        header(&irreversible),
        format!("{left}{}{}", " ".repeat(pad), "Esc puts it aside")
    );
    let marks = rendered(&irreversible).marks;
    assert!(
        marks
            .iter()
            .any(|mark| mark.line == 0 && mark.style == loud_style()),
        "{marks:?}"
    );
    // Reversible: the header ends at the session, with no loud run.
    let queue = folded(&[request(
        S_A,
        "a_1",
        "r_1",
        serde_json::json!({"reversible": true, "step": "review"}),
    )]);
    assert_eq!(header(&queue), header_text(1, 1, S_A));
    assert!(
        rendered(&queue)
            .marks
            .iter()
            .all(|mark| mark.style != loud_style()),
        "{marks:?}"
    );
}

#[test]
fn a_raw_string_argument_shows_as_typed() {
    let queue = folded(&[
        call(S_A, "a_1", "shell", serde_json::json!("not {json")),
        standing_ask(S_A, "a_1", "r_1", "echo hi"),
    ]);
    assert_eq!(row(&queue, 1), "shell not {json");
}

#[test]
fn requests_from_two_sessions_share_one_queue() {
    let mut queue = folded(&[
        call(S_B, "a_1", "read", serde_json::json!({"path": "b"})),
        standing_ask(S_A, "a_1", "r_1", "one"),
        standing_ask(S_B, "a_1", "r_1", "two"),
        standing_ask(S_A, "a_2", "r_2", "three"),
    ]);
    assert_eq!(header(&queue), header_text(1, 3, S_A));
    assert_eq!(answer(&mut queue)["session_id"], S_A);
    assert_eq!(header(&queue), header_text(1, 2, S_B));
    assert_eq!(row(&queue, 1), "read b");
    let answered = answer(&mut queue);
    assert_eq!(answered["session_id"], S_B);
    assert_eq!(answered["args"]["request_id"], "r_1");
    assert_eq!(header(&queue), header_text(1, 1, S_A));
}

#[test]
fn a_repeated_request_adds_nothing() {
    let line = standing_ask(S_A, "a_1", "r_1", "one");
    let queue = folded(&[line.clone(), line]);
    assert_eq!(header(&queue), header_text(1, 1, S_A));
}

/// A queue with three requests, the panel on the first.
fn three() -> Queue {
    folded(&[
        standing_ask(S_A, "a_1", "r_1", "p1"),
        standing_ask(S_A, "a_2", "r_2", "p2"),
        standing_ask(S_A, "a_3", "r_3", "p3"),
    ])
}

#[test]
fn esc_steps_through_the_queue_then_closes() {
    let mut queue = three();
    assert_eq!(header(&queue), header_text(1, 3, S_A));
    press(&mut queue, Key::Esc, 1);
    assert_eq!(header(&queue), header_text(2, 3, S_A));
    press(&mut queue, Key::Esc, 1);
    assert_eq!(header(&queue), header_text(3, 3, S_A));
    assert!(queue.badge(0).is_none());
    press(&mut queue, Key::Esc, 1);
    assert!(queue.panel(80).is_none());
    assert_eq!(
        queue.badge(0).as_deref(),
        Some("  ⚠ 3 approvals waiting · click to reopen")
    );
    // A closed panel takes no key.
    assert_eq!(queue.on_key(&Key::Esc), None);
    assert_eq!(queue.answer("c_1"), None);
}

#[test]
fn scrolling_keys_pass_through_the_open_panel() {
    let mut queue = three();
    for key in [Key::PageUp, Key::PageDown, Key::End, Key::CtrlC] {
        assert_eq!(queue.on_key(&key), None, "{key:?}");
    }
}

#[test]
fn a_request_after_one_put_aside_waits_behind_the_badge() {
    let mut queue = folded(&[standing_ask(S_A, "a_1", "r_1", "one")]);
    press(&mut queue, Key::Esc, 1);
    queue.fold(&standing_ask(S_A, "a_2", "r_2", "two"));
    assert!(queue.panel(80).is_none());
    assert_eq!(
        queue.badge(0).as_deref(),
        Some("  ⚠ 2 approvals waiting · click to reopen")
    );
    // Once the one put aside resolves, a new request opens at itself.
    queue.fold(&resolved(S_A, "r_1"));
    queue.fold(&resolved(S_A, "r_2"));
    assert!(queue.badge(0).is_none());
    queue.fold(&standing_ask(S_A, "a_3", "r_3", "three"));
    assert_eq!(
        row(&queue, 1),
        "runs a command · asked by the global rule three"
    );
}

#[test]
fn a_request_while_the_panel_is_open_joins_the_queue() {
    let queue = folded(&[
        standing_ask(S_A, "a_1", "r_1", "one"),
        standing_ask(S_A, "a_2", "r_2", "two"),
    ]);
    assert_eq!(header(&queue), header_text(1, 2, S_A));
    assert_eq!(
        row(&queue, 1),
        "runs a command · asked by the global rule one"
    );
}

#[test]
fn open_first_reopens_at_the_first_request_with_its_feedback() {
    assert!(!Queue::default().open_first());
    let mut queue = three();
    press(&mut queue, Key::Char('x'), 1);
    press(&mut queue, Key::Esc, 3);
    assert!(queue.open_first());
    assert_eq!(header(&queue), header_text(1, 3, S_A));
    // Feedback typed for a request stays with it while it waits.
    assert_eq!(row(&queue, 4), "▸ 2 Deny  x");
}

#[test]
fn alt_a_moves_to_the_next_wrapping() {
    let mut queue = three();
    press(&mut queue, Key::AltA, 1);
    assert_eq!(header(&queue), header_text(2, 3, S_A));
    press(&mut queue, Key::AltA, 2);
    assert_eq!(header(&queue), header_text(1, 3, S_A));
    // Alone in the queue, it stays.
    let mut queue = folded(&[standing_ask(S_A, "a_1", "r_1", "one")]);
    press(&mut queue, Key::AltA, 1);
    assert_eq!(header(&queue), header_text(1, 1, S_A));
}

#[test]
fn a_restored_reply_puts_its_request_back_where_it_was() {
    let mut queue = three();
    press(&mut queue, Key::AltA, 1);
    answer(&mut queue);
    assert_eq!(header(&queue), header_text(2, 2, S_A));
    queue.restore("c_9");
    assert_eq!(header(&queue), header_text(2, 2, S_A));
    queue.restore("c_1");
    assert_eq!(header(&queue), header_text(3, 3, S_A));
    press(&mut queue, Key::AltA, 1);
    assert_eq!(
        row(&queue, 1),
        "runs a command · asked by the global rule p1"
    );
    press(&mut queue, Key::AltA, 1);
    assert_eq!(
        row(&queue, 1),
        "runs a command · asked by the global rule p2"
    );
}

#[test]
fn a_restored_reply_reopens_a_closed_panel() {
    let mut queue = folded(&[standing_ask(S_A, "a_1", "r_1", "one")]);
    answer(&mut queue);
    assert!(queue.panel(80).is_none());
    queue.restore("c_1");
    assert_eq!(header(&queue), header_text(1, 1, S_A));
}

#[test]
fn a_reopened_request_is_no_longer_put_aside() {
    let mut queue = folded(&[standing_ask(S_A, "a_1", "r_1", "one")]);
    press(&mut queue, Key::Esc, 1);
    assert!(queue.open_first());
    answer(&mut queue);
    assert!(queue.panel(80).is_none());
    queue.restore("c_1");
    // Nothing waits put aside, so the request back opens the panel.
    assert_eq!(header(&queue), header_text(1, 1, S_A));
}

#[test]
fn a_resolved_request_leaves_the_queue() {
    let mut queue = three();
    // Requests never seen change nothing.
    queue.fold(&resolved(S_A, "r_9"));
    queue.fold(&resolved(S_B, "r_1"));
    assert_eq!(header(&queue), header_text(1, 3, S_A));
    answer(&mut queue);
    // An answered request resolving leaves the shown one in place, and a
    // later restore of its reply puts nothing back.
    queue.fold(&resolved(S_A, "r_1"));
    assert_eq!(header(&queue), header_text(1, 2, S_A));
    queue.restore("c_1");
    assert_eq!(header(&queue), header_text(1, 2, S_A));
    // The shown request resolving elsewhere moves the panel on.
    queue.fold(&resolved(S_A, "r_2"));
    assert_eq!(header(&queue), header_text(1, 1, S_A));
    queue.fold(&resolved(S_A, "r_3"));
    assert!(queue.panel(80).is_none());
    assert!(queue.badge(0).is_none());
}

/// The queue through the app: keys, `/approvals`, and replies on the link.
mod through_the_app {
    use super::{S_A, S_B, call, envelope, standing_ask};
    use crate::app::{App, Effect};
    use crate::keys::Key;
    use crate::link::Line;
    use contract::clock::Clock;
    use contract::{HubEventKind, events::EventKind};
    use std::path::PathBuf;

    /// An app connected to the hub and attached to `S_A`.
    fn attached() -> App {
        let mut app = App::new(PathBuf::from("/w"));
        let hello = contract::HubLine {
            kind: HubEventKind::HubHello,
            ts: 0,
            schema_version: contract::SCHEMA_VERSION,
            payload: serde_json::Map::new(),
        };
        app.on_line(Line::Hub(hello));
        app.attach(contract::SessionId(S_A.to_owned()));
        app
    }

    /// Folds one session envelope, answering the `commands` a turn start
    /// asks for with no rows: a turn start may change the runnable set,
    /// so the terminal asks again at each one.
    fn feed(app: &mut App, line: contract::Envelope) {
        let session = line.session_id.clone();
        let out = app.on_line(Line::Session(line));
        // Nothing else sends: only a turn start asks, and only once.
        assert!(out.len() <= 1, "{out:?}");
        let Some(first) = out.first() else {
            return;
        };
        let asked = parse(first);
        assert_eq!(asked["command"], "commands");
        let answer = Line::Session({
            crate::app::testkit::envelope_with_metadata(
                EventKind::CommandAccepted,
                session,
                0,
                None,
                None,
                None,
                serde_json::json!({"command_id": asked["id"],
                    "result": {"commands": []}})
                .as_object()
                .cloned()
                .unwrap_or_default(),
            )
        });
        assert!(app.on_line(answer).is_empty());
    }

    /// A `turn_started` with one message.
    fn turn_started(session: &str, text: &str) -> contract::Envelope {
        envelope(
            session,
            "turn_started",
            serde_json::json!({"input": [{"type": "message", "source": "driver",
                "content": [{"type": "text", "text": text}]}]}),
            "a_0",
        )
    }

    /// The single line an effect sends.
    fn one_line(effect: Effect) -> String {
        match effect {
            Effect::Send(lines) => {
                assert_eq!(lines.len(), 1);
                lines.into_iter().next().unwrap_or_default()
            }
            Effect::SendTracked(sents) => {
                assert_eq!(sents.len(), 1);
                sents
                    .into_iter()
                    .next()
                    .map(|sent| sent.line)
                    .unwrap_or_default()
            }
            Effect::None
            | Effect::Quit
            | Effect::ListFiles
            | Effect::ReadImage(_)
            | Effect::Feedback { .. }
            | Effect::FindPause { .. }
            | Effect::Search { .. }
            | Effect::Editor { .. }
            | Effect::ExitTracked(_)
            | Effect::Copy(_)
            | Effect::OpenLink(_)
            | Effect::OpenFile(_) => {
                panic!("expected one line")
            }
        }
    }

    /// Parses one command line.
    fn parse(line: &str) -> serde_json::Value {
        serde_json::from_str(line).unwrap_or_default()
    }

    /// Types `text` and presses Enter, returning the effect.
    fn send(app: &mut App, text: &str, now: std::time::Instant) -> Effect {
        for ch in text.chars() {
            assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
        }
        app.on_key(Key::Enter, now)
    }

    /// The panel's lines, or none when it is closed.
    fn panel(app: &App) -> Vec<String> {
        app.panel().map(|panel| panel.lines).unwrap_or_default()
    }

    /// The panel's header line.
    fn header(app: &App) -> String {
        panel(app).first().cloned().unwrap_or_default()
    }

    /// The expected header at the app's default width: the column is 79
    /// wide past the grip and the panel pads to its inset of 77.
    fn app_header(k: usize, n: usize, session: &str) -> String {
        super::header_at(k, n, session, 77)
    }

    /// The panel's line at `row`.
    fn row(app: &App, row: usize) -> String {
        panel(app).get(row).cloned().unwrap_or_default()
    }

    /// Presses `key` `times` times, each doing nothing visible to the hub.
    fn press(app: &mut App, key: Key, times: usize, now: std::time::Instant) {
        for _ in 0..times {
            assert_eq!(app.on_key(key.clone(), now), Effect::None);
        }
    }

    /// The reply an Enter sends, with its `id` taken out.
    fn reply(app: &mut App, now: std::time::Instant) -> serde_json::Value {
        let mut value = parse(&one_line(app.on_key(Key::Enter, now)));
        let id = value
            .as_object_mut()
            .and_then(|line| line.remove("id"))
            .unwrap_or_default();
        assert!(id.as_str().is_some_and(|id| id.starts_with("c_")));
        value
    }

    #[test]
    fn a_standing_ask_opens_the_panel_and_enter_allows_once() {
        let now = fakes::clock::FakeClock::new().now();
        let mut app = attached();
        feed(
            &mut app,
            call(
                S_A,
                "a_1",
                "shell",
                serde_json::json!({"command": "echo hi"}),
            ),
        );
        feed(&mut app, standing_ask(S_A, "a_1", "r_1", "echo hi"));
        let facts = "runs a command · asked by the global rule echo hi";
        assert_eq!(
            panel(&app),
            vec![
                app_header(1, 1, S_A),
                "shell echo hi".to_owned(),
                facts.to_owned(),
                String::new(),
                "▸ 1 Allow once".to_owned(),
                "  2 Deny  type to add feedback".to_owned(),
                String::new(),
                super::HINT.to_owned(),
            ]
        );
        assert_eq!(app.panel().map(|panel| panel.alert), Some(false));
        assert_eq!(
            reply(&mut app, now),
            serde_json::json!({"command": "reply", "session_id": S_A,
                "args": {"request_id": "r_1", "decision": "allow"}})
        );
        assert!(app.panel().is_none());
        assert!(app.badge().is_none());
    }

    /// An app with three requests, the panel on the first.
    fn three() -> App {
        let mut app = attached();
        for n in 1..=3 {
            feed(
                &mut app,
                standing_ask(S_A, &format!("a_{n}"), &format!("r_{n}"), &format!("p{n}")),
            );
        }
        app
    }

    #[test]
    fn esc_steps_through_the_queue_then_closes() {
        let now = fakes::clock::FakeClock::new().now();
        let mut app = three();
        feed(&mut app, turn_started(S_A, "hi"));
        assert_eq!(header(&app), app_header(1, 3, S_A));
        // Esc never cancels while the panel is open.
        assert_eq!(app.on_key(Key::Esc, now), Effect::None);
        assert_eq!(header(&app), app_header(2, 3, S_A));
        assert_eq!(app.on_key(Key::Esc, now), Effect::None);
        assert_eq!(header(&app), app_header(3, 3, S_A));
        assert!(app.badge().is_none());
        assert_eq!(app.on_key(Key::Esc, now), Effect::None);
        assert!(app.panel().is_none());
        assert_eq!(
            app.badge().as_deref(),
            Some("  ⚠ 3 approvals waiting · click to reopen")
        );
        // With the panel closed, Esc cancels a busy turn again.
        let line = one_line(app.on_key(Key::Esc, now));
        assert_eq!(parse(&line)["command"], "cancel");
    }

    #[test]
    fn slash_approvals_reopens_at_the_first_request() {
        let now = fakes::clock::FakeClock::new().now();
        let mut app = three();
        for ch in "x".chars() {
            app.on_key(Key::Char(ch), now);
        }
        press(&mut app, Key::Esc, 3, now);
        assert!(app.panel().is_none());
        assert_eq!(send(&mut app, "/approvals ", now), Effect::None);
        assert_eq!(app.draft(), "");
        assert_eq!(header(&app), app_header(1, 3, S_A));
        // Feedback typed for a request stays with it while it waits.
        assert_eq!(row(&app, 4), "▸ 2 Deny  x");
    }

    #[test]
    fn slash_approvals_with_nothing_waiting_says_so() {
        let now = fakes::clock::FakeClock::new().now();
        let mut app = attached();
        assert_eq!(send(&mut app, "/approvals", now), Effect::None);
        assert_eq!(app.draft(), "");
        assert_eq!(app.notice(), Some("No requests waiting."));
        assert!(app.panel().is_none());
    }

    #[test]
    fn alt_a_opens_and_moves_to_the_next_wrapping() {
        let now = fakes::clock::FakeClock::new().now();
        let mut app = attached();
        press(&mut app, Key::AltA, 1, now);
        assert_eq!(app.notice(), Some("No requests waiting."));
        let mut app = three();
        press(&mut app, Key::Esc, 3, now);
        press(&mut app, Key::AltA, 1, now);
        assert_eq!(header(&app), app_header(1, 3, S_A));
        press(&mut app, Key::AltA, 1, now);
        assert_eq!(header(&app), app_header(2, 3, S_A));
        press(&mut app, Key::AltA, 2, now);
        assert_eq!(header(&app), app_header(1, 3, S_A));
    }

    #[test]
    fn up_down_and_alt_a_do_nothing_to_the_draft_when_closed() {
        let now = fakes::clock::FakeClock::new().now();
        let mut app = attached();
        app.on_key(Key::Char('a'), now);
        press(&mut app, Key::Up, 1, now);
        press(&mut app, Key::Down, 1, now);
        assert_eq!(app.draft(), "a");
        assert!(app.panel().is_none());
    }

    /// The id of the reply an Enter sends.
    fn reply_id(app: &mut App, now: std::time::Instant) -> String {
        parse(&one_line(app.on_key(Key::Enter, now)))["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    #[test]
    fn a_rejected_reply_reopens_a_closed_panel() {
        let now = fakes::clock::FakeClock::new().now();
        let mut app = attached();
        feed(&mut app, standing_ask(S_A, "a_1", "r_1", "one"));
        let id = reply_id(&mut app, now);
        assert!(app.panel().is_none());
        feed(
            &mut app,
            envelope(
                S_A,
                "command_rejected",
                serde_json::json!({"command_id": id, "code": "stale_request", "message": "gone"}),
                "a_0",
            ),
        );
        assert_eq!(header(&app), app_header(1, 1, S_A));
    }

    #[test]
    fn a_reply_with_the_link_down_sends_nothing_and_keeps_the_request() {
        let now = fakes::clock::FakeClock::new().now();
        let mut app = attached();
        feed(&mut app, standing_ask(S_A, "a_1", "r_1", "one"));
        app.disconnected();
        assert_eq!(app.on_key(Key::Enter, now), Effect::None);
        assert_eq!(header(&app), app_header(1, 1, S_A));
    }

    #[test]
    fn a_failed_reply_write_keeps_the_request() {
        let now = fakes::clock::FakeClock::new().now();
        let mut app = attached();
        feed(&mut app, standing_ask(S_A, "a_1", "r_1", "one"));
        let line = one_line(app.on_key(Key::Enter, now));
        assert!(app.panel().is_none());
        app.write_failed(&[line]);
        assert_eq!(header(&app), app_header(1, 1, S_A));
        assert_eq!(app.draft(), "");
    }

    #[test]
    fn the_conversation_gives_up_rows_for_the_panel_and_the_badge() {
        let now = fakes::clock::FakeClock::new().now();
        let mut app = attached();
        app.set_size(60, 20);
        assert_eq!(app.conversation_height(), 15);
        feed(&mut app, standing_ask(S_A, "a_1", "r_1", "one"));
        // Header, facts, two choices and the hint with the panel's edges
        // replace the input line.
        assert_eq!(app.conversation_height(), 10);
        feed(
            &mut app,
            call(S_A, "a_2", "shell", serde_json::json!("w ".repeat(35))),
        );
        feed(&mut app, standing_ask(S_A, "a_2", "r_2", "two"));
        app.on_key(Key::AltA, now);
        // The call wraps onto two rows.
        assert_eq!(app.conversation_height(), 8);
        press(&mut app, Key::Esc, 1, now);
        assert!(app.panel().is_none());
        assert_eq!(app.conversation_height(), 14);
    }

    #[test]
    fn another_sessions_request_joins_and_its_reply_names_that_session() {
        let now = fakes::clock::FakeClock::new().now();
        let mut app = attached();
        feed(&mut app, standing_ask(S_B, "a_1", "r_1", "two"));
        // Another session's other lines stay out.
        feed(&mut app, turn_started(S_B, "hi"));
        assert!(app.lines().is_empty());
        assert_eq!(header(&app), app_header(1, 1, S_B));
        // Typing goes to the feedback; the draft is untouched.
        for ch in "no".chars() {
            assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
        }
        assert_eq!(app.draft(), "");
        assert_eq!(
            reply(&mut app, now),
            serde_json::json!({"command": "reply", "session_id": S_B,
                "args": {"request_id": "r_1", "decision": "deny", "feedback": "no"}})
        );
    }
}

#[test]
fn ctrl_g_and_ctrl_r_do_nothing_in_the_panel() {
    let mut queue = folded(&[offering(S_A, "r_1")]);
    let before = panel(&queue);
    press(&mut queue, Key::CtrlG, 1);
    press(&mut queue, Key::CtrlR, 1);
    assert_eq!(panel(&queue), before);
}

#[test]
fn the_steering_keys_do_nothing_while_the_panel_is_open() {
    let mut queue = three();
    let before = panel(&queue);
    press(&mut queue, Key::AltUp, 1);
    press(&mut queue, Key::AltDown, 1);
    press(&mut queue, Key::AltX, 1);
    assert_eq!(panel(&queue), before);
    // With the panel closed they are not the panel's.
    assert_eq!(Queue::default().on_key(&Key::AltX), None);
}

#[test]
fn an_unknown_kind_naming_a_waiting_request_changes_nothing() {
    let mut queue = folded(&[standing_ask(S_A, "a_1", "r_1", "one")]);
    queue.fold(&envelope(
        S_A,
        "notice",
        serde_json::json!({"request_id": "r_1", "message": "hi"}),
        "a_1",
    ));
    assert_eq!(header(&queue), header_text(1, 1, S_A));
}

#[test]
fn permission_resolved_still_removes_an_approval() {
    let mut queue = folded(&[standing_ask(S_A, "a_1", "r_1", "one")]);
    queue.fold(&resolved(S_A, "r_1"));
    assert!(queue.panel(80).is_none());
    assert!(queue.badge(0).is_none());
}

#[test]
fn a_call_with_no_name_draws_no_empty_tool_run() {
    let queue = folded(&[
        call(S_A, "a_1", "", serde_json::json!({})),
        request(S_A, "a_1", "r_1", serde_json::json!({"step": "review"})),
    ]);
    let shown = rendered(&queue);
    assert_eq!(shown.lines[1], "");
    assert!(
        shown.marks.iter().all(|mark| !mark.bytes.is_empty()),
        "{:?}",
        shown.marks
    );
}

/// In secondary: the title's session and count.
fn secondary_style() -> Style {
    Style::new().fg(Role::Secondary.color())
}

/// Bold in secondary: the title's "Question" and its place.
fn secondary_bold_style() -> Style {
    secondary_style().add_modifier(Modifier::BOLD)
}

/// An `interaction_requested` form `id` from `session` with one question.
fn form_asked(session: &str, id: &str) -> contract::Envelope {
    {
        crate::app::testkit::envelope_with_metadata(
            EventKind::InteractionRequested,
            contract::SessionId(session.to_owned()),
            0,
            None,
            None,
            None,
            serde_json::json!({"request_id": id, "kind": "form", "fields": [
                {"header": "Base", "question": "Which branch?",
                "options": [{"label": "main"}, {"label": "dev"}]}]})
            .as_object()
            .cloned()
            .unwrap_or_default(),
        )
    }
}

/// An `interaction_requested` confirm `id` from `session`.
fn confirm_asked(session: &str, id: &str) -> contract::Envelope {
    {
        crate::app::testkit::envelope_with_metadata(
            EventKind::InteractionRequested,
            contract::SessionId(session.to_owned()),
            0,
            None,
            None,
            None,
            serde_json::json!({"request_id": id, "kind": "confirm",
                "prompt": "Continue?"})
            .as_object()
            .cloned()
            .unwrap_or_default(),
        )
    }
}

/// A form's title at width 80 for `session` with `questions` questions and
/// `place`, or a one-question title when `questions` is `None`.
fn question_title(
    session: &str,
    questions: Option<usize>,
    place: Option<(usize, usize)>,
) -> String {
    let mut left = format!("Question from {session}");
    if let Some(questions) = questions {
        left.push_str(&format!(" · {questions} questions, any can be skipped"));
    }
    if let Some((k, n)) = place {
        left.push_str(&format!(" · {k} of {n}"));
    }
    let pad = 80_usize
        .saturating_sub(crate::format::width(&left).saturating_add("Esc: chat about this".len()))
        .max(1);
    format!("{left}{}{}", " ".repeat(pad), "Esc: chat about this")
}

#[test]
fn a_single_form_title_has_no_place_suffix() {
    let queue = folded(&[form_asked(S_A, "r_1")]);
    assert_eq!(header(&queue), question_title(S_A, Some(1), None));
    assert!(!header(&queue).contains(" of "), "{}", header(&queue));
    // "Question" is the only bold secondary run.
    let marks: Vec<_> = rendered(&queue)
        .marks
        .iter()
        .filter(|mark| mark.line == 0 && mark.style == secondary_bold_style())
        .map(|mark| mark.bytes.clone())
        .collect();
    assert!(matches!(marks.as_slice(), [only] if *only == (0..8)));
}

#[test]
fn two_forms_title_the_first_one_of_two() {
    let queue = folded(&[form_asked(S_A, "r_1"), form_asked(S_A, "r_2")]);
    assert_eq!(header(&queue), question_title(S_A, Some(1), Some((1, 2))));
    let shown = rendered(&queue);
    let line = shown.lines.first().cloned().unwrap_or_default();
    let place: Vec<_> = shown
        .marks
        .iter()
        .filter(|mark| mark.line == 0 && mark.style == secondary_bold_style())
        .map(|mark| mark.bytes.clone())
        .collect();
    assert_eq!(place.len(), 2);
    assert_eq!(&line[place[1].clone()], " · 1 of 2");
}

#[test]
fn alt_a_moves_to_the_second_form_title() {
    let mut queue = folded(&[form_asked(S_A, "r_1"), form_asked(S_A, "r_2")]);
    assert_eq!(queue.on_key(&Key::AltA), Some(PanelKey::Handled));
    assert_eq!(header(&queue), question_title(S_A, Some(1), Some((2, 2))));
}

#[test]
fn answering_the_first_form_leaves_the_second_without_a_suffix() {
    let mut queue = folded(&[form_asked(S_A, "r_1"), form_asked(S_A, "r_2")]);
    press(&mut queue, Key::Enter, 1);
    assert!(queue.answer("c_1").is_some());
    assert_eq!(header(&queue), question_title(S_A, Some(1), None));
}

#[test]
fn three_forms_title_one_of_three() {
    let queue = folded(&[
        form_asked(S_A, "r_1"),
        form_asked(S_A, "r_2"),
        form_asked(S_A, "r_3"),
    ]);
    assert_eq!(header(&queue), question_title(S_A, Some(1), Some((1, 3))));
}

#[test]
fn a_form_behind_an_approval_counts_both() {
    let mut queue = folded(&[
        standing_ask(S_A, "a_1", "r_a", "ls"),
        form_asked(S_A, "r_f"),
    ]);
    assert!(queue.open_first());
    assert_eq!(header(&queue), header_text(1, 2, S_A));
    assert_eq!(queue.on_key(&Key::Esc), Some(PanelKey::Handled));
    assert_eq!(header(&queue), question_title(S_A, Some(1), Some((2, 2))));
}

#[test]
fn the_title_names_the_session_or_falls_back_to_its_id() {
    let queue = folded(&[form_asked(S_A, "r_1")]);
    assert_eq!(
        named(&queue, Some("run it"))
            .lines
            .first()
            .cloned()
            .unwrap_or_default(),
        question_title("run it", Some(1), None)
    );
    assert_eq!(header(&queue), question_title(S_A, Some(1), None));
    assert_eq!(
        named(&queue, Some(""))
            .lines
            .first()
            .cloned()
            .unwrap_or_default(),
        question_title(S_A, Some(1), None)
    );
    // Control characters in a name draw as spaces.
    let shown = named(&queue, Some("a\x1bb"));
    let line = shown.lines.first().cloned().unwrap_or_default();
    assert!(line.contains("from a b"), "{line}");
    assert!(!line.chars().any(|ch| ch.is_control()), "{line}");
}

#[test]
fn a_one_question_title_has_no_count() {
    let queue = folded(&[confirm_asked(S_A, "r_c")]);
    assert_eq!(header(&queue), question_title(S_A, None, None));
    assert!(!header(&queue).contains("questions"), "{}", header(&queue));
    let shown = rendered(&queue);
    let marks: Vec<_> = shown
        .marks
        .iter()
        .filter(|mark| mark.line == 0)
        .map(|mark| (mark.bytes.clone(), mark.style))
        .collect();
    assert_eq!(
        marks,
        [
            (0..8, secondary_bold_style()),
            (8..32, secondary_style()),
            (60..80, dim_style()),
        ]
    );
}

#[test]
fn two_one_question_titles_show_their_place() {
    let queue = folded(&[confirm_asked(S_A, "r_c1"), confirm_asked(S_A, "r_c2")]);
    assert_eq!(header(&queue), question_title(S_A, None, Some((1, 2))));
}

/// The queue folds requests through the borrowed decoder: a tool call,
/// a permission request and an interaction question queue, and a line
/// missing a required key queues nothing.
#[test]
fn queue_fold_reads_requests_through_the_borrowed_decoder() {
    let tool = call(S_A, "a_1", "read", serde_json::json!({"path": "a.png"}));
    assert!(
        crate::app::read_ref::<contract::events::ToolCallRequested>(&tool.payload).is_some(),
        "the tool call decodes"
    );
    let ask = standing_ask(S_A, "a_1", "r_1", "npm");
    assert!(
        crate::app::read_ref::<contract::events::PermissionRequested>(&ask.payload).is_some(),
        "the permission request decodes"
    );
    let confirm = confirm_asked(S_A, "r_2");
    assert!(
        crate::app::read_ref::<contract::events::InteractionRequested>(&confirm.payload).is_some(),
        "the interaction question decodes"
    );
    let queue = folded(&[tool, ask, confirm]);
    assert!(!panel(&queue).is_empty(), "the three requests queue");
    // Each malformed line misses a required key, so it queues nothing.
    for line in [
        envelope(
            S_A,
            "tool_call_requested",
            serde_json::json!({"name": "read"}),
            "a_9",
        ),
        envelope(
            S_A,
            "permission_requested",
            serde_json::json!({"request_id": "r_9", "effects": ["executes"], "reversible": true}),
            "a_9",
        ),
        envelope(
            S_A,
            "interaction_requested",
            serde_json::json!({"request_id": "r_9", "kind": "confirm"}),
            "a_9",
        ),
    ] {
        assert!(panel(&folded(&[line])).is_empty(), "no panel opens");
    }
}

/// A standing ask on `prefix` whose request carries the rewrite `keys`
/// (`arguments` and/or `changed_by`) beside the request id. The builders
/// send raw JSON payloads, so the request decodes before the card reads
/// the new keys.
fn rewrite_ask(
    session: &str,
    action: &str,
    id: &str,
    prefix: &str,
    rewrite: serde_json::Value,
) -> contract::Envelope {
    let mut keys = serde_json::json!({"step": "standing_ask",
        "standing_rule": {"scope": "global", "prefix": prefix}});
    if let (Some(into), Some(from)) = (keys.as_object_mut(), rewrite.as_object()) {
        into.extend(from.clone());
    }
    request(session, action, id, keys)
}

/// A read of `path` the guard rewrote to `rewritten`, named by
/// `changed_by`.
fn rewritten_read(
    path: &str,
    rewritten: &str,
    changed_by: serde_json::Value,
) -> Vec<contract::Envelope> {
    vec![
        call(S_A, "a_1", "read", serde_json::json!({"path": path})),
        rewrite_ask(
            S_A,
            "a_1",
            "r_1",
            "read",
            serde_json::json!({"arguments": {"path": rewritten}, "changed_by": changed_by}),
        ),
    ]
}

/// No dim run on the tool row.
fn no_tool_mark(shown: &Panel) {
    assert!(
        shown
            .marks
            .iter()
            .all(|mark| mark.line != 1 || mark.style != dim_style()),
        "no dim mark on the tool row, in {:?}",
        shown.marks
    );
}

#[test]
fn an_approval_rewrite_shows_the_rewritten_summary() {
    let queue = folded(&rewritten_read(
        "a.txt",
        "b.txt",
        serde_json::json!(["fiber.test/guard"]),
    ));
    let shown = rendered(&queue);
    let facts = "runs a command · asked by the global rule read";
    assert_eq!(
        shown.lines,
        vec![
            header_text(1, 1, S_A),
            "read b.txt · via fiber.test/guard".to_owned(),
            facts.to_owned(),
            String::new(),
            "▸ 1 Allow once".to_owned(),
            "  2 Deny  type to add feedback".to_owned(),
            String::new(),
            HINT.to_owned(),
        ]
    );
    assert!(!shown.alert);
    assert_eq!(shown.caret, None);
    assert_eq!(
        shown.marks,
        vec![
            mark(0, 0..15, head_style()),
            mark(0, 15..37, session_style()),
            mark(0, 64..81, dim_style()),
            mark(1, 0..4, tool_style()),
            mark(1, 5..10, bold_style()),
            mark(1, 10..34, dim_style()),
            mark(2, 0..facts.len(), dim_style()),
            mark(4, 0..4, focus_style()),
            mark(4, 4..5, dim_style()),
            mark(4, 6..16, bold_style()),
            mark(5, 2..3, dim_style()),
            mark(5, 8..30, dim_style()),
            mark(7, 0..HINT.len(), dim_style()),
        ]
    );
}

#[test]
fn an_approval_rewrite_ends_the_tool_row_with_the_dim_via_names() {
    let queue = folded(&rewritten_read(
        "a.txt",
        "b.txt",
        serde_json::json!(["fiber.test/guard"]),
    ));
    let shown = rendered(&queue);
    let line = "read b.txt · via fiber.test/guard";
    assert_eq!(shown.lines[1], line);
    assert!(
        shown.marks.contains(&mark(1, 0..4, tool_style())),
        "the bold tool, in {:?}",
        shown.marks
    );
    assert!(
        shown.marks.contains(&mark(1, 5..10, bold_style())),
        "the bold rewritten summary, in {:?}",
        shown.marks
    );
    assert!(
        shown.marks.contains(&mark(1, 10..line.len(), dim_style())),
        "the dim via mark ending the row, in {:?}",
        shown.marks
    );
}

#[test]
fn an_approval_rewrite_without_changed_by_draws_no_mark() {
    for rewrite in [
        serde_json::json!({"arguments": {"path": "b.txt"}}),
        serde_json::json!({"arguments": {"path": "b.txt"}, "changed_by": []}),
    ] {
        let queue = folded(&[
            call(S_A, "a_1", "read", serde_json::json!({"path": "a.txt"})),
            rewrite_ask(S_A, "a_1", "r_1", "read", rewrite),
        ]);
        let shown = rendered(&queue);
        assert_eq!(shown.lines[1], "read b.txt");
        no_tool_mark(&shown);
    }
}

#[test]
fn an_approval_rewrite_changed_by_without_arguments_changes_nothing() {
    let queue = folded(&[
        call(S_A, "a_1", "read", serde_json::json!({"path": "a.txt"})),
        rewrite_ask(
            S_A,
            "a_1",
            "r_1",
            "read",
            serde_json::json!({"changed_by": ["fiber.test/guard"]}),
        ),
    ]);
    let shown = rendered(&queue);
    assert_eq!(shown.lines[1], "read a.txt");
    no_tool_mark(&shown);
}

#[test]
fn an_approval_rewrite_old_request_without_keys_shows_the_requested_summary() {
    let queue = folded(&[
        call(S_A, "a_1", "read", serde_json::json!({"path": "a.txt"})),
        standing_ask(S_A, "a_1", "r_1", "read"),
    ]);
    let shown = rendered(&queue);
    assert_eq!(shown.lines[1], "read a.txt");
    no_tool_mark(&shown);
}

#[test]
fn an_approval_rewrite_reraise_replaces_the_rewrite_and_keeps_typed_text() {
    let mut queue = folded(&rewritten_read(
        "a.txt",
        "b.txt",
        serde_json::json!(["fiber.test/guard"]),
    ));
    for ch in "note".chars() {
        press(&mut queue, Key::Char(ch), 1);
    }
    queue.fold(&rewrite_ask(
        S_A,
        "a_1",
        "r_1",
        "read",
        serde_json::json!({"arguments": {"path": "c.txt"}, "changed_by": ["fiber.test/other"]}),
    ));
    let shown = rendered(&queue);
    assert_eq!(shown.lines[1], "read c.txt · via fiber.test/other");
    assert!(
        shown
            .marks
            .contains(&mark(1, 10..shown.lines[1].len(), dim_style())),
        "the latest names, in {:?}",
        shown.marks
    );
    assert_eq!(row(&queue, 5), "▸ 2 Deny  note");
}

#[test]
fn an_approval_rewrite_reraise_without_keys_restores_the_requested_summary() {
    let mut queue = folded(&rewritten_read(
        "a.txt",
        "b.txt",
        serde_json::json!(["fiber.test/guard"]),
    ));
    for ch in "note".chars() {
        press(&mut queue, Key::Char(ch), 1);
    }
    queue.fold(&standing_ask(S_A, "a_1", "r_1", "read"));
    let shown = rendered(&queue);
    assert_eq!(shown.lines[1], "read a.txt");
    no_tool_mark(&shown);
    assert_eq!(row(&queue, 5), "▸ 2 Deny  note");
}

#[test]
fn an_approval_rewrite_without_a_requested_call_draws_no_tool_row() {
    let queue = folded(&[rewrite_ask(
        S_A,
        "a_1",
        "r_1",
        "read",
        serde_json::json!({"arguments": {"path": "b.txt"}, "changed_by": ["fiber.test/guard"]}),
    )]);
    let shown = rendered(&queue);
    assert_eq!(
        shown.lines[1],
        "runs a command · asked by the global rule read"
    );
}

#[test]
fn an_approval_rewrite_refolds_identically_live_and_on_replay() {
    let lines = [
        call(S_A, "a_1", "read", serde_json::json!({"path": "a.txt"})),
        rewrite_ask(
            S_A,
            "a_1",
            "r_1",
            "read",
            serde_json::json!({"arguments": {"path": "b.txt"}, "changed_by": ["fiber.test/guard"]}),
        ),
        rewrite_ask(
            S_A,
            "a_1",
            "r_1",
            "read",
            serde_json::json!({"arguments": {"path": "c.txt"}, "changed_by": ["fiber.test/other"]}),
        ),
    ];
    let live = folded(&lines);
    let mut replay = Queue::default();
    for line in &lines {
        replay.fold(line);
    }
    assert_eq!(rendered(&live), rendered(&replay));
}

#[test]
fn an_approval_reraise_rebuilds_request_fields_and_resets_a_gone_choice() {
    let first = review(
        S_A,
        "r_1",
        serde_json::json!({"rule": {"subject": "npm test --watch", "prefix": "npm test"},
            "paths": ["a/b"], "effects": ["reads"]}),
    );
    let mut queue = folded(&[first]);
    assert_eq!(
        row(&queue, 1),
        "reads files · a/b · no rule allows this call"
    );
    for ch in "note".chars() {
        press(&mut queue, Key::Char(ch), 1);
    }
    // From deny back to the session remember choice; feedback stays.
    press(&mut queue, Key::Up, 2);
    assert!(
        row(&queue, 4).starts_with("▸"),
        "on session, in {}",
        row(&queue, 4)
    );
    queue.fold(&review(
        S_A,
        "r_1",
        serde_json::json!({"paths": ["c/d"], "effects": ["writes"], "reversible": false}),
    ));
    let shown = rendered(&queue);
    assert_eq!(
        shown.lines[1], "writes files · c/d · no rule allows this call",
        "the re-raise's effects and paths win"
    );
    assert!(
        shown.lines.iter().all(|line| !line.contains("npm test")),
        "the gone rule offers no remembering rows, in {:?}",
        shown.lines
    );
    assert_eq!(
        shown.lines.len(),
        7,
        "two choices after the rule goes, in {:?}",
        shown.lines
    );
    assert_eq!(shown.lines[3], "▸ 1 Allow once", "reset to the default");
    assert_eq!(shown.lines[4], "  2 Deny  note", "typed feedback stays");
    assert!(
        shown.lines[0].contains("irreversible"),
        "the re-raise's reversibility wins, in {}",
        shown.lines[0]
    );
    // A resume whose hook changes the paths and the rule offers only the
    // new rule's remember choices, keeping the typed feedback.
    queue.fold(&review(
        S_A,
        "r_1",
        serde_json::json!({"rule": {"subject": "npm run build --watch", "prefix": "npm run build"},
            "paths": ["e/f"], "effects": ["reads"], "reversible": true}),
    ));
    let shown = rendered(&queue);
    assert_eq!(
        shown.lines[1], "reads files · e/f · no rule allows this call",
        "the re-raise's effects and paths win"
    );
    assert!(
        shown.lines.iter().all(|line| !line.contains("npm test")),
        "the gone rule offers no remembering rows, in {:?}",
        shown.lines
    );
    assert_eq!(
        shown.lines.len(),
        9,
        "four choices with the new rule, in {:?}",
        shown.lines
    );
    assert_eq!(shown.lines[3], "▸ 1 Allow once", "reset to the default");
    assert_eq!(
        shown.lines[4], "  2 Allow for this session npm run build *",
        "only the new rule's session choice"
    );
    assert_eq!(
        shown.lines[5], "  3 Always allow in this project npm run build *",
        "only the new rule's project choice"
    );
    assert_eq!(shown.lines[6], "  4 Deny  note", "typed feedback stays");
    assert!(
        !shown.lines[0].contains("irreversible"),
        "the re-raise's reversibility wins, in {}",
        shown.lines[0]
    );
}

#[test]
fn an_approval_rewrite_keeps_the_dim_mark_after_a_long_summary() {
    let long = "a/very/long/path/that/keeps/going/on/and/on/file.txt";
    let queue = folded(&rewritten_read(
        "a.txt",
        long,
        serde_json::json!(["fiber.test/guard"]),
    ));
    let shown = rendered(&queue);
    let line = format!("read {long} · via fiber.test/guard");
    assert_eq!(shown.lines[1], line);
    assert!(
        shown.marks.contains(&mark(1, 0..4, tool_style())),
        "the bold tool, in {:?}",
        shown.marks
    );
    assert!(
        shown
            .marks
            .contains(&mark(1, 5..5 + long.len(), bold_style())),
        "the bold rewritten summary, in {:?}",
        shown.marks
    );
    assert!(
        shown
            .marks
            .contains(&mark(1, 5 + long.len()..line.len(), dim_style())),
        "the dim via mark ending the row, in {:?}",
        shown.marks
    );
}

/// A renderer for approval-slot tests. It returns exact choice labels, but
/// reports clicks as handled so native choice routing must bypass `on_click`.
#[derive(Debug)]
struct ApprovalSlotRenderer {
    calls: Cell<usize>,
    clicks: Cell<usize>,
    wrong_count: bool,
}

impl ApprovalSlotRenderer {
    fn new(wrong_count: bool) -> Rc<Self> {
        Rc::new(Self {
            calls: Cell::new(0),
            clicks: Cell::new(0),
            wrong_count,
        })
    }
}

impl Renderer for ApprovalSlotRenderer {
    fn name(&self) -> &str {
        "approval-test"
    }

    fn fills(&self, slot: &str) -> bool {
        slot == "approval"
    }

    fn render(
        &self,
        _ctx: &SessionCtx,
        _slot: &str,
        input: &RendererInput<'_>,
        width: u16,
        builtin: &dyn Fn(&RendererInput<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> Decision {
        self.calls.set(self.calls.get().saturating_add(1));
        let RendererInput::Approval(ValueInput { value, .. }) = input else {
            panic!("approval slot received {input:?}");
        };
        let mut lines = vec![vec![raw("approval replacement")]; builtin(input, width).len()];
        if self.wrong_count {
            lines.pop();
        } else {
            let choices = value["choices"].as_array().expect("choice table");
            let field = value["field"]
                .as_u64()
                .and_then(|line| usize::try_from(line).ok());
            let mut row = 1;
            for choice in choices.iter().rev() {
                let id = choice["id"].as_str().expect("choice id");
                let label = choice["label"].as_str().expect("choice label");
                let at = if id == "deny" {
                    field.map_or_else(
                        || {
                            let at = row;
                            row += 1;
                            at
                        },
                        |line| line.saturating_sub(1),
                    )
                } else {
                    let at = row;
                    row += 1;
                    at
                };
                lines[at] = vec![click_span(label, id)];
            }
        }
        Decision::Draw {
            extension: self.name().to_owned(),
            lines,
        }
    }

    fn on_click(&self, _ctx: &SessionCtx, _slot: &str, _id: &str) -> KeyOutcome {
        self.clicks.set(self.clicks.get().saturating_add(1));
        KeyOutcome::Handled
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormSlotShape {
    Valid,
    Missing,
    Duplicate,
    WrongLabel,
    Stray,
    WrongCount,
}

#[derive(Debug)]
struct QuestionFormSlotRenderer {
    calls: Cell<usize>,
    clicks: Cell<usize>,
    shape: FormSlotShape,
}

impl QuestionFormSlotRenderer {
    fn new(shape: FormSlotShape) -> Rc<Self> {
        Rc::new(Self {
            calls: Cell::new(0),
            clicks: Cell::new(0),
            shape,
        })
    }
}

impl Renderer for QuestionFormSlotRenderer {
    fn name(&self) -> &str {
        "question-form-test"
    }

    fn fills(&self, slot: &str) -> bool {
        slot == "question_form"
    }

    fn render(
        &self,
        _ctx: &SessionCtx,
        _slot: &str,
        input: &RendererInput<'_>,
        width: u16,
        builtin: &dyn Fn(&RendererInput<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> Decision {
        self.calls.set(self.calls.get().saturating_add(1));
        let RendererInput::QuestionForm(ValueInput { value, .. }) = input else {
            panic!("question_form slot received {input:?}");
        };
        let mut lines = vec![vec![raw("form replacement")]; builtin(input, width).len()];
        if self.shape == FormSlotShape::WrongCount {
            lines.pop();
        } else {
            let choices = value["choices"].as_array().expect("choice table");
            let count = lines.len();
            let placed: Vec<_> = choices
                .iter()
                .enumerate()
                .filter(|(at, _)| !(self.shape == FormSlotShape::Missing && *at == 0))
                .collect();
            for (at, choice) in placed {
                let id = choice["id"].as_str().expect("choice id");
                let label = choice["label"].as_str().expect("choice label");
                let mut span = click_span(label, id);
                if self.shape == FormSlotShape::WrongLabel && at == 0 {
                    span.text = "wrong label".to_owned();
                }
                lines[(at + 1) % count] = vec![span];
            }
            match self.shape {
                FormSlotShape::Duplicate => {
                    let choice = choices.first().expect("at least one form choice");
                    lines[0].push(click_span(
                        choice["label"].as_str().expect("choice label"),
                        choice["id"].as_str().expect("choice id"),
                    ));
                }
                FormSlotShape::Stray => lines[0].push(click_span("stray", "stray")),
                FormSlotShape::Valid
                | FormSlotShape::Missing
                | FormSlotShape::WrongLabel
                | FormSlotShape::WrongCount => {}
            }
        }
        Decision::Draw {
            extension: self.name().to_owned(),
            lines,
        }
    }

    fn on_click(&self, _ctx: &SessionCtx, _slot: &str, _id: &str) -> KeyOutcome {
        self.clicks.set(self.clicks.get().saturating_add(1));
        KeyOutcome::Handled
    }
}

/// An alert approval with all four choices available.
fn approval_app() -> App {
    approval_app_with_prefix("npm test", 80, 40)
}

fn approval_app_with_prefix(prefix: &str, width: u16, height: u16) -> App {
    let mut app = crate::app::testkit::attached(width, height);
    app.on_line(crate::app::testkit::hello());
    app.on_line(Line::Session(call(
        S_A,
        "a_1",
        "shell",
        json!({"command": "npm test"}),
    )));
    app.on_line(Line::Session(request(
        S_A,
        "a_1",
        "r_1",
        json!({
            "step": "review",
            "rule": {"subject": "npm test", "prefix": prefix},
            "escalation": {"cause": "consecutive_blocks", "reason": "blocked"}
        }),
    )));
    app
}

/// A connected app showing a two-question form with a multi-choice first tab.
fn form_app() -> App {
    let mut app = crate::app::testkit::attached(80, 40);
    app.on_line(crate::app::testkit::hello());
    app.on_line(Line::Session(crate::app::testkit::envelope_with_metadata(
        EventKind::InteractionRequested,
        contract::SessionId(S_A.to_owned()),
        0,
        None,
        None,
        None,
        json!({
            "request_id": "form_1",
            "kind": "form",
            "fields": [
                {"header": "Build", "question": "Which targets?", "multiSelect": true,
                    "options": [
                        {"label": "debug", "description": "fast build"},
                        {"label": "release"}
                    ]},
                {"header": "Publish", "question": "Which channel?",
                    "options": [{"label": "stable"}, {"label": "edge"}]}
            ]
        })
        .as_object()
        .cloned()
        .unwrap_or_default(),
    )));
    app
}

/// Draws one frame of the attached app.
fn approval_frame(app: &App) -> (Buffer, Vec<Target>) {
    let area = Rect::new(0, 0, 80, 40);
    let mut buffer = Buffer::empty(area);
    let targets = crate::view::render(app, area, &mut buffer, None);
    (buffer, targets)
}

/// The visible text inside a target's cells.
fn target_text(buffer: &Buffer, target: &Target) -> String {
    (target.rect.x..target.rect.right())
        .map(|x| buffer[(x, target.rect.y)].symbol())
        .collect()
}

/// A target whose cells show `label`.
fn approval_target(buffer: &Buffer, targets: &[Target], label: &str) -> Target {
    targets
        .iter()
        .find(|target| target_text(buffer, target).contains(label))
        .copied()
        .unwrap_or_else(|| panic!("no click target shows {label:?}"))
}

/// An extension target whose drawn cells show `label`.
fn extension_target(buffer: &Buffer, targets: &[Target], label: &str) -> Target {
    targets
        .iter()
        .find(|target| {
            matches!(target.id, crate::mouse::TargetId::Extension(_))
                && target_text(buffer, target).contains(label)
        })
        .copied()
        .unwrap_or_else(|| panic!("no extension target shows {label:?}"))
}

/// Clicks a target in the drawn frame.
fn click_approval_target(app: &mut App, targets: &[Target], target: Target) -> Effect {
    let col = target.rect.x;
    let row = target.rect.y;
    let now = fakes::clock::FakeClock::new().now();
    let mut pointer = Pointer::default();
    let _pressed = app.on_mouse_inner(
        &Mouse {
            kind: MouseKind::Press(Button::Left),
            col,
            row,
        },
        targets,
        &mut pointer,
        true,
        now,
    );
    app.on_mouse_inner(
        &Mouse {
            kind: MouseKind::Release,
            col,
            row,
        },
        targets,
        &mut pointer,
        true,
        now,
    )
}

/// The reply payload without its per-command id.
fn reply_value(effect: Effect) -> Value {
    let line = match effect {
        Effect::Send(lines) => lines.into_iter().next().expect("reply line"),
        Effect::SendTracked(lines) => lines.into_iter().next().expect("reply line").line,
        other @ (Effect::None
        | Effect::Quit
        | Effect::ExitTracked(_)
        | Effect::ListFiles
        | Effect::Search { .. }
        | Effect::Editor { .. }
        | Effect::Copy(_)
        | Effect::FindPause { .. }
        | Effect::OpenLink(_)
        | Effect::ReadImage(_)
        | Effect::Feedback { .. }
        | Effect::OpenFile(_)) => panic!("expected a reply, got {other:?}"),
    };
    let mut value: Value = serde_json::from_str(&line).expect("reply JSON");
    value.as_object_mut().and_then(|object| object.remove("id"));
    value
}

/// Answers by pressing Enter on the choice at `down` steps from Once.
fn enter_approval_choice(down: usize) -> Value {
    let mut app = approval_app();
    let now = fakes::clock::FakeClock::new().now();
    for _ in 0..down {
        assert_eq!(app.on_key(Key::Down, now), Effect::None);
    }
    reply_value(app.on_key(Key::Enter, now))
}

#[test]
// The fixed choices and Enter-equivalent clicks (`docs/tui.md`, "The slots").
fn slot_approval_builtin_choice_clicks_answer_as_enter_does() {
    for (label, down) in [
        ("Allow once", 0),
        ("Allow for this session npm test *", 1),
        ("Always allow in this project npm test *", 2),
        ("Deny  type to add feedback", 3),
    ] {
        let mut app = approval_app();
        let (buffer, targets) = approval_frame(&app);
        let target = approval_target(&buffer, &targets, label);
        assert!(!matches!(target.id, crate::mouse::TargetId::Extension(_)));
        let clicked = click_approval_target(&mut app, &targets, target);
        assert!(
            matches!(clicked, Effect::Send(_) | Effect::SendTracked(_)),
            "{label}: target {:?} produced {clicked:?}",
            target.id
        );
        assert_eq!(reply_value(clicked), enter_approval_choice(down), "{label}");
    }
}

#[test]
// Targets stay on their choice label (`docs/tui.md`, "The slots").
fn slot_approval_wrapped_choice_targets_stay_on_visible_label_cells() {
    let prefix = format!("npm test {}", "long".repeat(24));
    let mut app = approval_app_with_prefix(&prefix, 40, 100);
    let area = Rect::new(0, 0, 40, 100);
    let mut buffer = Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buffer, None);
    let session_targets = targets
        .iter()
        .filter(|target| {
            target.id == crate::mouse::TargetId::Approval(crate::approvals::Choice::Session)
        })
        .copied()
        .collect::<Vec<_>>();
    assert!(
        session_targets.len() > 1,
        "the long choice wraps: {session_targets:?}; all targets: {targets:?}; screen:\n{}",
        crate::app::testkit::rows(&buffer).join("\n")
    );
    assert!(
        session_targets
            .iter()
            .all(|target| target.rect.right() <= area.right()),
        "no target extends past the visible panel: {session_targets:?}"
    );
    let panel = app.panel_at(area.width).expect("approval panel");
    let spot = panel
        .approval_spots
        .iter()
        .find(|spot| spot.choice == crate::approvals::Choice::Session)
        .expect("session target span");
    let source_line = &panel.lines[spot.line];
    let raw_line = ratatui::text::Line::raw(source_line.as_str());
    let expected_cells = crate::cells::place(&raw_line, crate::surface::inset(area.width))
        .into_iter()
        .filter(|cell| cell.bytes.start >= spot.label_from)
        .collect::<Vec<_>>();
    let expected_text = expected_cells
        .iter()
        .map(|cell| source_line.get(cell.bytes.clone()).unwrap_or_default())
        .collect::<String>();
    let expected_rows = expected_cells
        .iter()
        .map(|cell| cell.row)
        .collect::<std::collections::BTreeSet<_>>();
    let target_texts = session_targets
        .iter()
        .map(|target| target_text(&buffer, target))
        .collect::<Vec<_>>()
        .concat();
    assert_eq!(target_texts, expected_text);
    assert_eq!(session_targets.len(), expected_rows.len());
    let clicked = click_approval_target(&mut app, &targets, session_targets[0]);
    let mut enter = approval_app_with_prefix(&prefix, 40, 100);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(enter.on_key(Key::Down, now), Effect::None);
    assert_eq!(
        reply_value(clicked),
        reply_value(enter.on_key(Key::Enter, now))
    );
}

#[test]
// Choice clicks use the terminal handler, never `on_click` (`docs/tui.md`, "The slots").
fn slot_approval_replacement_routes_project_click_to_the_native_choice() {
    let mut app = approval_app();
    let renderer = ApprovalSlotRenderer::new(false);
    app.install_renderer(renderer.clone());
    let (buffer, targets) = approval_frame(&app);
    assert!(
        targets
            .iter()
            .all(|target| !matches!(target.id, crate::mouse::TargetId::Approval(_))),
        "a replacement leaves no built-in row-index targets"
    );
    let target = approval_target(&buffer, &targets, "Always allow in this project npm test *");
    assert!(target.rect.width > 0);
    assert!(buffer[(target.rect.x, target.rect.y)].bg == Role::Alert.color());
    let clicked = click_approval_target(&mut app, &targets, target);
    assert!(
        matches!(clicked, Effect::Send(_) | Effect::SendTracked(_)),
        "target {:?} produced {clicked:?}",
        target.id
    );
    assert_eq!(reply_value(clicked), enter_approval_choice(2));
    assert_eq!(
        renderer.clicks.get(),
        0,
        "choice clicks never call on_click"
    );
}

#[test]
fn slot_approval_replacement_routes_each_fixed_choice_to_the_terminal() {
    for (label, down) in [
        ("Allow once", 0),
        ("Allow for this session npm test *", 1),
        ("Always allow in this project npm test *", 2),
        ("Deny  type to add feedback", 3),
    ] {
        let mut app = approval_app();
        let renderer = ApprovalSlotRenderer::new(false);
        app.install_renderer(renderer.clone());
        let (buffer, targets) = approval_frame(&app);
        let target = extension_target(&buffer, &targets, label);
        let clicked = click_approval_target(&mut app, &targets, target);
        assert_eq!(reply_value(clicked), enter_approval_choice(down), "{label}");
        assert_eq!(renderer.clicks.get(), 0, "native choice bypasses on_click");
    }
}

#[test]
// The height, edges, alert tint and ✕ stay built in (`docs/tui.md`, "The slots").
fn slot_approval_replacement_keeps_the_alert_panel_edges_and_height() {
    let mut app = approval_app();
    let renderer = ApprovalSlotRenderer::new(false);
    app.install_renderer(renderer);
    let (buffer, _) = approval_frame(&app);
    let screen = crate::app::testkit::rows(&buffer).join("\n");
    assert!(screen.contains("approval replacement"), "{screen}");
    assert!(screen.contains('▄') && screen.contains('▀'), "{screen}");
    assert!(
        (buffer.area.top()..buffer.area.bottom()).any(|y| {
            (buffer.area.left()..buffer.area.right())
                .any(|x| buffer[(x, y)].bg == Role::Alert.color())
        }),
        "the alert tint stays built in"
    );
}

#[test]
// A drag that leaves a target does not click it (`docs/tui.md`, "Selection and copy").
fn slot_approval_drag_from_a_choice_does_not_answer() {
    let mut app = approval_app();
    let (buffer, targets) = approval_frame(&app);
    let target = approval_target(&buffer, &targets, "Allow once");
    let col = target.rect.x;
    let row = target.rect.y;
    let now = fakes::clock::FakeClock::new().now();
    let mut pointer = Pointer::default();
    assert_eq!(
        app.on_mouse_inner(
            &Mouse {
                kind: MouseKind::Press(Button::Left),
                col,
                row
            },
            &targets,
            &mut pointer,
            true,
            now,
        ),
        Effect::None
    );
    let away = col.saturating_add(target.rect.width).saturating_add(1);
    assert_eq!(
        app.on_mouse_inner(
            &Mouse {
                kind: MouseKind::Drag(Button::Left),
                col: away,
                row
            },
            &targets,
            &mut pointer,
            true,
            now,
        ),
        Effect::None
    );
    let released = app.on_mouse_inner(
        &Mouse {
            kind: MouseKind::Release,
            col,
            row,
        },
        &targets,
        &mut pointer,
        true,
        now,
    );
    assert!(
        !matches!(released, Effect::Send(_) | Effect::SendTracked(_)),
        "dragging away cancels the choice answer"
    );
    assert!(app.panel().is_some(), "the request is still waiting");
}

#[test]
// Wrong shapes fall back (`docs/tui.md`, "The slots") and cache one notice
// (`docs/tui.md`, "When an extension fails").
fn slot_approval_wrong_line_count_falls_back_and_caches_one_notice() {
    let mut app = approval_app();
    let renderer = ApprovalSlotRenderer::new(true);
    app.install_renderer(renderer.clone());
    let (first, targets) = approval_frame(&app);
    app.drawn(&targets);
    let first_text = crate::app::testkit::rows(&first).join("\n");
    assert!(!first_text.contains("approval replacement"), "{first_text}");
    assert!(first_text.contains("Allow once"), "{first_text}");
    assert_eq!(renderer.calls.get(), 1);
    assert_eq!(app.notices.lines().len(), 1);
    let _second = approval_frame(&app);
    assert_eq!(renderer.calls.get(), 1, "the failed input is cached");
    assert_eq!(app.notices.lines().len(), 1);
}

#[test]
// The built-in `field` line keeps its caret and target (`docs/tui.md`, "The slots").
fn slot_approval_feedback_line_stays_builtin_with_its_caret() {
    let mut app = approval_app();
    let now = fakes::clock::FakeClock::new().now();
    for ch in "note".chars() {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    let renderer = ApprovalSlotRenderer::new(false);
    app.install_renderer(renderer);
    let (buffer, targets) = approval_frame(&app);
    let native = targets
        .iter()
        .filter(|target| matches!(target.id, crate::mouse::TargetId::Approval(_)));
    assert_eq!(native.count(), 1);
    assert!(targets.iter().any(|target| {
        target.id == crate::mouse::TargetId::Approval(crate::approvals::Choice::Deny)
    }));
    let rows = crate::app::testkit::rows(&buffer);
    let deny = rows
        .iter()
        .position(|row| row.contains("▸ 4 Deny  note"))
        .expect("the terminal draws the feedback row");
    assert!(rows.iter().any(|row| row.contains("approval replacement")));
    let cursor = crate::view::cursor(&app, buffer.area).expect("feedback caret");
    assert_eq!(usize::from(cursor.y), deny);
    assert!(usize::from(cursor.x) > rows[deny].find("Deny  note").unwrap_or_default());
}

/// The exact input label and the extension target for a question-form id.
fn form_choice_target(app: &App, buffer: &Buffer, targets: &[Target], id: &str) -> Target {
    let panel = app.panel().expect("question panel");
    let slot = panel.draw_slot.expect("question-form slot");
    let choices = slot.input.value["choices"]
        .as_array()
        .expect("choice table");
    let choice = choices
        .iter()
        .find(|choice| choice["id"] == id)
        .unwrap_or_else(|| panic!("no question-form choice {id:?}"));
    extension_target(
        buffer,
        targets,
        choice["label"].as_str().expect("choice label"),
    )
}

#[test]
fn slot_form_projects_the_exact_builtin_tab_labels() {
    let app = form_app();
    let panel = app.panel().expect("question panel");
    let choices = panel.draw_slot.expect("question_form slot").input.value["choices"]
        .as_array()
        .expect("choice table")
        .clone();
    for (id, label) in [("tab:1", " ☐ Build "), ("tab:2", " ☐ Publish ")] {
        let choice = choices
            .iter()
            .find(|choice| choice["id"] == id)
            .unwrap_or_else(|| panic!("missing form choice {id:?}"));
        assert_eq!(choice["label"], label, "{id}");
    }
}

#[test]
// Choice ids land on terminal actions and never `on_click` (`docs/tui.md`, "The slots").
fn slot_form_clicks_route_each_visible_choice_family_to_the_terminal() {
    for (id, expected_question) in [
        ("tab:2", Some("Which channel?")),
        ("option:1", Some("Which targets?")),
        ("words", Some("Which targets?")),
        ("next", Some("Which channel?")),
    ] {
        let mut app = form_app();
        let renderer = QuestionFormSlotRenderer::new(FormSlotShape::Valid);
        app.install_renderer(renderer.clone());
        let (buffer, targets) = approval_frame(&app);
        assert!(
            targets
                .iter()
                .all(|target| !matches!(target.id, crate::mouse::TargetId::Form(_))),
            "a replacement leaves no built-in row-index targets"
        );
        let target = form_choice_target(&app, &buffer, &targets, id);
        assert!(matches!(target.id, crate::mouse::TargetId::Extension(_)));
        assert_eq!(
            click_approval_target(&mut app, &targets, target),
            Effect::None,
            "{id}"
        );
        let value = app.panel().unwrap().draw_slot.unwrap().input.value;
        if id == "option:1" {
            assert_eq!(value["options"][0]["chosen"], true);
        } else if id == "words" {
            assert_eq!(value["focus"], "words");
            assert!(value.get("field").is_some());
        } else {
            assert_eq!(value["question"]["text"], expected_question.unwrap());
        }
        assert_eq!(renderer.clicks.get(), 0, "choice ids bypass on_click");
    }
}

#[test]
// Submit-tab choice ids keep their terminal actions (`docs/tui.md`, "The slots").
fn slot_form_submit_targets_note_send_and_chat_keep_native_actions() {
    for id in ["note", "send", "chat"] {
        let mut app = form_app();
        let renderer = QuestionFormSlotRenderer::new(FormSlotShape::Valid);
        app.install_renderer(renderer.clone());
        let (buffer, targets) = approval_frame(&app);
        let tab = form_choice_target(&app, &buffer, &targets, "tab:3");
        assert_eq!(click_approval_target(&mut app, &targets, tab), Effect::None);
        let (buffer, targets) = approval_frame(&app);
        let target = form_choice_target(&app, &buffer, &targets, id);
        let effect = click_approval_target(&mut app, &targets, target);
        match id {
            "note" => {
                assert_eq!(effect, Effect::None);
                let value = app.panel().unwrap().draw_slot.unwrap().input.value;
                assert_eq!(value["focus"], "note");
                assert!(value["note"].is_object());
            }
            "send" | "chat" => {
                assert!(matches!(effect, Effect::Send(_) | Effect::SendTracked(_)));
                let _ = reply_value(effect);
            }
            _ => unreachable!(),
        }
        assert_eq!(renderer.clicks.get(), 0, "choice ids bypass on_click");
    }
}

#[test]
// Wrong shapes fall back (`docs/tui.md`, "The slots") and cache one notice
// (`docs/tui.md`, "When an extension fails").
fn slot_form_wrong_shapes_fall_back_with_one_cached_notice() {
    for shape in [
        FormSlotShape::Missing,
        FormSlotShape::Duplicate,
        FormSlotShape::WrongLabel,
        FormSlotShape::Stray,
        FormSlotShape::WrongCount,
    ] {
        let mut app = form_app();
        let renderer = QuestionFormSlotRenderer::new(shape);
        app.install_renderer(renderer.clone());
        let (buffer, targets) = approval_frame(&app);
        app.drawn(&targets);
        let screen = crate::app::testkit::rows(&buffer).join("\n");
        assert!(!screen.contains("form replacement"), "{shape:?}: {screen}");
        assert!(screen.contains("Which targets?"), "{shape:?}: {screen}");
        assert_eq!(renderer.calls.get(), 1, "{shape:?}");
        assert_eq!(app.notices.lines().len(), 1, "{shape:?}");
        let _second = approval_frame(&app);
        assert_eq!(renderer.calls.get(), 1, "{shape:?}: failed input cached");
        assert_eq!(app.notices.lines().len(), 1, "{shape:?}");
    }
}

/// An attached app holding one approval from `S_A`, shown, and one from
/// `S_B`, waiting behind it.
fn two_session_approvals() -> App {
    let mut app = crate::app::testkit::attached(80, 40);
    app.on_line(crate::app::testkit::hello());
    for (session, action, id) in [(S_A, "a_1", "r_1"), (S_B, "a_2", "r_2")] {
        app.on_line(Line::Session(call(
            session,
            action,
            "shell",
            json!({"command": "npm test"}),
        )));
        app.on_line(Line::Session(request(
            session,
            action,
            id,
            json!({"step": "review"}),
        )));
    }
    app
}

/// The open panel's header text, or `None` when the panel is closed.
fn app_header(app: &App) -> Option<String> {
    app.panel().and_then(|panel| panel.lines.first().cloned())
}

/// `session`'s final process line.
fn fiber_exited(session: &str) -> Line {
    Line::Session(envelope(
        session,
        "fiber_exited",
        json!({"exit_code": 0, "usage": contract::shapes::Usage::default()}),
        "a_x",
    ))
}

/// The feed's `session_left` for `session`, ended `how`.
fn session_left(session: &str, how: &str) -> Line {
    Line::Hub(contract::HubLine {
        kind: contract::HubEventKind::SessionLeft,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: json!({"session_id": session, "how": how, "project": "-w"})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    })
}

#[test]
fn session_exit_by_fiber_exited_retires_only_that_sessions_requests() {
    let mut app = two_session_approvals();
    let before = app_header(&app).expect("the panel is open");
    assert!(
        before.contains(S_A) && before.contains("1 of 2"),
        "{before}"
    );

    app.on_line(fiber_exited(S_A));
    let after = app_header(&app).expect("the other session's request stays");
    assert!(after.contains(S_B) && after.contains("1 of 1"), "{after}");

    app.on_line(fiber_exited(S_B));
    assert_eq!(app_header(&app), None, "the panel closes with the last one");
}

#[test]
fn session_exit_by_session_left_retires_only_that_sessions_requests() {
    let mut app = two_session_approvals();
    app.on_line(session_left(S_B, "exited"));
    let after = app_header(&app).expect("the shown request stays");
    assert!(after.contains(S_A) && after.contains("1 of 1"), "{after}");

    app.on_line(session_left(S_A, "exited"));
    assert_eq!(app_header(&app), None, "the panel closes with the last one");
}

#[test]
fn an_ordinary_attached_session_line_keeps_requests_and_reconnects_normally() {
    let mut app = two_session_approvals();
    let before = app_header(&app).expect("the panel is open");
    app.on_line(Line::Session(envelope(
        S_A,
        "turn_started",
        json!({"input": []}),
        "a_turn",
    )));

    let after = app_header(&app).expect("an ordinary line does not retire approvals");
    assert_eq!(after, before);
    app.disconnected();
    assert_eq!(
        app.next_retry(),
        Some(std::time::Duration::from_millis(500)),
        "an ordinary session event does not mark the session stopped"
    );
    assert_eq!(
        app.banner().as_deref(),
        Some("Connection lost · reconnecting (attempt 1)…")
    );
}

#[test]
fn retiring_the_shown_session_advances_past_unrelated_requests_before_it() {
    let mut queue = folded(&[
        call(S_B, "a_before", "shell", json!({"command": "npm test"})),
        request(S_B, "a_before", "r_before", json!({"step": "review"})),
        request(S_A, "a_shown", "r_shown", json!({"step": "review"})),
        call(S_B, "a_after", "shell", json!({"command": "cargo test"})),
        request(S_B, "a_after", "r_after", json!({"step": "review"})),
    ]);
    queue.open_request(&contract::SessionId(S_A.to_owned()), "r_shown");
    assert_eq!(header(&queue), header_text(2, 3, S_A));

    queue.retire_session(&contract::SessionId(S_A.to_owned()));

    assert_eq!(
        header(&queue),
        header_text(2, 2, S_B),
        "the request that followed the shown one remains selected"
    );
    let displayed = panel(&queue).join("\n");
    assert!(displayed.contains("cargo test"), "{displayed}");
    assert!(!displayed.contains("npm test"), "{displayed}");
}

#[test]
fn retiring_a_session_preserves_other_sessions_call_associations() {
    let mut queue = folded(&[
        request(S_A, "a_a", "r_a", json!({"step": "review"})),
        call(S_B, "a_b", "shell", json!({"command": "npm test"})),
    ]);
    queue.retire_session(&contract::SessionId(S_A.to_owned()));
    queue.fold(&request(S_B, "a_b", "r_b", json!({"step": "review"})));
    queue.open_request(&contract::SessionId(S_B.to_owned()), "r_b");

    let displayed = panel(&queue).join("\n");
    assert!(displayed.contains("shell npm test"), "{displayed}");
}

#[test]
fn retiring_a_session_preserves_other_sessions_decline_ownership() {
    let mut queue = folded(&[
        form_asked(S_A, "r_a"),
        envelope(
            S_B,
            "interaction_requested",
            json!({
                "request_id": "r_b",
                "kind": "confirm",
                "prompt": "Continue?",
                "action_ids": ["a_b"]
            }),
            "a_b",
        ),
    ]);
    queue.open_request(&contract::SessionId(S_B.to_owned()), "r_b");
    assert!(queue.decline("c_decline").is_some());

    queue.retire_session(&contract::SessionId(S_A.to_owned()));

    assert_eq!(
        queue.declined("c_decline"),
        Some(contract::SessionId(S_B.to_owned()))
    );
    assert_eq!(
        queue.declined("c_decline"),
        None,
        "ownership is consumed once"
    );
}
