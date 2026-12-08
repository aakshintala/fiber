//! The Lua VM of one TUI extension (`docs/tui.md`, "How a TUI extension
//! runs").

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use contract::clock::Clock;
use mlua::serde::SerializeOptions;
use mlua::{
    Function, IntoLuaMulti, Lua, LuaOptions, LuaSerdeExt, MultiValue, StdLib, Table, Thread,
};
use serde_json::Value;

use crate::Error;
use crate::lua::{Deadline, LOAD_TIMEOUT, MEMORY_CAP, message};

/// The slot names that stand alone (`docs/tui.md`, "The slots").
pub(crate) const SLOT_NAMES: [&str; 21] = [
    "layout",
    "home",
    "turn_card",
    "prompt",
    "reply",
    "group_line",
    "ledger_row",
    "thinking_line",
    "steer",
    "answers",
    "compaction_band",
    "error_line",
    "notice",
    "working_line",
    "steering_queue",
    "input_box",
    "input_status",
    "status_rows",
    "approval",
    "question_form",
    "repository_offer",
];

/// The slot names that take a suffix after the colon.
pub(crate) const SLOT_PREFIXES: [&str; 4] = ["ledger_row:", "card:", "view:", "overlay:"];

/// Built-in swapped views whose input and key handling belong to the terminal.
const BUILT_IN_VIEW_SLOTS: &[&str] = &[
    "view:settings",
    "view:theme",
    "view:tools",
    "view:skills",
    "view:rules",
    "view:mcp",
    "view:credential",
    "view:doctor",
    "view:keys",
    "view:usage",
    "view:quota",
    "view:context",
    "view:status",
    "view:diff",
    "view:release_notes",
    "view:running_delegates",
    "view:jobs",
    "view:delegates",
    "view:call",
    "view:rewind",
    "view:hooks",
    "view:model_picker",
    "view:login",
    "view:logout",
];

/// Whether `name` is a slot name (`docs/tui.md`, "The slots").
fn slot_name_ok(name: &str) -> bool {
    SLOT_NAMES.contains(&name)
        || SLOT_PREFIXES.iter().any(|prefix| {
            name.strip_prefix(prefix)
                .is_some_and(|rest| !rest.is_empty())
        })
}

/// One run of text in a line a renderer returns (`docs/tui.md`, "What a
/// renderer returns").
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Span {
    /// The text.
    pub text: String,
    /// A theme colour role for the foreground.
    pub fg: Option<String>,
    /// A theme colour role for the background.
    pub bg: Option<String>,
    /// Bold.
    pub bold: bool,
    /// Dim.
    pub dim: bool,
    /// Italic.
    pub italic: bool,
    /// Underlined.
    pub underline: bool,
    /// The URL the span opens on click.
    pub link: Option<String>,
    /// The id of the span's click target.
    pub click: Option<String>,
}

/// The Lua half of the host's globals: `coroutine.create` and `coroutine.wrap`
/// over the armed thread constructor, so a coroutine a callback starts is cut
/// off at the callback's deadline as the callback is, and `fiber.slot`, which
/// fills the tables the prelude returns. Lua's own `wrap` is a separate C
/// function that would make an unarmed coroutine.
// A callback's timeout is in milliseconds (`docs/extensions.md`, "How an
// extension runs"), and an animated slot's `animate` holds its raw
// `{ interval_ms }` table: the adapter normalizes it to the tick floor
// at registration, while the VM stores the validated raw value.
const PRELUDE: &str = r#"
local create, loading, valid, builtin_view = ...
local slots, violations, key_bindings, key_rejections, commands, command_rejections, focus, focus_rejections = {}, {}, {}, {}, {}, {}, {}, {}
local seen_keys = {}
local resume, pack, unpack = coroutine.resume, table.pack, table.unpack

coroutine.create = create
coroutine.wrap = function(f)
  local co = create(f)
  return function(...)
    local r = pack(resume(co, ...))
    if not r[1] then error(r[2], 0) end
    return unpack(r, 2, r.n)
  end
end

-- A refusal is raised and also recorded, so a script that catches the raise
-- still fails to load.
local function refuse(message)
  violations[#violations + 1] = message
  error(message, 3)
end

fiber = {
  slot = function(name, spec)
    if not loading() then
      error("fiber.slot: registers only while the extension loads", 2)
    end
    local shown = tostring(name)
    if type(name) ~= "string" or not valid(name) then
      refuse("fiber.slot: `" .. shown .. "` is not a slot name")
    end
    if slots[name] then
      refuse("fiber.slot: `" .. shown .. "` is registered twice")
    end
    if type(spec) ~= "table" then
      refuse("fiber.slot: `" .. shown .. "` takes a table of `timeout` and `render`")
    end
    if spec.timeout == nil then
      refuse("fiber.slot: `" .. shown .. "`: missing `timeout`")
    end
    if math.type(spec.timeout) ~= "integer" or spec.timeout <= 0 then
      refuse("fiber.slot: `" .. shown .. "`: `timeout` must be a whole number of milliseconds above 0")
    end
    if type(spec.render) ~= "function" then
      refuse("fiber.slot: `" .. shown .. "`: `render` must be a function")
    end
    if spec.key ~= nil then
      refuse("fiber.slot: `" .. shown .. "`: slots take no `key` field")
    end
    local on_key = spec.on_key
    if on_key ~= nil and builtin_view(name) then
      key_rejections[#key_rejections + 1] = {
        reason = "fiber.slot: `" .. shown .. "`: `on_key` is not registered on a built-in view; the view keeps its terminal key handling",
      }
      on_key = nil
    end
    if spec.animate ~= nil then
      if type(spec.animate) ~= "table" then
        refuse("fiber.slot: `" .. shown .. "`: `animate` must be a table with `interval_ms`")
      end
      if math.type(spec.animate.interval_ms) ~= "integer" or spec.animate.interval_ms <= 0 then
        refuse("fiber.slot: `" .. shown .. "`: `animate.interval_ms` must be a whole number of milliseconds above 0")
      end
      for key, _ in pairs(spec.animate) do
        if key ~= "interval_ms" then
          refuse("fiber.slot: `" .. shown .. "`: `animate` holds only `interval_ms`")
        end
      end
    end
    -- A focused-slot key handler is optional and has its own timeout.
    if on_key ~= nil then
      if type(on_key) ~= "table" then
        refuse("fiber.slot: `" .. shown .. "`: `on_key` must be a table with `timeout` and `run`")
      end
      if on_key.timeout == nil then
        refuse("fiber.slot: `" .. shown .. "`: `on_key` is missing `timeout`")
      end
      if math.type(on_key.timeout) ~= "integer" or on_key.timeout <= 0 then
        refuse("fiber.slot: `" .. shown .. "`: `on_key.timeout` must be a whole number of milliseconds above 0")
      end
      if type(on_key.run) ~= "function" then
        refuse("fiber.slot: `" .. shown .. "`: `on_key.run` must be a function")
      end
    end
    -- A click handler is optional, and has its own timeout: it answers
    -- whether a click on a span carrying a `click` id was handled
    -- (`docs/extensions.md`, "Commands and screens").
    if spec.on_click ~= nil then
      if type(spec.on_click) ~= "table" then
        refuse("fiber.slot: `" .. shown .. "`: `on_click` must be a table with `timeout` and `run`")
      end
      if spec.on_click.timeout == nil then
        refuse("fiber.slot: `" .. shown .. "`: `on_click` is missing `timeout`")
      end
      if math.type(spec.on_click.timeout) ~= "integer" or spec.on_click.timeout <= 0 then
        refuse("fiber.slot: `" .. shown .. "`: `on_click.timeout` must be a whole number of milliseconds above 0")
      end
      if type(spec.on_click.run) ~= "function" then
        refuse("fiber.slot: `" .. shown .. "`: `on_click.run` must be a function")
      end
    end
    slots[name] = { timeout = spec.timeout, render = spec.render, animate = spec.animate, on_click = spec.on_click, on_key = on_key }
  end,
  -- A malformed binding records one rejection and skips that
  -- registration, leaving the extension loaded; the adapter reports
  -- each rejection with its named field
  -- (`docs/tui.md`, "When two extensions want one slot").
  key = function(name, spec)
    if not loading() then
      error("fiber.key: registers only while the extension loads", 2)
    end
    if type(name) ~= "string" then
      key_rejections[#key_rejections + 1] = {
        reason = "fiber.key: the key must be a string",
      }
      return
    end
    local function reject(reason)
      key_rejections[#key_rejections + 1] = {
        reason = "fiber.key: `" .. name .. "`: " .. reason,
      }
    end
    if type(spec) ~= "table" then
      reject("takes a table of `timeout` and `run`, or `action` and `variant`")
      return
    end
    local run, action = spec.run, spec.action
    if run ~= nil and action ~= nil then
      reject("takes either `run` or `action`, not both")
      return
    end
    if run == nil and action == nil then
      reject("takes `{ timeout, run }` or `{ action, variant }`")
      return
    end
    if run ~= nil then
      if spec.timeout == nil then
        reject("missing `timeout`")
        return
      end
      if math.type(spec.timeout) ~= "integer" or spec.timeout <= 0 then
        reject("`timeout` must be a whole number of milliseconds above 0")
        return
      end
      if type(run) ~= "function" then
        reject("`run` must be a function")
        return
      end
      if spec.variant ~= nil then
        reject("a `run` binding takes no `variant`")
        return
      end
    else
      if spec.timeout ~= nil then
        reject("an action binding takes no `timeout`")
        return
      end
      if type(action) ~= "string" then
        reject("`action` must be a string id")
        return
      end
      if action == "clear_then_quit" then
        reject("`clear_then_quit` cannot be rebound")
        return
      end
      if spec.variant ~= nil and type(spec.variant) ~= "string" then
        reject("`variant` must be a string")
        return
      end
    end
    if seen_keys[name] then
      reject("is registered twice")
      return
    end
    seen_keys[name] = true
    if run ~= nil then
      key_bindings[#key_bindings + 1] = { raw = name, run = run, timeout = spec.timeout }
    else
      key_bindings[#key_bindings + 1] = { raw = name, action = action, variant = spec.variant }
    end
  end,
  -- A malformed command records one rejection and skips that
  -- registration, leaving the extension loaded; the adapter reports
  -- each rejection with its named field. A second registration of one
  -- name keeps the last, as one table assignment overwrites the last
  -- (`docs/extensions.md`, "Commands and screens").
  command = function(name, spec)
    if not loading() then
      error("fiber.command: registers only while the extension loads", 2)
    end
    local shown = tostring(name)
    local function reject(why)
      command_rejections[#command_rejections + 1] = {
        reason = "fiber.command: `" .. shown .. "` command not registered: " .. why,
      }
    end
    if type(name) ~= "string" then
      reject("the name must be a string")
      return
    end
    if name == "" or name:find("%s") or name:find("/") or name:find(":") then
      reject("names are plain: `" .. shown .. "` is empty or holds whitespace, `/` or `:`")
      return
    end
    if type(spec) ~= "table" then
      reject("it takes a table of `timeout`, `run` and `description`")
      return
    end
    if spec.timeout == nil then
      reject("missing `timeout`")
      return
    end
    if math.type(spec.timeout) ~= "integer" or spec.timeout <= 0 then
      reject("`timeout` must be a whole number of milliseconds above 0")
      return
    end
    if type(spec.run) ~= "function" then
      reject("`run` must be a function")
      return
    end
    local description = spec.description
    if description == nil then description = "" end
    if type(description) ~= "string" or description:find("\n") then
      reject("`description` must be a single-line string")
      return
    end
    commands[name] = { timeout = spec.timeout, run = spec.run, description = description }
  end,
  -- A malformed registration records one rejection and skips it,
  -- leaving the extension loaded; the adapter reports each with one
  -- notice. A second registration keeps the first
  -- (`docs/extensions.md`, "Commands and screens").
  on_focus = function(spec)
    if not loading() then
      error("fiber.on_focus: registers only while the extension loads", 2)
    end
    local function reject(reason)
      focus_rejections[#focus_rejections + 1] = {
        reason = "fiber.on_focus: " .. reason,
      }
    end
    if type(spec) ~= "table" then
      reject("takes a table of `timeout` and `run`")
      return
    end
    if spec.timeout == nil then
      reject("missing `timeout`")
      return
    end
    if math.type(spec.timeout) ~= "integer" or spec.timeout <= 0 then
      reject("`timeout` must be a whole number of milliseconds above 0")
      return
    end
    if type(spec.run) ~= "function" then
      reject("`run` must be a function")
      return
    end
    -- One registration: the table holds it at index 1, so the host
    -- reads back what the script filled in after the prelude returned.
    if focus[1] ~= nil then
      reject("registered twice; loading keeps the first registration")
      return
    end
    focus[1] = { timeout = spec.timeout, run = spec.run }
  end,
}

return slots, violations, key_bindings, key_rejections, commands, command_rejections, focus, focus_rejections
"#;

/// A registered slot: its declared timeout, its renderer, the raw
/// validated animation interval when the slot animates, and its optional
/// input handlers with their own declared timeouts.
struct Slot {
    timeout: Duration,
    render: Function,
    animate: Option<Duration>,
    on_click: Option<InputReg>,
    on_key: Option<InputReg>,
}

/// An input handler's callback with its own declared timeout, separate
/// from the renderer's, so a slow answer never spends the draw budget
/// (`docs/extensions.md`, "Commands and screens").
struct InputReg {
    /// The declared timeout.
    timeout: Duration,
    /// The callback.
    run: Function,
}

/// What an animated call returned: its lines, and whether the item keeps
/// animating. A plain list or `{ lines }` continues at the declared
/// interval; only `{ lines, animate = false }` stops, drawing once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderOut {
    /// The drawn lines.
    pub lines: Vec<Vec<Span>>,
    /// Whether the item's animation continues.
    pub continues: bool,
}

/// The result of a TUI command or key/click handler. Boolean and nil
/// returns retain their established handled/not-handled behavior; an open
/// request carries the registered slot and its unmodified JSON value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TuiHandlerResult {
    /// The handler returned `true`, `false`, or `nil` (`nil` maps to false).
    Handled(bool),
    /// The handler opened one of this extension's registered view or overlay slots.
    Open {
        /// The full slot name, such as `view:inspector`.
        slot: String,
        /// The value table returned by the handler.
        value: Value,
    },
    /// The active view or overlay's own key or click handler requested close.
    Close,
}

/// One raw region rectangle from the `layout` slot. The terminal checks
/// these Lua integers against its dimensions before casting them.
pub type LayoutRect = contract::LayoutRect;

type LayoutRegions = Vec<(String, LayoutRect)>;
type LayoutBuiltin<'a> = dyn Fn(&Value, u16) -> LayoutRegions + 'a;

/// One focused-slot input kind for `on_key`.
#[derive(Debug, Clone, Copy)]
pub enum OnKeyInput<'a> {
    /// A key in the canonical grammar, such as `ctrl+o` or `esc`.
    Key(&'a str),
    /// Typed text, kept separate from named keys.
    Text(&'a str),
    /// The whole bracketed paste, not split into text events.
    Paste(&'a str),
}

/// A whole-screen key binding's form (`docs/tui.md`, "Input and
/// focus"): a `run` callback with its declared timeout, or an action
/// with its optional variant. An action has no timeout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyForm {
    /// A `run` callback and its declared timeout in milliseconds.
    Run {
        /// The declared timeout.
        timeout: Duration,
    },
    /// An action id and its optional variant.
    Action {
        /// The action's id.
        id: String,
        /// The variant, for an action that takes variants.
        variant: Option<String>,
    },
}

/// One whole-screen key binding, in registration order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyBinding {
    /// The key name as registered, spelling kept.
    pub raw: String,
    /// What the key does.
    pub form: KeyForm,
}

/// One skipped key callback registration: its reason names the offending
/// slot or key and field, so the adapter reports it with one notice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRejection {
    /// What was wrong, naming the offending field.
    pub reason: String,
}

/// One registered focus handler: the callback with its declared timeout.
struct FocusReg {
    /// The declared timeout.
    timeout: Duration,
    /// The callback.
    run: Function,
}

/// One skipped `fiber.on_focus` registration: its reason names the
/// offending field, so the adapter reports it with one notice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusRejection {
    /// What was wrong, or that a second registration was skipped.
    pub reason: String,
}

/// One slash command, in name order for a deterministic merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuiCommand {
    /// The command name as registered, spelling kept.
    pub name: String,
    /// The one-line description, empty when undeclared.
    pub description: String,
}

/// One skipped `fiber.command` registration: its reason names the
/// command and the offending field, so the adapter reports it with one
/// notice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandRejection {
    /// What was wrong, naming the command and the offending field.
    pub reason: String,
}

/// A registered command: its callback with its declared timeout and
/// its one-line description.
struct CommandReg {
    /// The declared timeout.
    timeout: Duration,
    /// The callback.
    run: Function,
    /// The one-line description, empty when undeclared.
    description: String,
}

/// A registered key binding: a `run` binding with its callback, or an
/// action binding. Separate variants so a `run` always holds its callback
/// and an action never does (`docs/code-quality.md`, "Types").
enum KeyReg {
    /// A `run` callback with its declared timeout.
    Run {
        /// The key name as registered, spelling kept.
        raw: String,
        /// The declared timeout.
        timeout: Duration,
        /// The callback.
        run: Function,
    },
    /// An action id with its optional variant.
    Action {
        /// The key name as registered, spelling kept.
        raw: String,
        /// The action's id.
        id: String,
        /// The variant, for an action that takes variants.
        variant: Option<String>,
    },
}

/// One extension's Lua VM, owned by the thread that calls it. It holds a
/// `Lua`, so it is not `Send`.
pub struct TuiVm {
    name: String,
    lua: Lua,
    deadline: Deadline,
    clock: Arc<dyn Clock>,
    slots: BTreeMap<String, Slot>,
    /// The key bindings in registration order: never keyed by name, so
    /// two spellings of one key keep their order.
    keys: Vec<KeyReg>,
    /// The skipped registrations, taken once by the loader.
    key_rejections: Cell<Vec<KeyRejection>>,
    /// The slash commands by name: a second registration of one name
    /// kept the last, so the map holds the winner.
    commands: BTreeMap<String, CommandReg>,
    /// The skipped command registrations, taken once by the loader.
    command_rejections: Cell<Vec<CommandRejection>>,
    /// The registered focus handler: extension-level, at most one, so a
    /// second registration keeps the first.
    focus: Option<FocusReg>,
    /// The skipped `fiber.on_focus` registrations, taken once by the loader.
    focus_rejections: Cell<Vec<FocusRejection>>,
    /// The bound of the last `host.http` request the focus drive sent,
    /// `None` when it sent none. Tests only: the seam the hang case
    /// reads back.
    #[cfg(test)]
    last_http_bound: Cell<Option<Duration>>,
    #[cfg(test)]
    #[allow(
        clippy::type_complexity,
        reason = "test-only stub seam holds the whole perform closure type"
    )]
    focus_perform_stub: Option<Rc<dyn Fn(&crate::host::HttpRequest) -> crate::host::Reply>>,
    /// Set by a timeout: the VM answers nothing until the caller drops it
    /// (`docs/tui.md`, "When an extension fails").
    off: bool,
}

impl std::fmt::Debug for TuiVm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TuiVm")
            .field("name", &self.name)
            .field("slots", &self.slots.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl TuiVm {
    /// The bound applied while reading and initializing a TUI entry script.
    pub fn load_timeout() -> Duration {
        LOAD_TIMEOUT
    }

    /// Runs `source`, the extension `name`'s entry script, and returns the VM
    /// holding the slots it registered. `fiber.slot` works only while the
    /// script runs.
    pub fn load(name: &str, source: &str, clock: Arc<dyn Clock>) -> Result<Self, Error> {
        Self::load_with_source(name, || Ok(source.to_owned()), clock)
    }

    /// Reads, compiles and initializes an entry script under one loading
    /// deadline. Uninterruptible reads and compilation are checked on return;
    /// timeout takes precedence over their errors.
    pub fn load_with_source(
        name: &str,
        read_source: impl FnOnce() -> Result<String, Error>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, Error> {
        let at = clock.now().checked_add(LOAD_TIMEOUT);
        let source = read_source();
        if at.is_some_and(|at| clock.now() >= at) {
            return Err(Error::TuiTimeout);
        }
        // A Lua error while loading is a failure to start, not a renderer's.
        Self::start(name, &source?, clock, at).map_err(|error| {
            if let Error::TuiLua(message) = error {
                Error::Lua {
                    extension: name.to_owned(),
                    message,
                }
            } else {
                error
            }
        })
    }

    fn start(
        name: &str,
        source: &str,
        clock: Arc<dyn Clock>,
        at: Option<std::time::Instant>,
    ) -> Result<Self, Error> {
        let lua = Lua::new_with(
            // table, string, math, utf8 and coroutine: Lua's safe set, which
            // leaves out debug, less its I/O and module loader. `require` is
            // absent with the loader: an extension is one script.
            StdLib::ALL_SAFE & !StdLib::IO & !StdLib::OS & !StdLib::PACKAGE,
            // A host function's panic is never a Lua error a `pcall` can
            // catch (`docs/code-quality.md`, "Panics").
            LuaOptions::new().catch_rust_panics(false),
        )
        .map_err(lua_error)?;
        let globals = lua.globals();
        for global in ["print", "warn", "dofile", "loadfile"] {
            globals.raw_remove(global).map_err(lua_error)?;
        }
        lua.set_memory_limit(MEMORY_CAP).map_err(lua_error)?;
        let deadline = Deadline::new(Arc::clone(&clock));
        let loading = Rc::new(Cell::new(true));
        let create = {
            let deadline = deadline.clone();
            lua.create_function(move |lua, f: Function| {
                let thread = lua.create_thread(f)?;
                deadline.arm(&thread)?;
                Ok(thread)
            })
        }
        .map_err(lua_error)?;
        let is_loading = {
            let loading = Rc::clone(&loading);
            lua.create_function(move |_, ()| Ok(loading.get()))
        }
        .map_err(lua_error)?;
        let valid = lua
            .create_function(|_, name: String| Ok(slot_name_ok(&name)))
            .map_err(lua_error)?;
        let builtin_view = lua
            .create_function(|_, name: String| Ok(BUILT_IN_VIEW_SLOTS.contains(&name.as_str())))
            .map_err(lua_error)?;
        let (
            registered,
            violations,
            bound,
            rejected,
            commanded,
            command_rejected,
            focused,
            focus_rejected,
        ): (Table, Table, Table, Table, Table, Table, Table, Table) = lua
            .load(PRELUDE)
            .set_name("=prelude")
            .call((create, is_loading, valid, builtin_view))
            .map_err(lua_error)?;

        let script = lua
            .load(source)
            .set_name(format!("={name}"))
            .into_function();
        if at.is_some_and(|at| clock.now() >= at) {
            return Err(Error::TuiTimeout);
        }
        let thread = lua
            .create_thread(script.map_err(lua_error)?)
            .map_err(lua_error)?;
        deadline.arm(&thread).map_err(lua_error)?;
        deadline.restore(at);
        let ran = resume(&deadline, &thread, (), "the script makes no host call");
        deadline.restore(None);
        loading.set(false);
        let refusal = violations.raw_get::<Option<String>>(1).map_err(lua_error)?;
        match (ran, refusal) {
            (Err(Error::TuiTimeout), _) => return Err(Error::TuiTimeout),
            (_, Some(message)) => return Err(Error::TuiRegistration(message)),
            (Err(error), None) => return Err(error),
            (Ok(_), None) => {}
        }

        let mut keys = Vec::new();
        for number in 1..=bound.raw_len() {
            let entry: Table = bound.raw_get(number).map_err(lua_error)?;
            let raw: String = entry.raw_get("raw").map_err(lua_error)?;
            let run: Option<Function> = entry.raw_get("run").map_err(lua_error)?;
            let action: Option<String> = entry.raw_get("action").map_err(lua_error)?;
            match (run, action) {
                (Some(run), None) => {
                    let timeout: mlua::Integer = entry.raw_get("timeout").map_err(lua_error)?;
                    let timeout = u64::try_from(timeout)
                        .map(Duration::from_millis)
                        .map_err(|_| shape("`timeout` must be a whole number above 0"))?;
                    keys.push(KeyReg::Run { raw, timeout, run });
                }
                (None, Some(id)) => {
                    let variant: Option<String> = entry.raw_get("variant").map_err(lua_error)?;
                    keys.push(KeyReg::Action { raw, id, variant });
                }
                _ => {
                    return Err(shape(
                        "a key binding holds either `timeout` and `run`, or `action` and `variant`",
                    ));
                }
            };
        }
        let mut skipped = Vec::new();
        for number in 1..=rejected.raw_len() {
            let entry: Table = rejected.raw_get(number).map_err(lua_error)?;
            skipped.push(KeyRejection {
                reason: entry.raw_get("reason").map_err(lua_error)?,
            });
        }
        let mut skipped_commands = Vec::new();
        for number in 1..=command_rejected.raw_len() {
            let entry: Table = command_rejected.raw_get(number).map_err(lua_error)?;
            skipped_commands.push(CommandRejection {
                reason: entry.raw_get("reason").map_err(lua_error)?,
            });
        }
        let mut skipped_focus = Vec::new();
        for number in 1..=focus_rejected.raw_len() {
            let entry: Table = focus_rejected.raw_get(number).map_err(lua_error)?;
            skipped_focus.push(FocusRejection {
                reason: entry.raw_get("reason").map_err(lua_error)?,
            });
        }
        // The script fills the focus table after the prelude returns, so
        // the host reads its entry back: a plain local would still hold
        // its prelude-time value.
        let spec: Option<Table> = focused.raw_get(1).map_err(lua_error)?;
        let focus = spec
            .map(|spec| {
                let timeout: mlua::Integer = spec.raw_get("timeout").map_err(lua_error)?;
                let timeout = u64::try_from(timeout)
                    .map(Duration::from_millis)
                    .map_err(|_| shape("`timeout` must be a whole number above 0"))?;
                let run: Function = spec.raw_get("run").map_err(lua_error)?;
                Ok::<FocusReg, Error>(FocusReg { timeout, run })
            })
            .transpose()?;
        let mut commands = BTreeMap::new();
        for entry in commanded.pairs::<String, Table>() {
            let (name, spec) = entry.map_err(lua_error)?;
            let timeout: mlua::Integer = spec.raw_get("timeout").map_err(lua_error)?;
            let timeout = u64::try_from(timeout)
                .map(Duration::from_millis)
                .map_err(|_| shape("`timeout` must be a whole number above 0"))?;
            let run: Function = spec.raw_get("run").map_err(lua_error)?;
            let description: String = spec.raw_get("description").map_err(lua_error)?;
            commands.insert(
                name,
                CommandReg {
                    timeout,
                    run,
                    description,
                },
            );
        }
        let mut slots = BTreeMap::new();
        for entry in registered.pairs::<String, Table>() {
            let (slot, spec) = entry.map_err(lua_error)?;
            let timeout = Duration::from_millis(spec.raw_get("timeout").map_err(lua_error)?);
            let render = spec.raw_get("render").map_err(lua_error)?;
            let animate: Option<Table> = spec.raw_get("animate").map_err(lua_error)?;
            let animate = animate
                .map(|table| {
                    let interval_ms: mlua::Integer =
                        table.raw_get("interval_ms").map_err(lua_error)?;
                    u64::try_from(interval_ms)
                        .map(Duration::from_millis)
                        .map_err(|_| shape("`animate.interval_ms` must be a whole number above 0"))
                })
                .transpose()?;
            let on_click: Option<Table> = spec.raw_get("on_click").map_err(lua_error)?;
            let on_click: Option<InputReg> = on_click
                .map(|table| input_reg(table, "on_click"))
                .transpose()?;
            let on_key: Option<Table> = spec.raw_get("on_key").map_err(lua_error)?;
            let on_key: Option<InputReg> =
                on_key.map(|table| input_reg(table, "on_key")).transpose()?;
            slots.insert(
                slot,
                Slot {
                    timeout,
                    render,
                    animate,
                    on_click,
                    on_key,
                },
            );
        }
        Ok(Self {
            name: name.to_owned(),
            lua,
            deadline,
            clock,
            slots,
            keys,
            key_rejections: Cell::new(skipped),
            commands,
            command_rejections: Cell::new(skipped_commands),
            focus,
            focus_rejections: Cell::new(skipped_focus),
            #[cfg(test)]
            last_http_bound: Cell::new(None),
            #[cfg(test)]
            focus_perform_stub: None,
            off: false,
        })
    }

    /// Each registered slot and its declared timeout, by name.
    pub fn slots(&self) -> BTreeMap<String, Duration> {
        self.slots
            .iter()
            .map(|(name, slot)| (name.clone(), slot.timeout))
            .collect()
    }

    /// Each registered click handler and its declared timeout, by slot.
    pub fn click_timeouts(&self) -> BTreeMap<String, Duration> {
        self.slots
            .iter()
            .filter_map(|(name, slot)| {
                slot.on_click
                    .as_ref()
                    .map(|click| (name.clone(), click.timeout))
            })
            .collect()
    }

    /// The slot's raw validated animation interval, if it animates. Absent
    /// `animate` stores none; a present one stores its whole milliseconds
    /// above 0, unclamped: the adapter normalizes to the tick floor.
    pub fn animate(&self, slot: &str) -> Option<Duration> {
        self.slots.get(slot)?.animate
    }

    /// The key bindings in registration order, raw spellings kept, so two
    /// spellings of one key keep their order for the adapter to resolve.
    pub fn key_bindings(&self) -> Vec<KeyBinding> {
        self.keys
            .iter()
            .map(|reg| match reg {
                KeyReg::Run { raw, timeout, .. } => KeyBinding {
                    raw: raw.clone(),
                    form: KeyForm::Run { timeout: *timeout },
                },
                KeyReg::Action { raw, id, variant } => KeyBinding {
                    raw: raw.clone(),
                    form: KeyForm::Action {
                        id: id.clone(),
                        variant: variant.clone(),
                    },
                },
            })
            .collect()
    }

    /// The skipped key callback registrations, taken once: the loader
    /// reports each with one notice. A second call finds none.
    pub fn key_rejections(&self) -> Vec<KeyRejection> {
        self.key_rejections.take()
    }

    /// The slash commands in name order, so the adapter's merge is
    /// deterministic.
    pub fn commands(&self) -> Vec<TuiCommand> {
        self.commands
            .iter()
            .map(|(name, registered)| TuiCommand {
                name: name.clone(),
                description: registered.description.clone(),
            })
            .collect()
    }

    /// Each registered command and its declared timeout, by name.
    pub fn command_timeouts(&self) -> BTreeMap<String, Duration> {
        self.commands
            .iter()
            .map(|(name, command)| (name.clone(), command.timeout))
            .collect()
    }

    /// The skipped `fiber.command` registrations, taken once: the loader
    /// reports each with one notice. A second call finds none.
    pub fn command_rejections(&self) -> Vec<CommandRejection> {
        self.command_rejections.take()
    }

    /// The registered focus handler's declared timeout, if one exists.
    pub fn focus_timeout(&self) -> Option<Duration> {
        self.focus.as_ref().map(|focus| focus.timeout)
    }

    /// The skipped `fiber.on_focus` registrations, taken once: the loader
    /// reports each with one notice. A second call finds none.
    pub fn focus_rejections(&self) -> Vec<FocusRejection> {
        self.focus_rejections.take()
    }

    /// The bound of the last `host.http` request the focus drive sent,
    /// `None` when it sent none.
    #[cfg(test)]
    pub(crate) fn last_http_bound(&self) -> Option<Duration> {
        self.last_http_bound.get()
    }

    #[cfg(test)]
    pub(crate) fn set_focus_perform_stub(
        &mut self,
        stub: impl Fn(&crate::host::HttpRequest) -> crate::host::Reply + 'static,
    ) {
        self.focus_perform_stub = Some(Rc::new(stub));
    }

    /// The Lua state, for tests to register host callbacks against.
    #[cfg(test)]
    pub(crate) fn lua(&self) -> &Lua {
        &self.lua
    }

    /// Runs the focus handler with the session on screen: `session_id`
    /// when a session is on screen, none on home, where Lua reads nil
    /// (`docs/extensions.md`, "Commands and screens"). Its return value
    /// is ignored: `true`, `false` and `nil` pass, and any other value is
    /// the existing wrong-shape failure. A `host.http` yield performs
    /// blocking on the VM thread and resumes with the reply; any other
    /// yield is a rejected host call the terminal cannot answer. A
    /// timeout switches the VM off: every later call is [`Error::TuiOff`].
    /// No registration answers done with no notice.
    pub fn run_focus(&mut self, session_id: Option<&str>) -> Result<(), Error> {
        if self.off {
            return Err(Error::TuiOff);
        }
        let Some(registered) = self.focus.as_ref() else {
            return Ok(());
        };
        let (timeout, run) = (registered.timeout, registered.run.clone());
        let arg = self
            .lua
            .create_table()
            .and_then(|input| {
                if let Some(session_id) = session_id {
                    input.raw_set("session_id", session_id)?;
                }
                Ok(input)
            })
            .map_err(lua_error)?;
        // Only `host.http` answers on the VM thread: the scoped global
        // leaves renderers and key handlers without host calls.
        let host_table = self.lua.create_table().map_err(lua_error)?;
        let tag = self.lua.create_table().map_err(lua_error)?;
        let failure = crate::host::failure::install(&self.lua).map_err(lua_error)?;
        self.lua
            .load(crate::host::HTTP)
            .set_name("=host.http")
            .call::<()>((host_table.clone(), tag.clone(), failure.failure.clone()))
            .map_err(lua_error)?;
        let globals = self.lua.globals();
        globals.raw_set("host", host_table).map_err(lua_error)?;
        let outcome = self.drive_focus(run, timeout, arg, tag);
        globals
            .raw_set("host", mlua::Value::Nil)
            .map_err(lua_error)?;
        outcome
    }

    /// Drives the focus callback to its return, answering `host.http`
    /// yields blocking on the VM thread and rejecting every other yield as
    /// a host call the terminal cannot answer. A finish past the deadline
    /// answers the timeout and switches the VM off, whatever path it took.
    fn drive_focus(
        &mut self,
        run: Function,
        timeout: Duration,
        arg: Table,
        tag: Table,
    ) -> Result<(), Error> {
        let thread = self.lua.create_thread(run).map_err(lua_error)?;
        self.deadline.arm(&thread).map_err(lua_error)?;
        // `None` when the timeout is too large to add to an `Instant`: such
        // a callback is never cut off.
        let at = self.clock.now().checked_add(timeout);
        self.deadline.restore(at);
        let mut args = MultiValue::from_vec(vec![mlua::Value::Table(arg)]);
        loop {
            let resumed = thread.resume::<MultiValue>(args);
            if self.deadline.passed() {
                self.deadline.restore(None);
                self.off = true;
                return Err(Error::TuiTimeout);
            }
            let values = resumed.map_err(lua_error)?;
            if !thread.is_resumable() {
                self.deadline.restore(None);
                let returned = values.into_iter().next().unwrap_or(mlua::Value::Nil);
                return match returned {
                    mlua::Value::Boolean(_) | mlua::Value::Nil => Ok(()),
                    mlua::Value::LightUserData(_)
                    | mlua::Value::Integer(_)
                    | mlua::Value::Number(_)
                    | mlua::Value::String(_)
                    | mlua::Value::Table(_)
                    | mlua::Value::Function(_)
                    | mlua::Value::Thread(_)
                    | mlua::Value::UserData(_)
                    | mlua::Value::Error(_)
                    | mlua::Value::Other(_) => {
                        Err(shape("a focus handler returns only true, false or nil"))
                    }
                };
            }
            let mut yielded = values.iter();
            let (first, second) = (yielded.next(), yielded.next());
            let resumed_http = match (first, second) {
                (Some(tagged), Some(mlua::Value::String(kind))) => {
                    tagged
                        .equals(&mlua::Value::Table(tag.clone()))
                        .map_err(lua_error)?
                        && kind.to_str().map_err(lua_error)? == "http"
                }
                _ => false,
            };
            if !resumed_http {
                self.deadline.restore(None);
                let message = match second {
                    Some(mlua::Value::String(kind)) => kind
                        .to_str()
                        .map(|kind| format!("a focus handler makes no host.{kind} call"))
                        .unwrap_or_else(|_| "a focus handler makes no host call".to_owned()),
                    _ => "a focus handler makes no host call".to_owned(),
                };
                return Err(Error::TuiLua(message));
            }
            let now = self.clock.now();
            let bound = at.map_or(timeout, |deadline| {
                crate::lua::http_bound(timeout, deadline, now)
            });
            let request = crate::host::request_from(
                "http",
                yielded.next(),
                Some(bound),
                std::path::Path::new(""),
                MEMORY_CAP,
            )
            .map_err(lua_error)?;
            let Some(crate::host::Request::Http(request)) = request else {
                self.deadline.restore(None);
                return Err(Error::TuiLua(
                    "a focus handler makes no host call".to_owned(),
                ));
            };
            #[cfg(test)]
            self.last_http_bound.set(request.timeout);
            let reply = {
                #[cfg(test)]
                if let Some(stub) = &self.focus_perform_stub {
                    stub(&request)
                } else {
                    crate::host::Reply::Http(crate::host::perform(&request))
                }
                #[cfg(not(test))]
                crate::host::Reply::Http(crate::host::perform(&request))
            };
            args = crate::host::resume_values(&self.lua, &self.clock, reply).map_err(lua_error)?;
        }
    }

    // The shared deadline/arm/resume/off/match for command and input
    // callbacks: the caller looked up the handler and built the arg.
    fn run_callback(
        &mut self,
        run: Function,
        timeout: Duration,
        arg: Table,
        resume_msg: &'static str,
        shape_msg: &'static str,
        close_slot: Option<&str>,
    ) -> Result<TuiHandlerResult, Error> {
        let thread = self.lua.create_thread(run).map_err(lua_error)?;
        self.deadline.arm(&thread).map_err(lua_error)?;
        // `None` when the timeout is too large to add to an `Instant`: such
        // a callback is never cut off.
        let at = self.clock.now().checked_add(timeout);
        self.deadline.restore(at);
        let returned = resume(&self.deadline, &thread, arg, resume_msg);
        self.deadline.restore(None);
        // The conversion ran no Lua, but a finish is late when the clock
        // says so, whichever path it took.
        let result = if self.deadline.passed() {
            Err(Error::TuiTimeout)
        } else {
            returned
        };
        if matches!(result, Err(Error::TuiTimeout)) {
            self.off = true;
        }
        match result? {
            mlua::Value::Boolean(handled) => Ok(TuiHandlerResult::Handled(handled)),
            mlua::Value::Nil => Ok(TuiHandlerResult::Handled(false)),
            mlua::Value::Table(returned) => {
                callback_result_from(&self.lua, &self.slots, returned, close_slot, shape_msg)
            }
            mlua::Value::LightUserData(_)
            | mlua::Value::Integer(_)
            | mlua::Value::Number(_)
            | mlua::Value::String(_)
            | mlua::Value::Function(_)
            | mlua::Value::Thread(_)
            | mlua::Value::UserData(_)
            | mlua::Value::Error(_)
            | mlua::Value::Other(_) => Err(shape(shape_msg)),
        }
    }

    /// Runs the `raw` binding's `run` with `session_id`. Boolean and nil
    /// returns retain their established handled/not-handled behavior; an
    /// open table returns a registered extension view or overlay. A close
    /// table is not valid from a global key binding. An action-only or
    /// unknown `raw` name is a programming error, not the person's: it
    /// answers not-handled with no notice (`docs/tui.md`, "When an extension
    /// fails").
    ///
    /// A timeout switches the VM off: every later call is [`Error::TuiOff`].
    /// It takes no builtin and no width: a key callback receives only its
    /// session.
    pub fn run_key(&mut self, raw: &str, session_id: &str) -> Result<TuiHandlerResult, Error> {
        if self.off {
            return Err(Error::TuiOff);
        }
        let Some(KeyReg::Run { timeout, run, .. }) = self.keys.iter().find(|reg| match reg {
            KeyReg::Run { raw: name, .. } => name == raw,
            KeyReg::Action { raw: name, .. } => name == raw,
        }) else {
            return Ok(TuiHandlerResult::Handled(false));
        };
        let (timeout, run) = (*timeout, run.clone());
        let arg = self
            .lua
            .create_table()
            .and_then(|input| {
                input.raw_set("session_id", session_id)?;
                Ok(input)
            })
            .map_err(lua_error)?;
        self.run_callback(
            run,
            timeout,
            arg,
            "a key handler makes no host call",
            "a key handler returns only true, false, nil or a valid open table",
            None,
        )
    }

    /// Runs the focused `slot`'s `on_key` handler with one key, text or paste
    /// value and the session on screen. Boolean and nil returns retain their
    /// handled/not-handled behavior. An open table names one of this
    /// extension's registered views or overlays; `{ close = true }` is
    /// accepted only for a view or overlay slot's own handler. A slot with
    /// no handler or an unknown slot is not handled.
    ///
    /// The input table has `session_id` and exactly one of `key`, `text` or
    /// `paste`. A yielded handler makes no host call. A timeout switches the
    /// VM off: every later call is [`Error::TuiOff`].
    pub fn run_on_key(
        &mut self,
        slot: &str,
        event: OnKeyInput<'_>,
        session_id: Option<&str>,
    ) -> Result<TuiHandlerResult, Error> {
        if self.off {
            return Err(Error::TuiOff);
        }
        let Some(on_key) = self
            .slots
            .get(slot)
            .and_then(|registered| registered.on_key.as_ref())
        else {
            return Ok(TuiHandlerResult::Handled(false));
        };
        let (timeout, run) = (on_key.timeout, on_key.run.clone());
        let arg = self
            .lua
            .create_table()
            .and_then(|input| {
                if let Some(session_id) = session_id {
                    input.raw_set("session_id", session_id)?;
                }
                match event {
                    OnKeyInput::Key(value) => input.raw_set("key", value)?,
                    OnKeyInput::Text(value) => input.raw_set("text", value)?,
                    OnKeyInput::Paste(value) => input.raw_set("paste", value)?,
                }
                Ok(input)
            })
            .map_err(lua_error)?;
        self.run_callback(
            run,
            timeout,
            arg,
            "an on_key handler makes no host call",
            "an on_key handler returns only true, false, nil, a valid open table or an allowed close table",
            Some(slot),
        )
    }

    /// Runs the `slot` click handler with the clicked `id` and `session_id`.
    /// Boolean and nil returns retain their handled/not-handled behavior. An
    /// open table names one of this extension's registered views or
    /// overlays; `{ close = true }` is accepted only for a view or overlay
    /// slot's own handler. A slot with no handler, or an unknown slot, is a
    /// terminal fallback, not a failure: it answers not-handled with no
    /// notice (`docs/tui.md`, "When an extension fails").
    ///
    /// A yielded handler makes no host call, like a key handler. A home call
    /// sends no `session_id` key and Lua reads nil: no previous session's
    /// identity is reused. A timeout switches the VM off: every later call
    /// is [`Error::TuiOff`].
    pub fn run_click(
        &mut self,
        slot: &str,
        id: &str,
        session_id: Option<&str>,
    ) -> Result<TuiHandlerResult, Error> {
        if self.off {
            return Err(Error::TuiOff);
        }
        let Some(click) = self
            .slots
            .get(slot)
            .and_then(|registered| registered.on_click.as_ref())
        else {
            return Ok(TuiHandlerResult::Handled(false));
        };
        let (timeout, run) = (click.timeout, click.run.clone());
        let arg = self
            .lua
            .create_table()
            .and_then(|input| {
                if let Some(session_id) = session_id {
                    input.raw_set("session_id", session_id)?;
                }
                input.raw_set("click", id)?;
                Ok(input)
            })
            .map_err(lua_error)?;
        self.run_callback(
            run,
            timeout,
            arg,
            "a click handler makes no host call",
            "a click handler returns only true, false, nil, a valid open table or an allowed close table",
            Some(slot),
        )
    }

    /// Runs the `name` command with `args` and the session on screen. The
    /// command receives `{ session_id, args }`, with no `session_id` key
    /// on home (`docs/extensions.md`, "Commands and screens"). Its legacy
    /// boolean or nil return is ignored by the terminal. It may instead
    /// return an open table for one of this extension's registered views or
    /// overlays. A close table is not valid from a command. A `run` that
    /// yields makes no host call, like a key handler. An unknown `name` is
    /// a stale dispatch, not a failure: it answers done with no notice
    /// (`docs/tui.md`, "When an extension fails").
    ///
    /// A home call sends no `session_id` key and Lua reads nil: no previous
    /// session's identity is reused. A timeout switches the VM off: every
    /// later call is [`Error::TuiOff`].
    pub fn run_command(
        &mut self,
        name: &str,
        session_id: Option<&str>,
        args: &str,
    ) -> Result<TuiHandlerResult, Error> {
        if self.off {
            return Err(Error::TuiOff);
        }
        let Some(registered) = self.commands.get(name) else {
            return Ok(TuiHandlerResult::Handled(false));
        };
        let (timeout, run) = (registered.timeout, registered.run.clone());
        let arg = self
            .lua
            .create_table()
            .and_then(|input| {
                if let Some(session_id) = session_id {
                    input.raw_set("session_id", session_id)?;
                }
                input.raw_set("args", args)?;
                Ok(input)
            })
            .map_err(lua_error)?;
        self.run_callback(
            run,
            timeout,
            arg,
            "a command handler makes no host call",
            "a command handler returns only true, false, nil or a valid open table",
            None,
        )
    }

    /// Calls the renderer of `slot` for `session_id` with `input`, an object,
    /// and returns its lines. The renderer receives `input` with
    /// `session_id` set to the argument, and the width. `builtin(input, width)`
    /// in Lua returns what `builtin` returns for the original `input`.
    ///
    /// A timeout switches the VM off: every later call is [`Error::TuiOff`].
    /// The caller decides the fallback.
    pub fn call(
        &mut self,
        slot: &str,
        session_id: Option<&str>,
        input: &Value,
        width: u16,
        builtin: &dyn Fn(&Value, u16) -> Vec<Vec<Span>>,
    ) -> Result<Vec<Vec<Span>>, Error> {
        let built =
            |lua: &Lua, width| lines_to_lua(lua, &builtin(input, width)).map(mlua::Value::Table);
        self.invoke(slot, session_id, input, width, None, &built)
            .and_then(|returned| render_out_from(&returned))
            .map(|out| out.lines)
    }

    /// Calls the `layout` renderer and decodes its map without coercing
    /// Lua numbers: only integer-valued Lua numbers reach the terminal.
    pub fn call_layout(
        &mut self,
        session_id: Option<&str>,
        input: &Value,
        width: u16,
        builtin: &LayoutBuiltin<'_>,
    ) -> Result<LayoutRegions, Error> {
        let built =
            |lua: &Lua, width| regions_to_lua(lua, &builtin(input, width)).map(mlua::Value::Table);
        self.invoke("layout", session_id, input, width, None, &built)
            .and_then(|returned| layout_out_from(&returned))
    }

    /// Calls the renderer of `slot` for `session_id` with `input`, an object,
    /// and returns its lines with whether the item keeps animating. The
    /// renderer receives `input` with `session_id` set to the argument, the
    /// `frame` count and the frame's `now` in Unix milliseconds, and the
    /// width. A plain list or `{ lines }` continues at the declared
    /// interval; only `{ lines, animate = false }` stops, drawing once.
    /// Any other shape is the existing wrong-shape failure.
    ///
    /// A timeout switches the VM off: every later call is [`Error::TuiOff`].
    /// The caller decides the fallback.
    #[allow(
        clippy::too_many_arguments,
        reason = "the frame and its wall time travel with the draw context"
    )]
    pub fn call_animated(
        &mut self,
        slot: &str,
        session_id: Option<&str>,
        input: &Value,
        width: u16,
        frame: u64,
        now: u64,
        builtin: &dyn Fn(&Value, u16) -> Vec<Vec<Span>>,
    ) -> Result<RenderOut, Error> {
        let built =
            |lua: &Lua, width| lines_to_lua(lua, &builtin(input, width)).map(mlua::Value::Table);
        self.invoke(slot, session_id, input, width, Some((frame, now)), &built)
            .and_then(|returned| render_out_from(&returned))
    }

    /// Runs the renderer once under its declared timeout and returns what
    /// it returned. An animated call's `frame` and `now` travel into the
    /// input object together; a plain call sends neither key and Lua reads
    /// nil. Shares the deadline, the off latch and the `builtin` scope
    /// with every animated call.
    fn invoke(
        &mut self,
        slot: &str,
        session_id: Option<&str>,
        input: &Value,
        width: u16,
        frame_now: Option<(u64, u64)>,
        builtin: &dyn Fn(&Lua, u16) -> mlua::Result<mlua::Value>,
    ) -> Result<mlua::Value, Error> {
        if self.off {
            return Err(Error::TuiOff);
        }
        let Some(registered) = self.slots.get(slot) else {
            return Err(Error::TuiNoSlot(slot.to_owned()));
        };
        let Some(object) = input.as_object() else {
            return Err(Error::TuiShape("input must be an object".to_owned()));
        };
        let mut object = object.clone();
        // A sessionless call sends no `session_id` key and Lua reads
        // nil: no previous session's identity is reused and no empty or
        // synthetic id is sent.
        if let Some(session_id) = session_id {
            object.insert(
                "session_id".to_owned(),
                Value::String(session_id.to_owned()),
            );
        }
        if let Some((frame, now)) = frame_now {
            object.insert("frame".to_owned(), Value::from(frame));
            object.insert("now".to_owned(), Value::from(now));
        }
        // JSON null is nil, so an absent field and a null one read alike.
        let options = SerializeOptions::new()
            .serialize_none_to_null(false)
            .serialize_unit_to_null(false)
            .set_array_metatable(false);
        let arg = self
            .lua
            .to_value_with(&Value::Object(object), options)
            .map_err(lua_error)?;
        let render = registered.render.clone();
        // `None` when the timeout is too large to add to an `Instant`: such a
        // callback is never cut off.
        let at = self.clock.now().checked_add(registered.timeout);
        let globals = self.lua.globals();
        let result = self.lua.scope(|scope| {
            let host = scope.create_function(|lua, (_, wide): (mlua::Value, Option<u16>)| {
                builtin(lua, wide.unwrap_or(width))
            })?;
            globals.raw_set("builtin", host)?;
            let thread = self.lua.create_thread(render)?;
            self.deadline.arm(&thread)?;
            self.deadline.restore(at);
            let returned = resume(
                &self.deadline,
                &thread,
                (arg, width),
                "a renderer makes no host call",
            );
            // The conversion ran no Lua, but a finish is late when the clock
            // says so, whichever path it took.
            Ok(if self.deadline.passed() {
                Err(Error::TuiTimeout)
            } else {
                returned
            })
        });
        self.deadline.restore(None);
        // The scoped function is invalid now; the global must not keep it.
        globals
            .raw_set("builtin", mlua::Value::Nil)
            .map_err(lua_error)?;
        let result = result.map_err(lua_error)?;
        if matches!(result, Err(Error::TuiTimeout)) {
            self.off = true;
        }
        result
    }
}

/// Runs `thread` once and returns its first value. Past `deadline` the result
/// is a timeout, whatever came back, a finish after it included.
// debt: a C call Lua cannot interrupt (a `__gc` finalizer, a backtracking
// `string.find`) still runs to its end on the worker. The terminal abandons
// a call at its callback deadline and a load at `load_timeout()`; revisit
// when Part 3 measures a freeze, or when a TUI extension may run untrusted Lua.
fn resume(
    deadline: &Deadline,
    thread: &Thread,
    args: impl IntoLuaMulti,
    yielded: &str,
) -> Result<mlua::Value, Error> {
    let returned = thread.resume::<MultiValue>(args);
    if deadline.passed() {
        return Err(Error::TuiTimeout);
    }
    let values = returned.map_err(lua_error)?;
    if thread.is_resumable() {
        return Err(Error::TuiLua(yielded.to_owned()));
    }
    Ok(values.into_iter().next().unwrap_or(mlua::Value::Nil))
}

fn lua_error(e: mlua::Error) -> Error {
    Error::TuiLua(message(&e))
}

fn shape(what: impl Into<String>) -> Error {
    Error::TuiShape(what.into())
}

/// Decodes a callback table without invoking a metamethod. Open requests
/// name only view and overlay slots registered in this VM; a close request
/// can come only from a registered extension view or overlay's own
/// key/click handler, and the terminal applies it only to the active slot.
fn callback_result_from(
    lua: &Lua,
    slots: &BTreeMap<String, Slot>,
    returned: Table,
    close_slot: Option<&str>,
    shape_msg: &'static str,
) -> Result<TuiHandlerResult, Error> {
    let mut fields = BTreeSet::new();
    for pair in returned.pairs::<mlua::Value, mlua::Value>() {
        let (key, _) = pair.map_err(lua_error)?;
        let mlua::Value::String(key) = key else {
            return Err(shape(shape_msg));
        };
        let key = key.to_str().map_err(|_| shape(shape_msg))?.to_owned();
        fields.insert(key);
    }

    if fields.len() == 2 && fields.contains("open") && fields.contains("value") {
        let slot = match returned.raw_get::<mlua::Value>("open").map_err(lua_error)? {
            mlua::Value::String(slot) => slot.to_str().map_err(|_| shape(shape_msg))?.to_owned(),
            mlua::Value::Nil
            | mlua::Value::Boolean(_)
            | mlua::Value::LightUserData(_)
            | mlua::Value::Integer(_)
            | mlua::Value::Number(_)
            | mlua::Value::Table(_)
            | mlua::Value::Function(_)
            | mlua::Value::Thread(_)
            | mlua::Value::UserData(_)
            | mlua::Value::Error(_)
            | mlua::Value::Other(_) => return Err(shape(shape_msg)),
        };
        if !extension_view_slot(&slot) || !slots.contains_key(&slot) {
            return Err(shape(shape_msg));
        }
        let value = match returned
            .raw_get::<mlua::Value>("value")
            .map_err(lua_error)?
        {
            mlua::Value::Table(value) => lua
                .from_value::<Value>(mlua::Value::Table(value))
                .map_err(|_| shape(shape_msg))?,
            mlua::Value::Nil
            | mlua::Value::Boolean(_)
            | mlua::Value::LightUserData(_)
            | mlua::Value::Integer(_)
            | mlua::Value::Number(_)
            | mlua::Value::String(_)
            | mlua::Value::Function(_)
            | mlua::Value::Thread(_)
            | mlua::Value::UserData(_)
            | mlua::Value::Error(_)
            | mlua::Value::Other(_) => return Err(shape(shape_msg)),
        };
        return Ok(TuiHandlerResult::Open { slot, value });
    }

    if fields.len() == 1
        && fields.contains("close")
        && close_slot.is_some_and(|slot| extension_view_slot(slot) && slots.contains_key(slot))
        && matches!(
            returned
                .raw_get::<mlua::Value>("close")
                .map_err(lua_error)?,
            mlua::Value::Boolean(true)
        )
    {
        return Ok(TuiHandlerResult::Close);
    }

    Err(shape(shape_msg))
}

fn extension_view_slot(slot: &str) -> bool {
    ["view:", "overlay:"].iter().any(|prefix| {
        slot.strip_prefix(prefix)
            .is_some_and(|suffix| !suffix.is_empty())
    })
}

/// Reads one validated callback registration from a slot table.
fn input_reg(table: Table, name: &str) -> Result<InputReg, Error> {
    let timeout: mlua::Integer = table.raw_get("timeout").map_err(lua_error)?;
    let timeout = u64::try_from(timeout)
        .map(Duration::from_millis)
        .map_err(|_| shape(format!("`{name}.timeout` must be a whole number above 0")))?;
    let run: Function = table.raw_get("run").map_err(lua_error)?;
    Ok(InputReg { timeout, run })
}

/// The lines a renderer returned. It reads with raw gets and raw lengths, so
/// no metamethod runs and the conversion cannot hang or call out.
fn lines_from(returned: &mlua::Value) -> Result<Vec<Vec<Span>>, Error> {
    let mlua::Value::Table(lines) = returned else {
        return Err(shape("a renderer returns a list of lines"));
    };
    let mut out = Vec::new();
    for number in 1..=lines.raw_len() {
        let mlua::Value::Table(line) = lines.raw_get(number).map_err(lua_error)? else {
            return Err(shape(format!("line {number} is not a list of spans")));
        };
        let mut spans = Vec::new();
        for index in 1..=line.raw_len() {
            let mlua::Value::Table(span) = line.raw_get(index).map_err(lua_error)? else {
                return Err(shape(format!(
                    "span {index} of line {number} is not a table"
                )));
            };
            spans.push(span_from(&span, number, index)?);
        }
        out.push(spans);
    }
    Ok(out)
}

/// An animated return's lines and whether the item keeps animating. A
/// table with neither a `lines` nor an `animate` key is a plain list and
/// continues. A table with either key is keyed: it must hold `lines` as a
/// list, `animate` only as `false` or absent, and no other key. Only
/// `{ lines, animate = false }` stops, drawing once; every other keyed
/// shape is the existing wrong-shape failure. Reads with raw gets and raw
/// iteration, so no metamethod runs.
fn render_out_from(returned: &mlua::Value) -> Result<RenderOut, Error> {
    let mlua::Value::Table(table) = returned else {
        return Err(shape("a renderer returns a list of lines"));
    };
    let lines: mlua::Value = table.raw_get("lines").map_err(lua_error)?;
    let animate: mlua::Value = table.raw_get("animate").map_err(lua_error)?;
    if lines.is_nil() && animate.is_nil() {
        return Ok(RenderOut {
            lines: lines_from(returned)?,
            continues: true,
        });
    }
    if !lines.is_table() {
        return Err(shape("a keyed return holds `lines` as a list of lines"));
    }
    // `pairs` walks with `lua_next`, so no metamethod runs.
    for pair in table.pairs::<mlua::Value, mlua::Value>() {
        let (key, _) = pair.map_err(lua_error)?;
        if !is_key(&key, "lines") && !is_key(&key, "animate") {
            return Err(shape("a keyed return holds only `lines` and `animate`"));
        }
    }
    // Only `false` stops; any other set value, `true` included, is a
    // wrong shape.
    let continues = if animate.is_nil() {
        true
    } else if matches!(animate, mlua::Value::Boolean(false)) {
        false
    } else {
        return Err(shape(
            "`animate` is `false` to stop, or omitted to continue",
        ));
    };
    Ok(RenderOut {
        lines: lines_from(&lines)?,
        continues,
    })
}

/// The `layout` renderer's exact region map, preserving raw Lua integer
/// coordinates for the terminal's bounds checks.
fn layout_out_from(returned: &mlua::Value) -> Result<Vec<(String, LayoutRect)>, Error> {
    let mlua::Value::Table(table) = returned else {
        return Err(shape("layout returns a map of region rectangles"));
    };
    let mut regions = Vec::new();
    for pair in table.pairs::<mlua::Value, mlua::Value>() {
        let (key, value) = pair.map_err(lua_error)?;
        let mlua::Value::String(name) = key else {
            return Err(shape("layout region names must be strings"));
        };
        let name = name
            .to_str()
            .map_err(|_| shape("layout region names must be valid UTF-8"))?
            .to_string();
        let mlua::Value::Table(rect) = value else {
            return Err(shape(format!(
                "layout region `{name}` must be a rectangle table"
            )));
        };
        regions.push((name.clone(), layout_rect_from(&rect, &name)?));
    }
    Ok(regions)
}

/// Reads exactly the four integer fields of one rectangle.
fn layout_rect_from(table: &Table, name: &str) -> Result<LayoutRect, Error> {
    for pair in table.pairs::<mlua::Value, mlua::Value>() {
        let (key, _) = pair.map_err(lua_error)?;
        if !["x", "y", "width", "height"]
            .iter()
            .any(|field| is_key(&key, field))
        {
            return Err(shape(format!(
                "layout region `{name}` holds only `x`, `y`, `width` and `height`"
            )));
        }
    }
    let integer = |field| {
        let value: mlua::Value = table.raw_get(field).map_err(lua_error)?;
        let mlua::Value::Integer(value) = value else {
            return Err(shape(format!(
                "`{field}` of layout region `{name}` must be a Lua integer"
            )));
        };
        Ok(value)
    };
    Ok(LayoutRect {
        x: integer("x")?,
        y: integer("y")?,
        width: integer("width")?,
        height: integer("height")?,
    })
}

/// `regions` as the map a layout renderer returns from `builtin`.
fn regions_to_lua(lua: &Lua, regions: &[(String, LayoutRect)]) -> mlua::Result<Table> {
    let out = lua.create_table()?;
    for (name, rect) in regions {
        let table = lua.create_table()?;
        table.raw_set("x", rect.x)?;
        table.raw_set("y", rect.y)?;
        table.raw_set("width", rect.width)?;
        table.raw_set("height", rect.height)?;
        out.raw_set(name.as_str(), table)?;
    }
    Ok(out)
}

/// Whether `key` names the string `name`.
fn is_key(key: &mlua::Value, name: &str) -> bool {
    matches!(key, mlua::Value::String(found) if found.to_str().is_ok_and(|found| found == name))
}

fn span_from(span: &Table, line: usize, index: usize) -> Result<Span, Error> {
    let at = format!("span {index} of line {line}");
    let text =
        text_field(span, "text", &at)?.ok_or_else(|| shape(format!("{at} has no `text`")))?;
    Ok(Span {
        text,
        fg: text_field(span, "fg", &at)?,
        bg: text_field(span, "bg", &at)?,
        bold: flag(span, "bold", &at)?,
        dim: flag(span, "dim", &at)?,
        italic: flag(span, "italic", &at)?,
        underline: flag(span, "underline", &at)?,
        link: text_field(span, "link", &at)?,
        click: text_field(span, "click", &at)?,
    })
}

fn text_field(span: &Table, key: &str, at: &str) -> Result<Option<String>, Error> {
    let value: mlua::Value = span.raw_get(key).map_err(lua_error)?;
    if value.is_nil() {
        return Ok(None);
    }
    let text = value
        .as_string()
        .ok_or_else(|| shape(format!("`{key}` of {at} must be a string")))?;
    text.to_str()
        .map(|text| Some(text.to_string()))
        .map_err(|_| shape(format!("`{key}` of {at} is not valid UTF-8")))
}

fn flag(span: &Table, key: &str, at: &str) -> Result<bool, Error> {
    let value: mlua::Value = span.raw_get(key).map_err(lua_error)?;
    if value.is_nil() {
        return Ok(false);
    }
    value
        .as_boolean()
        .ok_or_else(|| shape(format!("`{key}` of {at} must be a boolean")))
}

/// `lines` as the table a renderer returns, for `builtin` to hand to Lua.
fn lines_to_lua(lua: &Lua, lines: &[Vec<Span>]) -> mlua::Result<Table> {
    let out = lua.create_table()?;
    for (number, line) in lines.iter().enumerate() {
        let spans = lua.create_table()?;
        for (index, span) in line.iter().enumerate() {
            let table = lua.create_table()?;
            table.raw_set("text", span.text.as_str())?;
            for (key, value) in [
                ("fg", &span.fg),
                ("bg", &span.bg),
                ("link", &span.link),
                ("click", &span.click),
            ] {
                if let Some(value) = value {
                    table.raw_set(key, value.as_str())?;
                }
            }
            for (key, on) in [
                ("bold", span.bold),
                ("dim", span.dim),
                ("italic", span.italic),
                ("underline", span.underline),
            ] {
                if on {
                    table.raw_set(key, true)?;
                }
            }
            spans.raw_set(index + 1, table)?;
        }
        out.raw_set(number + 1, spans)?;
    }
    Ok(out)
}
