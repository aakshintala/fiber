//! Tests for the status view's frame (`docs/tui.md`, "Swapped views").

use super::{Facts, frame};
use crate::swapped::{Ink, List, render};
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
    frame(facts, List::default())
        .rows
        .iter()
        .map(|row| row.iter().map(|(text, _, _)| text.as_str()).collect())
        .collect()
}

#[test]
fn every_row_names_what_the_terminal_holds() {
    let session = SessionId("s_aaaaaaaaaaaaaaaa".to_owned());
    let status = status(json!({"branch": "main"}), Some(3), 12, Some(1.35));
    let facts = Facts {
        session: Some(&session),
        status: Some(&status),
        credential: Some(Some("work")),
        hub: None,
        version: Some("0.4.0"),
    };
    assert_eq!(
        lines(&facts),
        [
            "Session",
            "id          s_aaaaaaaaaaaaaaaa",
            "name        fix the parser",
            "workspace   /w/fiber · main",
            "activity    3 turns · 12 calls",
            "Model",
            "model       anthropic/opus · thinking high",
            "credential  work",
            "context     ▆▆▆▆▆▆▆▆▆▆  268k of 1M tokens · 27%",
            "spend       $0.50 on subscription · $1.35 billed",
            "Fiber",
            "permissions auto",
            "hub         this machine · 2 terminals attached",
            "version     0.4.0",
        ]
    );
    let built = frame(&facts, List::default());
    assert_eq!(built.title, "Status");
    assert_eq!(built.command, "/status");
    assert_eq!(built.rows[1][0].2, Ink::Muted);
    assert_eq!(built.rows[1][1].2, Ink::Role(crate::theme::Role::Info));
    assert_eq!(built.rows[3][1].2, Ink::Path(crate::theme::Role::Info));
}

#[test]
fn values_not_received_yet_say_so_dim() {
    let facts = Facts {
        session: None,
        status: None,
        credential: None,
        hub: Some("work-box"),
        version: None,
    };
    let built = frame(&facts, List::default());
    let rows = lines(&facts);
    for (at, name) in [
        (1, "id"),
        (2, "name"),
        (3, "workspace"),
        (4, "activity"),
        (6, "model"),
        (7, "credential"),
        (8, "context"),
        (9, "spend"),
        (13, "version"),
    ] {
        assert_eq!(rows[at], format!("{name:<12}not known yet"), "{name}");
        assert_eq!(built.rows[at][1].2, Ink::Muted, "{name}");
    }
    assert_eq!(rows[11], "permissions auto");
    assert_eq!(rows[12], "hub         work-box");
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
    };
    let rows = lines(&facts);
    assert_eq!(rows[3], "workspace   /w/fiber · detached");
    assert_eq!(rows[7], "credential  none");
    assert_eq!(
        rows[9],
        "spend       $0.50 on subscription · not known yet billed"
    );
    assert_eq!(rows[4], "activity    1 call");
    // Outside a git repository, and one turn.
    let plain = status(serde_json::Value::Null, Some(1), 2, Some(0.0));
    let facts = Facts {
        status: Some(&plain),
        ..facts
    };
    let rows = lines(&facts);
    assert_eq!(rows[3], "workspace   /w/fiber");
    assert_eq!(rows[4], "activity    1 turn · 2 calls");
    assert_eq!(
        rows[9],
        "spend       $0.50 on subscription · nothing billed"
    );
}

#[test]
fn status_groups_the_session_model_and_fiber_facts_with_inset_spacing() {
    let session = SessionId("s_bd5d2a11f2af8161".to_owned());
    let status = status(json!({"branch": "main"}), Some(8), 6, Some(0.0));
    let facts = Facts {
        session: Some(&session),
        status: Some(&status),
        credential: Some(Some("work")),
        hub: None,
        version: Some("0.0.1-nightly"),
    };
    let frame = frame(&facts, List::default());
    let area = Rect::new(0, 0, 80, 24);
    let mut buffer = Buffer::empty(area);
    let mut targets = Vec::new();
    render(&frame, area, &mut buffer, &mut targets);
    let screen = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(screen[2], "  Session");
    assert!(screen[3].starts_with("  id          s_bd5d2a11f2af8161"));
    assert_eq!(screen[8], "  Model");
    assert_eq!(screen[14], "  Fiber");
    assert!(screen.iter().all(|line| line.len() <= 80));
    assert!(targets.iter().all(|target| !matches!(
        target.id,
        crate::mouse::TargetId::View(crate::swapped::Spot::Row(_))
    )));
}

#[test]
fn context_fraction_fill_stays_accent_at_high_usage() {
    let session = SessionId("s_bd5d2a11f2af8161".to_owned());
    let mut status = status(json!({"branch": "main"}), Some(8), 6, Some(0.0));
    let context = status.context.as_mut().expect("context");
    context.tokens = 90;
    context.window = 100;
    let facts = Facts {
        session: Some(&session),
        status: Some(&status),
        credential: Some(Some("work")),
        hub: None,
        version: Some("0.0.1-nightly"),
    };
    let frame = frame(&facts, List::default());
    let area = Rect::new(0, 0, 80, 24);
    let mut buffer = Buffer::empty(area);
    render(&frame, area, &mut buffer, &mut Vec::new());

    assert_eq!(buffer[(14, 11)].fg, crate::theme::Role::Accent.color());
    assert_eq!(buffer[(23, 11)].fg, crate::theme::Role::Rule.color());
}

#[test]
fn the_status_view_snapshot_is_rendered_through_the_shared_frame() {
    let session = SessionId("s_bd5d2a11f2af8161".to_owned());
    let mut status = status(json!({"branch": "main"}), Some(8), 6, Some(0.0));
    status.name = "Fix the parser".to_owned();
    status.workspace = "~/work/fiber".to_owned();
    status.model = "codex/gpt-6-luna".to_owned();
    status.thinking = Some("medium".to_owned());
    status.context.as_mut().expect("context").tokens = 10_000;
    status.context.as_mut().expect("context").window = 272_000;
    status.spend.subscription_cost = 0.001;
    status.clients = 1;
    let facts = Facts {
        session: Some(&session),
        status: Some(&status),
        credential: Some(Some("work")),
        hub: None,
        version: Some("0.0.1-nightly.20261130"),
    };
    let built = frame(&facts, List::default());
    let screen = |area: Rect| {
        let mut buffer = Buffer::empty(area);
        render(&built, area, &mut buffer, &mut Vec::new());
        (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    insta::assert_snapshot!("status_80x16", screen(Rect::new(0, 0, 80, 16)));
    insta::assert_snapshot!("status_80x24", screen(Rect::new(0, 0, 80, 24)));
}
