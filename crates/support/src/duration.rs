//! Whole milliseconds in an elapsed duration.

use std::time::Duration;

/// Whole milliseconds in `elapsed`: truncated, saturating to `u64::MAX`.
pub fn duration_ms(elapsed: Duration) -> u64 {
    elapsed.as_millis().try_into().unwrap_or(u64::MAX)
}

#[cfg(test)]
#[path = "duration_tests.rs"]
mod tests;
