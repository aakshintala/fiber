use std::time::Duration;

use super::duration_ms;

#[test]
fn zero_duration_is_zero_milliseconds() {
    assert_eq!(duration_ms(Duration::ZERO), 0);
}

#[test]
fn one_millisecond_stays_one_millisecond() {
    assert_eq!(duration_ms(Duration::from_millis(1)), 1);
}

#[test]
fn a_large_exact_duration_stays_exact() {
    assert_eq!(
        duration_ms(Duration::from_millis(u64::MAX - 1)),
        u64::MAX - 1
    );
}

#[test]
fn durations_larger_than_u64_milliseconds_saturate() {
    assert_eq!(duration_ms(Duration::new(u64::MAX, 1)), u64::MAX);
}
