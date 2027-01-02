//! Extension-owned swapped-view rendering (`docs/tui.md`, "The slots").

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use serde_json::json;

use crate::app::{App, Effect};
use crate::ext::cache::{Cache, PageKey};
use crate::ext::tests::{SlotRenderer, SlotScript, raw};
use crate::ext::{Bound, FailureKind, Handle, SessionCtx, ValueInput};
use crate::mouse::{Target, TargetId};
use crate::swapped::{self, Frame, Ink, List, Spot};

const SLOT: &str = "view:inspector";

fn bound(script: SlotScript) -> (Bound, Rc<SlotRenderer>) {
    let renderer = Rc::new(SlotRenderer::filling(&[SLOT], script));
    let handle = Handle::create();
    handle.set(renderer.clone());
    let session = contract::SessionId("s_extension_view".to_owned());
    (
        Bound {
            handle,
            cache: Arc::new(Cache::default()),
            page: PageKey {
                session: session.clone(),
                index: 0,
            },
            ctx: SessionCtx {
                session_id: Some(session),
                halves: None,
            },
            flat: false,
            now: None,
        },
        renderer,
    )
}

// Extension-owned views have no built-in rows or row-count contract.
fn owned_lines(
    bound: &Bound,
    _frame: &Frame,
    slot: &str,
    input: &ValueInput,
    width: u16,
) -> Option<std::sync::Arc<Vec<crate::ext::spans::FittedLine>>> {
    bound.slot_lines(
        crate::ext::SlotDraw::Paint,
        slot,
        &crate::ext::Input::View(input.clone()),
        width,
        &|_, _| Vec::new(),
    )
}

fn input() -> ValueInput {
    ValueInput::new(json!({"flat": false}), false)
}

fn frame() -> Frame {
    Frame {
        title: "Usage".to_owned(),
        command: "/usage".to_owned(),
        rows: vec![
            vec![("built-in zero".to_owned(), None, Ink::Plain)],
            vec![(
                "built-in one".to_owned(),
                Some(Spot::Cell(1, 0)),
                Ink::Plain,
            )],
            vec![("built-in two".to_owned(), None, Ink::Plain)],
        ],
        joins: Vec::new(),
        list: List::default(),
        gutter_mark: Style::default(),
        below: vec!["below".to_owned()],
        field: None,
        footer: "footer".to_owned(),
        footer_action: false,
        split_body: None,
        title_accessory: None,
        chrome: None,
        narrow: None,
    }
}

fn replacement() -> Vec<Vec<crate::ext::RawSpan>> {
    vec![
        vec![raw("replacement zero")],
        vec![crate::ext::RawSpan {
            text: "click me".to_owned(),
            click: Some("go".to_owned()),
            ..crate::ext::RawSpan::default()
        }],
        vec![raw("replacement two")],
    ]
}

fn row(buf: &Buffer, y: u16) -> String {
    (buf.area.left()..buf.area.right())
        .map(|x| buf.cell((x, y)).map_or(" ", |cell| cell.symbol()))
        .collect()
}

fn draw(
    frame: &Frame,
    view: Option<(&[crate::ext::spans::FittedLine], &Cache)>,
    area: Rect,
) -> (Buffer, Vec<Target>) {
    let mut buf = Buffer::empty(area);
    let mut targets = Vec::new();
    swapped::render_with_view(frame, view, area, &mut buf, &mut targets);
    (buf, targets)
}

#[test]
fn owned_view_keeps_frame_chrome_targets_and_selection_text() {
    let (bound, renderer) = bound(SlotScript::Replace(replacement()));
    let frame = frame();
    let input = input();
    let area = Rect::new(0, 0, 24, 7);
    let fitted =
        owned_lines(&bound, &frame, SLOT, &input, area.width).expect("the replacement draws");
    assert_eq!(renderer.calls.borrow().len(), 1);

    let (built, _) = draw(&frame, None, area);
    let (shown, targets) = draw(&frame, Some((&fitted, &bound.cache)), area);
    for y in [0, 5, 6] {
        assert_eq!(
            row(&shown, y),
            row(&built, y),
            "frame row {y} stays built in"
        );
    }
    assert!(row(&shown, 2).contains("replacement zero"));
    assert!(row(&shown, 3).contains("click me"));
    assert!(row(&shown, 4).contains("replacement two"));
    for at in 0..3 {
        assert!(targets.iter().any(|target| {
            target.id == TargetId::View(Spot::Row(at))
                && target.rect == Rect::new(2, u16::try_from(at + 2).unwrap(), 20, 1)
        }));
    }
    assert!(
        !targets
            .iter()
            .any(|target| target.id == TargetId::View(Spot::Cell(1, 0)))
    );
    let (key, target) = targets
        .iter()
        .find_map(|target| {
            let TargetId::Extension(key) = target.id else {
                return None;
            };
            Some((key, target))
        })
        .expect("the extension click span is a target");
    assert_eq!(target.rect, Rect::new(2, 3, 8, 1));
    assert_eq!(
        bound.cache.click_target(key),
        Some(("slot-test".into(), SLOT.into(), "go".into()))
    );

    let mut app = App::new(PathBuf::from("/w"));
    app.set_size(area.width, area.height);
    let mut selected = Buffer::empty(area);
    swapped::select_frame_with_view(&app, &frame, area, &mut selected, Some(&fitted));
    let mut select = |kind, col, row| app.on_select(&crate::keys::Mouse { kind, col, row }, &[]);
    use crate::keys::{Button, MouseKind};
    assert_eq!(select(MouseKind::Press(Button::Left), 2, 2), Effect::None);
    assert_eq!(select(MouseKind::Drag(Button::Left), 23, 4), Effect::None);
    assert_eq!(
        select(MouseKind::Release, 23, 4),
        Effect::Copy("replacement\nclic\nreplacement".to_owned())
    );
}

#[test]
fn owned_views_accept_any_number_of_rows() {
    let frame = frame();
    for count in [0, 1, 5] {
        let (bound, renderer) = bound(SlotScript::Replace(vec![vec![raw("owned")]; count]));
        let fitted = owned_lines(&bound, &frame, SLOT, &input(), 24)
            .expect("owned views have no built-in row-count contract");
        assert_eq!(fitted.len(), count);
        assert_eq!(renderer.calls.borrow().len(), 1);
        assert!(bound.cache.take_failures().is_empty());
    }
}

#[test]
fn body_text_geometry_respects_area_origin_gutter_and_surface_inset() {
    let area = Rect::new(10, 3, 20, 6);
    let mut frame = frame();

    // Terminal-owned selection and gutter precede replacement body text
    // (`docs/tui.md`, "The slots").
    assert_eq!(crate::view::extension_view::body_text_x(&frame, area), 12);
    assert_eq!(crate::view::extension_view::body_width(&frame, area), 16);

    frame.list = List::gutter();
    assert_eq!(crate::view::extension_view::body_text_x(&frame, area), 14);
    assert_eq!(crate::view::extension_view::body_width(&frame, area), 14);

    frame.list = List::default().gutter_surface();
    assert_eq!(crate::view::extension_view::body_text_x(&frame, area), 14);
    assert_eq!(crate::view::extension_view::body_width(&frame, area), 14);
}

#[test]
fn scrolling_away_and_back_reuses_the_cached_replacement() {
    let (bound, renderer) = bound(SlotScript::Replace(replacement()));
    let input = input();
    let mut frame = frame();

    crate::work::take();
    let first = owned_lines(&bound, &frame, SLOT, &input, 24).expect("the replacement draws");
    assert_eq!(crate::work::take().renderer_calls, 1);
    assert_eq!(renderer.calls.borrow().len(), 1);

    frame.list.set_line_window(0, 1);
    assert!(owned_lines(&bound, &frame, SLOT, &input, 24).is_some());
    assert_eq!(crate::work::take().renderer_calls, 0);
    frame.list.set_line_window(0, 0);
    let returned =
        owned_lines(&bound, &frame, SLOT, &input, 24).expect("the cached replacement returns");
    assert_eq!(*returned, *first);
    assert_eq!(crate::work::take().renderer_calls, 0);
    assert_eq!(renderer.calls.borrow().len(), 1);
}

#[test]
fn renderer_error_leaves_only_chrome_with_one_failure_notice() {
    let (bound, renderer) = bound(SlotScript::Fail {
        kind: FailureKind::HookFailed,
        message: "view failed".to_owned(),
    });
    let mut frame = frame();
    frame.rows.clear();
    let input = input();
    let area = Rect::new(0, 0, 24, 7);

    crate::work::take();
    assert!(owned_lines(&bound, &frame, SLOT, &input, area.width).is_none());
    assert_eq!(crate::work::take().renderer_calls, 1);
    let failures = bound.cache.take_failures();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].0, SLOT);
    assert_eq!(failures[0].1.extension, "slot-test");
    let (fallback, _) = draw(&frame, None, area);
    let shown = crate::view::text(&fallback);
    assert!(shown.contains("Usage"), "the surface keeps its title");
    assert!(
        !shown.contains("built-in"),
        "an owned view has no fallback rows"
    );

    assert!(owned_lines(&bound, &frame, SLOT, &input, area.width).is_none());
    assert_eq!(crate::work::take().renderer_calls, 0);
    assert!(bound.cache.take_failures().is_empty());
    assert_eq!(renderer.calls.borrow().len(), 1);
}
