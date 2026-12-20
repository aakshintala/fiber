//! Every event kind and its payload (`docs/events.md`, "Kinds").
//!
//! A line is read as an [`Envelope`], which any build can read, and its
//! payload as an [`Event`] when this build knows the kind.

mod action;
mod context;
mod delegate_finished;
mod fit;
mod host;
mod offer;
mod session;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub use action::{
    Anchor, Answer, ArgumentRepair, AskStep, AssistantMessageCompleted, CallStatus, Control,
    DecidedBy, Decision, Escalation, FileChange, FormAnswer, Grant, Interaction,
    InteractionRequested, InteractionResolved, MessageOutcome, PermissionRequested,
    PermissionResolved, Progress, RanBy, ReasoningCompleted, Repair, RepairFix, ResolvedBy,
    ReviewedCall, ReviewerRef, RuleOffer, RuleScope, SkillLoad, StandingRule, TextCompleted,
    TextDelta, ToolCallArgumentsDelta, ToolCallCompleted, ToolCallRequested, ToolCallStarted,
};
pub use context::{
    BackgroundTail, CacheLifetime, CompactionCompleted, CompactionStarted, CompactionTrigger,
    ContextNudged, DateChanged, Environment, ExtensionSectionSent, Git, InstructionFile,
    InstructionFileSent, InstructionReason, InstructionSent, KeptMessage, ModelChanged,
    ModelSettings, Note, Notice, OpeningMessage, Outcome, PreambleBuilt, PreambleReason,
    QuotaNoticed, QuotaRearmed, RetryScheduled, ReviewerKept, ReviewerUse, SentTool, SkillListed,
    SkillSent, SkillSource, SkillsChanged, SkillsResent, SwitchSource, ToolReplaced, UsageRecorded,
    group_notices, grouped_lead,
};
pub use delegate_finished::FINAL_MESSAGE;
pub use delegate_finished::branches_from_log as delegate_finished;
pub use host::{
    CallResult, CommandAccepted, CommandInfo, CommandRejected, CommandResult, CredentialLabels,
    DelegateFinished, DelegateStarted, ExtensionExec, ExtensionFailure, ExtensionLog,
    ExtensionMessage, ExtensionStateSet, ExtensionStateUnset, ExtensionUi, ExtensionsLoaded,
    FinishedWorktree, HookInfo, JobCompleted, JobDelta, JobKind, JobLine, JobStarted,
    JobsPendingNotified, LoadedExtension, McpServerFailed, McpServerLayer, McpServerReady,
    McpServerRow, McpServerState, OnFork, PendingReason, QuotaCredit, QuotaInfo, QuotaWindow,
    ReloadFailure, Reloaded, ReloadedServers, ServerFailure, SkillInfo, ToolInfo, ToolSource,
    ToolState, Ui,
};
/// The import answer's names and reasons, re-exported beside the other
/// acknowledgement payloads.
pub use host::{ImportedNames, LeftBehindEntry};
pub use offer::{
    OfferDecision, OfferedItem, OfferedKind, RepositoryCodeOffered, RepositoryCodeResolved,
};
pub use session::WorkspaceIdentified;
pub use session::{
    Clients, ContextAdded, ContextFill, DirectoryAdded, FiberExited, FiberStarted, FinalMessage,
    InputItem, Moved, NamedBy, Parent, PersonGit, QueuedMessage, Rewind, Rewound, SessionNamed,
    SessionStarted, SessionState, SessionStatus, ShellCommand, ShellCommandDelta,
    ShellCommandStarted, SteeringApplied, SteeringQueue, TurnCompleted, TurnOutcome, TurnStarted,
    Variables, VariablesSource, Waiting, WaitingKind,
};

use crate::{CommandId, Envelope, RequestId, SessionId};

/// Whether a kind's lines are durable, carrying `seq` and making up the log,
/// or ephemeral (`docs/events.md`, "Durable and ephemeral").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// A client that was not listening needs the line to know the session's
    /// true state.
    Durable,
    /// A later durable line makes the line obsolete.
    Ephemeral,
}

/// The payload of a kind whose payload is `{}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Empty {}

/// The event-kind section that a site acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    /// Process-boundary events.
    ProcessBoundary(ProcessBoundaryKind),
    /// Session and turn events.
    SessionAndTurn(SessionAndTurnKind),
    /// Action events.
    Actions(ActionKind),
    /// Approval events.
    Approval(ApprovalKind),
    /// Interaction events.
    Interactions(InteractionKind),
    /// Repository-code events.
    RepositoryCode(RepositoryCodeKind),
    /// Usage and notice events.
    UsageAndNotices(UsageAndNoticeKind),
    /// Preamble events.
    Preamble(PreambleKind),
    /// Opening-message events.
    OpeningMessage(OpeningMessageEventKind),
    /// Compaction events.
    Compaction(CompactionKind),
    /// MCP-server events.
    McpServers(McpServerKind),
    /// Extension events.
    Extensions(ExtensionKind),
    /// Job events.
    Jobs(section_kinds::JobKind),
    /// Command acknowledgements.
    CommandAcknowledgements(CommandAcknowledgement),
    /// A kind this build does not recognize.
    Unknown,
}

macro_rules! section_kind {
    ($name:ident { $($variant:ident),+ $(,)? }) => {
        #[doc = concat!("Kinds documented in the ", stringify!($name), " section.")]
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name {
            $(
                #[doc = concat!("The `", stringify!($variant), "` event kind.")]
                $variant,
            )+
        }
    };
}

section_kind!(ProcessBoundaryKind {
    FiberStarted,
    FiberExited
});
section_kind!(SessionAndTurnKind {
    SessionStarted,
    ReviewerDisabled,
    WorkspaceIdentified,
    Rewound,
    Moved,
    TurnStarted,
    StepStarted,
    TurnCompleted,
    SteeringApplied,
    SteeringQueue,
    ShellCommand,
    ShellCommandStarted,
    ShellCommandDelta,
    SessionNamed,
    Archived,
    DirectoryAdded,
    Clients,
    SessionStatus,
    ContextAdded
});
section_kind!(ActionKind {
    AssistantMessageStarted,
    AssistantMessageDelta,
    AssistantMessageCompleted,
    TextCompleted,
    ToolCallArgumentsDelta,
    ReasoningStarted,
    ReasoningDelta,
    ReasoningCompleted,
    ToolCallRequested,
    ToolCallStarted,
    ToolCallDelta,
    ToolCallCompleted
});
section_kind!(ApprovalKind {
    PermissionRequested,
    PermissionResolved
});
section_kind!(InteractionKind {
    InteractionRequested,
    InteractionResolved
});
section_kind!(RepositoryCodeKind {
    RepositoryCodeOffered,
    RepositoryCodeResolved
});
section_kind!(UsageAndNoticeKind {
    UsageRecorded,
    QuotaNoticed,
    QuotaRearmed,
    RetryScheduled,
    Notice
});
section_kind!(PreambleKind {
    PreambleBuilt,
    ModelChanged
});
section_kind!(OpeningMessageEventKind {
    OpeningMessage,
    InstructionFile,
    DateChanged,
    SkillsChanged,
    SkillsResent
});
section_kind!(CompactionKind {
    CompactionStarted,
    CompactionCompleted,
    ContextNudged,
    ReviewerKept
});
section_kind!(McpServerKind {
    McpServerFailed,
    McpServerReady,
    Reloaded
});
section_kind!(ExtensionKind {
    ExtensionsLoaded,
    ExtensionStateSet,
    ExtensionStateUnset,
    ExtensionUi,
    ExtensionMessage,
    ExtensionLog,
    ExtensionExec,
    ExtensionHello,
    ExtensionRequest
});
/// Section-local enums whose names overlap with event payload types.
pub mod section_kinds {
    /// Job events documented in `docs/events.md`, “Jobs”.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum JobKind {
        /// A job started.
        JobStarted,
        /// A delegate started.
        DelegateStarted,
        /// A job emitted progress.
        JobDelta,
        /// A job emitted a line.
        JobLine,
        /// A delegate finished.
        DelegateFinished,
        /// A job completed.
        JobCompleted,
        /// Jobs are pending.
        JobsPendingNotified,
        /// A keeper started.
        KeeperStarted,
        /// A keeper bound.
        KeeperBound,
    }
}
section_kind!(CommandAcknowledgement {
    CommandAccepted,
    CommandRejected
});

macro_rules! section_value {
    (ProcessBoundary($kind:ident)) => {
        Section::ProcessBoundary(ProcessBoundaryKind::$kind)
    };
    (SessionAndTurn($kind:ident)) => {
        Section::SessionAndTurn(SessionAndTurnKind::$kind)
    };
    (Actions($kind:ident)) => {
        Section::Actions(ActionKind::$kind)
    };
    (Approval($kind:ident)) => {
        Section::Approval(ApprovalKind::$kind)
    };
    (Interactions($kind:ident)) => {
        Section::Interactions(InteractionKind::$kind)
    };
    (RepositoryCode($kind:ident)) => {
        Section::RepositoryCode(RepositoryCodeKind::$kind)
    };
    (UsageAndNotices($kind:ident)) => {
        Section::UsageAndNotices(UsageAndNoticeKind::$kind)
    };
    (Preamble($kind:ident)) => {
        Section::Preamble(PreambleKind::$kind)
    };
    (OpeningMessage($kind:ident)) => {
        Section::OpeningMessage(OpeningMessageEventKind::$kind)
    };
    (Compaction($kind:ident)) => {
        Section::Compaction(CompactionKind::$kind)
    };
    (McpServers($kind:ident)) => {
        Section::McpServers(McpServerKind::$kind)
    };
    (Extensions($kind:ident)) => {
        Section::Extensions(ExtensionKind::$kind)
    };
    (Jobs($kind:ident)) => {
        Section::Jobs(section_kinds::JobKind::$kind)
    };
    (CommandAcknowledgements($kind:ident)) => {
        Section::CommandAcknowledgements(CommandAcknowledgement::$kind)
    };
}

/// Declares [`Event`] and [`EventKind`] from one row per kind: the variant,
/// its payload type, the kind's name, class, section and section-local kind.
macro_rules! kinds {
    ($($variant:ident($payload:ty) = $name:literal, $class:ident, $section:ident($local:ident);)+) => {
        /// A known event kind, or an unrecognized name kept for tolerant readers.
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub enum EventKind {
            $(
                #[doc = concat!("The `", $name, "` event kind.")]
                $variant,
            )+
            /// A kind this build does not recognize, kept exactly as read.
            Unknown(String),
        }

        impl EventKind {
            /// Parses a kind name without reading its payload.
            ///
            /// Names in the event table become their corresponding variant;
            /// every other name is retained in [`EventKind::Unknown`].
            pub fn from_name(name: &str) -> Self {
                match name {
                    $($name => Self::$variant,)+
                    name => Self::Unknown(name.to_owned()),
                }
            }

            /// Classifies the kind by its documented event section.
            pub fn section(&self) -> Section {
                match self {
                    $(Self::$variant => section_value!($section($local)),)+
                    Self::Unknown(_) => Section::Unknown,
                }
            }

            /// Returns the original envelope name for this kind.
            pub fn name(&self) -> &str {
                match self {
                    $(Self::$variant => $name,)+
                    Self::Unknown(name) => name,
                }
            }
        }

        /// One event, by kind, with its payload. It serializes as its payload
        /// alone.
        #[derive(Debug, Clone, PartialEq, Serialize)]
        #[serde(untagged)]
        pub enum Event {
            $(
                #[doc = concat!("`", $name, "`.")]
                $variant($payload),
            )+
        }

        impl Event {
            /// The kind's name, as the envelope's `kind` carries it.
            pub fn kind(&self) -> &'static str {
                match self {
                    $(Self::$variant(_) => $name,)+
                }
            }

            /// Whether the kind is durable or ephemeral.
            pub fn class(&self) -> Class {
                match self {
                    $(Self::$variant(_) => Class::$class,)+
                }
            }

            /// Reads a line's payload. A kind this build does not know is
            /// `Ok(None)`, for the reader to skip; keys it does not know are
            /// ignored (`docs/events.md`, "Versioning").
            pub fn from_envelope(line: &Envelope) -> Result<Option<Self>, serde_json::Error> {
                Ok(Some(match line.kind() {
                    $(EventKind::$variant => Self::$variant(<$payload>::deserialize(&line.payload)?),)+
                    EventKind::Unknown(_) => return Ok(None),
                }))
            }
        }

        #[cfg(test)]
        const KINDS: &[(&str, Class, Section)] = &[$(($name, Class::$class, section_value!($section($local))),)+];
    };
}

impl Event {
    /// The payload, as the envelope's `payload` carries it, its keys sorted.
    pub fn payload(&self) -> Result<Map<String, Value>, serde_json::Error> {
        serde_json::from_value(serde_json::to_value(self)?)
    }
}

/// `extension_hello`: the first line Fiber sends a process extension, with
/// the session's identity, why it started, its workspace, the extension's
/// data directories and its folded state. Sent again after a restart, with
/// the state as it stands in the session. A provider call outside a
/// session omits the session's id and carries reason `call`
/// (`docs/events.md`, `extension_hello`). The two runs are distinct
/// variants, so a sessionless hello cannot carry a session id and a
/// session hello cannot carry reason `call`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ExtensionHello {
    /// A session's hello: the session's id and why it started.
    Session(SessionHello),
    /// A provider call outside a session: no session id, reason `call`.
    Call(CallHello),
}

/// A session's `extension_hello` payload: the session's id, why it
/// started, its workspace, the extension's data directories and its
/// folded state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionHello {
    /// The session's id.
    pub session_id: SessionId,
    /// Why the session started.
    pub reason: SessionReason,
    /// The workspace root.
    pub workspace: String,
    /// The paths `host.data_dir` returns.
    pub data_dirs: ExtensionDataDirs,
    /// The extension's folded state, as `state.get` reads it.
    pub state: Map<String, Value>,
}

/// A sessionless `extension_hello` payload: reason `call`, the CLI
/// working directory, the real data directories and empty state, with
/// no session id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallHello {
    /// Why the run started: always `call` outside a session.
    pub reason: CallReason,
    /// The workspace root.
    pub workspace: String,
    /// The paths `host.data_dir` returns.
    pub data_dirs: ExtensionDataDirs,
    /// The extension's folded state, as `state.get` reads it: always
    /// empty outside a session.
    pub state: Map<String, Value>,
}

/// Why a session started, as a session `extension_hello` carries it: a
/// closed set. `call` is not here: a provider call outside a session
/// carries no session and uses [`ExtensionHello::Call`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionReason {
    /// A new session.
    New,
    /// A resumed session.
    Resume,
    /// A fork.
    Fork,
    /// A rewind.
    Rewind,
    /// A compaction.
    Compaction,
}

impl TryFrom<ExtensionReason> for SessionReason {
    type Error = ExtensionReason;

    /// Reads a session-start reason: every session start carries one of
    /// these. `call` never starts a session, so it reads back as the
    /// input it cannot narrow.
    fn try_from(reason: ExtensionReason) -> Result<Self, ExtensionReason> {
        match reason {
            ExtensionReason::New => Ok(Self::New),
            ExtensionReason::Resume => Ok(Self::Resume),
            ExtensionReason::Fork => Ok(Self::Fork),
            ExtensionReason::Rewind => Ok(Self::Rewind),
            ExtensionReason::Compaction => Ok(Self::Compaction),
            ExtensionReason::Call => Err(reason),
        }
    }
}

/// Why a sessionless run started, as a call `extension_hello` carries
/// it: only `call`, which never carries a session id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallReason {
    /// A provider call outside a session.
    #[serde(rename = "call")]
    Call,
}

/// Why a session started, as `extension_hello` carries it: a closed set.
/// Session starts narrow this to [`SessionReason`]; `call` runs as
/// [`ExtensionHello::Call`] with no session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionReason {
    /// A new session.
    New,
    /// A resumed session.
    Resume,
    /// A fork.
    Fork,
    /// A rewind.
    Rewind,
    /// A compaction.
    Compaction,
    /// A provider call outside a session.
    Call,
}

/// The paths `host.data_dir` returns, as `extension_hello` carries them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionDataDirs {
    /// The machine data directory.
    pub machine: String,
    /// The project data directory.
    pub project: String,
}

/// `extension_request`: one callback Fiber asks a process extension to run,
/// answered with a driver `reply` naming its `request_id`
/// (`docs/events.md`, `extension_request`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionRequest {
    /// The request the extension answers.
    pub request_id: RequestId,
    /// The registering `call` command's id.
    pub registration: CommandId,
    /// The function's key, or its 1-based position as a string for a
    /// positional argument.
    pub key: String,
    /// The arguments the Lua function receives, as a JSON array.
    pub args: Vec<Value>,
}

kinds! {
    FiberStarted(FiberStarted) = "fiber_started", Durable, ProcessBoundary(FiberStarted);
    FiberExited(FiberExited) = "fiber_exited", Durable, ProcessBoundary(FiberExited);
    SessionStarted(SessionStarted) = "session_started", Durable, SessionAndTurn(SessionStarted);
    ReviewerDisabled(Empty) = "reviewer_disabled", Durable, SessionAndTurn(ReviewerDisabled);
    WorkspaceIdentified(WorkspaceIdentified) = "workspace_identified", Durable, SessionAndTurn(WorkspaceIdentified);
    Rewound(Rewound) = "rewound", Durable, SessionAndTurn(Rewound);
    Moved(Moved) = "moved", Durable, SessionAndTurn(Moved);
    TurnStarted(TurnStarted) = "turn_started", Durable, SessionAndTurn(TurnStarted);
    StepStarted(Empty) = "step_started", Durable, SessionAndTurn(StepStarted);
    TurnCompleted(TurnCompleted) = "turn_completed", Durable, SessionAndTurn(TurnCompleted);
    SteeringApplied(SteeringApplied) = "steering_applied", Durable, SessionAndTurn(SteeringApplied);
    SteeringQueue(SteeringQueue) = "steering_queue", Ephemeral, SessionAndTurn(SteeringQueue);
    ShellCommand(ShellCommand) = "shell_command", Durable, SessionAndTurn(ShellCommand);
    ShellCommandStarted(ShellCommandStarted) = "shell_command_started", Durable, SessionAndTurn(ShellCommandStarted);
    ShellCommandDelta(ShellCommandDelta) = "shell_command_delta", Ephemeral, SessionAndTurn(ShellCommandDelta);
    DirectoryAdded(DirectoryAdded) = "directory_added", Durable, SessionAndTurn(DirectoryAdded);
    SessionNamed(SessionNamed) = "session_named", Durable, SessionAndTurn(SessionNamed);
    Archived(Empty) = "archived", Durable, SessionAndTurn(Archived);
    Clients(Clients) = "clients", Ephemeral, SessionAndTurn(Clients);
    SessionStatus(SessionStatus) = "session_status", Ephemeral, SessionAndTurn(SessionStatus);
    ContextAdded(ContextAdded) = "context_added", Durable, SessionAndTurn(ContextAdded);
    AssistantMessageStarted(Empty) = "assistant_message_started", Durable, Actions(AssistantMessageStarted);
    AssistantMessageDelta(TextDelta) = "assistant_message_delta", Ephemeral, Actions(AssistantMessageDelta);
    AssistantMessageCompleted(AssistantMessageCompleted) = "assistant_message_completed", Durable, Actions(AssistantMessageCompleted);
    TextCompleted(TextCompleted) = "text_completed", Durable, Actions(TextCompleted);
    ToolCallArgumentsDelta(ToolCallArgumentsDelta) = "tool_call_arguments_delta", Ephemeral, Actions(ToolCallArgumentsDelta);
    ReasoningStarted(Empty) = "reasoning_started", Durable, Actions(ReasoningStarted);
    ReasoningDelta(TextDelta) = "reasoning_delta", Ephemeral, Actions(ReasoningDelta);
    ReasoningCompleted(ReasoningCompleted) = "reasoning_completed", Durable, Actions(ReasoningCompleted);
    ToolCallRequested(ToolCallRequested) = "tool_call_requested", Durable, Actions(ToolCallRequested);
    ToolCallStarted(ToolCallStarted) = "tool_call_started", Durable, Actions(ToolCallStarted);
    ToolCallDelta(Progress) = "tool_call_delta", Ephemeral, Actions(ToolCallDelta);
    ToolCallCompleted(ToolCallCompleted) = "tool_call_completed", Durable, Actions(ToolCallCompleted);
    PermissionRequested(PermissionRequested) = "permission_requested", Durable, Approval(PermissionRequested);
    PermissionResolved(PermissionResolved) = "permission_resolved", Durable, Approval(PermissionResolved);
    InteractionRequested(InteractionRequested) = "interaction_requested", Durable, Interactions(InteractionRequested);
    InteractionResolved(InteractionResolved) = "interaction_resolved", Durable, Interactions(InteractionResolved);
    RepositoryCodeOffered(RepositoryCodeOffered) = "repository_code_offered", Durable, RepositoryCode(RepositoryCodeOffered);
    RepositoryCodeResolved(RepositoryCodeResolved) = "repository_code_resolved", Durable, RepositoryCode(RepositoryCodeResolved);
    UsageRecorded(UsageRecorded) = "usage_recorded", Durable, UsageAndNotices(UsageRecorded);
    QuotaNoticed(QuotaNoticed) = "quota_noticed", Durable, UsageAndNotices(QuotaNoticed);
    QuotaRearmed(QuotaRearmed) = "quota_rearmed", Durable, UsageAndNotices(QuotaRearmed);
    RetryScheduled(RetryScheduled) = "retry_scheduled", Ephemeral, UsageAndNotices(RetryScheduled);
    Notice(Notice) = "notice", Ephemeral, UsageAndNotices(Notice);
    PreambleBuilt(PreambleBuilt) = "preamble_built", Durable, Preamble(PreambleBuilt);
    ModelChanged(ModelChanged) = "model_changed", Durable, Preamble(ModelChanged);
    OpeningMessage(OpeningMessage) = "opening_message", Durable, OpeningMessage(OpeningMessage);
    InstructionFile(InstructionFile) = "instruction_file", Durable, OpeningMessage(InstructionFile);
    DateChanged(DateChanged) = "date_changed", Durable, OpeningMessage(DateChanged);
    SkillsChanged(SkillsChanged) = "skills_changed", Durable, OpeningMessage(SkillsChanged);
    CompactionStarted(CompactionStarted) = "compaction_started", Durable, Compaction(CompactionStarted);
    CompactionCompleted(CompactionCompleted) = "compaction_completed", Durable, Compaction(CompactionCompleted);
    SkillsResent(SkillsResent) = "skills_resent", Durable, OpeningMessage(SkillsResent);
    ContextNudged(ContextNudged) = "context_nudged", Durable, Compaction(ContextNudged);
    ReviewerKept(ReviewerKept) = "reviewer_kept", Durable, Compaction(ReviewerKept);
    McpServerFailed(McpServerFailed) = "mcp_server_failed", Durable, McpServers(McpServerFailed);
    McpServerReady(McpServerReady) = "mcp_server_ready", Durable, McpServers(McpServerReady);
    Reloaded(Reloaded) = "reloaded", Durable, McpServers(Reloaded);
    ExtensionsLoaded(ExtensionsLoaded) = "extensions_loaded", Durable, Extensions(ExtensionsLoaded);
    ExtensionStateSet(ExtensionStateSet) = "extension_state_set", Durable, Extensions(ExtensionStateSet);
    ExtensionStateUnset(ExtensionStateUnset) = "extension_state_unset", Durable, Extensions(ExtensionStateUnset);
    ExtensionUi(ExtensionUi) = "extension_ui", Ephemeral, Extensions(ExtensionUi);
    ExtensionMessage(ExtensionMessage) = "extension_message", Ephemeral, Extensions(ExtensionMessage);
    ExtensionLog(ExtensionLog) = "extension_log", Ephemeral, Extensions(ExtensionLog);
    ExtensionExec(ExtensionExec) = "extension_exec", Durable, Extensions(ExtensionExec);
    ExtensionHello(ExtensionHello) = "extension_hello", Ephemeral, Extensions(ExtensionHello);
    ExtensionRequest(ExtensionRequest) = "extension_request", Ephemeral, Extensions(ExtensionRequest);
    JobStarted(JobStarted) = "job_started", Durable, Jobs(JobStarted);
    DelegateStarted(DelegateStarted) = "delegate_started", Durable, Jobs(DelegateStarted);
    JobDelta(JobDelta) = "job_delta", Ephemeral, Jobs(JobDelta);
    JobLine(JobLine) = "job_line", Durable, Jobs(JobLine);
    DelegateFinished(DelegateFinished) = "delegate_finished", Durable, Jobs(DelegateFinished);
    JobCompleted(JobCompleted) = "job_completed", Durable, Jobs(JobCompleted);
    JobsPendingNotified(JobsPendingNotified) = "jobs_pending_notified", Durable, Jobs(JobsPendingNotified);
    KeeperStarted(Empty) = "keeper_started", Durable, Jobs(KeeperStarted);
    KeeperBound(Empty) = "keeper_bound", Durable, Jobs(KeeperBound);
    CommandAccepted(CommandAccepted) = "command_accepted", Ephemeral, CommandAcknowledgements(CommandAccepted);
    CommandRejected(CommandRejected) = "command_rejected", Ephemeral, CommandAcknowledgements(CommandRejected);
}

#[cfg(test)]
#[path = "events_tests.rs"]
mod tests;
