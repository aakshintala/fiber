//! Payloads of `docs/events.md`, "Usage and notices", "Preamble", "Opening
//! message" and "Compaction".

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::shapes::{Failure, Tokens};
use crate::{ActionId, ErrorCode, GenerationId, SessionId};

/// `usage_recorded`: one per model call, whatever started it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRecorded {
    /// The provider's id for the generation, or an id Fiber mints, starting
    /// `fiber-`, when the provider named none.
    pub generation_id: GenerationId,
    /// The model reference, `provider/model`.
    pub model: String,
    /// The call's tokens.
    pub tokens: Tokens,
    /// The size in bytes of the input Fiber sent: system prompt, tool
    /// definitions and messages, as serialised for the provider, with the
    /// request's settings.
    pub input_bytes: u64,
    /// `true` when the input carried, or tried to carry, an image or a PDF
    /// part; absent means none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_media: Option<bool>,
    /// Hosted web searches, where the provider reports them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_searches: Option<u64>,
    /// In US dollars: the vendor's own figure where it reports one, otherwise
    /// the model's declared prices applied to `tokens`; `null` when neither
    /// exists, and for an id Fiber minted.
    #[serde(deserialize_with = "crate::shapes::nullable")]
    pub cost: Option<f64>,
    /// `true` when a subscription login covered the call, so `cost` is an
    /// API-price estimate, not money billed. Absent means billed per token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<bool>,
    /// The extension whose `host.model` made the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<String>,
    /// On a copy, the session whose call it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_session_id: Option<SessionId>,
    /// `true` on a cache-warming refresh (`docs/prompt-cache.md`,
    /// "Warming while idle"); absent on every other call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warming: Option<bool>,
    /// What the reviewer was doing on a call the reviewer made; absent on
    /// every other call (`docs/permissions.md`, "At a compaction").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<ReviewerUse>,
}

/// What a reviewer's call was for (`docs/events.md`, `usage_recorded`).
/// One variant per request: a stage names the call it reviewed, and the
/// compaction selection names none, so no combination can contradict itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "purpose")]
pub enum ReviewerUse {
    /// The first review stage.
    #[serde(rename = "stage_1")]
    Stage1 {
        /// The tool call under review.
        action_id: ActionId,
    },
    /// The second review stage.
    #[serde(rename = "stage_2")]
    Stage2 {
        /// The tool call under review.
        action_id: ActionId,
    },
    /// The compaction selection, which reviews no call.
    #[serde(rename = "compaction")]
    Compaction,
}

/// `quota_noticed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaNoticed {
    /// The provider's name.
    pub provider: String,
    /// The credential label whose quota crossed.
    pub credential: String,
    /// The window's name, as the provider reports it.
    pub window: String,
    /// The percent used when the notice was given.
    pub percent_used: f64,
    /// When the window resets, where the provider reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<u64>,
    /// The threshold it crossed, `quota.notice_at`.
    pub notice_at: f64,
}

/// `quota_rearmed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaRearmed {
    /// The provider's name.
    pub provider: String,
    /// The credential label whose quota re-armed.
    pub credential: String,
    /// The window's name, or `credit` for a credit.
    pub window: String,
    /// The percent used at the reading below the threshold.
    pub percent_used: f64,
    /// The threshold, `quota.notice_at`.
    pub notice_at: f64,
}

/// `retry_scheduled`. The envelope's `action_id` is the failed assistant
/// message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryScheduled {
    /// The failed call's `error.code`.
    pub code: ErrorCode,
    /// The attempt about to be made.
    pub attempt: u32,
    /// The last attempt the retry policy allows, 1 + `retry.attempts`.
    pub last_attempt: u32,
    /// The wait before it.
    pub delay_ms: u64,
}

/// `notice`: a failure outside any action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    /// An open set; a consumer shows the message for an unknown code.
    pub code: ErrorCode,
    /// Fiber's own sentence.
    pub message: String,
    /// The extension it concerns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<String>,
}

/// Groups one pass's notices by code, so no emitter floods one pass with
/// one row per item (`docs/errors.md`, "Registry"): one notice per code in
/// first-seen code order, each item kept in order. A code seen once passes
/// through unchanged, without calling `lead`; a code seen more than once
/// becomes one notice whose message is `lead`'s sentence for the group's
/// first notice and count, followed by one `- ` line per item in order,
/// each keeping its own extension attribution. The grouped notice keeps
/// `extension` only when every item names the same one, and omits it
/// otherwise, so a group across extensions names none.
#[must_use]
pub fn group_notices(notices: Vec<Notice>, lead: impl Fn(&Notice, usize) -> String) -> Vec<Notice> {
    // Each code's first notice beside the rest it grouped, in first-seen
    // code order; a group is never empty, so no arm handles none.
    let mut groups: Vec<(ErrorCode, Notice, Vec<Notice>)> = Vec::new();
    for notice in notices {
        match groups.iter_mut().find(|(code, _, _)| *code == notice.code) {
            Some((_, _, rest)) => rest.push(notice),
            None => groups.push((notice.code.clone(), notice, Vec::new())),
        }
    }
    groups
        .into_iter()
        .map(|(_, first, rest)| {
            if rest.is_empty() {
                return first;
            }
            let all = std::iter::once(&first).chain(rest.iter());
            let count = rest.len() + 1;
            let extension = first.extension.clone().filter(|name| {
                all.clone()
                    .all(|item| item.extension.as_ref() == Some(name))
            });
            let mut message = lead(&first, count);
            for item in std::iter::once(&first).chain(rest.iter()) {
                message.push_str("\n- ");
                message.push_str(&item.message);
                if let Some(name) = &item.extension {
                    message.push_str(&format!(" (extension `{name}`)"));
                }
            }
            Notice {
                code: first.code.clone(),
                message,
                extension,
            }
        })
        .collect()
}

/// What the default [`group_notices`] lead counts for the codes one pass
/// raises in bulk: the plural the lead sentence names.
const BULK_LEADS: &[(ErrorCode, &str)] = &[
    (
        ErrorCode::SkillDirIgnored,
        "skill directories are no longer read",
    ),
    (ErrorCode::SkillShadowed, "skills are shadowed"),
    (ErrorCode::ExtensionShadowed, "extensions are shadowed"),
    (ErrorCode::SkillInvalid, "skills are invalid"),
    (ErrorCode::IoFailed, "I/O failures"),
    (ErrorCode::CommandConflict, "command conflicts"),
    (ErrorCode::HookFailed, "hooks failed"),
    (ErrorCode::ModelUnconfigured, "models are unconfigured"),
];

/// The default lead for a group: a count of what was raised, named for a
/// bulk code and by its code otherwise. It repeats no item's message, since
/// the list under it names each one. Only groups of more than one item reach
/// it; singletons pass through unchanged.
#[must_use]
pub fn grouped_lead(first: &Notice, count: usize) -> String {
    if let Some((_, plural)) = BULK_LEADS.iter().find(|(code, _)| *code == first.code) {
        return format!("{count} {plural}:");
    }
    let code = serde_json::to_value(&first.code)
        .ok()
        .and_then(|code| code.as_str().map(str::to_owned))
        .unwrap_or_else(|| "notice".to_owned());
    format!("{count} `{code}` notices:")
}

/// Why a preamble was built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreambleReason {
    /// A new session.
    Start,
    /// A resumed session.
    Resume,
    /// A reload.
    Reload,
    /// A model switch.
    Switch,
    /// A session sandbox toggle that changed the setting.
    Sandbox,
}

/// A prompt cache lifetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CacheLifetime {
    /// Five minutes.
    #[serde(rename = "5m")]
    FiveMinutes,
    /// One hour.
    #[serde(rename = "1h")]
    OneHour,
}

/// One tool as a preamble sent it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentTool {
    /// The tool's name.
    pub name: String,
    /// `builtin`, or the extension or MCP server that registered it.
    pub registered_by: String,
    /// Whether its definition was deferred.
    pub deferred: bool,
    /// The definition in the protocol's own shape.
    pub definition: Map<String, Value>,
}

/// `preamble_built` (`docs/prompt-cache.md`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreambleBuilt {
    /// Why it was built.
    pub reason: PreambleReason,
    /// The model reference.
    pub model: String,
    /// The model's context window, in tokens.
    pub context_window: u64,
    /// The context size at which an automatic compaction runs; absent when
    /// automatic compaction is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_at: Option<u64>,
    /// The session's `budget.usd`, after every configuration layer and `-c`;
    /// absent when none is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<f64>,
    /// The thinking level, where the model takes one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// The tool choice as sent.
    pub tool_choice: String,
    /// The cache lifetime.
    pub cache_lifetime: CacheLifetime,
    /// The credential label every later request uses; absent when the
    /// provider takes no credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    /// The system prompt text as sent.
    pub system_prompt: String,
    /// Each tool as sent.
    pub tools: Vec<SentTool>,
    /// Each tool registered under a name already taken; empty when none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaced: Vec<ToolReplaced>,
    /// Whether a built-in tool was off at the build; a fork and a rewind
    /// adopt it with the rest of the preamble. Absent when none was.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub built_in_off: bool,
    /// The registered tools that are script-only, sorted by name; a fork
    /// and a rewind adopt them with the rest of the preamble. Absent when
    /// none is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub script_only: Vec<String>,
}

/// A tool registered under a name already taken, on `preamble_built`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolReplaced {
    /// The tool's name.
    pub name: String,
    /// The `registered_by` of the tool replaced.
    pub from: String,
    /// The `registered_by` of the tool that replaced it.
    pub to: String,
}

/// A model and its settings, as on `preamble_built`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSettings {
    /// The model reference.
    pub model: String,
    /// The thinking level, where the model takes one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// The cache lifetime.
    pub cache_lifetime: CacheLifetime,
    /// The credential label; absent when the provider takes no credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

/// Who asked for a model switch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum SwitchSource {
    /// A client's command.
    Driver,
    /// An extension.
    Extension {
        /// The extension's name.
        extension: String,
    },
}

/// `model_changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelChanged {
    /// The settings before the switch.
    pub before: ModelSettings,
    /// The settings after it.
    pub after: ModelSettings,
    /// Who asked for it.
    #[serde(flatten)]
    pub source: SwitchSource,
}

/// `opening_message` (`docs/system-prompt.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpeningMessage {
    /// The environment.
    pub environment: Environment,
    /// Each instruction file sent, in order.
    pub instruction_files: Vec<InstructionFileSent>,
    /// The session was told to leave out the global instruction file
    /// (`instructions.global`); absent when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub global_instructions_omitted: bool,
    /// Each extension section sent, in order; absent when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extension_sections: Vec<ExtensionSectionSent>,
    /// The skills listing, one entry per skill the model may load.
    pub skills: Vec<SkillListed>,
    /// The session's added folders, resolved, in log order; absent when
    /// empty (`docs/events.md`, "`directory_added`").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added_directories: Vec<String>,
}

/// One skills listing entry (`docs/system-prompt.md`, "Skills listing").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillListed {
    /// The skill's name.
    pub name: String,
    /// Its description.
    pub description: String,
    /// The path of its `SKILL.md`.
    pub path: String,
    /// Where it was found.
    pub source: SkillSource,
}

/// Where a skill was found (`docs/system-prompt.md`, "Skills").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillSource {
    /// The repository's `.agents/skills/`.
    Repository,
    /// The person's `~/.agents/skills/`.
    Personal,
    /// An installed extension.
    Extension,
    /// Fiber home's `docs/skills/`, from the docs archive.
    Builtin,
}

/// The environment an opening message describes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Environment {
    /// The date, `YYYY-MM-DD`.
    pub date: String,
    /// The operating system, such as `linux` or `macos`.
    pub os: String,
    /// The architecture, such as `x86_64` or `aarch64`.
    pub arch: String,
    /// The shell.
    pub shell: String,
    /// The workspace.
    pub workspace: String,
    /// Present in a git repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<Git>,
    /// The session log's path.
    pub session_log: String,
}

/// The git state an opening message describes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Git {
    /// The branch; `null` when HEAD is detached.
    #[serde(deserialize_with = "crate::shapes::nullable")]
    pub branch: Option<String>,
}

/// One instruction file an opening message sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstructionFileSent {
    /// The file's path.
    pub path: String,
    /// Its content.
    pub content: String,
}

/// One extension section an opening message sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionSectionSent {
    /// The extension's name.
    pub extension: String,
    /// Each section file sent, in order.
    pub files: Vec<InstructionFileSent>,
    /// The section's byte budget, when the manifest gives one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_bytes: Option<u64>,
}

/// Why an instruction file line was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstructionReason {
    /// Found in a subdirectory.
    Subdirectory,
    /// Created.
    Created,
    /// Changed.
    Changed,
    /// Deleted.
    Deleted,
    /// Changed by the session's own call.
    OwnEdit,
}

/// What the model was sent about an instruction file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstructionSent {
    /// The whole file.
    Full,
    /// A diff.
    Diff,
    /// That it was deleted.
    Deleted,
    /// Nothing.
    None,
    /// A stub was sent instead of the full text: path, size and headings.
    Stub,
}

/// `instruction_file`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstructionFile {
    /// The file's path.
    pub path: String,
    /// Why it was written.
    pub reason: InstructionReason,
    /// The section's extension, when the file is a section file; absent
    /// for an instruction file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<String>,
    /// The file's content now; absent when deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// What the model was sent.
    pub sent: InstructionSent,
    /// The raw byte length read when the line was emitted, present on
    /// `stub` lines for replay; absent on every other line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

#[cfg(test)]
#[path = "context_tests.rs"]
mod tests;

/// `date_changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DateChanged {
    /// The new date, `YYYY-MM-DD`.
    pub date: String,
}

/// `skills_changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillsChanged {
    /// The skills added since the listing was last given.
    pub added: Vec<SkillListed>,
    /// The names of the skills removed.
    pub removed: Vec<String>,
}

/// `skills_resent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillsResent {
    /// Each skill sent again, in the order it was first loaded.
    pub skills: Vec<SkillSent>,
}

/// One skill sent again after a compaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillSent {
    /// The skill's name.
    pub name: String,
    /// The path of its `SKILL.md`.
    pub path: String,
    /// The body sent, read from disk at the compaction.
    pub content: String,
}

/// What started a compaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionTrigger {
    /// The automatic threshold.
    Auto,
    /// A person.
    Person,
    /// A context overflow.
    Overflow,
}

/// `compaction_started` (`docs/compaction.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionStarted {
    /// What started it.
    pub trigger: CompactionTrigger,
}

/// How a compaction or a job ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// It completed.
    Completed,
    /// It failed.
    Failed,
    /// It was cancelled.
    Cancelled,
}

/// `compaction_completed`. A line with both `note` and `note_text`, or with
/// `extension` apart from `note_text`, fails to read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "CompactionCompletedLine")]
pub struct CompactionCompleted {
    /// How it ended.
    pub outcome: Outcome,
    /// On `failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Failure>,
    /// The note, when there is one.
    #[serde(flatten)]
    pub note: Option<Note>,
    /// The context size before the compaction, in tokens.
    pub tokens_before: u64,
    /// The person's instructions, when there were any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

/// A background note's covered prefix and kept tail. Offsets refer to the
/// conversation before compaction restarts it; the event stores no text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundTail {
    /// The last durable event represented in the note request.
    pub covered_through: crate::Seq,
    /// The first conversation input not represented in the note request.
    pub starts_at: usize,
    /// Tail offsets already carried as the current turn's input before the note.
    pub carried_inputs: Vec<usize>,
}

/// A compaction's note: the actions carrying it, the coverage and kept tail
/// of a background note, or a note a hook wrote in their place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Note {
    /// The note the model wrote.
    Actions {
        /// The actions carrying the note, in call order.
        note: Vec<ActionId>,
    },
    /// A background note and the uncovered tail it preserves.
    Background {
        /// The action carrying the note.
        note: Vec<ActionId>,
        /// The covered boundary and the tail after it.
        tail: BackgroundTail,
    },
    /// A note a `before_compaction` hook wrote.
    Hook {
        /// The note.
        note_text: String,
        /// The hook's extension.
        extension: String,
    },
}

/// `compaction_completed` as a line carries it, before its note keys are
/// checked.
#[derive(Deserialize)]
struct CompactionCompletedLine {
    outcome: Outcome,
    error: Option<Failure>,
    note: Option<Vec<ActionId>>,
    tail: Option<BackgroundTail>,
    note_text: Option<String>,
    extension: Option<String>,
    tokens_before: u64,
    instructions: Option<String>,
}

impl TryFrom<CompactionCompletedLine> for CompactionCompleted {
    type Error = &'static str;

    fn try_from(line: CompactionCompletedLine) -> Result<Self, Self::Error> {
        let note = match (line.note, line.tail, line.note_text, line.extension) {
            (None, None, None, None) => None,
            (Some(note), None, None, None) => Some(Note::Actions { note }),
            (Some(note), Some(tail), None, None) => Some(Note::Background { note, tail }),
            (None, None, Some(note_text), Some(extension)) => Some(Note::Hook {
                note_text,
                extension,
            }),
            _ => {
                return Err(
                    "a compaction note is its actions, a background note, or a hook's text, never both",
                );
            }
        };
        Ok(Self {
            outcome: line.outcome,
            error: line.error,
            note,
            tokens_before: line.tokens_before,
            instructions: line.instructions,
        })
    }
}

/// `context_nudged`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextNudged {
    /// The context size when the nudge was given.
    pub tokens: u64,
    /// The context size at which an automatic compaction runs.
    pub trigger_at: u64,
}

/// `reviewer_kept`: the person's messages the reviewer keeps across a compaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewerKept {
    /// The kept messages, oldest first, after the window cap.
    pub kept: Vec<KeptMessage>,
    /// Only ever true: the selection request failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<crate::shapes::True>,
}

/// A person's message, by the line that holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptMessage {
    /// The `seq` of the `turn_started` or `steering_applied` line holding it.
    pub seq: crate::Seq,
    /// The message's index in that line's input, counting every item type.
    pub item: u64,
}
