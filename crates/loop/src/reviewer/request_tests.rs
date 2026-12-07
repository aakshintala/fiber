//! The lowest declared thinking level (`docs/model-routing.md`, "Thinking"): every
//! `ThinkingLevel::ALL` singleton gives itself, array order is ignored, and no
//! levels give none. The second-stage selector uses the same declared order.

use contract::ThinkingLevel;

use super::{lowest, second_stage};

#[test]
fn every_singleton_gives_itself() {
    for level in ThinkingLevel::ALL {
        assert_eq!(lowest(&[level]), Some(level));
    }
}

#[test]
fn no_levels_give_none() {
    assert_eq!(lowest(&[]), None);
}

#[test]
fn second_stage_uses_the_declared_target() {
    assert_eq!(
        second_stage(&[
            ThinkingLevel::High,
            ThinkingLevel::Medium,
            ThinkingLevel::Low,
        ]),
        Some(ThinkingLevel::Medium)
    );
}

#[test]
fn second_stage_uses_the_highest_declared_level_below_a_missing_target() {
    assert_eq!(
        second_stage(&[
            ThinkingLevel::High,
            ThinkingLevel::Low,
            ThinkingLevel::Minimal,
        ]),
        Some(ThinkingLevel::Low)
    );
}

#[test]
fn second_stage_falls_back_to_baseline_when_no_candidate_is_available() {
    assert_eq!(
        second_stage(&[ThinkingLevel::Xhigh, ThinkingLevel::High]),
        Some(ThinkingLevel::High)
    );
}

#[test]
fn second_stage_keeps_a_single_declared_level() {
    for level in ThinkingLevel::ALL {
        assert_eq!(second_stage(&[level]), Some(level), "{level:?}");
    }
}

#[test]
fn second_stage_keeps_no_declared_level_as_none() {
    assert_eq!(second_stage(&[]), None);
}

#[test]
fn array_order_is_ignored() {
    assert_eq!(
        lowest(&[ThinkingLevel::High, ThinkingLevel::Minimal]),
        Some(ThinkingLevel::Minimal)
    );
}
