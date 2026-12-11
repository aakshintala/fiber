use super::*;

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
