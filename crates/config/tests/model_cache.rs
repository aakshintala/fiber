//! `docs/configuration.md`, "A provider's data", and `docs/state.md`,
//! "What each part holds": a `models()` list is cached at `cache/models/<name>.json`,
//! replaced whole, and a copy that does not read is no copy.

#![allow(clippy::unwrap_used, reason = "test helpers; a failure is the test's")]

mod common;

use common::Setup;
use config::{
    model_cache_file, models_dev_age, models_dev_cache_file, models_dev_lock_file, open_models_dev,
    read_model_cache, read_models_dev, write_model_cache,
};
use contract::clock::Clock;
use serde_json::json;

#[test]
fn models_dev_cache_round_trips_raw_bytes_and_uses_a_separate_lock() {
    let setup = Setup::new();
    let home = setup.home();
    assert_eq!(read_models_dev(&home).unwrap(), None);
    let bytes = br#"{"provider":{}}"#;
    fakes::write_models_dev(&home, bytes).unwrap();
    assert_eq!(read_models_dev(&home).unwrap(), Some(bytes.to_vec()));
    assert_eq!(
        models_dev_cache_file(&home).unwrap(),
        home.join("cache/models.dev/api.json")
    );
    assert_eq!(
        models_dev_lock_file(&home).unwrap(),
        home.join("cache/models.dev/api.lock")
    );
}

#[test]
fn models_dev_streaming_opener_returns_only_regular_files() {
    let setup = Setup::new();
    let home = setup.home();
    assert!(open_models_dev(&home).unwrap().is_none());
    fakes::write_models_dev(&home, b"{}").unwrap();
    let mut reader = open_models_dev(&home).unwrap().unwrap();
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut bytes).unwrap();
    assert_eq!(bytes, b"{}");

    let path = models_dev_cache_file(&home).unwrap();
    std::fs::remove_file(path).unwrap();
    std::fs::create_dir_all(models_dev_cache_file(&home).unwrap()).unwrap();
    assert!(open_models_dev(&home).unwrap().is_none());

    #[cfg(unix)]
    {
        std::fs::remove_dir(models_dev_cache_file(&home).unwrap()).unwrap();
        fakes::write_models_dev(&home, b"{}").unwrap();
        let path = models_dev_cache_file(&home).unwrap();
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o0);
        std::fs::set_permissions(&path, permissions).unwrap();
        assert!(open_models_dev(&home).unwrap().is_none());
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o600);
        std::fs::set_permissions(path, permissions).unwrap();
    }
}

#[test]
fn models_dev_age_is_none_when_missing_and_zero_for_future_mtime() {
    let setup = Setup::new();
    let home = setup.home();
    let now = fakes::clock::FakeClock::new().wall();
    assert_eq!(models_dev_age(&home, now).unwrap(), None);
    fakes::write_models_dev(&home, b"{}").unwrap();
    let file = models_dev_cache_file(&home).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(now + std::time::Duration::from_secs(10))
        .unwrap();
    assert_eq!(
        models_dev_age(&home, now).unwrap(),
        Some(std::time::Duration::ZERO)
    );
}

#[test]
fn models_dev_age_reports_non_missing_metadata_errors() {
    let setup = Setup::new();
    let home = setup.home();
    std::fs::create_dir_all(home.join("cache")).unwrap();
    std::fs::write(home.join("cache/models.dev"), b"not a directory").unwrap();
    let error = models_dev_age(&home, fakes::clock::FakeClock::new().wall()).unwrap_err();
    assert_eq!(error.code(), contract::ErrorCode::IoFailed);
}

#[test]
fn model_cache_file_names_the_file_written_by_the_cache() {
    let setup = Setup::new();
    let home = setup.home();

    assert_eq!(
        model_cache_file(&home, "acme").unwrap(),
        home.join("cache/models/acme.json")
    );
}

#[test]
fn a_written_list_is_read_back_from_its_file() {
    let setup = Setup::new();
    let home = setup.home();
    assert_eq!(read_model_cache(&home, "acme").unwrap(), None);
    let list = json!([{ "id": "m1", "protocol": "openai-responses", "base_url": "http://x/v1", "context_window": 1000 }]);
    write_model_cache(&home, "acme", &list).unwrap();
    let file = home.join("cache/models/acme.json");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(&file).unwrap()).unwrap(),
        list
    );
    let models = read_model_cache(&home, "acme").unwrap().unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "m1");

    write_model_cache(&home, "acme", &json!([])).unwrap();
    assert_eq!(read_model_cache(&home, "acme").unwrap(), Some(Vec::new()));
}

#[test]
fn model_cache_does_not_trust_a_provider_novelty_marker() {
    let setup = Setup::new();
    let home = setup.home();
    write_model_cache(
        &home,
        "acme",
        &json!([{
            "id": "vendor-only",
            "protocol": "openai-responses",
            "base_url": "http://x/v1",
            "context_window": 128000,
            "is_new": true
        }]),
    )
    .unwrap();
    let models = read_model_cache(&home, "acme").unwrap().unwrap();
    assert!(!models[0].is_new);
}

#[test]
fn a_copy_that_is_not_a_model_list_is_no_copy() {
    let setup = Setup::new();
    let home = setup.home();
    let file = home.join("cache/models/acme.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "{ not json").unwrap();
    assert_eq!(read_model_cache(&home, "acme").unwrap(), None);
    std::fs::write(&file, r#"[{ "id": "m1" }]"#).unwrap();
    assert_eq!(read_model_cache(&home, "acme").unwrap(), None);
}

#[test]
fn a_name_that_is_not_one_file_name_is_refused() {
    let setup = Setup::new();
    let home = setup.home();
    for name in ["../x", "", "a/b"] {
        assert!(read_model_cache(&home, name).is_err(), "{name}");
        assert!(
            write_model_cache(&home, name, &json!([])).is_err(),
            "{name}"
        );
    }
}

#[test]
fn a_cache_that_cannot_be_read_is_io_failed() {
    let setup = Setup::new();
    let home = setup.home();
    std::fs::create_dir_all(home.join("cache/models/acme.json")).unwrap();
    let err = read_model_cache(&home, "acme").unwrap_err();
    assert_eq!(err.code(), contract::ErrorCode::IoFailed);
}

/// Sets the cache file's mtime, so its age reads against the fake clock.
fn set_mtime(home: &std::path::Path, mtime: std::time::SystemTime) {
    let file = home.join("cache/models/acme.json");
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
}

#[test]
fn a_cache_age_that_cannot_be_read_is_io_failed() {
    let setup = Setup::new();
    let home = setup.home();
    // A file where `cache/models/` should be: reading the list's metadata
    // fails with more than "not found", so its age is an error, not none.
    std::fs::create_dir_all(home.join("cache")).unwrap();
    std::fs::write(home.join("cache/models"), b"not a directory").unwrap();
    let now = fakes::clock::FakeClock::new().wall();
    let err = config::model_cache_age(&home, "acme", now).unwrap_err();
    assert_eq!(err.code(), contract::ErrorCode::IoFailed);
}

#[test]
fn a_missing_list_has_no_age() {
    let setup = Setup::new();
    let home = setup.home();
    let now = fakes::clock::FakeClock::new().wall();
    assert_eq!(config::model_cache_age(&home, "acme", now).unwrap(), None);
}

#[test]
fn a_lists_age_is_now_minus_its_mtime() {
    let setup = Setup::new();
    let home = setup.home();
    let clock = fakes::clock::FakeClock::new();
    let list = json!([{ "id": "m1", "protocol": "openai-responses", "base_url": "http://x/v1", "context_window": 1000 }]);
    write_model_cache(&home, "acme", &list).unwrap();
    set_mtime(&home, clock.wall() - std::time::Duration::from_secs(90));
    assert_eq!(
        config::model_cache_age(&home, "acme", clock.wall()).unwrap(),
        Some(std::time::Duration::from_secs(90))
    );
}

#[test]
fn a_list_newer_than_the_clock_is_fresh() {
    let setup = Setup::new();
    let home = setup.home();
    let clock = fakes::clock::FakeClock::new();
    let list = json!([{ "id": "m1", "protocol": "openai-responses", "base_url": "http://x/v1", "context_window": 1000 }]);
    write_model_cache(&home, "acme", &list).unwrap();
    set_mtime(&home, clock.wall() + std::time::Duration::from_secs(60));
    assert_eq!(
        config::model_cache_age(&home, "acme", clock.wall()).unwrap(),
        Some(std::time::Duration::ZERO)
    );
}

#[test]
fn cached_model_lists_names_each_json_stem_sorted() {
    let setup = Setup::new();
    let home = setup.home();
    let list = json!([{ "id": "m1", "protocol": "openai-responses", "base_url": "http://x/v1", "context_window": 1000 }]);
    write_model_cache(&home, "zeta", &list).unwrap();
    write_model_cache(&home, "acme", &list).unwrap();
    assert_eq!(config::cached_model_lists(&home).unwrap(), ["acme", "zeta"]);
}

#[test]
fn a_cache_directory_that_cannot_be_listed_is_io_failed() {
    let setup = Setup::new();
    let home = setup.home();
    // A file where `cache/models/` should be: listing it fails with more
    // than "not found", so the lists are an error, not empty.
    std::fs::create_dir_all(home.join("cache")).unwrap();
    std::fs::write(home.join("cache/models"), b"not a directory").unwrap();
    let err = config::cached_model_lists(&home).unwrap_err();
    assert_eq!(err.code(), contract::ErrorCode::IoFailed);
}

#[test]
fn a_missing_cache_directory_lists_none() {
    let setup = Setup::new();
    assert_eq!(
        config::cached_model_lists(&setup.home()).unwrap(),
        Vec::<String>::new()
    );
}

#[test]
fn the_lock_file_is_beside_the_cached_list() {
    let setup = Setup::new();
    let home = setup.home();
    // The refresh holds this path while it runs, so it must name the
    // cached list with a `lock` extension, not the default path.
    assert_eq!(
        config::model_cache_lock_file(&home, "acme").unwrap(),
        home.join("cache/models/acme.lock")
    );
}

#[test]
fn lock_and_other_files_are_skipped() {
    let setup = Setup::new();
    let home = setup.home();
    let list = json!([{ "id": "m1", "protocol": "openai-responses", "base_url": "http://x/v1", "context_window": 1000 }]);
    write_model_cache(&home, "acme", &list).unwrap();
    let dir = home.join("cache/models");
    std::fs::write(dir.join("acme.lock"), "").unwrap();
    std::fs::write(dir.join("notes.txt"), "not a list").unwrap();
    std::fs::write(dir.join(".json"), "[]").unwrap();
    std::fs::create_dir(dir.join("sub.json")).unwrap();
    assert_eq!(config::cached_model_lists(&home).unwrap(), ["acme"]);
}
