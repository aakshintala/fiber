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
use crate::swapped::{Frame, Ink, List, Spot, body_width, rows_height};
use crate::theme::Role;

/// A server name's column.
const NAME: usize = 18;

/// Display lines a wheel step moves the window.
const WHEEL_STEP: usize = 3;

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
    /// The selected logical row, and the first display line shown: a row
    /// wrapped over lines takes several, so the two are counted apart.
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
        let shown = self.shown(ctx.width, ctx.height);
        if self.scroll_within(key, ctx.width, ctx.height) {
            self.said.clear();
            return Act::Stay;
        }
        let top = self.list.top();
        // `List` moves the selection over logical rows and scrolls in
        // them too: its scroll is put back, and the window is settled in
        // display lines.
        let moved = self.list.key(key, self.len(), shown);
        self.list.set_line_window(self.list.selected(), top);
        if moved {
            self.settle(ctx.width, ctx.height, true);
            if matches!(key, Key::Up | Key::PageUp) {
                self.show_end(ctx.width, ctx.height);
            }
            self.said.clear();
        }
        Act::Stay
    }

    /// Whether logical row `at` is a failed server's sentence, which the
    /// keyboard reads line by line when it is taller than the window.
    fn reads_by_line(&self, at: usize) -> bool {
        self.servers
            .get(at)
            .is_some_and(|row| row.approved && row.state == McpServerState::Failed)
    }

    /// Scrolls inside a selected failed row taller than the window: ↑ and ↓ by one
    /// display line, PageUp and PageDown by the window less one, as far as
    /// the row's first and last lines. Whether it scrolled; at either end
    /// the key is left to move the selection.
    fn scroll_within(&mut self, key: &Key, columns: usize, height: usize) -> bool {
        let drawn = self.frame(columns, height);
        let shown = rows_height(&drawn, height);
        let (start, end) = self.lines(columns).span(self.list.selected());
        if !self.reads_by_line(self.list.selected()) || shown == 0 || end - start <= shown {
            return false;
        }
        let top = drawn.list.top();
        let page = shown.saturating_sub(1).max(1);
        let next = if *key == Key::Up && top > start {
            top - 1
        } else if *key == Key::PageUp && top > start {
            top.saturating_sub(page).max(start)
        } else if *key == Key::Down && top + shown < end {
            top + 1
        } else if *key == Key::PageDown && top + shown < end {
            (top + page).min(end - shown)
        } else {
            return false;
        };
        self.list.set_line_window(self.list.selected(), next);
        true
    }

    /// Shows the last lines of a selected failed row taller than the window: a move
    /// up into it reads on from its end.
    fn show_end(&mut self, columns: usize, height: usize) {
        let shown = self.shown(columns, height);
        let (start, end) = self.lines(columns).span(self.list.selected());
        if self.reads_by_line(self.list.selected()) && end - start > shown {
            self.list.set_line_window(self.list.selected(), end - shown);
        }
    }

    /// Shifts the window one wheel step of display lines, keeping the
    /// selection while its row still shows, else moving it to the nearest
    /// row shown.
    pub(crate) fn wheel(&mut self, up: bool, ctx: &Ctx<'_>) -> Act {
        let drawn = self.frame(ctx.width, ctx.height);
        let shown = rows_height(&drawn, ctx.height);
        if shown == 0 {
            return Act::Stay;
        }
        let lines = self.lines(ctx.width);
        let top = drawn.list.top();
        let last = lines.rows.len().saturating_sub(shown);
        let next = if up {
            top.saturating_sub(WHEEL_STEP)
        } else {
            (top + WHEEL_STEP).min(last).max(top)
        };
        let was = self.list.selected();
        let (start, end) = lines.span(was);
        let selected = if start < next + shown && end > next {
            was
        } else if end <= next {
            lines.logical_of(next)
        } else {
            lines.logical_of(next + shown - 1)
        };
        self.list.set_line_window(selected, next);
        if (top, was) != (next, selected) {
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
                let logical = self.lines(ctx.width).logical_of(at);
                let top = self.list.top();
                self.list.set_line_window(logical, top);
                self.settle(ctx.width, ctx.height, true);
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

    /// The display lines the view shows at `columns` by `height`.
    fn shown(&self, columns: usize, height: usize) -> usize {
        rows_height(&self.frame(columns, height), height)
    }

    /// Stores the window the frame at `columns` by `height` draws as the
    /// view's top, so the next move starts from what is shown. `reveal`
    /// also scrolls the selected row wholly into it: for a move of the
    /// selection, not for a wheel or a fresh answer.
    fn settle(&mut self, columns: usize, height: usize, reveal: bool) {
        let drawn = self.frame(columns, height);
        let shown = rows_height(&drawn, height);
        let span = self.lines(columns).span(self.list.selected());
        let top = if reveal {
            window_top(span, drawn.list.top(), shown, true)
        } else {
            drawn.list.top()
        };
        self.list.set_line_window(self.list.selected(), top);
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
        self.awaiting = None;
        let last = self.len() - 1;
        self.list
            .set_line_window(self.list.selected().min(last), self.list.top());
        self.settle(ctx.width, ctx.height, false);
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

    /// The frame at `columns` by `height`: the display lines of each
    /// server's row and any wrapped login URL beneath it, then the note
    /// naming where the per-tool switches stay. The selected row's first
    /// line is the frame's selection, and the window shows from its top,
    /// moved only as far as the selected row needs.
    pub(crate) fn frame(&self, columns: usize, height: usize) -> Frame {
        let lines = self.lines(columns);
        let span = lines.span(self.list.selected());
        let below = if self.awaiting.is_some() {
            let mut below = vec!["Reading the servers…".to_owned()];
            below.extend(self.said.clone());
            below
        } else {
            self.said.clone()
        };
        let mut frame = Frame {
            footer_action: false,
            joins: lines.joins,
            split_body: None,
            title_accessory: None,
            chrome: None,
            title: "MCP servers".to_owned(),
            command: "/mcp".to_owned(),
            rows: lines.rows,
            list: self.list,
            gutter_mark: ratatui::style::Style::default(),
            below,
            field: None,
            footer: "Enter/Space reconnect or log in · ↑↓/PageUp/PageDown move · Esc close"
                .to_owned(),
            narrow: None,
        };
        let shown = rows_height(&frame, height);
        let top = window_top(span, self.list.top(), shown, false);
        frame.list.set_line_window(span.0, top);
        frame
    }

    /// One server's display lines: its name, layer and state. A failed
    /// row too wide for the body wraps, so its whole reason shows. A login
    /// wait shows with its URL, cut to the frame's body at `columns`; when
    /// the cut leaves part of it out, the whole URL wraps beneath the row
    /// at the same width, so the screen and a copy give all of it. A
    /// repository's server nobody approved never starts: its row says so,
    /// and Enter gives the `fiber approve` advice.
    fn server_lines(&self, row: &McpServerRow, columns: usize) -> Vec<Line> {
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
        let body = body_width(columns);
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
            let shown = cut(url, body.saturating_sub(width(&text)));
            if shown != url {
                // The wrapped lines carry no indent: a copy of a wrapped
                // URL joins them with nothing, so an indent would land
                // inside it.
                under = wrap_joined(url, body.max(1));
            }
            text.push_str(&shown);
        }
        if row.state == McpServerState::Failed && width(&text) > body {
            return wrapped(&text, body, ink);
        }
        let mut lines = vec![(vec![(text, None, ink)], Join::Break)];
        lines.extend(
            under
                .into_iter()
                .map(|(line, join)| (vec![(line, None, ink)], join)),
        );
        lines
    }

    /// The display lines of the frame at `columns`, and where each logical
    /// row starts among them.
    fn lines(&self, columns: usize) -> Lines {
        let mut lines = Lines::default();
        for row in &self.servers {
            lines.starts.push(lines.rows.len());
            for (cells, join) in self.server_lines(row, columns) {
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
}

/// A row's `text`, indented two columns, wrapped to `body` columns. Only
/// the first line is indented: an indent on a later line would land in a
/// copy of the sentence.
fn wrapped(text: &str, body: usize, ink: Ink) -> Vec<Line> {
    wrap_joined(text.trim_start(), body.saturating_sub(2))
        .into_iter()
        .enumerate()
        .map(|(at, (line, join))| {
            let line = if at == 0 { format!("  {line}") } else { line };
            (vec![(line, None, ink)], join)
        })
        .collect()
}

/// The display lines of `/mcp`, and where each logical row starts among
/// them: each server's row, then the note.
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
    /// The first display line and the end of logical row `logical` (past
    /// the end, the last row's).
    fn span(&self, logical: usize) -> (usize, usize) {
        let at = logical.min(self.starts.len().saturating_sub(1));
        let start = self.starts.get(at).copied().unwrap_or(0);
        let end = self.starts.get(at + 1).copied().unwrap_or(self.rows.len());
        (start, end)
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

/// The first display line a window of `shown` lines shows for a logical
/// row spanning `span`, from its current first line `top`. The window keeps
/// `top` while the row shows in it (wholly, with `full`); otherwise it moves
/// so the row shows, and a row taller than the window shows from its first
/// line.
fn window_top(span: (usize, usize), top: usize, shown: usize, full: bool) -> usize {
    let (start, end) = span;
    let shows = if full {
        start >= top && end <= top + shown
    } else {
        start < top + shown && end > top
    };
    if shows {
        top
    } else if start < top {
        start
    } else if end - start <= shown {
        end.saturating_sub(shown)
    } else {
        start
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
