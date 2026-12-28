//! The hooks install offer's drawing: the title, the dim sorted names
//! line, the choices with Enter's focused, and their clicks.

use super::draw;
use crate::app::testkit::row_text;
use crate::app::{App, Effect};
use crate::configure::Configure;
use crate::configure_fake::Fake;
use crate::keys::{Button, Key, Mouse, MouseKind};
use crate::link::Line;
use crate::mouse::{Pointer, TargetId};
use contract::HubEventKind;
use contract::clock::Clock;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use std::path::PathBuf;
use std::sync::Arc;

/// The hub's missing-hooks refusal: the only one that opens the offer.
const MISSING: &str =
    "The `hooks` extension is not installed. Run `fiber extension install hooks`.";

/// An app on home at `width` by `height` with the fake seam.
fn home(width: u16, height: u16) -> (App, Arc<Fake>) {
    let seam = Arc::new(Fake::new(Vec::new()));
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
    });
    app.set_size(width, height);
    app.set_configure(Arc::clone(&seam) as Arc<dyn Configure>);
    app.on_line(Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }));
    (app, seam)
}

/// Types `text`, then Enter: the one sent start.
fn enter(app: &mut App, text: &str) {
    let now = fakes::clock::FakeClock::new().now();
    for ch in text.chars() {
        let _ = app.on_key(Key::Char(ch), now);
    }
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, now) else {
        panic!("Enter sends the start");
    };
    assert_eq!(sents.len(), 1);
}

/// Refuses the sent start for missing hooks and answers the names
/// query with `names`: the drawn offer's names.
fn offer(app: &mut App, names: Vec<String>) {
    let id = app
        .outbox
        .pending
        .keys()
        .next()
        .cloned()
        .expect("the start waits");
    let refused = Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: [
            ("command_id".to_owned(), serde_json::Value::String(id)),
            (
                "code".to_owned(),
                serde_json::Value::String("extension_missing".to_owned()),
            ),
            (
                "message".to_owned(),
                serde_json::Value::String(MISSING.to_owned()),
            ),
        ]
        .into_iter()
        .collect(),
    });
    assert!(app.on_line(refused).is_empty());
    let ticket = match app.take_hooks_job().expect("the query waits") {
        crate::install_worker::HooksJob::Query(query) => query.ticket,
        crate::install_worker::HooksJob::Install(_) => panic!("the refusal queues names"),
    };
    app.on_hooks_offer_names(ticket, Ok(names));
    assert!(app.hooks_offer_open());
}

#[test]
fn only_the_exact_missing_hooks_refusal_matches() {
    assert!(App::is_missing_hooks_refusal(
        &contract::ErrorCode::ExtensionMissing,
        MISSING
    ));
    assert!(!App::is_missing_hooks_refusal(
        &contract::ErrorCode::IoFailed,
        MISSING
    ));
    assert!(!App::is_missing_hooks_refusal(
        &contract::ErrorCode::ExtensionMissing,
        "The `hooks` extension is not installed."
    ));
}

/// The offer shows its title, its sorted sanitized names, both choices
/// and what the mouse does.
#[test]
fn offer_names_the_sorted_blocking_hooks() {
    let (mut app, _) = home(80, 24);
    enter(&mut app, "hi");
    offer(
        &mut app,
        vec!["zeta".to_owned(), "a\tb".to_owned(), "c\nd".to_owned()],
    );
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    draw(&app, area, &mut buf, &mut Vec::new());
    let shown = crate::view::text(&buf);
    assert!(shown.contains("Install hooks?"), "{shown}");
    assert!(
        shown.contains("Configuration declares blocking hooks: a b, c d, zeta."),
        "{shown}"
    );
    assert!(shown.contains("install and start"), "{shown}");
    assert!(shown.contains("cancel"), "{shown}");
    assert!(shown.contains("click a choice"), "{shown}");
    // The names line stays dim.
    let y = (0..24)
        .find(|y| row_text(&buf, *y).contains("blocking hooks:"))
        .expect("the names line draws");
    assert!(
        (0..80)
            .filter(|x| buf[(*x, y)].symbol() != " ")
            .all(|x| buf[(x, y)].modifier.contains(Modifier::DIM)),
        "{}",
        row_text(&buf, y)
    );
}

/// Enter is the focused choice: accented and bold, with Esc left dim.
#[test]
fn enter_is_the_single_focused_choice() {
    let (mut app, _) = home(80, 24);
    enter(&mut app, "hi");
    offer(&mut app, vec!["fmt".to_owned()]);
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    draw(&app, area, &mut buf, &mut Vec::new());
    let mut focused = 0;
    for y in 0..24 {
        let row = row_text(&buf, y);
        if row.contains("› Enter") {
            focused += 1;
            assert!(row.contains("install and start"), "{row}");
            let arrow = (0..80)
                .find(|x| buf[(*x, y)].symbol() == "›")
                .expect("the focused marker");
            for x in arrow..arrow.saturating_add(26) {
                assert_eq!(buf[(x, y)].bg, crate::theme::Role::Accent.color(), "{row}");
                assert!(buf[(x, y)].modifier.contains(Modifier::BOLD), "{row}");
            }
        }
        if row.contains("Esc") && row.contains("cancel") {
            let at = row.find("cancel").expect("the cancel label");
            let start = u16::try_from(crate::format::width(&row[..at])).unwrap_or(u16::MAX);
            assert!(
                (start..start.saturating_add(6))
                    .all(|x| buf[(x, y)].modifier.contains(Modifier::DIM)),
                "{row}"
            );
        }
    }
    assert_eq!(focused, 1);
}

/// With the names still on the worker the offer draws nothing.
#[test]
fn the_offer_draws_nothing_while_the_query_runs() {
    let (mut app, _) = home(80, 24);
    enter(&mut app, "hi");
    let id = app
        .outbox
        .pending
        .keys()
        .next()
        .cloned()
        .expect("the start waits");
    app.on_line(Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: [
            ("command_id".to_owned(), serde_json::Value::String(id)),
            (
                "code".to_owned(),
                serde_json::Value::String("extension_missing".to_owned()),
            ),
            (
                "message".to_owned(),
                serde_json::Value::String(MISSING.to_owned()),
            ),
        ]
        .into_iter()
        .collect(),
    }));
    assert!(app.hooks_offer_open(), "the query runs");
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    let slab = draw(&app, area, &mut buf, &mut Vec::new());
    assert!(slab.is_empty());
    assert!(!crate::view::text(&buf).contains("Install hooks?"));
}

/// Every frame cell outside the choices and the ✕ swallows its click:
/// the draw lays one slab-wide question target under the frame's own
/// targets, so background clicks never reach the rows beneath.
#[test]
fn the_frame_background_swallows_clicks() {
    let (mut app, _) = home(80, 24);
    enter(&mut app, "hi");
    offer(&mut app, vec!["fmt".to_owned()]);
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    let slab = draw(&app, area, &mut buf, &mut targets);
    assert!(!slab.is_empty(), "the offer draws its frame");
    let swallowed = targets
        .iter()
        .find(|target| target.id == TargetId::Home(crate::home::Spot::Question))
        .copied()
        .unwrap_or_else(|| panic!("the frame background swallows clicks"));
    assert_eq!(swallowed.rect, slab);
    // A background cell of the frame hits the swallower, not a choice.
    let over = |col: u16, row: u16| {
        targets.iter().any(|target| {
            target
                .rect
                .contains(ratatui::layout::Position::new(col, row))
                && !matches!(target.id, TargetId::Home(crate::home::Spot::Question))
        })
    };
    let background = (slab.y..slab.bottom())
        .flat_map(|row| (slab.x..slab.right()).map(move |col| (col, row)))
        .find(|(col, row)| !over(*col, *row))
        .expect("the frame has a background cell");
    assert_eq!(
        crate::mouse::hit(&targets, background.0, background.1),
        Some(TargetId::Home(crate::home::Spot::Question))
    );
}

/// Clicking the drawn install choice commits the install; clicking the
/// drawn cancel choice cancels.
#[test]
fn offer_choice_clicks_use_the_drawn_screen_targets() {
    for install in [true, false] {
        let (mut app, _) = home(80, 24);
        enter(&mut app, "hi");
        offer(&mut app, vec!["fmt".to_owned()]);
        let area = Rect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        let mut targets = Vec::new();
        draw(&app, area, &mut buf, &mut targets);
        let want = if install {
            crate::home::HooksChoice::Install
        } else {
            crate::home::HooksChoice::Cancel
        };
        let target = targets
            .iter()
            .find(|target| target.id == TargetId::Home(crate::home::Spot::HooksOffer(want)))
            .copied()
            .unwrap_or_else(|| panic!("the drawn choice has a target"));
        let mouse = Mouse {
            kind: MouseKind::Press(Button::Left),
            col: target.rect.x + target.rect.width / 2,
            row: target.rect.y + target.rect.height / 2,
        };
        let mut pointer = Pointer::default();
        let now = fakes::clock::FakeClock::new().now();
        assert_eq!(
            app.on_mouse(&mouse, &targets, &mut pointer, true, now),
            Effect::None
        );
        assert_eq!(
            app.on_mouse(
                &Mouse {
                    kind: MouseKind::Release,
                    ..mouse
                },
                &targets,
                &mut pointer,
                true,
                now,
            ),
            Effect::None
        );
        if install {
            assert!(app.take_hooks_job().is_some(), "the install commits");
            assert!(app.hooks_offer_open(), "the offer waits on the install");
        } else {
            assert!(!app.hooks_offer_open(), "the cancel closes the offer");
        }
    }
}

#[test]
fn long_hook_names_scroll_while_the_choices_and_footer_stay_visible() {
    let (mut app, _) = home(80, 24);
    enter(&mut app, "hi");
    let long = format!("FIRST-HOOK {} LAST-HOOK", "hook-name ".repeat(400));
    offer(&mut app, vec![long]);

    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    draw(&app, area, &mut buf, &mut Vec::new());
    let top = crate::view::text(&buf);
    assert!(top.contains("Install hooks?"), "{top}");
    assert!(top.contains("FIRST-HOOK"), "{top}");
    assert!(top.contains("PgUp/PgDn page"), "{top}");
    assert!(!top.contains("LAST-HOOK"), "{top}");

    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let slab = app
        .frames()
        .slab_of(crate::app::Surface::HooksOffer)
        .expect("the offer frame is noted");
    app.on_wheel(&Mouse {
        kind: MouseKind::WheelDown,
        col: slab.x.saturating_add(slab.width / 2),
        row: slab.y.saturating_add(slab.height / 2),
    });
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let wheeled = crate::view::text(&buf);
    assert!(!wheeled.contains("FIRST-HOOK"), "{wheeled}");
    assert!(wheeled.contains("Install hooks?"), "{wheeled}");
    assert!(wheeled.contains("Esc"), "{wheeled}");
    assert!(!wheeled.contains("↑↓ scroll"), "{wheeled}");

    for _ in 0..40 {
        assert_eq!(
            app.on_key(Key::PageDown, fakes::clock::FakeClock::new().now()),
            Effect::None
        );
    }
    let mut buf = Buffer::empty(area);
    draw(&app, area, &mut buf, &mut Vec::new());
    let bottom = crate::view::text(&buf);
    assert!(bottom.contains("LAST-HOOK"), "{bottom}");
    assert!(bottom.contains("Enter"), "{bottom}");
    assert!(bottom.contains("Esc"), "{bottom}");
    assert!(bottom.contains("Install hooks?"), "{bottom}");
}

#[test]
fn wrapped_choice_footer_restores_both_click_targets() {
    let (mut app, _) = home(40, 24);
    enter(&mut app, "hi");
    offer(&mut app, vec!["fmt".to_owned()]);

    let area = Rect::new(0, 0, 40, 24);
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    let slab = draw(&app, area, &mut buf, &mut targets);
    assert!(!slab.is_empty());

    for choice in [
        crate::home::HooksChoice::Install,
        crate::home::HooksChoice::Cancel,
    ] {
        let id = TargetId::Home(crate::home::Spot::HooksOffer(choice));
        let target = targets
            .iter()
            .find(|target| target.id == id)
            .unwrap_or_else(|| panic!("wrapped footer restores {id:?}"));
        assert!(!target.rect.is_empty());
        assert_eq!(target.rect.intersection(slab), target.rect);
    }
}

#[test]
fn the_open_offer_excludes_its_refusal_from_both_layout_counts() {
    let (mut app, _) = home(80, 24);
    enter(&mut app, "hi");
    offer(&mut app, vec!["fmt".to_owned()]);

    let below_open = app.below_rows_at(80);
    let conversation_open = app.conversation_overlay_rows(24);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Esc, now), Effect::None);
    // Home writes the refusal above the box, so no notice row repeats it.
    assert_eq!(app.below_rows_at(80), below_open);
    assert_eq!(app.conversation_overlay_rows(24), conversation_open);
}

/// The hooks refusal shows once after Esc, then hides behind the next offer.
#[test]
fn missing_hooks_line_is_only_shown_after_esc() {
    let (mut app, _) = home(80, 24);
    enter(&mut app, "hi");
    offer(&mut app, vec!["fmt".to_owned()]);
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(Key::Esc, now), Effect::None);

    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let first_decline = crate::view::text(&buf);
    assert!(!first_decline.contains("Install hooks?"), "{first_decline}");
    assert_eq!(first_decline.matches(MISSING).count(), 1, "{first_decline}");
    assert!(
        !first_decline.contains("extension_missing"),
        "{first_decline}"
    );

    // The previous refusal stays as a notice while a new start is offered;
    // the new refusal also stays as the home blocker.
    enter(&mut app, "hi");
    offer(&mut app, vec!["fmt".to_owned()]);
    assert!(
        app.home_screen()
            .is_some_and(|screen| screen.blockers.iter().any(|line| line == MISSING)),
        "the missing-hooks text remains as a home blocker"
    );
    assert!(
        app.notices().iter().any(|line| matches!(
            line,
            crate::app::NoticeLine::Notice { text, .. } if text == MISSING
        )),
        "the previous missing-hooks text remains as a notice"
    );
    let hooks_notice_id = app
        .notices()
        .iter()
        .find_map(|line| match line {
            crate::app::NoticeLine::Notice { id, text, .. } if text == MISSING => Some(*id),
            crate::app::NoticeLine::Notice { .. } | crate::app::NoticeLine::More(_) => None,
        })
        .expect("the declined refusal remains a notice");
    let nearby_notice = "Another extension is missing.";
    let second_notice = "The cache extension is missing.";
    let third_notice = "The skills extension is missing.";
    let fourth_notice = "The models extension is missing.";
    for text in [nearby_notice, second_notice, third_notice, fourth_notice] {
        app.push_notice(contract::ErrorCode::ExtensionMissing, text.to_owned());
    }

    let visible = app.notices.visible_lines(|code, text| {
        !app.hooks_offer_open() || !App::is_missing_hooks_refusal(code, text)
    });
    let visible_text: Vec<String> = visible
        .iter()
        .map(|line| match line {
            crate::app::NoticeLine::Notice { text, .. } => text.clone(),
            crate::app::NoticeLine::More(n) => format!("+{n} more"),
        })
        .collect();
    assert_eq!(
        visible_text,
        [nearby_notice, second_notice, third_notice, "+1 more"]
    );

    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let offered = crate::view::text(&buf);
    assert!(offered.contains("Install hooks?"), "{offered}");
    assert!(!offered.contains(MISSING), "{offered}");
    assert!(offered.contains(third_notice), "{offered}");
    assert!(offered.contains("+1 more"), "{offered}");

    let nearby_blockers = [
        MISSING.trim_end_matches('.').to_owned(),
        format!("{MISSING}."),
    ];
    let mut screen = app.home_screen().expect("the offer stays on home");
    screen.blockers = nearby_blockers.to_vec();
    screen.blocker_keys = vec![false; nearby_blockers.len()];
    let mut blocker_buf = Buffer::empty(area);
    crate::view::home::render(&app, &screen, area, &mut blocker_buf, None);
    let blocker_text = crate::view::text(&blocker_buf);
    for blocker in &nearby_blockers {
        assert!(blocker_text.contains(blocker), "{blocker_text}");
    }

    assert_eq!(app.on_key(Key::Esc, now), Effect::None);
    let mut buf = Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    let declined = crate::view::text(&buf);
    assert!(!declined.contains("Install hooks?"), "{declined}");
    assert_eq!(declined.matches(MISSING).count(), 1, "{declined}");
    assert!(
        !targets
            .iter()
            .any(|target| target.id == TargetId::Notice(hooks_notice_id)),
        "home's blocker line is the one copy of the refusal"
    );
}
