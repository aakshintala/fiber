//! The `/status` view: what the terminal already holds about the session
//! on screen, one named row each, asking nothing (`docs/tui.md`,
//! "Swapped views").

use contract::SessionId;
use contract::events::SessionStatus;

use crate::format::money;
use crate::swapped::{Frame, Ink, List, Spot, compact};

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
}

/// The rows' label column: one cell per label character, then two spaces.
const LABEL: usize = 12;

/// The status facts, grouped by what they describe.
pub(crate) fn frame(facts: &Facts<'_>, list: List) -> Frame {
    let status = facts.status;
    let rows = vec![
        group("Session"),
        label_value(
            "id",
            facts.session.map(|session| session.0.clone()),
            Ink::Role(crate::theme::Role::Info),
        ),
        label_value("name", status.map(|status| status.name.clone()), Ink::Plain),
        workspace_row(status),
        label_value("activity", status.map(turns), Ink::Plain),
        group("Model"),
        model_row(status),
        label_value(
            "credential",
            facts
                .credential
                .map(|label| label.unwrap_or("none").to_owned()),
            Ink::Plain,
        ),
        context_row(status),
        spend_row(status),
        group("Fiber"),
        label_value("permissions", Some("auto".to_owned()), Ink::Plain),
        hub_row(facts.hub, status),
        label_value("version", facts.version.map(str::to_owned), Ink::Plain),
    ];

    Frame {
        joins: Vec::new(),
        chrome: None,
        title: "Status".to_owned(),
        command: "/status".to_owned(),
        rows,
        list,
        below: Vec::new(),
        field: None,
        footer: String::new(),
    }
}

fn group(name: &str) -> Vec<(String, Option<Spot>, Ink)> {
    vec![(name.to_owned(), None, Ink::Heading)]
}

fn label_value(name: &str, value: Option<String>, ink: Ink) -> Vec<(String, Option<Spot>, Ink)> {
    let label = format!("{name:<LABEL$}");
    match value {
        Some(value) => vec![(label, None, Ink::Muted), (value, None, ink)],
        None => vec![
            (label, None, Ink::Muted),
            ("not known yet".to_owned(), None, Ink::Muted),
        ],
    }
}

fn workspace_row(status: Option<&SessionStatus>) -> Vec<(String, Option<Spot>, Ink)> {
    let label = format!("{:<LABEL$}", "workspace");
    let Some(status) = status else {
        return vec![
            (label, None, Ink::Muted),
            ("not known yet".to_owned(), None, Ink::Muted),
        ];
    };
    let mut row = vec![
        (label, None, Ink::Muted),
        (
            status.workspace.clone(),
            None,
            Ink::Role(crate::theme::Role::Info),
        ),
    ];
    if let Some(git) = &status.git {
        if let Some(branch) = &git.branch {
            row.push((" · ".to_owned(), None, Ink::Muted));
            row.push((
                branch.clone(),
                None,
                Ink::Role(crate::theme::Role::Secondary),
            ));
        } else {
            row.push((" · detached".to_owned(), None, Ink::Muted));
        }
    }
    row
}

fn model_row(status: Option<&SessionStatus>) -> Vec<(String, Option<Spot>, Ink)> {
    let label = format!("{:<LABEL$}", "model");
    let Some(status) = status else {
        return vec![
            (label, None, Ink::Muted),
            ("not known yet".to_owned(), None, Ink::Muted),
        ];
    };
    let mut row = vec![
        (label, None, Ink::Muted),
        (status.model.clone(), None, Ink::Plain),
    ];
    if let Some(level) = &status.thinking {
        row.push((" · ".to_owned(), None, Ink::Muted));
        row.push((format!("thinking {level}"), None, Ink::Muted));
    }
    row
}

fn context_row(status: Option<&SessionStatus>) -> Vec<(String, Option<Spot>, Ink)> {
    let label = format!("{:<LABEL$}", "context");
    let Some(context) = status.and_then(|status| status.context.as_ref()) else {
        return vec![
            (label, None, Ink::Muted),
            ("not known yet".to_owned(), None, Ink::Muted),
        ];
    };
    let percent = if context.window == 0 {
        0
    } else {
        (u128::from(context.tokens)
            .saturating_mul(100)
            .saturating_add(u128::from(context.window) / 2)
            / u128::from(context.window))
        .min(100) as usize
    };
    let filled = if context.window == 0 {
        0
    } else {
        (u128::from(context.tokens).saturating_mul(10) / u128::from(context.window)).min(10)
            as usize
    };
    let fill_role = if percent >= 85 {
        crate::theme::Role::Error
    } else if percent >= 60 {
        crate::theme::Role::Warning
    } else {
        crate::theme::Role::Accent
    };
    let mut row = vec![(label, None, Ink::Muted)];
    row.push(("▆".repeat(filled), None, Ink::Role(fill_role)));
    row.push((
        "▆".repeat(10usize.saturating_sub(filled)),
        None,
        Ink::Role(crate::theme::Role::Rule),
    ));
    row.push((
        format!(
            "  {} of {} tokens",
            compact(context.tokens),
            compact(context.window)
        ),
        None,
        Ink::Plain,
    ));
    row.push((format!(" · {percent}%"), None, Ink::Muted));
    row
}

fn spend_row(status: Option<&SessionStatus>) -> Vec<(String, Option<Spot>, Ink)> {
    let label = format!("{:<LABEL$}", "spend");
    let Some(spend) = status.map(|status| &status.spend) else {
        return vec![
            (label, None, Ink::Muted),
            ("not known yet".to_owned(), None, Ink::Muted),
        ];
    };
    let mut row = vec![(label, None, Ink::Muted)];
    if spend.subscription_cost > 0.0 {
        row.push((
            format!("{} on subscription", money(spend.subscription_cost)),
            None,
            Ink::Plain,
        ));
        row.push((" · ".to_owned(), None, Ink::Muted));
    }
    let (billed_text, billed_ink) = match spend.cost {
        None => ("not known yet billed".to_owned(), Ink::Muted),
        Some(0.0) => ("nothing billed".to_owned(), Ink::Muted),
        Some(cost) => (format!("{} billed", money(cost)), Ink::Plain),
    };
    row.push((billed_text, None, billed_ink));
    row
}

fn hub_row(hub: Option<&str>, status: Option<&SessionStatus>) -> Vec<(String, Option<Spot>, Ink)> {
    let label = format!("{:<LABEL$}", "hub");
    let mut row = vec![
        (label, None, Ink::Muted),
        (hub.unwrap_or("this machine").to_owned(), None, Ink::Plain),
    ];
    if let Some(status) = status {
        row.push((" · ".to_owned(), None, Ink::Muted));
        row.push((
            format!(
                "{} terminal{} attached",
                status.clients,
                if status.clients == 1 { "" } else { "s" }
            ),
            None,
            Ink::Muted,
        ));
    }
    row
}

/// The turns and the calls, or the calls alone when the session reports
/// no turn count.
fn turns(status: &SessionStatus) -> String {
    let calls = plural(status.calls, "call");
    match status.turns {
        Some(turns) => format!("{} · {calls}", plural(turns, "turn")),
        None => calls,
    }
}

/// `count` and `noun`, plural unless one.
fn plural(count: u64, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

#[cfg(test)]
#[path = "status_view_tests.rs"]
mod tests;
