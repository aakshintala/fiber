//! Tests for the status view's frame (`docs/tui.md`, "Swapped views").

use super::{Facts, frame};
use crate::mouse::{TargetId, hit};
use crate::swapped::{Ink, List, Spot, render};
use crate::theme::Role;
use contract::SessionId;
use contract::events::SessionStatus;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::json;

/// A `session_status` with the fields the view reads.
fn status(
    git: serde_json::Value,
    turns: Option<u64>,
    calls: u64,
    cost: Option<f64>,
) -> SessionStatus {
    let mut payload = json!({
        "name": "fix the parser",
        "workspace": "/w/fiber",
        "project": "-w-fiber",
        "model": "anthropic/opus",
        "thinking": "high",
        "state": "idle",
        "since": 0, "started": 0, "calls": calls,
        "context": {"tokens": 268_000, "window": 1_000_000},
        "spend": {"tokens": {"input": 1, "cache_read": 0, "cache_write": {}, "output": 2},
            "cost": cost, "subscription_cost": 0.5},
        "delegates": 0, "jobs": 0, "clients": 2,
    });
    if !git.is_null() {
        payload["git"] = git;
    }
    if let Some(turns) = turns {
        payload["turns"] = json!(turns);
    }
    serde_json::from_value(payload).unwrap_or_else(|error| panic!("a status: {error}"))
}

/// Each row's text, the cells joined.
fn lines(facts: &Facts<'_>) -> Vec<String> {
    frame(facts, List::default(), 0)
        .rows
        .iter()
        .map(|row| row.iter().map(|(text, _, _)| text.as_str()).collect())
        .collect()
}

#[test]
fn each_value_draws_in_its_documented_colour() {
    let session = SessionId("s_aaaaaaaaaaaaaaaa".to_owned());
    let status = status(json!({"branch": "main"}), Some(3), 12, Some(1.35));
    let facts = Facts {
        session: Some(&session),
        status: Some(&status),
        credential: Some(Some("work")),
        hub: None,
        version: Some("0.4.0"),
        mode: "auto",
    };
    let built = frame(&facts, List::default(), 0);
    let ink = |row: usize, cell: usize| built.rows[row][cell].2;
    assert_eq!(ink(0, 0), Ink::Heading);
    assert_eq!(ink(1, 0), Ink::Role(Role::Muted));
    assert_eq!(ink(1, 1), Ink::Role(Role::Info), "the id");
    assert_eq!(ink(3, 1), Ink::Role(Role::Info), "the path");
    assert_eq!(ink(3, 3), Ink::Role(Role::Secondary), "the branch");
    assert_eq!(ink(7, 2), Ink::Muted, "the thinking level");
    assert_eq!(ink(9, 1), Ink::Role(Role::Accent), "the bar");
    assert_eq!(ink(9, 2), Ink::Role(Role::Rule), "the track");
    assert_eq!(ink(14, 2), Ink::Muted, "the terminal count");
}

/// The bar's filled and track lengths follow the context share, rounded
/// down, with any context filling one of its 17 cells.
#[test]
fn the_context_bar_fills_its_share_of_the_window() {
    for (tokens, window, filled, track) in [
        (0, 1_000_000, 0, 17),
        (1, 1_000_000, 1, 16),
        (268_000, 1_000_000, 4, 13),
        (500_000, 1_000_000, 8, 9),
        (1_000_000, 1_000_000, 17, 0),
        (1_200_000, 1_000_000, 17, 0),
    ] {
        let mut status = status(serde_json::Value::Null, None, 0, None);
        status.context = serde_json::from_value(json!({"tokens": tokens, "window": window}))
            .unwrap_or_else(|error| panic!("a context: {error}"));
        let built = frame(
            &Facts {
                session: None,
                status: Some(&status),
                credential: None,
                hub: None,
                version: None,
                mode: "auto",
            },
            List::default(),
            0,
        );
        let bar = |cell: usize| built.rows[9][cell].0.chars().count();
        assert_eq!((bar(1), bar(2)), (filled, track), "{tokens} of {window}");
    }
}

/// A value wider than its column ends in "…": nothing is clipped away
/// unmarked, on a 60-column view and on its frame's inner width.
#[test]
fn a_value_that_does_not_fit_ends_in_an_ellipsis() {
    let session = SessionId("s_aaaaaaaaaaaaaaaa".to_owned());
    let mut long = status(json!({"branch": "main"}), Some(3), 12, Some(1.35));
    long.workspace = format!("/w/{}", "directory/".repeat(8));
    let facts = Facts {
        session: Some(&session),
        status: Some(&long),
        credential: None,
        hub: None,
        version: None,
        mode: "auto",
    };
    let area = Rect::new(0, 0, 60, 24);
    let built = frame(&facts, List::default(), area.width);
    let mut buf = Buffer::empty(area);
    render(&built, area, &mut buf, &mut Vec::new());
    let row = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buf[(x, y)].symbol().to_owned())
                .collect::<String>()
        })
        .find(|row| row.contains("workspace"))
        .expect("the workspace row");
    assert_eq!(
        row.trim_end(),
        "    workspace   /w/directory/directory/directory/director…"
    );
}

#[test]
fn values_not_received_yet_say_so_dim() {
    let facts = Facts {
        session: None,
        status: None,
        credential: None,
        hub: Some("work-box"),
        version: None,
        mode: "auto",
    };
    let built = frame(&facts, List::default(), 0);
    let rows = lines(&facts);
    for (at, name) in [
        (1, "id"),
        (2, "name"),
        (3, "workspace"),
        (4, "activity"),
        (7, "model"),
        (8, "credential"),
        (9, "context"),
        (10, "spend"),
        (15, "version"),
    ] {
        assert_eq!(rows[at], format!("  {name:<12}not known yet"), "{name}");
        assert_eq!(built.rows[at][1].2, Ink::Muted, "{name}");
    }
    assert_eq!(rows[13], "  permissions auto");
    assert_eq!(rows[14], "  hub         work-box");
}

#[test]
fn the_rows_follow_what_the_status_says() {
    let session = SessionId("s_aaaaaaaaaaaaaaaa".to_owned());
    // A detached HEAD, no turn count, one call, no known cost, and a
    // provider that takes no credential.
    let detached = status(json!({"branch": null}), None, 1, None);
    let facts = Facts {
        session: Some(&session),
        status: Some(&detached),
        credential: Some(None),
        hub: None,
        version: Some("0.4.0"),
        mode: "auto",
    };
    let rows = lines(&facts);
    assert_eq!(rows[3], "  workspace   /w/fiber · detached");
    assert_eq!(rows[4], "  activity    1 call");
    assert_eq!(rows[8], "  credential  none");
    assert_eq!(
        rows[10],
        "  spend       unknown billed · $0.50 on subscription"
    );
    // Outside a git repository, one turn, and each side of the spend at zero.
    let mut plain = status(serde_json::Value::Null, Some(1), 2, Some(0.0));
    let spend = |status: &SessionStatus| {
        lines(&Facts {
            status: Some(status),
            ..facts
        })
    };
    let rows = spend(&plain);
    assert_eq!(rows[3], "  workspace   /w/fiber");
    assert_eq!(rows[4], "  activity    1 turn · 2 calls");
    assert_eq!(
        rows[10],
        "  spend       $0.50 on subscription · nothing billed"
    );
    plain.spend.subscription_cost = 0.0;
    assert_eq!(
        spend(&plain)[10],
        "  spend       nothing billed · nothing on subscription"
    );
    plain.spend.cost = Some(1.35);
    assert_eq!(
        spend(&plain)[10],
        "  spend       $1.35 billed · nothing on subscription"
    );
}

#[test]
fn the_status_view_snapshot_is_rendered_through_the_shared_frame() {
    let session = SessionId("s_aaaaaaaaaaaaaaaa".to_owned());
    let status = status(json!({"branch": "main"}), Some(3), 12, Some(1.35));
    let facts = Facts {
        session: Some(&session),
        status: Some(&status),
        credential: Some(Some("work")),
        hub: None,
        version: Some("0.4.0"),
        mode: "auto",
    };
    let built = frame(&facts, List::default(), 0);
    assert_eq!(built.footer, "↑↓/PgUp/PgDn move · Esc close");
    assert!(built.footer_action);
    let area = Rect::new(0, 0, 80, 20);
    let mut buffer = Buffer::empty(area);
    let mut targets = Vec::new();
    render(&built, area, &mut buffer, &mut targets);
    let close = targets
        .iter()
        .find(|target| target.id == TargetId::View(Spot::Esc))
        .expect("the footer Esc target");
    let close_start = u16::try_from(crate::format::width("↑↓/PgUp/PgDn move · "))
        .expect("the footer prefix fits");
    let close_width = u16::try_from("Esc close".len()).expect("the Esc label fits");
    let footer_y = area.bottom().saturating_sub(1);
    assert_eq!(close.rect, Rect::new(close_start, footer_y, close_width, 1));
    assert_eq!(
        hit(&targets, close_start, footer_y),
        Some(TargetId::View(Spot::Esc))
    );
    assert_ne!(
        hit(&targets, area.x, footer_y),
        Some(TargetId::View(Spot::Esc)),
        "navigation text is not clickable as Esc"
    );
    assert_eq!(buffer[(close_start + close_width, footer_y)].symbol(), " ");
    assert_ne!(
        hit(&targets, close_start + close_width, footer_y),
        Some(TargetId::View(Spot::Esc)),
        "the blank after the label is not clickable"
    );
    let screen = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n");
    insta::assert_snapshot!("status_80x20", screen);
}
