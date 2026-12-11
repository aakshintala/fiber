//! The `/doctor` view (`docs/tui.md`, "Swapped views"): it renders the
//! shared structured report, without parsing the CLI's text output.

use std::path::{Path, PathBuf};

use contract::feedback::{
    DoctorCredential, DoctorCredentialSource, DoctorHubState, DoctorReadiness, DoctorReport,
    DoctorVerdict, doctor_reviewer_line,
};

use crate::keys::Key;
use crate::settings_view::Act;
use crate::swapped::{Frame, Ink, List, Spot};
use crate::theme::Role;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Detail {
    Path,
    Variables,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Action {
    Path,
    Variables,
    Open(PathBuf),
}

#[derive(Debug, Clone)]
struct Row {
    text: String,
    ink: Ink,
    action: Option<Action>,
}

/// `/doctor`'s report and the view's current focus or detail page.
#[derive(Debug)]
pub(crate) struct Doctor {
    /// The typed report shared with the CLI.
    report: DoctorReport,
    /// The focused action on the root page.
    list: List,
    /// The detail page that is open, if any.
    detail: Option<Detail>,
    /// The first detail row shown while scrolling.
    detail_top: usize,
}

impl Doctor {
    /// Opens the view with the accepted report and focuses its first action.
    pub(crate) fn open(report: DoctorReport) -> Self {
        let mut doctor = Self {
            report,
            list: List::default(),
            detail: None,
            detail_top: 0,
        };
        let (rows, _) = doctor.root_rows(80);
        let actions = action_rows(&rows);
        if let Some(first) = actions.first() {
            doctor.list.select(*first, rows.len(), usize::MAX);
        }
        doctor
    }

    /// Handles the view's keys, opening details or a local diagnostic file.
    pub(crate) fn key(&mut self, key: &Key, width: usize, height: usize) -> Act {
        if *key == Key::Esc {
            if self.detail.take().is_some() {
                self.detail_top = 0;
                return Act::Stay;
            }
            return Act::Close;
        }
        if self.detail.is_some() {
            self.detail_key(key, width, height);
            return Act::Stay;
        }
        if *key == Key::Enter {
            return self.activate(self.list.selected(), width, height);
        }
        let (rows, _) = self.root_rows(width);
        let actions = action_rows(&rows);
        let frame = self.frame(width, height);
        let shown = crate::swapped::rows_height(&frame, height);
        if matches!(key, Key::Up | Key::Down) && !actions.is_empty() {
            self.list.key_over(key, rows.len(), shown, &actions);
        } else if matches!(key, Key::PageUp | Key::PageDown) {
            self.root_page(*key == Key::PageUp, rows.len(), shown, &actions);
        }
        Act::Stay
    }

    /// Scrolls the root rows or the open detail page by one wheel step.
    pub(crate) fn wheel(&mut self, up: bool, width: usize, height: usize) -> Act {
        if self.detail.is_some() {
            self.detail_wheel(up, width, height);
            return Act::Stay;
        }
        let (rows, _) = self.root_rows(width);
        let actions = action_rows(&rows);
        let frame = self.frame(width, height);
        let shown = crate::swapped::rows_height(&frame, height);
        let (selected, top) = crate::swapped::wheel_targets_window(
            up,
            self.list.selected(),
            self.list.top(),
            rows.len(),
            shown,
            &actions,
        );
        self.list.set_line_window(selected, top);
        Act::Stay
    }

    /// Handles a click on a root action row; detail rows have no actions.
    pub(crate) fn click(&mut self, spot: Spot, width: usize, height: usize) -> Act {
        let Spot::Row(at) = spot else {
            return Act::Stay;
        };
        if self.detail.is_some() {
            return Act::Stay;
        }
        self.activate(at, width, height)
    }

    /// The report facts currently exposed to the doctor view slot.
    pub(crate) fn slot_value(&self) -> serde_json::Value {
        serde_json::json!({
            "version": &self.report.fiber.version,
            "ready": matches!(&self.report.verdict, DoctorVerdict::Ready),
        })
    }

    /// Builds the root or detail frame at the view's current dimensions.
    pub(crate) fn frame(&self, width: usize, height: usize) -> Frame {
        let detail = self.detail;
        let rows = match detail {
            Some(detail) => self.detail_rows(detail, width),
            None => self.root_rows(width).0,
        };
        let frame_rows = rows
            .iter()
            .enumerate()
            .map(|(at, row)| {
                vec![(
                    row.text.clone(),
                    row.action.as_ref().map(|_| Spot::Row(at)),
                    row.ink,
                )]
            })
            .collect::<Vec<_>>();
        let mut list = if detail.is_some() {
            let mut list = List::default();
            list.set_line_window(usize::MAX, self.detail_top);
            list
        } else if rows.iter().all(|row| row.action.is_none()) {
            self.list.blur()
        } else {
            self.list
        };
        let mut frame = Frame {
            footer_action: true,
            joins: Vec::new(),
            split_body: None,
            title_accessory: None,
            chrome: None,
            title: detail.map_or_else(|| "Doctor".to_owned(), |page| page.title().to_owned()),
            command: "/doctor".to_owned(),
            rows: frame_rows,
            list,
            gutter_mark: ratatui::style::Style::default(),
            below: Vec::new(),
            field: None,
            footer: detail.map_or_else(
                || "↑↓/PgUp/PgDn move · Enter open · Esc close".to_owned(),
                |_| "↑↓/PgUp/PgDn scroll · Esc back".to_owned(),
            ),
        };
        if detail.is_some() {
            let shown = crate::swapped::rows_height(&frame, height);
            let top = self.detail_top.min(rows.len().saturating_sub(shown));
            list.set_line_window(usize::MAX, top);
            frame.list = list;
        }
        frame
    }

    fn activate(&mut self, at: usize, width: usize, height: usize) -> Act {
        let (rows, _) = self.root_rows(width);
        let Some(action) = rows.get(at).and_then(|row| row.action.clone()) else {
            return Act::Stay;
        };
        let shown = crate::swapped::rows_height(&self.frame(width, height), height);
        self.list.select(at, rows.len(), shown);
        match action {
            Action::Path => {
                self.detail = Some(Detail::Path);
                self.detail_top = 0;
                Act::Stay
            }
            Action::Variables => {
                self.detail = Some(Detail::Variables);
                self.detail_top = 0;
                Act::Stay
            }
            Action::Open(path) => Act::OpenLocal(Some(path)),
        }
    }

    fn detail_key(&mut self, key: &Key, width: usize, height: usize) {
        let frame = self.frame(width, height);
        let shown = crate::swapped::rows_height(&frame, height);
        self.scroll_detail(key.clone(), shown, frame.rows.len());
    }

    fn detail_wheel(&mut self, up: bool, width: usize, height: usize) {
        let frame = self.frame(width, height);
        let shown = crate::swapped::rows_height(&frame, height);
        if shown == 0 {
            return;
        }
        let end = frame.rows.len().saturating_sub(shown);
        self.detail_top = if up {
            self.detail_top.saturating_sub(3)
        } else {
            self.detail_top.saturating_add(3).min(end)
        };
    }

    fn scroll_detail(&mut self, key: Key, shown: usize, rows: usize) {
        if shown == 0 {
            return;
        }
        let end = rows.saturating_sub(shown);
        let step = if matches!(key, Key::PageUp | Key::PageDown) {
            shown.saturating_sub(1).max(1)
        } else {
            1
        };
        self.detail_top = if matches!(key, Key::Up | Key::PageUp) {
            self.detail_top.saturating_sub(step)
        } else if matches!(key, Key::Down | Key::PageDown) {
            self.detail_top.saturating_add(step).min(end)
        } else {
            self.detail_top.min(end)
        };
    }

    fn root_page(&mut self, up: bool, rows: usize, shown: usize, actions: &[usize]) {
        let (selected, top) = crate::swapped::wheel_targets_window(
            up,
            self.list.selected(),
            self.list.top(),
            rows,
            shown,
            actions,
        );
        self.list.set_line_window(selected, top);
    }

    fn root_rows(&self, width: usize) -> (Vec<Row>, Vec<usize>) {
        let mut rows = Vec::new();
        match &self.report.verdict {
            DoctorVerdict::Ready => rows.push(Row {
                text: "✓ A session can start.  No key is checked against its server.".to_owned(),
                ink: Ink::Role(Role::Success),
                action: None,
            }),
            DoctorVerdict::Blocked { blockers } => {
                rows.push(Row {
                    text: "✗ A session can't start.".to_owned(),
                    ink: Ink::Role(Role::Error),
                    action: None,
                });
                rows.extend(blockers.iter().map(|line| Row {
                    text: fit_end(line, crate::swapped::body_width(width)),
                    ink: Ink::Role(Role::Error),
                    action: None,
                }));
            }
        }
        rows.push(blank());
        heading(&mut rows, "Fiber");
        push(
            &mut rows,
            format!("fiber {}", self.report.fiber.version),
            Ink::Plain,
            width,
        );
        if let Some(permissions) = &self.report.fiber.permissions {
            push(
                &mut rows,
                format!("permissions: {permissions}"),
                Ink::Plain,
                width,
            );
        }
        if let Some(count) = self.report.fiber.mcp_servers {
            push(
                &mut rows,
                format!("MCP servers: {count}"),
                Ink::Plain,
                width,
            );
        }
        if self.report.fiber.user_guide_missing {
            push(
                &mut rows,
                "user guide not installed: run `fiber update`".to_owned(),
                Ink::Plain,
                width,
            );
        }

        group(&mut rows, "Model");
        let model = match (&self.report.model.name, &self.report.model.provider) {
            (Some(model), Some(provider)) => format!("model: {model} (provider {provider})"),
            (Some(model), None) => format!("model: {model}"),
            (None, _) => "model: none".to_owned(),
        };
        push(&mut rows, model, Ink::Plain, width);
        if let Some(line) = doctor_reviewer_line(&self.report.model) {
            push(&mut rows, line.to_owned(), Ink::Plain, width);
        }
        if let Some(credential) = &self.report.model.credential {
            push(
                &mut rows,
                credential_line("credential", credential),
                Ink::Plain,
                width,
            );
        }

        group(&mut rows, "Providers");
        for provider in &self.report.providers {
            push(
                &mut rows,
                format!("{}: {}", provider.name, readiness(provider.readiness)),
                Ink::Plain,
                width,
            );
            for credential in &provider.credentials {
                let selected = provider.is_default
                    && self
                        .report
                        .model
                        .credential
                        .as_ref()
                        .is_some_and(|default| {
                            default.label == credential.label && default.source == credential.source
                        });
                let marker = if selected { "*" } else { " " };
                push(
                    &mut rows,
                    format!(
                        "  {marker} {}  {} ({})",
                        credential.label,
                        credential_source(&credential.source),
                        readiness(credential.readiness)
                    ),
                    Ink::Plain,
                    width,
                );
            }
        }

        if !self.report.extensions.is_empty() {
            group(&mut rows, "Extensions");
            for secret in &self.report.extensions {
                let line = match &secret.status {
                    contract::feedback::DoctorExtensionSecretStatus::Missing { login } => {
                        format!(
                            "secret {} (from {}) is not stored: run `{login}`",
                            secret.name, secret.extension
                        )
                    }
                    contract::feedback::DoctorExtensionSecretStatus::Unreadable { reason } => {
                        format!(
                            "secret {} (from {}) cannot be read: {reason}",
                            secret.name, secret.extension
                        )
                    }
                };
                push(&mut rows, line, Ink::Plain, width);
            }
        }

        group(&mut rows, "Hub");
        match &self.report.hub.state {
            DoctorHubState::NotRunning => {
                push(&mut rows, "hub: not running".to_owned(), Ink::Plain, width)
            }
            DoctorHubState::Running => {
                push(&mut rows, "hub: running".to_owned(), Ink::Plain, width)
            }
            DoctorHubState::Unknown { reason } => push(
                &mut rows,
                format!("hub: unknown ({reason})"),
                Ink::Plain,
                width,
            ),
            DoctorHubState::EnvironmentUnknown { reason } => {
                push(&mut rows, "hub: running".to_owned(), Ink::Plain, width);
                push(
                    &mut rows,
                    format!("hub environment: unknown ({reason})"),
                    Ink::Plain,
                    width,
                );
            }
        }
        if let Some(source) = &self.report.hub.source {
            push(
                &mut rows,
                format!("hub environment: {source}"),
                Ink::Plain,
                width,
            );
            push_action(
                &mut rows,
                preview(
                    "PATH",
                    &self.report.hub.path,
                    crate::swapped::body_width(width),
                ),
                Action::Path,
                width,
            );
            push_action(
                &mut rows,
                preview(
                    "Variables",
                    &self.report.hub.variables,
                    crate::swapped::body_width(width),
                ),
                Action::Variables,
                width,
            );
        }

        group(&mut rows, "Logs");
        push_path(&mut rows, "logs", &self.report.logs.directory, "", width);
        if let Some(error) = &self.report.logs.newest_error {
            push_action(
                &mut rows,
                fit_end(
                    &format!(
                        "newest error: {}, {} old, {}: {}",
                        error.file,
                        error.age,
                        error.code.name(),
                        error.message
                    ),
                    crate::swapped::body_width(width),
                ),
                Action::Open(error.path.clone()),
                width,
            );
        } else {
            push(
                &mut rows,
                "newest error: none".to_owned(),
                Ink::Plain,
                width,
            );
        }
        if let Some(crash) = &self.report.logs.newest_crash {
            push_path(
                &mut rows,
                "newest crash",
                &crash.path,
                &format!(", {} old", crash.age),
                width,
            );
            if let Some(row) = rows.last_mut() {
                row.action = Some(Action::Open(crash.path.clone()));
            }
        } else {
            push(
                &mut rows,
                "newest crash: none".to_owned(),
                Ink::Plain,
                width,
            );
        }

        let actions = action_rows(&rows);
        (rows, actions)
    }

    fn detail_rows(&self, detail: Detail, width: usize) -> Vec<Row> {
        let (label, entries, path_entries) = match detail {
            Detail::Path => ("PATH", &self.report.hub.path, true),
            Detail::Variables => ("Variables", &self.report.hub.variables, false),
        };
        let mut rows = vec![Row {
            text: format!(
                "{} {}",
                entries.len(),
                if path_entries { "entries" } else { "names" }
            ),
            ink: Ink::Muted,
            action: None,
        }];
        if entries.is_empty() {
            rows.push(Row {
                text: format!("No {label} entries."),
                ink: Ink::Muted,
                action: None,
            });
        } else {
            for entry in entries {
                let text = if path_entries {
                    crate::text::cut_path(entry, crate::swapped::body_width(width))
                } else {
                    crate::text::cut(entry, crate::swapped::body_width(width), "…")
                };
                rows.push(Row {
                    text,
                    ink: Ink::Plain,
                    action: None,
                });
            }
        }
        rows
    }
}

impl Detail {
    fn title(self) -> &'static str {
        match self {
            Self::Path => "PATH",
            Self::Variables => "Variables",
        }
    }
}

fn action_rows(rows: &[Row]) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter_map(|(at, row)| row.action.as_ref().map(|_| at))
        .collect()
}

fn blank() -> Row {
    Row {
        text: String::new(),
        ink: Ink::Plain,
        action: None,
    }
}

fn heading(rows: &mut Vec<Row>, text: &str) {
    rows.push(blank());
    rows.push(Row {
        text: text.to_owned(),
        ink: Ink::Heading,
        action: None,
    });
}

fn group(rows: &mut Vec<Row>, text: &str) {
    heading(rows, text);
}

fn push(rows: &mut Vec<Row>, text: String, ink: Ink, width: usize) {
    rows.push(Row {
        text: fit_end(&text, crate::swapped::body_width(width)),
        ink,
        action: None,
    });
}

fn push_action(rows: &mut Vec<Row>, text: String, action: Action, width: usize) {
    rows.push(Row {
        text: fit_end(&text, crate::swapped::body_width(width)),
        ink: Ink::Plain,
        action: Some(action),
    });
}

fn push_path(rows: &mut Vec<Row>, label: &str, path: &Path, suffix: &str, width: usize) {
    let max = crate::swapped::body_width(width);
    let prefix = format!("{label}: ");
    let path_width = max.saturating_sub(crate::text::width(&prefix) + crate::text::width(suffix));
    rows.push(Row {
        text: fit_end(
            &format!(
                "{prefix}{}{suffix}",
                crate::text::cut_path(&path.display().to_string(), path_width)
            ),
            max,
        ),
        ink: Ink::Plain,
        action: None,
    });
}

fn preview(label: &str, entries: &[String], width: usize) -> String {
    let prefix = format!("{label}: ");
    if entries.is_empty() {
        return fit_end(&format!("{prefix}none"), width);
    }
    let mut shown = Vec::new();
    let mut line = prefix.clone();
    for entry in entries {
        let separator = if shown.is_empty() { "" } else { " · " };
        let candidate = format!("{line}{separator}{entry}");
        if crate::text::width(&candidate) > width {
            break;
        }
        line = candidate;
        shown.push(entry);
    }
    if shown.is_empty() {
        return fit_end(&format!("{label}: {} entries · …", entries.len()), width);
    }
    if shown.len() == entries.len() {
        return line;
    }
    for count in (1..=shown.len()).rev() {
        let prefix_and_entries = format!(
            "{prefix}{}",
            shown
                .iter()
                .take(count)
                .map(|entry| entry.as_str())
                .collect::<Vec<_>>()
                .join(" · ")
        );
        let with_more = format!("{prefix_and_entries} · …");
        if crate::text::width(&with_more) <= width {
            return with_more;
        }
    }
    fit_end(&format!("{label}: {} entries · …", entries.len()), width)
}

fn fit_end(text: &str, width: usize) -> String {
    crate::text::cut(text, width, "…")
}

fn readiness(readiness: DoctorReadiness) -> &'static str {
    match readiness {
        DoctorReadiness::Found => "key found",
        DoctorReadiness::NotChecked => "not checked",
        DoctorReadiness::Missing => "no key",
    }
}

fn credential_line(label: &str, credential: &DoctorCredential) -> String {
    format!(
        "{label} {}: {} ({})",
        credential.label,
        credential_source(&credential.source),
        readiness(credential.readiness)
    )
}

fn credential_source(source: &DoctorCredentialSource) -> String {
    match source {
        DoctorCredentialSource::Stored { path } => format!("stored in {path}"),
        DoctorCredentialSource::Environment { name } => format!("environment variable {name}"),
        DoctorCredentialSource::File { path } => format!("file {path}"),
        DoctorCredentialSource::Command { program } => format!("command {program} (not run)"),
        DoctorCredentialSource::Extension { description } => {
            format!("read by credential() (not checked): {description}")
        }
        DoctorCredentialSource::Missing => "nothing stored or configured".to_owned(),
        DoctorCredentialSource::Unreadable { reason } => format!("cannot be read: {reason}"),
    }
}
