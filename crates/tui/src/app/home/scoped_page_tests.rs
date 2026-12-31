//! Scoped `recent` paging: the fresh-project trigger, the fan-out bound,
//! the paging guards, and the `More` count. Each test builds its state
//! purely through `on_line` messages and asserts the outgoing lines (or
//! the copied text) for a case that differs between the original and one
//! of the survived mutants in `super` (`crates/tui/src/app/home.rs`).

use super::{App, Effect};
use crate::app::testkit::{hello, home_with};
use crate::home::{Launch, ListLine, Spot};
use crate::keys::{Edit, Key};
use crate::link::Line;
use contract::HubEventKind;
use contract::SessionId;
use contract::clock::Clock;
use serde_json::{Value, json};
use std::path::PathBuf;

/// The launch home opens: local /w with the model chip set.
fn launch() -> Launch {
    {
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        };
        test_value.hover = true;
        test_value.version = "0.0.1".to_owned();
        test_value.model = Some("test/model".to_owned());
        test_value.thinking = None;
        test_value.logo_glyph = "⌇".to_owned();
        test_value.keys = crate::KeysSetup::default();
        test_value.rail_share = 15.0;
        test_value.panel_share = 21.0;
        test_value.panel_cards = Vec::new();
        test_value
    }
}

/// A hub `command_accepted` for `id` with `result`.
fn accepted(id: &str, result: Value) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandAccepted,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: [
            ("command_id".to_owned(), Value::String(id.to_owned())),
            ("result".to_owned(), result),
        ]
        .into_iter()
        .collect(),
    })
}

/// A hub `command_rejected` for `id` with `message`.
fn refused(id: &str, message: &str) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: [
            ("command_id".to_owned(), Value::String(id.to_owned())),
            (
                "code".to_owned(),
                Value::String("invalid_arguments".to_owned()),
            ),
            ("message".to_owned(), Value::String(message.to_owned())),
        ]
        .into_iter()
        .collect(),
    })
}

/// A hub `session_left` for `session`, ending `how`.
fn left(session: &str, how: &str) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::SessionLeft,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: json!({"session_id": session, "how": how})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    })
}

/// A `session_status` for `session`, idle and named.
fn status(session: &str) -> Line {
    crate::app::testkit::status(session)
}

/// One exited recent row in `workspace` and `project`.
fn exited_in(session: &str, name: &str, workspace: &str, project: &str) -> Value {
    json!({
        "session_id": session,
        "ts": 0,
        "project": project,
        "workspace": workspace,
        "name": name,
        "how": "exited",
    })
}

/// Parses outgoing command lines.
fn commands(lines: Vec<String>) -> Vec<Value> {
    lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}")))
        .collect()
}

/// Answers `id` with `result`: the outgoing lines, parsed.
fn answer_value(app: &mut App, id: &str, result: Value) -> Vec<Value> {
    app.on_line(accepted(id, result))
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}")))
        .collect()
}

/// Links the app: the feed and recent ids, both waiting for their
/// answers. An open picker's listing goes out beside them.
fn linked(app: &mut App) -> (String, String) {
    let lines: Vec<Value> = commands(app.on_line(hello()))
        .into_iter()
        .filter(|line| line["command"] != "directories")
        .collect();
    assert_eq!(lines.len(), 2);
    (
        lines[0]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("feed id"))
            .to_owned(),
        lines[1]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("recent id"))
            .to_owned(),
    )
}

/// Whether `line` is an archived scoped `recent` ask.
fn is_archived(line: &Value) -> bool {
    line["command"] == "recent"
        && line["args"]
            .get("archived")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

/// The `project` arg of each outgoing scoped (not archived) `recent`
/// line, in order.
fn fanout_projects(lines: &[Value]) -> Vec<&str> {
    lines
        .iter()
        .filter(|line| !is_archived(line))
        .map(|line| {
            // `docs/invocation.md`, "What the hub speaks" (each fanout line is a scoped `recent`; the archived asks ride beside these).
            assert_eq!(line["command"], "recent");
            line["args"]["project"]
                .as_str()
                .unwrap_or_else(|| panic!("a scoped ask: {line}"))
        })
        .collect()
}

/// The `project` of each outgoing archived scoped `recent` line, in
/// order.
fn archived_projects(lines: &[Value]) -> Vec<&str> {
    lines
        .iter()
        .filter(|line| is_archived(line))
        .map(|line| {
            // `docs/invocation.md`, "The hub" (the archived `recent` carries `archived` with its project).
            line["args"]["project"]
                .as_str()
                .unwrap_or_else(|| panic!("a scoped archived ask: {line}"))
        })
        .collect()
}

/// The outgoing line's id.
fn line_id(line: &Value) -> &str {
    line["id"]
        .as_str()
        .unwrap_or_else(|| panic!("an id: {line}"))
}

/// The stored scoped total for `project`.
fn stored(app: &App, project: &str) -> Option<usize> {
    app.home.sessions.total_for(project)
}

/// The stored archived scoped total for `project`.
fn archived_stored(app: &App, project: &str) -> Option<usize> {
    app.home.sessions.archived_total_for(project)
}

/// Every listed row's line, drawn or not: what the feed and `recent` folded.
fn listed(app: &App) -> Vec<String> {
    app.home
        .sessions
        .all()
        .iter()
        .map(|row| crate::home::line(row, app.home.launch_project()))
        .collect()
}

/// The keys of the rows home draws, in order.
fn keys(app: &App) -> Vec<u64> {
    app.home_screen()
        .map(|screen| {
            screen
                .list
                .into_iter()
                .filter_map(|line| match line {
                    ListLine::Live { key, .. } | ListLine::Exited { key, .. } => Some(key),
                    ListLine::Head { .. }
                    | ListLine::ExitedHead { .. }
                    | ListLine::More { .. }
                    | ListLine::ArchivedHead { .. } => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The row key of `session` on home.
fn row_key(app: &App, session: &str) -> u64 {
    app.home
        .sessions
        .row(&SessionId(session.to_owned()))
        .map(|row| row.key)
        .unwrap_or_else(|| panic!("row {session}"))
}

/// The drawn `More` row's key for `project`.
fn more_key(app: &App, project: &str) -> Option<u64> {
    let home = &app.home;
    app.home_screen()?
        .list
        .into_iter()
        .find_map(|line| match line {
            ListLine::More { key, .. } => {
                (home.sessions.by_key(key)?.project == project).then_some(key)
            }
            ListLine::Head { .. }
            | ListLine::Live { .. }
            | ListLine::ExitedHead { .. }
            | ListLine::Exited { .. }
            | ListLine::ArchivedHead { .. } => None,
        })
}

/// Renders home at 80x24 and takes its targets, so keys move among drawn
/// stops.
fn drawn(app: &mut App) {
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let targets = crate::view::render(app, area, &mut buf, None);
    app.drawn(&targets);
}

/// Focuses the last list stop from the entry bar.
fn focus_last(app: &mut App) {
    drawn(app);
    let last = keys(app)
        .into_iter()
        .last()
        .unwrap_or_else(|| panic!("a row"));
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(last)))
    );
}

/// The `(section head, exited head, more)` counts in draw order: the
/// section's workspace tail, its exited header count, and its More
/// count, skipping rows.
fn list_shapes(app: &App) -> Vec<String> {
    app.home_screen()
        .map(|screen| {
            screen
                .list
                .into_iter()
                .map(|line| match line {
                    ListLine::Head { name, .. } => format!("section {name}"),
                    ListLine::ExitedHead { count } => format!("head {count}"),
                    ListLine::More { count, .. } => format!("more {count}"),
                    ListLine::ArchivedHead { count, .. } => {
                        format!("archived {count}")
                    }
                    ListLine::Exited { .. } | ListLine::Live { .. } => "row".to_owned(),
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_repeat_status_for_a_known_project_queues_no_scoped_ask() {
    let mut app = home_with(80, 24, launch());
    app.on_line(hello());
    // The first status introduces the project: one scoped ask of each
    // kind goes out (`docs/tui.md`, "The session list": one ask of each
    // in flight per project).
    let queued = commands(app.on_line(status("s_aaaaaaaaaaaaaaaa")));
    assert_eq!(queued.len(), 2);
    assert_eq!(fanout_projects(&queued), ["-w"]);
    assert_eq!(archived_projects(&queued), ["-w"]);
    assert_eq!(queued[0]["args"]["project"], "-w");
    let first = line_id(&queued[0]).to_owned();
    // Its refusal clears the in-flight ask without storing a total, so
    // the project is known with no ask in flight.
    assert!(app.on_line(refused(&first, "no recent")).is_empty());
    assert_eq!(stored(&app, "-w"), None);
    assert_eq!(listed(&app), ["✓  fix the parser"]);
    assert_eq!(app.notice(), Some("no recent"));
    // A repeat status for the known project queues nothing: the fresh
    // test needs an unknown project. With `||` the known project reads
    // fresh and queues one; with `!=` the single section reads unknown
    // and queues one.
    assert!(app.on_line(status("s_aaaaaaaaaaaaaaaa")).is_empty());
}

#[test]
fn a_fan_out_for_a_new_project_ignores_an_in_flight_ask_for_another_project() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    // One project on home with its scoped ask still in flight.
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    assert_eq!(fanout_projects(&fanout), ["-w"]);
    // The next unscoped page introduces `-other` while `-w` is in
    // flight: the fan-out still asks the new project. With `!=` the
    // `-w` ask reads as one for `-other` and the new project is
    // skipped.
    focus_last(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let Effect::SendTracked(sents) = app.on_key(Key::Down, now) else {
        panic!("the last row asks the next page");
    };
    let page: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let page: Value = serde_json::from_str(&page[0]).unwrap_or_else(|err| panic!("{err}"));
    let page_id = page["id"].as_str().unwrap_or_else(|| panic!("page id"));
    let lines = answer_value(
        &mut app,
        page_id,
        json!({"sessions": [exited_in("s_bbbbbbbbbbbbbbbb", "b", "/other", "-other")]}),
    );
    // `docs/tui.md`, "The session list" (one ask per project; request order is open).
    assert_eq!(fanout_projects(&lines), ["-other"]);
    // Both projects' rows folded; request order is open, so assert the
    // rows as a set.
    let mut rows = listed(&app);
    rows.sort_unstable();
    assert_eq!(rows, ["○  a", "○  b  other"]);
}

#[test]
fn more_with_the_link_down_sends_no_scoped_page() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    answer_value(
        &mut app,
        line_id(&fanout[0]),
        json!({"sessions": [], "total": 3}),
    );
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(3));
    // `docs/tui.md`, "The session list" (More counts from the scoped total).
    let key = more_key(&app, "-w").expect("a more row");
    assert_eq!(app.home_text(Spot::More(key)).as_deref(), Some("… 2 more"));
    // The drop keeps the held total: paging now must send nothing. With
    // `&&` the down link reads as up for a named project and a page
    // goes out.
    app.disconnected();
    assert_eq!(stored(&app, "-w"), Some(3));
    assert_eq!(app.home_click(Spot::More(key)), Effect::None);
}

#[test]
fn a_second_page_while_one_is_in_flight_sends_nothing() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    answer_value(
        &mut app,
        line_id(&fanout[0]),
        json!({"sessions": [], "total": 3}),
    );
    let key = more_key(&app, "-w").expect("a more row");
    // The first page goes out past the last loaded row
    // (`docs/tui.md`, "The session list": opening it pages the project's `recent`).
    let Effect::SendTracked(sents) = app.home_click(Spot::More(key)) else {
        panic!("More opens the next scoped page");
    };
    let first: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    assert_eq!(first.len(), 1);
    let page: Value = serde_json::from_str(&first[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(page["command"], "recent");
    assert_eq!(page["args"]["project"], "-w");
    assert_eq!(page["args"]["before"], "s_aaaaaaaaaaaaaaaa");
    // While that page is in flight a second one sends nothing: paging is
    // not a re-trigger. With `!=` the `-w` ask reads as one for another
    // project and a duplicate goes out.
    assert_eq!(app.home_click(Spot::More(key)), Effect::None);
}

#[test]
fn page_recent_scopes_to_the_focused_project_not_its_neighbor() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [
            exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w"),
            exited_in("s_bbbbbbbbbbbbbbbb", "b", "/other", "-other"),
        ]}),
    );
    for (project, total) in [("-w", 3), ("-other", 1)] {
        let id = fanout
            .iter()
            .filter(|line| !is_archived(line))
            .find(|line| line["args"]["project"] == project)
            .map(line_id)
            .unwrap_or_else(|| panic!("the {project} scoped ask"))
            .to_owned();
        assert!(
            app.on_line(accepted(&id, json!({"sessions": [], "total": total})))
                .is_empty()
        );
    }
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(3));
    assert_eq!(stored(&app, "-other"), Some(1));
    // The focused row is `-w`'s last loaded row and `-w` holds more, so
    // the page scopes to `-w`. With `!=` the lookup resolves `-other`'s
    // section, whose last row is not focused, and nothing scoped goes
    // out. ↓ would land on the drawn `More` row first, so the test calls
    // the paging path for the last row directly; the state around it
    // still arrives purely by messages.
    let key = row_key(&app, "s_aaaaaaaaaaaaaaaa");
    let Some(Effect::SendTracked(sents)) = app.page_recent(key) else {
        panic!("the last row pages its project");
    };
    let page: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    assert_eq!(page.len(), 1);
    let page: Value = serde_json::from_str(&page[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(page["command"], "recent");
    assert_eq!(page["args"]["project"], "-w");
    assert_eq!(page["args"]["before"], "s_aaaaaaaaaaaaaaaa");
}

#[test]
fn page_recent_from_the_last_row_with_more_held_scopes_the_page() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    answer_value(
        &mut app,
        line_id(&fanout[0]),
        json!({"sessions": [], "total": 2}),
    );
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(2));
    // One row loaded of two held: the last row pages its project. With
    // `!=` the focused row reads as not-the-last and the page stays
    // unscoped; with `<` or `==` the held total reads as no more and the
    // page stays unscoped too. ↓ would land on the drawn `More` row
    // first, so the test calls the paging path directly.
    let key = row_key(&app, "s_aaaaaaaaaaaaaaaa");
    let Some(Effect::SendTracked(sents)) = app.page_recent(key) else {
        panic!("the last row pages its project");
    };
    let page: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    assert_eq!(page.len(), 1);
    let page: Value = serde_json::from_str(&page[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(page["command"], "recent");
    assert_eq!(page["args"]["project"], "-w");
    assert_eq!(page["args"]["before"], "s_aaaaaaaaaaaaaaaa");
}

#[test]
fn page_recent_off_the_last_row_sends_no_scoped_page() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [
            exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w"),
            exited_in("s_bbbbbbbbbbbbbbbb", "b", "/w", "-w"),
        ]}),
    );
    answer_value(
        &mut app,
        line_id(&fanout[0]),
        json!({"sessions": [], "total": 3}),
    );
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(3));
    // The first row is not the project's last loaded row, so no scoped
    // page goes out. With `!=` the row reads as the last one, and with
    // `||` either half suffices, so both send a scoped page.
    assert_eq!(app.page_recent(row_key(&app, "s_aaaaaaaaaaaaaaaa")), None);
    // The last row still pages its project: the feature ran.
    let Some(Effect::SendTracked(sents)) = app.page_recent(row_key(&app, "s_bbbbbbbbbbbbbbbb"))
    else {
        panic!("the last row pages its project");
    };
    let page: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let page: Value = serde_json::from_str(&page[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(page["args"]["project"], "-w");
    assert_eq!(page["args"]["before"], "s_bbbbbbbbbbbbbbbb");
}

#[test]
fn page_recent_at_the_total_pages_the_unscoped_cursor() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    answer_value(
        &mut app,
        line_id(&fanout[0]),
        json!({"sessions": [], "total": 1}),
    );
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(1));
    // Loaded rows meet the held total: the next page stays unscoped past
    // the unscoped cursor. With `||`, `>=` or `==` the met total reads
    // as more and a scoped page goes out instead.
    focus_last(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let Effect::SendTracked(sents) = app.on_key(Key::Down, now) else {
        panic!("the last row asks the next page");
    };
    let page: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let page: Value = serde_json::from_str(&page[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(page["command"], "recent");
    assert_eq!(page["args"]["before"], "s_aaaaaaaaaaaaaaaa");
    assert!(page["args"].get("project").is_none());
}

#[test]
fn page_recent_below_the_total_pages_the_unscoped_cursor() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [
            exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w"),
            exited_in("s_bbbbbbbbbbbbbbbb", "b", "/w", "-w"),
        ]}),
    );
    answer_value(
        &mut app,
        line_id(&fanout[0]),
        json!({"sessions": [], "total": 1}),
    );
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(1));
    // `docs/tui.md`, "The session list" (newest first) and `docs/tui.md`, "The session list" (sections order).
    assert_eq!(listed(&app), ["○  a", "○  b"]);
    // The held total fell below the loaded rows: the next page stays
    // unscoped past the unscoped cursor. With `<` the fallen total reads
    // as more, and with `||` either half suffices, so both send a scoped
    // page instead.
    focus_last(&mut app);
    let now = fakes::clock::FakeClock::new().now();
    let Effect::SendTracked(sents) = app.on_key(Key::Down, now) else {
        panic!("the last row asks the next page");
    };
    let page: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    let page: Value = serde_json::from_str(&page[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(page["command"], "recent");
    assert_eq!(page["args"]["before"], "s_bbbbbbbbbbbbbbbb");
    assert!(page["args"].get("project").is_none());
}

#[test]
fn more_text_at_the_total_copies_nothing() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [
            exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w"),
            exited_in("s_bbbbbbbbbbbbbbbb", "b", "/w", "-w"),
        ]}),
    );
    answer_value(
        &mut app,
        line_id(&fanout[0]),
        json!({"sessions": [], "total": 2}),
    );
    // `docs/invocation.md`, "What the hub speaks" (recent total) and `docs/tui.md`, "The session list" (counts from total).
    assert_eq!(stored(&app, "-w"), Some(2));
    // The rows tie on recency, so no `docs/<area>.md` line promises
    // their order: assert the rows as a set.
    let mut rows = listed(&app);
    rows.sort_unstable();
    assert_eq!(rows, ["○  a", "○  b"]);
    // `docs/tui.md`, "The session list" (More when rows remain, More counts from the scoped total).
    assert_eq!(list_shapes(&app), ["section w", "head 2", "row", "row"]);
    // Loaded rows meet the held total: the `More` text is nothing. With
    // `>=` the met total reads as more and copies "… 0 more".
    let key = row_key(&app, "s_bbbbbbbbbbbbbbbb");
    assert_eq!(app.home_text(Spot::More(key)), None);
    // A row's own text still copies: the feature ran.
    assert!(app.home_text(Spot::Entry(key)).is_some());
}

#[test]
fn page_recent_keeps_the_unscoped_path_with_the_link_down() {
    // The scoped half: one row loaded of two held, so the last row pages
    // its project while the link is up.
    let mut scoped = home_with(80, 24, launch());
    let (_, recent) = linked(&mut scoped);
    let fanout = answer_value(
        &mut scoped,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    answer_value(
        &mut scoped,
        line_id(&fanout[0]),
        json!({"sessions": [], "total": 2}),
    );
    let key = row_key(&scoped, "s_aaaaaaaaaaaaaaaa");
    let Some(Effect::SendTracked(sents)) = scoped.page_recent(key) else {
        panic!("the last row pages its project while up");
    };
    let while_up: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    assert_eq!(while_up.len(), 1);
    // The drop keeps the held total: the scoped page now sends nothing.
    // With no link check on the scoped branch a page goes out.
    scoped.disconnected();
    assert_eq!(scoped.page_recent(key), None);
    // The unscoped half: loaded rows meet the held total, so the next
    // page stays unscoped past the unscoped cursor.
    let mut unscoped = home_with(80, 24, launch());
    let (_, recent) = linked(&mut unscoped);
    let fanout = answer_value(
        &mut unscoped,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    answer_value(
        &mut unscoped,
        line_id(&fanout[0]),
        json!({"sessions": [], "total": 1}),
    );
    let key = row_key(&unscoped, "s_aaaaaaaaaaaaaaaa");
    // The drop keeps the unscoped cursor: the unscoped page still goes
    // out with the link down. With a global offline guard this is `None`.
    unscoped.disconnected();
    let Some(Effect::SendTracked(sents)) = unscoped.page_recent(key) else {
        panic!("the unscoped page still goes out while down");
    };
    let page: Vec<String> = sents.into_iter().map(|sent| sent.line).collect();
    assert_eq!(page.len(), 1);
    let page: Value = serde_json::from_str(&page[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(page["command"], "recent");
    assert!(page["args"].get("project").is_none());
}

#[test]
fn scoped_first_needs_a_project_and_the_link() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    answer_value(
        &mut app,
        line_id(&fanout[0]),
        json!({"sessions": [], "total": 1}),
    );
    // An empty project sends nothing while the link is up: with `&&`
    // the empty-but-up ask reads as linked and a line goes out.
    assert!(app.scoped_first("").is_empty());
    // A named project sends nothing with the link down: with `&&` the
    // named-but-down ask reads as linked and a line goes out. The
    // request waits for the reconnect instead.
    app.disconnected();
    assert!(app.scoped_first("-w").is_empty());
    // The reconnect refetches the project on home: the link-down
    // behavior held the ask instead of sending it.
    let lines = commands(app.on_line(hello()));
    let scoped: Vec<Value> = lines
        .iter()
        .filter(|line| {
            line.get("args")
                .is_some_and(|args| args.get("project").is_some() && args.get("archived").is_none())
        })
        .cloned()
        .collect();
    // The reconnect refetches the archived count beside the exited one
    // (`docs/tui.md`, "The session list": one ask of each in flight per
    // project).
    let mut archived = archived_projects(&lines);
    archived.sort_unstable();
    assert_eq!(archived, ["-w"]);
    let mut projects = fanout_projects(&scoped);
    projects.sort_unstable();
    assert_eq!(projects, ["-w"]);
}

#[test]
fn a_failed_scoped_refill_settles_by_its_carried_id() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    // A close the quit question asked: its resume line must survive a
    // failure the close never rode.
    app.park_closing(contract::SessionId("s_9".to_owned()), "c_close".to_owned());
    // The unscoped answer fans the scoped ask out, paired at the fold.
    let lines: Vec<String> = app.on_line(accepted(
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    ));
    let at = lines
        .iter()
        .position(|line| line.contains("\"recent\"") && line.contains("-w"))
        .expect("a scoped ask");
    let carried: String = serde_json::from_str::<Value>(&lines[at])
        .ok()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .expect("scoped id");
    // Tamper with the scoped line's JSON id, then pair the tampered
    // line as a builder whose line and id diverge would: settlement
    // must follow the carried id, never the line's JSON.
    let tampered = lines[at].replacen(&carried, "c_close", 1);
    assert_ne!(tampered, lines[at]);
    app.outbox
        .note_hub_sent(&contract::CommandId(carried), &tampered);
    let mut failed = lines;
    failed[at] = tampered;
    app.write_failed(&failed);
    assert!(app.closing_sessions().contains(&"s_9".to_owned()));
}

/// The archived ask's id in `fanout`.
fn archived_id(fanout: &[Value]) -> String {
    fanout
        .iter()
        .find(|line| is_archived(line))
        .map(line_id)
        .unwrap_or_else(|| panic!("an archived ask: {fanout:?}"))
        .to_owned()
}

#[test]
fn opening_a_session_is_answered_before_the_count_queue_finishes() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let projects: Vec<String> = (0..200).map(|n| format!("p{n}")).collect();
    let first = answer_value(
        &mut app,
        &recent,
        json!({
            "sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")],
            "archived_projects": projects,
        }),
    );
    // `docs/tui.md`, "The session list": the two kinds share four slots.
    assert_eq!(first.len(), 4);
    let open = commands(app.open_session(
        SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
        None,
        None,
        false,
    ));
    assert_eq!(open.len(), 1);
    assert_eq!(open[0]["command"], "subscribe");
    let answered = app.on_line(Line::Session(crate::app::testkit::envelope(
        "s_aaaaaaaaaaaaaaaa",
        "command_accepted",
        json!({"command_id": line_id(&open[0])}),
    )));
    assert!(
        commands(answered)
            .iter()
            .any(|line| line["command"] == "commands")
    );
    assert_eq!(
        app.session(),
        Some(&SessionId("s_aaaaaaaaaaaaaaaa".to_owned()))
    );
    assert!(stored(&app, "p199").is_none());
    assert!(archived_stored(&app, "p199").is_none());

    let mut pending: std::collections::VecDeque<Value> = first.into();
    let mut asked = std::collections::BTreeSet::new();
    let mut refusals = 0;
    while let Some(ask) = pending.pop_front() {
        assert!(asked.insert((
            ask["args"]["project"].as_str().unwrap().to_owned(),
            is_archived(&ask)
        )));
        let next = if refusals == 0 {
            refusals += 1;
            commands(app.on_line(refused(line_id(&ask), "no recent")))
        } else {
            answer_value(&mut app, line_id(&ask), json!({"sessions": [], "total": 0}))
        };
        pending.extend(next);
        assert!(pending.len() <= 4);
    }
    assert_eq!(asked.len(), 402);
    assert_eq!(archived_stored(&app, "p199"), Some(0));
}

#[test]
fn queued_counts_are_replaced_by_direct_asks_and_reset_on_disconnect() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let projects: Vec<String> = (0..10).map(|n| format!("p{n}")).collect();
    let rows: Vec<Value> = projects
        .iter()
        .enumerate()
        .map(|(n, project)| exited_in(&format!("s_{n:016x}"), "a", "/w", project))
        .collect();
    let first = answer_value(
        &mut app,
        &recent,
        json!({"sessions": rows, "archived_projects": projects}),
    );
    assert_eq!(first.len(), 4);
    assert!(
        app.on_line(accepted(
            &recent,
            json!({"sessions": [], "archived_projects": projects})
        ))
        .is_empty()
    );
    let direct = app.scoped_first("p9");
    assert_eq!(direct.len(), 1);
    let archived = app.archived_first("p9");
    assert_eq!(archived.len(), 1);
    let mut pending: std::collections::VecDeque<Value> = first.into();
    pending.extend(
        direct
            .into_iter()
            .chain(archived)
            .map(|sent| serde_json::from_str::<Value>(&sent.line).unwrap()),
    );
    let mut p9 = 0;
    while let Some(ask) = pending.pop_front() {
        if ask["args"]["project"] == "p9" {
            p9 += 1;
        }
        let result = if is_archived(&ask) {
            json!({"sessions": [], "total": 1})
        } else {
            let project = ask["args"]["project"].as_str().unwrap();
            let row = rows.iter().find(|row| row["project"] == project).unwrap();
            json!({"sessions": [row], "total": 1})
        };
        pending.extend(answer_value(&mut app, line_id(&ask), result));
    }
    assert_eq!(p9, 2);
    app.disconnected();
    let reconnect = commands(app.on_line(hello()));
    assert_eq!(
        reconnect
            .iter()
            .filter(|line| line["command"] == "recent" && line["args"].get("project").is_some())
            .count(),
        4
    );
    app.disconnected();
    let reconnect = commands(app.on_line(hello()));
    assert_eq!(
        reconnect
            .iter()
            .filter(|line| line["command"] == "recent" && line["args"].get("project").is_some())
            .count(),
        4
    );
}

#[test]
fn archived_fanout_rides_beside_the_scoped_ask_with_the_flag() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    // `docs/tui.md`, "The session list" (one ask of each in flight per project).
    assert_eq!(fanout_projects(&fanout), ["-w"]);
    assert_eq!(archived_projects(&fanout), ["-w"]);
    let archived = fanout
        .iter()
        .find(|line| is_archived(line))
        .unwrap_or_else(|| panic!("an archived ask: {fanout:?}"));
    // `docs/invocation.md`, "The hub" (the archived `recent` carries `archived` with its project and no cursor).
    assert_eq!(archived["command"], "recent");
    assert_eq!(archived["args"]["project"], "-w");
    assert_eq!(archived["args"]["archived"], true);
    assert!(archived["args"].get("before").is_none());
}

#[test]
fn an_accepted_archived_answer_sets_rows_and_total() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    let id = archived_id(&fanout);
    // The archived answer folds its own rows and total, leaving the
    // exited count untouched until its own answer arrives.
    let lines = answer_value(
        &mut app,
        &id,
        json!({"sessions": [exited_in("s_bbbbbbbbbbbbbbbb", "b", "/w", "-w")], "total": 2}),
    );
    assert!(lines.is_empty());
    // `docs/invocation.md`, "What the hub speaks" (recent total) and
    // `docs/tui.md`, "The session list" (the archived count from that `total`).
    assert_eq!(archived_stored(&app, "-w"), Some(2));
    assert_eq!(stored(&app, "-w"), None);
    // The archived row resolves through the same key lookup an open uses.
    let row = app
        .home
        .sessions
        .row(&SessionId("s_bbbbbbbbbbbbbbbb".to_owned()))
        .unwrap_or_else(|| panic!("the archived row"));
    assert_eq!(row.project, "-w");
}

#[test]
fn an_archived_refusal_keeps_the_held_total_with_one_notice() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    // While both asks are in flight a leave marks both dirty and sends
    // nothing; the refusal then clears the archived dirty flag without
    // a follow-up, storing nothing.
    assert!(app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited")).is_empty());
    let id = archived_id(&fanout);
    assert!(app.on_line(refused(&id, "no recent")).is_empty());
    assert_eq!(archived_stored(&app, "-w"), None);
    assert_eq!(app.notice(), Some("no recent"));
    // The cleared flag leaves no stuck ask: the next trigger sends a
    // fresh archived ask, which then holds its total.
    let retrigger = commands(app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited")));
    assert_eq!(archived_projects(&retrigger), ["-w"]);
    let id = archived_id(&retrigger);
    assert!(
        app.on_line(accepted(
            &id,
            json!({"sessions": [exited_in("s_bbbbbbbbbbbbbbbb", "b", "/w", "-w")], "total": 2}),
        ))
        .is_empty()
    );
    assert_eq!(archived_stored(&app, "-w"), Some(2));
    // A refusal now keeps the held total with one notice and queues
    // nothing: deleting the keep-held-total branch reads `None` here.
    let retrigger = commands(app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited")));
    let id = archived_id(&retrigger);
    assert!(app.on_line(refused(&id, "gone")).is_empty());
    assert_eq!(archived_stored(&app, "-w"), Some(2));
    assert_eq!(app.notice(), Some("gone"));
}

#[test]
fn a_malformed_archived_answer_keeps_the_held_total() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    // No total held: a first answer without one stores nothing, with
    // one notice.
    let id = archived_id(&fanout);
    assert!(app.on_line(accepted(&id, json!({"total": 2}))).is_empty());
    assert_eq!(archived_stored(&app, "-w"), None);
    assert!(app.notice().is_some());
    // Hold a total, then an answer without rows keeps it.
    let retrigger = commands(app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited")));
    let id = archived_id(&retrigger);
    assert!(
        app.on_line(accepted(
            &id,
            json!({"sessions": [exited_in("s_bbbbbbbbbbbbbbbb", "b", "/w", "-w")], "total": 2}),
        ))
        .is_empty()
    );
    assert_eq!(archived_stored(&app, "-w"), Some(2));
    let retrigger = commands(app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited")));
    let id = archived_id(&retrigger);
    assert!(
        app.on_line(accepted(
            &id,
            json!({"sessions": [exited_in("s_cccccccccccccccc", "c", "/w", "-w")]}),
        ))
        .is_empty()
    );
    assert_eq!(archived_stored(&app, "-w"), Some(2));
    assert!(app.notice().is_some());
}

#[test]
fn an_archived_trigger_while_in_flight_sends_exactly_one_follow_up() {
    let mut app = home_with(80, 24, launch());
    app.on_line(hello());
    let queued = commands(app.on_line(status("s_aaaaaaaaaaaaaaaa")));
    assert_eq!(queued.len(), 2);
    let archived = queued
        .iter()
        .find(|line| is_archived(line))
        .map(line_id)
        .unwrap_or_else(|| panic!("an archived ask"))
        .to_owned();
    let scoped = queued
        .iter()
        .filter(|line| !is_archived(line))
        .map(line_id)
        .next()
        .unwrap_or_else(|| panic!("a scoped ask"))
        .to_owned();
    // While both asks are in flight the leave marks both dirty and
    // sends nothing.
    assert!(app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited")).is_empty());
    // The archived answer folds its total and sends exactly one
    // archived follow-up, leaving the exited dirty flag alone.
    let follow = answer_value(&mut app, &archived, json!({"sessions": [], "total": 1}));
    assert_eq!(follow.len(), 1);
    assert_eq!(archived_projects(&follow), ["-w"]);
    assert_eq!(archived_stored(&app, "-w"), Some(1));
    // The exited answer still owes its own follow-up: the archived
    // answer cleared no exited dirty flag, and vice versa.
    let scoped_follow = answer_value(&mut app, &scoped, json!({"sessions": [], "total": 1}));
    assert_eq!(scoped_follow.len(), 1);
    assert_eq!(fanout_projects(&scoped_follow), ["-w"]);
    // With both flags cleared the follow-ups' answers queue nothing.
    let id = line_id(&follow[0]).to_owned();
    assert!(
        app.on_line(accepted(&id, json!({"sessions": [], "total": 1})))
            .is_empty()
    );
}

#[test]
fn archived_first_sends_nothing_without_a_project_or_the_link() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    assert_eq!(archived_projects(&fanout), ["-w"]);
    // An empty project sends nothing while the link is up: with `||`
    // the empty-but-up ask reads as linked and a line goes out.
    assert!(app.archived_first("").is_empty());
    // A named project sends nothing with the link down: with `||` the
    // named-but-down ask reads as linked and a line goes out. The
    // request waits for the reconnect instead.
    app.disconnected();
    assert!(app.archived_first("-w").is_empty());
}

#[test]
fn archived_page_sends_nothing_without_a_project_the_link_or_while_in_flight() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let _fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    // An empty project sends nothing while the link is up, and a named
    // project sends nothing with the link down: with `||` as `&&` the
    // empty-but-up and named-but-down asks read as sendable and a line
    // goes out.
    assert!(app.archived_page("", None).is_empty());
    let page = app.archived_page("-new", None);
    assert_eq!(page.len(), 1);
    let line: Value = serde_json::from_str(&page[0].line).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(line["command"], "recent");
    assert_eq!(line["args"]["project"], "-new");
    assert!(is_archived(&line));
    // While one is in flight for the project, paging sends nothing.
    assert!(app.archived_page("-new", None).is_empty());
    app.disconnected();
    assert!(app.archived_page("-other", None).is_empty());
}

#[test]
fn an_archived_answer_while_open_pages_only_while_rows_are_missing() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    let scoped = fanout
        .iter()
        .filter(|line| !is_archived(line))
        .map(line_id)
        .next()
        .unwrap_or_else(|| panic!("a scoped ask"))
        .to_owned();
    assert!(
        app.on_line(accepted(&scoped, json!({"sessions": [], "total": 1})))
            .is_empty()
    );
    let archived = archived_id(&fanout);
    // One archived row loaded for a held total of two, fold still
    // closed: no page goes out.
    assert!(
        app.on_line(accepted(
            &archived,
            json!({"sessions": [exited_in("s_bbbbbbbbbbbbbbbb", "b", "/w", "-w")], "total": 2}),
        ))
        .is_empty()
    );
    assert_eq!(archived_stored(&app, "-w"), Some(2));
    app.home.sessions.open_archived("-w");
    // A fresh archived ask while open, answered with the same single
    // row: one row is still missing, so exactly one next page goes out.
    // With `<` as `==` or `>` the missing row never pages and the first
    // assertion below fails.
    let retry = app.archived_first("-w");
    assert_eq!(retry.len(), 1);
    let retry: Value = serde_json::from_str(&retry[0].line).unwrap_or_else(|err| panic!("{err}"));
    let paging = answer_value(
        &mut app,
        line_id(&retry),
        json!({"sessions": [exited_in("s_bbbbbbbbbbbbbbbb", "b", "/w", "-w")], "total": 2}),
    );
    assert_eq!(paging.len(), 1);
    assert!(is_archived(&paging[0]));
    assert_eq!(paging[0]["args"]["before"], "s_bbbbbbbbbbbbbbbb");
    // The page fills the last row: loaded equals held, so nothing more
    // goes out. With `<` as `<=` or `==` the full fold pages again and
    // the assertion below fails.
    let page_id = line_id(&paging[0]).to_owned();
    assert!(
        app.on_line(accepted(
            &page_id,
            json!({"sessions": [exited_in("s_cccccccccccccccc", "c", "/w", "-w")], "total": 2}),
        ))
        .is_empty()
    );
    assert_eq!(archived_stored(&app, "-w"), Some(2));
    assert_eq!(app.home.sessions.archived_loaded("-w"), 2);
}

#[test]
fn an_archived_answer_with_the_link_down_queues_no_follow_up() {
    let mut app = home_with(80, 24, launch());
    app.on_line(hello());
    let queued = commands(app.on_line(status("s_aaaaaaaaaaaaaaaa")));
    assert_eq!(queued.len(), 2);
    let archived = archived_id(&queued);
    // The leave marks the archived ask dirty while the link is up.
    assert!(app.on_line(left("s_aaaaaaaaaaaaaaaa", "exited")).is_empty());
    // The answer lands with the link down: the follow-up stays held,
    // but the rows and total still fold.
    app.disconnected();
    assert!(
        app.on_line(accepted(&archived, json!({"sessions": [], "total": 1})))
            .is_empty()
    );
    assert_eq!(archived_stored(&app, "-w"), Some(1));
}

#[test]
fn delete_fold_re_asks_both_the_scoped_and_the_archived_count() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({"sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")]}),
    );
    // Settle both fanout asks so the delete refetch sends fresh ones.
    let scoped = fanout
        .iter()
        .filter(|line| !is_archived(line))
        .map(line_id)
        .next()
        .unwrap_or_else(|| panic!("a scoped ask"))
        .to_owned();
    assert!(
        app.on_line(accepted(&scoped, json!({"sessions": [], "total": 1})))
            .is_empty()
    );
    let archived = archived_id(&fanout);
    assert!(
        app.on_line(accepted(&archived, json!({"sessions": [], "total": 0})))
            .is_empty()
    );
    // Delete the exited row through the foot question; the accepted
    // delete removes it and refills the unscoped page, re-asking both
    // counts for the deleted row's project (`docs/tui.md`, "The session
    // list": one ask of each in flight per project). The question opens
    // with the Delete key: Backspace archives an exited row.
    app.focus = Some(crate::mouse::TargetId::Home(Spot::Entry(row_key(
        &app,
        "s_aaaaaaaaaaaaaaaa",
    ))));
    let Effect::SendTracked(sents) = app.on_edit(Edit::Delete) else {
        panic!("Delete starts a cascading dry run");
    };
    let discovery = commands(sents.into_iter().map(|sent| sent.line).collect());
    assert_eq!(discovery.len(), 1);
    assert_eq!(discovery[0]["command"], "delete");
    assert_eq!(
        discovery[0]["args"],
        json!({
            "session": "s_aaaaaaaaaaaaaaaa",
            "cascade": true,
            "dry_run": true
        })
    );
    let discovery_id = discovery[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("dry-run id"));
    assert!(
        app.on_line(accepted(
            discovery_id,
            json!({
                "sessions": ["s_aaaaaaaaaaaaaaaa"],
                "held": []
            })
        ))
        .is_empty()
    );
    assert!(app.home_question_open());
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Backspace, now), Effect::None);
    let Effect::SendTracked(delete) = app.on_key(Key::Enter, now) else {
        panic!("Enter confirms the delete");
    };
    assert_eq!(delete.len(), 1);
    let command: Value =
        serde_json::from_str(&delete[0].line).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(command["command"], "delete");
    assert_eq!(
        command["args"],
        json!({
            "session": "s_aaaaaaaaaaaaaaaa",
            "cascade": true,
            "expect": ["s_aaaaaaaaaaaaaaaa"]
        })
    );
    let refill = answer_value(
        &mut app,
        command["id"]
            .as_str()
            .unwrap_or_else(|| panic!("delete id")),
        json!({}),
    );
    // The refill is one unscoped page plus both counts for the project:
    // dropping the archived leg of the delete refetch fails this.
    assert_eq!(refill.len(), 3);
    assert_eq!(refill[0]["command"], "recent");
    // The typed line writes an empty `args` object where the raw
    // builder leaves it out; the hub reads both the same.
    assert_eq!(refill[0].get("args"), Some(&json!({})));
    assert_eq!(fanout_projects(&refill[1..]), ["-w"]);
    assert_eq!(archived_projects(&refill), ["-w"]);
}

#[test]
fn a_held_archived_total_is_not_fanned_out_again() {
    let mut app = home_with(80, 24, launch());
    app.on_line(hello());
    // No rows on home: the delete-path refill asks the unscoped page
    // plus both counts for the project.
    let lines = commands(
        app.ask_recent_first(Some("-w"))
            .into_iter()
            .map(|sent| sent.line)
            .collect(),
    );
    assert_eq!(lines.len(), 3);
    let first = line_id(&lines[0]).to_owned();
    let archived = archived_id(&lines);
    let scoped = lines
        .iter()
        .filter(|line| !is_archived(line) && line["args"].get("project").is_some())
        .map(line_id)
        .next()
        .unwrap_or_else(|| panic!("a scoped ask"))
        .to_owned();
    // The scoped ask is refused without storing: its count stays
    // unheld, so only the archived total will be held below.
    assert!(app.on_line(refused(&scoped, "no recent")).is_empty());
    assert_eq!(stored(&app, "-w"), None);
    assert!(
        app.on_line(accepted(&archived, json!({"sessions": [], "total": 1})))
            .is_empty()
    );
    assert_eq!(archived_stored(&app, "-w"), Some(1));
    // The refill introduces the project's rows with no project on home
    // before it: the exited count is asked again while the held
    // archived one is not. With `is_none` flipped the archived ask
    // goes out again.
    let refill = answer_value(
        &mut app,
        &first,
        json!({"sessions": [exited_in("s_bbbbbbbbbbbbbbbb", "b", "/w", "-w")]}),
    );
    assert_eq!(fanout_projects(&refill), ["-w"]);
    assert!(archived_projects(&refill).is_empty());
}

#[test]
fn a_project_listed_only_as_archived_is_asked_for_once_and_shown() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    // `docs/tui.md`, "The session list": a project with only archived
    // sessions has no row, so `archived_projects` names it. One also in
    // the page is asked for once.
    let fanout = answer_value(
        &mut app,
        &recent,
        json!({
            "sessions": [exited_in("s_aaaaaaaaaaaaaaaa", "a", "/w", "-w")],
            "total": 1,
            "archived_projects": ["-gone", "-w"],
        }),
    );
    assert_eq!(fanout_projects(&fanout), ["-w", "-gone"]);
    assert_eq!(archived_projects(&fanout), ["-w", "-gone"]);
    let asked = fanout
        .iter()
        .find(|line| is_archived(line) && line["args"]["project"] == "-gone")
        .map(line_id)
        .unwrap_or_else(|| panic!("an archived ask: {fanout:?}"));
    answer_value(
        &mut app,
        asked,
        json!({
            "sessions": [exited_in("s_bbbbbbbbbbbbbbbb", "b", "/gone", "-gone")],
            "total": 1,
        }),
    );
    assert!(
        app.home
            .sessions
            .sections(None)
            .iter()
            .any(|section| section.project == "-gone")
    );
}

#[test]
fn a_resumed_session_re_asks_the_projects_exited_count() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    // Two exited sessions, and the hub counts both (`docs/tui.md`, "The
    // session list").
    let rows = json!([
        exited_in("s_aaaaaaaaaaaaaaaa", "one", "/w", "-w"),
        exited_in("s_bbbbbbbbbbbbbbbb", "two", "/w", "-w"),
    ]);
    let asks = answer_value(&mut app, &recent, json!({"sessions": rows, "total": 2}));
    let scoped = asks.iter().find(|line| !is_archived(line)).unwrap();
    answer_value(
        &mut app,
        line_id(scoped),
        json!({"sessions": rows, "total": 2}),
    );
    assert_eq!(list_shapes(&app), ["section w", "head 2", "row", "row"]);
    // One is resumed: its live status arrives.
    let sent = commands(app.on_line(status("s_aaaaaaaaaaaaaaaa")));
    let again: Vec<&Value> = sent
        .iter()
        .filter(|line| line["command"] == "recent" && !is_archived(line))
        .collect();
    assert_eq!(
        again.len(),
        1,
        "home drew {:?}, sent {sent:?}",
        list_shapes(&app)
    );
    let rows = json!([exited_in("s_bbbbbbbbbbbbbbbb", "two", "/w", "-w")]);
    answer_value(
        &mut app,
        line_id(again[0]),
        json!({"sessions": rows, "total": 1}),
    );
    assert_eq!(list_shapes(&app), ["section w", "row", "head 1", "row"]);
}

#[test]
fn a_resumed_unloaded_session_re_asks_the_projects_exited_count() {
    let mut app = home_with(80, 24, launch());
    let (_, recent) = linked(&mut app);
    // Three exited sessions: the hub counts all three, but the first page
    // holds two, so the third is unloaded (`docs/tui.md`, "The session list").
    let loaded = json!([
        exited_in("s_aaaaaaaaaaaaaaaa", "one", "/w", "-w"),
        exited_in("s_bbbbbbbbbbbbbbbb", "two", "/w", "-w"),
    ]);
    let asks = answer_value(&mut app, &recent, json!({"sessions": loaded, "total": 3}));
    let scoped = asks.iter().find(|line| !is_archived(line)).unwrap();
    answer_value(
        &mut app,
        line_id(scoped),
        json!({"sessions": loaded, "total": 3}),
    );
    assert_eq!(
        list_shapes(&app),
        ["section w", "head 3", "row", "row", "more 1"]
    );
    // The unloaded one is resumed: its live status arrives, for an id
    // the terminal has never seen.
    let sent = commands(app.on_line(status("s_cccccccccccccccc")));
    let again: Vec<&Value> = sent
        .iter()
        .filter(|line| line["command"] == "recent" && !is_archived(line))
        .collect();
    assert_eq!(
        again.len(),
        1,
        "home drew {:?}, sent {sent:?}",
        list_shapes(&app)
    );
    answer_value(
        &mut app,
        line_id(again[0]),
        json!({"sessions": loaded, "total": 2}),
    );
    assert_eq!(
        list_shapes(&app),
        ["section w", "row", "head 2", "row", "row"]
    );
}
