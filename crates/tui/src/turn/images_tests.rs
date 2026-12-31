//! Tests for a prompt's, a call's and a steering message's image
//! rows: kept in order, under the text at their indent.

use contract::shapes::ContentPart;

use super::{bubble_rows, call_rows, prompt_of, steer_rows};
use crate::app::Target;
use crate::image::Layout;
use crate::rows::Rows;

fn session() -> contract::SessionId {
    contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned())
}

fn text(text: &str) -> ContentPart {
    ContentPart::Text {
        text: text.to_owned(),
    }
}

fn image(path: &str) -> ContentPart {
    ContentPart::Image {
        path: path.to_owned(),
        mime_type: "image/png".to_owned(),
        width: 1280,
        height: 800,
    }
}

/// Notes every image part's path in `layout`, so rows carry targets.
fn noted(paths: &[&str]) -> Layout {
    let mut layout = Layout::default();
    for path in paths {
        layout.note(&crate::image::Part {
            session: session(),
            path: (*path).to_owned(),
            mime_type: "image/png".to_owned(),
            width: 1280,
            height: 800,
        });
    }
    layout
}

#[test]
fn a_prompt_keeps_its_images_in_order() {
    let prompt = prompt_of(
        &session(),
        &[
            text("look"),
            image("artifacts/b.png"),
            text("closer"),
            image("artifacts/a.png"),
        ],
    );
    assert_eq!(prompt.text, "lookcloser");
    assert_eq!(
        prompt
            .images
            .iter()
            .map(|part| part.path.clone())
            .collect::<Vec<_>>(),
        ["artifacts/b.png", "artifacts/a.png"]
    );
}

#[test]
fn a_steer_keeps_its_images() {
    use jiff::tz::TimeZone;
    // Through the card: the steering text draws, then each image's
    // line under it.
    let mut turn = crate::turn::Turn::new(Vec::new(), 0);
    let content = vec![text("wait"), image("artifacts/s.png")];
    turn.steer(
        crate::app::text_of(&content),
        crate::image::parts(&session(), &content),
        0,
    );
    let layout = noted(&["artifacts/s.png"]);
    let mut out = Rows::default();
    turn.rows(
        60,
        &TimeZone::UTC,
        crate::surface::Edges::BOTH,
        &layout,
        &mut out,
    );
    let (rows, _) = out.into_parts();
    let shown: Vec<String> = rows.into_iter().map(|(line, _)| line.to_string()).collect();
    assert!(shown.iter().any(|line| line.contains("wait")));
    assert!(shown.contains(&" ▣ s.png · 1280×800".to_owned()));
}

#[test]
fn bubble_rows_put_each_image_line_under_the_text_right_aligned() {
    use ratatui::layout::Alignment;
    let prompt = prompt_of(&session(), &[text("look"), image("artifacts/b.png")]);
    let layout = noted(&["artifacts/b.png"]);
    let mut out = Rows::default();
    bubble_rows(&prompt, 60, &layout, &mut out);
    let (rows, _) = out.into_parts();
    assert!(!rows.is_empty());
    let (line, target) = rows.last().unwrap_or_else(|| panic!("an image row"));
    // "look" wraps to a block 7 wide, too narrow for the caption's
    // 10-column `▣ 1280×800`, so the block widens to it and the size shows.
    assert_eq!(line.to_string(), "▣ 1280×800");
    assert_eq!(line.alignment, Some(Alignment::Right));
    assert!(matches!(target, Some(Target::Image(_))));
}

#[test]
fn call_rows_sit_at_the_ledger_indent() {
    let layout = noted(&["artifacts/a.png"]);
    let mut out = Rows::default();
    call_rows(
        &[crate::image::Part {
            session: session(),
            path: "artifacts/a.png".to_owned(),
            mime_type: "image/png".to_owned(),
            width: 1280,
            height: 800,
        }],
        60,
        &layout,
        &mut out,
    );
    let (rows, _) = out.into_parts();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0.to_string(), "    ▣ a.png · 1280×800");
    assert!(matches!(rows[0].1, Some(Target::Image(_))));
}

/// A layout sizing its images inline with `cell`.
fn inline_layout(paths: &[&str], cell: (u16, u16)) -> Layout {
    let mut layout = noted(paths);
    layout.sizing = crate::image::Sizing::Inline {
        cell,
        converts: false,
    };
    layout
}

/// A layout sizing its images inline with `cell` and the converter
/// available, having noted `parts`.
fn converting_layout(parts: &[crate::image::Part], cell: (u16, u16)) -> Layout {
    let mut layout = Layout::default();
    for part in parts {
        layout.note(part);
    }
    layout.sizing = crate::image::Sizing::Inline {
        cell,
        converts: true,
    };
    layout
}

/// A part at `path` of `mime`, 1280 by 800.
fn typed(path: &str, mime: &str) -> crate::image::Part {
    crate::image::Part {
        session: session(),
        path: path.to_owned(),
        mime_type: mime.to_owned(),
        width: 1280,
        height: 800,
    }
}

#[test]
fn call_rows_draw_the_inline_grid() {
    let layout = inline_layout(&["artifacts/a.png"], (10, 20));
    let mut out = Rows::default();
    call_rows(
        &[crate::image::Part {
            session: session(),
            path: "artifacts/a.png".to_owned(),
            mime_type: "image/png".to_owned(),
            width: 1280,
            height: 800,
        }],
        60,
        &layout,
        &mut out,
    );
    let (rows, _) = out.into_parts();
    // 1280 by 800 at 60 columns with a 10 by 20 cell: 24 by 7
    // placeholders, then the caption line.
    assert_eq!(rows.len(), 8);
    assert!(
        rows[0]
            .0
            .spans
            .iter()
            .any(|span| span.content.as_ref().starts_with('\u{10EEEE}')),
        "the grid draws first"
    );
    assert_eq!(rows[7].0.to_string(), "    ▣ a.png · 1280×800");
    assert!(matches!(rows[7].1, Some(Target::Image(_))));
}

#[test]
fn call_rows_draw_the_grid_for_converting_jpeg_and_webp() {
    for (path, mime, caption) in [
        ("artifacts/a.jpg", "image/jpeg", "    ▣ a.jpg · 1280×800"),
        ("artifacts/a.webp", "image/webp", "    ▣ a.webp · 1280×800"),
    ] {
        let part = typed(path, mime);
        let layout = converting_layout(std::slice::from_ref(&part), (10, 20));
        let mut out = Rows::default();
        call_rows(&[part], 60, &layout, &mut out);
        let (rows, _) = out.into_parts();
        // 1280 by 800 at 60 columns with a 10 by 20 cell: 24 by 7
        // placeholders, then the caption line.
        assert_eq!(rows.len(), 8, "{mime}: the grid and its caption");
        assert_eq!(rows[7].0.to_string(), caption);
        assert!(matches!(rows[7].1, Some(Target::Image(1))), "{mime}");
    }
}

#[test]
fn call_rows_keep_a_jpeg_line_without_the_converter() {
    let part = typed("artifacts/a.jpg", "image/jpeg");
    let mut layout = Layout::default();
    layout.note(&part);
    layout.sizing = crate::image::Sizing::Inline {
        cell: (10, 20),
        converts: false,
    };
    let mut out = Rows::default();
    call_rows(&[part], 60, &layout, &mut out);
    let (rows, _) = out.into_parts();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0.to_string(), "    ▣ a.jpg · 1280×800");
}

#[test]
fn bubble_rows_draw_the_shared_grid_right_aligned() {
    use ratatui::layout::Alignment;
    // The short prompt supplies a text bubble. The PNG uses the shared
    // conversation-width grid; its caption stays within the bubble text
    // width. `docs/tui.md`, "Images", sets the 40%-width and 12-row
    // caps and says a click opens the viewer.
    let prompt = prompt_of(&session(), &[text("look"), image("artifacts/b.png")]);
    let layout = inline_layout(&["artifacts/b.png"], (10, 20));
    let mut out = Rows::default();
    bubble_rows(&prompt, 60, &layout, &mut out);
    let (rows, _) = out.into_parts();
    let grid_rows: Vec<_> = rows
        .iter()
        .filter(|(line, _)| {
            line.spans
                .iter()
                .any(|span| span.content.as_ref().starts_with('\u{10EEEE}'))
        })
        .collect();
    assert!(!grid_rows.is_empty(), "the inline grid is visible");
    assert!(
        grid_rows.len() <= 12,
        "the grid stays within the documented cap"
    );
    for (line, target) in &grid_rows {
        assert!(
            line.spans.len() <= 60 * 40 / 100,
            "the grid stays within 40% width"
        );
        assert_eq!(line.alignment, Some(Alignment::Right));
        assert!(
            line.spans
                .iter()
                .all(|span| span.content.as_ref().starts_with('\u{10EEEE}')),
            "every grid cell is a placeholder"
        );
        assert!(matches!(target, Some(Target::Image(_))));
    }
    let (caption, target) = rows
        .iter()
        .find(|(line, _)| line.to_string().contains('▣'))
        .unwrap_or_else(|| panic!("a caption row"));
    assert_eq!(caption.alignment, Some(Alignment::Right));
    // The bubble widens to the caption's size, so the caption fits it at
    // 10 columns, the width of `▣ 1280×800`.
    assert!(crate::format::width(&caption.to_string()) <= 10);
    assert!(matches!(target, Some(Target::Image(_))));
    // The bubble grid matches the call grid at the same conversation
    // width: the shared 40%/12/proportion sizing (`docs/tui.md`,
    // "Images").
    let mut calls = Rows::default();
    call_rows(
        &[crate::image::Part {
            session: session(),
            path: "artifacts/b.png".to_owned(),
            mime_type: "image/png".to_owned(),
            width: 1280,
            height: 800,
        }],
        60,
        &layout,
        &mut calls,
    );
    let (call_rows, _) = calls.into_parts();
    let call_grid: Vec<_> = call_rows
        .iter()
        .filter(|(line, _)| {
            line.spans
                .iter()
                .any(|span| span.content.as_ref().starts_with('\u{10EEEE}'))
        })
        .collect();
    assert_eq!(
        grid_rows.len(),
        call_grid.len(),
        "the shared grid has the same height"
    );
    for (bubble, call) in grid_rows.iter().zip(call_grid.iter()) {
        assert_eq!(
            bubble.0.spans.len() + 1,
            call.0.spans.len(),
            "the same grid, without the ledger indent"
        );
    }
}

#[test]
fn a_short_prompt_widens_its_bubble_to_keep_the_caption_size() {
    use ratatui::layout::Alignment;
    // "hi" wraps to a block 5 wide, too narrow for `▣ 1280×800`, so the
    // bubble widens to the size's 10 columns and the caption keeps it
    // (`docs/tui.md`, "Images"), not cut to `▣ artifacts…`.
    let prompt = prompt_of(&session(), &[text("hi"), image("artifacts/b.png")]);
    let layout = inline_layout(&["artifacts/b.png"], (10, 20));
    let mut out = Rows::default();
    bubble_rows(&prompt, 60, &layout, &mut out);
    let (rows, _) = out.into_parts();
    let (caption, target) = rows.last().unwrap_or_else(|| panic!("a caption row"));
    assert_eq!(caption.alignment, Some(Alignment::Right));
    assert_eq!(caption.to_string(), "▣ 1280×800");
    assert!(matches!(target, Some(Target::Image(_))));
}

#[test]
fn bubble_block_width_follows_the_bubble_rows_formula() {
    // At, just below and just above the bubble cap's edge: a short
    // prompt takes its widest row plus pads, a 40-wide prompt takes
    // the cap exactly, and longer prompts stay capped. Below four
    // columns the width is the columns; an image-only prompt also uses
    // the conversation width for its bubble.
    assert_eq!(super::bubble_block_width("", 60), Some(60));
    assert_eq!(super::bubble_block_width("   ", 60), Some(60));
    assert_eq!(super::bubble_block_width("hi", 0), None);
    assert_eq!(super::bubble_block_width("hi", 1), Some(1));
    assert_eq!(super::bubble_block_width("hi", 3), Some(3));
    assert_eq!(super::bubble_block_width("hi", 60), Some(5));
    assert_eq!(super::bubble_block_width("look at this", 60), Some(15));
    assert_eq!(super::bubble_block_width(&"x".repeat(40), 60), Some(43));
    assert_eq!(super::bubble_block_width(&"x".repeat(41), 60), Some(43));
    assert_eq!(super::bubble_block_width(&"x".repeat(100), 60), Some(43));
    assert_eq!(super::bubble_block_width("look", 4), Some(4));
}

#[test]
fn bubble_block_width_at_four_columns_measures_a_narrow_bubble() {
    // Kills `replace < with <= in bubble_block_width`: at exactly
    // four columns the width still runs the wrap, it does not take
    // the narrow shortcut. A combining mark is non-empty but takes
    // no cell, so the wrapped block is narrower than the columns.
    assert_eq!(crate::format::width("\u{301}"), 0);
    assert_eq!(super::bubble_block_width("\u{301}", 4), Some(3));
}

#[test]
fn bubble_rows_below_four_columns_draws_without_panicking() {
    // Below four columns the bubble cap's `clamp(4, columns)` cannot
    // run, so the block width is the columns: the rows still draw.
    let prompt = prompt_of(&session(), &[text("look"), image("artifacts/b.png")]);
    let layout = inline_layout(&["artifacts/b.png"], (10, 20));
    let mut out = Rows::default();
    bubble_rows(&prompt, 3, &layout, &mut out);
    let (rows, _) = out.into_parts();
    assert!(rows.len() > 1, "the bubble and its image draw");
    let (caption, target) = rows.last().unwrap_or_else(|| panic!("a caption row"));
    assert!(
        crate::format::width(&caption.to_string()) <= 3,
        "the caption stays inside three columns: {caption:?}"
    );
    assert!(matches!(target, Some(Target::Image(_))));
}

#[test]
fn steer_rows_stay_one_line_when_sized_inline() {
    let layout = inline_layout(&["artifacts/s.png"], (10, 20));
    let mut out = Rows::default();
    steer_rows(
        &[crate::image::Part {
            session: session(),
            path: "artifacts/s.png".to_owned(),
            mime_type: "image/png".to_owned(),
            width: 640,
            height: 480,
        }],
        60,
        &layout,
        &mut out,
    );
    let (rows, _) = out.into_parts();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0.to_string(), "▣ s.png · 640×480");
}

#[test]
fn an_image_only_prompt_draws_inline_in_its_bubble() {
    let prompt = prompt_of(&session(), &[image("artifacts/a.png")]);
    assert!(prompt.text.trim().is_empty());
    let layout = inline_layout(&["artifacts/a.png"], (10, 20));
    let mut out = Rows::default();
    bubble_rows(&prompt, 60, &layout, &mut out);
    let (rows, _) = out.into_parts();
    assert!(rows.len() > 1, "the bubble holds grid rows and a caption");
    assert!(
        rows.iter().any(|(line, _)| line
            .spans
            .iter()
            .any(|span| span.content.as_ref().starts_with('\u{10EEEE}'))),
        "the prompt image draws inline"
    );
    let (caption, target) = rows.last().unwrap_or_else(|| panic!("the image caption"));
    assert!(caption.to_string().starts_with("▣ a.png"));
    assert!(matches!(target, Some(Target::Image(_))));
}

#[test]
fn steer_rows_draw_each_line_with_no_indent() {
    let layout = noted(&["artifacts/s.png"]);
    let mut out = Rows::default();
    steer_rows(
        &[crate::image::Part {
            session: session(),
            path: "artifacts/s.png".to_owned(),
            mime_type: "image/png".to_owned(),
            width: 640,
            height: 480,
        }],
        60,
        &layout,
        &mut out,
    );
    let (rows, _) = out.into_parts();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0.to_string(), "▣ s.png · 640×480");
}

/// A seam drawing `fake`, and the rows `prompt` draws through it.
fn seamed(
    prompt: &super::Prompt,
    layout: &Layout,
    width: u16,
    fake: &std::rc::Rc<crate::ext::tests::SlotRenderer>,
    flat: bool,
) -> (Vec<crate::turn::Row>, Vec<crate::rows::RowText>) {
    let mut out =
        crate::rows::Rows::default().with_seam(crate::ext::tests::seam(fake, "s", 0, flat));
    bubble_rows(prompt, width, layout, &mut out);
    out.into_parts()
}

fn replaced() -> std::rc::Rc<crate::ext::tests::SlotRenderer> {
    use crate::ext::tests::{SlotRenderer, SlotScript, raw};
    std::rc::Rc::new(SlotRenderer::filling(
        &["prompt"],
        SlotScript::Replace(vec![vec![raw("custom")], vec![raw("second")]]),
    ))
}

#[test]
fn a_prompt_replacement_draws_instead_of_the_bubble() {
    let prompt = prompt_of(&session(), &[text("hi")]);
    let fake = replaced();
    let (rows, _) = seamed(&prompt, &Layout::default(), 40, &fake, false);
    let shown: Vec<String> = rows.iter().map(|(line, _)| line.to_string()).collect();
    // (`docs/tui.md`, "How a TUI extension runs": each drawn item is cached by input and width.)
    assert_eq!(fake.calls.borrow().len(), 1);
    assert_eq!(fake.calls.borrow()[0].1, "prompt");
    assert_eq!(fake.calls.borrow()[0].2, 40);
    assert!(
        shown.iter().any(|row| row.starts_with("custom")),
        "{shown:?}"
    );
    assert!(!shown.iter().any(|row| row.contains("hi")), "{shown:?}");
}

#[test]
fn a_prompt_decorator_draws_the_built_in_text_under_its_badge() {
    use crate::ext::tests::{SlotRenderer, SlotScript, raw};
    let prompt = prompt_of(&session(), &[text("hi")]);
    let fake = std::rc::Rc::new(SlotRenderer::filling(
        &["prompt"],
        SlotScript::Decorate {
            badge: vec![vec![raw("BADGE")]],
            trim: 5,
        },
    ));
    let (rows, _) = seamed(&prompt, &Layout::default(), 40, &fake, false);
    assert_eq!(fake.builtins.borrow().as_slice(), &[35]);
    let shown: Vec<String> = rows.iter().map(|(line, _)| line.to_string()).collect();
    assert!(
        shown.iter().any(|row| row.starts_with("BADGE")),
        "{shown:?}"
    );
    assert!(shown.iter().any(|row| row.contains("hi")), "{shown:?}");
}

#[test]
fn a_prompt_error_falls_back_with_one_failure() {
    use crate::ext::FailureKind;
    use crate::ext::tests::{SlotRenderer, SlotScript};
    let prompt = prompt_of(&session(), &[text("hi")]);
    let fake = std::rc::Rc::new(SlotRenderer::filling(
        &["prompt"],
        SlotScript::Fail {
            kind: FailureKind::HookFailed,
            message: "boom".into(),
        },
    ));
    let bound = crate::ext::tests::seam(&fake, "s", 0, false);
    let draw = || {
        let mut out = crate::rows::Rows::default().with_seam(bound.clone());
        bubble_rows(&prompt, 40, &Layout::default(), &mut out);
        out.into_parts().0
    };
    let rows = draw();
    let shown: Vec<String> = rows.iter().map(|(line, _)| line.to_string()).collect();
    assert!(shown.iter().any(|row| row.contains("hi")), "{shown:?}");
    let rows = draw();
    let shown: Vec<String> = rows.iter().map(|(line, _)| line.to_string()).collect();
    assert!(shown.iter().any(|row| row.contains("hi")), "{shown:?}");
    // (`docs/tui.md`, "When an extension fails": one notice names the extension and slot once until `/reload`.)
    assert_eq!(
        fake.calls.borrow().len(),
        1,
        "the failure calls nothing again"
    );
    let listed = bound.cache.take_failures();
    // (`docs/tui.md`, "When an extension fails": one notice names the extension and slot once until `/reload`.)
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, "prompt");
    assert_eq!(listed[0].1.kind, FailureKind::HookFailed);
}

#[test]
fn a_prompt_timeout_lists_one_extension_failed() {
    use crate::ext::FailureKind;
    use crate::ext::tests::{SlotRenderer, SlotScript};
    let prompt = prompt_of(&session(), &[text("hi")]);
    let fake = std::rc::Rc::new(SlotRenderer::filling(
        &["prompt"],
        SlotScript::Fail {
            kind: FailureKind::ExtensionFailed,
            message: "slow".into(),
        },
    ));
    let bound = crate::ext::tests::seam(&fake, "s", 0, false);
    let mut out = crate::rows::Rows::default().with_seam(bound.clone());
    bubble_rows(&prompt, 40, &Layout::default(), &mut out);
    let (rows, _) = out.into_parts();
    let shown: Vec<String> = rows.iter().map(|(line, _)| line.to_string()).collect();
    assert!(shown.iter().any(|row| row.contains("hi")), "{shown:?}");
    let listed = bound.cache.take_failures();
    // (`docs/tui.md`, "When an extension fails": one notice names the extension and slot once until `/reload`.)
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].1.kind, FailureKind::ExtensionFailed);
}

#[test]
fn a_single_image_prompt_keeps_its_target_on_every_replacement_line() {
    let prompt = prompt_of(&session(), &[text("see"), image("artifacts/a.png")]);
    let layout = noted(&["artifacts/a.png"]);
    let fake = replaced();
    let (rows, _) = seamed(&prompt, &layout, 40, &fake, false);
    // (`docs/tui.md`, "The slots": a `prompt` replacement keeps a single image's target on every line.)
    assert!(!rows.is_empty());
    let id = layout.id(&session(), "artifacts/a.png").expect("noted");
    for (line, target) in &rows {
        assert_eq!(*target, Some(Target::Image(id)), "{line:?}");
    }
}

#[test]
fn a_multi_image_prompt_drops_image_targets() {
    let prompt = prompt_of(
        &session(),
        &[
            text("see"),
            image("artifacts/a.png"),
            image("artifacts/b.png"),
        ],
    );
    let layout = noted(&["artifacts/a.png", "artifacts/b.png"]);
    let fake = replaced();
    let (rows, _) = seamed(&prompt, &layout, 40, &fake, false);
    // (`docs/tui.md`, "The slots": a `prompt` replacement drops targets for several images.)
    assert!(!rows.is_empty());
    for (line, target) in &rows {
        assert_eq!(*target, None, "{line:?} keeps no image target");
    }
    // The built-in still places one target per image line.
    let mut out = Rows::default();
    bubble_rows(&prompt, 40, &layout, &mut out);
    let (rows, _) = out.into_parts();
    let targets: Vec<_> = rows.iter().filter_map(|(_, target)| *target).collect();
    // Each image is one clickable line (`docs/tui.md`, "Images"), so
    // two image lines carry two targets.
    assert_eq!(targets.len(), 2);
}

#[test]
fn a_flat_prompt_replacement_drops_every_style() {
    use crate::ext::tests::{SlotRenderer, SlotScript};
    use ratatui::style::Style;
    let prompt = prompt_of(&session(), &[text("hi")]);
    let fake = std::rc::Rc::new(SlotRenderer::filling(
        &["prompt"],
        SlotScript::Replace(vec![vec![crate::ext::RawSpan {
            text: "custom".into(),
            bold: true,
            fg: Some("accent".into()),
            ..crate::ext::RawSpan::default()
        }]]),
    ));
    let (rows, _) = seamed(&prompt, &Layout::default(), 40, &fake, true);
    // (`docs/tui.md`, "How a TUI extension runs": in screen-reader mode the terminal drops every style.)
    let shown: Vec<String> = rows.iter().map(|(line, _)| line.to_string()).collect();
    assert!(shown.iter().any(|row| row.contains("custom")), "{shown:?}");
    for (line, _) in &rows {
        for span in &line.spans {
            assert_eq!(span.style, Style::default(), "{span:?}");
        }
    }
}
