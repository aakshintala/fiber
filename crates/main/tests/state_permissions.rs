//! The real hub startup tightens existing state and records its notices.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]

use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

#[test]
fn hub_start_tightens_extension_and_project_state_with_notices() {
    let root = fakes::TempDir::new("hub-start-private-state");
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    let extensions = home.join("extensions");
    let protected = home.join("projects/example/protected-paths");
    for dir in [&extensions, &protected, &workspace] {
        std::fs::create_dir_all(dir).unwrap();
    }
    for dir in [&extensions, &protected] {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o775)).unwrap();
    }
    // A bad config stops the hub after startup normalization and diagnostics.
    std::fs::write(home.join("config.json"), b"not json").unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_fiber"))
        .args(["hub", "serve"])
        .env("FIBER_HOME", &home)
        .current_dir(&workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let output = fakes::wait_output(child, "hub with invalid configuration");
    assert!(!output.status.success());
    let log = std::fs::read_to_string(home.join("logs/hub.log")).unwrap();
    for dir in [&extensions, &protected] {
        assert_eq!(
            std::fs::metadata(dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            log.lines()
                .filter(|line| line.contains("permissions_tightened")
                    && line.contains(&dir.display().to_string()))
                .count(),
            1,
            "{log}"
        );
    }
}
