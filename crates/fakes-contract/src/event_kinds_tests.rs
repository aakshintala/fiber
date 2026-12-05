use contract::events::EventKind;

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
fn kind_names_resolve_values_strings_and_strs_to_typed_kinds() {
    let event = serde_json::json!({
        "kind": "turn_started",
        "session_id": "s_test",
        "ts": 0,
        "schema_version": 1,
        "payload": {},
    });
    let owned = String::from("turn_started");
    let expected = EventKind::from_name("turn_started");
    assert_eq!(event.kind(), expected, "{COUNT_DOC}");
    assert_eq!(owned.kind(), expected, "{COUNT_DOC}");
    assert_eq!("turn_started".kind(), expected, "{COUNT_DOC}");
    assert_kinds_multiset(
        &[event],
        std::slice::from_ref(&expected),
        &[],
        None,
        COUNT_DOC,
    );
    assert_kinds_multiset(
        &[owned],
        std::slice::from_ref(&expected),
        &[],
        None,
        COUNT_DOC,
    );
    assert_kinds_multiset(
        std::slice::from_ref(&expected),
        std::slice::from_ref(&expected),
        &[],
        None,
        COUNT_DOC,
    );
}

#[test]
fn a_kind_only_value_is_read_as_a_typed_event_kind() {
    let value = serde_json::json!({"kind": "turn_started"});
    assert_eq!(
        value.kind(),
        EventKind::from_name("turn_started"),
        "{COUNT_DOC}"
    );
}

#[test]
fn missing_kind_validation_rejects_a_value_without_kind() {
    let error =
        super::value_kind(&serde_json::json!({})).expect_err("a value without `kind` is invalid");
    assert!(error.contains("missing field `kind`"), "{error}");
}

#[test]
fn unknown_kind_validation_rejects_an_unrecognized_kind() {
    let error = super::value_kind(&serde_json::json!({"kind": "not_a_session_event"}))
        .expect_err("an unrecognized kind is not a session event");
    assert!(error.contains("not_a_session_event"), "{error}");
    assert!(error.contains("RULING-5482-3"), "{error}");
}

#[test]
fn a_missing_event_kind_fails_the_count_assertion() {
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
        UNORDERED_KINDS.contains(&EventKind::from_name("clients")),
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
        resolve_policy(&[EventKind::from_name("turn_started")], &[], None).is_ok(),
        "a consistent policy follows the count rule: {COUNT_DOC}"
    );
    assert!(
        resolve_policy(&[EventKind::from_name("clients")], &[], None).is_err(),
        "an expected set-aside kind must be counted: {COUNT_DOC}"
    );
    assert!(
        resolve_policy(
            &[EventKind::from_name("job_delta")],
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
