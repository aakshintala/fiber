//! Quota queries are attachment-local and driven by input, never a timer.
use std::time::Duration;

use contract::HubEventKind;
use contract::clock::Clock;
use fakes::clock::FakeClock;
use serde_json::{Value, json};

use crate::app::items::testkit::{SESSION, commands, home, live, session_line};
use crate::app::testkit::sent;
use crate::app::{App, Link};
use crate::link::Line;

fn attached() -> App {
    let mut app = home();
    app.on_line(crate::app::items::testkit::hello());
    app.outbox.link = Link::Up;
    app.attach(contract::SessionId(SESSION.to_owned()));
    app
}

fn queries(lines: Vec<String>) -> Vec<Value> {
    commands(lines)
        .into_iter()
        .filter(|v| v["command"] == "quota")
        .collect()
}

fn first(app: &mut App) -> String {
    let rows = queries(app.on_line(session_line("clients", json!({"clients": []}))));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["session_id"], SESSION);
    rows[0]["id"].as_str().unwrap().to_owned()
}

fn answer(app: &mut App, id: &str) {
    assert!(
        queries(app.on_line(session_line(
            "command_accepted",
            json!({
                "command_id": id, "result": {"quota": [], "notice_at": 80.0}
            })
        )))
        .is_empty()
    );
}

#[test]
fn attach_and_focus_send_once_and_never_enter_pending() {
    let mut app = attached();
    let id = first(&mut app);
    assert!(!app.outbox.pending.contains_key(&id));
    assert!(app.quota_keypress().is_none());
    assert!(app.quota_focus().is_none());
    answer(&mut app, &id);
    assert!(app.quota_focus().is_some());
    assert!(app.quota_focus().is_none());
}

#[test]
fn keypress_uses_the_answer_age_at_the_five_minute_boundary() {
    for (millis, sends) in [(299_999, false), (300_000, true), (300_001, true)] {
        let mut app = attached();
        let clock = FakeClock::new();
        let now = clock.now();
        app.set_now(now, 0);
        let id = first(&mut app);
        answer(&mut app, &id);
        app.set_now(now + Duration::from_millis(millis), millis);
        assert_eq!(app.quota_keypress().is_some(), sends, "{millis}");
    }
}

#[test]
fn the_matching_answer_stores_rows_and_threshold_and_reattach_clears_them() {
    let mut app = attached();
    let id = first(&mut app);
    let quota = json!([{"provider": "codex", "credential": "work", "credit": {"remaining": 4.2}}]);
    app.on_line(session_line(
        "command_accepted",
        json!({"command_id": id,
        "result": {"quota": quota, "notice_at": 70.0}}),
    ));
    assert_eq!(
        serde_json::to_value(&app.panel_state.quota.rows).unwrap(),
        quota
    );
    assert_eq!(app.panel_state.quota.notice_at, 70.0);
    app.attach(contract::SessionId(SESSION.to_owned()));
    assert!(app.panel_state.quota.rows.is_empty());
}

#[test]
fn focus_sends_even_with_a_fresh_answer() {
    let mut app = attached();
    let clock = FakeClock::new();
    app.set_now(clock.now(), 0);
    let id = first(&mut app);
    answer(&mut app, &id);
    assert!(app.quota_keypress().is_none());
    assert!(app.quota_focus().is_some());
}

#[test]
fn an_answer_without_a_clock_never_makes_keypress_due() {
    let mut app = attached();
    let id = first(&mut app);
    answer(&mut app, &id);
    app.set_now(FakeClock::new().now() + Duration::from_secs(600), 600_000);
    assert!(app.quota_keypress().is_none());
    assert!(app.quota_focus().is_some());
}

#[test]
fn only_the_matching_answer_on_this_session_clears_the_flight() {
    let mut app = attached();
    let id = first(&mut app);
    answer(&mut app, "c_other");
    assert!(app.quota_focus().is_none());
    let mut other = session_line(
        "command_accepted",
        json!({
            "command_id": id, "result": {"quota": [], "notice_at": 80.0}
        }),
    );
    if let Line::Session(ref mut envelope) = other {
        envelope.session_id = contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned());
    }
    app.on_line(other);
    assert!(app.quota_focus().is_none());
    answer(&mut app, &id);
    assert!(app.quota_focus().is_some());
}

#[test]
fn an_unrelated_rejection_does_not_refuse_the_quota_query() {
    let mut app = attached();
    let id = first(&mut app);
    app.on_line(session_line(
        "command_rejected",
        json!({"command_id": "c_other", "code": "unknown_command", "message": "other"}),
    ));
    assert!(app.quota_focus().is_none());
    answer(&mut app, &id);
    assert!(app.quota_focus().is_some());
}

#[test]
fn a_turn_end_shares_the_branch_edge_and_is_not_held_during_a_flight() {
    let mut app = attached();
    let lines = commands(app.on_line(live(SESSION, json!({"state": "idle"}))));
    // The introducing status queues its project's scoped ask beside the
    // turn's own lines (`docs/tui.md`, "The session list"): assert only presence, not the
    // outgoing order or count.
    assert!(lines.iter().any(|v| v["command"] == "shell"));
    assert!(lines.iter().any(|v| v["command"] == "quota"));
    assert!(
        lines
            .iter()
            .any(|v| v["command"] == "recent" && v["args"]["project"] == "-w")
    );
    let branch = lines.iter().find(|v| v["command"] == "shell").unwrap()["id"]
        .as_str()
        .unwrap();
    let quota = lines.iter().find(|v| v["command"] == "quota").unwrap()["id"]
        .as_str()
        .unwrap();
    app.on_line(session_line("command_accepted", json!({"command_id": branch,
        "result": {"output": "main\n", "process": {"exit_code": 0, "signal": null, "timed_out": false}}})));
    answer(&mut app, quota);
    assert!(
        app.on_line(live(SESSION, json!({"state": "idle"})))
            .is_empty()
    );
    assert!(
        app.on_line(live(SESSION, json!({"state": "streaming"})))
            .is_empty()
    );
    let ended = commands(app.on_line(live(SESSION, json!({"state": "idle"}))));
    assert_eq!(
        ended
            .iter()
            .map(|v| v["command"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["shell", "quota"]
    );
    assert!(
        app.on_line(live(SESSION, json!({"state": "idle"})))
            .is_empty()
    );
    app.on_line(live(SESSION, json!({"state": "streaming"})));
    assert!(queries(app.on_line(live(SESSION, json!({"state": "idle"})))).is_empty());
    answer(&mut app, ended[1]["id"].as_str().unwrap());
    assert!(
        app.on_line(live(SESSION, json!({"state": "idle"})))
            .is_empty()
    );
}

#[test]
fn matching_rejections_mark_query_refused_until_reattach() {
    for hub in [false, true] {
        let mut app = attached();
        let id = first(&mut app);
        let payload =
            json!({"command_id": id, "code": "unknown_command", "message": "old session"});
        let line = if hub {
            Line::Hub(contract::HubLine {
                kind: HubEventKind::CommandRejected,
                ts: 0,
                schema_version: contract::SCHEMA_VERSION,
                payload: payload.as_object().unwrap().clone(),
            })
        } else {
            session_line("command_rejected", payload)
        };
        assert!(queries(app.on_line(line)).is_empty());
        assert!(matches!(app.panel_state.quota.ask, super::Ask::Refused));
        assert!(app.quota_focus().is_none());
        app.on_line(live(SESSION, json!({"state": "streaming"})));
        assert!(queries(app.on_line(live(SESSION, json!({"state": "idle"})))).is_empty());
        app.attach(contract::SessionId(SESSION.to_owned()));
        first(&mut app);
    }
}

#[test]
fn a_left_row_sends_nothing_and_reattach_discards_a_lost_answer() {
    let mut app = home();
    crate::app::items::testkit::opened(&mut app);
    let super::Ask::Asked(old) = &app.panel_state.quota.ask else {
        panic!("attach must send a quota query");
    };
    let old = old.0.clone();
    answer(&mut app, &old);
    let payload = json!({"session_id": SESSION, "how": "exited"});
    app.on_line(Line::Hub(contract::HubLine {
        kind: HubEventKind::SessionLeft,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: payload.as_object().unwrap().clone(),
    }));
    assert!(app.quota_focus().is_none());
    app.on_line(live(SESSION, json!({"state": "idle", "since": 1})));
    let lost = app.quota_focus().unwrap();
    app.attach(contract::SessionId(SESSION.to_owned()));
    let new = first(&mut app);
    assert_ne!(serde_json::from_str::<Value>(&lost).unwrap()["id"], new);
    answer(&mut app, &old);
    assert!(app.quota_focus().is_none());
    answer(&mut app, &new);
    assert!(app.quota_focus().is_some());
}

#[test]
fn no_queries_without_a_card_session_or_live_link() {
    let mut app = home();
    app.outbox.link = Link::Up;
    assert!(app.quota_focus().is_none());
    let mut app = attached();
    app.home.launch.panel_cards = vec!["session".to_owned()];
    assert!(queries(app.on_line(session_line("clients", json!({"clients": []})))).is_empty());
    assert!(app.quota_focus().is_none());
    let mut app = attached();
    app.outbox.link = Link::Down;
    assert!(app.quota_focus().is_none());
    app.outbox.link = Link::Up;
    first(&mut app);
}

#[test]
fn opening_the_view_sends_fetch_true_and_queues_a_followup_after_reopen() {
    let mut app = attached();
    let lines = sent(app.quota_view());
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "quota");
    assert_eq!(lines[0]["session_id"], SESSION);
    assert_eq!(lines[0]["args"], json!({"fetch": true}));
    assert!(
        !app.outbox
            .pending
            .contains_key(lines[0]["id"].as_str().unwrap())
    );
    assert!(app.session_view_open());
    assert!(app.panel_state.quota.fetching());
    // A second opening queues one fresh fetch after the active request answers.
    assert!(sent(app.quota_view()).is_empty());
    assert!(app.panel_state.quota.fetching());
}

#[test]
fn reopening_during_a_view_fetch_queues_one_fresh_fetch_after_its_answer() {
    let mut app = attached();
    let first = sent(app.quota_view());
    let old_id = first[0]["id"].as_str().unwrap();
    assert!(sent(app.quota_view()).is_empty());
    let super::Ask::FetchingQueued(queued_id) = &app.panel_state.quota.ask else {
        panic!("reopening must queue a fetch behind the active request");
    };
    assert_eq!(queued_id.0, old_id);
    assert!(app.panel_state.quota.fetching());
    answer(&mut app, "c_other");
    assert!(matches!(
        &app.panel_state.quota.ask,
        super::Ask::FetchingQueued(queued_id) if queued_id.0 == old_id
    ));

    let fresh = queries(app.on_line(session_line(
        "command_accepted",
        json!({"command_id": old_id, "result": {"quota": [], "notice_at": 80.0}}),
    )));
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0]["command"], "quota");
    assert_eq!(fresh[0]["args"], json!({"fetch": true}));
    assert_ne!(fresh[0]["id"], old_id);
    assert!(matches!(
        &app.panel_state.quota.ask,
        super::Ask::Fetching(fetch_id) if fetch_id.0 == fresh[0]["id"]
    ));
}

#[test]
fn reopening_during_a_rejected_view_fetch_retries_once() {
    let mut app = attached();
    let first = sent(app.quota_view());
    let old_id = first[0]["id"].as_str().unwrap();
    assert!(sent(app.quota_view()).is_empty());

    let retry = queries(app.on_line(session_line(
        "command_rejected",
        json!({"command_id": old_id, "code": "denied", "message": "No."}),
    )));
    assert_eq!(retry.len(), 1);
    assert_eq!(retry[0]["command"], "quota");
    assert_eq!(retry[0]["args"], json!({"fetch": true}));
    assert_ne!(retry[0]["id"], old_id);
    assert!(app.panel_state.quota.fetching());
}

#[test]
fn opening_the_view_replaces_a_panel_query_in_flight_with_a_fetch() {
    let mut app = attached();
    let panel = first(&mut app);
    assert!(app.panel_state.quota.fetching());
    // The panel's fetch-less query is still outstanding: opening the view
    // replaces it with a fetch instead of showing `fetching` with none.
    let lines = sent(app.quota_view());
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "quota");
    assert_eq!(lines[0]["session_id"], SESSION);
    assert_eq!(lines[0]["args"], json!({"fetch": true}));
    assert_ne!(lines[0]["id"], panel);
    assert!(app.session_view_open());
    // The abandoned panel answer folds nothing: the flight stays up for
    // the fetch's answer.
    answer(&mut app, &panel);
    assert!(app.panel_state.quota.fetching());
    // A second opening queues one fresh fetch after the active request answers.
    assert!(sent(app.quota_view()).is_empty());
}

#[test]
fn opening_the_view_without_a_live_link_sends_nothing() {
    let mut app = attached();
    app.outbox.link = Link::Down;
    assert!(sent(app.quota_view()).is_empty());
    assert!(app.session_view_open());
    assert!(!app.panel_state.quota.fetching());
}

#[test]
fn opening_the_view_retries_after_a_refusal() {
    let mut app = attached();
    let lines = sent(app.quota_view());
    let id = lines[0]["id"].as_str().unwrap().to_owned();
    assert!(
        queries(app.on_line(session_line(
            "command_rejected",
            json!({"command_id": id, "code": "denied", "message": "No."})
        )))
        .is_empty()
    );
    assert!(!app.panel_state.quota.fetching());
    let retry = sent(app.quota_view());
    assert_eq!(retry.len(), 1);
    assert_eq!(retry[0]["command"], "quota");
    assert_eq!(retry[0]["args"], json!({"fetch": true}));
    assert_ne!(retry[0]["id"], lines[0]["id"]);
}

#[test]
fn a_rejected_query_leaves_the_cached_rows_drawn() {
    let mut app = attached();
    let panel = first(&mut app);
    let quota = json!([{"provider": "codex", "credential": "work", "credit": {"remaining": 4.2}}]);
    app.on_line(session_line(
        "command_accepted",
        json!({"command_id": panel, "result": {"quota": quota, "notice_at": 70.0}}),
    ));
    // A rejected panel query keeps the last answer's rows drawn.
    let line = app.quota_focus().unwrap();
    let id = serde_json::from_str::<Value>(&line).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        queries(app.on_line(session_line(
            "command_rejected",
            json!({"command_id": id, "code": "denied", "message": "No."})
        )))
        .is_empty()
    );
    assert_eq!(
        serde_json::to_value(&app.panel_state.quota.rows).unwrap(),
        quota
    );
    // A rejected view fetch keeps them too.
    let lines = sent(app.quota_view());
    let id = lines[0]["id"].as_str().unwrap().to_owned();
    assert!(
        queries(app.on_line(session_line(
            "command_rejected",
            json!({"command_id": id, "code": "denied", "message": "No."})
        )))
        .is_empty()
    );
    assert_eq!(
        serde_json::to_value(&app.panel_state.quota.rows).unwrap(),
        quota
    );
}

#[test]
fn a_foreign_quota_answer_updates_rows_without_clearing_the_flight() {
    let mut app = attached();
    let id = first(&mut app);
    // Another surface's quota answer folds into the card, while the
    // panel's own flight stays up for its own answer.
    let quota = json!([{"provider": "codex", "credential": "work", "credit": {"remaining": 4.2}}]);
    assert!(
        queries(app.on_line(session_line(
            "command_accepted",
            json!({"command_id": "c_other", "result": {"quota": quota, "notice_at": 70.0}})
        )))
        .is_empty()
    );
    assert_eq!(
        serde_json::to_value(&app.panel_state.quota.rows).unwrap(),
        quota
    );
    assert_eq!(app.panel_state.quota.notice_at, 70.0);
    assert!(app.panel_state.quota.fetching());
    assert!(app.quota_focus().is_none());
    answer(&mut app, &id);
    assert!(app.quota_focus().is_some());
}

// Part of #3696: the quota answers route by tag.

#[test]
fn quota_query_registers_its_tag_and_the_answer_settles_it() {
    use crate::app::Waiting;
    let mut app = attached();
    let id = first(&mut app);
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::Quota));
    answer(&mut app, &id);
    assert_eq!(app.outbox.waiting(&id), None);
    assert!(!app.panel_state.quota.fetching());
}

#[test]
fn quota_refusal_on_either_link_settles_its_tag() {
    use crate::app::Waiting;
    for hub in [false, true] {
        let mut app = attached();
        let id = first(&mut app);
        assert_eq!(app.outbox.waiting(&id), Some(Waiting::Quota));
        let payload =
            json!({"command_id": id, "code": "unknown_command", "message": "old session"});
        let line = if hub {
            Line::Hub(contract::HubLine {
                kind: HubEventKind::CommandRejected,
                ts: 0,
                schema_version: contract::SCHEMA_VERSION,
                payload: payload.as_object().unwrap().clone(),
            })
        } else {
            session_line("command_rejected", payload)
        };
        assert!(queries(app.on_line(line)).is_empty());
        assert_eq!(app.outbox.waiting(&id), None, "hub={hub}");
        assert!(
            matches!(app.panel_state.quota.ask, super::Ask::Refused),
            "hub={hub}"
        );
    }
}

#[test]
fn a_second_quota_answer_for_one_id_falls_through_to_the_generic_path() {
    let mut app = attached();
    let id = first(&mut app);
    answer(&mut app, &id);
    assert!(!app.panel_state.quota.fetching());
    // The tag is gone, so the duplicate takes the untagged path: the
    // card still folds every quota answer, and no flight reopens.
    let quota = json!([{"provider": "codex", "credential": "work", "credit": {"remaining": 4.2}}]);
    app.on_line(session_line(
        "command_accepted",
        json!({"command_id": id, "result": {"quota": quota, "notice_at": 70.0}}),
    ));
    assert_eq!(
        serde_json::to_value(&app.panel_state.quota.rows).unwrap(),
        quota
    );
    assert!(!app.panel_state.quota.fetching());
}

#[test]
fn attach_forgets_the_quota_tag_and_the_next_line_reasks() {
    use crate::app::Waiting;
    let mut app = attached();
    let id = first(&mut app);
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::Quota));
    app.attach(contract::SessionId(SESSION.to_owned()));
    assert_eq!(app.outbox.waiting(&id), None);
    // The old flight is `Due`: the next line re-asks under a new tag.
    let next = first(&mut app);
    assert_ne!(next, id);
    assert_eq!(app.outbox.waiting(&next), Some(Waiting::Quota));
}

#[test]
fn quota_view_fetch_registers_its_tag_and_the_answer_settles_it() {
    use crate::app::Waiting;
    let mut app = attached();
    let lines = sent(app.quota_view());
    assert_eq!(lines.len(), 1);
    let id = lines[0]["id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::Quota));
    answer(&mut app, &id);
    assert_eq!(app.outbox.waiting(&id), None);
    assert!(!app.panel_state.quota.fetching());
}

#[test]
fn closing_on_a_turn_end_quota_query_is_no_answer() {
    use crate::app::Waiting;
    let mut app = attached();
    let id = first(&mut app);
    let line = session_line(
        "command_rejected",
        json!({"command_id": id, "code": "closing", "message": "The session is closing."}),
    );
    assert!(
        queries(app.on_line(line)).is_empty(),
        "a closing query is not retried"
    );
    assert_eq!(app.outbox.waiting(&id), None, "its tag settles");
    assert!(
        matches!(app.panel_state.quota.ask, super::Ask::Idle),
        "no answer leaves the query idle, not refused"
    );
    assert_eq!(app.notice(), None);
    // The next turn end asks again, as after any answer.
    app.on_line(live(SESSION, json!({"state": "streaming"})));
    assert_eq!(
        queries(app.on_line(live(SESSION, json!({"state": "idle"})))).len(),
        1
    );
}
