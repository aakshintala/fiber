//! Projected inputs for the built-in session-view slots (`docs/tui.md`, "The slots").

use serde_json::{Map, Value, json};

use super::App;
use super::session_views::Open;
use crate::context_view::Compaction;
use crate::ext::ValueInput;

/// The `/context` view's slot.
pub(crate) const CONTEXT: &str = "view:context";

/// Whether the open session view is `/context`.
pub(crate) fn context_open(app: &App) -> bool {
    matches!(app.session_views.open, Some(Open::Context(_)))
}

/// The slot and source-value table for the currently open session view.
pub(crate) fn input(app: &App, flat: bool) -> Option<(&'static str, ValueInput)> {
    let open = app.session_views.open.as_ref()?;
    let (slot, mut value) = match open {
        Open::Usage(_) => {
            let mut value = app.session_views.usage.slot_value();
            if let Some(budget) = app.panel_state.budget() {
                insert(&mut value, "budget", json!(budget));
            }
            ("view:usage", value)
        }
        Open::Quota(_) => (
            "view:quota",
            json!({
                "rows": app.panel_state.quota.rows,
                "notice_at": app.panel_state.quota.notice_at,
                "fetching": app.panel_state.quota.fetching(),
            }),
        ),
        Open::Context(_) => {
            let mut value = app.session_views.context.slot_value();
            let rate = app.session_views.rate.rate();
            let (tokens, bytes) = rate.source_values();
            let mut rate_value = json!({"input_bytes": bytes});
            if let Some(tokens) = tokens {
                insert(&mut rate_value, "input_tokens", json!(tokens));
            }
            insert(&mut value, "rate", rate_value);
            if let Some(sized) = context_sized(app) {
                insert(&mut value, "sized", sized);
            }
            (CONTEXT, value)
        }
        Open::Status(_) => ("view:status", status_value(app)),
        Open::Files(_) => ("view:diff", diff_value(app)),
        Open::ReleaseNotes(_) => (
            "view:release_notes",
            json!({
                "changelog": app.home.launch.release_notes,
                "version": app.home.launch.version,
            }),
        ),
        Open::Delegates(_) => (
            "view:running_delegates",
            json!({"rows": running_delegates(app)}),
        ),
        Open::Jobs(_) => ("view:jobs", json!({"rows": running_jobs(app)})),
        Open::AllDelegates(_) => ("view:delegates", json!({"rows": all_delegates(app)})),
        Open::Call(_) => ("view:call", app.call_view()?.slot_value(flat)),
        Open::Rewind(_) => (
            "view:rewind",
            app.rewind.slot_value(&app.rewind_stopping(), flat),
        ),
        Open::Hooks(_) => (
            "view:hooks",
            json!({"rows": app.session_views.hooks_rows.as_deref().unwrap_or(&[])}),
        ),
    };
    insert(&mut value, "flat", json!(flat));
    Some((slot, ValueInput::new(value, flat)))
}

fn context_sized(app: &App) -> Option<Value> {
    let session = app.session()?;
    let status = app.panel_state.status_for(session)?;
    let context = status.context.as_ref()?;
    let window = app.panel_state.window_for(session)?;
    let trigger = match app.panel_state.compaction() {
        Compaction::At(point) => json!({"kind": "at", "tokens": point}),
        Compaction::Off => json!({"kind": "off"}),
        Compaction::Unknown => json!({"kind": "unknown"}),
    };
    Some(json!({
        "total": context.tokens,
        "window": window,
        "trigger": trigger,
    }))
}

fn status_value(app: &App) -> Value {
    let mut value = Map::new();
    if let Some(session) = app.session() {
        value.insert("session".to_owned(), json!(session));
    }
    if let Some(status) = app.panel_state.status() {
        value.insert("status".to_owned(), status_value_source(status));
    }
    if let Some(credential) = app.panel_state.credential() {
        value.insert("credential".to_owned(), json!(credential.unwrap_or("none")));
    }
    if let crate::LaunchLocation::Remote { hub } = &app.home.launch.location {
        value.insert("hub".to_owned(), json!(hub));
    }
    value.insert("version".to_owned(), json!(app.home.launch.version));
    Value::Object(value)
}

fn status_value_source(status: &contract::events::SessionStatus) -> Value {
    let mut value = json!({
        "name": status.name,
        "workspace": status.workspace,
        "model": status.model,
        "calls": status.calls,
        "clients": status.clients,
        "spend": {"subscription_cost": status.spend.subscription_cost},
    });
    if let Some(thinking) = &status.thinking {
        insert(&mut value, "thinking", json!(thinking));
    }
    if let Some(branch) = status.git.as_ref().and_then(|git| git.branch.as_ref()) {
        insert(&mut value, "git", json!({"branch": branch}));
    }
    if let Some(context) = &status.context {
        insert(
            &mut value,
            "context",
            json!({"tokens": context.tokens, "window": context.window}),
        );
    }
    if let Some(cost) = status.spend.cost
        && let Some(spend) = value.get_mut("spend").and_then(Value::as_object_mut)
    {
        spend.insert("cost".to_owned(), json!(cost));
    }
    if let Some(turns) = status.turns {
        insert(&mut value, "turns", json!(turns));
    }
    value
}

fn diff_value(app: &App) -> Value {
    let mut value = json!({
        "changes": app.panel_state.changes(),
        "no_diff": app.session_views.no_diff,
    });
    if let Some((path, diff)) = &app.session_views.diff {
        let chosen = match diff {
            crate::changed_files_view::Diff::Reading => json!({"state": "reading"}),
            crate::changed_files_view::Diff::Lines { lines, cut } => {
                let mut shown = json!({"state": "lines", "lines": lines});
                if let Some(cut) = cut {
                    insert(&mut shown, "cut", json!(cut));
                }
                shown
            }
            crate::changed_files_view::Diff::Empty => json!({"state": "empty"}),
            crate::changed_files_view::Diff::Failed(message) => {
                json!({"state": "failed", "message": message})
            }
        };
        let chosen_value = json!({"path": path, "diff": chosen});
        insert(&mut value, "chosen", chosen_value);
    }
    if let Some(figures) = &app.session_views.figures {
        let mut answer = json!({"raw": figures.raw, "lines": figures.lines});
        if let Some(tracking) = &app.session_views.tracking {
            insert(
                &mut answer,
                "tracking",
                json!({
                    "untracked": tracking.untracked,
                    "added": tracking.added,
                    "deleted": tracking.deleted,
                    "counts": tracking.counts,
                }),
            );
        }
        insert(&mut value, "figures", answer);
    }
    if let Some(root) = app.workspace_root() {
        insert(&mut value, "root", json!(root.to_string_lossy()));
    }
    if let Some(viewed) = app.workspace() {
        insert(&mut value, "viewed", json!(viewed.to_string_lossy()));
    }
    value
}

fn running_delegates(app: &App) -> Vec<Value> {
    app.panel_state
        .running_delegates()
        .into_iter()
        .map(|(started, description)| {
            let mut row = json!({
                "started": delegate_started_value(started),
                "description": description,
            });
            if let Some(at) = app.started_of_job(&started.job_id) {
                insert(&mut row, "started_at", json!(at));
            }
            if let Some(status) = app
                .delegate_row(&started.delegate_session_id)
                .and_then(|row| row.status.as_ref())
            {
                insert(&mut row, "status", delegate_status_value(status));
            }
            row
        })
        .collect()
}

fn running_jobs(app: &App) -> Vec<Value> {
    app.panel_state
        .running_jobs()
        .into_iter()
        .map(|(id, description)| {
            let mut row = json!({"id": id, "description": description});
            if let Some(at) = app.started_of_job(id) {
                insert(&mut row, "started_at", json!(at));
            }
            row
        })
        .collect()
}

fn all_delegates(app: &App) -> Vec<Value> {
    let mut rows = running_delegates(app);
    for row in &mut rows {
        insert(row, "state", json!("running"));
    }
    rows.extend(app.panel_state.finished_delegates().into_iter().map(
        |(started, description, outcome)| {
            let mut row = json!({
                "state": "finished",
                "started": {"job_id": started.job_id},
                "description": description,
                "outcome": outcome,
            });
            if let (Some((calls, _)), Some((started_at, ended_at))) = (
                app.panel_state.finished_figures(&started.job_id),
                app.panel_state.finished_times(&started.job_id),
            ) {
                insert(
                    &mut row,
                    "figures",
                    json!({"calls": calls, "started_at": started_at, "ended_at": ended_at}),
                );
            }
            if let Some((billed, subscription)) = app.panel_state.finished_cost(&started.job_id) {
                let mut cost = Map::new();
                if let Some(billed) = billed {
                    cost.insert("billed".to_owned(), json!(billed));
                }
                cost.insert("subscription".to_owned(), json!(subscription));
                insert(&mut row, "cost", Value::Object(cost));
            }
            row
        },
    ));
    rows
}

fn delegate_started_value(started: &contract::events::DelegateStarted) -> Value {
    json!({
        "job_id": started.job_id,
        "delegate_session_id": started.delegate_session_id,
        "model": started.model,
    })
}

fn delegate_status_value(status: &contract::events::SessionStatus) -> Value {
    let mut value = json!({
        "model": status.model,
        "calls": status.calls,
        "spend": {"subscription_cost": status.spend.subscription_cost},
    });
    if let Some(cost) = status.spend.cost
        && let Some(spend) = value.get_mut("spend").and_then(Value::as_object_mut)
    {
        spend.insert("cost".to_owned(), json!(cost));
    }
    if let Some(thinking) = &status.thinking {
        insert(&mut value, "thinking", json!(thinking));
    }
    if let Some(context) = &status.context {
        insert(
            &mut value,
            "context",
            json!({"tokens": context.tokens, "window": context.window}),
        );
    }
    value
}

fn insert(value: &mut Value, key: &str, field: Value) {
    if let Some(table) = value.as_object_mut() {
        table.insert(key.to_owned(), field);
    }
}

#[cfg(test)]
#[path = "session_view_slots_tests.rs"]
mod tests;
