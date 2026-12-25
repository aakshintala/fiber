//! The `/context` view: estimated context categories and largest tool results
//! (`docs/tui.md`, "Swapped views").

use contract::events::EventKind;
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use std::cell::{Ref, RefCell};
use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};

use contract::Envelope;
use diag::Rate;

use crate::swapped::{Frame, Ink, List, Spot, about, compact};
use crate::theme::Role;

/// The number of largest tool results shown.
pub(crate) const LARGEST_SHOWN: usize = 5;

/// A context category in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Category {
    /// Bytes from the system prompt.
    SystemPrompt,
    /// Serialized tool definitions.
    ToolDefinitions,
    /// Text bytes returned by tools.
    ToolResults,
    /// The rest of the context.
    Messages,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Page {
    #[default]
    Breakdown,
    SystemPrompt,
    ToolDefinitions,
    ToolResults,
    ToolDefinition(usize),
}

/// The context sizes folded from the attached session's events.
#[derive(Debug, Default)]
pub(crate) struct ContextFold {
    pub(crate) page: Page,
    /// Whether a `preamble_built` named the preamble sizes: without one
    /// — a rewind, a fork or a workspace change continues another log —
    /// a zero size is unknown, not known zero, and the view shows the
    /// total alone (`docs/tui.md`, "Swapped views").
    preamble: bool,
    system_prompt: Option<String>,
    tool_definitions: Vec<serde_json::Value>,
    system: u64,
    tools: u64,
    results: u64,
    results_history: Vec<ResultHistory>,
    largest: Vec<Largest>,
    names: BTreeMap<String, String>,
    summaries: BTreeMap<String, String>,
    forked: bool,
    /// The Tool results page's row counts, cleared whenever the results
    /// change.
    layout: RefCell<ResultLayout>,
}

impl ContextFold {
    /// Folds preamble sizes, tool results and compactions from the session stream.
    pub(crate) fn fold(&mut self, envelope: &Envelope) {
        match envelope.kind() {
            EventKind::SessionStarted => {
                self.page = Page::Breakdown;
                self.preamble = false;
                self.system_prompt = None;
                self.tool_definitions.clear();
                self.system = 0;
                self.tools = 0;
                self.results = 0;
                self.results_history.clear();
                *self.layout.get_mut() = ResultLayout::default();
                self.largest.clear();
                self.names.clear();
                self.summaries.clear();
                self.forked = envelope
                    .payload
                    .get("forked_from")
                    .is_some_and(|forked_from| !forked_from.is_null());
            }
            EventKind::PreambleBuilt => {
                self.preamble = true;
                self.system_prompt = envelope
                    .payload
                    .get("system_prompt")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
                self.system = self
                    .system_prompt
                    .as_ref()
                    .map_or(0, |prompt| byte_count(prompt.len()));
                self.tool_definitions = envelope
                    .payload
                    .get("tools")
                    .and_then(serde_json::Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                self.tools = self
                    .tool_definitions
                    .iter()
                    .filter(|tool| {
                        tool.get("deferred").and_then(serde_json::Value::as_bool) == Some(false)
                    })
                    .filter_map(|tool| tool.get("definition"))
                    .fold(0u64, |total, definition| {
                        total.saturating_add(byte_count(definition.to_string().len()))
                    });
            }
            EventKind::ToolCallRequested => {
                if let (Some(action), Some(name)) = (
                    envelope.action_id.as_ref(),
                    envelope
                        .payload
                        .get("name")
                        .and_then(serde_json::Value::as_str),
                ) {
                    self.names.insert(action.0.clone(), name.to_owned());
                    let arguments = envelope
                        .payload
                        .get("arguments")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null);
                    self.summaries
                        .insert(action.0.clone(), crate::format::summary(name, &arguments));
                }
            }
            EventKind::ToolCallCompleted => self.tool_completed(envelope),
            EventKind::CompactionCompleted
                if envelope
                    .payload
                    .get("outcome")
                    .and_then(serde_json::Value::as_str)
                    == Some("completed") =>
            {
                self.results = 0;
                self.results_history.clear();
                *self.layout.get_mut() = ResultLayout::default();
                self.largest.clear();
                self.names.clear();
                self.summaries.clear();
            }
            EventKind::TurnCompleted => release_encoder(),
            EventKind::WorkspaceIdentified => {}
            EventKind::FiberStarted
            | EventKind::FiberExited
            | EventKind::Rewound
            | EventKind::Moved
            | EventKind::TurnStarted
            | EventKind::StepStarted
            | EventKind::SteeringApplied
            | EventKind::SteeringQueue
            | EventKind::ShellCommand
            | EventKind::ShellCommandStarted
            | EventKind::ShellCommandDelta
            | EventKind::DirectoryAdded
            | EventKind::SessionNamed
            | EventKind::Archived
            | EventKind::Clients
            | EventKind::SessionStatus
            | EventKind::ContextAdded
            | EventKind::AssistantMessageStarted
            | EventKind::AssistantMessageDelta
            | EventKind::AssistantMessageCompleted
            | EventKind::TextCompleted
            | EventKind::ToolCallArgumentsDelta
            | EventKind::ReasoningStarted
            | EventKind::ReasoningDelta
            | EventKind::ReasoningCompleted
            | EventKind::ToolCallStarted
            | EventKind::ToolCallDelta
            | EventKind::PermissionRequested
            | EventKind::PermissionResolved
            | EventKind::InteractionRequested
            | EventKind::InteractionResolved
            | EventKind::RepositoryCodeOffered
            | EventKind::RepositoryCodeResolved
            | EventKind::UsageRecorded
            | EventKind::QuotaNoticed
            | EventKind::QuotaRearmed
            | EventKind::RetryScheduled
            | EventKind::Notice
            | EventKind::ModelChanged
            | EventKind::OpeningMessage
            | EventKind::InstructionFile
            | EventKind::DateChanged
            | EventKind::SkillsChanged
            | EventKind::CompactionStarted
            | EventKind::CompactionCompleted
            | EventKind::SkillsResent
            | EventKind::ContextNudged
            | EventKind::ReviewerKept
            | EventKind::McpServerFailed
            | EventKind::McpServerReady
            | EventKind::Reloaded
            | EventKind::ExtensionsLoaded
            | EventKind::ExtensionStateSet
            | EventKind::ExtensionStateUnset
            | EventKind::ExtensionUi
            | EventKind::ExtensionMessage
            | EventKind::ExtensionLog
            | EventKind::ExtensionExec
            | EventKind::ExtensionHello
            | EventKind::ExtensionRequest
            | EventKind::JobStarted
            | EventKind::DelegateStarted
            | EventKind::JobDelta
            | EventKind::JobLine
            | EventKind::DelegateFinished
            | EventKind::JobCompleted
            | EventKind::JobsPendingNotified
            | EventKind::KeeperStarted
            | EventKind::KeeperBound
            | EventKind::CommandAccepted
            | EventKind::CommandRejected
            | EventKind::ReviewerDisabled
            | EventKind::Unknown(_) => {}
        }
    }

    fn tool_completed(&mut self, envelope: &Envelope) {
        let content = envelope
            .payload
            .get("content")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        let bytes = content
            .iter()
            .filter(|part| part.get("type").and_then(serde_json::Value::as_str) == Some("text"))
            .filter_map(|part| part.get("text").and_then(serde_json::Value::as_str))
            .fold(0u64, |total, text| {
                total.saturating_add(byte_count(text.len()))
            });
        self.results = self.results.saturating_add(bytes);
        let action = envelope.action_id.as_ref().map(|action| action.0.as_str());
        let requested_tool = action.and_then(|action| self.names.remove(action));
        let summary = action
            .and_then(|action| self.summaries.remove(action))
            .unwrap_or_default();
        let call = requested_tool
            .as_ref()
            .and_then(|_| action.map(str::to_owned));
        let tool = requested_tool.unwrap_or_else(|| "tool".to_owned());
        let result = Largest {
            tool,
            summary,
            action: call,
            bytes,
        };
        self.results_history.push(ResultHistory {
            largest: result.clone(),
            content: StoredContent::compress(content),
        });
        *self.layout.get_mut() = ResultLayout::default();
        self.keep_largest(result);
    }

    fn keep_largest(&mut self, result: Largest) {
        self.largest.push(result);
        self.largest
            .sort_by_key(|largest| std::cmp::Reverse(largest.bytes));
        self.largest.truncate(LARGEST_SHOWN);
    }

    /// The source fields the swapped-view slot reads, without formatted
    /// rows or terminal-owned interaction state.
    pub(crate) fn definition_at_action(&self, action: usize) -> Option<usize> {
        definition_groups(self)
            .into_iter()
            .flat_map(|(_, mut definitions)| {
                definitions.sort_by_key(|at| {
                    std::cmp::Reverse(self.tool_definitions.get(*at).map_or(0, definition_bytes))
                });
                definitions
            })
            .filter(|at| {
                self.tool_definitions
                    .get(*at)
                    .is_some_and(|tool| tool.get("definition").is_some())
            })
            .nth(action)
    }

    /// The originating call for an actionable result row, by its displayed row.
    pub(crate) fn result_action_at_row(
        &self,
        row: usize,
        rate: Rate,
        sized: Option<Sized>,
        width: u16,
    ) -> Option<String> {
        match self.page {
            Page::Breakdown => {
                let displayed = frame(self, rate, sized, List::default().blur(), width, 0);
                let heading = displayed.rows.iter().position(|cells| {
                    cells
                        .iter()
                        .any(|(text, _, _)| text.trim() == "Largest tool results")
                })?;
                self.largest
                    .get(row.checked_sub(heading.saturating_add(1))?)?
                    .action
                    .clone()
            }
            Page::ToolResults => {
                let layout = self.result_layout(width);
                let at = layout
                    .headers
                    .binary_search_by_key(&row, |(_, header)| *header)
                    .ok()?;
                let (result, _) = layout.headers.get(at)?;
                self.results_history.get(*result)?.largest.action.clone()
            }
            Page::SystemPrompt | Page::ToolDefinitions | Page::ToolDefinition(_) => None,
        }
    }

    /// The Tool results page's row counts at `width`, counted on the first
    /// use and again after a new result, a compaction or a new width.
    fn result_layout(&self, width: u16) -> Ref<'_, ResultLayout> {
        let wrap = crate::swapped::body_width(usize::from(width)).max(1);
        if self.layout.borrow().wrap != wrap {
            let counted = ResultLayout::count(&self.results_history, wrap);
            *self.layout.borrow_mut() = counted;
        }
        self.layout.borrow()
    }

    /// The source fields the swapped-view slot reads, without formatted
    /// rows or terminal-owned interaction state.
    pub(crate) fn slot_value(&self) -> serde_json::Value {
        serde_json::json!({
            "preamble": self.preamble,
            "system_prompt": self.system_prompt,
            "tool_definitions": self.tool_definitions,
            "system": self.system,
            "tools": self.tools,
            "results": self.results,
            "results_history": self.results_history.iter().map(|result| serde_json::json!({
                "tool": result.largest.tool,
                "summary": result.largest.summary,
                "action": result.largest.action,
                "content": result.content.decode(),
                "bytes": result.largest.bytes,
            })).collect::<Vec<_>>(),
            "largest": self.largest.iter().map(|largest| serde_json::json!({
                "tool": largest.tool,
                "summary": largest.summary,
                "action": largest.action,
                "bytes": largest.bytes,
            })).collect::<Vec<_>>(),
            "names": self.names,
            "summaries": self.summaries,
            "forked": self.forked,
        })
    }
}

#[derive(Debug)]
struct ResultHistory {
    largest: Largest,
    content: StoredContent,
}

/// Where each result's rows sit on the Tool results page at one wrap width.
#[derive(Debug, Default)]
struct ResultLayout {
    /// The width the rows are counted at; zero until counted.
    wrap: usize,
    /// Each result's index in `results_history` and its header row, in
    /// page order: largest first, then arrival order.
    headers: Vec<(usize, usize)>,
    /// The header and body rows of every result.
    rows: usize,
}

impl ResultLayout {
    /// Counts the rows, decoding one result at a time and dropping its text.
    fn count(history: &[ResultHistory], wrap: usize) -> Self {
        let mut order: Vec<(usize, &ResultHistory)> = history.iter().enumerate().collect();
        order.sort_by_key(|(_, result)| std::cmp::Reverse(result.largest.bytes));
        let mut rows = 0usize;
        let headers = order
            .into_iter()
            .map(|(at, result)| {
                let header = rows;
                let body = body_rows(&result.content.decode(), wrap).len();
                rows = rows.saturating_add(body).saturating_add(1);
                (at, header)
            })
            .collect();
        Self {
            wrap,
            headers,
            rows,
        }
    }
}

#[derive(Debug)]
enum StoredContent {
    Compressed(Box<[u8]>),
    Empty,
    Plain(Vec<serde_json::Value>),
}

#[cfg(test)]
std::thread_local! {
    static STORED_CONTENT_ENCODER_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
std::thread_local! {
    static STORED_CONTENT_DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_stored_content_decodes() {
    STORED_CONTENT_DECODES.with(|count| count.set(0));
}

#[cfg(test)]
pub(crate) fn stored_content_decodes() -> usize {
    STORED_CONTENT_DECODES.with(std::cell::Cell::get)
}

#[cfg(test)]
fn reset_stored_content_encoder_builds() {
    STORED_CONTENT_ENCODER_BUILDS.with(|count| count.set(0));
}

#[cfg(test)]
fn stored_content_encoder_builds() -> usize {
    STORED_CONTENT_ENCODER_BUILDS.with(std::cell::Cell::get)
}

std::thread_local! {
    /// The deflate state the results of one turn share. A fresh state costs
    /// more than deflating a small result, and a session's open folds every
    /// tool result it ever ran; a finished turn drops it, so an idle
    /// session holds none.
    static ENCODER: RefCell<Option<ZlibEncoder<Vec<u8>>>> = const { RefCell::new(None) };
}

/// Drops the shared deflate state.
fn release_encoder() {
    ENCODER.with_borrow_mut(|encoder| *encoder = None);
}

/// `bytes` as one zlib stream, or `None` when the compressor fails.
fn deflate(bytes: &[u8]) -> Option<Vec<u8>> {
    ENCODER.with_borrow_mut(|encoder| {
        let encoder = encoder.get_or_insert_with(|| {
            #[cfg(test)]
            STORED_CONTENT_ENCODER_BUILDS.with(|count| {
                count.set(count.get().saturating_add(1));
            });
            ZlibEncoder::new(Vec::new(), Compression::default())
        });
        let written = encoder.write_all(bytes);
        // `reset` finishes the stream into the old writer, returns it, and
        // rewinds the compressor for the next result even after a failure.
        let stream = encoder.reset(Vec::new());
        written.ok().and(stream.ok())
    })
}

impl StoredContent {
    fn compress(content: Vec<serde_json::Value>) -> Self {
        if content.is_empty() {
            return Self::Empty;
        }
        let bytes = match serde_json::to_vec(&content) {
            Ok(bytes) => bytes,
            Err(_) => return Self::Plain(content),
        };
        if bytes.len() < 1_024 {
            return Self::Plain(content);
        }
        match deflate(&bytes) {
            Some(compressed) => Self::Compressed(compressed.into_boxed_slice()),
            None => Self::Plain(content),
        }
    }

    fn decode(&self) -> Vec<serde_json::Value> {
        #[cfg(test)]
        STORED_CONTENT_DECODES.with(|count| count.set(count.get().saturating_add(1)));
        match self {
            Self::Compressed(bytes) => {
                let mut decoder = ZlibDecoder::new(bytes.as_ref());
                let mut json = Vec::new();
                match decoder.read_to_end(&mut json) {
                    Ok(_) => serde_json::from_slice(&json).unwrap_or_default(),
                    Err(_) => Vec::new(),
                }
            }
            Self::Empty => Vec::new(),
            Self::Plain(content) => content.clone(),
        }
    }

    #[cfg(test)]
    fn resident_bytes(&self) -> Option<usize> {
        match self {
            Self::Compressed(bytes) => Some(bytes.len()),
            Self::Empty => Some(0),
            Self::Plain(content) => serde_json::to_vec(content).ok().map(|bytes| bytes.len()),
        }
    }
}

/// A largest tool result, in text bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Largest {
    /// The tool name, or `tool` when it is unknown.
    pub(crate) tool: String,
    /// The call's ledger summary, when known.
    pub(crate) summary: String,
    /// The originating tool-call action id, when the request was observed.
    pub(crate) action: Option<String>,
    /// The result's text size in bytes.
    pub(crate) bytes: u64,
}

/// The categories' estimated tokens capped in display order: `None`
/// until a rate is available, and when no `preamble_built` named the
/// preamble sizes — then the view shows the total alone, since a zero
/// size without a build is unknown, not known zero.
pub(crate) fn categories(
    fold: &ContextFold,
    rate: Rate,
    total: u64,
) -> Option<[(Category, u64); 4]> {
    if !fold.preamble {
        return None;
    }
    let mut remaining = total;
    let mut estimate = |bytes| {
        let tokens = rate.tokens(bytes)?.min(remaining);
        remaining = remaining.saturating_sub(tokens);
        Some(tokens)
    };
    let system = estimate(fold.system)?;
    let tools = estimate(fold.tools)?;
    let results = estimate(fold.results)?;
    Some([
        (Category::SystemPrompt, system),
        (Category::ToolDefinitions, tools),
        (Category::ToolResults, results),
        (Category::Messages, remaining),
    ])
}

/// A category's colour on the bar and its rows (`docs/tui.md`,
/// "Swapped views").
fn role_of(category: Category) -> Role {
    match category {
        Category::SystemPrompt => Role::Accent,
        Category::ToolDefinitions => Role::Info,
        Category::ToolResults => Role::Error,
        Category::Messages => Role::Text,
    }
}

/// The bar as coloured runs: one █ run per non-empty category in its
/// role, ▁ in `rule` for the room left, one │ in `attention` at the
/// compaction point. The bar spans `span` tokens in `cells` cells; with
/// no compaction point the frame passes the window and no trigger, so no
/// marker draws. No run when `cells` or `span` is 0.
pub(crate) fn bar(
    fill: &[(Category, u64)],
    span: u64,
    trigger: Option<u64>,
    cells: usize,
) -> Vec<(String, Role)> {
    if cells == 0 || span == 0 {
        return Vec::new();
    }
    let count = u128::try_from(cells).unwrap_or(u128::MAX);
    let denominator = u128::from(span);
    let mut painted = vec![Role::Rule; cells];
    let mut start = 0usize;
    let mut cumulative = 0u64;
    for (category, tokens) in fill {
        if *tokens == 0 {
            continue;
        }
        cumulative = cumulative.saturating_add(*tokens);
        let mut end = (u128::from(cumulative) * count / denominator)
            .min(count)
            .try_into()
            .unwrap_or(cells);
        // A non-empty category rounds to no cell still draws one, so
        // every non-empty category keeps its run.
        if end <= start {
            end = (start + 1).min(cells);
        }
        for role in painted
            .iter_mut()
            .skip(start)
            .take(end.saturating_sub(start))
        {
            *role = role_of(*category);
        }
        start = end;
    }
    if let Some(trigger) = trigger {
        let marker = (u128::from(trigger) * count / denominator)
            .min(count.saturating_sub(1))
            .try_into()
            .unwrap_or(cells.saturating_sub(1));
        if let Some(role) = painted.get_mut(marker) {
            *role = Role::Attention;
        }
    }
    let mut runs: Vec<(String, Role)> = Vec::new();
    for role in painted {
        let glyph = if role == Role::Attention {
            '│'
        } else if role == Role::Rule {
            '▁'
        } else {
            '█'
        };
        match runs.last_mut() {
            Some((text, last)) if *last == role => text.push(glyph),
            _ => runs.push((glyph.to_string(), role)),
        }
    }
    runs
}

/// The automatic compaction point in force: known from the session's own
/// `preamble_built`, known off when that build sets none, or unknown
/// when the session logged no `preamble_built` of its own. A rewind, a
/// fork or a workspace change continues another log, whose compaction point
/// the client never learns (`docs/tui.md`, "Swapped views").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Compaction {
    /// The compaction runs at this context size in tokens.
    At(u64),
    /// Automatic compaction is off.
    Off,
    /// No own `preamble_built` named one.
    Unknown,
}

/// The current context size, model window and automatic compaction point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Sized {
    /// The total context in tokens.
    pub(crate) total: u64,
    /// The model's context window in tokens.
    pub(crate) window: u64,
    /// The automatic compaction point in force.
    pub(crate) trigger: Compaction,
}

fn tool_definitions_frame(fold: &ContextFold, rate: Rate, list: List, width: u16) -> Frame {
    let mut rows = Vec::new();
    let body_width = crate::swapped::body_width(usize::from(width));
    for (group, definitions) in definition_groups(fold) {
        rows.push(vec![(group.heading(), None, group.ink())]);
        let mut definitions = definitions;
        definitions.sort_by_key(|at| {
            std::cmp::Reverse(fold.tool_definitions.get(*at).map_or(0, definition_bytes))
        });
        for at in definitions {
            let Some(tool) = fold.tool_definitions.get(at) else {
                continue;
            };
            let name = tool
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("tool");
            let size = rate.tokens(definition_bytes(tool)).map_or_else(
                || format!("{} bytes", about(definition_bytes(tool))),
                |tokens| format!("~{} tokens", about(tokens)),
            );
            let deferred = tool.get("deferred").and_then(serde_json::Value::as_bool) == Some(true);
            let suffix_width = crate::format::width(&size).saturating_add(if deferred {
                crate::format::width("  deferred  ")
            } else {
                2
            });
            let name = crate::text::cut(name, body_width.saturating_sub(suffix_width), "…");
            let mut cells = vec![
                ("  ".to_owned(), None, Ink::Plain),
                (
                    format!("{name}  "),
                    tool.get("definition").map(|_| Spot::Row(rows.len())),
                    Ink::Plain,
                ),
            ];
            if deferred {
                cells.push(("deferred".to_owned(), None, Ink::Muted));
                cells.push(("  ".to_owned(), None, Ink::Plain));
            }
            cells.push((size, None, Ink::Plain));
            rows.push(cells);
        }
    }
    let selected_has_action = has_selected_action(&rows, list);
    Frame {
        title: "Tool definitions".to_owned(),
        command: "/context".to_owned(),
        rows,
        joins: Vec::new(),
        split_body: None,
        title_accessory: None,
        list: if selected_has_action {
            list
        } else {
            list.blur()
        },
        gutter_mark: ratatui::style::Style::default(),
        below: Vec::new(),
        field: None,
        footer: if selected_has_action {
            "↑↓/PgUp/PgDn move · Enter/Space open · Esc back".to_owned()
        } else {
            "↑↓/PgUp/PgDn move · Esc back".to_owned()
        },
        footer_action: true,
        chrome: None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DefinitionGroup {
    Builtin,
    Mcp(String),
    Extension(String),
    Unknown,
}

impl DefinitionGroup {
    fn heading(&self) -> String {
        match self {
            Self::Builtin => "Built-in".to_owned(),
            Self::Mcp(server) => format!("MCP · {server}"),
            Self::Extension(name) => format!("Extension · {name}"),
            Self::Unknown => "Unknown".to_owned(),
        }
    }

    fn ink(&self) -> Ink {
        if *self == Self::Unknown {
            Ink::Muted
        } else {
            Ink::Heading
        }
    }
}

fn definition_groups(fold: &ContextFold) -> Vec<(DefinitionGroup, Vec<usize>)> {
    let mut groups: Vec<(DefinitionGroup, Vec<usize>)> = Vec::new();
    for (at, tool) in fold.tool_definitions.iter().enumerate() {
        let name = tool
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let owner = tool
            .get("registered_by")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let group = if owner == "builtin" {
            DefinitionGroup::Builtin
        } else if !owner.is_empty() && name.starts_with(&format!("mcp__{owner}__")) {
            DefinitionGroup::Mcp(owner.to_owned())
        } else if owner.is_empty() {
            DefinitionGroup::Unknown
        } else {
            DefinitionGroup::Extension(owner.to_owned())
        };
        if let Some((_, definitions)) = groups.iter_mut().find(|(known, _)| *known == group) {
            definitions.push(at);
        } else {
            groups.push((group, vec![at]));
        }
    }
    groups
}

fn definition_bytes(tool: &serde_json::Value) -> u64 {
    tool.get("definition")
        .map(|definition| byte_count(definition.to_string().len()))
        .unwrap_or_default()
}

fn has_selected_action(rows: &[Vec<(String, Option<Spot>, Ink)>], list: List) -> bool {
    rows.iter().any(|row| {
        row.iter()
            .any(|(_, spot, _)| matches!(spot, Some(Spot::Row(at)) if *at == list.selected()))
    })
}

type ResultRow = Vec<(String, Option<Spot>, Ink)>;

/// A result's header row, drawn at row `at`.
fn result_header(largest: &Largest, rate: Rate, width: u16, at: usize) -> ResultRow {
    let size = rate.tokens(largest.bytes).map_or_else(
        || format!("{} bytes", about(largest.bytes)),
        |tokens| format!("~{} tokens", about(tokens)),
    );
    let name = if largest.summary.is_empty() {
        largest.tool.clone()
    } else {
        format!("{} {}", largest.tool, largest.summary)
    };
    let row_width = usize::from(width.saturating_sub(10));
    let name = crate::text::cut(
        &name,
        row_width.saturating_sub(crate::format::width(&size)),
        "…",
    );
    indented(vec![
        ("  ".to_owned(), None, Ink::Plain),
        (
            name,
            largest.action.as_ref().map(|_| Spot::Row(at)),
            Ink::Muted,
        ),
        ("  ".to_owned(), None, Ink::Plain),
        (size, None, Ink::Plain),
    ])
}

/// The rows under a result's header: its content wrapped at `wrap`.
fn body_rows(content: &[serde_json::Value], wrap: usize) -> Vec<ResultRow> {
    if content.is_empty() {
        return vec![indented(row("(empty)", Ink::Muted))];
    }
    let mut rows = Vec::new();
    for part in content {
        if part.get("type").and_then(serde_json::Value::as_str) == Some("text") {
            let text = part
                .get("text")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            if text.is_empty() {
                rows.push(indented(row("(empty)", Ink::Muted)));
            } else {
                rows.extend(
                    crate::format::wrap(text, wrap)
                        .into_iter()
                        .map(|line| indented(row(line, Ink::Plain))),
                );
            }
        } else {
            let kind = part
                .get("type")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("content");
            rows.push(indented(row(format!("[{kind}]"), Ink::Muted)));
        }
    }
    rows
}

/// The Tool results page with every header row and the body rows from
/// `list.top()` for `height` rows; every other body row is empty.
fn tool_results_frame(
    fold: &ContextFold,
    rate: Rate,
    list: List,
    width: u16,
    height: usize,
) -> Frame {
    let layout = fold.result_layout(width);
    let mut rows: Vec<ResultRow> = vec![Vec::new(); layout.rows];
    // The extension requests every built-in row with an unbounded height,
    // independent of the current scroll position.
    let top = if height == usize::MAX { 0 } else { list.top() };
    let bottom = top.saturating_add(height);
    let ends = layout
        .headers
        .iter()
        .skip(1)
        .map(|(_, header)| *header)
        .chain([layout.rows]);
    for (&(at, header), end) in layout.headers.iter().zip(ends) {
        let Some(result) = fold.results_history.get(at) else {
            continue;
        };
        if let Some(row) = rows.get_mut(header) {
            *row = result_header(&result.largest, rate, width, header);
        }
        // Only a result with a body row in the window is decoded, so what a
        // frame holds follows the window, not the session (`docs/tui.md`,
        // "Performance").
        let body = header.saturating_add(1);
        let from = body.max(top);
        let to = end.min(bottom);
        if from >= to {
            continue;
        }
        let lines = body_rows(&result.content.decode(), layout.wrap);
        for (row, line) in rows
            .iter_mut()
            .take(to)
            .skip(from)
            .zip(lines.into_iter().skip(from.saturating_sub(body)))
        {
            *row = line;
        }
    }
    if rows.is_empty() {
        rows.push(indented(row("none since the last compaction", Ink::Muted)));
    }
    let selected_has_action = has_selected_action(&rows, list);
    Frame {
        title: "Tool results".to_owned(),
        command: "/context".to_owned(),
        rows,
        joins: Vec::new(),
        split_body: None,
        title_accessory: None,
        list: if selected_has_action {
            list
        } else {
            list.blur()
        },
        gutter_mark: ratatui::style::Style::default(),
        below: Vec::new(),
        field: None,
        footer: if selected_has_action {
            "↑↓/PgUp/PgDn move · Enter/Space open · Esc back".to_owned()
        } else {
            "↑↓/PgUp/PgDn move · Esc back".to_owned()
        },
        footer_action: true,
        chrome: None,
    }
}

fn tool_definition_frame(fold: &ContextFold, at: usize, list: List, width: u16) -> Frame {
    let tool = fold.tool_definitions.get(at);
    let name = tool
        .and_then(|tool| tool.get("name"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("tool");
    let definition = tool
        .and_then(|tool| tool.get("definition"))
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let pretty =
        serde_json::to_string_pretty(&definition).unwrap_or_else(|_| definition.to_string());
    let rows = crate::format::wrap(
        &pretty,
        crate::swapped::body_width(usize::from(width)).max(1),
    )
    .into_iter()
    .map(|line| vec![(line, None, Ink::Plain)])
    .collect();
    Frame {
        title: format!("Tool definition · {name}"),
        command: "/context".to_owned(),
        rows,
        joins: Vec::new(),
        split_body: None,
        title_accessory: None,
        list: list.blur(),
        gutter_mark: ratatui::style::Style::default(),
        below: Vec::new(),
        field: None,
        footer: "↑↓/PgUp/PgDn scroll · Esc back".to_owned(),
        footer_action: true,
        chrome: None,
    }
}

fn system_prompt_frame(fold: &ContextFold, rate: Rate, list: List, width: u16) -> Frame {
    let prompt = fold.system_prompt.as_deref().unwrap_or_default();
    let size = rate.tokens(byte_count(prompt.len())).map_or_else(
        || format!("{} bytes", about(byte_count(prompt.len()))),
        |tokens| format!("~{} tokens", about(tokens)),
    );
    let mut rows = vec![vec![(size, None, Ink::Muted)]];
    let (lines, ink) = if prompt.is_empty() {
        (vec!["(empty)".to_owned()], Ink::Muted)
    } else {
        (
            crate::format::wrap(
                prompt,
                crate::swapped::body_width(usize::from(width)).max(1),
            ),
            Ink::Plain,
        )
    };
    rows.extend(lines.into_iter().map(|line| vec![(line, None, ink)]));
    Frame {
        title: "System prompt".to_owned(),
        command: "/context".to_owned(),
        rows,
        joins: Vec::new(),
        split_body: None,
        title_accessory: None,
        list: list.blur(),
        gutter_mark: ratatui::style::Style::default(),
        below: Vec::new(),
        field: None,
        footer: "↑↓/PgUp/PgDn scroll · Esc back".to_owned(),
        footer_action: true,
        chrome: None,
    }
}

/// One context page uses the shared frame and scrollable body. `height` is
/// the most body rows the caller reads from `list.top()`: the Tool results
/// page leaves its other body rows empty.
pub(crate) fn frame(
    fold: &ContextFold,
    rate: Rate,
    sized: Option<Sized>,
    list: List,
    width: u16,
    height: usize,
) -> Frame {
    let rate = if fold.preamble { rate } else { Rate::default() };
    if fold.page == Page::SystemPrompt {
        return system_prompt_frame(fold, rate, list, width);
    }
    if fold.page == Page::ToolDefinitions {
        return tool_definitions_frame(fold, rate, list, width);
    }
    if fold.page == Page::ToolResults {
        return tool_results_frame(fold, rate, list, width, height);
    }
    if let Page::ToolDefinition(at) = fold.page {
        return tool_definition_frame(fold, at, list, width);
    }
    let mut rows = Vec::new();
    let mut below = Vec::new();
    if let Some(sized) = sized {
        let percent = if sized.window == 0 {
            0
        } else {
            u128::from(sized.total) * 100 / u128::from(sized.window)
        };
        let mut summary = vec![
            (
                format!("{} tokens", compact(sized.total)),
                None,
                Ink::Heading,
            ),
            (
                format!(" · {percent}% of the {} window", compact(sized.window)),
                None,
                Ink::Muted,
            ),
        ];
        if sized.total > sized.window {
            summary.push((
                " · over the window".to_owned(),
                None,
                Ink::Role(Role::Attention),
            ));
        }
        if let Compaction::At(point) = sized.trigger {
            summary.push((
                format!(" · automatic compaction at {}", compact(point)),
                None,
                Ink::Muted,
            ));
        }
        rows.push(indented(summary));
        let breakdown = categories(fold, rate, sized.total);
        let fill = breakdown.unwrap_or([
            (Category::SystemPrompt, 0),
            (Category::ToolDefinitions, 0),
            (Category::ToolResults, 0),
            (Category::Messages, sized.total),
        ]);
        // The bar spans to a known compaction point, not the window; with
        // no compaction point it spans the window and draws no marker. A
        // window of 0 draws no bar.
        let trigger = match sized.trigger {
            Compaction::At(point) => Some(point),
            Compaction::Off | Compaction::Unknown => None,
        };
        let span = trigger.unwrap_or(sized.window);
        // The bar follows the shared body width, then leaves the row indent's two columns.
        let body_width = crate::swapped::body_width(usize::from(width));
        let cells = body_width.saturating_sub(2);
        let runs = if sized.window == 0 {
            Vec::new()
        } else {
            bar(&fill, span, trigger, cells)
        };
        let mut bar_row = vec![("  ".to_owned(), None, Ink::Plain)];
        bar_row.extend(
            runs.iter()
                .map(|(text, role)| (text.clone(), None, Ink::Role(*role))),
        );
        rows.push(bar_row);
        if let Compaction::At(point) = sized.trigger {
            // The label ends under the marker, in attention; the pad
            // counts the indent's two columns.
            let mut end = 0usize;
            for (text, role) in &runs {
                end += text.chars().count();
                if *role == Role::Attention {
                    break;
                }
            }
            let (pad, label) = if runs.is_empty() {
                (String::new(), String::new())
            } else {
                let label = format!("compaction {}", compact(point));
                (
                    " ".repeat(
                        end.saturating_add(2)
                            .saturating_sub(crate::format::width(&label)),
                    ),
                    label,
                )
            };
            rows.push(vec![
                (pad, None, Ink::Plain),
                (label, None, Ink::Role(Role::Attention)),
            ]);
        }
        if breakdown.is_some() {
            for (category, tokens) in fill {
                let share = if sized.total == 0 {
                    0
                } else {
                    u128::from(tokens) * 100 / u128::from(sized.total)
                };
                let at = rows.len();
                rows.push(indented(vec![
                    ("■ ".to_owned(), None, Ink::Role(role_of(category))),
                    (
                        format!("{:<20}", label(category)),
                        (category != Category::Messages).then_some(Spot::Row(at)),
                        Ink::Plain,
                    ),
                    (format!("~{} {}%", compact(tokens), share), None, Ink::Muted),
                ]));
            }
            below.push(
                "Sizes are approximate: bytes at the session's own tokens-per-byte rate."
                    .to_owned(),
            );
        } else {
            below.push("Breakdown after a request without images.".to_owned());
        }
        if fold.forked {
            rows.push(indented(row(
                "history before the fork counts under messages",
                Ink::Muted,
            )));
        }
        // Only a known-off compaction draws the off row: an unknown one —
        // a continuation with no `preamble_built` of its own — draws
        // neither a marker nor a row.
        if sized.trigger == Compaction::Off {
            rows.push(indented(row("automatic compaction off", Ink::Muted)));
        }
        rows.push(indented(row("Largest tool results", Ink::Heading)));
        if fold.largest.is_empty() {
            rows.push(indented(row(
                "  none since the last compaction",
                Ink::Muted,
            )));
        } else {
            for result in &fold.largest {
                let size = rate.tokens(result.bytes).map_or_else(
                    || format!("{} bytes", about(result.bytes)),
                    |tokens| format!("~{} tokens", about(tokens)),
                );
                let name = if result.summary.is_empty() {
                    result.tool.clone()
                } else {
                    format!("{} {}", result.tool, result.summary)
                };
                let row_width = usize::from(width.saturating_sub(10));
                let name = crate::text::cut(
                    &name,
                    row_width.saturating_sub(crate::format::width(&size)),
                    "…",
                );
                let at = rows.len();
                rows.push(indented(vec![
                    ("  ".to_owned(), None, Ink::Plain),
                    (
                        name,
                        result.action.as_ref().map(|_| Spot::Row(at)),
                        Ink::Muted,
                    ),
                    ("  ".to_owned(), None, Ink::Plain),
                    (size, None, Ink::Plain),
                ]));
            }
        }
    } else {
        rows.push(indented(row(
            "The context shows after the session's first request.".to_owned(),
            Ink::Muted,
        )));
    }
    let selected_has_action = has_selected_action(&rows, list);
    let list = if selected_has_action {
        list
    } else {
        list.blur()
    };
    Frame {
        footer_action: true,
        joins: Vec::new(),
        split_body: None,
        title_accessory: None,
        chrome: None,
        title: "Context".to_owned(),
        command: "/context".to_owned(),
        rows,
        list,
        gutter_mark: ratatui::style::Style::default(),
        below,
        field: None,
        footer: if selected_has_action {
            "↑↓/PgUp/PgDn move · Enter/Space open · Esc close".to_owned()
        } else {
            "↑↓/PgUp/PgDn move · Esc close".to_owned()
        },
    }
}

fn label(category: Category) -> &'static str {
    match category {
        Category::SystemPrompt => "system prompt",
        Category::ToolDefinitions => "tool definitions",
        Category::ToolResults => "tool results",
        Category::Messages => "messages",
    }
}

fn row(text: impl Into<String>, ink: Ink) -> Vec<(String, Option<Spot>, Ink)> {
    vec![(text.into(), None, ink)]
}

/// A body row indented two columns, as the breakdown draws
/// (`docs/tui.md`, "Swapped views").
fn indented(mut row: Vec<(String, Option<Spot>, Ink)>) -> Vec<(String, Option<Spot>, Ink)> {
    row.insert(0, ("  ".to_owned(), None, Ink::Plain));
    row
}

fn byte_count(bytes: usize) -> u64 {
    u64::try_from(bytes).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[path = "context_view_tests.rs"]
mod tests;
