use std::path::{Path, PathBuf};

#[test]
fn example_directory_follows_cargo_test_executable_layouts() {
    let cases = [
        ("target/debug/deps/fakes-1234", "target/debug/examples"),
        ("target/release/deps/fakes-1234", "target/release/examples"),
        (
            "target/debug/build/fakes-1234/out/fakes-1234",
            "target/debug/examples",
        ),
        (
            "target/release/build/fakes-1234/out/fakes-1234",
            "target/release/examples",
        ),
        (
            "target/debug/build/fakes/1234/out/fakes-1234",
            "target/debug/examples",
        ),
        (
            "target/release/build/fakes/1234/out/fakes-1234",
            "target/release/examples",
        ),
        (
            "custom-target/debug/deps/fakes-1234",
            "custom-target/debug/examples",
        ),
        (
            "custom-target/release/build/fakes-1234/out/fakes-1234",
            "custom-target/release/examples",
        ),
        (
            "custom-target/release/build/fakes/1234/out/fakes-1234",
            "custom-target/release/examples",
        ),
        (
            "target/debug/build/build/1234/out/fakes-1234",
            "target/debug/examples",
        ),
    ];

    for (executable, expected) in cases {
        assert_eq!(
            crate::example_directory(Path::new(executable)),
            Some(PathBuf::from(expected)),
            "executable {executable}"
        );
    }
}

#[test]
fn example_directory_rejects_paths_just_outside_cargo_test_layouts() {
    for executable in [
        "target/debug/fakes-1234",
        "target/debug/deps-extra/fakes-1234",
        "target/debug/build/fakes-1234/out-extra/fakes-1234",
        "target/debug/builds/fakes-1234/out/fakes-1234",
    ] {
        assert_eq!(
            crate::example_directory(Path::new(executable)),
            None,
            "executable {executable}"
        );
    }
}

#[test]
fn cold_example_source_warms_the_profile_example() {
    let executable = std::env::current_exe().expect("the test binary knows its path");
    let examples = crate::example_directory(&executable).expect("Cargo test executable layout");
    let expected = examples.join("process-extension");
    let source = crate::cold_example_path("process-extension");
    let warmed = source.warm(&["bogus-mode"], 2);

    assert_eq!(warmed.path(), expected);
}

#[test]
fn shared_example_path_is_warmed_and_uses_the_profile_examples_directory() {
    let executable = std::env::current_exe().expect("the test binary knows its path");
    let examples = crate::example_directory(&executable).expect("Cargo test executable layout");
    let expected = examples.join("process-extension");
    let warmed = crate::example_path("process-extension", &["bogus-mode"], 2);

    assert_eq!(warmed.path(), expected);
}

#[test]
#[should_panic(expected = "cargo build --examples")]
fn missing_example_names_the_build_command() {
    let _ = crate::example_path("fiber-5982-missing-example", &[], 0);
}
