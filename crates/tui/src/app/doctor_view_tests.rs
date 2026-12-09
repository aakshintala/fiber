//! Tests for the `/doctor` view on the app: opening the report on home
//! and attached, whole-line clipping, scrolling, and the remote-home
//! route that never reaches the hub (`docs/tui.md`, "Swapped views").

use contract::ErrorCode;
use std::path::PathBuf;
use std::sync::Arc;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::super::{App, Effect};
use super::ConfigView;
use crate::Configure;
use crate::app::testkit::{FailingHub, SESSION, now};
use crate::configure::{Shown, WriteScope};
use crate::configure_fake::{Fake, row};
use crate::keys::{Edit, Key};
use crate::mouse::TargetId;
use crate::swapped::Spot;

/// A seam over two rows.
fn fake() -> Arc<Fake> {
    let mut fake = Fake::new(vec![
        row(
            "compaction.tokens",
            Shown::Value("400000".to_owned()),
            "default",
            WriteScope::Any { repo: true },
        ),
        row(
            "tui.theme",
            Shown::Unset,
            "default",
            WriteScope::Any { repo: false },
        ),
    ]);
    fake.themes = vec!["solar".to_owned()];
    Arc::new(fake)
}

/// An app on home at 80x24 in `/w`, with `seam`.
fn home(seam: Arc<Fake>) -> App {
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
        test_value
    });
    app.set_configure(seam as Arc<dyn Configure>);
    app.set_size(80, 24);
    app
}

/// The screen's rows as text.
fn screen(app: &App) -> Vec<String> {
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    (0..24)
        .map(|y| {
            (0..80)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

/// A complete ready report used to check the reader boundary.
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

/// A doctor report reader returning `report` unchanged.
fn doctor_reader(report: &contract::feedback::DoctorReport) -> contract::feedback::ReadDoctor {
    let report = report.clone();
    Arc::new(move || Ok(report.clone()))
}

/// An app with `seam` and a typed doctor reader.
fn doctor_app(seam: Arc<Fake>, report: contract::feedback::DoctorReport) -> App {
    let mut app = home(seam);
    app.set_doctor(Some(doctor_reader(&report)));
    app
}

/// Types `/doctor` and presses Enter.
fn slash_doctor(app: &mut App) -> Effect {
    for ch in "/doctor".chars() {
        app.on_key(Key::Char(ch), now());
    }
    app.on_key(Key::Enter, now())
}

#[test]
fn slash_doctor_opens_the_report_view_on_home_and_attached() {
    let report = doctor_report();
    let mut app = doctor_app(fake(), report.clone());
    assert_eq!(slash_doctor(&mut app), Effect::None);
    assert!(app.config_view_open());
    assert!(app.input().is_empty());
    let frame = app.config_view_screen().expect("the view is open");
    assert_eq!(frame.title, "Doctor");
    assert_eq!(frame.command, "/doctor");
    assert!(frame.below.is_empty());
    assert!(frame.field.is_none());
    assert_eq!(frame.footer, "↑↓/PgUp/PgDn move · Esc close");
    assert!(frame.footer_action);
    assert_eq!(frame.rows.len(), 1);
    assert_eq!(frame.rows[0][0].0, "✓ A session can start.");
    let rows = screen(&app);
    assert!(rows.first().is_some_and(|row| row.starts_with(" Doctor")));
    assert!(rows.iter().any(|row| row.contains("A session can start")));

    let mut app = doctor_app(fake(), report);
    app.attach(contract::SessionId(SESSION.to_owned()));
    slash_doctor(&mut app);
    assert!(app.config_view_open());
    let rows = screen(&app);
    assert!(rows.iter().any(|row| row.starts_with("  Doctor")));
    assert!(rows.iter().any(|row| row.contains("A session can start")));
}

#[test]
fn doctor_frame_draws_title_only_and_footer_esc_target() {
    let view = super::doctor_view::Doctor::open(doctor_report());
    let frame = view.frame();
    assert_eq!(frame.footer, "↑↓/PgUp/PgDn move · Esc close");
    assert!(frame.footer_action);

    let area = Rect::new(0, 0, 80, 24);
    let mut buffer = Buffer::empty(area);
    let mut targets = Vec::new();
    crate::swapped::render(&frame, area, &mut buffer, &mut targets);
    let row_text = |y| {
        (0..area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect::<String>()
            .trim_end()
            .to_owned()
    };
    let title = row_text(0);
    assert!(title.starts_with(" Doctor  /doctor"), "{title:?}");
    assert!(!title.contains("Esc"), "{title:?}");
    assert_eq!(row_text(23), "↑↓/PgUp/PgDn move · Esc close");

    let esc_targets: Vec<_> = targets
        .iter()
        .filter(|target| target.id == TargetId::View(Spot::Esc))
        .collect();
    assert_eq!(esc_targets.len(), 1, "{esc_targets:?}");
    let esc = esc_targets.first().expect("the footer label is clickable");
    assert_eq!(esc.rect, Rect::new(20, 23, 9, 1));
    let esc_text = (esc.rect.x..esc.rect.right())
        .map(|x| buffer[(x, esc.rect.y)].symbol())
        .collect::<String>();
    assert_eq!(esc_text, "Esc close");
}

#[test]
fn slash_doctor_keeps_long_lines_whole_and_clips_them_without_wrapping() {
    let report = doctor_report();
    let mut app = doctor_app(fake(), report);
    app.set_size(40, 24);
    slash_doctor(&mut app);

    let frame = app.config_view_screen().expect("the view is open");
    assert_eq!(frame.rows.len(), 1);
    assert_eq!(frame.rows[0][0].0, "✓ A session can start.");
    let area = Rect::new(0, 0, 40, 24);
    let mut buffer = Buffer::empty(area);
    crate::view::render(&app, area, &mut buffer, None);
    let rows = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>();
    assert!(rows.iter().any(|row| row.contains("A session can start")));
}

#[test]
fn slash_doctor_ignores_extra_args_and_clears_the_draft() {
    // Extra words change nothing: the view still opens, like
    // `/status` with rest, and the draft clears.
    let mut app = doctor_app(fake(), doctor_report());
    for ch in "/doctor extra".chars() {
        app.on_key(Key::Char(ch), now());
    }
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert!(app.config_view_open());
    assert!(app.input().is_empty());
}

#[test]
fn slash_doctor_esc_and_footer_click_close_it_and_row_clicks_stay() {
    let mut app = doctor_app(fake(), doctor_report());
    slash_doctor(&mut app);
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(!app.config_view_open());
    slash_doctor(&mut app);
    let area = Rect::new(0, 0, 80, 24);
    let mut buffer = Buffer::empty(area);
    let target = crate::view::render(&app, area, &mut buffer, None)
        .into_iter()
        .find(|target| target.id == TargetId::View(Spot::Esc))
        .expect("footer Esc target");
    assert_eq!(app.on_click(target.id), Effect::None);
    assert!(!app.config_view_open());
    // A report row takes no action: the view stays open.
    slash_doctor(&mut app);
    let selected = app
        .config_view_screen()
        .expect("the view is open")
        .list
        .selected();
    assert_eq!(app.on_click(TargetId::View(Spot::Row(0))), Effect::None);
    assert!(app.config_view_open());
    assert_eq!(
        app.config_view_screen()
            .expect("the view is open")
            .list
            .selected(),
        selected
    );
}

#[test]
fn slash_doctor_pages_a_report_taller_than_the_view() {
    let mut app = doctor_app(fake(), doctor_report());
    slash_doctor(&mut app);
    let frame = app.config_view_screen().expect("the view is open");
    assert_eq!(frame.list.selected(), 0);
    assert_eq!(frame.list.top(), 0);
    assert_eq!(frame.rows.len(), 1);
    assert_eq!(app.on_key(Key::Up, now()), Effect::None);
    assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    assert_eq!(app.on_key(Key::PageDown, now()), Effect::None);
    assert_eq!(app.on_key(Key::PageUp, now()), Effect::None);
    let frame = app.config_view_screen().expect("the view is open");
    assert_eq!(frame.list.selected(), 0);
    assert_eq!(frame.list.top(), 0);
    assert_eq!(app.on_edit(Edit::Paste("9".to_owned())), Effect::None);
    assert!(app.input().is_empty());
    assert!(app.config_view_open());
}

#[test]
fn slash_doctor_capture_failure_keeps_a_notice_and_opens_nothing() {
    let mut app = home(fake());
    let failure = "could not capture the `fiber doctor` output: boom".to_owned();
    app.set_doctor(Some(Arc::new(move || Err(failure.clone()))));
    assert_eq!(slash_doctor(&mut app), Effect::None);
    assert!(!app.config_view_open());
    // The notice carries the capture text: the same sentence the
    // headless door prints.
    assert!(
        app.notices().iter().any(
            |notice| matches!(notice, crate::app::NoticeLine::Notice { code, text, .. } if *code == ErrorCode::IoFailed && text == "could not capture the `fiber doctor` output: boom")
        ),
        "the failure notice names the capture text"
    );
}

/// An app on a listed hub with no local workspace: nothing is
/// attached and no directory is chosen.
fn remote_home(
    remote: Arc<crate::remote::Remote>,
    report: &contract::feedback::DoctorReport,
) -> App {
    let mut app = App::new(PathBuf::from("/client"));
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
        test_value
    });
    app.set_remote(remote);
    // A seam is present so the test would reach the hub-global read
    // without the early route; every Doctor input must skip it.
    app.set_configure(fake() as Arc<dyn Configure>);
    app.set_doctor(Some(doctor_reader(report)));
    app.set_size(80, 24);
    app
}

#[test]
fn slash_doctor_on_a_remote_home_needs_no_workspace() {
    let hub = FailingHub::new();
    let report = doctor_report();
    let mut app = remote_home(Arc::clone(&hub.remote), &report);
    assert_eq!(app.workspace(), None);
    // The view opens with no hub traffic: no seam read and no
    // workspace, local or hub-global.
    app.open_config_view(ConfigView::Doctor);
    assert!(app.config_view_open());
    assert!(hub.lines.try_recv().is_err());
    assert!(app.notices().is_empty());
    let frame = app.config_view_screen().expect("the view is open");
    assert_eq!(frame.title, "Doctor");
    assert_eq!(frame.rows.len(), 1);
    // Navigation, edits and Esc use the local view state, not the hub.
    assert_eq!(app.config_view_key(&Key::PageDown), Some(Effect::None));
    assert!(hub.lines.try_recv().is_err());
    let frame = app.config_view_screen().expect("the view is open");
    assert_eq!(frame.list.selected(), 0);
    assert_eq!(
        app.config_view_edit(&Edit::Paste("9".to_owned())),
        Some(Effect::None)
    );
    assert!(hub.lines.try_recv().is_err());
    assert!(app.input().is_empty());
    assert!(app.config_view_open());
    // A report-row click stays inert through the same route: no hub
    // traffic, no notice, and the view still open, though the skipped
    // hub-global read would fail.
    assert_eq!(app.config_view_click(Spot::Row(0)), Effect::None);
    assert!(hub.lines.try_recv().is_err());
    assert!(app.notices().is_empty());
    assert!(app.config_view_open());
    assert_eq!(app.config_view_key(&Key::Esc), Some(Effect::None));
    assert!(!app.config_view_open());
    assert!(app.notices().is_empty());
    // And the hub read the view skipped would have failed.
    let error = hub.reject_global_file();
    assert_eq!(error.code, contract::ErrorCode::StaleRequest);
}

/// The wheel shifts the visible rows three a step, keeping a visible
/// selection where it was, with no seam or workspace involved
/// (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_shifts_three_rows_and_keeps_a_visible_selection() {
    use super::doctor_view::Doctor;
    use crate::settings_view::Act;
    let report = doctor_report();
    let mut view = Doctor::open(report);
    for _ in 0..10 {
        assert!(matches!(view.key(&Key::Down, 24), Act::Stay));
    }
    assert_eq!(
        (view.frame().list.top(), view.frame().list.selected()),
        (0, 0)
    );
    assert!(matches!(view.wheel(false, 24), Act::Stay));
    assert_eq!(view.frame().list.top(), 0);
    assert_eq!(view.frame().list.selected(), 0);
}
