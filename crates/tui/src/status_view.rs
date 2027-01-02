//! The `/status` view: what the terminal already holds about the session
//! on screen, in three named groups, asking
//! nothing (`docs/tui.md`,
//! "Swapped views").

use contract::SessionId;
use contract::events::SessionStatus;
use contract::shapes::Usage;

use crate::format::{count, money, width as cells_of};
use crate::swapped::{Frame, Ink, List, Spot, body_width, compact};
use crate::text::cut;
use crate::theme::Role;

/// What the view draws from: the session's latest `session_status`, the
/// credential its latest build names, and the terminal's launch.
pub(crate) struct Facts<'a> {
    /// The session on screen.
    pub(crate) session: Option<&'a SessionId>,
    /// Its latest `session_status`.
    pub(crate) status: Option<&'a SessionStatus>,
    /// The credential label of its latest `preamble_built` or
    /// `model_changed`: `None` before either, `Some(None)` when the
    /// provider takes no credential.
    pub(crate) credential: Option<Option<&'a str>>,
    /// The listed hub's name on a remote terminal; `None` on this machine.
    pub(crate) hub: Option<&'a str>,
    /// Fiber's version, from the launch.
    pub(crate) version: Option<&'a str>,
    /// The permission mode of the session on screen.
    pub(crate) mode: &'a str,
}

/// One cell of a row.
type Cell = (String, Option<Spot>, Ink);

/// A label's column, after its two-column indent: the longest label and a
/// space.
const NAME: usize = 12;

/// The context bar's cells, as on the Session status card.
const BAR: u64 = 17;

/// The Session, Model and Fiber groups, each a heading and its labelled
/// rows, a value reading "not known yet" dim until it arrives. In a view
/// `width` wide a row that does not fit ends in "…"; width 0, which only
/// counts rows and reads text, cuts nothing.
pub(crate) fn frame(facts: &Facts<'_>, list: List, width: u16) -> Frame {
    let status = facts.status;
    let mut rows = vec![
        heading("Session"),
        entry(
            "id",
            facts
                .session
                .map(|session| vec![cell(session.0.clone(), Ink::Role(Role::Info))]),
        ),
        entry(
            "name",
            status.map(|status| vec![cell(status.name.clone(), Ink::Plain)]),
        ),
        entry("workspace", status.map(workspace)),
        entry("activity", status.map(activity)),
        Vec::new(),
        heading("Model"),
        entry("model", status.map(model)),
        entry(
            "credential",
            facts
                .credential
                .map(|label| vec![cell(label.unwrap_or("none"), Ink::Plain)]),
        ),
        entry(
            "context",
            status
                .and_then(|status| status.context.as_ref())
                .map(|fill| context(fill.tokens, fill.window)),
        ),
        entry("spend", status.map(|status| spend(&status.spend))),
        Vec::new(),
        heading("Fiber"),
        entry("permissions", Some(vec![cell(facts.mode, Ink::Plain)])),
        entry("hub", Some(hub(facts.hub, status))),
        entry(
            "version",
            facts.version.map(|version| vec![cell(version, Ink::Plain)]),
        ),
    ];
    if width > 0 {
        let room = body_width(usize::from(width));
        for row in &mut rows {
            fit(row, room);
        }
    }
    Frame {
        footer_action: true,
        title: "Status".to_owned(),
        command: "/status".to_owned(),
        rows,
        list,
        footer: "↑↓/PgUp/PgDn move · Esc close".to_owned(),
        ..Frame::new()
    }
}

fn cell(text: impl Into<String>, ink: Ink) -> Cell {
    (text.into(), None, ink)
}

/// A secondary part after " · ", dim.
fn aside(text: impl std::fmt::Display) -> Cell {
    cell(format!(" · {text}"), Ink::Muted)
}

fn heading(name: &str) -> Vec<Cell> {
    vec![cell(name, Ink::Heading)]
}

/// One row: `name` muted in its column, then `value`, or "not known yet"
/// dim when it has not arrived.
fn entry(name: &str, value: Option<Vec<Cell>>) -> Vec<Cell> {
    let mut row = vec![cell(format!("  {name:<NAME$}"), Ink::Role(Role::Muted))];
    row.extend(value.unwrap_or_else(|| vec![cell("not known yet", Ink::Muted)]));
    row
}

/// Cuts the row to `room` columns, ending in "…" where it does not fit.
fn fit(row: &mut Vec<Cell>, mut room: usize) {
    let total: usize = row.iter().map(|(text, _, _)| cells_of(text)).sum();
    if total <= room {
        return;
    }
    // A column is kept for the "…" until the cell that overflows takes it.
    let mut kept = 0;
    for (text, _, _) in row.iter_mut() {
        kept += 1;
        let wide = cells_of(text);
        if wide < room {
            room -= wide;
            continue;
        }
        *text = cut(&format!("{text}…"), room, "…");
        break;
    }
    row.truncate(kept);
}

/// The workspace path, with its branch in a git repository.
fn workspace(status: &SessionStatus) -> Vec<Cell> {
    let mut cells = vec![cell(status.workspace.clone(), Ink::Role(Role::Info))];
    if let Some(git) = &status.git {
        cells.push(cell(" · ", Ink::Muted));
        cells.push(cell(
            git.branch.as_deref().unwrap_or("detached"),
            Ink::Role(Role::Secondary),
        ));
    }
    cells
}

/// The turns and the calls, or the calls alone when the session reports
/// no turn count.
fn activity(status: &SessionStatus) -> Vec<Cell> {
    let calls = count(status.calls, "call", "calls");
    match status.turns {
        Some(turns) => vec![
            cell(count(turns, "turn", "turns"), Ink::Plain),
            aside(calls),
        ],
        None => vec![cell(calls, Ink::Plain)],
    }
}

/// The model, with its thinking level when it has one.
fn model(status: &SessionStatus) -> Vec<Cell> {
    let mut cells = vec![cell(status.model.clone(), Ink::Plain)];
    if let Some(level) = &status.thinking {
        cells.push(aside(format_args!("thinking {level}")));
    }
    cells
}

/// The bar of the window in use, then the context size, model window and
/// share. Any context at all fills one cell.
fn context(tokens: u64, window: u64) -> Vec<Cell> {
    let share = |of: u64| tokens.saturating_mul(of).checked_div(window).unwrap_or(0);
    let filled = share(BAR).clamp(u64::from(tokens > 0), BAR);
    let bar = |cells: u64| "▆".repeat(usize::try_from(cells).unwrap_or(0));
    vec![
        cell(bar(filled), Ink::Role(Role::Accent)),
        cell(bar(BAR - filled), Ink::Role(Role::Rule)),
        cell(
            format!("  {} of {} tokens", compact(tokens), compact(window)),
            Ink::Plain,
        ),
        aside(format_args!("{}%", share(100))),
    ]
}

/// The billed and subscription spend, delegates included, in the `/usage`
/// view's words.
fn spend(spend: &Usage) -> Vec<Cell> {
    let on_subscription = (spend.subscription_cost > 0.0)
        .then(|| format!("{} on subscription", money(spend.subscription_cost)));
    let billed = match spend.cost {
        None => Some("unknown billed".to_owned()),
        Some(cost) if cost > 0.0 => Some(format!("{} billed", money(cost))),
        Some(_) => None,
    };
    let (first, second) = match (billed, on_subscription) {
        (Some(billed), Some(sub)) => (billed, sub),
        (Some(billed), None) => (billed, "nothing on subscription".to_owned()),
        (None, Some(sub)) => (sub, "nothing billed".to_owned()),
        (None, None) => (
            "nothing billed".to_owned(),
            "nothing on subscription".to_owned(),
        ),
    };
    vec![cell(first, Ink::Plain), aside(second)]
}

/// The hub, with the attached `full` connections once a status counts them.
fn hub(name: Option<&str>, status: Option<&SessionStatus>) -> Vec<Cell> {
    let mut cells = vec![cell(name.unwrap_or("this machine"), Ink::Plain)];
    if let Some(status) = status {
        let terminals = count(
            u64::from(status.clients),
            "terminal attached",
            "terminals attached",
        );
        cells.push(aside(terminals));
    }
    cells
}

#[cfg(test)]
#[path = "status_view_tests.rs"]
mod tests;
