//! A Fiber delegate: spawning the child session, watching it to its end,
//! and folding how it ended (`docs/delegates.md`).

use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Arc;
use std::time::Duration;

use contract::diag::Op;
use contract::emit::Emit;
use contract::events::{DelegateStarted, JobStarted};
use contract::jobs::JobRecord;
use contract::provider::ToolDefinition;
use contract::shapes::{ContentPart, DeclaredEffects, Effect, Failure, Point};
use contract::tool::{Ask, Cancel, Effects, EffectsError, Output, Tool, replace_ending};
use contract::{ActionId, JobId, SessionId};
use rustix::process::Signal;
use serde_json::{Map, Value, json};
pub(crate) mod fork;
pub(crate) mod group;
pub(crate) mod models;
pub(crate) mod outcome;
pub(crate) mod run;

pub use models::{DelegateModels, Resolve};
pub(crate) mod message;

pub(crate) use contract::jobs::{EndWorktree, FinishWorktree};
pub use message::{DelegateMessage, LastSeq, Steer, Steered, WorktreeRecord};
pub use run::{CreateWorktree, Fresh, Launch, Launched, Start, Watch, Watched, WorktreeGuard};

use run::Runner;

use crate::error::JobsError;
use crate::registry::{Registry, mint_job_id};

/// The `timeout_ms` property text `delegate_spawn` and `delegate_fork` share.
const TIMEOUT_MS_DESCRIPTION: &str = "Stops the job after this many milliseconds; it then ends failed with code timeout. Omit it unless the person asked for a deadline: delegate work often runs past an hour. Use `jobs` to check or stop it.";

fn process_identity_cleanup(child: &mut Child, source: std::io::Error) -> std::io::Error {
    let cleanup = match support::group::signal(child.id(), Signal::KILL) {
        Ok(()) => child.wait().map(|_| ()),
        Err(group_error) => child
            .kill()
            .and_then(|()| child.wait().map(|_| ()))
            .map_err(|child_error| {
                std::io::Error::other(format!(
                    "group kill failed ({group_error}); child cleanup failed ({child_error})"
                ))
            }),
    };
    match cleanup {
        Ok(()) => source,
        Err(cleanup) => {
            std::io::Error::other(format!("{source}; child cleanup failed ({cleanup})"))
        }
    }
}

/// Removes a worktree created for a start the registry refused, then
/// releases the shared hold on its path.
fn discard_refused_worktree(
    finish: &FinishWorktree,
    created: Option<(EndWorktree, WorktreeGuard)>,
) {
    if let Some((end, guard)) = created {
        guard.release();
        let _finished = finish(end);
    }
}

/// Starts a Fiber delegate: a child `fiber session` that runs the prompt
/// as a job and exits when its run ends (`docs/delegates.md`, "The
/// tools"). The call returns as soon as the child has spawned and the job
/// is recorded; the runner thread owns everything after that.
///
/// The fields are wired by `main`: delegates of `parent` share `workspace`
/// and each child's log resolves through `events_for`; `bound` is the stop
/// bound and `cap` the output cap.
pub struct DelegateSpawn {
    /// The shared launch and lifecycle wiring.
    pub wiring: DelegateWiring,
    /// Resolves a `fiber:` reference, or lists the valid ones.
    pub resolve: Resolve,
}

/// The launch and lifecycle wiring shared by delegate spawn and fork.
#[derive(Clone)]
pub struct DelegateWiring {
    /// This session's keeper for delegated process starts.
    pub host: Arc<dyn contract::keeper::CommandHost>,
    /// This session's depth in the delegate tree.
    pub depth: u32,
    /// The session's jobs.
    pub registry: Arc<Registry>,
    /// The parent session: the child's `--parent`.
    pub parent: SessionId,
    /// The parent's workspace, which the delegate shares.
    pub workspace: PathBuf,
    /// Reads the parent's added folders at launch, in fold order.
    pub inherited: InheritedRoots,
    /// Reads the parent's effective sandbox overrides at launch.
    pub sandbox: SandboxSnapshot,
    /// Reads the parent's run-layer overrides at launch.
    pub run_layer: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    /// The parent's resolved reviewer setting, inherited by every child.
    pub reviewer_enabled: bool,
    /// Resolves the child's `events.jsonl` from its selected workspace and id.
    pub events_for: EventsFor,
    /// The session clock.
    pub clock: Arc<dyn contract::clock::Clock>,
    /// How long a stop waits before SIGKILL.
    pub bound: Duration,
    /// The output cap, in bytes of the delegate's `events.jsonl`.
    pub cap: u64,
    /// Builds the child's command.
    pub launch: Launch,
    /// Watches the child's socket.
    pub watch: Watch,
    /// Creates a worktree with a shared hold before child launch.
    pub create: CreateWorktree,
    /// Inspects and ends a run's worktree before reporting completion.
    pub finish: FinishWorktree,
}

/// Starts a Fiber fork: a child `fiber session` that continues a point in
/// another session's log and exits when its run ends
/// (`docs/delegates.md`, "Forks"). Like [`DelegateSpawn`], the call
/// returns as soon as the child has spawned and the job is recorded; the
/// runner thread owns everything after that. The point the job continues
/// from arrives through `point`, read after the argument check and before
/// admission; the caller wires the reader.
///
/// The fields are wired by `main`: like a spawn's, delegates of `parent`
/// share `workspace`, and each child's log resolves through `events_for`;
/// `bound` is the stop bound and `cap` the output cap.
pub struct DelegateFork {
    /// The shared launch and lifecycle wiring.
    pub wiring: DelegateWiring,
    /// Reads the point the fork continues from, with the calling action
    /// when the loop runs the call (`Some`) and without it (`None`) on
    /// any other path.
    pub point: ForkPoint,
}

/// Resolves a child's `events.jsonl` using the selected workspace's project
/// identity, without making `jobs` depend on the session directory layout.
pub type EventsFor = Arc<dyn Fn(&Path, &SessionId) -> PathBuf + Send + Sync>;

/// Reads the parent's added folders at launch, in fold order: the full
/// history fold through the current tail, so additions after the wiring
/// was built are captured (`docs/events.md`, "`directory_added`"). A
/// fold failure reads as no roots: fewer roots only ever deny, so an
/// unreadable parent log cannot widen the child. The fork's point still
/// selects its conversation prefix through [`ForkPoint`]; it never
/// narrows these roots.
pub type InheritedRoots = Arc<dyn Fn() -> Vec<PathBuf> + Send + Sync>;

/// Reads effective sandbox overrides, or the key whose paths cannot be
/// represented in the child's UTF-8 configuration arguments.
pub type SandboxSnapshot = Arc<dyn Fn() -> Result<Vec<String>, String> + Send + Sync>;

/// Reads the point a fork continues from: the caller wires the reader,
/// and the fork only calls it. The
/// argument is the calling action, for the root walk, or `None` where no
/// call runs.
pub type ForkPoint = Arc<dyn Fn(Option<&ActionId>) -> Result<Forking, Failure> + Send + Sync>;

/// The resolved point a fork continues from, plus the model reference
/// the start writes verbatim into `DelegateStarted.model`: a fork takes
/// no model argument, so nothing resolves here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forking {
    /// The point in its session's log.
    pub point: Point,
    /// The model reference, written verbatim.
    pub model: String,
}

pub(crate) const DEPTH_CAP: u32 = 2;

pub(crate) fn depth_refusal(depth: u32, tool: &str) -> Option<JobsError> {
    if depth >= DEPTH_CAP {
        Some(JobsError::DepthExceeded {
            tool: tool.to_owned(),
        })
    } else {
        None
    }
}

/// Reads `description` and `prompt`: each is required, and each is a
/// string. `model` is checked in `run`, not here, so a missing or
/// wrongly typed one reaches the tool's own check, which prints the roles
/// line and points at `delegate_models` for every reference
/// (`docs/delegates.md`, "Choosing a model").
#[allow(
    clippy::result_large_err,
    reason = "every jobs boundary returns the crate's error enum by value"
)]
fn check_effects_arguments(
    arguments: &Map<String, Value>,
) -> Result<(String, String, Option<Duration>), JobsError> {
    let (description, prompt) = check_pair(arguments, "description", "prompt")?;
    let timeout = match arguments.get("timeout_ms") {
        None => None,
        Some(value) => {
            let milliseconds = value
                .as_u64()
                .filter(|milliseconds| *milliseconds >= 1)
                .ok_or(JobsError::TimeoutNotPositive)?;
            Some(Duration::from_millis(milliseconds))
        }
    };
    Ok((description, prompt, timeout))
}

/// Reads each of the two names from the call's arguments: each is
/// required, and each is a string.
#[allow(
    clippy::result_large_err,
    reason = "every jobs boundary returns the crate's error enum by value"
)]
pub(crate) fn check_pair(
    arguments: &Map<String, Value>,
    first: &str,
    second: &str,
) -> Result<(String, String), JobsError> {
    let mut missing = Vec::new();
    for name in [first, second] {
        if !arguments.contains_key(name) {
            missing.push(name.to_owned());
        }
    }
    if !missing.is_empty() {
        return Err(JobsError::ArgumentsMissing { names: missing });
    }
    let mut wrong = Vec::new();
    for name in [first, second] {
        if !arguments[name].is_string() {
            wrong.push(name.to_owned());
        }
    }
    if !wrong.is_empty() {
        return Err(JobsError::ArgumentsNotStrings { names: wrong });
    }
    Ok((string(arguments, first), string(arguments, second)))
}

/// The argument's text. The caller checked it is a string; anything else
/// reads as empty and never reaches here.
fn string(arguments: &Map<String, Value>, name: &str) -> String {
    arguments[name].as_str().unwrap_or_default().to_owned()
}

pub(crate) type ExtensionStart<'a> = (&'a str, &'a mut dyn FnMut(&JobId));

pub(crate) struct Started {
    job_id: JobId,
    output_path: String,
    started: JobStarted,
    delegate: DelegateStarted,
}

/// The start's receipt: the child's job id and log path, with the start
/// records the runner's end joins later. Both delegate tools answer
/// with it.
pub(crate) fn receipt(start: Started) -> Output {
    Output {
        content: vec![ContentPart::Text {
            text: format!(
                "Started delegate {}. Its log is {}.",
                start.job_id.0, start.output_path
            ),
        }],
        jobs: vec![
            JobRecord::Started(start.started),
            JobRecord::DelegateStarted(start.delegate),
        ],
        ..Output::default()
    }
}

impl Tool for DelegateSpawn {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "delegate_spawn".to_owned(),
            description: "Starts a Fiber delegate: a child session that runs \
                 `prompt` as a background job and exits when its run ends. \
                 Returns at once with the delegate's job id and log path; \
                 wait for it with `jobs wait`. `model` is required: a configured \
                 role name or a full `fiber:` model reference, checked when the \
                 call is made. A bare `provider/model` resolves to \
                 `fiber:provider/model`. List the valid roles and references with \
                 `delegate_models`. Optional `reviewer` selects `auto` or `yolo`; \
                 omission inherits the parent's mode, and choosing `yolo` from \
                 an auto session asks the person to approve. Optional \
                 `timeout_ms` stops the delegate at its deadline, failed with \
                 code `timeout`; there is no default."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "description": {
                        "type": "string",
                        "description": "What the delegate does, shown in `jobs list`."
                    },
                    "prompt": {
                        "type": "string",
                        "description": "What the child session runs."
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "minimum": 1,
                        "description": TIMEOUT_MS_DESCRIPTION
                    },
                    "isolation": { "type": "string", "enum": ["none", "worktree"] },
                    "workspace": { "type": "string" },
                    "model": {
                        "description": "The delegate's model: a configured role name or a full `fiber:` reference, checked when the call is made. Required."
                    },
                    "reviewer": {
                        "type": "string",
                        "enum": ["auto", "yolo"],
                        "description": "The delegate's reviewer mode. Defaults to the parent's mode. Choosing yolo from an auto session asks the person to approve."
                    }
                },
                "required": ["description", "prompt"],
                "additionalProperties": false
            }),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, arguments: &Map<String, Value>) -> Result<Effects, EffectsError> {
        check_effects_arguments(arguments)
            .map_err(|error| EffectsError::Arguments(error.to_string()))?;
        Ok(Effects {
            deny_paths: Vec::new(),
            declared: DeclaredEffects {
                effects: vec![Effect::Executes],
                reversible: false,
                paths: None,
                confined: false,
            },
            // No subject: a rule matches this tool by name
            // (`docs/tools.md`, "What a tool declares").
            subject: Some(String::new()),
            prefix: None,
            // Always judged by the parent's reviewer: no fast path,
            // session grant or standing allow skips it
            // (`docs/delegates.md`, "Permissions").
            always_reviewed: true,
            review_when_confined: false,
            hosts: None,
        })
    }

    fn requires_person_approval(&self, arguments: &Map<String, Value>) -> bool {
        requires_person_approval(self.wiring.reviewer_enabled, arguments)
    }

    fn run_asking(
        &self,
        arguments: &Map<String, Value>,
        cancel: &dyn Cancel,
        emit: &dyn Emit,
        ask: &dyn Ask,
    ) -> Output {
        let mut output = self.run(arguments, cancel, emit);
        without_off_tools(&mut output, ask);
        output
    }

    fn run(
        &self,
        arguments: &Map<String, Value>,
        _cancel: &dyn Cancel,
        _emit: &dyn Emit,
    ) -> Output {
        match self.start(arguments, None) {
            Ok(start) => receipt(start),
            Err(error) => error.output(false),
        }
    }
}

/// Takes the clauses telling the model to use a tool that is off out of a
/// delegate start's refusal (`docs/tools.md`, "Which tools the model sees").
pub(crate) fn without_off_tools(output: &mut Output, ask: &dyn Ask) {
    if ask.is_off("jobs") {
        replace_ending(
            output,
            "; wait for one with `jobs wait` or stop one with `jobs stop`, then try again.",
            ".",
        );
    }
    if ask.is_off("delegate_models") {
        replace_ending(output, "\nCall delegate_models for every reference.", "");
    }
}

impl DelegateSpawn {
    /// Starts an extension-owned delegate with the model tool's admission
    /// and limits. Binds its id before spawning; the caller must unbind on
    /// a later failure. `bind` must not start or resume another delegate.
    #[allow(
        clippy::result_large_err,
        reason = "every jobs boundary returns the crate's error enum by value"
    )]
    pub fn start_extension(
        &self,
        extension: &str,
        arguments: &Map<String, Value>,
        bind: &mut dyn FnMut(&JobId),
    ) -> Result<JobId, JobsError> {
        self.start(arguments, Some((extension, bind)))
            .map(|start| start.job_id)
    }

    #[allow(
        clippy::result_large_err,
        reason = "every jobs boundary returns the crate's error enum by value"
    )]
    fn start(
        &self,
        arguments: &Map<String, Value>,
        extension: Option<ExtensionStart<'_>>,
    ) -> Result<Started, JobsError> {
        if let Some(error) = depth_refusal(self.wiring.depth, "delegate_spawn") {
            return Err(error);
        }
        if extension.is_some() {
            let unknown: Vec<_> = arguments
                .keys()
                .filter(|key| {
                    !matches!(
                        key.as_str(),
                        "description"
                            | "prompt"
                            | "model"
                            | "timeout_ms"
                            | "isolation"
                            | "workspace"
                    )
                })
                .cloned()
                .collect();
            if !unknown.is_empty() {
                return Err(JobsError::ArgumentsNotAllowed { keys: unknown });
            }
        }
        let (description, prompt, timeout) = check_effects_arguments(arguments)?;
        let isolated = parse_isolation(arguments)?;
        let workspace = match arguments.get("workspace") {
            None => self.wiring.workspace.clone(),
            Some(Value::String(value)) => PathBuf::from(value),
            Some(_) => {
                return Err(JobsError::ArgumentsNotStrings {
                    names: vec!["workspace".to_owned()],
                });
            }
        };
        // The schema leaves `model` optional and untyped, so a missing or
        // wrongly typed value reaches this check, which prints the roles
        // line and points at `delegate_models` for every reference
        // (`docs/delegates.md`, "Choosing a model").
        let model = match arguments.get("model") {
            Some(Value::String(model)) => model.clone(),
            None => {
                return Err(JobsError::ModelMissing {
                    roles: self.resolve.roles.to_string(),
                });
            }
            Some(_) => {
                return Err(JobsError::ModelNotString {
                    roles: self.resolve.roles.to_string(),
                });
            }
        };
        // Checked when the call is made, before any process starts: an
        // invalid value fails and lists the roles, the closest references
        // and the pointer.
        let resolved = match (self.resolve.lookup)(&model) {
            Ok(resolved) => resolved,
            Err(reason) => {
                return Err(JobsError::ModelUnresolved {
                    reason,
                    roles: self.resolve.roles.to_string(),
                    closest: (self.resolve.closest)(&model),
                });
            }
        };
        // Checked after the model resolved and before anything starts:
        // a role naming a label the provider lacks fails with
        // `credential_missing`, naming the labels, and lists no
        // catalogue: a label is never added to it.
        let credential = match (self.resolve.credential)(&model) {
            Ok(credential) => credential,
            Err(message) => {
                return Err(JobsError::CredentialUnavailable { message });
            }
        };
        let reviewer_enabled = reviewer_override(arguments);
        self.wiring.start(
            "delegate_spawn",
            Origin::Spawn {
                resolved,
                credential,
            },
            description,
            prompt,
            timeout,
            extension,
            isolated,
            workspace,
            reviewer_enabled,
        )
    }
}

/// What the shared start records: a spawn's resolved model and
/// credential, or a fork's resolved point and model reference. A spawn
/// resolves its model argument; a fork carries its point instead, so a
/// fork never resolves and never carries a credential.
pub(crate) enum Origin {
    /// A spawn's resolved `provider/model[:level]` and credential label.
    Spawn {
        /// The resolved reference.
        resolved: String,
        /// The credential label, when the role names one.
        credential: Option<String>,
    },
    /// A fork's resolved point and model reference.
    Fork {
        /// The resolved point and its verbatim model reference.
        from: Forking,
    },
}

impl DelegateWiring {
    /// Admits, spawns and records one delegate: the cap check, the spawn
    /// and the record run with `start_gate` held, exactly as
    /// `DelegateSpawn::start` did before the fork shared it. `tool` is
    /// the calling tool's name, for the record; `origin` is what the
    /// child runs as.
    #[allow(
        clippy::result_large_err,
        reason = "every jobs boundary returns the crate's error enum by value"
    )]
    #[allow(
        clippy::too_many_arguments,
        reason = "the admission carries the validated launch and extension binding"
    )]
    pub(crate) fn start(
        &self,
        tool: &str,
        origin: Origin,
        description: String,
        prompt: String,
        timeout: Option<Duration>,
        mut extension: Option<ExtensionStart<'_>>,
        isolated: bool,
        workspace: PathBuf,
        reviewer_enabled: Option<bool>,
    ) -> Result<Started, JobsError> {
        // The launch's start, and the record's model and point: a spawn
        // resolves its argument and records the resolved reference; a
        // fork writes its point's reference verbatim and its point,
        // carrying no credential.
        let (start, delegate_model, forked_from) = match origin {
            Origin::Spawn {
                resolved,
                credential,
            } => {
                let delegate_model = format!("fiber:{resolved}");
                (
                    Start::Fresh(Fresh::Spawn {
                        model: resolved,
                        credential,
                    }),
                    delegate_model,
                    None,
                )
            }
            Origin::Fork { from } => {
                let delegate_model = from.model.clone();
                let forked_from = Some(from.point.clone());
                (
                    Start::Fresh(Fresh::Fork { from }),
                    delegate_model,
                    forked_from,
                )
            }
        };
        if extension.is_some() && !self.registry.has_inbox() {
            return Err(JobsError::NoInbox);
        }
        // Capture before creating a worktree: an unrepresentable sandbox
        // setting must leave no branch or worktree behind.
        let run_layer = (self.run_layer)();
        let sandbox = (self.sandbox)().map_err(|key| JobsError::SpawnFailed {
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("cannot inherit {key}: path is not UTF-8"),
            ),
        })?;
        let job_id = mint_job_id();
        if let Some((_, bind)) = extension.as_mut() {
            bind(&job_id);
        }
        let session_id = run::mint_session_id();
        let output_path = (self.events_for)(&workspace, &session_id)
            .to_string_lossy()
            .into_owned();
        let added = (self.inherited)();
        let mut created = if isolated {
            Some((self.create)(&workspace, &session_id)?)
        } else {
            None
        };
        let admitted = self.registry.admit(
            extension.is_some(),
            #[allow(
                clippy::result_large_err,
                reason = "every jobs boundary returns the crate's error enum by value"
            )]
            || {
                let worktree = created.as_ref().map(|(end, _)| contract::shapes::Worktree {
                    path: end.path.to_string_lossy().into_owned(),
                    branch: end.branch.clone(),
                    repository: None,
                });
                let worktree_run = created.as_ref().map(|(end, guard)| run::WorktreeRun {
                    end: end.clone(),
                    guard: Some(guard.clone()),
                    finish: Arc::clone(&self.finish),
                });
                // The added folders read at launch, not at wiring: the
                // parent's current tail is folded, so additions after
                // the wiring was built are captured. The fork's point
                // selects its conversation prefix, never these roots.
                let launched = Launched {
                    depth: self.depth.saturating_add(1),
                    session_id: session_id.clone(),
                    job_id: job_id.clone(),
                    parent: self.parent.clone(),
                    prompt,
                    workspace: worktree
                        .as_ref()
                        .map_or(workspace.clone(), |record| PathBuf::from(&record.path)),
                    added,
                    run_layer,
                    reviewer_enabled: reviewer_enabled.unwrap_or(self.reviewer_enabled),
                    sandbox,
                    worktree,
                    start,
                };
                // The stamp covers building the runner, spawning and listing the
                // child, and recording the job. No clock is read without an
                // installed timing.
                let start = self
                    .registry
                    .timing()
                    .map(|timing| (timing, self.clock.now()));
                let (runner, stop) = Runner::new(
                    job_id.clone(),
                    session_id.clone(),
                    PathBuf::from(&output_path),
                    Arc::clone(&self.clock),
                    self.bound,
                    self.cap,
                    Arc::clone(&self.watch),
                    None,
                    timeout,
                    Some(self.registry.usage_forward()),
                    self.registry.timing().cloned(),
                );
                let runner = runner.with_worktree(worktree_run);
                let command = (self.launch)(&launched);
                let program = PathBuf::from(command.get_program());
                let args = command
                    .get_args()
                    .map(|arg| {
                        arg.to_str().map(str::to_owned).ok_or_else(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "delegate argument is not UTF-8",
                            )
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|source| JobsError::SpawnFailed { source })?;
                let env = command
                    .get_envs()
                    .map(|(key, value)| {
                        let key = key.to_str().ok_or_else(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "delegate environment key is not UTF-8",
                            )
                        })?;
                        let value = value.ok_or_else(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "delegate environment removal is unsupported",
                            )
                        })?;
                        let value = value.to_str().ok_or_else(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "delegate environment value is not UTF-8",
                            )
                        })?;
                        Ok((key.to_owned(), value.to_owned()))
                    })
                    .collect::<Result<Vec<_>, std::io::Error>>()
                    .map_err(|source| JobsError::SpawnFailed { source })?;
                let host_id = run::mint_command_id();
                let spec = contract::keeper::Spawn {
                    id: host_id.clone(),
                    program,
                    args,
                    cwd: command
                        .get_current_dir()
                        .unwrap_or(&launched.workspace)
                        .to_path_buf(),
                    env,
                    stdin: contract::keeper::HostStdin::SocketPair,
                    timeout_ms: timeout
                        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)),
                    output_cap: self.cap,
                    sandbox: None,
                };
                let (sender, events) =
                    std::sync::mpsc::sync_channel(contract::keeper::HOST_EVENT_QUEUE);
                let started = match self.host.start(spec, sender) {
                    Ok(started) => started,
                    Err(error) => {
                        runner.end_worktree();
                        return Err(JobsError::SpawnFailed {
                            source: std::io::Error::other(error.to_string()),
                        });
                    }
                };
                runner.set_hosted(Arc::clone(&self.host), host_id.clone(), started.pgid);
                let identity = contract::jobs::JobIdentity {
                    pgid: started.pgid,
                    start_time: started.start_time,
                };
                let delegate = DelegateStarted {
                    job_id: job_id.clone(),
                    delegate_session_id: session_id.clone(),
                    // The resolved reference, with any role resolved: a full
                    // reference argument records the same text as before
                    // (`docs/events.md`, "`delegate_started`"). A fork
                    // records its point's reference verbatim instead.
                    model: delegate_model,
                    workspace: launched.workspace.to_string_lossy().into_owned(),
                    worktree: launched.worktree.clone(),
                    forked_from,
                };
                let (started, finish) = if let Some((extension, _)) = extension {
                    let started = JobStarted {
                        job_id: job_id.clone(),
                        tool: None,
                        extension: Some(extension.to_owned()),
                        description: description.clone(),
                        output_path: output_path.clone(),

                        pgid: Some(identity.pgid),
                        start_time: Some(identity.start_time),
                        kind: Some(contract::events::JobKind::Job),
                    };
                    let finish = self.registry.open_extension_started(
                        job_id.clone(),
                        extension.to_owned(),
                        description,
                        output_path.clone(),
                        stop,
                        identity,
                        delegate.clone(),
                    );
                    (started, finish)
                } else {
                    self.registry.open_started(
                        job_id.clone(),
                        tool.to_owned(),
                        description,
                        output_path.clone(),
                        stop,
                        identity,
                        delegate.clone(),
                    )
                };
                if self
                    .host
                    .adopt(&host_id, &job_id, Path::new(&output_path), None, false)
                    .is_err()
                {
                    runner.stop();
                }
                std::thread::spawn(move || runner.drive_host(events, finish));
                Ok((
                    Started {
                        job_id,
                        output_path,
                        started,
                        delegate,
                    },
                    start,
                ))
            },
        );
        match admitted {
            Ok((output, start)) => {
                // Timing emission holds no start gate: its sink may enter the registry.
                if let Some((timing, started)) = start {
                    drop(timing(Op::JobsStart, None, Some(started)));
                }
                Ok(output)
            }
            Err(crate::registry::runs::Admit::Closed) => {
                discard_refused_worktree(&self.finish, created.take());
                Err(JobsError::ExtensionStartsClosed)
            }
            Err(crate::registry::runs::Admit::Full) => {
                discard_refused_worktree(&self.finish, created.take());
                Err(JobsError::DelegatesFull)
            }
            Err(crate::registry::runs::Admit::Start(error)) => Err(error),
        }
    }
}

impl DelegateFork {
    /// Runs the fork from its checked arguments and calling action:
    /// the depth check, then the argument check, then the point read,
    /// then the start both tools share.
    #[allow(
        clippy::result_large_err,
        reason = "every jobs boundary returns the crate's error enum by value"
    )]
    fn start(
        &self,
        arguments: &Map<String, Value>,
        action: Option<ActionId>,
    ) -> Result<Started, JobsError> {
        if let Some(error) = depth_refusal(self.wiring.depth, "delegate_fork") {
            return Err(error);
        }
        let (description, prompt, timeout) = check_effects_arguments(arguments)?;
        let isolated = parse_isolation(arguments)?;
        // Read after the argument check and before admission: a bad call
        // never resolves a point, and a point failure starts nothing.
        let from =
            (self.point)(action.as_ref()).map_err(|failure| JobsError::ForkPoint { failure })?;
        let reviewer_enabled = reviewer_override(arguments);
        self.wiring.start(
            "delegate_fork",
            Origin::Fork { from },
            description,
            prompt,
            timeout,
            None,
            isolated,
            self.wiring.workspace.clone(),
            reviewer_enabled,
        )
    }
}

#[allow(
    clippy::result_large_err,
    reason = "every jobs boundary returns the crate's error enum by value"
)]
fn reviewer_override(arguments: &Map<String, Value>) -> Option<bool> {
    match arguments.get("reviewer").and_then(Value::as_str) {
        Some("auto") => Some(true),
        Some("yolo") => Some(false),
        _ => None,
    }
}

/// Whether the parent must approve choosing yolo for a child.
fn requires_person_approval(parent_enabled: bool, arguments: &Map<String, Value>) -> bool {
    parent_enabled && arguments.get("reviewer").and_then(Value::as_str) == Some("yolo")
}

#[allow(
    clippy::result_large_err,
    reason = "the jobs boundary returns its typed error by value"
)]
fn parse_isolation(arguments: &Map<String, Value>) -> Result<bool, JobsError> {
    match arguments.get("isolation") {
        None => Ok(false),
        Some(Value::String(value)) if value == "none" => Ok(false),
        Some(Value::String(value)) if value == "worktree" => Ok(true),
        Some(_) => Err(JobsError::IsolationUnknown),
    }
}

#[cfg(test)]
#[path = "delegate/delegate_tests.rs"]
pub(crate) mod tests;
