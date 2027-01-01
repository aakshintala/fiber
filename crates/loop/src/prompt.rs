//! The preamble texts (`docs/system-prompt.md`, "The texts"): the one
//! `section` splitter every prompt file goes through, `fill` for its
//! placeholders, and the system prompt assembly.

use std::fmt::Display;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

/// Re-reads `skills.disabled` at each turn start, with the check for
/// added and removed skills (`docs/configuration.md`, "When Fiber
/// reads configuration"): `main` injects a reader loading the
/// configuration as at session start, `-c` overrides included. Absent
/// in tests and delegates, where the static list stays in force.
pub type DisabledReader =
    Arc<dyn Fn() -> Result<Vec<String>, contract::events::Notice> + Send + Sync>;

/// The configuration's deferral input (`docs/tools.md`, "Tool search"):
/// which registered tools the preamble sends deferred. `PromptInputs::new`
/// leaves every tool to its own definition.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Deferrals {
    /// Per-tool override by name: when set, it wins over `full_servers`
    /// ("key wins"). The factory-built search tool, matched by its
    /// definition's name, is always left in full.
    pub tools: std::collections::BTreeMap<String, bool>,
    /// Servers declared in full: their tools are sent in full unless
    /// `tools` names one.
    pub full_servers: std::collections::BTreeSet<String>,
}

/// How a tool is offered (`docs/tools.md`, "Which tools the model sees").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ToolMode {
    /// Declared to the model.
    #[default]
    On,
    /// Not declared; a script can call it.
    ScriptOnly,
    /// Not declared and never callable.
    Off,
}

impl ToolMode {
    /// The mode that says whether skills are listed.
    pub(crate) fn listed(listed: bool) -> Self {
        if listed { Self::On } else { Self::Off }
    }

    /// The mode the configuration value `name` names.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "on" => Some(Self::On),
            "script_only" => Some(Self::ScriptOnly),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// The configuration's tool modes (`docs/tools.md`, "Which tools the
/// model sees"): read when a preamble is built. `PromptInputs::new` leaves
/// every tool on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolModes {
    /// `tools."<name>".mode` by tool name.
    pub tools: std::collections::BTreeMap<String, ToolMode>,
    /// `tools_default`.
    pub default: ToolMode,
}

/// The names one preamble build leaves undeclared, by what may still call
/// them.
#[derive(Debug, Default)]
pub(crate) struct Undeclared {
    /// Never callable.
    pub(crate) off: std::collections::BTreeSet<String>,
    /// Callable by a script.
    pub(crate) script_only: std::collections::BTreeSet<String>,
}

impl ToolModes {
    /// The mode the configuration gives `name`: its own wins, else
    /// `tools_default` for a built-in's name, whoever holds it, else on.
    fn configured(&self, name: &str) -> ToolMode {
        self.tools.get(name).copied().unwrap_or({
            if contract::tool::is_built_in(name) {
                self.default
            } else {
                ToolMode::On
            }
        })
    }

    /// The mode of the tool `name`: as configured, but the search tool
    /// cannot be script-only and counts as off.
    pub(crate) fn mode(&self, name: &str) -> ToolMode {
        match self.configured(name) {
            ToolMode::ScriptOnly if name == contract::provider::TOOL_SEARCH => ToolMode::Off,
            mode @ (ToolMode::On | ToolMode::ScriptOnly | ToolMode::Off) => mode,
        }
    }

    /// Whether the tool named `name` is script-only.
    pub fn script_only(&self, name: &str) -> bool {
        self.mode(name) == ToolMode::ScriptOnly
    }

    /// Whether the tool named `name` is declared to the model.
    pub fn on(&self, name: &str) -> bool {
        self.mode(name) == ToolMode::On
    }

    /// Whether the registered tool `name` is one a script cannot run: the
    /// search tool and a tool that runs scripts, when configured
    /// script-only.
    fn unscriptable(
        &self,
        name: &str,
        tools: &std::collections::BTreeMap<String, crate::calls::Registered>,
    ) -> bool {
        self.configured(name) == ToolMode::ScriptOnly
            && (name == contract::provider::TOOL_SEARCH
                || tools
                    .get(name)
                    .is_some_and(|(_, tool, _)| tool.runs_scripts()))
    }

    /// Whether any of Fiber's built-in tools is not on.
    pub fn any_built_in_off(&self) -> bool {
        contract::tool::built_in_names().any(|name| !self.on(name))
    }

    /// The built-in and registered names that are not declared.
    pub(crate) fn undeclared(
        &self,
        tools: &std::collections::BTreeMap<String, crate::calls::Registered>,
    ) -> Undeclared {
        let mut undeclared = Undeclared::default();
        for name in contract::tool::built_in_names()
            .map(|name| -> &str { name })
            .chain(tools.keys().map(String::as_str))
        {
            match self.mode(name) {
                ToolMode::On => {}
                ToolMode::ScriptOnly if !self.unscriptable(name, tools) => {
                    undeclared.script_only.insert(name.to_owned());
                }
                ToolMode::ScriptOnly | ToolMode::Off => {
                    undeclared.off.insert(name.to_owned());
                }
            }
        }
        undeclared
    }

    /// One notice for each mode that does not do what it says: a name no
    /// tool has, and a script-only mode on a tool a script cannot run.
    pub(crate) fn notices(
        &self,
        tools: &std::collections::BTreeMap<String, crate::calls::Registered>,
    ) -> Vec<contract::events::Notice> {
        let unknown = self
            .tools
            .keys()
            .filter(|name| !contract::tool::is_built_in(name) && !tools.contains_key(*name))
            .map(|name| {
                format!("`tools.\"{name}\".mode` has no effect: no tool is named `{name}`.")
            });
        let unscriptable = tools
            .keys()
            .map(String::as_str)
            .chain(
                (!tools.contains_key(contract::provider::TOOL_SEARCH))
                    .then_some(contract::provider::TOOL_SEARCH),
            )
            .filter(|name| self.unscriptable(name, tools))
            .map(|name| format!("`{name}` cannot be script-only, so `script_only` leaves it off."));
        unknown.chain(unscriptable).map(notice).collect()
    }
}

/// A `config_key_ignored` notice saying `message`.
fn notice(message: String) -> contract::events::Notice {
    contract::events::Notice {
        code: contract::ErrorCode::ConfigKeyIgnored,
        message,
        extension: None,
    }
}

/// The notice for script-only tools no declared tool can reach, or `None`.
pub(crate) fn unreachable_notice(
    script_only: &[String],
    runner: bool,
) -> Option<contract::events::Notice> {
    (!script_only.is_empty() && !runner).then(|| {
        notice(format!(
            "The model cannot reach the script-only tools {}: no tool that runs scripts is declared.",
            script_only
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ))
    })
}

/// Where the session's docs line points (`docs/system-prompt.md`, "The
/// docs line"): the installed `docs/` tree, or the website when it is
/// missing from Fiber home.
#[derive(Debug, Clone)]
pub enum DocsPlace {
    /// The installed `docs/` directory in Fiber home.
    Installed(PathBuf),
    /// The website's docs address when `docs/` is not installed.
    Website(&'static str),
}

/// What a preamble build reads, once (`docs/system-prompt.md`, "The
/// system prompt" and `docs/prompt-cache.md`, "The preamble").
/// [`PromptInputs::new`] returns every optional input absent, and the
/// 1-hour lifetime.
#[derive(Clone)]
pub struct PromptInputs {
    /// `SYSTEM.md` text.
    pub system: Option<String>,
    /// `APPEND_SYSTEM.md` text.
    pub append: Option<String>,
    /// The model's addendum.
    pub addendum: Option<String>,
    /// `(extension name, prompt text)`, any order.
    pub extensions: Vec<(String, String)>,
    /// The model's context window, in tokens: its declared window, always
    /// positive on the composition paths that build a session.
    pub context_window: u64,
    /// Fiber home, for the global `AGENTS.md` and installed `docs/skills/`.
    pub home: PathBuf,
    /// `instructions.global`: whether `home`'s `AGENTS.md` is read. A
    /// session reads it once, when its process starts.
    pub global_instructions: bool,
    /// Fiber home's legacy skills directory, whose entries receive ignored-place notices.
    pub fiber_home_skills: Option<PathBuf>,
    /// The person's home; `~/.agents/skills` is under it.
    pub agents_home: Option<PathBuf>,
    /// Where the docs line points; `None` renders no docs line.
    pub docs: Option<DocsPlace>,
    /// Each loaded extension's name and package directory, for its
    /// `skills/` and `prompts/`.
    pub extension_dirs: Vec<(String, PathBuf)>,
    /// Each extension section's files for the opening message, in send
    /// order.
    pub extension_sections: Vec<(String, Vec<PathBuf>, Option<u64>)>,
    /// `skills.disabled`, every layer unioned.
    pub skills_disabled: Vec<String>,
    /// Re-reads `skills.disabled` at each turn start; `None` keeps the
    /// static list.
    pub skills_disabled_now: Option<DisabledReader>,
    /// The shell, or `unknown` when `SHELL` is unset.
    pub shell: String,
    /// The session log's path.
    pub session_log: String,
    /// The clock the opening message's date is read from.
    pub clock: Arc<dyn contract::clock::Clock>,
    /// The time zone the opening message's date is rendered in.
    pub time_zone: jiff::tz::TimeZone,
    /// The credential label every request uses, which `preamble_built`
    /// records; absent when the provider takes no credential.
    pub credential: Option<String>,
    /// The prompt-cache lifetime (`docs/prompt-cache.md`, "Cache
    /// lifetime").
    pub cache_lifetime: contract::events::CacheLifetime,
    /// The session's one reasoning setting (`docs/model-routing.md`,
    /// "Thinking"); `None` sends nothing.
    pub thinking: Option<contract::ThinkingLevel>,
    /// Which registered tools the preamble sends deferred (`docs/tools.md`,
    /// "Tool search").
    pub deferrals: Deferrals,
    /// Which tools are on (`docs/tools.md`, "Which tools the model sees").
    pub modes: ToolModes,
}

impl PromptInputs {
    /// Every optional input absent, and the 1-hour lifetime: `home` is
    /// Fiber home, `shell` the shell or `unknown`, `session_log` the
    /// session log's path, `clock` the clock the date is read from, and
    /// `context_window` the model's declared window, in tokens.
    pub fn new(
        home: PathBuf,
        shell: String,
        session_log: String,
        clock: Arc<dyn contract::clock::Clock>,
        context_window: u64,
    ) -> Self {
        Self {
            system: None,
            append: None,
            addendum: None,
            extensions: Vec::new(),
            context_window,
            home,
            global_instructions: true,
            fiber_home_skills: None,
            agents_home: None,
            docs: None,
            extension_dirs: Vec::new(),
            extension_sections: Vec::new(),
            skills_disabled: Vec::new(),
            skills_disabled_now: None,
            shell,
            session_log,
            clock,
            time_zone: jiff::tz::TimeZone::UTC,
            credential: None,
            cache_lifetime: contract::events::CacheLifetime::OneHour,
            thinking: None,
            deferrals: Deferrals::default(),
            modes: ToolModes::default(),
        }
    }
}

const SYSTEM_MD: &str = include_str!("../prompt/system.md");
const MESSAGES_MD: &str = include_str!("../prompt/messages.md");

/// The section named `name` in `md`: from its `## name` line to the next
/// line starting `## `, with blank lines at either end removed.
pub(crate) fn section(md: &str, name: &str) -> String {
    let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
    for line in md.lines() {
        if let Some(at) = line.strip_prefix("## ") {
            groups.push((at, vec![line]));
        } else if let Some((_, lines)) = groups.last_mut() {
            lines.push(line);
        }
    }
    let lines = groups
        .iter()
        .find(|(at, _)| *at == name)
        .map(|(_, lines)| lines.as_slice())
        .unwrap_or_default();
    let end = lines
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .map_or(0, |at| at + 1);
    lines
        .iter()
        .take(end)
        .copied()
        .collect::<Vec<_>>()
        .join("\n")
}

/// `template` with each `{name}` replaced by its value in `values`, left
/// to right, once: inserted text is never re-scanned, so a value holding
/// `{date}` stays as is. An unknown `{x}` is left alone.
pub(crate) fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open..];
        let Some(end) = after.find('}') else {
            out.push_str(after);
            return out;
        };
        let name = &after[1..end];
        if !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'/')
        {
            if let Some((_, value)) = values.iter().find(|(k, _)| *k == name) {
                out.push_str(value);
            } else {
                out.push_str(&after[..end + 1]);
            }
            rest = &after[end + 1..];
        } else {
            out.push('{');
            rest = &after[1..];
        }
    }
    out.push_str(rest);
    out
}

/// The body of a `messages.md` section: its `## name` line dropped and
/// blank lines at either end removed, ready to `fill`.
fn body(md: &str, name: &str) -> String {
    section(md, name)
        .lines()
        .skip(1)
        .skip_while(|l| l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every `messages.md` section's body, parsed once: each distinct `##
/// name` line in file order holds what [`body`] returns for it today,
/// so the first of duplicates wins and a missing name reads `""`.
pub(crate) fn message(name: &str) -> &'static str {
    static MESSAGES: OnceLock<Vec<(&'static str, String)>> = OnceLock::new();
    let table = MESSAGES.get_or_init(|| {
        let mut names: Vec<&'static str> = Vec::new();
        for line in MESSAGES_MD.lines() {
            if let Some(at) = line.strip_prefix("## ")
                && !names.contains(&at)
            {
                names.push(at);
            }
        }
        names
            .into_iter()
            .map(|at| (at, body(MESSAGES_MD, at)))
            .collect()
    });
    table
        .iter()
        .find(|(at, _)| *at == name)
        .map(|(_, text)| text.as_str())
        .unwrap_or("")
}

/// The `"Largest"` text of a size notice, when `total` bytes pass 10% of
/// the `window`-token context window at four bytes a token: the three
/// largest `sources` by bytes, ties in input order, as `"{name}
/// ({bytes} bytes)"` joined with `", "`. Exactly 10% is not over. A
/// total too big to multiply is over, as it must be.
pub(crate) fn oversize<N: Display>(
    total: u128,
    window: u64,
    sources: Vec<(N, u128)>,
) -> Option<String> {
    if total.saturating_mul(10) <= u128::from(window) * 4 {
        return None;
    }
    let mut ranked = sources;
    ranked.sort_by_key(|source| std::cmp::Reverse(source.1));
    Some(
        ranked
            .into_iter()
            .take(3)
            .map(|(name, bytes)| format!("{name} ({bytes} bytes)"))
            .collect::<Vec<_>>()
            .join(", "),
    )
}

fn present(text: &str) -> Option<String> {
    let trimmed = text.trim_end().to_owned();
    if trimmed.trim().is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn append_line(section: &mut String, line: &str) {
    if !line.is_empty() {
        section.push_str("\n\n");
        section.push_str(line);
    }
}

/// The unattended line, without its last sentence when `ask_user` is off.
pub(crate) fn unattended_line(ask_user: bool) -> &'static str {
    let line = message("unattended");
    match line.split_once(" Ask with `ask_user`") {
        Some((kept, _)) if !ask_user => kept,
        Some(_) | None => line,
    }
}

/// The system prompt (`docs/system-prompt.md`, "The system prompt", R1
/// with R4, R5, P2 and P3). `tools` is `(name, guidelines, deferred)` in
/// any order; a deferred tool's guidelines are left out and the rest go
/// in tool-name order. `script_only` is the sorted names to list after
/// them, empty when the section is left out. Empty parts leave no blank
/// line.
pub(crate) fn system_prompt(
    inputs: &PromptInputs,
    model: &str,
    unattended: bool,
    tools: &[(String, Option<String>, bool)],
    script_only: &[String],
) -> String {
    // Part 1: Fiber's text, or the person's SYSTEM.md in its place.
    let first = match inputs.system.as_deref().and_then(present) {
        Some(system) => system,
        None => SYSTEM_MD.trim_end().to_owned(),
    };
    // Part 2: the tools' guidelines in tool-name order.
    let tool_template = message("tool").to_owned();
    let tools_template = message("tools").to_owned();
    let mut ordered: Vec<&(String, Option<String>, bool)> = tools.iter().collect();
    ordered.sort_by(|a, b| a.0.cmp(&b.0));
    let mut filled_tools = Vec::new();
    for (name, guidelines, deferred) in ordered {
        if *deferred {
            continue;
        }
        let Some(text) = guidelines.as_deref().and_then(present) else {
            continue;
        };
        filled_tools.push(fill(
            &tool_template,
            &[("name", name), ("guidelines", &text)],
        ));
    }
    let second = if filled_tools.is_empty() {
        None
    } else {
        Some(fill(
            &tools_template,
            &[("guidelines", &filled_tools.join("\n\n"))],
        ))
    };
    // Part 3: the session section.
    let session_template = message("session").to_owned();
    let mut third = fill(&session_template, &[("model", model)]);
    if let Some(docs) = &inputs.docs {
        let line = match docs {
            DocsPlace::Installed(path) => {
                fill(message("docs"), &[("path", &path.display().to_string())])
            }
            DocsPlace::Website(url) => fill(message("docs-website"), &[("url", url)]),
        };
        append_line(&mut third, &line);
    }
    if unattended {
        let line = unattended_line(inputs.modes.on(contract::tool::PERSON_ASKER)).to_owned();
        append_line(&mut third, &line);
    }
    if let Some(addendum) = inputs.addendum.as_deref().and_then(present) {
        third.push_str("\n\n");
        third.push_str(&addendum);
    }
    // Part 4: each extension's text in extension-name order.
    let extension_template = message("extension").to_owned();
    let mut ordered_ext: Vec<&(String, String)> = inputs.extensions.iter().collect();
    ordered_ext.sort_by(|a, b| a.0.cmp(&b.0));
    let mut filled_ext = Vec::new();
    for (name, text) in ordered_ext {
        let Some(text) = present(text) else {
            continue;
        };
        filled_ext.push(fill(
            &extension_template,
            &[("extension", name), ("text", &text)],
        ));
    }
    let fourth = if filled_ext.is_empty() {
        None
    } else {
        Some(filled_ext.join("\n\n"))
    };
    // Part 5: the person's APPEND_SYSTEM.md.
    let fifth = inputs.append.as_deref().and_then(present);
    let scripted = (!script_only.is_empty()).then(|| {
        fill(
            message("script-only"),
            &[("names", &script_only.join(", "))],
        )
    });
    let mut parts = vec![first];
    parts.extend(second);
    parts.extend(scripted);
    parts.push(third);
    if let Some(fourth) = fourth {
        parts.push(fourth);
    }
    if let Some(fifth) = fifth {
        parts.push(fifth);
    }
    // Every part above is already trailing-trimmed; an empty one never
    // entered. Join with a blank line.
    parts.join("\n\n")
}

/// What `build` returns: the system prompt text, the tool definitions in
/// name order for requests, the `preamble_built` payload, and the built
/// search tool with its definition when a search is due.
pub(crate) type Built = (
    String,
    Vec<contract::provider::ToolDefinition>,
    contract::events::PreambleBuilt,
    Option<(
        std::sync::Arc<dyn contract::tool::Tool>,
        contract::provider::ToolDefinition,
    )>,
);

/// The catalogue and sources a search factory builds from (`docs/tools.md`,
/// "Tool search"): the `deferred` definitions in registry order, and the
/// sorted, de-duplicated `registered_by` of the deferred tools, leaving out
/// `builtin`.
pub(crate) fn catalogue_and_sources(
    tools: &std::collections::BTreeMap<String, crate::calls::Registered>,
    deferred: &std::collections::BTreeSet<String>,
) -> (Vec<contract::provider::ToolDefinition>, Vec<String>) {
    let catalogue: Vec<contract::provider::ToolDefinition> = deferred
        .iter()
        .filter_map(|name| tools.get(name).map(|(_, _, definition)| definition.clone()))
        .collect();
    let mut sources: Vec<String> = deferred
        .iter()
        .filter_map(|name| tools.get(name).map(|(by, _, _)| by.clone()))
        .filter(|by| by != "builtin")
        .collect();
    sources.sort();
    sources.dedup();
    (catalogue, sources)
}

/// One preamble build: the system prompt text, the tool definitions in
/// name order for requests, and the `preamble_built` payload
/// (`docs/prompt-cache.md`, "The preamble" and `docs/events.md`,
/// "`preamble_built`"). `thinking` is the inputs' level, absent when none;
/// `credential` is the inputs' label. `trigger_at` is
/// the automatic compaction's trigger, absent when it is off. `factory`
/// builds the search tool the build declares when due (`docs/tools.md`,
/// "Tool search"): on a model without deferral, or without a factory,
/// every tool is sent in full and no search is built. The fourth part is
/// the built tool with its definition, `None` when no search is due: no
/// factory, no deferral, an empty deferred set, or the factory-built name
/// already registered, whose general rule keeps the registered tool and
/// records the factory's loss in `replaced`.
#[allow(
    clippy::too_many_arguments,
    reason = "the one build takes each preamble input; a struct would only rename them"
)]
pub(crate) fn build(
    inputs: &PromptInputs,
    model: &str,
    unattended: bool,
    tools: &std::collections::BTreeMap<String, crate::calls::Registered>,
    provider: &dyn contract::provider::Provider,
    reason: contract::events::PreambleReason,
    mut replaced: Vec<contract::events::ToolReplaced>,
    trigger_at: Option<u64>,
    factory: Option<&crate::ToolSearchFactory>,
) -> Built {
    // The effective deferral of each registered tool (`docs/tools.md`,
    // "Deferral is a property of the model" and "What is deferred by
    // default"): a model without deferral, or no factory, defers nothing.
    // Otherwise a per-tool key wins over `full_servers`, which wins over
    // the tool's own definition. A hosted tool is never effectively
    // deferred: the provider runs it, so there is nothing to load.
    let script_only: Vec<String> = inputs
        .modes
        .undeclared(tools)
        .script_only
        .into_iter()
        .filter(|name| tools.contains_key(name))
        .collect();
    let on: std::collections::BTreeMap<String, crate::calls::Registered> = tools
        .iter()
        .filter(|(name, _)| inputs.modes.on(name))
        .map(|(name, registered)| (name.clone(), registered.clone()))
        .collect();
    let tools = &on;
    // With `tool_search` off nothing could load a deferred tool, so every
    // tool is declared in full.
    let deferring =
        provider.defers() && factory.is_some() && inputs.modes.on(contract::provider::TOOL_SEARCH);
    let mut effective: std::collections::BTreeMap<&str, bool> = std::collections::BTreeMap::new();
    for (name, (by, _, definition)) in tools.iter() {
        let own = match inputs.deferrals.tools.get(name) {
            Some(deferred) => *deferred,
            None => definition.deferred && !inputs.deferrals.full_servers.contains(by),
        };
        effective.insert(
            name.as_str(),
            deferring && own && definition.hosted.is_none(),
        );
    }
    // The catalogue and sources the factory builds the search tool from:
    // the deferred definitions in registry order, and the sorted,
    // de-duplicated `registered_by` of the deferred tools, leaving out
    // `builtin`.
    let deferred: std::collections::BTreeSet<String> = effective
        .iter()
        .filter(|(_, deferred)| **deferred)
        .map(|(name, _)| (*name).to_owned())
        .collect();
    let (catalogue, sources) = catalogue_and_sources(tools, &deferred);
    let mut built: Option<(
        std::sync::Arc<dyn contract::tool::Tool>,
        contract::provider::ToolDefinition,
    )> = None;
    let mut search_name: Option<String> = None;
    if !catalogue.is_empty()
        && let Some(factory) = factory
    {
        // The search name is read from the built tool's own definition,
        // never a literal: the tool the factory builds is the search tool
        // by role (`docs/architecture.md`, "Tool seam").
        let search = factory(&catalogue, &sources);
        let definition = search.definition();
        let name = definition.name.clone();
        if let Some((by, _, _)) = tools.get(&name) {
            // The general replaces rule keeps the registered tool: the
            // factory's tool is not registered, and the loss is recorded
            // as `register` records one.
            replaced.push(contract::events::ToolReplaced {
                name: name.clone(),
                from: "builtin".to_owned(),
                to: by.clone(),
            });
            search_name = Some(name);
        } else {
            search_name = Some(name.clone());
            built = Some((search, definition));
        }
    }
    // The factory-built search name is never deferred: a configuration key
    // naming it leaves its tool in full.
    if let Some(name) = &search_name
        && let Some(deferred) = effective.get_mut(name.as_str())
    {
        *deferred = false;
    }
    let search_definition = built.as_ref().map(|(_, definition)| definition.clone());
    // Every declared definition in name order, the built search merged
    // into registry order.
    let mut ordered: Vec<(String, String, contract::provider::ToolDefinition, bool)> = tools
        .iter()
        .map(|(name, (by, _, definition))| {
            (
                name.clone(),
                by.clone(),
                definition.clone(),
                effective.get(name.as_str()).copied().unwrap_or(false),
            )
        })
        .collect();
    if let Some(definition) = search_definition {
        // The registry arrives in name order, so the pushed search sorts
        // into place; no manual index to misplace.
        ordered.push((
            definition.name.clone(),
            "builtin".to_owned(),
            definition,
            false,
        ));
        ordered.sort_by(|a, b| a.0.cmp(&b.0));
    }
    let infos: Vec<(String, Option<String>, bool)> = ordered
        .iter()
        .map(|(name, _, _, deferred)| {
            // A guideline comes from the registered tool, or from the built
            // search tool when the row is the search the build declares.
            let guidelines = tools
                .get(name)
                .and_then(|(_, tool, _)| tool.guidelines())
                .or_else(|| {
                    let (search, _) = built.as_ref()?;
                    (search.definition().name == *name).then(|| search.guidelines())?
                });
            (name.clone(), guidelines, *deferred)
        })
        .collect();
    // A deferred tool is declared, so a deferred runner counts.
    let runner = tools.values().any(|(_, tool, _)| tool.runs_scripts());
    let listed: &[String] = if runner { &script_only } else { &[] };
    let system = system_prompt(inputs, model, unattended, &infos, listed);
    // The definitions the request sends carry the effective flag, so the
    // wire and `preamble_built` agree on every tool (a key turning a tool
    // off, or a server declared in full, sends it in full). The
    // factory-built search definition keeps `deferred: false`.
    let definitions: Vec<contract::provider::ToolDefinition> = ordered
        .iter()
        .map(|(_, _, definition, deferred)| {
            let mut definition = definition.clone();
            definition.deferred = *deferred;
            definition
        })
        .collect();
    let wire = provider.wire_tools(&definitions);
    let sent: Vec<contract::events::SentTool> = ordered
        .iter()
        .zip(wire)
        .map(
            |((name, by, _, deferred), definition_wire)| contract::events::SentTool {
                name: name.clone(),
                registered_by: by.clone(),
                deferred: *deferred,
                definition: definition_wire,
            },
        )
        .collect();
    let tool_choice = "auto".to_owned();
    let cache_lifetime = inputs.cache_lifetime;
    let event = contract::events::PreambleBuilt {
        // The loop sets it from the modes, beside the budget.
        built_in_off: false,
        script_only,
        reason,
        model: model.to_owned(),
        context_window: inputs.context_window,
        trigger_at,
        budget: None,
        thinking: inputs.thinking.map(|level| level.as_str().to_owned()),
        tool_choice,
        cache_lifetime,
        credential: inputs.credential.clone(),
        system_prompt: system.clone(),
        tools: sent,
        replaced,
    };
    (system, definitions, event, built)
}

/// The `tool_definitions_large` notice, when the definitions declared in
/// full pass 10% of the context window (`docs/tools.md`, "Size warning").
/// A definition's size is its serialized bytes at four bytes a token, and
/// its source is the `registered_by` the event records.
/// Exactly 10% is not over, so `>` compares the
/// unrounded cross products. `supported` is true exactly when the loop
/// holds a search factory and the provider defers, and `search_on` when
/// `tool_search` is on. They choose the message's advice and last sentence
/// as the doc's "Size warning" says, never whether the notice exists.
pub(crate) fn definitions_notice(
    event: &contract::events::PreambleBuilt,
    supported: bool,
    search_on: bool,
) -> Option<contract::events::Notice> {
    let window = event.context_window;
    let mut sources: std::collections::BTreeMap<&str, u128> = std::collections::BTreeMap::new();
    for tool in event.tools.iter().filter(|tool| !tool.deferred) {
        let bytes = serde_json::to_string(&tool.definition).map_or(0, |text| text.len() as u128);
        *sources.entry(tool.registered_by.as_str()).or_default() += bytes;
    }
    let total: u128 = sources.values().sum();
    let largest = oversize(total, window, sources.into_iter().collect())?;
    let mut message = format!(
        "Tool definitions declared in full are about {} tokens, over 10% of the {window}-token context window. Largest: {largest}. Leave tools out with `tools.disabled` in an MCP server's or extension's configuration",
        total / 4,
    );
    message.push_str(if supported && search_on {
        ", or defer one with `tools.\"<name>\".deferred`."
    } else {
        "."
    });
    if !supported {
        message.push_str(" Deferral is off for this model, so every tool is declared in full.");
    } else if !search_on {
        message.push_str(
            " Deferral is off because `tool_search` is off, so every tool is declared in full.",
        );
    }
    Some(contract::events::Notice {
        code: contract::ErrorCode::ToolDefinitionsLarge,
        message,
        extension: None,
    })
}

#[cfg(test)]
#[path = "prompt_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tool_modes_tests.rs"]
mod tool_modes_tests;
