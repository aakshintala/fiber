//! Tests for the hub's build against this terminal's: the comparison, the
//! notice, and the reason an unreadable row gives.

use contract::ErrorCode;
use contract::{HubEventKind, events::EventKind};
use serde_json::{Value, json};

use super::super::notices::NoticeLine;
use super::super::{App, Link};
use super::{build_text, differs};
use crate::home::LaunchLocation;
use crate::link::Line;
use std::path::PathBuf;

const SHA: &str = "2121f38d1e4f0a9b6c3d2e1f0a9b8c7d6e5f4a3b";
const OTHER: &str = "d13fc453846698c07c1dfd3f313d480f097a624e";

#[test]
fn the_build_text_is_fiber_versions_form() {
    assert_eq!(build_text("0.0.0", Some(SHA)), "0.0.0 (2121f38)");
    assert_eq!(build_text("0.0.0", Some("abc")), "0.0.0 (abc)");
    assert_eq!(build_text("0.0.0", Some("1234567")), "0.0.0 (1234567)");
    assert_eq!(build_text("0.0.0", Some("")), "0.0.0");
    assert_eq!(build_text("0.0.0", None), "0.0.0");
}

#[test]
fn differing_versions_differ() {
    assert!(differs(("0.0.0", None), ("9.9.9", None)));
    assert!(differs(("0.0.0", Some(SHA)), ("9.9.9", Some(SHA))));
}

#[test]
fn equal_versions_differ_only_when_both_commits_are_present_and_unequal() {
    assert!(differs(("0.0.0", Some(SHA)), ("0.0.0", Some(OTHER))));
    assert!(!differs(("0.0.0", Some(SHA)), ("0.0.0", Some(SHA))));
    assert!(!differs(("0.0.0", Some(SHA)), ("0.0.0", None)));
    assert!(!differs(("0.0.0", None), ("0.0.0", Some(SHA))));
    assert!(!differs(("0.0.0", None), ("0.0.0", None)));
}

#[test]
fn an_empty_commit_counts_as_none() {
    assert!(!differs(("0.0.0", Some("")), ("0.0.0", Some(SHA))));
    assert!(!differs(("0.0.0", Some(SHA)), ("0.0.0", Some(""))));
    assert!(!differs(("0.0.0", Some("")), ("0.0.0", Some(""))));
}

fn app_for(location: LaunchLocation, commit: Option<&str>) -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.location = location;
        test_value.version = "0.0.0".to_owned();
        test_value.commit = commit.map(str::to_owned);
        test_value.rail_share = 15.0;
        test_value.panel_share = 21.0;
        test_value
    });
    app.set_size(200, 40);
    app
}

fn local() -> LaunchLocation {
    LaunchLocation::Local {
        workspace: PathBuf::from("/w"),
        project: "-w".to_owned(),
        git: false,
    }
}

/// A terminal built from `0.0.0` at `OTHER`.
fn app() -> App {
    app_for(local(), Some(OTHER))
}

fn hello(schema: u32, payload: Value) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: schema,
        payload: payload.as_object().cloned().unwrap_or_default(),
    })
}

fn readable(payload: Value) -> Line {
    hello(contract::SCHEMA_VERSION, payload)
}

/// The `hub_version` notices on screen.
fn notices(app: &App) -> Vec<String> {
    app.notices()
        .into_iter()
        .filter_map(|line| {
            let NoticeLine::Notice { code, text, .. } = line else {
                return None;
            };
            (code == ErrorCode::HubVersion).then_some(text)
        })
        .collect()
}

/// The expected notice text. Each `assert_eq!` against it pins one notice,
/// which `docs/tui.md`, "Notices" promises: one `hub_version` notice on
/// each connection.
const NOTICE: &str = "The hub runs Fiber 9.9.9 (2121f38) (this terminal: 0.0.0 (d13fc45)). `fiber stop` restarts it on the next launch.";

#[test]
fn another_version_pushes_one_notice_and_the_link_goes_up() {
    let mut app = app();
    app.on_line(readable(
        json!({"fiber_version": "9.9.9", "fiber_commit": SHA}),
    ));
    assert_eq!(notices(&app), [NOTICE]);
    assert_eq!(app.outbox.link, Link::Up);
}

#[test]
fn the_same_version_and_another_commit_pushes_the_notice() {
    let mut app = app();
    app.on_line(readable(
        json!({"fiber_version": "0.0.0", "fiber_commit": SHA}),
    ));
    assert_eq!(
        notices(&app),
        [
            "The hub runs Fiber 0.0.0 (2121f38) (this terminal: 0.0.0 (d13fc45)). `fiber stop` restarts it on the next launch."
        ]
    );
}

#[test]
fn the_same_build_pushes_nothing() {
    let mut app = app();
    app.on_line(readable(
        json!({"fiber_version": "0.0.0", "fiber_commit": OTHER}),
    ));
    assert!(notices(&app).is_empty());
}

#[test]
fn a_hello_with_no_or_an_empty_or_a_non_string_version_pushes_nothing() {
    for payload in [
        json!({}),
        json!({"fiber_version": ""}),
        json!({"fiber_version": 9}),
    ] {
        let mut app = app();
        // The handler ran first: a differing build is noticed.
        app.on_line(readable(
            json!({"fiber_version": "9.9.9", "fiber_commit": SHA}),
        ));
        assert_eq!(notices(&app), [NOTICE]);
        app.on_line(readable(payload.clone()));
        assert_eq!(app.outbox.link, Link::Up, "{payload}");
        assert_eq!(notices(&app), [NOTICE], "{payload}");
        assert_eq!(
            app.unreadable_reason(),
            "Cannot attach: its status did not parse"
        );
    }
}

#[test]
fn a_non_string_or_empty_commit_reads_as_absent() {
    for commit in [json!(5), json!("")] {
        let mut app = app();
        // The handler ran first: a differing build is noticed.
        app.on_line(readable(
            json!({"fiber_version": "9.9.9", "fiber_commit": SHA}),
        ));
        assert_eq!(notices(&app), [NOTICE]);
        // The same version with no hub commit compares the version only.
        app.on_line(readable(
            json!({"fiber_version": "0.0.0", "fiber_commit": commit}),
        ));
        assert_eq!(app.outbox.link, Link::Up, "{commit}");
        assert_eq!(notices(&app), [NOTICE], "{commit}");
        assert_eq!(
            app.unreadable_reason(),
            "Cannot attach: its status did not parse",
            "{commit}"
        );
    }
}

#[test]
fn a_hub_of_the_launchs_own_version_pushes_nothing() {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.version = "9.9.9".to_owned();
        test_value
    });
    app.on_line(readable(json!({"fiber_version": "9.9.9"})));
    assert_eq!(app.outbox.link, Link::Up);
    assert!(notices(&app).is_empty());
}

#[test]
fn a_refused_schema_shows_both_notices_and_stays_refused() {
    let mut app = app();
    app.on_line(hello(
        contract::SCHEMA_VERSION + 1,
        json!({"fiber_version": "9.9.9", "fiber_commit": SHA}),
    ));
    assert_eq!(notices(&app), [NOTICE]);
    assert_eq!(app.outbox.link, Link::Refused);
    assert!(
        app.notices().iter().any(|line| matches!(
            line,
            NoticeLine::Notice { code, .. } if *code == ErrorCode::ConnectionFailed
        )),
        "the schema notice shows too"
    );
}

#[test]
fn each_connection_pushes_once() {
    // One `hub_version` notice on each connection (`docs/tui.md`, "Notices").
    let mut app = app();
    let hello = || readable(json!({"fiber_version": "9.9.9", "fiber_commit": SHA}));
    app.on_line(hello());
    assert_eq!(notices(&app).len(), 1);
    app.disconnected();
    app.on_line(hello());
    assert_eq!(
        notices(&app).len(),
        1,
        "a notice still standing is not stacked twice"
    );
    let ids: Vec<usize> = app
        .notices()
        .into_iter()
        .filter_map(|line| match line {
            NoticeLine::Notice { id, .. } => Some(id),
            NoticeLine::More(_) => None,
        })
        .collect();
    for id in ids {
        app.dismiss_notice(id);
    }
    app.disconnected();
    app.on_line(hello());
    assert_eq!(notices(&app), [NOTICE]);
}

#[test]
fn a_listed_hub_shows_the_same_text() {
    // Plan ruling 4 on #2964: the same text shows for a remote (listed)
    // hub; the rulings give no remote form, so none is invented
    // (`docs/tui.md`, "Notices").
    let mut app = app_for(
        LaunchLocation::Remote {
            hub: "work".to_owned(),
        },
        Some(OTHER),
    );
    app.on_line(readable(
        json!({"fiber_version": "9.9.9", "fiber_commit": SHA}),
    ));
    assert_eq!(notices(&app), [NOTICE]);
}

#[test]
fn a_hub_build_with_control_characters_is_stripped_in_the_notice() {
    let mut app = app_for(local(), None);
    app.on_line(readable(json!({
        "fiber_version": "9.\u{1b}[31m9\n.9",
        "fiber_commit": "ab\u{1b}cd\nef",
    })));
    let text = notices(&app).remove(0);
    assert_eq!(
        text,
        "The hub runs Fiber 9.[31m9.9 (abcdef) (this terminal: 0.0.0). `fiber stop` restarts it on the next launch."
    );
    assert!(!text.chars().any(char::is_control));
}

#[test]
fn a_later_same_build_hello_drops_the_difference() {
    let mut app = app();
    app.on_line(readable(json!({"fiber_version": "9.9.9"})));
    assert_eq!(
        app.unreadable_reason(),
        "Cannot attach: this session runs Fiber 9.9.9"
    );
    app.disconnected();
    app.on_line(readable(json!({"fiber_version": "0.0.0"})));
    assert_eq!(
        app.unreadable_reason(),
        "Cannot attach: its status did not parse"
    );
}

#[test]
fn the_reason_names_the_hubs_build_after_a_differing_hello() {
    let mut app = app();
    assert_eq!(
        app.unreadable_reason(),
        "Cannot attach: its status did not parse"
    );
    app.on_line(readable(
        json!({"fiber_version": "9.9.9", "fiber_commit": SHA}),
    ));
    assert_eq!(
        app.unreadable_reason(),
        "Cannot attach: this session runs Fiber 9.9.9 (2121f38)"
    );
}

fn status(id: &str, payload: Value) -> Line {
    Line::Session({
        let mut test_value = crate::app::testkit::envelope("", "", serde_json::json!({}));
        test_value.kind = EventKind::SessionStatus;
        test_value.session_id = contract::SessionId(id.to_owned());
        test_value.ts = 0;
        test_value.schema_version = contract::SCHEMA_VERSION;
        test_value.turn_id = None;
        test_value.action_id = None;
        test_value.seq = None;
        test_value.payload = payload.as_object().cloned().unwrap_or_default();
        test_value
    })
}

fn readable_status() -> Value {
    json!({
        "name": "fix the parser", "workspace": "/w", "project": "-w",
        "state": "idle", "started": 0, "calls": 0, "since": 0,
        "spend": {"tokens": {"input": 1, "cache_read": 0,
            "cache_write": {}, "output": 2},
            "cost": 0.0, "subscription_cost": 0.0},
        "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
    })
}

/// Each live row's id and second-line text on home's screen.
fn waits(app: &App) -> Vec<(String, Option<String>)> {
    app.home_screen()
        .unwrap_or_else(|| panic!("home on screen"))
        .list
        .into_iter()
        .filter_map(|line| {
            let crate::home::ListLine::Live { id, wait, .. } = line else {
                return None;
            };
            Some((id, wait))
        })
        .collect()
}

/// The waits in id order: the doc pins each row's reason but leaves the
/// relative order of rows with no documented tie-break open, so the test
/// asserts the rows as a set (`docs/testing.md`, "What a test asserts").
fn waits_by_id(app: &App) -> Vec<(String, Option<String>)> {
    let mut waits = waits(app);
    waits.sort();
    waits
}

const GOOD: &str = "s_aaaaaaaaaaaaaaaa";
const BAD: &str = "s_bbbbbbbbbbbbbbbb";

#[test]
fn an_unreadable_row_carries_the_reason_and_a_readable_row_none() {
    // The reason follows `docs/tui.md`, "The session list".
    let mut app = app();
    app.on_line(readable(
        json!({"fiber_version": "9.9.9", "fiber_commit": SHA}),
    ));
    app.on_line(status(GOOD, readable_status()));
    app.on_line(status(BAD, json!({})));
    assert_eq!(
        waits_by_id(&app),
        [
            (GOOD.to_owned(), None),
            (
                BAD.to_owned(),
                Some("Cannot attach: this session runs Fiber 9.9.9 (2121f38)".to_owned())
            ),
        ]
    );
}

#[test]
fn an_unreadable_row_says_it_did_not_parse_after_a_same_build_hello() {
    let mut app = app();
    app.on_line(readable(
        json!({"fiber_version": "0.0.0", "fiber_commit": OTHER}),
    ));
    app.on_line(status(BAD, json!({})));
    assert_eq!(
        waits(&app),
        [(
            BAD.to_owned(),
            Some("Cannot attach: its status did not parse".to_owned())
        )]
    );
}

#[test]
fn opening_an_unreadable_row_names_the_hubs_build() {
    // Opening the row shows the reason as a `session_held` notice
    // (`docs/tui.md`, "The session list").
    let mut app = app();
    app.on_line(readable(
        json!({"fiber_version": "9.9.9", "fiber_commit": SHA}),
    ));
    app.on_line(status(BAD, json!({})));
    let key = app
        .home_screen()
        .and_then(|screen| {
            screen.list.into_iter().find_map(|line| {
                let crate::home::ListLine::Live { key, .. } = line else {
                    return None;
                };
                Some(key)
            })
        })
        .unwrap_or_else(|| panic!("a live row"));
    app.home_click(crate::home::Spot::Entry(key));
    assert_eq!(
        app.notice(),
        Some("Cannot attach: this session runs Fiber 9.9.9 (2121f38).")
    );
}
