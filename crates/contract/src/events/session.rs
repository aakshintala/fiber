//! Payloads of `docs/events.md`, "Process boundary" and "Session and turn".

use serde::{Deserialize, Serialize};

use crate::shapes::{ContentPart, Failure, Point, Process, Question, Sender, Usage, Worktree};
use crate::{ActionId, CommandId, JobId, RequestId, Seq, SessionId};

use super::context::Git;

/// `fiber_started`: the first line a process writes for a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FiberStarted {
    /// The Fiber version, such as `0.0.1`.
    pub version: String,
    /// `false` for a new session, `true` for a resumed one.
    pub resumed: bool,
    /// On a resume that rebuilt the session's worktree, the files earlier
    /// calls changed that the rebuilt worktree lacks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gone: Vec<String>,
}

/// `fiber_exited`: the last line a process writes for a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FiberExited {
    /// The process's exit code (`docs/invocation.md`, "Lifecycle").
    pub exit_code: i32,
    /// This process's model calls for the session, its delegates included
    /// (`docs/loop.md`, "Spending budget"); a cost that settles after exit is
    /// missing from it.
    pub usage: Usage,
    /// The final assistant message, when there is one.
    #[serde(flatten)]
    pub final_message: Option<FinalMessage>,
    /// Why the process failed (`docs/errors.md`, "What a caller gets").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Failure>,
    /// The pending approval or question the process exited on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspended_on: Option<RequestId>,
    /// Copied from the last `turn_completed`, when its turn ended on questions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions: Option<Vec<Question>>,
}

/// The final message `fiber_exited` points at and copies. The copy is output,
/// never a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinalMessage {
    /// The final assistant message's action.
    pub final_action_id: ActionId,
    /// That message's text.
    pub text: String,
}

/// `session_started`: the first line of every session's log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionStarted {
    /// The workspace root.
    pub workspace: String,
    /// The environment pairs supplied by the client, in received order.
    /// Values are plain text in the session log and must not contain secrets.
    #[serde(default)]
    pub env: Vec<String>,
    /// The accepted `-c` overrides, as plain strings in received order.
    /// Values are visible in the session log and must not contain secrets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overrides: Vec<String>,
    /// The environment variables the session runs commands with, without
    /// their values (`docs/invocation.md`, "A session's environment").
    pub variables: Variables,
    /// For a delegate, its parent (`docs/delegates.md`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<Parent>,
    /// For a fork, a rewind, or a workspace move, the point it continues
    /// from (`docs/events.md`, "Change workspace").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<Point>,
    /// For a rewind, what rides after the history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewind: Option<Rewind>,
    /// When the session runs in a worktree Fiber created for it: its path,
    /// branch, and repository (the git common directory, absolute). The path
    /// is also `workspace` (`docs/invocation.md`, "Isolation"). A session
    /// that continues a rewind, a fork, or a `start` `continues` records the same worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<Worktree>,
    /// True when a program drives the session (`docs/permissions.md`,
    /// "Supervised sessions"): fixed at `start`, kept across a resume.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supervised: bool,
}

impl SessionStarted {
    /// Builds a `session_started` event with its required fields set.
    #[must_use]
    pub fn new(workspace: String, variables: Variables) -> Self {
        Self {
            workspace,
            env: Vec::new(),
            overrides: Vec::new(),
            variables,
            parent: None,
            forked_from: None,
            rewind: None,
            worktree: None,
            supervised: false,
        }
    }
}

/// `workspace_identified`: the repository roots of the session's workspace,
/// written once after `session_started` from a background thread, never on
/// the startup path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceIdentified {
    /// The full lowercase hex ids of every root commit reachable from `HEAD`,
    /// sorted ascending, with no duplicates.
    pub root_commits: Vec<String>,
}

/// A session's environment variables, without their values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Variables {
    /// The `PATH`.
    pub path: String,
    /// The other variables' names, sorted.
    pub names: Vec<String>,
    /// Where the environment came from.
    pub source: VariablesSource,
}

impl Variables {
    /// `vars` as `session_started` records them: the `PATH` (lossy, "" when absent),
    /// the other names sorted (lossy), never a value.
    pub fn of(
        vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
        source: VariablesSource,
    ) -> Self {
        let mut path = String::new();
        let mut names = Vec::new();
        for (name, value) in vars {
            if name == "PATH" {
                path = value.to_string_lossy().into_owned();
            } else {
                names.push(name.to_string_lossy().into_owned());
            }
        }
        names.sort();
        Variables {
            path,
            names,
            source,
        }
    }
}

/// Where a session's environment came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VariablesSource {
    /// The hub's login-shell capture succeeded.
    LoginShell,
    /// The capture failed, or no hub started the session.
    Inherited,
}

/// A delegate's parent session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Parent {
    /// The parent session.
    pub session_id: SessionId,
    /// The delegate's `job_id` there.
    pub delegate_id: JobId,
}

/// What a rewound session's model receives after the history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rewind {
    /// The summary of the path after the point, when one was asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Fiber's note: files written, shell calls and jobs since the point.
    pub note: String,
}

/// `rewound`: the last line of a session that was rewound.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rewound {
    /// The session that continues this one.
    pub new_session_id: SessionId,
    /// The point.
    pub seq: Seq,
    /// The session whose log `seq` counts in, when it is not this one: a
    /// session on this session's `forked_from` chain (`docs/events.md`,
    /// "Rewind").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_session_id: Option<SessionId>,
    /// The old session's summary of the path after the point, when requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// `moved`: the last line of a session that moved workspace
/// (`docs/events.md`, "Change workspace"). It carries no `summary` and no
/// `from_session_id`: the child continues from the latest point as a rewind
/// does, with no summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Moved {
    /// The session that continues this one.
    pub new_session_id: SessionId,
    /// The last durable line before `moved`; the child's `forked_from.seq`
    /// is this value.
    pub seq: Seq,
    /// The resolved absolute workspace of the new session.
    pub workspace: String,
}

/// `turn_started`. Its envelope carries the new `turn_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnStarted {
    /// Everything that started the turn, in arrival order.
    pub input: Vec<InputItem>,
}

/// One thing that started a turn, keyed by `type`. The set is open: an item
/// this build does not know reads as [`InputItem::Unknown`], which a consumer
/// skips and never writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputItem {
    /// A message from a driver, an extension or another session.
    Message {
        /// The message.
        content: Vec<ContentPart>,
        /// Where it came from.
        #[serde(flatten)]
        sender: Sender,
        /// The workspace Git facts captured when a person message arrived.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        git: Option<PersonGit>,
        /// The extensions whose hooks changed it, in the order they ran.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        changed_by: Option<Vec<String>>,
    },
    /// A `shell_command` line since the last turn.
    ShellCommand {
        /// That line's `seq`.
        seq: Seq,
    },
    /// Jobs whose news started the turn.
    Jobs {
        /// The jobs.
        job_ids: Vec<JobId>,
    },
    /// A `compact` command sent between turns.
    Compaction {
        /// The command.
        command_id: CommandId,
    },
    /// A `rewind` command asking for a summary between turns.
    Rewind {
        /// The command.
        command_id: CommandId,
    },
    /// An item this build does not know.
    #[serde(other, skip_serializing)]
    Unknown,
}

/// Git facts shown to the reviewer with a person message. Values are captured
/// at arrival and replayed from the event rather than read from the current workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonGit {
    /// The checked-out branch, absent for detached HEAD or a failed probe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The upstream remote, or `origin` when no upstream exists and it is present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    /// Default branches: `origin/HEAD`, otherwise any local `main` and `master`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default: Vec<String>,
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    /// It completed.
    Completed,
    /// It was cancelled.
    Interrupted,
    /// It failed.
    Failed,
}

/// `turn_completed`: the turn is settled.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnCompleted {
    /// How it ended.
    pub outcome: TurnOutcome,
    /// On `failed` (`docs/errors.md`, "What ends a turn").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Failure>,
    /// When an `ask_user` call ended the turn for a driver that is a program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions: Option<Vec<Question>>,
}

/// `steering_applied`: a steering message a running turn received at a step
/// boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteeringApplied {
    /// The message as the turn received it.
    pub content: Vec<ContentPart>,
    /// Where it came from; the command is the `steer` or `message` that sent
    /// it.
    #[serde(flatten)]
    pub sender: Sender,
    /// The workspace Git facts captured when a person steer arrived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<PersonGit>,
    /// When a hook rewrote the message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_by: Option<Vec<String>>,
}

/// `steering_queue`: every steering message still queued. The latest wins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteeringQueue {
    /// The queued messages, oldest first; empty when the queue is.
    pub messages: Vec<QueuedMessage>,
}

/// One queued steering message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedMessage {
    /// The message.
    pub content: Vec<ContentPart>,
    /// Where it came from.
    #[serde(flatten)]
    pub sender: Sender,
}

/// `directory_added`: a folder the session accepted onto its boundary,
/// optionally inherited by a fresh delegate spawn (`docs/events.md`,
/// "`directory_added`").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryAdded {
    /// The added folder's resolved path.
    pub path: String,
    /// True when a fresh delegate inherited the folder at launch. It is
    /// listed in the opening instead of appended as a separate message.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inherited: bool,
}

/// `shell_command_started`: a command the person ran with `send` true,
/// written before it starts (`docs/events.md`, "`shell_command_started`").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellCommandStarted {
    /// The driver command's id: the key its deltas and its end carry.
    pub command_id: CommandId,
    /// The command as typed.
    pub command: String,
}

/// `shell_command_delta`: output a running driver command added since the
/// last delta (`docs/events.md`, "`shell_command_delta`").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellCommandDelta {
    /// The driver command's id.
    pub command_id: CommandId,
    /// Output added since the last delta: at most the newest 64 KiB.
    pub text: String,
}

/// `shell_command`: a command the person ran with `send` true.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellCommand {
    /// The driver command's id, pairing the end with its
    /// `shell_command_started`. Absent on a line written before the start
    /// line existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_id: Option<CommandId>,
    /// The command as typed.
    pub command: String,
    /// Its output, cut as a shell call's result is.
    pub output: String,
    /// The full output's path, when cut.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<String>,
    /// How it ended.
    pub process: Process,
}

/// Who named a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NamedBy {
    /// The `name` command, which pins the name.
    Person,
    /// The model's `name_session`.
    Model,
    /// Fiber's provisional name for a fork or rewind child; it does not pin.
    Fork,
}

/// `session_named`: the latest is the session's name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionNamed {
    /// The name; `null` when the person cleared theirs.
    #[serde(deserialize_with = "crate::shapes::nullable")]
    pub name: Option<String>,
    /// Who named it.
    pub by: NamedBy,
}

/// `clients`: written whenever a `full` connection attaches or leaves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clients {
    /// The `full` connections attached, the receiving client included.
    pub count: u32,
}

/// What the session is doing, keyed by `state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SessionState {
    /// A model reply is streaming.
    Streaming,
    /// A tool is running.
    Tool {
        /// The running tool's name.
        tool: String,
    },
    /// A model call is waiting to retry.
    Retrying,
    /// Waiting on a person.
    Waiting {
        /// The pending approval, question or offer.
        waiting: Waiting,
    },
    /// No turn is running, and jobs are.
    Jobs,
    /// Nothing is in flight.
    Idle,
}

/// What a session is waiting on a person for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitingKind {
    /// A permission request.
    Approval,
    /// An `ask_user` question.
    Question,
    /// A repository's offer of its code.
    Offer,
}

/// The pending approval, question or offer `session_status` names when `state` is
/// `waiting`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    /// The request a `reply` would name.
    pub request_id: RequestId,
    /// What it is waiting for.
    pub kind: WaitingKind,
    /// One line.
    pub summary: String,
}

/// `session_status`: the session's own summary of itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionStatus {
    /// The session's name, or its first prompt when it has none.
    pub name: String,
    /// Whether `name` came from `session_named`, rather than the first prompt.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub named: bool,
    /// The workspace path.
    pub workspace: String,
    /// The project's key (`docs/state.md`, "Projects").
    pub project: String,
    /// The project's identity path (`docs/state.md`, "Projects"), which
    /// names the project for a person; the key cannot be turned back into
    /// it. Absent from a session process that predates the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    /// On a delegate, the parent's `session_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<SessionId>,
    /// True when a program drives the session (`docs/permissions.md`,
    /// "Supervised sessions"): fixed at `start`, kept across a resume.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supervised: bool,
    /// The model reference in use.
    pub model: String,
    /// The thinking level in use, as on `preamble_built`; absent when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// What the session is doing, with the keys that state carries.
    #[serde(flatten)]
    pub state: SessionState,
    /// True once the session has accepted `close`; absent otherwise.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub closing: bool,
    /// When this state began, as `ts`.
    pub since: u64,
    /// With `streaming` or `retrying`: when the model last sent output for
    /// the current request, as `ts`; absent before its first output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_at: Option<u64>,
    /// With `tool`: when the running tool last wrote output, as `ts`;
    /// absent before its first output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_output_at: Option<u64>,
    /// When the session started, as `ts`.
    pub started: u64,
    /// When this process started, from its latest `fiber_started`, as `ts`.
    /// Absent from writers that predate the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_started: Option<u64>,
    /// Tool calls the session has made so far.
    pub calls: u64,
    /// How many tool calls in a row, ending with the latest, had the same
    /// name and the same arguments; absent when it is 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeats: Option<u64>,
    /// Turns the session has run so far, counted as the usage view counts them.
    /// The writer always sets this; clients draw no turn count when it is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turns: Option<u64>,
    /// The latest call's tool name and subject, after the first call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    /// Present in a git repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<Git>,
    /// After the first request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ContextFill>,
    /// After the first model request: when the session's prompt cache
    /// expires, as `ts`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_expires: Option<u64>,
    /// The session's spend so far, delegates included.
    pub spend: Usage,
    /// Delegates running.
    pub delegates: u32,
    /// Jobs running, delegates excluded.
    pub jobs: u32,
    /// The `full` connections attached, as the latest `clients` line counts them.
    pub clients: u32,
}

/// The context's size at the latest request, on `session_status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextFill {
    /// The context's size in tokens at the latest request that reported its
    /// input tokens.
    pub tokens: u64,
    /// The model's context window.
    pub window: u64,
}

/// `context_added`: text a hook added to the conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextAdded {
    /// The text.
    pub text: String,
    /// The hook's extension.
    pub extension: String,
    /// The hook point, such as `turn_start`.
    pub hook: String,
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
