//! Arithmetic for raising the hub's open-file soft limit.

/// Picks a soft limit that is no lower than the current limit.
#[cfg(test)]
pub(crate) fn pick_new_soft(
    _hard: Option<u64>,
    _cap: Option<u64>,
    _current: Option<u64>,
) -> Option<u64> {
    None
}

#[cfg(test)]
#[path = "nofile_tests.rs"]
mod tests;
