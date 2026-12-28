//! A shipped debug control would let inherited environment alter deadlines.
use super::run;
use fakes::TempDir;

#[test]
fn rejects_the_control_at_every_position_in_binary_bytes() {
    let directory = TempDir::new("release-switch");
    let file = directory.path().join("fiber");
    let paths = vec![file.display().to_string()];
    for bytes in [
        b"FIBER_TEST_CLOCK\xff".as_slice(),
        b"\xffFIBER_TEST_CLOCK\0",
        b"\xffFIBER_TEST_CLOCK",
    ] {
        std::fs::write(&file, bytes).unwrap();
        let error = run(&paths).unwrap_err();
        assert!(error.contains(&paths[0]), "{error}");
        assert!(error.contains("FIBER_TEST_CLOCK"), "{error}");
    }
    std::fs::write(&file, b"\xffreleased binary\0").unwrap();
    assert_eq!(run(&paths), Ok(true));
}

#[test]
fn every_supplied_file_must_be_readable_and_clean() {
    let directory = TempDir::new("release-switch-inputs");
    let first = directory.path().join("fiber");
    let second = directory.path().join("fiber-keeper");
    std::fs::write(&first, b"clean").unwrap();
    let paths = vec![first.display().to_string(), second.display().to_string()];
    let error = run(&paths).unwrap_err();
    assert!(error.contains(&paths[1]), "{error}");
    std::fs::write(&second, b"FIBER_TEST_CLOCK").unwrap();
    let error = run(&paths).unwrap_err();
    assert!(error.contains(&paths[1]), "{error}");
    assert!(run(&[directory.path().display().to_string()]).is_err());
    assert!(run(&[]).is_err());
}
