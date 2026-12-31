//! Tests for `/usage` on the app: its dispatch, keys, clicks and session fold
//! (`docs/tui.md`, "Swapped views").

use std::path::PathBuf;
use std::sync::Arc;

use crate::app::panel::Spot as PanelSpot;
use crate::app::testkit::{
    SESSION, attached, long_turns, now, sent, session_line, session_line_in_turn,
};
use crate::app::{App, Effect, SessionView};
use crate::changed_files_view::{NEEDS_GIT, diff_command, numstat_command, ranked};
use crate::editor::OpenFile;
use crate::keys::{Edit, Key, Mouse, MouseKind};
use crate::link::Line;
use crate::mouse::{Target, TargetId};
use crate::swapped::Spot as ViewSpot;
use contract::HubEventKind;
use contract::SessionId;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::{Value, json};

const OTHER: &str = "s_bbbbbbbbbbbbbbbb";

/// A context Tool results page holding compressed results.
fn tool_results_app(count: usize) -> App {
    let mut app = attached(80, 24);
    for at in 0..count {
        let action = format!("a{at}");
        app.on_line(session_line_in_turn(
            SESSION,
            "tool_call_requested",
            "t_slot",
            json!({"name": "read", "arguments": {"path": format!("file{at}")}}),
            Some(&action),
        ));
        let text = format!("result {at}\n{}", "x".repeat(1_400));
        app.on_line(session_line_in_turn(
            SESSION,
            "tool_call_completed",
            "t_slot",
            json!({"status": "completed", "content": [{"type": "text", "text": text}]}),
            Some(&action),
        ));
    }
    let _ = app.open_session_view(SessionView::Context);
    app.session_views.context.page = crate::context_view::Page::ToolResults;
    app
}

fn drawn_tool_results(app: &App) -> Buffer {
    let area = Rect::new(0, 0, 80, 24);
    let mut buffer = Buffer::empty(area);
    let mut targets = Vec::new();
    crate::swapped::draw(app, area, &mut buffer, &mut targets);
    buffer
}

#[test]
fn a_redraw_of_tool_results_decodes_only_the_results_on_screen() {
    let app = tool_results_app(40);
    crate::context_view::reset_stored_content_decodes();
    let first = drawn_tool_results(&app);
    let counted = crate::context_view::stored_content_decodes();
    assert!(counted > 40, "{counted}");

    crate::context_view::reset_stored_content_decodes();
    let second = drawn_tool_results(&app);
    let shown = crate::context_view::stored_content_decodes();
    assert_eq!(first, second);
    assert!((1..=2).contains(&shown), "{shown}");
    let text: String = second.content.iter().map(|cell| cell.symbol()).collect();
    assert!(text.contains("result 10"));
}

fn assert_git_needed(shown: &str) {
    assert_eq!(shown.matches(NEEDS_GIT).count(), 1, "{shown}");
}

fn home_attached(width: u16, height: u16) -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home({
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
        test_value.panel_cards = vec!["session".to_owned()];
        test_value
    });
    app.attach(SessionId(SESSION.to_owned()));
    app.set_size(width, height);
    app
}

fn usage_line(session: &str, generation: &str, model: &str, turn: Option<&str>) -> Line {
    let payload = json!({
        "generation_id": generation, "model": model,
        "tokens": {"input": 12, "cache_read": 3,
            "cache_write": {"5m": 4}, "output": 5},
        "input_bytes": 0, "cost": 0.25,
    });
    match turn {
        Some(turn) => session_line_in_turn(session, "usage_recorded", turn, payload, Some("a_1")),
        None => session_line(session, "usage_recorded", payload, Some("a_1")),
    }
}

fn turn_started(turn: &str) -> Line {
    session_line_in_turn(
        SESSION,
        "turn_started",
        turn,
        json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": "work"}]}]}),
        Some("a_1"),
    )
}

fn sequenced_turn_started(turn: &str, sequence: u64) -> Line {
    let mut line = turn_started(turn);
    if let Line::Session(envelope) = &mut line {
        envelope.seq = Some(contract::Seq(sequence));
    }
    line
}

fn screen(app: &App, width: u16, height: u16) -> (String, Vec<Target>) {
    let area = Rect::new(0, 0, width, height);
    let mut buffer = Buffer::empty(area);
    let targets = crate::view::render(app, area, &mut buffer, None);
    let text = (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n");
    (text, targets)
}

fn slash_usage(app: &mut App) -> Effect {
    app.on_edit(Edit::Paste("/usage".to_owned()));
    app.on_key(Key::Enter, now())
}

fn open_usage(app: &mut App) {
    assert_eq!(app.open_session_view(SessionView::Usage), Effect::None);
}

fn with_settings_seam(app: &mut App) {
    let seam: Arc<dyn crate::Configure> = Arc::new(crate::configure_fake::Fake::new(Vec::new()));
    app.set_configure(seam);
}

#[test]
fn slash_usage_opens_the_view_and_clears_the_draft() {
    let mut app = attached(80, 24);
    app.on_line(turn_started("t1"));
    app.on_line(usage_line(SESSION, "g1", "model/m", Some("t1")));
    assert_eq!(slash_usage(&mut app), Effect::None);
    assert!(app.session_view_open());
    assert!(app.input().is_empty());
    let shown = screen(&app, 80, 24).0;
    assert!(shown.contains("Usage"));
    assert!(shown.contains("turn 1"));
    assert!(shown.contains("model/m"));
}

#[test]
fn slash_usage_without_a_session_shows_a_notice_and_opens_nothing() {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_size(80, 24);
    assert_eq!(slash_usage(&mut app), Effect::None);
    assert!(!app.session_view_open());
    assert!(screen(&app, 80, 24).0.contains("No session on screen."));
    assert_eq!(app.notices.newest(), Some("No session on screen."));
}

#[test]
fn enter_on_turn_three_closes_usage_with_its_turn_start_at_the_top() {
    let mut app = attached(80, 24);
    for (number, sequence) in (1..=50).zip(0..50) {
        app.on_line(sequenced_turn_started(&format!("t{number}"), sequence));
    }
    let start = app
        .pages()
        .seq_row(&SessionId(SESSION.to_owned()), contract::Seq(2), 0)
        .expect("the third turn start has a conversation row");
    open_usage(&mut app);
    let frame = app.session_view_screen(0).expect("the usage frame");
    let turn_three = frame
        .rows
        .iter()
        .position(|row| row.first().is_some_and(|cell| cell.0.trim() == "turn 3"))
        .expect("the third turn row");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    assert_eq!(
        app.session_view_screen(0).unwrap().list.selected(),
        turn_three
    );

    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert!(!app.session_view_open());
    assert_eq!(app.top(), Some(start));
}

#[test]
fn enter_on_a_non_turn_usage_row_keeps_the_view_open() {
    let mut app = attached(80, 24);
    open_usage(&mut app);

    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert!(app.session_view_open());
}

#[test]
fn clicking_a_usage_turn_row_closes_and_jumps_to_its_turn_start() {
    let mut app = attached(80, 24);
    for (number, sequence) in (1..=50).zip(0..50) {
        app.on_line(sequenced_turn_started(&format!("t{number}"), sequence));
    }
    let start = app
        .pages()
        .seq_row(&SessionId(SESSION.to_owned()), contract::Seq(2), 0)
        .expect("the third turn start has a conversation row");
    open_usage(&mut app);
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    let turn_three = app
        .session_view_screen(0)
        .expect("the usage frame")
        .list
        .selected();
    let (_, targets) = screen(&app, 80, 24);
    let click_target = targets
        .iter()
        .find(|target| target.id == TargetId::View(ViewSpot::Row(turn_three)))
        .expect("the selected turn row has a rendered click target");

    assert_eq!(app.on_click(click_target.id), Effect::None);
    assert!(!app.session_view_open());
    assert_eq!(app.top(), Some(start));
}

#[test]
fn escape_closes_the_usage_view_and_returns_to_the_conversation() {
    let mut app = attached(80, 24);
    open_usage(&mut app);
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(!app.session_view_open());
    assert!(!screen(&app, 80, 24).0.contains("Usage"));
}

#[test]
fn control_c_reaches_the_quit_flow_without_closing_the_view() {
    let mut app = attached(80, 24);
    open_usage(&mut app);
    assert_eq!(app.on_key(Key::CtrlC, now()), Effect::None);
    assert!(app.hint());
    assert!(app.session_view_open());
    assert!(screen(&app, 80, 24).0.contains("Usage"));
}

#[test]
fn an_input_only_action_does_not_run_in_the_open_view() {
    let mut app = attached(80, 24);
    open_usage(&mut app);
    let stroke = crate::stroke::Stroke::parse("ctrl+n").expect("valid stroke");
    app.on_press(stroke, now());
    assert!(app.session_view_open());
    assert_eq!(app.session(), Some(&SessionId(SESSION.to_owned())));
    assert!(screen(&app, 80, 24).0.contains("Usage"));
}

#[test]
fn escape_in_the_quit_question_does_not_close_the_view() {
    let mut app = home_attached(80, 24);
    app.on_line(session_line(
        OTHER,
        "session_status",
        json!({
            "name": "other", "workspace": "/w", "project": "-w", "state": "streaming",
            "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2}, "cost": 0.0, "subscription_cost": 0.0},
            "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
        }),
        Some("a_1"),
    ));
    open_usage(&mut app);
    assert_eq!(app.quit(), Effect::None);
    assert!(app.quit_open());
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(!app.quit_open());
    assert!(app.session_view_open());
    assert!(screen(&app, 80, 24).0.contains("Usage"));
}

#[test]
fn down_and_pages_move_the_list_and_page_down_stops_at_the_last_row() {
    let mut app = attached(80, 24);
    for at in 0..30u64 {
        app.on_line(sequenced_turn_started(&format!("t{at}"), at));
        app.on_line(usage_line(
            SESSION,
            &format!("g{at}"),
            &format!("model/{at:02}"),
            None,
        ));
    }
    open_usage(&mut app);
    let frame = app.session_view_screen(0).unwrap();
    let turn_rows = frame
        .rows
        .iter()
        .enumerate()
        .filter_map(|(at, row)| {
            row.first()
                .is_some_and(|cell| cell.0.trim().starts_with("turn "))
                .then_some(at)
        })
        .collect::<Vec<_>>();
    let first = *turn_rows.first().expect("turn rows");
    let last = *turn_rows.last().expect("turn rows");
    app.on_key(Key::Down, now());
    assert_eq!(app.session_view_screen(0).unwrap().list.selected(), first);
    app.on_key(Key::PageDown, now());
    let selected = app.session_view_screen(0).unwrap().list.selected();
    assert!(selected > first && turn_rows.contains(&selected));
    let before = app.session_view_screen(0).unwrap();
    let page = crate::swapped::rows_height(&before, app.conversation_height())
        .saturating_sub(1)
        .max(1);
    let remaining = last.saturating_sub(before.list.selected());
    let pages_past_end = remaining.div_ceil(page).saturating_add(2);
    for _ in 0..pages_past_end {
        app.on_key(Key::PageDown, now());
    }
    let frame = app.session_view_screen(0).unwrap();
    assert_eq!(frame.list.selected(), last);
    app.on_key(Key::PageDown, now());
    assert_eq!(app.session_view_screen(0).unwrap().list.selected(), last);
    assert!(screen(&app, 80, 24).0.contains("Usage"));
}

#[test]
fn page_keys_keep_usage_selection_on_turn_rows() {
    let mut app = attached(80, 24);
    for at in 0..30u64 {
        app.on_line(sequenced_turn_started(&format!("t{at}"), at));
        app.on_line(usage_line(
            SESSION,
            &format!("g{at}"),
            &format!("model/{at:02}"),
            None,
        ));
    }
    open_usage(&mut app);

    let frame = app.session_view_screen(0).expect("the usage frame");
    let turn_rows = frame
        .rows
        .iter()
        .enumerate()
        .filter_map(|(at, row)| {
            row.first()
                .is_some_and(|cell| cell.0.trim().starts_with("turn "))
                .then_some(at)
        })
        .collect::<Vec<_>>();
    let last = *turn_rows.last().expect("turn rows");
    let page = crate::swapped::rows_height(&frame, app.conversation_height())
        .saturating_sub(1)
        .max(1);
    let plain_page_up = frame.list.selected().saturating_sub(page);
    assert!(!turn_rows.contains(&plain_page_up));

    app.on_key(Key::PageUp, now());
    assert!(
        turn_rows.contains(&app.session_view_screen(0).unwrap().list.selected()),
        "PageUp settles on a turn row"
    );

    for _ in 1..turn_rows.len() {
        app.on_key(Key::Down, now());
    }
    assert_eq!(app.session_view_screen(0).unwrap().list.selected(), last);
    let plain_page_down = last
        .saturating_add(page)
        .min(frame.rows.len().saturating_sub(1));
    assert!(!turn_rows.contains(&plain_page_down));

    app.on_key(Key::PageDown, now());
    assert!(
        turn_rows.contains(&app.session_view_screen(0).unwrap().list.selected()),
        "PageDown settles on a turn row"
    );
    assert!(screen(&app, 80, 24).0.contains("Usage"));
}

#[test]
fn a_footer_esc_click_closes_the_view() {
    let mut app = attached(80, 24);
    open_usage(&mut app);
    let (shown, targets) = screen(&app, 80, 24);
    assert!(shown.contains("Usage"));
    assert!(
        targets
            .iter()
            .any(|target| target.id == TargetId::View(ViewSpot::Esc))
    );
    assert_eq!(app.on_click(TargetId::View(ViewSpot::Esc)), Effect::None);
    assert!(!app.session_view_open());
    assert!(!screen(&app, 80, 24).0.contains("Usage"));
}

#[test]
fn clicking_a_non_turn_usage_row_does_not_focus_it() {
    let mut app = attached(80, 24);
    app.on_line(usage_line(SESSION, "g1", "model/m", None));
    open_usage(&mut app);
    let (_, targets) = screen(&app, 80, 24);
    assert!(
        targets
            .iter()
            .any(|target| { target.id == TargetId::View(ViewSpot::Row(1)) })
    );
    app.on_click(TargetId::View(ViewSpot::Row(1)));
    assert_eq!(
        app.session_view_screen(80).unwrap().list.selected(),
        usize::MAX
    );
    assert!(app.session_view_open());
    assert!(screen(&app, 80, 24).0.contains("model/m"));
}

#[test]
fn editing_a_draft_does_not_pass_through_the_open_view() {
    let mut app = attached(80, 24);
    app.on_edit(Edit::Paste("keep this draft".to_owned()));
    open_usage(&mut app);
    app.on_key(Key::Char('x'), now());
    assert_eq!(app.input().expand(), "keep this draft");
    assert!(screen(&app, 80, 24).0.contains("Usage"));
}

#[test]
fn opening_usage_closes_an_open_settings_view() {
    let mut app = attached(80, 24);
    with_settings_seam(&mut app);
    app.open_config_view(crate::app::ConfigView::Settings);
    assert!(app.config_view_open());
    assert!(screen(&app, 80, 24).0.contains("Settings"));
    open_usage(&mut app);
    assert!(!app.config_view_open());
    assert!(app.session_view_open());
    assert!(screen(&app, 80, 24).0.contains("Usage"));
}

#[test]
fn opening_usage_closes_the_model_picker() {
    let mut app = attached(80, 24);
    app.open_model_picker(crate::model_picker::Mode::Choose);
    assert!(app.model_picker_open());
    open_usage(&mut app);
    assert!(!app.model_picker_open());
    assert!(app.session_view_open());
    assert!(screen(&app, 80, 24).0.contains("Usage"));
}

#[test]
fn opening_the_model_picker_closes_usage() {
    let mut app = attached(80, 24);
    open_usage(&mut app);
    app.open_model_picker(crate::model_picker::Mode::Choose);
    assert!(!app.session_view_open());
    assert!(app.model_picker_open());
}

#[test]
fn opening_settings_closes_usage() {
    let mut app = attached(80, 24);
    with_settings_seam(&mut app);
    open_usage(&mut app);
    app.open_config_view(crate::app::ConfigView::Settings);
    assert!(!app.session_view_open());
    assert!(app.config_view_open());
    assert!(screen(&app, 80, 24).0.contains("Settings"));
}

#[test]
fn going_home_closes_the_view_and_clears_its_fold() {
    let mut app = attached(80, 24);
    app.on_line(usage_line(SESSION, "g1", "model/m", None));
    open_usage(&mut app);
    app.go_home();
    assert!(!app.session_view_open());
    assert!(!screen(&app, 80, 24).0.contains("Usage"));
    app.attach(SessionId(SESSION.to_owned()));
    open_usage(&mut app);
    assert!(screen(&app, 80, 24).0.contains("No model calls yet."));
}

#[test]
fn a_usage_line_from_another_session_is_not_folded() {
    let mut app = attached(80, 24);
    app.on_line(usage_line(OTHER, "g1", "model/other", None));
    open_usage(&mut app);
    assert!(screen(&app, 80, 24).0.contains("No model calls yet."));
}

#[test]
fn a_session_card_spend_click_opens_usage_and_keeps_the_draft() {
    let mut app = home_attached(160, 40);
    app.on_line(session_line(
        SESSION,
        "session_status",
        json!({
            "name": "work", "workspace": "/w", "project": "-w", "state": "idle",
            "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2}, "cost": 1.25, "subscription_cost": 0.0},
            "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
        }),
        Some("a_1"),
    ));
    app.on_edit(Edit::Paste("keep this draft".to_owned()));
    let (shown, targets) = screen(&app, 160, 40);
    // The cost row reads dim `cost` with its figure right-aligned.
    assert!(shown.contains("$1.25"));
    assert!(targets.iter().any(|target| {
        target.id == TargetId::Panel(PanelSpot::Usage)
            && shown
                .lines()
                .nth(usize::from(target.rect.y))
                .is_some_and(|line| line.contains("cost") && line.contains("$1.25"))
    }));
    assert_eq!(
        app.on_click(TargetId::Panel(PanelSpot::Usage)),
        Effect::None
    );
    assert!(app.session_view_open());
    assert_eq!(app.input().expand(), "keep this draft");
    assert!(screen(&app, 160, 40).0.contains("Usage"));
}

#[test]
fn a_panel_click_closes_the_keymap_and_routes_the_next_key_to_usage() {
    let mut app = home_attached(160, 40);
    app.on_line(usage_line(SESSION, "g1", "model/m", None));
    app.on_line(turn_started("t1"));
    app.on_line(session_line(
        SESSION,
        "session_status",
        json!({
            "name": "work", "workspace": "/w", "project": "-w", "state": "idle",
            "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2}, "cost": 1.25, "subscription_cost": 0.0},
            "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
        }),
        Some("a_1"),
    ));
    app.on_key(Key::F1, now());
    assert!(app.keymap_top().is_some());
    let (_, targets) = screen(&app, 160, 40);
    assert!(
        targets
            .iter()
            .any(|target| target.id == TargetId::Panel(PanelSpot::Usage))
    );
    app.on_click(TargetId::Panel(PanelSpot::Usage));
    assert_eq!(app.keymap_top(), None);
    assert!(screen(&app, 160, 40).0.contains("Usage"));
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    assert_eq!(app.session_view_screen(0).unwrap().list.selected(), 3);
    assert!(screen(&app, 160, 40).0.contains("Usage"));
}

#[test]
fn the_narrow_status_line_spend_segment_opens_usage() {
    let mut app = home_attached(100, 30);
    app.on_line(session_line(
        SESSION,
        "session_status",
        json!({
            "name": "work", "workspace": "/w", "project": "-w", "state": "idle",
            "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2}, "cost": 1.25, "subscription_cost": 0.0},
            "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
        }),
        Some("a_1"),
    ));
    app.on_edit(Edit::Paste("keep this draft".to_owned()));
    let (_, targets) = screen(&app, 100, 30);
    assert!(
        targets
            .iter()
            .any(|target| { target.id == TargetId::Panel(PanelSpot::Usage) })
    );
    app.on_click(TargetId::Panel(PanelSpot::Usage));
    assert!(app.session_view_open());
    assert_eq!(app.input().expand(), "keep this draft");
    assert!(screen(&app, 100, 30).0.contains("Usage"));
}

#[test]
fn an_open_usage_view_hides_the_input_cursor() {
    let mut app = attached(80, 24);
    app.on_edit(Edit::Paste("draft".to_owned()));
    let area = Rect::new(0, 0, 80, 24);
    assert!(crate::view::cursor(&app, area).is_some());
    open_usage(&mut app);
    assert_eq!(crate::view::cursor(&app, area), None);
    assert!(screen(&app, 80, 24).0.contains("Usage"));
}

const DELEGATE: &str = "s_cccccccccccccccc";

fn job_started_line(job: &str, description: &str) -> Line {
    session_line(
        SESSION,
        "job_started",
        json!({"job_id": job, "description": description, "output_path": "/tmp/out"}),
        Some("a_1"),
    )
}

fn delegate_started_line(job: &str, delegate: &str, model: &str) -> Line {
    session_line(
        SESSION,
        "delegate_started",
        json!({"job_id": job, "delegate_session_id": delegate,
            "harness": "fiber", "model": model, "workspace": "/w"}),
        Some("a_1"),
    )
}

fn delegated_usage_line(origin: &str, generation: &str, model: &str) -> Line {
    session_line(
        SESSION,
        "usage_recorded",
        json!({
            "generation_id": generation, "model": model,
            "tokens": {"input": 12, "cache_read": 0,
                "cache_write": {"5m": 0}, "output": 5},
            "input_bytes": 0, "cost": 0.25, "origin_session_id": origin,
        }),
        Some("a_1"),
    )
}

#[test]
fn a_job_started_line_labels_its_delegate_with_the_job_description() {
    let mut app = attached(100, 40);
    app.on_line(job_started_line("j_1", "review the diff"));
    app.on_line(delegate_started_line("j_1", DELEGATE, "model/d"));
    app.on_line(delegated_usage_line(DELEGATE, "g1", "model/d"));
    open_usage(&mut app);
    let shown = screen(&app, 100, 40).0;
    assert!(
        shown
            .lines()
            .any(|line| line.contains("◆ review the diff") && line.contains('…')),
        "{shown}"
    );
    assert!(!shown.contains("◆ j_1"), "{shown}");
}

#[test]
fn a_delegate_started_line_adds_a_delegate_row_for_its_calls() {
    let mut app = attached(100, 40);
    app.on_line(delegate_started_line("j_2", DELEGATE, "model/d"));
    app.on_line(delegated_usage_line(DELEGATE, "g1", "model/d"));
    open_usage(&mut app);
    let shown = screen(&app, 100, 40).0;
    assert!(shown.contains("◆ j_2 · model/d"), "{shown}");
    assert!(!shown.contains(&format!("session {DELEGATE}")), "{shown}");
}

fn context_preamble() -> Line {
    context_preamble_for(SESSION, 100)
}

fn context_preamble_for(session: &str, window: u64) -> Line {
    session_line(
        session,
        "preamble_built",
        json!({
            "reason": "start", "model": "model/m", "context_window": window,
            "trigger_at": 80, "system_prompt": "sys",
            "tools": [{"name": "read", "registered_by": "builtin", "deferred": false,
                "definition": {"a": 1}}],
            "tool_choice": "auto", "cache_lifetime": "5m",
        }),
        Some("a_1"),
    )
}

fn context_status(tokens: u64, window: u64) -> Line {
    context_status_for(SESSION, tokens, window)
}

fn context_status_for(session: &str, tokens: u64, window: u64) -> Line {
    session_line(
        session,
        "session_status",
        json!({
            "name": "work", "workspace": "/w", "project": "-w", "state": "idle",
            "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 0}, "cost": 0.0, "subscription_cost": 0.0},
            "model": "model/m", "delegates": 0, "jobs": 0, "clients": 0,
            "context": {"tokens": tokens, "window": window},
        }),
        Some("a_1"),
    )
}

fn context_request_started() -> Line {
    session_line(SESSION, "assistant_message_started", json!({}), Some("a_1"))
}

fn context_usage(input_media: Option<bool>) -> Line {
    let mut payload = json!({
        "generation_id": "g_context", "model": "model/m",
        "tokens": {"input": 10, "cache_read": 0, "cache_write": {}, "output": 0},
        "input_bytes": 10, "cost": 0.0,
    });
    if let Some(input_media) = input_media {
        payload["input_media"] = json!(input_media);
    }
    session_line(SESSION, "usage_recorded", payload, Some("a_1"))
}

fn context_tool(name: &str, result: &str) -> [Line; 2] {
    context_tool_for(SESSION, name, result)
}

fn context_tool_for(session: &str, name: &str, result: &str) -> [Line; 2] {
    [
        session_line(
            session,
            "tool_call_requested",
            json!({"name": name, "arguments": {}}),
            Some("a_1"),
        ),
        session_line(
            session,
            "tool_call_completed",
            json!({"status": "completed", "content": [{"type": "text", "text": result}]}),
            Some("a_1"),
        ),
    ]
}

fn context_compaction() -> Line {
    session_line(
        SESSION,
        "compaction_completed",
        json!({"outcome": "completed"}),
        Some("a_1"),
    )
}

fn open_context(app: &mut App) {
    assert_eq!(app.open_session_view(SessionView::Context), Effect::None);
}

fn slash_context(app: &mut App) -> Effect {
    app.on_edit(Edit::Paste("/context".to_owned()));
    app.on_key(Key::Enter, now())
}

#[test]
fn slash_context_opens_the_view_and_clears_the_draft() {
    let mut app = attached(80, 24);
    app.on_line(context_preamble());
    app.on_line(context_status(50, 100));
    assert_eq!(slash_context(&mut app), Effect::None);
    assert!(app.session_view_open());
    assert!(app.input().is_empty());
    let shown = screen(&app, 80, 24).0;
    assert!(shown.contains("Context"), "{shown}");
    assert!(
        shown.contains("50 tokens · 50% of the 100 window"),
        "{shown}"
    );
    let frame = app.session_view_screen(0).unwrap();
    assert_eq!(frame.footer, "↑↓/PgUp/PgDn move · Esc close");
    assert_eq!(frame.list.selected(), usize::MAX);
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(!app.session_view_open());
}

#[test]
fn context_folds_the_preamble_rate_total_compaction_and_tool_results() {
    let mut app = attached(100, 40);
    app.on_line(context_preamble());
    app.on_line(context_status(50, 100));
    app.on_line(context_request_started());
    app.on_line(context_usage(None));
    for line in context_tool("read", "12345") {
        app.on_line(line);
    }
    open_context(&mut app);
    let shown = screen(&app, 100, 40).0;
    for expected in [
        "50 tokens · 50% of the 100 window · automatic compaction at 80",
        "■ system prompt",
        "~3 6%",
        "■ tool definitions",
        "~7 14%",
        "■ tool results",
        "~5 10%",
        "■ messages",
        "~35 70%",
        "compactio",
        "read  ~5 tokens",
    ] {
        assert!(shown.contains(expected), "missing {expected:?} in {shown}");
    }
    let zero_width = app.session_view_screen(0).unwrap();
    let wide = app.session_view_screen(80).unwrap();
    assert_eq!(zero_width.rows.len(), wide.rows.len());
}

#[test]
fn entering_system_prompt_opens_its_exact_text_and_escape_returns_to_context() {
    let mut app = attached(80, 24);
    let prompt = "System prompt: keep this text exact.\nSecond line, including punctuation.";
    app.on_line(session_line(
        SESSION,
        "preamble_built",
        json!({"reason": "start", "model": "model/m", "context_window": 100,
            "trigger_at": 80, "system_prompt": prompt, "tools": []}),
        Some("a_1"),
    ));
    app.on_line(context_request_started());
    app.on_line(context_usage(None));
    app.on_line(context_status(50, 100));
    open_context(&mut app);

    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    let frame = app.session_view_screen(80).expect("context page");
    assert_eq!(frame.title, "System prompt");
    assert_eq!(frame.footer, "↑↓/PgUp/PgDn scroll · Esc back");
    let shown = screen(&app, 80, 24).0;
    assert!(
        shown.contains("System prompt: keep this text exact."),
        "{shown}"
    );
    assert!(
        shown.contains("Second line, including punctuation."),
        "{shown}"
    );

    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert_eq!(app.session_view_screen(80).unwrap().title, "Context");
    assert!(app.session_view_open());
}

#[test]
fn tool_definitions_group_by_registered_owner_and_sort_by_definition_size() {
    let mut app = attached(100, 40);
    let tools = json!([
        {"name": "same_first", "registered_by": "builtin", "deferred": false,
            "definition": {"type": "string"}},
        {"name": "large", "registered_by": "builtin", "deferred": false,
            "definition": {"description": "a longer definition", "type": "object"}},
        {"name": "same_second", "registered_by": "builtin", "deferred": true,
            "definition": {"type": "string"}},
        {"name": "mcp__fs__read", "registered_by": "fs", "deferred": false,
            "definition": {"type": "string"}},
        {"name": "lint_check", "registered_by": "lint", "deferred": false,
            "definition": {"type": "object"}},
        {"name": "mcp__not_fs__read", "registered_by": "fs", "deferred": false,
            "definition": {"type": "string"}},
        {"name": "unknown_missing", "deferred": false,
            "definition": {"type": "string"}},
        {"name": "unknown_empty", "registered_by": "", "deferred": false,
            "definition": {"type": "string"}}
    ]);
    app.on_line(session_line(
        SESSION,
        "preamble_built",
        json!({"reason": "start", "model": "model/m", "context_window": 100,
            "trigger_at": 80, "system_prompt": "prompt", "tools": tools}),
        Some("a_1"),
    ));
    app.on_line(context_request_started());
    app.on_line(context_usage(None));
    app.on_line(context_status(50, 100));
    open_context(&mut app);
    assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);

    let frame = app.session_view_screen(100).expect("tool definitions page");
    assert_eq!(frame.title, "Tool definitions");
    assert_eq!(
        frame.footer,
        "↑↓/PgUp/PgDn move · Enter/Space open · Esc back"
    );
    let shown = screen(&app, 100, 40).0;
    for heading in [
        "Built-in",
        "MCP · fs",
        "Extension · lint",
        "Extension · fs",
        "Unknown",
    ] {
        assert!(shown.contains(heading), "missing {heading:?} in {shown}");
    }
    let row = |name: &str| {
        shown
            .lines()
            .position(|line| line.contains(name))
            .expect(name)
    };
    assert!(row("large") < row("same_first"), "{shown}");
    assert!(row("same_first") < row("same_second"), "{shown}");
    assert!(row("same_second") < row("mcp__fs__read"), "{shown}");
    assert!(shown.contains("deferred"), "{shown}");
    assert!(row("unknown_missing") < row("unknown_empty"), "{shown}");
}

#[test]
fn enter_on_a_tool_definition_opens_pretty_json_and_escape_returns_one_page() {
    let mut app = attached(100, 40);
    app.on_line(session_line(
        SESSION,
        "preamble_built",
        json!({"reason": "start", "model": "model/m", "context_window": 100,
        "trigger_at": 80, "system_prompt": "prompt", "tools": [
            {"name": "read_file", "registered_by": "builtin", "deferred": false,
                "definition": {"type": "object", "required": ["path"],
                    "properties": {"path": {"type": "string"}}}}
        ]}),
        Some("a_1"),
    ));
    app.on_line(context_request_started());
    app.on_line(context_usage(None));
    app.on_line(context_status(50, 100));
    open_context(&mut app);
    app.on_key(Key::Down, now());
    app.on_key(Key::Enter, now());
    assert_eq!(
        app.session_view_screen(100).unwrap().title,
        "Tool definitions"
    );

    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    let frame = app.session_view_screen(100).expect("definition page");
    assert!(frame.title.contains("read_file"), "{}", frame.title);
    assert_eq!(frame.footer, "↑↓/PgUp/PgDn scroll · Esc back");
    let shown = screen(&app, 100, 40).0;
    assert!(shown.contains("\"type\": \"object\""), "{shown}");
    assert!(shown.contains("\"required\": ["), "{shown}");
    assert!(shown.contains("\"path\": {"), "{shown}");

    app.on_key(Key::Esc, now());
    assert_eq!(
        app.session_view_screen(100).unwrap().title,
        "Tool definitions"
    );
    app.on_key(Key::Esc, now());
    assert_eq!(app.session_view_screen(100).unwrap().title, "Context");
}

#[test]
fn clicking_tool_definitions_category_opens_the_definitions_page() {
    let mut app = attached(100, 40);
    app.on_line(context_preamble());
    app.on_line(context_request_started());
    app.on_line(context_usage(None));
    app.on_line(context_status(50, 100));
    open_context(&mut app);
    let frame = app.session_view_screen(100).unwrap();
    let row = frame
        .rows
        .iter()
        .position(|row| {
            row.iter()
                .map(|(text, _, _)| text.as_str())
                .collect::<String>()
                .contains("tool definitions")
        })
        .expect("tool definitions row");
    let (_, targets) = screen(&app, 100, 40);
    assert!(
        targets
            .iter()
            .any(|target| { target.id == TargetId::View(ViewSpot::Row(row)) })
    );
    app.on_click(TargetId::View(ViewSpot::Row(row)));
    assert_eq!(
        app.session_view_screen(100).unwrap().title,
        "Tool definitions"
    );
}

#[test]
fn clicking_tool_results_category_opens_the_results_page() {
    let mut app = attached(100, 40);
    app.on_line(context_preamble());
    app.on_line(context_request_started());
    app.on_line(context_usage(None));
    app.on_line(context_status(50, 100));
    open_context(&mut app);
    let frame = app.session_view_screen(100).unwrap();
    let results = frame
        .rows
        .iter()
        .position(|row| {
            row.iter()
                .map(|(text, _, _)| text.as_str())
                .collect::<String>()
                .contains("tool results")
        })
        .expect("tool results row");

    app.on_click(TargetId::View(ViewSpot::Row(results)));

    assert_eq!(app.session_view_screen(100).unwrap().title, "Tool results");
}

#[test]
fn enter_on_the_largest_result_closes_context_and_shows_its_call() {
    let mut app = attached(100, 24);
    app.on_line(context_preamble());
    app.on_line(context_request_started());
    app.on_line(context_usage(None));
    app.on_line(context_status(50, 100));
    let mut seq = 1;
    long_turns(&mut app, &mut seq, 15);
    let action = "a_context_result";
    let turn = "t_context_result";
    app.on_line(turn_started(turn));
    app.on_line(session_line_in_turn(
        SESSION,
        "tool_call_requested",
        turn,
        json!({"name": "read", "arguments": {}}),
        Some(action),
    ));
    app.on_line(session_line_in_turn(
        SESSION,
        "tool_call_completed",
        turn,
        json!({"status": "completed", "content": [{"type": "text", "text": "result output"}]}),
        Some(action),
    ));
    app.jump(0);
    let call = TargetId::Line(crate::app::Target::Call(crate::turn::target_id(action)));
    let call_rows: Vec<_> = app
        .pages()
        .focus_items()
        .into_iter()
        .filter_map(|(row, _, target)| (target == call).then_some(row))
        .collect();
    assert!(call_rows.is_empty());
    assert!(
        !screen(&app, 100, 24)
            .1
            .iter()
            .any(|target| target.id == call)
    );

    open_context(&mut app);
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    let frame = app.session_view_screen(100).unwrap();
    let selected = frame.list.selected();
    let selected_text = frame.rows[selected]
        .iter()
        .map(|(text, _, _)| text.as_str())
        .collect::<String>();
    assert!(selected_text.contains("read"), "{selected_text:?}");
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);

    assert!(!app.session_view_open());
    let (shown, targets) = screen(&app, 100, 24);
    assert!(targets.iter().any(|target| target.id == call), "{shown}");
}

#[test]
fn a_tool_result_header_below_a_wrapped_result_opens_its_call() {
    let mut app = attached(100, 24);
    app.on_line(context_preamble());
    app.on_line(context_request_started());
    app.on_line(context_usage(None));
    app.on_line(context_status(50, 100));
    let turn = "t_context_result";
    app.on_line(turn_started(turn));
    for (action, text) in [
        ("a_wrapped", "word ".repeat(60)),
        ("a_below", "short".to_owned()),
    ] {
        app.on_line(session_line_in_turn(
            SESSION,
            "tool_call_requested",
            turn,
            json!({"name": "read", "arguments": {"path": action}}),
            Some(action),
        ));
        app.on_line(session_line_in_turn(
            SESSION,
            "tool_call_completed",
            turn,
            json!({"status": "completed", "content": [{"type": "text", "text": text}]}),
            Some(action),
        ));
    }
    open_context(&mut app);
    app.on_key(Key::Down, now());
    app.on_key(Key::Down, now());
    app.on_key(Key::Enter, now());
    assert_eq!(app.session_view_screen(100).unwrap().title, "Tool results");

    app.on_key(Key::Down, now());
    let frame = app.session_view_screen(100).unwrap();
    let selected = frame.list.selected();
    let header = frame.rows[selected]
        .iter()
        .map(|(text, _, _)| text.as_str())
        .collect::<String>();
    assert!(header.contains("a_below"), "{header:?}");
    // The first result wraps onto several rows above the second header.
    assert!(selected > 2, "{selected}");
    let (shown, targets) = screen(&app, 100, 24);
    assert!(
        targets
            .iter()
            .any(|target| target.id == TargetId::View(ViewSpot::Row(selected))),
        "{shown}"
    );
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);

    assert!(!app.session_view_open());
    let call = TargetId::Line(crate::app::Target::Call(crate::turn::target_id("a_below")));
    let (shown, targets) = screen(&app, 100, 24);
    assert!(targets.iter().any(|target| target.id == call), "{shown}");
}

#[test]
fn context_selection_moves_only_over_actionable_categories() {
    let mut app = attached(100, 40);
    app.on_line(context_preamble());
    app.on_line(context_request_started());
    app.on_line(context_usage(None));
    app.on_line(context_status(50, 100));
    open_context(&mut app);
    let frame = app.session_view_screen(100).unwrap();
    let row_for = |name: &str| {
        frame
            .rows
            .iter()
            .position(|row| {
                row.iter()
                    .map(|(text, _, _)| text.as_str())
                    .collect::<String>()
                    .contains(name)
            })
            .expect("context category row")
    };
    let prompt = row_for("system prompt");
    let definitions = row_for("tool definitions");
    let results = row_for("tool results");
    let messages = row_for("messages");
    assert_eq!(frame.list.selected(), prompt);
    for next in [definitions, results, prompt] {
        app.on_key(Key::Down, now());
        assert_eq!(app.session_view_screen(100).unwrap().list.selected(), next);
    }
    app.on_click(TargetId::View(ViewSpot::Row(messages)));
    assert_eq!(
        app.session_view_screen(100).unwrap().list.selected(),
        prompt
    );
}

#[test]
fn context_page_keys_rest_on_action_rows_and_other_keys_keep_their_selection() {
    let mut app = attached(80, 24);
    open_context(&mut app);
    assert_eq!(
        app.session_view_screen(0).unwrap().list.selected(),
        usize::MAX
    );

    // The view opened before its data, so its default selection stays on
    // the non-actionable total row as the categories arrive. The frame
    // reports that focus as blurred until a key settles onto an action.
    for line in [
        context_preamble(),
        context_request_started(),
        context_usage(None),
        context_status(50, 100),
    ] {
        app.on_line(line);
    }
    let frame = app.session_view_screen(0).unwrap();
    let takes: Vec<_> = frame
        .rows
        .iter()
        .enumerate()
        .filter_map(|(at, row)| {
            row.iter()
                .any(|(_, spot, _)| matches!(spot, Some(ViewSpot::Row(_))))
                .then_some(at)
        })
        .collect();
    assert!(!takes.is_empty());
    assert!(!takes.contains(&frame.list.selected()));

    let where_key_over_left_selection = frame.list.selected();
    app.on_key(Key::Char('x'), now());
    assert_eq!(
        app.session_view_screen(0).unwrap().list.selected(),
        where_key_over_left_selection,
        "a non-page key does not call rest_on"
    );

    app.on_key(Key::PageUp, now());
    assert_eq!(
        app.session_view_screen(0).unwrap().list.selected(),
        takes[0],
        "PageUp settles on the first action row"
    );
    app.on_key(Key::PageDown, now());
    assert_eq!(
        app.session_view_screen(0).unwrap().list.selected(),
        *takes.last().expect("an action row"),
        "PageDown settles on the last action row"
    );
}

#[test]
fn a_request_with_input_media_keeps_result_sizes_in_bytes() {
    let mut app = attached(100, 40);
    app.on_line(context_preamble());
    app.on_line(context_request_started());
    app.on_line(context_usage(Some(true)));
    app.on_line(context_status(50, 100));
    for line in context_tool("read", "12345") {
        app.on_line(line);
    }
    open_context(&mut app);
    let shown = screen(&app, 100, 40).0;
    assert!(
        shown.contains("Breakdown after a request without images."),
        "{shown}"
    );
    assert!(shown.contains("read  5 bytes"), "{shown}");
    assert!(!shown.contains("system prompt  3 tokens"), "{shown}");
}

#[test]
fn a_fork_counts_its_own_results_and_completed_compaction_clears_them() {
    let mut app = attached(100, 40);
    app.on_line(session_line(
        SESSION,
        "session_started",
        json!({"workspace": "/w", "variables": {},
            "forked_from": {"session_id": "s_parent", "seq": 8}}),
        Some("a_1"),
    ));
    app.on_line(context_preamble());
    app.on_line(context_request_started());
    app.on_line(context_usage(None));
    app.on_line(context_status(100, 100));
    for line in context_tool("read", "12345") {
        app.on_line(line);
    }
    for line in context_tool("write", "1234567") {
        app.on_line(line);
    }
    open_context(&mut app);
    let shown = screen(&app, 100, 40).0;
    assert!(shown.contains("■ tool results"), "{shown}");
    assert!(shown.contains("~12 12%"), "{shown}");
    assert!(shown.contains("■ messages"), "{shown}");
    assert!(shown.contains("~78 78%"), "{shown}");
    assert!(
        shown.contains("history before the fork counts under messages"),
        "{shown}"
    );
    assert!(shown.contains("read  ~5 tokens"), "{shown}");
    assert!(shown.contains("write  ~7 tokens"), "{shown}");
    assert!(!shown.contains("ancestor"), "{shown}");
    app.on_line(context_compaction());
    let after = screen(&app, 100, 40).0;
    assert!(after.contains("■ tool results"), "{after}");
    assert!(after.contains("~0 0%"), "{after}");
    assert!(after.contains("none since the last compaction"), "{after}");
}

/// A session that continues another log without a `preamble_built` of its
/// own, as after a move, a rewind or a fork (see #3756): the total comes
/// from its `session_status`, the window from the one that status reports,
/// and the unknown compaction point draws no marker and no off row.
#[test]
fn context_without_an_own_preamble_uses_the_reported_window() {
    let mut app = attached(100, 40);
    app.on_line(context_status(50, 200));
    open_context(&mut app);
    let shown = screen(&app, 100, 40).0;
    assert!(
        shown.contains("50 tokens · 25% of the 200 window"),
        "{shown}"
    );
    assert!(
        !shown.contains("The context shows after the session's first request."),
        "{shown}"
    );
    assert!(!shown.contains("automatic compaction"), "{shown}");
    assert!(shown.contains("none since the last compaction"), "{shown}");
    // A later preamble of its own replaces the inherited window and the
    // unknown compaction point.
    app.on_line(context_preamble());
    let after = screen(&app, 100, 40).0;
    assert!(
        after.contains("50 tokens · 50% of the 100 window · automatic compaction at 80"),
        "{after}"
    );
}

/// A rewound child keeps the total and window from its own status but
/// cannot reuse the parent's preamble sizes or tool results (see #3756).
#[test]
fn rewound_context_does_not_reuse_parent_preamble_sizes() {
    let mut app = attached(100, 40);
    app.on_line(context_preamble());
    app.on_line(context_request_started());
    app.on_line(context_usage(None));
    app.on_line(context_status(50, 100));
    for line in context_tool("read", "parent result") {
        app.on_line(line);
    }
    open_context(&mut app);
    let parent_view = screen(&app, 100, 40).0;
    assert!(parent_view.contains("system prompt"), "{parent_view}");
    assert!(parent_view.contains("tool definitions"), "{parent_view}");
    assert!(parent_view.contains("tool results"), "{parent_view}");
    assert!(parent_view.contains("read"), "{parent_view}");

    app.attach(SessionId(OTHER.to_owned()));
    app.on_line(session_line(
        OTHER,
        "session_started",
        json!({
            "workspace": "/w",
            "variables": {"path": "", "names": [], "source": "inherited"},
            "forked_from": {"session_id": SESSION, "seq": 8},
            "rewind": {"note": "", "summary": null},
        }),
        None,
    ));
    for line in context_tool_for(OTHER, "read", "child result") {
        app.on_line(line);
    }
    app.on_line(context_status_for(OTHER, 12, 200));
    open_context(&mut app);
    let shown = screen(&app, 100, 40).0;
    assert!(
        shown.contains("12 tokens · 6% of the 200 window"),
        "{shown}"
    );
    assert!(!shown.contains("system prompt"), "{shown}");
    assert!(!shown.contains("tool definitions"), "{shown}");
    assert!(!shown.contains("parent result"), "{shown}");
    assert!(shown.contains("read"), "{shown}");
    assert!(shown.contains("12 bytes"), "{shown}");
    assert!(!shown.contains("~12 tokens"), "{shown}");
    assert!(!shown.contains("■ tool results"), "{shown}");
}

/// An own `preamble_built` without a compaction point means automatic
/// compaction is off, not unknown (see #3756): the breakdown keeps the
/// existing off row.
#[test]
fn context_with_a_triggerless_preamble_keeps_the_off_row() {
    let mut app = attached(100, 40);
    app.on_line(context_status(50, 100));
    app.on_line(session_line(
        SESSION,
        "preamble_built",
        json!({
            "reason": "start", "model": "model/m", "context_window": 100,
            "system_prompt": "sys",
            "tools": [{"name": "read", "registered_by": "builtin", "deferred": false,
                "definition": {"a": 1}}],
            "tool_choice": "auto", "cache_lifetime": "5m",
        }),
        Some("a_1"),
    ));
    open_context(&mut app);
    let shown = screen(&app, 100, 40).0;
    assert!(
        shown.contains("50 tokens · 50% of the 100 window"),
        "{shown}"
    );
    assert!(shown.contains("automatic compaction off"), "{shown}");
    assert!(!shown.contains("compaction at"), "{shown}");
}

/// Attaching another session preserves the old status payload but cannot
/// pair its context total with the new session's own preamble window
/// before that session reports `session_status` (see #3756).
#[test]
fn attaching_another_session_does_not_use_cached_status_for_context() {
    let mut app = attached(100, 40);
    app.on_line(context_preamble());
    app.on_line(context_status(50, 100));
    let parent = app.session().unwrap().clone();
    assert_eq!(app.panel_state().window_for(&parent), Some(100));
    app.attach(SessionId(OTHER.to_owned()));
    let child = app.session().unwrap().clone();
    assert!(app.panel_state().status().is_some());
    assert!(app.panel_state().status_for(&parent).is_some());
    assert!(app.panel_state().status_for(&child).is_none());
    assert_eq!(app.panel_state().window_for(&child), None);
    app.on_line(context_preamble_for(OTHER, 200));
    assert_eq!(app.panel_state().window_for(&child), Some(200));
    open_context(&mut app);
    let shown = screen(&app, 100, 40).0;
    assert!(!shown.contains("50 tokens"), "{shown}");
    assert!(!shown.contains("25% of the 200 window"), "{shown}");

    app.on_line(context_status_for(OTHER, 50, 200));
    assert!(app.panel_state().status_for(&child).is_some());
    assert_eq!(app.panel_state().window_for(&child), Some(200));
    let refreshed = screen(&app, 100, 40).0;
    assert!(
        refreshed.contains("50 tokens · 25% of the 200 window"),
        "{refreshed}"
    );
}

#[test]
fn going_home_clears_context_state_for_the_next_attachment() {
    let mut app = attached(100, 40);
    app.on_line(context_preamble());
    app.on_line(context_status(50, 100));
    for line in context_tool("read", "result") {
        app.on_line(line);
    }
    open_context(&mut app);
    app.go_home();
    assert!(!app.session_view_open());
    app.attach(SessionId(SESSION.to_owned()));
    open_context(&mut app);
    let shown = screen(&app, 100, 40).0;
    assert!(
        shown.contains("The context shows after the session's first request."),
        "{shown}"
    );
    assert!(!shown.contains("read"), "{shown}");
}

#[test]
fn the_session_card_context_rows_open_the_view_and_keep_the_draft() {
    let mut app = home_attached(160, 40);
    app.on_line(context_preamble());
    app.on_line(context_status(50, 100));
    app.on_edit(Edit::Paste("keep this draft".to_owned()));
    let (_, targets) = screen(&app, 160, 40);
    assert!(
        targets
            .iter()
            .any(|target| target.id == TargetId::Panel(PanelSpot::Context))
    );
    assert_eq!(
        app.on_click(TargetId::Panel(PanelSpot::Context)),
        Effect::None
    );
    assert!(app.session_view_open());
    assert_eq!(app.input().expand(), "keep this draft");
    assert!(screen(&app, 160, 40).0.contains("Context"));
}

#[test]
fn the_narrow_context_segment_opens_the_view_and_keeps_the_draft() {
    let mut app = home_attached(100, 30);
    app.on_line(context_preamble());
    app.on_line(context_status(50, 100));
    app.on_edit(Edit::Paste("keep this draft".to_owned()));
    let (shown, targets) = screen(&app, 100, 30);
    // Short context form: dim `ctx`, the 8-cell bar and the size.
    assert!(
        shown.contains("ctx \u{2586}\u{2586}\u{2586}\u{2586}\u{2586}\u{2586}\u{2586}\u{2586} 50"),
        "{shown}"
    );
    assert!(
        targets
            .iter()
            .any(|target| target.id == TargetId::Panel(PanelSpot::Context))
    );
    assert_eq!(
        app.on_click(TargetId::Panel(PanelSpot::Context)),
        Effect::None
    );
    assert!(app.session_view_open());
    assert_eq!(app.input().expand(), "keep this draft");
    assert!(screen(&app, 100, 30).0.contains("Context"));
}

fn files_attached(width: u16, height: u16) -> App {
    files_attached_with_repository(width, height, true)
}

fn files_outside_repo_attached(width: u16, height: u16) -> App {
    files_attached_with_repository(width, height, false)
}

fn files_attached_with_repository(width: u16, height: u16, in_repository: bool) -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home({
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
        test_value.panel_cards = vec!["changed_files".to_owned()];
        test_value
    });
    app.attach(SessionId(SESSION.to_owned()));
    app.set_size(width, height);
    app.on_line(Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }));
    if in_repository {
        let mut status = crate::app::testkit::status(SESSION);
        if let Line::Session(envelope) = &mut status {
            envelope
                .payload
                .insert("git".to_owned(), json!({"branch": "main"}));
        }
        app.on_line(status);
    }
    app
}

fn changes_line(entries: &[(&str, u64, u64)]) -> Line {
    session_line(
        SESSION,
        "tool_call_completed",
        json!({
            "status": "completed", "content": [],
            "changes": entries.iter().map(|(path, added, removed)| json!({
                "path": path, "added": added, "removed": removed,
            })).collect::<Vec<_>>(),
        }),
        Some("a_1"),
    )
}

fn many_changes(app: &mut App, count: usize) {
    let entries: Vec<(String, u64, u64)> = (0..count)
        .map(|at| {
            (
                format!("src/file-{at}.rs"),
                u64::try_from(count - at).unwrap_or(u64::MAX),
                0,
            )
        })
        .collect();
    let borrowed: Vec<(&str, u64, u64)> = entries
        .iter()
        .map(|(path, added, removed)| (path.as_str(), *added, *removed))
        .collect();
    app.on_line(changes_line(&borrowed));
}

#[test]
fn changed_files_outside_repository_sends_no_git_commands() {
    let mut app = files_outside_repo_attached(120, 35);
    app.on_line(changes_line(&[("src/kept.rs", 4, 2)]));

    assert_eq!(
        app.open_session_view(SessionView::ChangedFiles),
        Effect::None
    );
}

#[test]
fn changed_files_probe_failure_sends_no_git_commands() {
    let mut app = files_attached(120, 35);
    app.set_git_available_for_test(false);
    app.on_line(changes_line(&[("src/kept.rs", 4, 2)]));

    assert_eq!(
        app.open_session_view(SessionView::ChangedFiles),
        Effect::None,
        "a failed shared availability probe sends no numstat or tracking query"
    );
    assert_eq!(app.open_changed_file(0), Effect::None);
    let shown = screen(&app, 120, 35).0;
    assert_git_needed(&shown);
    assert!(shown.contains("kept.rs"), "{shown}");
    assert!(shown.contains("+4"), "{shown}");
    assert!(shown.contains("−2"), "{shown}");
}

#[test]
fn changed_files_without_a_repository_while_disconnected_shows_the_git_notice() {
    let mut app = files_outside_repo_attached(120, 35);
    many_changes(&mut app, 1);
    app.disconnected();

    assert_eq!(
        app.open_session_view(SessionView::ChangedFiles),
        Effect::None
    );
    let shown = screen(&app, 120, 35).0;
    assert_git_needed(&shown);
    assert!(shown.contains("file-0.rs"), "{shown}");
    assert!(shown.contains("+1"), "{shown}");
    assert!(shown.contains("−0"), "{shown}");
}

#[test]
fn choosing_a_file_with_git_while_disconnected_says_not_connected_and_sends_nothing() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    app.disconnected();

    assert_eq!(app.open_changed_file(0), Effect::None);
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("Not connected."), "{shown}");
    assert!(
        !shown.contains(crate::changed_files_view::NEEDS_GIT),
        "{shown}"
    );
    assert!(shown.contains("file-0.rs"), "{shown}");
    assert!(shown.contains("+1"), "{shown}");
    assert!(shown.contains("−0"), "{shown}");
}

#[test]
fn a_failed_numstat_answer_keeps_card_figures_without_a_git_notice() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    let (numstat_id, _) = open_figures(&mut app, 120, 35);
    app.on_line(accepted_figures(
        &numstat_id,
        "fatal: not a git repository",
        128,
        None,
        false,
    ));

    let shown = screen(&app, 120, 35).0;
    assert!(!shown.contains(NEEDS_GIT), "{shown}");
    assert!(shown.contains("    M  file-0.rs  +1 −0"), "{shown}");
    assert!(!shown.contains("fatal: not a git repository"), "{shown}");
}

#[test]
fn a_failed_tracking_answer_restores_card_figures_without_a_git_notice() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    let (numstat_id, tracking_id) = open_figures(&mut app, 120, 35);
    app.on_line(accepted_figures(
        &numstat_id,
        "fatal: not a git repository",
        128,
        None,
        false,
    ));
    app.on_line(accepted_figures(
        &tracking_id,
        "fatal: not a git repository",
        128,
        None,
        false,
    ));

    let shown = screen(&app, 120, 35).0;
    assert!(!shown.contains(NEEDS_GIT), "{shown}");
    assert!(shown.contains("    M  file-0.rs  +1 −0"), "{shown}");
    assert!(!shown.contains("+5"), "{shown}");
    assert!(!shown.contains("fatal: not a git repository"), "{shown}");
}

#[test]
fn a_failed_diff_shows_the_error_then_restores_card_figures() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    open_figures(&mut app, 120, 35);
    let request = command(app.on_key(Key::Enter, now()));
    let diff_id = request["id"].as_str().unwrap_or_default();
    app.on_line(accepted_diff_exited(
        diff_id,
        "fatal: not a git repository",
        128,
    ));

    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("The diff could not be read."), "{shown}");
    assert!(!shown.contains(NEEDS_GIT), "{shown}");
    assert!(!shown.contains("fatal: not a git repository"), "{shown}");
    assert_eq!(app.on_edit(Edit::Left), Effect::None);
    let shown = screen(&app, 120, 35).0;
    assert!(!shown.contains(NEEDS_GIT), "{shown}");
    assert!(shown.contains("    M  file-0.rs  +1 −0"), "{shown}");
    assert!(!shown.contains("+5"), "{shown}");
}

#[test]
fn changed_files_no_git_shows_plain_line_and_card_figures() {
    let mut app = files_outside_repo_attached(120, 35);
    app.on_line(changes_line(&[("src/kept.rs", 4, 2)]));

    let effect = app.open_session_view(SessionView::ChangedFiles);
    let shown = screen(&app, 120, 35).0;

    assert!(shown.contains(NEEDS_GIT), "{shown}");
    assert_eq!(
        effect,
        Effect::None,
        "a non-repository sends no git shell lines"
    );
    assert!(shown.contains("kept.rs"), "{shown}");
    assert!(shown.contains("+4"), "{shown}");
    assert!(shown.contains("−2"), "{shown}");
}

fn command(effect: Effect) -> Value {
    let Effect::Send(lines) = effect else {
        panic!("expected one shell command, got {effect:?}");
    };
    assert_eq!(lines.len(), 1);
    serde_json::from_str(&lines[0]).unwrap_or_else(|error| panic!("command JSON: {error}"))
}

fn accepted_diff(id: &str, text: &str) -> Line {
    accepted_diff_exited(id, text, 1)
}

/// A `command_accepted` line whose shell result exits `exit_code`: an
/// `Empty` diff answer needs a zero exit with only the closing line.
fn accepted_diff_exited(id: &str, text: &str, exit_code: i32) -> Line {
    session_line(
        SESSION,
        "command_accepted",
        json!({
            "command_id": id,
            "result": {"output": text, "process": {"exit_code": exit_code, "timed_out": false}},
        }),
        Some("a_1"),
    )
}

fn rejected_diff(session: &str, id: &str, message: &str) -> Line {
    session_line(
        session,
        "command_rejected",
        json!({"command_id": id, "code": "duplicate_command", "message": message}),
        Some("a_1"),
    )
}

fn hub_rejected(id: &str, message: &str) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: json!({"command_id": id, "message": message})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    })
}

fn open_files_from_totals(app: &mut App, width: u16, height: u16) {
    let (_, targets) = screen(app, width, height);
    assert!(
        targets
            .iter()
            .any(|target| { target.id == TargetId::Panel(PanelSpot::ChangedFiles) })
    );
    let effect = app.on_click(TargetId::Panel(PanelSpot::ChangedFiles));
    let Effect::Send(lines) = effect else {
        panic!("opening the list sends its queries, got {effect:?}");
    };
    // `docs/tui.md`, "Swapped views" Changed files Figures promises one
    // `git diff --numstat HEAD` when the view opens, and the tracking query
    // carries the untracked line counts Figures requires; in no promised order.
    assert_eq!(lines.len(), 2);
    let paths: Vec<&str> = ranked(app.panel_state().changes())
        .into_iter()
        .map(|(path, _, _)| path)
        .collect();
    let mut got: Vec<String> = lines
        .iter()
        .map(|line| {
            serde_json::from_str::<Value>(line)
                .unwrap_or_else(|error| panic!("shell request JSON: {error}"))["args"]["command"]
                .as_str()
                .unwrap_or_else(|| panic!("shell command"))
                .to_owned()
        })
        .collect();
    got.sort();
    let mut want = vec![
        crate::changed_files_view::numstat_command(&paths),
        crate::changed_files_view::tracking_command(&paths),
    ];
    want.sort();
    assert_eq!(
        got, want,
        "the view-open sends the numstat and the tracking"
    );
}

#[test]
fn the_totals_row_opens_every_changed_file_in_grouped_order() {
    let mut app = files_attached(160, 40);
    many_changes(&mut app, 7);
    open_files_from_totals(&mut app, 160, 40);
    let shown = screen(&app, 160, 40).0;
    assert!(shown.contains("Changed files"), "{shown}");
    let frame = app.session_view_screen(0).expect("changed-files frame");
    // `docs/tui.md`, "Swapped views" Changed files Folders promises this
    // order: one folder row with its files under it in name order, then
    // the rule and totals row. The count is one folder, seven files, one
    // rule and one totals row.
    assert_eq!(frame.rows.len(), 10);
    let rows: Vec<String> = frame
        .rows
        .iter()
        .map(|row| row.iter().map(|cell| cell.0.as_str()).collect())
        .collect();
    // No answer yet, so every row shows the card's figures with M.
    let expected: Vec<String> = (0..7)
        .map(|at| format!("    M  file-{at}.rs  +{} −0", 7 - at))
        .collect();
    assert_eq!(rows[0], "src/");
    assert_eq!(&rows[1..8], expected.as_slice());
    assert!(rows[8].chars().all(|cell| cell == '─'));
    assert_eq!(rows.last().map(|row| row.trim()), Some("7 files    +28 −0"),);
    // The view opens with a file row focused, never the folder.
    assert_eq!(frame.list.selected(), 1);
}

#[test]
fn enter_sends_one_unsent_shell_command_for_the_selected_file() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 2);
    open_files_from_totals(&mut app, 120, 35);
    let expected_path = ranked(app.panel_state().changes())[0].0.to_owned();
    let value = command(app.on_key(Key::Enter, now()));
    assert_eq!(value["command"], "shell");
    assert_eq!(value["session_id"], SESSION);
    assert_eq!(value["args"]["command"], diff_command(&expected_path));
    assert_eq!(value["args"]["send"], false);
    assert!(screen(&app, 120, 35).0.contains("Reading the diff…"));
}

#[test]
fn the_matching_shell_answer_fills_the_diff_without_a_conversation_item() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    open_files_from_totals(&mut app, 120, 35);
    let request = command(app.on_key(Key::Enter, now()));
    let before = app.lines();
    app.on_line(accepted_diff(
        request["id"].as_str().unwrap_or_default(),
        "diff line\n",
    ));
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("diff line"), "{shown}");
    assert_eq!(app.lines(), before);
}

#[test]
fn an_answer_for_another_request_id_does_not_fill_the_diff() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    open_files_from_totals(&mut app, 120, 35);
    let request = command(app.on_key(Key::Enter, now()));
    app.on_line(accepted_diff("c_stale", "stale diff\n"));
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("Reading the diff…"), "{shown}");
    assert!(!shown.contains("stale diff"), "{shown}");
    assert_ne!(request["id"], "c_stale");
}

#[test]
fn choosing_a_second_file_makes_the_first_answer_stale() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 2);
    open_files_from_totals(&mut app, 120, 35);
    let first = command(app.on_key(Key::Enter, now()));
    assert_eq!(app.on_edit(Edit::Left), Effect::None);
    app.on_key(Key::Down, now());
    let second = command(app.on_key(Key::Enter, now()));
    assert_ne!(first["id"], second["id"]);
    app.on_line(accepted_diff(
        first["id"].as_str().unwrap_or_default(),
        "stale first diff\n",
    ));
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("Reading the diff…"), "{shown}");
    assert!(!shown.contains("stale first diff"), "{shown}");
}

#[test]
fn a_matching_session_rejection_shows_its_message_and_another_id_does_not() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    open_files_from_totals(&mut app, 120, 35);
    let request = command(app.on_key(Key::Enter, now()));
    app.on_line(rejected_diff(SESSION, "c_other", "wrong rejection"));
    assert!(screen(&app, 120, 35).0.contains("Reading the diff…"));
    app.on_line(rejected_diff(
        SESSION,
        request["id"].as_str().unwrap_or_default(),
        "session refused",
    ));
    assert!(screen(&app, 120, 35).0.contains("session refused"));
}

#[test]
fn a_matching_hub_rejection_shows_its_message_and_another_id_does_not() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    open_files_from_totals(&mut app, 120, 35);
    let request = command(app.on_key(Key::Enter, now()));
    app.on_line(hub_rejected("c_other", "wrong hub rejection"));
    assert!(screen(&app, 120, 35).0.contains("Reading the diff…"));
    app.on_line(hub_rejected(
        request["id"].as_str().unwrap_or_default(),
        "hub refused",
    ));
    assert!(screen(&app, 120, 35).0.contains("hub refused"));
}

#[test]
fn left_returns_to_the_same_file_selection_and_drops_a_late_answer() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 2);
    open_files_from_totals(&mut app, 120, 35);
    app.on_key(Key::Down, now());
    let request = command(app.on_key(Key::Enter, now()));
    assert_eq!(app.on_edit(Edit::Left), Effect::None);
    assert_eq!(app.session_view_screen(0).unwrap().list.selected(), 2);
    assert!(screen(&app, 120, 35).0.contains("Changed files"));
    app.on_line(accepted_diff(
        request["id"].as_str().unwrap_or_default(),
        "late diff\n",
    ));
    let shown = screen(&app, 120, 35).0;
    assert!(!shown.contains("late diff"), "{shown}");
    assert!(shown.contains("file-1.rs"), "{shown}");
}

#[test]
fn escape_in_the_diff_closes_it_and_drops_a_late_answer() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    open_files_from_totals(&mut app, 120, 35);
    let request = command(app.on_key(Key::Enter, now()));
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(!app.session_view_open());
    app.on_line(accepted_diff(
        request["id"].as_str().unwrap_or_default(),
        "late diff\n",
    ));
    assert!(!screen(&app, 120, 35).0.contains("late diff"));
}

#[test]
fn escape_in_the_file_list_closes_it() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    open_files_from_totals(&mut app, 120, 35);
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(!app.session_view_open());
}

#[test]
fn choosing_a_file_while_disconnected_says_not_connected_and_sends_nothing() {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home({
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
        test_value.panel_cards = vec!["changed_files".to_owned()];
        test_value
    });
    app.attach(SessionId(SESSION.to_owned()));
    app.set_size(120, 35);
    many_changes(&mut app, 1);
    // The panel click opens the list even while the link is down.
    app.on_click(TargetId::Panel(PanelSpot::ChangedFiles));
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert!(screen(&app, 120, 35).0.contains("Not connected."));
}

#[test]
fn clicking_a_panel_file_row_opens_its_diff_and_sends_the_request() {
    let mut app = files_attached(160, 40);
    many_changes(&mut app, 2);
    let (_, targets) = screen(&app, 160, 40);
    assert!(
        targets
            .iter()
            .any(|target| { target.id == TargetId::Panel(PanelSpot::File(0)) })
    );
    let expected = ranked(app.panel_state().changes())[0].0.to_owned();
    let effect = app.on_click(TargetId::Panel(PanelSpot::File(0)));
    let Effect::Send(lines) = effect else {
        panic!("opening a file sends the numstat query and its diff, got {effect:?}");
    };
    let requests: Vec<Value> = lines
        .iter()
        .map(|line| {
            serde_json::from_str(line).unwrap_or_else(|error| panic!("shell request JSON: {error}"))
        })
        .collect();
    let paths: Vec<&str> = ranked(app.panel_state().changes())
        .into_iter()
        .map(|(path, _, _)| path)
        .collect();
    let numstat = crate::changed_files_view::numstat_command(&paths);
    let tracking = crate::changed_files_view::tracking_command(&paths);
    let fetch = diff_command(&expected);
    for request in &requests {
        assert!(
            request["args"]["command"] == numstat
                || request["args"]["command"] == tracking
                || request["args"]["command"] == fetch,
            "every request is the numstat query, the tracking query or the file's diff: {requests:?}"
        );
    }
    assert!(
        requests
            .iter()
            .any(|request| request["args"]["command"] == numstat),
        "one request is the numstat query: {requests:?}"
    );
    assert!(
        requests
            .iter()
            .any(|request| request["args"]["command"] == tracking),
        "one request is the tracking query: {requests:?}"
    );
    let diff = requests
        .iter()
        .find(|request| request["args"]["command"] == fetch)
        .unwrap_or_else(|| panic!("one request is the file's diff: {requests:?}"));
    assert!(app.session_view_open());
    assert_eq!(diff["command"], "shell");
    assert_eq!(diff["args"]["command"], fetch);
    assert_eq!(diff["args"]["send"], false);
    assert!(
        screen(&app, 160, 40)
            .0
            .contains(&format!("Changed files › {expected}"))
    );
}

#[test]
fn a_panel_file_rank_past_the_end_opens_the_list_sending_the_view_open_queries() {
    let mut app = files_attached(160, 40);
    many_changes(&mut app, 1);
    let effect = app.on_click(TargetId::Panel(PanelSpot::File(5)));
    let Effect::Send(lines) = effect else {
        panic!("a rank past the end sends the view-open queries, got {effect:?}");
    };
    // `docs/tui.md`, "Swapped views" Changed files Figures promises one
    // `git diff --numstat HEAD` when the view opens, and the tracking query
    // carries the untracked line counts Figures requires; in no promised order.
    assert_eq!(lines.len(), 2);
    let paths: Vec<&str> = ranked(app.panel_state().changes())
        .into_iter()
        .map(|(path, _, _)| path)
        .collect();
    let mut got: Vec<String> = lines
        .iter()
        .map(|line| {
            serde_json::from_str::<Value>(line)
                .unwrap_or_else(|error| panic!("shell request JSON: {error}"))["args"]["command"]
                .as_str()
                .unwrap_or_else(|| panic!("shell command"))
                .to_owned()
        })
        .collect();
    got.sort();
    let mut want = vec![
        crate::changed_files_view::numstat_command(&paths),
        crate::changed_files_view::tracking_command(&paths),
    ];
    want.sort();
    assert_eq!(
        got, want,
        "the view-open sends the numstat and the tracking"
    );
    assert!(app.session_view_open());
    assert!(screen(&app, 160, 40).0.contains("Changed files"));
    assert!(!screen(&app, 160, 40).0.contains("Reading the diff…"));
}

#[test]
fn the_narrow_changed_files_segment_opens_the_file_list() {
    let mut app = files_attached(100, 30);
    many_changes(&mut app, 2);
    let (shown, targets) = screen(&app, 100, 30);
    assert!(shown.contains("2 files +3 −0"), "{shown}");
    assert!(
        targets
            .iter()
            .any(|target| { target.id == TargetId::Panel(PanelSpot::ChangedFiles) })
    );
    let effect = app.on_click(TargetId::Panel(PanelSpot::ChangedFiles));
    let Effect::Send(lines) = effect else {
        panic!("opening the list sends the numstat query, got {effect:?}");
    };
    // `docs/tui.md`, "Swapped views" Changed files Figures promises one
    // `git diff --numstat HEAD` when the view opens, and the tracking query
    // carries the untracked line counts Figures requires; in no promised order.
    assert_eq!(lines.len(), 2);
    let paths: Vec<&str> = ranked(app.panel_state().changes())
        .into_iter()
        .map(|(path, _, _)| path)
        .collect();
    let mut got: Vec<String> = lines
        .iter()
        .map(|line| {
            serde_json::from_str::<Value>(line)
                .unwrap_or_else(|error| panic!("shell request JSON: {error}"))["args"]["command"]
                .as_str()
                .unwrap_or_else(|| panic!("shell command"))
                .to_owned()
        })
        .collect();
    got.sort();
    let mut want = vec![
        crate::changed_files_view::numstat_command(&paths),
        crate::changed_files_view::tracking_command(&paths),
    ];
    want.sort();
    assert_eq!(
        got, want,
        "the view-open sends the numstat and the tracking"
    );
    assert!(screen(&app, 100, 30).0.contains("Changed files"));
}

#[test]
fn clicking_a_file_list_row_chooses_that_file() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 2);
    open_files_from_totals(&mut app, 120, 35);
    let expected = ranked(app.panel_state().changes())[1].0.to_owned();
    // The folder row leads, so the second file sits on display row 2.
    let (_, targets) = screen(&app, 120, 35);
    assert!(
        targets
            .iter()
            .any(|target| { target.id == TargetId::View(ViewSpot::Row(2)) })
    );
    let value = command(app.on_click(TargetId::View(ViewSpot::Row(2))));
    assert_eq!(value["args"]["command"], diff_command(&expected));
    assert!(
        screen(&app, 120, 35)
            .0
            .contains(&format!("Changed files › {expected}"))
    );
}

#[test]
fn space_opens_the_selected_file_but_not_a_folder_or_rule() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 2);
    open_files_from_totals(&mut app, 120, 35);
    let first = ranked(app.panel_state().changes())[0].0.to_owned();
    let request = command(app.on_key(Key::Char(' '), now()));
    assert_eq!(request["args"]["command"], diff_command(&first));

    for at in [0, 3, 4] {
        assert_eq!(app.session_view_file_enter(at), Effect::None);
    }
}

#[test]
fn enter_on_a_folder_or_rule_row_sends_no_diff_request() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 2);
    open_files_from_totals(&mut app, 120, 35);
    // Display rows: the folder, two files, then the rule.
    assert_eq!(app.session_view_file_enter(0), Effect::None);
    assert_eq!(app.session_view_file_enter(3), Effect::None);
    assert_eq!(app.session_view_file_enter(4), Effect::None);
    // A file row sends its own path's diff request.
    let effect = app.session_view_file_enter(2);
    let Effect::Send(lines) = effect else {
        panic!("a file row sends its diff, got {effect:?}");
    };
    let request: Value = serde_json::from_str(&lines[0])
        .unwrap_or_else(|error| panic!("shell request JSON: {error}"));
    assert_eq!(request["args"]["command"], diff_command("src/file-1.rs"));
}

#[test]
fn clicking_a_folder_row_sends_nothing_and_keeps_selection() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 2);
    open_files_from_totals(&mut app, 120, 35);
    assert_eq!(
        app.session_view_screen(0).unwrap().list.selected(),
        1,
        "the view opens with the first file focused"
    );
    assert_eq!(app.on_click(TargetId::View(ViewSpot::Row(0))), Effect::None);
    assert_eq!(app.session_view_screen(0).unwrap().list.selected(), 1);
    assert!(app.session_view_open());
}

#[test]
fn arrow_keys_move_over_file_rows_only() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 2);
    open_files_from_totals(&mut app, 120, 35);
    let selected = |app: &App| app.session_view_screen(0).unwrap().list.selected();
    assert_eq!(selected(&app), 1);
    // Folder and rule rows never take the selection: past either end the
    // keys wrap to the farthest file row (`docs/tui.md`, "Swapped views").
    app.on_key(Key::Up, now());
    assert_eq!(
        selected(&app),
        2,
        "up from the first file wraps to the last"
    );
    app.on_key(Key::Down, now());
    assert_eq!(
        selected(&app),
        1,
        "down from the last file wraps to the first"
    );
    app.on_key(Key::Down, now());
    assert_eq!(selected(&app), 2);
    app.on_key(Key::Down, now());
    assert_eq!(selected(&app), 1, "the rule never takes the selection");
    app.on_key(Key::Up, now());
    assert_eq!(selected(&app), 2);
}

/// Folds a plain job as `job`.
fn start_job(app: &mut App, job: &str) {
    app.on_line(session_line(
        SESSION,
        "job_started",
        json!({"job_id": job, "description": format!("task {job}"),
            "output_path": "/tmp/out"}),
        Some("a_1"),
    ));
}

/// Folds a fiber delegate as `job` with session `delegate`.
fn start_delegate(app: &mut App, job: &str, delegate: &str) {
    start_job(app, job);
    app.on_line(session_line(
        SESSION,
        "delegate_started",
        json!({"job_id": job,
            "delegate_session_id": delegate,
            "harness": "fiber", "model": "test/model", "workspace": "/w"}),
        Some("a_1"),
    ));
}

/// Completes `job`.
fn complete_job(app: &mut App, job: &str) {
    app.on_line(session_line(
        SESSION,
        "job_completed",
        json!({"job_id": job, "status": "completed"}),
        Some("a_1"),
    ));
}

/// Opens the running delegates list.
fn open_delegates(app: &mut App) {
    assert_eq!(app.open_session_view(SessionView::Delegates), Effect::None);
    assert!(app.session_view_open());
}

/// Opens the running jobs list.
fn open_jobs(app: &mut App) {
    assert_eq!(app.open_session_view(SessionView::Jobs), Effect::None);
    assert!(app.session_view_open());
}

/// Opens the all-delegates list.
fn open_all_delegates(app: &mut App) {
    assert_eq!(
        app.open_session_view(SessionView::AllDelegates),
        Effect::None
    );
    assert!(app.session_view_open());
}

/// The open list's selected row.
fn selected(app: &App) -> usize {
    app.session_view_screen(0)
        .map(|frame| frame.list.selected())
        .unwrap_or_else(|| panic!("a list frame"))
}

/// Rows whose cells can open a running item.
fn taking_rows(app: &App) -> Vec<usize> {
    app.session_view_screen(0)
        .map(|frame| {
            frame
                .rows
                .iter()
                .enumerate()
                .filter_map(|(at, row)| {
                    row.iter()
                        .any(|(_, spot, _)| matches!(spot, Some(ViewSpot::Item(_))))
                        .then_some(at)
                })
                .collect()
        })
        .unwrap_or_else(|| panic!("a list frame"))
}

#[test]
fn running_lists_focus_only_action_rows_through_navigation_wheel_and_clicks() {
    for view in [
        SessionView::Jobs,
        SessionView::Delegates,
        SessionView::AllDelegates,
    ] {
        let mut app = attached(80, 24);
        if view == SessionView::Jobs {
            for at in 0..30 {
                start_job(&mut app, &format!("j_{at:02}"));
            }
        } else {
            for at in 0..12 {
                start_delegate(&mut app, &format!("j_{at:02}"), &format!("s_{at:016x}"));
            }
        }
        match view {
            SessionView::Jobs => open_jobs(&mut app),
            SessionView::Delegates => open_delegates(&mut app),
            SessionView::AllDelegates => open_all_delegates(&mut app),
            SessionView::Usage
            | SessionView::Quota
            | SessionView::Context
            | SessionView::Status
            | SessionView::ChangedFiles
            | SessionView::ReleaseNotes
            | SessionView::Call(_)
            | SessionView::Rewind
            | SessionView::Hooks => unreachable!(),
        }

        let takes = taking_rows(&app);
        assert!(!takes.is_empty(), "{view:?}");
        assert_eq!(selected(&app), takes[0], "{view:?}: first item gets focus");
        app.on_key(Key::Up, now());
        assert_eq!(
            selected(&app),
            takes[0],
            "{view:?}: Up stays at the first item"
        );

        app.on_key(Key::PageDown, now());
        assert!(
            takes.contains(&selected(&app)),
            "{view:?}: PgDn selects an item"
        );
        app.on_key(Key::PageUp, now());
        assert_eq!(
            selected(&app),
            takes[0],
            "{view:?}: PgUp settles on an item"
        );
        app.on_wheel(&wheel(10, 5, true));
        assert!(
            takes.contains(&selected(&app)),
            "{view:?}: wheel down selects an item"
        );
        app.on_wheel(&wheel(10, 5, false));
        assert!(
            takes.contains(&selected(&app)),
            "{view:?}: wheel up selects an item"
        );

        for _ in 1..takes.len() {
            app.on_key(Key::Down, now());
        }
        let last = *takes.last().expect("a taking row");
        assert_eq!(selected(&app), last, "{view:?}: Down reaches the last item");
        app.on_key(Key::Down, now());
        assert_eq!(
            selected(&app),
            last,
            "{view:?}: Down stays at the last item"
        );

        let frame = app.session_view_screen(80).expect("the view is open");
        let non_items: Vec<_> = frame
            .rows
            .iter()
            .enumerate()
            .filter_map(|(at, row)| {
                (!row
                    .iter()
                    .any(|(_, spot, _)| matches!(spot, Some(ViewSpot::Item(_)))))
                .then_some(at)
            })
            .collect();
        assert!(
            !non_items.is_empty(),
            "{view:?}: heading/blank/hint rows exist"
        );
        for at in non_items {
            assert_eq!(
                app.on_click(TargetId::View(ViewSpot::Row(at))),
                Effect::None
            );
            assert!(
                takes.contains(&selected(&app)),
                "{view:?}: clicking non-item row {at} must settle on an item"
            );
        }
        assert!(!app.item_open(), "{view:?}: row clicks only move focus");
    }
}

#[test]
fn delegates_list_draws_two_rows_per_delegate() {
    let mut app = attached(80, 24);
    start_delegate(&mut app, "j_1", "s_dddddddddddddddd");
    start_delegate(&mut app, "j_2", "s_eeeeeeeeeeeeeeee");
    open_delegates(&mut app);
    let (shown, _) = screen(&app, 80, 24);
    assert!(shown.contains("Running delegates"));
    assert!(shown.contains("task j_1"));
    assert!(shown.contains("task j_2"));
    insta::assert_snapshot!("delegates_list", shown);
}

#[test]
fn down_then_enter_opens_the_second_item_and_closes_the_list() {
    let mut app = attached(80, 24);
    start_delegate(&mut app, "j_1", "s_dddddddddddddddd");
    start_delegate(&mut app, "j_2", "s_eeeeeeeeeeeeeeee");
    open_delegates(&mut app);
    assert_eq!(selected(&app), 1, "focus starts on the first item row");
    assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    assert_eq!(selected(&app), 4);
    // The link is down, so opening sends nothing; the view still swaps
    // in and the list closes.
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert!(app.item_open());
    assert!(!app.session_view_open());
    assert_eq!(
        app.item_view().map(|view| view.description),
        Some("task j_2".to_owned())
    );
}

#[test]
fn space_opens_the_selected_delegate_and_all_delegates_row() {
    for view in [SessionView::Delegates, SessionView::AllDelegates] {
        let mut app = attached(80, 24);
        start_delegate(&mut app, "j_1", "s_dddddddddddddddd");
        if view == SessionView::Delegates {
            open_delegates(&mut app);
            app.on_key(Key::Down, now());
        } else {
            open_all_delegates(&mut app);
        }
        let (before, _) = screen(&app, 80, 24);
        assert!(before.contains("task j_1"), "{before}");
        assert_eq!(app.on_key(Key::Char(' '), now()), Effect::None);
        assert!(app.item_open());
        assert!(!app.session_view_open());
        assert_eq!(
            app.item_view().map(|view| view.description),
            Some("task j_1".to_owned())
        );
    }

    let mut app = attached(80, 24);
    start_delegate(&mut app, "j_1", "s_dddddddddddddddd");
    open_all_delegates(&mut app);
    app.on_key(Key::Down, now());
    app.on_key(Key::Down, now());
    assert_eq!(selected(&app), 1, "down stays on the last item row");
    let (before, _) = screen(&app, 80, 24);
    assert!(before.contains("a row opens that item's view"), "{before}");
    assert_eq!(app.on_key(Key::Char(' '), now()), Effect::None);
    assert!(app.item_open());
    assert!(!app.session_view_open());
    assert_eq!(
        app.item_view().map(|view| view.description),
        Some("task j_1".to_owned())
    );
}

#[test]
fn clicking_a_delegate_row_opens_it_and_a_blank_tail_only_selects() {
    let mut app = attached(80, 24);
    start_delegate(&mut app, "j_1", "s_dddddddddddddddd");
    start_delegate(&mut app, "j_2", "s_eeeeeeeeeeeeeeee");
    open_delegates(&mut app);
    let serial = app
        .serial_of_job(&contract::JobId("j_1".to_owned()))
        .unwrap_or_else(|| panic!("a serial"));
    // The second row is the first delegate's description: its text opens it.
    // The link is down, so opening sends nothing.
    assert_eq!(
        app.on_click(TargetId::View(ViewSpot::Item(serial))),
        Effect::None
    );
    assert!(app.item_open());
    assert!(!app.session_view_open());
}

#[test]
fn clicking_a_row_tail_only_selects_the_row() {
    let mut app = attached(80, 24);
    start_delegate(&mut app, "j_1", "s_dddddddddddddddd");
    start_delegate(&mut app, "j_2", "s_eeeeeeeeeeeeeeee");
    open_delegates(&mut app);
    assert_eq!(app.on_click(TargetId::View(ViewSpot::Row(5))), Effect::None);
    assert!(!app.item_open());
    assert!(app.session_view_open());
    assert_eq!(
        selected(&app),
        4,
        "a click on the blank tail settles on an item row"
    );
}

#[test]
fn a_non_row_click_in_a_usage_quota_or_context_view_selects_nothing() {
    for view in [SessionView::Usage, SessionView::Quota] {
        let mut app = attached(80, 24);
        app.outbox.link = crate::app::Link::Up;
        app.on_line(usage_line(SESSION, "g1", "model/m", None));
        app.on_line(context_preamble());
        app.on_line(context_status(50, 100));
        if view == SessionView::Quota {
            let lines = sent(slash_quota(&mut app));
            let id = lines[0]["id"].as_str().unwrap().to_owned();
            app.on_line(session_line(
                SESSION,
                "command_accepted",
                json!({"command_id": id,
                    "result": {"quota": [
                        {"provider": "codex", "credential": "default",
                            "windows": [{"name": "weekly", "percent_used": 38.0}]},
                    ], "notice_at": 80.0}}),
                Some("a_1"),
            ));
        }
        assert_eq!(app.open_session_view(view), Effect::None);
        if view == SessionView::Quota {
            let frame = app.session_view_screen(80).expect("quota frame");
            assert_eq!(frame.rows.len(), 2, "heading then the window row");
            assert!(text_of(&frame.rows[1]).contains("weekly"));
        }
        let before_click = selected_session_view_row(&app);
        app.on_click(TargetId::View(ViewSpot::Row(1)));
        let selected = selected_session_view_row(&app);
        if view == SessionView::Usage {
            assert_eq!(
                selected, before_click,
                "a non-turn Usage row click leaves stored selection unchanged"
            );
        } else {
            assert_eq!(selected, 1);
        }
        // A click that names no row selects nothing: only a row click moves.
        assert_eq!(
            app.on_click(TargetId::View(ViewSpot::Item(7))),
            Effect::None
        );
        assert!(app.session_view_open());
        assert_eq!(selected_session_view_row(&app), selected);
    }
    let mut app = attached(80, 24);
    app.on_line(context_preamble());
    app.on_line(context_request_started());
    app.on_line(context_usage(None));
    app.on_line(context_status(50, 100));
    open_context(&mut app);
    let selected = app.session_view_screen(80).unwrap().list.selected();
    let messages = app
        .session_view_screen(80)
        .unwrap()
        .rows
        .iter()
        .position(|row| {
            row.iter()
                .map(|(text, _, _)| text.as_str())
                .collect::<String>()
                .contains("messages")
        })
        .expect("messages row");
    assert_eq!(
        app.on_click(TargetId::View(ViewSpot::Row(messages))),
        Effect::None
    );
    assert_eq!(
        app.session_view_screen(80).unwrap().list.selected(),
        selected
    );
}

#[test]
fn esc_and_the_footer_action_close_the_lists() {
    for view in [SessionView::Delegates, SessionView::Jobs] {
        let mut app = attached(80, 24);
        start_job(&mut app, "j_1");
        if view == SessionView::Delegates {
            start_delegate(&mut app, "j_2", "s_dddddddddddddddd");
        }
        assert_eq!(app.open_session_view(view), Effect::None);
        assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
        assert!(!app.session_view_open());
        assert_eq!(app.open_session_view(view), Effect::None);
        let (shown, targets) = screen(&app, 80, 24);
        let close = targets
            .iter()
            .find(|target| target.id == TargetId::View(ViewSpot::Esc))
            .expect("footer Esc target");
        let footer_row = shown
            .lines()
            .position(|line| line.contains("Esc close"))
            .expect("the footer names the close key");
        assert_eq!(usize::from(close.rect.y), footer_row);
        assert_eq!(app.on_click(close.id), Effect::None);
        assert!(!app.session_view_open());
    }
}

#[test]
fn an_empty_list_says_nothing_running_and_enter_does_nothing() {
    let mut app = attached(80, 24);
    open_jobs(&mut app);
    let (shown, _) = screen(&app, 80, 24);
    assert!(shown.contains("Nothing running."));
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert!(app.session_view_open());
    assert!(!app.item_open());
}

#[test]
fn space_opens_the_selected_job_and_down_stays_at_the_blank_tail() {
    let mut app = attached(80, 24);
    start_job(&mut app, "j_1");
    open_jobs(&mut app);
    app.on_key(Key::Down, now());
    let (before, _) = screen(&app, 80, 24);
    assert!(before.contains("task j_1"), "{before}");
    assert_eq!(app.on_key(Key::Char(' '), now()), Effect::None);
    assert!(app.item_open());
    assert!(!app.session_view_open());
    assert_eq!(
        app.item_view().map(|view| view.description),
        Some("task j_1".to_owned())
    );

    let mut app = attached(80, 24);
    start_job(&mut app, "j_1");
    open_jobs(&mut app);
    app.on_key(Key::Down, now());
    app.on_key(Key::Down, now());
    assert_eq!(
        selected(&app),
        1,
        "Down stays on the last item before the blank tail"
    );
    let (before, _) = screen(&app, 80, 24);
    assert!(before.contains("a row opens that item's view"), "{before}");
    assert_eq!(app.on_key(Key::Char(' '), now()), Effect::None);
    assert!(app.item_open());
    assert!(!app.session_view_open());
    assert_eq!(
        app.item_view().map(|view| view.description),
        Some("task j_1".to_owned())
    );
}

#[test]
fn jobs_list_draws_one_row_per_job_and_opens_on_click() {
    let mut app = attached(80, 24);
    start_job(&mut app, "j_1");
    start_job(&mut app, "j_2");
    open_jobs(&mut app);
    let (shown, _) = screen(&app, 80, 24);
    assert!(shown.contains("Running jobs"));
    assert!(shown.contains("task j_1"));
    insta::assert_snapshot!("jobs_list", shown);
    let serial = app
        .serial_of_job(&contract::JobId("j_2".to_owned()))
        .unwrap_or_else(|| panic!("a serial"));
    assert_eq!(
        app.on_click(TargetId::View(ViewSpot::Item(serial))),
        Effect::None
    );
    assert!(app.item_open());
    assert!(!app.session_view_open());
    assert_eq!(
        app.item_view().map(|view| view.description),
        Some("task j_2".to_owned())
    );
}

#[test]
fn all_delegates_list_draws_every_delegate_with_no_heading() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached(80, 24);
    app.set_now(clock.origin(), 8_000);
    start_delegate(&mut app, "j_1", "s_dddddddddddddddd");
    start_delegate(&mut app, "j_2", "s_eeeeeeeeeeeeeeee");
    for session in ["s_dddddddddddddddd", "s_eeeeeeeeeeeeeeee"] {
        app.on_line(session_line(
            session,
            "session_status",
            json!({
                "name": "delegate", "workspace": "/w", "project": "-w", "state": "idle",
                "parent": SESSION, "started": 2_000, "since": 0, "calls": 3,
                "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
                "spend": {"tokens": {"input": 0, "cache_read": 0, "cache_write": {}, "output": 0},
                    "cost": 0.42, "subscription_cost": 0.75}
            }),
            None,
        ));
    }
    let mut completed = session_line(
        SESSION,
        "job_completed",
        json!({"job_id": "j_2", "status": "completed"}),
        Some("a_1"),
    );
    if let Line::Session(line) = &mut completed {
        line.ts = 8_000;
    }
    app.on_line(completed);
    open_all_delegates(&mut app);
    let (shown, _) = screen(&app, 80, 24);
    assert!(shown.contains("Delegates"));
    assert!(shown.contains("task j_1"));
    assert!(shown.contains("✓ task j_2"));
    assert!(shown.contains("3 calls · 6s · $0.42 · $0.75 sub"));
    assert!(shown.contains("3 calls · 6s · $0.42 · $0.75 sub · done"));
    assert!(!shown.contains("Running delegates"));
    assert!(!shown.contains("Nothing running."));
    // Row data starts at once: the first frame row holds the first
    // delegate (`docs/tui.md`, "Swapped views").
    let frame = app.session_view_screen(80).expect("the view is open");
    assert_eq!(frame.title, "Delegates");
    assert_eq!(frame.command, "/delegates");
    assert!(text_of(&frame.rows[0]).contains("task j_1"));
    insta::assert_snapshot!("all_delegates_list", shown);
}

/// One frame row's text.
fn text_of(cells: &[(String, Option<ViewSpot>, crate::swapped::Ink)]) -> String {
    cells.iter().map(|cell| cell.0.as_str()).collect()
}

/// The stored selection; quota deliberately blurs it in its rendered frame.
fn selected_session_view_row(app: &App) -> usize {
    match app.session_views.open.as_ref() {
        Some(
            crate::app::session_views::Open::Usage(list)
            | crate::app::session_views::Open::Quota(list)
            | crate::app::session_views::Open::Context(list),
        ) => list.selected(),
        _ => panic!("a usage, quota or context view is open"),
    }
}

#[test]
fn down_twice_then_enter_opens_the_next_delegate_and_closes_the_list() {
    let mut app = attached(80, 24);
    start_delegate(&mut app, "j_1", "s_dddddddddddddddd");
    start_delegate(&mut app, "j_2", "s_eeeeeeeeeeeeeeee");
    open_all_delegates(&mut app);
    // Two rows per delegate (`docs/tui.md`, "The panel"): rows 0-1 hold
    // the first delegate, so two Downs reach the second.
    assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    assert_eq!(selected(&app), 2);
    // The link is down, so opening sends nothing; the view still swaps
    // in and the list closes.
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert!(app.item_open());
    assert!(!app.session_view_open());
    assert_eq!(
        app.item_view().map(|view| view.description),
        Some("task j_2".to_owned())
    );
}

#[test]
fn four_delegates_scroll_to_a_later_one_and_open_it() {
    let mut app = attached(80, 12);
    start_delegate(&mut app, "j_1", "s_dddddddddddddddd");
    start_delegate(&mut app, "j_2", "s_eeeeeeeeeeeeeeee");
    start_delegate(&mut app, "j_3", "s_ffffffffffffffff");
    start_delegate(&mut app, "j_4", "s_0000000000000000");
    open_all_delegates(&mut app);
    // Two rows per delegate (`docs/tui.md`, "The panel"): seven Downs
    // reach the fourth delegate's second row.
    for _ in 0..7 {
        assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    }
    assert_eq!(selected(&app), 7);
    // The fourth delegate's rows start below the first window: the list
    // scrolled to keep them shown (`docs/tui.md`, "Swapped views").
    let frame = app.session_view_screen(80).expect("the view is open");
    assert!(frame.list.top() > 0);
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert!(app.item_open());
    assert!(!app.session_view_open());
    assert_eq!(
        app.item_view().map(|view| view.description),
        Some("task j_4".to_owned())
    );
}

#[test]
fn clicking_a_finished_row_opens_its_replay() {
    let mut app = attached(80, 24);
    start_delegate(&mut app, "j_1", "s_dddddddddddddddd");
    app.on_line(session_line(
        SESSION,
        "job_completed",
        json!({"job_id": "j_1", "status": "completed"}),
        Some("a_1"),
    ));
    open_all_delegates(&mut app);
    let (shown, _) = screen(&app, 80, 24);
    assert!(shown.contains("✓ task j_1"));
    let serial = app
        .serial_of_job(&contract::JobId("j_1".to_owned()))
        .unwrap_or_else(|| panic!("a serial"));
    // The link is down, so opening sends nothing; the finished
    // delegate still opens its replay view.
    assert_eq!(
        app.on_click(TargetId::View(ViewSpot::Item(serial))),
        Effect::None
    );
    assert!(app.item_open());
    assert!(!app.session_view_open());
    assert_eq!(
        app.item_view().map(|view| view.description),
        Some("task j_1".to_owned())
    );
}

#[test]
fn esc_and_the_footer_action_closes_the_all_delegates_list() {
    let mut app = attached(80, 24);
    start_delegate(&mut app, "j_1", "s_dddddddddddddddd");
    open_all_delegates(&mut app);
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(!app.session_view_open());
    open_all_delegates(&mut app);
    assert_eq!(app.on_click(TargetId::View(ViewSpot::Esc)), Effect::None);
    assert!(!app.session_view_open());
}

#[test]
fn an_empty_all_delegates_view_says_no_delegates_and_enter_does_nothing() {
    let mut app = attached(80, 24);
    open_all_delegates(&mut app);
    let (shown, _) = screen(&app, 80, 24);
    assert!(shown.contains("No delegates"));
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert!(app.session_view_open());
    assert!(!app.item_open());
}

#[test]
fn a_list_press_and_release_on_different_serials_opens_nothing() {
    use crate::keys::{Button, Mouse, MouseKind};
    let mut app = attached(80, 24);
    start_job(&mut app, "j_1");
    start_job(&mut app, "j_2");
    open_jobs(&mut app);
    let (_, before) = screen(&app, 80, 24);
    let first = before
        .iter()
        .find(|target| matches!(target.id, TargetId::View(ViewSpot::Item(_))))
        .cloned()
        .unwrap_or_else(|| panic!("an item target"));
    let (col, row) = (first.rect.x, first.rect.y);
    let mut pointer = crate::mouse::Pointer::default();
    // A press on the first job's text, its `job_completed`, a redraw that
    // puts the second job on that row, and a release on it: the ids
    // differ, so no click.
    assert_eq!(
        pointer.on_mouse(
            &Mouse {
                kind: MouseKind::Press(Button::Left),
                col,
                row
            },
            &before,
            false
        ),
        None
    );
    complete_job(&mut app, "j_1");
    let (_, after) = screen(&app, 80, 24);
    assert_eq!(
        pointer.on_mouse(
            &Mouse {
                kind: MouseKind::Release,
                col,
                row
            },
            &after,
            false
        ),
        None
    );
    assert!(!app.item_open());
}

fn slash_quota(app: &mut App) -> Effect {
    app.on_edit(Edit::Paste("/quota".to_owned()));
    app.on_key(Key::Enter, now())
}

#[test]
fn slash_quota_opens_the_view_and_fetches_with_fetch_true() {
    let mut app = attached(80, 24);
    app.outbox.link = crate::app::Link::Up;
    let lines = sent(slash_quota(&mut app));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "quota");
    assert_eq!(lines[0]["args"], json!({"fetch": true}));
    assert_eq!(lines[0]["session_id"], SESSION);
    assert!(app.session_view_open());
    assert!(app.input().is_empty());
    let shown = screen(&app, 80, 24).0;
    assert!(shown.contains("Quota"));
    assert!(shown.contains("fetching"));
    // A second opening shares the in-flight fetch: the view reopens with
    // no new line.
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(!app.session_view_open());
    assert!(sent(slash_quota(&mut app)).is_empty());
    assert!(app.session_view_open());
    assert!(screen(&app, 80, 24).0.contains("fetching"));
}

#[test]
fn slash_quota_without_a_session_shows_a_notice_and_sends_nothing() {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_size(80, 24);
    assert!(sent(slash_quota(&mut app)).is_empty());
    assert!(!app.session_view_open());
    assert!(screen(&app, 80, 24).0.contains("No session on screen."));
    assert_eq!(app.notices.newest(), Some("No session on screen."));
}

#[test]
fn the_fetch_answer_redraws_the_view_and_clears_fetching() {
    let mut app = attached(80, 24);
    app.outbox.link = crate::app::Link::Up;
    let lines = sent(slash_quota(&mut app));
    let id = lines[0]["id"].as_str().unwrap().to_owned();
    app.on_line(session_line(
        SESSION,
        "command_accepted",
        json!({"command_id": id,
            "result": {"quota": [
                {"provider": "codex", "credential": "default",
                    "windows": [{"name": "weekly", "percent_used": 38.0}]},
            ], "notice_at": 80.0}}),
        Some("a_1"),
    ));
    let shown = screen(&app, 80, 24).0;
    assert!(!shown.contains("fetching"), "{shown}");
    assert!(shown.contains("codex · default"), "{shown}");
    assert!(shown.contains("62%"), "{shown}");
}

#[test]
fn the_quota_view_renders_reset_times_against_the_injected_wall_clock() {
    const WALL_MS: u64 = 1_700_000_000_000;
    let mut app = attached(80, 24);
    app.outbox.link = crate::app::Link::Up;
    app.set_now(now(), WALL_MS);
    let lines = sent(slash_quota(&mut app));
    let id = lines[0]["id"].as_str().unwrap().to_owned();
    app.on_line(session_line(
        SESSION,
        "command_accepted",
        json!({"command_id": id,
            "result": {"quota": [
                {"provider": "codex", "credential": "default",
                    "windows": [{"name": "weekly", "percent_used": 38.0,
                        "resets_at": WALL_MS + 192 * 60_000}]},
            ], "notice_at": 80.0}}),
        Some("a_1"),
    ));
    let shown = screen(&app, 80, 24).0;
    assert!(shown.contains("resets in 3h12m"), "{shown}");
}

fn accepted_hooks(id: &str, hooks: serde_json::Value) -> Line {
    session_line(
        SESSION,
        "command_accepted",
        json!({"command_id": id, "result": {"hooks": hooks}}),
        Some("a_1"),
    )
}

fn open_hooks(app: &mut App) -> Value {
    command(app.open_session_view(SessionView::Hooks))
}

/// A mismatched or late hooks answer folds nowhere: once `/hooks` sends a
/// newer query its older answer is stale, and once another view replaces it
/// the late answer belongs to no open view. Flipping the id check would
/// show stale rows; dropping the view check would fill the wrong view.
#[test]
fn a_stale_or_replaced_hooks_answer_folds_nowhere() {
    let mut app = files_attached(80, 24);
    let first = open_hooks(&mut app);
    let first_id = first["id"].as_str().unwrap().to_owned();
    assert_eq!(first["command"], "hooks");
    let second = open_hooks(&mut app);
    let second_id = second["id"].as_str().unwrap().to_owned();
    assert_ne!(first_id, second_id, "a newer query mints a newer id");
    // The older answer arrives after the newer query: it folds nowhere,
    // so the view keeps waiting instead of showing stale rows.
    app.on_line(accepted_hooks(
        &first_id,
        json!([{"kind": "hook", "extension": "stale", "point": "before_tool", "on_failure": "blocking"}]),
    ));
    assert!(
        screen(&app, 80, 24).0.contains("No hooks"),
        "{}",
        screen(&app, 80, 24).0
    );
    // The newer answer fills the view with all three columns.
    app.on_line(accepted_hooks(
        &second_id,
        json!([
            {"kind": "hook", "extension": "ext", "point": "before_tool", "on_failure": "blocking"},
            {"kind": "watcher", "extension": "ext", "kinds": ["turn_completed"]},
        ]),
    ));
    let shown = screen(&app, 80, 24).0;
    assert!(shown.contains("Hooks"), "{shown}");
    assert!(shown.contains("ext"), "{shown}");
    assert!(shown.contains("before_tool"), "{shown}");
    assert!(shown.contains("blocking"), "{shown}");
    assert!(shown.contains("watcher"), "{shown}");
    // Another view replaces `/hooks`: the late answer folds nowhere.
    assert_eq!(app.open_session_view(SessionView::Usage), Effect::None);
    app.on_line(accepted_hooks(
        &second_id,
        json!([{"kind": "hook", "extension": "late", "point": "after_tool", "on_failure": "non-blocking"}]),
    ));
    let shown = screen(&app, 80, 24).0;
    assert!(!shown.contains("late"), "{shown}");
    assert!(shown.contains("Usage"), "{shown}");
}

/// A matching hooks rejection drops the pending query while a mismatched
/// one keeps it: the next answer folds only for the live query. Dropping
/// the clear would fill a refused view with a late answer; flipping the id
/// check would fill it for the wrong query and drop the live one.
#[test]
fn a_matching_hooks_rejection_drops_the_query_and_a_mismatched_one_keeps_it() {
    let mut app = files_attached(80, 24);
    let first = open_hooks(&mut app);
    let first_id = first["id"].as_str().unwrap().to_owned();
    // The matching rejection drops the wait: the late answer folds nowhere.
    app.on_line(rejected_diff(SESSION, &first_id, "gone"));
    app.on_line(accepted_hooks(
        &first_id,
        json!([{"kind": "hook", "extension": "late", "point": "before_tool", "on_failure": "blocking"}]),
    ));
    let shown = screen(&app, 80, 24).0;
    assert!(!shown.contains("late"), "{shown}");
    assert!(shown.contains("No hooks"), "{shown}");
    // A newer query waits again; a mismatched rejection keeps it, so its
    // answer fills the view.
    let second = open_hooks(&mut app);
    let second_id = second["id"].as_str().unwrap().to_owned();
    app.on_line(rejected_diff(SESSION, "c_other", "wrong query"));
    app.on_line(accepted_hooks(
        &second_id,
        json!([{"kind": "hook", "extension": "ext", "point": "before_tool", "on_failure": "blocking"}]),
    ));
    let shown = screen(&app, 80, 24).0;
    assert!(shown.contains("ext"), "{shown}");
    assert!(shown.contains("before_tool"), "{shown}");
}

/// A wheel report at (`col`, `row`): down steps toward the tail, up away
/// from it, over the conversation column the views take.
fn wheel(col: u16, row: u16, down: bool) -> Mouse {
    Mouse {
        kind: if down {
            MouseKind::WheelDown
        } else {
            MouseKind::WheelUp
        },
        col,
        row,
    }
}

/// The wheel over the usage view shifts its visible rows three, never
/// the conversation under it (`docs/tui.md`, "Swapped views"; see
/// #3578). The selection sits mid-window after three Downs, so the
/// window moves under it.
#[test]
fn wheel_over_usage_scrolls_the_list_not_the_conversation() {
    let mut app = attached(80, 24);
    long_turns(&mut app, &mut 0, 24);
    for at in 0..30 {
        app.on_line(turn_started(&format!("t{at}")));
        app.on_line(usage_line(
            SESSION,
            &format!("g{at}"),
            &format!("model/{at:02}"),
            None,
        ));
    }
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    open_usage(&mut app);
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    let frame = app.session_view_screen(0).expect("usage frame");
    let turn_rows = frame
        .rows
        .iter()
        .enumerate()
        .filter_map(|(at, row)| {
            row.first()
                .is_some_and(|cell| cell.0.trim().starts_with("turn "))
                .then_some(at)
        })
        .collect::<Vec<_>>();
    assert!(frame.rows.len() >= 4, "the list fits three steps");
    assert_eq!(frame.list.selected(), turn_rows[2]);
    let shown_top = frame.list.top();
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.session_view_screen(0).expect("usage frame");
    assert_eq!(
        frame.list.top(),
        shown_top + 3,
        "one wheel step shifts the visible rows three"
    );
    assert_eq!(
        frame.list.selected(),
        turn_rows[2],
        "a selection still on screen stays where it was"
    );
}

/// The wheel over the quota view scrolls the view's list, never the
/// conversation under it (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_over_quota_scrolls_the_list_not_the_conversation() {
    let mut app = attached(80, 24);
    long_turns(&mut app, &mut 0, 24);
    // Scroll first, while the wheel still reaches the conversation: the
    // slash opens the view, which covers it.
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    app.outbox.link = crate::app::Link::Up;
    let lines = sent(slash_quota(&mut app));
    let id = lines[0]["id"].as_str().unwrap_or_default();
    let windows = |prefix: &str| {
        (1..=14)
            .map(|at| json!({"name": format!("{prefix}{at}"), "percent_used": 10.0 * (at % 9) as f64}))
            .collect::<Vec<_>>()
    };
    app.on_line(session_line(
        SESSION,
        "command_accepted",
        json!({"command_id": id, "result": {"quota": [
            {"provider": "codex", "credential": "default", "windows": windows("w")},
            {"provider": "other", "credential": "c", "windows": windows("v")},
        ], "notice_at": 80.0}}),
        Some("a_1"),
    ));
    assert_eq!(app.open_session_view(SessionView::Quota), Effect::None);
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    let frame = app.session_view_screen(80).expect("quota frame");
    assert!(frame.rows.len() >= 4, "the list fits three steps");
    assert!(text_of(&frame.rows[3]).contains("w3"));
    assert_eq!(selected_session_view_row(&app), 3);
    let shown_top = frame.list.top();
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.session_view_screen(80).expect("quota frame");
    assert_eq!(
        frame.list.top(),
        shown_top + 3,
        "one wheel step shifts the visible rows three"
    );
    assert_eq!(
        selected_session_view_row(&app),
        3,
        "a selection still on screen stays where it was"
    );
}

/// The wheel over the context view scrolls the view's list, never the
/// conversation under it (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_over_context_scrolls_the_list_not_the_conversation() {
    // A short screen: the fixed context rows outnumber the shown rows,
    // so the window has room to move three.
    let mut app = attached(80, 16);
    long_turns(&mut app, &mut 0, 16);
    app.on_line(context_preamble());
    app.on_line(context_status(50, 100));
    app.on_line(context_request_started());
    app.on_line(context_usage(None));
    for at in 0..5 {
        for line in context_tool(&format!("read-{at}"), "12345") {
            app.on_line(line);
        }
    }
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    open_context(&mut app);
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    let initial_selected = app
        .session_view_screen(0)
        .expect("context frame")
        .list
        .selected();
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    let frame = app.session_view_screen(0).expect("context frame");
    assert!(frame.rows.len() >= 4, "the list fits three steps");
    let selected_before_wheel = frame.list.selected();
    assert_ne!(selected_before_wheel, initial_selected);
    assert!(frame.rows.iter().any(|row| {
        row.iter().any(
            |(_, spot, _)| matches!(spot, Some(ViewSpot::Row(at)) if *at == selected_before_wheel),
        )
    }));
    let shown_top = frame.list.top();
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.session_view_screen(0).expect("context frame");
    assert_eq!(
        frame.list.top(),
        shown_top + 3,
        "one wheel step shifts the visible rows three"
    );
    assert_eq!(
        frame.list.selected(),
        selected_before_wheel,
        "a selection still on screen stays where it was"
    );
}

/// The wheel over the status view scrolls the view's list, never the
/// conversation under it (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_over_status_scrolls_the_list_not_the_conversation() {
    // A short screen: the fixed status rows outnumber the shown rows,
    // so the window has room to move three.
    let mut app = attached(80, 12);
    long_turns(&mut app, &mut 0, 12);
    app.on_line(session_line(
        SESSION,
        "session_status",
        json!({
            "name": "other", "workspace": "/w", "project": "-w", "state": "streaming",
            "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2}, "cost": 0.0, "subscription_cost": 0.0},
            "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
        }),
        Some("a_1"),
    ));
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    assert_eq!(app.open_session_view(SessionView::Status), Effect::None);
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    let frame = app.session_view_screen(0).expect("status frame");
    assert!(frame.rows.len() >= 4, "the list fits three steps");
    assert_eq!(frame.list.selected(), 3);
    let shown_top = frame.list.top();
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.session_view_screen(0).expect("status frame");
    assert_eq!(
        frame.list.top(),
        shown_top + 3,
        "one wheel step shifts the visible rows three"
    );
    assert_eq!(
        frame.list.selected(),
        3,
        "a selection still on screen stays where it was"
    );
}

/// The wheel over the changed-files view scrolls the file list, never
/// the conversation under it (`docs/tui.md`, "Swapped views"; see
/// #3578).
#[test]
fn wheel_over_files_scrolls_the_list_not_the_conversation() {
    let mut app = files_attached(160, 40);
    long_turns(&mut app, &mut 0, 24);
    many_changes(&mut app, 40);
    // Column 30 clears the rail at this width; the view region is the
    // conversation column.
    app.on_wheel(&wheel(30, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    open_files_from_totals(&mut app, 160, 40);
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    let frame = app.session_view_screen(0).expect("changed-files frame");
    assert!(frame.rows.len() >= 4, "the list fits three steps");
    // Three steps down from the first file row lands on the fourth file:
    // the folder and rule rows never take the selection.
    assert_eq!(frame.list.selected(), 4);
    let shown_top = frame.list.top();
    app.on_wheel(&wheel(30, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.session_view_screen(0).expect("changed-files frame");
    assert_eq!(
        frame.list.top(),
        shown_top + 3,
        "one wheel step shifts the visible rows three"
    );
    assert_eq!(
        frame.list.selected(),
        4,
        "a selection still on screen stays where it was"
    );
}

/// The wheel over an open diff scrolls the diff, never the conversation
/// under it (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_over_files_diff_scrolls_the_diff_not_the_conversation() {
    let mut app = files_attached(120, 35);
    long_turns(&mut app, &mut 0, 24);
    many_changes(&mut app, 2);
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    open_files_from_totals(&mut app, 120, 35);
    assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    let request = command(app.on_key(Key::Enter, now()));
    assert_eq!(request["args"]["command"], diff_command("src/file-1.rs"));
    let text = (1..=60)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    app.on_line(accepted_diff(
        request["id"].as_str().unwrap_or_default(),
        &text,
    ));
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    let frame = app.session_view_screen(0).expect("diff frame");
    assert!(frame.rows.len() >= 4, "the diff fits three steps");
    assert_eq!(frame.list.selected(), 3);
    let shown_top = frame.list.top();
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.session_view_screen(0).expect("diff frame");
    assert_eq!(
        frame.list.top(),
        shown_top + 3,
        "one wheel step shifts the visible rows three"
    );
    assert_eq!(
        frame.list.selected(),
        3,
        "a selection still on screen stays where it was"
    );
}

/// An attached app with release notes holding `bullets` bullets under
/// version 9.9.9.
fn notes_attached(bullets: &[&str]) -> App {
    let mut notes = String::from("## 9.9.9\n");
    for bullet in bullets {
        notes.push_str(bullet);
        notes.push('\n');
    }
    // The launch owns the only 'static store here: leaking keeps the
    // reference the view reads.
    let notes: &'static str = Box::leak(notes.into_boxed_str());
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home({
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
        test_value.version = "9.9.9".to_owned();
        test_value.release_notes = notes;
        test_value.panel_cards = vec!["session".to_owned()];
        test_value
    });
    app.attach(SessionId(SESSION.to_owned()));
    app.set_size(80, 24);
    app
}

/// The wheel over the release-notes view scrolls the view's list, never
/// the conversation under it (`docs/tui.md`, "Swapped views"; see
/// #3578).
#[test]
fn wheel_over_release_notes_scrolls_the_list_not_the_conversation() {
    let mut app = notes_attached(&[
        "- one",
        "- two",
        "- three",
        "- four",
        "- five",
        "- six",
        "- seven",
        "- eight",
        "- nine",
        "- ten",
        "- eleven",
        "- twelve",
        "- thirteen",
        "- fourteen",
        "- fifteen",
        "- sixteen",
        "- seventeen",
        "- eighteen",
        "- nineteen",
        "- twenty",
        "- twenty-one",
        "- twenty-two",
        "- twenty-three",
        "- twenty-four",
        "- twenty-five",
        "- twenty-six",
        "- twenty-seven",
        "- twenty-eight",
        "- twenty-nine",
        "- thirty",
        "- thirty-one",
        "- thirty-two",
    ]);
    long_turns(&mut app, &mut 0, 24);
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    assert_eq!(
        app.open_session_view(SessionView::ReleaseNotes),
        Effect::None
    );
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    let frame = app.session_view_screen(80).expect("notes frame");
    assert!(frame.rows.len() >= 4, "the list fits three steps");
    assert_eq!(frame.list.selected(), 3);
    let shown_top = frame.list.top();
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.session_view_screen(80).expect("notes frame");
    assert_eq!(
        frame.list.top(),
        shown_top + 3,
        "one wheel step shifts the visible rows three"
    );
    assert_eq!(
        frame.list.selected(),
        3,
        "a selection still on screen stays where it was"
    );
}

/// The wheel over the delegates view scrolls the view's list, never the
/// conversation under it (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_over_delegates_scrolls_the_list_not_the_conversation() {
    let mut app = attached(80, 24);
    long_turns(&mut app, &mut 0, 24);
    for n in 1..=26 {
        start_delegate(&mut app, &format!("j_{n}"), "s_dddddddddddddddd");
    }
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    open_delegates(&mut app);
    assert_eq!(selected(&app), 1, "focus starts on the first item row");
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    assert_eq!(selected(&app), 4);
    let shown_top = app.session_view_screen(0).expect("a list frame").list.top();
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    assert_eq!(
        app.session_view_screen(0).expect("a list frame").list.top(),
        shown_top + 3,
        "one wheel step shifts the visible rows three"
    );
    assert_eq!(
        selected(&app),
        4,
        "a selection still on screen stays where it was"
    );
}

/// The wheel over the jobs view scrolls the view's list, never the
/// conversation under it (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_over_jobs_scrolls_the_list_not_the_conversation() {
    let mut app = attached(80, 24);
    long_turns(&mut app, &mut 0, 24);
    for n in 1..=26 {
        start_job(&mut app, &format!("j_{n}"));
    }
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    open_jobs(&mut app);
    assert_eq!(selected(&app), 1, "focus starts on the first item row");
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    assert_eq!(selected(&app), 4);
    let shown_top = app.session_view_screen(0).expect("a list frame").list.top();
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    assert_eq!(
        app.session_view_screen(0).expect("a list frame").list.top(),
        shown_top + 3,
        "one wheel step shifts the visible rows three"
    );
    assert_eq!(
        selected(&app),
        4,
        "a selection still on screen stays where it was"
    );
}

/// The wheel over the all-delegates view scrolls the view's list, never
/// the conversation under it (`docs/tui.md`, "Swapped views"; see
/// #3578).
#[test]
fn wheel_over_all_delegates_scrolls_the_list_not_the_conversation() {
    let mut app = attached(80, 24);
    long_turns(&mut app, &mut 0, 24);
    for n in 1..=26 {
        start_delegate(&mut app, &format!("j_{n}"), "s_dddddddddddddddd");
    }
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    open_all_delegates(&mut app);
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    let before = selected(&app);
    assert_eq!(before, 3);
    let frame = app.session_view_screen(0).expect("delegates frame");
    assert!(frame.rows.len() >= before + 4, "the list fits three steps");
    let shown_top = frame.list.top();
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.session_view_screen(0).expect("delegates frame");
    assert_eq!(
        frame.list.top(),
        shown_top + 3,
        "one wheel step shifts the visible rows three"
    );
    assert_eq!(
        selected(&app),
        before,
        "a selection still on screen stays where it was"
    );
}

/// The wheel over the hooks view scrolls the view's list, never the
/// conversation under it (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_over_hooks_scrolls_the_list_not_the_conversation() {
    let mut app = attached(80, 24);
    long_turns(&mut app, &mut 0, 24);
    // Scroll first, while the wheel still reaches the conversation: the
    // view covers it once open.
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    app.outbox.link = crate::app::Link::Up;
    let query = open_hooks(&mut app);
    let id = query["id"].as_str().unwrap_or_else(|| panic!("a query id"));
    app.on_line(accepted_hooks(
        id,
        json!([
            {"kind": "hook", "extension": "a", "point": "before_tool", "on_failure": "blocking"},
            {"kind": "hook", "extension": "b", "point": "before_tool", "on_failure": "blocking"},
            {"kind": "hook", "extension": "c", "point": "after_tool", "on_failure": "non-blocking"},
            {"kind": "watcher", "extension": "d", "kinds": ["turn_completed"]},
            {"kind": "watcher", "extension": "e", "kinds": ["turn_completed"]},
            {"kind": "hook", "extension": "f", "point": "before_tool", "on_failure": "blocking"},
            {"kind": "hook", "extension": "g", "point": "after_tool", "on_failure": "non-blocking"},
            {"kind": "watcher", "extension": "h", "kinds": ["turn_completed"]},
            {"kind": "hook", "extension": "i", "point": "before_tool", "on_failure": "blocking"},
            {"kind": "watcher", "extension": "j", "kinds": ["turn_completed"]},
            {"kind": "hook", "extension": "k", "point": "before_tool", "on_failure": "blocking"},
            {"kind": "watcher", "extension": "l", "kinds": ["turn_completed"]},
            {"kind": "hook", "extension": "m", "point": "after_tool", "on_failure": "non-blocking"},
            {"kind": "watcher", "extension": "n", "kinds": ["turn_completed"]},
            {"kind": "hook", "extension": "o", "point": "before_tool", "on_failure": "blocking"},
            {"kind": "watcher", "extension": "p", "kinds": ["turn_completed"]},
            {"kind": "hook", "extension": "q", "point": "after_tool", "on_failure": "non-blocking"},
            {"kind": "watcher", "extension": "r", "kinds": ["turn_completed"]},
            {"kind": "hook", "extension": "s", "point": "before_tool", "on_failure": "blocking"},
            {"kind": "watcher", "extension": "t", "kinds": ["turn_completed"]},
            {"kind": "hook", "extension": "u", "point": "after_tool", "on_failure": "non-blocking"},
            {"kind": "watcher", "extension": "v", "kinds": ["turn_completed"]},
            {"kind": "hook", "extension": "w", "point": "before_tool", "on_failure": "blocking"},
            {"kind": "watcher", "extension": "x", "kinds": ["turn_completed"]},
            {"kind": "hook", "extension": "y", "point": "after_tool", "on_failure": "non-blocking"},
            {"kind": "watcher", "extension": "z", "kinds": ["turn_completed"]},
        ]),
    ));
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    let before = selected(&app);
    assert_eq!(before, 3);
    let frame = app.session_view_screen(0).expect("hooks frame");
    assert!(frame.rows.len() >= before + 4, "the list fits three steps");
    let shown_top = frame.list.top();
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.session_view_screen(0).expect("hooks frame");
    assert_eq!(
        frame.list.top(),
        shown_top + 3,
        "one wheel step shifts the visible rows three"
    );
    assert_eq!(
        selected(&app),
        before,
        "a selection still on screen stays where it was"
    );
}

#[test]
fn the_matching_numstat_answer_shows_git_figures_in_the_rows() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 2);
    let (_, targets) = screen(&app, 120, 35);
    assert!(
        targets
            .iter()
            .any(|target| { target.id == TargetId::Panel(PanelSpot::ChangedFiles) })
    );
    let effect = app.on_click(TargetId::Panel(PanelSpot::ChangedFiles));
    let Effect::Send(lines) = effect else {
        panic!("opening the list sends the numstat query, got {effect:?}");
    };
    // In no promised order: find the numstat query by its command.
    let paths: Vec<&str> = ranked(app.panel_state().changes())
        .into_iter()
        .map(|(path, _, _)| path)
        .collect();
    let request: Value = lines
        .iter()
        .map(|line| {
            serde_json::from_str(line).unwrap_or_else(|error| panic!("shell request JSON: {error}"))
        })
        .find(|req: &Value| {
            req["args"]["command"] == crate::changed_files_view::numstat_command(&paths)
        })
        .unwrap_or_else(|| panic!("one request is the numstat query: {lines:?}"));
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    M  file-0.rs  +2 −0"), "{shown}");
    app.on_line(accepted_figures(
        request["id"].as_str().unwrap_or_default(),
        "5\t0\tsrc/file-0.rs\n0\t3\tsrc/file-1.rs\nExit code 0.\n",
        0,
        None,
        false,
    ));
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    D  file-0.rs  +5 −0"), "{shown}");
    assert!(shown.contains("    D  file-1.rs  +0 −3"), "{shown}");
}

#[test]
fn a_rejected_numstat_query_keeps_the_card_figures() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    let (_, targets) = screen(&app, 120, 35);
    assert!(
        targets
            .iter()
            .any(|target| { target.id == TargetId::Panel(PanelSpot::ChangedFiles) })
    );
    let effect = app.on_click(TargetId::Panel(PanelSpot::ChangedFiles));
    let Effect::Send(lines) = effect else {
        panic!("opening the list sends the numstat query, got {effect:?}");
    };
    // In no promised order: find the numstat query by its command.
    let paths: Vec<&str> = ranked(app.panel_state().changes())
        .into_iter()
        .map(|(path, _, _)| path)
        .collect();
    let request: Value = lines
        .iter()
        .map(|line| {
            serde_json::from_str(line).unwrap_or_else(|error| panic!("shell request JSON: {error}"))
        })
        .find(|req: &Value| {
            req["args"]["command"] == crate::changed_files_view::numstat_command(&paths)
        })
        .unwrap_or_else(|| panic!("one request is the numstat query: {lines:?}"));
    app.on_line(rejected_diff(
        SESSION,
        request["id"].as_str().unwrap_or_default(),
        "hub refused",
    ));
    // The figures answer never arrives, so the row stays card and M.
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    M  file-0.rs  +1 −0"), "{shown}");
}

fn files_attached_in(root: &std::path::Path, width: u16, height: u16) -> App {
    let mut app = App::new(root.to_path_buf());
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: root.to_path_buf(),
            project: "-w".to_owned(),
            git: false,
        };
        test_value.panel_cards = vec!["changed_files".to_owned()];
        test_value
    });
    app.attach(SessionId(SESSION.to_owned()));
    app.set_size(width, height);
    app.on_line(Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }));
    let mut status = crate::app::testkit::status(SESSION);
    if let Line::Session(envelope) = &mut status {
        envelope
            .payload
            .insert("workspace".to_owned(), json!(root.display().to_string()));
        envelope
            .payload
            .insert("git".to_owned(), json!({"branch": "main"}));
    }
    app.on_line(status);
    app
}

fn open_figures(app: &mut App, width: u16, height: u16) -> (String, String) {
    let (_, targets) = screen(app, width, height);
    assert!(
        targets
            .iter()
            .any(|target| { target.id == TargetId::Panel(PanelSpot::ChangedFiles) })
    );
    let effect = app.on_click(TargetId::Panel(PanelSpot::ChangedFiles));
    let Effect::Send(lines) = effect else {
        panic!("opening the list sends its queries, got {effect:?}");
    };
    // `docs/tui.md`, "Swapped views" Changed files Figures promises one
    // `git diff --numstat HEAD` when the view opens, and the tracking query
    // carries the untracked line counts Figures requires; in no promised order.
    assert_eq!(lines.len(), 2);
    let paths: Vec<&str> = ranked(app.panel_state().changes())
        .into_iter()
        .map(|(path, _, _)| path)
        .collect();
    let requests: Vec<Value> = lines
        .iter()
        .map(|line| {
            serde_json::from_str(line).unwrap_or_else(|error| panic!("shell request JSON: {error}"))
        })
        .collect();
    let numstat = requests
        .iter()
        .find(|req| req["args"]["command"] == crate::changed_files_view::numstat_command(&paths))
        .unwrap_or_else(|| panic!("one request is the numstat query: {requests:?}"))
        .clone();
    let tracking = requests
        .iter()
        .find(|req| req["args"]["command"] == crate::changed_files_view::tracking_command(&paths))
        .unwrap_or_else(|| panic!("one request is the tracking query: {requests:?}"))
        .clone();
    {
        let mut got: Vec<String> = requests
            .iter()
            .map(|req| {
                req["args"]["command"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect();
        got.sort();
        let mut want = vec![
            crate::changed_files_view::numstat_command(&paths),
            crate::changed_files_view::tracking_command(&paths),
        ];
        want.sort();
        assert_eq!(
            got, want,
            "the view-open sends the numstat and the tracking"
        );
    }
    (
        numstat["id"].as_str().unwrap_or_default().to_owned(),
        tracking["id"].as_str().unwrap_or_default().to_owned(),
    )
}

fn accepted_figures(
    id: &str,
    text: &str,
    exit_code: i32,
    signal: Option<&str>,
    timed_out: bool,
) -> Line {
    session_line(
        SESSION,
        "command_accepted",
        json!({
            "command_id": id,
            "result": {"output": text, "process": {"exit_code": exit_code, "signal": signal, "timed_out": timed_out}},
        }),
        Some("a_1"),
    )
}

#[test]
fn a_numstat_answer_ended_by_a_signal_keeps_the_card_figures() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    let (id, _) = open_figures(&mut app, 120, 35);
    app.on_line(accepted_figures(
        &id,
        "5\t0\tsrc/file-0.rs\n",
        0,
        Some("SIGKILL"),
        false,
    ));
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    M  file-0.rs  +1 −0"), "{shown}");
}

#[test]
fn a_timed_out_numstat_answer_keeps_the_card_figures() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    let (id, _) = open_figures(&mut app, 120, 35);
    app.on_line(accepted_figures(
        &id,
        "5\t0\tsrc/file-0.rs\n",
        0,
        None,
        true,
    ));
    // The figures answer never arrives, so the row stays card and M.
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    M  file-0.rs  +1 −0"), "{shown}");
}

#[test]
fn a_numstat_answer_with_a_failure_exit_keeps_the_card_figures() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    let (id, _) = open_figures(&mut app, 120, 35);
    app.on_line(accepted_figures(
        &id,
        "5\t0\tsrc/file-0.rs\n",
        1,
        None,
        false,
    ));
    // A refused answer stores nothing: the row stays card and M.
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    M  file-0.rs  +1 −0"), "{shown}");
}

#[test]
fn an_empty_numstat_answer_with_exit_zero_counts_untracked_lines() {
    let dir = fakes::TempDir::new("tui-numstat-empty-success");
    std::fs::create_dir_all(dir.path().join("src"))
        .unwrap_or_else(|error| panic!("workspace src: {error}"));
    std::fs::write(dir.path().join("src/file-0.rs"), "a\nb\nc\nd\n")
        .unwrap_or_else(|error| panic!("workspace file: {error}"));
    let mut app = files_attached_in(dir.path(), 120, 35);
    many_changes(&mut app, 1);
    let (numstat_id, tracking_id) = open_figures(&mut app, 120, 35);
    app.on_line(accepted_figures(
        &numstat_id,
        "Exit code 0.\n",
        0,
        None,
        false,
    ));
    app.on_line(accepted_figures(
        &tracking_id,
        "untracked\t4\tsrc/file-0.rs\0\nExit code 0.\n",
        0,
        None,
        false,
    ));
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    A  file-0.rs  +4 −0"), "{shown}");
    let rows: Vec<_> = shown.lines().collect();
    let rule_at = rows
        .iter()
        .position(|row| row.trim_start().starts_with('─'))
        .expect("the totals rule is drawn");
    let totals_at = rows
        .iter()
        .position(|row| row.contains("1 file") && row.contains("+4 −0"))
        .expect("the totals row keeps the count and figures");
    assert_eq!(totals_at, rule_at + 1, "{shown}");
}

#[test]
fn an_empty_numstat_answer_with_a_failure_exit_keeps_the_card_figures() {
    let dir = fakes::TempDir::new("tui-numstat-empty-failure");
    std::fs::create_dir_all(dir.path().join("src"))
        .unwrap_or_else(|error| panic!("workspace src: {error}"));
    std::fs::write(dir.path().join("src/file-0.rs"), "a\nb\nc\nd\n")
        .unwrap_or_else(|error| panic!("workspace file: {error}"));
    let mut app = files_attached_in(dir.path(), 120, 35);
    many_changes(&mut app, 1);
    let (id, _) = open_figures(&mut app, 120, 35);
    app.on_line(accepted_figures(&id, "", 128, None, false));
    let shown = screen(&app, 120, 35).0;
    // The workspace file exists, so its letter stays changed.
    assert!(shown.contains("    M  file-0.rs  +1 −0"), "{shown}");
}

#[test]
fn a_refused_numstat_query_drops_its_late_answer() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    let (id, _) = open_figures(&mut app, 120, 35);
    app.on_line(rejected_diff(SESSION, &id, "hub refused"));
    app.on_line(accepted_figures(
        &id,
        "5\t0\tsrc/file-0.rs\nExit code 0.\n",
        0,
        None,
        false,
    ));
    // The refused query drops its late answer.
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    M  file-0.rs  +1 −0"), "{shown}");
}

#[test]
fn a_refusal_for_another_command_keeps_the_numstat_query_pending() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    let (id, _) = open_figures(&mut app, 120, 35);
    app.on_line(rejected_diff(SESSION, "c_other", "wrong command"));
    app.on_line(accepted_figures(
        &id,
        "5\t0\tsrc/file-0.rs\nExit code 0.\n",
        0,
        None,
        false,
    ));
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    D  file-0.rs  +5 −0"), "{shown}");
}

/// Opens the Changed files list on `app` holding two changed files.
fn open_two_files(app: &mut App) {
    many_changes(app, 2);
    open_files_from_totals(app, 120, 35);
}

/// Opens the first file's diff and answers it with `text`.
fn open_first_diff(app: &mut App, text: &str) {
    let request = command(app.on_key(Key::Enter, now()));
    app.on_line(accepted_diff(
        request["id"].as_str().unwrap_or_default(),
        text,
    ));
}

#[test]
fn ctrl_g_on_the_file_list_opens_the_selected_row_at_line_one() {
    let mut app = files_attached(120, 35);
    open_two_files(&mut app);
    assert_eq!(
        app.on_key(Key::CtrlG, now()),
        Effect::OpenFile(OpenFile {
            path: PathBuf::from("/w/src/file-0.rs"),
            line: Some(1),
        })
    );
}

#[test]
fn ctrl_g_on_the_diff_opens_the_shown_file_at_its_first_hunk() {
    let mut app = files_attached(120, 35);
    open_two_files(&mut app);
    open_first_diff(
        &mut app,
        "diff --git a/src/file-0.rs b/src/file-0.rs\n@@ -1,3 +10,4 @@\n old\n-new\n+new\n@@ -8,2 +20,3 @@\n old\n",
    );
    assert_eq!(
        app.on_key(Key::CtrlG, now()),
        Effect::OpenFile(OpenFile {
            path: PathBuf::from("/w/src/file-0.rs"),
            line: Some(10),
        })
    );
}

#[test]
fn ctrl_g_on_a_diff_with_no_hunk_opens_at_line_one() {
    let mut app = files_attached(120, 35);
    open_two_files(&mut app);
    open_first_diff(&mut app, "diff line\n");
    assert_eq!(
        app.on_key(Key::CtrlG, now()),
        Effect::OpenFile(OpenFile {
            path: PathBuf::from("/w/src/file-0.rs"),
            line: Some(1),
        })
    );
}

#[test]
fn ctrl_g_on_a_rejected_diff_opens_at_line_one() {
    let mut app = files_attached(120, 35);
    open_two_files(&mut app);
    let request = command(app.on_key(Key::Enter, now()));
    app.on_line(rejected_diff(
        SESSION,
        request["id"].as_str().unwrap_or_default(),
        "session refused",
    ));
    assert_eq!(
        app.on_key(Key::CtrlG, now()),
        Effect::OpenFile(OpenFile {
            path: PathBuf::from("/w/src/file-0.rs"),
            line: Some(1),
        })
    );
}

#[test]
fn ctrl_g_on_an_empty_list_opens_nothing() {
    let mut app = files_attached(120, 35);
    assert_eq!(
        app.open_session_view(SessionView::ChangedFiles),
        Effect::None
    );
    assert!(app.session_view_open());
    assert_eq!(app.on_key(Key::CtrlG, now()), Effect::None);
    assert_eq!(app.notices.newest(), None);
}

#[test]
fn a_cell_click_on_open_in_editor_runs_the_same_path_as_ctrl_g() {
    let mut app = files_attached(120, 35);
    open_two_files(&mut app);
    open_first_diff(&mut app, "@@ -1 +1 @@\n-old\n+new\n");
    let wanted = Effect::OpenFile(OpenFile {
        path: PathBuf::from("/w/src/file-0.rs"),
        line: Some(1),
    });
    assert_eq!(app.on_click(TargetId::View(ViewSpot::Cell(0, 1))), wanted);
    assert_eq!(app.on_key(Key::CtrlG, now()), wanted);
}

#[test]
fn ctrl_g_on_the_list_while_offline_still_opens_the_local_file() {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home({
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
        test_value.panel_cards = vec!["changed_files".to_owned()];
        test_value
    });
    app.attach(SessionId(SESSION.to_owned()));
    app.set_size(120, 35);
    many_changes(&mut app, 1);
    app.on_click(TargetId::Panel(PanelSpot::ChangedFiles));
    assert!(app.session_view_open());
    assert_eq!(
        app.on_key(Key::CtrlG, now()),
        Effect::OpenFile(OpenFile {
            path: PathBuf::from("/w/src/file-0.rs"),
            line: Some(1),
        })
    );
}

/// A remote-home app with a hub `remote`: no local workspace, so the
/// Changed files' paths live on the hub.
fn files_remote() -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Remote {
            hub: "box".to_owned(),
        };
        test_value.panel_cards = vec!["changed_files".to_owned()];
        test_value
    });
    let router = crate::remote::Router::new();
    let seam: std::sync::Arc<dyn crate::Configure> =
        std::sync::Arc::new(crate::configure_fake::Fake::new(Vec::new()));
    app.set_remote(std::sync::Arc::new(crate::remote::Remote::new(
        seam,
        "/client".into(),
        router,
    )));
    app.attach(SessionId(SESSION.to_owned()));
    app.set_size(120, 35);
    app.on_line(Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }));
    app
}

#[test]
fn ctrl_g_on_a_remote_terminal_without_a_workspace_shows_the_notice_and_opens_nothing() {
    let mut app = files_remote();
    many_changes(&mut app, 1);
    let effect = app.open_session_view(SessionView::ChangedFiles);
    assert!(app.session_view_open());
    drop(effect);
    assert_eq!(app.on_key(Key::CtrlG, now()), Effect::None);
    assert_eq!(
        app.notices.newest(),
        Some("Not available in this terminal.")
    );
}

/// A remote Changed files app whose session row names workspace `/w`,
/// with the hub link scripted: asked hub lines arrive on `asked`, and
/// `answer`/`reject` fold the reply back into the router.
struct RemoteScript {
    asked: std::sync::mpsc::Receiver<Value>,
    router: Arc<crate::remote::Router>,
}

fn files_remote_scripted() -> (App, RemoteScript) {
    let router = crate::remote::Router::new();
    let seam: Arc<dyn crate::Configure> = Arc::new(crate::configure_fake::Fake::new(Vec::new()));
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Remote {
            hub: "box".to_owned(),
        };
        test_value.panel_cards = vec!["changed_files".to_owned()];
        test_value
    });
    app.attach(SessionId(SESSION.to_owned()));
    app.set_size(120, 35);
    app.on_line(Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }));
    // The session row names the hub-side workspace the Changed files
    // paths address. It folds before the remote exists, so its arrival
    // asks nothing: with a remote it would block for the script.
    app.on_line(session_line(
        SESSION,
        "session_status",
        json!({
            "name": "work", "workspace": "/w", "project": "-w", "state": "idle",
            "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2}, "cost": 0.0, "subscription_cost": 0.0},
            "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
            "git": {"branch": "main"},
        }),
        Some("a_1"),
    ));
    app.set_remote(Arc::new(crate::remote::Remote::new(
        seam,
        "/client".into(),
        Arc::clone(&router),
    )));
    // The hub link attaches last: only the copy's reads and writes use
    // it, and the script answers those.
    let (sending, asked) = std::sync::mpsc::channel();
    let (client, hub) = std::os::unix::net::UnixStream::pair().unwrap();
    router.attach(client);
    std::thread::spawn(move || {
        use std::io::BufRead;
        let mut lines = std::io::BufReader::new(hub).lines();
        while let Some(Ok(line)) = lines.next() {
            if sending.send(serde_json::from_str(&line).unwrap()).is_err() {
                break;
            }
        }
    });
    (app, RemoteScript { asked, router })
}

fn take_hub_line(script: &RemoteScript, what: &str) -> Value {
    fakes::Deadline::after(std::time::Duration::from_secs(10)).recv_or_fail(&script.asked, what)
}

fn accept_hub_line(script: &RemoteScript, line: &Value, result: Value) {
    let accepted = json!({"kind":"command_accepted","ts":1,"schema_version":1,
        "payload":{"command_id":line["id"],"result":result}});
    let line = crate::link::Line::Hub(serde_json::from_value(accepted).unwrap());
    assert!(script.router.route(&line));
}

fn reject_hub_line(script: &RemoteScript, line: &Value, code: &str, message: &str) {
    let rejected = json!({"kind":"command_rejected","ts":1,"schema_version":1,
        "payload":{"command_id":line["id"],"code":code,"message":message}});
    let line = crate::link::Line::Hub(serde_json::from_value(rejected).unwrap());
    assert!(script.router.route(&line));
}

/// The app thread's return: the run's value with the app back. The hub
/// calls inside the run block for the script's answer, so the script
/// stays on the test thread: press, script the answer, then collect.
fn press_ctrl_g(
    app: App,
) -> (
    std::thread::JoinHandle<()>,
    std::sync::mpsc::Receiver<(Effect, App)>,
) {
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let mut app = app;
        let effect = app.on_key(Key::CtrlG, now());
        tx.send((effect, app)).unwrap_or(());
    });
    (handle, rx)
}

/// The editor's return on a thread, for the same script-then-collect
/// reason: `path` is the returned copy, `result` the editor's outcome.
fn close_copy(
    app: App,
    path: PathBuf,
    result: Result<(), String>,
) -> (
    std::thread::JoinHandle<()>,
    std::sync::mpsc::Receiver<(Vec<String>, App)>,
) {
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let mut app = app;
        let lines = app.changed_file_closed(&path, result);
        tx.send((lines, app)).unwrap_or(());
    });
    (handle, rx)
}

fn collect<T>(rx: std::sync::mpsc::Receiver<(T, App)>, what: &str) -> (T, App) {
    fakes::Deadline::after(std::time::Duration::from_secs(10)).recv_or_fail(&rx, what)
}

/// Opens the Changed files list with one file on the scripted remote.
fn open_remote_list(app: &mut App) {
    many_changes(app, 1);
    let effect = app.open_session_view(SessionView::ChangedFiles);
    assert!(app.session_view_open());
    drop(effect);
}

/// Opens the hub copy for `src/file-0.rs` through Ctrl+G: the read
/// answers `text` with `version`, and the pressed effect opens the
/// temporary copy. Returns the app back with the copy's path.
fn open_remote_copy(
    mut app: App,
    script: &RemoteScript,
    text: &str,
    version: &str,
) -> (App, PathBuf) {
    open_remote_list(&mut app);
    let (handle, rx) = press_ctrl_g(app);
    let asked = take_hub_line(script, "the workspace read");
    assert_eq!(asked["command"], "read_workspace_file");
    assert_eq!(
        asked["args"],
        json!({"workspace": "/w", "path": "src/file-0.rs"})
    );
    accept_hub_line(script, &asked, json!({"text": text, "version": version}));
    let (effect, app) = collect(rx, "the workspace read");
    handle.join().unwrap();
    let Effect::OpenFile(opened) = effect else {
        panic!("Ctrl+G opens the hub copy, got {effect:?}");
    };
    assert_eq!(opened.line, Some(1));
    assert_ne!(opened.path, PathBuf::from("/w/src/file-0.rs"));
    (app, opened.path)
}

#[test]
fn ctrl_g_on_a_remote_terminal_fetches_the_hub_file_and_opens_the_copy() {
    let (app, script) = files_remote_scripted();
    let (app, temp) = open_remote_copy(app, &script, "hub text\n", "v9");
    assert_eq!(
        std::fs::read_to_string(&temp).unwrap(),
        "hub text\n",
        "the copy holds the hub file's text"
    );
    assert_eq!(app.notices.newest(), None);
    drop((app, script));
}

#[test]
fn returning_the_remote_copy_stores_it_and_rereads() {
    let (app, script) = files_remote_scripted();
    let (app, temp) = open_remote_copy(app, &script, "hub text\n", "v9");
    std::fs::write(&temp, "edited\n").unwrap();
    let (handle, rx) = close_copy(app, temp.clone(), Ok(()));
    let asked = take_hub_line(&script, "the workspace write");
    assert_eq!(asked["command"], "write_workspace_file");
    assert_eq!(
        asked["args"],
        json!({"workspace": "/w", "path": "src/file-0.rs", "text": "edited\n", "version": "v9"})
    );
    accept_hub_line(&script, &asked, json!({}));
    let (lines, mut app) = collect(rx, "the workspace write");
    handle.join().unwrap();
    // `docs/tui.md`, "Swapped views": the view reads the file's diff,
    // numstat and tracking again. That promises all three requests,
    // in no promised order.
    assert_eq!(lines.len(), 3);
    let mut got: Vec<String> = shell_requests(&lines)
        .iter()
        .map(|request| {
            request["args"]["command"]
                .as_str()
                .expect("shell request carries a command string")
                .to_owned()
        })
        .collect();
    got.sort();
    let mut want = vec![
        diff_command("src/file-0.rs"),
        numstat_command(&["src/file-0.rs"]),
        crate::changed_files_view::tracking_command(&["src/file-0.rs"]),
    ];
    want.sort();
    assert_eq!(
        got, want,
        "the reread sends the diff, the numstat and the tracking"
    );
    assert_eq!(app.notices.newest(), None);
    // The holder is spent: closing the same copy again sends nothing.
    assert!(app.changed_file_closed(&temp, Ok(())).is_empty());
}

#[test]
fn a_hub_side_edit_leaves_the_remote_copy_unwritten_with_the_notice_but_still_rereads() {
    let (app, script) = files_remote_scripted();
    let (app, temp) = open_remote_copy(app, &script, "hub text\n", "v9");
    std::fs::write(&temp, "lost\n").unwrap();
    let (handle, rx) = close_copy(app, temp, Ok(()));
    let asked = take_hub_line(&script, "the stale workspace write");
    assert_eq!(asked["command"], "write_workspace_file");
    reject_hub_line(
        &script,
        &asked,
        "stale_request",
        "/w/src/file-0.rs changed since it was read.",
    );
    let (lines, app) = collect(rx, "the stale workspace write");
    handle.join().unwrap();
    assert_eq!(
        app.notices.newest(),
        Some("/w/src/file-0.rs changed since it was read.")
    );
    // `docs/tui.md`, "Swapped views": the view still reads the diff,
    // numstat and tracking again. That promises all three requests,
    // in no promised order.
    assert_eq!(lines.len(), 3);
    let mut got: Vec<String> = shell_requests(&lines)
        .iter()
        .map(|request| {
            request["args"]["command"]
                .as_str()
                .expect("shell request carries a command string")
                .to_owned()
        })
        .collect();
    got.sort();
    let mut want = vec![
        diff_command("src/file-0.rs"),
        numstat_command(&["src/file-0.rs"]),
        crate::changed_files_view::tracking_command(&["src/file-0.rs"]),
    ];
    want.sort();
    assert_eq!(
        got, want,
        "the reread sends the diff, the numstat and the tracking"
    );
}

#[test]
fn a_failed_editor_return_drops_the_remote_copy_without_storing() {
    let (app, script) = files_remote_scripted();
    let (app, temp) = open_remote_copy(app, &script, "hub text\n", "v9");
    let (handle, rx) = close_copy(app, temp.clone(), Err("editor failed".to_owned()));
    let (lines, mut app) = collect(rx, "the failed editor return");
    handle.join().unwrap();
    assert_eq!(app.notices.newest(), Some("editor failed"));
    assert_eq!(lines.len(), 3);
    assert!(script.asked.try_recv().is_err());
    // The holder is spent without a write: closing again sends nothing.
    assert!(app.changed_file_closed(&temp, Ok(())).is_empty());
}

#[test]
fn returning_the_remote_copy_with_the_view_closed_still_stores_it() {
    let (app, script) = files_remote_scripted();
    let (mut app, temp) = open_remote_copy(app, &script, "hub text\n", "v9");
    std::fs::write(&temp, "edited\n").unwrap();
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(!app.session_view_open());
    let (handle, rx) = close_copy(app, temp, Ok(()));
    let asked = take_hub_line(&script, "the closed-view workspace write");
    assert_eq!(asked["command"], "write_workspace_file");
    accept_hub_line(&script, &asked, json!({}));
    let (lines, app) = collect(rx, "the closed-view workspace write");
    handle.join().unwrap();
    assert!(lines.is_empty());
    assert_eq!(app.notices.newest(), None);
}

#[test]
fn a_remote_numstat_answer_matches_hub_absolute_paths_by_the_viewed_workspace() {
    let (mut app, _script) = files_remote_scripted();
    // The hub syncs absolute workspace paths while its git answers
    // repository-relative ones, as production does.
    app.on_line(changes_line(&[("/w/src/file-0.rs", 1, 0)]));
    let Effect::Send(lines) = app.open_session_view(SessionView::ChangedFiles) else {
        panic!("opening the list sends the numstat query");
    };
    // `docs/tui.md`, "Swapped views" Changed files Figures promises the
    // numstat query plus the tracking line counts; in no promised order,
    // so find the numstat query by its command.
    assert_eq!(lines.len(), 2);
    let request: Value = lines
        .iter()
        .map(|line| {
            serde_json::from_str(line).unwrap_or_else(|error| panic!("shell request JSON: {error}"))
        })
        .find(|req: &Value| {
            req["args"]["command"]
                == crate::changed_files_view::numstat_command(&["/w/src/file-0.rs"])
        })
        .unwrap_or_else(|| panic!("one request is the numstat query: {lines:?}"));
    app.on_line(accepted_figures(
        request["id"].as_str().unwrap_or_default(),
        "2\t0\tsrc/file-0.rs\nExit code 0.\n",
        0,
        None,
        false,
    ));
    let shown = screen(&app, 120, 35).0;
    // A remote terminal has no local root to stat, so the letter stays
    // changed.
    assert!(shown.contains("    M  file-0.rs  +2 −0"), "{shown}");
}

#[test]
fn a_remote_reported_deletion_draws_d_without_a_local_root() {
    let (mut app, _script) = files_remote_scripted();
    // The card holds the hub workspace path while git answers
    // repository-relative ones, as production does.
    app.on_line(changes_line(&[("/w/src/file-0.rs", 1, 0)]));
    let Effect::Send(lines) = app.open_session_view(SessionView::ChangedFiles) else {
        panic!("opening the list sends its queries");
    };
    // `docs/tui.md`, "Swapped views" Changed files Figures promises the
    // numstat query plus the tracking line counts; in no promised order,
    // so find each by its command.
    assert_eq!(lines.len(), 2);
    let requests: Vec<Value> = lines
        .iter()
        .map(|line| {
            serde_json::from_str(line).unwrap_or_else(|error| panic!("shell request JSON: {error}"))
        })
        .collect();
    let numstat = requests
        .iter()
        .find(|req| {
            req["args"]["command"]
                == crate::changed_files_view::numstat_command(&["/w/src/file-0.rs"])
        })
        .unwrap_or_else(|| panic!("one request is the numstat query: {requests:?}"))
        .clone();
    let tracking = requests
        .iter()
        .find(|req| {
            req["args"]["command"]
                == crate::changed_files_view::tracking_command(&["/w/src/file-0.rs"])
        })
        .unwrap_or_else(|| panic!("one request is the tracking query: {requests:?}"))
        .clone();
    app.on_line(accepted_figures(
        numstat["id"].as_str().unwrap_or_default(),
        "2\t0\tsrc/file-0.rs\nExit code 0.\n",
        0,
        None,
        false,
    ));
    app.on_line(accepted_figures(
        tracking["id"].as_str().unwrap_or_default(),
        "deleted\t\t/w/src/file-0.rs\0\nExit code 0.\n",
        0,
        None,
        false,
    ));
    // No local root exists to stat: only the hub-reported deletion
    // draws D.
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    D  file-0.rs  +2 −0"), "{shown}");
}

/// The workspace path of the first changed file.
fn first_file() -> PathBuf {
    PathBuf::from("/w/src/file-0.rs")
}

/// The shell requests `lines` carry, in order.
fn shell_requests(lines: &[String]) -> Vec<Value> {
    lines
        .iter()
        .map(|line| {
            serde_json::from_str(line).unwrap_or_else(|error| panic!("shell request JSON: {error}"))
        })
        .collect()
}

#[test]
fn returning_from_the_editor_resends_the_diff_and_the_numstat_lines() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    open_files_from_totals(&mut app, 120, 35);
    open_first_diff(&mut app, "@@ -1 +1 @@\n-old\n+new\n");
    let lines = app.changed_file_closed(&first_file(), Ok(()));
    assert_eq!(lines.len(), 3);
    let requests = shell_requests(&lines);
    for request in &requests {
        assert_eq!(request["command"], "shell");
        assert_eq!(request["session_id"], SESSION);
        assert_eq!(request["args"]["send"], false);
    }
    assert_eq!(
        requests[0]["args"]["command"],
        diff_command("src/file-0.rs")
    );
    assert_eq!(
        requests[1]["args"]["command"],
        numstat_command(&["src/file-0.rs"])
    );
    assert_eq!(
        requests[2]["args"]["command"],
        crate::changed_files_view::tracking_command(&["src/file-0.rs"])
    );
    assert_eq!(app.notices.newest(), None);
}

#[test]
fn a_failing_editor_return_notices_and_still_resends_both_lines() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    open_files_from_totals(&mut app, 120, 35);
    open_first_diff(&mut app, "@@ -1 +1 @@\n-old\n+new\n");
    let lines = app.changed_file_closed(&first_file(), Err("editor failed".to_owned()));
    assert_eq!(lines.len(), 3);
    let requests = shell_requests(&lines);
    assert_eq!(
        requests[0]["args"]["command"],
        diff_command("src/file-0.rs")
    );
    assert_eq!(
        requests[1]["args"]["command"],
        numstat_command(&["src/file-0.rs"])
    );
    assert_eq!(
        requests[2]["args"]["command"],
        crate::changed_files_view::tracking_command(&["src/file-0.rs"])
    );
    assert_eq!(app.notices.newest(), Some("editor failed"));
}

#[test]
fn the_resent_requests_fill_the_diff_and_move_the_row_when_they_answer() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    open_files_from_totals(&mut app, 120, 35);
    open_first_diff(&mut app, "old hunk\n");
    let lines = app.changed_file_closed(&first_file(), Ok(()));
    assert_eq!(lines.len(), 3);
    let requests = shell_requests(&lines);
    let ids: Vec<&str> = requests
        .iter()
        .map(|request| request["id"].as_str().unwrap_or_default())
        .collect();
    app.on_line(accepted_diff(ids[0], "new hunk\n"));
    app.on_line(accepted_figures(
        ids[1],
        "5\t0\tsrc/file-0.rs\nExit code 0.\n",
        0,
        None,
        false,
    ));
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("new hunk"), "{shown}");
    assert_eq!(app.on_edit(Edit::Left), Effect::None);
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    D  file-0.rs  +5 −0"), "{shown}");
}

#[test]
fn an_empty_diff_answer_marks_the_path_so_its_row_turns_dim() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 2);
    let (numstat_id, _) = open_figures(&mut app, 120, 35);
    app.on_line(accepted_figures(
        &numstat_id,
        "2\t0\tsrc/file-0.rs\n0\t1\tsrc/file-1.rs\nExit code 0.\n",
        0,
        None,
        false,
    ));
    let request = command(app.on_key(Key::Enter, now()));
    app.on_line(accepted_diff_exited(
        request["id"].as_str().unwrap_or_default(),
        "Exit code 0.\n",
        0,
    ));
    let shown = screen(&app, 120, 35).0;
    assert!(
        shown.contains("No changes against HEAD: committed or undone since Fiber changed it."),
        "{shown}"
    );
    assert_eq!(app.on_edit(Edit::Left), Effect::None);
    let frame = app.session_view_screen(0).expect("changed-files frame");
    let text: String = frame.rows[1].iter().map(|cell| cell.0.as_str()).collect();
    assert_eq!(text, "    ·  file-0.rs  no changes");
    assert!(
        frame.rows[1]
            .iter()
            .all(|(_, _, ink)| matches!(ink, crate::swapped::Ink::Muted))
    );
    // The unmarked file keeps its figures.
    let text: String = frame.rows[2].iter().map(|cell| cell.0.as_str()).collect();
    assert_eq!(text, "    D  file-1.rs  +0 −1");
}

#[test]
fn a_later_diff_answer_unmarks_the_path_so_its_row_returns() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 2);
    let (numstat_id, _) = open_figures(&mut app, 120, 35);
    app.on_line(accepted_figures(
        &numstat_id,
        "2\t0\tsrc/file-0.rs\n0\t1\tsrc/file-1.rs\nExit code 0.\n",
        0,
        None,
        false,
    ));
    let request = command(app.on_key(Key::Enter, now()));
    let id = request["id"].as_str().unwrap_or_default().to_owned();
    app.on_line(accepted_diff_exited(&id, "Exit code 0.\n", 0));
    assert_eq!(app.on_edit(Edit::Left), Effect::None);
    assert!(
        screen(&app, 120, 35)
            .0
            .contains("    ·  file-0.rs  no changes")
    );
    let request = command(app.on_key(Key::Enter, now()));
    app.on_line(accepted_diff(
        request["id"].as_str().unwrap_or_default(),
        "@@ -1 +1 @@\n-old\n+new\n",
    ));
    assert_eq!(app.on_edit(Edit::Left), Effect::None);
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    D  file-0.rs  +2 −0"), "{shown}");
    assert!(!shown.contains("no changes"), "{shown}");
}

#[test]
fn an_untracked_path_s_diff_answer_is_lines_so_its_row_never_dims() {
    // An untracked file's diff reads through --no-index as lines, never
    // empty, so its answer keeps the row on its line count as added.
    let dir = fakes::TempDir::new("tui-numstat-untracked-lines");
    std::fs::create_dir_all(dir.path().join("src"))
        .unwrap_or_else(|error| panic!("workspace src: {error}"));
    std::fs::write(dir.path().join("src/file-0.rs"), "a\nb\nc\nd\n")
        .unwrap_or_else(|error| panic!("workspace file: {error}"));
    let mut app = files_attached_in(dir.path(), 120, 35);
    many_changes(&mut app, 1);
    let (numstat_id, tracking_id) = open_figures(&mut app, 120, 35);
    app.on_line(accepted_figures(
        &numstat_id,
        "Exit code 0.\n",
        0,
        None,
        false,
    ));
    app.on_line(accepted_figures(
        &tracking_id,
        "untracked\t4\tsrc/file-0.rs\0\nExit code 0.\n",
        0,
        None,
        false,
    ));
    assert!(screen(&app, 120, 35).0.contains("    A  file-0.rs  +4 −0"));
    let request = command(app.on_key(Key::Enter, now()));
    app.on_line(accepted_diff(
        request["id"].as_str().unwrap_or_default(),
        "diff --git a/src/file-0.rs b/src/file-0.rs\n@@ -0,0 +1,4 @@\n+a\n+b\n+c\n+d\n",
    ));
    assert_eq!(app.on_edit(Edit::Left), Effect::None);
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    A  file-0.rs  +4 −0"), "{shown}");
    assert!(!shown.contains("no changes"), "{shown}");
}

#[test]
fn returning_from_the_editor_with_an_empty_diff_marks_the_path_dim() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    open_files_from_totals(&mut app, 120, 35);
    open_first_diff(&mut app, "@@ -1 +1 @@\n-old\n+new\n");
    let lines = app.changed_file_closed(&first_file(), Ok(()));
    assert_eq!(lines.len(), 3);
    let requests = shell_requests(&lines);
    let id = requests[0]["id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(
        requests[2]["args"]["command"],
        crate::changed_files_view::tracking_command(&["src/file-0.rs"])
    );
    app.on_line(accepted_diff_exited(&id, "Exit code 0.\n", 0));
    let shown = screen(&app, 120, 35).0;
    assert!(
        shown.contains("No changes against HEAD: committed or undone since Fiber changed it."),
        "{shown}"
    );
    assert_eq!(app.on_edit(Edit::Left), Effect::None);
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    ·  file-0.rs  no changes"), "{shown}");
}

#[test]
fn a_locally_deleted_file_draws_d_in_removed() {
    let dir = fakes::TempDir::new("tui-changed-files-deleted");
    std::fs::create_dir_all(dir.path().join("src"))
        .unwrap_or_else(|error| panic!("workspace src: {error}"));
    std::fs::write(dir.path().join("src/file-0.rs"), "a\n")
        .unwrap_or_else(|error| panic!("workspace file: {error}"));
    let mut app = files_attached_in(dir.path(), 120, 35);
    many_changes(&mut app, 1);
    let (numstat_id, _) = open_figures(&mut app, 120, 35);
    // The presence read stays off until the figures answer arrives.
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    M  file-0.rs  +1 −0"), "{shown}");
    app.on_line(accepted_figures(
        &numstat_id,
        "Exit code 0.\n",
        0,
        None,
        false,
    ));
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    M  file-0.rs  +1 −0"), "{shown}");
    std::fs::remove_file(dir.path().join("src/file-0.rs"))
        .unwrap_or_else(|error| panic!("delete workspace file: {error}"));
    // The presence read runs at frame time, so no reopen is needed.
    let frame = app.session_view_screen(0).expect("changed-files frame");
    let text: String = frame.rows[1].iter().map(|cell| cell.0.as_str()).collect();
    assert_eq!(text, "    D  file-0.rs  +1 −0");
    assert!(matches!(
        frame.rows[1][1].2,
        crate::swapped::Ink::Role(crate::theme::Role::Removed)
    ));
    // Restoring the file flips its letter back to changed.
    std::fs::write(dir.path().join("src/file-0.rs"), "a\n")
        .unwrap_or_else(|error| panic!("restore workspace file: {error}"));
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    M  file-0.rs  +1 −0"), "{shown}");
}

#[test]
fn returning_with_the_view_closed_sends_nothing() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    open_files_from_totals(&mut app, 120, 35);
    open_first_diff(&mut app, "@@ -1 +1 @@\n-old\n+new\n");
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(!app.session_view_open());
    assert!(app.changed_file_closed(&first_file(), Ok(())).is_empty());
    assert_eq!(app.notices.newest(), None);
}

#[test]
fn returning_for_a_path_outside_the_workspace_sends_nothing() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    open_files_from_totals(&mut app, 120, 35);
    assert!(
        app.changed_file_closed(std::path::Path::new("/elsewhere/f.txt"), Ok(()))
            .is_empty()
    );
    assert_eq!(app.notices.newest(), None);
}

#[test]
fn returning_for_an_undecodable_path_sends_nothing() {
    use std::os::unix::ffi::OsStrExt;
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    open_files_from_totals(&mut app, 120, 35);
    let path = PathBuf::from("/w").join(std::ffi::OsStr::from_bytes(b"\xff.txt"));
    assert!(app.changed_file_closed(&path, Ok(())).is_empty());
    assert_eq!(app.notices.newest(), None);
}

// Part of #3696: the figures, diff and hooks answers route by tag.

#[test]
fn figures_answer_reaches_its_handler_and_settles_its_tag() {
    use crate::app::Waiting;
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 2);
    let (id, _) = open_figures(&mut app, 120, 35);
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::Figures));
    app.on_line(accepted_figures(
        &id,
        "5\t0\tsrc/file-0.rs\n0\t3\tsrc/file-1.rs\nExit code 0.\n",
        0,
        None,
        false,
    ));
    assert_eq!(app.outbox.waiting(&id), None);
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    D  file-0.rs  +5 −0"), "{shown}");
    assert!(shown.contains("    D  file-1.rs  +0 −3"), "{shown}");
}

#[test]
fn figures_refusal_settles_its_tag_and_keeps_the_card_figures() {
    use crate::app::Waiting;
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    let (id, _) = open_figures(&mut app, 120, 35);
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::Figures));
    app.on_line(rejected_diff(SESSION, &id, "hub refused"));
    assert_eq!(app.outbox.waiting(&id), None);
    // The figures answer never arrives, so the row stays card and M.
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    M  file-0.rs  +1 −0"), "{shown}");
}

#[test]
fn the_tracking_query_runs_on_the_same_side_and_channel() {
    use crate::app::Waiting;
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 2);
    let (numstat_id, tracking_id) = open_figures(&mut app, 120, 35);
    assert_ne!(numstat_id, tracking_id);
    assert_eq!(app.outbox.waiting(&numstat_id), Some(Waiting::Figures));
    assert_eq!(app.outbox.waiting(&tracking_id), Some(Waiting::Figures));
}

#[test]
fn the_fold_answers_in_either_order() {
    for tracking_first in [false, true] {
        let mut app = files_attached(120, 35);
        many_changes(&mut app, 2);
        let (numstat_id, tracking_id) = open_figures(&mut app, 120, 35);
        let numstat = accepted_figures(
            &numstat_id,
            "2\t0\tsrc/file-0.rs\nExit code 0.\n",
            0,
            None,
            false,
        );
        let tracking = accepted_figures(&tracking_id, "Exit code 0.\n", 0, None, false);
        if tracking_first {
            app.on_line(tracking);
            // The figures answer is still missing: the rows hold.
            assert!(screen(&app, 120, 35).0.contains("    M  file-0.rs  +2 −0"));
            app.on_line(numstat);
        } else {
            app.on_line(numstat);
            // The tracking answer is still missing: git figures show
            // with M, and nothing joins no-diff yet.
            let shown = screen(&app, 120, 35).0;
            assert!(shown.contains("    D  file-0.rs  +2 −0"), "{shown}");
            assert!(shown.contains("    D  file-1.rs  +1 −0"), "{shown}");
            app.on_line(tracking);
        }
        let shown = screen(&app, 120, 35).0;
        assert!(shown.contains("    D  file-0.rs  +2 −0"), "{shown}");
        assert!(shown.contains("    ·  file-1.rs  no changes"), "{shown}");
    }
}

#[test]
fn a_deleted_path_with_a_row_draws_d() {
    let dir = fakes::TempDir::new("tui-tracking-deleted");
    std::fs::create_dir_all(dir.path().join("src"))
        .unwrap_or_else(|error| panic!("workspace src: {error}"));
    std::fs::write(dir.path().join("src/file-0.rs"), "a\n")
        .unwrap_or_else(|error| panic!("workspace file: {error}"));
    let mut app = files_attached_in(dir.path(), 120, 35);
    many_changes(&mut app, 1);
    let (numstat_id, tracking_id) = open_figures(&mut app, 120, 35);
    app.on_line(accepted_figures(
        &numstat_id,
        "1\t0\tsrc/file-0.rs\nExit code 0.\n",
        0,
        None,
        false,
    ));
    app.on_line(accepted_figures(
        &tracking_id,
        "deleted\t\tsrc/file-0.rs\0\nExit code 0.\n",
        0,
        None,
        false,
    ));
    // The file exists locally: only the query-reported deletion draws D.
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    D  file-0.rs  +1 −0"), "{shown}");
}

#[test]
fn a_stale_tracking_answer_folds_nowhere() {
    use crate::app::Waiting;
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    let (_, tracking_id) = open_figures(&mut app, 120, 35);
    // A new view-open replaces the request: the late answer for the
    // old id settles its tag but folds nowhere.
    open_files_from_totals(&mut app, 120, 35);
    assert_eq!(app.outbox.waiting(&tracking_id), Some(Waiting::Figures));
    app.on_line(accepted_figures(
        &tracking_id,
        "untracked\t9\tsrc/file-0.rs\0\nExit code 0.\n",
        0,
        None,
        false,
    ));
    assert_eq!(app.outbox.waiting(&tracking_id), None);
    let shown = screen(&app, 120, 35).0;
    assert!(!shown.contains("no changes"), "{shown}");
    assert!(!shown.contains("    A  file-0.rs"), "{shown}");
}

#[test]
fn a_tracking_refusal_settles_its_tag_and_keeps_the_card_figures() {
    use crate::app::Waiting;
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    let (_, tracking_id) = open_figures(&mut app, 120, 35);
    assert_eq!(app.outbox.waiting(&tracking_id), Some(Waiting::Figures));
    app.on_line(rejected_diff(SESSION, &tracking_id, "hub refused"));
    assert_eq!(app.outbox.waiting(&tracking_id), None);
    // Without tracking no class applies: the row stays card and M.
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    M  file-0.rs  +1 −0"), "{shown}");
}

#[test]
fn a_tracking_answer_ended_by_a_signal_keeps_the_card_figures() {
    // `answered_tracking` rejects a signalled run, as with numstat:
    // flipping `||` to `&&` accepts the signalled tracking and fails here.
    // The numstat answer omits the file, so the presence read draws `D`:
    // an accepted tracking would draw `A` instead.
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    let (numstat_id, tracking_id) = open_figures(&mut app, 120, 35);
    app.on_line(accepted_figures(
        &numstat_id,
        "Exit code 0.\n",
        0,
        None,
        false,
    ));
    app.on_line(accepted_figures(
        &tracking_id,
        "untracked\t1\tsrc/file-0.rs\0\nExit code 0.\n",
        0,
        Some("SIGKILL"),
        false,
    ));
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    D  file-0.rs  +1 −0"), "{shown}");
    assert!(!shown.contains("    A  file-0.rs"), "{shown}");
}

#[test]
fn a_refusal_for_another_command_keeps_the_tracking_query_pending() {
    // `session_views_refused` clears only the matching tracking tag:
    // flipping `==` to `!=` clears it on the wrong id and fails here.
    use crate::app::Waiting;
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    let (numstat_id, tracking_id) = open_figures(&mut app, 120, 35);
    app.on_line(rejected_diff(SESSION, "c_other", "wrong command"));
    assert_eq!(
        app.outbox.waiting(&tracking_id),
        Some(Waiting::Figures),
        "the tracking query stays pending after another command's refusal"
    );
    // The stale rejection leaves the live tracking request intact: the
    // later tracking answer still folds. With `!=` the stale rejection
    // would clear the live request and the tracking answer would fold
    // nowhere, leaving the card figures with `D`.
    app.on_line(accepted_figures(
        &numstat_id,
        "Exit code 0.\n",
        0,
        None,
        false,
    ));
    app.on_line(accepted_figures(
        &tracking_id,
        "untracked\t1\tsrc/file-0.rs\0\nExit code 0.\n",
        0,
        None,
        false,
    ));
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    A  file-0.rs  +1 −0"), "{shown}");
}

#[test]
fn a_second_figures_answer_after_settle_changes_nothing() {
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 2);
    let (id, _) = open_figures(&mut app, 120, 35);
    app.on_line(accepted_figures(
        &id,
        "5\t0\tsrc/file-0.rs\n0\t3\tsrc/file-1.rs\nExit code 0.\n",
        0,
        None,
        false,
    ));
    app.on_line(accepted_figures(
        &id,
        "9\t9\tsrc/file-0.rs\n9\t9\tsrc/file-1.rs\nExit code 0.\n",
        0,
        None,
        false,
    ));
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("    D  file-0.rs  +5 −0"), "{shown}");
    assert!(shown.contains("    D  file-1.rs  +0 −3"), "{shown}");
}

#[test]
fn diff_answer_reaches_its_handler_and_settles_its_tag() {
    use crate::app::Waiting;
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    open_files_from_totals(&mut app, 120, 35);
    let request = command(app.on_key(Key::Enter, now()));
    let id = request["id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::Diff));
    let before = app.lines();
    app.on_line(accepted_diff(&id, "diff line\n"));
    assert_eq!(app.outbox.waiting(&id), None);
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("diff line"), "{shown}");
    assert_eq!(app.lines(), before);
}

#[test]
fn diff_refusal_settles_its_tag_and_shows_its_message() {
    use crate::app::Waiting;
    let mut app = files_attached(120, 35);
    many_changes(&mut app, 1);
    open_files_from_totals(&mut app, 120, 35);
    let request = command(app.on_key(Key::Enter, now()));
    let id = request["id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::Diff));
    app.on_line(rejected_diff(SESSION, &id, "session refused"));
    assert_eq!(app.outbox.waiting(&id), None);
    let shown = screen(&app, 120, 35).0;
    assert!(shown.contains("session refused"), "{shown}");
}

#[test]
fn hooks_answer_reaches_its_handler_and_settles_its_tag() {
    use crate::app::Waiting;
    let mut app = files_attached(80, 24);
    let first = open_hooks(&mut app);
    let id = first["id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::Hooks));
    app.on_line(accepted_hooks(
        &id,
        json!([
            {"kind": "hook", "extension": "ext", "point": "before_tool", "on_failure": "blocking"},
        ]),
    ));
    assert_eq!(app.outbox.waiting(&id), None);
    let shown = screen(&app, 80, 24).0;
    assert!(shown.contains("ext"), "{shown}");
}

#[test]
fn hooks_refusal_settles_its_tag_and_keeps_no_rows() {
    use crate::app::Waiting;
    let mut app = files_attached(80, 24);
    let first = open_hooks(&mut app);
    let id = first["id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::Hooks));
    app.on_line(rejected_diff(SESSION, &id, "gone"));
    assert_eq!(app.outbox.waiting(&id), None);
    let shown = screen(&app, 80, 24).0;
    assert!(shown.contains("No hooks"), "{shown}");
}

#[test]
fn a_hub_rejection_for_hooks_drops_its_request_and_its_tag() {
    use crate::app::Waiting;
    let mut app = files_attached(80, 24);
    let first = open_hooks(&mut app);
    let id = first["id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::Hooks));
    app.on_line(hub_rejected(&id, "hub refused"));
    assert_eq!(app.outbox.waiting(&id), None);
    // A late session answer finds no hooks request and folds nowhere:
    // the view keeps showing that it holds no rows.
    app.on_line(accepted_hooks(
        &id,
        json!([{"kind": "hook", "extension": "ext", "point": "before_tool", "on_failure": "blocking"}]),
    ));
    let shown = screen(&app, 80, 24).0;
    assert!(shown.contains("No hooks"), "{shown}");
    assert!(!shown.contains("ext"), "{shown}");
}

/// The cells of the `/usage` row labelled `label`.
fn usage_row<'a>(shown: &'a str, label: &str) -> Vec<&'a str> {
    shown
        .lines()
        .find_map(|line| line.split_once(label))
        .map(|(_, cells)| cells.split_whitespace().collect())
        .unwrap_or_default()
}

#[test]
fn delegate_spend_during_a_turn_is_in_that_turn_in_usage() {
    let mut app = attached(80, 24);
    app.on_line(turn_started("t1"));
    // The parent's copy of a delegate's call carries no `turn_id`.
    app.on_line(session_line(
        SESSION,
        "usage_recorded",
        json!({"generation_id": "g1", "model": "model/d",
            "tokens": {"input": 12, "cache_read": 0, "cache_write": {}, "output": 0},
            "input_bytes": 0, "cost": 0.25, "origin_session_id": OTHER}),
        None,
    ));
    app.on_line(session_line_in_turn(
        SESSION,
        "turn_completed",
        "t1",
        json!({"outcome": "completed"}),
        None,
    ));
    let (conversation, _) = screen(&app, 80, 24);
    assert!(
        conversation.contains("▣ completed · 12 tokens · $0.25"),
        "{conversation}"
    );
    open_usage(&mut app);
    let (shown, _) = screen(&app, 80, 24);
    assert_eq!(usage_row(&shown, "turn 1"), ["12", "$0.25"], "{shown}");
    assert!(!shown.contains("outside a turn"), "{shown}");
}

#[test]
fn usage_places_a_late_delegate_line_where_the_closing_line_does() {
    let mut app = attached(80, 24);
    let delegate = |cost: f64| {
        session_line(
            SESSION,
            "usage_recorded",
            json!({"generation_id": "g1", "model": "model/d",
                "tokens": {"input": 12, "cache_read": 0, "cache_write": {}, "output": 0},
                "input_bytes": 0, "cost": cost, "origin_session_id": OTHER}),
            None,
        )
    };
    app.on_line(turn_started("t1"));
    // The process died mid-turn, so the resume cuts the turn short.
    app.on_line(session_line(
        SESSION,
        "fiber_started",
        json!({"version": "1", "pid": 1, "resumed": true}),
        None,
    ));
    app.on_line(delegate(0.25));
    open_usage(&mut app);
    let (shown, _) = screen(&app, 80, 24);
    assert_eq!(usage_row(&shown, "turn 1"), ["–", "–"], "{shown}");
    assert_eq!(
        usage_row(&shown, "outside a turn"),
        ["12", "$0.25"],
        "{shown}"
    );
    // A correction during the next turn is counted on that turn's ▣ line.
    app.on_line(turn_started("t2"));
    app.on_line(delegate(0.5));
    app.on_line(session_line_in_turn(
        SESSION,
        "turn_completed",
        "t2",
        json!({"outcome": "completed"}),
        None,
    ));
    let (shown, _) = screen(&app, 80, 24);
    assert_eq!(usage_row(&shown, "turn 1"), ["–", "–"], "{shown}");
    assert_eq!(usage_row(&shown, "turn 2"), ["12", "$0.50"], "{shown}");
    assert!(!shown.contains("outside a turn"), "{shown}");
    app.on_key(Key::Esc, now());
    let (conversation, _) = screen(&app, 80, 24);
    assert!(
        conversation.contains("▣ completed · 12 tokens · $0.50"),
        "{conversation}"
    );
}
