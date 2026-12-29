//! The `--resume` selector (`docs/invocation.md`, "Lifecycle").

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use crate::common;

use std::fs;

use common::{event, id, selector, session_log, tool_call_started};
use contract::SessionId;
use contract::events::Event;
use log::Log;
use serde_json::{Value, json};

fn setup() -> (fakes::TempDir, std::path::PathBuf) {
    let root = fakes::TempDir::new("fiber-resolve");
    let sessions = root.path().join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    (root, sessions)
}

/// Resolves readable aliases through their canonical fixture IDs. A full
/// alias names its own directory; otherwise its encoded prefix is selected.
fn resolve(
    sessions: &std::path::Path,
    alias: &str,
    in_project: &dyn Fn(&str) -> bool,
) -> Result<SessionId, log::Error> {
    let full = id(alias);
    let selector = if sessions.join(full.as_str()).exists() {
        full.as_str().to_owned()
    } else {
        selector(alias)
    };
    log::resolve(sessions, &selector, in_project)
}

/// Session `id` whose log begins with `session_started` in `workspace`.
fn session(sessions: &std::path::Path, id: &str, workspace: &str) {
    session_with_worktree(sessions, id, workspace, Value::Null)
}

/// Session `id` whose `session_started` records `workspace` and `worktree`:
/// `Value::Null` writes no `worktree` key, any other value writes it whole.
fn session_with_worktree(sessions: &std::path::Path, id: &str, workspace: &str, worktree: Value) {
    let log = Log::create(sessions, common::id(id), fakes::clock::FakeClock::new()).unwrap();
    let mut started = started(workspace);
    if !worktree.is_null() {
        let Event::SessionStarted(ref mut session) = started else {
            panic!("session_started builds a session_started event");
        };
        session.worktree = Some(serde_json::from_value(worktree).unwrap());
    }
    log.append(&started, None, None).unwrap();
}

fn started(workspace: &str) -> Event {
    event(
        "session_started",
        json!({"workspace": workspace,
            "variables": {"path": "/usr/bin", "names": [], "source": "inherited"}}),
    )
}

/// Session `id` with an empty log: `Log::create` before any write, as a
/// crash between them leaves it.
fn empty(sessions: &std::path::Path, id: &str) {
    Log::create(sessions, common::id(id), fakes::clock::FakeClock::new()).unwrap();
}

#[test]
fn full_id_resolves() {
    let (_root, sessions) = setup();
    session(&sessions, "s_abc", "/w");
    session(&sessions, "s_def", "/w");

    assert_eq!(
        resolve(&sessions, "s_abc", &|_| true).unwrap().as_str(),
        common::id("s_abc").as_str()
    );
}

#[test]
fn unique_prefix_resolves() {
    let (_root, sessions) = setup();
    session(&sessions, "s_abc", "/w");
    session(&sessions, "s_def", "/w");

    assert_eq!(
        resolve(&sessions, "s_a", &|_| true).unwrap().as_str(),
        common::id("s_abc").as_str()
    );
}

#[test]
fn exact_id_wins_over_a_longer_name_it_prefixes() {
    let (_root, sessions) = setup();
    session(&sessions, "s_ab", "/w");
    session(&sessions, "s_abc", "/w");

    assert_eq!(
        resolve(&sessions, "s_ab", &|_| true).unwrap().as_str(),
        common::id("s_ab").as_str()
    );
}

#[test]
fn two_matches_are_ambiguous_sorted() {
    let (_root, sessions) = setup();
    session(&sessions, "s_b2", "/w");
    session(&sessions, "s_b1", "/w");
    session(&sessions, "s_c", "/w");

    match resolve(&sessions, "s_b", &|_| true) {
        Err(log::Error::Ambiguous { selector, matches }) => {
            assert_eq!(selector, common::selector("s_b"));
            assert_eq!(
                matches,
                vec![
                    common::id("s_b1").as_str().to_owned(),
                    common::id("s_b2").as_str().to_owned(),
                ]
            );
        }
        other => panic!("expected Ambiguous, got {other:?}"),
    }
}

#[test]
fn no_match_is_not_found() {
    let (_root, sessions) = setup();
    session(&sessions, "s_abc", "/w");

    assert!(matches!(
        resolve(&sessions, "s_zzz", &|_| true),
        Err(log::Error::SelectorNotFound(_))
    ));
}

#[test]
fn a_directory_without_events_jsonl_is_ignored() {
    let (_root, sessions) = setup();
    fs::create_dir_all(sessions.join(common::id("s_ghost").as_str())).unwrap();
    session(&sessions, "s_real", "/w");

    assert!(matches!(
        resolve(&sessions, "s_ghost", &|_| true),
        Err(log::Error::SelectorNotFound(_))
    ));
    assert_eq!(
        resolve(&sessions, "s_r", &|_| true).unwrap().as_str(),
        common::id("s_real").as_str()
    );
    assert_eq!(
        resolve(&sessions, "s_", &|_| true).unwrap().as_str(),
        common::id("s_real").as_str()
    );
}

#[test]
fn empty_and_path_selectors_match_nothing() {
    let (_root, sessions) = setup();
    session(&sessions, "s_abc", "/w");
    // A directory outside the sessions directory that a traversal could
    // reach. The selector is only compared with listed names, never joined
    // into a path, so these match nothing and read nothing outside.
    let outside = sessions
        .parent()
        .unwrap()
        .join(common::id("s_abc").as_str());
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("events.jsonl"), "").unwrap();

    for selector in ["", "s_a/b", "../s_abc", "..", "s_abc/..", "s_..x", "\\"] {
        assert!(
            matches!(
                resolve(&sessions, selector, &|_| true),
                Err(log::Error::SelectorNotFound(_))
            ),
            "{selector:?}"
        );
    }
    // The traversal target is untouched.
    assert!(outside.is_dir());
}

#[test]
fn ambiguous_maps_to_usage() {
    let (_root, sessions) = setup();
    session(&sessions, "s_b1", "/w");
    session(&sessions, "s_b2", "/w");

    let Err(e) = resolve(&sessions, "s_b", &|_| true) else {
        panic!("expected Ambiguous");
    };
    assert_eq!(e.code(), contract::ErrorCode::Usage);
}

#[test]
fn an_empty_log_is_ignored() {
    let (_root, sessions) = setup();
    empty(&sessions, "s_ab1");
    session(&sessions, "s_ab2", "/w");

    // The empty log is not found by its own id, and does not make the
    // shared prefix ambiguous with the real session.
    assert!(matches!(
        resolve(&sessions, "s_ab1", &|_| true),
        Err(log::Error::SelectorNotFound(_))
    ));
    assert_eq!(
        resolve(&sessions, "s_ab", &|_| true).unwrap().as_str(),
        common::id("s_ab2").as_str()
    );
}

#[test]
fn a_log_whose_first_line_is_not_session_started_is_ignored() {
    let (_root, sessions) = setup();
    let log = Log::create(
        &sessions,
        SessionId::parse("s_5698a51458ecd36c").expect("canonical session ID"),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    log.append(&tool_call_started(), None, None).unwrap();
    session(&sessions, "s_xx2", "/w");

    assert!(matches!(
        resolve(&sessions, "s_xx1", &|_| true),
        Err(log::Error::SelectorNotFound(_))
    ));
    assert_eq!(
        resolve(&sessions, "s_xx", &|_| true).unwrap().as_str(),
        common::id("s_xx2").as_str()
    );
}

#[test]
fn only_sessions_in_this_project_resolve() {
    let (_root, sessions) = setup();
    // `/a-b` and `/a/b` share the slug `-a-b` (`docs/state.md`,
    // "Projects"), so both sessions sit in this one directory.
    session(&sessions, "s_x1", "/a-b");
    session(&sessions, "s_x2", "/a/b");
    let in_project = |started: &str| started == "/a/b";

    // The other workspace's id is not found, and the shared prefix is not
    // ambiguous: it resolves to the one session in this project.
    assert!(matches!(
        resolve(&sessions, "s_x1", &in_project),
        Err(log::Error::SelectorNotFound(_))
    ));
    assert_eq!(
        resolve(&sessions, "s_x", &in_project).unwrap().as_str(),
        common::id("s_x2").as_str()
    );
    assert_eq!(
        resolve(&sessions, "s_x2", &in_project).unwrap().as_str(),
        common::id("s_x2").as_str()
    );
}

#[test]
fn a_torn_first_line_is_ignored() {
    let (_root, sessions) = setup();
    let dir = sessions.join(common::id("s_t1").as_str());
    fs::create_dir_all(&dir).unwrap();
    // A crash mid-line: the first line has no newline, so there is no
    // first complete line.
    fs::write(dir.join("events.jsonl"), "{\"kind\": \"session_star").unwrap();
    session(&sessions, "s_t2", "/w");

    assert!(matches!(
        resolve(&sessions, "s_t1", &|_| true),
        Err(log::Error::SelectorNotFound(_))
    ));
    assert_eq!(
        resolve(&sessions, "s_t", &|_| true).unwrap().as_str(),
        common::id("s_t2").as_str()
    );
}

/// Session `id` whose log holds `text` byte for byte.
fn logged_text(sessions: &std::path::Path, id: &str, text: &str) {
    session_log(&sessions.join(common::id(id).as_str()), text.as_bytes());
}

/// A `session_started` envelope line for `id` at `ts` in `workspace`.
fn started_line(id: &str, ts: u64, workspace: &str) -> Value {
    json!({"kind": "session_started", "session_id": common::id(id).as_str(), "ts": ts, "schema_version": 1,
        "payload": {"workspace": workspace,
            "variables": {"path": "/usr/bin", "names": [], "source": "inherited"}}})
}

/// An envelope line of `kind` for `id` with `ts`, a JSON value so the test
/// can hold a non-numeric one.
fn line(id: &str, kind: &str, ts: Value) -> Value {
    json!({"kind": kind, "session_id": common::id(id).as_str(), "ts": ts, "schema_version": 1, "payload": {}})
}

/// Session `id` whose log is `lines`, each one complete line.
fn logged_lines(sessions: &std::path::Path, id: &str, lines: &[Value]) {
    let mut text = String::new();
    for line in lines {
        text.push_str(&line.to_string());
        text.push('\n');
    }
    logged_text(sessions, id, &text);
}

#[test]
fn the_session_with_the_newest_last_line_wins() {
    let (_root, sessions) = setup();
    // Started later but idle longer loses to the session active latest.
    logged_lines(
        &sessions,
        "s_old",
        &[
            started_line("s_old", 200, "/w"),
            line("s_old", "fiber_exited", json!(200)),
        ],
    );
    logged_lines(
        &sessions,
        "s_new",
        &[
            started_line("s_new", 100, "/w"),
            line("s_new", "fiber_exited", json!(300)),
        ],
    );

    assert_eq!(
        log::most_recent(&sessions, &|_| true).unwrap().as_str(),
        common::id("s_new").as_str()
    );
}

#[test]
fn a_tie_goes_to_the_greater_id() {
    let (_root, sessions) = setup();
    logged_lines(
        &sessions,
        "s_m2",
        &[
            started_line("s_m2", 100, "/w"),
            line("s_m2", "fiber_exited", json!(300)),
        ],
    );
    logged_lines(
        &sessions,
        "s_m1",
        &[
            started_line("s_m1", 200, "/w"),
            line("s_m1", "fiber_exited", json!(300)),
        ],
    );

    assert_eq!(
        log::most_recent(&sessions, &|_| true).unwrap().as_str(),
        common::id("s_m2").as_str()
    );
}

#[test]
fn a_delegate_is_skipped_even_when_latest() {
    let (_root, sessions) = setup();
    let mut started = started_line("s_d", 100, "/w");
    started["payload"]["parent"] =
        json!({"session_id": "s_p", "delegate_id": "j_0123456789abcdef"});
    logged_lines(
        &sessions,
        "s_d",
        &[started, line("s_d", "fiber_exited", json!(999))],
    );
    logged_lines(
        &sessions,
        "s_n",
        &[
            started_line("s_n", 100, "/w"),
            line("s_n", "fiber_exited", json!(200)),
        ],
    );

    assert_eq!(
        log::most_recent(&sessions, &|_| true).unwrap().as_str(),
        common::id("s_n").as_str()
    );
}

#[test]
fn directories_no_resolve_would_accept_are_skipped() {
    let (_root, sessions) = setup();
    // A first line that is not `session_started`.
    logged_lines(
        &sessions,
        "s_bad",
        &[line("s_bad", "tool_call_started", json!(999))],
    );
    // No log at all.
    fs::create_dir_all(sessions.join(common::id("s_ghost").as_str())).unwrap();
    // Another workspace's session, newest of all.
    logged_lines(
        &sessions,
        "s_other",
        &[
            started_line("s_other", 100, "/else"),
            line("s_other", "fiber_exited", json!(999)),
        ],
    );
    logged_lines(
        &sessions,
        "s_good",
        &[
            started_line("s_good", 100, "/w"),
            line("s_good", "fiber_exited", json!(200)),
        ],
    );
    let in_project = |workspace: &str| workspace == "/w";

    assert_eq!(
        log::most_recent(&sessions, &in_project).unwrap().as_str(),
        common::id("s_good").as_str()
    );
}

#[test]
fn a_torn_suffix_is_ignored() {
    let (_root, sessions) = setup();
    // Bytes after the last newline are torn: the preceding complete
    // line's `ts` counts, beating the competitor.
    let text = format!(
        "{}\n{}\n{{\"kind\": \"fiber_exited\", \"ts\": 900",
        started_line("s_t", 100, "/w"),
        line("s_t", "assistant_message_completed", json!(400)),
    );
    logged_text(&sessions, "s_t", &text);
    logged_lines(
        &sessions,
        "s_c",
        &[
            started_line("s_c", 100, "/w"),
            line("s_c", "fiber_exited", json!(300)),
        ],
    );

    assert_eq!(
        log::most_recent(&sessions, &|_| true).unwrap().as_str(),
        common::id("s_t").as_str()
    );
}

#[test]
fn an_unparseable_last_line_falls_back_to_the_started_ts() {
    let (_root, sessions) = setup();
    // The last complete line does not parse, so the started `ts` counts
    // and still beats the competitor.
    let text = format!("{}\nnot json at all\n", started_line("s_f", 500, "/w"));
    logged_text(&sessions, "s_f", &text);
    logged_lines(
        &sessions,
        "s_c",
        &[
            started_line("s_c", 100, "/w"),
            line("s_c", "fiber_exited", json!(400)),
        ],
    );

    assert_eq!(
        log::most_recent(&sessions, &|_| true).unwrap().as_str(),
        common::id("s_f").as_str()
    );
}

#[test]
fn a_last_line_without_a_numeric_ts_falls_back_to_the_started_ts() {
    let (_root, sessions) = setup();
    logged_lines(
        &sessions,
        "s_f",
        &[
            started_line("s_f", 500, "/w"),
            line("s_f", "fiber_exited", json!("soon")),
        ],
    );
    logged_lines(
        &sessions,
        "s_c",
        &[
            started_line("s_c", 100, "/w"),
            line("s_c", "fiber_exited", json!(400)),
        ],
    );

    assert_eq!(
        log::most_recent(&sessions, &|_| true).unwrap().as_str(),
        common::id("s_f").as_str()
    );
}

#[test]
fn no_candidate_is_none() {
    let (root, sessions) = setup();
    // A missing directory.
    assert!(log::most_recent(&root.path().join("missing"), &|_| true).is_none());
    // An empty one.
    assert!(log::most_recent(&sessions, &|_| true).is_none());
    // Only a delegate.
    let mut started = started_line("s_d", 100, "/w");
    started["payload"]["parent"] =
        json!({"session_id": "s_p", "delegate_id": "j_0123456789abcdef"});
    logged_lines(&sessions, "s_d", &[started]);
    assert!(log::most_recent(&sessions, &|_| true).is_none());
}

#[test]
fn a_symlink_to_a_session_directory_is_skipped() {
    let (_root, sessions) = setup();
    logged_lines(
        &sessions,
        "s_real",
        &[
            started_line("s_real", 100, "/w"),
            line("s_real", "fiber_exited", json!(300)),
        ],
    );
    // `resolve` rejects a symlink; a link that ties the real session and
    // wins on id would be chosen if the walk followed it.
    std::os::unix::fs::symlink(
        sessions.join(common::id("s_real").as_str()),
        sessions.join(common::id("s_zlink").as_str()),
    )
    .unwrap();

    assert_eq!(
        log::most_recent(&sessions, &|_| true).unwrap().as_str(),
        common::id("s_real").as_str()
    );
}

#[test]
fn resolve_checks_the_recorded_repository_when_present() {
    let (_root, sessions) = setup();
    session_with_worktree(
        &sessions,
        "s_repo",
        "/gone",
        json!({"path": "/gone", "branch": "fiber/s", "repository": "/r/.git"}),
    );

    assert_eq!(
        resolve(&sessions, "s_repo", &|recorded| recorded == "/r/.git")
            .unwrap()
            .as_str(),
        common::id("s_repo").as_str()
    );
    assert!(matches!(
        resolve(&sessions, "s_repo", &|recorded| recorded == "/gone"),
        Err(log::Error::SelectorNotFound(_))
    ));
}

#[test]
fn most_recent_checks_the_recorded_repository_when_present() {
    let (_root, sessions) = setup();
    session_with_worktree(
        &sessions,
        "s_repo",
        "/gone",
        json!({"path": "/gone", "branch": "fiber/s", "repository": "/r/.git"}),
    );

    assert_eq!(
        log::most_recent(&sessions, &|recorded| recorded == "/r/.git")
            .unwrap()
            .as_str(),
        common::id("s_repo").as_str()
    );
    assert!(log::most_recent(&sessions, &|recorded| recorded == "/gone").is_none());
}

#[test]
fn lookup_checks_the_workspace_without_a_recorded_repository() {
    let (_root, sessions) = setup();
    session_with_worktree(
        &sessions,
        "s_legacy",
        "/w",
        json!({"path": "/w", "branch": "fiber/s"}),
    );

    assert_eq!(
        resolve(&sessions, "s_legacy", &|recorded| recorded == "/w")
            .unwrap()
            .as_str(),
        common::id("s_legacy").as_str()
    );
    assert!(matches!(
        resolve(&sessions, "s_legacy", &|recorded| recorded == "/r/.git"),
        Err(log::Error::SelectorNotFound(_))
    ));
    assert_eq!(
        log::most_recent(&sessions, &|recorded| recorded == "/w")
            .unwrap()
            .as_str(),
        common::id("s_legacy").as_str()
    );
    assert!(log::most_recent(&sessions, &|recorded| recorded == "/r/.git").is_none());
}

#[test]
fn an_archived_current_maximum_is_skipped_for_the_next() {
    let (_root, sessions) = setup();
    logged_lines(
        &sessions,
        "s_old",
        &[
            started_line("s_old", 100, "/w"),
            line("s_old", "fiber_exited", json!(200)),
        ],
    );
    logged_lines(
        &sessions,
        "s_new",
        &[
            started_line("s_new", 100, "/w"),
            line("s_new", "fiber_exited", json!(300)),
            line("s_new", "archived", json!(400)),
        ],
    );

    assert_eq!(
        log::most_recent(&sessions, &|_| true).unwrap().as_str(),
        common::id("s_old").as_str()
    );
}

#[test]
fn a_resumed_archived_session_is_a_candidate_again() {
    let (_root, sessions) = setup();
    logged_lines(
        &sessions,
        "s_old",
        &[
            started_line("s_old", 100, "/w"),
            line("s_old", "fiber_exited", json!(200)),
        ],
    );
    logged_lines(
        &sessions,
        "s_new",
        &[
            started_line("s_new", 100, "/w"),
            line("s_new", "fiber_exited", json!(300)),
            line("s_new", "archived", json!(400)),
            line("s_new", "fiber_started", json!(500)),
            line("s_new", "fiber_exited", json!(600)),
        ],
    );

    assert_eq!(
        log::most_recent(&sessions, &|_| true).unwrap().as_str(),
        common::id("s_new").as_str()
    );
}

#[test]
fn all_archived_is_none() {
    let (_root, sessions) = setup();
    logged_lines(
        &sessions,
        "s_one",
        &[
            started_line("s_one", 100, "/w"),
            line("s_one", "fiber_exited", json!(200)),
            line("s_one", "archived", json!(300)),
        ],
    );
    logged_lines(
        &sessions,
        "s_two",
        &[
            started_line("s_two", 100, "/w"),
            line("s_two", "fiber_exited", json!(250)),
            line("s_two", "archived", json!(350)),
        ],
    );

    assert!(log::most_recent(&sessions, &|_| true).is_none());
}

#[test]
fn explicit_resolve_still_finds_an_archived_session() {
    let (_root, sessions) = setup();
    logged_lines(
        &sessions,
        "s_arch",
        &[
            started_line("s_arch", 100, "/w"),
            line("s_arch", "fiber_exited", json!(300)),
            line("s_arch", "archived", json!(400)),
        ],
    );

    assert_eq!(
        resolve(&sessions, "s_arch", &|_| true).unwrap().as_str(),
        common::id("s_arch").as_str()
    );
    assert_eq!(
        resolve(&sessions, "s_61726368", &|_| true)
            .unwrap()
            .as_str(),
        common::id("s_arch").as_str()
    );
}

#[test]
fn archived_selection_keeps_project_and_delegate_filtering() {
    let (_root, sessions) = setup();
    // Newest overall, but another project: never a candidate here.
    logged_lines(
        &sessions,
        "s_other",
        &[
            started_line("s_other", 100, "/else"),
            line("s_other", "fiber_exited", json!(900)),
        ],
    );
    // A delegate that is also archived: skipped as a delegate.
    let mut started = started_line("s_d", 100, "/w");
    started["payload"]["parent"] =
        json!({"session_id": "s_p", "delegate_id": "j_0123456789abcdef"});
    logged_lines(
        &sessions,
        "s_d",
        &[started, line("s_d", "archived", json!(800))],
    );
    logged_lines(
        &sessions,
        "s_arch",
        &[
            started_line("s_arch", 100, "/w"),
            line("s_arch", "fiber_exited", json!(700)),
            line("s_arch", "archived", json!(750)),
        ],
    );
    logged_lines(
        &sessions,
        "s_good",
        &[
            started_line("s_good", 100, "/w"),
            line("s_good", "fiber_exited", json!(200)),
        ],
    );
    let in_project = |workspace: &str| workspace == "/w";

    assert_eq!(
        log::most_recent(&sessions, &in_project).unwrap().as_str(),
        common::id("s_good").as_str()
    );
}

#[test]
fn an_archived_tie_falls_to_the_next_candidate() {
    let (_root, sessions) = setup();
    logged_lines(
        &sessions,
        "s_m1",
        &[
            started_line("s_m1", 100, "/w"),
            line("s_m1", "fiber_exited", json!(300)),
        ],
    );
    logged_lines(
        &sessions,
        "s_m2",
        &[
            started_line("s_m2", 200, "/w"),
            line("s_m2", "fiber_exited", json!(300)),
            line("s_m2", "archived", json!(350)),
        ],
    );

    assert_eq!(
        log::most_recent(&sessions, &|_| true).unwrap().as_str(),
        common::id("s_m1").as_str()
    );
}

#[test]
fn archive_state_follows_file_order_not_timestamps() {
    let (_root, sessions) = setup();
    // The archived line carries the older ts but was written last.
    logged_lines(
        &sessions,
        "s_reversed",
        &[
            started_line("s_reversed", 100, "/w"),
            line("s_reversed", "fiber_started", json!(900)),
            line("s_reversed", "archived", json!(100)),
        ],
    );
    logged_lines(
        &sessions,
        "s_plain",
        &[
            started_line("s_plain", 100, "/w"),
            line("s_plain", "fiber_exited", json!(200)),
        ],
    );

    assert_eq!(
        log::most_recent(&sessions, &|_| true).unwrap().as_str(),
        common::id("s_plain").as_str()
    );
}

#[test]
fn a_torn_archived_tail_keeps_the_last_complete_marker() {
    let (_root, sessions) = setup();
    let text = format!(
        "{}\n{}\n{{\"kind\": \"arch",
        started_line("s_t", 100, "/w"),
        line("s_t", "fiber_exited", json!(400)),
    );
    logged_text(&sessions, "s_t", &text);
    logged_lines(
        &sessions,
        "s_c",
        &[
            started_line("s_c", 100, "/w"),
            line("s_c", "fiber_exited", json!(300)),
        ],
    );

    // The torn marker is skipped: the session counts as not archived,
    // and its last complete line beats the competitor.
    assert_eq!(
        log::most_recent(&sessions, &|_| true).unwrap().as_str(),
        common::id("s_t").as_str()
    );
}
