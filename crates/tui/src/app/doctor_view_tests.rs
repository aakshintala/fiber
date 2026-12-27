//! Whole-screen tests for the `/doctor` report and its local navigation.

use std::path::PathBuf;
use std::sync::Arc;

use contract::feedback::{
    DoctorCrash, DoctorCredential, DoctorCredentialSource, DoctorExtensionSecret, DoctorFiber,
    DoctorHub, DoctorHubState, DoctorLogError, DoctorLogs, DoctorModel, DoctorProvider,
    DoctorReadiness, DoctorReport, DoctorVerdict,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::super::{App, ConfigView};
use super::doctor_view::Doctor;
use crate::app::testkit::FailingHub;
use crate::keys::Key;
use crate::settings_view::Act;
use crate::swapped::{self, Spot};

fn report() -> DoctorReport {
    DoctorReport {
        verdict: DoctorVerdict::Ready,
        fiber: DoctorFiber {
            version: "1.2.3 · abc123".to_owned(),
            permissions: Some("auto".to_owned()),
            mcp_servers: Some(2),
            user_guide_missing: true,
        },
        model: DoctorModel {
            name: Some("vendor/model".to_owned()),
            provider: Some("zeta".to_owned()),
            reviewer_model_missing: false,
            credential: Some(credential("API_KEY", DoctorReadiness::Found)),
        },
        providers: vec![
            provider("zeta", true, DoctorReadiness::Found),
            provider("alpha", false, DoctorReadiness::Found),
            provider("beta", false, DoctorReadiness::Missing),
        ],
        extensions: vec![DoctorExtensionSecret {
            extension: "example".to_owned(),
            name: "TOKEN".to_owned(),
            status: contract::feedback::DoctorExtensionSecretStatus::Missing {
                login: "fiber login example".to_owned(),
            },
        }],
        hub: DoctorHub {
            state: DoctorHubState::Running,
            path: vec!["/usr/bin".to_owned(), "/opt/tools".to_owned()],
            variables: vec!["HOME".to_owned(), "LANG".to_owned()],
            source: Some("hub environment".to_owned()),
        },
        logs: DoctorLogs {
            directory: PathBuf::from("/home/user/.fiber/logs"),
            newest_error: Some(DoctorLogError {
                file: "error-1.jsonl".to_owned(),
                path: PathBuf::from("/home/user/.fiber/logs/error-1.jsonl"),
                age: "2m".to_owned(),
                code: contract::ErrorCode::from_name("io_failed"),
                message: "read failed".to_owned(),
            }),
            newest_crash: Some(DoctorCrash {
                path: PathBuf::from("/home/user/.fiber/logs/crash-1.json"),
                age: "3m".to_owned(),
            }),
        },
    }
}

fn credential(label: &str, readiness: DoctorReadiness) -> DoctorCredential {
    DoctorCredential {
        label: label.to_owned(),
        source: DoctorCredentialSource::Environment {
            name: label.to_owned(),
        },
        readiness,
    }
}

fn provider(name: &str, is_default: bool, readiness: DoctorReadiness) -> DoctorProvider {
    DoctorProvider {
        name: name.to_owned(),
        readiness,
        credentials: vec![credential("API_KEY", readiness)],
        is_default,
        models_dev_warning: None,
    }
}

fn screen(doctor: &Doctor, width: u16, height: u16) -> Vec<String> {
    let area = Rect::new(0, 0, width, height);
    let mut buffer = Buffer::empty(area);
    swapped::render(
        &doctor.frame(usize::from(width), usize::from(height)),
        area,
        &mut buffer,
        &mut Vec::new(),
    );
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

fn line(screen: &[String], contains: &str) -> usize {
    screen
        .iter()
        .position(|row| row.contains(contains))
        .unwrap_or_else(|| panic!("missing {contains:?} in {screen:#?}"))
}

#[test]
fn models_dev_warning_renders_under_its_provider() {
    let mut report = report();
    report.providers[0].models_dev_warning =
        Some("models.dev: 0 of 1 zeta models matched".to_owned());
    let lines = screen(&Doctor::open(report), 100, 40);
    let provider_row = line(&lines, "zeta: key found");
    assert!(
        lines[provider_row + 1].contains("models.dev: 0 of 1 zeta models matched"),
        "{lines:?}"
    );
}

#[test]
fn missing_reviewer_model_is_reported_in_the_model_section() {
    let mut report = report();
    report.model.reviewer_model_missing = true;
    let lines = screen(&Doctor::open(report), 100, 40);
    let row = line(&lines, "reviewer model is not set");
    assert!(
        lines[row].contains("fiber setup --reviewer-model <provider/model>"),
        "{lines:?}"
    );
}

#[test]
fn remote_doctor_routes_use_only_the_captured_report() {
    let hub = FailingHub::new();
    let mut app = App::new(PathBuf::from("/client"));
    app.set_home({
        let mut launch = crate::app::testkit::launch();
        launch.hover = false;
        launch.version.clear();
        launch.model = None;
        launch.logo_glyph.clear();
        launch.rail_share = 0.0;
        launch.panel_share = 0.0;
        launch.location = crate::LaunchLocation::Remote {
            hub: "box".to_owned(),
        };
        launch
    });
    app.set_remote(Arc::clone(&hub.remote));
    let report = report();
    app.set_doctor(Some(Arc::new(move || Ok(report.clone()))));
    app.set_size(80, 24);

    assert_eq!(
        app.open_config_view(ConfigView::Doctor),
        crate::app::Effect::None
    );
    assert!(app.config_view_open());
    assert!(hub.lines.try_recv().is_err());
    assert!(app.notices().is_empty());

    assert_eq!(
        app.config_view_key(&Key::Down),
        Some(crate::app::Effect::None)
    );
    let frame = app.config_view_screen().expect("doctor view is open");
    let path_row = frame
        .rows
        .iter()
        .position(|row| row[0].0.starts_with("PATH:"))
        .expect("PATH action row");
    assert_eq!(
        app.config_view_click(Spot::Row(path_row)),
        crate::app::Effect::None
    );
    assert_eq!(
        app.config_view_screen().expect("detail is open").title,
        "PATH"
    );
    assert_eq!(
        app.config_view_key(&Key::PageDown),
        Some(crate::app::Effect::None)
    );
    assert_eq!(
        app.config_view_key(&Key::Esc),
        Some(crate::app::Effect::None)
    );
    assert_eq!(
        app.config_view_screen().expect("root is restored").title,
        "Doctor"
    );
    assert!(hub.lines.try_recv().is_err());
    assert!(app.notices().is_empty());

    let error = hub.reject_global_file();
    assert_eq!(error.code, contract::ErrorCode::StaleRequest);
}

#[test]
fn ready_report_draws_the_shared_facts_in_group_order() {
    let doctor = Doctor::open(report());
    let lines = screen(&doctor, 100, 40);
    assert!(
        lines
            .iter()
            .any(|row| row.contains("✓ A session can start."))
    );
    assert!(
        lines
            .iter()
            .any(|row| row.contains("No key is checked against its server."))
    );
    assert!(lines.iter().any(|row| row.contains("fiber 1.2.3 · abc123")));
    assert!(lines.iter().any(|row| row.contains("permissions: auto")));
    assert!(lines.iter().any(|row| row.contains("MCP servers: 2")));
    assert!(
        lines
            .iter()
            .any(|row| row.contains("user guide not installed"))
    );
    assert!(lines.iter().any(|row| row.contains("fiber login example")));
    assert!(
        lines
            .iter()
            .any(|row| row.contains("newest error: error-1.jsonl, 2m old, io_failed: read failed"))
    );
    assert_eq!(
        ["Fiber", "Model", "Providers", "Extensions", "Hub", "Logs"].map(|name| line(&lines, name)),
        ["Fiber", "Model", "Providers", "Extensions", "Hub", "Logs"].map(|name| line(&lines, name))
    );
    assert_eq!(
        doctor.frame(100, 40).footer,
        "↑↓/PgUp/PgDn move · Enter open · Esc close"
    );
    assert_eq!(lines[39], "↑↓/PgUp/PgDn move · Enter open · Esc close");
}

#[test]
fn blocked_report_keeps_each_fix_next_to_its_blocker() {
    let mut value = report();
    value.verdict = DoctorVerdict::Blocked {
        blockers: vec![
            "✗ No credential is configured. Fix: run `fiber login`".to_owned(),
            "✗ Workspace is unavailable. Fix: choose a directory".to_owned(),
        ],
    };
    let doctor = Doctor::open(value);
    let lines = screen(&doctor, 100, 40);
    let verdict = line(&lines, "✗ A session can't start.");
    let first = line(&lines, "No credential is configured");
    let second = line(&lines, "Workspace is unavailable");
    assert_eq!((first, second), (verdict + 1, verdict + 2));
}

#[test]
fn provider_rows_keep_default_precedence_then_readiness_and_labels() {
    let mut value = report();
    value.providers = vec![
        provider("zeta", true, DoctorReadiness::Found),
        provider("alpha", false, DoctorReadiness::Found),
        provider("beta", false, DoctorReadiness::Found),
        provider("delta", false, DoctorReadiness::NotChecked),
        provider("gamma", false, DoctorReadiness::Missing),
        provider("omega", false, DoctorReadiness::Missing),
    ];
    let lines = screen(&Doctor::open(value), 100, 40);
    let expected = ["zeta:", "alpha:", "beta:", "delta:", "gamma:", "omega:"];
    let order = expected.map(|name| line(&lines, name));
    assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{order:?}");
    assert!(lines[order[0]].contains("key found"));
    assert!(lines[order[3]].contains("not checked"));
    assert!(lines[order[4]].contains("no key"));
}

#[test]
fn path_and_variable_previews_show_only_whole_entries_or_none_fit_count() {
    let mut value = report();
    value.hub.path = vec!["/a".to_owned(), "/a/very-long-path-entry".to_owned()];
    value.hub.variables = vec!["A".to_owned(), "A_VERY_LONG_VARIABLE_NAME".to_owned()];
    let lines = screen(&Doctor::open(value.clone()), 30, 40);
    assert!(
        lines.iter().any(|row| row.contains("PATH: /a · …")),
        "{lines:#?}"
    );
    assert!(
        lines.iter().any(|row| row.contains("Variables: A · …")),
        "{lines:#?}"
    );

    value.hub.path = vec!["/an-entry-that-is-far-too-long-to-fit".to_owned()];
    value.hub.variables = vec!["A_VARIABLE_NAME_THAT_IS_FAR_TOO_LONG_TO_FIT".to_owned()];
    let lines = screen(&Doctor::open(value), 35, 40);
    assert!(
        lines.iter().any(|row| row.contains("PATH: 1 entries · …")),
        "{lines:#?}"
    );
    assert!(
        lines
            .iter()
            .any(|row| row.contains("Variables: 1 entries · …")),
        "{lines:#?}"
    );
}

#[test]
fn detail_pages_scroll_show_exact_footer_and_escape_back() {
    let mut value = report();
    value.hub.path = (0..40).map(|index| format!("/tools/{index:02}")).collect();
    let mut doctor = Doctor::open(value);
    let path_row = doctor
        .frame(80, 12)
        .rows
        .iter()
        .position(|row| row[0].0.starts_with("PATH:"))
        .expect("PATH action row");
    assert!(matches!(doctor.key(&Key::Enter, 80, 12), Act::Stay));
    assert_eq!(doctor.frame(80, 12).title, "PATH");
    assert_eq!(
        doctor.frame(80, 12).footer,
        "↑↓/PgUp/PgDn scroll · Esc back"
    );
    let before = screen(&doctor, 80, 12);
    assert!(matches!(doctor.key(&Key::PageDown, 80, 12), Act::Stay));
    let after = screen(&doctor, 80, 12);
    assert_ne!(before, after);
    assert!(
        after
            .iter()
            .any(|row| row == "↑↓/PgUp/PgDn scroll · Esc back")
    );
    assert!(matches!(doctor.key(&Key::Esc, 80, 12), Act::Stay));
    assert_eq!(doctor.frame(80, 12).title, "Doctor");
    assert!(doctor.frame(80, 12).rows[path_row][0].1 == Some(Spot::Row(path_row)));
}

#[test]
fn root_focus_skips_static_rows_and_actions_open_latest_local_files() {
    let mut doctor = Doctor::open(report());
    let frame = doctor.frame(100, 40);
    let actions: Vec<_> = frame
        .rows
        .iter()
        .enumerate()
        .filter_map(|(at, row)| row[0].1.map(|_| at))
        .collect();
    assert_eq!(frame.list.selected(), actions[0]);
    assert!(matches!(doctor.key(&Key::Down, 100, 40), Act::Stay));
    assert_eq!(doctor.frame(100, 40).list.selected(), actions[1]);

    let error = frame
        .rows
        .iter()
        .position(|row| row[0].0.contains("newest error:"))
        .expect("newest error row");
    let Act::OpenLocal(Some(error_path)) = doctor.click(Spot::Row(error), 100, 40) else {
        panic!("newest error opens its local file");
    };
    assert_eq!(
        error_path,
        PathBuf::from("/home/user/.fiber/logs/error-1.jsonl")
    );
    let crash = frame
        .rows
        .iter()
        .position(|row| row[0].0.contains("newest crash:"))
        .expect("newest crash row");
    let Act::OpenLocal(Some(crash_path)) = doctor.click(Spot::Row(crash), 100, 40) else {
        panic!("newest crash opens its local file");
    };
    assert_eq!(
        crash_path,
        PathBuf::from("/home/user/.fiber/logs/crash-1.json")
    );
}

#[test]
fn path_and_variables_details_open_from_their_action_rows() {
    let mut doctor = Doctor::open(report());
    for (label, title) in [("PATH:", "PATH"), ("Variables:", "Variables")] {
        let at = doctor
            .frame(100, 40)
            .rows
            .iter()
            .position(|row| row[0].0.starts_with(label))
            .expect("detail action row");
        assert!(matches!(doctor.click(Spot::Row(at), 100, 40), Act::Stay));
        assert_eq!(doctor.frame(100, 40).title, title);
        assert!(matches!(doctor.key(&Key::Esc, 100, 40), Act::Stay));
    }
}

#[test]
fn detail_wheel_scrolls_in_both_directions_and_stays_within_bounds() {
    let mut value = report();
    value.hub.path = (0..40).map(|index| format!("/tools/{index:02}")).collect();
    let mut doctor = Doctor::open(value);
    let path = doctor
        .frame(80, 12)
        .rows
        .iter()
        .position(|row| row[0].0.starts_with("PATH:"))
        .expect("PATH action row");
    assert!(matches!(doctor.click(Spot::Row(path), 80, 12), Act::Stay));

    assert_eq!(doctor.frame(80, 12).list.top(), 0);
    doctor.wheel(false, 80, 12);
    let down = doctor.frame(80, 12).list.top();
    assert_eq!(down, 3);
    doctor.wheel(true, 80, 12);
    assert_eq!(doctor.frame(80, 12).list.top(), 0);

    for _ in 0..20 {
        doctor.wheel(false, 80, 12);
    }
    let end =
        doctor.frame(80, 12).rows.len() - crate::swapped::rows_height(&doctor.frame(80, 12), 12);
    assert_eq!(doctor.frame(80, 12).list.top(), end);
    for _ in 0..20 {
        doctor.wheel(true, 80, 12);
    }
    assert_eq!(doctor.frame(80, 12).list.top(), 0);

    doctor.wheel(false, 80, 3);
    assert_eq!(
        doctor.frame(80, 3).list.top(),
        0,
        "zero visible rows do not scroll"
    );
}

#[test]
fn root_page_keys_move_selection_and_window_in_both_directions() {
    let mut doctor = Doctor::open(report());
    let before = doctor.frame(80, 6);
    assert!(matches!(doctor.key(&Key::PageDown, 80, 6), Act::Stay));
    let down = doctor.frame(80, 6);
    assert!(down.list.selected() > before.list.selected());
    assert!(down.list.top() > before.list.top());

    assert!(matches!(doctor.key(&Key::PageUp, 80, 6), Act::Stay));
    let up = doctor.frame(80, 6);
    assert!(up.list.selected() < down.list.selected());
    assert!(up.list.top() < down.list.top());
}

#[test]
fn provider_credential_rows_mark_only_the_matching_default_and_focus_actions() {
    let mut value = report();
    value.model.credential = Some(credential("API_KEY", DoctorReadiness::Found));
    let mut non_default = provider("alpha", false, DoctorReadiness::Found);
    non_default.credentials[0] = credential("API_KEY", DoctorReadiness::Found);
    let mut wrong_label = provider("wrong-label", true, DoctorReadiness::Found);
    wrong_label.credentials[0].label = "OTHER_KEY".to_owned();
    wrong_label.credentials[0].source = DoctorCredentialSource::Environment {
        name: "API_KEY".to_owned(),
    };
    let mut wrong_source = provider("wrong-source", true, DoctorReadiness::Found);
    wrong_source.credentials[0].source = DoctorCredentialSource::Stored {
        path: "credentials/other/API_KEY".to_owned(),
    };
    value.providers = vec![
        provider("zeta", true, DoctorReadiness::Found),
        non_default,
        wrong_label,
        wrong_source,
    ];

    let mut doctor = Doctor::open(value);
    let frame = doctor.frame(100, 40);
    let credential_for = |name: &str| {
        let provider = frame
            .rows
            .iter()
            .position(|row| row[0].0.starts_with(&format!("{name}:")))
            .expect("provider row");
        frame.rows[provider + 1][0].0.as_str()
    };
    assert_eq!(
        credential_for("zeta"),
        "  * API_KEY  environment variable API_KEY (key found)"
    );
    assert_eq!(
        credential_for("alpha"),
        "    API_KEY  environment variable API_KEY (key found)"
    );
    assert_eq!(
        credential_for("wrong-label"),
        "    OTHER_KEY  environment variable API_KEY (key found)"
    );
    assert_eq!(
        credential_for("wrong-source"),
        "    API_KEY  stored in credentials/other/API_KEY (key found)"
    );
    assert!(
        frame.rows[frame.list.selected()][0].1.is_some(),
        "the selected root row is actionable"
    );
    assert!(matches!(doctor.key(&Key::Down, 100, 40), Act::Stay));
    assert!(frame.list.selected() < doctor.frame(100, 40).list.selected());

    let path = doctor
        .frame(100, 40)
        .rows
        .iter()
        .position(|row| row[0].0.starts_with("PATH:"))
        .expect("PATH action row");
    assert!(matches!(doctor.click(Spot::Row(path), 100, 40), Act::Stay));
    let detail = doctor.frame(100, 40);
    assert_eq!(detail.title, "PATH");
    assert!(detail.rows.iter().all(|row| row[0].1.is_none()));
    assert!(matches!(doctor.click(Spot::Row(0), 100, 40), Act::Stay));
    assert_eq!(
        doctor.frame(100, 40).title,
        "PATH",
        "detail rows have no root actions"
    );
}

#[test]
fn path_preview_cut_keeps_the_exact_path_and_suffix() {
    let mut value = report();
    value
        .logs
        .newest_crash
        .as_mut()
        .expect("crash fixture")
        .path = PathBuf::from("/alpha/bravo/charlie/delta/echo/crash.txt");
    let lines = screen(&Doctor::open(value), 44, 40);
    assert!(
        lines
            .iter()
            .any(|row| row == "  newest crash: …/echo/crash.txt, 3m old"),
        "{lines:#?}"
    );
}

#[test]
fn previews_handle_one_less_exactly_full_and_one_over_the_entry_capacity() {
    let mut value = report();
    value.hub.path = vec!["aa".to_owned()];
    let one = Doctor::open(value.clone()).frame(17, 40);
    assert!(one.rows.iter().any(|row| row[0].0 == "PATH: aa"));

    value.hub.path.push("bb".to_owned());
    let exactly_full = Doctor::open(value.clone()).frame(17, 40);
    assert!(
        exactly_full
            .rows
            .iter()
            .any(|row| row[0].0 == "PATH: aa · bb")
    );

    value.hub.path.push("cc".to_owned());
    let one_over = Doctor::open(value).frame(17, 40);
    assert!(one_over.rows.iter().any(|row| row[0].0 == "PATH: aa · …"));
}

#[test]
fn credential_rows_show_found_extension_and_missing_sources_exactly() {
    let mut value = report();
    let found = credential("API_KEY", DoctorReadiness::Found);
    value.model.credential = Some(found);
    let lines = screen(&Doctor::open(value.clone()), 100, 40);
    assert!(
        lines
            .iter()
            .any(|row| row == "  credential API_KEY: environment variable API_KEY (key found)")
    );

    let mut extension = credential("ACCESS", DoctorReadiness::Found);
    extension.source = DoctorCredentialSource::Extension {
        description: "AWS profile work".to_owned(),
    };
    value.model.credential = Some(extension);
    let lines = screen(&Doctor::open(value.clone()), 100, 40);
    assert!(lines.iter().any(|row| row == "  credential ACCESS: read by credential() (not checked): AWS profile work (key found)"));

    let missing = DoctorCredential {
        label: "default".to_owned(),
        source: DoctorCredentialSource::Missing,
        readiness: DoctorReadiness::Missing,
    };
    value.model.credential = Some(missing);
    let lines = screen(&Doctor::open(value), 100, 40);
    assert!(
        lines
            .iter()
            .any(|row| row == "  credential default: nothing stored or configured (no key)")
    );
}

#[test]
fn root_keys_leave_non_action_rows_unfocused() {
    let mut value = report();
    value.hub.source = None;
    value.logs.newest_error = None;
    value.logs.newest_crash = None;
    let mut doctor = Doctor::open(value);
    let before = doctor.frame(100, 40);
    assert!(before.rows.iter().all(|row| row[0].1.is_none()));
    let selected = before.list.selected();

    assert!(matches!(doctor.key(&Key::Up, 100, 40), Act::Stay));
    assert!(matches!(doctor.key(&Key::Down, 100, 40), Act::Stay));
    let after = doctor.frame(100, 40);
    assert_eq!(after.list.selected(), selected);
    assert!(after.rows.iter().all(|row| row[0].1.is_none()));
}

#[test]
fn doctor_keys_move_only_on_supported_root_and_detail_keys() {
    let mut value = report();
    value.hub.path = (0..40).map(|index| format!("/tools/{index:02}")).collect();
    let mut doctor = Doctor::open(value);
    let selected = doctor.frame(80, 12).list.selected();
    assert!(matches!(doctor.key(&Key::Char('x'), 80, 12), Act::Stay));
    assert_eq!(doctor.frame(80, 12).list.selected(), selected);
    assert!(matches!(doctor.key(&Key::Down, 80, 12), Act::Stay));
    assert!(doctor.frame(80, 12).list.selected() > selected);

    let path = doctor
        .frame(80, 12)
        .rows
        .iter()
        .position(|row| row[0].0.starts_with("PATH:"))
        .expect("PATH action row");
    assert!(matches!(doctor.click(Spot::Row(path), 80, 12), Act::Stay));
    assert!(matches!(doctor.key(&Key::Down, 80, 12), Act::Stay));
    let detail_top = doctor.frame(80, 12).list.top();
    assert!(detail_top > 0);
    assert!(matches!(doctor.key(&Key::Char('x'), 80, 12), Act::Stay));
    assert_eq!(doctor.frame(80, 12).list.top(), detail_top);
    assert!(matches!(doctor.key(&Key::PageDown, 80, 12), Act::Stay));
    let page_down = doctor.frame(80, 12).list.top();
    assert!(page_down > detail_top);
    assert!(matches!(doctor.key(&Key::PageUp, 80, 12), Act::Stay));
    assert!(doctor.frame(80, 12).list.top() < page_down);
}
