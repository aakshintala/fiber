//! Tests for `/logout`'s wheel window (`logout_view.rs`): the wheel
//! shifts the provider list three rows a step, keeping the focus while
//! it shows, and the confirm takes no wheel.

use super::Logout;
use crate::configure::{LoginKind, LoginTarget};
use crate::configure_fake::Fake;
use crate::keys::Key;
use crate::settings_view::{Act, Ctx};
use crate::swapped::Spot;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use std::path::Path;

/// Thirty key providers: enough rows that the window moves three and
/// the focus stays on screen.
fn many_targets() -> Vec<LoginTarget> {
    (0..30)
        .map(|at| LoginTarget {
            name: format!("p{at:02}"),
            kind: LoginKind::Key,
            label: None,
        })
        .collect()
}

/// A seam answering `targets`.
fn fake_with(targets: Vec<LoginTarget>) -> Fake {
    let fake = Fake::new(Vec::new());
    if let Ok(mut held) = fake.logout.lock() {
        *held = Ok(targets
            .into_iter()
            .enumerate()
            .map(|(at, target)| crate::configure::LogoutRow::Provider {
                name: target.name,
                label: format!("l{at:02}"),
                default: at == 0,
                deletable: true,
                origin: None,
                siblings: Vec::new(),
            })
            .collect());
    }
    fake
}

/// A call's context over `fake`, `height` rows tall, in `/w`.
fn ctx_h(fake: &Fake, height: usize) -> Ctx<'_> {
    Ctx {
        seam: fake,
        workspace: Path::new("/w"),
        canonical_workspace: None,
        home: None,
        widgets: Vec::new(),
        height,
        width: 80,
        usage: None,
    }
}

/// The wheel over the rows shifts the window three rows and keeps a
/// focus still on screen: five Downs put it mid-window, so one step
/// down moves the window three rows under it (`docs/tui.md`, "Swapped views").
#[test]
fn wheel_keeps_a_visible_focus_and_shifts_the_window_three() {
    let fake = fake_with(many_targets());
    let context = ctx_h(&fake, 24);
    let mut logout = Logout::open(&context);
    assert_eq!(logout.list.selected, 1);
    for _ in 0..5 {
        logout.key(&Key::Down, &context);
    }
    assert_eq!(logout.list.selected, 6);
    assert_eq!(logout.list.top, 0);
    assert!(matches!(logout.wheel(false, &context), Act::Stay));
    assert_eq!(logout.list.top, 3);
    assert_eq!(
        logout.list.selected, 6,
        "a focus still on screen stays where it was"
    );
}

/// The wheel clamps a focus that leaves the window to the nearest
/// shown target row: from the top row, one step down moves the window
/// three rows and the focus to its first row.
/// (`docs/tui.md`, "Swapped views").
#[test]
fn wheel_clamps_a_leaving_focus_to_the_window() {
    let fake = fake_with(many_targets());
    let context = ctx_h(&fake, 24);
    let mut logout = Logout::open(&context);
    assert_eq!(logout.list.selected, 1);
    assert!(matches!(logout.wheel(false, &context), Act::Stay));
    assert_eq!(logout.list.top, 3);
    assert_eq!(
        logout.list.selected, 3,
        "the focus clamps to the nearest shown target row"
    );
}

#[test]
// Up/Down wrap past either end (`docs/tui.md`, "Swapped views").
fn arrows_wrap_between_target_rows() {
    let fake = fake_with(many_targets());
    let context = ctx_h(&fake, 24);
    let mut logout = Logout::open(&context);
    logout.key(&Key::Up, &context);
    assert_eq!(
        logout.list.selected, 30,
        "Up from the first target wraps to last"
    );
    logout.key(&Key::Down, &context);
    assert_eq!(
        logout.list.selected, 1,
        "Down from the last target wraps to first"
    );
}

/// Ordinary arrow keys still move one target after wheel movement, and
/// the wheeled top survives while both targets remain visible.
#[test]
fn keyboard_navigation_after_wheel_keeps_its_one_target_step() {
    let fake = fake_with(many_targets());
    let context = ctx_h(&fake, 24);
    let mut logout = Logout::open(&context);
    logout.wheel(false, &context);
    assert_eq!((logout.list.top, logout.list.selected), (3, 3));
    logout.key(&Key::Down, &context);
    assert_eq!((logout.list.top, logout.list.selected), (3, 4));
    logout.key(&Key::Up, &context);
    assert_eq!((logout.list.top, logout.list.selected), (3, 3));
}

/// The wheel up from the top row moves nothing, and the confirm takes
/// no wheel: Enter asks, and the wheel over it changes nothing
/// (`docs/tui.md`, "Swapped views").
#[test]
fn wheel_up_at_the_top_and_over_the_confirm_moves_nothing() {
    let fake = fake_with(many_targets());
    let context = ctx_h(&fake, 24);
    let mut logout = Logout::open(&context);
    assert!(matches!(logout.wheel(true, &context), Act::Stay));
    assert_eq!((logout.list.top, logout.list.selected), (0, 1));
    for _ in 0..3 {
        logout.key(&Key::Down, &context);
    }
    assert_eq!(logout.list.selected, 4);
    assert!(matches!(logout.key(&Key::Enter, &context), Act::Stay));
    assert!(matches!(logout.wheel(false, &context), Act::Stay));
    assert!(matches!(logout.wheel(true, &context), Act::Stay));
    assert_eq!(
        logout.list.selected, 4,
        "the wheel over the confirm keeps the confirmed row"
    );
}

/// The wheel after keyboard focus leaves the stored window steps three
/// rows from what is visible, not the stale stored top (`docs/tui.md`, "Swapped views").
#[test]
fn wheel_after_keyboard_outside_the_window_steps_from_what_is_visible() {
    let fake = fake_with(many_targets());
    let context = ctx_h(&fake, 12);
    let mut logout = Logout::open(&context);
    for _ in 0..15 {
        logout.key(&Key::Down, &context);
    }
    let (stored, selected) = (logout.list.top, logout.list.selected);
    assert_eq!(stored, 0, "the keys never move the stored top");
    let footer = crate::login_logout_view::list_footer_for_width(false, 80);
    let shown = super::shared_shown_body_rows(super::area_from_size(12, 80), "Log out", &footer);
    let rows = logout.body_len(80);
    let end = rows.saturating_sub(shown);
    let low = selected.saturating_add(1).saturating_sub(shown);
    let rendered = stored.clamp(low, selected).min(end);
    assert_ne!(rendered, stored, "the focus left the stored window");
    assert!(matches!(logout.wheel(false, &context), Act::Stay));
    assert_eq!(
        logout.list.top,
        rendered.saturating_add(3).min(end),
        "one step down moves three rows from what was visible"
    );
}

/// The body length counts wrapped status rows, and a short draw clips
/// safely (`docs/tui.md`, "Swapped views").
#[test]
fn body_len_counts_wrapped_status_and_short_draw_clips() {
    let fake = fake_with(many_targets());
    let context = ctx_h(&fake, 24);
    let mut logout = Logout::open(&context);
    let plain = logout.body_len(80);
    logout.said = vec!["x".repeat(200)];
    let wrapped = logout.body_len(80);
    assert!(
        wrapped > plain + 1,
        "a wrapped status adds rows: {plain} vs {wrapped}"
    );
    logout.said.clear();
    assert_eq!(logout.body_len(80), plain, "clearing restores the count");
    let area = Rect::new(0, 0, 80, 2);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    let _ = logout.draw(area, &mut buf, &mut targets);
}

#[test]
fn the_wrapped_list_footer_keeps_a_focused_row_in_the_body_window() {
    let fake = fake_with(many_targets());
    let mut context = ctx_h(&fake, 12);
    context.width = 26;
    let mut logout = Logout::open(&context);
    logout.list.selected = 3;
    let area = Rect::new(0, 0, 26, 12);
    let footer = crate::login_logout_view::list_footer_for_view(false, area.width);

    let mut screen = Buffer::empty(area);
    let _ = logout.draw(area, &mut screen, &mut Vec::new());
    let shown = crate::view::text(&screen);
    crate::login_logout_view::assert_wrapped_footer_rows(
        &footer,
        area,
        &shown,
        &["p00", "p01", "p02"],
        "p03",
        &["↑↓ move/PgUp/PgDn page", "Enter/Space, Esc close"],
    );
}

#[test]
fn the_wrapped_confirm_footer_keeps_its_body_rows() {
    let fake = Fake::new(Vec::new());
    if let Ok(mut rows) = fake.logout.lock() {
        *rows = Ok(vec![crate::configure::LogoutRow::Provider {
            name: "codex".to_owned(),
            label: "default".to_owned(),
            default: false,
            deletable: true,
            origin: None,
            siblings: (1..=8).map(|at| format!("provider-{at:02}")).collect(),
        }]);
    }
    let mut context = ctx_h(&fake, 12);
    context.width = 26;
    let mut logout = Logout::open(&context);
    assert!(matches!(logout.key(&Key::Enter, &context), Act::Stay));
    let area = Rect::new(0, 0, 26, 12);
    let footer = crate::view::overlay::legend(&[("Enter", "confirm"), ("Esc", "back")]);

    let mut screen = Buffer::empty(area);
    let _ = logout.draw(area, &mut screen, &mut Vec::new());
    let shown = crate::view::text(&screen);
    crate::login_logout_view::assert_wrapped_footer_rows(
        &footer,
        area,
        &shown,
        &["Delete codex/default?", "Also used by:", "provider-01"],
        "provider-08",
        &["Enter confirm", "Esc back"],
    );
}

/// Space and clicking a deletable row start the Enter confirmation; its
/// rowless panel still accepts Enter or Esc only (`docs/tui.md`, "Swapped views").
#[test]
fn space_and_click_on_deletable_rows_open_the_enter_confirmation() {
    let fake = fake_with(many_targets());
    let context = ctx_h(&fake, 24);
    let mut by_space = Logout::open(&context);
    assert!(matches!(by_space.key(&Key::Char(' '), &context), Act::Stay));
    assert!(matches!(by_space.mode, super::Mode::Confirm { .. }));
    let area = Rect::new(0, 0, 80, 24);
    let mut screen = Buffer::empty(area);
    let _ = by_space.draw(area, &mut screen, &mut Vec::new());
    let text = crate::view::text(&screen);
    assert!(text.contains("Delete p00/l00?"), "{text}");
    assert!(matches!(by_space.key(&Key::Char(' '), &context), Act::Stay));
    assert!(matches!(by_space.mode, super::Mode::Confirm { .. }));
    assert!(fake.deletes.lock().expect("deletes").is_empty());
    assert!(matches!(by_space.key(&Key::Esc, &context), Act::Stay));
    assert!(matches!(by_space.mode, super::Mode::Rows));
    assert!(fake.deletes.lock().expect("deletes").is_empty());

    let fake = fake_with(many_targets());
    let context = ctx_h(&fake, 24);
    let mut by_click = Logout::open(&context);
    let selected = by_click.list.selected;
    assert!(matches!(
        by_click.click(Spot::Row(selected), &context),
        Act::Stay
    ));
    assert!(matches!(by_click.mode, super::Mode::Confirm { target: 0 }));
    let mut screen = Buffer::empty(area);
    let _ = by_click.draw(area, &mut screen, &mut Vec::new());
    let text = crate::view::text(&screen);
    assert!(text.contains("Delete p00/l00?"), "{text}");
}

/// A dim row is not an action target, whether focused by key or clicked.
#[test]
fn space_and_click_on_a_dim_row_do_nothing() {
    let fake = Fake::new(Vec::new());
    if let Ok(mut rows) = fake.logout.lock() {
        *rows = Ok(vec![
            crate::configure::LogoutRow::Provider {
                name: "env".to_owned(),
                label: "default".to_owned(),
                default: true,
                deletable: false,
                origin: Some("environment".to_owned()),
                siblings: Vec::new(),
            },
            crate::configure::LogoutRow::Provider {
                name: "stored".to_owned(),
                label: "default".to_owned(),
                default: false,
                deletable: true,
                origin: None,
                siblings: Vec::new(),
            },
        ]);
    }
    let context = ctx_h(&fake, 24);
    let mut logout = Logout::open(&context);
    let dim = logout
        .list
        .items
        .iter()
        .position(|item| *item == crate::login_logout_view::Item::Target(0))
        .expect("dim row");
    logout.list.selected = dim;
    assert!(matches!(logout.key(&Key::Char(' '), &context), Act::Stay));
    assert!(matches!(logout.mode, super::Mode::Rows));
    assert!(matches!(logout.click(Spot::Row(dim), &context), Act::Stay));
    assert!(matches!(logout.mode, super::Mode::Rows));
    assert!(fake.deletes.lock().expect("deletes").is_empty());

    // The row index in Item::Target(1) is not the item's displayed index.
    // Space must still open confirmation for the focused deletable row.
    logout.list.selected = logout
        .list
        .items
        .iter()
        .position(|item| *item == crate::login_logout_view::Item::Target(1))
        .expect("deletable row");
    assert_ne!(logout.list.selected, 1);
    assert!(matches!(logout.key(&Key::Char(' '), &context), Act::Stay));
    assert!(matches!(logout.mode, super::Mode::Confirm { target: 1 }));
    assert!(fake.deletes.lock().expect("deletes").is_empty());
}

/// Confirming a deletion redraws the list from the rows returned by the re-list.
#[test]
fn confirmed_delete_draws_only_the_relisted_rows() {
    let fake = fake_with(vec![
        LoginTarget {
            name: "removed".to_owned(),
            kind: LoginKind::Key,
            label: None,
        },
        LoginTarget {
            name: "remaining".to_owned(),
            kind: LoginKind::Key,
            label: None,
        },
    ]);
    let context = ctx_h(&fake, 24);
    let mut logout = Logout::open(&context);
    assert!(matches!(logout.key(&Key::Enter, &context), Act::Stay));

    let remaining = fake_with(vec![LoginTarget {
        name: "remaining".to_owned(),
        kind: LoginKind::Key,
        label: None,
    }]);
    *fake.logout.lock().expect("logout rows") =
        remaining.logout.lock().expect("remaining rows").clone();
    assert!(matches!(logout.key(&Key::Enter, &context), Act::Stay));

    let area = Rect::new(0, 0, 80, 24);
    let mut actual = Buffer::empty(area);
    let _ = logout.draw(area, &mut actual, &mut Vec::new());

    let mut expected = Logout::open(&ctx_h(
        &fake_with(vec![LoginTarget {
            name: "remaining".to_owned(),
            kind: LoginKind::Key,
            label: None,
        }]),
        24,
    ));
    expected.said = logout.said.clone();
    let mut expected_buf = Buffer::empty(area);
    let _ = expected.draw(area, &mut expected_buf, &mut Vec::new());

    assert_eq!(actual, expected_buf, "the complete relisted screen");
}

#[test]
fn logout_list_footer_names_every_handled_key_in_each_state() {
    use crate::mouse::TargetId;

    let target = LoginTarget {
        name: "acme".to_owned(),
        kind: LoginKind::Key,
        label: None,
    };
    let fake = fake_with(vec![target]);
    let context = ctx_h(&fake, 24);
    let mut logout = Logout::open(&context);
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    let _ = logout.draw(area, &mut buf, &mut targets);
    let list = crate::view::text(&buf);
    assert!(
        list.contains("↑↓ move · PgUp/PgDn page · Enter delete · Space delete · Esc close"),
        "{list}"
    );
    assert!(
        targets
            .iter()
            .any(|target| target.id == TargetId::View(Spot::Esc))
    );

    assert!(matches!(logout.key(&Key::Enter, &context), Act::Stay));
    let mut buf = Buffer::empty(area);
    let _ = logout.draw(area, &mut buf, &mut Vec::new());
    let confirm = crate::view::text(&buf);
    assert!(confirm.contains("Enter confirm · Esc back"), "{confirm}");
}

#[test]
fn logout_body_target_covers_only_the_drawn_action_text_and_esc_label() {
    use crate::mouse::TargetId;

    let fake = fake_with(vec![LoginTarget {
        name: "acme".to_owned(),
        kind: LoginKind::Key,
        label: None,
    }]);
    let context = ctx_h(&fake, 24);
    let logout = Logout::open(&context);
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    let _ = logout.draw(area, &mut buf, &mut targets);
    let text_at = |rect: Rect| {
        (rect.x..rect.right())
            .map(|x| buf[(x, rect.y)].symbol())
            .collect::<String>()
    };

    let body = targets
        .iter()
        .find(|target| target.id == TargetId::View(Spot::Row(1)))
        .expect("the provider action target");
    assert_eq!(text_at(body.rect), "acme l00 (default)");
    let esc = targets
        .iter()
        .find(|target| target.id == TargetId::View(Spot::Esc))
        .expect("the list's Esc action is clickable");
    assert_eq!(text_at(esc.rect), "Esc close");
    assert_eq!(
        targets
            .iter()
            .filter(|target| target.rect.y == esc.rect.y)
            .map(|target| target.id)
            .collect::<Vec<_>>(),
        [TargetId::View(Spot::Esc)]
    );
}
