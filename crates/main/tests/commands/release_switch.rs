//! The release gate must reject artifacts containing the debug clock control.
use std::path::Path;

fn assert_switch(path: &Path, expected: bool) {
    let bytes = std::fs::read(path);
    assert!(bytes.is_ok(), "reading {}: {bytes:?}", path.display());
    let bytes = bytes.unwrap();
    let found = bytes
        .windows(b"FIBER_TEST_CLOCK".len())
        .any(|part| part == b"FIBER_TEST_CLOCK");
    assert_eq!(found, expected, "debug clock switch in {}", path.display());
}

#[test]
fn release_pair_excludes_the_clock_control_that_debug_pair_contains() {
    assert_switch(&crate::support::fiber_debug_binary(), true);
    assert_switch(Path::new(env!("CARGO_BIN_EXE_fiber-keeper")), true);
    if let Some(binary) = std::env::var_os("FIBER_RELEASE_BIN").filter(|value| !value.is_empty()) {
        let binary = Path::new(&binary);
        assert_switch(binary, false);
        assert_switch(
            &binary
                .parent()
                .expect("release binary has a parent")
                .join("fiber-keeper"),
            false,
        );
    }
}
