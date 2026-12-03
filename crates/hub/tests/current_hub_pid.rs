//! Exercises the production hub PID through its debug-only integration seam.

#[test]
fn production_hub_pid_is_the_running_process() {
    assert_eq!(hub::current_hub_pid_for_test().0, std::process::id());
}
