//! Tests for the configuration views on the app: opening `/settings` on
//! home and attached, the keys a view takes and the ones it leaves, the
//! seam's absence, the editor's return and the theme a choice queues
//! (`docs/tui.md`, "Swapped views").

use contract::ErrorCode;
use contract::{HubEventKind, events::EventKind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use super::super::{App, Effect};
use super::ConfigView;
use crate::Configure;
use crate::configure::{
    Layer, LoginKind, LoginTarget, SettingControl, SettingRow, Shown, WriteScope,
};
use crate::configure_fake::{Fake, controlled, file, placed};
use crate::editor::OpenFile;
use crate::keys::{Button, Edit, Key, Mouse, MouseKind};
use crate::link::Line;
use crate::mouse::TargetId;
use crate::swapped::Spot;
use contract::settings::SettingsTab;

const SESSION: &str = "s_aaaaaaaaaaaaaaaa";

/// The injected clock's now.
fn now() -> Instant {
    contract::clock::Clock::now(fakes::clock::FakeClock::new().as_ref())
}

/// `row` on the first tab, labelled with its key.
fn appearance(row: SettingRow) -> SettingRow {
    let key = row.key.clone();
    placed(row, SettingsTab::Appearance, &key)
}

/// A free-text row on the first tab, labelled with its key.
fn row(key: &str, value: Shown, layer: &str, scope: WriteScope) -> SettingRow {
    appearance(crate::configure_fake::row(key, value, layer, scope))
}

/// A seam over two rows, both on the first tab.
fn fake() -> Arc<Fake> {
    let mut fake = Fake::new(vec![
        appearance(controlled(
            "compaction.tokens",
            Shown::Value("400000".to_owned()),
            "default",
            WriteScope::Any { repo: true },
            SettingControl::Number,
        )),
        appearance(controlled(
            "tui.theme",
            Shown::Unset,
            "default",
            WriteScope::Any { repo: false },
            SettingControl::Theme,
        )),
    ]);
    fake.themes = vec!["solar".to_owned()];
    Arc::new(fake)
}

/// The configuration fixture with a free-text row for routing tests.
fn fake_with_text(key: &str) -> Arc<Fake> {
    let fake = fake();
    fake.rows
        .lock()
        .expect("fixture rows mutex")
        .as_mut()
        .expect("fixture rows")
        .push(appearance(controlled(
            key,
            Shown::Value("\"vim\"".to_owned()),
            "global",
            WriteScope::Any { repo: false },
            SettingControl::Text,
        )));
    fake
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

/// An app attached to [`SESSION`], with `seam`.
fn attached(seam: Arc<Fake>) -> App {
    let mut app = home(seam);
    app.attach(contract::SessionId(SESSION.to_owned()));
    app
}

/// Types `/settings` and presses Enter.
fn slash_settings(app: &mut App) -> Effect {
    for ch in "/settings".chars() {
        app.on_key(Key::Char(ch), now());
    }
    app.on_key(Key::Enter, now())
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

/// A session line of `kind` on [`SESSION`].
fn session_line(kind: &str, payload: serde_json::Value) -> Line {
    Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::from_name(kind),
            contract::SessionId(SESSION.to_owned()),
            0,
            None,
            Some(contract::ActionId("a_1".to_owned())),
            None,
            payload.as_object().cloned().unwrap_or_default(),
        )
    })
}

fn settings_app_with_home(
    seam: Arc<Fake>,
    workspace: &std::path::Path,
    home: Option<PathBuf>,
) -> App {
    let mut app = App::new_with_home(workspace.to_path_buf(), home);
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: workspace.to_path_buf(),
            project: "-settings-test".to_owned(),
            git: false,
        };
        test_value
    });
    app.set_configure(seam as Arc<dyn Configure>);
    app.set_size(80, 24);
    app
}

fn settings_app(seam: Arc<Fake>, workspace: &std::path::Path) -> App {
    let home = crate::files::Roots::new(workspace.to_path_buf(), std::env::var_os("HOME")).home;
    settings_app_with_home(seam, workspace, home)
}

fn browser_fake(sandbox: &str, repository: &str) -> Arc<Fake> {
    Arc::new(Fake::new(vec![
        appearance(controlled(
            "sandbox.allow_write",
            Shown::Value(sandbox.to_owned()),
            "global",
            WriteScope::Any { repo: true },
            SettingControl::StringList,
        )),
        appearance(controlled(
            "repository_extensions",
            Shown::Value(repository.to_owned()),
            "repository",
            WriteScope::Any { repo: true },
            SettingControl::RepositoryExtensions,
        )),
    ]))
}

fn frame_text(app: &App) -> Vec<String> {
    let frame = app.config_view_screen().expect("settings frame");
    let rows = frame.rows.iter().map(|row| {
        row.iter()
            .map(|(text, _, _)| text.as_str())
            .collect::<String>()
    });
    rows.chain(frame.below.iter().cloned()).collect()
}

/// The rendered swapped-view Esc target.
fn footer_esc_target(app: &App) -> TargetId {
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None)
        .into_iter()
        .find(|target| target.id == TargetId::View(Spot::Esc))
        .map(|target| target.id)
        .expect("footer Esc target")
}

#[test]
fn folder_browser_lists_only_sorted_directories_and_picks_a_folder() {
    let tree = fakes::TempDir::new("settings-folder-browser");
    let home = tree.path().join("home");
    let workspace = tree.path().join("repo");
    for path in [
        home.join("zeta"),
        home.join("alpha"),
        home.join(".hidden"),
        workspace.join("extensions"),
    ] {
        std::fs::create_dir_all(&path).unwrap_or_else(|error| panic!("create {path:?}: {error}"));
    }
    std::fs::write(home.join("note.txt"), "not a folder")
        .unwrap_or_else(|error| panic!("write file: {error}"));
    let seam = browser_fake("[]", "[]");
    let mut app = settings_app_with_home(
        Arc::clone(&seam),
        &workspace,
        Some(tree.path().to_path_buf()),
    );
    app.open_config_view_on(ConfigView::Settings, Some("sandbox.allow_write"));
    app.on_key(Key::Enter, now());
    app.on_key(Key::Enter, now());
    let rows = frame_text(&app);
    let home_row = rows
        .iter()
        .position(|row| row.trim().ends_with("home"))
        .expect("home tree folder listed");
    for _ in 0..home_row {
        app.on_key(Key::Down, now());
    }
    app.on_edit(Edit::Right);
    let rows = frame_text(&app);
    let names: std::collections::BTreeSet<&str> = rows
        .iter()
        .filter_map(|row| {
            [".hidden", "alpha", "zeta"]
                .into_iter()
                .find(|name| row.contains(name))
        })
        .collect();
    assert_eq!(names, [".hidden", "alpha", "zeta"].into_iter().collect());
    assert!(rows.iter().all(|row| !row.contains("note.txt")), "{rows:?}");
    let alpha_row = rows
        .iter()
        .position(|row| row.contains("alpha"))
        .expect("alpha is listed");
    for _ in 0..alpha_row {
        app.on_key(Key::Down, now());
    }
    app.on_key(Key::Enter, now());
    let writes = seam.writes();
    let picked = serde_json::json!([std::fs::canonicalize(home.join("alpha"))
        .unwrap_or_else(|error| panic!("canonicalize selected folder: {error}"))
        .to_string_lossy()])
    .to_string();
    assert_eq!(
        writes
            .last()
            .map(|(_, _, key, text)| (key.as_str(), text.as_str())),
        Some(("sandbox.allow_write", picked.as_str()))
    );
}

#[cfg(unix)]
#[test]
fn repository_browser_stays_in_the_canonical_workspace_and_opens_existing_entry() {
    let home_root = PathBuf::from(std::env::var_os("HOME").expect("test HOME"));
    let tree = fakes::TempDir::under(&home_root, "settings-repository-browser");
    let workspace = tree.path().join("repo");
    let extension = workspace.join("extensions");
    let outside = tree.path().join("outside");
    std::fs::create_dir_all(extension.join("nested"))
        .unwrap_or_else(|error| panic!("create extension: {error}"));
    std::fs::create_dir_all(&outside).unwrap_or_else(|error| panic!("create outside: {error}"));
    std::os::unix::fs::symlink(&outside, workspace.join("escape"))
        .unwrap_or_else(|error| panic!("create symlink: {error}"));

    let seam = browser_fake("[]", "[]");
    let mut app = settings_app(Arc::clone(&seam), &workspace);
    app.open_config_view_on(ConfigView::Settings, Some("repository_extensions"));
    app.on_key(Key::Enter, now());
    app.on_key(Key::Enter, now());
    let rows = frame_text(&app);
    assert!(rows.iter().any(|row| row.trim() == "repo"), "{rows:?}");
    assert!(
        rows.iter().any(|row| row.contains("extensions")),
        "{rows:?}"
    );
    assert!(rows.iter().all(|row| !row.contains("escape")), "{rows:?}");
    app.on_edit(Edit::Left);
    assert!(frame_text(&app).iter().any(|row| row.trim() == "repo"));

    let entries = serde_json::json!([{"path": extension.to_string_lossy(), "required": false}]);
    let seam = browser_fake("[]", &entries.to_string());
    let mut app = settings_app(Arc::clone(&seam), &workspace);
    app.open_config_view_on(ConfigView::Settings, Some("repository_extensions"));
    app.on_key(Key::Enter, now());
    app.on_key(Key::Enter, now());
    let rows = frame_text(&app);
    assert!(
        rows.iter().any(|row| row.trim() == "extensions"),
        "{rows:?}"
    );
    assert!(rows.iter().any(|row| row.contains("nested")), "{rows:?}");
    app.on_key(Key::Esc, now());
    app.on_key(Key::Esc, now());
    assert!(
        seam.writes().is_empty(),
        "opening and cancelling must not save"
    );
}

#[test]
fn repository_browser_without_a_canonical_workspace_keeps_delete_available() {
    let tree = fakes::TempDir::new("settings-no-repository");
    let workspace = tree.path().join("does-not-exist");
    let entry = serde_json::json!([
        {"path": "/missing/first", "required": false},
        {"path": "/missing/second", "required": false}
    ]);
    let seam = browser_fake("[]", &entry.to_string());
    let mut app = settings_app(Arc::clone(&seam), &workspace);
    app.open_config_view_on(ConfigView::Settings, Some("repository_extensions"));
    app.on_key(Key::Enter, now());
    app.on_key(Key::Enter, now());
    let rows = frame_text(&app);
    assert!(
        rows.iter()
            .any(|row| row.contains("No repository to pick folders from.")),
        "{rows:?}"
    );
    app.on_edit(Edit::Delete);
    assert_eq!(seam.writes().len(), 1);
}

#[test]
fn hub_global_settings_context_has_no_repository_browser_root() {
    let seam = browser_fake("[]", "[]");
    let app = App::new(None::<PathBuf>);
    let ctx = app.config_ctx(seam.as_ref(), std::path::Path::new("/hub-global"));
    assert!(ctx.canonical_workspace.is_none());
}

#[test]
fn remote_settings_context_has_no_browser_roots_even_with_a_home_argument() {
    let seam = browser_fake("[]", "[]");
    let app = App::new_with_home(None::<PathBuf>, Some(PathBuf::from("/client-home")));
    let ctx = app.config_ctx(seam.as_ref(), std::path::Path::new("/hub-global"));
    assert!(ctx.home.is_none());
    assert!(ctx.canonical_workspace.is_none());
}

#[test]
fn remote_settings_context_with_attached_session_has_no_browser_roots() {
    let seam = browser_fake("[]", "[]");
    let workspace = fakes::TempDir::new("remote-settings-workspace");
    let workspace_path = workspace.path().to_str().expect("temporary path is UTF-8");
    let mut app = App::new_with_home(None::<PathBuf>, Some(PathBuf::from("/client-home")));
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Remote {
            hub: "hub".to_owned(),
        };
        test_value
    });
    app.attach(contract::SessionId(SESSION.to_owned()));
    app.on_line(session_line(
        "session_status",
        serde_json::json!({
            "name": "attached", "workspace": workspace_path, "project": "-remote",
            "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2},
                "cost": 0.0, "subscription_cost": 0.0},
            "model": "a/b", "delegates": 0, "jobs": 0, "clients": 1,
            "state": "idle",
        }),
    ));
    let ctx = app.config_ctx(seam.as_ref(), std::path::Path::new("/hub-global"));
    assert!(ctx.home.is_none());
    assert!(ctx.canonical_workspace.is_none());
}

#[test]
fn slash_settings_opens_the_view_attached_and_on_home() {
    let seam = fake();
    let mut app = home(Arc::clone(&seam));
    assert_eq!(slash_settings(&mut app), Effect::None);
    assert!(app.config_view_open());
    assert!(app.input().is_empty());
    let rows = screen(&app);
    assert!(
        rows.first().is_some_and(|row| row.starts_with(" Settings")),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.starts_with("  › compaction.tokens")),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.trim() == "Changes save automatically"),
        "{rows:?}"
    );
    assert_eq!(seam.reads(), [PathBuf::from("/w")]);

    let mut app = attached(seam);
    slash_settings(&mut app);
    assert!(app.config_view_open());
    let rows = screen(&app);
    assert!(
        rows.iter().any(|row| row.starts_with("  Settings")),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.starts_with("   › compaction.tokens")),
        "{rows:?}"
    );
}

#[test]
fn settings_has_no_screen_reader_row() {
    // settled: slash_settings returns Effect::None, config_view_open()
    // holds, and draw_with renders synchronously, so the snapshotted
    // grid is the settled frame.
    // The pinned order and count are the contract for this fixture, not
    // incidental: the open tab holds its keys in the order read, then
    // its screen rows (`settings_view.rs`, `items`), Key bindings ends
    // Appearance (`docs/tui.md`, `/settings`, "Rows"; `SCREEN_ROWS`
    // order), and the fake reads two Appearance keys in fixed order.
    for on_home in [true, false] {
        let mut app = if on_home {
            home(fake())
        } else {
            attached(fake())
        };
        assert_eq!(slash_settings(&mut app), Effect::None);
        assert!(app.config_view_open());
        let painted = painted(&mut app, crate::ThemeSetting::Follow);
        let text = painted_text(&painted);
        let rows: Vec<&str> = text.lines().collect();
        assert!(rows.iter().any(|row| row.contains("Settings")), "{rows:?}");
        assert!(
            rows.iter().any(|row| row.contains("compaction.tokens")),
            "{rows:?}"
        );
        for needle in ["Screen reader", "tui.screen_reader"] {
            assert!(
                rows.iter().all(|row| !row.contains(needle)),
                "/settings draws no {needle} row: {rows:?}"
            );
        }
        if on_home {
            insta::assert_snapshot!("settings_has_no_screen_reader_row", text);
        } else {
            insta::assert_snapshot!("settings_has_no_screen_reader_row_attached", text);
        }
    }
}

#[test]
fn an_explicitly_injected_fake_opens_settings() {
    // Product defaults have no configure seam; this path needs the test fake.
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
    app.set_configure(Arc::new(Fake::new(Vec::new())) as Arc<dyn Configure>);
    app.set_size(80, 24);
    assert_eq!(slash_settings(&mut app), Effect::None);
    assert!(app.config_view_open());
    assert_eq!(
        app.config_view_screen().map(|frame| frame.footer),
        Some("↑↓/PgUp/PgDn move · ←→ tab · / search · Enter/Space change · Tab layer · Delete reset · Ctrl+G open file".to_owned())
    );
}

#[test]
fn notices_show_above_the_open_view_on_home_and_attached() {
    // Notices float above the conversation (`docs/tui.md`, "Notices"),
    // and above a configuration view swapped into its place.
    for on_home in [false, true] {
        let mut app = if on_home {
            home(fake())
        } else {
            attached(fake())
        };
        app.push_notice(
            ErrorCode::ConfigInvalid,
            "The theme solar floats above.".to_owned(),
        );
        slash_settings(&mut app);
        assert!(app.config_view_open());
        let rows = screen(&app);
        assert!(
            rows.iter().any(|row| row.contains("floats above")),
            "{rows:?}"
        );
    }
}

#[test]
fn esc_and_its_footer_click_close_settings_without_writes() {
    let seam = fake();
    let mut app = attached(Arc::clone(&seam));
    slash_settings(&mut app);
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(!app.config_view_open());
    slash_settings(&mut app);
    let target = footer_esc_target(&app);
    assert_eq!(app.on_click(target), Effect::None);
    assert!(!app.config_view_open());
    assert!(seam.writes().is_empty());
}

#[test]
fn every_key_but_ctrl_c_lands_in_the_view() {
    let mut app = attached(fake());
    slash_settings(&mut app);
    for key in [Key::Char('x'), Key::Tab, Key::BackTab, Key::AltP, Key::F1] {
        assert_eq!(app.on_key(key.clone(), now()), Effect::None, "{key:?}");
    }
    assert!(app.input().is_empty());
    assert!(app.keymap_top().is_none());
    assert!(app.config_view_open());
}

#[test]
fn ctrl_c_still_reaches_the_quit_flow() {
    let mut app = attached(fake());
    slash_settings(&mut app);
    let now = now();
    assert_eq!(app.on_key(Key::CtrlC, now), Effect::None);
    let later = now.checked_add(Duration::from_millis(10)).unwrap_or(now);
    assert_eq!(app.on_key(Key::CtrlC, later), Effect::Quit);
}

#[test]
fn an_approval_waits_until_the_view_closes() {
    let mut app = attached(fake());
    slash_settings(&mut app);
    app.on_line(session_line(
        "tool_call_requested",
        serde_json::json!({"name": "shell", "arguments": {"command": "ls"}}),
    ));
    app.on_line(session_line(
        "permission_requested",
        serde_json::json!({"request_id": "r_1", "effects": ["executes"],
            "reversible": true, "step": "review"}),
    ));
    assert!(app.panel().is_some());
    // The first Esc closes the view; the panel keeps its request.
    app.on_key(Key::Esc, now());
    assert!(!app.config_view_open());
    assert!(app.panel().is_some());
}

#[test]
fn editor_setting_reads_the_configured_value_from_its_row() {
    let mut app = attached(fake_with_text("tui.editor"));
    assert_eq!(app.editor_setting().as_deref(), Some("vim"));
}

#[test]
fn opening_settings_on_a_key_focuses_that_row() {
    let mut app = attached(fake_with_text("tui.editor"));
    app.open_config_view_on(ConfigView::Settings, Some("tui.editor"));
    let rows = app
        .config_view_screen()
        .map(|frame| frame.rows)
        .unwrap_or_default();
    assert!(
        rows.iter()
            .flatten()
            .any(|row| row.0.contains("tui.editor") && row.2 != crate::swapped::Ink::Plain),
        "{rows:?}"
    );
}

#[test]
fn clicking_the_no_editor_notice_opens_settings_with_editor_focused() {
    let mut app = attached(fake_with_text("tui.editor"));
    app.editor_returned(
        crate::editor::Target::Draft,
        Err(crate::editor::NO_EDITOR.to_owned()),
    );
    let targets = [crate::mouse::Target {
        id: TargetId::Notice(0),
        rect: ratatui::layout::Rect::new(0, 0, 40, 1),
    }];
    let mut pointer = crate::mouse::Pointer::default();
    let press = Mouse {
        kind: MouseKind::Press(Button::Left),
        col: 1,
        row: 0,
    };
    let release = Mouse {
        kind: MouseKind::Release,
        col: 1,
        row: 0,
    };
    app.on_mouse_inner(&press, &targets, &mut pointer, true, now());
    app.on_mouse_inner(&release, &targets, &mut pointer, true, now());
    let rows = app
        .config_view_screen()
        .map(|frame| frame.rows)
        .unwrap_or_default();
    assert!(
        rows.iter()
            .flatten()
            .any(|row| row.0.contains("tui.editor") && row.2 != crate::swapped::Ink::Plain),
        "{rows:?}"
    );
}

#[test]
fn opening_a_view_drops_its_unsaved_field() {
    let seam = fake_with_text("test.text");
    let mut app = attached(Arc::clone(&seam));
    app.open_config_view_on(ConfigView::Settings, Some("test.text"));
    app.on_key(Key::Enter, now());
    app.on_key(Key::Char('9'), now());
    let draft = |app: &App| {
        app.config_view_screen()
            .and_then(|frame| frame.chrome)
            .and_then(|chrome| chrome.draft)
    };
    assert!(draft(&app).is_some());
    app.open_config_view(ConfigView::Settings);
    assert!(draft(&app).is_none());
    assert!(seam.writes().is_empty());
}

#[test]
fn ctrl_g_returns_the_file_to_open() {
    let mut app = attached(fake());
    slash_settings(&mut app);
    assert_eq!(
        app.on_key(Key::CtrlG, now()),
        Effect::OpenFile(OpenFile {
            path: file(Layer::Global),
            line: None
        })
    );
}

#[test]
fn file_closed_rereads_the_rows() {
    let seam = fake();
    let mut app = attached(Arc::clone(&seam));
    slash_settings(&mut app);
    app.config_file_closed(Ok(()));
    assert_eq!(seam.reads().len(), 2);
    assert_eq!(app.notices.newest(), None);
}

#[test]
fn save_setting_writes_the_global_layer_through_the_seam() {
    // The rail queues the save; the seam write below is what the
    // loop's `save_shares` reaches.
    let seam = fake();
    let mut app = home(Arc::clone(&seam));
    app.save_setting("tui.theme", "\"solar\"");
    assert_eq!(
        seam.writes(),
        [(
            PathBuf::from("/w"),
            Layer::Global,
            "tui.theme".to_owned(),
            "\"solar\"".to_owned()
        )]
    );
    assert_eq!(app.notices.newest(), None);
}

#[test]
fn global_save_without_a_workspace_writes_at_the_hub_global_parent() {
    use serde_json::json;
    // With no local workspace the hub-global parent stands in for the
    // workspace: the global file answers once, and the set names the
    // parent at the global layer.
    no_workspace_remote_case(
        vec![
            (
                json!({"command":"configure","args":{"operation":"global_file"}}),
                json!({"file":"/hub/config.json"}),
            ),
            (
                json!({"command":"configure","args":{"operation":"set","workspace":"/hub","layer":"global","key":"model","text":"\"hub/m\""}}),
                json!({"file":"/hub/config.json","warnings":[]}),
            ),
        ],
        |mut app| {
            app.save_setting("model", "\"hub/m\"");
            assert_eq!(app.notices.newest(), None);
        },
    );
}

#[test]
fn a_file_error_is_a_notice() {
    let mut app = attached(fake());
    slash_settings(&mut app);
    app.config_file_closed(Err("The editor exited with status 1.".to_owned()));
    assert_eq!(
        app.notices.newest(),
        Some("The editor exited with status 1.")
    );
}

#[test]
fn a_usage_line_sets_the_reload_cost() {
    let mut app = attached(fake());
    app.on_line(session_line(
        "usage_recorded",
        serde_json::json!({"generation_id": "g_1", "model": "a/b",
            "tokens": {"input": 1000, "cache_read": 200000,
                "cache_write": {"1h": 34}, "output": 5000},
            "input_bytes": 1, "cost": null}),
    ));
    // A copy of another session's call, and an extension's, change
    // nothing.
    app.on_line(session_line(
        "usage_recorded",
        serde_json::json!({"generation_id": "g_2", "model": "a/b",
            "tokens": {"input": 1, "cache_read": 0, "cache_write": {}, "output": 0},
            "input_bytes": 1, "cost": null, "origin_session_id": "s_bbbbbbbbbbbbbbbb"}),
    ));
    app.on_line(session_line(
        "usage_recorded",
        serde_json::json!({"generation_id": "g_3", "model": "a/b",
            "tokens": {"input": 1, "cache_read": 0, "cache_write": {}, "output": 0},
            "input_bytes": 1, "cost": null, "extension": "x"}),
    ));
    slash_settings(&mut app);
    let below = app.config_view_screen().map(|frame| frame.below);
    assert_eq!(
        below.and_then(|below| below.last().cloned()),
        Some(
            "compaction.tokens · using the default · changing compaction.tokens needs a reload (~201k tokens)"
                .to_owned()
        )
    );
}

#[test]
fn a_theme_choice_is_taken_once() {
    let mut app = attached(fake());
    slash_settings(&mut app);
    // Down focuses the theme row; Enter steps it to the first theme.
    for key in [Key::Down, Key::Enter] {
        app.on_key(key, now());
    }
    assert!(matches!(
        app.take_theme_choice(),
        Some(crate::ThemeSetting::Follow)
    ));
    assert!(app.take_theme_choice().is_none());
}

#[test]
fn the_quit_question_takes_keys_over_the_view() {
    let mut app = attached(fake());
    app.phase = super::super::Phase::Attached {
        session: contract::SessionId(SESSION.to_owned()),
        busy: true,
    };
    slash_settings(&mut app);
    let at = now();
    app.on_key(Key::CtrlC, at);
    app.on_key(Key::CtrlC, at);
    assert!(app.quit_open());
    assert_eq!(app.on_key(Key::Enter, at), Effect::Quit);
}

#[test]
fn a_new_session_stroke_does_not_leave_the_view() {
    let mut app = attached(fake());
    slash_settings(&mut app);
    let stroke = crate::stroke::Stroke::parse("ctrl+n").unwrap_or_else(|err| panic!("{err}"));
    app.on_press(stroke, now());
    assert!(app.config_view_open());
    assert!(app.session().is_some());
}

#[test]
fn the_view_hides_the_cursor_and_keeps_the_input_box_attached() {
    let mut app = attached(fake());
    slash_settings(&mut app);
    let area = Rect::new(0, 0, 80, 24);
    assert_eq!(crate::view::cursor(&app, area), None);
    // Attached, the view takes the conversation's place, not the screen.
    let rows = screen(&app);
    assert!(rows.iter().any(|row| row == " ▌ ›"), "{rows:#?}");
    app.on_key(Key::Esc, now());
    assert!(crate::view::cursor(&app, area).is_some());
}

#[test]
fn the_reload_cost_is_the_session_on_screens_only() {
    let mut app = attached(fake());
    app.on_line(session_line(
        "usage_recorded",
        serde_json::json!({"generation_id": "g_1", "model": "a/b",
            "tokens": {"input": 10, "cache_read": 0, "cache_write": {}, "output": 0},
            "input_bytes": 1, "cost": null}),
    ));
    app.go_home();
    app.open_config_view(ConfigView::Settings);
    assert_eq!(
        app.config_view_screen()
            .and_then(|frame| frame.below.last().cloned()),
        Some(
            "compaction.tokens · using the default · changing compaction.tokens needs a reload"
                .to_owned()
        )
    );
}

#[test]
fn a_save_says_the_reload_cost_of_the_session_on_screen() {
    for (on_home, said) in [
        (
            false,
            "changing compaction.tokens needs a reload (~201k tokens)",
        ),
        (true, "changing compaction.tokens needs a reload"),
    ] {
        let mut app = attached(fake());
        app.on_line(session_line(
            "usage_recorded",
            serde_json::json!({"generation_id": "g_1", "model": "a/b",
                "tokens": {"input": 1000, "cache_read": 200000,
                    "cache_write": {"1h": 34}, "output": 5000},
                "input_bytes": 1, "cost": null}),
        ));
        if on_home {
            app.go_home();
        }
        app.open_config_view(ConfigView::Settings);
        app.on_key(Key::Enter, now());
        for _ in 0..6 {
            app.on_key(Key::Backspace, now());
        }
        for ch in "200000".chars() {
            app.on_key(Key::Char(ch), now());
        }
        app.on_key(Key::Enter, now());
        let below = app
            .config_view_screen()
            .map(|frame| frame.below)
            .unwrap_or_default();
        assert!(
            below.iter().any(|line| line.ends_with(said)),
            "on_home {on_home}: {below:?}"
        );
    }
}

#[test]
fn an_edit_goes_to_the_open_field_not_the_input_box() {
    let mut app = attached(fake_with_text("test.text"));
    app.open_config_view_on(ConfigView::Settings, Some("test.text"));
    app.on_key(Key::Enter, now());
    app.on_edit(Edit::Paste("9".to_owned()));
    let text = app
        .config_view_screen()
        .and_then(|frame| frame.chrome)
        .and_then(|chrome| chrome.draft)
        .map(|draft| draft.text);
    assert!(
        text.is_some_and(|text| text.ends_with('9')),
        "the field takes the paste"
    );
    assert!(app.input().is_empty());
}

/// A connected app attached to [`SESSION`], with `seam`: the link is up,
/// so a command can go out.
fn connected(seam: Arc<Fake>) -> App {
    let mut app = home(seam);
    app.on_line(crate::link::Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }));
    app.attach(contract::SessionId(SESSION.to_owned()));
    app
}

/// Types `/tools` and presses Enter.
fn slash_tools(app: &mut App) -> Effect {
    for ch in "/tools".chars() {
        app.on_key(Key::Char(ch), now());
    }
    app.on_key(Key::Enter, now())
}

/// Types `/rules` and presses Enter.
fn slash_rules(app: &mut App) -> Effect {
    for ch in "/rules".chars() {
        app.on_key(Key::Char(ch), now());
    }
    app.on_key(Key::Enter, now())
}

/// The command lines an effect sends, parsed.
fn sent(effect: Effect) -> Vec<serde_json::Value> {
    crate::app::testkit::sent_lines(effect)
        .map(|lines| {
            lines
                .into_iter()
                .map(|(_, line)| serde_json::from_str(&line).unwrap_or_default())
                .collect()
        })
        .unwrap_or_default()
}

/// Opens `/tools` on a connected app and returns the sent command's id.
fn open_tools(app: &mut App) -> String {
    let lines = sent(slash_tools(app));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "tools");
    assert_eq!(lines[0]["session_id"], SESSION);
    lines[0]["id"].as_str().unwrap_or_default().to_owned()
}

fn tools_answer() -> serde_json::Value {
    serde_json::json!({"tools": [
        {"name": "read", "source": "builtin", "state": "full", "bytes": 10},
        {"name": "mcp__m__x", "source": "mcp", "server": "m",
         "tool": "x", "state": "deferred", "bytes": 1}]})
}

#[test]
fn slash_tools_with_no_session_is_the_notice_and_opens_nothing() {
    let mut app = home(fake());
    assert_eq!(slash_tools(&mut app), Effect::None);
    assert_eq!(app.notices.newest(), Some("No session on screen."));
    assert!(!app.config_view_open());
}

#[test]
fn slash_tools_sends_tools_for_the_session_on_screen() {
    let mut app = connected(fake());
    let id = open_tools(&mut app);
    assert!(id.starts_with("c_"), "{id}");
    assert!(app.config_view_open());
    let frame = app.config_view_screen().expect("the view is open");
    assert_eq!(frame.title, "Tools");
    assert!(
        frame
            .below
            .first()
            .is_some_and(|line| line == "Reading the tools…")
    );
}

#[test]
fn the_answer_to_the_sent_id_fills_the_view() {
    let mut app = connected(fake());
    let id = open_tools(&mut app);
    app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": "c_other", "result": tools_answer()}),
    ));
    let frame = app.config_view_screen().expect("the view is open");
    assert!(
        frame
            .below
            .first()
            .is_some_and(|line| line == "Reading the tools…"),
        "{frame:?}"
    );
    app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": id, "result": tools_answer()}),
    ));
    let frame = app.config_view_screen().expect("the view is open");
    assert!(
        frame
            .rows
            .iter()
            .any(|row| row.first().is_some_and(|cell| cell.0.contains("read"))),
        "{frame:?}"
    );
    assert!(
        frame
            .rows
            .iter()
            .any(|row| row.first().is_some_and(|cell| cell.0.contains('x'))),
        "{frame:?}"
    );
}

#[test]
fn a_session_rejection_of_tools_shows_its_message() {
    let mut app = connected(fake());
    let id = open_tools(&mut app);
    app.on_line(session_line(
        "command_rejected",
        serde_json::json!({"command_id": id, "code": "busy", "message": "Busy."}),
    ));
    let frame = app.config_view_screen().expect("the view is open");
    assert_eq!(frame.below.first().map(String::as_str), Some("Busy."));
    assert_eq!(
        frame.below.last().map(String::as_str),
        Some(
            "Built-in tools are always on. Tools from MCP servers and extensions get switches here."
        )
    );
}

#[test]
fn a_hub_rejection_of_tools_shows_its_message() {
    let mut app = connected(fake());
    let id = open_tools(&mut app);
    app.on_line(crate::link::Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({"command_id": id, "code": "busy", "message": "Busy."})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    }));
    let frame = app.config_view_screen().expect("the view is open");
    assert_eq!(frame.below.first().map(String::as_str), Some("Busy."));
    assert_eq!(
        frame.below.last().map(String::as_str),
        Some(
            "Built-in tools are always on. Tools from MCP servers and extensions get switches here."
        )
    );
}

#[test]
fn a_click_on_the_panels_tools_line_opens_the_tools_view() {
    let mut app = connected(fake());
    let effect = app.on_click(crate::mouse::TargetId::Panel(
        crate::app::panel::Spot::Tools,
    ));
    let lines = sent(effect);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "tools");
    assert_eq!(lines[0]["session_id"], SESSION);
    assert!(app.config_view_open());
    let frame = app.config_view_screen().expect("the view is open");
    assert_eq!(frame.title, "Tools");
}

#[test]
fn left_and_right_reach_the_tools_view_not_the_draft() {
    let seam = fake();
    let mut app = connected(seam.clone());
    let id = open_tools(&mut app);
    app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": id, "result": tools_answer()}),
    ));
    app.on_edit(Edit::Right);
    assert!(app.input().is_empty());
    app.on_key(Key::Char(' '), now());
    let switched = seam.switched.lock().unwrap().clone();
    assert_eq!(switched.len(), 1);
    assert_eq!(switched[0].2, crate::configure::SwitchScope::Everywhere);
}

/// A `preamble_built` naming `model`.
fn preamble(model: &str) -> Line {
    session_line(
        "preamble_built",
        serde_json::json!({
            "reason": "start", "model": model, "context_window": 200000,
            "trigger_at": 150000, "thinking": null,
            "tool_choice": "auto", "cache_lifetime": "5m",
            "system_prompt": "", "tools": [],
        }),
    )
}

/// A `usage_recorded` whose prompt is `input` tokens.
fn usage_of(input: u64) -> Line {
    session_line(
        "usage_recorded",
        serde_json::json!({"generation_id": "g_1", "model": "a/b",
            "tokens": {"input": input, "cache_read": 0, "cache_write": {}, "output": 0},
            "input_bytes": 1, "cost": null}),
    )
}

/// A catalogue entry for `reference`, priced at `micros` per million
/// tokens when given.
fn priced(reference: &str, micros: Option<u64>) -> crate::catalogue::ModelEntry {
    let (provider, id) = reference.split_once('/').unwrap();
    crate::catalogue::ModelEntry {
        recommended: false,
        reference: reference.to_owned(),
        provider: provider.to_owned(),
        id: id.to_owned(),
        levels: Vec::new(),
        default_level: None,
        configured: None,
        roles: Vec::new(),
        is_new: false,
        name: None,
        price: micros.map(|micros| crate::catalogue::Price {
            micros_per_mtok: micros,
            input: micros,
            output: micros,
            tiers: Vec::new(),
        }),
    }
}

/// The tools view on an app that made a call of `usage` tokens on model
/// `a/b`, with `entry` in the catalogue.
fn tools_view(
    usage: Option<u64>,
    entry: Option<crate::catalogue::ModelEntry>,
) -> crate::swapped::Frame {
    let mut app = connected(fake());
    app.on_line(preamble("a/b"));
    if let Some(tokens) = usage {
        app.on_line(usage_of(tokens));
    }
    app.on_models(Ok(crate::catalogue::Catalogue {
        installable: Vec::new(),
        models: entry.into_iter().collect(),
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    }));
    let id = open_tools(&mut app);
    app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": id, "result": tools_answer()}),
    ));
    app.config_view_screen().expect("the view is open")
}

#[test]
fn the_tools_footer_names_keys_and_the_last_row_says_what_the_rebuild_costs() {
    // 84,000 tokens at $3.69 per million is $0.30996.
    let frame = tools_view(Some(84_000), Some(priced("a/b", Some(3_690_000))));
    assert_eq!(
        frame.footer,
        "↑↓/PgUp/PgDn move · ←→ switch · Space toggle · Esc close"
    );
    assert_eq!(
        frame.below.last().map(String::as_str),
        Some("a change rebuilds the cache (~84k tokens · $0.31) on reload")
    );
    let frame = tools_view(Some(84_000), Some(priced("a/b", None)));
    assert_eq!(
        frame.below.last().map(String::as_str),
        Some("a change rebuilds the cache (~84k tokens) on reload")
    );
    // Another model's price is not this one's.
    let frame = tools_view(Some(84_000), Some(priced("a/c", Some(3_690_000))));
    assert_eq!(
        frame.below.last().map(String::as_str),
        Some("a change rebuilds the cache (~84k tokens) on reload")
    );
    let frame = tools_view(None, Some(priced("a/b", Some(3_690_000))));
    assert_eq!(
        frame.below.last().map(String::as_str),
        Some("a change rebuilds the cache on reload")
    );
}

/// The tools view's last row prices the session's model: the status
/// model wins over the preamble's, whose entry carries no price
/// (`docs/tui.md`, "The model picker").
#[test]
fn the_tools_last_row_prices_the_status_model_over_the_preamble() {
    let mut app = connected(fake());
    app.on_line(preamble("a/b"));
    app.on_line(session_line(
        "session_status",
        serde_json::json!({
            "name": "fix the parser", "workspace": "/w", "project": "-w",
            "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2},
                "cost": 0.0, "subscription_cost": 0.0},
            "model": "a/c", "delegates": 0, "jobs": 0, "clients": 0,
            "state": "idle",
        }),
    ));
    app.on_line(usage_of(84_000));
    app.on_models(Ok(crate::catalogue::Catalogue {
        installable: Vec::new(),
        models: vec![priced("a/b", None), priced("a/c", Some(3_690_000))],
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    }));
    let id = open_tools(&mut app);
    app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": id, "result": tools_answer()}),
    ));
    let frame = app.config_view_screen().expect("the view is open");
    assert_eq!(
        frame.footer,
        "↑↓/PgUp/PgDn move · ←→ switch · Space toggle · Esc close"
    );
    assert_eq!(
        frame.below.last().map(String::as_str),
        Some("a change rebuilds the cache (~84k tokens · $0.31) on reload")
    );
}

#[test]
fn the_tools_last_row_counts_only_the_session_on_screen() {
    let mut app = connected(fake());
    app.on_line(usage_of(84_000));
    app.attach(contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned()));
    let lines = sent(slash_tools(&mut app));
    let id = lines[0]["id"].as_str().unwrap_or_default().to_owned();
    app.on_line(Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::CommandAccepted,
            contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned()),
            0,
            None,
            None,
            None,
            serde_json::json!({"command_id": id, "result": tools_answer()})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        )
    }));
    let frame = app.config_view_screen().expect("the view is open");
    assert_eq!(
        frame.footer,
        "↑↓/PgUp/PgDn move · ←→ switch · Space toggle · Esc close"
    );
    assert_eq!(
        frame.below.last().map(String::as_str),
        Some("a change rebuilds the cache on reload")
    );
}

/// A seam with one global rule on line 1.
fn rules_fake() -> (Arc<Fake>, String) {
    let fake = fake();
    let rule = contract::rules::Rule {
        decision: contract::rules::RuleDecision::Allow,
        tool: "shell".to_owned(),
        prefix: "npm test".to_owned(),
        added: Some(1791331200000),
        session_id: Some(contract::SessionId("s_01".to_owned())),
    };
    let text = serde_json::to_string(&rule).unwrap_or_default();
    if let Ok(mut rules) = fake.rules.lock() {
        *rules = Ok((
            crate::configure::RulesSection {
                bad: Vec::new(),
                file: PathBuf::from("/home/rules"),
                rows: Ok(vec![crate::configure::RuleRow {
                    line: 1,
                    text: text.clone(),
                    rule,
                }]),
            },
            crate::configure::RulesSection {
                bad: Vec::new(),
                file: PathBuf::from("/home/projects/-w/rules"),
                rows: Ok(Vec::new()),
            },
        ));
    }
    (fake, text)
}

#[test]
fn slash_rules_opens_the_view_attached_and_on_home() {
    let seam = fake();
    let mut app = home(Arc::clone(&seam));
    assert_eq!(slash_rules(&mut app), Effect::None);
    assert!(app.config_view_open());
    assert!(app.input().is_empty());
    let rows = screen(&app);
    assert!(
        rows.first().is_some_and(|row| row.starts_with(" Rules")),
        "{rows:?}"
    );
    assert!(rows.iter().any(|row| row.trim() == "Global"), "{rows:?}");
    assert_eq!(seam.reads(), [PathBuf::from("/w")]);

    let mut app = attached(seam);
    slash_rules(&mut app);
    assert!(app.config_view_open());
    let rows = screen(&app);
    assert!(
        rows.iter().any(|row| row.starts_with("  Rules")),
        "{rows:?}"
    );
}

#[test]
fn delete_reaches_the_rules_view_not_the_draft() {
    let (seam, text) = rules_fake();
    let mut app = attached(Arc::clone(&seam));
    slash_rules(&mut app);
    assert_eq!(app.on_edit(Edit::Delete), Effect::None);
    assert_eq!(
        seam.revokes(),
        [(
            PathBuf::from("/w"),
            crate::configure::RulesScope::Global,
            1,
            text
        )]
    );
    assert!(app.input().is_empty());
    assert!(app.config_view_open());
}

#[test]
fn the_rules_view_reads_each_age_from_the_frames_wall_time() {
    let (seam, _) = rules_fake();
    let mut app = attached(seam);
    // The rule was added at 1791331200000; two days later it is "2d ago".
    app.set_now(now(), 1_791_331_200_000 + 2 * 86_400_000);
    slash_rules(&mut app);
    let rows = screen(&app);
    assert!(
        rows.iter()
            .any(|row| row.contains("allow shell:npm test · added 2d ago in s_01 · ✕")),
        "{rows:?}"
    );
    // With no wall time set, the rule shows the minute it was added.
    let (seam, _) = rules_fake();
    let mut app = attached(seam);
    slash_rules(&mut app);
    let rows = screen(&app);
    assert!(
        rows.iter()
            .any(|row| row.contains("added 2026-10-07 00:00 UTC in s_01")),
        "{rows:?}"
    );
}

#[test]
fn a_click_on_a_rules_x_revokes() {
    let (seam, text) = rules_fake();
    let mut app = attached(Arc::clone(&seam));
    slash_rules(&mut app);
    assert_eq!(app.on_click(TargetId::View(Spot::Revoke(1))), Effect::None);
    assert_eq!(
        seam.revokes(),
        [(
            PathBuf::from("/w"),
            crate::configure::RulesScope::Global,
            1,
            text
        )]
    );
    assert!(app.config_view_open());
}

#[test]
fn file_closed_rereads_the_rules() {
    let seam = fake();
    let mut app = attached(Arc::clone(&seam));
    slash_rules(&mut app);
    app.config_file_closed(Ok(()));
    assert_eq!(seam.reads().len(), 2);
}

fn remote_settings() -> (serde_json::Value, serde_json::Value) {
    use serde_json::json;
    (
        json!({"command":"configure","args":{"operation":"settings","workspace":"/w"}}),
        json!({"rows":[{"key":"model","shown":"value","value":"\"hub/m\"","layer":"global","file":"/hub/config.json","scope":"global_only","label":"Default model","description":"d","tab":"appearance","control":{"kind":"model"}}]}),
    )
}
fn remote_read() -> (serde_json::Value, serde_json::Value) {
    use serde_json::json;
    (
        json!({"command":"read_config","args":{"workspace":"/w","path":"/hub/config.json"}}),
        json!({"text":"original\r\n","version":"version-1"}),
    )
}

fn remote_editor_case(
    script: Vec<(serde_json::Value, serde_json::Value)>,
    test: impl FnOnce(App) + Send + 'static,
) {
    remote_case(
        script,
        |router| {
            let seam = Arc::new(Fake::new(vec![]));
            let remote = Arc::new(crate::remote::Remote::new(seam, "/client".into(), router));
            let mut app = attached(fake());
            app.set_remote(remote);
            app
        },
        test,
    );
}

/// A remote-home app with no local workspace: the seam and the remote
/// are the hub, so a global save resolves the hub-global parent.
fn no_workspace_remote_case(
    script: Vec<(serde_json::Value, serde_json::Value)>,
    test: impl FnOnce(App) + Send + 'static,
) {
    remote_case(
        script,
        |router| {
            let seam = Arc::new(Fake::new(vec![]));
            let remote = Arc::new(crate::remote::Remote::new(seam, "/client".into(), router));
            let mut app = App::new(None);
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
            app.set_size(80, 24);
            app.set_configure(Arc::clone(&remote) as Arc<dyn Configure>);
            app.set_remote(remote);
            app
        },
        test,
    );
}

/// A `hub_hello` the remote home reads: the link comes up.
fn hello() -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    })
}

/// A hub `command_accepted` no ask waits for: the loop drops it, so it
/// proves a second pass asks the hub nothing more.
fn stray_accepted() -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandAccepted,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: [
            (
                "command_id".to_owned(),
                serde_json::Value::String("c_deadbeefdeadbeef".to_owned()),
            ),
            ("result".to_owned(), serde_json::Value::Null),
        ]
        .into_iter()
        .collect(),
    })
}

/// The remote offer reads pending first. The home then reads the hub-global
/// file and settings, including the required `reviewer.enabled` chip value.
fn offer_script(pending: bool) -> Vec<(serde_json::Value, serde_json::Value)> {
    use serde_json::json;
    vec![
        (
            json!({"command":"configure","args":{"operation":"import_pending"}}),
            json!({"pending": pending}),
        ),
        (
            json!({"command":"configure","args":{"operation":"global_file"}}),
            json!({"file": "/hub/.fiber/config.json"}),
        ),
        (
            json!({"command":"configure","args":{"operation":"settings","workspace":"/hub/.fiber"}}),
            json!({"rows": [{
                "key":"reviewer.enabled", "shown":"value", "value":"true",
                "layer":"default", "scope":"global_only", "label":"L",
                "description":"D", "control":{"kind":"boolean"}
            }]}),
        ),
    ]
}

/// A remote home resolves its first-run offer from the hub machine's
/// home: pending shows the question, answered receipts do not. The
/// terminal's own home never answers, so a local receipt cannot still
/// the hub's offer and a missing one cannot fire it.
#[test]
fn remote_offer_follows_the_hubs_pending_answer() {
    for pending in [true, false] {
        no_workspace_remote_case(offer_script(pending), move |mut app| {
            drop(app.on_line(hello()));
            assert_eq!(app.home_screen().unwrap().question_import, pending);
            assert_eq!(app.notices.newest(), None);
            // The read runs once: a second pass asks the hub nothing
            // more, so a receipt landing mid-run changes nothing.
            drop(app.on_line(stray_accepted()));
            assert_eq!(app.home_screen().unwrap().question_import, pending);
        });
    }
}

/// A refused pending read is one notice and the offer stays down:
/// the terminal never shows an offer it cannot ground in the hub's
/// home.
#[test]
fn remote_offer_refused_stays_down_with_a_notice() {
    use serde_json::json;
    let mut script = vec![(
        json!({"command":"configure","args":{"operation":"import_pending"}}),
        json!({"reject": "no such operation"}),
    )];
    script.extend(offer_script(false).into_iter().skip(1));
    no_workspace_remote_case(script, |mut app| {
        drop(app.on_line(hello()));
        assert!(!app.home_screen().unwrap().question_import);
        assert_eq!(app.notices.newest(), Some("no such operation"));
        drop(app.on_line(stray_accepted()));
        assert!(!app.home_screen().unwrap().question_import);
    });
}

fn remote_case(
    script: Vec<(serde_json::Value, serde_json::Value)>,
    build: impl FnOnce(std::sync::Arc<crate::remote::Router>) -> App + Send + 'static,
    test: impl FnOnce(App) + Send + 'static,
) {
    use serde_json::{Value, json};
    use std::io::{BufRead, BufReader};
    use std::sync::mpsc;
    let deadline = fakes::Deadline::start();
    let router = crate::remote::Router::new();
    let (client, hub) = std::os::unix::net::UnixStream::pair().unwrap();
    let reader = client.try_clone().unwrap();
    router.attach(client);
    let (tx, _rx) = mpsc::channel();
    let feed =
        crate::link::Feed::new(tx, crate::link::Credits::new(64)).routed(Arc::clone(&router));
    let (server, served) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(hub.try_clone().unwrap());
        for (expected, result) in script {
            let mut text = String::new();
            reader.read_line(&mut text).unwrap();
            let line: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(line["command"], expected["command"]);
            assert_eq!(line["args"], expected["args"]);
            let payload = if let Some(message) = result.get("reject") {
                json!({"command_id":line["id"],"code":"stale_request","message":message})
            } else {
                json!({"command_id":line["id"],"result":result})
            };
            let kind = if payload.get("code").is_some() {
                "command_rejected"
            } else {
                "command_accepted"
            };
            crate::link::write_line(
                &hub,
                &json!({"kind":kind,"ts":1,"schema_version":1,"payload":payload}).to_string(),
            )
            .unwrap();
        }
        server.send(()).unwrap();
    });
    std::thread::spawn(move || crate::link::read_lines(reader, &feed));
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || {
        test(build(router));
        done.send(()).unwrap();
    });
    deadline.recv_or_fail(&finished, "remote editor behaviour");
    deadline.recv_or_fail(&served, "remote editor wire script");
}

#[test]
fn remote_ctrl_g_round_trips_and_rereads_after_success_stale_or_editor_error() {
    use serde_json::json;
    for outcome in ["ok", "stale", "editor"] {
        let mut script = vec![remote_settings(), remote_read()];
        if outcome != "editor" {
            script.push((json!({"command":"write_config","args":{"workspace":"/w","path":"/hub/config.json","text":"edited\n","version":"version-1"}}),if outcome=="stale" {json!({"reject":"file changed at hub"})} else {json!(null)}));
        }
        script.push(remote_settings());
        remote_editor_case(script, move |mut app| {
            app.open_config_view(ConfigView::Settings);
            let Effect::OpenFile(OpenFile { path: temp, .. }) = app.on_key(Key::CtrlG, now())
            else {
                panic!("remote editor copy");
            };
            assert_eq!(std::fs::read(&temp).unwrap(), b"original\r\n");
            assert_ne!(temp, PathBuf::from("/hub/config.json"));
            std::fs::write(&temp, "edited\n").unwrap();
            let dir = temp.parent().unwrap().to_path_buf();
            app.config_file_closed(if outcome == "editor" {
                Err("editor failed".into())
            } else {
                Ok(())
            });
            assert!(!dir.exists());
            assert!(app.config_view_open());
            match outcome {
                "ok" => assert_eq!(app.notices.newest(), None),
                "stale" => assert_eq!(app.notices.newest(), Some("file changed at hub")),
                "editor" => assert_eq!(app.notices.newest(), Some("editor failed")),
                _ => unreachable!(),
            }
        });
    }
}

#[test]
fn pending_editor_copy_drops_on_replacement_and_shutdown() {
    remote_editor_case(
        vec![remote_settings(), remote_read(), remote_read()],
        |mut app| {
            app.open_config_view(ConfigView::Settings);
            let Effect::OpenFile(OpenFile { path: first, .. }) = app.on_key(Key::CtrlG, now())
            else {
                panic!("first copy")
            };
            let Effect::OpenFile(OpenFile { path: second, .. }) = app.on_key(Key::CtrlG, now())
            else {
                panic!("second copy")
            };
            assert!(!first.parent().unwrap().exists());
            assert!(second.exists());
            drop(app);
            assert!(!second.parent().unwrap().exists());
        },
    );
}

#[test]
fn failed_remote_fetch_opens_nothing_and_client_files_never_use_the_hub() {
    use serde_json::json;
    let mut read = remote_read();
    read.1 = json!({"reject":"hub read refused"});
    remote_editor_case(vec![remote_settings(), read], |mut app| {
        app.open_config_view(ConfigView::Settings);
        assert_eq!(app.on_key(Key::CtrlG, now()), Effect::None);
        assert_eq!(app.notices.newest(), Some("hub read refused"));
        assert_eq!(
            app.config_act(super::Act::OpenLocal(Some("/client/keys.json".into()))),
            Effect::OpenFile(OpenFile {
                path: "/client/keys.json".into(),
                line: None
            })
        );
        assert_eq!(
            app.config_act(super::Act::OpenLocal(None)),
            Effect::OpenFile(OpenFile {
                path: file(Layer::Global),
                line: None
            })
        );
    });
    let mut local = attached(fake());
    assert_eq!(
        local.config_act(super::Act::OpenLocal(None)),
        Effect::OpenFile(OpenFile {
            path: file(Layer::Global),
            line: None
        })
    );
}

#[test]
fn failed_copy_cleanup_does_not_prevent_store_or_view_reread() {
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    remote_editor_case(
        vec![
            remote_settings(),
            remote_read(),
            (
                json!({"command":"write_config","args":{"workspace":"/w","path":"/hub/config.json","text":"original\r\n","version":"version-1"}}),
                json!(null),
            ),
            remote_settings(),
        ],
        |mut app| {
            app.open_config_view(ConfigView::Settings);
            let Effect::OpenFile(OpenFile { path: temp, .. }) = app.on_key(Key::CtrlG, now())
            else {
                panic!("copy")
            };
            let dir = temp.parent().unwrap().to_path_buf();
            let inner = dir.join("inner");
            std::fs::create_dir(&inner).unwrap();
            let held = inner.join("held");
            std::fs::write(&held, "held").unwrap();
            std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o500)).unwrap();
            assert_eq!(
                std::fs::remove_file(&held).unwrap_err().kind(),
                std::io::ErrorKind::PermissionDenied,
                "fixture must deny removal; do not run as root"
            );
            app.config_file_closed(Ok(()));
            assert!(dir.exists());
            assert_eq!(app.notices.newest(), None);
            std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        },
    );
}

/// A seam with an unset `tui.theme` and file themes `solar` and `solar dawn`.
fn theme_fake() -> Fake {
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
    fake.themes = vec!["solar".to_owned(), "solar dawn".to_owned()];
    fake
}

/// Types `/theme` and presses Enter.
fn slash_theme(app: &mut App) -> Effect {
    for ch in "/theme".chars() {
        app.on_key(Key::Char(ch), now());
    }
    app.on_key(Key::Enter, now())
}

/// The open theme picker's choice names, in order.
fn theme_choices(app: &App) -> Vec<String> {
    app.config_view_screen()
        .map(|frame| {
            frame
                .rows
                .iter()
                .map(|row| {
                    row.first()
                        .map(|(text, _, _)| text.clone())
                        .unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Paints `app` whole in `setting`, through the same two steps the
/// loop's theme apply performs, on an 80x24 test screen.
fn painted(app: &mut App, setting: crate::ThemeSetting) -> crate::screen::Screen<TestBackend> {
    let vars = [("COLORTERM".to_owned(), "truecolor".to_owned())];
    let (look, _) = crate::look::Look::new(setting, &|name| {
        vars.iter()
            .find(|(set, _)| set == name)
            .map(|(_, value)| value.clone())
    });
    let mut screen =
        crate::screen::Screen::new(TestBackend::new(80, 24), 80, 24).expect("a screen");
    screen.set_look(look);
    screen
        .draw_with(app, None, crate::view::render)
        .expect("a draw");
    screen
}

/// A painted screen's text, one row per line.
fn painted_text(screen: &crate::screen::Screen<TestBackend>) -> String {
    let buf = screen.backend().buffer();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol().to_owned())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn slash_theme_opens_the_picker_with_live_preview_and_esc_restore() {
    // A non-default entry theme: `tui.theme` saved as dark, so a restore
    // of `Default::default()` (`Follow`) cannot pass for the capture.
    let mut base = theme_fake();
    base.rows = std::sync::Mutex::new(Ok(vec![
        row(
            "compaction.tokens",
            Shown::Value("400000".to_owned()),
            "default",
            WriteScope::Any { repo: true },
        ),
        row(
            "tui.theme",
            Shown::Value("\"dark\"".to_owned()),
            "global",
            WriteScope::Any { repo: false },
        ),
    ]));
    let seam = Arc::new(base);

    // The picker lists the built-ins plus the seam's file themes, marking
    // the saved entry.
    let mut app = attached(Arc::clone(&seam));
    assert_eq!(slash_theme(&mut app), Effect::None);
    assert!(app.config_view_open());
    assert_eq!(
        theme_choices(&app),
        ["auto", "dark  (current)", "light", "solar", "solar dawn"]
    );
    let open = painted(&mut app, crate::ThemeSetting::Follow);
    insta::assert_snapshot!("theme_picker_open", painted_text(&open));

    // Moving focus previews each focused theme live. The saved dark entry
    // opens focused on dark; up previews auto, then down walks back.
    app.on_key(Key::Char('x'), now());
    assert_eq!(app.take_theme_choice(), None);
    app.on_key(Key::Up, now());
    assert_eq!(app.take_theme_choice(), Some(crate::ThemeSetting::Follow));
    app.on_key(Key::Down, now());
    assert_eq!(app.take_theme_choice(), Some(crate::ThemeSetting::Dark));
    app.on_key(Key::Down, now());
    assert_eq!(app.take_theme_choice(), Some(crate::ThemeSetting::Light));
    let lit = painted(&mut app, crate::ThemeSetting::Light);
    assert!(
        lit.backend()
            .buffer()
            .content
            .iter()
            .any(|cell| cell.bg == Color::Rgb(0xff, 0xff, 0xff)),
        "the light theme paints its own page"
    );
    insta::assert_snapshot!("theme_picker_light_preview", painted_text(&lit));
    app.on_key(Key::Down, now());
    assert!(
        matches!(app.take_theme_choice(), Some(crate::ThemeSetting::File { ref name, .. }) if name == "solar")
    );
    app.on_key(Key::Down, now());
    assert!(
        matches!(app.take_theme_choice(), Some(crate::ThemeSetting::File { ref name, .. }) if name == "solar dawn")
    );

    // Esc queues the non-default entry setting and returns to the rows,
    // writing nothing.
    assert!(seam.writes().is_empty());
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(app.config_view_open());
    assert_eq!(app.take_theme_choice(), Some(crate::ThemeSetting::Dark));
    assert!(seam.writes().is_empty());
    let restored = painted(&mut app, crate::ThemeSetting::Dark);
    assert!(
        restored
            .backend()
            .buffer()
            .content
            .iter()
            .all(|cell| cell.bg != Color::Rgb(0xff, 0xff, 0xff)),
        "esc repaints the entry theme"
    );
    insta::assert_snapshot!("theme_picker_esc_restored", painted_text(&restored));

    // Clicking the footer's Esc action cancels like the key: the
    // non-default capture is queued, then closed. Queuing `Follow` here
    // would be the default, not the capture.
    app.on_key(Key::Esc, now());
    assert_eq!(slash_theme(&mut app), Effect::None);
    app.on_key(Key::Down, now());
    assert_eq!(app.take_theme_choice(), Some(crate::ThemeSetting::Light));
    let target = footer_esc_target(&app);
    assert_eq!(app.on_click(target), Effect::None);
    assert_eq!(
        app.config_view_screen().expect("settings stays open").title,
        "Settings"
    );
    assert_eq!(app.take_theme_choice(), Some(crate::ThemeSetting::Dark));
    assert!(seam.writes().is_empty());

    // A theme file changing between preview and Esc does not leak into
    // the restore: the queued setting equals the capture (dark), not the
    // re-read (light). Use a fresh top-level theme picker after the footer
    // click returned the previous app to Settings.
    let mut other = theme_fake();
    other.rows = std::sync::Mutex::new(Ok(vec![row(
        "tui.theme",
        Shown::Value("\"light\"".to_owned()),
        "global",
        WriteScope::Any { repo: false },
    )]));
    app = attached(Arc::clone(&seam));
    assert_eq!(slash_theme(&mut app), Effect::None);
    app.on_key(Key::Down, now());
    app.set_configure(Arc::new(other) as Arc<dyn Configure>);
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert_eq!(app.take_theme_choice(), Some(crate::ThemeSetting::Dark));

    // Enter saves the focused theme globally and queues it live: from the
    // saved dark entry one step down focuses light.
    let mut app = attached(Arc::clone(&seam));
    assert_eq!(slash_theme(&mut app), Effect::None);
    app.on_key(Key::Down, now());
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert_eq!(
        seam.writes(),
        [(
            PathBuf::from("/w"),
            Layer::Global,
            "tui.theme".to_owned(),
            "\"light\"".to_owned()
        )]
    );
    assert_eq!(app.take_theme_choice(), Some(crate::ThemeSetting::Light));
    let saved = painted(&mut app, crate::ThemeSetting::Light);
    assert!(
        saved
            .backend()
            .buffer()
            .content
            .iter()
            .any(|cell| cell.bg == Color::Rgb(0xff, 0xff, 0xff)),
        "enter leaves the saved theme painted"
    );
    insta::assert_snapshot!("theme_picker_enter_saved", painted_text(&saved));
}

#[test]
fn slash_theme_without_a_theme_row_opens_the_rows() {
    // With no `tui.theme` row the picker has nothing to choose from:
    // `/theme` opens the rows, as `/settings` does, and queues nothing.
    let seam = Arc::new(Fake::new(vec![row(
        "compaction.tokens",
        Shown::Value("400000".to_owned()),
        "default",
        WriteScope::Any { repo: true },
    )]));
    let mut app = attached(Arc::clone(&seam));
    assert_eq!(slash_theme(&mut app), Effect::None);
    assert!(app.config_view_open());
    assert_eq!(
        app.config_view_screen().map(|frame| frame.title),
        Some("Settings".to_owned())
    );
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(!app.config_view_open());
    assert_eq!(app.take_theme_choice(), None);
    assert!(seam.writes().is_empty());
}

#[test]
fn slash_theme_restores_the_saved_entry_theme() {
    // The cancel restores the resolved entry setting, not a re-read:
    // with `tui.theme` saved as dark, Esc queues dark.
    let seam = Arc::new(Fake::new(vec![row(
        "tui.theme",
        Shown::Value("\"dark\"".to_owned()),
        "global",
        WriteScope::Any { repo: false },
    )]));
    let mut app = attached(Arc::clone(&seam));
    assert_eq!(slash_theme(&mut app), Effect::None);
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert_eq!(app.take_theme_choice(), Some(crate::ThemeSetting::Dark));
    assert!(seam.writes().is_empty());
}

/// Types `text` and presses Enter, returning the sent lines parsed.
fn enter_text(app: &mut App, text: &str) -> Vec<serde_json::Value> {
    for ch in text.chars() {
        app.on_key(Key::Char(ch), now());
    }
    match app.on_key(Key::Enter, now()) {
        Effect::Send(lines) => lines
            .iter()
            .map(|line| serde_json::from_str(line).unwrap_or_default())
            .collect(),
        Effect::SendTracked(sents) => sents
            .iter()
            .map(|sent| {
                let line = &sent.line;
                serde_json::from_str(line).unwrap_or_default()
            })
            .collect(),
        Effect::None
        | Effect::Quit
        | Effect::ListFiles
        | Effect::ReadImage(_)
        | Effect::Feedback { .. }
        | Effect::FindPause { .. }
        | Effect::Search { .. }
        | Effect::Editor { .. }
        | Effect::ExitTracked(_)
        | Effect::Copy(_)
        | Effect::OpenLink(_)
        | Effect::OpenFile(_) => Vec::new(),
    }
}

#[test]
fn slash_theme_name_saves_applies_and_refuses() {
    let seam = Arc::new(theme_fake());

    // `/theme light` saves globally and queues the live theme, opening
    // nothing.
    let mut app = attached(Arc::clone(&seam));
    assert!(enter_text(&mut app, "/theme light").is_empty());
    assert!(!app.config_view_open());
    assert_eq!(
        seam.writes(),
        [(
            PathBuf::from("/w"),
            Layer::Global,
            "tui.theme".to_owned(),
            "\"light\"".to_owned()
        )]
    );
    assert_eq!(app.take_theme_choice(), Some(crate::ThemeSetting::Light));
    assert_eq!(app.input().expand(), "");
    let saved = painted(&mut app, crate::ThemeSetting::Light);
    assert!(
        saved
            .backend()
            .buffer()
            .content
            .iter()
            .any(|cell| cell.bg == Color::Rgb(0xff, 0xff, 0xff)),
        "the named save paints the light page"
    );
    insta::assert_snapshot!("theme_named_light_saved", painted_text(&saved));

    // A spaced file theme saves whole.
    let mut app = attached(Arc::clone(&seam));
    assert!(enter_text(&mut app, "/theme solar dawn").is_empty());
    assert_eq!(
        seam.writes().last(),
        Some(&(
            PathBuf::from("/w"),
            Layer::Global,
            "tui.theme".to_owned(),
            "\"solar dawn\"".to_owned()
        ))
    );
    assert!(
        matches!(app.take_theme_choice(), Some(crate::ThemeSetting::File { ref name, .. }) if name == "solar dawn")
    );

    // An unknown name is refused with a notice naming it, changing nothing.
    let mut app = attached(Arc::clone(&seam));
    let writes = seam.writes().len();
    assert!(enter_text(&mut app, "/theme nope").is_empty());
    assert!(
        app.notices().iter().any(
            |notice| matches!(notice, crate::app::NoticeLine::Notice { code, text, .. } if *code == ErrorCode::InvalidArguments && text == "Unknown theme \"nope\".")
        ),
        "the refusal names the typed text"
    );
    assert_eq!(seam.writes().len(), writes);
    assert_eq!(app.take_theme_choice(), None);
    assert_eq!(app.input().expand(), "");

    // Case folds nothing: `Light` is unknown. Esc dismisses the
    // completion panel first: with it open, Enter would accept the
    // shown `light` candidate instead, as the accepted-name test proves.
    let mut app = attached(Arc::clone(&seam));
    for ch in "/theme Light".chars() {
        app.on_key(Key::Char(ch), now());
    }
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert!(
        app.notices().iter().any(
            |notice| matches!(notice, crate::app::NoticeLine::Notice { code, text, .. } if *code == ErrorCode::InvalidArguments && text == "Unknown theme \"Light\".")
        )
    );
    assert_eq!(seam.writes().len(), writes);
    assert_eq!(app.take_theme_choice(), None);
}

/// A wheel report at (`col`, `row`): down steps toward the tail, up away
/// from it, over the conversation column the config views take.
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

/// A seam over six settings rows, so the settings list fits three wheel
/// steps without clamping.
fn big_fake() -> Arc<Fake> {
    Arc::new(Fake::new(
        [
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
            row(
                "reviewer.model",
                Shown::Value("a/b".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
            row(
                "shell.approval",
                Shown::Value("auto".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
            row(
                "shell.executor",
                Shown::Value("worktree".to_owned()),
                "project",
                WriteScope::Any { repo: true },
            ),
            row(
                "context.reserve",
                Shown::Value("10%".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
            row(
                "compaction.dir",
                Shown::Value("auto".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
            row(
                "hub.badge",
                Shown::Value("auto".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
            row(
                "hub.cards",
                Shown::Value("4".to_owned()),
                "project",
                WriteScope::Any { repo: true },
            ),
            row(
                "keys.repeat",
                Shown::Value("50".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
            row(
                "models.recent",
                Shown::Value("5".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
            row(
                "panel.cards",
                Shown::Value("session".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
            row(
                "rail.shown",
                Shown::Value("auto".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
            row(
                "session.persist",
                Shown::Value("auto".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
            row(
                "shell.confinement",
                Shown::Value("auto".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
            row(
                "shell.tools",
                Shown::Value("auto".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
            row(
                "steering.attention",
                Shown::Value("auto".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
            row(
                "turns.budget",
                Shown::Value("auto".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
            row(
                "turns.cap",
                Shown::Value("auto".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
            row(
                "turns.follow",
                Shown::Value("auto".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
            row(
                "turns.hints",
                Shown::Value("auto".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
            row(
                "view.banner",
                Shown::Value("auto".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
            row(
                "view.gutter",
                Shown::Value("auto".to_owned()),
                "global",
                WriteScope::Any { repo: true },
            ),
        ]
        .into_iter()
        .map(appearance)
        .collect(),
    ))
}

/// The wheel over the settings view scrolls the view's list, never the
/// conversation under it (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_over_settings_scrolls_the_list_not_the_conversation() {
    let mut app = attached(big_fake());
    // Scroll first, while the wheel still reaches the conversation: the
    // view covers it once open. (The scroll-up must precede the open both
    // at base, where the wheel would reach the conversation, and after
    // the fix, where the view takes it.)
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    app.open_config_view(ConfigView::Settings);
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    let frame = app.config_view_screen().expect("the view is open");
    assert!(frame.rows.len() >= 5, "the list fits three steps");
    assert_eq!(frame.list.selected(), 3);
    let shown_top = frame.list.top();
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.config_view_screen().expect("the view is open");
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

/// The wheel over the theme picker moves its selection, never the
/// conversation under it (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_over_theme_moves_the_picker_not_the_conversation() {
    let mut fake = Fake::new(vec![row(
        "tui.theme",
        Shown::Unset,
        "default",
        WriteScope::Any { repo: false },
    )]);
    fake.themes = vec![
        "solar".to_owned(),
        "dawn".to_owned(),
        "dusk".to_owned(),
        "noon".to_owned(),
        "night".to_owned(),
        "ember".to_owned(),
        "frost".to_owned(),
        "grove".to_owned(),
        "harbor".to_owned(),
        "ivory".to_owned(),
        "jungle".to_owned(),
        "kelp".to_owned(),
        "lagoon".to_owned(),
        "meadow".to_owned(),
        "nebula".to_owned(),
        "onyx".to_owned(),
        "prairie".to_owned(),
        "quartz".to_owned(),
        "reef".to_owned(),
        "sable".to_owned(),
    ];
    let mut app = attached(Arc::new(fake));
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    // Direct open: typing the slash command first would disturb the
    // scrolled conversation the wheel must leave alone.
    app.open_config_view(ConfigView::Theme);
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    let frame = app.config_view_screen().expect("the view is open");
    assert!(frame.rows.len() >= 4, "the picker fits three steps");
    assert_eq!(frame.list.selected(), 3);
    let shown_top = frame.list.top();
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.config_view_screen().expect("the view is open");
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

/// A `tools` answer with one builtin and six grouped tools: the selection
/// rests on the first grouped row, and the grouped rows run consecutive
/// so three steps move it by exactly three.
fn six_tools_answer() -> serde_json::Value {
    serde_json::json!({"tools": [
        {"name": "read", "source": "builtin", "state": "full", "bytes": 10},
        {"name": "mcp__m__a", "source": "mcp", "server": "m", "tool": "a", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__b", "source": "mcp", "server": "m", "tool": "b", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__c", "source": "mcp", "server": "m", "tool": "c", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__d", "source": "mcp", "server": "m", "tool": "d", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__e", "source": "mcp", "server": "m", "tool": "e", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__f", "source": "mcp", "server": "m", "tool": "f", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__g", "source": "mcp", "server": "m", "tool": "g", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__h", "source": "mcp", "server": "m", "tool": "h", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__i", "source": "mcp", "server": "m", "tool": "i", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__j", "source": "mcp", "server": "m", "tool": "j", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__k", "source": "mcp", "server": "m", "tool": "k", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__l", "source": "mcp", "server": "m", "tool": "l", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__m", "source": "mcp", "server": "m", "tool": "m", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__n", "source": "mcp", "server": "m", "tool": "n", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__o", "source": "mcp", "server": "m", "tool": "o", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__p", "source": "mcp", "server": "m", "tool": "p", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__q", "source": "mcp", "server": "m", "tool": "q", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__r", "source": "mcp", "server": "m", "tool": "r", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__s", "source": "mcp", "server": "m", "tool": "s", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__t", "source": "mcp", "server": "m", "tool": "t", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__u", "source": "mcp", "server": "m", "tool": "u", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__v", "source": "mcp", "server": "m", "tool": "v", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__w", "source": "mcp", "server": "m", "tool": "w", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__x", "source": "mcp", "server": "m", "tool": "x", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__y", "source": "mcp", "server": "m", "tool": "y", "state": "deferred", "bytes": 1},
        {"name": "mcp__m__z", "source": "mcp", "server": "m", "tool": "z", "state": "deferred", "bytes": 1}]})
}

/// The wheel over the tools view moves its selection, never the
/// conversation under it (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_over_tools_moves_the_selection_not_the_conversation() {
    // Connected: the open sends its `tools` command through the hub.
    let mut app = connected(fake());
    app.set_size(80, 24);
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    // Direct open: typing the slash command first would disturb the
    // scrolled conversation the wheel must leave alone.
    let lines = sent(app.open_config_view(ConfigView::Tools));
    assert_eq!(lines.len(), 1);
    let id = lines[0]["id"].as_str().unwrap_or_default().to_owned();
    app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": id, "result": six_tools_answer()}),
    ));
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    let frame = app.config_view_screen().expect("the view is open");
    let before = frame.list.selected();
    assert!(frame.rows.len() >= before + 4, "the list fits three steps");
    let shown_top = frame.list.top();
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.config_view_screen().expect("the view is open");
    assert_eq!(
        frame.list.top(),
        shown_top + 3,
        "one wheel step shifts the visible rows three"
    );
    assert_eq!(
        frame.list.selected(),
        before,
        "a selection still on screen stays where it was"
    );
}

/// A `skills` answer with six repository skills, so three steps fit.
fn six_skills_answer() -> serde_json::Value {
    serde_json::json!({"skills": [
        {"name": "a", "description": "A.", "path": "/w/.fiber/skills/a/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "b", "description": "B.", "path": "/w/.fiber/skills/b/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "c", "description": "C.", "path": "/w/.fiber/skills/c/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "d", "description": "D.", "path": "/w/.fiber/skills/d/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "e", "description": "E.", "path": "/w/.fiber/skills/e/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "f", "description": "F.", "path": "/w/.fiber/skills/f/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "g", "description": "G.", "path": "/w/.fiber/skills/g/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "h", "description": "H.", "path": "/w/.fiber/skills/h/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "i", "description": "I.", "path": "/w/.fiber/skills/i/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "j", "description": "J.", "path": "/w/.fiber/skills/j/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "k", "description": "K.", "path": "/w/.fiber/skills/k/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "l", "description": "L.", "path": "/w/.fiber/skills/l/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "m", "description": "M.", "path": "/w/.fiber/skills/m/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "n", "description": "N.", "path": "/w/.fiber/skills/n/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "o", "description": "O.", "path": "/w/.fiber/skills/o/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "p", "description": "P.", "path": "/w/.fiber/skills/p/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "q", "description": "Q.", "path": "/w/.fiber/skills/q/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "r", "description": "R.", "path": "/w/.fiber/skills/r/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "s", "description": "S.", "path": "/w/.fiber/skills/s/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "t", "description": "T.", "path": "/w/.fiber/skills/t/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "u", "description": "U.", "path": "/w/.fiber/skills/u/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "v", "description": "V.", "path": "/w/.fiber/skills/v/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "w", "description": "W.", "path": "/w/.fiber/skills/w/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "x", "description": "X.", "path": "/w/.fiber/skills/x/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "y", "description": "Y.", "path": "/w/.fiber/skills/y/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []},
        {"name": "z", "description": "Z.", "path": "/w/.fiber/skills/z/SKILL.md",
         "source": "repository", "model_invocable": true, "disabled": false, "shadows": []}]})
}

/// The wheel over the skills view scrolls the view's list, never the
/// conversation under it (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_over_skills_scrolls_the_list_not_the_conversation() {
    let mut app = connected(fake());
    app.set_size(80, 24);
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    // Direct open: typing the slash command first would disturb the
    // scrolled conversation the wheel must leave alone.
    let lines = sent(app.open_config_view(ConfigView::Skills));
    assert_eq!(lines.len(), 1);
    let id = lines[0]["id"].as_str().unwrap_or_default().to_owned();
    app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": id, "result": six_skills_answer()}),
    ));
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    let frame = app.config_view_screen().expect("the view is open");
    let before = frame.list.selected();
    assert!(frame.rows.len() >= before + 4, "the list fits three steps");
    let shown_top = frame.list.top();
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.config_view_screen().expect("the view is open");
    assert_eq!(
        frame.list.top(),
        shown_top + 3,
        "one wheel step shifts the visible rows three"
    );
    assert_eq!(
        frame.list.selected(),
        before,
        "a selection still on screen stays where it was"
    );
}

/// The wheel over the rules view scrolls the view's list, never the
/// conversation under it (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_over_rules_scrolls_the_list_not_the_conversation() {
    let seam = fake();
    if let Ok(mut rules) = seam.rules.lock() {
        let section = |file: &str, texts: &[&str]| crate::configure::RulesSection {
            bad: Vec::new(),
            file: std::path::PathBuf::from(file),
            rows: Ok(texts
                .iter()
                .enumerate()
                .map(|(at, text)| crate::configure::RuleRow {
                    line: at + 1,
                    text: (*text).to_owned(),
                    rule: contract::Rule {
                        decision: contract::RuleDecision::Allow,
                        tool: "shell".to_owned(),
                        prefix: "echo".to_owned(),
                        added: None,
                        session_id: None,
                    },
                })
                .collect()),
        };
        *rules = Ok((
            section(
                "/w/.fiber/rules.md",
                &[
                    "- a", "- b", "- c", "- d", "- e", "- f", "- g", "- h", "- i", "- j", "- k",
                    "- l", "- m", "- n", "- o", "- p", "- q", "- r", "- s", "- t",
                ],
            ),
            section("/global.md", &["- m", "- n", "- o", "- p", "- q"]),
        ));
    }
    let mut app = attached(seam);
    app.set_size(80, 24);
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    app.open_config_view(ConfigView::Rules);
    assert!(app.config_view_open(), "the rules view opened");
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    let frame = app.config_view_screen().expect("the view is open");
    let before = frame.list.selected();
    assert!(frame.rows.len() >= before + 4, "the list fits three steps");
    let shown_top = frame.list.top();
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.config_view_screen().expect("the view is open");
    assert_eq!(
        frame.list.top(),
        shown_top + 3,
        "one wheel step shifts the visible rows three"
    );
    assert_eq!(
        frame.list.selected(),
        before,
        "a selection still on screen stays where it was"
    );
}

/// The wheel over the login view scrolls the view's list, never the
/// conversation under it (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_over_login_scrolls_the_list_not_the_conversation() {
    let seam = fake();
    if let Ok(mut targets) = seam.targets.lock() {
        *targets = Ok((0..30)
            .map(|at| crate::configure::LoginTarget {
                name: format!("p{at}"),
                kind: crate::configure::LoginKind::Key,
                label: None,
            })
            .collect());
    }
    let mut app = attached(Arc::clone(&seam));
    app.set_size(80, 24);
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    app.open_config_view(ConfigView::Login);
    assert!(app.config_view_open(), "the login view opened");
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    // Three Downs put the focus on p3's row and the wheel keeps it
    // there while the window moves: Enter opens p3's key field, the
    // paste fills it, and a second Enter stores p3's key, not p0's.
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    app.on_edit(Edit::Paste("s3\n".to_owned()));
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert_eq!(seam.stores(), [("p3".to_owned(), None)]);
}

/// The wheel over the logout view scrolls the view's list, never the
/// conversation under it (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_over_logout_scrolls_the_list_not_the_conversation() {
    let seam = fake();
    if let Ok(mut rows) = seam.logout.lock() {
        *rows = Ok((0..30)
            .map(|at| crate::configure::LogoutRow::Provider {
                name: "acme".to_owned(),
                label: format!("l{at:02}"),
                default: at == 0,
                deletable: true,
                origin: None,
                siblings: Vec::new(),
            })
            .collect());
    }
    let mut app = attached(seam);
    app.set_size(80, 24);
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    app.open_config_view(ConfigView::Logout);
    assert!(app.config_view_open(), "the logout view opened");
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    // Three Downs put the focus on l03's row and the wheel keeps it
    // there while the window moves: Enter asks to delete l03, not the
    // still-focused l00 the base wheel would keep.
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    let shown = screen(&app).join("\n");
    assert!(shown.contains("Delete acme/l03?"), "{shown}");
}

/// An `mcp_servers` answer with six servers, so three steps fit.
fn six_servers_answer() -> serde_json::Value {
    serde_json::json!({"servers": [
        {"name": "a", "layer": "project", "state": "failed",
         "reason": "refused a", "tools": 2, "approved": true, "auth_url": null},
        {"name": "b", "layer": "project", "state": "failed",
         "reason": "refused b", "tools": 2, "approved": true, "auth_url": null},
        {"name": "c", "layer": "project", "state": "failed",
         "reason": "refused c", "tools": 2, "approved": true, "auth_url": null},
        {"name": "d", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 d", "tools": 0, "approved": true, "auth_url": null},
        {"name": "e", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 e", "tools": 0, "approved": true, "auth_url": null},
        {"name": "f", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 f", "tools": 0, "approved": true, "auth_url": null},
        {"name": "g", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 g", "tools": 0, "approved": true, "auth_url": null},
        {"name": "h", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 h", "tools": 0, "approved": true, "auth_url": null},
        {"name": "i", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 i", "tools": 0, "approved": true, "auth_url": null},
        {"name": "j", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 j", "tools": 0, "approved": true, "auth_url": null},
        {"name": "k", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 k", "tools": 0, "approved": true, "auth_url": null},
        {"name": "l", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 l", "tools": 0, "approved": true, "auth_url": null},
        {"name": "m", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 m", "tools": 0, "approved": true, "auth_url": null},
        {"name": "n", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 n", "tools": 0, "approved": true, "auth_url": null},
        {"name": "o", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 o", "tools": 0, "approved": true, "auth_url": null},
        {"name": "p", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 p", "tools": 0, "approved": true, "auth_url": null},
        {"name": "q", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 q", "tools": 0, "approved": true, "auth_url": null},
        {"name": "r", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 r", "tools": 0, "approved": true, "auth_url": null},
        {"name": "s", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 s", "tools": 0, "approved": true, "auth_url": null},
        {"name": "t", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 t", "tools": 0, "approved": true, "auth_url": null},
        {"name": "u", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 u", "tools": 0, "approved": true, "auth_url": null},
        {"name": "v", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 v", "tools": 0, "approved": true, "auth_url": null},
        {"name": "w", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 w", "tools": 0, "approved": true, "auth_url": null},
        {"name": "x", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 x", "tools": 0, "approved": true, "auth_url": null},
        {"name": "y", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 y", "tools": 0, "approved": true, "auth_url": null},
        {"name": "z", "layer": "global", "state": "needs-login",
         "reason": "HTTP 401 z", "tools": 0, "approved": true, "auth_url": null}]})
}

/// The wheel over the MCP view scrolls the view's list, never the
/// conversation under it (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_over_mcp_scrolls_the_list_not_the_conversation() {
    let mut app = connected(fake());
    app.set_size(80, 24);
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    // Direct open: typing the slash command first would disturb the
    // scrolled conversation the wheel must leave alone.
    let lines = sent(app.open_config_view(ConfigView::Mcp));
    assert_eq!(lines.len(), 1);
    let id = lines[0]["id"].as_str().unwrap_or_default().to_owned();
    app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": id, "result": six_servers_answer()}),
    ));
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    for _ in 0..3 {
        app.on_key(Key::Down, now());
    }
    let frame = app.config_view_screen().expect("the view is open");
    let before = frame.list.selected();
    assert!(frame.rows.len() >= before + 4, "the list fits three steps");
    let shown_top = frame.list.top();
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.config_view_screen().expect("the view is open");
    assert_eq!(
        frame.list.top(),
        shown_top + 3,
        "one wheel step shifts the visible rows three"
    );
    assert_eq!(
        frame.list.selected(),
        before,
        "a selection still on screen stays where it was"
    );
}

/// The wheel over the credential picker routes through the config path
/// and leaves the conversation alone (`docs/tui.md`, "Swapped views";
/// see #3578). The picker holds no rows before its answer, so there is
/// no list move to pin.
#[test]
fn wheel_over_credential_leaves_the_conversation() {
    let mut app = connected(fake());
    app.set_size(80, 24);
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    let lines = sent(app.open_config_view(ConfigView::Credential));
    assert_eq!(lines.len(), 1);
    assert!(app.config_view_open(), "the credential picker opened");
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
}

/// The asking views route by tag: the tools answer fills the open view
/// and settles, on either link. (Part of #3696.)
#[test]
fn tools_ask_registers_its_tag_and_the_answer_settles_it() {
    use crate::app::Waiting;
    let mut app = connected(fake());
    let id = open_tools(&mut app);
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::ConfigAsk));
    app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": id, "result": tools_answer()}),
    ));
    assert_eq!(app.outbox.waiting(&id), None);
    let frame = app.config_view_screen().expect("the view is open");
    assert!(
        frame
            .rows
            .iter()
            .any(|row| row.first().is_some_and(|cell| cell.0.contains("read"))),
        "{frame:?}"
    );
}

#[test]
fn tools_rejection_on_either_link_settles_its_tag() {
    use crate::app::Waiting;
    for hub in [false, true] {
        let mut app = connected(fake());
        let id = open_tools(&mut app);
        assert_eq!(app.outbox.waiting(&id), Some(Waiting::ConfigAsk));
        let payload = serde_json::json!({"command_id": id, "code": "busy", "message": "Busy."});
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
        app.on_line(line);
        assert_eq!(app.outbox.waiting(&id), None, "hub={hub}");
        let frame = app.config_view_screen().expect("the view is open");
        assert_eq!(
            frame.below.first().map(String::as_str),
            Some("Busy."),
            "hub={hub}"
        );
        assert_eq!(
            frame.below.last().map(String::as_str),
            Some(
                "Built-in tools are always on. Tools from MCP servers and extensions get switches here."
            ),
            "hub={hub}"
        );
    }
}

#[test]
fn a_second_tools_answer_after_settle_changes_nothing() {
    use crate::app::Waiting;
    let mut app = connected(fake());
    let id = open_tools(&mut app);
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::ConfigAsk));
    app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": id, "result": tools_answer()}),
    ));
    let rows = app
        .config_view_screen()
        .expect("the view is open")
        .rows
        .len();
    app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": id, "result": six_tools_answer()}),
    ));
    let frame = app.config_view_screen().expect("the view is open");
    assert_eq!(frame.rows.len(), rows);
}

/// The credential ask routes by tag: the labels answer fills the picker
/// and sends the switch, and the switch answer settles silently.
/// (Part of #3696.)
#[test]
fn credential_ask_registers_its_tag_and_the_answer_sends_the_switch() {
    use crate::app::Waiting;
    let mut app = connected(fake());
    let lines = sent(app.open_config_view(ConfigView::Credential));
    assert_eq!(lines.len(), 1);
    let id = lines[0]["id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::Credentials));
    assert!(app.outbox.pending.contains_key(&id));
    app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": id, "result": labels_answer()}),
    ));
    assert_eq!(app.outbox.waiting(&id), None);
    let frame = app.config_view_screen().expect("the picker is open");
    assert!(
        frame
            .rows
            .iter()
            .any(|row| row.first().is_some_and(|cell| cell.0.contains("home"))),
        "{frame:?}"
    );
}

/// Sends `/credential home` as the slash table does and returns the ask id.
fn credential_ask(app: &mut App) -> String {
    let lines = sent(app.credential_command("home"));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "credentials");
    lines[0]["id"].as_str().unwrap_or_default().to_owned()
}

fn labels_answer() -> serde_json::Value {
    serde_json::json!({"provider": "fake",
        "credentials": ["default", "home", "work"], "credential": "home"})
}

#[test]
fn prompt_waits_for_credential_labels_before_starting_a_turn() {
    let mut app = connected(fake());
    let _id = credential_ask(&mut app);
    app.on_edit(Edit::Paste("after account switch".to_owned()));
    let lines = sent(app.on_key(Key::Enter, now()));
    assert!(
        lines.iter().all(|line| line["command"] != "prompt"),
        "a prompt must not start before the requested credential switch is sent: {lines:?}"
    );
}

/// The lines a `/clear` sends, after the status it needs has folded.
fn clear_lines(app: &mut App) -> Vec<serde_json::Value> {
    let mut status = crate::app::testkit::status(SESSION);
    if let Line::Session(envelope) = &mut status {
        envelope
            .payload
            .insert("model".to_owned(), serde_json::json!("fake/m"));
    }
    app.on_line(status);
    sent(app.clear())
}

fn accepted(app: &mut App, id: &str, result: serde_json::Value) -> Vec<serde_json::Value> {
    app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": id, "result": result}),
    ))
    .iter()
    .map(|line| serde_json::from_str(line).unwrap_or_default())
    .collect()
}

fn id_of(line: &serde_json::Value) -> &str {
    line["id"].as_str().unwrap_or_default()
}

fn command_of<'a>(lines: &'a [serde_json::Value], name: &str) -> &'a serde_json::Value {
    lines
        .iter()
        .find(|line| line["command"] == name)
        .unwrap_or_else(|| panic!("no {name} in {lines:?}"))
}

#[test]
fn a_held_prompt_goes_once_the_switch_is_accepted_and_returns_when_refused() {
    for refused in [false, true] {
        let mut app = connected(fake());
        let ask = credential_ask(&mut app);
        app.on_edit(Edit::Paste("after account switch".to_owned()));
        assert!(sent(app.on_key(Key::Enter, now())).is_empty());
        let lines = accepted(&mut app, &ask, labels_answer());
        let switch = id_of(command_of(&lines, "credential")).to_owned();
        assert!(lines.iter().all(|line| line["command"] != "prompt"));
        if refused {
            app.on_line(session_line(
                "command_rejected",
                serde_json::json!({"command_id": switch, "code": "busy", "message": "Busy."}),
            ));
            assert_eq!(app.draft.expand(), "after account switch");
        } else {
            let lines = accepted(&mut app, &switch, serde_json::json!({"provider": "fake"}));
            command_of(&lines, "prompt");
        }
    }
}

/// Types a message and sends Enter, expecting it held.
fn hold_prompt(app: &mut App) {
    app.on_edit(Edit::Paste("after account switch".to_owned()));
    assert!(sent(app.on_key(Key::Enter, now())).is_empty());
}

/// Answers the labels query `ask` and returns the switch's command id.
fn switch_of(app: &mut App, ask: &str) -> String {
    let lines = accepted(app, ask, labels_answer());
    assert!(lines.iter().all(|line| line["command"] != "prompt"));
    id_of(command_of(&lines, "credential")).to_owned()
}

#[test]
fn a_held_prompt_waits_for_the_latest_of_two_choices() {
    let mut app = connected(fake());
    let first = credential_ask(&mut app);
    let first = switch_of(&mut app, &first);
    let second = sent(app.credential_command("work"));
    let second = id_of(command_of(&second, "credentials")).to_owned();
    hold_prompt(&mut app);
    let lines = accepted(&mut app, &first, serde_json::json!({"provider": "fake"}));
    assert!(
        lines.iter().all(|line| line["command"] != "prompt"),
        "{lines:?}"
    );
    let second = switch_of(&mut app, &second);
    let lines = accepted(&mut app, &second, serde_json::json!({"provider": "fake"}));
    command_of(&lines, "prompt");
}

#[test]
fn a_prompt_waits_for_a_choice_made_again_after_a_lost_connection() {
    let mut app = connected(fake());
    let _ask = credential_ask(&mut app);
    app.disconnected();
    app.on_line(crate::link::Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }));
    let _ask = credential_ask(&mut app);
    hold_prompt(&mut app);
}

#[test]
fn a_prompt_held_on_a_switch_made_mid_turn_waits_for_the_turn_to_end() {
    let mut app = connected(fake());
    app.on_line(session_line(
        "turn_started",
        serde_json::json!({"input": []}),
    ));
    let ask = credential_ask(&mut app);
    hold_prompt(&mut app);
    let switch = switch_of(&mut app, &ask);
    let lines = accepted(&mut app, &switch, serde_json::json!({"provider": "fake"}));
    assert!(lines.is_empty(), "{lines:?}");
    let lines: Vec<serde_json::Value> = app
        .on_line(session_line(
            "turn_completed",
            serde_json::json!({"outcome": "completed"}),
        ))
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    command_of(&lines, "prompt");
}

#[test]
fn clear_before_the_labels_answer_sends_the_switch_and_starts_on_the_new_label() {
    let mut app = connected(fake());
    let _ask = credential_ask(&mut app);
    let lines = clear_lines(&mut app);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0]["command"], "credential");
    assert_eq!(lines[0]["args"]["label"], "home");
    assert!(
        lines[1].to_string().contains("credential=home"),
        "{lines:?}"
    );
}

#[test]
fn clear_before_model_changed_folds_starts_on_the_new_label() {
    let mut app = connected(fake());
    let ask = credential_ask(&mut app);
    let lines = accepted(&mut app, &ask, labels_answer());
    let switch = id_of(command_of(&lines, "credential")).to_owned();
    accepted(&mut app, &switch, serde_json::json!({"provider": "fake"}));
    let lines = clear_lines(&mut app);
    assert!(
        command_of(&lines, "start")
            .to_string()
            .contains("credential=home"),
        "{lines:?}"
    );
}

#[test]
fn credential_switch_answer_settles_its_tag() {
    use crate::app::Waiting;
    let mut app = connected(fake());
    let id = credential_ask(&mut app);
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::Credentials));
    let send = app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": id, "result": labels_answer()}),
    ));
    assert_eq!(app.outbox.waiting(&id), None);
    assert_eq!(send.len(), 1);
    let switch: serde_json::Value = serde_json::from_str(&send[0]).unwrap_or_default();
    assert_eq!(switch["command"], "credential");
    let switch_id = switch["id"].as_str().unwrap_or_default().to_owned();
    assert_ne!(switch_id, id);
    assert_eq!(
        app.outbox.waiting(&switch_id),
        Some(Waiting::CredentialSwitch)
    );
    assert!(app.outbox.pending.contains_key(&switch_id));
    app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": switch_id, "result": {"provider": "fake"}}),
    ));
    assert_eq!(app.outbox.waiting(&switch_id), None);
    assert!(app.outbox.pending.is_empty());
}

#[test]
fn credential_ask_refusal_settles_its_tag() {
    use crate::app::Waiting;
    let mut app = connected(fake());
    let id = credential_ask(&mut app);
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::Credentials));
    app.on_line(session_line(
        "command_rejected",
        serde_json::json!({"command_id": id, "code": "busy", "message": "Busy."}),
    ));
    assert_eq!(app.outbox.waiting(&id), None);
    assert!(app.outbox.pending.is_empty());
}

#[test]
fn a_hub_rejection_for_the_credential_ask_drops_it_so_a_late_answer_sends_no_switch() {
    use crate::app::Waiting;
    let mut app = connected(fake());
    let id = credential_ask(&mut app);
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::Credentials));
    app.on_line(Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({"command_id": id, "code": "busy", "message": "Busy."})
            .as_object()
            .unwrap()
            .clone(),
    }));
    assert_eq!(app.outbox.waiting(&id), None);
    assert!(app.outbox.pending.is_empty());
    // A late session answer finds no ask and sends no switch.
    let send = app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": id, "result": labels_answer()}),
    ));
    assert!(send.is_empty(), "{send:?}");
    assert_eq!(app.outbox.waiting(&id), None);
}

#[test]
fn a_hub_rejection_for_the_credential_switch_drops_its_save() {
    use crate::app::Waiting;
    let mut app = connected(fake());
    let id = credential_ask(&mut app);
    let send = app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": id, "result": labels_answer()}),
    ));
    assert_eq!(send.len(), 1);
    let switch: serde_json::Value = serde_json::from_str(&send[0]).unwrap_or_default();
    let switch_id = switch["id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(
        app.outbox.waiting(&switch_id),
        Some(Waiting::CredentialSwitch)
    );
    app.on_line(Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({"command_id": switch_id, "code": "busy", "message": "Busy."})
            .as_object()
            .unwrap()
            .clone(),
    }));
    assert_eq!(app.outbox.waiting(&switch_id), None);
    assert!(app.outbox.pending.is_empty());
    // A late session accept finds no save and pushes no notice: a stale
    // save would take it and report the result's missing provider.
    let before = app.notices().len();
    app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": switch_id}),
    ));
    assert_eq!(app.notices().len(), before);
    assert_eq!(app.outbox.waiting(&switch_id), None);
}

#[test]
fn a_credential_switch_answer_leaves_the_model_wait_alone() {
    use crate::app::Waiting;
    let mut app = connected(fake());
    app.model_picker.only_pending.insert(
        "m1".to_owned(),
        (
            contract::SessionId(SESSION.to_owned()),
            "acme/m1".to_owned(),
        ),
    );
    let id = credential_ask(&mut app);
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::Credentials));
    let send = app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": id, "result": labels_answer()}),
    ));
    let switch: serde_json::Value = serde_json::from_str(&send[0]).unwrap_or_default();
    let switch_id = switch["id"].as_str().unwrap_or_default().to_owned();
    app.on_line(session_line(
        "command_accepted",
        serde_json::json!({"command_id": switch_id, "result": {"provider": "fake"}}),
    ));
    // The switch folds without touching the model picker's wait: a
    // `credential` answer names no model row.
    assert!(app.model_picker.only_pending.contains_key("m1"));
    assert_eq!(app.model_picker.session_only, None);
    assert_eq!(app.outbox.waiting(&switch_id), None);
}

/// The wheel over the doctor view stays within its local report and never
/// scrolls the conversation under it (`docs/tui.md`, "Swapped views").
#[test]
fn wheel_over_doctor_stays_with_the_report_not_the_conversation() {
    let mut app = attached(fake());
    let report = contract::feedback::DoctorReport {
        verdict: contract::feedback::DoctorVerdict::Ready,
        fiber: contract::feedback::DoctorFiber {
            version: "0.0.1".to_owned(),
            permissions: Some("auto".to_owned()),
            mcp_servers: Some(0),
            user_guide_missing: false,
        },
        model: contract::feedback::DoctorModel {
            name: Some("fake/m".to_owned()),
            provider: Some("fake".to_owned()),
            reviewer_model_missing: false,
            credential: None,
        },
        providers: Vec::new(),
        extensions: Vec::new(),
        hub: contract::feedback::DoctorHub {
            state: contract::feedback::DoctorHubState::NotRunning,
            path: vec!["/usr/bin".to_owned()],
            variables: Vec::new(),
            source: Some("hub environment".to_owned()),
        },
        logs: contract::feedback::DoctorLogs {
            directory: PathBuf::from("/home/fiber/logs"),
            newest_error: None,
            newest_crash: None,
        },
    };
    app.set_doctor(Some(Arc::new(move || Ok(report.clone()))));
    app.set_size(80, 24);
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    app.open_config_view(ConfigView::Doctor);
    assert!(app.config_view_open(), "the doctor view opened");
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    app.on_key(Key::Down, now());
    let frame = app.config_view_screen().expect("the view is open");
    let selected = frame.list.selected();
    assert!(
        frame
            .rows
            .get(selected)
            .is_some_and(|row| row[0].1.is_some())
    );
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.config_view_screen().expect("the view is open");
    assert!(
        frame
            .rows
            .get(frame.list.selected())
            .is_some_and(|row| row[0].1.is_some())
    );
}

// The screen rows, the launch overrides and the `-c` guard, through the app.

/// Presses Right until the open view is on `tab`, focusing a non-numeric
/// row before each switch, then Down `down` rows and returns what Enter does.
fn enter_row(app: &mut App, tab: SettingsTab, down: usize) -> Effect {
    let at = SettingsTab::ALL.iter().position(|t| *t == tab).unwrap();
    for _ in 0..at {
        // The fixture's first Appearance row is numeric; move to its
        // following Theme row before an arrow can switch tabs.
        assert_eq!(app.on_key(Key::Down, now()), Effect::None);
        app.on_edit(Edit::Right);
    }
    for _ in 0..down {
        assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    }
    app.on_key(Key::Enter, now())
}

#[test]
fn enter_on_each_screen_row_opens_its_screen_and_writes_no_key() {
    use crate::settings_view::Screen;

    for screen_ in Screen::ALL {
        let seam = Arc::new(Fake::new(Vec::new()));
        let mut app = connected(seam.clone());
        if screen_ == Screen::ReviewerNotes {
            app.completion.extensions = vec!["reviewer-setup".to_owned()];
        }
        app.open_config_view(ConfigView::Settings);
        let tab = screen_.row().and_then(|row| row.metadata.tab).unwrap();
        // The screen rows of a tab follow its keys, in table order; the
        // seam holds no keys.
        let down = Screen::ALL
            .into_iter()
            .take_while(|other| *other != screen_)
            .filter(|other| other.row().and_then(|row| row.metadata.tab) == Some(tab))
            .count();
        let effect = enter_row(&mut app, tab, down);
        let command = screen_.row().map(|row| row.command).unwrap();
        // What each row asks of the app: a command to the session, or a
        // screen the app opens itself.
        let asked = match screen_ {
            Screen::ScopedModels => None,
            Screen::ReviewerNotes => Some("command"),
            Screen::Credentials => None,
            Screen::Tools => Some("tools"),
            Screen::Skills => Some("skills"),
            Screen::Mcp => Some("mcp_servers"),
            Screen::Keys | Screen::Rules => None,
        };
        match asked {
            Some(asked) => {
                let sent = sent(effect);
                assert_eq!(sent.len(), 1, "{command}");
                assert_eq!(sent[0]["command"], asked, "{command}");
                if screen_ == Screen::ReviewerNotes {
                    assert_eq!(sent[0]["args"]["name"], "reviewer-setup", "{command}");
                }
            }
            None if screen_ == Screen::Keys => assert!(app.keys_screen_open(), "{command}"),
            None if screen_ == Screen::ScopedModels => {
                assert!(app.model_picker_open(), "{command}")
            }
            None if screen_ == Screen::Credentials => {
                assert!(app.credential_view_open(), "{command}")
            }
            None => {
                let frame = app.config_view_screen().expect("a view is open");
                assert_ne!(frame.title, "Settings", "{command}");
            }
        }
        assert!(seam.writes().is_empty(), "{command}");
    }
}

fn home_with_model(seam: Arc<Fake>) -> App {
    let mut app = home(seam);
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
        test_value.model = Some("test/model".to_owned());
        test_value
    });
    app.on_line(crate::link::Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }));
    app
}

fn start_config_screen_command(command: &str) -> (App, String) {
    let seam = Arc::new(Fake::new(Vec::new()));
    let mut app = home_with_model(seam);
    app.open_config_view(ConfigView::Settings);
    let (tab, down) = if command == "reviewer-setup" {
        (SettingsTab::Permissions, 0)
    } else {
        (SettingsTab::Models, 1)
    };
    let effect = enter_row(&mut app, tab, down);
    let Effect::SendTracked(sent) = effect else {
        panic!("home settings row starts a session: {effect:?}");
    };
    assert_eq!(sent.len(), 1);
    let start_line: serde_json::Value = serde_json::from_str(&sent[0].line).unwrap();
    assert_eq!(start_line["args"]["workspace"], "/w");
    let start_id = sent[0].id.0.clone();
    (app, start_id)
}

fn accept_home_start(app: &mut App, start_id: &str) -> Vec<String> {
    app.on_line(crate::link::Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandAccepted,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::from_value(serde_json::json!({
            "command_id": start_id,
            "result": {"session_id": SESSION}
        }))
        .unwrap(),
    }))
}

fn commands_answer(app: &mut App, command: &str) -> Vec<String> {
    let id = app
        .completion
        .commands_id
        .clone()
        .expect("commands request");
    app.on_line(session_line(
        "command_accepted",
        serde_json::json!({
            "command_id": id,
            "result": {"commands": if command == "reviewer-setup" { vec![serde_json::json!({
                "name": command,
                "description": "Runs the command.",
                "tag": "skill",
                "extension": true
            })] } else { Vec::<serde_json::Value>::new() }}
        }),
    ))
}

#[test]
fn home_reviewer_and_credentials_start_then_run_the_command_after_the_command_table() {
    for (name, expected) in [
        ("reviewer-setup", "reviewer-setup"),
        ("credential", "credential"),
    ] {
        let (mut app, start_id) = start_config_screen_command(name);
        let started = accept_home_start(&mut app, &start_id);
        assert_eq!(
            started.len(),
            2,
            "start sends subscribe and commands, not a prompt"
        );
        assert_eq!(
            app.session().map(|session| session.0.as_str()),
            Some(SESSION)
        );
        let followup = commands_answer(&mut app, name);
        if expected == "reviewer-setup" {
            let sent = followup
                .iter()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .collect::<Vec<_>>();
            let command = sent
                .iter()
                .find(|line| line["command"] == "command")
                .unwrap();
            assert_eq!(command["args"]["name"], expected);
        } else {
            assert!(
                followup
                    .iter()
                    .all(|line| !line.contains("\"command\":\"prompt\"")),
                "home start sent a prompt instead of opening Credentials: {followup:?}"
            );
            assert!(app.credential_view_open());
        }
    }
}

#[test]
fn failed_home_start_keeps_the_existing_notice_and_drops_the_queued_screen_command() {
    let (mut app, start_id) = start_config_screen_command("reviewer-setup");
    app.on_line(crate::link::Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::from_value(serde_json::json!({
            "command_id": start_id,
            "code": "invalid_arguments",
            "message": "start failed"
        }))
        .unwrap(),
    }));
    assert!(app.session().is_none());
    assert!(matches!(app.phase, super::super::Phase::Starting));
    assert!(!app.has_after_start_command());
    assert!(
        screen(&app)
            .iter()
            .any(|line| line.contains("start failed"))
    );
}

#[test]
fn the_launch_overrides_go_with_every_read_of_settings() {
    let seam = fake();
    let mut app = home(seam.clone());
    app.set_launch_overrides(vec![
        "compaction.tokens=1".to_owned(),
        "tui.theme=solar".to_owned(),
    ]);
    app.open_config_view(ConfigView::Settings);
    app.open_config_view(ConfigView::Theme);
    let asked = seam.settings_queries.lock().unwrap().clone();
    assert!(asked.len() >= 2, "{asked:?}");
    assert!(
        asked.iter().all(|(_, overrides)| overrides
            == &[
                "compaction.tokens=1".to_owned(),
                "tui.theme=solar".to_owned()
            ]),
        "{asked:?}"
    );
}

#[test]
fn settings_search_routes_through_the_app() {
    // A tabbed row outside Appearance: the search must reach it from the
    // first tab, through the app's own key and edit routes.
    let seam = Arc::new(Fake::new(vec![
        appearance(controlled(
            "tui.hover",
            Shown::Value("true".to_owned()),
            "default",
            WriteScope::Any { repo: true },
            SettingControl::Boolean,
        )),
        placed(
            controlled(
                "reviewer.model",
                Shown::Unset,
                "default",
                WriteScope::GlobalOnly,
                SettingControl::Model,
            ),
            SettingsTab::Permissions,
            "Reviewer model",
        ),
    ]));
    let mut app = attached(seam);
    slash_settings(&mut app);
    assert_eq!(app.on_key(Key::Char('/'), now()), Effect::None);
    for ch in "rev".chars() {
        assert_eq!(app.on_key(Key::Char(ch), now()), Effect::None);
    }
    assert_eq!(app.on_edit(Edit::Paste("iewer".to_owned())), Effect::None);
    // The query never leaks to the conversation input.
    assert!(app.input().is_empty());
    let rows = screen(&app);
    assert!(
        rows.iter().any(|row| row.contains("/ reviewer")),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("Reviewer model") && row.contains("Permissions")),
        "{rows:?}"
    );
    // The first Esc clears the search onto the match, through the same
    // Stay the view returns; the second Esc closes the view.
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(app.config_view_open());
    assert!(app.input().is_empty());
    let rows = screen(&app);
    assert!(
        rows.iter()
            .any(|row| row.contains("Appearance") && row.contains("Permissions")),
        "{rows:?}"
    );
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(!app.config_view_open());
    assert!(app.input().is_empty());
}

#[test]
fn a_key_set_by_dash_c_takes_no_enter_tab_or_delete_through_the_app() {
    let seam = Arc::new(Fake::new(vec![appearance(controlled(
        "compaction.tokens",
        Shown::Value("5".to_owned()),
        "-c",
        WriteScope::Any { repo: true },
        SettingControl::Number,
    ))]));
    let mut app = home(seam.clone());
    app.open_config_view(ConfigView::Settings);
    let before = screen(&app);
    for key in [Key::Enter, Key::Tab] {
        assert_eq!(app.on_key(key, now()), Effect::None);
    }
    assert_eq!(app.on_edit(Edit::Delete), Effect::None);
    assert_eq!(screen(&app), before, "no field opened, nothing changed");
    assert!(seam.writes().is_empty());
    assert!(seam.resets.lock().unwrap().is_empty());
}

/// The blocker lines home draws above the box.
fn blockers(app: &App) -> Vec<String> {
    app.home_screen()
        .map(|screen| screen.blockers)
        .unwrap_or_default()
}

/// Whether each blocker line is a key fix away.
fn blocker_keys(app: &App) -> Vec<bool> {
    app.home_screen()
        .map(|screen| screen.blocker_keys)
        .unwrap_or_default()
}

/// A seam with one key provider, so `/login` opens its rows.
fn login_seam() -> Arc<Fake> {
    let seam = fake();
    *seam.targets.lock().unwrap() = Ok(vec![LoginTarget {
        name: "acme".to_owned(),
        kind: LoginKind::Key,
        label: None,
    }]);
    seam
}

/// A blocker reader counting its reads, answering `line` with `key`.
fn counting_blocker(
    line: &str,
    key: bool,
    calls: &Arc<AtomicUsize>,
) -> contract::feedback::ReadDoctorBlocker {
    let counting = Arc::clone(calls);
    let line = line.to_owned();
    Arc::new(move || {
        counting.fetch_add(1, Ordering::SeqCst);
        Some((line.clone(), key))
    })
}

#[test]
fn esc_on_login_preserves_home_blockers_when_remote_reader_is_absent() {
    let mut app = home(login_seam());
    app.set_home_blockers(vec!["saved blocker".to_owned()], vec![true]);
    app.open_config_view(ConfigView::Login);
    assert!(app.config_view_open());
    app.on_key(Key::Esc, now());
    assert!(!app.config_view_open());
    assert_eq!(blockers(&app), ["saved blocker"]);
    assert_eq!(blocker_keys(&app), [true]);
}

#[test]
fn esc_on_login_clears_saved_home_blockers_when_reader_returns_none() {
    let mut app = home(login_seam());
    app.set_doctor_blocker(Some(Arc::new(|| None)));
    app.set_home_blockers(vec!["saved blocker".to_owned()], vec![true]);
    app.open_config_view(ConfigView::Login);
    assert!(app.config_view_open());
    app.on_key(Key::Esc, now());
    assert!(!app.config_view_open());
    assert!(blockers(&app).is_empty());
    assert!(blocker_keys(&app).is_empty());
}

#[test]
fn esc_on_a_non_login_overlay_reads_no_blocker_and_restores_none() {
    // Kills `config_view_key`'s `&&`/`||` mutant on the arming read:
    // with `||`, Esc on any overlay would arm the restore.
    let mut app = home(login_seam());
    let calls = Arc::new(AtomicUsize::new(0));
    app.set_doctor_blocker(Some(counting_blocker("client line", true, &calls)));
    app.set_home_blockers(vec!["kept".to_owned()], vec![false]);
    app.open_config_view(ConfigView::Logout);
    assert!(app.config_view_open());
    app.on_key(Key::Esc, now());
    assert!(!app.config_view_open());
    assert_eq!(blockers(&app), ["kept"]);
    assert_eq!(blocker_keys(&app), [false]);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_non_esc_key_on_the_login_overlay_reads_no_blocker_and_restores_none() {
    // Kills `config_view_key`'s `&&`/`||` mutant on the arming read:
    // with `||`, any key on the login overlay would read the blocker.
    // The read count is the mutant's witness: the key stays open, so no
    // restore could fire either way.
    let mut app = home(login_seam());
    let calls = Arc::new(AtomicUsize::new(0));
    app.set_doctor_blocker(Some(counting_blocker("client line", true, &calls)));
    app.set_home_blockers(vec!["kept".to_owned()], vec![false]);
    app.open_config_view(ConfigView::Login);
    assert!(app.config_view_open());
    app.on_key(Key::Char('q'), now());
    assert!(app.config_view_open());
    assert_eq!(blockers(&app), ["kept"]);
    assert_eq!(blocker_keys(&app), [false]);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn esc_on_a_login_inner_step_reads_but_restores_no_blocker() {
    // Kills `config_view_key`'s `&&`/`||` mutant on the restore: with
    // `||`, Esc stepping back to the provider list would set the
    // blockers even though the view does not close. The read count pins
    // the arming: Esc armed and stepped back exactly once.
    let mut app = home(login_seam());
    let calls = Arc::new(AtomicUsize::new(0));
    app.set_doctor_blocker(Some(counting_blocker("client line", true, &calls)));
    app.set_home_blockers(vec!["kept".to_owned()], vec![false]);
    app.open_config_view(ConfigView::Login);
    assert!(app.config_view_open());
    app.on_key(Key::Enter, now());
    assert!(app.config_view_open());
    app.on_key(Key::Esc, now());
    assert!(app.config_view_open());
    assert_eq!(blockers(&app), ["kept"]);
    assert_eq!(blocker_keys(&app), [false]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn panel_cards_opens_checklist() {
    // `tui.panel.cards` opens the panel-cards checklist, not the generic
    // string-list entries page (`docs/tui.md`, "Swapped views",
    // `/settings`). The saved list ticks `delegates` and `session`, in
    // that order; the other built-in cards are unticked.
    let seam = Arc::new(Fake::new(vec![appearance(controlled(
        "tui.panel.cards",
        Shown::Value(r#"["delegates", "session"]"#.to_owned()),
        "global",
        WriteScope::Any { repo: false },
        SettingControl::StringList,
    ))]));
    let mut app = connected(seam);
    app.open_config_view_on(ConfigView::Settings, Some("tui.panel.cards"));
    app.on_key(Key::Enter, now());
    let frame = app.config_view_screen().expect("panel cards checklist");
    // The page kind first: today's generic string-list page stands in
    // here, with its own footer.
    assert_eq!(
        frame.footer, "↑↓/PgUp/PgDn move · Enter/Space tick · ⌥↑⌥↓ reorder · Esc back",
        "generic entries page stands in for the checklist",
    );
    // Every built-in card is listed, the ticked entries first in the
    // saved list's order, then the unticked ones in the launch default's
    // order (`docs/tui.md`, "The panel").
    let rows = frame_text(&app);
    assert_eq!(
        rows,
        vec![
            "[x] delegates",
            "[x] session",
            "[ ] changed_files",
            "[ ] jobs",
            "[ ] quota",
        ],
    );
}

/// A seam with one `tui.panel.cards` row holding `saved` on the global
/// layer.
fn panel_cards_fake(saved: &str) -> Arc<Fake> {
    Arc::new(Fake::new(vec![appearance(controlled(
        "tui.panel.cards",
        Shown::Value(saved.to_owned()),
        "global",
        WriteScope::Any { repo: false },
        SettingControl::StringList,
    ))]))
}

/// Opens `/settings` on the `tui.panel.cards` row and presses Enter.
fn open_panel_cards(app: &mut App) {
    app.open_config_view_on(ConfigView::Settings, Some("tui.panel.cards"));
    app.on_key(Key::Enter, now());
}

/// The checklist's row texts, without the lines below them.
fn checklist_rows(app: &App) -> Vec<String> {
    let frame = app
        .config_view_screen()
        .expect("panel cards checklist open");
    frame
        .rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|(text, _, _)| text.as_str())
                .collect::<String>()
        })
        .collect()
}

/// The last write the seam recorded, as (layer, key, text).
fn last_write(seam: &Fake) -> (Layer, String, String) {
    seam.writes()
        .last()
        .map(|(_, layer, key, text)| (*layer, key.clone(), text.clone()))
        .expect("a save")
}

#[test]
fn panel_cards_checklist_ticks_an_unticked_card_at_the_end() {
    // A newly ticked entry joins the end of the ticked rows (`docs/tui.md`, "Swapped views").
    let seam = panel_cards_fake(r#"["session"]"#);
    let mut app = connected(Arc::clone(&seam));
    open_panel_cards(&mut app);
    // Focus the first unticked card and tick it with Space.
    app.on_key(Key::Down, now());
    app.on_key(Key::Char(' '), now());
    assert_eq!(
        last_write(&seam),
        (
            Layer::Global,
            "tui.panel.cards".to_owned(),
            r#"["session","changed_files"]"#.to_owned()
        )
    );
    // The newly ticked entry joins the end of the ticked rows.
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] session",
            "[x] changed_files",
            "[ ] delegates",
            "[ ] jobs",
            "[ ] quota",
        ]
    );
    let frame = app.config_view_screen().expect("checklist open");
    assert!(
        frame
            .below
            .iter()
            .any(|line| line == "Saved to global config."),
        "{frame:?}"
    );
}

#[test]
fn panel_cards_checklist_enter_ticks_like_space() {
    // Enter and Space both tick or untick the focused row (`docs/tui.md`, "Swapped views").
    let seam = panel_cards_fake(r#"["session"]"#);
    let mut app = connected(Arc::clone(&seam));
    open_panel_cards(&mut app);
    app.on_key(Key::Down, now());
    app.on_key(Key::Down, now());
    app.on_key(Key::Enter, now());
    assert_eq!(last_write(&seam).2, r#"["session","delegates"]"#.to_owned());
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] session",
            "[x] delegates",
            "[ ] changed_files",
            "[ ] jobs",
            "[ ] quota",
        ]
    );
}

#[test]
fn panel_cards_checklist_unticks_back_to_its_default_place() {
    // An unticked card goes back to its place among the unticked rows, in the launch default's order (`docs/tui.md`, "The panel").
    let seam = panel_cards_fake(r#"["delegates","session"]"#);
    let mut app = connected(Arc::clone(&seam));
    open_panel_cards(&mut app);
    // `delegates` is focused; unticking drops it from the list.
    app.on_key(Key::Char(' '), now());
    assert_eq!(last_write(&seam).2, r#"["session"]"#.to_owned());
    // It goes back to its place among the unticked rows, in the launch
    // default's order.
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] session",
            "[ ] changed_files",
            "[ ] delegates",
            "[ ] jobs",
            "[ ] quota",
        ]
    );
}

#[test]
fn panel_cards_checklist_moves_ticked_rows_both_ways() {
    // ⌅↑ and ⌅↓ move a ticked row one place within the ticked rows (`docs/tui.md`, "Swapped views").
    let seam = panel_cards_fake(r#"["session","delegates","changed_files"]"#);
    let mut app = connected(Arc::clone(&seam));
    open_panel_cards(&mut app);
    // The first ticked row moves down one place.
    app.on_key(Key::AltDown, now());
    assert_eq!(
        last_write(&seam).2,
        r#"["delegates","session","changed_files"]"#.to_owned()
    );
    // The last ticked row moves up one place.
    app.on_key(Key::Down, now());
    app.on_key(Key::Down, now());
    app.on_key(Key::AltUp, now());
    assert_eq!(
        last_write(&seam).2,
        r#"["delegates","changed_files","session"]"#.to_owned()
    );
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] delegates",
            "[x] changed_files",
            "[x] session",
            "[ ] jobs",
            "[ ] quota",
        ]
    );
}

#[test]
fn panel_cards_checklist_alt_move_stops_at_the_ticked_run() {
    // ⌅↑ and ⌅↓ do nothing on an unticked row or past either end of the ticked run (`docs/tui.md`, "Swapped views").
    let seam = panel_cards_fake(r#"["session","delegates"]"#);
    let mut app = connected(Arc::clone(&seam));
    open_panel_cards(&mut app);
    // ⌥↑ on the first ticked row does nothing: no save.
    app.on_key(Key::AltUp, now());
    // ⌥↑ and ⌥↓ on an unticked row do nothing: an unticked entry is not
    // in the saved list, so a move would be undone the next open.
    app.on_key(Key::Down, now());
    app.on_key(Key::Down, now());
    app.on_key(Key::AltUp, now());
    app.on_key(Key::AltDown, now());
    // ⌥↓ on the last ticked row, next to the unticked run, does
    // nothing either.
    app.on_key(Key::Up, now());
    app.on_key(Key::AltDown, now());
    assert!(seam.writes().is_empty());
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] session",
            "[x] delegates",
            "[ ] changed_files",
            "[ ] jobs",
            "[ ] quota",
        ]
    );
}

#[test]
fn panel_cards_checklist_keeps_unknown_entries_ticked_dim() {
    // Ticked entries come first in the saved list's order (`docs/tui.md`, "The panel").
    let seam = panel_cards_fake(r#"["session","mystery"]"#);
    let mut app = connected(Arc::clone(&seam));
    open_panel_cards(&mut app);
    // A name that is neither a built-in card nor an installed widget is
    // kept, ticked in its place, dim with "(not installed)" after it.
    let rows = checklist_rows(&app);
    assert_eq!(rows[0], "[x] session");
    assert_eq!(rows[1], "[x] mystery (not installed)");
    let frame = app.config_view_screen().expect("checklist open");
    assert!(
        matches!(frame.rows[1][0].2, crate::swapped::Ink::Muted),
        "unknown rows draw dim: {frame:?}"
    );
    // An unticked built-in row the focus is not on draws dim too.
    assert!(
        matches!(frame.rows[2][0].2, crate::swapped::Ink::Muted),
        "unticked rows draw dim: {frame:?}"
    );
    // Unticking removes it.
    app.on_key(Key::Down, now());
    app.on_key(Key::Char(' '), now());
    assert_eq!(last_write(&seam).2, r#"["session"]"#.to_owned());
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] session",
            "[ ] changed_files",
            "[ ] delegates",
            "[ ] jobs",
            "[ ] quota",
        ]
    );
}

#[test]
fn panel_cards_checklist_shows_a_duplicate_once_and_saves_it_once() {
    // A name listed twice shows once, at its first place, and the next save writes it once (`docs/tui.md`, "Swapped views").
    let seam = panel_cards_fake(r#"["session","delegates","session"]"#);
    let mut app = connected(Arc::clone(&seam));
    open_panel_cards(&mut app);
    // A name listed twice shows once, at its first place.
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] session",
            "[x] delegates",
            "[ ] changed_files",
            "[ ] jobs",
            "[ ] quota",
        ]
    );
    // The next save writes it once.
    app.on_key(Key::Down, now());
    app.on_key(Key::Down, now());
    app.on_key(Key::Char(' '), now());
    assert_eq!(
        last_write(&seam).2,
        r#"["session","delegates","changed_files"]"#.to_owned()
    );
}

#[test]
fn panel_cards_checklist_allows_the_empty_list() {
    // An empty list saves `[]`, and the panel then shows no built-in cards (`docs/tui.md`, "Swapped views"; `docs/tui.md`, "The panel").
    let seam = panel_cards_fake(r#"["session"]"#);
    let mut app = connected(Arc::clone(&seam));
    open_panel_cards(&mut app);
    app.on_key(Key::Char(' '), now());
    assert_eq!(last_write(&seam).2, "[]".to_owned());
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[ ] session",
            "[ ] changed_files",
            "[ ] delegates",
            "[ ] jobs",
            "[ ] quota",
        ]
    );
}

#[test]
fn panel_cards_row_set_by_dash_c_opens_no_checklist() {
    let seam = Arc::new(Fake::new(vec![appearance(controlled(
        "tui.panel.cards",
        Shown::Value(r#"["session"]"#.to_owned()),
        "-c",
        WriteScope::Any { repo: false },
        SettingControl::StringList,
    ))]));
    let mut app = connected(Arc::clone(&seam));
    app.open_config_view_on(ConfigView::Settings, Some("tui.panel.cards"));
    app.on_key(Key::Enter, now());
    // A key set by `-c` for this run is read-only: Enter does nothing
    // (`docs/tui.md`, "Swapped views").
    let frame = app.config_view_screen().expect("settings open");
    assert_eq!(frame.title, "Settings");
    assert!(seam.writes().is_empty());
}

#[test]
fn panel_cards_checklist_esc_returns_with_the_key_row_focused() {
    let seam = panel_cards_fake(r#"["session"]"#);
    let mut app = connected(Arc::clone(&seam));
    open_panel_cards(&mut app);
    app.on_key(Key::Esc, now());
    let frame = app.config_view_screen().expect("settings open");
    assert_eq!(frame.title, "Settings");
    // Esc goes back with the key's row focused: Enter opens the
    // checklist again.
    app.on_key(Key::Enter, now());
    let frame = app.config_view_screen().expect("checklist open");
    assert_eq!(
        frame.footer,
        "↑↓/PgUp/PgDn move · Enter/Space tick · ⌥↑⌥↓ reorder · Esc back"
    );
}

#[test]
fn panel_cards_footer_esc_click_goes_back_to_settings() {
    let mut app = connected(panel_cards_fake(r#"["session"]"#));
    open_panel_cards(&mut app);
    let target = footer_esc_target(&app);
    assert_eq!(target, TargetId::View(Spot::Esc));
    assert_eq!(app.on_click(target), Effect::None);
    assert_eq!(
        app.config_view_screen().expect("settings stays open").title,
        "Settings"
    );
    // The settings key row remains focused after the back-step.
    app.on_key(Key::Enter, now());
    assert_eq!(
        app.config_view_screen().expect("checklist reopens").footer,
        "↑↓/PgUp/PgDn move · Enter/Space tick · ⌥↑⌥↓ reorder · Esc back"
    );
}

#[test]
fn settings_footer_esc_click_closes_the_top_level_view() {
    let mut app = connected(panel_cards_fake(r#"["session"]"#));
    app.open_config_view(ConfigView::Settings);
    let target = footer_esc_target(&app);
    assert_eq!(target, TargetId::View(Spot::Esc));
    assert_eq!(app.on_click(target), Effect::None);
    assert!(app.config_view_screen().is_none());
}

#[test]
fn settings_footer_esc_click_uses_the_same_route_as_the_key() {
    let mut clicked = connected(panel_cards_fake(r#"["session"]"#));
    let mut keyed = connected(panel_cards_fake(r#"["session"]"#));
    open_panel_cards(&mut clicked);
    open_panel_cards(&mut keyed);
    let target = footer_esc_target(&clicked);
    let click_effect = clicked.on_click(target);
    let key_effect = keyed.on_key(Key::Esc, now());
    assert_eq!(click_effect, key_effect);
    assert_eq!(screen(&clicked), screen(&keyed));
}

#[test]
fn panel_cards_checklist_footer_names_every_key_bold() {
    let seam = panel_cards_fake(r#"["session"]"#);
    let mut app = connected(Arc::clone(&seam));
    open_panel_cards(&mut app);
    let frame = app.config_view_screen().expect("checklist open");
    assert_eq!(
        frame.footer,
        "↑↓/PgUp/PgDn move · Enter/Space tick · ⌥↑⌥↓ reorder · Esc back"
    );
    let bold = ratatui::style::Style::new().add_modifier(ratatui::style::Modifier::BOLD);
    let chrome = frame.chrome.as_ref().expect("checklist chrome");
    assert!(
        chrome
            .footer
            .iter()
            .any(|(text, style)| text == "Enter/Space" && *style == bold),
        "{chrome:?}"
    );
    assert!(
        chrome
            .footer
            .iter()
            .any(|(text, style)| text == "⌥↑⌥↓" && *style == bold),
        "{chrome:?}"
    );
}

#[test]
fn panel_cards_checklist_marks_the_focused_row_with_a_gutter() {
    let seam = panel_cards_fake(r#"["session"]"#);
    let mut app = connected(Arc::clone(&seam));
    open_panel_cards(&mut app);
    let frame = app.config_view_screen().expect("checklist open");
    assert!(frame.list.is_gutter(), "{frame:?}");
}

#[test]
fn panel_cards_checklist_click_ticks_like_enter() {
    // Ticked entries come first in the saved list's order, then the unticked built-ins in the default order (`docs/tui.md`, "The panel").
    let seam = panel_cards_fake(r#"["session"]"#);
    let mut app = connected(Arc::clone(&seam));
    open_panel_cards(&mut app);
    // A click on a row does what Enter does on it.
    app.on_click(TargetId::View(Spot::Row(1)));
    assert_eq!(
        last_write(&seam).2,
        r#"["session","changed_files"]"#.to_owned()
    );
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] session",
            "[x] changed_files",
            "[ ] delegates",
            "[ ] jobs",
            "[ ] quota",
        ]
    );
}

#[test]
fn panel_cards_checklist_tab_and_delete_do_nothing() {
    let seam = panel_cards_fake(r#"["session"]"#);
    let mut app = connected(Arc::clone(&seam));
    open_panel_cards(&mut app);
    // Tab moves layers on the key's row, never inside the checklist:
    // unticking is how an entry is removed. Tab and Delete do nothing
    // here (`docs/tui.md`, "Swapped views").
    app.on_key(Key::Tab, now());
    app.on_edit(Edit::Delete);
    assert!(seam.writes().is_empty());
    assert!(
        seam.resets
            .lock()
            .map(|resets| resets.is_empty())
            .unwrap_or_default()
    );
    let frame = app.config_view_screen().expect("checklist open");
    assert_eq!(
        frame.footer,
        "↑↓/PgUp/PgDn move · Enter/Space tick · ⌥↑⌥↓ reorder · Esc back"
    );
}

#[test]
fn panel_cards_checklist_saves_to_the_client_global_layer_on_remote() {
    use serde_json::json;
    // Client-owned keys live in the client's own global file: the hub
    // never sees the write, whatever the schema scope says (`docs/tui.md`,
    // "Swapped views").
    let seam = panel_cards_fake(r#"["session"]"#);
    let empty = || {
        (
            json!({"command":"configure","args":{"operation":"settings","workspace":"/w"}}),
            json!({"rows":[]}),
        )
    };
    let build_seam = Arc::clone(&seam);
    remote_case(
        vec![empty(), empty()],
        move |router| {
            let local: Arc<dyn Configure> = build_seam as Arc<dyn Configure>;
            let remote = Arc::new(crate::remote::Remote::new(local, "/client".into(), router));
            let mut app = attached(fake());
            app.set_remote(Arc::clone(&remote));
            app
        },
        move |mut app| {
            app.open_config_view_on(ConfigView::Settings, Some("tui.panel.cards"));
            app.on_key(Key::Enter, now());
            app.on_key(Key::Down, now());
            app.on_key(Key::Char(' '), now());
            assert_eq!(
                seam.writes(),
                [(
                    std::path::PathBuf::from("/client"),
                    Layer::Global,
                    "tui.panel.cards".to_owned(),
                    r#"["session","changed_files"]"#.to_owned()
                )]
            );
        },
    );
}

/// An `extension_ui` widget's latest lines, on the attached session.
fn widget_line(extension: &str, widget: &str) -> Line {
    session_line(
        "extension_ui",
        serde_json::json!({"extension": extension, "widget": widget, "lines": ["line"]}),
    )
}

#[test]
fn panel_cards_widget_lists_unnamed_widgets_ticked_in_arrival_order() {
    let seam = panel_cards_fake(r#"["session"]"#);
    let mut app = connected(Arc::clone(&seam));
    app.on_line(widget_line("one", "tasks"));
    app.on_line(widget_line("two", "list"));
    open_panel_cards(&mut app);
    // Every installed extension's widget is listed after the cards, in
    // arrival order; a widget the list does not name shows ticked, not
    // hidden (`docs/tui.md`, "The panel").
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] session",
            "[ ] changed_files",
            "[ ] delegates",
            "[ ] jobs",
            "[ ] quota",
            "[x] one/tasks",
            "[x] two/list",
        ]
    );
}

#[test]
fn panel_cards_widget_untick_writes_a_hide_entry() {
    // Unticking a widget hides it by writing a `-<extension>/<widget>` entry (`docs/tui.md`, "Swapped views").
    let seam = panel_cards_fake(r#"["session"]"#);
    let mut app = connected(Arc::clone(&seam));
    app.on_line(widget_line("one", "tasks"));
    open_panel_cards(&mut app);
    // Unticking a widget hides it by writing a `-ext/widget` entry.
    for _ in 0..5 {
        app.on_key(Key::Down, now());
    }
    app.on_key(Key::Char(' '), now());
    assert_eq!(
        last_write(&seam).2,
        r#"["session","-one/tasks"]"#.to_owned()
    );
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] session",
            "[ ] changed_files",
            "[ ] delegates",
            "[ ] jobs",
            "[ ] quota",
            "[ ] -one/tasks",
        ]
    );
}

#[test]
fn panel_cards_widget_tick_removes_the_hide_entry() {
    // Ticking a hidden widget removes its `-` entry, back among the unnamed widgets in arrival order (`docs/tui.md`, "Swapped views").
    let seam = panel_cards_fake(r#"["session","-one/tasks"]"#);
    let mut app = connected(Arc::clone(&seam));
    app.on_line(widget_line("one", "tasks"));
    open_panel_cards(&mut app);
    // Ticking a hidden widget removes its `-` entry; the widget then
    // sits with the other widgets the list does not name, in arrival
    // order.
    for _ in 0..5 {
        app.on_key(Key::Down, now());
    }
    app.on_key(Key::Char(' '), now());
    assert_eq!(last_write(&seam).2, r#"["session"]"#.to_owned());
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] session",
            "[ ] changed_files",
            "[ ] delegates",
            "[ ] jobs",
            "[ ] quota",
            "[x] one/tasks",
        ]
    );
}

#[test]
fn panel_cards_widget_hidden_absent_from_panel() {
    // The panel draws every widget unless a `-` entry names it (`docs/tui.md`, "The panel").
    let seam = panel_cards_fake(r#"["session"]"#);
    let mut app = connected(Arc::clone(&seam));
    app.on_line(widget_line("one", "tasks"));
    open_panel_cards(&mut app);
    for _ in 0..5 {
        app.on_key(Key::Down, now());
    }
    app.on_key(Key::Char(' '), now());
    // The saved list hides the widget: the panel draws every widget
    // unless a `-` entry names it.
    let saved: Vec<String> = serde_json::from_str(&last_write(&seam).2).expect("saved list");
    let names: Vec<(&str, &str)> = app
        .panel_state()
        .widgets()
        .iter()
        .map(|widget| (widget.extension.as_str(), widget.widget.as_str()))
        .collect();
    let drawn = crate::view::panel::cards(&saved, &names);
    assert!(
        !drawn.contains(&crate::view::panel::Card::Widget(0)),
        "hidden widget draws: {drawn:?}"
    );
}

#[test]
fn panel_cards_widget_new_widget_listed_on_the_next_open() {
    // A widget that arrives while the checklist is open appears on the next open (`docs/tui.md`, "Swapped views").
    let seam = panel_cards_fake(r#"["session"]"#);
    let mut app = connected(Arc::clone(&seam));
    open_panel_cards(&mut app);
    // Arrivals while open appear on the next open, not this one.
    app.on_line(widget_line("one", "tasks"));
    assert!(
        checklist_rows(&app)
            .iter()
            .all(|row| !row.contains("one/tasks")),
        "arrival listed while open"
    );
    app.on_key(Key::Esc, now());
    open_panel_cards(&mut app);
    assert!(
        checklist_rows(&app).contains(&"[x] one/tasks".to_owned()),
        "new widget listed"
    );
}

#[test]
fn panel_cards_widget_hidden_then_uninstalled_kept_unticked_dim() {
    // A `-` entry for a missing widget is kept unticked and dim (`docs/tui.md`, "Swapped views").
    let seam = panel_cards_fake(r#"["-one/tasks"]"#);
    let mut app = connected(Arc::clone(&seam));
    open_panel_cards(&mut app);
    // The widget is gone, but its `-` entry is kept so a reinstall
    // restores the hidden state: unticked and dim.
    let rows = checklist_rows(&app);
    assert!(
        rows.contains(&"[ ] -one/tasks (not installed)".to_owned()),
        "{rows:?}"
    );
    let frame = app.config_view_screen().expect("checklist open");
    let at = rows
        .iter()
        .position(|row| row.contains("-one/tasks"))
        .expect("hide row");
    assert!(
        matches!(frame.rows[at][0].2, crate::swapped::Ink::Muted),
        "hide row draws dim: {frame:?}"
    );
    // Ticking it removes the entry.
    for _ in 0..at {
        app.on_key(Key::Down, now());
    }
    app.on_key(Key::Char(' '), now());
    assert_eq!(last_write(&seam).2, "[]".to_owned());
}

#[test]
fn panel_cards_widget_pair_collision_names_both_pairs() {
    // One entry names every pair its form equals (`docs/tui.md`, "Swapped views").
    let seam = panel_cards_fake(r#"["session"]"#);
    let mut app = connected(Arc::clone(&seam));
    // `a/b` + `c` and `a` + `b/c` share one `"<extension>/<widget>"`
    // form: rows are keyed by the pair, so both list.
    app.on_line(widget_line("a/b", "c"));
    app.on_line(widget_line("a", "b/c"));
    open_panel_cards(&mut app);
    let rows = checklist_rows(&app);
    assert_eq!(
        rows.iter().filter(|row| *row == "[x] a/b/c").count(),
        2,
        "{rows:?}"
    );
    // One entry naming both pairs lists once, at its first place.
    let seam = panel_cards_fake(r#"["a/b/c"]"#);
    let mut app = connected(Arc::clone(&seam));
    app.on_line(widget_line("a/b", "c"));
    app.on_line(widget_line("a", "b/c"));
    open_panel_cards(&mut app);
    let rows = checklist_rows(&app);
    assert_eq!(
        rows.iter().filter(|row| *row == "[x] a/b/c").count(),
        1,
        "{rows:?}"
    );
}

#[test]
fn panel_cards_widget_alt_move_writes_the_name_into_the_list() {
    let seam = panel_cards_fake(r#"["session"]"#);
    let mut app = connected(Arc::clone(&seam));
    app.on_line(widget_line("one", "tasks"));
    app.on_line(widget_line("two", "list"));
    open_panel_cards(&mut app);
    // ⌥↑ on an unnamed widget writes its name into the list one ticked
    // place up, before the nearest ticked row above the target, and
    // saves (`docs/tui.md`, "Swapped views").
    for _ in 0..5 {
        app.on_key(Key::Down, now());
    }
    app.on_key(Key::AltUp, now());
    assert_eq!(last_write(&seam).2, r#"["one/tasks","session"]"#.to_owned());
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] one/tasks",
            "[x] session",
            "[ ] changed_files",
            "[ ] delegates",
            "[ ] jobs",
            "[ ] quota",
            "[x] two/list",
        ]
    );
    // ⌥↓ on the last row has no new place: nothing saves.
    let writes = seam.writes().len();
    for _ in 0..5 {
        app.on_key(Key::Down, now());
    }
    app.on_key(Key::AltDown, now());
    assert_eq!(seam.writes().len(), writes);
    // ⌥↓ on an unnamed widget above another unnamed widget swaps the
    // two in the ticked order — one place down — so both names enter
    // the list and the moved widget then moves like any listed entry
    // (`docs/tui.md`, "Swapped views").
    let seam = panel_cards_fake(r#"["session"]"#);
    let mut app = connected(Arc::clone(&seam));
    app.on_line(widget_line("one", "tasks"));
    app.on_line(widget_line("two", "list"));
    open_panel_cards(&mut app);
    for _ in 0..5 {
        app.on_key(Key::Down, now());
    }
    app.on_key(Key::AltDown, now());
    assert_eq!(
        last_write(&seam).2,
        r#"["session","two/list","one/tasks"]"#.to_owned()
    );
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] session",
            "[x] two/list",
            "[x] one/tasks",
            "[ ] changed_files",
            "[ ] delegates",
            "[ ] jobs",
            "[ ] quota",
        ]
    );
    // The move keeps the focus on the moved widget: Down then Space
    // ticks the row below it.
    app.on_key(Key::Down, now());
    app.on_key(Key::Char(' '), now());
    assert_eq!(
        last_write(&seam).2,
        r#"["session","two/list","one/tasks","changed_files"]"#.to_owned()
    );
    // ⌥↑ mirrors it: the widget below the target enters the list last.
    let seam = panel_cards_fake(r#"["session"]"#);
    let mut app = connected(Arc::clone(&seam));
    app.on_line(widget_line("one", "tasks"));
    app.on_line(widget_line("two", "list"));
    open_panel_cards(&mut app);
    for _ in 0..6 {
        app.on_key(Key::Down, now());
    }
    app.on_key(Key::AltUp, now());
    assert_eq!(
        last_write(&seam).2,
        r#"["session","two/list","one/tasks"]"#.to_owned()
    );
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] session",
            "[x] two/list",
            "[x] one/tasks",
            "[ ] changed_files",
            "[ ] delegates",
            "[ ] jobs",
            "[ ] quota",
        ]
    );
    // ⌥↓ on the last ticked unnamed widget, with a hide entry below
    // it, does nothing: past the end of the ticked run, nothing moves
    // and nothing saves (`docs/tui.md`, "Swapped views").
    let seam = panel_cards_fake(r#"["session","-x/y"]"#);
    let mut app = connected(Arc::clone(&seam));
    app.on_line(widget_line("one", "tasks"));
    app.on_line(widget_line("two", "list"));
    app.on_line(widget_line("x", "y"));
    open_panel_cards(&mut app);
    for _ in 0..6 {
        app.on_key(Key::Down, now());
    }
    app.on_key(Key::AltDown, now());
    assert!(seam.writes().is_empty());
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] session",
            "[ ] changed_files",
            "[ ] delegates",
            "[ ] jobs",
            "[ ] quota",
            "[x] one/tasks",
            "[x] two/list",
            "[ ] -x/y",
        ]
    );
}

#[test]
fn panel_cards_widget_alt_move_up_onto_a_listed_card_writes_it_before_that_card() {
    // ⌥↑ on an unnamed widget below a listed ticked card writes the
    // widget into the list at that card's own slot, one ticked place up
    // (`docs/tui.md`, "Swapped views").
    let seam = panel_cards_fake(r#"["session","changed_files","delegates","jobs","quota"]"#);
    let mut app = connected(Arc::clone(&seam));
    app.on_line(widget_line("one", "tasks"));
    app.on_line(widget_line("two", "list"));
    open_panel_cards(&mut app);
    for _ in 0..5 {
        app.on_key(Key::Down, now());
    }
    app.on_key(Key::AltUp, now());
    assert_eq!(
        last_write(&seam).2,
        r#"["session","changed_files","delegates","jobs","one/tasks","quota"]"#.to_owned()
    );
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] session",
            "[x] changed_files",
            "[x] delegates",
            "[x] jobs",
            "[x] one/tasks",
            "[x] quota",
            "[x] two/list",
        ]
    );
    // ⌥↓ swaps it back below that card, like any listed entry.
    app.on_key(Key::AltDown, now());
    assert_eq!(
        last_write(&seam).2,
        r#"["session","changed_files","delegates","jobs","quota","one/tasks"]"#.to_owned()
    );
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] session",
            "[x] changed_files",
            "[x] delegates",
            "[x] jobs",
            "[x] quota",
            "[x] one/tasks",
            "[x] two/list",
        ]
    );
}

#[test]
fn panel_cards_widget_alt_move_up_with_no_ticked_row_above_saves_nothing() {
    // ⌥↑ on an unnamed widget with no ticked row above the target does
    // nothing: past the start of the ticked run, nothing moves and
    // nothing saves (`docs/tui.md`, "Swapped views").
    let seam = panel_cards_fake(r#"[]"#);
    let mut app = connected(Arc::clone(&seam));
    app.on_line(widget_line("one", "tasks"));
    open_panel_cards(&mut app);
    for _ in 0..5 {
        app.on_key(Key::Down, now());
    }
    app.on_key(Key::AltUp, now());
    assert!(seam.writes().is_empty());
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[ ] session",
            "[ ] changed_files",
            "[ ] delegates",
            "[ ] jobs",
            "[ ] quota",
            "[x] one/tasks",
        ]
    );
}

#[test]
fn panel_cards_widget_untick_listed_hides_it_in_place() {
    let seam = panel_cards_fake(r#"["session","one/tasks"]"#);
    let mut app = connected(Arc::clone(&seam));
    app.on_line(widget_line("one", "tasks"));
    open_panel_cards(&mut app);
    // Unticking a listed widget hides it in place with a `-` entry, so
    // a reinstall restores the hidden state (`docs/tui.md`, "Swapped
    // views").
    app.on_key(Key::Down, now());
    app.on_key(Key::Char(' '), now());
    assert_eq!(
        last_write(&seam).2,
        r#"["session","-one/tasks"]"#.to_owned()
    );
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] session",
            "[ ] changed_files",
            "[ ] delegates",
            "[ ] jobs",
            "[ ] quota",
            "[ ] -one/tasks",
        ]
    );
}

#[test]
fn panel_cards_checklist_alt_move_stops_at_a_hide_entry() {
    let seam = panel_cards_fake(r#"["session","changed_files","delegates","jobs","quota","-x/y"]"#);
    let mut app = connected(Arc::clone(&seam));
    open_panel_cards(&mut app);
    // ⌥↓ onto a hide entry does nothing: it is listed but not ticked,
    // so there is no ticked row to swap with (`docs/tui.md`, "Swapped
    // views").
    for _ in 0..4 {
        app.on_key(Key::Down, now());
    }
    app.on_key(Key::AltDown, now());
    assert!(seam.writes().is_empty());
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] session",
            "[x] changed_files",
            "[x] delegates",
            "[x] jobs",
            "[x] quota",
            "[ ] -x/y (not installed)",
        ]
    );
    // ⌥↑ back up still moves within the ticked rows.
    app.on_key(Key::AltUp, now());
    assert_eq!(
        last_write(&seam).2,
        r#"["session","changed_files","delegates","quota","jobs","-x/y"]"#.to_owned()
    );
}

#[test]
fn panel_cards_checklist_click_past_the_last_row_does_nothing() {
    let seam = panel_cards_fake(r#"["session"]"#);
    let mut app = connected(Arc::clone(&seam));
    open_panel_cards(&mut app);
    // A click past the last row ticks nothing: no save, and the rows
    // are unchanged (`docs/tui.md`, "Swapped views").
    let past = checklist_rows(&app).len();
    app.on_click(TargetId::View(Spot::Row(past)));
    assert!(seam.writes().is_empty());
    assert_eq!(
        checklist_rows(&app),
        vec![
            "[x] session",
            "[ ] changed_files",
            "[ ] delegates",
            "[ ] jobs",
            "[ ] quota",
        ]
    );
}

#[test]
fn reading_the_editor_before_the_link_is_up_says_nothing() {
    let router = crate::remote::Router::new();
    let remote = Arc::new(crate::remote::Remote::new(
        Arc::new(Fake::new(vec![])),
        "/client".into(),
        router,
    ));
    let mut app = App::new(None);
    app.set_configure(Arc::clone(&remote) as Arc<dyn Configure>);
    app.set_remote(remote);
    assert_eq!(app.editor_setting(), None);
    assert!(app.notices().is_empty(), "{:?}", app.notices());
}
