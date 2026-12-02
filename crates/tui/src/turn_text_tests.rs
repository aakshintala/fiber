//! Tests for whole-turn paging (`docs/tui.md`, "History and paging"): which
//! pages hold a turn at its boundaries, and that requesting a turn's pages
//! and releasing them are observable in what the next load asks for.

use super::{pages_for_turn, request_turn};
use crate::window::Pages;
use contract::events::EventKind;

const SESSION: &str = "s_aaaaaaaaaaaaaaaa";

/// Pages cut inside turn 0 and at turn 2: page 0 holds turn 0's tail, page 1
/// holds turns 0 and 1, page 2 is the open page from turn 2 on.
fn split() -> (Vec<usize>, Vec<bool>) {
    (vec![0, 0, 2], vec![true, false, false])
}

#[test]
fn pages_for_turn_starts_before_and_ends_after_a_turn() {
    let (firsts, cuts) = split();
    // Turn 0 spans the cut pages; turn 1 ends page 1; turn 2 opens the last
    // page; a turn past every first still lands on the open page.
    assert_eq!(pages_for_turn(&firsts, &cuts, 3, 0), vec![0, 1]);
    assert_eq!(pages_for_turn(&firsts, &cuts, 3, 1), vec![1]);
    assert_eq!(pages_for_turn(&firsts, &cuts, 3, 2), vec![2]);
    assert_eq!(pages_for_turn(&firsts, &cuts, 3, 5), vec![2]);
}

#[test]
fn pages_for_turn_keeps_a_cut_pages_tail_with_its_turn() {
    // One turn across three pages: two step cuts inside turn 2.
    let firsts = vec![2, 2, 2];
    let cuts = vec![true, true, false];
    assert_eq!(pages_for_turn(&firsts, &cuts, 3, 2), vec![0, 1, 2]);
}

#[test]
fn request_turn_pins_only_what_its_copy_does_not_hold() {
    let mut pages = fold_all(&turn_cut_session());
    pages.trim(usize::MAX / 2, 1);
    assert!(pages.part(0).is_none(), "page 0 stays resident");
    let missing = request_turn(&mut pages, 0, &[]);
    assert_eq!(missing, vec![0]);
    // The pending copy's page is asked for: it loads before the copy runs.
    let page = pages
        .index()
        .pages()
        .first()
        .expect("page 0 exists")
        .clone();
    let want = (page.session.clone(), page.first_seq..=page.last_seq);
    let asked = pages.needs(usize::MAX / 2, 1);
    assert!(
        asked.contains(&want),
        "the copy waits on page 0 in its session: {asked:?}"
    );
    // The pending copy holds page 0 already: asking again waits on the
    // same page.
    assert_eq!(request_turn(&mut pages, 0, &missing), vec![0]);
    let again = pages.needs(usize::MAX / 2, 1);
    assert!(
        again.contains(&want),
        "the second press waits on nothing new: {again:?}"
    );
    // Releasing page 0 ends that need.
    pages.unwant(0);
    let released = pages.needs(usize::MAX / 2, 1);
    assert!(
        !released.contains(&want),
        "the released page waits no more: {released:?}"
    );
}

/// One line of a session that cuts pages, numbered from `seq`.
fn envelope(
    seq: u64,
    kind: &str,
    action: Option<&str>,
    payload: serde_json::Value,
) -> contract::Envelope {
    {
        let mut __fiber_test_value = crate::app::testkit::envelope("", "", serde_json::json!({}));
        __fiber_test_value.kind = EventKind::from_name(kind);
        __fiber_test_value.session_id = contract::SessionId(SESSION.to_owned());
        __fiber_test_value.ts = seq.saturating_mul(1_000);
        __fiber_test_value.schema_version = contract::SCHEMA_VERSION;
        __fiber_test_value.turn_id = None;
        __fiber_test_value.action_id = action.map(|id| contract::ActionId(id.to_owned()));
        __fiber_test_value.seq = Some(contract::Seq(seq));
        __fiber_test_value.payload = payload.as_object().cloned().unwrap_or_default();
        __fiber_test_value
    }
}

fn turn_started(seq: &mut u64, out: &mut Vec<contract::Envelope>, text: &str) {
    out.push(envelope(
        *seq,
        "turn_started",
        None,
        serde_json::json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": text}]}]}),
    ));
    *seq = seq.saturating_add(1);
}

/// Two turns with enough lines between their starts to cut a page: the
/// second page opens on turn 1.
fn turn_cut_session() -> Vec<contract::Envelope> {
    let mut out = Vec::new();
    let mut seq = 0u64;
    turn_started(&mut seq, &mut out, "go");
    for _ in 0..70 {
        out.push(envelope(seq, "unknown", None, serde_json::json!({})));
        seq = seq.saturating_add(1);
    }
    out.push(envelope(
        seq,
        "turn_completed",
        None,
        serde_json::json!({"outcome": "completed"}),
    ));
    seq = seq.saturating_add(1);
    turn_started(&mut seq, &mut out, "next");
    out.push(envelope(
        seq,
        "turn_completed",
        None,
        serde_json::json!({"outcome": "completed"}),
    ));
    out
}

/// One turn with a confirmed step cut: the first page closes inside turn 0.
fn step_cut_session() -> Vec<contract::Envelope> {
    let mut out = Vec::new();
    let mut seq = 0u64;
    turn_started(&mut seq, &mut out, "go");
    for _ in 0..70 {
        out.push(envelope(seq, "unknown", None, serde_json::json!({})));
        seq = seq.saturating_add(1);
    }
    out.push(envelope(seq, "step_started", None, serde_json::json!({})));
    seq = seq.saturating_add(1);
    out.push(envelope(
        seq,
        "assistant_message_started",
        Some("a_m"),
        serde_json::json!({}),
    ));
    seq = seq.saturating_add(1);
    out.push(envelope(
        seq,
        "text_completed",
        Some("a_m"),
        serde_json::json!({"text": "reply"}),
    ));
    seq = seq.saturating_add(1);
    out.push(envelope(
        seq,
        "assistant_message_completed",
        Some("a_m"),
        serde_json::json!({"outcome": "completed"}),
    ));
    seq = seq.saturating_add(1);
    out.push(envelope(
        seq,
        "turn_completed",
        None,
        serde_json::json!({"outcome": "completed"}),
    ));
    out
}

fn fold_all(session: &[contract::Envelope]) -> Pages {
    let mut pages = Pages::new(80);
    for line in session {
        pages.apply(line);
    }
    pages
}

#[test]
fn page_first_reports_the_turn_each_page_opens_on() {
    let pages = fold_all(&turn_cut_session());
    assert!(pages.page_count() > 1, "no page cut");
    assert_eq!(pages.page_first(0), Some(0));
    // The cut at the second turn_started opens its page on turn 1, not 0.
    assert_eq!(pages.page_first(1), Some(1));
}

#[test]
fn page_cut_marks_a_page_closed_inside_its_turn() {
    let pages = fold_all(&step_cut_session());
    assert!(pages.page_count() > 1, "no page cut");
    assert!(pages.page_cut(0), "no page closed inside its turn");
}

#[test]
fn page_cut_is_clear_where_no_page_closed_inside_a_turn() {
    let pages = fold_all(&turn_cut_session());
    // A turn cut is not a step cut, and the open page never closed.
    assert!(!pages.page_cut(0), "a turn cut is not a step cut");
    assert!(
        !pages.page_cut(pages.page_count() - 1),
        "the open page never closed"
    );
}

/// One turn whose input carries the sender's message beside the
/// driver's.
fn sender_message_session() -> Vec<contract::Envelope> {
    let mut out = Vec::new();
    let mut seq = 0u64;
    out.push(envelope(
        seq,
        "turn_started",
        None,
        serde_json::json!({"input": [
            {"type": "message", "source": "driver", "content": [{"type": "text", "text": "go"}]},
            {"type": "message", "source": "session", "from_session_id": "s_bbbbbbbbbbbbbbbb",
             "content": [{"type": "text", "text": "please check"}]},
        ]}),
    ));
    seq = seq.saturating_add(1);
    out.push(envelope(
        seq,
        "text_completed",
        Some("m_1"),
        serde_json::json!({"text": "a reply"}),
    ));
    seq = seq.saturating_add(1);
    out.push(envelope(
        seq,
        "turn_completed",
        None,
        serde_json::json!({"outcome": "completed"}),
    ));
    out
}

#[test]
fn whole_turn_text_uses_the_current_name_across_renames_clears_and_fresh_pages() {
    let session = sender_message_session();
    let sender = contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned());
    let mut pages = fold_all(&session);
    let named = |name: &str| {
        std::sync::Arc::new(std::collections::HashMap::from([(
            sender.clone(),
            name.to_owned(),
        )]))
    };
    pages.set_session_labels(named("worker"));
    let text = pages.turn_text(0).expect("the turn has text");
    assert!(text.contains("worker · 00:00"), "{text}");
    assert!(text.contains("please check"), "{text}");
    assert!(
        !text.contains('─'),
        "the labelled rule is decoration: {text}"
    );
    // A rename reaches the resident page's whole-turn text.
    pages.set_session_labels(named("renamed"));
    let text = pages.turn_text(0).expect("the turn has text");
    assert!(text.contains("renamed · 00:00"), "{text}");
    assert!(!text.contains("worker · 00:00"), "{text}");
    // A cleared conversation keeps the names it learned.
    pages.clear();
    for line in &session {
        pages.apply(line);
    }
    let text = pages.turn_text(0).expect("the turn has text");
    assert!(text.contains("renamed · 00:00"), "{text}");
    // A fresh window, as a swapped screen opens, inherits them too.
    let mut swap = pages.fresh();
    for line in &session {
        swap.apply(line);
    }
    let text = swap.turn_text(0).expect("the turn has text");
    assert!(text.contains("renamed · 00:00"), "{text}");
}
