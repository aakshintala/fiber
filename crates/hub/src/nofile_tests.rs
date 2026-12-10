use super::pick_new_soft;

#[test]
fn nofile_hard_below_cap_uses_hard_limit() {
    assert_eq!(
        pick_new_soft(Some(1024), Some(61440), Some(256)),
        Some(1024)
    );
}

#[test]
fn nofile_unlimited_hard_uses_cap() {
    assert_eq!(pick_new_soft(None, Some(61440), Some(256)), Some(61440));
}

#[test]
fn nofile_soft_above_target_is_never_lowered() {
    assert_eq!(pick_new_soft(Some(512), None, Some(1024)), None);
}
