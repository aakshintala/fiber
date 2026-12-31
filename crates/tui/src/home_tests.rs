//! Tests for the session list's data: folding statuses, `session_left`,
//! `recent` pages, keys, glyphs and lines.

use super::{
    HomeScreen, Left, ListLine, Row, Sessions, State, Subs, delete_line, from_status, glyph, line,
    line_with, opening, quit_count, recent_rows,
};
use contract::commands::SubscribeLevel;
use contract::events::EventKind;
use contract::{Envelope, SessionId};
use serde_json::{Value, json};

/// Session rows in the form test assertions read them.
#[cfg(test)]
pub(crate) fn home_test_rows(screen: &HomeScreen) -> Vec<(u64, String)> {
    screen
        .list
        .iter()
        .filter_map(|line| match line {
            ListLine::Live {
                key,
                glyph,
                name,
                wait,
                ..
            } => {
                let line = wait.as_ref().filter(|wait| !wait.is_empty()).map_or_else(
                    || format!("{glyph}  {name}"),
                    |wait| format!("{glyph}  {name}  {wait}"),
                );
                Some((*key, line))
            }
            ListLine::Exited {
                key,
                glyph,
                name,
                wait,
                ..
            } => {
                let note = wait.as_ref().map_or_else(String::new, |w| format!("  {w}"));
                Some((*key, format!("{glyph}  {name}{note}")))
            }
            ListLine::ArchivedHead { .. } => None,
            ListLine::Head { .. } | ListLine::ExitedHead { .. } | ListLine::More { .. } => None,
        })
        .collect()
}

const PROJECT: &str = "-Users-a-work-fiber-.git";
const OTHER: &str = "-Users-a-work-lens-.git";

/// A `session_status` payload with `state` beside the base keys.
fn payload(state: Value) -> Value {
    let mut payload = json!({
        "name": "fix the parser",
        "workspace": "/Users/a/work/fiber",
        "project": PROJECT,
        "started": 0, "calls": 0, "since": 0,
        "spend": {"tokens": {"input": 1, "cache_read": 0, "cache_write": {},
            "output": 2}, "cost": 0.0, "subscription_cost": 0.0},
        "delegates": 0,
        "jobs": 0,
        "model": "test/model", "clients": 0,
    });
    let into = payload.as_object_mut().unwrap_or_else(|| panic!("object"));
    for (key, value) in state.as_object().unwrap_or_else(|| panic!("state object")) {
        into.insert(key.clone(), value.clone());
    }
    payload
}

/// A `session_status` envelope for `session` in `state`.
fn envelope(session: &str, state: Value) -> Envelope {
    {
        crate::app::testkit::envelope_with_metadata(
            EventKind::SessionStatus,
            SessionId(session.to_owned()),
            0,
            None,
            None,
            None,
            payload(state).as_object().cloned().unwrap_or_default(),
        )
    }
}

/// The rows shown for `project`, unscoped.
fn shown(sessions: &Sessions) -> Vec<String> {
    sessions
        .all()
        .iter()
        .map(|row| line(row, Some(PROJECT)))
        .collect()
}

/// A `recent` answer's `result` from `rows`.
fn result(rows: Vec<Value>) -> Value {
    json!({"sessions": rows})
}

/// One `recent` row: its session, name, how it ended, and its last status.
fn recent_row(session: &str, name: &str, how: &str, status: Option<Value>) -> Value {
    let mut row = json!({
        "session_id": session,
        "ts": 0,
        "project": PROJECT,
        "workspace": "/Users/a/work/fiber",
        "name": name,
        "how": how,
    });
    if let (Some(into), Some(status)) = (row.as_object_mut(), status) {
        into.insert("status".to_owned(), status);
    }
    row
}

fn section_row(id: &str, project: &str, started: u64) -> Row {
    from_status(&envelope(
        id,
        json!({"state": "idle", "project": project,
        "workspace": format!("/work/{project}"), "started": started}),
    ))
}

#[test]
fn exited_rows_show_the_smaller_status_age_first() {
    let mut sessions = Sessions::default();
    let older = recent_row(
        "s_aaaaaaaaaaaaaaaa",
        "older",
        "exited",
        Some(payload(
            json!({"state": "idle", "started": 1, "since": 100}),
        )),
    );
    let newer = recent_row(
        "s_bbbbbbbbbbbbbbbb",
        "newer",
        "exited",
        Some(payload(
            json!({"state": "idle", "started": 2, "since": 200}),
        )),
    );
    let mut older = older;
    older["ts"] = json!(400);
    let mut newer = newer;
    newer["ts"] = json!(300);
    let (rows, _) = recent_rows(&result(vec![older, newer]));
    sessions.scoped(rows);
    let sections = sessions.sections(Some(PROJECT));
    let names: Vec<_> = sections[0]
        .exited
        .iter()
        .map(|row| row.name.as_str())
        .collect();
    assert_eq!(names, ["newer", "older"]);
}

#[test]
fn sections_put_the_launch_project_first_then_first_start_order() {
    let mut sessions = Sessions::default();
    for (id, project) in [("s_a", "other"), ("s_b", PROJECT), ("s_c", "third")] {
        sessions.status(section_row(id, project, 0));
    }
    let sections = sessions.sections(Some(PROJECT));
    assert_eq!(
        sections.iter().map(|s| s.project).collect::<Vec<_>>(),
        [PROJECT, "other", "third"]
    );
    assert_eq!(sections[1].name, "other");
    assert_eq!(sections[1].start, Some(sections[1].live[0].key));
    assert_eq!(
        sessions
            .sections(Some("absent"))
            .iter()
            .map(|s| s.project)
            .collect::<Vec<_>>(),
        ["other", PROJECT, "third"]
    );
    assert_eq!(sessions.all().len(), 3);
}

#[test]
fn a_project_keeps_its_place_when_its_last_live_session_leaves() {
    let mut sessions = Sessions::default();
    for (id, project, started) in [
        ("s_a", "first", 1),
        ("s_b", "first", 2),
        ("s_c", "second", 3),
    ] {
        sessions.status(section_row(id, project, started));
    }
    // "first" keeps an exited session once its live one is deleted.
    sessions.left(&SessionId("s_a".into()), Left::Exited);
    sessions.left(&SessionId("s_b".into()), Left::Exited);
    sessions.remove(&SessionId("s_b".into()));
    // Deleting the project's first session moves nothing either.
    sessions.status(section_row("s_d", "first", 4));
    sessions.remove(&SessionId("s_a".into()));
    assert_eq!(
        sessions
            .sections(Some("absent"))
            .iter()
            .map(|s| s.project)
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
}

#[test]
fn projects_sort_by_earliest_start_whether_live_or_exited() {
    let mut sessions = Sessions::default();
    for (id, project, started) in [
        ("s_a", "late", 3),
        ("s_b", "early", 1),
        ("s_c", "live", 9),
        ("s_d", "tie", 3),
    ] {
        sessions.status(section_row(id, project, started));
    }
    for id in ["s_a", "s_b", "s_d"] {
        sessions.left(&SessionId(id.into()), Left::Exited);
    }
    let mut missing = section_row("s_e", "missing", 0);
    missing.status = None;
    sessions.status(missing);
    sessions.left(&SessionId("s_e".into()), Left::Exited);
    assert_eq!(
        sessions
            .sections(Some("absent"))
            .iter()
            .map(|s| s.project)
            .collect::<Vec<_>>(),
        ["early", "late", "tie", "live", "missing"]
    );
    assert_eq!(sessions.sections(Some("late"))[0].project, "late");
}

#[test]
fn a_crashed_feed_row_is_exited_not_live() {
    let mut sessions = Sessions::default();
    for (id, spend) in [
        ("s_a", 1.35),
        ("s_b", 1.10),
        ("s_c", 0.05),
        ("s_d", 0.42),
        ("s_e", 1.0),
    ] {
        let mut row = section_row(id, PROJECT, 0);
        row.spend = spend;
        sessions.status(row);
    }
    sessions.left(&SessionId("s_c".into()), Left::Crashed);
    let sections = sessions.sections(Some(PROJECT));
    assert_eq!(sections[0].live.len(), 4);
    assert_eq!(
        crate::format::money(sections[0].live.iter().map(|r| r.spend).sum()),
        "$3.87"
    );
    assert_eq!(sections[0].exited.len(), 1);
}

#[test]
fn a_feed_row_that_left_exited_joins_the_exited_rows_newest_first() {
    let mut sessions = Sessions::default();
    for id in ["s_a", "s_b", "s_c"] {
        sessions.status(section_row(id, PROJECT, 0));
    }
    sessions.left(&SessionId("s_a".into()), Left::Exited);
    sessions.left(&SessionId("s_c".into()), Left::Exited);
    sessions.recent(
        recent_rows(&result(vec![recent_row("s_d", "recent", "exited", None)])).0,
        true,
    );
    let sections = sessions.sections(Some(PROJECT));
    assert_eq!(
        sections[0]
            .live
            .iter()
            .map(|r| r.id.0.as_str())
            .collect::<Vec<_>>(),
        ["s_b"]
    );
    assert_eq!(
        sections[0]
            .exited
            .iter()
            .map(|r| r.id.0.as_str())
            .collect::<Vec<_>>(),
        ["s_c", "s_a", "s_d"]
    );
}

#[test]
fn exited_rows_cap_at_three_and_count_the_rest() {
    for count in [0, 1, 2, 3, 4] {
        let mut sessions = Sessions::default();
        sessions.status(section_row("s_live", PROJECT, 0));
        sessions.recent(
            recent_rows(&result(
                (0..count)
                    .map(|i| recent_row(&format!("s_{i}"), "recent", "exited", None))
                    .collect(),
            ))
            .0,
            true,
        );
        let sections = sessions.sections(Some(PROJECT));
        assert_eq!(sections[0].shown_exited, count.min(3));
        assert_eq!(sections[0].hidden(), count.saturating_sub(3));
    }
}

#[test]
fn expanding_a_project_shows_every_loaded_exited_row_and_only_that_project() {
    let mut sessions = Sessions::default();
    for project in [PROJECT, OTHER] {
        for i in 0..4 {
            let id = format!("s_{project}_{i}");
            sessions.status(section_row(&id, project, 0));
            sessions.left(&SessionId(id), Left::Exited);
        }
    }
    sessions.expand(PROJECT);
    sessions.expand(PROJECT);
    let sections = sessions.sections(Some(PROJECT));
    assert_eq!(sections[0].shown_exited, 4);
    assert_eq!(sections[0].hidden(), 0);
    assert_eq!(sections[1].shown_exited, 3);
    assert_eq!(sections[1].hidden(), 1);
    sessions.recent(Vec::new(), true);
    assert_eq!(sessions.sections(Some(PROJECT))[0].shown_exited, 4);
}

#[test]
fn an_unreadable_row_stays_in_its_stored_project() {
    let mut sessions = Sessions::default();
    let mut row = section_row("s_a", "stored", 0);
    row.state = State::Unreadable;
    row.status = None;
    row.workspace.clear();
    sessions.status(row);
    let sections = sessions.sections(Some(PROJECT));
    assert_eq!(sections[0].project, "stored");
    assert_eq!(sections[0].name, "stored");
    assert_eq!(sections[0].start, None);
}

#[test]
fn a_recent_row_keeps_its_last_status() {
    let rows = recent_rows(&result(vec![
        recent_row(
            "s_a",
            "present",
            "exited",
            Some(payload(json!({"state": "idle", "turns": 5, "since": 123}))),
        ),
        recent_row("s_b", "absent", "exited", None),
    ]))
    .0;
    let status = rows[0].status.as_ref().unwrap();
    assert_eq!(status.turns, Some(5));
    assert_eq!(status.since, 123);
    assert_eq!(rows[1].status, None);
}

#[test]
fn a_status_adds_a_row_and_a_second_updates_it_in_place() {
    let mut sessions = Sessions::default();
    sessions.status(from_status(&envelope(
        "s_aaaaaaaaaaaaaaaa",
        json!({"state": "streaming"}),
    )));
    assert_eq!(shown(&sessions), ["●  fix the parser"]);
    let key = sessions.all()[0].key;
    let mut renamed = payload(json!({"state": "streaming"}));
    renamed["name"] = json!("tidy docs");
    sessions.status(from_status(&{
        let mut test_value = envelope("s_aaaaaaaaaaaaaaaa", json!({"state": "streaming"}));
        test_value.payload = renamed.as_object().cloned().unwrap_or_default();
        test_value
    }));
    assert_eq!(shown(&sessions), ["●  tidy docs"]);
    assert_eq!(sessions.all()[0].key, key);
}

#[test]
fn a_status_that_began_before_the_held_one_changes_nothing() {
    let mut sessions = Sessions::default();
    let id = "s_aaaaaaaaaaaaaaaa";
    let state_at =
        |state: &str, since: u64| json!({"state": state, "started": 0, "calls": 0, "since": since});
    sessions.status(from_status(&envelope(id, state_at("idle", 9))));
    // Just below the held `since`: a late copy, ignored.
    sessions.status(from_status(&envelope(id, state_at("streaming", 8))));
    assert_eq!(shown(&sessions), ["✓  fix the parser"]);
    // At the held `since`: the same status again, folded.
    sessions.status(from_status(&envelope(id, state_at("streaming", 9))));
    assert_eq!(shown(&sessions), ["●  fix the parser"]);
    // Above it: newer, folded.
    sessions.status(from_status(&envelope(id, state_at("idle", 10))));
    assert_eq!(shown(&sessions), ["✓  fix the parser"]);
}

#[test]
fn an_equal_or_older_status_after_session_left_keeps_the_row_left() {
    let mut sessions = Sessions::default();
    let id = "s_aaaaaaaaaaaaaaaa";
    let status = |since| {
        from_status(&envelope(
            id,
            json!({"state": "idle", "started": 0, "calls": 0, "since" : since}),
        ))
    };
    sessions.status(status(9));
    sessions.left(&SessionId(id.to_owned()), Left::Exited);
    sessions.status(status(9));
    assert_eq!(shown(&sessions), ["○  fix the parser"]);
    sessions.status(status(8));
    assert_eq!(shown(&sessions), ["○  fix the parser"]);
    sessions.status(status(10));
    assert_eq!(shown(&sessions), ["✓  fix the parser"]);
}

#[test]
fn a_resumed_process_replaces_a_crashed_retry_with_an_older_since() {
    let mut sessions = Sessions::default();
    let id = "s_aaaaaaaaaaaaaaaa";
    let mut retry = envelope(
        id,
        json!({"state": "retrying", "started": 10, "process_started": 10, "since": 90}),
    );
    retry.ts = 90;
    sessions.status(from_status(&retry));
    let key = sessions.all()[0].key;
    sessions.left(&SessionId(id.to_owned()), Left::Crashed);
    let mut resumed = envelope(
        id,
        json!({"state": "idle", "started": 10, "process_started": 100, "since": 20}),
    );
    resumed.ts = 110;
    sessions.status(from_status(&resumed));
    assert_eq!(shown(&sessions), ["✓  fix the parser"]);
    assert_eq!(sessions.all()[0].key, key);
}

#[test]
fn a_late_status_from_the_crashed_process_keeps_the_row_crashed() {
    let mut sessions = Sessions::default();
    let id = "s_aaaaaaaaaaaaaaaa";
    let mut retry = envelope(
        id,
        json!({"state": "retrying", "started": 10, "process_started": 10, "since": 90}),
    );
    retry.ts = 90;
    sessions.status(from_status(&retry));
    sessions.left(&SessionId(id.to_owned()), Left::Crashed);
    let mut late = envelope(
        id,
        json!({"state": "idle", "started": 10, "process_started": 10, "since": 95}),
    );
    late.ts = 110;
    sessions.status(from_status(&late));
    assert_eq!(shown(&sessions), ["✗  fix the parser"]);
}

#[test]
fn a_crashed_row_takes_an_equal_status_only_from_a_later_line() {
    let mut sessions = Sessions::default();
    let id = "s_aaaaaaaaaaaaaaaa";
    let status = |since, ts| {
        let mut line = envelope(
            id,
            json!({"state": "idle", "started": 0, "calls": 0, "since" : since}),
        );
        line.ts = ts;
        from_status(&line)
    };
    sessions.status(status(9, 20));
    sessions.left(&SessionId(id.to_owned()), Left::Crashed);
    // The other writer's late copy of the held line, and an older line.
    sessions.status(status(9, 20));
    sessions.status(status(9, 19));
    sessions.status(status(8, 30));
    assert_eq!(shown(&sessions), ["✗  fix the parser"]);
    // A status this terminal cannot read says nothing about a resume.
    sessions.status(from_status(&envelope(id, json!({"state": "idle"}))));
    assert_eq!(shown(&sessions), ["✗  fix the parser"]);
    sessions.status(status(9, 30));
    assert_eq!(shown(&sessions), ["✓  fix the parser"]);
}

#[test]
fn an_older_writer_can_clear_a_crash_with_a_newer_since() {
    let mut sessions = Sessions::default();
    let id = "s_aaaaaaaaaaaaaaaa";
    let mut held = envelope(id, json!({"state": "idle", "started": 0, "since": 9}));
    held.ts = 20;
    sessions.status(from_status(&held));
    sessions.left(&SessionId(id.to_owned()), Left::Crashed);
    let mut resumed = envelope(id, json!({"state": "idle", "started": 0, "since": 10}));
    resumed.ts = 30;
    sessions.status(from_status(&resumed));
    assert_eq!(shown(&sessions), ["✓  fix the parser"]);
}

#[test]
fn a_status_in_the_same_millisecond_loses_to_a_held_waiting_one() {
    let mut sessions = Sessions::default();
    let id = "s_aaaaaaaaaaaaaaaa";
    let waiting = json!({"state": "waiting", "started": 0, "calls": 0, "since": 9,
        "waiting": {"request_id": "r_1", "kind": "approval", "summary": "x"}});
    let tool = json!({"state": "tool", "started": 0, "calls": 0, "since": 9, "tool": "bash"});
    sessions.status(from_status(&envelope(id, tool.clone())));
    // Waiting replaces a tool that began in the same millisecond.
    sessions.status(from_status(&envelope(id, waiting.clone())));
    assert_eq!(shown(&sessions), ["!  fix the parser  approval: x"]);
    // The late copy of the tool does not replace the waiting.
    sessions.status(from_status(&envelope(id, tool)));
    assert_eq!(shown(&sessions), ["!  fix the parser  approval: x"]);
    // Another waiting status in that millisecond folds.
    sessions.status(from_status(&envelope(id, waiting)));
    assert_eq!(shown(&sessions), ["!  fix the parser  approval: x"]);
}

#[test]
fn a_new_status_goes_after_the_rows_already_there() {
    let mut sessions = Sessions::default();
    for session in ["s_aaaaaaaaaaaaaaaa", "s_bbbbbbbbbbbbbbbb"] {
        sessions.status(from_status(&envelope(session, json!({"state": "idle"}))));
    }
    assert_eq!(shown(&sessions), ["✓  fix the parser", "✓  fix the parser"]);
    let ids: Vec<String> = sessions.all().iter().map(|row| row.id.0.clone()).collect();
    assert_eq!(ids, ["s_aaaaaaaaaaaaaaaa", "s_bbbbbbbbbbbbbbbb"]);
}

#[test]
fn a_status_for_a_recent_row_moves_it_and_keeps_its_key() {
    let mut sessions = Sessions::default();
    sessions.recent(
        recent_rows(&result(vec![
            recent_row("s_aaaaaaaaaaaaaaaa", "first", "exited", None),
            recent_row("s_bbbbbbbbbbbbbbbb", "second", "exited", None),
        ]))
        .0,
        true,
    );
    let key = sessions.all()[1].key;
    sessions.status(from_status(&envelope(
        "s_bbbbbbbbbbbbbbbb",
        json!({"state": "streaming"}),
    )));
    // The resumed session moves into the feed rows, live again.
    assert_eq!(shown(&sessions), ["●  fix the parser", "○  first"]);
    let rows = sessions.all();
    assert_eq!(rows[0].id.0, "s_bbbbbbbbbbbbbbbb");
    assert_eq!(rows[0].key, key);
    assert_eq!(rows[0].left, None);
}

#[test]
fn a_later_status_with_a_new_name_renames_the_row() {
    let mut sessions = Sessions::default();
    sessions.status(from_status(&envelope(
        "s_aaaaaaaaaaaaaaaa",
        json!({"state": "idle"}),
    )));
    let mut renamed = payload(json!({"state": "idle"}));
    renamed["name"] = json!("tidy docs");
    sessions.status(from_status(&{
        let mut test_value = envelope("s_aaaaaaaaaaaaaaaa", json!({"state": "idle"}));
        test_value.payload = renamed.as_object().cloned().unwrap_or_default();
        test_value
    }));
    assert_eq!(shown(&sessions), ["✓  tidy docs"]);
}

#[test]
fn a_crashed_left_marks_the_row_in_place() {
    let mut sessions = Sessions::default();
    for session in ["s_aaaaaaaaaaaaaaaa", "s_bbbbbbbbbbbbbbbb"] {
        sessions.status(from_status(&envelope(session, json!({"state": "idle"}))));
    }
    sessions.left(&SessionId("s_aaaaaaaaaaaaaaaa".to_owned()), Left::Crashed);
    assert_eq!(shown(&sessions), ["✗  fix the parser", "✓  fix the parser"]);
}

#[test]
fn an_exited_left_marks_the_row_in_place() {
    let mut sessions = Sessions::default();
    for session in ["s_aaaaaaaaaaaaaaaa", "s_bbbbbbbbbbbbbbbb"] {
        sessions.status(from_status(&envelope(session, json!({"state": "idle"}))));
    }
    sessions.left(&SessionId("s_bbbbbbbbbbbbbbbb".to_owned()), Left::Exited);
    assert_eq!(shown(&sessions), ["✓  fix the parser", "○  fix the parser"]);
}

#[test]
fn a_left_for_an_unknown_session_changes_nothing() {
    let mut sessions = Sessions::default();
    sessions.status(from_status(&envelope(
        "s_aaaaaaaaaaaaaaaa",
        json!({"state": "idle"}),
    )));
    sessions.left(&SessionId("s_bbbbbbbbbbbbbbbb".to_owned()), Left::Exited);
    assert_eq!(shown(&sessions), ["✓  fix the parser"]);
}

#[test]
fn a_left_for_an_archived_row_keeps_the_project_s_other_archived_rows() {
    let mut sessions = Sessions::default();
    sessions.archived_scoped(
        PROJECT,
        recent_rows(&result(vec![
            recent_row("s_a", "a", "exited", None),
            recent_row("s_b", "b", "exited", None),
        ]))
        .0,
    );
    sessions.note_archived_total(PROJECT, 2);
    sessions.left(&SessionId("s_a".to_owned()), Left::Exited);
    // Only the leaving id drops out of the archived map: dropping the
    // cleanup's `!` keeps just empty rows and fails the assertions below.
    assert!(!sessions.is_archived(&SessionId("s_a".to_owned())));
    assert!(sessions.is_archived(&SessionId("s_b".to_owned())));
    assert_eq!(sessions.archived_loaded(PROJECT), 1);
}

#[test]
fn the_first_recent_page_replaces_skips_feed_rows_and_keeps_keys() {
    let mut sessions = Sessions::default();
    sessions.status(from_status(&envelope(
        "s_ffffffffffffffff",
        json!({"state": "streaming"}),
    )));
    sessions.recent(
        recent_rows(&result(vec![
            recent_row("s_aaaaaaaaaaaaaaaa", "first", "exited", None),
            recent_row("s_bbbbbbbbbbbbbbbb", "second", "exited", None),
        ]))
        .0,
        true,
    );
    let keys: Vec<u64> = sessions.all().iter().map(|row| row.key).collect();
    // A first page listing the same ids again keeps their keys, drops the
    // missing row, and skips the id already in the feed.
    sessions.recent(
        recent_rows(&result(vec![
            recent_row("s_bbbbbbbbbbbbbbbb", "second", "exited", None),
            recent_row("s_cccccccccccccccc", "third", "crashed", None),
            recent_row("s_ffffffffffffffff", "live", "exited", None),
        ]))
        .0,
        true,
    );
    assert_eq!(
        shown(&sessions),
        ["●  fix the parser", "○  second", "✗  third"]
    );
    assert_eq!(sessions.all()[1].key, keys[2], "the kept row keeps its key",);
}

#[test]
fn an_older_page_skips_ids_already_in_the_feed() {
    let mut sessions = Sessions::default();
    sessions.status(from_status(&envelope(
        "s_aaaaaaaaaaaaaaaa",
        json!({"state": "streaming"}),
    )));
    // The older page names the live id again beside a new one: only
    // the new one appends.
    sessions.recent(
        recent_rows(&result(vec![
            recent_row("s_aaaaaaaaaaaaaaaa", "live", "exited", None),
            recent_row("s_bbbbbbbbbbbbbbbb", "second", "exited", None),
        ]))
        .0,
        false,
    );
    assert_eq!(shown(&sessions), ["●  fix the parser", "○  second"]);
    assert_eq!(sessions.all().len(), 2);
}

#[test]
fn remove_drops_only_the_named_row() {
    let mut sessions = Sessions::default();
    sessions.recent(
        recent_rows(&result(vec![
            recent_row("s_aaaaaaaaaaaaaaaa", "first", "exited", None),
            recent_row("s_bbbbbbbbbbbbbbbb", "second", "exited", None),
        ]))
        .0,
        true,
    );
    sessions.remove(&SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    assert_eq!(shown(&sessions), ["○  second"]);
}

#[test]
fn removing_a_feed_row_keeps_the_others_in_order() {
    let mut sessions = Sessions::default();
    for session in [
        "s_aaaaaaaaaaaaaaaa",
        "s_bbbbbbbbbbbbbbbb",
        "s_cccccccccccccccc",
    ] {
        sessions.status(from_status(&envelope(session, json!({"state": "idle"}))));
    }
    sessions.remove(&SessionId("s_bbbbbbbbbbbbbbbb".to_owned()));
    let ids: Vec<String> = sessions.all().iter().map(|row| row.id.0.clone()).collect();
    assert_eq!(ids, ["s_aaaaaaaaaaaaaaaa", "s_cccccccccccccccc"]);
}

#[test]
fn spend_adds_cost_and_subscription_cost() {
    let mut spending = payload(json!({"state": "streaming"}));
    spending["spend"] = json!({"tokens": {"input": 1, "cache_read": 0,
        "cache_write": {}, "output": 2}, "cost": 0.41, "subscription_cost": 0.19});
    let row = from_status(&{
        let mut test_value = envelope("s_aaaaaaaaaaaaaaaa", json!({"state": "streaming"}));
        test_value.payload = spending.as_object().cloned().unwrap_or_default();
        test_value
    });
    assert!((row.spend - 0.60).abs() < 1e-9);
    assert_eq!(line(&row, Some(PROJECT)), "●  fix the parser  $0.60");
}

#[test]
fn a_recent_row_adds_cost_and_subscription_cost() {
    let mut status = payload(json!({"state": "idle"}));
    status["spend"] = json!({"tokens": {"input": 1, "cache_read": 0,
        "cache_write": {}, "output": 2}, "cost": 0.41, "subscription_cost": 0.19});
    let mut sessions = Sessions::default();
    sessions.recent(
        recent_rows(&result(vec![recent_row(
            "s_aaaaaaaaaaaaaaaa",
            "old work",
            "exited",
            Some(status),
        )]))
        .0,
        true,
    );
    let rows = sessions.all();
    assert!((rows[0].spend - 0.60).abs() < 1e-9);
    assert_eq!(shown(&sessions), ["○  old work  $0.60"]);
}

#[test]
fn an_older_recent_page_appends_and_skips_rows_already_listed() {
    let mut sessions = Sessions::default();
    sessions.recent(
        recent_rows(&result(vec![recent_row(
            "s_aaaaaaaaaaaaaaaa",
            "first",
            "exited",
            None,
        )]))
        .0,
        true,
    );
    sessions.recent(
        recent_rows(&result(vec![
            recent_row("s_aaaaaaaaaaaaaaaa", "first", "exited", None),
            recent_row("s_bbbbbbbbbbbbbbbb", "second", "crashed", None),
        ]))
        .0,
        false,
    );
    assert_eq!(shown(&sessions), ["○  first", "✗  second"]);
}

#[test]
fn a_recent_row_keeps_its_last_status_waiting_text_and_spend() {
    // A left row whose last status was waiting keeps its waiting text;
    // its glyph is ○.
    let mut waiting = payload(json!({"state": "waiting", "waiting": {
        "request_id": "r_1", "kind": "approval", "summary": "shell"}}));
    waiting["spend"] = json!({"tokens": {"input": 1, "cache_read": 0,
        "cache_write": {}, "output": 2}, "cost": 0.41, "subscription_cost": 0.0});
    let mut sessions = Sessions::default();
    sessions.recent(
        recent_rows(&result(vec![recent_row(
            "s_aaaaaaaaaaaaaaaa",
            "old work",
            "exited",
            Some(waiting),
        )]))
        .0,
        true,
    );
    assert_eq!(shown(&sessions), ["○  old work  approval: shell · $0.41"]);
}

#[test]
fn a_recent_row_that_does_not_parse_is_skipped() {
    let rows = recent_rows(&result(vec![
        json!({"ts": 0, "name": "no session"}),
        recent_row("s_aaaaaaaaaaaaaaaa", "first", "exited", None),
    ]))
    .0;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id.0, "s_aaaaaaaaaaaaaaaa");
    assert!(recent_rows(&json!({})).0.is_empty());
    assert!(recent_rows(&json!({"sessions": {}})).0.is_empty());
}

#[test]
fn keys_are_never_reused_after_a_row_drops() {
    let mut sessions = Sessions::default();
    sessions.recent(
        recent_rows(&result(vec![
            recent_row("s_aaaaaaaaaaaaaaaa", "first", "exited", None),
            recent_row("s_bbbbbbbbbbbbbbbb", "second", "exited", None),
            recent_row("s_cccccccccccccccc", "third", "exited", None),
        ]))
        .0,
        true,
    );
    let keys: Vec<u64> = sessions.all().iter().map(|row| row.key).collect();
    assert_eq!(keys.len(), 3);
    assert!(keys[0] != keys[1] && keys[1] != keys[2] && keys[0] != keys[2]);
    // A first page that drops a row, then a status for that id: a new key,
    // larger than every earlier one.
    sessions.recent(
        recent_rows(&result(vec![
            recent_row("s_aaaaaaaaaaaaaaaa", "first", "exited", None),
            recent_row("s_cccccccccccccccc", "third", "exited", None),
        ]))
        .0,
        true,
    );
    sessions.status(from_status(&envelope(
        "s_bbbbbbbbbbbbbbbb",
        json!({"state": "idle"}),
    )));
    let rows = sessions.all();
    let revived = rows
        .iter()
        .find(|row| row.id.0 == "s_bbbbbbbbbbbbbbbb")
        .unwrap_or_else(|| panic!("the revived row"));
    assert!(keys.iter().all(|key| *key != revived.key));
    assert!(keys.iter().all(|key| revived.key > *key));
}

#[test]
fn an_unreadable_status_is_a_cannot_attach_row() {
    let mut newer = envelope("s_aaaaaaaaaaaaaaaa", json!({"state": "streaming"}));
    newer.schema_version = contract::SCHEMA_VERSION + 1;
    assert_eq!(from_status(&newer).state, State::Unreadable);
    let broken = {
        let mut test_value = envelope("s_bbbbbbbbbbbbbbbb", json!({"state": "streaming"}));
        test_value.payload = [("state".to_owned(), json!("streaming"))]
            .into_iter()
            .collect();
        test_value
    };
    assert_eq!(from_status(&broken).state, State::Unreadable);
    let mut sessions = Sessions::default();
    sessions.status(from_status(&newer));
    sessions.status(from_status(&broken));
    assert_eq!(
        shown(&sessions),
        [
            "?  s_aaaaaaaaaaaaaaaa  cannot attach",
            "?  s_bbbbbbbbbbbbbbbb  cannot attach",
        ]
    );
}

#[test]
fn each_state_has_its_glyph() {
    let states = [
        (json!({"state": "streaming"}), "●"),
        (json!({"state": "tool", "tool": "shell"}), "●"),
        (json!({"state": "retrying"}), "●"),
        (
            json!({"state": "waiting", "waiting": {"request_id": "r_1",
                "kind": "approval", "summary": "shell"}}),
            "!",
        ),
        (json!({"state": "jobs"}), "●"),
        (json!({"state": "idle"}), "✓"),
    ];
    for (state, glyph) in states {
        let row = from_status(&envelope("s_aaaaaaaaaaaaaaaa", state));
        assert!(line(&row, Some(PROJECT)).starts_with(glyph), "{row:?}");
    }
    let mut live = from_status(&envelope("s_aaaaaaaaaaaaaaaa", json!({"state": "idle"})));
    live.left = Some(Left::Exited);
    assert!(line(&live, Some(PROJECT)).starts_with("○"));
    live.left = Some(Left::Crashed);
    assert!(line(&live, Some(PROJECT)).starts_with("✗"));
    let unreadable = from_status(&{
        let mut test_value = envelope("s_aaaaaaaaaaaaaaaa", json!({"state": "idle"}));
        test_value.payload = [("state".to_owned(), json!("idle"))].into_iter().collect();
        test_value
    });
    assert!(line(&unreadable, Some(PROJECT)).starts_with("?"));
}

#[test]
fn the_line_shows_waiting_text_for_an_approval_and_a_question() {
    let mut spending = payload(json!({"state": "waiting", "waiting": {
        "request_id": "r_1", "kind": "approval",
        "summary": "shell cargo publish --dry-run"}}));
    spending["spend"] = json!({"tokens": {"input": 1, "cache_read": 0,
        "cache_write": {}, "output": 2}, "cost": 0.41, "subscription_cost": 0.0});
    let approval = from_status(&{
        let mut test_value = envelope("s_aaaaaaaaaaaaaaaa", json!({"state": "waiting"}));
        test_value.payload = spending.as_object().cloned().unwrap_or_default();
        test_value
    });
    assert!(approval.waiting.is_some());
    assert_eq!(
        line(&approval, Some(PROJECT)),
        "!  fix the parser  approval: shell cargo publish --dry-run · $0.41"
    );
    let question = from_status(&envelope(
        "s_bbbbbbbbbbbbbbbb",
        json!({"state": "waiting", "waiting": {"request_id": "q_1",
            "kind": "question", "summary": "2 of 3 answered"}}),
    ));
    assert_eq!(
        line(&question, Some(PROJECT)),
        "!  fix the parser  question: 2 of 3 answered"
    );
    let offer = from_status(&envelope(
        "s_cccccccccccccccc",
        json!({"state": "waiting", "waiting": {"request_id": "o_1",
            "kind": "offer", "summary": "switch to plan mode"}}),
    ));
    assert_eq!(
        line(&offer, Some(PROJECT)),
        "!  fix the parser  offer: switch to plan mode"
    );
}

#[test]
fn spend_is_left_out_at_zero_and_shown_below_a_cent() {
    let mut sessions = Sessions::default();
    sessions.status(from_status(&envelope(
        "s_aaaaaaaaaaaaaaaa",
        json!({"state": "idle"}),
    )));
    let mut drip = payload(json!({"state": "idle"}));
    drip["name"] = json!("tidy docs");
    drip["spend"] = json!({"tokens": {"input": 1, "cache_read": 0,
        "cache_write": {}, "output": 2}, "cost": 0.001, "subscription_cost": 0.0});
    sessions.status(from_status(&{
        let mut test_value = envelope("s_bbbbbbbbbbbbbbbb", json!({"state": "idle"}));
        test_value.payload = drip.as_object().cloned().unwrap_or_default();
        test_value
    }));
    assert_eq!(
        shown(&sessions),
        ["✓  fix the parser", "✓  tidy docs  $0.0010"]
    );
}

#[test]
fn the_segment_shows_only_outside_the_launch_project() {
    let mut here = payload(json!({"state": "idle"}));
    here["workspace"] = json!("/Users/a/work/fiber");
    let mut away = payload(json!({"state": "idle"}));
    away["name"] = json!("tidy docs");
    away["workspace"] = json!("/Users/a/work/lens");
    away["project"] = json!(OTHER);
    let mut sessions = Sessions::default();
    sessions.status(from_status(&{
        let mut test_value = envelope("s_aaaaaaaaaaaaaaaa", json!({"state": "idle"}));
        test_value.payload = here.as_object().cloned().unwrap_or_default();
        test_value
    }));
    sessions.status(from_status(&{
        let mut test_value = envelope("s_bbbbbbbbbbbbbbbb", json!({"state": "idle"}));
        test_value.payload = away.as_object().cloned().unwrap_or_default();
        test_value
    }));
    assert_eq!(
        shown(&sessions),
        ["✓  fix the parser", "✓  tidy docs  lens"]
    );
}

#[test]
fn an_empty_name_shows_the_id() {
    let mut payload = payload(json!({"state": "idle"}));
    payload["name"] = json!("");
    let row = from_status(&{
        let mut test_value = envelope("s_aaaaaaaaaaaaaaaa", json!({"state": "idle"}));
        test_value.payload = payload.as_object().cloned().unwrap_or_default();
        test_value
    });
    assert_eq!(line(&row, Some(PROJECT)), "✓  s_aaaaaaaaaaaaaaaa");
}

#[test]
fn a_note_replaces_the_detail() {
    let row = Row {
        key: 0,
        id: SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
        name: "fix the parser".to_owned(),
        workspace: "/Users/a/work/fiber".to_owned(),
        project: PROJECT.to_owned(),
        git: false,
        state: State::Waiting,
        left: None,
        waiting: Some("approval: shell".to_owned()),
        spend: 0.41,
        jobs: 0,
        delegates: 0,
        clients: 0,
        note: Some("held by another process".to_owned()),
        status: None,
        sent: 0,
    };
    assert_eq!(
        line(&row, Some(PROJECT)),
        "!  fix the parser  held by another process"
    );
}

/// A row named `name`, live and idle with no detail.
fn named(name: &str) -> Row {
    Row {
        key: 0,
        id: SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
        name: name.to_owned(),
        workspace: "/Users/a/work/fiber".to_owned(),
        project: PROJECT.to_owned(),
        git: false,
        state: State::Idle,
        left: None,
        waiting: None,
        spend: 0.0,
        jobs: 0,
        delegates: 0,
        clients: 0,
        note: None,
        status: None,
        sent: 0,
    }
}

#[test]
fn control_characters_in_a_name_draw_as_spaces_in_the_row_line() {
    // Every control character draws as a space: the printable chars
    // around them stay, so flipping the `is_control` predicate fails.
    let row = named("a\nb\tc\u{1b}d\u{07}e");
    assert_eq!(line(&row, Some(PROJECT)), "✓  a b c d e");
    assert_eq!(
        row.name, "a\nb\tc\u{1b}d\u{07}e",
        "the stored name keeps its characters",
    );
}

#[test]
fn control_characters_in_a_name_draw_as_spaces_in_the_delete_question() {
    let row = named("a\nb\tc\u{1b}d\u{07}e");
    assert_eq!(
        delete_line(&row),
        "Delete a b c d e (s_aaaaaaaaaaaaaaaa)? \
         It cannot be undone · Enter delete · Esc keep"
    );
    assert_eq!(
        row.name, "a\nb\tc\u{1b}d\u{07}e",
        "the stored name keeps its characters",
    );
}

#[test]
fn a_name_without_control_characters_draws_unchanged() {
    let row = named("fix the parser");
    assert_eq!(line(&row, Some(PROJECT)), "✓  fix the parser");
    assert_eq!(
        delete_line(&row),
        "Delete fix the parser (s_aaaaaaaaaaaaaaaa)? \
         It cannot be undone · Enter delete · Esc keep"
    );
}

/// A session id for the subscription tests.
fn session() -> SessionId {
    SessionId("s_aaaaaaaaaaaaaaaa".to_owned())
}

#[test]
fn accept_holds_the_level_for_its_session_only() {
    let mut subs = Subs::default();
    let other = SessionId("s_bbbbbbbbbbbbbbbb".to_owned());
    assert_eq!(subs.accepted_level(&session()), None);
    assert!(!subs.full(&session()));
    subs.accept(session(), SubscribeLevel::Summary);
    assert_eq!(
        subs.accepted_level(&session()),
        Some(SubscribeLevel::Summary)
    );
    assert!(!subs.full(&session()));
    subs.accept(session(), SubscribeLevel::Full);
    assert_eq!(subs.accepted_level(&session()), Some(SubscribeLevel::Full));
    assert!(subs.full(&session()));
    assert_eq!(subs.accepted_level(&other), None);
    assert!(!subs.full(&other));
    subs.accept(session(), SubscribeLevel::Summary);
    assert!(!subs.full(&session()));
}

#[test]
fn opening_from_each_level() {
    assert_eq!(opening(None).to_vec(), vec![SubscribeLevel::Summary]);
    assert_eq!(opening(Some(SubscribeLevel::Summary)).to_vec(), vec![]);
    assert_eq!(
        opening(Some(SubscribeLevel::Full)).to_vec(),
        vec![SubscribeLevel::Summary]
    );
}

#[test]
fn quit_count_names_working_and_elsewhere() {
    assert_eq!(quit_count(2, 0), "2 sessions working");
    assert_eq!(quit_count(1, 0), "1 session working");
    assert_eq!(quit_count(1, 1), "1 session working, 1 also open elsewhere");
    assert_eq!(
        quit_count(3, 2),
        "3 sessions working, 2 also open elsewhere"
    );
}

/// A `session_status` payload with `state` in git on `main`.
fn git_payload(state: Value) -> Value {
    let mut payload = payload(state);
    payload["git"] = json!({"branch": "main"});
    payload
}

#[test]
fn a_feed_row_is_in_git_when_its_status_carries_git() {
    // Both sides of the `is_some`: a status with git reads true, one
    // without reads false.
    let row = from_status(&{
        let mut test_value = envelope("s_aaaaaaaaaaaaaaaa", json!({"state": "idle"}));
        test_value.payload = git_payload(json!({"state": "idle"}))
            .as_object()
            .cloned()
            .unwrap_or_default();
        test_value
    });
    assert!(row.git);
    let plain = from_status(&envelope("s_bbbbbbbbbbbbbbbb", json!({"state": "idle"})));
    assert!(!plain.git);
}

#[test]
fn a_recent_row_is_in_git_when_its_last_status_is() {
    let mut sessions = Sessions::default();
    sessions.recent(
        recent_rows(&result(vec![
            recent_row(
                "s_aaaaaaaaaaaaaaaa",
                "git work",
                "exited",
                Some(git_payload(json!({"state": "idle"}))),
            ),
            recent_row("s_bbbbbbbbbbbbbbbb", "plain work", "exited", None),
        ]))
        .0,
        true,
    );
    let rows = sessions.all();
    assert!(rows[0].git);
    assert!(!rows[1].git);
}

#[test]
fn an_unreadable_row_is_never_in_git() {
    let mut newer = envelope("s_aaaaaaaaaaaaaaaa", json!({"state": "streaming"}));
    newer.schema_version = contract::SCHEMA_VERSION + 1;
    assert!(!from_status(&newer).git);
}

#[test]
fn in_git_names_a_workspace_with_a_git_row() {
    let mut sessions = Sessions::default();
    sessions.status(from_status(&{
        let mut test_value = envelope("s_aaaaaaaaaaaaaaaa", json!({"state": "streaming"}));
        test_value.payload = git_payload(json!({"state": "streaming"}))
            .as_object()
            .cloned()
            .unwrap_or_default();
        test_value
    }));
    let mut away = payload(json!({"state": "idle"}));
    away["workspace"] = json!("/Users/a/work/lens");
    sessions.status(from_status(&{
        let mut test_value = envelope("s_bbbbbbbbbbbbbbbb", json!({"state": "idle"}));
        test_value.payload = away.as_object().cloned().unwrap_or_default();
        test_value
    }));
    // The git row's workspace reads true; a workspace whose row has no
    // git, and one with no row at all, read false.
    assert!(sessions.in_git("/Users/a/work/fiber"));
    assert!(!sessions.in_git("/Users/a/work/lens"));
    assert!(!sessions.in_git("/Users/a/work/nowhere"));
}

#[test]
fn line_with_draws_the_glyph_it_is_given() {
    let row = from_status(&envelope(
        "s_aaaaaaaaaaaaaaaa",
        json!({"state": "streaming"}),
    ));
    assert!(
        line_with(&row, Some(PROJECT), "⠋").starts_with("⠋"),
        "{row:?}"
    );
    assert!(
        line_with(&row, Some(PROJECT), "●").starts_with("●"),
        "{row:?}"
    );
}

#[test]
fn line_is_line_with_the_still_glyph() {
    for state in [
        json!({"state": "streaming"}),
        json!({"state": "retrying"}),
        json!({"state": "jobs"}),
        json!({"state": "idle"}),
    ] {
        let row = from_status(&envelope("s_aaaaaaaaaaaaaaaa", state));
        assert_eq!(
            line(&row, Some(PROJECT)),
            line_with(&row, Some(PROJECT), glyph(&row))
        );
    }
}

/// One exited `recent` row for `session` in `project`.
fn project_row(session: &str, project: &str) -> Value {
    json!({
        "session_id": session,
        "ts": 0,
        "project": project,
        "workspace": format!("/work/{project}"),
        "name": session,
        "how": "exited",
    })
}

/// The ids of every loaded row, feed first.
fn ids(sessions: &Sessions) -> Vec<&str> {
    sessions.all().iter().map(|row| row.id.0.as_str()).collect()
}

#[test]
fn recent_rows_returns_the_answer_total_when_it_is_an_integer() {
    let (rows, total) = recent_rows(&json!({"sessions": [], "total": 7}));
    assert!(rows.is_empty());
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list".
    assert_eq!(total, Some(7));
}

#[test]
fn recent_rows_leaves_the_total_empty_without_an_integer() {
    for result in [
        json!({"sessions": []}),
        json!({"sessions": [], "total": "7"}),
        json!({"sessions": [], "total": 7.5}),
        json!({"sessions": [], "total": -1}),
        json!({"sessions": [], "total": true}),
        json!({"sessions": [], "total": json!({"n": 7})}),
        json!({"sessions": [], "total": null}),
    ] {
        assert_eq!(recent_rows(&result).1, None, "{result}");
    }
    // Sessions may be missing while the total is present: the rows are
    // empty and the total still parses.
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list".
    assert_eq!(recent_rows(&json!({"total": 7})), (Vec::new(), Some(7)));
}

#[test]
fn a_scoped_page_appends_without_touching_other_projects_rows() {
    let mut sessions = Sessions::default();
    sessions.recent(
        recent_rows(&result(vec![recent_row("s_u", "unscoped", "exited", None)])).0,
        true,
    );
    let (rows, total) = recent_rows(&json!({"sessions": [project_row("s_p", OTHER)], "total": 4}));
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list".
    assert_eq!(total, Some(4));
    sessions.scoped(rows);
    sessions.note_total(OTHER, total.unwrap_or(0));
    // No `docs/<area>.md` line promises the row order for tied rows:
    // assert the ids as a set.
    let mut got = ids(&sessions);
    got.sort_unstable();
    assert_eq!(got, ["s_p", "s_u"]);
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list".
    assert_eq!(sessions.total_for(OTHER), Some(4));
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list".
    assert_eq!(sessions.total_for(PROJECT), None);
    let sections = sessions.sections(Some(PROJECT));
    // `docs/tui.md`, "The session list" and `docs/tui.md`, "The session list" (order) and `docs/tui.md`, "The session list" (counts).
    assert_eq!(sections.len(), 2);
    // `docs/tui.md`, "The session list" and `docs/tui.md`, "The session list" (order) and `docs/tui.md`, "The session list" (counts).
    assert_eq!(sections[0].total, None);
    // `docs/tui.md`, "The session list" and `docs/tui.md`, "The session list" (order) and `docs/tui.md`, "The session list" (counts).
    assert_eq!(sections[1].total, Some(4));
}

#[test]
fn a_scoped_page_skips_feed_and_earlier_scoped_duplicates() {
    let mut sessions = Sessions::default();
    sessions.status(section_row("s_feed", PROJECT, 0));
    let (first, _) = recent_rows(&json!({"sessions": [project_row("s_feed", OTHER)]}));
    sessions.scoped(first);
    // `docs/tui.md`, "The session list" and `docs/tui.md`, "The session list" (order) and `docs/tui.md`, "The session list" (counts).
    assert_eq!(ids(&sessions), ["s_feed"]);
    let (page, _) = recent_rows(&json!({
        "sessions": [project_row("s_feed", OTHER), project_row("s_new", OTHER)],
    }));
    sessions.scoped(page);
    // No `docs/<area>.md` line promises the row order for tied rows:
    // assert the ids as a set.
    let mut got = ids(&sessions);
    got.sort_unstable();
    assert_eq!(got, ["s_feed", "s_new"]);
    let (again, _) = recent_rows(&json!({"sessions": [project_row("s_new", OTHER)]}));
    sessions.scoped(again);
    // No `docs/<area>.md` line promises the row order for tied rows:
    // assert the ids as a set.
    let mut got = ids(&sessions);
    got.sort_unstable();
    assert_eq!(got, ["s_feed", "s_new"]);
}

#[test]
fn out_of_order_scoped_pages_keep_both_projects_rows() {
    let mut sessions = Sessions::default();
    let (other_first, _) = recent_rows(&json!({"sessions": [project_row("s_o1", OTHER)]}));
    sessions.scoped(other_first);
    let (own, _) = recent_rows(&json!({"sessions": [project_row("s_p1", PROJECT)]}));
    sessions.scoped(own);
    sessions.note_total(PROJECT, 2);
    sessions.note_total(OTHER, 3);
    let (other_second, _) = recent_rows(&json!({
        "sessions": [project_row("s_o1", OTHER), project_row("s_o2", OTHER)],
    }));
    sessions.scoped(other_second);
    // No `docs/<area>.md` line promises the row order for tied rows:
    // assert the ids as a set.
    let mut got = ids(&sessions);
    got.sort_unstable();
    assert_eq!(got, ["s_o1", "s_o2", "s_p1"]);
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list".
    assert_eq!(sessions.total_for(PROJECT), Some(2));
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list".
    assert_eq!(sessions.total_for(OTHER), Some(3));
}

#[test]
fn scoped_folds_leave_the_unscoped_cursor_and_paging_alone() {
    let mut sessions = Sessions::default();
    sessions.recent(
        recent_rows(&result(vec![
            recent_row("s_a", "a", "exited", None),
            recent_row("s_b", "b", "exited", None),
        ]))
        .0,
        true,
    );
    sessions.recent(
        recent_rows(&result(vec![recent_row("s_c", "c", "exited", None)])).0,
        false,
    );
    assert!(sessions.more());
    assert_eq!(
        sessions.last_recent().map(|row| row.id.0.as_str()),
        Some("s_c")
    );
    let (scoped, _) = recent_rows(&json!({"sessions": [project_row("s_p", OTHER)]}));
    sessions.scoped(scoped);
    sessions.note_total(OTHER, 9);
    assert!(sessions.more());
    assert_eq!(
        sessions.last_recent().map(|row| row.id.0.as_str()),
        Some("s_c")
    );
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list".
    assert_eq!(sessions.total_for(OTHER), Some(9));
    sessions.recent(Vec::new(), false);
    assert!(!sessions.more());
    assert_eq!(
        sessions.last_recent().map(|row| row.id.0.as_str()),
        Some("s_c")
    );
}

#[test]
fn the_unscoped_cursor_follows_unscoped_pages_only() {
    let mut sessions = Sessions::default();
    assert_eq!(sessions.last_recent(), None);
    sessions.recent(Vec::new(), true);
    assert_eq!(sessions.last_recent(), None);
    assert!(!sessions.more());
    sessions.recent(
        recent_rows(&result(vec![recent_row("s_a", "a", "exited", None)])).0,
        true,
    );
    assert_eq!(
        sessions.last_recent().map(|row| row.id.0.as_str()),
        Some("s_a")
    );
    sessions.recent(
        recent_rows(&result(vec![recent_row("s_b", "b", "exited", None)])).0,
        false,
    );
    assert_eq!(
        sessions.last_recent().map(|row| row.id.0.as_str()),
        Some("s_b")
    );
}

#[test]
fn totals_drop_together_while_rows_and_paging_stay() {
    let mut sessions = Sessions::default();
    sessions.recent(
        recent_rows(&result(vec![recent_row("s_a", "a", "exited", None)])).0,
        true,
    );
    sessions.note_total(PROJECT, 5);
    sessions.note_total(OTHER, 2);
    sessions.mark_dirty(PROJECT);
    sessions.drop_all_totals();
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list".
    assert_eq!(sessions.total_for(PROJECT), None);
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list".
    assert_eq!(sessions.total_for(OTHER), None);
    assert!(!sessions.is_dirty(PROJECT));
    // `docs/tui.md`, "The session list" and `docs/tui.md`, "The session list" (order) and `docs/tui.md`, "The session list" (counts).
    assert_eq!(ids(&sessions), ["s_a"]);
    assert!(sessions.more());
}

#[test]
fn dirty_marks_clear_one_project_at_a_time() {
    let mut sessions = Sessions::default();
    assert!(!sessions.is_dirty(PROJECT));
    sessions.mark_dirty(PROJECT);
    assert!(sessions.is_dirty(PROJECT));
    assert!(!sessions.is_dirty(OTHER));
    sessions.mark_dirty(PROJECT);
    assert!(sessions.is_dirty(PROJECT));
    sessions.clear_dirty(OTHER);
    assert!(sessions.is_dirty(PROJECT));
    sessions.clear_dirty(PROJECT);
    assert!(!sessions.is_dirty(PROJECT));
}

#[test]
fn status_left_and_remove_leave_every_stored_total_untouched() {
    let mut sessions = Sessions::default();
    sessions.status(section_row("s_a", PROJECT, 0));
    sessions.note_total(PROJECT, 5);
    sessions.status(section_row("s_b", OTHER, 1));
    sessions.note_total(OTHER, 3);
    sessions.status(section_row("s_a", PROJECT, 2));
    sessions.left(&SessionId("s_a".into()), Left::Exited);
    sessions.left(&SessionId("s_unknown".into()), Left::Crashed);
    sessions.remove(&SessionId("s_b".into()));
    sessions.remove(&SessionId("s_unknown".into()));
    assert_eq!(sessions.total_for(PROJECT), Some(5));
    assert_eq!(sessions.total_for(OTHER), Some(3));
    // A rail dismiss drops the card through the same `remove`, with the
    // total held for the next scoped answer.
    sessions.remove(&SessionId("s_a".into()));
    assert_eq!(sessions.total_for(PROJECT), Some(5));
}

#[test]
fn keeper_ids_hold_sixteen_lowercase_hex_digits() {
    // `docs/tui.md`, "Quit": the feed names session ids; anything else
    // never lands in the counted set.
    assert!(SessionId::parse("s_cccccccccccccccc").is_ok());
    assert!(!SessionId::parse("s_ccccccccccccccc").is_ok());
    assert!(!SessionId::parse("s_ccccccccccccccccc").is_ok());
    assert!(!SessionId::parse("s_CCCCCCCCCCCCCCCC").is_ok());
    assert!(!SessionId::parse("c_cccccccccccccccc").is_ok());
    assert!(!SessionId::parse("").is_ok());
}

#[test]
fn archived_only_project_has_a_start_action() {
    let mut sessions = Sessions::default();
    sessions.archived_scoped(
        PROJECT,
        recent_rows(&result(vec![recent_row("s_a", "a", "exited", None)])).0,
    );
    let key = sessions
        .row(&SessionId("s_a".to_owned()))
        .unwrap_or_else(|| panic!("the archived row"))
        .key;
    let sections = sessions.sections(None);
    // `docs/tui.md`, "The session list": the section header has a
    // "+" that starts a session in that project.
    assert_eq!(sections[0].start, Some(key));
}

#[test]
fn archived_scoped_reconciles_an_exited_row_into_the_archived_map() {
    let mut sessions = Sessions::default();
    sessions.recent(
        recent_rows(&result(vec![recent_row("s_a", "a", "exited", None)])).0,
        true,
    );
    let key = sessions
        .row(&SessionId("s_a".to_owned()))
        .unwrap_or_else(|| panic!("the exited row"))
        .key;
    sessions.archived_scoped(
        PROJECT,
        recent_rows(&result(vec![recent_row("s_a", "a", "exited", None)])).0,
    );
    sessions.note_archived_total(PROJECT, 1);
    // `docs/tui.md`, "The session list" (an archived session is on
    // neither the exited rows nor the rail): the exited row leaves the
    // exited list with its key and folds into the archived map, so the
    // held count has a row to show in the fold. Skipping the duplicate
    // keeps it under exited with no row in the fold and fails this.
    assert!(sessions.all().iter().all(|row| row.id.0 != "s_a"));
    let archived = sessions
        .row(&SessionId("s_a".to_owned()))
        .unwrap_or_else(|| panic!("the reconciled archived row"));
    assert_eq!(archived.key, key);
    assert!(sessions.is_archived(&SessionId("s_a".to_owned())));
    assert!(sessions.cards().iter().all(|row| row.id.0 != "s_a"));
    let sections = sessions.sections(Some(PROJECT));
    assert!(sections[0].exited.is_empty());
    assert_eq!(sections[0].archived.len(), 1);
    assert_eq!(sections[0].archived_total, Some(1));
    // A second archived page listing the same id again adds nothing.
    sessions.archived_scoped(
        PROJECT,
        recent_rows(&result(vec![recent_row("s_a", "a", "exited", None)])).0,
    );
    assert_eq!(sessions.archived_loaded(PROJECT), 1);
}

#[test]
fn archived_scoped_keeps_a_live_feed_row_out_of_the_archived_map() {
    let mut sessions = Sessions::default();
    sessions.status(section_row("s_live", PROJECT, 0));
    // A stale archived answer naming the live id archives nothing: the
    // live row stays on the feed and the rail, with no archived row.
    // Moving it would fail the live assertions below.
    sessions.archived_scoped(
        PROJECT,
        recent_rows(&result(vec![recent_row("s_live", "live", "exited", None)])).0,
    );
    assert!(!sessions.is_archived(&SessionId("s_live".to_owned())));
    assert!(
        sessions
            .feed_row(&SessionId("s_live".to_owned()))
            .is_some_and(|row| row.left.is_none())
    );
    assert!(sessions.cards().iter().any(|row| row.id.0 == "s_live"));
}

#[test]
fn archived_scoped_reconciles_a_feed_exited_row_into_the_archived_map() {
    let mut sessions = Sessions::default();
    sessions.status(section_row("s_f", PROJECT, 0));
    sessions.left(&SessionId("s_f".into()), Left::Exited);
    let key = sessions
        .row(&SessionId("s_f".to_owned()))
        .unwrap_or_else(|| panic!("the feed exited row"))
        .key;
    sessions.archived_scoped(
        PROJECT,
        recent_rows(&result(vec![recent_row("s_f", "f", "exited", None)])).0,
    );
    // `docs/tui.md`, "The session list" (an archived session is on
    // neither the exited rows nor the rail): the feed exited row leaves
    // the feed with its key and folds into the archived map.
    assert!(sessions.all().iter().all(|row| row.id.0 != "s_f"));
    let archived = sessions
        .row(&SessionId("s_f".to_owned()))
        .unwrap_or_else(|| panic!("the reconciled archived row"))
        .key;
    assert_eq!(archived, key);
    assert!(sessions.is_archived(&SessionId("s_f".to_owned())));
}

#[test]
fn remove_keeps_other_projects_archived_rows_and_drops_empty_maps() {
    let mut sessions = Sessions::default();
    let (first, _) = recent_rows(&json!({"sessions": [project_row("s_p1", PROJECT)]}));
    let (second, _) = recent_rows(&json!({"sessions": [project_row("s_p2", PROJECT)]}));
    let (other, _) = recent_rows(&json!({"sessions": [project_row("s_o1", OTHER)]}));
    sessions.archived_scoped(PROJECT, first);
    sessions.archived_scoped(PROJECT, second);
    sessions.archived_scoped(OTHER, other);
    sessions.note_archived_total(PROJECT, 2);
    sessions.note_archived_total(OTHER, 1);
    // Removing one of two archived rows keeps the other and the other
    // project: `==` would keep only the removed id and fail the
    // assertions below.
    sessions.remove(&SessionId("s_p1".to_owned()));
    assert!(!sessions.is_archived(&SessionId("s_p1".to_owned())));
    assert!(sessions.is_archived(&SessionId("s_p2".to_owned())));
    assert!(sessions.is_archived(&SessionId("s_o1".to_owned())));
    assert_eq!(sessions.archived_loaded(PROJECT), 1);
    assert_eq!(sessions.archived_loaded(OTHER), 1);
    // Removing the other project's last archived row drops its empty
    // map but keeps this project's row: keeping only empty maps would
    // drop `s_p2` and fail the last assertion.
    sessions.remove(&SessionId("s_o1".to_owned()));
    assert!(!sessions.is_archived(&SessionId("s_o1".to_owned())));
    assert!(sessions.is_archived(&SessionId("s_p2".to_owned())));
    assert_eq!(sessions.archived_loaded(OTHER), 0);
    assert_eq!(sessions.archived_loaded(PROJECT), 1);
}

#[test]
fn status_unarchiving_cleans_only_the_emptied_archived_map() {
    let mut sessions = Sessions::default();
    let (first, _) = recent_rows(&json!({"sessions": [project_row("s_p1", PROJECT)]}));
    let (other, _) = recent_rows(&json!({"sessions": [project_row("s_o1", OTHER)]}));
    sessions.archived_scoped(PROJECT, first);
    sessions.archived_scoped(OTHER, other);
    // A live status for one archived id unarchives it: its project map
    // empties and drops, while the other project's row stays. Keeping
    // only empty maps would drop `s_o1` and fail the last assertion.
    sessions.status(section_row("s_p1", PROJECT, 0));
    assert!(!sessions.is_archived(&SessionId("s_p1".to_owned())));
    assert!(sessions.is_archived(&SessionId("s_o1".to_owned())));
    assert_eq!(sessions.archived_loaded(PROJECT), 0);
    assert_eq!(sessions.archived_loaded(OTHER), 1);
    assert!(
        sessions
            .feed_row(&SessionId("s_p1".to_owned()))
            .is_some_and(|row| row.left.is_none())
    );
}

#[test]
fn project_labels_expand_only_collisions_and_dim_identical_paths() {
    // `docs/tui.md`, "Home": only colliding project labels expand; identical paths dim.
    let labels = super::project_labels(&[
        "/work/a/fiber",
        "/work/b/fiber",
        "/work/a/unique",
        "/work/shared/fiber",
        "/work/shared/fiber",
    ]);
    assert_eq!(labels[0].text, "fiber · a");
    assert_eq!(labels[1].text, "fiber · b");
    assert_eq!(labels[2].text, "unique");
    assert_eq!(labels[3].text, "/work/shared/fiber");
    assert_eq!(labels[4].text, "/work/shared/fiber");
    assert!(labels[3].dim);
    assert!(labels[4].dim);
    assert!(!labels[0].dim);
    assert!(!labels[2].dim);

    let root_collision = super::project_labels(&["/fiber", "/work/fiber"]);
    assert_eq!(root_collision[0].text, "/fiber");
    assert_eq!(root_collision[1].text, "fiber · work");
    assert!(!root_collision[0].dim);
    assert!(!root_collision[1].dim);
}

/// A row of `project` in `workspace`, its status carrying `path` when given.
fn named_row(id: &str, project: &str, workspace: &str, path: Option<&str>) -> Row {
    let mut state = json!({"state": "idle", "project": project, "workspace": workspace});
    if let Some(path) = path {
        state["project_path"] = json!(path);
    }
    from_status(&envelope(id, state))
}

/// The header label of each section holding `rows`, in section order.
fn headers(rows: Vec<Row>) -> Vec<String> {
    let mut sessions = Sessions::default();
    for row in rows {
        sessions.status(row);
    }
    let sections = sessions.sections(None);
    let paths: Vec<&str> = sections.iter().map(|section| section.path).collect();
    super::project_labels(&paths)
        .into_iter()
        .map(|label| label.text)
        .collect()
}

#[test]
fn a_project_is_named_by_its_identity_path() {
    // `docs/state.md`, "Projects": only a final `.git` component is dropped.
    for (workspace, path, name) in [
        (
            "/h/projects/p/worktrees/s_000000000000000a",
            "/work/app/.git",
            "app",
        ),
        ("/work/app-wt", "/work/app/.git", "app"),
        ("/work/app/src", "/work/app/.git", "app"),
        ("/work/of-bare", "/work/app.git", "app.git"),
        ("/work/app/main", "/work/app/.bare", ".bare"),
        ("/work/plain", "/work/plain", "plain"),
    ] {
        let row = named_row("s_a", "p", workspace, Some(path));
        assert_eq!(headers(vec![row]), [name], "{path}");
    }
}

#[test]
fn a_section_takes_its_name_from_the_identity_path_not_the_project_key() {
    let mut sessions = Sessions::default();
    sessions.status(named_row(
        "s_a",
        "p",
        "/work/app-wt",
        Some("/work/app/.git"),
    ));
    let names: Vec<String> = sessions
        .sections(None)
        .into_iter()
        .map(|section| section.name)
        .collect();
    assert_eq!(names, ["app"]);
}

#[test]
fn two_repositories_with_one_name_gain_parent_directories() {
    let rows = vec![
        named_row("s_a", "p", "/w/one", Some("/work/a/app/.git")),
        named_row("s_b", "q", "/w/two", Some("/work/b/app/.git")),
    ];
    assert_eq!(headers(rows), ["app · a", "app · b"]);
}

#[test]
fn one_row_with_the_identity_path_names_its_whole_section() {
    let old = named_row(
        "s_a",
        "p",
        "/h/projects/p/worktrees/s_000000000000000a",
        None,
    );
    let new = named_row("s_b", "p", "/work/app/src", Some("/work/app/.git"));
    for rows in [vec![old.clone(), new.clone()], vec![new, old]] {
        assert_eq!(headers(rows), ["app"]);
    }
}

#[test]
fn without_the_identity_path_a_workspace_outside_fibers_worktrees_is_preferred() {
    let made = named_row(
        "s_a",
        "p",
        "/h/projects/p/worktrees/s_000000000000000a",
        None,
    );
    let plain = named_row("s_b", "p", "/work/app", None);
    for rows in [vec![made.clone(), plain.clone()], vec![plain, made.clone()]] {
        assert_eq!(headers(rows), ["app"]);
    }
    // Only worktree sessions: the directory's name stays.
    assert_eq!(headers(vec![made]), ["s_000000000000000a"]);
}

#[test]
fn a_persons_worktree_under_a_fiber_like_path_is_not_taken_for_fibers() {
    let made = named_row(
        "s_000000000000000a",
        "p",
        "/h/projects/p/worktrees/s_000000000000000a",
        None,
    );
    // Named like nothing Fiber makes, then like another session's worktree.
    for directory in ["mine", "s_00000000000000ff"] {
        let theirs = named_row(
            "s_000000000000000b",
            "p",
            &format!("/h/projects/p/worktrees/{directory}"),
            None,
        );
        for rows in [
            vec![made.clone(), theirs.clone()],
            vec![theirs, made.clone()],
        ] {
            assert_eq!(headers(rows), [directory]);
        }
    }
}
