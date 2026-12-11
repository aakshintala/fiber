//! Tests for configuration-family view-slot names and inputs (`docs/tui.md`, "The slots").

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use serde_json::json;

use super::super::{App, ConfigView, Effect};
use crate::Configure;
use crate::configure::{RuleRow, RulesSection, SettingControl, Shown, WriteScope};
use crate::configure_fake::{Fake, controlled, placed};
use crate::ext::ValueInput;
use crate::ext::tests::{SlotRenderer, SlotScript, raw};
use crate::keys::Key;
use crate::mouse::{Target, TargetId};
use crate::swapped::Spot;
use contract::settings::SettingsTab;

const DOCS: &str = include_str!("../../../../../docs/tui.md");
const SESSION: &str = "s_aaaaaaaaaaaaaaaa";

fn fake() -> Arc<Fake> {
    let mut fake = Fake::new(vec![
        placed(
            controlled(
                "tui.theme",
                Shown::Value("\"dark\"".to_owned()),
                "global",
                WriteScope::Any { repo: false },
                SettingControl::Theme,
            ),
            SettingsTab::Appearance,
            "Theme",
        ),
        placed(
            controlled(
                "tui.editor",
                Shown::Value("\"vim\"".to_owned()),
                "global",
                WriteScope::Any { repo: false },
                SettingControl::Text,
            ),
            SettingsTab::Appearance,
            "Editor",
        ),
        placed(
            controlled(
                "web_search.backend",
                Shown::Value("\"alpha\"".to_owned()),
                "global",
                WriteScope::GlobalOnly,
                SettingControl::Text,
            ),
            SettingsTab::Models,
            "Search backend",
        ),
    ]);
    fake.search_backends = vec!["alpha".to_owned(), "zeta".to_owned()];
    Arc::new(fake)
}

fn app_with(fake: Arc<Fake>) -> App {
    let mut app = App::new(PathBuf::from("/w"));
    let mut launch = crate::app::testkit::launch();
    launch.hover = false;
    launch.version.clear();
    launch.model = None;
    launch.logo_glyph.clear();
    launch.rail_share = 0.0;
    launch.panel_share = 0.0;
    launch.location = crate::LaunchLocation::Local {
        workspace: PathBuf::from("/w"),
        project: "-slots-test".to_owned(),
        git: false,
    };
    app.set_home(launch);
    app.set_configure(fake as Arc<dyn Configure>);
    app.set_size(80, 24);
    app
}

fn doctor_report() -> contract::feedback::DoctorReport {
    use contract::feedback::{
        DoctorFiber, DoctorHub, DoctorHubState, DoctorLogs, DoctorModel, DoctorReport,
        DoctorVerdict,
    };

    DoctorReport {
        verdict: DoctorVerdict::Ready,
        fiber: DoctorFiber {
            version: "0.0.1".to_owned(),
            permissions: Some("auto".to_owned()),
            mcp_servers: Some(0),
            user_guide_missing: false,
        },
        model: DoctorModel {
            name: Some("fake/m".to_owned()),
            provider: Some("fake".to_owned()),
            reviewer_model_missing: false,
            credential: None,
        },
        providers: Vec::new(),
        extensions: Vec::new(),
        hub: DoctorHub {
            state: DoctorHubState::NotRunning,
            path: Vec::new(),
            variables: Vec::new(),
            source: None,
        },
        logs: DoctorLogs {
            directory: PathBuf::from("/home/fiber/logs"),
            newest_error: None,
            newest_crash: None,
        },
    }
}

fn app() -> App {
    app_with(fake())
}

fn attached() -> App {
    let mut app = app();
    app.on_line(crate::app::testkit::hello());
    app.attach(contract::SessionId(SESSION.to_owned()));
    app
}

fn tools_answer(app: &mut App, effect: Effect) {
    let Effect::Send(lines) = effect else {
        panic!("opening tools sends a query");
    };
    let request: serde_json::Value = serde_json::from_str(&lines[0]).expect("command line");
    let id = request["id"].as_str().expect("command id");
    app.on_line(crate::link::Line::Session(crate::app::testkit::envelope(
        SESSION,
        "command_accepted",
        json!({
            "command_id": id,
            "result": {"tools": [
                {"name": "read", "source": "builtin", "state": "full", "bytes": 10}
            ]}
        }),
    )));
}

fn credential_answer(app: &mut App, result: serde_json::Value) {
    let Effect::Send(lines) = app.open_config_view(ConfigView::Credential) else {
        panic!("opening credentials sends a query");
    };
    let request: serde_json::Value = serde_json::from_str(&lines[0]).expect("command line");
    let id = request["id"].as_str().expect("command id");
    app.on_line(crate::link::Line::Session(crate::app::testkit::envelope(
        SESSION,
        "command_accepted",
        json!({"command_id": id, "result": result}),
    )));
}

fn projected(app: &App) -> (String, ValueInput) {
    let (slot, input) = app
        .config_view_slot_input(false)
        .expect("configuration view has a built-in slot");
    (slot.to_owned(), input)
}

fn assert_keys(input: &ValueInput, expected: &[&str]) {
    let got = input
        .value
        .as_object()
        .expect("slot input is an object")
        .keys()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let expected = expected.iter().copied().collect::<BTreeSet<_>>();
    assert_eq!(got, expected);
    assert!(!input.flat);
    assert_eq!(input.value["flat"], false);
    for terminal_field in [
        "width",
        "height",
        "scroll",
        "search",
        "query",
        "clock",
        "now",
        "selected",
        "selection",
    ] {
        assert!(
            !got.contains(terminal_field),
            "terminal-owned field {terminal_field:?} leaked into {:?}",
            input.value
        );
    }
}

fn assert_documented_fields(slot: &str, fields: &[&str]) {
    let marker = format!("**`{slot}`**");
    let mut lines = DOCS.lines();
    let Some(heading) = lines.position(|line| line.starts_with(&marker)) else {
        panic!("docs/tui.md has no table for {slot}");
    };
    let documented = DOCS
        .lines()
        .skip(heading + 1)
        .take_while(|line| !line.starts_with("**"))
        .filter_map(|line| line.strip_prefix("| "))
        .filter_map(|line| line.split('|').next())
        .flat_map(|cell| cell.split('`').skip(1).step_by(2))
        .collect::<BTreeSet<_>>();
    let projected = fields
        .iter()
        .copied()
        .filter(|field| *field != "flat")
        .collect::<BTreeSet<_>>();
    assert_eq!(documented, projected, "{slot}'s table in docs/tui.md");
}

fn assert_input(app: &App, expected_slot: &str, fields: &[&str]) -> ValueInput {
    let (slot, input) = projected(app);
    assert_eq!(slot, expected_slot);
    assert_keys(&input, fields);
    assert_documented_fields(expected_slot, fields);
    input
}

fn draw(app: &App) -> (String, Vec<Target>) {
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    let mut targets = Vec::new();
    crate::swapped::draw(app, area, &mut buffer, &mut targets);
    (crate::view::text(&buffer), targets)
}

#[test]
fn theme_opened_on_theme_command_uses_theme_slot() {
    let mut app = app();
    app.open_config_view(ConfigView::Theme);
    assert_eq!(projected(&app).0, "view:theme");
}

#[test]
fn theme_slot_survives_focus_moving_off_its_row() {
    let mut app = app();
    app.open_config_view(ConfigView::Theme);
    app.config_view_key(&Key::Esc)
        .expect("theme choices are open");
    app.config_view_key(&Key::Down)
        .expect("settings view is open");
    assert_eq!(projected(&app).0, "view:theme");
}

#[test]
fn theme_settings_slot_survives_a_settings_choice_mode() {
    let mut app = app();
    app.open_config_view_on(ConfigView::Settings, Some("web_search.backend"));
    app.config_view_key(&Key::Enter)
        .expect("a settings choice opens");
    let input = assert_input(&app, "view:settings", &["rows", "view", "flat"]);
    assert_eq!(input.value["view"]["kind"], "choices");
}

#[test]
fn theme_row_opened_from_settings_starts_with_settings_slot() {
    let mut app = app();
    app.open_config_view_on(ConfigView::Settings, Some("tui.theme"));
    assert_eq!(projected(&app).0, "view:settings");
}

#[test]
fn slot_tools_replacement_draws_body_and_keeps_the_builtin_footer() {
    let mut app = attached();
    let effect = app.open_config_view(ConfigView::Tools);
    tools_answer(&mut app, effect);
    let frame = app.config_view_screen().expect("tools view is open");
    let renderer = Rc::new(SlotRenderer::filling(
        &["view:tools"],
        SlotScript::Replace(vec![vec![raw("replacement tools")]; frame.rows.len()]),
    ));
    app.install_renderer(renderer.clone());
    let (screen, _) = draw(&app);
    assert!(screen.contains("replacement tools"));
    assert!(screen.contains("Esc"), "the built-in footer stays visible");
    assert_eq!(renderer.calls.borrow().len(), 1);
}

#[test]
fn slot_settings_decoration_keeps_row_targets_and_keyboard_action() {
    let fake = fake();
    let mut app = app_with(Arc::clone(&fake));
    app.open_config_view_on(ConfigView::Settings, Some("tui.theme"));
    let renderer = Rc::new(SlotRenderer::filling(
        &["view:settings"],
        SlotScript::AppendFirst(" badge".to_owned()),
    ));
    app.install_renderer(renderer.clone());
    let frame = app.config_view_screen().expect("settings view is open");
    let selected = frame.list.selected();
    let (_, targets) = draw(&app);
    for at in 0..frame.rows.len() {
        assert!(
            targets
                .iter()
                .any(|target| { target.id == TargetId::View(Spot::Row(at)) }),
            "replacement dropped row target {at}"
        );
    }
    assert!(
        targets
            .iter()
            .any(|target| { target.id == TargetId::View(Spot::Row(selected)) })
    );
    assert_eq!(renderer.calls.borrow().len(), 1);

    app.config_view_key(&Key::Enter)
        .expect("selected theme row handles Enter");
    let writes = fake.writes.lock().expect("settings writes");
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].2, "tui.theme");
    assert_eq!(writes[0].3, "\"light\"");
    drop(writes);
    let input = assert_input(&app, "view:settings", &["rows", "view", "flat"]);
    assert_eq!(input.value["view"]["kind"], "rows");
}

#[test]
fn slot_doctor_scrolling_does_not_call_renderer_again() {
    let mut app = app();
    let report = doctor_report();
    app.set_doctor(Some(Arc::new(move || Ok(report.clone()))));
    app.open_config_view(ConfigView::Doctor);
    let frame = app.config_view_screen().expect("doctor view is open");
    let renderer = Rc::new(SlotRenderer::filling(
        &["view:doctor"],
        SlotScript::Replace(vec![vec![raw("replacement doctor")]; frame.rows.len()]),
    ));
    app.install_renderer(renderer.clone());
    let _ = draw(&app);
    assert_eq!(renderer.calls.borrow().len(), 1);
    assert_eq!(crate::work::take().renderer_calls, 1);

    let before = app.config_view_screen().expect("doctor view stays open");
    let before_input = projected(&app).1.value;
    for _ in 0..2 {
        app.config_view_key(&Key::PageDown)
            .expect("doctor view handles paging");
    }
    let after = app.config_view_screen().expect("doctor view stays open");
    // Part 1 keeps the transitional doctor frame to one row, so paging cannot advance it.
    assert_eq!(after.list.top(), before.list.top());
    assert_eq!(projected(&app).1.value, before_input);
    let _ = draw(&app);
    assert_eq!(renderer.calls.borrow().len(), 1);
    assert_eq!(crate::work::take().renderer_calls, 0);
}

#[test]
fn slot_mcp_renderer_error_draws_builtin_and_raises_one_notice() {
    let mut app = attached();
    app.open_config_view(ConfigView::Mcp);
    let renderer = Rc::new(SlotRenderer::filling(
        &["view:mcp"],
        SlotScript::Fail {
            kind: crate::ext::FailureKind::ExtensionFailed,
            message: "broken MCP renderer".to_owned(),
        },
    ));
    app.install_renderer(renderer.clone());
    let (first, targets) = draw(&app);
    assert!(first.contains("Per-tool on/off switches stay in `/tools`."));
    app.drawn(&targets);
    assert_eq!(renderer.calls.borrow().len(), 1);
    assert_eq!(crate::work::take().renderer_calls, 1);

    let (second, targets) = draw(&app);
    assert!(second.contains("Per-tool on/off switches stay in `/tools`."));
    app.drawn(&targets);
    assert_eq!(renderer.calls.borrow().len(), 1);
    assert_eq!(crate::work::take().renderer_calls, 0);
    let failures = app
        .notices()
        .into_iter()
        .filter(|notice| {
            matches!(notice, crate::app::NoticeLine::Notice { code, .. }
                if *code == contract::ErrorCode::ExtensionFailed)
        })
        .count();
    assert_eq!(failures, 1);
}

#[test]
fn input_settings_has_source_rows_and_view_state() {
    let mut app = app();
    app.open_config_view(ConfigView::Settings);
    let input = assert_input(&app, "view:settings", &["rows", "view", "flat"]);
    let theme = input.value["rows"]
        .as_array()
        .expect("setting rows")
        .iter()
        .find(|row| row["key"] == "tui.theme")
        .expect("theme setting row");
    assert_eq!(theme["kind"], "setting");
    assert_eq!(theme["value"], json!({"kind": "value", "value": "dark"}));
}

#[test]
fn input_theme_has_source_rows_and_view_state() {
    let mut app = app();
    app.open_config_view(ConfigView::Theme);
    assert_input(&app, "view:theme", &["rows", "view", "flat"]);
}

#[test]
fn input_tools_has_answers_and_switch_sources() {
    let mut app = attached();
    app.open_config_view(ConfigView::Tools);
    assert_input(
        &app,
        "view:tools",
        &["tools", "switches", "unlisted", "flat"],
    );
}

#[test]
fn input_skills_has_answers_and_disabled_sources() {
    let mut app = attached();
    app.open_config_view(ConfigView::Skills);
    assert_input(&app, "view:skills", &["skills", "disabled", "text", "flat"]);
}

#[test]
fn input_rules_has_source_sections() {
    let mut app = app();
    app.open_config_view(ConfigView::Rules);
    assert_input(&app, "view:rules", &["global", "project", "flat"]);
}

#[test]
fn input_rules_keeps_added_time_as_epoch_milliseconds() {
    let fake = fake();
    *fake.rules.lock().expect("rules fixture lock") = Ok((
        RulesSection {
            file: PathBuf::from("/fiber/rules"),
            rows: Ok(vec![RuleRow {
                line: 7,
                text: "allow shell echo".to_owned(),
                rule: contract::Rule {
                    decision: contract::rules::RuleDecision::Allow,
                    tool: "shell".to_owned(),
                    prefix: "echo".to_owned(),
                    added: Some(1_700_000_000_123),
                    session_id: Some(contract::SessionId(SESSION.to_owned())),
                },
            }]),
        },
        RulesSection {
            file: PathBuf::from("/fiber/project/rules"),
            rows: Ok(Vec::new()),
        },
    ));
    let mut app = app_with(fake);
    app.open_config_view(ConfigView::Rules);
    let input = assert_input(&app, "view:rules", &["global", "project", "flat"]);
    assert_eq!(
        input.value["global"]["rows"][0]["rule"]["added"],
        json!(1_700_000_000_123_u64)
    );
}

#[test]
fn input_mcp_has_answer_and_waiting_sources() {
    let mut app = attached();
    app.open_config_view(ConfigView::Mcp);
    assert_input(&app, "view:mcp", &["servers", "waiting", "flat"]);
}

#[test]
fn input_credential_has_source_labels() {
    let mut app = attached();
    credential_answer(
        &mut app,
        json!({
            "provider": "fake",
            "credentials": ["default", "home", "work"],
            "credential": "home",
        }),
    );
    let input = assert_input(&app, "view:credential", &["credentials", "current", "flat"]);
    assert_eq!(
        input.value["credentials"],
        json!(["default", "home", "work"])
    );
    assert_eq!(input.value["current"], "home");
}

#[test]
fn input_credential_omits_unknown_current_label() {
    let mut app = attached();
    credential_answer(
        &mut app,
        json!({"provider": "fake", "credentials": ["default"]}),
    );
    let (_, input) = projected(&app);
    assert_keys(&input, &["credentials", "flat"]);
    assert_eq!(input.value["credentials"], json!(["default"]));
    assert!(
        !input
            .value
            .as_object()
            .expect("slot input object")
            .contains_key("current")
    );
}

#[test]
fn input_doctor_exposes_typed_report_facts() {
    let mut app = app();
    let report = doctor_report();
    app.set_doctor(Some(Arc::new(move || Ok(report.clone()))));
    app.open_config_view(ConfigView::Doctor);
    let input = assert_input(&app, "view:doctor", &["ready", "version", "flat"]);
    assert_eq!(input.value["ready"], json!(true));
    assert_eq!(input.value["version"], json!("0.0.1"));
}
