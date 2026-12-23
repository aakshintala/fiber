use super::*;

fn row_text(buf: &Buffer, area: Rect) -> String {
    (area.x..area.right())
        .map(|x| buf[(x, area.y)].symbol())
        .collect::<Vec<_>>()
        .join("")
}

#[test]
fn action_is_drawn_only_inside_a_nonempty_area() {
    let area = Rect::new(4, 5, 20, 5);
    let mut buf = Buffer::empty(Rect::new(0, 0, 40, 30));
    let mut targets = Vec::new();

    draw_read_only_fork_action(area, 6, &mut buf, &mut targets);
    assert_eq!(targets.len(), 1, "an interior row draws the action");
    assert_eq!(targets[0].rect.y, 6);

    targets.clear();
    draw_read_only_fork_action(area, 4, &mut buf, &mut targets);
    assert!(targets.is_empty(), "a row above the area is not drawn");

    draw_read_only_fork_action(area, 10, &mut buf, &mut targets);
    assert!(
        targets.is_empty(),
        "the bottom boundary is outside the area"
    );

    let empty = Rect::new(4, 5, 0, 5);
    draw_read_only_fork_action(empty, 6, &mut buf, &mut targets);
    assert!(targets.is_empty(), "an empty area has no action");
}

#[test]
fn action_keeps_its_right_alignment_colour_and_workspace_target() {
    let area = Rect::new(4, 5, 40, 5);
    let mut buf = Buffer::empty(Rect::new(0, 0, 50, 10));
    let mut targets = Vec::new();

    draw_read_only_fork_action(area, 6, &mut buf, &mut targets);

    let width = u16::try_from(crate::text::width(READ_ONLY_FORK_ACTION_LABEL))
        .expect("the action label is short");
    let expected = Rect::new(area.right() - width, 6, width, 1);
    // `docs/tui.md`, "The session list" promises the right-aligned secondary
    // action opens the workspace picker.
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].rect, expected);
    assert_eq!(targets[0].id, TargetId::Home(crate::home::Spot::Workspace));
    let shown = row_text(&buf, expected);
    assert_eq!(shown, READ_ONLY_FORK_ACTION_LABEL);
    assert_eq!(buf[(expected.x, expected.y)].fg, Role::Secondary.color());
}

#[test]
fn action_width_keeps_its_label_at_and_above_the_boundary() {
    let label_width = u16::try_from(crate::text::width(READ_ONLY_FORK_ACTION_LABEL))
        .expect("the action label is short");
    let cases = [
        (label_width - 1, "Fork to continue "),
        (label_width, READ_ONLY_FORK_ACTION_LABEL),
        (label_width + 1, READ_ONLY_FORK_ACTION_LABEL),
    ];

    for (area_width, expected_text) in cases {
        let area = Rect::new(4, 5, area_width, 1);
        let mut buf = Buffer::empty(Rect::new(0, 0, 40, 10));
        let mut targets = Vec::new();
        draw_read_only_fork_action(area, 5, &mut buf, &mut targets);

        let drawn_width = area_width.min(label_width);
        let target = targets.first().expect("the action is drawn");
        assert_eq!(
            target.rect,
            Rect::new(area.right() - drawn_width, 5, drawn_width, 1)
        );
        let shown = row_text(&buf, target.rect);
        assert_eq!(shown, expected_text);
    }
}
