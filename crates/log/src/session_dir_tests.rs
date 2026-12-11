//! Tests for [`SessionDir`](super::SessionDir): the session directory
//! join and the directory check behind resume and rewind.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use std::fs;

use super::*;
use contract::SessionId;

fn sessions_in(home: &std::path::Path) -> std::path::PathBuf {
    home.join("sessions")
}

#[test]
fn first_line_errors_display_a_readable_reason() {
    assert_eq!(
        FirstLineError::Incomplete.to_string(),
        "the session's first line is missing or incomplete"
    );
    assert_eq!(
        FirstLineError::Corrupt.to_string(),
        "the session's first line is corrupt"
    );
}

#[test]
fn project_of_reads_the_sessions_layout_and_defaults_without_a_grandparent() {
    assert_eq!(
        project_of(std::path::Path::new(
            "/h/projects/-a-b/sessions/s_0123456789abcdef",
        )),
        "-a-b"
    );
    assert_eq!(project_of(std::path::Path::new("/s_0123456789abcdef")), "");
}

#[test]
fn sessions_dir_for_key_resolves_a_plain_key_under_projects() {
    let home = fakes::TempDir::new("log-sessions-dir-key");
    assert_eq!(
        sessions_dir_for_key(home.path(), "-tmp-repo"),
        Some(
            home.path()
                .join("projects")
                .join("-tmp-repo")
                .join("sessions")
        )
    );
}

#[test]
fn sessions_dir_for_key_matches_sessions_dir_for_a_real_project_key() {
    let home = fakes::TempDir::new("log-sessions-dir-key-match");
    let workspace = home.path().join("somewhere/repo");
    let key = support::project_key::project_key(&workspace);
    assert_eq!(
        sessions_dir_for_key(home.path(), &key),
        Some(sessions_dir(home.path(), &workspace))
    );
}

#[test]
fn project_key_keeps_colliding_paths_in_distinct_session_dirs() {
    let home = fakes::TempDir::new("log-project-key-collision");
    let hyphen = std::path::Path::new("/a-b");
    let slash = std::path::Path::new("/a/b");

    assert_ne!(
        support::project_key::project_key(hyphen),
        support::project_key::project_key(slash)
    );
    assert_ne!(
        sessions_dir(home.path(), hyphen),
        sessions_dir(home.path(), slash)
    );
}

#[test]
fn candidate_sessions_dirs_are_only_the_identity_legacy_and_hashed_paths() {
    let home = fakes::TempDir::new("log-session-dir-candidates");
    let identity = std::path::Path::new("/a/b");
    let candidates = candidate_sessions_dirs(home.path(), identity);
    assert_eq!(candidates[0], home.path().join("projects/-a-b/sessions"));
    assert_eq!(candidates[1], sessions_dir(home.path(), identity));
}

#[test]
fn legacy_marker_requires_a_plain_file_with_exact_slug_bytes() {
    let home = fakes::TempDir::new("log-legacy-marker");
    let dir = home.path().join("project");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("legacy-key"), b"-a-b").unwrap();
    assert!(legacy_marker_matches(&dir, "-a-b"));
    assert!(!legacy_marker_matches(&dir, "-a-b-other"));
}

#[test]
fn sessions_dir_for_key_refuses_a_key_that_leaves_projects() {
    let home = fakes::TempDir::new("log-sessions-dir-key-bad");
    for key in ["", ".", "..", "a/b", "/abs", "a/../b"] {
        assert_eq!(
            sessions_dir_for_key(home.path(), key),
            None,
            "key {key:?} must not resolve"
        );
    }
}

fn id() -> SessionId {
    SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID")
}

fn not_found(error: &Error, dir: &std::path::Path) -> bool {
    matches!(error, Error::NotFound(path) if path == dir)
}

fn io_at(error: &Error, dir: &std::path::Path) -> bool {
    matches!(error, Error::Io { path, .. } if path == dir)
}

#[test]
fn new_names_the_plain_session_directory_join() {
    let home = fakes::TempDir::new("log-session-dir-join");
    let sessions = sessions_in(home.path());
    let dir = SessionDir::new(&sessions, &id());
    assert_eq!(dir.path(), sessions.join(id().as_str()));
}

#[test]
fn events_and_artifacts_name_the_log_and_the_tree() {
    let home = fakes::TempDir::new("log-session-dir-values");
    let sessions = sessions_in(home.path());
    let dir = SessionDir::new(&sessions, &id());
    assert_eq!(
        dir.events(),
        sessions.join(id().as_str()).join("events.jsonl")
    );
    assert_eq!(
        dir.artifacts(),
        sessions.join(id().as_str()).join("artifacts")
    );
}

#[test]
fn require_dir_passes_on_a_real_directory() {
    let home = fakes::TempDir::new("log-session-dir-ok");
    let sessions = sessions_in(home.path());
    fs::create_dir_all(&sessions).unwrap();
    let dir = SessionDir::new(&sessions, &id());
    fs::create_dir(dir.path()).unwrap();
    dir.require_dir().unwrap();
}

#[test]
fn require_dir_on_a_missing_directory_is_not_found_naming_it() {
    let home = fakes::TempDir::new("log-session-dir-missing");
    let sessions = sessions_in(home.path());
    fs::create_dir_all(&sessions).unwrap();
    let dir = SessionDir::new(&sessions, &id());
    let error = dir.require_dir().unwrap_err();
    assert!(
        not_found(&error, &sessions.join(id().as_str())),
        "a missing directory is NotFound: {error:?}"
    );
    assert_eq!(error.code(), contract::ErrorCode::SessionNotFound);
}

#[test]
fn require_dir_on_a_file_as_session_is_not_found_naming_it() {
    let home = fakes::TempDir::new("log-session-dir-file");
    let sessions = sessions_in(home.path());
    fs::create_dir_all(&sessions).unwrap();
    fs::write(sessions.join(id().as_str()), b"bytes").unwrap();
    let dir = SessionDir::new(&sessions, &id());
    let error = dir.require_dir().unwrap_err();
    assert!(
        not_found(&error, &sessions.join(id().as_str())),
        "a file as the session is NotFound: {error:?}"
    );
    assert_eq!(error.code(), contract::ErrorCode::SessionNotFound);
}

#[cfg(unix)]
#[test]
fn require_dir_follows_a_link_to_a_directory() {
    let home = fakes::TempDir::new("log-session-dir-link");
    let sessions = sessions_in(home.path());
    fs::create_dir_all(&sessions).unwrap();
    let dir = SessionDir::new(&sessions, &id());
    fs::create_dir(dir.path()).unwrap();
    let link_id = SessionId::parse("s_c9147619b2149518").expect("canonical session ID");
    let link = sessions.join(link_id.as_str());
    std::os::unix::fs::symlink(dir.path(), &link).unwrap();
    SessionDir::new(&sessions, &link_id).require_dir().unwrap();
}

#[cfg(unix)]
#[test]
fn require_dir_on_a_dangling_link_is_not_found_naming_it() {
    let home = fakes::TempDir::new("log-session-dir-dangling");
    let sessions = sessions_in(home.path());
    fs::create_dir_all(&sessions).unwrap();
    let missing = sessions.join("gone");
    let link = SessionDir::new(
        &sessions,
        &SessionId::parse("s_c9147619b2149518").expect("canonical session ID"),
    );
    std::os::unix::fs::symlink(&missing, link.path()).unwrap();
    let error = link.require_dir().unwrap_err();
    assert!(
        not_found(&error, link.path()),
        "a dangling link is NotFound: {error:?}"
    );
    assert_eq!(error.code(), contract::ErrorCode::SessionNotFound);
}

#[test]
fn dir_is_at_matches_the_directory_at_its_expected_place() {
    let home = fakes::TempDir::new("log-dir-is-at-match");
    let sessions = sessions_in(home.path());
    fs::create_dir_all(&sessions).unwrap();
    let dir = SessionDir::new(&sessions, &id());
    fs::create_dir(dir.path()).unwrap();
    let expected = fs::canonicalize(dir.path()).unwrap();
    assert!(dir_is_at(dir.path(), &expected));
}

#[test]
fn dir_is_at_refuses_a_different_directory() {
    let home = fakes::TempDir::new("log-dir-is-at-other");
    let sessions = sessions_in(home.path());
    fs::create_dir_all(&sessions).unwrap();
    let dir = SessionDir::new(&sessions, &id());
    fs::create_dir(dir.path()).unwrap();
    let other = SessionDir::new(
        &sessions,
        &SessionId::parse("s_549ae8b0f114acc4").expect("canonical session ID"),
    );
    fs::create_dir(other.path()).unwrap();
    let dir_expected = fs::canonicalize(dir.path()).unwrap();
    let other_expected = fs::canonicalize(other.path()).unwrap();
    assert!(!dir_is_at(dir.path(), &other_expected));
    assert!(!dir_is_at(other.path(), &dir_expected));
}

#[test]
fn dir_is_at_refuses_a_missing_directory() {
    let home = fakes::TempDir::new("log-dir-is-at-missing");
    let sessions = sessions_in(home.path());
    fs::create_dir_all(&sessions).unwrap();
    let dir = SessionDir::new(&sessions, &id());
    let expected = fs::canonicalize(&sessions).unwrap().join(id().as_str());
    assert!(!dir_is_at(dir.path(), &expected));
}

#[cfg(unix)]
#[test]
fn dir_is_at_compares_the_link_target_with_the_expected_place() {
    let home = fakes::TempDir::new("log-dir-is-at-link");
    let sessions = sessions_in(home.path());
    fs::create_dir_all(&sessions).unwrap();
    let dir = SessionDir::new(&sessions, &id());
    fs::create_dir(dir.path()).unwrap();
    let other = SessionDir::new(
        &sessions,
        &SessionId::parse("s_549ae8b0f114acc4").expect("canonical session ID"),
    );
    fs::create_dir(other.path()).unwrap();
    let expected = fs::canonicalize(dir.path()).unwrap();
    let other_expected = fs::canonicalize(other.path()).unwrap();
    let link = sessions.join("s_link");
    std::os::unix::fs::symlink(&expected, &link).unwrap();
    assert!(dir_is_at(&link, &expected));
    assert!(!dir_is_at(&link, &other_expected));
}

#[test]
fn require_dir_with_a_file_as_parent_is_io_naming_the_directory() {
    let home = fakes::TempDir::new("log-session-dir-parent");
    let sessions = sessions_in(home.path());
    fs::write(&sessions, b"bytes").unwrap();
    let dir = SessionDir::new(&sessions, &id());
    let error = dir.require_dir().unwrap_err();
    assert!(
        io_at(&error, &sessions.join(id().as_str())),
        "a file as the sessions parent is Io: {error:?}"
    );
    assert_eq!(error.code(), contract::ErrorCode::IoFailed);
}
