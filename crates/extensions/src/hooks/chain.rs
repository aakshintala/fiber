//! A session's hook chains, in run order (`docs/extensions.md`, "When
//! several hooks share a point").

use std::collections::BTreeMap;
use std::sync::Arc;

use config::Config;
use contract::hook::{HookFailure, StateLine};
use serde_json::Value;

use crate::Error;
use crate::lua::{DeclaredHooks, HookPhase, LuaExtension};

use super::SessionExtensions;

/// The `session_start` hook point.
pub(super) const SESSION_START: &str = "session_start";

/// The `turn_start` hook point.
pub(super) const TURN_START: &str = "turn_start";

/// The `before_model_call` hook point.
pub(super) const BEFORE_MODEL_CALL: &str = "before_model_call";

/// The `turn_end` hook point.
pub(super) const TURN_END: &str = "turn_end";

/// The `before_tool` hook point.
pub(super) const BEFORE_TOOL: &str = "before_tool";

/// The `before_message` hook point.
pub(super) const BEFORE_MESSAGE: &str = "before_message";

/// The `before_compaction` hook point.
pub(super) const BEFORE_COMPACTION: &str = "before_compaction";

/// One hook in a chain.
pub(super) struct Entry {
    /// The VM that runs it.
    lua: Arc<LuaExtension>,
    /// Its place among its extension's hooks at the point, from 0.
    index: usize,
    /// Whether its failure stops what it guards.
    pub(super) blocking: bool,
    /// Whether it is a `check` hook: it refuses or lets it pass, without
    /// changing it.
    pub(super) check: bool,
    /// The extension that registered it.
    pub(super) extension: String,
    /// The declared configuration key, only for a declared entry.
    pub(super) entry: Option<String>,
    /// The hook point's name.
    pub(super) point: &'static str,
    /// The effective phase, defaulting to `transform`.
    pub(super) phase: HookPhase,
    /// Whether the registration named its phase.
    pub(super) phase_explicit: bool,
}

impl Entry {
    pub(super) fn failure(&self, error: &crate::Error) -> String {
        let message = error.to_string();
        match &self.entry {
            // The `hooks` extension's own errors already name the entry.
            Some(entry) if !message.contains(&format!("entry `{entry}`")) => {
                format!("entry `{entry}`: {message}")
            }
            _ => message,
        }
    }

    /// Runs the hook on `arg` and decodes its answer with `accept`, as
    /// [`LuaExtension::hook_with`] does.
    pub(super) fn call<T>(
        &self,
        arg: Value,
        accept: impl FnOnce(Value) -> Result<(T, bool), Error>,
    ) -> Result<(T, Vec<StateLine>, bool), Error> {
        self.lua.hook_with(self.point, self.index, arg, accept)
    }

    /// Refuses only the own hook reached while the loop serves a command's
    /// chain.
    pub(super) fn own_command_failure(&self) -> Option<HookFailure> {
        self.lua.runs_own_command_call().then(|| HookFailure {
            extension: self.extension.clone(),
            message: format!(
                "The `{}` hook would wait behind its extension's command",
                self.point
            ),
        })
    }
}

/// Each point's hooks across extensions, in load order, before they run.
#[derive(Default)]
pub(super) struct Builder {
    entries: BTreeMap<&'static str, Vec<Entry>>,
}

/// The `session_start`, `turn_start`, `before_model_call`, `turn_end` and
/// `before_compaction` chains, in run order.
#[derive(Default)]
pub(super) struct Lifecycle {
    /// The `session_start` chain, in run order.
    pub(super) session_start: Vec<Entry>,
    /// The `turn_start` chain, in run order.
    pub(super) turn_start: Vec<Entry>,
    /// The `before_model_call` chain, in run order.
    pub(super) before_model_call: Vec<Entry>,
    /// The `turn_end` chain, in run order.
    pub(super) turn_end: Vec<Entry>,
    /// The `before_compaction` chain, in run order.
    pub(super) before_compaction: Vec<Entry>,
}

impl Builder {
    /// Pushes `declared`'s hooks at the three points onto the builder, in
    /// registration order.
    pub(super) fn push(
        &mut self,
        name: &str,
        extension: &Arc<LuaExtension>,
        declared: &DeclaredHooks,
    ) {
        for point in [
            SESSION_START,
            TURN_START,
            BEFORE_MODEL_CALL,
            TURN_END,
            BEFORE_COMPACTION,
            BEFORE_TOOL,
            BEFORE_MESSAGE,
            super::AFTER_TOOL,
        ] {
            for (index, hook) in declared
                .by_point
                .get(point)
                .into_iter()
                .flatten()
                .enumerate()
            {
                self.entries.entry(point).or_default().push(Entry {
                    lua: Arc::clone(extension),
                    index,
                    blocking: hook.blocking,
                    check: hook.phase == HookPhase::Check,
                    extension: name.to_owned(),
                    entry: hook.entry.clone(),
                    point,
                    phase: hook.phase,
                    phase_explicit: hook.phase_explicit,
                });
            }
        }
    }

    /// Sorts each point's hooks by phase, `hooks.order.<point>`, then name,
    /// and fills the session's chains (`docs/extensions.md`, "When several
    /// hooks share a point").
    pub(super) fn fill(self, config: &Config, session: &mut SessionExtensions) {
        let mut entries = self.entries;
        session.lifecycle.session_start =
            sorted(config, SESSION_START, entries.remove(SESSION_START));
        session.lifecycle.turn_start = sorted(config, TURN_START, entries.remove(TURN_START));
        session.lifecycle.before_model_call =
            sorted(config, BEFORE_MODEL_CALL, entries.remove(BEFORE_MODEL_CALL));
        session.lifecycle.turn_end = sorted(config, TURN_END, entries.remove(TURN_END));
        session.lifecycle.before_compaction =
            sorted(config, BEFORE_COMPACTION, entries.remove(BEFORE_COMPACTION));
        session.before_tool = sorted(config, BEFORE_TOOL, entries.remove(BEFORE_TOOL));
        session.before_message = sorted(config, BEFORE_MESSAGE, entries.remove(BEFORE_MESSAGE));
        session.after_tool = sorted(config, super::AFTER_TOOL, entries.remove(super::AFTER_TOOL));
    }
}

/// Sorts `entries` for `point`: within a phase, the extensions
/// `hooks.order` names, in its order, then the rest by name; one
/// extension's hooks in registration order.
fn sorted(config: &Config, point: &str, entries: Option<Vec<Entry>>) -> Vec<Entry> {
    let order: Vec<String> = config
        .get(&format!("hooks.order.{point}"), None)
        .and_then(|(value, _)| serde_json::from_value(value).ok())
        .unwrap_or_default();
    let rank = |name: &str| order.iter().position(|named| named == name);
    // Within a phase: the extensions `hooks.order` names, in its order,
    // then the rest by name; one extension's hooks in registration order.
    let mut entries = entries.unwrap_or_default();
    // The sort is stable, so one extension's hooks keep registration order:
    // no index is compared.
    entries.sort_by_key(|entry: &Entry| {
        (
            entry.phase,
            rank(&entry.extension).map_or((1, 0), |at| (0, at)),
            entry.extension.clone(),
        )
    });
    entries
}
