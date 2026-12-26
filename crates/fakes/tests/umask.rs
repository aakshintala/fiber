//! The isolated umask helper must run its named test in a child.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]

#[test]
fn umask_helper_requires_the_named_child_test_to_run() {
    let result = std::panic::catch_unwind(|| {
        fakes::under_group_writable_umask("umask::there_is_no_such_test")
    });
    assert!(result.is_err(), "a missing child test must fail the caller");
}

#[test]
fn umask_helper_returns_the_child_branch_only_in_a_child_with_umask_0002() {
    let child = std::env::var_os("FIBER_TEST_UMASK_CHILD").is_some();
    let result = fakes::under_group_writable_umask(concat!(
        module_path!(),
        "::umask_helper_returns_the_child_branch_only_in_a_child_with_umask_0002"
    ));
    assert_eq!(result, child);
    if child {
        let actual = rustix::process::umask(rustix::fs::Mode::from_bits_truncate(0o002));
        assert_eq!(actual, rustix::fs::Mode::from_bits_truncate(0o002));
    }
}
