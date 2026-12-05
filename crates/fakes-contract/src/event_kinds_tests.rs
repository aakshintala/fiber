use super::{
    COUNT_DOC, KindName, Relation, UNORDERED_KINDS, assert_kinds_multiset, assert_order,
    resolve_policy,
};

const ORDER_DOC: &str =
    "`docs/events.md`, \"Preamble\": `preamble_built` follows `session_started`.";

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else {
        "a non-string panic".to_owned()
    }
}

#[test]
fn kind_names_read_wire_names_from_values_strings_and_strs() {
    let event = serde_json::json!({"kind": "turn_started"});
    let owned = String::from("turn_started");
    assert_eq!(event.kind_str(), "turn_started", "{COUNT_DOC}");
    assert_eq!(owned.kind_str(), "turn_started", "{COUNT_DOC}");
    assert_eq!("turn_started".kind_str(), "turn_started", "{COUNT_DOC}");
    assert_kinds_multiset(&[event], &["turn_started"], &[], None, COUNT_DOC);
    assert_kinds_multiset(&[owned], &["turn_started"], &[], None, COUNT_DOC);
}

#[test]
fn a_missing_kind_fails_the_count_assertion() {
    let failed = std::panic::catch_unwind(|| {
        assert_kinds_multiset(
            &["turn_started"],
            &["turn_started", "step_started"],
            &[],
            None,
            COUNT_DOC,
        )
    })
    .expect_err("a missing event kind fails `docs/testing.md`, \"Event streams\"");
    assert!(
        panic_message(failed).contains(COUNT_DOC),
        "the failure cites the count rule: {COUNT_DOC}"
    );
}

#[test]
fn a_duplicated_kind_fails_the_count_assertion() {
    let failed = std::panic::catch_unwind(|| {
        assert_kinds_multiset(
            &["turn_started", "turn_started"],
            &["turn_started"],
            &[],
            None,
            COUNT_DOC,
        )
    })
    .expect_err("a duplicated event kind fails `docs/testing.md`, \"Event streams\"");
    assert!(
        panic_message(failed).contains(COUNT_DOC),
        "the failure cites the count rule: {COUNT_DOC}"
    );
}

#[test]
fn set_aside_kinds_are_ignored_unless_their_counts_are_named() {
    assert!(
        UNORDERED_KINDS.contains(&"clients"),
        "the count rule sets aside clients"
    );
    assert_kinds_multiset(
        &["turn_started", "clients"],
        &["turn_started"],
        &[],
        None,
        COUNT_DOC,
    );
    assert_kinds_multiset(
        &["turn_started", "clients"],
        &["turn_started", "clients"],
        &["clients"],
        None,
        COUNT_DOC,
    );
    assert_kinds_multiset(
        &["turn_started", "job_delta"],
        &["turn_started"],
        &[],
        Some("`docs/testing.md`, \"Event streams\": documented variable progress"),
        COUNT_DOC,
    );
    assert_kinds_multiset(
        &["turn_started", "job_delta"],
        &["turn_started", "job_delta"],
        &[],
        None,
        COUNT_DOC,
    );
    let failed = std::panic::catch_unwind(|| {
        assert_kinds_multiset(
            &["turn_started", "clients"],
            &["turn_started"],
            &["clients"],
            None,
            COUNT_DOC,
        )
    })
    .expect_err("a counted set-aside event remains in `docs/testing.md`, \"Event streams\"");
    assert!(
        panic_message(failed).contains(COUNT_DOC),
        "the failure cites the count rule: {COUNT_DOC}"
    );
}

#[test]
fn policy_resolution_accepts_consistent_inputs_and_rejects_contradictions() {
    assert!(
        resolve_policy(&["turn_started"], &[], None).is_ok(),
        "a consistent policy follows the count rule: {COUNT_DOC}"
    );
    assert!(
        resolve_policy(&["clients"], &[], None).is_err(),
        "an expected set-aside kind must be counted: {COUNT_DOC}"
    );
    assert!(
        resolve_policy(
            &["job_delta"],
            &[],
            Some("the documented progress exception")
        )
        .is_err(),
        "an excluded kind cannot also be expected: {COUNT_DOC}"
    );
}

#[test]
fn after_checks_an_ordered_subsequence_and_rejects_its_reverse() {
    assert_order(
        &["session_started", "turn_started", "preamble_built"],
        ("turn_started", "preamble_built"),
        Relation::After,
        ORDER_DOC,
    );
    let failed = std::panic::catch_unwind(|| {
        assert_order(
            &["preamble_built", "turn_started"],
            ("turn_started", "preamble_built"),
            Relation::After,
            ORDER_DOC,
        )
    })
    .expect_err("the reversed pair violates the promise in `docs/events.md`, \"Preamble\"");
    assert!(
        panic_message(failed).contains(ORDER_DOC),
        "the failure cites the promising line: {ORDER_DOC}"
    );
}

#[test]
fn just_before_checks_adjacency_after_set_aside_projection() {
    assert_order(
        &["preamble_built", "clients", "turn_started"],
        ("preamble_built", "turn_started"),
        Relation::JustBefore,
        ORDER_DOC,
    );
    let failed = std::panic::catch_unwind(|| {
        assert_order(
            &["preamble_built", "turn_started", "tool_call_started"],
            ("preamble_built", "tool_call_started"),
            Relation::JustBefore,
            ORDER_DOC,
        )
    })
    .expect_err("an ordered event breaks the promise in `docs/events.md`, \"Preamble\"");
    assert!(
        panic_message(failed).contains(ORDER_DOC),
        "the failure cites the promising line: {ORDER_DOC}"
    );
}
