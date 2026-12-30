//! Starting a rewind or fork from a step boundary (`docs/events.md`,
//! "Rewind" and `docs/delegates.md`, "Forks"), or a workspace move from
//! the tip (`docs/events.md`, "Change workspace"): the inherited
//! preamble, history and worktree.

use std::collections::HashMap;
use std::path::Path;

use contract::events::EventKind;
use contract::events::{
    Event, NamedBy, Parent, Rewind, SessionNamed, SessionStarted, ToolCallRequested,
};
use contract::provider::Input;
use contract::shapes::{Effect, Point, Worktree};
use contract::{ActionId, Envelope, Seq, SessionId};
use serde_json::Value;

use crate::naming::clean_name;
use crate::prompt::{fill, message};
use crate::{Error, Loop, Preamble, Session, ToolSearchFactory, variables};

pub(crate) mod command;
pub(crate) mod stop;
pub(crate) mod summary;
pub(crate) mod workspace;

const FORK_NAME_PREFIX: &str = "fork of ";

/// Makes the source name a provisional child name, without stacking prefixes.
fn fork_name(source: Option<SessionNamed>) -> Option<SessionNamed> {
    let source = source?.name?;
    let mut root = source.as_str();
    while let Some(stripped) = root.strip_prefix(FORK_NAME_PREFIX) {
        root = stripped;
    }
    Some(SessionNamed {
        name: Some(clean_name(&format!("{FORK_NAME_PREFIX}{root}"))),
        by: NamedBy::Fork,
    })
}

/// What a rewind or fork starts from: a point and its inherited worktree.
pub struct Rewound {
    /// The point the new session continues from.
    pub from: Point,
    /// The continued session's worktree, when it runs in one. The new
    /// session runs there too and never removes it.
    pub worktree: Option<Worktree>,
    /// Whether this is a person's rewind or a delegate's fork.
    pub how: Continuation,
    /// Builds the `tool_search` tool the first request declares when the
    /// logged preamble deferred tools (`docs/tools.md`, "Tool search"):
    /// `None` renders logged searches as text.
    pub factory: Option<ToolSearchFactory>,
    /// The accepted starting run-layer overrides to record on the new
    /// continuation. Delegate forks ignore these for event recording.
    pub overrides: Vec<String>,
}

impl Rewound {
    /// The source's effective name: its non-null name at the selected point,
    /// its continuation's latest non-null name, or its cleaned first prompt.
    pub fn effective_name(
        point_dir: &Path,
        point: Seq,
        continuation_dir: &Path,
    ) -> Option<SessionNamed> {
        name_at_point(point_dir, point)
            .filter(|named| named.name.is_some())
            .or_else(|| latest_non_null_name(continuation_dir))
            .or_else(|| {
                crate::status::first_prompt(continuation_dir)
                    .filter(|prompt| !prompt.is_empty())
                    .map(|name| SessionNamed {
                        name: Some(name),
                        by: NamedBy::Model,
                    })
            })
    }
}

/// How a session continues another's history from a point.
pub enum Continuation {
    /// A person's rewind (`docs/events.md`, "Rewind").
    Rewind {
        /// Fiber's note: files written, shell calls and jobs since the point.
        note: String,
        /// The old session's summary of the path after the point, when requested.
        summary: Option<String>,
        /// The selected-point name, the continuation's latest non-null name,
        /// or its cleaned first prompt; Fiber stores it as a provisional child name.
        name: Option<SessionNamed>,
    },
    /// A fork continues another session's history from a point. `None`
    /// is a hub-started fork; `Some` is a delegate fork.
    Fork {
        /// The delegate parent, absent for a hub-started fork.
        parent: Option<Parent>,
        /// The effective source name before the child prefix.
        name: Option<SessionNamed>,
    },
    /// The continuation's resolved reviewer mode, set by the main session
    /// startup before the loop writes the inherited preamble.
    ReviewerMode {
        /// The rewind or fork being started.
        continuation: Box<Continuation>,
        /// Whether reviewer fallback remains enabled in the new session.
        enabled: bool,
    },
}

impl Continuation {
    /// Carries the session's effective reviewer setting into the continuation
    /// writer, which must record it before the inherited preamble.
    pub fn with_reviewer_enabled(self, enabled: bool) -> Self {
        match self {
            Self::ReviewerMode { continuation, .. } => Self::ReviewerMode {
                continuation,
                enabled,
            },
            continuation @ Self::Rewind { .. } | continuation @ Self::Fork { .. } => {
                Self::ReviewerMode {
                    continuation: Box::new(continuation),
                    enabled,
                }
            }
        }
    }

    /// Whether this continuation starts a fork, including when its reviewer
    /// mode has already been attached by session startup.
    pub fn is_fork(&self) -> bool {
        match self {
            Self::Rewind { .. } => false,
            Self::Fork { .. } => true,
            Self::ReviewerMode { continuation, .. } => continuation.is_fork(),
        }
    }

    fn reviewer_mode(self) -> (Self, bool) {
        match self {
            Self::ReviewerMode {
                continuation,
                enabled,
            } => {
                let (continuation, _) = continuation.reviewer_mode();
                (continuation, enabled)
            }
            continuation @ Self::Rewind { .. } | continuation @ Self::Fork { .. } => {
                (continuation, true)
            }
        }
    }
}

impl Loop {
    /// Starts a rewind or fork with the old log folded through `start.from`.
    /// A rewind carries its note, summary and selected source name; a fork
    /// carries its parent and effective source name. Both store a provisional
    /// prefixed name when the effective source has one.
    /// Both inherit the worktree, start without jobs, and continue the latest
    /// logged preamble verbatim. Its build is recorded in the child's own log
    /// for status and resume. Everything a new loop runs on rides
    /// [`crate::Session`].
    pub fn rewound(session: Session, start: Rewound) -> Result<Self, Error> {
        let worktree = start.worktree.clone();
        Self::rewound_with_worktree(session, start, worktree)
    }

    /// Starts a continuation in its effective worktree, which may differ from
    /// the inherited worktree when a fork has its own isolation.
    pub fn rewound_with_worktree(
        session: Session,
        start: Rewound,
        worktree: Option<Worktree>,
    ) -> Result<Self, Error> {
        let reason = if start.how.is_fork() {
            contract::hook::StartReason::Fork
        } else {
            contract::hook::StartReason::Rewind
        };
        let (how, reviewer_enabled) = start.how.reviewer_mode();
        let (parent, rewind, source_name) = match how {
            Continuation::Rewind {
                note,
                summary,
                name,
            } => (None, Some(Rewind { summary, note }), name),
            Continuation::Fork { parent, name } => (parent, None, name),
            Continuation::ReviewerMode { .. } => {
                unreachable!("reviewer mode is unwrapped before continuation startup")
            }
        };
        let name = fork_name(source_name);
        let overrides = if parent.is_some() {
            Vec::new()
        } else {
            start.overrides
        };
        session.log.append(
            &Event::SessionStarted(SessionStarted {
                parent,
                forked_from: Some(start.from),
                rewind,
                worktree,
                overrides,
                // A rewind or fork starts a new session: it is never a
                // supervised resume of the old one.
                supervised: false,
                ..SessionStarted::new(session.permissions.workspace.clone(), variables())
            }),
            None,
            None,
        )?;
        if !reviewer_enabled {
            session.log.append(
                &Event::ReviewerDisabled(contract::events::Empty {}),
                None,
                None,
            )?;
        }
        // The source name is recorded as a provisional `by: fork` name;
        // the child's first driver prompt can replace it in status.
        if let Some(named) = name {
            session
                .log
                .append(&Event::SessionNamed(named), None, None)?;
        }
        let mut folded = crate::resume::resumed(session.log.dir())?;
        // The logged build, at the thinking level set since it.
        let mut logged = folded.preamble.clone();
        if let Some(built) = logged.as_mut() {
            built.thinking = crate::history::thinking_after(built, folded.settings.as_ref());
        }
        // The new session owns none of the jobs the folded history holds:
        // a rewind stopped them, and a fork leaves them with its parent.
        // The compaction carry drops them too, so a compaction started in the new
        // session names no job. It continues the logged build verbatim, so it
        // writes no `model_changed` for a label the log changed after the
        // point (`docs/events.md`, "Rewind").
        folded.orphans = Vec::new();
        folded.settings = None;
        let mut rewound = Loop::resume(session, folded)?;
        rewound.compaction.carry.jobs.clear();
        // A rewind or fork starts for its own reason, whatever the
        // preamble it adopted was built for.
        rewound.lifecycle.reason = reason;
        if let Some(built) = logged {
            rewound
                .log
                .append(&Event::PreambleBuilt(built.clone()), None, None)?;
            rewound.preamble = Some(Preamble::logged(&built, &rewound.tools));
            rewound.sync_read();
            // Without a factory, or on a model without deferral, no
            // request defers: the logged D is dropped and the first
            // request renders logged searches as text. With one and a
            // non-empty logged D, the rewind path builds the
            // search tool from the logged-D catalogue and registers it
            // before the first request, so an unchanged tool set sends its
            // bytes (`docs/tools.md`, "Tool search").
            if start.factory.is_none() || !rewound.provider.defers() {
                if let Some(preamble) = rewound.preamble.as_mut() {
                    preamble.deferred = None;
                }
            } else if let Some(deferred) = rewound
                .preamble
                .as_ref()
                .and_then(|preamble| preamble.deferred.clone())
                .filter(|deferred| !deferred.is_empty())
            {
                let (catalogue, sources) =
                    crate::prompt::catalogue_and_sources(&rewound.tools, &deferred);
                if let Some(factory) = start.factory.as_ref() {
                    let search = factory(&catalogue, &sources);
                    let definition = search.definition();
                    let name = definition.name.clone();
                    if !rewound.tools.contains_key(&name) {
                        rewound.tools.insert(
                            name.clone(),
                            ("builtin".to_owned(), search, definition.clone()),
                        );
                        // The insert rides the loop until the next build
                        // drops it, as a build's own insert does.
                        rewound.inserted_search = Some(name);
                        // The rewound preamble wires the rebuilt search in
                        // name order, so the first request declares it as
                        // built from the logged D.
                        if let Some(preamble) = rewound.preamble.as_mut() {
                            // The logged tools arrive in name order, so the
                            // pushed search sorts into place; no manual
                            // index to misplace.
                            preamble.tools.push(definition);
                            preamble.tools.sort_by(|a, b| a.name.cmp(&b.name));
                        }
                    }
                }
            }
            rewound.chosen = built.thinking.as_ref().and_then(|level| level.parse().ok());
            rewound.set_trigger();
        }
        Ok(rewound)
    }
}

/// The first turn's task for a fork, with its parent's identity and depth.
/// The pre-rendered workspace notice is empty in the parent's workspace.
pub fn fork_task(
    parent: &contract::SessionId,
    depth: u32,
    prompt: &str,
    fork_workspace: &str,
    ask_user: bool,
) -> String {
    let notice = if fork_workspace.is_empty() {
        String::new()
    } else {
        format!("{fork_workspace}\n\n")
    };
    fill(
        message("fork-task"),
        &[
            ("parent_session_id", parent.as_str()),
            ("depth", &depth.to_string()),
            ("workspace", ""),
            ("fork_workspace", &notice),
            ("unattended", crate::prompt::unattended_line(ask_user)),
            ("prompt", prompt),
        ],
    )
}

/// The fork's workspace notice, rendered once so path braces remain literal.
pub fn fork_workspace(workspace: &str, parent_workspace: &str) -> String {
    fill(
        message("fork-workspace"),
        &[
            ("workspace", workspace),
            ("parent_workspace", parent_workspace),
        ],
    )
}

/// The point `new` continues from, from the old log's last line: `seq`
/// counts in the old session's log, or in `from_session_id`'s when an
/// ancestor point names one. A `moved` last line naming `new` decodes the
/// same way, with no summary: the child continues the old session at the
/// last durable line before `moved`. Anything else is
/// [`Error::NotRewound`].
pub fn rewound_from(
    last: Option<Envelope>,
    new: &SessionId,
    old: &SessionId,
) -> Result<(Point, Option<String>), Error> {
    let not_rewound = || Error::NotRewound {
        old: old.clone(),
        new: new.clone(),
    };
    let Some(last) = last else {
        return Err(not_rewound());
    };
    if last.kind() == EventKind::Moved {
        let moved: contract::events::Moved =
            serde_json::from_value(serde_json::Value::Object(last.payload))
                .map_err(|_| not_rewound())?;
        if moved.new_session_id != *new {
            return Err(not_rewound());
        }
        return Ok((
            Point {
                session_id: old.clone(),
                seq: moved.seq,
                // The child's project is computed at child start, where
                // the target workspace is known.
                project: None,
            },
            None,
        ));
    }
    if last.kind() != EventKind::Rewound {
        return Err(not_rewound());
    }
    let rewound: contract::events::Rewound =
        serde_json::from_value(serde_json::Value::Object(last.payload))
            .map_err(|_| not_rewound())?;
    if rewound.new_session_id != *new {
        return Err(not_rewound());
    }
    Ok((
        Point {
            session_id: rewound.from_session_id.unwrap_or_else(|| old.clone()),
            seq: rewound.seq,
            // A rewind continues in its own project; a cross-project parent
            // arrives through `forked_from.project` on a moved child's start.
            project: None,
        },
        rewound.summary,
    ))
}

/// The latest `session_named` in the log in `dir`, read from the end
/// backwards; `None` when the session never named itself or its log
/// cannot be read.
pub fn latest_name(dir: &Path) -> Option<SessionNamed> {
    log::last_line_where(dir, |line| {
        let event: Value = serde_json::from_slice(line).ok()?;
        if EventKind::from_name(event.get("kind")?.as_str()?) != EventKind::SessionNamed {
            return None;
        }
        serde_json::from_value(event.get("payload")?.clone()).ok()
    })
}

fn latest_non_null_name(dir: &Path) -> Option<SessionNamed> {
    log::last_line_where(dir, |line| {
        let event: Value = serde_json::from_slice(line).ok()?;
        if EventKind::from_name(event.get("kind")?.as_str()?) != EventKind::SessionNamed {
            return None;
        }
        let named: SessionNamed = serde_json::from_value(event.get("payload")?.clone()).ok()?;
        named.name.as_ref()?;
        Some(named)
    })
}

/// The name recorded for the continuation from `point` in the log in `dir`.
/// Names after the point are not part of the continued history.
pub fn name_at_point(dir: &Path, point: Seq) -> Option<SessionNamed> {
    let mut name = None;
    for line in log::lines(dir).ok()? {
        let line = line.ok()?;
        let Some(seq) = line.seq else {
            continue;
        };
        if seq.0 > point.0 {
            break;
        }
        if line.kind() == EventKind::SessionNamed {
            name = serde_json::from_value(Value::Object(line.payload)).ok();
        }
    }
    name
}

impl Preamble {
    /// The fold's latest `preamble_built` as the preamble: the system
    /// prompt, the tool choice, the cache lifetime and the thinking level
    /// as logged, and the logged definitions as what the first request
    /// sends. `tools` is the session's own registry, for executing calls
    /// only. Every registered tool and built-in name the logged build
    /// neither declares nor lists as script-only is off, so a fork has its
    /// parent's tools, whatever its own configuration says
    /// (`docs/tools.md`, "Which tools the model sees").
    pub(crate) fn logged(
        built: &contract::events::PreambleBuilt,
        tools: &std::collections::BTreeMap<String, crate::calls::Registered>,
    ) -> Self {
        let declared: std::collections::BTreeSet<&str> =
            built.tools.iter().map(|tool| tool.name.as_str()).collect();
        let script_only: std::collections::BTreeSet<String> =
            built.script_only.iter().cloned().collect();
        let script_runner = tools
            .iter()
            .any(|(name, (_, tool, _))| declared.contains(name.as_str()) && tool.runs_scripts());
        let (tools, left_out): (Vec<_>, Vec<_>) = tools
            .values()
            .map(|(_, _, definition)| definition.clone())
            .partition(|tool| declared.contains(tool.name.as_str()));
        let deferred: std::collections::BTreeSet<String> = built
            .tools
            .iter()
            .filter(|tool| tool.deferred)
            .map(|tool| tool.name.clone())
            .collect();
        // A build that deferred nothing and declared no search had no
        // deferral, as under `tool_search` off: past searches render as
        // text, never as matching nothing.
        let deferring = !deferred.is_empty() || declared.contains(contract::provider::TOOL_SEARCH);
        Self {
            built_in_off: built.built_in_off,
            system_prompt: built.system_prompt.clone(),
            tools,
            off: left_out
                .into_iter()
                .map(|tool| tool.name)
                .chain(
                    contract::tool::built_in_names()
                        .filter(|name| !declared.contains(name))
                        .map(str::to_owned),
                )
                .filter(|name| !script_only.contains(name))
                .collect(),
            script_only,
            script_runner,
            deferred: deferring.then_some(deferred),
            // The logged preamble carries no insert of its own: the rewind
            // path records the search it builds on the loop when due.
            sent_tools: Some(
                built
                    .tools
                    .iter()
                    .map(|tool| tool.definition.clone())
                    .collect(),
            ),
            tool_choice: built.tool_choice.clone(),
            cache_lifetime: built.cache_lifetime,
            thinking: built.thinking.as_ref().and_then(|level| level.parse().ok()),
        }
    }
}

/// What the conversation renders for `session_started.rewind`: the note as
/// one user message, so a live start and a resume render it the same way.
pub(crate) fn note_input(rewind: &Rewind) -> Input {
    Input::User {
        text: rewind.note.clone(),
        images: Vec::new(),
    }
}

/// The summary as one user message between the history and Fiber's note.
pub(crate) fn summary_input(rewind: &Rewind) -> Option<Input> {
    rewind.summary.as_ref().map(|summary| Input::User {
        text: summary.clone(),
        images: Vec::new(),
    })
}

/// Collects what the session did after the point `point` in the log in
/// `dir`: the paths its tools wrote and the shell calls that may have
/// changed files, each in first-seen order, from the effects each
/// `tool_call_started` declares. The text comes only from logged fields,
/// so it is the same bytes whenever it is rendered.
fn changes(dir: &Path, point: Seq) -> Result<(Vec<String>, Vec<String>), Error> {
    let lines = log::read(dir)?;
    let mut requested: HashMap<ActionId, ToolCallRequested> = HashMap::new();
    for line in &lines {
        if line.kind() != EventKind::ToolCallRequested {
            continue;
        }
        if let Some(Event::ToolCallRequested(call)) =
            Event::from_envelope(line).map_err(Error::Unreadable)?
            && let Some(action) = &line.action_id
        {
            requested.insert(action.clone(), call);
        }
    }
    let mut paths: Vec<String> = Vec::new();
    let mut calls: Vec<String> = Vec::new();
    for line in &lines {
        if line.kind() != EventKind::ToolCallStarted {
            continue;
        }
        if !line.seq.as_ref().is_some_and(|seq| seq.0 > point.0) {
            continue;
        }
        let Some(Event::ToolCallStarted(started)) =
            Event::from_envelope(line).map_err(Error::Unreadable)?
        else {
            continue;
        };
        let Some(action) = &line.action_id else {
            continue;
        };
        let Some(call) = requested.get(action) else {
            continue;
        };
        // A hook may have rewritten the arguments: what ran wins.
        let arguments = started
            .arguments
            .clone()
            .map(Value::Object)
            .unwrap_or_else(|| call.arguments.clone());
        let ran = format!("- {}: {}", call.name, arguments);
        if started.declared.effects.contains(&Effect::Writes) {
            match &started.declared.paths {
                // A `writes` call that names its paths lists them; one
                // with none is listed with the commands, so nothing it
                // wrote is left out.
                Some(declared) if !declared.is_empty() => {
                    for path in declared {
                        // Duplicates are kept once, in first-seen order.
                        if !paths.iter().any(|held| held == path) {
                            paths.push(path.clone());
                        }
                    }
                }
                _ => calls.push(ran.clone()),
            }
        }
        if started.declared.effects.contains(&Effect::Executes) {
            calls.push(ran);
        }
    }
    Ok((paths, calls))
}

/// Builds the note for the point `point` in the log in `dir`: the files
/// written and the shell calls run after the point, from [`changes`]
/// (`docs/events.md`, "Rewind"). The text comes only from logged fields,
/// so it is the same bytes whenever it is rendered.
///
/// debt: `pub` only for the integration tests in `crates/loop/tests/`,
/// ceiling one re-export; move the callers in `rewind.rs` and
/// `approved_code.rs` there to [`rewind_note_with_jobs`], after which
/// `rewind_note` goes crate-private.
pub fn rewind_note(dir: &Path, point: Seq) -> Result<String, Error> {
    let (paths, calls) = changes(dir, point)?;
    Ok(note(&paths, &calls, &[]))
}

/// The note with the jobs the rewind stopped, read from the rewound
/// session's own log (`docs/events.md`, "Rewind"): `old` is that log's
/// directory, `dir` the point's. With no stopped job the output equals
/// `rewind_note` byte for byte.
pub fn rewind_note_with_jobs(old: &Path, dir: &Path, point: Seq) -> Result<String, Error> {
    let stopped = stop::stopped_jobs(old)?;
    let (paths, calls) = changes(dir, point)?;
    let jobs = stopped
        .iter()
        .map(|job| match &job.description {
            Some(description) => format!("- {}: {description}", job.job_id.0),
            None => format!("- {}", job.job_id.0),
        })
        .collect::<Vec<_>>();
    Ok(note(&paths, &calls, &jobs))
}

/// The note text over `paths` written, `calls` run after the point, and
/// `jobs` stopped by the rewind: the jobs section follows the changes,
/// joined with a blank line, only when at least one job was stopped.
fn note(paths: &[String], calls: &[String], jobs: &[String]) -> String {
    let changes = match (paths.is_empty(), calls.is_empty()) {
        (true, true) => message("rewind-unchanged").to_owned(),
        _ => {
            let mut parts = Vec::new();
            if !paths.is_empty() {
                let listed = paths
                    .iter()
                    .map(|path| format!("- {path}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                parts.push(fill(message("rewind-written"), &[("paths", &listed)]));
            }
            if !calls.is_empty() {
                parts.push(fill(message("rewind-ran"), &[("calls", &calls.join("\n"))]));
            }
            parts.join("\n\n")
        }
    };
    let noted = fill(message("rewind-note"), &[("changes", &changes)]);
    if jobs.is_empty() {
        noted
    } else {
        format!(
            "{noted}\n\n{}",
            fill(message("rewind-jobs"), &[("stopped", &jobs.join("\n"))])
        )
    }
}

#[cfg(test)]
#[path = "rewind_tests.rs"]
mod tests;
