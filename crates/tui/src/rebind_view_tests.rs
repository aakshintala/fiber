//! Tests for the `/keys` screen's frame: what it draws on home and
//! attached, the capture and the clash prompt, its targets and the hidden
//! cursor (`docs/tui.md`, "Swapped views").

use std::path::PathBuf;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use contract::clock::Clock;

use crate::app::{App, Effect};
use crate::keys::Key;
use crate::mouse::TargetId;
use crate::stroke::Stroke;
use crate::swapped::Spot;

const SESSION: &str = "s_aaaaaaaaaaaaaaaa";

/// The injected clock's now.
fn now() -> std::time::Instant {
    fakes::clock::FakeClock::new().now()
}

/// The stroke `name` names.
fn stroke(name: &str) -> Stroke {
    Stroke::parse(name).unwrap_or_else(|err| panic!("{name}: {err}"))
}

/// An app on home at `width` by `height`.
fn home(width: u16, height: u16) -> App {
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
    app.set_size(width, height);
    app
}

/// An app attached to [`SESSION`] at `width` by `height`.
fn attached(width: u16, height: u16) -> App {
    let mut app = home(width, height);
    app.attach(contract::SessionId(SESSION.to_owned()));
    app
}

/// An app attached to [`SESSION`] before sizing, so the layout takes
/// the conversation column: at 160 by 40 the column is 102 wide, as in
/// the chrome layout tests.
fn attached_sized(width: u16, height: u16) -> App {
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
        test_value.rail_share = 15.0;
        test_value.panel_share = 21.0;
        test_value
    });
    app.attach(contract::SessionId(SESSION.to_owned()));
    app.set_size(width, height);
    app
}

/// Types `/keys` and presses Enter.
fn slash_keys(app: &mut App) {
    for ch in "/keys".chars() {
        assert_eq!(app.on_key(Key::Char(ch), now()), Effect::None);
    }
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert!(app.keys_screen_open());
}

/// Presses the stroke `name` names.
fn tap(app: &mut App, name: &str) {
    assert_eq!(app.on_press(stroke(name), now()), Effect::None);
}

/// Renders `app` on a `width` by `height` screen as text.
fn screen(app: &App, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    crate::view::text(&buf)
}

/// Renders `app` on a `width` by `height` screen, returning its targets.
fn drawn(app: &App, width: u16, height: u16) -> Vec<crate::mouse::Target> {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None)
}

/// The rectangle occupied by one footer action in the rendered screen.
fn footer_action_rect(text: &str, action: &str) -> Rect {
    let mut lines = text
        .lines()
        .enumerate()
        .filter(|(_, line)| line.trim_end().ends_with(action));
    let (y, line) = lines
        .next()
        .unwrap_or_else(|| panic!("no footer action {action:?}: {text}"));
    assert!(
        lines.next().is_none(),
        "more than one footer action {action:?}: {text}"
    );
    let line = line.trim_end();
    let start = line.len().saturating_sub(action.len());
    Rect::new(
        u16::try_from(crate::format::width(&line[..start])).unwrap_or(u16::MAX),
        u16::try_from(y).unwrap_or(u16::MAX),
        u16::try_from(crate::format::width(action)).unwrap_or(u16::MAX),
        1,
    )
}

/// The shared Esc target covers exactly the visible footer action.
fn assert_esc_target(text: &str, targets: &[crate::mouse::Target], action: &str) {
    let mut matching = targets
        .iter()
        .filter(|target| target.id == TargetId::View(Spot::Esc));
    let target = matching.next().expect("the footer Esc action is clickable");
    assert!(
        matching.next().is_none(),
        "multiple Esc targets: {targets:?}"
    );
    assert_eq!(target.rect, footer_action_rect(text, action));
    assert!(
        targets
            .iter()
            .all(|target| target.id != TargetId::View(Spot::Close)),
        "{targets:?}"
    );
}

/// Every binding's key names stand whole on one line of its row at 80x24,
/// each row read as scrolling down and back up shows it. At 80 columns the
/// footer takes two lines and covers the table's last row, so that row is
/// read from the frame's own key column.
#[test]
fn keys_attached_80x24_split_no_key_name() {
    let mut app = attached(80, 24);
    slash_keys(&mut app);
    let count = crate::bindings::BINDINGS.len();
    let grown = crate::rebind::heights(app.keys(), 80);
    let mut unseen: Vec<_> = crate::bindings::BINDINGS.iter().zip(grown).collect();
    for name in ["down", "up"] {
        for _ in 0..count {
            let shown = screen(&app, 80, 24);
            // The rows end where the footer starts.
            let body: Vec<&str> = shown
                .lines()
                .take_while(|line| !line.contains("Enter rebind"))
                .collect();
            unseen.retain(|(binding, tall)| {
                let row = body
                    .iter()
                    .position(|line| line.split_whitespace().any(|word| word == binding.id))
                    .and_then(|at| body.get(at..at + tall));
                let Some(row) = row else { return true };
                for key in app.keys().labels(binding.id).split_whitespace() {
                    assert!(
                        row.iter()
                            .any(|line| line.split_whitespace().any(|word| word == key)),
                        "{}: {key} is not whole:\n{shown}",
                        binding.id
                    );
                }
                false
            });
            tap(&mut app, name);
        }
    }
    let ids: Vec<_> = unseen.iter().map(|(binding, _)| binding.id).collect();
    assert_eq!(ids, ["key_map"], "the rows never on screen");
    let frame = app.keys_frame(24).expect("the screen is open");
    for (binding, tall) in unseen {
        let drawn = &frame.rows[frame.rows.len() - tall..];
        for key in app.keys().labels(binding.id).split_whitespace() {
            assert!(
                drawn
                    .iter()
                    .any(|row| row[0].0.split_whitespace().any(|word| word == key)),
                "{}: {key} is not whole",
                binding.id
            );
        }
    }
}

#[test]
fn keys_attached_80x24() {
    let mut app = attached(80, 24);
    slash_keys(&mut app);
    insta::assert_snapshot!("keys_attached_80x24", screen(&app, 80, 24));
}

#[test]
fn keys_on_home_80x24() {
    let mut app = home(80, 24);
    slash_keys(&mut app);
    insta::assert_snapshot!("keys_on_home_80x24", screen(&app, 80, 24));
}

#[test]
fn keys_attached_40x12() {
    let mut app = attached(40, 12);
    slash_keys(&mut app);
    insta::assert_snapshot!("keys_attached_40x12", screen(&app, 40, 12));
}

#[test]
fn keys_focus_project_scrolled_80x24() {
    let mut app = home(80, 24);
    slash_keys(&mut app);
    // Scroll until the added row shows: one Down per action from the
    // top, bounded by the table. The row's id is one token, so no
    // column wrap can split it.
    for _ in 0..crate::bindings::BINDINGS.len() {
        if screen(&app, 80, 24).contains("focus_project") {
            break;
        }
        tap(&mut app, "down");
    }
    let frame = screen(&app, 80, 24);
    assert!(frame.contains("focus_project"), "{frame}");
    insta::assert_snapshot!("keys_focus_project_scrolled_80x24", frame);
}

#[test]
fn keys_capture_80x24() {
    let mut app = attached(80, 24);
    slash_keys(&mut app);
    for _ in 0..5 {
        tap(&mut app, "down");
    }
    tap(&mut app, "enter");
    insta::assert_snapshot!("keys_capture_80x24", screen(&app, 80, 24));
}

#[test]
fn keys_clash_80x24() {
    let mut app = attached(80, 24);
    slash_keys(&mut app);
    tap(&mut app, "enter");
    tap(&mut app, "ctrl+o");
    insta::assert_snapshot!("keys_clash_80x24", screen(&app, 80, 24));
}

#[test]
fn keys_failed_save_80x24() {
    use std::sync::Arc;
    let fake = Arc::new(crate::configure_fake::Fake::new(Vec::new()));
    if let Ok(mut refuse) = fake.refuse.lock() {
        *refuse = Some("disk full".to_owned());
    }
    let mut app = attached(80, 24);
    app.set_configure(fake as Arc<dyn crate::Configure>);
    slash_keys(&mut app);
    for _ in 0..5 {
        tap(&mut app, "down");
    }
    tap(&mut app, "enter");
    tap(&mut app, "ctrl+t");
    insta::assert_snapshot!("keys_failed_save_80x24", screen(&app, 80, 24));
}

/// Attached wide, the screen wraps at the conversation column, not
/// the screen: at 160 by 40 the column is 102 wide, so the
/// delete_word keys wrap inside the column's 21-wide keys instead of
/// standing whole as at 160 wide.
#[test]
fn keys_attached_160x40_wraps_at_the_column_width() {
    let mut app = attached_sized(160, 40);
    assert_eq!(app.column_width(), 102);
    // The columns at the column width differ from the screen width's:
    // natural widths stand at 160, the share runs at 102.
    assert_eq!(super::columns(app.keys(), 102), (21, 20, 53));
    assert_eq!(super::columns(app.keys(), 160), (34, 20, 91));
    slash_keys(&mut app);
    let rows: Vec<String> = screen(&app, 160, 40).lines().map(str::to_owned).collect();
    let at = rows
        .iter()
        .position(|row| row.contains("⌥Backspace,") && !row.contains("Ctrl+W"))
        .expect("a row wrapping the delete_word keys");
    assert!(
        rows[at.saturating_add(1)].contains("Ctrl+Backspace,")
            && rows[at.saturating_add(2)].contains("Ctrl+W"),
        "the continuation shows the wrapped keys: {:?}",
        rows
    );
}

#[test]
fn the_footer_esc_and_display_lines_have_targets() {
    // Home draws the swapped view over the whole area, tall enough
    // for every wrapped line to show: the draw clips to the area.
    let mut app = home(80, 60);
    slash_keys(&mut app);
    let targets = drawn(&app, 80, 60);
    let esc = targets
        .iter()
        .find(|target| target.id == TargetId::View(Spot::Esc))
        .expect("the footer's Esc close action is clickable");
    assert_eq!(esc.rect, Rect::new(71, 59, 9, 1));
    assert!(
        targets
            .iter()
            .all(|target| target.id != TargetId::View(Spot::Close)),
        "{targets:?}"
    );
    // Every display line of every wrapped action takes a target, not
    // one per action (`docs/tui.md`, "Bindings").
    let grown = crate::rebind::heights(app.keys(), 80);
    let frame = app.keys_frame(60).expect("the screen is open");
    let shown = crate::swapped::rows_height(&frame, 60);
    let total: usize = grown.iter().sum();
    let rows = targets
        .iter()
        .filter(|target| matches!(target.id, TargetId::View(Spot::Row(_))))
        .count();
    assert_eq!(rows, total.min(shown), "{targets:?}");
}

#[test]
fn the_cursor_hides_while_the_screen_is_open() {
    let area = Rect::new(0, 0, 80, 24);
    let mut app = attached(80, 24);
    slash_keys(&mut app);
    assert_eq!(crate::view::cursor(&app, area), None);
    let mut app = home(80, 24);
    slash_keys(&mut app);
    assert_eq!(crate::view::cursor(&app, area), None);
}

#[test]
fn browse_footer_names_paging_and_both_unbind_keys() {
    let mut app = home(80, 24);
    slash_keys(&mut app);
    let frame = app.keys_frame(24).expect("the screen is open");
    assert_eq!(
        frame.footer,
        "↑↓/PgUp/PgDn move · Enter rebind · r reset · Delete/Backspace unbind · Esc close"
    );
    // `docs/tui.md`, "Swapped views": every swapped view footer ends with Esc.
    assert!(frame.footer.ends_with("Esc close"));
}

#[test]
fn esc_actions_keep_their_transition_and_exact_footer_target() {
    let mut browse = home(80, 60);
    slash_keys(&mut browse);
    let text = screen(&browse, 80, 60);
    assert_esc_target(&text, &drawn(&browse, 80, 60), "Esc close");

    let mut capture = home(80, 60);
    slash_keys(&mut capture);
    for _ in 0..5 {
        tap(&mut capture, "down");
    }
    tap(&mut capture, "enter");
    let text = screen(&capture, 80, 60);
    assert!(text.contains("Press the key for"), "{text}");
    assert_esc_target(&text, &drawn(&capture, 80, 60), "Esc cancel");
    tap(&mut capture, "esc");
    assert!(capture.keys_screen_open());
    let text = screen(&capture, 80, 60);
    assert_esc_target(&text, &drawn(&capture, 80, 60), "Esc close");
    tap(&mut capture, "esc");
    assert!(!capture.keys_screen_open());

    let mut clash = home(80, 60);
    slash_keys(&mut clash);
    tap(&mut clash, "enter");
    tap(&mut clash, "ctrl+o");
    let text = screen(&clash, 80, 60);
    assert!(text.contains("Enter swap"), "{text}");
    assert_esc_target(&text, &drawn(&clash, 80, 60), "Esc cancel");
    tap(&mut clash, "esc");
    assert!(clash.keys_screen_open());
    let text = screen(&clash, 80, 60);
    assert_esc_target(&text, &drawn(&clash, 80, 60), "Esc close");
}

#[test]
fn a_footer_esc_click_closes_the_screen() {
    let mut app = attached(80, 24);
    slash_keys(&mut app);
    assert_eq!(app.on_click(TargetId::View(Spot::Esc)), Effect::None);
    assert!(!app.keys_screen_open());
}

#[test]
fn home_80x24_wraps_delete_session_and_down_focuses_recall_prompt() {
    let mut app = home(80, 24);
    slash_keys(&mut app);
    for _ in 0..7 {
        tap(&mut app, "down");
    }
    let rows: Vec<String> = screen(&app, 80, 24).lines().map(str::to_owned).collect();
    // The delete_session row shows Delete, Shift+Backspace in full
    // across two display lines: the first ends its keys cell with the
    // comma, the second starts it with Shift+Backspace
    // (`docs/tui.md`, "Bindings").
    let at = rows
        .iter()
        .position(|row| row.contains("Delete,"))
        .expect("a row showing the delete_session keys");
    assert!(
        !rows[at].contains("Shift+Backspace"),
        "the first wrapped line ends at the comma: {}",
        rows[at]
    );
    assert!(
        rows[at.saturating_add(1)].contains("Shift+Backspace"),
        "the second wrapped line shows Shift+Backspace: {:?}",
        rows
    );
    // One down-arrow from it focuses the next action, interrupt_turn,
    // a second the inserted archive_session, and a third recall_prompt.
    tap(&mut app, "down");
    let rows: Vec<String> = screen(&app, 80, 24).lines().map(str::to_owned).collect();
    assert!(
        rows.iter()
            .any(|row| row.trim_start().starts_with("›") && row.contains("interrupt_turn")),
        "interrupt_turn focused after one down: {:?}",
        rows
    );
    tap(&mut app, "down");
    let rows: Vec<String> = screen(&app, 80, 24).lines().map(str::to_owned).collect();
    assert!(
        rows.iter()
            .any(|row| row.trim_start().starts_with("›") && row.contains("archive_session")),
        "archive_session focused after two downs: {:?}",
        rows
    );
    tap(&mut app, "down");
    let rows: Vec<String> = screen(&app, 80, 24).lines().map(str::to_owned).collect();
    assert!(
        rows.iter().any(|row| row.trim_start().starts_with("›")
            && row.contains("recall_prompt")
            && row.contains("Recall an earlier")),
        "recall_prompt focused after three downs: {:?}",
        rows
    );
    insta::assert_snapshot!("keys_home_80x24_wrapped_focus", screen(&app, 80, 24));
}

#[test]
fn the_screen_draws_first_on_home_and_attached() {
    let mut app = home(80, 24);
    slash_keys(&mut app);
    let rows: Vec<String> = screen(&app, 80, 24).lines().map(str::to_owned).collect();
    assert!(rows.iter().any(|row| row.starts_with(" Keys")), "{rows:?}");
    let mut app = attached(80, 24);
    slash_keys(&mut app);
    let rows: Vec<String> = screen(&app, 80, 24).lines().map(str::to_owned).collect();
    // Attached, the grip takes column 0, so the view starts one in.
    assert!(rows.iter().any(|row| row.starts_with("  Keys")), "{rows:?}");
}
