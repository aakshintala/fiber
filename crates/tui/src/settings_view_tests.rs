//! Tests for `/settings`: the tabs, the control each key's type gives it,
//! where a change saves, the list sub-page, the cross-tab search, and
//! when a write applies
//! (`docs/tui.md`, "Swapped views", `/settings`; `docs/configuration.md`,
//! "When Fiber reads configuration"). Screens are drawn through the real
//! frame renderer and compared whole.

use std::path::{Path, PathBuf};

use proptest::prelude::*;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::{
    Act, Applies, Ctx, Item, Request, SCREEN_ROWS, Screen, Settings, applies, applies_text,
    editors_on_path, number_list, number_slider, slider_bar, text_list,
};
use crate::ThemeSetting;
use crate::configure::{Layer, SettingControl, SettingRow, Shown, WriteScope};
use crate::configure_fake::{Fake, controlled, file, placed, row};
use crate::keys::{Edit, Key};
use crate::swapped::{Spot, render};
use contract::settings::SettingsTab;

fn shown_value(row: &SettingRow) -> (String, Option<String>) {
    super::shown_value(row, |_| None)
}

/// A value shown as compact JSON.
fn value(json: &str) -> Shown {
    Shown::Value(json.to_owned())
}

const ANY: WriteScope = WriteScope::Any { repo: true };
const PERSON: WriteScope = WriteScope::PersonFiles;

/// A row on `tab`, labelled `label`, edited by `control`.
fn on(
    tab: SettingsTab,
    label: &str,
    key: &str,
    shown: Shown,
    layer: &str,
    scope: WriteScope,
    control: SettingControl,
) -> SettingRow {
    placed(controlled(key, shown, layer, scope, control), tab, label)
}

fn row_on(
    key: &str,
    label: &str,
    tab: SettingsTab,
    shown: Shown,
    layer: &str,
    scope: WriteScope,
    control: SettingControl,
) -> Vec<SettingRow> {
    let mut rows = rows();
    rows.push(on(tab, label, key, shown, layer, scope, control));
    rows.sort_by(|a, b| a.key.cmp(&b.key));
    rows
}

fn fixed(names: &[&str]) -> SettingControl {
    SettingControl::Fixed(names.iter().map(|name| (*name).to_owned()).collect())
}

/// The rows the tests read, one or more per tab, by control type and by
/// write scope, sorted by key as `Config::settings` lists them. The
/// controls are stated here: nothing derives one from a key.
fn rows() -> Vec<SettingRow> {
    let mut rows = unsorted();
    rows.sort_by(|a, b| a.key.cmp(&b.key));
    rows
}

fn unsorted() -> Vec<SettingRow> {
    use SettingControl::{Boolean, Model, Number, RepositoryExtensions, StringList, Text, Theme};
    use SettingsTab::{Advanced, Appearance, Models, Notifications, Permissions, Sessions};
    vec![
        on(
            Advanced,
            "Diagnostics level",
            "diagnostics.level",
            value("\"info\""),
            "default",
            WriteScope::GlobalOnly,
            fixed(&["info", "debug"]),
        ),
        on(
            Advanced,
            "Hub port",
            "hub.port",
            Shown::Unset,
            "default",
            ANY,
            Number,
        ),
        on(
            Sessions,
            "Compaction tokens",
            "compaction.tokens",
            value("400000"),
            "default",
            ANY,
            Number,
        ),
        on(
            Models,
            "Live model details",
            "model_lists.models_dev",
            value("true"),
            "default",
            ANY,
            Boolean,
        ),
        on(
            Models,
            "Model list refresh",
            "model_lists.refresh_after",
            value("\"24h\""),
            "default",
            ANY,
            Text,
        ),
        on(
            Models,
            "Default model",
            "model",
            value("\"a/b\""),
            "global",
            ANY,
            Model,
        ),
        on(
            Permissions,
            "Reviewer model",
            "reviewer.model",
            Shown::Unset,
            "default",
            WriteScope::GlobalOnly,
            Model,
        ),
        on(
            Permissions,
            "Sandbox",
            "sandbox.enabled",
            value("true"),
            "repository",
            ANY,
            Boolean,
        ),
        on(
            Permissions,
            "Sandbox writable paths",
            "sandbox.allow_write",
            value(r#"["a/b","c/d"]"#),
            "global",
            ANY,
            StringList,
        ),
        on(
            Sessions,
            "Repository extensions",
            "repository_extensions",
            Shown::Unset,
            "default",
            WriteScope::RepoOnly,
            RepositoryExtensions,
        ),
        on(
            Models,
            "Thinking level",
            "thinking",
            Shown::Unset,
            "default",
            ANY,
            fixed(&["off", "minimal", "low", "medium", "high"]),
        ),
        on(
            Notifications,
            "Terminal bell",
            "tui.attention.bell",
            value("false"),
            "default",
            PERSON,
            Boolean,
        ),
        on(
            Appearance,
            "Hover",
            "tui.hover",
            value("true"),
            "default",
            PERSON,
            Boolean,
        ),
        on(
            Appearance,
            "Rail width",
            "tui.rail.width",
            value("30"),
            "project",
            PERSON,
            Number,
        ),
        on(
            Appearance,
            "Theme",
            "tui.theme",
            Shown::Unset,
            "default",
            PERSON,
            Theme,
        ),
        // A key a screen row covers and a `*` instance have no tab.
        row("reviewer.context", value("\"notes\""), "global", ANY),
        row(
            "skills.disabled",
            Shown::Union {
                names: vec![("a".to_owned(), "global".to_owned())],
                own: vec![(Layer::Global, "[\"a\"]".to_owned())],
            },
            "global",
            ANY,
        ),
        row("roles.fast", value("\"a/b\""), "global", ANY),
    ]
}

/// A call's context over `fake`, 24 rows tall, in `/w`.
fn ctx(fake: &Fake) -> Ctx<'_> {
    sized(fake, 80, 24)
}

fn sized(fake: &Fake, width: usize, height: usize) -> Ctx<'_> {
    Ctx {
        seam: fake,
        workspace: Path::new("/w"),
        canonical_workspace: None,
        home: None,
        widgets: Vec::new(),
        height,
        width,
        usage: None,
    }
}

fn rooted(fake: &Fake, home: Option<PathBuf>, canonical_workspace: Option<PathBuf>) -> Ctx<'_> {
    Ctx {
        seam: fake,
        workspace: Path::new("/w"),
        canonical_workspace,
        home,
        widgets: Vec::new(),
        height: 24,
        width: 80,
        usage: None,
    }
}

/// The view over `fake`, opened with no `-c` overrides.
fn open(fake: &Fake) -> Settings {
    Settings::open(&ctx(fake), Vec::new())
}

/// Focuses a row whose arrows switch tabs rather than edit its value.
fn focus_non_numeric(settings: &mut Settings, fake: &Fake) -> bool {
    let item = settings.items().into_iter().find(|item| match item {
        super::Item::Key(at) => {
            let row = &settings.rows[*at];
            number_slider(&row.key).is_none()
                && number_list(&row.key).is_none()
                && text_list(&row.key).is_none()
        }
        super::Item::Screen(_) => true,
    });
    let Some(item) = item else { return false };
    settings.focus = settings.focus_of(item);
    settings.place(&ctx(fake));
    true
}

/// Opens `tab`, focusing a non-numeric row before each arrow switches tabs.
fn tab(fake: &Fake, tab: SettingsTab) -> Settings {
    let mut settings = open(fake);
    while settings.tab != tab {
        assert!(
            focus_non_numeric(&mut settings, fake),
            "{} has only numeric rows",
            super::tab_name(settings.tab)
        );
        settings.edit_key(Edit::Right, &ctx(fake));
    }
    settings
}

#[test]
fn settings_folder_browser_starts_at_existing_entry_or_repository_root() {
    let tree = fakes::TempDir::new("settings-existing-folder");
    let repository = tree.path().join("repo");
    let existing = repository.join("extensions");
    let outside = tree.path().join("outside");
    std::fs::create_dir_all(existing.join("nested"))
        .unwrap_or_else(|error| panic!("create repo entry: {error}"));
    let repository = std::fs::canonicalize(repository)
        .unwrap_or_else(|error| panic!("canonicalize repo: {error}"));
    let existing = repository.join("extensions");
    std::fs::create_dir_all(&outside)
        .unwrap_or_else(|error| panic!("create outside folder: {error}"));
    let fake = Fake::new(vec![on(
        SettingsTab::Sessions,
        "Repository extensions",
        "repository_extensions",
        value(&format!(
            r#"[{{"path":{:?},"required":false}}]"#,
            existing.to_string_lossy()
        )),
        "repository",
        ANY,
        SettingControl::RepositoryExtensions,
    )]);
    let repository = std::fs::canonicalize(repository)
        .unwrap_or_else(|error| panic!("canonicalize repo: {error}"));
    let ctx = rooted(&fake, None, Some(repository.clone()));
    let mut settings = Settings::open_on(&ctx, Vec::new(), "repository_extensions");
    settings.key(&Key::Enter, &ctx);
    settings.key(&Key::Enter, &ctx);
    assert_eq!(
        settings
            .browser
            .as_ref()
            .map(|browser| browser.path.as_path()),
        Some(existing.as_path())
    );
    insta::assert_snapshot!("settings_folder_browser_existing_entry", screen(&settings));

    let escaped = repository.join("../outside");
    let outside_fake = Fake::new(vec![on(
        SettingsTab::Sessions,
        "Repository extensions",
        "repository_extensions",
        value(&format!(
            r#"[{{"path":{:?},"required":false}}]"#,
            escaped.to_string_lossy()
        )),
        "repository",
        ANY,
        SettingControl::RepositoryExtensions,
    )]);
    let outside_ctx = rooted(&outside_fake, None, Some(repository.clone()));
    let mut settings = Settings::open_on(&outside_ctx, Vec::new(), "repository_extensions");
    settings.key(&Key::Enter, &outside_ctx);
    settings.key(&Key::Enter, &outside_ctx);
    assert_eq!(
        settings
            .browser
            .as_ref()
            .map(|browser| browser.path.as_path()),
        Some(repository.as_path())
    );
}

#[test]
fn repository_browser_pick_saves_a_workspace_relative_path() {
    let tree = fakes::TempDir::new("settings-relative-pick");
    let repository = tree.path().join("repo");
    std::fs::create_dir_all(repository.join("extensions"))
        .unwrap_or_else(|error| panic!("create extension: {error}"));
    let fake = Fake::new(vec![on(
        SettingsTab::Sessions,
        "Repository extensions",
        "repository_extensions",
        value("[]"),
        "repository",
        ANY,
        SettingControl::RepositoryExtensions,
    )]);
    let repository = std::fs::canonicalize(repository)
        .unwrap_or_else(|error| panic!("canonicalize repo: {error}"));
    let ctx = rooted(&fake, None, Some(repository));
    let mut settings = Settings::open_on(&ctx, Vec::new(), "repository_extensions");
    settings.key(&Key::Enter, &ctx);
    settings.key(&Key::Enter, &ctx);
    settings.key(&Key::Enter, &ctx);
    assert!(writes(&fake).last().unwrap().2.contains("extensions"));
    assert!(!writes(&fake).last().unwrap().2.contains('/'));
}

#[test]
fn path_browser_pick_refuses_a_symlinked_duplicate() {
    let tree = fakes::TempDir::new("settings-symlink-duplicate-pick");
    let home = tree.path().join("home");
    let actual = home.join("actual");
    let alias = home.join("alias");
    std::fs::create_dir_all(&actual).unwrap_or_else(|error| panic!("create folder: {error}"));
    std::os::unix::fs::symlink(&actual, &alias)
        .unwrap_or_else(|error| panic!("create folder alias: {error}"));
    let fake = Fake::new(vec![on(
        SettingsTab::Permissions,
        "Sandbox writable paths",
        "sandbox.allow_write",
        value(&serde_json::json!([alias.to_string_lossy()]).to_string()),
        "global",
        ANY,
        SettingControl::StringList,
    )]);
    let ctx = rooted(&fake, Some(home), None);
    let mut settings = Settings::open_on(&ctx, Vec::new(), "sandbox.allow_write");
    settings.key(&Key::Enter, &ctx);
    settings.key(&Key::Down, &ctx);
    settings.key(&Key::Enter, &ctx);
    settings.key(&Key::Enter, &ctx);
    assert!(writes(&fake).is_empty());
    assert!(settings.browser.is_some());
}

#[test]
fn tilde_entry_opens_under_the_supplied_home() {
    let tree = fakes::TempDir::new("settings-tilde-entry");
    let home = tree.path().join("home");
    let docs = home.join("docs");
    std::fs::create_dir_all(&docs).unwrap_or_else(|error| panic!("create docs: {error}"));
    let home =
        std::fs::canonicalize(home).unwrap_or_else(|error| panic!("canonicalize home: {error}"));
    let docs = home.join("docs");
    let fake = Fake::new(vec![on(
        SettingsTab::Permissions,
        "Sandbox writable paths",
        "sandbox.allow_write",
        value(r#"["~/docs"]"#),
        "global",
        ANY,
        SettingControl::StringList,
    )]);
    let ctx = rooted(&fake, Some(home), None);
    let mut settings = Settings::open_on(&ctx, Vec::new(), "sandbox.allow_write");
    settings.key(&Key::Enter, &ctx);
    settings.key(&Key::Enter, &ctx);
    assert_eq!(settings.browser.as_ref().unwrap().path, docs);
}

#[test]
fn settings_folder_browser_missing_roots_keep_list_operations_available() {
    let fake = Fake::new(vec![on(
        SettingsTab::Permissions,
        "Sandbox writable paths",
        "sandbox.allow_write",
        value(r#"["/missing","/also-missing"]"#),
        "global",
        ANY,
        SettingControl::StringList,
    )]);
    let ctx = rooted(&fake, None, None);
    let mut settings = Settings::open_on(&ctx, Vec::new(), "sandbox.allow_write");
    settings.key(&Key::Enter, &ctx);
    settings.key(&Key::Enter, &ctx);
    assert!(settings.browser.is_none());
    assert_eq!(settings.said, ["No home folder to pick folders from."]);
    insta::assert_snapshot!("settings_folder_browser_no_home", screen(&settings));
    settings.key(&Key::AltDown, &ctx);
    assert_eq!(writes(&fake).len(), 1, "reordering remains available");
    settings.edit_key(Edit::Delete, &ctx);
    assert_eq!(writes(&fake).len(), 2, "deletion remains available");

    let repository_fake = Fake::new(vec![on(
        SettingsTab::Sessions,
        "Repository extensions",
        "repository_extensions",
        value("[]"),
        "repository",
        ANY,
        SettingControl::RepositoryExtensions,
    )]);
    let repository_ctx = rooted(&repository_fake, None, None);
    let mut settings = Settings::open_on(&repository_ctx, Vec::new(), "repository_extensions");
    settings.key(&Key::Enter, &repository_ctx);
    settings.key(&Key::Enter, &repository_ctx);
    assert!(settings.browser.is_none());
    assert_eq!(settings.said, ["No repository to pick folders from."]);
    insta::assert_snapshot!("settings_folder_browser_no_repository", screen(&settings));
}

#[test]
fn path_lists_never_open_a_free_text_field_on_space() {
    let sandbox = Fake::new(vec![on(
        SettingsTab::Permissions,
        "Sandbox writable paths",
        "sandbox.allow_write",
        value(r#"["/saved"]"#),
        "global",
        ANY,
        SettingControl::StringList,
    )]);
    let ctx = rooted(&sandbox, None, None);
    let mut settings = Settings::open_on(&ctx, Vec::new(), "sandbox.allow_write");
    settings.key(&Key::Enter, &ctx);
    settings.key(&Key::Char(' '), &ctx);
    assert!(
        settings
            .page
            .as_ref()
            .is_some_and(|page| page.field.is_none())
    );
    assert!(settings.browser.is_none());
    assert!(writes(&sandbox).is_empty());

    let repository = Fake::new(vec![on(
        SettingsTab::Sessions,
        "Repository extensions",
        "repository_extensions",
        value(r#"[{"path":"/saved","required":false}]"#),
        "repository",
        ANY,
        SettingControl::RepositoryExtensions,
    )]);
    let ctx = rooted(&repository, None, None);
    let mut settings = Settings::open_on(&ctx, Vec::new(), "repository_extensions");
    settings.key(&Key::Enter, &ctx);
    settings.key(&Key::Char(' '), &ctx);
    assert!(
        settings
            .page
            .as_ref()
            .is_some_and(|page| page.field.is_none())
    );
    assert!(settings.browser.is_none());
    assert_eq!(writes(&repository).len(), 1, "Space flips required");
}

#[test]
fn origin_validation_accepts_only_browser_serialized_origins() {
    for origin in [
        "http://fiber.example.ts.net",
        "https://fiber.example.ts.net:8443",
        "https://[::1]",
        "https://[::ffff:102:304]",
        "https://1.2.3.4",
    ] {
        assert!(
            super::paths_and_origins::valid_origin(origin),
            "should accept {origin:?}"
        );
    }
}

#[test]
fn origin_validation_refuses_non_serialized_origins() {
    for origin in [
        "https://user@fiber.example.ts.net",
        "https://fiber.example.ts.net/",
        "https://fiber.example.ts.net:70000",
        "https://fiber.example.ts.net:",
        "https://fiber.example .ts.net",
        "https://fíber.example.ts.net",
        "HTTPS://fiber.example.ts.net",
        "https://fiber.example.ts.net:+8443",
        "https://fiber.example.ts.net:08443",
        "https://fiber.example.ts.net:443",
        "http://fiber.example.ts.net:80",
        "https://[0:0:0:0:0:0:0:1]",
        "https://[::ffff:1.2.3.4]",
        "https://1.2.3",
        "https://010.0.0.1",
        "https://999.1.1.1",
        "https://1.2.3.0x4",
        "https://fiber.example.ts.net?query",
        "https://fiber.example.ts.net#fragment",
        "https://fiber.example.ts.net.",
    ] {
        assert!(
            !super::paths_and_origins::valid_origin(origin),
            "should refuse {origin:?}"
        );
    }
}

#[test]
fn origin_validation_accepts_port_and_ipv4_boundaries() {
    for origin in [
        "http://x:1",
        "http://x:65535",
        "https://x:65535",
        "https://0.0.0.0",
        "https://255.255.255.255",
        "https://[1::2:0:0:3:4]",
    ] {
        assert!(
            super::paths_and_origins::valid_origin(origin),
            "should accept {origin:?}"
        );
    }
}

#[test]
fn origin_validation_rejects_values_just_outside_port_and_ipv4_boundaries() {
    for origin in [
        "http://x:0",
        "http://x:65536",
        "https://x:65536",
        "https://256.0.0.0",
        "https://1:2:0:0:3:4",
        "https://x:８０８０",
    ] {
        assert!(
            !super::paths_and_origins::valid_origin(origin),
            "should refuse {origin:?}"
        );
    }
}

#[test]
fn origin_validation_never_panics_on_arbitrary_utf8() {
    proptest!(|(origin in any::<String>())| {
        let _ = super::paths_and_origins::valid_origin(&origin);
    });
}

#[test]
fn origin_validation_blocks_invalid_layer_moves_before_any_write() {
    let invalid = "https://bad.example/";
    let fake = Fake::new(origin_rows(
        value(&format!(r#"[{invalid:?},"https://good.example"]"#)),
        "global",
    ));
    let mut settings = at(&fake, "hub.allowed_origins");
    one(&mut settings, &fake, Key::Tab);
    assert!(fake.writes().is_empty());
    assert!(resets(&fake).is_empty());
    assert!(settings.said.iter().any(|line| line.contains(invalid)));
}

#[test]
fn origin_validation_rejects_invalid_field_text_before_saving() {
    let fake = Fake::new(origin_rows(value("[]"), "global"));
    let mut settings = page(&fake, "hub.allowed_origins");
    one(&mut settings, &fake, Key::Enter);
    typed(&mut settings, &fake, "https://fiber.example.ts.net/");
    one(&mut settings, &fake, Key::Enter);
    assert!(fake.writes().is_empty());
    assert!(settings.page.as_ref().unwrap().field.is_some());
    assert_eq!(
        settings.said.join(" "),
        "Write the origin as a browser sends it, such as https://fiber.example.ts.net:8443: lowercase, and no path or default port."
    );
}

/// The view over `fake` with the row for `key` focused, on its tab.
fn at(fake: &Fake, key: &str) -> Settings {
    let tab_of = fake
        .rows
        .lock()
        .ok()
        .and_then(|rows| {
            rows.as_ref().ok().and_then(|rows| {
                rows.iter()
                    .find(|row| row.key == key)
                    .and_then(|row| row.presentation.tab)
            })
        })
        .unwrap_or_else(|| panic!("no tabbed row {key}"));
    let mut settings = open(fake);
    settings.tab = tab_of;
    settings.focus = Some(super::Focus::Key(key.to_owned()));
    settings.place(&ctx(fake));
    settings
}

/// Presses each key in turn.
fn press(settings: &mut Settings, fake: &Fake, keys: &[Key]) -> Vec<Act> {
    keys.iter()
        .map(|key| settings.key(key, &ctx(fake)))
        .collect()
}

/// Presses one key and returns what it asked.
fn one(settings: &mut Settings, fake: &Fake, key: Key) -> Act {
    settings.key(&key, &ctx(fake))
}

/// An editing key.
fn edit(settings: &mut Settings, fake: &Fake, edit: Edit) -> Act {
    settings.edit_key(edit, &ctx(fake))
}

/// Sends → then ← on the focused row: each moves a tab, the pair comes
/// back to where it began, and nothing is written or reset.
fn assert_arrows_only_move_tabs(settings: &mut Settings, fake: &Fake) {
    let start = settings.tab;
    edit(settings, fake, Edit::Right);
    assert_ne!(settings.tab, start);
    edit(settings, fake, Edit::Left);
    assert_eq!(settings.tab, start);
    assert!(fake.writes().is_empty(), "wrote {:?}", fake.writes());
    assert!(resets(fake).is_empty());
}

/// Types `text` into the open field.
fn typed(settings: &mut Settings, fake: &Fake, text: &str) {
    let keys: Vec<Key> = text.chars().map(Key::Char).collect();
    press(settings, fake, &keys);
}

/// What the writes asked, as (layer, key, text).
fn writes(fake: &Fake) -> Vec<(Layer, String, String)> {
    fake.writes()
        .into_iter()
        .map(|(_, layer, key, text)| (layer, key, text))
        .collect()
}

/// What the resets asked, as (layer, key, expected).
fn resets(fake: &Fake) -> Vec<(Layer, String, String)> {
    support::lock(&fake.resets)
        .iter()
        .map(|(_, layer, key, text)| (*layer, key.clone(), text.clone()))
        .collect()
}

/// `settings` drawn at `width` x `height`, one string per row.
fn drawn(settings: &Settings, usage: Option<u64>, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    let frame = settings.frame(
        usize::from(width),
        usize::from(height),
        usage,
        usize::from(width),
    );
    render(&frame, area, &mut buf, &mut Vec::new());
    text_of(&buf, width, height)
}

fn text_of(buf: &Buffer, width: u16, height: u16) -> String {
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The screen at 80x24, no usage.
fn screen(settings: &Settings) -> String {
    drawn(settings, None, 80, 24)
}

/// The rendered footer line at `width` columns.
fn footer_line(settings: &Settings, width: u16) -> String {
    drawn(settings, None, width, 24)
        .lines()
        .last()
        .unwrap_or_default()
        .to_owned()
}

/// Compares a drawn screen with its expectation, written inline with a
/// `|` before each row so leading spaces survive. A mismatch shows both.
#[track_caller]
fn expect(screen: &str, want: &str) {
    let want: Vec<&str> = want
        .lines()
        .skip(1)
        .map(|line| line.trim_start().strip_prefix('|').unwrap_or(line))
        .collect();
    let want = want.join("\n");
    assert_eq!(
        screen.trim_end(),
        want.trim_end(),
        "\n--- drawn ---\n{screen}\n--- wanted ---\n{want}\n"
    );
}

/// The line of `screen` for the row labelled `label`, its gutter kept and
/// every run of spaces made one.
fn row_of(screen: &str, label: &str) -> String {
    let line = screen
        .lines()
        .find(|line| {
            line.trim_start_matches(['›', ' '])
                .starts_with(&format!("{label}  "))
        })
        .unwrap_or_else(|| panic!("no row {label} in {screen}"));
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

// The frame: tabs, rows and chrome.

#[test]
fn the_view_opens_on_appearance_with_the_autosave_line_and_tab_bar() {
    let fake = Fake::new(rows());
    let settings = open(&fake);
    assert_eq!(settings.tab, SettingsTab::Appearance);
    expect(
        &screen(&settings),
        r#"
| Settings  /settings
|
|Changes save automatically
|
| Appearance   Notifications   Models   Permissions   Sessions   Advanced
|
|  › Hover         [x] On
|
|    Rail width    ▕█████░░░▏ 30% of screen width · 24 columns  project
|
|    Theme         Default
|
|    Key bindings  Open /keys ›
|
|
|
|
|
|
|
|  About tui.hover.
|  tui.hover · using the default · Applies when the terminal starts again.
|↑↓/PgUp/PgDn move · ←→ tab · / search · Enter/Space change · Tab layer
|Delete reset · Ctrl+G open file · Esc close"#,
    );
}

#[test]
fn every_tab_draws_its_rows_through_the_frame_renderer() {
    let fake = Fake::new(rows());
    expect(
        &screen(&tab(&fake, SettingsTab::Appearance)),
        r#"
| Settings  /settings
|
|Changes save automatically
|
| Appearance   Notifications   Models   Permissions   Sessions   Advanced
|
|  › Hover         [x] On
|
|    Rail width    ▕█████░░░▏ 30% of screen width · 24 columns  project
|
|    Theme         Default
|
|    Key bindings  Open /keys ›
|
|
|
|
|
|
|
|  About tui.hover.
|  tui.hover · using the default · Applies when the terminal starts again.
|↑↓/PgUp/PgDn move · ←→ tab · / search · Enter/Space change · Tab layer
|Delete reset · Ctrl+G open file · Esc close"#,
    );
    expect(
        &screen(&tab(&fake, SettingsTab::Notifications)),
        r#"
| Settings  /settings
|
|Changes save automatically
|
| Appearance   Notifications   Models   Permissions   Sessions   Advanced
|
|  › Terminal bell  [ ] Off
|
|
|
|
|
|
|
|
|
|
|
|
|
|  About tui.attention.bell.
|  tui.attention.bell · using the default · Applies when the terminal starts ag
|↑↓/PgUp/PgDn move · ←→ tab · / search · Enter/Space change · Tab layer
|Delete reset · Ctrl+G open file · Esc close"#,
    );
    expect(
        &screen(&tab(&fake, SettingsTab::Models)),
        r#"
| Settings  /settings
|
|Changes save automatically
|
| Appearance   Notifications   Models   Permissions   Sessions   Advanced
|
|  › Default model       a/b ›
|
|    Live model details  [x] On
|
|    Model list refresh  24 h
|
|    Thinking level      Default
|
|    Scoped models       Open /scoped-models ›
|
|    Credentials         Open /credential ›
|
|
|
|  About model.
|  model · set in global · Applies to new sessions.
|↑↓/PgUp/PgDn move · ←→ tab · / search · Enter/Space change · Tab layer
|Delete reset · Ctrl+G open file · Esc close"#,
    );
    expect(
        &screen(&tab(&fake, SettingsTab::Permissions)),
        r#"
| Settings  /settings
|
|Changes save automatically
|
| Appearance   Notifications   Models   Permissions   Sessions   Advanced
|
|  › Reviewer model          Default ›
|
|    Sandbox writable paths  a/b, c/d ›
|
|    Sandbox                 [x] On  repository
|
|    Reviewer notes          Edit with /reviewer-setup ›
|
|    Rules                   Open /rules ›
|
|    Tools                   Open /tools ›
|
|
|
|  About reviewer.model.
|  reviewer.model · not set · changing reviewer.model needs a reload
|↑↓/PgUp/PgDn move · ←→ tab · / search · Enter/Space change · Tab layer
|Delete reset · Ctrl+G open file · Esc close"#,
    );
    expect(
        &screen(&tab(&fake, SettingsTab::Sessions)),
        r#"
| Settings  /settings
|
|Changes save automatically
|
| Appearance   Notifications   Models   Permissions   Sessions   Advanced
|
|  › Compaction tokens      400k tokens
|
|    Repository extensions  Default ›
|
|    Skills                 Open /skills ›
|
|    MCP servers            Open /mcp ›
|
|
|
|
|
|
|
|  About compaction.tokens.
|  compaction.tokens · using the default · changing compaction.tokens needs a r
|↑↓/PgUp/PgDn move · ←→ value · / search · Enter/Space change · Tab layer
|Delete reset · Ctrl+G open file · Esc close
"#,
    );
    expect(
        &screen(&tab(&fake, SettingsTab::Advanced)),
        r#"
| Settings  /settings
|
|Changes save automatically
|
| Appearance   Notifications   Models   Permissions   Sessions   Advanced
|
|  › Diagnostics level  info
|
|
|
|
|
|
|
|
|
|
|
|
|
|  About diagnostics.level.
|  diagnostics.level · using the default · Applies when each Fiber process star
|↑↓/PgUp/PgDn move · ←→ tab · / search · Enter/Space change · Tab layer
|Delete reset · Ctrl+G open file · Esc close"#,
    );
}

#[test]
fn a_key_with_no_tab_has_no_row_and_every_tabbed_key_has_exactly_one() {
    let fake = Fake::new(rows());
    let mut drawn_keys = Vec::new();
    for tab_ in SettingsTab::ALL {
        let settings = tab(&fake, tab_);
        for item in settings.items() {
            if let super::Item::Key(at) = item {
                drawn_keys.push(settings.rows[at].key.clone());
            }
        }
    }
    let mut want: Vec<String> = rows()
        .into_iter()
        .filter(|row| row.presentation.tab.is_some())
        .filter(|row| {
            !SCREEN_ROWS
                .iter()
                .any(|screen| screen.covers.contains(&row.key.as_str()))
        })
        .map(|row| row.key)
        .collect();
    drawn_keys.sort();
    want.sort();
    assert!(drawn_keys.iter().all(|key| key != "hub.port"));
    want.retain(|key| key != "hub.port");
    assert_eq!(drawn_keys, want);
    assert!(
        !drawn_keys.iter().any(|key| key == "skills.disabled"
            || key == "reviewer.context"
            || key == "roles.fast")
    );
}

#[test]
fn a_failed_read_says_why_and_shows_no_rows() {
    let fake = Fake::new(rows());
    *support::lock(&fake.rows) = Err(crate::configure::ConfigureError {
        code: contract::ErrorCode::IoFailed,
        message: "no config".to_owned(),
    });
    let settings = open(&fake);
    expect(
        &screen(&settings),
        r#"
| Settings  /settings
|
|Changes save automatically
|
| Appearance   Notifications   Models   Permissions   Sessions   Advanced
|
|  › Key bindings  Open /keys ›
|
|
|
|
|
|
|
|
|
|
|
|
|  Rebind the terminal's keys, one action at a time.
|  /keys · opens its own screen
|  no config
|↑↓/PgUp/PgDn move · ←→ tab · / search · Enter/Space change · Tab layer
|Delete reset · Ctrl+G open file · Esc close
"#,
    );
}

#[test]
fn a_short_frame_drops_the_description_before_the_controls() {
    let fake = Fake::new(rows());
    let settings = tab(&fake, SettingsTab::Models);
    // Compact top rows (no blank lines) and a small body.
    let layout = settings.layout(80, 10, None);
    assert_eq!(
        layout.top.len(),
        2,
        "no blank lines in the top rows below 18"
    );
    assert!(layout.body >= super::MIN_BODY, "body {}", layout.body);
    assert_eq!(layout.below.len(), 10 - 3 - 2 - layout.body);
    // Every row of the tab can still be reached by the keys, whatever
    // was dropped.
    let screen = drawn(&settings, None, 80, 10);
    // A title row, blank row, two chrome rows and footer leave room for
    // only the first two model rows at this height.
    assert!(screen.contains("Default model"), "{screen}");
    assert!(screen.contains("Live model details"), "{screen}");
    assert!(!screen.contains("Model list refresh"), "{screen}");
    assert!(screen.lines().count() <= 10);
}

// Controls.

/// A genuine free-text editor row for field-routing tests.
fn editor_fake() -> Fake {
    Fake::new(vec![on(
        SettingsTab::Appearance,
        "Editor",
        "tui.editor",
        value("\"24h\""),
        "global",
        ANY,
        SettingControl::Text,
    )])
}

fn open_other_field(settings: &mut Settings, fake: &Fake) {
    let current = settings
        .rows
        .iter()
        .find(|row| row.key == "tui.editor")
        .and_then(|row| super::current_text(&row.value))
        .expect("editor value");
    settings.open_dynamic_choices(
        "tui.editor".to_owned(),
        Layer::Global,
        vec!["Default".to_owned(), "Other…".to_owned()],
        Some(current),
        &ctx(fake),
    );
    settings.choose("Other…", &ctx(fake));
}

/// Builds settings rows with `key` set to `shown` at `layer` for tests.
fn with(key: &str, shown: Shown, layer: &str) -> Vec<SettingRow> {
    rows()
        .into_iter()
        .map(|mut row| {
            if row.key == key {
                row.value = shown.clone();
                row.layer = layer.to_owned();
                row.file = match layer {
                    "global" => Some(file(Layer::Global)),
                    "project" => Some(file(Layer::Project)),
                    "repository" => Some(file(Layer::Repository)),
                    _ => None,
                };
            }
            row
        })
        .collect()
}

fn refuse(fake: &Fake, message: &str) {
    *support::lock(&fake.refuse) = Some(message.to_owned());
}

fn w(layer: Layer, key: &str, text: &str) -> (Layer, String, String) {
    (layer, key.to_owned(), text.to_owned())
}

#[test]
fn a_boolean_shows_on_or_off_and_enter_and_space_flip_it_in_its_own_layer() {
    let fake = Fake::new(rows());
    let mut settings = at(&fake, "sandbox.enabled");
    assert_eq!(
        row_of(&screen(&settings), "Sandbox"),
        "› Sandbox [x] On repository"
    );
    // Enter turns it off, in the repository file it comes from.
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(
        writes(&fake),
        [w(Layer::Repository, "sandbox.enabled", "false")]
    );
    assert_eq!(settings.said, ["Saved to repository config."]);
    // Space turns an off value on again.
    *support::lock(&fake.rows) = Ok(with("sandbox.enabled", value("false"), "repository"));
    settings.reread(&ctx(&fake));
    assert_eq!(
        row_of(&screen(&settings), "Sandbox"),
        "› Sandbox [ ] Off repository"
    );
    one(&mut settings, &fake, Key::Char(' '));
    assert_eq!(
        writes(&fake).last(),
        Some(&w(Layer::Repository, "sandbox.enabled", "true"))
    );
}

#[test]
fn a_fixed_set_steps_in_the_schemas_order_and_wraps_without_passing_unset() {
    let fake = Fake::new(rows());
    let mut settings = at(&fake, "thinking");
    // Unset reads Default with no layer tag.
    assert_eq!(
        row_of(&screen(&settings), "Thinking level"),
        "› Thinking level Default"
    );
    // The first Enter writes the first value, global (no layer sets it).
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(writes(&fake), [w(Layer::Global, "thinking", "\"off\"")]);
    // The first Space does the same.
    let mut again = at(&fake, "thinking");
    one(&mut again, &fake, Key::Char(' '));
    assert_eq!(
        writes(&fake).last(),
        Some(&w(Layer::Global, "thinking", "\"off\""))
    );
    // Every step moves one place, in the order given (not sorted: `high`
    // is not before `low`), and the last wraps to the first.
    let order = ["off", "minimal", "low", "medium", "high"];
    for (at_, current) in order.iter().enumerate() {
        *support::lock(&fake.rows) = Ok(with(
            "thinking",
            value(&format!("\"{current}\"")),
            "project",
        ));
        let mut step = at(&fake, "thinking");
        one(&mut step, &fake, Key::Enter);
        let next = order[(at_ + 1) % order.len()];
        assert_eq!(
            writes(&fake).last(),
            Some(&w(Layer::Project, "thinking", &format!("\"{next}\""))),
            "after {current}"
        );
    }
    // A value outside the set (a stale file) starts again at the first.
    *support::lock(&fake.rows) = Ok(with("thinking", value("\"bogus\""), "global"));
    let mut off = at(&fake, "thinking");
    one(&mut off, &fake, Key::Enter);
    assert_eq!(
        writes(&fake).last(),
        Some(&w(Layer::Global, "thinking", "\"off\""))
    );
}

/// A seam whose `themes/` holds `dusk` and `solar`.
fn themed(rows: Vec<SettingRow>) -> Fake {
    let mut fake = Fake::new(rows);
    fake.themes = vec!["dusk".to_owned(), "solar".to_owned()];
    fake
}

#[test]
fn the_theme_steps_through_the_built_ins_then_the_files_and_applies_after_it_saved() {
    let fake = themed(rows());
    let mut settings = at(&fake, "tui.theme");
    // Unset: Default, and the first step writes the first theme.
    assert_eq!(row_of(&screen(&settings), "Theme"), "› Theme Default");
    let act = one(&mut settings, &fake, Key::Enter);
    assert!(matches!(act, Act::Theme(ThemeSetting::Follow)), "{act:?}");
    assert_eq!(writes(&fake), [w(Layer::Global, "tui.theme", "\"auto\"")]);
    let order = ["auto", "dark", "light", "dusk", "solar"];
    for (at_, current) in order.iter().enumerate() {
        *support::lock(&fake.rows) = Ok(with(
            "tui.theme",
            value(&format!("\"{current}\"")),
            "global",
        ));
        let mut step = at(&fake, "tui.theme");
        let act = one(&mut step, &fake, Key::Enter);
        let next = order[(at_ + 1) % order.len()];
        assert_eq!(
            writes(&fake).last(),
            Some(&w(Layer::Global, "tui.theme", &format!("\"{next}\"")))
        );
        assert!(matches!(act, Act::Theme(_)), "{act:?}");
    }
    // From the last theme the steps wrap to the first.
    let act = one(&mut at(&fake, "tui.theme"), &fake, Key::Enter);
    assert!(matches!(&act, Act::Theme(ThemeSetting::Follow)), "{act:?}");
}

#[test]
fn a_saved_write_rereads_and_says_the_file() {
    let fake = Fake::new(rows());
    let mut settings = at(&fake, "compaction.tokens");
    // Tab moves the default to project before Enter steps the list.
    *support::lock(&fake.rows_after) = Some(with("compaction.tokens", value("400000"), "project"));
    press(&mut settings, &fake, &[Key::Tab, Key::Enter]);
    let reads = fake.reads().len();
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(
        writes(&fake).last(),
        Some(&w(Layer::Project, "compaction.tokens", "600000"))
    );
    assert!(matches!(settings.mode, super::Mode::Rows));
    assert_eq!(fake.reads().len(), reads + 1);
    assert_eq!(settings.said, ["Saved to project config."]);
    let frame = settings.frame(80, 24, None, 80);
    assert!(frame.below.iter().any(|line| {
        line.contains("compaction.tokens")
            && line.contains("changing compaction.tokens needs a reload")
    }));
}

#[test]
fn free_text_is_saved_as_a_string_whatever_it_looks_like() {
    let fake = Fake::new(row_on(
        "test.text",
        "Text",
        SettingsTab::Sessions,
        value("\"vim\""),
        "global",
        PERSON,
        SettingControl::Text,
    ));
    let mut settings = at(&fake, "test.text");
    one(&mut settings, &fake, Key::Enter);
    press(
        &mut settings,
        &fake,
        &[Key::Backspace, Key::Backspace, Key::Backspace],
    );
    typed(&mut settings, &fake, "7d");
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(writes(&fake), [w(Layer::Global, "test.text", "\"7d\"")]);
    // Text that parses as JSON is still text.
    let mut again = at(&fake, "test.text");
    one(&mut again, &fake, Key::Enter);
    press(
        &mut again,
        &fake,
        &[Key::Backspace, Key::Backspace, Key::Backspace],
    );
    typed(&mut again, &fake, "12");
    one(&mut again, &fake, Key::Enter);
    assert_eq!(
        writes(&fake).last(),
        Some(&w(Layer::Global, "test.text", "\"12\""))
    );
}

#[test]
fn esc_in_a_field_cancels_with_no_write() {
    let fake = editor_fake();
    let mut settings = at(&fake, "tui.editor");
    open_other_field(&mut settings, &fake);
    press(&mut settings, &fake, &[Key::Char('9'), Key::Esc]);
    assert!(fake.writes().is_empty());
    assert!(matches!(settings.mode, super::Mode::Rows));
    // A second Esc leaves the view: Esc in the rows closes it.
    assert!(matches!(one(&mut settings, &fake, Key::Esc), Act::Close));
}

#[test]
fn the_field_takes_paste_and_moves_its_caret_by_characters() {
    let fake = editor_fake();
    let mut settings = at(&fake, "tui.editor");
    open_other_field(&mut settings, &fake);
    press(
        &mut settings,
        &fake,
        &[Key::Backspace, Key::Backspace, Key::Backspace],
    );
    edit(&mut settings, &fake, Edit::Paste("a\tb\nc".to_owned()));
    typed(&mut settings, &fake, "é日");
    edit(&mut settings, &fake, Edit::Left);
    edit(&mut settings, &fake, Edit::Left);
    typed(&mut settings, &fake, "x");
    let super::Mode::Field(field) = &settings.mode else {
        panic!("no field");
    };
    assert_eq!(field.draft.expand(), "abcxé日");
    assert_eq!(field.draft.position(), 4);
    // ← → and Delete edit the draft: they neither change the tab nor
    // reset the value.
    edit(&mut settings, &fake, Edit::Delete);
    edit(&mut settings, &fake, Edit::Right);
    assert_eq!(settings.tab, SettingsTab::Appearance);
    assert!(resets(&fake).is_empty());
    let super::Mode::Field(field) = &settings.mode else {
        panic!("no field");
    };
    assert_eq!(field.draft.expand(), "abcx日");
}

#[test]
fn a_model_row_ends_in_an_arrow_and_asks_for_the_picker_with_its_key_and_layer() {
    let fake = Fake::new(rows());
    let mut settings = at(&fake, "model");
    assert_eq!(
        row_of(&screen(&settings), "Default model"),
        "› Default model a/b ›"
    );
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(settings.take_request(), Some(Request::Model));
    assert_eq!(settings.awaiting, Some(("model".to_owned(), Layer::Global)));
    assert!(settings.awaiting_model());
    // Nothing is written until the picker chooses.
    assert!(fake.writes().is_empty());
    // Space asks the same, on a key whose value is unset.
    let mut reviewer = at(&fake, "reviewer.model");
    one(&mut reviewer, &fake, Key::Char(' '));
    assert_eq!(reviewer.take_request(), Some(Request::Model));
    assert_eq!(
        reviewer.awaiting,
        Some(("reviewer.model".to_owned(), Layer::Global))
    );
    assert!(settings.take_request().is_none());
}

#[test]
fn the_pickers_choice_saves_the_reference_byte_for_byte_to_the_rows_key() {
    let fake = Fake::new(with("model", value("\"a/b\""), "project"));
    let mut settings = at(&fake, "model");
    one(&mut settings, &fake, Key::Enter);
    let reference = "acme/m.1@work:high \"q\"";
    assert!(settings.choose_model(reference, &ctx(&fake)));
    assert_eq!(
        writes(&fake),
        [w(
            Layer::Project,
            "model",
            &serde_json::Value::String(reference.to_owned()).to_string()
        )]
    );
    assert!(!settings.awaiting_model());
    // A choice with nothing waiting writes nothing.
    assert!(!settings.choose_model("x/y", &ctx(&fake)));
    assert_eq!(writes(&fake).len(), 1);
}

#[test]
fn each_screen_row_asks_for_its_screen_and_writes_no_key() {
    let fake = Fake::new(rows());
    for screen_ in Screen::ALL {
        let row_tab = screen_.row().and_then(|row| row.metadata.tab).unwrap();
        for key in [Key::Enter, Key::Char(' ')] {
            let mut settings = tab(&fake, row_tab);
            settings.focus = Some(super::Focus::Screen(screen_));
            settings.place(&ctx(&fake));
            one(&mut settings, &fake, key);
            assert_eq!(settings.take_request(), Some(Request::Screen(screen_)));
            assert!(!settings.awaiting_model());
        }
    }
    assert!(fake.writes().is_empty());
    assert!(resets(&fake).is_empty());
}

// Where a change saves, read-only values, moving and resetting.

#[test]
fn a_value_set_by_dash_c_is_read_only_whatever_opens_it() {
    // One row per control, each set by `-c`.
    for key in [
        "tui.hover",
        "thinking",
        "tui.theme",
        "tui.rail.width",
        "model_lists.refresh_after",
        "model",
        "sandbox.allow_write",
        "repository_extensions",
    ] {
        let value = match key {
            "tui.hover" => "true",
            "thinking" => "\"low\"",
            "tui.theme" => "\"dark\"",
            "tui.rail.width" => "30",
            "model_lists.refresh_after" => "\"1d\"",
            "model" => "\"a/b\"",
            "sandbox.allow_write" => "[\"a/b\"]",
            _ => "[{\"path\":\"p\",\"required\":true}]",
        };
        let fake = Fake::new(with(key, super::Shown::Value(value.to_owned()), "-c"));
        let mut settings = at(&fake, key);
        let shown = screen(&settings);
        let row = shown
            .lines()
            .find(|line| line.trim_start().starts_with('›'))
            .unwrap();
        assert!(row.ends_with("  -c"), "{key}: {row}");
        assert!(shown.contains("set by -c for this run"), "{key}:\n{shown}");
        for press_ in [Key::Enter, Key::Char(' '), Key::Tab] {
            let act = one(&mut settings, &fake, press_.clone());
            assert!(matches!(act, Act::Stay), "{key} {press_:?}");
        }
        let act = edit(&mut settings, &fake, Edit::Delete);
        assert!(matches!(act, Act::Stay), "{key}");
        if matches!(key, "tui.rail.width" | "model_lists.refresh_after") {
            for arrow in [Edit::Left, Edit::Right] {
                let act = edit(&mut settings, &fake, arrow.clone());
                assert!(matches!(act, Act::Stay), "{key} {arrow:?}");
            }
        }
        assert!(fake.writes().is_empty(), "{key}: wrote {:?}", fake.writes());
        assert!(resets(&fake).is_empty(), "{key}");
        assert!(settings.take_request().is_none(), "{key}");
        assert!(!settings.awaiting_model(), "{key}");
        assert!(settings.page.is_none(), "{key}");
        assert!(matches!(settings.mode, super::Mode::Rows), "{key}");
    }
}

#[test]
fn the_run_overrides_reach_every_read_of_the_rows() {
    let fake = Fake::new(rows());
    let overrides = vec!["thinking=high".to_owned(), "thinking=low".to_owned()];
    let mut settings = Settings::open(&ctx(&fake), overrides.clone());
    one(&mut settings, &fake, Key::Down);
    settings.reread(&ctx(&fake));
    let queries = support::lock(&fake.settings_queries).clone();
    assert_eq!(queries.len(), 2);
    assert!(
        queries
            .iter()
            .all(|(workspace, got)| workspace == Path::new("/w") && *got == overrides)
    );
}

/// `Tab` on `key`, whose value is `value` from `layer` within `scope`.
fn tabbed(key: &str, shown: Shown, layer: &str, scope: WriteScope) -> (Fake, Settings) {
    let mut all = with(key, shown, layer);
    for row in &mut all {
        if row.key == key {
            row.scope = scope;
        }
    }
    let fake = Fake::new(all);
    let mut settings = at(&fake, key);
    one(&mut settings, &fake, Key::Tab);
    (fake, settings)
}

#[test]
fn tab_moves_a_value_to_the_next_layer_the_key_allows_and_wraps() {
    let any = WriteScope::Any { repo: true };
    let person = WriteScope::PersonFiles;
    let none = WriteScope::Any { repo: false };
    for (scope, from, to) in [
        (any, "global", Layer::Project),
        (any, "project", Layer::Repository),
        (any, "repository", Layer::Global),
        (none, "global", Layer::Project),
        (none, "project", Layer::Global),
        (person, "global", Layer::Project),
        (person, "project", Layer::Global),
    ] {
        let (fake, settings) = tabbed("tui.rail.width", value("30"), from, scope);
        let source = super::layer_named(from).unwrap();
        // The destination is written, then the source is emptied.
        assert_eq!(
            writes(&fake),
            [w(to, "tui.rail.width", "30")],
            "{scope:?} {from}"
        );
        assert_eq!(
            resets(&fake),
            [w(source, "tui.rail.width", "30")],
            "{scope:?} {from}"
        );
        assert_eq!(
            settings.said,
            [format!(
                "Moved from {from} to {} config.",
                super::layer_name(to)
            )]
        );
    }
}

#[test]
fn a_refused_removal_reports_the_partial_move_and_rereads_both_copies() {
    let fake = Fake::new(with("tui.rail.width", value("30"), "global"));
    *support::lock(&fake.refuse_reset) = Some("changed meanwhile".to_owned());
    let mut settings = at(&fake, "tui.rail.width");
    let reads = fake.reads().len();
    one(&mut settings, &fake, Key::Tab);
    assert_eq!(writes(&fake).len(), 1);
    assert_eq!(resets(&fake).len(), 1);
    assert_eq!(fake.reads().len(), reads + 1, "the rows were read again");
    let said = settings.said.join(" ");
    assert!(said.contains("Saved to project config"), "{said}");
    assert!(
        said.contains("removing it from global failed: changed meanwhile"),
        "{said}"
    );
    assert!(!said.contains("Moved"), "{said}");
}

#[test]
fn delete_removes_the_override_from_the_layer_it_comes_from() {
    let fake = Fake::new(rows());
    let mut settings = at(&fake, "tui.rail.width");
    edit(&mut settings, &fake, Edit::Delete);
    assert_eq!(resets(&fake), [w(Layer::Project, "tui.rail.width", "30")]);
    assert_eq!(
        settings.said,
        ["Removed tui.rail.width from project config."]
    );
    // A default value, and an unset key, have nothing to remove.
    let mut hover = at(&fake, "tui.hover");
    edit(&mut hover, &fake, Edit::Delete);
    let mut port = at(&fake, "hub.port");
    edit(&mut port, &fake, Edit::Delete);
    assert_eq!(resets(&fake).len(), 1);
}

#[test]
fn a_remote_terminals_client_keys_offer_only_global() {
    // The remote seam narrows a client-owned row to global before the
    // view sees it: Tab has nowhere to go.
    let mut all = with("tui.rail.width", value("30"), "global");
    for row in &mut all {
        row.scope = WriteScope::GlobalOnly;
    }
    let fake = Fake::new(all);
    let mut settings = at(&fake, "tui.rail.width");
    one(&mut settings, &fake, Key::Tab);
    assert!(fake.writes().is_empty());
    assert!(resets(&fake).is_empty());
    // A change still saves, to global.
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(writes(&fake), [w(Layer::Global, "tui.rail.width", "31")]);
}

#[test]
fn a_repository_only_key_saves_to_the_repository_never_global() {
    let tree = fakes::TempDir::new("repository-only-setting");
    let repository = tree.path().join("repo");
    let extension = repository.join("ext");
    std::fs::create_dir_all(&extension).unwrap_or_else(|error| panic!("create extension: {error}"));
    let fake = Fake::new(rows());
    let ctx = rooted(
        &fake,
        None,
        Some(
            std::fs::canonicalize(&repository)
                .unwrap_or_else(|error| panic!("canonicalize: {error}")),
        ),
    );
    let mut settings = Settings::open_on(&ctx, Vec::new(), "repository_extensions");
    // Enter opens the page, Enter on "+ Add" opens the folder browser.
    settings.key(&Key::Enter, &ctx);
    settings.key(&Key::Enter, &ctx);
    settings.key(&Key::Enter, &ctx);
    assert_eq!(
        writes(&fake),
        [w(
            Layer::Repository,
            "repository_extensions",
            &serde_json::json!([{"path": "ext", "required": false}]).to_string()
        )]
    );
}

#[test]
fn ctrl_g_opens_the_focused_rows_file_and_the_global_one_for_a_default() {
    let fake = Fake::new(rows());
    let mut settings = at(&fake, "model");
    let act = one(&mut settings, &fake, Key::CtrlG);
    assert!(
        matches!(&act, Act::Open(path) if *path == file(Layer::Global)),
        "{act:?}"
    );
    let mut settings = at(&fake, "tui.rail.width");
    // A client-owned key opens the client's file.
    let act = one(&mut settings, &fake, Key::CtrlG);
    assert!(
        matches!(&act, Act::OpenLocal(Some(path)) if *path == file(Layer::Project)),
        "{act:?}"
    );
    let mut settings = at(&fake, "hub.port");
    let act = one(&mut settings, &fake, Key::CtrlG);
    assert!(
        matches!(&act, Act::Open(path) if *path == fake.global),
        "{act:?}"
    );
    let mut settings = at(&fake, "tui.hover");
    let act = one(&mut settings, &fake, Key::CtrlG);
    assert!(matches!(act, Act::OpenLocal(None)), "{act:?}");
}

#[test]
fn a_click_focuses_a_row_and_a_blank_line_or_the_header_changes_nothing() {
    let fake = Fake::new(rows());
    let mut settings = at(&fake, "model_lists.models_dev");
    let layout = settings.layout(80, 24, None);
    let second = layout.takes[1];
    let blank = layout
        .lines
        .iter()
        .position(|line| matches!(line, super::Line::Blank))
        .unwrap();
    let original_focus = settings.focus.clone();
    settings.click(Spot::Row(blank), &ctx(&fake));
    settings.click(Spot::Row(500), &ctx(&fake));
    assert_eq!(settings.focus, original_focus);
    assert!(settings.page.is_none());
    assert!(fake.writes().is_empty());

    let enter_fake = Fake::new(rows());
    let mut by_enter = at(&enter_fake, "model_lists.models_dev");
    let enter_act = by_enter.key(&Key::Enter, &ctx(&enter_fake));
    let click_act = settings.click(Spot::Row(second), &ctx(&fake));
    assert!(matches!(click_act, Act::Stay));
    assert!(matches!(enter_act, Act::Stay));
    assert_eq!(settings.focus, by_enter.focus);
    assert_eq!(settings.page.is_some(), by_enter.page.is_some());
    assert_eq!(
        writes(&fake),
        [w(Layer::Global, "model_lists.models_dev", "false")]
    );
    assert_eq!(writes(&fake), writes(&enter_fake));
    assert!(matches!(
        settings.click(Spot::Close, &ctx(&fake)),
        Act::Close
    ));
}

#[test]
fn the_wheel_scrolls_three_rows_and_settles_the_focus_on_a_row() {
    let fake = Fake::new(rows());
    let small = sized(&fake, 80, 10);
    let mut settings = Settings::open(&small, Vec::new());
    for _ in 0..3 {
        settings.edit_key(Edit::Right, &small);
    }
    // Permissions: 3 keys and 2 screen rows packed into the short body.
    let before = settings.list.top();
    settings.wheel(false, &small);
    let layout = settings.layout(80, 10, None);
    assert!(settings.list.top() >= before);
    assert!(layout.takes.iter().any(|line| Some(*line) == layout.focus));
    // The wheel never writes.
    assert!(fake.writes().is_empty());
}

// The list sub-page.

/// The view over `fake` with the list of `key` open.
fn page(fake: &Fake, key: &str) -> Settings {
    let mut settings = at(fake, key);
    one(&mut settings, fake, Key::Enter);
    assert!(settings.page.is_some(), "{key} opens no page");
    settings
}

fn entries(settings: &Settings) -> Vec<serde_json::Value> {
    settings
        .page
        .as_ref()
        .map(|page| page.entries.clone())
        .unwrap_or_default()
}

fn origin_rows(shown: Shown, layer: &str) -> Vec<SettingRow> {
    let mut rows = rows();
    rows.push(on(
        SettingsTab::Advanced,
        "Allowed origins",
        "hub.allowed_origins",
        shown,
        layer,
        ANY,
        SettingControl::StringList,
    ));
    rows.sort_by(|left, right| left.key.cmp(&right.key));
    rows
}

fn extensions(shown: &str) -> Vec<SettingRow> {
    with("repository_extensions", value(shown), "repository")
}

#[test]
fn a_list_opens_its_own_page_titled_with_its_label() {
    let fake = Fake::new(rows());
    let settings = page(&fake, "sandbox.allow_write");
    expect(
        &screen(&settings),
        r#"
| Sandbox writable paths  /settings
|
|  › a/b
|    c/d
|    + Add
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|↑↓/PgUp/PgDn move · Enter edit · Delete remove · ⌥↑⌥↓ move · Esc back
"#,
    );
    assert_eq!(
        settings.frame(80, 24, None, 80).title,
        "Sandbox writable paths"
    );
}

#[test]
fn settings_footers_name_the_active_keys_in_each_view_state() {
    let fake = Fake::new(rows());
    let settings = open(&fake);
    assert_eq!(
        footer_line(&settings, 140),
        "↑↓/PgUp/PgDn move · ←→ tab · / search · Enter/Space change · Tab layer · Delete reset · Ctrl+G open file · Esc close"
    );

    let numeric = at(&fake, "tui.rail.width");
    assert_eq!(
        footer_line(&numeric, 140),
        "↑↓/PgUp/PgDn move · ←→ value · / search · Enter/Space change · Tab layer · Delete reset · Ctrl+G open file · Esc close"
    );

    let mut search = open(&fake);
    one(&mut search, &fake, Key::Char('/'));
    assert_eq!(
        footer_line(&search, 140),
        "↑↓/PgUp/PgDn move · ←→ query · / search · Enter change · Tab layer · Delete reset · Ctrl+G open file · Backspace erase · Esc close"
    );
    one(&mut search, &fake, Key::Char('a'));
    assert_eq!(
        footer_line(&search, 140),
        "↑↓/PgUp/PgDn move · ←→ query · / search · Enter change · Tab layer · Delete reset · Ctrl+G open file · Backspace erase · Esc cancel"
    );
    one(&mut search, &fake, Key::Esc);
    assert_eq!(
        footer_line(&search, 140),
        "↑↓/PgUp/PgDn move · ←→ value · / search · Enter/Space change · Tab layer · Delete reset · Ctrl+G open file · Esc close"
    );

    let field_fake = editor_fake();
    let mut field = at(&field_fake, "tui.editor");
    open_other_field(&mut field, &field_fake);
    assert_eq!(
        footer_line(&field, 140),
        "Type edit · Backspace erase · Enter save · Esc cancel"
    );

    let page_fake = Fake::new(vec![on(
        SettingsTab::Advanced,
        "Hook order",
        "hooks.order.before_tool",
        value(r#"["before"]"#),
        "global",
        ANY,
        SettingControl::StringList,
    )]);
    let page_settings = page(&page_fake, "hooks.order.before_tool");
    assert_eq!(
        footer_line(&page_settings, 140),
        "↑↓/PgUp/PgDn move · Enter/Space edit · Delete remove · ⌥↑⌥↓ move · Esc back"
    );

    let path_fake = Fake::new(rows());
    let deny_fake = Fake::new(row_on(
        "sandbox.deny_read",
        "Sandbox denied paths",
        SettingsTab::Permissions,
        value("[]"),
        "global",
        ANY,
        SettingControl::StringList,
    ));
    for (fake, key) in [
        (&path_fake, "sandbox.allow_write"),
        (&deny_fake, "sandbox.deny_read"),
    ] {
        let page_settings = page(fake, key);
        let footer = footer_line(&page_settings, 140);
        assert_eq!(
            footer,
            "↑↓/PgUp/PgDn move · Enter edit · Delete remove · ⌥↑⌥↓ move · Esc back"
        );
        assert!(!footer.contains("Space"), "{key}: {footer}");
    }

    let object_page = page(&fake, "repository_extensions");
    assert_eq!(
        footer_line(&object_page, 140),
        "↑↓/PgUp/PgDn move · Enter browse · Space required/add · Delete remove · ⌥↑⌥↓ move · Esc back"
    );

    let mut browser = page(&fake, "repository_extensions");
    browser.browser = Some(super::Browser {
        path: PathBuf::from("/dev/null/not-a-directory"),
        root: None,
        at: None,
        list: crate::swapped::List::gutter(),
    });
    assert_eq!(
        footer_line(&browser, 140),
        "↑↓/PgUp/PgDn move · → open · ← up · Enter pick · Esc back"
    );

    let cards_fake = Fake::new(row_on(
        "tui.panel.cards",
        "Panel cards",
        SettingsTab::Appearance,
        value(r#"["session"]"#),
        "global",
        ANY,
        SettingControl::StringList,
    ));
    let cards = cards_settings(&cards_fake);
    assert_eq!(
        footer_line(&cards, 140),
        "↑↓/PgUp/PgDn move · Enter/Space tick · ⌥↑⌥↓ reorder · Esc back"
    );

    let mut choices = at(&fake, "tui.theme");
    choices.open_choices(&ctx(&fake));
    assert_eq!(
        footer_line(&choices, 140),
        "↑↓/PgUp/PgDn move · Enter/Space choose · Esc back"
    );
}

/// The checklist over `fake`'s `tui.panel.cards` row, opened with Enter.
fn cards_settings(fake: &Fake) -> Settings {
    let mut settings = at(fake, "tui.panel.cards");
    one(&mut settings, fake, Key::Enter);
    assert!(settings.cards.is_some(), "panel cards opens no checklist");
    settings
}

#[test]
fn adding_saves_the_whole_list_once_at_the_layer_the_value_comes_from() {
    let fake = Fake::new(vec![on(
        SettingsTab::Advanced,
        "Hook order",
        "hooks.order.before_tool",
        value(r#"["a/b","c/d"]"#),
        "project",
        ANY,
        SettingControl::StringList,
    )]);
    let mut settings = page(&fake, "hooks.order.before_tool");
    press(&mut settings, &fake, &[Key::Down, Key::Down, Key::Enter]);
    expect(
        &screen(&settings),
        r#"
| Hook order  /settings
|
|    a/b
|    c/d
|  ›
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|Type edit · Backspace erase · Enter save · Esc cancel
"#,
    );
    typed(&mut settings, &fake, "e/f");
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(
        writes(&fake),
        [w(
            Layer::Project,
            "hooks.order.before_tool",
            r#"["a/b","c/d","e/f"]"#
        )]
    );
    assert_eq!(entries(&settings).len(), 3);
    assert!(settings.page.as_ref().unwrap().field.is_none());
    // The new entry is focused.
    assert_eq!(settings.page.as_ref().unwrap().list.selected(), 2);
}

#[test]
fn editing_opens_the_entrys_text_and_saves_the_whole_list() {
    let fake = Fake::new(vec![on(
        SettingsTab::Advanced,
        "Hook order",
        "hooks.order.before_tool",
        value(r#"["a/b","c/d"]"#),
        "global",
        ANY,
        SettingControl::StringList,
    )]);
    let mut settings = page(&fake, "hooks.order.before_tool");
    one(&mut settings, &fake, Key::Down);
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(
        settings
            .page
            .as_ref()
            .unwrap()
            .field
            .as_ref()
            .unwrap()
            .draft
            .expand(),
        "c/d"
    );
    press(&mut settings, &fake, &[Key::Backspace]);
    typed(&mut settings, &fake, "x");
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(
        writes(&fake),
        [w(
            Layer::Global,
            "hooks.order.before_tool",
            r#"["a/b","c/x"]"#
        )]
    );
}

#[test]
fn delete_removes_the_focused_entry_and_the_last_one_leaves_an_empty_list() {
    let fake = Fake::new(rows());
    let mut settings = page(&fake, "sandbox.allow_write");
    edit(&mut settings, &fake, Edit::Delete);
    assert_eq!(
        writes(&fake),
        [w(Layer::Global, "sandbox.allow_write", r#"["c/d"]"#)]
    );
    assert!(
        resets(&fake).is_empty(),
        "an entry's Delete is not the parent's reset"
    );
    edit(&mut settings, &fake, Edit::Delete);
    assert_eq!(
        writes(&fake).last(),
        Some(&w(Layer::Global, "sandbox.allow_write", "[]"))
    );
    assert!(entries(&settings).is_empty());
    // Delete on "+ Add" removes nothing.
    let count = writes(&fake).len();
    edit(&mut settings, &fake, Edit::Delete);
    assert_eq!(writes(&fake).len(), count);
}

#[test]
fn option_up_and_down_move_the_focused_entry_one_place_and_stop_at_the_ends() {
    let fake = Fake::new(with(
        "sandbox.allow_write",
        value(r#"["a","b","c"]"#),
        "global",
    ));
    let mut settings = page(&fake, "sandbox.allow_write");
    // Up at the top, and either key on "+ Add", move nothing.
    one(&mut settings, &fake, Key::AltUp);
    assert!(fake.writes().is_empty());
    one(&mut settings, &fake, Key::AltDown);
    assert_eq!(
        writes(&fake),
        [w(Layer::Global, "sandbox.allow_write", r#"["b","a","c"]"#)]
    );
    assert_eq!(
        settings.page.as_ref().unwrap().list.selected(),
        1,
        "focus follows the entry"
    );
    one(&mut settings, &fake, Key::AltDown);
    assert_eq!(
        writes(&fake).last(),
        Some(&w(Layer::Global, "sandbox.allow_write", r#"["b","c","a"]"#))
    );
    // Down at the last entry moves nothing.
    let count = writes(&fake).len();
    one(&mut settings, &fake, Key::AltDown);
    assert_eq!(writes(&fake).len(), count);
    one(&mut settings, &fake, Key::AltUp);
    assert_eq!(
        writes(&fake).last(),
        Some(&w(Layer::Global, "sandbox.allow_write", r#"["b","a","c"]"#))
    );
    assert_eq!(settings.page.as_ref().unwrap().list.selected(), 1);
    // On "+ Add" neither moves.
    press(&mut settings, &fake, &[Key::Down, Key::Down]);
    let count = writes(&fake).len();
    press(&mut settings, &fake, &[Key::AltUp, Key::AltDown]);
    assert_eq!(writes(&fake).len(), count);
}

#[test]
fn a_refused_save_keeps_the_entries_the_focus_and_an_open_field() {
    let fake = Fake::new(vec![on(
        SettingsTab::Advanced,
        "Hook order",
        "hooks.order.before_tool",
        value(r#"["a","b"]"#),
        "global",
        ANY,
        SettingControl::StringList,
    )]);
    let mut settings = page(&fake, "hooks.order.before_tool");
    refuse(&fake, "hooks.order.before_tool must be strings");
    // Remove, reorder and flip fail without losing the entry or its place.
    one(&mut settings, &fake, Key::Down);
    edit(&mut settings, &fake, Edit::Delete);
    assert_eq!(entries(&settings).len(), 2);
    one(&mut settings, &fake, Key::AltUp);
    assert_eq!(
        entries(&settings),
        [serde_json::json!("a"), serde_json::json!("b")]
    );
    assert_eq!(settings.page.as_ref().unwrap().list.selected(), 1);
    // An add keeps its field and draft, with the error under it.
    press(&mut settings, &fake, &[Key::Down, Key::Enter]);
    typed(&mut settings, &fake, "zz");
    one(&mut settings, &fake, Key::Enter);
    let field = settings.page.as_ref().unwrap().field.as_ref().unwrap();
    assert_eq!(field.draft.expand(), "zz");
    assert_eq!(settings.said, ["hooks.order.before_tool must be strings"]);
    expect(
        &screen(&settings),
        r#"
| Hook order  /settings
|
|    a
|    b
|  › zz
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|  hooks.order.before_tool must be strings
|Type edit · Backspace erase · Enter save · Esc cancel
"#,
    );
    // Retry once the save works.
    *support::lock(&fake.refuse) = None;
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(
        writes(&fake).last(),
        Some(&w(
            Layer::Global,
            "hooks.order.before_tool",
            r#"["a","b","zz"]"#
        ))
    );
}

#[test]
fn space_flips_required_and_a_new_entry_starts_with_it_off() {
    let fake = Fake::new(extensions(
        r#"[{"path":"ext/a","required":true},{"path":"ext/b","note":"keep"}]"#,
    ));
    let mut settings = page(&fake, "repository_extensions");
    one(&mut settings, &fake, Key::Char(' '));
    let first = writes(&fake);
    assert_eq!(first.len(), 1);
    assert_eq!(
        (first[0].0, first[0].1.as_str()),
        (Layer::Repository, "repository_extensions")
    );
    let parsed: serde_json::Value = serde_json::from_str(&first[0].2).unwrap();
    assert_eq!(
        parsed,
        serde_json::json!([{"path":"ext/a","required":false},{"path":"ext/b","note":"keep"}])
    );
    // An absent `required` reads off; flipping it turns it on, keeping
    // every other member.
    one(&mut settings, &fake, Key::Down);
    one(&mut settings, &fake, Key::Char(' '));
    let last = writes(&fake).last().cloned().unwrap().2;
    let parsed: serde_json::Value = serde_json::from_str(&last).unwrap();
    assert_eq!(
        parsed[1],
        serde_json::json!({"path":"ext/b","note":"keep","required":true})
    );
    // Add is a browser action rather than a text field; its default is
    // covered by the browser pick below.
}

#[test]
fn editing_an_object_changes_its_path_and_keeps_its_other_members() {
    let tree = fakes::TempDir::new("settings-edit-extension");
    let repository = tree.path().join("repo");
    let current = repository.join("ext/a");
    let replacement = repository.join("ext/a2");
    std::fs::create_dir_all(&current)
        .unwrap_or_else(|error| panic!("create existing extension: {error}"));
    std::fs::create_dir_all(&replacement)
        .unwrap_or_else(|error| panic!("create replacement extension: {error}"));
    let fake = Fake::new(vec![on(
        SettingsTab::Sessions,
        "Repository extensions",
        "repository_extensions",
        value(&format!(
            r#"[{{"path":{:?},"required":true,"note":"keep"}}]"#,
            current.to_string_lossy()
        )),
        "repository",
        ANY,
        SettingControl::RepositoryExtensions,
    )]);
    let repository = std::fs::canonicalize(repository)
        .unwrap_or_else(|error| panic!("canonicalize repo: {error}"));
    let ctx = rooted(&fake, None, Some(repository.clone()));
    let mut settings = Settings::open_on(&ctx, Vec::new(), "repository_extensions");
    settings.key(&Key::Enter, &ctx);
    settings.key(&Key::Enter, &ctx);
    assert_eq!(
        settings
            .browser
            .as_ref()
            .map(|browser| browser.path.as_path()),
        Some(repository.join("ext/a").as_path())
    );
    settings.edit_key(Edit::Left, &ctx);
    settings.key(&Key::Down, &ctx);
    settings.key(&Key::Enter, &ctx);
    let saved: serde_json::Value = serde_json::from_str(&writes(&fake)[0].2).unwrap();
    assert_eq!(
        saved,
        serde_json::json!([{"path":"ext/a2","required":true,"note":"keep"}])
    );

    // Space on a string list does nothing.
    let fake = Fake::new(rows());
    let mut strings = page(&fake, "sandbox.allow_write");
    one(&mut strings, &fake, Key::Char(' '));
    assert!(fake.writes().is_empty());
}

#[test]
fn clicking_the_scoped_models_screen_row_opens_its_screen() {
    let mut fixture = rows();
    fixture.extend([on(
        SettingsTab::Models,
        "Scoped models setting",
        "scoped_models",
        value("[]"),
        "global",
        ANY,
        SettingControl::StringList,
    )]);
    let fake = Fake::new(fixture);
    let mut settings = tab(&fake, SettingsTab::Models);
    let layout = settings.layout(80, 24, None);
    let row = layout
        .lines
        .iter()
        .position(|line| *line == super::Line::Item(Item::Screen(Screen::ScopedModels)))
        .unwrap();

    settings.click(Spot::Row(row), &ctx(&fake));
    assert_eq!(
        settings.take_request(),
        Some(Request::Screen(Screen::ScopedModels))
    );
    assert!(fake.writes().is_empty());
}

// The theme choices `/theme` opens on.

/// The view `/theme` opens: the theme choices over the theme row.
fn theme_choices(fake: &Fake) -> Settings {
    Settings::open_theme(&ctx(fake), Vec::new())
}

/// The theme choices' names while they are open.
fn names(settings: &Settings) -> Vec<String> {
    match &settings.mode {
        super::Mode::Choices { names, .. } => names.clone(),
        super::Mode::Rows | super::Mode::Field(_) => Vec::new(),
    }
}

/// The theme choices' focused row.
fn choice_at(settings: &Settings) -> usize {
    let super::Mode::Choices { list, .. } = &settings.mode else {
        panic!("no choices");
    };
    list.selected()
}

#[test]
fn search_backend_picker_shows_default_then_installed_names_and_saves_or_cancels() {
    let mut fake = Fake::new(row_on(
        "web_search.backend",
        "Web search backend",
        SettingsTab::Models,
        value("\"alpha\""),
        "global",
        WriteScope::GlobalOnly,
        SettingControl::Text,
    ));
    fake.search_backends = vec!["alpha".to_owned(), "zeta".to_owned()];
    let mut settings = at(&fake, "web_search.backend");
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(names(&settings), ["Default", "alpha", "zeta"]);
    assert_eq!(choice_at(&settings), 1);
    one(&mut settings, &fake, Key::Down);
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(
        writes(&fake),
        [w(Layer::Global, "web_search.backend", "\"zeta\"")]
    );

    let mut cancel = at(&fake, "web_search.backend");
    one(&mut cancel, &fake, Key::Enter);
    one(&mut cancel, &fake, Key::Esc);
    assert_eq!(writes(&fake).len(), 1, "cancel wrote a value");
    assert!(resets(&fake).is_empty(), "cancel reset a value");
}

#[test]
fn editor_picker_uses_path_order_and_saves_wait_for_gui_editors() {
    let dir = fakes::TempDir::new("editor-path");
    use std::os::unix::fs::PermissionsExt;
    let nvim = dir.path().join("nvim");
    std::fs::write(&nvim, "").unwrap();
    std::fs::set_permissions(&nvim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let non_executable = dir.path().join("vim");
    std::fs::write(&non_executable, "").unwrap();
    let directory = dir.path().join("hx");
    std::fs::create_dir(&directory).unwrap();
    let code = dir.path().join("code");
    std::fs::write(&code, "").unwrap();
    std::fs::set_permissions(code, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        editors_on_path(Some(dir.path().as_os_str())),
        ["nvim", "code"]
    );

    let fake = Fake::new(row_on(
        "tui.editor",
        "Editor",
        SettingsTab::Sessions,
        value("\"nvim --wait\""),
        "global",
        PERSON,
        SettingControl::Text,
    ));
    let mut settings = at(&fake, "tui.editor");
    assert_eq!(
        row_of(&screen(&settings), "Editor"),
        "› Editor nvim --wait ›"
    );
    settings.change_with_path(&ctx(&fake), Some(dir.path().as_os_str()));

    let super::Mode::Choices { list, .. } = &settings.mode else {
        panic!("editor choices did not open");
    };
    assert_eq!(
        list.selected(),
        1,
        "saved command did not select its program"
    );
    one(&mut settings, &fake, Key::Down);
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(
        writes(&fake),
        [w(Layer::Global, "tui.editor", "\"code --wait\"")]
    );

    let mut absolute = at(&fake, "tui.editor");
    absolute.open_dynamic_choices(
        "tui.editor".to_owned(),
        Layer::Global,
        vec!["Default".to_owned(), "code".to_owned(), "Other…".to_owned()],
        Some("/usr/local/bin/code --wait".to_owned()),
        &ctx(&fake),
    );
    let super::Mode::Choices { list, .. } = &absolute.mode else {
        panic!("editor choices did not open");
    };
    assert_eq!(list.selected(), 1);
    assert!(screen(&absolute).contains("code  (current)"));
    absolute.choose("code", &ctx(&fake));
    assert_eq!(
        writes(&fake).len(),
        1,
        "reselecting the current program wrote a value"
    );

    let mut other = at(&fake, "tui.editor");
    other.open_dynamic_choices(
        "tui.editor".to_owned(),
        Layer::Global,
        vec!["Default".to_owned(), "Other…".to_owned()],
        Some("code --wait".to_owned()),
        &ctx(&fake),
    );
    other.choose("Other…", &ctx(&fake));
    for _ in 0.."code --wait".chars().count() {
        one(&mut other, &fake, Key::Backspace);
    }
    typed(&mut other, &fake, "emacs -nw");
    one(&mut other, &fake, Key::Enter);
    assert_eq!(
        writes(&fake).last(),
        Some(&w(Layer::Global, "tui.editor", "\"emacs -nw\""))
    );

    let mut cancel = at(&fake, "tui.editor");
    cancel.open_dynamic_choices(
        "tui.editor".to_owned(),
        Layer::Global,
        vec!["Default".to_owned(), "Other…".to_owned()],
        Some("code --wait".to_owned()),
        &ctx(&fake),
    );
    cancel.choose("Other…", &ctx(&fake));
    one(&mut cancel, &fake, Key::Esc);
    assert_eq!(writes(&fake).len(), 2, "cancel wrote a value");

    let empty_fake = Fake::new(row_on(
        "tui.editor",
        "Editor",
        SettingsTab::Sessions,
        value("\"code --wait\""),
        "global",
        PERSON,
        SettingControl::Text,
    ));
    let mut empty = at(&empty_fake, "tui.editor");
    empty.open_dynamic_choices(
        "tui.editor".to_owned(),
        Layer::Global,
        vec!["Default".to_owned(), "Other…".to_owned()],
        None,
        &ctx(&empty_fake),
    );
    empty.choose("Other…", &ctx(&empty_fake));
    let mut unset_rows = rows();
    let editor_row = on(
        SettingsTab::Sessions,
        "Editor",
        "tui.editor",
        Shown::Unset,
        "default",
        PERSON,
        SettingControl::Text,
    );
    unset_rows.push(editor_row);
    unset_rows.sort_by(|a, b| a.key.cmp(&b.key));
    *support::lock(&empty_fake.rows_after) = Some(unset_rows);
    one(&mut empty, &empty_fake, Key::Enter);
    assert!(writes(&empty_fake).is_empty(), "empty Other… wrote a value");
    assert_eq!(
        resets(&empty_fake),
        [w(Layer::Global, "tui.editor", "code --wait")],
        "empty Other… must reset the override"
    );
    assert_eq!(
        row_of(&screen(&empty), "Editor"),
        "› Editor Default (none set)"
    );
}

#[test]
fn the_theme_command_opens_on_auto_dark_light_then_the_theme_files() {
    let fake = themed(rows());
    let settings = theme_choices(&fake);
    assert_eq!(names(&settings), ["auto", "dark", "light", "dusk", "solar"]);
    assert_eq!(settings.tab, SettingsTab::Appearance);
    assert_eq!(
        settings.focus,
        Some(super::Focus::Key("tui.theme".to_owned()))
    );
    expect(
        &screen(&settings),
        r#"
| Settings › tui.theme  /settings
|
|  › auto
|    dark
|    light
|    dusk
|    solar
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|↑↓/PgUp/PgDn move · Enter/Space choose · Esc back
"#,
    );
}

#[test]
fn space_and_enter_choose_the_same_theme() {
    let fake = themed(rows());
    let mut by_enter = theme_choices(&fake);
    one(&mut by_enter, &fake, Key::Enter);
    let enter_writes = writes(&fake);

    let fake = themed(rows());
    let mut by_space = theme_choices(&fake);
    one(&mut by_space, &fake, Key::Char(' '));
    assert_eq!(writes(&fake), enter_writes);
    assert!(names(&by_space).is_empty());
}

#[test]
fn choosing_a_theme_writes_the_global_tui_theme_queues_it_and_returns_to_the_tabs() {
    let fake = themed(rows());
    let mut settings = theme_choices(&fake);
    let acts = press(&mut settings, &fake, &[Key::Down, Key::Down, Key::Enter]);
    assert!(
        matches!(acts.first(), Some(Act::Theme(ThemeSetting::Dark))),
        "{acts:?}"
    );
    assert!(
        matches!(acts.last(), Some(Act::Theme(ThemeSetting::Light))),
        "{acts:?}"
    );
    assert_eq!(writes(&fake), [w(Layer::Global, "tui.theme", "\"light\"")]);
    assert!(names(&settings).is_empty());
    assert_eq!(settings.said, ["Saved to global config."]);
    expect(
        &screen(&settings),
        r#"
| Settings  /settings
|
|Changes save automatically
|
| Appearance   Notifications   Models   Permissions   Sessions   Advanced
|
|    Hover         [x] On
|
|    Rail width    ▕█████░░░▏ 30% of screen width · 24 columns  project
|
|  › Theme         Default
|
|    Key bindings  Open /keys ›
|
|
|
|
|
|
|  About tui.theme.
|  tui.theme · not set · Applies now.
|  Saved to global config.
|↑↓/PgUp/PgDn move · ←→ tab · / search · Enter/Space change · Tab layer
|Delete reset · Ctrl+G open file · Esc close"#,
    );
}

#[test]
fn esc_restores_the_entry_theme_and_writes_nothing() {
    let fake = themed(with("tui.theme", value("\"dark\""), "global"));
    let mut settings = theme_choices(&fake);
    one(&mut settings, &fake, Key::Down);
    let act = one(&mut settings, &fake, Key::Esc);
    assert!(matches!(act, Act::Theme(ThemeSetting::Dark)), "{act:?}");
    assert!(fake.writes().is_empty());
    assert!(settings.choices_entry().is_none());
}

#[test]
fn applies_by_key() {
    for (key, when) in [
        ("tui.theme", Applies::Now),
        ("tui.hover", Applies::TerminalStart),
        ("hub.port", Applies::HubStart),
        ("hubs.x.address", Applies::NextConnection),
        ("hub.default", Applies::NextConnection),
        ("hub.idle_exit_ms", Applies::HubStart),
        ("session.keep_exited", Applies::HubStart),
        ("diagnostics.level", Applies::ProcessStart),
        ("model", Applies::NewSessions),
        ("thinking", Applies::NewSessions),
        ("models.x.thinking", Applies::NewSessions),
        ("models.openai/gpt.6.thinking", Applies::NewSessions),
        ("providers.openai.credential", Applies::NewSessions),
        ("providers.openai.credentials", Applies::NewSessions),
        ("providers.openai.credentials.work", Applies::NewSessions),
        ("providers.openai.reviewer_model", Applies::Reload),
        ("models.x.price", Applies::Reload),
        ("models.x.thinking.extra", Applies::Reload),
        ("providers.openai.credential.extra", Applies::Reload),
        ("providers.openai.credentials_extra", Applies::Reload),
        ("skills.disabled", Applies::NextTurn),
        ("compaction.tokens", Applies::Reload),
    ] {
        assert_eq!(applies(key), when, "{key}");
    }
}

#[test]
fn the_reload_cost_uses_the_last_usage() {
    assert_eq!(
        applies_text("compaction.tokens", Some(180_000)),
        "changing compaction.tokens needs a reload (~180k tokens)"
    );
    assert_eq!(
        applies_text("compaction.tokens", Some(999)),
        "changing compaction.tokens needs a reload (~999 tokens)"
    );
}

/// One screen row as the contract spells it: label, tab, command, covered
/// schema entries.
type Contract = (
    &'static str,
    SettingsTab,
    &'static str,
    &'static [&'static str],
);

const SCREENS: [Contract; 8] = [
    (
        "Key bindings",
        SettingsTab::Appearance,
        "/keys",
        &["keys.*"],
    ),
    (
        "Scoped models",
        SettingsTab::Models,
        "/scoped-models",
        &["scoped_models"],
    ),
    (
        "Credentials",
        SettingsTab::Models,
        "/credential",
        &["providers.*.credential"],
    ),
    (
        "Reviewer notes",
        SettingsTab::Permissions,
        "/reviewer-setup",
        &["reviewer.context"],
    ),
    ("Rules", SettingsTab::Permissions, "/rules", &[]),
    (
        "Tools",
        SettingsTab::Permissions,
        "/tools",
        &[
            "tools.*.max_result_bytes",
            "tools.*.deferred",
            "extensions.*.tools.enabled",
            "extensions.*.tools.disabled",
        ],
    ),
    (
        "Skills",
        SettingsTab::Sessions,
        "/skills",
        &["skills.disabled"],
    ),
    (
        "MCP servers",
        SettingsTab::Sessions,
        "/mcp",
        &[
            "mcp.servers.*.command",
            "mcp.servers.*.args",
            "mcp.servers.*.env",
            "mcp.servers.*.url",
            "mcp.servers.*.required",
            "mcp.servers.*.startup_timeout_ms",
            "mcp.servers.*.timeout_ms",
            "mcp.servers.*.declare_in_full",
            "mcp.servers.*.tools.enabled",
            "mcp.servers.*.tools.disabled",
            "mcp.servers.*.tools.*.hints",
        ],
    ),
];

#[test]
fn settings_metadata_screen_rows_match_the_contract() {
    // The contract orders the rows, not the entries a row covers.
    let covered_set = |covers: &[&'static str]| {
        let mut set = covers.to_vec();
        set.sort_unstable();
        set.dedup();
        set
    };
    let rows: Vec<_> = SCREEN_ROWS
        .iter()
        .map(|row| {
            let tab = row.metadata.tab.expect("a screen row has a tab");
            (
                row.metadata.label,
                tab,
                row.command,
                covered_set(row.covers),
            )
        })
        .collect();
    let want: Vec<_> = SCREENS
        .iter()
        .map(|&(label, tab, command, covers)| (label, tab, command, covered_set(covers)))
        .collect();
    assert_eq!(rows, want, "label, tab, command and coverage, in order");

    // The set comparison above hides a repeated entry.
    let mut covered: Vec<&str> = SCREEN_ROWS
        .iter()
        .flat_map(|row| row.covers)
        .copied()
        .collect();
    let all = covered.len();
    covered.sort_unstable();
    covered.dedup();
    assert_eq!(covered.len(), all, "a path is covered twice");
}

// Stored whole-screen snapshots for ordinary, slider and stepped-list rows.

#[test]
fn screen_row_details_show_scoped_model_and_disabled_skill_counts() {
    let fake = Fake::new(row_on(
        "scoped_models",
        "Scoped models setting",
        SettingsTab::Models,
        value(r#"["a/b", "c/d"]"#),
        "global",
        ANY,
        SettingControl::StringList,
    ));
    let settings = Settings::open(&ctx(&fake), Vec::new());
    assert!(
        settings
            .details(Item::Screen(Screen::ScopedModels), None)
            .contains(&"2 models".to_owned())
    );
    assert!(
        settings
            .details(Item::Screen(Screen::Skills), None)
            .contains(&"1 off".to_owned())
    );

    let mut empty_rows = rows();
    empty_rows.extend(row_on(
        "scoped_models",
        "Scoped models setting",
        SettingsTab::Models,
        value("[]"),
        "global",
        ANY,
        SettingControl::StringList,
    ));
    empty_rows
        .iter_mut()
        .find(|row| row.key == "skills.disabled")
        .unwrap()
        .value = value("[]");
    let empty = Fake::new(empty_rows);
    let settings = Settings::open(&ctx(&empty), Vec::new());
    assert!(
        settings
            .details(Item::Screen(Screen::ScopedModels), None)
            .contains(&"All models".to_owned())
    );
    assert!(
        settings
            .details(Item::Screen(Screen::Skills), None)
            .contains(&"0 off".to_owned())
    );
}

// Geometry, scrolling and redaction.

#[test]
fn every_unset_control_reads_default_and_only_pages_keep_the_arrow() {
    let controls = [
        (SettingControl::Fixed(vec!["one".to_owned()]), "Default"),
        (SettingControl::Theme, "Default"),
        (SettingControl::Boolean, "Default"),
        (SettingControl::Model, "Default ›"),
        (SettingControl::StringList, "Default ›"),
        (SettingControl::RepositoryExtensions, "Default ›"),
        (SettingControl::Number, "Default"),
        (SettingControl::Text, "Default"),
        (SettingControl::Json, "Default"),
    ];
    for (index, (control, want)) in controls.into_iter().enumerate() {
        let row = on(
            SettingsTab::Advanced,
            "Unset",
            &format!("test.unset.{index}"),
            Shown::Unset,
            "default",
            ANY,
            control,
        );
        assert_eq!(shown_value(&row).0, want, "{}", row.key);
    }
}

/// Every number row shows its unit in its row text, word for word as
/// the `/settings` tables spell it; a file value outside a list reads
/// with "(custom)" after it (`docs/tui.md`, `/settings`, "Controls").
#[test]
fn a_number_row_shows_its_unit_in_row_text() {
    use SettingControl::{Number, Text};
    let text = |key: &str, control: SettingControl, json: &str| {
        let row = on(
            SettingsTab::Advanced,
            "label",
            key,
            value(json),
            "default",
            ANY,
            control,
        );
        shown_value(&row).0
    };
    let number = |key: &str, json: &str| text(key, Number, json);
    // Sliders: any value shows plain with its unit.
    assert_eq!(number("tui.rail.width", "15"), "15% of screen width");
    assert_eq!(number("tui.rail.width", "40"), "40% of screen width");
    assert_eq!(number("tui.panel.width", "21"), "21% of screen width");
    assert_eq!(number("quota.notice_at", "80"), "80% used");
    // The stored value is a fraction: the built-in 0.7 reads as 70%.
    assert_eq!(
        number("compaction.window_fraction", "0.7"),
        "70% of the context window"
    );
    assert_eq!(
        number("compaction.window_fraction", "0.5"),
        "50% of the context window"
    );
    assert_eq!(
        number("compaction.window_fraction", "0.525"),
        "52.5% of the context window"
    );
    assert_eq!(
        number("compaction.window_fraction", "0.95"),
        "95% of the context window"
    );
    assert_eq!(
        number("compaction.window_fraction", "0.45"),
        "45% of the context window"
    );
    assert_eq!(number("cache.warm_cap", "2"), "2 cache lifetimes");
    assert_eq!(number("cache.warm_cap", "1"), "1 cache lifetime");
    assert_eq!(number("cache.warm_cap", "0"), "0 cache lifetimes");
    assert_eq!(number("retry.attempts", "3"), "3 retries");
    assert_eq!(number("retry.attempts", "1"), "1 retry");
    // Token counts.
    assert_eq!(number("compaction.tokens", "400000"), "400k tokens");
    assert_eq!(number("compaction.tokens", "1000000"), "1M tokens");
    assert_eq!(
        number("compaction.tokens", "300000"),
        "300k tokens (custom)"
    );
    assert_eq!(number("compaction.tokens", "1000"), "1k tokens (custom)");
    assert_eq!(number("compaction.tokens", "999"), "999 tokens (custom)");
    assert_eq!(number("compaction.tokens", "0"), "0 tokens (custom)");
    // A stored zero is custom; the unset row is Default.
    assert_eq!(number("budget.usd", "10"), "$10");
    assert_eq!(number("budget.usd", "0"), "$0 (custom)");
    assert_eq!(number("budget.usd", "7"), "$7 (custom)");
    assert_eq!(number("budget.usd", "10.5"), "$10.5 (custom)");
    // Block counts, singular against plural.
    assert_eq!(number("reviewer.block_limits.consecutive", "2"), "2 blocks");
    assert_eq!(number("reviewer.block_limits.consecutive", "1"), "1 block");
    assert_eq!(
        number("reviewer.block_limits.consecutive", "4"),
        "4 blocks (custom)"
    );
    assert_eq!(number("reviewer.block_limits.session", "20"), "20 blocks");
    // Zero is the session limit's "No limit"; the consecutive limit's zero is
    // not, and stays custom.
    assert_eq!(number("reviewer.block_limits.session", "0"), "No limit");
    assert_eq!(
        number("reviewer.block_limits.session", "1"),
        "1 block (custom)"
    );
    assert_eq!(
        number("reviewer.block_limits.consecutive", "0"),
        "0 blocks (custom)"
    );
    // Millisecond delays: half seconds, whole seconds, minutes, hours.
    assert_eq!(number("retry.initial_delay_ms", "500"), "0.5 s");
    assert_eq!(number("retry.initial_delay_ms", "1000"), "1 s");
    assert_eq!(number("retry.initial_delay_ms", "999"), "0.999 s (custom)");
    assert_eq!(number("retry.initial_delay_ms", "1500"), "1.5 s (custom)");
    assert_eq!(number("retry.max_delay_ms", "10000"), "10 s");
    assert_eq!(number("retry.max_delay_ms", "60000"), "1 min");
    assert_eq!(number("retry.max_delay_ms", "300000"), "5 min");
    assert_eq!(number("hub.idle_exit_ms", "300000"), "5 min");
    assert_eq!(number("hub.idle_exit_ms", "1800000"), "30 min");
    assert_eq!(number("session.idle_exit_ms", "3600000"), "1 h");
    assert_eq!(number("session.idle_exit_ms", "7200000"), "2 h");
    assert_eq!(number("hub.idle_exit_ms", "3540000"), "59 min (custom)");
    assert_eq!(number("hub.idle_exit_ms", "86400000"), "24 h (custom)");
    assert_eq!(number("retry.max_delay_ms", "0"), "0 min (custom)");
    // A negative delay stays in seconds: the whole-unit words are for
    // values the stepping lists hold.
    assert_eq!(number("retry.max_delay_ms", "-60000"), "-60 s (custom)");
    // Durations keep their unit word; off-list values read custom.
    assert_eq!(text("model_lists.refresh_after", Text, "\"24h\""), "24 h");
    assert_eq!(text("model_lists.refresh_after", Text, "\"1440m\""), "24 h");
    assert_eq!(text("model_lists.refresh_after", Text, "\"3d\""), "3 d");
    assert_eq!(
        text("model_lists.refresh_after", Text, "\"90m\""),
        "90 min (custom)"
    );
    assert_eq!(
        text("model_lists.refresh_after", Text, "\"90s\""),
        "90 s (custom)"
    );
    // A lone unit with no count keeps its raw text.
    assert_eq!(text("model_lists.refresh_after", Text, "\"h\""), "h");
    assert_eq!(text("model_lists.refresh_after", Text, "\"soon\""), "soon");
    // Only the refresh row reads duration words: any other Text row keeps
    // its raw text even when it ends in a duration unit.
    assert_eq!(text("tui.editor", Text, "\"24h\""), "24h ›");
    // A non-ASCII value never splits a character boundary: it keeps its
    // raw text instead of panicking.
    assert_eq!(text("model_lists.refresh_after", Text, "\"é\""), "é");
    // Anything else keeps its raw text with no unit.
    assert_eq!(number("hub.port", "8080"), "8080");
    assert_eq!(number("tui.rail.width", "\"wide\""), "wide");
}

/// The slider's bar clamps at both endpoints and shows intermediate fill.
#[test]
fn slider_bar_clamps_its_endpoints_and_rejects_values_outside_the_range() {
    let shown = |text: &str| value(text);
    let range = (10.0, 40.0, 1.0);
    assert_eq!(
        slider_bar(range, &shown("10")),
        Some("▕░░░░░░░░▏".to_owned())
    );
    assert_eq!(
        slider_bar(range, &shown("40")),
        Some("▕████████▏".to_owned())
    );
    assert_eq!(
        slider_bar(range, &shown("20")),
        Some("▕███░░░░░▏".to_owned())
    );
    assert_eq!(
        slider_bar(range, &shown("9.999")),
        Some("▕░░░░░░░░▏".to_owned())
    );
    assert_eq!(
        slider_bar(range, &shown("40.001")),
        Some("▕████████▏".to_owned())
    );
}

/// Lists the exact ordered values, defaults and counts in the `/settings`
/// Controls tables (`docs/tui.md`, `/settings`, "Controls"), including exact
/// order and defaults. The refresh list's six entries and listed `24h`
/// default are pinned below.
#[test]
fn numeric_controls_match_the_documented_values_and_include_defaults() {
    let sliders = [
        ("tui.rail.width", (10.0, 40.0, 1.0), 15.0),
        ("tui.panel.width", (15.0, 45.0, 1.0), 21.0),
        ("quota.notice_at", (50.0, 95.0, 5.0), 80.0),
        ("compaction.window_fraction", (0.5, 0.9, 0.05), 0.7),
        ("cache.warm_cap", (0.0, 11.0, 1.0), 2.0),
        ("retry.attempts", (0.0, 10.0, 1.0), 3.0),
    ];
    for (key, want, default) in sliders {
        assert_eq!(number_slider(key), Some(want), "{key}");
        assert!((want.0..=want.1).contains(&default), "{key}");
        assert!(number_list(key).is_none(), "{key}");
    }
    let lists: [(&str, &[f64], f64); 9] = [
        (
            "compaction.tokens",
            &[
                100_000.0,
                200_000.0,
                400_000.0,
                600_000.0,
                800_000.0,
                1_000_000.0,
            ],
            400_000.0,
        ),
        ("budget.usd", &[0.0, 1.0, 5.0, 10.0, 25.0, 50.0, 100.0], 0.0),
        (
            "reviewer.block_limits.consecutive",
            &[1.0, 2.0, 3.0, 5.0, 10.0],
            3.0,
        ),
        (
            "reviewer.block_limits.session",
            &[0.0, 5.0, 10.0, 20.0, 50.0, 100.0],
            20.0,
        ),
        (
            "retry.initial_delay_ms",
            &[500.0, 1_000.0, 2_000.0, 5_000.0, 10_000.0],
            2_000.0,
        ),
        (
            "retry.max_delay_ms",
            &[10_000.0, 30_000.0, 60_000.0, 120_000.0, 300_000.0],
            60_000.0,
        ),
        (
            "session.idle_exit_ms",
            &[300_000.0, 900_000.0, 1_800_000.0, 3_600_000.0, 7_200_000.0],
            1_800_000.0,
        ),
        (
            "hub.idle_exit_ms",
            &[300_000.0, 900_000.0, 1_800_000.0, 3_600_000.0, 7_200_000.0],
            1_800_000.0,
        ),
        ("session.keep_exited", &[0.0, 5.0, 10.0, 20.0, 50.0], 10.0),
    ];
    for (key, want, default) in lists {
        assert_eq!(number_list(key), Some(want), "{key}");
        assert!(want.contains(&default), "{key}");
        assert!(number_slider(key).is_none(), "{key}");
    }
    assert_eq!(
        text_list("model_lists.refresh_after"),
        Some(&["1h", "6h", "12h", "24h", "3d", "7d"][..])
    );
    let refresh_values = text_list("model_lists.refresh_after").unwrap();
    assert!(refresh_values.contains(&"24h"));
    assert_eq!(refresh_values.len(), 6);
    // The display and the control share each list table's membership.
    assert_eq!(
        shown_value(&on(
            SettingsTab::Sessions,
            "tokens",
            "compaction.tokens",
            value("400000"),
            "default",
            ANY,
            SettingControl::Number
        ))
        .0,
        "400k tokens"
    );
    assert_eq!(
        shown_value(&on(
            SettingsTab::Sessions,
            "budget",
            "budget.usd",
            value("0"),
            "default",
            ANY,
            SettingControl::Number
        ))
        .0,
        "$0 (custom)"
    );
}

#[test]
fn invalid_numeric_values_do_not_write_and_unset_controls_step_from_defaults() {
    for shown in [value("\"wide\""), value("\"soon\"")] {
        let key = if shown == value("\"wide\"") {
            "tui.rail.width"
        } else {
            "model_lists.refresh_after"
        };
        let fake = Fake::new(with(key, shown, "project"));
        let mut settings = at(&fake, key);
        one(&mut settings, &fake, Key::Enter);
        assert!(writes(&fake).is_empty(), "{key}");
    }

    let fake = Fake::new(with("tui.rail.width", Shown::Unset, "project"));
    let mut settings = at(&fake, "tui.rail.width");
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(writes(&fake), [w(Layer::Project, "tui.rail.width", "16")]);

    let fake = Fake::new(with("model_lists.refresh_after", Shown::Unset, "project"));
    let mut settings = at(&fake, "model_lists.refresh_after");
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(
        writes(&fake),
        [w(Layer::Project, "model_lists.refresh_after", "\"3d\"")]
    );
}

#[test]
fn budget_zero_is_custom_and_enter_moves_between_zero_and_unset() {
    let row = |shown| {
        on(
            SettingsTab::Sessions,
            "Budget",
            "budget.usd",
            shown,
            "project",
            ANY,
            SettingControl::Number,
        )
    };
    let fake = Fake::new(vec![row(value("0"))]);
    let mut settings = at(&fake, "budget.usd");
    assert_eq!(shown_value(settings.selected().unwrap()).0, "$0 (custom)");
    assert_arrows_only_move_tabs(&mut settings, &fake);
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(writes(&fake), [w(Layer::Project, "budget.usd", "1")]);

    // Enter at the top of the list wraps to no limit, which unsets it.
    let fake = Fake::new(vec![row(value("100"))]);
    let mut settings = at(&fake, "budget.usd");
    one(&mut settings, &fake, Key::Enter);
    assert!(writes(&fake).is_empty());
    assert_eq!(resets(&fake), [w(Layer::Project, "budget.usd", "100")]);

    let fake = Fake::new(vec![row(Shown::Unset)]);
    let mut settings = at(&fake, "budget.usd");
    assert_eq!(shown_value(settings.selected().unwrap()).0, "Default");
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(writes(&fake), [w(Layer::Project, "budget.usd", "1")]);
}

#[test]
fn a_value_is_cut_to_the_room_left_after_the_label_and_the_layer_tag() {
    let long = "a".repeat(40);
    let fake = Fake::new(with("model", value(&format!("\"{long}\"")), "project"));
    let settings = at(&fake, "model");
    let layout = settings.layout(80, 24, None);
    let item = settings
        .items()
        .into_iter()
        .find(|item| matches!(item, super::Item::Key(at) if settings.rows[*at].key == "model"))
        .unwrap();
    // The two-column body inset leaves nine columns after the gutter,
    // label, tag and separators (the previous full-width body left 13).
    let width = layout.label_col + 26;
    // `at` focused this row above.
    let cells = settings.cells(item, &layout, width, false, true, width);
    assert_eq!(cells[1].0.chars().count(), 9, "{cells:?}");
    assert!(cells[1].0.ends_with('…'), "{cells:?}");
    assert_eq!(cells[2].0, "  project");
}

// The cross-tab search (`docs/tui.md`, "Swapped views", `/settings`,
// "Search").

/// Opens a search for `query` from Appearance: `/`, then each of its
/// characters.
fn searched(fake: &Fake, query: &str) -> Settings {
    let mut settings = open(fake);
    one(&mut settings, fake, Key::Char('/'));
    typed(&mut settings, fake, query);
    settings
}

/// The open query's text.
fn query_of(settings: &Settings) -> String {
    settings
        .search
        .as_ref()
        .map(|search| search.query.expand())
        .unwrap_or_else(|| panic!("no search open"))
}

#[test]
fn settings_search_matches_label_and_path_across_tabs() {
    let fake = Fake::new(rows());
    // `reviewer.model` matches the key path from Appearance.
    let query = "reviewer.model";
    let settings = searched(&fake, query);
    let items = settings.items();
    assert_eq!(items.len(), 1, "{query}");
    assert!(
        matches!(&items[0], super::Item::Key(at) if settings.rows[*at].key == "reviewer.model"),
        "{query}: {items:?}"
    );
    assert_eq!(
        settings.focus,
        Some(super::Focus::Key("reviewer.model".to_owned())),
        "{query}"
    );
    // The search holds the opening tab while its rows span tabs.
    assert_eq!(settings.tab, SettingsTab::Appearance, "{query}");
    let shown = screen(&settings);
    assert_eq!(
        row_of(&shown, "Reviewer model"),
        "› Reviewer model Default › Permissions",
        "{query}"
    );
    expect(
        &screen(&searched(&fake, "reviewer.model")),
        r#"
| Settings  /settings
|
|Changes save automatically
|
|/ reviewer.model
|
|  › Reviewer model  Default ›                                      Permissions
|
|
|
|
|
|
|
|
|
|
|
|
|
|  About reviewer.model.
|  reviewer.model · not set · changing reviewer.model needs a reload
|↑↓/PgUp/PgDn move · ←→ query · / search · Enter change · Tab layer
|Delete reset · Ctrl+G open file · Backspace erase · Esc cancel
"#,
    );
}

#[test]
fn emptied_query_closes_typed_search() {
    let fake = Fake::new(rows());
    let mut settings = searched(&fake, "the");
    assert!(settings.search.is_some());

    press(
        &mut settings,
        &fake,
        &[Key::Backspace, Key::Backspace, Key::Backspace],
    );

    assert_search_closed(&settings);
}

#[test]
fn emptied_query_closes_seeded_search() {
    let fake = Fake::new(rows());
    let mut settings = open(&fake);
    one(&mut settings, &fake, Key::Char('r'));
    assert_eq!(query_of(&settings), "r");

    one(&mut settings, &fake, Key::Backspace);

    assert_search_closed(&settings);
}

fn assert_search_closed(settings: &Settings) {
    assert!(settings.search.is_none());
    assert_eq!(settings.tab, SettingsTab::Appearance);
    let shown = screen(settings);
    assert!(shown.contains("Appearance   Notifications"), "{shown}");
    assert!(shown.contains("› Hover"), "{shown}");
}

#[test]
fn settings_search_matches_zero_results_says_so_and_takes_no_row() {
    let fake = Fake::new(rows());
    let mut settings = searched(&fake, "zzz");
    assert!(settings.items().is_empty());
    assert_eq!(settings.focus, None);
    let shown = screen(&settings);
    assert!(
        shown.contains("No settings match \u{201c}zzz\u{201d}."),
        "{shown}"
    );
    assert!(shown.lines().any(|line| line == "/ zzz"), "{shown}");
    assert!(!shown.contains("Notifications"), "{shown}");
    // No row means no write, no reset, no request and no screen.
    for key in [Key::Enter, Key::Char(' '), Key::Tab] {
        assert!(matches!(one(&mut settings, &fake, key), Act::Stay));
    }
    assert!(matches!(
        edit(&mut settings, &fake, Edit::Delete),
        Act::Stay
    ));
    assert!(fake.writes().is_empty());
    assert!(resets(&fake).is_empty());
    assert!(settings.take_request().is_none());
    assert!(matches!(settings.mode, super::Mode::Rows));
    // With no selected key Ctrl+G keeps its global-file fallback.
    let act = one(&mut settings, &fake, Key::CtrlG);
    assert!(
        matches!(&act, Act::Open(path) if *path == fake.global),
        "{act:?}"
    );
    expect(
        &screen(&searched(&fake, "zzz")),
        r#"
| Settings  /settings
|
|Changes save automatically
|
|/ zzz
|
|    No settings match “zzz”.
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|
|↑↓/PgUp/PgDn move · ←→ query · / search · Enter change · Tab layer
|Delete reset · Ctrl+G open file · Backspace erase · Esc cancel
"#,
    );
}

// The ruled Escape transitions (`docs/tui.md`, "Swapped views",
// `/settings`, "Search"): with a match the focus stays on it in its own
// tab; with no match it goes back to the row focused when the search
// opened. The next Esc returns.

#[test]
fn settings_search_escape_keeps_the_match_in_its_tab_and_closes_next() {
    let fake = Fake::new(rows());
    // `tui` matches across Appearance and Notifications: move past the
    // first result, so keeping it cannot pass.
    let mut settings = at(&fake, "tui.rail.width");
    one(&mut settings, &fake, Key::Char('/'));
    typed(&mut settings, &fake, "tui");
    press(&mut settings, &fake, &[Key::Down, Key::Down, Key::Down]);
    assert_eq!(
        settings.focus,
        Some(super::Focus::Key("tui.attention.bell".to_owned()))
    );
    expect(
        &screen(&settings),
        r#"
| Settings  /settings
|
|Changes save automatically
|
|/ tui
|
|    Hover          [x] On                                           Appearance
|
|    Rail width     ▕█████░░░▏ 30% of screen… · 24 columns  project  Appearance
|
|    Theme          Default                                          Appearance
|
|  › Terminal bell  [ ] Off                                       Notifications
|
|
|
|
|
|
|
|  About tui.attention.bell.
|  tui.attention.bell · using the default · Applies when the terminal starts ag
|↑↓/PgUp/PgDn move · ←→ query · / search · Enter change · Tab layer
|Delete reset · Ctrl+G open file · Backspace erase · Esc cancel
"#,
    );
    // The first Esc clears but stays open, on the match in its own tab.
    assert!(matches!(one(&mut settings, &fake, Key::Esc), Act::Stay));
    assert!(settings.search.is_none());
    assert_eq!(settings.tab, SettingsTab::Notifications);
    assert_eq!(
        settings.focus,
        Some(super::Focus::Key("tui.attention.bell".to_owned()))
    );
    expect(
        &screen(&settings),
        r#"
| Settings  /settings
|
|Changes save automatically
|
| Appearance   Notifications   Models   Permissions   Sessions   Advanced
|
|  › Terminal bell  [ ] Off
|
|
|
|
|
|
|
|
|
|
|
|
|
|  About tui.attention.bell.
|  tui.attention.bell · using the default · Applies when the terminal starts ag
|↑↓/PgUp/PgDn move · ←→ tab · / search · Enter/Space change · Tab layer
|Delete reset · Ctrl+G open file · Esc close"#,
    );
    // The next Esc returns.
    assert!(matches!(one(&mut settings, &fake, Key::Esc), Act::Close));
}

// Saving, editing and pointing from a search (`docs/tui.md`, "Swapped
// views", `/settings`, "Search"): every control keeps the contract the
// tabbed rows have, and the pointer, wheel and reread act on the rows
// the search shows.

#[test]
fn settings_search_controls_save_through_the_existing_control_and_layer() {
    let fake = Fake::new(rows());
    // A filtered boolean flips in the layer its value comes from: unset
    // lands on global first.
    let mut settings = searched(&fake, "hover");
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(writes(&fake), [w(Layer::Global, "tui.hover", "false")]);
    assert_eq!(query_of(&settings), "hover");
    assert_eq!(
        settings.focus,
        Some(super::Focus::Key("tui.hover".to_owned()))
    );
    assert_eq!(settings.said, ["Saved to global config.".to_owned()]);
    // A filtered fixed row steps in the schema's order, as on its tab.
    let mut settings = searched(&fake, "thinking");
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(
        writes(&fake),
        [
            w(Layer::Global, "tui.hover", "false"),
            w(Layer::Global, "thinking", "\"off\"")
        ]
    );
    assert_eq!(query_of(&settings), "thinking");
    assert_eq!(
        settings.focus,
        Some(super::Focus::Key("thinking".to_owned()))
    );
}

#[test]
fn space_in_search_remains_query_text() {
    let fake = Fake::new(rows());
    let mut settings = searched(&fake, "thinking");
    let before = writes(&fake);
    one(&mut settings, &fake, Key::Char(' '));
    assert_eq!(query_of(&settings), "thinking ");
    assert_eq!(writes(&fake), before);
}

#[test]
fn settings_search_controls_pointer_and_wheel_follow_the_displayed_rows() {
    use crate::mouse::TargetId;
    let fake = Fake::new(rows());
    let mut settings = searched(&fake, "sandbox");
    // Up and Down move by the displayed matching identity.
    one(&mut settings, &fake, Key::Down);
    assert_eq!(
        settings.focus,
        Some(super::Focus::Key("sandbox.enabled".to_owned()))
    );
    one(&mut settings, &fake, Key::Up);
    assert_eq!(
        settings.focus,
        Some(super::Focus::Key("sandbox.allow_write".to_owned()))
    );
    // A renderer-produced row click selects that row's identity: the
    // frame's row gives the click, and the renderer must carry a target
    // for it.
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    let frame = settings.frame(80, 24, None, 80);
    let mut targets = Vec::new();
    render(&frame, area, &mut buf, &mut targets);
    let at = frame
        .rows
        .iter()
        .position(|cells| cells.iter().any(|(text, _, _)| text.contains("[x] On")))
        .expect("no Sandbox row");
    assert!(
        targets
            .iter()
            .any(|target| target.id == TargetId::View(Spot::Row(at))),
        "no click target on the Sandbox row"
    );
    settings.click(Spot::Row(at), &ctx(&fake));
    assert_eq!(
        settings.focus,
        Some(super::Focus::Key("sandbox.enabled".to_owned()))
    );
    // With more matches than fit, the wheel scrolls onto another
    // displayed row: bounded, so a stuck wheel fails instead of hanging.
    let mut tall = open(&fake);
    one(&mut tall, &fake, Key::Char('/'));
    let before = tall.focus.clone();
    for _ in 0..40 {
        tall.wheel(false, &ctx(&fake));
        if tall.focus != before {
            break;
        }
    }
    assert_ne!(tall.focus, before);
    assert!(
        tall.items()
            .iter()
            .any(|item| tall.focus_of(*item) == tall.focus)
    );
    // A reread and a new size leave no stale target: the same identity
    // stays focused and drawn with its mark.
    settings.reread(&ctx(&fake));
    assert_eq!(query_of(&settings), "sandbox");
    let shown = drawn(&settings, None, 60, 13);
    assert!(
        shown
            .lines()
            .any(|line| line.trim_start().starts_with('›') && line.contains("[x]")),
        "{shown}"
    );
    assert!(
        shown
            .lines()
            .any(|line| !line.trim_start().starts_with('›') && line.contains("writable")),
        "{shown}"
    );
}

/// ←→ only move between tabs: on a focused slider or choice row they
/// leave the value alone, and only Enter changes it
/// (`docs/tui.md`, `/settings`, "Controls").
#[test]
fn arrows_on_a_slider_row_move_tabs_and_leave_the_value() {
    let fake = Fake::new(with("tui.rail.width", value("30"), "project"));
    let mut settings = at(&fake, "tui.rail.width");
    assert_eq!(settings.tab, SettingsTab::Appearance);
    let before = row_of(&screen(&settings), "Rail width");
    edit(&mut settings, &fake, Edit::Right);
    assert_eq!(settings.tab, SettingsTab::Notifications);
    edit(&mut settings, &fake, Edit::Left);
    assert_eq!(settings.tab, SettingsTab::Appearance);
    edit(&mut settings, &fake, Edit::Left);
    assert_eq!(settings.tab, SettingsTab::Advanced);
    assert!(fake.writes().is_empty());
    edit(&mut settings, &fake, Edit::Right);
    assert_eq!(settings.tab, SettingsTab::Appearance);
    settings.focus = settings.focus_of(super::Item::Key(
        settings
            .rows
            .iter()
            .position(|row| row.key == "tui.rail.width")
            .expect("rail width row"),
    ));
    assert_eq!(row_of(&screen(&settings), "Rail width"), before);
    one(&mut settings, &fake, Key::Enter);
    assert_eq!(writes(&fake), [w(Layer::Project, "tui.rail.width", "31")]);
}
