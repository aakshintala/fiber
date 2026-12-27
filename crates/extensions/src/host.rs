//! The host calls a provider's Lua needs (`docs/extensions.md`, "Host
//! calls"): `host.secret`, `host.http`, `host.sha256`, `host.hmac_sha256` and
//! `json`, and converting between Lua values and JSON.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use config::Config;
use contract::clock::Clock;
use contract::diag::{DebugLog, HttpRequest as DiagnosticRequest, ProviderPurpose};
use contract::files::PathLock;

use mlua::{Lua, LuaSerdeExt, LuaString, MultiValue, Table, Value as LuaValue};
use ring::hmac;
use serde_json::{Map, Number, Value};
#[cfg(test)]
pub(crate) use support::duration::duration_ms;
use support::sha256_hex;
use ureq::Agent;

use crate::oauth::{self, Browser, Holder};

pub(crate) mod admission;
mod ask;
mod delegate;
mod drive;
pub(crate) mod exec;
pub(crate) mod failure;
pub(crate) mod fs;
mod log;
pub(crate) mod model;
pub(crate) mod resolve;
pub(crate) mod script;
mod settings;
pub(crate) mod state;
#[cfg(test)]
mod state_tests;
pub(crate) mod timers;
pub(crate) mod tool;
mod ui;

/// One Lua extension's session: its own clone of the session's
/// configuration, the settings keys a repository may set, and the session's
/// per-path lock (`docs/extensions.md`, "Host calls").
#[derive(Clone)]
pub struct Session {
    /// The extension's own clone: its `set` is visible to its own later
    /// `get` at once, and to other sessions at their next load.
    pub config: Config,
    /// The top-level settings keys the repository's file may set.
    pub repo_settings: Vec<String>,
    /// The session's per-path lock, offered to `host.fs`.
    pub locks: Arc<dyn PathLock>,
}

/// What `install` builds the host calls from.
#[derive(Clone)]
pub(crate) struct HostContext {
    /// Fiber home, anchoring secrets and data directories.
    pub home: PathBuf,
    /// The session's workspace, resolving relative `host.fs` paths.
    pub workspace: PathBuf,
    /// The extension's name, slugged for data directories and settings.
    pub extension: String,
    /// The session, absent without [`LuaExtension::with_session`].
    pub session: Option<Session>,
    /// The extension's memory cap in bytes, bounding `host.fs.read`.
    pub memory_cap: usize,
    /// The names its manifest's `secrets` lists: the only ones `host.secret`
    /// reads.
    pub secrets: Vec<String>,
}

/// `host.http` yields this tag, `"http"` and the request table. The
/// extension's thread runs the request off to the side and resumes the
/// coroutine with the reply (`docs/extensions.md`, "How an extension runs").
/// Every host call that waits yields the tag and its
/// kind, as [`Request`] lists.
pub(crate) const HTTP: &str = r#"
local host, tag, failure = ...
function host.http(opts)
  if type(opts) ~= "table" or type(opts.url) ~= "string" then
    error("host.http: `url` must be a string", 2)
  end
  local status, second, third = coroutine.yield(tag, "http", opts)
  if status == nil then error(failure(second, third), 0) end
  return { status = status, body = second }
end
"#;

/// `host.exec` yields this tag, `"exec"` and the call's spec. The
/// extension's thread runs the program off to the side and resumes the
/// coroutine with the reply (`docs/extensions.md`, "How an extension runs").
/// Refused in the entry script before it yields, like
/// `host.oauth.callback`.
const EXEC: &str = r#"
local host, tag, in_entry, failure = ...
function host.exec(program, args, opts)
  if in_entry() then
    error(failure("not_available", "host.exec: not available while init.lua runs"), 2)
  end
  if type(program) ~= "string" then
    error("host.exec: `program` must be a string", 2)
  end
  if args == nil then args = {} end
  if type(args) ~= "table" then
    error("host.exec: every argument must be a string", 2)
  end
  for k, v in pairs(args) do
    if math.type(k) ~= "integer" or k < 1 or type(v) ~= "string" then
      error("host.exec: every argument must be a string", 2)
    end
  end
  if opts == nil then opts = {} end
  if type(opts) ~= "table" then
    error("host.exec: `opts` must be a table", 2)
  end
  local cwd = opts.cwd
  if cwd ~= nil and type(cwd) ~= "string" then
    error("host.exec: `cwd` must be a string", 2)
  end
  local env = opts.env
  if env ~= nil then
    if type(env) ~= "table" then
      error("host.exec: `env` must be a table of strings", 2)
    end
    for k, v in pairs(env) do
      if type(k) ~= "string" or type(v) ~= "string" then
        error("host.exec: `env` must be a table of strings", 2)
      end
    end
  end
  local input = opts.input
  if input ~= nil and type(input) ~= "string" then
    error("host.exec: `input` must be a string", 2)
  end
  local result, code, message = coroutine.yield(tag, "exec", { program = program, args = args, cwd = cwd, env = env, input = input })
  if result == nil then error(failure(code, message), 0) end
  return result
end
"#;

/// JSON's reader accepts 127 nested containers. The deepest envelope path
/// adds two (envelope and payload), leaving 125 for a converted Lua value.
/// Deeper tables, including cycles, fail rather than overflowing the stack.
const MAX_DEPTH: usize = 127 - 2;

/// A `host.secret` failure: a wrong name is an error in the calling
/// code, raised as a string, while a read failure carries its code.
pub(crate) enum SecretFailure {
    /// The name is undeclared or unreadable as a name: raised as a string.
    String(String),
    /// Reading the stored secret failed with this code and message.
    Coded(contract::ErrorCode, String),
}

/// Reads a declared secret: the manifest's `secrets` must list `name`
/// before any file opens, and the stored secret reads trimmed. Shared
/// by the Lua closure and the process adapter.
pub(crate) fn read_secret(
    home: &std::path::Path,
    secrets: &[String],
    name: &str,
) -> Result<Option<String>, SecretFailure> {
    use SecretFailure::{Coded, String as Text};
    // An undeclared name is refused before any file is opened, so a
    // stored secret the manifest does not list is never read.
    if !secrets.iter().any(|declared| *declared == *name) {
        return Err(Text(format!(
            "host.secret: `{name}` is not in the manifest's `secrets`"
        )));
    }
    match config::read_secret(home, name) {
        Ok(secret) => Ok(secret.map(|secret| secret.expose().trim().to_owned())),
        Err(source) if matches!(source, config::ConfigError::SecretName { .. }) => {
            Err(Text(source.to_string()))
        }
        Err(source) => Err(Coded(source.code(), source.to_string())),
    }
}

/// Sets the `host` and `json` globals. The returned tag is what the host
/// calls yield, so the scheduler can tell that yield from any other; the
/// returned table holds the timers' functions by id, which each firing runs.
/// `failure` is the `{ code, message }` constructor the halves raise.
pub(crate) fn install(
    lua: &Lua,
    ctx: HostContext,
    browser: Arc<dyn Browser>,
    entry: Rc<Cell<bool>>,
    hub: &Arc<crate::lua::Hub>,
    failure: mlua::Function,
    note_failure: mlua::Function,
) -> mlua::Result<(LuaValue, Table, Table)> {
    let HostContext {
        home,
        workspace,
        extension,
        session,
        memory_cap,
        secrets,
    } = ctx;
    let browser: Arc<dyn Browser> = Arc::new(crate::attend::Noticing::new(
        browser,
        Arc::clone(hub),
        extension.clone(),
    ));
    let host = lua.create_table()?;
    let secret_home = home.clone();
    let secret_raw = lua.create_function(move |lua, name: LuaValue| {
        // A coded failure returns `(nil, code, message)` for the Lua half
        // to raise as the table; a wrong name stays a string error.
        let LuaValue::String(name) = &name else {
            return failure::raw_string(lua, "host.secret: name must be a string".to_owned());
        };
        let Ok(name) = name.to_str() else {
            return failure::raw_string(lua, "host.secret: name must be a string".to_owned());
        };
        // A coded failure returns `(nil, code, message)` for the Lua half
        // to raise as the table; a wrong name stays a string error.
        match read_secret(&secret_home, &secrets, &name) {
            Ok(secret) => Ok(match secret {
                Some(secret) => {
                    MultiValue::from_vec(vec![LuaValue::String(lua.create_string(secret)?)])
                }
                None => MultiValue::from_vec(vec![LuaValue::Nil]),
            }),
            Err(SecretFailure::String(message)) => failure::raw_string(lua, message),
            Err(SecretFailure::Coded(code, message)) => failure::raw_failure(lua, &code, message),
        }
    })?;
    host.set("secret", failure::wrap(lua, secret_raw, &failure)?)?;
    fs::install(
        lua,
        &host,
        fs::Ctx {
            workspace,
            home,
            extension: &extension,
            memory_cap,
            session: session.as_ref(),
        },
        &failure,
    )?;
    settings::install(lua, &host, &extension, session, &failure)?;
    let tag = lua.create_table()?;
    lua.load(HTTP).set_name("=host.http").call::<()>((
        host.clone(),
        tag.clone(),
        failure.clone(),
    ))?;
    let exec_entry = Rc::clone(&entry);
    let in_entry = failure::in_entry(lua, &exec_entry)?;
    lua.load(EXEC).set_name("=host.exec").call::<()>((
        host.clone(),
        tag.clone(),
        in_entry,
        failure.clone(),
    ))?;
    oauth::install(
        lua,
        &host,
        &tag,
        oauth::Context {
            browser,
            script: hub.host_script(),
        },
        entry.clone(),
        failure.clone(),
        note_failure,
    )?;
    model::install(lua, &host, &tag, Rc::clone(&entry), failure.clone())?;
    let delegate_handles = delegate::install(lua, &host, &tag, Rc::clone(&entry), failure.clone())?;
    drive::install(lua, &host, &tag, Rc::clone(&entry), failure.clone())?;
    tool::install(lua, &host, &tag, Rc::clone(&entry), failure.clone())?;
    ask::install(lua, &host, &tag, entry, failure)?;
    let timer_funcs = timers::install(lua, &host, hub)?;
    log::install(lua, &host, hub, &extension)?;
    ui::install(lua, &host, hub, &extension)?;
    host.set(
        "sha256",
        lua.create_function(|_, bytes: LuaString| Ok(sha256_hex(&bytes.as_bytes())))?,
    )?;
    host.set(
        "hmac_sha256",
        lua.create_function(|lua, (key, bytes): (LuaString, LuaString)| {
            let key = hmac::Key::new(hmac::HMAC_SHA256, &key.as_bytes());
            lua.create_string(hmac::sign(&key, &bytes.as_bytes()).as_ref())
        })?,
    )?;
    // Invalid UTF-8 never reaches an outer result: the result's conversion
    // rejects it and fails the run, so codemode's `capture` replaces each
    // invalid sequence with one U+FFFD, as `from_utf8_lossy` does. The
    // callback is plain bytes in and a string out, so it stays beside the
    // other byte-level helpers; only codemode's capture calls it, never
    // the global result conversion.
    host.set(
        "utf8_lossy",
        lua.create_function(|_, bytes: LuaString| {
            Ok(String::from_utf8_lossy(&bytes.as_bytes()).into_owned())
        })?,
    )?;
    let json = lua.create_table()?;
    json.set(
        "encode",
        lua.create_function(|lua, value: LuaValue| {
            // mlua's serde keeps JSON null (a null lightuserdata) and an
            // array's metatable, so `[]` and `{}` stay distinct.
            let json: Value = lua
                .from_value(value)
                .map_err(|e| mlua::Error::RuntimeError(format!("json: {e}")))?;
            Ok(json.to_string())
        })?,
    )?;
    json.set(
        "decode",
        lua.create_function(|lua, (text, options): (LuaString, Option<LuaValue>)| {
            let lenient = match options {
                None | Some(LuaValue::Nil) => false,
                Some(LuaValue::Table(options)) => {
                    let lenient: LuaValue = options
                        .get("lenient")
                        .map_err(|e| mlua::Error::RuntimeError(format!("json.decode: {e}")))?;
                    !matches!(lenient, LuaValue::Nil | LuaValue::Boolean(false))
                }
                Some(_) => {
                    return Err(mlua::Error::RuntimeError(
                        "json.decode: options must be a table".to_owned(),
                    ));
                }
            };
            let raw = text.as_bytes();
            let sanitized;
            let bytes: &[u8] = if lenient {
                sanitized = escape_raw_controls(&raw);
                &sanitized
            } else {
                &raw
            };
            let value: Value = serde_json::from_slice(bytes)
                .map_err(|e| mlua::Error::RuntimeError(format!("json.decode: {e}")))?;
            lua.to_value(&value)
        })?,
    )?;
    let globals = lua.globals();
    globals.set("host", host)?;
    globals.set("json", json)?;
    Ok((LuaValue::Table(tag), timer_funcs, delegate_handles))
}

/// Escape raw control bytes inside JSON strings, so `json.decode` with
/// `{ lenient = true }` accepts real-world tool output. A byte outside a
/// string passes through untouched, so a raw control in structural text
/// still raises exactly as strict. Escaped quotes and backslashes keep the
/// string tracking honest.
fn escape_raw_controls(bytes: &[u8]) -> Vec<u8> {
    fn hex(nibble: u8) -> u8 {
        if nibble < 10 {
            b'0' + nibble
        } else {
            b'a' + nibble - 10
        }
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut in_string = false;
    let mut escaped = false;
    for &b in bytes {
        if escaped {
            out.push(b);
            escaped = false;
        } else if in_string && b == b'\\' {
            out.push(b);
            escaped = true;
        } else if b == b'"' {
            out.push(b);
            in_string = !in_string;
        } else if in_string && b < 0x20 {
            match b {
                0x08 => out.extend_from_slice(b"\\b"),
                0x09 => out.extend_from_slice(b"\\t"),
                0x0A => out.extend_from_slice(b"\\n"),
                0x0C => out.extend_from_slice(b"\\f"),
                0x0D => out.extend_from_slice(b"\\r"),
                _ => {
                    out.extend_from_slice(b"\\u00");
                    out.push(hex(b >> 4));
                    out.push(hex(b & 0x0F));
                }
            }
        } else {
            out.push(b);
        }
    }
    out
}

/// One `host.http` call, copied out of Lua so it can run off the extension's
/// thread. `timeout` is a fixed real-time backstop: the callback's declared
/// timeout plus the grace, or the entry script's load bound plus the grace.
/// It does not follow the time still left on the clock. The scheduler, on
/// the injected clock, is what stops the callback.
pub(crate) struct HttpRequest {
    pub(crate) method: String,
    pub(crate) url: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Option<Vec<u8>>,
    pub(crate) timeout: Option<Duration>,
}

/// What a callback waits on when it yields to the host: the tag, a kind
/// string and the call's argument. The extension's thread answers each with
/// the [`Reply`] of the same name.
pub(crate) enum Request {
    /// `host.http`.
    Http(HttpRequest),
    /// `host.ask`: raise one of the closed interactions.
    Ask(contract::events::Interaction),
    /// `host.tool`: run a tool as an inner call of the running tool call.
    Tool(tool::ToolRequest),
    /// `host.tool_info`: what a script may read of the named tool.
    ToolInfo(String),
    /// `host.drive`: send one driver command from inside the session.
    Drive(DriveRequest),
    /// `host.exec`: run a program in its own process group.
    Exec(exec::ExecRequest),
    /// `host.model`: one model request through the session's routing.
    Model(contract::model::HostModelRequest),
    /// `host.delegate`: start a delegate job the session owns, keeping
    /// `run` under `handle` until the start answers.
    Delegate {
        /// The snapshotted spec as its argument map.
        arguments: Map<String, Value>,
        /// The chunk-local `run` handle this start answers.
        handle: u64,
        /// The per-call timeout the yield carried: `run` is judged from
        /// its stream item's push instant, not from the start.
        timeout: Duration,
    },
    /// `host.oauth.callback`: serve one request on this localhost port,
    /// answering only `path` when set.
    Callback { port: u16, path: Option<String> },
    /// `host.oauth.refresh`: take the lock on the provider's credential.
    Lock,
    /// `host.oauth.poll`: wait this long on the extension's clock.
    Sleep(Duration),
}

impl Request {
    pub(crate) fn waits_on_login(&self) -> bool {
        match self {
            Self::Callback { .. } | Self::Sleep(_) => true,
            Self::Http(_)
            | Self::Ask(_)
            | Self::Tool(_)
            | Self::ToolInfo(_)
            | Self::Drive(_)
            | Self::Model(_)
            | Self::Delegate { .. }
            | Self::Exec(_)
            | Self::Lock => false,
        }
    }
}

/// One `host.drive` call, copied out of Lua so the session's door can run
/// it: the driver command and its arguments as JSON.
pub(crate) struct DriveRequest {
    /// The driver command, such as `steer`.
    pub(crate) command: String,
    /// Its arguments.
    pub(crate) args: Map<String, Value>,
}

/// A `host.oauth.refresh` lock failure: a coded failure the refresh half
/// raises as the table, or an error in the calling code it raises as the
/// string (a command, hook or timer holds no provider credential).
pub(crate) enum LockError {
    Coded((contract::ErrorCode, String)),
    Arg(String),
}

/// A `host.tool` failure: a coded refusal of where the call came from,
/// raised as the `{ code, message }` table, or an error in the calling
/// code, raised as the string. Written next to [`LockError`], whose arms
/// resume the same way.
pub(crate) enum ToolError {
    Coded((contract::ErrorCode, String)),
    Arg(String),
}

/// The answer to a [`Request`]. A failure is its code and the message Lua raises.
pub(crate) enum Reply {
    Http(Result<(u16, Vec<u8>), (contract::ErrorCode, String)>),
    /// How a `host.ask` call was answered: the answer keys, or declined.
    Ask(contract::events::Answer),
    /// How a `host.drive` call was answered: its result, or the code and
    /// message `host.drive` raises.
    Drive(Result<Option<contract::events::CommandResult>, (contract::ErrorCode, String)>),
    /// How a `host.exec` run ended, or the code and message `host.exec` raises.
    Exec(Result<exec::Ran, (contract::ErrorCode, String)>),
    /// How a `host.tool` call ended: its outcome as the model would see
    /// it, or the [`ToolError`] the Lua half raises: a coded refusal as
    /// the table, an error in the calling code as the string.
    Tool(Result<Value, ToolError>),
    /// How a `host.model` call ended: its text, tokens and cost, or the
    /// code and message the callback raises as `{ code, message }`.
    Model(Result<contract::model::HostModelReply, (contract::ErrorCode, String)>),
    /// How a `host.delegate` call ended: the started job's id, or the
    /// code and message the callback raises as `{ code, message }`.
    Delegate(Result<contract::JobId, (contract::ErrorCode, String)>),
    /// The query parameters of the one request the callback served, or the
    /// code and message `host.oauth.callback` raises.
    Query(Result<Vec<(String, String)>, (contract::ErrorCode, String)>),
    Lock(Result<Holder, LockError>),
    Slept,
}

/// Reads a yield: its kind and argument. `timeout` is the real-time backstop
/// of an `http` request ([`HttpRequest`]): the declared timeout plus the
/// grace, fixed when the request is made, not the time still left on the
/// clock. `workspace` resolves an `exec` `cwd` as `host.fs` paths are, and
/// `cap` bounds each of its streams. None when the kind or argument is not
/// one the host yields.
pub(crate) fn request_from(
    kind: &str,
    arg: Option<&LuaValue>,
    timeout: Option<Duration>,
    workspace: &Path,
    cap: usize,
) -> mlua::Result<Option<Request>> {
    Ok(Some(match (kind, arg) {
        ("http", Some(LuaValue::Table(opts))) => Request::Http(http_request(opts, timeout)?),
        ("ask", Some(LuaValue::Table(asked))) => Request::Ask(ask_request(asked)?),
        ("tool", Some(LuaValue::Table(spec))) => Request::Tool(tool::request(spec)?),
        ("tool_info", Some(LuaValue::Table(spec))) => Request::ToolInfo(tool::info_request(spec)?),
        ("drive", Some(LuaValue::Table(spec))) => Request::Drive(drive_request(spec)?),
        ("exec", Some(LuaValue::Table(spec))) => Request::Exec(exec_request(spec, workspace, cap)?),
        ("model", Some(LuaValue::Table(spec))) => Request::Model(model::request(spec)?),
        ("delegate", Some(LuaValue::Table(spec))) => delegate::request(spec)?,
        ("callback", Some(LuaValue::Table(opts))) => Request::Callback {
            port: opts.get("port")?,
            path: opts.get("path")?,
        },
        ("lock", _) => Request::Lock,
        ("sleep", Some(LuaValue::Integer(seconds))) => Request::Sleep(Duration::from_secs(
            u64::try_from(*seconds).unwrap_or_default(),
        )),
        _ => return Ok(None),
    }))
}

/// Reads a `host.exec` spec: the program, its argument list and the working
/// directory, resolved against `workspace` as `host.fs` paths are (part 1's
/// `Fs::absolute`). Missing or `nil` arguments are none; any non-string
/// element raises.
fn exec_request(spec: &Table, workspace: &Path, cap: usize) -> mlua::Result<exec::ExecRequest> {
    let program: String = spec
        .get("program")
        .map_err(|_| mlua::Error::RuntimeError("host.exec: `program` must be a string".into()))?;
    let args_table: Table = spec.get("args").map_err(|_| {
        mlua::Error::RuntimeError("host.exec: every argument must be a string".into())
    })?;
    let mut args = Vec::new();
    for i in 1..=args_table.len().unwrap_or(0) {
        let arg: LuaValue = args_table.get(i)?;
        let LuaValue::String(s) = arg else {
            return Err(mlua::Error::RuntimeError(
                "host.exec: every argument must be a string".into(),
            ));
        };
        args.push(s.to_str()?.to_owned());
    }
    let cwd: Option<String> = spec.get("cwd")?;
    // `join` replaces the workspace when `cwd` is absolute.
    let cwd = match cwd {
        Some(cwd) => workspace.join(Path::new(&cwd)),
        None => workspace.to_path_buf(),
    };
    let table_of_strings =
        || mlua::Error::RuntimeError("host.exec: `env` must be a table of strings".into());
    let env: LuaValue = spec.get("env")?;
    let mut map = BTreeMap::new();
    if !matches!(env, LuaValue::Nil) {
        let LuaValue::Table(table) = env else {
            return Err(table_of_strings());
        };
        for pair in table.pairs::<LuaValue, LuaValue>() {
            let (name, value) = pair.map_err(|_| table_of_strings())?;
            let (LuaValue::String(name), LuaValue::String(value)) = (name, value) else {
                return Err(table_of_strings());
            };
            let name = name.to_str().map_err(|_| table_of_strings())?.to_owned();
            let value = value.to_str().map_err(|_| table_of_strings())?.to_owned();
            if name.is_empty() || name.contains('=') || name.contains('\0') {
                return Err(mlua::Error::RuntimeError(
                    "host.exec: `env` names must not be empty or contain `=` or NUL".into(),
                ));
            }
            if value.contains('\0') {
                return Err(mlua::Error::RuntimeError(
                    "host.exec: `env` values must not contain NUL".into(),
                ));
            }
            map.insert(name, value);
        }
    }
    Ok(exec::ExecRequest {
        program,
        args,
        cwd,
        env: map,
        // Missing or `nil` input is today's null stdin; a string, empty
        // or not, is piped to the child, then EOF.
        input: match spec.get::<LuaValue>("input")? {
            LuaValue::Nil => None,
            LuaValue::String(text) => Some(text.as_bytes().to_vec()),
            LuaValue::Boolean(_)
            | LuaValue::LightUserData(_)
            | LuaValue::Integer(_)
            | LuaValue::Number(_)
            | LuaValue::Table(_)
            | LuaValue::Function(_)
            | LuaValue::Thread(_)
            | LuaValue::UserData(_)
            | LuaValue::Error(_)
            | LuaValue::Other(_) => {
                return Err(mlua::Error::RuntimeError(
                    "host.exec: `input` must be a string".into(),
                ));
            }
        },
        cap,
        // In Fiber's process group, so terminal prompts still work and
        // Ctrl-C at the terminal still reaches the program as it does today.
        own_group: true,
        #[cfg(test)]
        test_events: None,
    })
}

/// Reads a `host.ask` yield: its `kind` and `spec`, checked again through
/// `interaction`. It cannot fail after the Lua half's `check` passed; an
/// `Err` is an error in the calling code, raised as the string.
fn ask_request(asked: &Table) -> mlua::Result<contract::events::Interaction> {
    let kind: String = asked.get("kind")?;
    let spec: LuaValue = asked.get("spec")?;
    let spec = to_json(&spec)?;
    match crate::lua::asks::interaction(&kind, &spec) {
        Ok(interaction) => Ok(interaction),
        Err(message) => Err(mlua::Error::RuntimeError(message)),
    }
}

/// Reads a `host.drive` spec: the driver command and its arguments as
/// JSON. The Lua half checked their shapes; an empty table reads as no
/// arguments, since an empty Lua table is an empty JSON array.
fn drive_request(spec: &Table) -> mlua::Result<DriveRequest> {
    let command: String = spec.get("command")?;
    let args: LuaValue = spec.get("args")?;
    let args = match to_json(&args)? {
        Value::Object(map) => map,
        Value::Array(items) if items.is_empty() => Map::new(),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Array(_) => {
            return Err(mlua::Error::RuntimeError(
                "host.drive: `args` must be a table".into(),
            ));
        }
    };
    Ok(DriveRequest { command, args })
}

fn http_request(opts: &Table, timeout: Option<Duration>) -> mlua::Result<HttpRequest> {
    let url: String = opts.get("url")?;
    let method = opts
        .get::<Option<String>>("method")?
        .unwrap_or_else(|| "GET".to_owned());
    let body: Option<LuaString> = opts.get("body")?;
    let mut headers = Vec::new();
    if let Some(table) = opts.get::<Option<Table>>("headers")? {
        for pair in table.pairs::<String, String>() {
            headers.push(pair?);
        }
    }
    Ok(HttpRequest {
        method,
        url,
        headers,
        body: body.map(|b| b.as_bytes().to_vec()),
        timeout,
    })
}

/// Runs `request`. A status other than 2xx is a reply, not an error. The
/// failure is the code and message `host.http` raises: a passed backstop
/// is `timeout`, a TLS handshake or certificate failure `tls_failed`, any
/// other transport failure `connection_failed`.
pub(crate) fn perform(
    request: &HttpRequest,
) -> Result<(u16, Vec<u8>), (contract::ErrorCode, String)> {
    execute(request, None)
}

/// As [`perform`], observed as one `http_request` line: the identity,
/// the purpose, which attempt (always 1: Lua makes no retry), the
/// body lengths and the send-to-headers and send-to-end milestones. A
/// response that never came leaves status and headers absent; a body read
/// that failed keeps the status, the headers and the bytes read so far.
/// A request that fails before the send emits nothing. A failed write is
/// silent and never changes the reply.
pub(crate) fn perform_observed(
    request: &HttpRequest,
    observation: HttpObservation,
) -> Result<(u16, Vec<u8>), (contract::ErrorCode, String)> {
    execute(request, Some(&observation))
}

/// The request identity and its purpose, paired so a provider purpose
/// cannot be assigned to an extension identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HttpAttribution {
    /// A provider function's request.
    Provider {
        /// The provider's registered name.
        provider: String,
        /// The provider function's purpose.
        purpose: ProviderPurpose,
    },
    /// A request outside a provider function.
    Extension {
        /// The extension's registered name.
        extension: String,
    },
}

/// What one observed Lua HTTP request records: its paired identity and
/// purpose, and where the line goes with what clock stamps it. Owned and
/// immutable: snapshotted before admission and carried to the worker, never
/// read from shared or mutable state. No URL, credential, body, header or
/// model is held.
pub(crate) struct HttpObservation {
    pub(crate) attribution: HttpAttribution,
    pub(crate) debug: Arc<dyn DebugLog>,
    pub(crate) clock: Arc<dyn Clock>,
}

/// A response body is read bounded, as `read_to_vec` bounds it: past this
/// many bytes the read fails and the bytes read so far are kept.
const BODY_CAP: u64 = 10 * 1024 * 1024;

/// One shared execution for [`perform`] and [`perform_observed`]: the same
/// request construction, backstop, bound, byte counts and error mapping on
/// both paths. The request and the agent are built before the send stamp;
/// a method, URI or header the build rejects returns before any stamp or
/// line. The send is stamped immediately before the run, the headers
/// immediately after a response arrives, and the end after the body has
/// finished, however it finished.
fn execute(
    request: &HttpRequest,
    observation: Option<&HttpObservation>,
) -> Result<(u16, Vec<u8>), (contract::ErrorCode, String)> {
    use contract::ErrorCode::{ConnectionFailed, Timeout, TlsFailed};
    // A passed backstop is `timeout`; a TLS handshake or certificate failure
    // is `tls_failed`; DNS, a refused or dropped connection, and an
    // unreadable body are `connection_failed`.
    let transport = |e: ureq::Error| {
        let code = if matches!(e, ureq::Error::Timeout(_)) {
            Timeout
        } else if net::tls_failed(&e) {
            TlsFailed
        } else {
            ConnectionFailed
        };
        (code, format!("host.http: {e}"))
    };
    let config = net::config()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(request.timeout)
        .build();
    let agent: Agent = config.into();
    let mut builder = ureq::http::Request::builder()
        .method(request.method.as_str())
        .uri(&request.url);
    for (name, value) in &request.headers {
        builder = builder.header(name, value);
    }
    let built = request.body.clone();
    // The build rejects a bad method, URI or header before the send:
    // that failure emits nothing and stamps nothing.
    let request_bytes = request.body.as_ref().map_or(0, |body| byte_len(body.len()));
    let (sent, outcome) = match built {
        Some(body) => {
            let send = builder
                .body(body)
                .map_err(|e| (ConnectionFailed, format!("host.http: {e}")))?;
            (observation.map(|o| o.clock.now()), agent.run(send))
        }
        None => {
            let send = builder
                .body(())
                .map_err(|e| (ConnectionFailed, format!("host.http: {e}")))?;
            (observation.map(|o| o.clock.now()), agent.run(send))
        }
    };
    let mut response = match outcome {
        Ok(response) => response,
        Err(e) => {
            // Validation the transport itself rejects before sending
            // emits nothing: the request never went out. A refused, DNS,
            // TLS or proxy failure after the run's entry still emits one
            // line, without status or headers and with zero response
            // bytes.
            if !matches!(e, ureq::Error::BadUri(_))
                && let (Some(o), Some(sent)) = (observation, sent)
            {
                let end = o.clock.now();
                write_request(o, None, request_bytes, 0, None, sent, end);
            }
            return Err(transport(e));
        }
    };
    let status = response.status().as_u16();
    let headers_at = observation.map(|o| o.clock.now());
    // The same bounded read `read_to_vec` does: it keeps the decoded
    // bytes each read returned, so a failed read keeps the status, the
    // headers and the bytes read before the failure.
    let mut bytes = Vec::new();
    let failed = std::io::Read::read_to_end(
        &mut response.body_mut().with_config().limit(BODY_CAP).reader(),
        &mut bytes,
    )
    .err();
    // The bytes actually returned by the reads, saturating rather than
    // wrapping past `u64::MAX`.
    let response_bytes = add_bytes(0, bytes.len());
    if let (Some(o), Some(sent)) = (observation, sent) {
        let end = o.clock.now();
        write_request(
            o,
            Some(status),
            request_bytes,
            response_bytes,
            headers_at.map(|at| ms_since(sent, at)),
            sent,
            end,
        );
    }
    match failed {
        // The I/O error converts back through ureq's own conversion,
        // so a cap the limit reader raised and a transport timeout map
        // exactly as `read_to_vec` maps them.
        Some(e) => Err(transport(ureq::Error::from(e))),
        None => Ok((status, bytes)),
    }
}

/// Writes the one `http_request` line for an observed Lua request:
/// the recorded identity and the eligible purpose, never a URL. A Lua
/// invocation makes no retry, so every line's attempt is 1.
#[allow(
    clippy::too_many_arguments,
    reason = "one line's fields, each stamped at its own milestone"
)]
fn write_request(
    observation: &HttpObservation,
    status: Option<u16>,
    request_bytes: u64,
    response_bytes: u64,
    headers_ms: Option<u64>,
    sent: std::time::Instant,
    end: std::time::Instant,
) {
    // Exactly one identity is set: the snapshot recorded a provider
    // purpose with the provider's name, or any other target with the
    // extension's name. The enum makes the match total: no silent
    // preference, no unwritten line.
    let mut line = match &observation.attribution {
        HttpAttribution::Extension { extension } => {
            DiagnosticRequest::for_extension(extension.clone())
        }
        HttpAttribution::Provider { provider, purpose } => {
            DiagnosticRequest::for_provider(provider.clone(), *purpose)
        }
    };
    line.status = status;
    line.request_bytes = request_bytes;
    line.response_bytes = response_bytes;
    line.headers_ms = headers_ms;
    line.total_ms = ms_since(sent, end);
    observation.debug.http_request(&line);
}

/// The body's length in bytes: lengths past `u64::MAX` saturate rather
/// than wrap.
pub(crate) fn byte_len(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX)
}

/// Adds read bytes to a running count, saturating rather than wrapping:
/// a body past `u64::MAX` is recorded as `u64::MAX`.
pub(crate) fn add_bytes(had: u64, got: usize) -> u64 {
    had.saturating_add(byte_len(got))
}

/// Whole milliseconds from `start` to `end`: truncated, saturating to
/// `u64::MAX`. A clock that runs backwards contributes zero: no panic
/// and no fabricated duration.
pub(crate) fn ms_since(start: std::time::Instant, end: std::time::Instant) -> u64 {
    support::duration::duration_ms(end.checked_duration_since(start).unwrap_or(Duration::ZERO))
}

pub(crate) const MEMORY_CAP_ERROR_KEY: &str = "fiber.memory_cap_error";
pub(crate) const MEMORY_CAP_ERROR: &str = "Lua memory cap exceeded";

/// Sets the VM's memory cap and registers the error string used if an
/// oversized tool outcome cannot be converted into Lua values.
pub(crate) fn install_memory_cap(
    lua: &Lua,
    memory_cap: usize,
    error_key: &str,
) -> mlua::Result<()> {
    lua.set_memory_limit(memory_cap)?;
    lua.set_named_registry_value(error_key, lua.create_string(MEMORY_CAP_ERROR)?)
}

/// The values `coroutine.yield` returns to the host call that yielded: its
/// result, or nil, the failure's code and its message, or nil and the
/// message of an error in the calling code. `clock` is what a held
/// credential's expiry is judged by.
pub(crate) fn resume_values(
    lua: &Lua,
    clock: &Arc<dyn Clock>,
    reply: Reply,
) -> mlua::Result<MultiValue> {
    let failed = |(code, message): (contract::ErrorCode, String)| -> mlua::Result<MultiValue> {
        Ok(MultiValue::from_vec(vec![
            LuaValue::Nil,
            LuaValue::String(lua.create_string(failure::code_name(&code))?),
            LuaValue::String(lua.create_string(message)?),
        ]))
    };
    match reply {
        Reply::Http(Ok((status, bytes))) => Ok(MultiValue::from_vec(vec![
            LuaValue::Integer(i64::from(status)),
            LuaValue::String(lua.create_string(bytes)?),
        ])),
        Reply::Http(Err(failed_with))
        | Reply::Drive(Err(failed_with))
        | Reply::Exec(Err(failed_with))
        | Reply::Model(Err(failed_with))
        | Reply::Delegate(Err(failed_with))
        | Reply::Query(Err(failed_with)) => failed(failed_with),
        Reply::Lock(Err(LockError::Coded(failed_with)))
        | Reply::Tool(Err(ToolError::Coded(failed_with))) => failed(failed_with),
        Reply::Lock(Err(LockError::Arg(message))) | Reply::Tool(Err(ToolError::Arg(message))) => {
            Ok(MultiValue::from_vec(vec![
                LuaValue::Nil,
                LuaValue::String(lua.create_string(message)?),
            ]))
        }
        // A `host.tool` outcome is one table; a coded refusal resumes as
        // nil, the code and the message, while an error in the calling
        // code resumes as nil with the string the Lua half raises.
        Reply::Tool(Ok(outcome)) => match to_lua(lua, &outcome) {
            Ok(value) => Ok(MultiValue::from_vec(vec![value])),
            // The oversized result may leave too little Lua memory to construct this error.
            Err(mlua::Error::MemoryError(_)) => {
                let message = lua.named_registry_value(MEMORY_CAP_ERROR_KEY)?;
                Ok(MultiValue::from_vec(vec![
                    LuaValue::Nil,
                    LuaValue::String(message),
                ]))
            }
            Err(error) => Err(error),
        },
        // A `host.model` answer is one table: its text and its usage,
        // whose `cost` is nil when the provider reported none and no price
        // applied.
        Reply::Delegate(Ok(id)) => delegate::resume(lua, Ok(id)),
        Reply::Model(Ok(answered)) => {
            let result = model::reply(lua, &answered.text, &answered.tokens, answered.cost)?;
            Ok(MultiValue::from_vec(vec![LuaValue::Table(result)]))
        }
        Reply::Query(Ok(pairs)) => {
            let table = lua.create_table()?;
            for (key, value) in pairs {
                table.raw_set(key, value)?;
            }
            Ok(MultiValue::from_vec(vec![LuaValue::Table(table)]))
        }
        Reply::Lock(Ok(holder)) => Ok(MultiValue::from_vec(vec![LuaValue::UserData(
            lua.create_userdata(oauth::Held::new(holder, Arc::clone(clock)))?,
        )])),
        // An ask's answer as a Lua table: the answer keys of
        // `interaction_resolved`, or `{ declined = true }`.
        Reply::Ask(answer) => {
            let json = serde_json::to_value(&answer)
                .map_err(|e| mlua::Error::RuntimeError(format!("host.ask: {e}")))?;
            Ok(MultiValue::from_vec(vec![to_lua(lua, &json)?]))
        }
        // `command_accepted` returns its `result` as a Lua table, or `true`
        // when it has none.
        Reply::Drive(Ok(None)) => Ok(MultiValue::from_vec(vec![LuaValue::Boolean(true)])),
        Reply::Drive(Ok(Some(result))) => {
            let json = serde_json::to_value(&result)
                .map_err(|e| mlua::Error::RuntimeError(format!("host.drive: {e}")))?;
            Ok(MultiValue::from_vec(vec![to_lua(lua, &json)?]))
        }
        Reply::Exec(Ok(ran)) => {
            let returned = lua.create_table()?;
            if let Some(code) = ran.exit_code {
                returned.set("exit_code", code)?;
            }
            if let Some(signal) = ran.signal {
                returned.set("signal", signal)?;
            }
            returned.set("stdout", lua.create_string(&ran.stdout)?)?;
            returned.set("stderr", lua.create_string(&ran.stderr)?)?;
            Ok(MultiValue::from_vec(vec![LuaValue::Table(returned)]))
        }
        Reply::Slept => Ok(MultiValue::from_vec(vec![LuaValue::Boolean(true)])),
    }
}

/// A Lua value as JSON. A table whose keys are exactly 1 to its length is an
/// array, an empty table is `[]`, and any other table is an object whose keys
/// are strings or numbers.
pub(crate) fn to_json(value: &LuaValue) -> mlua::Result<Value> {
    to_json_at(value, 0)
}

fn to_json_at(value: &LuaValue, depth: usize) -> mlua::Result<Value> {
    let fail = |why: String| mlua::Error::RuntimeError(format!("json: {why}"));
    Ok(match value {
        LuaValue::Nil => Value::Null,
        // `Value::NULL`, the null lightuserdata mlua's serde uses, is a JSON
        // null that occupies a table slot. Lua `nil` cannot: assigning it
        // deletes the key, so `[null]` would become `[]`.
        LuaValue::LightUserData(_) if value.is_null() => Value::Null,
        LuaValue::Boolean(b) => Value::Bool(*b),
        LuaValue::Integer(i) => Value::from(*i),
        LuaValue::Number(n) => Value::Number(
            Number::from_f64(*n).ok_or_else(|| fail(format!("{n} is not a JSON number")))?,
        ),
        LuaValue::String(s) => Value::String(s.to_str()?.to_owned()),
        LuaValue::Table(t) => {
            if depth >= MAX_DEPTH {
                return Err(fail(format!("a table nests deeper than {MAX_DEPTH}")));
            }
            let mut pairs = Vec::new();
            for pair in t.pairs::<LuaValue, LuaValue>() {
                let (key, item) = pair?;
                pairs.push((key, to_json_at(&item, depth + 1)?));
            }
            let n = pairs.len();
            let index = |key: &LuaValue| {
                key.as_integer()
                    .and_then(|i| usize::try_from(i).ok())
                    .filter(|i| (1..=n).contains(i))
            };
            if pairs.iter().all(|(key, _)| index(key).is_some()) {
                // n distinct keys, each in 1..=n: every slot is filled once.
                let mut list = vec![Value::Null; n];
                for (key, item) in pairs {
                    if let Some(slot) = index(&key).and_then(|i| list.get_mut(i - 1)) {
                        *slot = item;
                    }
                }
                Value::Array(list)
            } else {
                let mut map = Map::new();
                for (key, item) in pairs {
                    let key = if let LuaValue::String(s) = &key {
                        s.to_str()?.to_owned()
                    } else if let Some(i) = key.as_integer() {
                        i.to_string()
                    } else if let Some(n) = key.as_number() {
                        n.to_string()
                    } else {
                        return Err(fail(format!("a {} key", key.type_name())));
                    };
                    map.insert(key, item);
                }
                Value::Object(map)
            }
        }
        other @ (LuaValue::LightUserData(_)
        | LuaValue::Function(_)
        | LuaValue::Thread(_)
        | LuaValue::UserData(_)
        | LuaValue::Error(_)
        | LuaValue::Other(_)) => {
            return Err(fail(format!("a {} cannot be JSON", other.type_name())));
        }
    })
}

/// JSON as a Lua value. `null` is [`LuaValue::NULL`], so a slot in an array
/// or an object keeps the null.
pub(crate) fn to_lua(lua: &Lua, value: &Value) -> mlua::Result<LuaValue> {
    Ok(match value {
        Value::Null => LuaValue::NULL,
        Value::Bool(b) => LuaValue::Boolean(*b),
        Value::Number(n) => match n.as_i64() {
            Some(i) => LuaValue::Integer(i),
            None => LuaValue::Number(n.as_f64().unwrap_or(f64::NAN)),
        },
        Value::String(s) => LuaValue::String(lua.create_string(s)?),
        Value::Array(items) => {
            let table = lua.create_table()?;
            for (i, item) in items.iter().enumerate() {
                table.raw_set(i + 1, to_lua(lua, item)?)?;
            }
            LuaValue::Table(table)
        }
        Value::Object(map) => {
            let table = lua.create_table()?;
            for (key, item) in map {
                table.raw_set(key.as_str(), to_lua(lua, item)?)?;
            }
            LuaValue::Table(table)
        }
    })
}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
