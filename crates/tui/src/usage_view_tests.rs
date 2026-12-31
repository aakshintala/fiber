//! Tests for the usage view's fold and frame (`docs/tui.md`, "Swapped views").

use super::{UsageFold, budget_row, frame};
use crate::mouse::{Target, TargetId};
use crate::swapped::{Ink, List, Spot, render};
use contract::events::{DelegateStarted, UsageRecorded};
use contract::shapes::Tokens;
use contract::{GenerationId, JobId, SessionId, TurnId};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

fn recorded(
    generation: &str,
    model: &str,
    input: u64,
    cost: Option<f64>,
    origin: Option<&str>,
) -> UsageRecorded {
    UsageRecorded {
        generation_id: GenerationId(generation.to_owned()),
        model: model.to_owned(),
        tokens: Tokens {
            input,
            cache_read: 5_678,
            cache_write: [("5m".to_owned(), 90), ("1h".to_owned(), 10)]
                .into_iter()
                .collect(),
            output: 1_000,
        },
        input_bytes: 0,
        input_media: None,
        web_searches: None,
        cost,
        subscription: None,
        extension: None,
        origin_session_id: origin.map(|id| SessionId(id.to_owned())),
        reviewer: None,
        warming: None,
    }
}

fn lines(fold: &UsageFold, budget: Option<f64>) -> Vec<String> {
    frame(fold, budget, List::default())
        .rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|(text, _, _)| text.as_str())
                .collect::<String>()
        })
        .collect()
}

fn text(fold: &UsageFold, budget: Option<f64>) -> String {
    lines(fold, budget).join("\n")
}

fn row_cells(frame: &crate::swapped::Frame, label: &str) -> Vec<String> {
    frame
        .rows
        .iter()
        .find(|row| row.first().is_some_and(|cell| cell.0.trim() == label))
        .map(|row| row.iter().map(|cell| cell.0.trim().to_owned()).collect())
        .unwrap_or_default()
}

fn header_cells(frame: &crate::swapped::Frame) -> &[(String, Option<Spot>, Ink)] {
    frame
        .rows
        .iter()
        .find(|row| row.first().is_some_and(|cell| cell.0.trim().is_empty()))
        .map(Vec::as_slice)
        .expect("a table header row")
}

fn usage_cell<'a>(
    frame: &'a crate::swapped::Frame,
    row_label: &str,
    column_label: &str,
) -> &'a (String, Option<Spot>, Ink) {
    let column = header_cells(frame)
        .iter()
        .position(|cell| cell.0.trim() == column_label)
        .expect("the requested column is in the header");
    frame
        .rows
        .iter()
        .find(|row| row.first().is_some_and(|cell| cell.0.trim() == row_label))
        .and_then(|row| row.get(column))
        .expect("the requested row has the requested column")
}

fn table_note<'a>(frame: &'a crate::swapped::Frame, heading: &str) -> &'a str {
    frame
        .rows
        .iter()
        .find(|row| row.first().is_some_and(|cell| cell.0.trim() == heading))
        .and_then(|row| row.get(1))
        .map_or("", |cell| cell.0.as_str())
}

fn render_screen(frame: &crate::swapped::Frame, area: Rect) -> (Buffer, Vec<Target>) {
    let mut buffer = Buffer::empty(area);
    let mut targets = Vec::new();
    render(frame, area, &mut buffer, &mut targets);
    (buffer, targets)
}

fn screen_text(buffer: &Buffer, area: Rect) -> String {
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
}

fn rendered_usage_screen(fold: &UsageFold, budget: Option<f64>) -> String {
    let frame = frame(fold, budget, List::default());
    let area = Rect::new(0, 0, 80, 24);
    let (buffer, _) = render_screen(&frame, area);
    screen_text(&buffer, area)
}

fn turn(id: &str) -> TurnId {
    TurnId(id.to_owned())
}

fn delegate(job: &str, session: &str, model: &str) -> DelegateStarted {
    DelegateStarted {
        job_id: JobId(job.to_owned()),
        delegate_session_id: SessionId(session.to_owned()),
        model: model.to_owned(),
        workspace: "/workspace".to_owned(),
        worktree: None,
        forked_from: None,
    }
}

#[test]
fn an_entry_is_one_row_with_compact_counts() {
    // The doc's numbers: cache kinds show only when non-zero.
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t1"));
    fold.recorded(
        Some(turn("t1")),
        UsageRecorded {
            generation_id: GenerationId("g1".to_owned()),
            model: "m".to_owned(),
            tokens: Tokens {
                input: 120_000,
                cache_read: 0,
                cache_write: Default::default(),
                output: 15_000,
            },
            input_bytes: 0,
            input_media: None,
            web_searches: None,
            cost: Some(1.35),
            subscription: None,
            extension: None,
            origin_session_id: None,
            reviewer: None,
            warming: None,
        },
    );
    let frame = frame(&fold, None, List::default());
    let headings: Vec<&str> = frame
        .rows
        .iter()
        .filter(|row| {
            row.iter()
                .any(|(_, _, ink)| *ink == crate::swapped::Ink::Heading)
        })
        .map(|row| row[0].0.as_str())
        .collect();
    assert_eq!(headings, ["By turn", "By model"]);
    assert_eq!(
        row_cells(&frame, "turn 1"),
        ["turn 1", "120k", "15k", "$1.35"]
    );
}

#[test]
fn a_turn_with_cache_reads_adds_the_cache_kinds() {
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t1"));
    fold.recorded(
        Some(turn("t1")),
        recorded("g1", "m", 120_000, Some(1.35), None),
    );
    let frame = frame(&fold, None, List::default());
    let headers = frame
        .rows
        .iter()
        .find(|row| row.iter().any(|cell| cell.0.trim() == "in"))
        .expect("a token header row");
    assert_eq!(
        headers.iter().map(|cell| cell.0.trim()).collect::<Vec<_>>(),
        ["", "in", "out", "cache read", "cache write", "cost"]
    );
    assert_eq!(
        row_cells(&frame, "turn 1"),
        ["turn 1", "120k", "1k", "6k", "100", "$1.35"]
    );
}

#[test]
fn zero_count_columns_are_absent_from_the_header_row() {
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t1"));
    let mut call = recorded("g1", "m", 12, Some(0.25), None);
    call.tokens.output = 0;
    call.tokens.cache_read = 0;
    call.tokens.cache_write = [("5m".to_owned(), 0)].into_iter().collect();
    fold.recorded(Some(turn("t1")), call);

    let frame = frame(&fold, None, List::default());
    assert_eq!(
        header_cells(&frame)
            .iter()
            .map(|cell| cell.0.trim())
            .collect::<Vec<_>>(),
        ["", "in", "cost"]
    );
}

#[test]
fn zero_output_on_every_call_leaves_output_out_of_the_header() {
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t1"));
    for (generation, input) in [("g1", 12), ("g2", 34)] {
        let mut call = recorded(generation, "m", input, Some(0.25), None);
        call.tokens.output = 0;
        fold.recorded(Some(turn("t1")), call);
    }

    let frame = frame(&fold, None, List::default());
    let labels = header_cells(&frame)
        .iter()
        .map(|cell| cell.0.trim())
        .collect::<Vec<_>>();
    assert!(labels.contains(&"in"));
    assert!(!labels.contains(&"out"), "labels: {labels:?}");
}

#[test]
fn each_usage_column_is_shown_only_above_its_presence_threshold() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Column {
        Input,
        Output,
        CacheRead,
        CacheWrite,
        Billed,
        Subscription,
    }

    let cases: [(Column, &[&str]); 6] = [
        (
            Column::Input,
            &[
                "",
                "out",
                "cache read",
                "cache write",
                "billed",
                "subscription",
            ],
        ),
        (
            Column::Output,
            &[
                "",
                "in",
                "cache read",
                "cache write",
                "billed",
                "subscription",
            ],
        ),
        (
            Column::CacheRead,
            &["", "in", "out", "cache write", "billed", "subscription"],
        ),
        (
            Column::CacheWrite,
            &["", "in", "out", "cache read", "billed", "subscription"],
        ),
        (
            Column::Billed,
            &["", "in", "out", "cache read", "cache write", "cost"],
        ),
        (
            Column::Subscription,
            &["", "in", "out", "cache read", "cache write", "cost"],
        ),
    ];

    for (column, expected_headings) in cases {
        let set_threshold = |call: &mut UsageRecorded| {
            call.subscription = Some(false);
            match column {
                Column::Input => call.tokens.input = 0,
                Column::Output => call.tokens.output = 0,
                Column::CacheRead => call.tokens.cache_read = 0,
                Column::CacheWrite => {
                    call.tokens.cache_write = [("5m".to_owned(), 0)].into_iter().collect();
                }
                Column::Billed => call.cost = Some(0.0),
                Column::Subscription => {}
            }
        };

        let mut fold = UsageFold::default();
        let mut call = recorded("g1", "m", 12, Some(0.25), None);
        set_threshold(&mut call);
        fold.recorded(None, call);

        if column != Column::Subscription {
            let mut subscription = recorded("g2", "m", 12, Some(0.25), None);
            set_threshold(&mut subscription);
            subscription.cost = Some(0.25);
            subscription.subscription = Some(true);
            fold.recorded(None, subscription);
        }

        let frame = frame(&fold, None, List::default());
        let headings = header_cells(&frame)
            .iter()
            .map(|cell| cell.0.trim())
            .collect::<Vec<_>>();
        assert_eq!(headings, expected_headings, "{column:?}");
    }

    let mut all_zero = recorded("g1", "m", 0, Some(0.0), None);
    all_zero.tokens.output = 0;
    all_zero.tokens.cache_read = 0;
    all_zero.tokens.cache_write = [("5m".to_owned(), 0)].into_iter().collect();
    let mut fold = UsageFold::default();
    fold.recorded(None, all_zero);
    let frame = frame(&fold, None, List::default());
    let headings = header_cells(&frame)
        .iter()
        .map(|cell| cell.0.trim())
        .collect::<Vec<_>>();
    assert_eq!(headings, [""], "all-zero usage has no metric headings");
}

#[test]
fn zero_counts_in_kept_columns_are_muted_and_nonzero_counts_are_plain() {
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t1"));
    fold.turn_started(turn("t2"));
    let mut zero = recorded("g1", "m1", 12, Some(0.25), None);
    zero.tokens.output = 0;
    zero.tokens.cache_read = 0;
    zero.tokens.cache_write = [("5m".to_owned(), 0)].into_iter().collect();
    fold.recorded(Some(turn("t1")), zero);
    fold.recorded(Some(turn("t2")), recorded("g2", "m2", 34, Some(0.50), None));

    let frame = frame(&fold, None, List::default());
    for column in ["out", "cache read", "cache write"] {
        assert_eq!(
            usage_cell(&frame, "turn 1", column).2,
            Ink::Muted,
            "{column}"
        );
        assert_eq!(
            usage_cell(&frame, "turn 2", column).2,
            Ink::Plain,
            "{column}"
        );
    }
}

#[test]
fn zero_cost_cells_are_muted_and_nonzero_cost_cells_keep_value_ink() {
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t1"));
    fold.turn_started(turn("t2"));
    fold.recorded(Some(turn("t1")), recorded("g1", "m1", 12, Some(0.0), None));
    fold.recorded(Some(turn("t2")), recorded("g2", "m2", 34, Some(0.50), None));

    let frame = frame(&fold, None, List::default());
    assert_eq!(usage_cell(&frame, "turn 1", "cost").0.trim(), "–");
    assert_eq!(usage_cell(&frame, "turn 1", "cost").2, Ink::Muted);
    assert_eq!(usage_cell(&frame, "turn 2", "cost").0.trim(), "$0.50");
    assert_eq!(usage_cell(&frame, "turn 2", "cost").2, Ink::Plain);
}

#[test]
fn billed_only_costs_name_the_absent_subscription() {
    let mut fold = UsageFold::default();
    fold.recorded(None, recorded("g1", "m", 12, Some(0.25), None));

    let frame = frame(&fold, None, List::default());
    assert!(
        header_cells(&frame)
            .iter()
            .any(|cell| cell.0.trim() == "cost")
    );
    assert_eq!(table_note(&frame, "By model"), " · nothing on subscription");
}

#[test]
fn subscription_only_nonzero_costs_name_that_everything_was_subscribed() {
    let mut fold = UsageFold::default();
    let mut call = recorded("g1", "m", 12, Some(0.25), None);
    call.subscription = Some(true);
    fold.recorded(None, call);

    let frame = frame(&fold, None, List::default());
    assert!(
        header_cells(&frame)
            .iter()
            .any(|cell| cell.0.trim() == "cost")
    );
    assert_eq!(
        table_note(&frame, "By model"),
        " · all on subscription · nothing billed"
    );
}

#[test]
fn zero_cost_notes_distinguish_mixed_calls_from_all_subscription_calls() {
    let mut mixed = UsageFold::default();
    mixed.recorded(None, recorded("g1", "billed", 12, Some(0.0), None));
    let mut subscription = recorded("g2", "subscription", 34, Some(0.0), None);
    subscription.subscription = Some(true);
    mixed.recorded(None, subscription);
    let mixed_frame = frame(&mixed, None, List::default());
    assert_eq!(
        table_note(&mixed_frame, "By model"),
        " · nothing billed · nothing on subscription"
    );

    let mut all_subscription = UsageFold::default();
    let mut subscription = recorded("g3", "subscription", 56, Some(0.0), None);
    subscription.subscription = Some(true);
    all_subscription.recorded(None, subscription);
    let subscription_frame = frame(&all_subscription, None, List::default());
    assert_eq!(
        table_note(&subscription_frame, "By model"),
        " · all on subscription · nothing billed"
    );
}

#[test]
fn both_cost_kinds_keep_distinct_headers() {
    let mut fold = UsageFold::default();
    fold.recorded(None, recorded("g1", "model/billed", 1, Some(0.25), None));
    let mut subscription = recorded("g2", "model/subscription", 1, Some(0.75), None);
    subscription.subscription = Some(true);
    fold.recorded(None, subscription);

    let frame = frame(&fold, None, List::default());
    let headers = frame
        .rows
        .iter()
        .find(|row| row.iter().any(|cell| cell.0.trim() == "in"))
        .expect("a token header row");
    assert_eq!(
        headers.iter().map(|cell| cell.0.trim()).collect::<Vec<_>>(),
        [
            "",
            "in",
            "out",
            "cache read",
            "cache write",
            "billed",
            "subscription"
        ]
    );
}

#[test]
fn the_budget_row_is_last_dim_and_single_spaced() {
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t1"));
    fold.recorded(Some(turn("t1")), recorded("g1", "m", 1, Some(0.1), None));
    let frame = frame(&fold, Some(5.0), List::default());
    let last = frame.rows.last().expect("a last row");
    assert_eq!(last[0].0, "budget left $4.90 of $5.00");
    assert_eq!(last[0].2, crate::swapped::Ink::Muted);
}

#[test]
fn a_replacement_is_latest_in_every_total_but_stays_in_its_first_turn() {
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t1"));
    fold.turn_started(turn("t2"));
    fold.job_started(JobId("j1".to_owned()), "first delegate".to_owned());
    fold.delegate_started(&delegate("j1", "s_delegate", "model/old"));
    fold.job_started(JobId("j2".to_owned()), "second delegate".to_owned());
    fold.delegate_started(&delegate("j2", "s_other", "model/new"));
    fold.recorded(
        Some(turn("t1")),
        recorded("g1", "z/model", 10, Some(0.25), Some("s_delegate")),
    );
    fold.recorded(
        Some(turn("t2")),
        recorded("g1", "a/model", 20, Some(0.5), Some("s_other")),
    );

    let frame = frame(&fold, None, List::default());
    assert_eq!(row_cells(&frame, "turn 1")[1], "20");
    assert_eq!(
        row_cells(&frame, "turn 2"),
        ["turn 2", "–", "–", "–", "–", "–"]
    );
    assert_eq!(row_cells(&frame, "a/model")[1], "20");
    assert!(row_cells(&frame, "z/model").is_empty());
    let empty_delegate = frame
        .rows
        .iter()
        .find(|row| {
            row.first()
                .is_some_and(|cell| cell.0.trim().starts_with("◆ first delegate"))
        })
        .expect("a started delegate without calls still has a row");
    assert!(
        empty_delegate
            .iter()
            .skip(1)
            .all(|cell| cell.0.trim() == "–")
    );
    assert!(text(&fold, None).contains("◆ second delegate"));
}

#[test]
fn delegate_copies_use_the_started_label() {
    let mut fold = UsageFold::default();
    fold.job_started(JobId("j1".to_owned()), "review the diff".to_owned());
    fold.delegate_started(&delegate("j1", "s_delegate", "openai/gpt-y"));
    fold.recorded(
        None,
        recorded("g1", "openai/gpt-y", 1, Some(0.1), Some("s_delegate")),
    );
    let frame = frame(&fold, None, List::default());
    let label = frame
        .rows
        .iter()
        .filter_map(|row| row.first())
        .map(|cell| cell.0.trim())
        .find(|label| label.starts_with("◆ review the diff"))
        .expect("the started delegate's label is shown");
    assert!(label.ends_with('…'));
}

#[test]
fn an_origin_without_a_delegate_started_line_uses_its_session_id() {
    let mut fold = UsageFold::default();
    fold.recorded(None, recorded("g1", "m", 1, Some(0.1), Some("s_unknown")));
    assert!(text(&fold, None).contains("session s_unknown"));
}

#[test]
fn extension_calls_without_an_origin_belong_to_this_session() {
    let mut fold = UsageFold::default();
    let mut call = recorded("g1", "m", 1, Some(0.1), None);
    call.extension = Some("reviewer".to_owned());
    fold.recorded(None, call);
    fold.job_started(JobId("j1".to_owned()), "delegate".to_owned());
    fold.delegate_started(&delegate("j1", "s_delegate", "model/d"));
    let frame = frame(&fold, None, List::default());
    assert!(frame.rows.iter().any(|row| {
        row.first()
            .is_some_and(|cell| cell.0.trim() == "this session")
    }));
}

#[test]
fn calls_without_a_known_turn_are_listed_last() {
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t1"));
    fold.recorded(Some(turn("t1")), recorded("g1", "m", 1, Some(0.1), None));
    fold.turn_completed();
    fold.recorded(None, recorded("g2", "m", 2, Some(0.2), None));
    fold.recorded(
        Some(turn("unknown")),
        recorded("g3", "m", 3, Some(0.3), None),
    );
    let frame = frame(&fold, None, List::default());
    let outside = row_cells(&frame, "outside a turn");
    assert_eq!(
        outside,
        ["outside a turn", "5", "2k", "11k", "200", "$0.50"]
    );
    let lines = lines(&fold, None);
    let outside_at = lines
        .iter()
        .position(|line| line.trim_start().starts_with("outside a turn"))
        .expect("outside a turn is shown");
    let models = lines
        .iter()
        .position(|line| line.starts_with("By model"))
        .expect("models follow turns");
    assert!(outside_at < models);
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.trim_start().starts_with("outside a turn"))
            .count(),
        1
    );
    assert!(!lines.iter().any(|line| line.contains("turn unknown")));
}

#[test]
fn turn_numbers_follow_start_arrival_order() {
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t2"));
    fold.turn_started(turn("t1"));
    fold.recorded(Some(turn("t2")), recorded("g1", "m", 2, Some(0.1), None));
    fold.recorded(Some(turn("t1")), recorded("g2", "m", 1, Some(0.1), None));
    let frame = frame(&fold, None, List::default());
    let first = frame
        .rows
        .iter()
        .position(|row| row.first().is_some_and(|cell| cell.0.trim() == "turn 1"))
        .expect("the first arrival is numbered first");
    let second = frame
        .rows
        .iter()
        .position(|row| row.first().is_some_and(|cell| cell.0.trim() == "turn 2"))
        .expect("the second arrival is numbered second");
    assert!(first < second);
    assert_eq!(row_cells(&frame, "turn 1")[1], "2");
    assert_eq!(row_cells(&frame, "turn 2")[1], "1");
}

#[test]
fn models_are_listed_in_ascending_order() {
    let mut fold = UsageFold::default();
    fold.recorded(None, recorded("g1", "z/model", 1, Some(0.1), None));
    fold.recorded(None, recorded("g2", "a/model", 2, Some(0.2), None));
    let got = lines(&fold, None);
    let first = got
        .iter()
        .position(|line| line.trim_start().starts_with("a/model"));
    let second = got
        .iter()
        .position(|line| line.trim_start().starts_with("z/model"));
    assert!(first < second);
}

#[test]
fn each_entry_is_one_row_after_its_group_heading() {
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t1"));
    fold.job_started(JobId("j1".to_owned()), "delegate".to_owned());
    fold.delegate_started(&delegate("j1", "s_delegate", "model/d"));
    fold.recorded(Some(turn("t1")), recorded("g1", "m", 1, Some(0.1), None));
    let frame = frame(&fold, None, List::default());
    let got = lines(&fold, None);
    let groups = [
        ("By turn", "turn 1"),
        ("By model", "m"),
        ("By delegate", "this session"),
    ];
    let mut positions = Vec::new();
    for (heading, label) in groups {
        let at = frame
            .rows
            .iter()
            .position(|row| row.first().is_some_and(|cell| cell.0.trim() == heading))
            .expect(heading);
        assert!(
            frame
                .rows
                .get(at.saturating_add(2))
                .and_then(|row| row.first())
                .is_some_and(|cell| cell.0.trim() == label)
        );
        positions.push(at);
    }
    assert!(positions.windows(2).all(|pair| {
        got.get(pair[1].saturating_sub(1))
            .is_some_and(|line| line.is_empty())
    }));
    assert_eq!(row_cells(&frame, "session total")[0], "session total");
}

#[test]
fn null_billed_cost_reads_unknown() {
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t1"));
    fold.turn_started(turn("t2"));
    fold.recorded(Some(turn("t1")), recorded("g1", "m", 1, None, None));
    fold.recorded(Some(turn("t2")), recorded("g2", "n", 2, Some(0.25), None));
    let frame = frame(&fold, None, List::default());
    let unknown = row_cells(&frame, "turn 1");
    assert!(unknown.contains(&"unknown".to_owned()));
    let row = frame
        .rows
        .iter()
        .find(|row| row.first().is_some_and(|cell| cell.0.trim() == "turn 1"))
        .expect("the call with unknown billed cost is in turn 1");
    assert!(
        row.iter()
            .any(|cell| { cell.0.trim() == "unknown" && cell.2 == crate::swapped::Ink::Muted })
    );
    let summary = row_cells(&frame, "session total");
    assert!(summary.iter().any(|cell| cell == "$0.25"));
    assert!(summary.iter().any(|cell| cell == "+ unknown"));
    let total = row_cells(&frame, "total");
    assert!(total.iter().any(|cell| cell == "$0.25"));
    assert!(total.iter().any(|cell| cell == "+ unknown"));
}

#[test]
fn budget_left_counts_only_known_billed_cost_and_never_goes_below_zero() {
    let cases = [
        (Some(1.25), "$3.75 of $5.00"),
        (Some(5.0), "$0.00 of $5.00"),
        (Some(7.0), "$0.00 of $5.00"),
        (None, "$5.00 of $5.00"),
    ];
    for (cost, expected) in cases {
        let mut fold = UsageFold::default();
        fold.recorded(None, recorded("g1", "m", 1, cost, None));
        assert!(text(&fold, Some(5.0)).contains(&format!("budget left {expected}")));
    }
}

#[test]
fn budget_row_takes_the_billed_amount() {
    let mut rows = Vec::new();
    budget_row(&mut rows, Some(5.0), 1.25);
    assert_eq!(rows[0][0].0, "budget left $3.75 of $5.00");
    assert_eq!(rows[0][0].2, crate::swapped::Ink::Muted);
}

#[test]
fn subscription_cost_does_not_reduce_the_budget_left() {
    let mut fold = UsageFold::default();
    let mut call = recorded("g1", "m", 1, Some(4.0), None);
    call.subscription = Some(true);
    fold.recorded(None, call);
    assert!(text(&fold, Some(5.0)).contains("budget left $5.00 of $5.00"));
}

#[test]
fn no_budget_means_an_explanatory_row() {
    let mut fold = UsageFold::default();
    fold.recorded(None, recorded("g1", "m", 1, Some(0.1), None));
    let frame = frame(&fold, None, List::default());
    let last = frame.rows.last().expect("the budget row is last");
    assert_eq!(last[0].0, "no budget set (budget.usd)");
    assert_eq!(last[0].2, crate::swapped::Ink::Muted);
}

#[test]
fn an_empty_fold_says_no_model_calls_then_its_budget() {
    let fold = UsageFold::default();
    assert_eq!(
        lines(&fold, Some(5.0)),
        [
            "session total",
            "No model calls yet.",
            "budget left $5.00 of $5.00"
        ]
    );
}

#[test]
fn an_empty_fold_without_a_budget_still_names_the_budget_setting() {
    let fold = UsageFold::default();
    assert_eq!(
        lines(&fold, None),
        [
            "session total",
            "No model calls yet.",
            "no budget set (budget.usd)"
        ]
    );
}

#[test]
fn subscription_only_usage_screen_shows_a_zero_turn() {
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t1"));
    fold.turn_started(turn("t2"));
    let mut call = recorded("g1", "anthropic/claude-x", 1_234, Some(0.42), None);
    call.subscription = Some(true);
    fold.recorded(Some(turn("t1")), call);

    insta::assert_snapshot!(
        "usage_subscription_only_zero_turn_80x24",
        rendered_usage_screen(&fold, None)
    );
}

#[test]
fn billed_model_delegate_and_budget_share_the_usage_screen() {
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t1"));
    fold.job_started(JobId("j1".to_owned()), "review the change".to_owned());
    fold.delegate_started(&delegate("j1", "s_delegate", "anthropic/claude-x"));
    fold.recorded(
        Some(turn("t1")),
        recorded(
            "g1",
            "anthropic/claude-x",
            1_234,
            Some(0.42),
            Some("s_delegate"),
        ),
    );

    insta::assert_snapshot!(
        "usage_billed_model_delegate_budget_80x24",
        rendered_usage_screen(&fold, Some(5.0))
    );
}

#[test]
fn unknown_billed_cost_is_visible_on_the_usage_screen() {
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t1"));
    fold.recorded(
        Some(turn("t1")),
        recorded("g1", "anthropic/claude-x", 1_234, None, None),
    );

    insta::assert_snapshot!(
        "usage_unknown_billed_80x24",
        rendered_usage_screen(&fold, None)
    );
}

#[test]
fn the_usage_view_snapshot_is_rendered_through_the_shared_frame() {
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t1"));
    fold.recorded(
        Some(turn("t1")),
        recorded("g1", "anthropic/claude-x", 1_234, Some(0.12), None),
    );
    let frame = frame(&fold, Some(5.0), List::default());
    assert_eq!(frame.title, "Usage");
    assert_eq!(frame.command, "/usage");
    assert_eq!(
        frame.footer,
        "↑↓/PgUp/PgDn move · Enter go to turn · Esc close"
    );
    assert!(frame.footer_action);

    let area = Rect::new(0, 0, 80, 24);
    let (buffer, targets) = render_screen(&frame, area);
    let close = targets
        .iter()
        .find(|target| target.id == TargetId::View(Spot::Esc))
        .expect("the footer's Esc close text is clickable");
    assert_eq!(close.rect, Rect::new(39, 23, 9, 1));
    assert_eq!(
        targets
            .iter()
            .filter(|target| target.id == TargetId::View(Spot::Esc))
            .count(),
        1
    );
    insta::assert_snapshot!("usage_80x24", screen_text(&buffer, area));
}

#[test]
fn tables_start_with_a_session_total_and_end_multirow_sections_with_totals() {
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t1"));
    fold.turn_started(turn("t2"));
    fold.recorded(
        Some(turn("t1")),
        recorded("g1", "model/a", 1_200, Some(0.25), None),
    );
    fold.recorded(
        Some(turn("t2")),
        recorded("g2", "model/a", 800, Some(0.75), None),
    );

    let frame = frame(&fold, None, List::default());
    let first = frame.rows.first().expect("session summary row");
    assert_eq!(
        first.first().map(|cell| cell.0.trim()),
        Some("session total")
    );
    assert_eq!(
        first.first().map(|cell| cell.2),
        Some(crate::swapped::Ink::Muted)
    );
    assert!(
        first
            .iter()
            .any(|cell| cell.2 == crate::swapped::Ink::Strong)
    );

    let lines = lines(&fold, None);
    let by_turn = lines
        .iter()
        .position(|line| line.starts_with("By turn"))
        .expect("turn table heading");
    assert!(lines.get(by_turn.saturating_add(1)).is_some_and(|line| {
        let words: Vec<&str> = line.split_whitespace().collect();
        words.contains(&"in") && words.contains(&"out") && words.contains(&"cost")
    }));
    assert!(lines.iter().any(|line| line.starts_with("turn 1")));
    assert!(lines.iter().any(|line| line.starts_with("turn 2")));
    let rule = lines
        .iter()
        .enumerate()
        .skip(by_turn)
        .find(|(_, line)| line.starts_with('─'))
        .map(|(at, _)| at)
        .expect("a rule before a multirow table total");
    assert!(
        lines
            .get(rule.saturating_add(1))
            .is_some_and(|line| line.starts_with("total"))
    );
    assert_eq!(
        lines.last().map(String::as_str),
        Some("no budget set (budget.usd)")
    );
}

#[test]
fn a_one_row_table_has_no_total_and_delegates_need_a_started_delegate() {
    let mut fold = UsageFold::default();
    fold.recorded(None, recorded("g1", "model/a", 1, Some(0.25), None));
    let lines = lines(&fold, None);
    let by_model = lines
        .iter()
        .position(|line| line.starts_with("By model"))
        .expect("model table heading");
    let by_delegate = lines
        .iter()
        .position(|line| line.starts_with("By delegate"));
    let next = by_delegate.unwrap_or(lines.len());
    assert!(!lines[by_model..next].iter().any(|line| line == "total"));
    assert!(by_delegate.is_none());
}

#[test]
fn subcent_costs_and_budgets_match_documentation() {
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t1"));
    fold.recorded(
        Some(turn("t1")),
        recorded("g1", "anthropic/claude-x", 1_234, Some(0.0018), None),
    );

    let shown = rendered_usage_screen(&fold, Some(0.0045));
    assert!(
        shown.contains("$0.0018"),
        "sub-cent usage cost is visible: {shown}"
    );
    assert!(
        shown.contains("budget left $0.0027 of $0.0045"),
        "sub-cent budget and remaining amount are visible: {shown}"
    );
}

#[test]
fn at_sixty_columns_the_subscription_column_is_cut_as_the_doc_says() {
    // Both cost columns at 60 columns: the subscription column is cut
    // at the right edge, its heading drawn as "sub" and its values not
    // drawn (`docs/tui.md`, "Swapped views").
    let mut fold = UsageFold::default();
    fold.turn_started(turn("t1"));
    fold.recorded(
        Some(turn("t1")),
        recorded("g1", "anthropic/claude-x", 1_234, Some(0.42), None),
    );
    let mut call = recorded("g2", "anthropic/claude-sub", 1_234, Some(0.10), None);
    call.subscription = Some(true);
    fold.recorded(Some(turn("t1")), call);
    let frame = frame(&fold, Some(5.0), List::default());
    let area = Rect::new(0, 0, 60, 24);
    let (buffer, _) = render_screen(&frame, area);
    let shown = screen_text(&buffer, area);
    let heading = shown
        .lines()
        .find(|line| line.contains("billed"))
        .unwrap_or_else(|| panic!("a heading row: {shown}"));
    assert!(heading.ends_with("billed sub"), "{heading:?}");
    assert!(!shown.contains("$0.10"), "{shown}");
}
