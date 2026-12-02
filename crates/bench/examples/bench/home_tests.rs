use std::fs;
use std::time::Duration;

use fakes::TempDir;
use serde_json::{Value, json};

use super::{Home, config, read_logs, write_config};

#[test]
fn a_new_home_seeds_a_fresh_catalog_cache() {
    let exe = std::env::current_exe().expect("the test binary has a path");
    let home = Home::new(&exe).expect("a home copies the test binary");
    let cache = home.home().join("cache/models.dev/api.json");
    let value: Value =
        serde_json::from_slice(&fs::read(&cache).expect("the models.dev cache exists"))
            .expect("the models.dev cache is JSON");
    assert!(value.is_object(), "the catalogue is an object: {value}");
    let modified = fs::metadata(&cache)
        .expect("the cache metadata exists")
        .modified()
        .expect("the cache has a modification time");
    let refresh_after = Duration::from_secs(24 * 60 * 60);
    assert!(
        !extensions::models_dev::should_fetch(
            &home.home(),
            true,
            Some(refresh_after),
            modified + Duration::from_secs(60 * 60),
        ),
        "a one-hour-old catalogue does not need a fetch"
    );
    assert!(
        extensions::models_dev::should_fetch(
            &home.home(),
            true,
            Some(refresh_after),
            modified + Duration::from_secs(25 * 60 * 60),
        ),
        "a 25-hour-old catalogue needs a fetch"
    );
}

#[test]
fn a_new_home_copies_a_colocated_keeper_binary() {
    let source = TempDir::new("binary-pair");
    let fiber = source.path().join("fiber");
    let keeper = source.path().join("fiber-keeper");
    fs::write(&fiber, b"fiber").unwrap();
    fs::write(&keeper, b"keeper").unwrap();

    let home = Home::new(&fiber).expect("a home copies the binary pair");

    assert_eq!(fs::read(home.fiber()).unwrap(), b"fiber");
    assert_eq!(
        fs::read(home.root().join("fiber-keeper")).unwrap(),
        b"keeper"
    );
}

#[test]
fn config_without_diagnostics_is_the_default_install() {
    assert_eq!(
        config(false, None),
        json!({
            "model": "fake/m",
            "session": {"idle_exit_ms": 3600000},
            "hub": {"idle_exit_ms": 1000}
        })
    );
}

#[test]
fn listing_config_writer_keeps_all_exited_sessions_without_starting_a_home() {
    let dir = TempDir::new("config");
    let path = dir.path().join("config.json");
    write_config(&path, false, Some(0)).expect("the config is written");
    let value: serde_json::Value =
        serde_json::from_slice(&fs::read(path).expect("the config exists"))
            .expect("the config is JSON");
    assert_eq!(value["session"]["keep_exited"], 0);
}

#[test]
fn config_writer_propagates_write_failures() {
    let dir = TempDir::new("config");
    let parent = dir.path().join("not-a-directory");
    fs::write(&parent, "file").unwrap();
    let error = write_config(&parent.join("config.json"), false, Some(0))
        .expect_err("writing below a file fails");
    assert!(error.contains("not-a-directory"), "{error}");
}

#[test]
fn config_with_debug_adds_the_debug_level() {
    assert_eq!(
        config(true, None),
        json!({
            "model": "fake/m",
            "session": {"idle_exit_ms": 3600000},
            "hub": {"idle_exit_ms": 1000},
            "diagnostics": {"level": "debug"}
        })
    );
}

/// Every direct `*.log` file is read, and only those; the order is not
/// promised, so the test compares sorted lists.
#[test]
fn read_logs_returns_each_direct_log_file() {
    let dir = TempDir::new("logs");
    fs::write(dir.path().join("session-s_a.log"), "session\n").unwrap();
    fs::write(dir.path().join("hub.log"), "hub\n").unwrap();
    fs::write(dir.path().join("notes.txt"), "not a log\n").unwrap();
    fs::create_dir(dir.path().join("sub")).unwrap();
    let mut logs = read_logs(dir.path());
    logs.sort();
    assert_eq!(
        logs,
        vec![Ok("hub\n".to_owned()), Ok("session\n".to_owned())]
    );
}

#[test]
fn read_logs_of_a_missing_directory_is_empty() {
    let dir = TempDir::new("logs");
    fs::write(dir.path().join("a.log"), "present\n").unwrap();
    assert_eq!(read_logs(dir.path()), vec![Ok("present\n".to_owned())]);
    assert!(read_logs(&dir.path().join("absent")).is_empty());
}

#[test]
fn read_logs_names_a_log_path_it_cannot_read() {
    let dir = TempDir::new("logs");
    fs::create_dir(dir.path().join("bad.log")).unwrap();
    let logs = read_logs(dir.path());
    let [Err(err)] = logs.as_slice() else {
        panic!("one unreadable log, got {logs:?}");
    };
    assert!(err.contains("bad.log"), "{err}");
}
