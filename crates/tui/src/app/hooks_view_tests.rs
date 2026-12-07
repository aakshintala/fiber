//! Tests for the `/hooks` view: the three ruled columns at the TUI's
//! 40-column floor and the empty-state text.

use contract::events::HookInfo;

use super::frame;
use crate::swapped::{Ink, List};

fn hook(extension: &str, point: &str, on_failure: &str) -> HookInfo {
    HookInfo::Hook {
        extension: extension.to_owned(),
        entry: None,
        point: point.to_owned(),
        on_failure: on_failure.to_owned(),
        phase: None,
    }
}

/// The policy column stays whole at 40 columns while the source and the
/// point truncate to the room that is left. Dropping the policy would hide
/// whether the hook blocks; dropping a column would break the ruling. The
/// three columns, their order and the empty-state text follow `docs/tui.md`,
/// "Swapped views".
#[test]
fn the_policy_column_stays_whole_at_forty_columns() {
    let rows = vec![
        hook(
            "a-very-long-extension-name-that-overflows",
            "before_tool_with_a_long_point_name",
            "non-blocking",
        ),
        HookInfo::Watcher {
            extension: "ext".to_owned(),
            entry: None,
            kinds: vec!["turn_completed".to_owned(), "turn_started".to_owned()],
        },
        HookInfo::Hook {
            extension: "hooks".to_owned(),
            entry: Some("audit".to_owned()),
            point: "after_tool".to_owned(),
            on_failure: "blocking".to_owned(),
            phase: Some("sanitize".to_owned()),
        },
    ];
    let frame = frame(&rows, List::default(), 40);
    assert_eq!(frame.footer, "↑↓ move · PageUp/PageDown move · Esc close");
    assert_eq!(frame.rows.len(), 3);
    let lines: Vec<&str> = frame.rows.iter().map(|cells| cells[0].0.as_str()).collect();
    // Every row keeps its whole policy: truncating it would hide whether
    // the hook blocks.
    assert!(lines[0].ends_with("non-blocking"), "{lines:?}");
    assert!(lines[1].ends_with("watcher"), "{lines:?}");
    assert!(lines[2].ends_with("blocking"), "{lines:?}");
    // The declared entry names the source, and the watcher joins its
    // kinds with `", "`, truncated to fit.
    assert!(lines[2].contains("audit"), "{lines:?}");
    assert!(
        lines[0].contains("…") || lines[1].contains("…"),
        "long text truncates instead of hiding the policy: {lines:?}"
    );
    // Flipping the policy to a truncated prefix would still end with a
    // policy word part; the whole word pins it.
    assert!(!lines[0].ends_with("non-blockin"), "{lines:?}");
    // Each row keeps its exact cells at 40 columns: the room the fixed
    // gutter, separators and policy leave decides both cut points, so
    // shrinking the fixed part would move them.
    assert_eq!(
        lines,
        [
            "  a-very-lo… · before_to… · non-blocking",
            "  ext · turn_complet… · watcher",
            "  audit · after_tool · blocking",
        ]
    );
    // The ink follows the policy, not the bar: dropping either policy arm
    // would dim its row.
    let inks: Vec<Ink> = frame.rows.iter().map(|cells| cells[0].2).collect();
    assert_eq!(
        inks,
        [Ink::Plain, Ink::Muted, Ink::Role(crate::theme::Role::Error),]
    );
    // A short row at 40 columns keeps its source and point whole while
    // the policy stays whole.
    let short = super::frame(
        &[hook("ext", "before_tool", "blocking")],
        List::default(),
        40,
    );
    let line = &short.rows[0][0].0;
    assert!(line.ends_with("blocking"), "{line}");
    assert!(line.contains("ext"), "{line}");
    assert!(line.contains("before_tool"), "{line}");
}

/// With none registered, the view says exactly `No hooks.` (`docs/tui.md`,
/// "Swapped views").
#[test]
fn an_empty_session_says_no_hooks() {
    let frame = frame(&[], List::default(), 40);
    assert_eq!(frame.footer, "↑↓ move · PageUp/PageDown move · Esc close");
    assert_eq!(frame.rows.len(), 1);
    assert_eq!(frame.rows[0][0].0, "No hooks.");
}
