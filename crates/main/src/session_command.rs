//! The internal session command (`docs/invocation.md`, "Commands and
//! flags" and "Processes"), and the one function that builds and runs
//! every new session, `fiber ask`'s included.

use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use contract::diag::DebugLog;
use contract::events::{Event, Parent, VariablesSource, WorkspaceIdentified};
use contract::shapes::{Failure, Worktree};
use contract::{ErrorCode, SessionId};
use doors::Session;
use log::Log;
use r#loop::Loop;

use crate::{
    Parts, ask_failed, ask_permissions, cli, failed, finish, late_emit, mcp_servers,
    parts_with_session, run_turn, session_extensions, shutdown,
};

thread_local! {
    // debt: the opener reaches run_new_with through a thread-local so run_new keeps its signature for rewind.rs. Upgrade trigger: when rewind.rs passes the opener explicitly, pass it as an argument and delete OPENED and OpenedHold.
    /// The worktree's create-line opener for the `run_new` below.
    /// `run_new_with` holds it here while `run_new` runs, so the session
    /// directory's `events.jsonl` join stays in `fn run_new`: the context the
    /// session-path allowance names, while `run_new` keeps the signature
    /// `rewind.rs` calls.
    static OPENED: RefCell<Option<doors::WorktreeOpener>> = RefCell::new(None);
}

/// Holds a worktree opener for `run_new`: set on entry, the previous
/// value back on drop, so a panic still leaves the slot as it was.
struct OpenedHold {
    previous: Option<doors::WorktreeOpener>,
}

impl OpenedHold {
    fn set(opened: Option<doors::WorktreeOpener>) -> Self {
        let previous = OPENED.with(|cell| cell.replace(opened));
        Self { previous }
    }
}

impl Drop for OpenedHold {
    fn drop(&mut self) {
        OPENED.with(|cell| cell.replace(self.previous.take()));
    }
}

pub(crate) struct CaseInputs {
    case_run: Arc<extensions::case::CaseRun>,
    host: Arc<extensions::HostScript>,
}

pub(crate) enum WorkspaceStart {
    Direct,
    CreatedWorktree {
        worktree: Worktree,
        opened: doors::WorktreeOpener,
    },
    ExistingWorktree {
        worktree: Worktree,
    },
}

impl WorkspaceStart {
    fn new(
        worktree: Option<Worktree>,
        opened: Option<doors::WorktreeOpener>,
    ) -> Result<Self, Failure> {
        match (worktree, opened) {
            (None, None) => Ok(Self::Direct),
            (Some(worktree), Some(opened)) => Ok(Self::CreatedWorktree { worktree, opened }),
            (Some(worktree), None) => Ok(Self::ExistingWorktree { worktree }),
            (None, Some(_)) => Err(failed(
                ErrorCode::IoFailed,
                "a worktree opener has no worktree",
            )),
        }
    }

    pub(crate) fn worktree(&self) -> Option<&Worktree> {
        match self {
            Self::Direct => None,
            Self::CreatedWorktree { worktree, .. } | Self::ExistingWorktree { worktree } => {
                Some(worktree)
            }
        }
    }

    pub(crate) fn opened(&self) -> Option<&doors::WorktreeOpener> {
        match self {
            Self::CreatedWorktree { opened, .. } => Some(opened),
            Self::Direct | Self::ExistingWorktree { .. } => None,
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "resume carries its log, fold and directory for assembly"
)]
pub(crate) enum Start {
    New {
        id: SessionId,
        workspace: WorkspaceStart,
        supervised: bool,
        case_inputs: Option<CaseInputs>,
        inherited: Vec<PathBuf>,
    },
    Delegate {
        id: SessionId,
        parent: Parent,
        workspace: WorkspaceStart,
        inherited: Vec<PathBuf>,
    },
    Rewound {
        id: SessionId,
        continuation: r#loop::Rewound,
        workspace: WorkspaceStart,
        inherited: Vec<PathBuf>,
    },
    Resume(ResumeStart),
}

pub(crate) struct ResumeStart {
    pub(crate) dir: log::SessionDir,
    pub(crate) log: Arc<Log>,
    pub(crate) folded: r#loop::Resumed,
    pub(crate) opened: Option<doors::WorktreeOpener>,
    /// The jobs and connection of a keeper that held the log, when this
    /// resume took it from one. Independent of the startup admission.
    pub(crate) handover: Option<crate::keeper::Handover>,
}

impl ResumeStart {
    pub(crate) fn new(
        dir: log::SessionDir,
        log: Arc<Log>,
        folded: r#loop::Resumed,
        opened: Option<doors::WorktreeOpener>,
    ) -> Result<Self, Failure> {
        if dir.path() != log.dir() {
            return Err(failed(
                ErrorCode::IoFailed,
                "The resumed log does not match the session directory.",
            ));
        }
        Ok(Self {
            dir,
            log,
            folded,
            opened,
            handover: None,
        })
    }

    /// Attaches the keeper's handover this resume took the log with.
    pub(crate) fn with_handover(mut self, handover: Option<crate::keeper::Handover>) -> Self {
        self.handover = handover;
        self
    }

    pub(crate) fn id(&self) -> SessionId {
        let name = self
            .dir
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        SessionId(name.to_owned())
    }

    pub(crate) fn sessions(&self) -> Result<&Path, Failure> {
        self.dir
            .path()
            .parent()
            .ok_or_else(|| failed(ErrorCode::IoFailed, "the session directory has no parent"))
    }
}

pub(crate) struct SessionInputs {
    pub(crate) prompt: Option<String>,
    pub(crate) admission: StartupAdmission,
    pub(crate) start: Start,
    pub(crate) fiber_path: PathBuf,
    pub(crate) reads: Arc<crate::switch::Reads>,
    /// The accepted override strings, recorded only for a top-level fresh start.
    pub(crate) overrides: Vec<String>,
}

/// The startup contract: serve clients, or exit after an ask or delegate run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StartupAdmission {
    /// Serve clients until close or idle exit.
    Serve,
    /// Close admission before running the initial prompt.
    Ask,
    /// Keep admission open while running the initial prompt, then exit.
    Delegate,
}

impl StartupAdmission {
    /// Classifies a new session before its parent provenance is consumed.
    pub(crate) fn for_run(one_turn: bool, delegate: bool) -> Self {
        match (one_turn, delegate) {
            (false, _) => Self::Serve,
            (true, false) => Self::Ask,
            (true, true) => Self::Delegate,
        }
    }
}

/// Whether the session may answer an approval: the base run's
/// answerability, and never when a program drives the session
/// (`docs/permissions.md`, "Supervised sessions"). Both fresh and resumed
/// sessions compute the effective value here.
pub(crate) fn effective_answerable(base: bool, supervised: bool) -> bool {
    base && !supervised
}

/// The loop's turn-start command wiring, shared by the new-session and
/// resume construction paths: the refresh reads the current extension
/// commands and replaces the session's rows (the same complete recompute
/// the construction above builds with, after every reload too), while the
/// sync keeps the reload baseline the next turn-start check measures
/// against the installed answer.
fn command_update_wiring(
    current: &Arc<crate::session_extensions::Current>,
    session: &Session,
    skill_set: &r#loop::SkillSet,
) -> (r#loop::CommandsRefresh, crate::reload::CommandsSync) {
    // The loop's turn-start refresh reads the current extensions and
    // replaces the session's rows: the same complete recompute the
    // construction above builds with, after every reload too.
    let commands_refresh = r#loop::CommandsRefresh {
        extensions: Arc::new({
            let current = Arc::clone(current);
            move || current.get().commands()
        }),
        replace: session.commands_replacer(),
    };
    // A reload's install syncs the same baseline its rows replace, so
    // the next turn-start check measures against the installed answer.
    let commands_sync: crate::reload::CommandsSync = {
        let skill_set = skill_set.clone();
        Arc::new(move |runnable: &r#loop::RunnableCommands| skill_set.sync_commands(runnable))
    };
    (commands_refresh, commands_sync)
}

/// Checks the two fork launch contracts before the session changes
/// directory or creates a log.
pub(crate) fn validate_fork_args(args: &cli::SessionArgs) -> Result<(), String> {
    if args.forked_from.is_none() {
        return Ok(());
    }
    if args.forked_seq.is_none() {
        return Err("--forked-from requires --forked-seq".to_owned());
    }
    if args.parent.is_some() {
        if args.delegate_id.is_none() || args.prompt.is_none() {
            return Err(
                "a delegate fork requires --forked-seq, --parent, --delegate-id and --prompt"
                    .to_owned(),
            );
        }
    } else if args.prompt.is_some() || args.delegate_id.is_some() || args.model.is_some() {
        return Err(
            "a hub fork refuses --prompt, --delegate-id and --model without --parent".to_owned(),
        );
    }
    Ok(())
}

/// The internal session command: one session process bound at
/// `run/<session_id>` (`docs/invocation.md`, "Processes"). The workspace
/// is entered before signals are installed or any thread starts, so the
/// shared path reads it as the current directory exactly as `ask` does.
/// With `--worktree` it moves once more, into the new worktree, after
/// that: the signals' bound thread reads no relative path. With `--resume`
/// the workspace is the launch directory the hub selected, and the session
/// enters the recorded worktree itself instead of starting one. Stdin is never read.
pub(crate) fn run(args: cli::SessionArgs, process: &crate::startup::Process) -> i32 {
    if let Err(message) = validate_fork_args(&args) {
        return ask_failed(failed(ErrorCode::Usage, message));
    }
    let clock = Arc::clone(&process.clock);
    crate::startup_log::as_session();
    if let Err(e) = std::env::set_current_dir(&args.workspace) {
        // The hub spawns a continues session with the recorded worktree
        // as the workspace: a path removed after validation means the
        // old session ended and cleaned up, so an absent path names the
        // old session missing (Rulings 15). A present path keeps the
        // `io_failed`, as today.
        if let Some(old) = args.continues.as_ref().filter(|_| !args.workspace.is_dir()) {
            return ask_failed(failed(
                ErrorCode::SessionNotFound,
                format!("No session `{old}`."),
            ));
        }
        return ask_failed(failed(
            ErrorCode::IoFailed,
            format!("{}: {e}", args.workspace.display()),
        ));
    }
    // As `ask`: a signal while starting exits at once.
    let signals = match crate::shutdown::install(Arc::clone(&clock)) {
        Ok(signals) => signals,
        Err(e) => return ask_failed(failed(ErrorCode::IoFailed, format!("signals: {e}"))),
    };
    // The hub passes `--login-shell` when the session's environment came
    // from its login-shell capture: every entry below records it, and a
    // delegate the session starts carries it (`docs/invocation.md`, "A
    // session's environment").
    crate::delegates::set_depth(args.depth.unwrap_or(0));
    if args.login_shell {
        r#loop::set_variables_source(VariablesSource::LoginShell);
    }
    if args.resume {
        // A delegate's resume runs its prompt as one unattended turn,
        // then exits, as a new delegate does: stdin is its lifeline.
        if args.parent.is_some() {
            signals.lifeline(Box::new(std::io::stdin()), crate::keeper::lifeline_writer());
        }
        return crate::resume::session_resume(
            SessionId(args.id),
            crate::per_run(args.model, args.overrides),
            args.credential,
            args.prompt,
            clock,
            &signals,
            process,
        );
    }
    if let Some(from) = args.rewound_from {
        return crate::rewind::session_rewound(
            SessionId(args.id),
            SessionId(from),
            clock,
            &signals,
            process,
        );
    }
    if let Some(old) = args.continues {
        let (home, _) = match crate::startup::startup() {
            Ok(directories) => directories,
            Err(e) => return ask_failed(e),
        };
        // The original spelling rides along for the identity compare:
        // `current_dir` above already normalized slashes and symlinks
        // away, while the hub enforced the exact string. A `continues`
        // start is a new session: only the new request's `supervised`
        // applies, never the old session's.
        return crate::continue_session::session_continues(
            SessionId(args.id),
            SessionId(old),
            crate::per_run(args.model, args.overrides),
            args.env,
            &home,
            &args.workspace,
            clock,
            &signals,
            process,
            args.supervised,
        );
    }
    // Every delegate adopts its own worktree before writing session_started.
    // The share stays alive through both fork and fresh-session teardown.
    let adopted = if args.parent.is_some() && args.worktree {
        match doors::adopt_delegate_worktree(&args.workspace, &SessionId(args.id.clone())) {
            Ok(adopted) => adopted,
            Err(failure) => return report(&signals, Failure::from(failure)),
        }
    } else {
        None
    };
    let (adopted, _shared) = adopted
        .map(|(worktree, shared)| (Some(worktree), Some(shared)))
        .unwrap_or((None, None));
    // A fork names its point outright. Delegate forks also carry the
    // parent, job and prompt; a hub fork carries none of those fields.
    if let Some(from) = args.forked_from {
        let (Some(seq), parent, prompt) = (
            args.forked_seq,
            args.parent
                .zip(args.delegate_id)
                .map(|(session_id, delegate_id)| Parent {
                    session_id: SessionId(session_id),
                    delegate_id: contract::JobId(delegate_id),
                }),
            args.prompt,
        ) else {
            return ask_failed(failed(ErrorCode::Usage, "Invalid fork arguments."));
        };
        return crate::rewind::session_forked(
            SessionId(args.id),
            contract::shapes::Point {
                session_id: SessionId(from),
                seq: contract::Seq(seq),
                project: None,
            },
            parent,
            args.depth.unwrap_or(0),
            prompt,
            args.overrides,
            args.added,
            adopted,
            clock,
            &signals,
            process,
        );
    }
    // A delegate's stdin socketpair is its lifeline. The keeper answers the
    // fixed peer query but sends no delegate input (`docs/delegates.md`, "Lifetime").
    let parent = args
        .parent
        .zip(args.delegate_id)
        .map(|(session_id, delegate_id)| Parent {
            session_id: SessionId(session_id),
            delegate_id: contract::JobId(delegate_id),
        });
    if parent.is_some() {
        signals.lifeline(Box::new(std::io::stdin()), crate::keeper::lifeline_writer());
    }
    // The child session command carries the delegate's launch-time
    // folders: a fresh spawn marks them inherited, while a fork records
    // only the roots missing from its point-based history.
    new_session(
        SessionId(args.id),
        crate::per_run(args.model, args.overrides),
        args.env,
        args.prompt,
        parent.is_some(),
        args.worktree,
        adopted,
        clock,
        &signals,
        process,
        None,
        parent,
        args.supervised,
        args.added.clone(),
    )
}

/// One function prepares every new session (`docs/invocation.md`,
/// "Processes"): `fiber ask` and the internal session command differ
/// only in the id's source (minted vs `--id`), the workspace (the current
/// directory on entry, applied by chdir before the call) and the first
/// deliveries (prompt plus `close` vs an optional prompt). With `worktree`
/// the process arms, creates the worktree and enters it before the session
/// runs, then ends the worktree however the run went. Case sessions share
/// their clock and host script with extension setup and execution.
#[allow(
    clippy::too_many_arguments,
    reason = "session preparation carries worktree and case inputs to the shared runner"
)]
pub(crate) fn new_session(
    id: SessionId,
    overrides: Vec<String>,
    env: Vec<String>,
    prompt: Option<String>,
    one_turn: bool,
    worktree: bool,
    adopted: Option<Worktree>,
    clock: Arc<dyn contract::clock::Clock>,
    signals: &Arc<doors::Signals>,
    process: &crate::startup::Process,
    case_run: Option<Arc<extensions::case::CaseRun>>,
    parent: Option<Parent>,
    supervised: bool,
    inherited: Vec<PathBuf>,
) -> i32 {
    // One reads for the process: the worktree's `git worktree add` and
    // every startup credential read run through it, so one cancel reaches
    // them all. The guard drops after the worktree's isolation ends, and
    // cancels on every return, whatever the result.
    let reads = Arc::new(crate::switch::Reads::default());
    let _cancel = crate::switch::CancelOnDrop(Arc::clone(&reads));
    let clock = case_run.as_ref().map_or(clock, |case| case.session_clock());
    let case_inputs = case_run.map(|case| CaseInputs {
        host: case.host_script(),
        case_run: case,
    });
    if !worktree || adopted.is_some() {
        return match run_new(
            id,
            overrides,
            Vec::new(),
            env,
            prompt,
            one_turn,
            adopted,
            clock,
            signals,
            process,
            case_inputs,
            parent,
            None,
            reads,
            supervised,
            inherited,
        ) {
            Ok(code) => code,
            Err(failure) => report(signals, failure),
        };
    }
    // As `parts_with` would: a failure here leaves no session.
    let (home, launch) = match crate::startup::startup() {
        Ok(directories) => directories,
        Err(e) => return ask_failed(e),
    };
    // Its own reads: the worktree's `git worktree add` runs through them,
    // so a signal kills git and its hook together.
    shutdown::arm(signals, &reads);
    // No handle exists yet. A confined call of another session of this
    // project may end while the worktree registers, so the registration is
    // recorded as Fiber's own under the baseline lock.
    let protection = tools::ProtectedPaths::deferred(&home, &launch).ok();
    let isolation = match crate::delegates::registering(
        protection.as_deref(),
        &launch,
        || {
            doors::isolate(&launch, &home, &id, Arc::clone(&clock), &|command| {
                reads.command(command, crate::switch::COMMAND_BOUND, &*clock)
            })
        },
        |isolation| Some(isolation.path().to_path_buf()),
    ) {
        Ok(isolation) => isolation,
        Err(tools::Registering::Create(failure)) => {
            return report(signals, Failure::from(failure));
        }
        Err(tools::Registering::Protect(cause)) => {
            return report(
                signals,
                failed(
                    ErrorCode::IoFailed,
                    format!(
                        "The session's worktree was created but could not be recorded as protected: {cause}."
                    ),
                ),
            );
        }
    };
    if let Err(e) = std::env::set_current_dir(isolation.path()) {
        let failure = failed(
            ErrorCode::IoFailed,
            format!("{}: {e}", isolation.path().display()),
        );
        isolation.end();
        return report(signals, failure);
    }
    let worktree = isolation.worktree();
    let opened = isolation.opener();
    let result = run_new_with(
        id,
        overrides,
        env,
        prompt,
        one_turn,
        Some(worktree),
        clock,
        signals,
        process,
        case_inputs,
        parent,
        None,
        reads,
        Some(opened),
        supervised,
        inherited,
    );
    isolation.end();
    match result {
        Ok(code) => code,
        Err(failure) => report(signals, failure),
    }
}

/// The override entries that were applied at session start, in received order.
fn accepted_start_overrides(
    overrides: &[String],
    notices: &[contract::events::Notice],
) -> Vec<String> {
    let mut accepted = overrides.to_vec();
    for notice in notices {
        if notice.code != ErrorCode::ConfigKeyIgnored {
            continue;
        }
        let Some(text) = notice.message.strip_prefix("-c: ignored `") else {
            continue;
        };
        let Some((key, _)) = text.split_once('`') else {
            continue;
        };
        let Some(path) = config::path::parse(key) else {
            continue;
        };
        while remove_ignored_start_path(&mut accepted, &path) {}
    }
    accepted
}

/// Removes one ignored parsed path from an override, retaining object siblings.
fn remove_ignored_start_path(overrides: &mut Vec<String>, target: &[String]) -> bool {
    for index in (0..overrides.len()).rev() {
        let Some(arg) = overrides.get(index) else {
            continue;
        };
        let Some((key, text)) = arg.split_once('=') else {
            continue;
        };
        let Some(path) = config::path::parse(key) else {
            continue;
        };
        if let Some(suffix) = target.strip_prefix(path.as_slice()) {
            if suffix.is_empty() {
                overrides.remove(index);
                return true;
            }
            let mut value = serde_json::from_str(text)
                .unwrap_or_else(|_| serde_json::Value::String(text.to_owned()));
            if remove_ignored_nested_start_path(&mut value, suffix) {
                if let Some(entry) = overrides.get_mut(index) {
                    *entry = format!("{}={value}", config::path::display(&path));
                    return true;
                }
            }
        } else if path.starts_with(target) {
            overrides.remove(index);
            return true;
        }
    }
    false
}

fn remove_ignored_nested_start_path(value: &mut serde_json::Value, path: &[String]) -> bool {
    let Some((name, rest)) = path.split_first() else {
        return false;
    };
    let Some(object) = value.as_object_mut() else {
        return false;
    };
    if rest.is_empty() {
        object.remove(name).is_some()
    } else {
        object
            .get_mut(name)
            .is_some_and(|child| remove_ignored_nested_start_path(child, rest))
    }
}

/// Builds and runs the session with an optional worktree. Every `Err` is
/// reported by [`report`], after the worktree ends when one was created.
#[allow(
    clippy::too_many_arguments,
    reason = "session execution carries its isolation, case and startup inputs"
)]
pub(crate) fn run_new(
    id: SessionId,
    overrides: Vec<String>,
    recorded_notices: Vec<contract::events::Notice>,
    env: Vec<String>,
    prompt: Option<String>,
    one_turn: bool,
    worktree: Option<Worktree>,
    clock: Arc<dyn contract::clock::Clock>,
    signals: &Arc<doors::Signals>,
    process: &crate::startup::Process,
    case_inputs: Option<CaseInputs>,
    parent: Option<Parent>,
    rewound: Option<r#loop::Rewound>,
    reads: Arc<crate::switch::Reads>,
    supervised: bool,
    inherited: Vec<PathBuf>,
) -> Result<i32, Failure> {
    // Held by `run_new_with` for a fresh worktree, empty on every direct
    // call: taking leaves the slot empty, so a panic leaves nothing
    // behind either.
    let opened: Option<doors::WorktreeOpener> = OPENED.with(|cell| cell.take());
    let startup_overrides = overrides.clone();
    // Armed before the parts are read: from now a signal cancels the one
    // reads every startup credential command runs through.
    shutdown::arm(signals, &reads);
    let fiber_path = process.exe.clone()?;
    // Preserve whether this process was started as a delegate before its
    // parent provenance is consumed into `Start`.
    let admission = StartupAdmission::for_run(one_turn, parent.is_some());
    // A rewind's new session runs where the old one did, with the model,
    // credential and thinking level the old log's latest build recorded,
    // as a resume keeps its recorded ones (`docs/events.md`, "Rewind").
    // The diagnostic process: a one-turn run without a rewind or a parent
    // is an ask; a delegate child runs one turn but keeps the session's
    // identity, as does a rewind continuing its session's log.
    let diag_process = if one_turn && rewound.is_none() && parent.is_none() {
        log::diag::Process::Ask
    } else {
        log::diag::Process::Session
    };
    let mut parts = match &rewound {
        Some(start) => {
            let (home, workspace) = crate::startup::startup()?;
            let sessions = log::sessions_dir(&home, &worktree::project(&workspace));
            // The point's session lives beside the child, or in the
            // recorded parent project when the continuation names one: a
            // workspace move, or a rewind to a point in another project.
            // The source sessions directory, never the target's.
            let from_sessions = match &start.from.project {
                Some(key) => log::sessions_dir_for_key(&home, key).ok_or_else(|| {
                    failed(
                        ErrorCode::LogCorrupt,
                        format!(
                            "The continuation names a parent project `{key}` that is not one path component."
                        ),
                    )
                })?,
                None => sessions.clone(),
            };
            let from = log::SessionDir::new(&from_sessions, &start.from.session_id);
            let folded =
                r#loop::forked(from.path(), start.from.seq).map_err(|e| failed(e.code(), e))?;
            let thinking = folded
                .thinking
                .as_deref()
                .and_then(|level| level.parse::<contract::ThinkingLevel>().ok());
            let segments = log::history_to(from.path(), start.from.seq)
                .map_err(|error| failed(error.code(), error))?;
            // The fresh terminal has no child on disk yet, so its kind
            // comes from the continuation: a fork folds `Latest` as of the
            // point, a rewind at the parent's end.
            let seed = if start.how.is_fork() {
                crate::resume::fork_seed(&sessions, &segments)
            } else {
                crate::resume::chain_seed(&sessions, &segments)
            }
            .map_err(|error| failed(error.code(), error))?;
            let mut composed = parts_with_session(
                overrides,
                folded.model.as_deref(),
                folded.credential.as_deref(),
                thinking,
                Arc::clone(&clock),
                case_inputs.as_ref().map(|inputs| Arc::clone(&inputs.host)),
                Arc::clone(&reads),
                diag_process,
                seed,
                crate::session_extensions::RepositoryScope::default(),
                crate::parts::SessionLaunch {
                    id: id.clone(),
                    reason: if start.how.is_fork() {
                        contract::events::ExtensionReason::Fork
                    } else {
                        contract::events::ExtensionReason::Rewind
                    },
                    event_cursor: 0,
                    env: Vec::new(),
                },
                fiber_path.clone(),
            )?;
            // The continuation keeps what the point's history saw, as a
            // resume does (`docs/tools.md`, "Stale files").
            composed.seen_files = folded.seen_files().clone();
            composed
        }
        None => {
            let overrides_for_fix = overrides.clone();
            parts_with_session(
                overrides,
                None,
                None,
                None,
                Arc::clone(&clock),
                case_inputs.as_ref().map(|inputs| Arc::clone(&inputs.host)),
                Arc::clone(&reads),
                diag_process,
                extensions::StateSeed::new(),
                crate::session_extensions::RepositoryScope::default(),
                crate::parts::SessionLaunch {
                    id: id.clone(),
                    reason: contract::events::ExtensionReason::New,
                    event_cursor: 0,
                    env: env.clone(),
                },
                fiber_path.clone(),
            )
            .map_err(|failure| ::cli::with_fix(failure, &overrides_for_fix))?
        }
    };
    parts.mcp.notices.extend(recorded_notices);
    let startup_overrides = accepted_start_overrides(&startup_overrides, &parts.mcp.notices);
    let workspace_start = WorkspaceStart::new(worktree, opened)?;
    let start = match (parent, rewound) {
        (Some(parent), None) => Start::Delegate {
            id: id.clone(),
            parent,
            workspace: workspace_start,
            inherited,
        },
        (_, Some(continuation)) => Start::Rewound {
            id: id.clone(),
            continuation,
            workspace: workspace_start,
            inherited,
        },
        (None, None) => Start::New {
            id: id.clone(),
            workspace: workspace_start,
            supervised,
            case_inputs,
            inherited,
        },
    };
    let inputs = SessionInputs {
        prompt,
        admission,
        start,
        fiber_path: fiber_path.clone(),
        reads,
        overrides: startup_overrides,
    };
    assemble_session(parts, inputs, signals, process)
}

/// A fresh start's variant values for the loop the turn runs.
struct FreshSeed {
    parent: Option<Parent>,
    rewound: Option<r#loop::Rewound>,
    worktree: Option<Worktree>,
    inherited: Vec<PathBuf>,
}

/// One start's assembly values: the resume carries its open log and fold,
/// a fresh start its variant values, so the two paths cannot drift apart.
struct Assembly {
    id: SessionId,
    workspace: PathBuf,
    sessions: PathBuf,
    dir: log::SessionDir,
    clock: Arc<dyn contract::clock::Clock>,
    opened: Option<doors::WorktreeOpener>,
    supervised: bool,
    case_attended: bool,
    case_inputs: Option<CaseInputs>,
    seed: Seed,
}

enum Seed {
    Resume {
        log: Arc<Log>,
        folded: Box<r#loop::Resumed>,
        handover: Option<crate::keeper::Handover>,
    },
    Fresh(Box<FreshSeed>),
}

struct IdentityWorker {
    cancel: Arc<AtomicBool>,
    done: Arc<(Mutex<bool>, Condvar)>,
    join: JoinHandle<()>,
}

/// Starts the fresh session's repository identity read after `session_started`
/// and joins it before the process writes its terminal line.
pub(crate) struct WorkspaceIdentityWrite {
    log: Arc<Log>,
    workspace: PathBuf,
    clock: Arc<dyn contract::clock::Clock>,
    started: AtomicBool,
    worker: Mutex<Option<IdentityWorker>>,
}

impl WorkspaceIdentityWrite {
    pub(crate) fn new(
        log: Arc<Log>,
        workspace: PathBuf,
        clock: Arc<dyn contract::clock::Clock>,
    ) -> Self {
        Self {
            log,
            workspace,
            clock,
            started: AtomicBool::new(false),
            worker: Mutex::new(None),
        }
    }

    /// Starts the one background read after the session's opening line.
    pub(crate) fn start(&self) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let thread_cancel = Arc::clone(&cancel);
        let thread_done = Arc::clone(&done);
        let workspace = self.workspace.clone();
        let log = Arc::clone(&self.log);
        let spawned = std::thread::Builder::new()
            .name("fiber-workspace-identity".to_owned())
            .spawn(move || {
                if let Some(root_commits) =
                    worktree::root_commits_cancelled(&workspace, &thread_cancel)
                    && !thread_cancel.load(Ordering::SeqCst)
                {
                    let event = Event::WorkspaceIdentified(WorkspaceIdentified { root_commits });
                    if let Err(error) = log.append(&event, None, None) {
                        crate::report_workspace_identity_failure(format_args!(
                            "could not append workspace identity event: {error}"
                        ));
                    }
                }
                let (finished, changed) = &*thread_done;
                *support::lock(finished) = true;
                changed.notify_all();
            });
        if let Ok(join) = spawned {
            *support::lock(&self.worker) = Some(IdentityWorker { cancel, done, join });
        }
    }

    /// Waits one second for the read, then cancels Git and joins the worker.
    pub(crate) fn finish(&self) {
        let Some(worker) = support::lock(&self.worker).take() else {
            return;
        };
        let until = self.clock.now() + Duration::from_secs(1);
        let (finished, changed) = &*worker.done;
        let mut finished = support::lock(finished);
        while !*finished && self.clock.now() < until {
            finished = support::clock::park(
                self.clock.as_ref(),
                Some(until),
                None,
                changed,
                finished,
                |finished| *finished,
            )
            .unwrap_or_else(|| unreachable!("the clock wait always returns its guard"));
        }
        let completed = *finished;
        drop(finished);
        if !completed {
            worker.cancel.store(true, Ordering::SeqCst);
        }
        if worker.join.join().is_err() {
            crate::report_workspace_identity_failure("workspace identity writer thread panicked");
        }
    }
}

/// Starts a fresh top-level loop with the session's accepted environment.
/// Both assembly paths use this dispatch so supervised starts cannot fall
/// through to the plain loop.
fn start_fresh_loop(
    session: r#loop::Session,
    worktree: Option<Worktree>,
    env: Vec<String>,
    overrides: Vec<String>,
    supervised: bool,
) -> Result<Loop, r#loop::Error> {
    if supervised {
        Loop::supervised_with_env(session, worktree, env, overrides)
    } else {
        Loop::start_with_env(session, worktree, env, overrides)
    }
}

/// One function assembles every session after its [`Parts`] are built:
/// the single exhaustive [`Start`] dispatch feeds one body.
pub(crate) fn assemble_session(
    parts: Parts,
    inputs: SessionInputs,
    signals: &Arc<doors::Signals>,
    process: &crate::startup::Process,
) -> Result<i32, Failure> {
    let SessionInputs {
        prompt,
        admission: startup_admission,
        start,
        fiber_path,
        reads,
        overrides,
    } = inputs;
    let one_turn = startup_admission != StartupAdmission::Serve;
    let Parts {
        sources,
        provider,
        observe,
        reviewer_observe,
        diag,
        model,
        prompt: mut prompt_inputs,
        reviewer,
        reviewer_enabled,
        limits,
        reviewer_notes,
        budget,
        retry,
        compaction,
        idle,
        warm,
        caps,
        shell_read_only,
        sandbox,
        protection,
        session_env,
        home,
        project,
        workspace,
        sessions,
        repository,
        credential_files,
        extensions,
        locks,
        mut mcp,
        pending_mcp,
        switching,
        switchable,
        resolve,
        web_search,
        seen_files,
    } = parts;
    let assembly = match start {
        Start::Resume(resume) => {
            let id = resume.id();
            let sessions = resume.sessions()?.to_path_buf();
            let ResumeStart {
                dir,
                log,
                mut folded,
                opened,
                handover,
            } = resume;
            let clock = Arc::clone(&process.clock);
            // The settle reports each orphaned delegate's worktree through
            // the session's own inspection: a resumed run reports only,
            // never removes.
            folded.settle_finish = Some(crate::delegates::worktree_finisher(&home, &clock));
            Assembly {
                id,
                workspace: PathBuf::from(&folded.workspace),
                sessions,
                dir,
                clock,
                opened,
                supervised: folded.supervised,
                // A resume restores the flag from the log's first line: a
                // supervised resume stays unanswerable even when a person
                // drives it (`docs/permissions.md`, "Supervised sessions").
                case_attended: true,
                case_inputs: None,
                seed: Seed::Resume {
                    log,
                    folded: Box::new(folded),
                    handover,
                },
            }
        }
        fresh @ Start::New { .. }
        | fresh @ Start::Delegate { .. }
        | fresh @ Start::Rewound { .. } => {
            let (id, worktree, opened, supervised, case_inputs, parent, rewound, inherited) =
                match fresh {
                    Start::New {
                        id,
                        workspace,
                        supervised,
                        case_inputs,
                        inherited,
                    } => {
                        let worktree = workspace.worktree().cloned();
                        let opened = workspace.opened().cloned();
                        (
                            id,
                            worktree,
                            opened,
                            supervised,
                            case_inputs,
                            None,
                            None,
                            inherited,
                        )
                    }
                    Start::Delegate {
                        id,
                        parent,
                        workspace,
                        inherited,
                    } => {
                        let worktree = workspace.worktree().cloned();
                        let opened = workspace.opened().cloned();
                        (
                            id,
                            worktree,
                            opened,
                            false,
                            None,
                            Some(parent),
                            None,
                            inherited,
                        )
                    }
                    Start::Rewound {
                        id,
                        continuation,
                        workspace,
                        inherited,
                    } => {
                        let worktree = workspace.worktree().cloned();
                        let opened = workspace.opened().cloned();
                        (
                            id,
                            worktree,
                            opened,
                            false,
                            None,
                            None,
                            Some(continuation),
                            inherited,
                        )
                    }
                    Start::Resume(_) => unreachable!("a resumed start cannot assemble as new"),
                };
            let clock = case_inputs
                .as_ref()
                .map_or(Arc::clone(&process.clock), |inputs| {
                    inputs.case_run.session_clock()
                });
            log::crash::attach(&id);
            let dir = log::SessionDir::new(&sessions, &id);
            // A session case with nobody attached denies where it would ask a
            // person, as a headless run does: only the person fallback is removed,
            // so `attended: false` with a reviewer still allows through it.
            let case_attended = case_inputs
                .as_ref()
                .is_none_or(|inputs| inputs.case_run.attended());
            Assembly {
                id,
                workspace,
                sessions,
                dir,
                clock,
                opened,
                supervised,
                case_attended,
                case_inputs,
                seed: Seed::Fresh(Box::new(FreshSeed {
                    parent,
                    rewound,
                    worktree,
                    inherited,
                })),
            }
        }
    };
    let Assembly {
        id,
        workspace,
        sessions,
        dir,
        clock,
        opened,
        supervised,
        case_attended,
        case_inputs,
        seed,
    } = assembly;
    // A resumed process keeps the mode in the session's initial events. A
    // continuation loop writes its inherited preamble itself, so it records
    // a disabled mode before that preamble rather than here after construction.
    let write_reviewer_disabled = matches!(&seed, Seed::Fresh(fresh) if fresh.rewound.is_none());
    let log = match &seed {
        Seed::Resume { log, .. } => Some(Arc::clone(log)),
        Seed::Fresh(_) => None,
    };
    // The session directory's log: the opening message's environment
    // names it.
    prompt_inputs.session_log = dir.events().display().to_string();
    // Jobs live and die with the process: the registry starts empty
    // on a resume too (`docs/tools.md`, "Background jobs").
    let (job_emit, jobs) = match &log {
        Some(log) => (
            None,
            jobs::Registry::new(
                dir.artifacts(),
                Arc::clone(&clock),
                Arc::new(log::WeakEmit::new(log)) as _,
            ),
        ),
        None => {
            let (emit, jobs) = late_emit::registry(&dir, &clock);
            (Some(emit), jobs)
        }
    };
    shutdown::arm(signals, &reads);
    // Every session declares `delegate_spawn`, resumed ones too,
    // parented to themselves: a delegate re-executes this binary.
    let crate::switch::quota::QuotaReaders {
        door: quota,
        model: model_quota,
        notice,
    } = switching.quota_readers();
    crate::keeper::check_keeper_once(&fiber_path)?;
    let delegates = crate::delegates::Delegates::new(
        fiber_path.clone(),
        home.clone(),
        id.clone(),
        workspace.clone(),
        sessions.clone(),
        jobs.clone(),
        Arc::clone(&clock),
        resolve,
        Arc::clone(&sandbox),
        sources.overrides.clone(),
    )
    .with_reviewer_enabled(reviewer_enabled)
    .with_quota(model_quota)
    .with_protection(Arc::clone(&protection));
    // Before the log exists: a failure here, such as not finding the running
    // binary, leaves no session line; every server starts with the session too.
    // The `skill` tool answers from the loop's set: the reader shares it,
    // so a skill added after the opening stays unknown until the listing
    // has it (`docs/system-prompt.md`, "Added and removed skills").
    let skill_set = r#loop::SkillSet::new(prompt_inputs.clone(), &workspace);
    let skills: Arc<dyn contract::skills::Skills> = Arc::new(skill_set.reader());
    let web_search =
        crate::builtin::web_search(web_search.as_deref(), extensions.search_backend().as_ref())?;
    // The connection timing rides the session's MCP starts at debug; at
    // info no callable is built, so starting costs the one level check.
    let timing = if diag.debugging() {
        Some(diag.timings())
    } else {
        None
    };
    // The log is already open on a resume: install the writer before
    // any append the resumed process makes.
    if let (Some(log), Some(_)) = (&log, &timing) {
        log.install_timing(Arc::clone(&diag));
    }
    // The create line's writer opens here, before the session file
    // attaches: a kept present worktree has no opener, so it writes
    // none. At `info` there is no timing, so nothing opens.
    if let (Some(timing), Some(opened)) = (&timing, &opened) {
        opened(timing);
    }
    // The registry is built above, before any tool runs: installing the
    // session's timing times a background start as `jobs.start`.
    if let Some(timing) = &timing {
        jobs.install_timing(Arc::clone(timing));
    }
    let pending_mcp = match pending_mcp {
        Some(pending) => pending,
        None => {
            let _ = extensions.finish_processes(&support::cancel::Token::new());
            return Err(failed(ErrorCode::IoFailed, "MCP startup was not prepared"));
        }
    };
    // The session's sink observes each `web_fetch` request at debug; at
    // any other level the fetch stays silent.
    let debug = diag
        .debugging()
        .then(|| Arc::clone(&diag) as Arc<dyn DebugLog>);
    let (pending_tools, mut joined) = match &seed {
        Seed::Resume { .. } => {
            // Resumes keep their existing join order: startup is complete
            // before the resumed door opens.
            let joined = match mcp_servers::session_tools(
                fiber_path.clone(),
                id.clone(),
                session_env.clone(),
                &home,
                &workspace,
                &dir.artifacts(),
                &clock,
                &jobs,
                &locks,
                &project,
                pending_mcp,
                web_search,
                &delegates,
                skills,
                extensions.tools(),
                timing.clone(),
                debug.clone(),
                shell_read_only.clone(),
                sandbox.clone(),
                Some(protection),
                seen_files,
            ) {
                Ok(joined) => joined,
                Err(failure) => {
                    let _ = extensions.finish_processes(&support::cancel::Token::new());
                    return Err(failure);
                }
            };
            (None, Some(joined))
        }
        Seed::Fresh(_) => {
            let pending_tools = match mcp_servers::session_tools_pending(
                fiber_path.clone(),
                id.clone(),
                session_env.clone(),
                &home,
                &workspace,
                &dir.artifacts(),
                &clock,
                &jobs,
                &locks,
                &project,
                pending_mcp,
                web_search,
                &delegates,
                skills,
                extensions.tools(),
                timing.clone(),
                debug.clone(),
                shell_read_only.clone(),
                sandbox.clone(),
                Some(protection),
                seen_files,
            ) {
                Ok(pending) => pending,
                Err(failure) => {
                    let _ = extensions.finish_processes(&support::cancel::Token::new());
                    return Err(failure);
                }
            };
            (Some(pending_tools), None)
        }
    };
    let (infos, driver, keeper, images) = match (&pending_tools, &joined) {
        (Some(pending), None) => (
            pending.early_infos.clone(),
            Arc::clone(&pending.driver),
            Arc::clone(&pending.keeper),
            Arc::clone(&pending.images),
        ),
        (None, Some((_, infos, driver, servers))) => (
            infos.clone(),
            Arc::clone(driver),
            Arc::clone(&servers.keeper),
            Arc::clone(&servers.images),
        ),
        _ => unreachable!("one session tool startup path is selected"),
    };
    let delegates = Arc::new(delegates);
    let permissions = ask_permissions(
        &home,
        &project,
        workspace.to_string_lossy().into_owned(),
        credential_files,
        &clock,
    );
    let offer = Arc::new(extensions::SessionOffer::new(
        &home,
        &project,
        &workspace,
        crate::session_extensions::fetch(&clock),
    ));
    // Socket preparation belongs to this session even while MCP startup
    // diagnostics remain process-scoped.
    let socket_timing = timing.as_ref().map(|_| {
        let socket_diag = log::diag::Diag::new(
            &home,
            log::diag::Process::Session,
            log::diag::Level::Debug,
            Arc::clone(&clock),
        );
        socket_diag.attach(&id);
        socket_diag.timings()
    });
    let opened = match log {
        Some(log) => Session::resume_with_timing(
            &home,
            dir.path(),
            &log,
            Arc::clone(&clock),
            infos.clone(),
            Box::new(io::stdout()),
            socket_timing,
        )
        .map(|session| (log, session)),
        None => {
            let identity = worktree::project(&workspace);
            config::ensure_project_layout(&home, &identity)
                .map_err(|error| failed(error.code(), error))?;
            let log = match Log::create(&sessions, id.clone(), Arc::clone(&clock)) {
                Ok(log) => Arc::new(log),
                Err(e) => {
                    let _ = extensions.finish_processes(&support::cancel::Token::new());
                    return Err(failed(e.code(), e));
                }
            };
            // `Log::create` writes no event line: installing before any append
            // times every write the process makes.
            if timing.is_some() {
                log.install_timing(Arc::clone(&diag));
            }
            // A fresh assembly holds the late emit: the registry built
            // above learns the writer now that the log exists.
            if let Some(emit) = job_emit {
                emit.set(Arc::new(log::WeakEmit::new(&log)) as _);
            }
            let event_output: Box<dyn io::Write + Send> = if case_inputs.is_some() {
                Box::new(io::sink())
            } else {
                Box::new(io::stdout())
            };
            Session::open_with_timing(
                &home,
                dir.path(),
                &log,
                Arc::clone(&clock),
                infos.clone(),
                event_output,
                socket_timing,
            )
            .map(|session| (log, session))
        }
    };
    let (log, session) = match opened {
        Ok(opened) => opened,
        Err(error) => {
            if let Some((_, _, _, servers)) = &joined {
                servers.servers.stop();
            } else {
                let _ = extensions.finish_processes(&support::cancel::Token::new());
            }
            return Err(Failure::from(error));
        }
    };
    let _keeper_completions = keeper.observe(&log);
    if let Some(query) = signals.lifeline_query() {
        session.lifeline_query(query);
    }
    let handed_peers = Arc::clone(&keeper);
    session.handover_peers(Arc::new(move || handed_peers.handover_peers()));
    session.shell(driver);
    session.notes_workspace(workspace.clone());
    session.jobs(jobs.clone());
    session.repository_code(Arc::clone(&offer) as Arc<dyn contract::repository::RepositoryCode>);
    session.images(Arc::clone(&images));
    session.hooks(Arc::clone(&extensions) as Arc<dyn contract::hook::Hooks>);
    session.extensions(Arc::clone(&extensions) as Arc<dyn contract::extension::ExtensionDoor>);
    extensions.emit_to(Arc::new(log::WeakEmit::new(&log)));
    extensions.drive_to(session.driver());
    if let Some(pending_tools) = pending_tools {
        let startup_providers = mcp_servers::StartupProviders::new(
            sources.clone(),
            pending_tools.progress(),
            &log,
            debug.clone(),
        );
        let startup_names = pending_tools.session_start_names();
        let reconnect_flights = session.reconnect_flights();
        let startup_flights = StartupFlights::seed(Arc::clone(&reconnect_flights), startup_names);
        session.mcp_servers(Arc::clone(&startup_providers.refresh));
        session.mcp_login(Arc::clone(&startup_providers.login));

        let fresh = match seed {
            Seed::Fresh(fresh) => *fresh,
            Seed::Resume { .. } => {
                let failure = failed(
                    ErrorCode::IoFailed,
                    "MCP startup was deferred for a resumed session",
                );
                startup_flights.clear();
                startup_providers.fail(failure.clone());
                let _ = extensions.finish_processes(&support::cancel::Token::new());
                provisional_close(session, Arc::clone(&log), dir.path(), &keeper);
                return Err(failure);
            }
        };
        let FreshSeed {
            parent,
            rewound,
            worktree,
            inherited,
        } = fresh;
        let switching = {
            switching.set_delegates(&delegates);
            Arc::new(switching.diagnostics(Arc::clone(&diag)))
        };
        let host_model = Arc::new(crate::model_host::ModelHost::new(
            switching.reacher(Arc::new(crate::connect)),
            budget,
            &retry,
            dir.path().to_path_buf(),
            id.clone(),
        ));
        extensions.model_to(host_model.clone());
        extensions
            .delegate_to(Arc::clone(&delegates) as Arc<dyn contract::extension::HostDelegate>);
        let answerable = effective_answerable(!one_turn && case_attended, supervised);
        extensions.answerable(answerable);
        extensions.browse_with(
            Arc::new(extensions::SystemBrowser::default()),
            session.attended(),
        );
        session.skills(r#loop::skills(&prompt_inputs, &workspace));
        session.quota(quota);
        let current = Arc::new(crate::session_extensions::Current::new(extensions));
        let (commands_refresh, commands_sync) =
            command_update_wiring(&current, &session, &skill_set);
        session.personal_source_check(crate::prompt_files::personal_source_check(
            prompt_inputs.home.clone(),
            prompt_inputs.agents_home.clone(),
            Arc::clone(&prompt_inputs.clock),
        ));
        let cancel = Arc::new(r#loop::TurnCancel::default());
        if let Some(code) =
            shutdown::start(signals, &cancel, &session, jobs.clone(), switching.reads())
        {
            startup_flights.clear();
            startup_providers.fail(failed(
                ErrorCode::Closing,
                "The session closed before MCP startup finished.",
            ));
            let _ = current
                .get()
                .finish_processes(&support::cancel::Token::new());
            provisional_close(session, Arc::clone(&log), dir.path(), &keeper);
            return Ok(code);
        }
        let case_driver = case_inputs.as_ref().and_then(|inputs| {
            let case = &inputs.case_run;
            let mut watcher = log.watch_all();
            let events = Box::new(move |wait| {
                watcher
                    .recv_timeout(wait)
                    .map(|result| result.map_err(|error| error.to_string()))
            });
            let case_cancel: Arc<dyn Fn() + Send + Sync> = {
                let cancel = Arc::clone(&cancel);
                Arc::new(move || {
                    cancel.cancel();
                })
            };
            match case.start(session.driver(), events, case_cancel) {
                Ok(driver) => Some(driver),
                Err(error) => {
                    case.record_failure(error.to_string());
                    None
                }
            }
        });
        let case_fallback = case_inputs.is_some() && case_driver.is_none();
        let startup_admission = if case_fallback {
            StartupAdmission::Ask
        } else {
            startup_admission
        };
        let run_one_turn = startup_admission != StartupAdmission::Serve;
        let mut startup_failure = None;
        let mut joined_servers = None;
        let workspace_identity = Arc::new(WorkspaceIdentityWrite::new(
            Arc::clone(&log),
            workspace.clone(),
            Arc::clone(&clock),
        ));
        let identity_start = Arc::clone(&workspace_identity);
        let code = run_turn(
            &session,
            &log,
            dir.path(),
            prompt,
            startup_admission,
            Arc::clone(&cancel),
            &diag,
            &current,
            Some(workspace_identity),
            |inbox, cancel, slot| {
                let (tools, infos, _driver, session_servers) = match pending_tools.join() {
                    Ok(joined) => joined,
                    Err(failure) => {
                        startup_providers.fail(failure.clone());
                        startup_flights.clear();
                        cancel.cancel();
                        startup_failure = Some(failure);
                        return Ok(Some(1));
                    }
                };
                startup_flights.clear();
                let declare = session.declarer();
                // Every early row is in the joined set from session_tools_pending, so these declarations replace each one.
                for info in &infos {
                    declare(&info.name, Some(info.clone()));
                }
                diag.attach(&id);
                let hosted_stands = crate::switch::hosted_stands(&tools);
                let forget = Arc::clone(&session_servers.forget);
                let prompt_rows = session_servers.prompts.commands();
                let listed = r#loop::commands(
                    &prompt_inputs,
                    &workspace,
                    &prompt_rows,
                    &current.get().commands(),
                );
                mcp.notices.extend(listed.notices);
                skill_set.sync_commands(&listed.runnable);
                session.commands(listed.rows);
                let door = crate::switch::Door {
                    declare: session.declarer(),
                    hosted_stands,
                    backend: current.get().search_backend(),
                };
                let readers = switching
                    .credential_readers(switching.clone().closure(door), model.reference.clone());
                let switcher = readers.prepare;
                session.credentials(readers.labels, readers.admitted);
                let (reload, load, servers, prompts, server_failures) = crate::reload::State::new(
                    sources,
                    prompt_inputs.clone(),
                    current.clone(),
                    switching.clone(),
                    &tools,
                    &session,
                    host_model,
                    Arc::clone(&delegates) as Arc<dyn contract::extension::HostDelegate>,
                    Arc::clone(&delegates),
                    session_servers,
                    answerable,
                    log.clone(),
                    diag.clone(),
                    shell_read_only,
                    sandbox,
                    std::sync::Arc::new(std::sync::Mutex::new(repository)),
                    commands_sync,
                );
                startup_providers.settle(Arc::clone(&servers), &server_failures);
                joined_servers = Some(Arc::clone(&servers));
                let providers = reload.mcp_providers_startup(startup_providers.clone());
                let written =
                    crate::session_extensions::startup_written(&current.get(), &mcp.notices);
                let sandbox = reload.sandbox.clone();
                let workspace = reload.sources.workspace.clone();
                let ((reloader, late), latch) = reload.preparers_with_latch(written);
                let sandbox_apply = crate::settings::sandbox_toggle(&sandbox, &workspace, latch);
                let inbox_wake = session.inbox_wake();
                let rewrites = session.rewrites();
                let admission = session.admission();
                let steering = session.steering();
                let fetch_prompts = prompts.clone();
                let fetch: r#loop::FetchPrompt = Arc::new(move |server, prompt, text, cancel| {
                    fetch_prompts.get(server, prompt, text, cancel)
                });
                let loop_session = r#loop::Session {
                    log: Arc::clone(&log),
                    provider,
                    model,
                    prompt: prompt_inputs,
                    inbox,
                    tools: r#loop::capped(tools, &caps),
                    permissions,
                };
                let started = match signals.commit(|| {
                    let started = match (rewound, parent) {
                        (Some(mut start), _) => {
                            let is_fork = start.how.is_fork();
                            start.how = start.how.with_reviewer_enabled(reviewer_enabled);
                            if is_fork {
                                Loop::fork_with_added(loop_session, start, worktree, inherited)
                            } else {
                                Loop::rewound_with_worktree(loop_session, start, worktree)
                            }
                        }
                        (None, Some(parent)) => {
                            Loop::delegate_with_added(loop_session, parent, worktree, inherited)
                        }
                        (None, None) => start_fresh_loop(
                            loop_session,
                            worktree,
                            session_env.clone(),
                            overrides.clone(),
                            supervised,
                        ),
                    };
                    started.and_then(|looped| {
                        identity_start.start();
                        r#loop::fiber_started(&log, env!("CARGO_PKG_VERSION"), false)?;
                        crate::session_extensions::written(&log, &current.get())?;
                        let notices =
                            crate::session_extensions::unwritten(mcp.notices, &current.get());
                        r#loop::mcp_servers_started(&log, server_failures, notices)?;
                        Ok(looped)
                    })
                }) {
                    Err(code) => return Ok(Some(code)),
                    Ok(started) => started,
                };
                finish(
                    started.map(|looped| {
                        let looped =
                            session_extensions::hooked(looped.jobs(jobs).quota(notice), &current);
                        let looped = session_extensions::released(looped, Arc::clone(&current));
                        looped
                            .diagnostics(Arc::clone(&diag))
                            .observed(observe)
                            .reviewer_observed(reviewer_observe)
                            .reviewer_notes(reviewer_notes)
                            .compaction(compaction)
                            .on_compaction(forget)
                            .switcher(switcher, switchable)
                            .reloader(reloader)
                            .sandbox_apply(sandbox_apply)
                            .reconnector(providers.reconnect)
                            .late_extensions(late)
                            .repository_code(offer)
                            .approved_code(load)
                            .skill_set(skill_set)
                            .commands_refresh(commands_refresh)
                            .server_prompts(r#loop::ServerPrompts {
                                rows: prompt_rows,
                                fetch,
                            })
                            .inbox_wake(inbox_wake)
                            .on_rewrite(rewrites)
                            .admission(admission)
                            .steering(steering)
                            .tool_search(crate::builtin::tool_search_factory())
                            .tool_rows(crate::builtin::tool_rows(
                                session.declarer(),
                                session.state_setter(),
                            ))
                    }),
                    &log,
                    reviewer_enabled,
                    write_reviewer_disabled,
                    budget,
                    idle,
                    warm,
                    !run_one_turn && case_attended,
                    supervised,
                    reviewer,
                    limits,
                    retry,
                    cancel,
                    slot,
                )
                .map(|()| None)
            },
        );
        if let Some(case_driver) = case_driver {
            match case_driver.join() {
                Ok(()) => {}
                Err(_) => {
                    if let Some(inputs) = &case_inputs {
                        inputs
                            .case_run
                            .record_failure("the case driver panicked".to_owned());
                    }
                }
            }
        }
        if let Some(failure) = startup_failure {
            let _ = current
                .get()
                .finish_processes(&support::cancel::Token::new());
            startup_flights.clear();
            provisional_close(session, Arc::clone(&log), dir.path(), &keeper);
            return Err(failure);
        }
        if let Some(servers) = joined_servers {
            servers.stop();
        }
        return close_result(
            Ok(code),
            (
                session,
                log,
                &home,
                dir.path(),
                &workspace,
                &*clock,
                &keeper,
            ),
        );
    }
    // Keep MCP startup diagnostics process-scoped until its join; the socket
    // timer above has its own session-scoped diagnostic writer.
    diag.attach(&id);
    let (tools, _infos, _joined_driver, session_servers) = joined.take().ok_or_else(|| {
        failed(
            ErrorCode::IoFailed,
            "MCP session tools were not joined during startup",
        )
    })?;
    let forget = Arc::clone(&session_servers.forget);
    let hosted_stands = crate::switch::hosted_stands(&tools);
    // The jobs a keeper still runs are this session's again: recorded
    // in the registry, whose inbox is wired, and no longer candidates
    // for `orphaned`. Their runners start just before the first turn.
    let (seed, handed) = match seed {
        Seed::Resume {
            log,
            mut folded,
            mut handover,
        } => {
            let handed = match handover.take() {
                Some(handover) if !handover.running().is_empty() => {
                    match crate::keeper_restore::take(
                        &keeper,
                        &jobs,
                        &dir,
                        handover,
                        &clock,
                        folded.as_mut(),
                    ) {
                        Ok(handed) => Some(handed),
                        Err(error) => {
                            session_servers.servers.stop();
                            return Err(failed(
                                ErrorCode::IoFailed,
                                format!(
                                    "The jobs the keeper held could not be taken back: {error}."
                                ),
                            ));
                        }
                    }
                }
                Some(handover) => {
                    // A keeper with nothing left to hand over has released the log and exits.
                    drop(handover);
                    None
                }
                None => None,
            };
            (
                Seed::Resume {
                    log,
                    folded,
                    handover,
                },
                handed,
            )
        }
        Seed::Fresh(fresh) => (Seed::Fresh(fresh), None),
    };
    // The model switch rebuilds the delegate resolver around its
    // model when it applies; hand it the session's delegates first.
    switching.set_delegates(&delegates);
    let switching = Arc::new(switching.diagnostics(Arc::clone(&diag)));
    let host_model = Arc::new(crate::model_host::ModelHost::new(
        switching.reacher(Arc::new(crate::connect)),
        budget,
        &retry,
        dir.path().to_path_buf(),
        id.clone(),
    ));
    extensions.model_to(host_model.clone());
    extensions.delegate_to(Arc::clone(&delegates) as Arc<dyn contract::extension::HostDelegate>);
    let answerable = effective_answerable(!one_turn && case_attended, supervised);
    extensions.answerable(answerable);
    extensions.browse_with(
        Arc::new(extensions::SystemBrowser::default()),
        session.attended(),
    );
    session.skills(r#loop::skills(&prompt_inputs, &workspace));
    // The session's MCP prompt rows, tagged with each server's name:
    // the `commands` answer lists them beside skills, and `/name` runs
    // them through the fetch below (`docs/mcp.md`, "Prompts and
    // resources"). Shadowed prompts join the startup notices.
    let prompt_rows = session_servers.prompts.commands();
    let listed = r#loop::commands(
        &prompt_inputs,
        &workspace,
        &prompt_rows,
        &extensions.commands(),
    );
    mcp.notices.extend(listed.notices);
    // The turn-start check measures the runnable set against these
    // rows, so an added skill or template still refreshes them.
    skill_set.sync_commands(&listed.runnable);
    session.commands(listed.rows);
    session.quota(quota);
    let door = crate::switch::Door {
        declare: session.declarer(),
        hosted_stands,
        backend: extensions.search_backend(),
    };
    let current = Arc::new(crate::session_extensions::Current::new(extensions));
    let (commands_refresh, commands_sync) = command_update_wiring(&current, &session, &skill_set);
    let readers =
        switching.credential_readers(switching.clone().closure(door), model.reference.clone());
    session.credentials(readers.labels, readers.admitted);
    let switcher = readers.prepare;
    let (reload, load, servers, prompts, server_failures) = crate::reload::State::new(
        sources,
        prompt_inputs.clone(),
        current.clone(),
        switching.clone(),
        &tools,
        &session,
        host_model,
        Arc::clone(&delegates) as Arc<dyn contract::extension::HostDelegate>,
        Arc::clone(&delegates),
        session_servers,
        answerable,
        log.clone(),
        diag.clone(),
        shell_read_only,
        sandbox,
        std::sync::Arc::new(std::sync::Mutex::new(repository)),
        commands_sync,
    );
    // Every notice the startup already wrote, including the ones
    // `mcp_servers_started` writes after this read: the late preparer
    // drops the ones it would repeat and keeps the new ones.
    let written = crate::session_extensions::startup_written(&current.get(), &mcp.notices);
    let providers = reload.mcp_providers(&server_failures);
    let sandbox = reload.sandbox.clone();
    let workspace = reload.sources.workspace.clone();
    let ((reloader, late), latch) = reload.preparers_with_latch(written);
    let sandbox_apply = crate::settings::sandbox_toggle(&sandbox, &workspace, latch);
    session.mcp_servers(providers.refresh);
    session.mcp_login(providers.login);
    session.personal_source_check(crate::prompt_files::personal_source_check(
        prompt_inputs.home.clone(),
        prompt_inputs.agents_home.clone(),
        Arc::clone(&prompt_inputs.clock),
    ));
    let cancel = Arc::new(r#loop::TurnCancel::default());
    // A signal while armed: nothing was written, so the log stays as
    // it was. The commit below decides the window between `start`
    // and the first write: a recorded signal exits with its code.
    let reads = switching.reads();
    if let Some(code) = shutdown::start(signals, &cancel, &session, jobs.clone(), reads) {
        servers.stop();
        return close_result(
            Ok(code),
            (
                session,
                log,
                &home,
                dir.path(),
                &workspace,
                &*clock,
                &keeper,
            ),
        );
    }
    // Only a resume writes its opening before the turn: the loop it
    // continues was built by the earlier process.
    if matches!(&seed, Seed::Resume { .. }) {
        match signals.commit(|| {
            r#loop::fiber_started(&log, env!("CARGO_PKG_VERSION"), true)
                .and_then(|()| crate::session_extensions::written(&log, &current.get()))
                .and_then(|()| {
                    // The providers load reports the same shadow the
                    // session's load reported: `written` wrote that half.
                    // Only one opening runs, so this resume-only write clones them.
                    let notices =
                        crate::session_extensions::unwritten(mcp.notices.clone(), &current.get());
                    r#loop::mcp_servers_started(&log, server_failures.clone(), notices)
                })
        }) {
            Err(code) => {
                servers.stop();
                return close_result(
                    Ok(code),
                    (
                        session,
                        log,
                        &home,
                        dir.path(),
                        &workspace,
                        &*clock,
                        &keeper,
                    ),
                );
            }
            Ok(Err(e)) => {
                servers.stop();
                return close_result(
                    Err(failed(e.code(), e)),
                    (
                        session,
                        log,
                        &home,
                        dir.path(),
                        &workspace,
                        &*clock,
                        &keeper,
                    ),
                );
            }
            Ok(Ok(())) => {}
        }
    }
    let inbox_wake = session.inbox_wake();
    let rewrites = session.rewrites();
    let admission = session.admission();
    let steering = session.steering();
    // The fetch runs a prompt row through its server, starting a lazy
    // one as a first tool call does (`docs/mcp.md`, "Prompts and
    // resources"). No logic lives here beyond that call.
    let fetch_prompts = prompts.clone();
    let fetch: r#loop::FetchPrompt = Arc::new(move |server, prompt, text, cancel| {
        fetch_prompts.get(server, prompt, text, cancel)
    });
    // Every wire is in place: the keeper switches its jobs' output to
    // frames, and the runners append them after its own bytes. No turn
    // starts for this.
    if let Some(handed) = handed
        && let Err(error) = handed.finish()
    {
        servers.stop();
        return close_result(
            Err(failed(
                ErrorCode::IoFailed,
                format!("The keeper did not finish handing over its jobs: {error}."),
            )),
            (
                session,
                log,
                &home,
                dir.path(),
                &workspace,
                &*clock,
                &keeper,
            ),
        );
    }
    let case_driver = case_inputs.as_ref().and_then(|inputs| {
        let case = &inputs.case_run;
        let mut watcher = log.watch_all();
        let events = Box::new(move |wait| {
            watcher
                .recv_timeout(wait)
                .map(|result| result.map_err(|error| error.to_string()))
        });
        let case_cancel: Arc<dyn Fn() + Send + Sync> = {
            let cancel = Arc::clone(&cancel);
            Arc::new(move || {
                cancel.cancel();
            })
        };
        match case.start(session.driver(), events, case_cancel) {
            Ok(driver) => Some(driver),
            Err(error) => {
                case.record_failure(error.to_string());
                None
            }
        }
    });
    let case_fallback = case_inputs.is_some() && case_driver.is_none();
    let startup_admission = if case_fallback {
        StartupAdmission::Ask
    } else {
        startup_admission
    };
    let run_one_turn = startup_admission != StartupAdmission::Serve;
    let workspace_identity = matches!(&seed, Seed::Fresh(_)).then(|| {
        Arc::new(WorkspaceIdentityWrite::new(
            Arc::clone(&log),
            workspace.clone(),
            Arc::clone(&clock),
        ))
    });
    let identity_start = workspace_identity.clone();
    let code = run_turn(
        &session,
        &log,
        dir.path(),
        prompt,
        startup_admission,
        cancel,
        &diag,
        &current,
        workspace_identity,
        |inbox, cancel, slot| {
            // The turn runs the resume's fold or the fresh start's variants.
            let loop_session = r#loop::Session {
                log: Arc::clone(&log),
                provider,
                model,
                prompt: prompt_inputs,
                inbox,
                tools: r#loop::capped(tools, &caps),
                permissions,
            };
            let started = match seed {
                Seed::Resume { folded, .. } => {
                    // A resume that fails leaves no loop to take the summary from:
                    // the earlier process's open requests still reach the exit.
                    *slot = Some(folded.exit_seed());
                    Loop::resume(loop_session, *folded)
                }
                Seed::Fresh(fresh) => {
                    let FreshSeed {
                        parent,
                        rewound,
                        worktree,
                        inherited,
                    } = *fresh;
                    // The commit writes the session's first lines together, so a
                    // signal recorded before them writes nothing: `Loop::start`
                    // writes `session_started`, which `fiber_started` follows
                    // (`docs/events.md`); a rewind's start writes the
                    // `session_started` that continues the old log instead, and a
                    // delegate opens through `Loop::delegate`, naming its parent.
                    match signals.commit(|| {
                        let started = match (rewound, parent) {
                            (Some(mut start), _) => {
                                let is_fork = start.how.is_fork();
                                start.how = start.how.with_reviewer_enabled(reviewer_enabled);
                                if is_fork {
                                    Loop::fork_with_added(loop_session, start, worktree, inherited)
                                } else {
                                    Loop::rewound_with_worktree(loop_session, start, worktree)
                                }
                            }
                            // A fresh spawn records its inherited roots here,
                            // after `session_started` and before the opening. A
                            // fork's roots are seeded in its point-continuation arm.
                            (None, Some(parent)) => {
                                Loop::delegate_with_added(loop_session, parent, worktree, inherited)
                            }
                            (None, None) => start_fresh_loop(
                                loop_session,
                                worktree,
                                session_env.clone(),
                                overrides.clone(),
                                supervised,
                            ),
                        };
                        started.and_then(|looped| {
                            if let Some(identity_start) = &identity_start {
                                identity_start.start();
                            }
                            r#loop::fiber_started(&log, env!("CARGO_PKG_VERSION"), false)?;
                            session_extensions::written(&log, &current.get())?;
                            // The providers load reports the same shadow the
                            // session's load reported: `written` wrote that half.
                            let notices =
                                crate::session_extensions::unwritten(mcp.notices, &current.get());
                            r#loop::mcp_servers_started(&log, server_failures, notices)?;
                            Ok(looped)
                        })
                    }) {
                        Err(code) => return Ok(Some(code)),
                        Ok(started) => started,
                    }
                }
            };
            finish(
                started.map(|looped| {
                    let looped =
                        session_extensions::hooked(looped.jobs(jobs).quota(notice), &current);
                    let looped = session_extensions::released(looped, Arc::clone(&current));
                    looped
                        .diagnostics(Arc::clone(&diag))
                        .observed(observe)
                        .reviewer_observed(reviewer_observe)
                        .reviewer_notes(reviewer_notes)
                        .compaction(compaction)
                        .on_compaction(forget)
                        .switcher(switcher, switchable)
                        .reloader(reloader)
                        .sandbox_apply(sandbox_apply)
                        .reconnector(providers.reconnect)
                        .late_extensions(late)
                        .repository_code(offer)
                        .approved_code(load)
                        .skill_set(skill_set)
                        .commands_refresh(commands_refresh)
                        .server_prompts(r#loop::ServerPrompts {
                            rows: prompt_rows,
                            fetch,
                        })
                        .inbox_wake(inbox_wake)
                        .on_rewrite(rewrites)
                        .admission(admission)
                        .steering(steering)
                        .tool_search(crate::builtin::tool_search_factory())
                        .tool_rows(crate::builtin::tool_rows(
                            session.declarer(),
                            session.state_setter(),
                        ))
                }),
                &log,
                reviewer_enabled,
                write_reviewer_disabled,
                budget,
                idle,
                warm,
                // One-turn `fiber ask` and unattended session cases run with no client that may answer (`docs/permissions.md`, "Headless").
                !run_one_turn && case_attended,
                supervised,
                reviewer,
                limits,
                retry,
                cancel,
                slot,
            )
            .map(|()| None)
        },
    );
    if let Some(case_driver) = case_driver {
        match case_driver.join() {
            Ok(()) => {}
            Err(_) => {
                if let Some(inputs) = &case_inputs {
                    inputs
                        .case_run
                        .record_failure("the case driver panicked".to_owned());
                }
            }
        }
    }
    servers.stop();
    close_result(
        Ok(code),
        (
            session,
            log,
            &home,
            dir.path(),
            &workspace,
            &*clock,
            &keeper,
        ),
    )
}

/// As [`run_new`], opening the worktree's create line once the diagnostic
/// writer exists: `opened` is the isolation's opener, held above while
/// `run_new` runs and called right after the session timing is built,
/// before the writer attaches. `None` skips it, so a run without a fresh
/// worktree writes no create line.
#[allow(
    clippy::too_many_arguments,
    reason = "session execution carries its isolation, case and startup inputs"
)]
pub(crate) fn run_new_with(
    id: SessionId,
    overrides: Vec<String>,
    env: Vec<String>,
    prompt: Option<String>,
    one_turn: bool,
    worktree: Option<Worktree>,
    clock: Arc<dyn contract::clock::Clock>,
    signals: &Arc<doors::Signals>,
    process: &crate::startup::Process,
    case_inputs: Option<CaseInputs>,
    parent: Option<Parent>,
    rewound: Option<r#loop::Rewound>,
    reads: Arc<crate::switch::Reads>,
    opened: Option<doors::WorktreeOpener>,
    supervised: bool,
    inherited: Vec<PathBuf>,
) -> Result<i32, Failure> {
    let _hold = OpenedHold::set(opened);
    run_new(
        id,
        overrides,
        Vec::new(),
        env,
        prompt,
        one_turn,
        worktree,
        clock,
        signals,
        process,
        case_inputs,
        parent,
        rewound,
        reads,
        supervised,
        inherited,
    )
}

/// Prints a startup failure, asking about a recorded signal first: a
/// signal that arrived before `fiber_started` exits with its code and
/// writes nothing to the session log (`docs/invocation.md`, "Shutdown").
pub(crate) fn report(signals: &doors::Signals, failure: Failure) -> i32 {
    signals.recorded().unwrap_or_else(|| ask_failed(failure))
}

#[cfg(test)]
#[path = "session_command_tests.rs"]
mod tests;

/// The session-start server names whose reconnects are acknowledged as
/// already in flight until startup joins or fails.
struct StartupFlights {
    flights: Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
    names: std::collections::BTreeSet<String>,
}

impl StartupFlights {
    fn seed(
        flights: Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
        names: std::collections::BTreeSet<String>,
    ) -> Self {
        support::lock(&flights).extend(names.iter().cloned());
        Self { flights, names }
    }

    fn clear(&self) {
        let mut flights = support::lock(&self.flights);
        for name in &self.names {
            flights.remove(name);
        }
    }
}

/// Closes a provisional session that failed before its first model
/// request. It has no session history or exited row to publish.
fn provisional_close(session: Session, log: Arc<Log>, dir: &Path, keeper: &crate::keeper::Host) {
    keeper.send_shutdown();
    let _close_result = session.close(Arc::clone(&log), |_| {});
    drop(log);
    std::fs::remove_dir_all(dir).unwrap_or(());
}

/// Closes the door side and publishes its `recent.jsonl` row only when
/// `Session::close` keeps the directory. The callback runs under the
/// session lock; `Session::close` releases it before closing connections
/// and the socket, so the Hub sees `session_left` after the row is safe.
/// The row uses the last `session_status` (`docs/state.md`, "Fiber home");
/// an unprompted session leaves nothing behind.
fn close(
    session: Session,
    log: Arc<Log>,
    home: &Path,
    dir: &Path,
    workspace: &Path,
    clock: &dyn contract::clock::Clock,
    keeper: &crate::keeper::Host,
) -> std::io::Result<()> {
    keeper.send_shutdown();
    let status = log
        .latest("session_status")
        .and_then(|line| serde_json::from_value(line.payload.into()).ok());
    let copy_result = session.close(Arc::clone(&log), |kept| {
        if kept {
            // A row that cannot be written loses only the listing, not the log.
            hub::append_exited(home, dir, workspace, status, clock).unwrap_or(());
        }
        drop(log);
    });
    #[cfg(test)]
    pause_after_close();
    copy_result
}

fn close_result(
    result: Result<i32, Failure>,
    inputs: (
        Session,
        Arc<Log>,
        &Path,
        &Path,
        &Path,
        &dyn contract::clock::Clock,
        &crate::keeper::Host,
    ),
) -> Result<i32, Failure> {
    let (session, log, home, dir, workspace, clock, keeper) = inputs;
    let copy_result = close(session, log, home, dir, workspace, clock, keeper);
    combine_close_result(result, copy_result)
}

fn combine_close_result(
    result: Result<i32, Failure>,
    copy_result: std::io::Result<()>,
) -> Result<i32, Failure> {
    match (result, copy_result) {
        (Err(failure), _) => Err(failure),
        (Ok(code), _) if code != 0 => Ok(code),
        (Ok(_), Ok(())) => Ok(0),
        (Ok(_), Err(source)) => match doors::stdout_write_outcome(source) {
            Ok(()) => Ok(0),
            Err(error) => Err(failed(error.code(), error)),
        },
    }
}

/// Test seam: armed by the close regression; fires after `Session::close`
/// returns, when its socket has closed and before the test probes the lock
/// and exited row. Compiles to nothing outside tests.
#[cfg(test)]
static AFTER_CLOSE: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    std::sync::Mutex::new(None);

/// Tests only: arms the close regression's post-close hook.
#[cfg(test)]
pub(crate) fn pause_after_close_arm(hook: impl FnOnce() + Send + 'static) {
    *support::lock(&AFTER_CLOSE) = Some(Box::new(hook));
}

#[cfg(test)]
fn pause_after_close() {
    // Taken then run without the lock held: a blocking hook must not
    // stop another thread arming the seam.
    let hook = support::lock(&AFTER_CLOSE).take();
    if let Some(hook) = hook {
        hook();
    }
}

#[cfg(test)]
mod opened_hold_tests {
    #![allow(clippy::panic, reason = "test assertions")]

    use super::*;

    /// The hold hands the slot back on drop: the inner drop restores the
    /// outer opener, and the outer drop clears the slot, so a later
    /// `run_new_with` on the same thread sees no earlier opener.
    #[test]
    fn drop_restores_the_previous_opener_then_clears() {
        let first: doors::WorktreeOpener = Arc::new(|_: &contract::diag::Timing| {});
        let second: doors::WorktreeOpener = Arc::new(|_: &contract::diag::Timing| {});
        // Whatever the thread ran before: start known, hand back after.
        let stash = OPENED.with(|cell| cell.take());
        {
            let _outer = OpenedHold::set(Some(Arc::clone(&first)));
            {
                let _inner = OpenedHold::set(Some(Arc::clone(&second)));
                assert!(
                    OPENED.with(|cell| cell
                        .borrow()
                        .as_ref()
                        .is_some_and(|held| Arc::ptr_eq(held, &second))),
                    "the inner hold sets the slot"
                );
            }
            assert!(
                OPENED.with(|cell| cell
                    .borrow()
                    .as_ref()
                    .is_some_and(|held| Arc::ptr_eq(held, &first))),
                "the inner drop hands the slot back to the outer opener"
            );
        }
        assert!(
            OPENED.with(|cell| cell.borrow().is_none()),
            "the outer drop clears the slot"
        );
        OPENED.with(|cell| {
            cell.replace(stash);
        });
    }
}
