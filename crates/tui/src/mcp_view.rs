//! `/mcp` (`docs/tui.md`, "Swapped views"; `docs/mcp.md`, "Servers, their
//! state and the per-server commands"): one row per configured server with
//! its layer, state and tool count. Enter reconnects a failed server and
//! logs in one that needs it; a repository's unapproved server only says
//! to run `fiber approve`, and Enter on a ready or not-started row does
//! nothing.

use std::collections::HashMap;
use std::time::Instant;

use contract::events::{McpServerLayer, McpServerRow, McpServerState};

use crate::format::{cut, width, wrap_joined};
use crate::keys::Key;
use crate::rows::Join;
use crate::settings_view::{Act, Ctx};
use crate::swapped::{Frame, Ink, List, Spot, rows_height};
use crate::theme::Role;

/// A server name's column.
const NAME: usize = 18;

/// The columns the frame's body keeps free: two on each side of the text.
const INSET: usize = 4;

/// One display line of the frame: its cells, and how it joins the line
/// before.
type Line = (Vec<(String, Option<Spot>, Ink)>, Join);

/// The last row: per-tool switches stay in `/tools`.
const NOTE: &str = "Per-tool on/off switches stay in `/tools`.";

fn layer_word(layer: McpServerLayer) -> &'static str {
    match layer {
        McpServerLayer::Global => "global",
        McpServerLayer::Project => "project",
        McpServerLayer::Repository => "repository",
    }
}

/// The advice Enter shows on a repository's unapproved server: the same
/// sentence the hub refuses its login and reconnect with
/// (`cli::CliError::McpUnapproved`).
fn unapproved_advice(server: &str) -> String {
    format!(
        "`{server}` is declared by the repository but not approved; run `fiber approve` in the repository."
    )
}

/// A wait in flight for `server`: the driver command's id, and whether it
/// is the login (else the reconnect).
#[derive(Debug)]
struct Wait {
    /// The `mcp_login` or `mcp_reconnect` command's id.
    id: String,
    /// Whether the wait is the login.
    login: bool,
}

/// The `/mcp` view's state: the answer's rows, sorted by name, then
/// the note naming where the per-tool switches stay.
#[derive(Debug)]
pub(crate) struct Mcp {
    /// The `mcp_servers` command's id until its answer arrives.
    awaiting: Option<String>,
    /// The answer's rows, sorted by name.
    servers: Vec<McpServerRow>,
    /// The driver commands in flight, by server.
    waiting: HashMap<String, Wait>,
    /// When to query again for a pending login's URL: the hub learns it
    /// after the login starts and sends no event.
    poll: Option<Instant>,
    /// The answering view's width: the login URL is cut to fit it, and
    /// wraps beneath its row when the cut leaves part of it out, as the
    /// frame has no width to cut by.
    columns: usize,
    list: List,
    /// What the last action said, shown below the rows.
    said: Vec<String>,
}

impl Mcp {
    /// The view opening with the `mcp_servers` command `id` sent.
    pub(crate) fn open(id: String) -> Self {
        Self {
            awaiting: Some(id),
            servers: Vec::new(),
            waiting: HashMap::new(),
            poll: None,
            columns: 0,
            list: List::default(),
            said: Vec::new(),
        }
    }

    /// Whether a fresh query would say anything new: none while the last
    /// answer is still in flight.
    pub(crate) fn live(&self) -> bool {
        self.awaiting.is_none()
    }

    /// The `mcp_servers` command `id` the next answer fills.
    pub(crate) fn expect(&mut self, id: String) {
        self.awaiting = Some(id);
    }

    /// Whether `id` is the `mcp_servers` command the view waits on.
    fn is_waiting(&self, id: &str) -> bool {
        self.awaiting.as_deref() == Some(id)
    }

    /// Takes up the wait of the login `id` for `server`, sent before this
    /// view opened.
    pub(crate) fn resume_login(&mut self, server: &str, id: &str) {
        self.waiting
            .entry(server.to_owned())
            .or_insert_with(|| Wait {
                id: id.to_owned(),
                login: true,
            });
    }

    /// Sets the next query to `at` while a pending login's row has no
    /// URL yet, else to none.
    pub(crate) fn poll_login_url(&mut self, at: Option<Instant>) {
        let wanted = self.servers.iter().any(|row| {
            row.state == McpServerState::NeedsLogin
                && row.auth_url.is_none()
                && self.waiting.get(&row.name).is_some_and(|wait| wait.login)
        });
        self.poll = at.filter(|_| wanted);
    }

    /// When the next query is due: none while one is in flight.
    pub(crate) fn poll_at(&self) -> Option<Instant> {
        self.poll.filter(|_| self.live())
    }

    /// Server rows and the last note: the list's length.
    fn len(&self) -> usize {
        self.servers.len() + 1
    }

    /// Handles one key.
    pub(crate) fn key(&mut self, key: &Key, ctx: &Ctx<'_>) -> Act {
        if *key == Key::Esc {
            return Act::Close;
        }
        if key.is_enter_or_space() {
            return self.enter();
        }
        let shown = self.shown(ctx);
        if self.list.key(key, self.len(), shown) {
            self.said.clear();
        }
        Act::Stay
    }

    /// Shifts the window one wheel step: three rows, keeping the
    /// selection while it shows.
    pub(crate) fn wheel(&mut self, up: bool, ctx: &Ctx<'_>) -> Act {
        let shown = self.shown(ctx);
        let before = (self.list.top(), self.list.selected());
        self.list.wheel(up, self.len(), shown, 3);
        if (self.list.top(), self.list.selected()) != before {
            self.said.clear();
        }
        Act::Stay
    }

    /// A click: the ✕ closes, a row is selected.
    pub(crate) fn click(&mut self, spot: Spot, ctx: &Ctx<'_>) -> Act {
        match spot {
            Spot::Close => Act::Close,
            Spot::Row(at) => {
                // The display line clicked: a wrapped URL line selects
                // the server it belongs to.
                let shown = self.shown(ctx);
                let logical = self.lines().logical_of(at);
                self.list.select(logical, self.len(), shown);
                self.enter()
            }
            Spot::Esc
            | Spot::Revoke(_)
            | Spot::Cell(_, _)
            | Spot::Item(_)
            | Spot::Switch { .. } => Act::Stay,
        }
    }

    /// Enter on the selected server: reconnect a failed one, log in one
    /// that needs it, the approve advice on an unapproved one, and
    /// nothing on a ready or not-started row.
    fn enter(&mut self) -> Act {
        let Some(row) = self.servers.get(self.list.selected()) else {
            // The last note: Enter does nothing on it.
            return Act::Stay;
        };
        if !row.approved {
            self.said = vec![unapproved_advice(&row.name)];
            return Act::Stay;
        }
        match row.state {
            McpServerState::Starting => Act::Stay,
            McpServerState::Failed => Act::McpReconnect(row.name.clone()),
            McpServerState::NeedsLogin => Act::McpLogin(row.name.clone()),
            McpServerState::NotStarted | McpServerState::Ready => Act::Stay,
        }
    }

    /// The rows the view shows at `ctx`'s height.
    fn shown(&self, ctx: &Ctx<'_>) -> usize {
        rows_height(&self.frame(ctx.usage), ctx.height)
    }

    /// The answer to the sent command: any other answer, and an answer to
    /// an older id, is ignored.
    pub(crate) fn answered(&mut self, id: &str, servers: &[McpServerRow], ctx: &Ctx<'_>) {
        if !self.is_waiting(id) {
            return;
        }
        self.servers = servers.to_vec();
        self.servers.sort_by(|a, b| a.name.cmp(&b.name));
        // A fresh snapshot answers every wait the rows show: a login the
        // hub no longer waits on is over, one way or the other.
        self.waiting
            .retain(|server, _| servers.iter().any(|row| row.name == *server));
        self.columns = ctx.width;
        self.awaiting = None;
        let shown = rows_height(&self.frame(None), ctx.height);
        self.list.select(self.list.selected(), self.len(), shown);
    }

    /// The sent command's rejection: only for its id.
    pub(crate) fn rejected(&mut self, id: &str, message: &str) {
        if self.is_waiting(id) {
            self.awaiting = None;
        } else if self.followup(id) {
            // The wait the message answers is over.
        } else {
            return;
        }
        self.said = vec![message.to_owned()];
    }

    /// Remembers the driver command `id` sent for `server` and says
    /// what it is doing: a login waits on the browser, a reconnect
    /// restarts the one slot. A login when `login`, else a reconnect.
    pub(crate) fn sent(&mut self, server: &str, id: String, login: bool) {
        self.waiting.insert(server.to_owned(), Wait { id, login });
        self.said = vec![if login {
            format!("Logging in {server}…")
        } else {
            format!("Reconnecting {server}…")
        }];
    }

    /// Whether `id` answers a driver command in flight: the wait is over,
    /// answered or rejected.
    pub(crate) fn followup(&mut self, id: &str) -> bool {
        let Some(server) = self
            .waiting
            .iter()
            .find_map(|(server, wait)| (wait.id == id).then(|| server.clone()))
        else {
            return false;
        };
        self.waiting.remove(&server);
        true
    }

    /// The frame's display lines: each server's row and any wrapped login
    /// URL beneath it, then the note naming where the per-tool switches
    /// stay. The selection and scroll are rows of `self.list`; the frame
    /// draws them at the lines those rows start on.
    fn lines(&self) -> Lines {
        let mut lines = Lines::default();
        for row in &self.servers {
            lines.starts.push(lines.rows.len());
            for (cells, join) in self.server_lines(row) {
                lines.rows.push(cells);
                lines.joins.push(join);
            }
        }
        lines.starts.push(lines.rows.len());
        lines
            .rows
            .push(vec![(format!("  {NOTE}"), None, Ink::Muted)]);
        lines.joins.push(Join::Break);
        lines
    }

    /// The frame to draw: server rows sorted by name, then the note
    /// naming where the per-tool switches stay.
    pub(crate) fn frame(&self, _usage: Option<u64>) -> Frame {
        let lines = self.lines();
        let mut list = self.list;
        list.set_line_window(
            lines.line_of(self.list.selected()),
            lines.line_of(self.list.top()),
        );
        let below = if self.awaiting.is_some() {
            let mut below = vec!["Reading the servers…".to_owned()];
            below.extend(self.said.clone());
            below
        } else {
            self.said.clone()
        };
        Frame {
            footer_action: false,
            joins: lines.joins,
            split_body: None,
            title_accessory: None,
            chrome: None,
            title: "MCP servers".to_owned(),
            command: "/mcp".to_owned(),
            rows: lines.rows,
            list,
            gutter_mark: ratatui::style::Style::default(),
            below,
            field: None,
            footer: "Enter/Space reconnect or log in · ↑↓/PageUp/PageDown move · Esc close"
                .to_owned(),
            narrow: None,
        }
    }

    /// One server's display lines: its name, layer and state, with the
    /// login wait and its URL while one is in flight. When the row's cut
    /// leaves part of the URL out, the whole URL wraps beneath the row, so
    /// the screen and a copy give all of it. A repository's server nobody
    /// approved never starts: its row says so, and Enter gives the
    /// `fiber approve` advice.
    fn server_lines(&self, row: &McpServerRow) -> Vec<Line> {
        if !row.approved {
            return vec![(
                vec![(
                    format!(
                        "  {} · {} · not approved",
                        fit_name(&row.name),
                        layer_word(row.layer)
                    ),
                    None,
                    Ink::Role(Role::Attention),
                )],
                Join::Break,
            )];
        }
        let waiting_login = self.waiting.get(&row.name).is_some_and(|wait| wait.login);
        // The login URL as the rows show it, cut to the answering
        // view's width: the frame has no width to cut by.
        let mut login_url = None;
        let (state, ink) = match row.state {
            McpServerState::Starting => ("starting".to_owned(), Ink::Muted),
            McpServerState::NotStarted => ("not started".to_owned(), Ink::Muted),
            McpServerState::Ready => {
                let count = row.tools.unwrap_or(0);
                let tools = if count == 1 {
                    "1 tool".to_owned()
                } else {
                    format!("{count} tools")
                };
                (format!("ready · {tools}"), Ink::Plain)
            }
            McpServerState::Failed => {
                let state = if row.reason.is_empty() {
                    "failed".to_owned()
                } else {
                    format!("failed · {}", row.reason)
                };
                (state, Ink::Role(Role::Error))
            }
            McpServerState::NeedsLogin => {
                let mut state = "needs-login".to_owned();
                if waiting_login || row.auth_url.is_some() {
                    state.push_str(" · waiting for login");
                    login_url = row.auth_url.as_deref();
                }
                (state, Ink::Role(Role::Attention))
            }
        };
        let mut text = format!(
            "  {} · {} · {state}",
            fit_name(&row.name),
            layer_word(row.layer)
        );
        let mut under = Vec::new();
        if let Some(url) = login_url {
            text.push_str(" · ");
            let shown = cut(url, self.columns.saturating_sub(width(&text)));
            if shown != url {
                // The wrapped lines carry no indent: a copy of a wrapped
                // URL joins them with nothing, so an indent would land
                // inside it.
                under = wrap_joined(url, self.columns.saturating_sub(INSET).max(1));
            }
            text.push_str(&shown);
        }
        let mut lines = vec![(vec![(text, None, ink)], Join::Break)];
        lines.extend(
            under
                .into_iter()
                .map(|(line, join)| (vec![(line, None, ink)], join)),
        );
        lines
    }
}

/// Where each logical row of `/mcp` starts among the frame's display
/// lines: each server's row, then the note.
#[derive(Debug, Default)]
struct Lines {
    /// The display lines' cells, one entry per line.
    rows: Vec<Vec<(String, Option<Spot>, Ink)>>,
    /// How each line joins the one before.
    joins: Vec<Join>,
    /// The display line each logical row starts on.
    starts: Vec<usize>,
}

impl Lines {
    /// The display line logical row `logical` starts on; the first line
    /// for a row past the end.
    fn line_of(&self, logical: usize) -> usize {
        self.starts.get(logical).copied().unwrap_or(0)
    }

    /// The logical row a display line `line` belongs to: the row it
    /// starts, or the row whose wrapped lines it is.
    fn logical_of(&self, line: usize) -> usize {
        self.starts
            .iter()
            .rposition(|start| *start <= line)
            .unwrap_or(0)
    }
}

/// `name` in the name column: padded, or cut with `…`.
fn fit_name(name: &str) -> String {
    if width(name) <= NAME {
        let mut out = name.to_owned();
        out.push_str(&" ".repeat(NAME.saturating_sub(width(name))));
        return out;
    }
    let mut out = cut(name, NAME.saturating_sub(1));
    out.push('…');
    out
}

#[cfg(test)]
#[path = "mcp_view_tests.rs"]
mod tests;
