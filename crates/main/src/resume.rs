//! `fiber ask --resume <id>`: sends the prompt to an existing session
//! (`docs/invocation.md`, "Lifecycle"); the internal session command's
//! `--resume` serves one to clients. The log's lock is held before the
//! lines it builds from are read, so no writer adds a line between the read
//! and the first write. A session another process holds is attached to
//! instead (`docs/invocation.md`, "Processes").

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::thread::JoinHandle;

use contract::ErrorCode;
use contract::SessionId;
use contract::events::Event;
use contract::events::EventKind;
use contract::shapes::{Failure, Worktree};
use log::Log;

use crate::keeper::Handover;
use crate::{ask_failed, failed};

/// Whether the session in `dir` continues its chain as a delegate's fork:
/// its first line carries `parent` (`docs/delegates.md`, "Forks"). A
/// missing or still-empty log reads as missing, exactly as a history walk
/// treats it; any other unreadable first line reads as corrupt, failing
/// the seed closed instead of silently folding a fork's full log.
fn is_delegate_fork(dir: &log::SessionDir) -> Result<bool, log::Error> {
    match log::started_first(dir.path()) {
        Ok(started) => Ok(started.delegate),
        Err(log::FirstLineError::Incomplete) => Err(log::Error::NotFound(dir.path().to_path_buf())),
        Err(log::FirstLineError::Corrupt) => Err(log::Error::Pointer {
            path: dir.events(),
            reason: "the delegate's first line is not a session_started with a workspace"
                .to_owned(),
        }),
    }
}

/// Folds one chain segment over `carry`: a fork boundary reads `Latest` as
/// of the point, any other boundary reads it at the parent's end. A fork
/// passes its bounded lines as both the point and the full log, so later
/// writes are excluded; a rewind passes the full log, as before.
fn fold_segment(
    carry: log::Ruled,
    segment: &log::Segment,
    fork: bool,
) -> Result<log::Ruled, log::Error> {
    let lines = segment.lines(0)?;
    match segment.to {
        Some(point) => {
            if fork {
                Ok(log::fold_boundary(carry, &lines, &lines, point.0))
            } else {
                let full = log::Segment {
                    session_id: segment.session_id.clone(),
                    dir: segment.dir.clone(),
                    to: None,
                }
                .lines(0)?;
                Ok(log::fold_boundary(carry, &lines, &full, point.0))
            }
        }
        None => Ok(log::fold_from(carry, &lines, log::Fold::Resume)),
    }
}

/// Folds the chain for a fresh terminal of the named kind: interior and
/// resume-path boundaries classify by the following child's header, while
/// a bounded terminal with no follower on disk folds as the caller names.
fn seed_from(
    sessions: &Path,
    segments: &[log::Segment],
    terminal_fork: bool,
) -> Result<extensions::StateSeed, log::Error> {
    let mut carry = log::Ruled::new();
    for (index, segment) in segments.iter().enumerate() {
        let fork = match segments.get(index + 1) {
            Some(next) => is_delegate_fork(&log::SessionDir::new(sessions, &next.session_id))?,
            None => terminal_fork,
        };
        carry = fold_segment(carry, segment, fork)?;
    }
    Ok(log::seed(carry))
}

/// The extension seed for a resumed session: each `to: Some` boundary folds
/// through the point the following child continues from, `Latest` as of the
/// point when that child carries `parent` (a fork) and at the parent's end
/// otherwise (a rewind, and any bounded segment with no follower).
pub(crate) fn chain_seed(
    sessions: &Path,
    segments: &[log::Segment],
) -> Result<extensions::StateSeed, log::Error> {
    seed_from(sessions, segments, false)
}

/// The extension seed for a fresh fork's first run over `history_to`: the
/// terminal is bounded by the fork's point with no child on disk yet, so it
/// folds as a fork; interior boundaries classify as [`chain_seed`] does.
pub(crate) fn fork_seed(
    sessions: &Path,
    segments: &[log::Segment],
) -> Result<extensions::StateSeed, log::Error> {
    seed_from(sessions, segments, true)
}

/// `fiber ask --resume <selector>`: resolves the selector, opens the
/// session's log, folds what the resume needs, and runs one turn on it. A
/// held lock attaches instead of opening a second writer; every failure
/// before `fiber_started` is written leaves the log byte for byte as it was.
/// `credential` is `--credential`'s label, switching the session to it.
pub(crate) struct Resuming {
    /// The session to resume, as typed.
    pub(crate) selector: String,
    /// The credential label to switch the session to, if any.
    pub(crate) credential: Option<String>,
}

#[cfg(test)]
thread_local! {
    static BEFORE_RESUME_OPEN: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = std::cell::RefCell::new(None);
}

#[cfg(test)]
pub(crate) fn before_resume_open(hook: impl FnOnce() + 'static) {
    BEFORE_RESUME_OPEN.with(|cell| *cell.borrow_mut() = Some(Box::new(hook)));
}

fn keeper_held(dir: &Path, id: &SessionId) -> Option<log::Error> {
    log::lock_label(dir)
        .filter(|label| label.starts_with("keeper "))
        .map(|holder| log::Error::Held {
            session: id.0.clone(),
            holder,
        })
}

/// The keeper's schema version: the latest complete `fiber_started`
/// envelope's `schema_version` in the session log, read through
/// `log::lines` without taking the lock. The keeper is spawned from the
/// session's own binary, and every session holder appends a
/// `fiber_started`, so the latest complete one is the keeper's version
/// (`docs/tools.md`, "The keeper"). A torn tail ends the read through
/// the iterator's `None`, so an earlier complete line still stands; a
/// complete line this build cannot parse, or an I/O error, carries no
/// keeper version to name, so the read returns `None`, which keeps the
/// bare `Held` refusal. The clear covers any unreadable line: without a
/// parse there is no `kind` to restrict it to `fiber_started`, and the
/// fail-safe direction is the bare refusal.
fn keeper_schema_version(dir: &Path) -> Option<u64> {
    let mut version = None;
    for line in log::lines(dir).ok()? {
        let envelope = match line {
            Ok(envelope) => envelope,
            Err(_) => return None,
        };
        if envelope.kind() == EventKind::FiberStarted {
            version = Some(u64::from(envelope.schema_version));
        }
    }
    version
}

/// The refusal for a keeper-held lock: when the keeper runs a schema
/// version this build cannot read, the refusal names the keeper's
/// version (`docs/tools.md`, "The keeper"); anything else keeps the
/// bare `Held` refusal.
fn keeper_refusal(dir: &Path, id: &SessionId, keeper: log::Error) -> Failure {
    match keeper_schema_version(dir) {
        Some(version) if version != u64::from(contract::SCHEMA_VERSION) => {
            let mismatch = doors::SessionError::VersionMismatch {
                id: id.clone(),
                version,
            };
            failed(mismatch.code(), mismatch)
        }
        _ => failed(keeper.code(), keeper),
    }
}

/// What opening the session's log came to.
enum Opening {
    /// The log is open. When the lock was a keeper's, the keeper handed it
    /// over along with the jobs it still runs.
    Opened(Box<Log>, Option<Handover>),
    /// Another process holds the lock: a live session to attach to.
    Held(log::Error),
    /// The resume declines, with the reason.
    Refused(Failure),
}

/// Opens the session's log. A lock held by the session's own keeper is taken
/// through its handover (`docs/tools.md`, "The keeper"): the keeper names
/// the session it holds, releases the lock and lists its running jobs. A
/// keeper this build cannot read, one that does not answer as the session,
/// and a lock another writer takes first all decline with `session_held`.
fn open_log(
    home: &Path,
    sessions: &Path,
    id: &SessionId,
    clock: &Arc<dyn contract::clock::Clock>,
) -> Opening {
    let dir = log::SessionDir::new(sessions, id);
    match Log::open(sessions, id.clone(), Arc::clone(clock)) {
        Ok(log) => Opening::Opened(Box::new(log), None),
        Err(error @ log::Error::Held { .. }) => match keeper_held(dir.path(), id) {
            Some(keeper) => take_from_keeper(home, sessions, id, clock, keeper),
            None => Opening::Held(error),
        },
        Err(error) => Opening::Refused(failed(error.code(), error)),
    }
}

fn take_from_keeper(
    home: &Path,
    sessions: &Path,
    id: &SessionId,
    clock: &Arc<dyn contract::clock::Clock>,
    keeper: log::Error,
) -> Opening {
    let dir = log::SessionDir::new(sessions, id);
    // Preserved: a version this build cannot read is declined by name,
    // before the keeper is asked to release anything.
    if keeper_schema_version(dir.path())
        .is_some_and(|version| version != u64::from(contract::SCHEMA_VERSION))
    {
        return Opening::Refused(keeper_refusal(dir.path(), id, keeper));
    }
    let Ok(handover) = crate::keeper::takeover(home, id, clock) else {
        return Opening::Refused(keeper_refusal(dir.path(), id, keeper));
    };
    match Log::open(sessions, id.clone(), Arc::clone(clock)) {
        Ok(log) => Opening::Opened(Box::new(log), Some(handover)),
        // Another writer took the lock the keeper released: nothing forced,
        // nothing retried, and the keeper's connection ends with the refusal.
        Err(log::Error::Held { .. }) => Opening::Refused(keeper_refusal(dir.path(), id, keeper)),
        Err(error) => Opening::Refused(failed(error.code(), error)),
    }
}

fn open_or_attach(
    home: &Path,
    sessions: &Path,
    id: SessionId,
    clock: Arc<dyn contract::clock::Clock>,
    attach: impl FnOnce(log::Error) -> i32,
) -> Result<(Log, Option<Handover>), i32> {
    #[cfg(test)]
    BEFORE_RESUME_OPEN.with(|cell| {
        if let Some(hook) = cell.borrow_mut().take() {
            hook();
        }
    });
    match open_log(home, sessions, &id, &clock) {
        Opening::Opened(log, handover) => Ok((*log, handover)),
        Opening::Held(error) => Err(attach(error)),
        Opening::Refused(failure) => Err(ask_failed(failure)),
    }
}

pub(crate) fn ask_resume(
    resuming: Resuming,
    overrides: Vec<String>,
    prompt: String,
    signals: &Arc<doors::Signals>,
    process: &crate::startup::Process,
) -> i32 {
    let clock = Arc::clone(&process.clock);
    let (home, workspace) = match crate::startup::startup() {
        Ok(directories) => directories,
        Err(e) => return ask_failed(e),
    };
    let project = worktree::project(&workspace);
    let candidates = log::candidate_sessions_dirs(&home, &project);
    let in_project = crate::open::in_project(&project, &worktree::project);
    // `ask` resumes a delegate named by id; the session commands refuse one.
    let found =
        crate::open::find_project_sessions(&home, &project, &resuming.selector, &in_project);
    let id = match found {
        Ok(id) => id,
        Err(log::Error::Delegate { id, .. }) => SessionId(id),
        Err(error) => {
            let error =
                log::explain_missing(&home, &project, &resuming.selector, &in_project, error);
            return ask_failed(failed(error.code(), error));
        }
    };
    let Some(sessions) = candidates
        .into_iter()
        .find(|sessions| log::SessionDir::new(sessions, &id).path().is_dir())
    else {
        return ask_failed(failed(
            ErrorCode::SessionNotFound,
            format!("No session matches `{}`.", resuming.selector),
        ));
    };
    // A resume that attaches to a live session names the crash file by the
    // session it attaches to, as the TUI does.
    log::crash::attach(&id);
    // `Log::open` takes the lock first; the log is folded under it.
    // A held lock means a live session: attach to it instead of opening a
    // second writer (`docs/invocation.md`, "Processes"). Its failure
    // already names the holder, which attach takes as its refusal.
    let (log, handover) =
        match open_or_attach(&home, &sessions, id.clone(), Arc::clone(&clock), |e| {
            match doors::attach(
                &home,
                &id,
                resuming.credential.as_deref(),
                prompt.clone(),
                &mut io::stdout(),
                failed(e.code(), e),
            ) {
                Ok(code) => code,
                Err(doors::SessionError::StdoutFailed { source }) => {
                    attach_stdout_exit_code(source)
                }
                Err(e) => ask_failed(Failure::from(e)),
            }
        }) {
            Ok((log, handover)) => (Arc::new(log), handover),
            Err(code) => return code,
        };
    let dir = log::SessionDir::new(&sessions, &id);
    resume_session(
        log,
        handover,
        &sessions,
        &dir,
        id,
        overrides,
        resuming.credential,
        Some(prompt),
        crate::session_command::StartupAdmission::Ask,
        false,
        clock,
        signals,
        process,
    )
}

/// Returns success when the session's stdout failure was only a broken pipe;
/// otherwise reports the underlying error.
fn attach_stdout_exit_code(source: io::Error) -> i32 {
    match doors::stdout_write_outcome(source) {
        Ok(()) => 0,
        Err(error) => crate::fail(failed(error.code(), error)),
    }
}

/// The failure for a resume that finds the log held: a keeper-held lock
/// declines through the shared keeper refusal, so the hub path agrees
/// with `ask --resume`; any other holder keeps today's refusal.
fn session_held_failure(sessions: &Path, id: &SessionId, error: log::Error) -> Failure {
    let dir = log::SessionDir::new(sessions, id);
    match keeper_held(dir.path(), id) {
        Some(keeper) => keeper_refusal(dir.path(), id, keeper),
        None => failed(error.code(), error),
    }
}

/// The internal session command with `--resume`: resumes the session `id`
/// in the current directory's project to serve clients
/// (`docs/invocation.md`, "The hub"). The hub attaches to a live session by
/// its socket, so a held lock fails instead of attaching. With a prompt,
/// which only a delegate's resume carries, the prompt runs as one
/// unattended turn, then the session exits, as a new delegate does.
pub(crate) fn session_resume(
    id: SessionId,
    overrides: Vec<String>,
    credential: Option<String>,
    prompt: Option<String>,
    clock: Arc<dyn contract::clock::Clock>,
    signals: &Arc<doors::Signals>,
    process: &crate::startup::Process,
) -> i32 {
    let (home, workspace) = match crate::startup::startup() {
        Ok(directories) => directories,
        Err(e) => return ask_failed(e),
    };
    let project = worktree::project(&workspace);
    let candidates = log::candidate_sessions_dirs(&home, &project);
    let in_project = crate::open::in_project(&project, &worktree::project);
    // A delegate's resume comes through here too.
    let sessions = match crate::open::find_project_sessions(&home, &project, &id.0, &in_project) {
        Ok(_) | Err(log::Error::Delegate { .. }) => candidates
            .into_iter()
            .find(|sessions| log::SessionDir::new(sessions, &id).path().is_dir()),
        Err(_) => None,
    };
    let Some(sessions) = sessions else {
        return ask_failed(failed(
            ErrorCode::SessionNotFound,
            format!("No session `{}`.", id.0),
        ));
    };
    log::crash::attach(&id);
    // The hub attaches to a live session by its socket, so any holder but
    // the session's own keeper fails instead of attaching.
    let (log, handover) = match open_log(&home, &sessions, &id, &clock) {
        Opening::Opened(log, handover) => (Arc::new(*log), handover),
        Opening::Held(error) => {
            return ask_failed(session_held_failure(&sessions, &id, error));
        }
        Opening::Refused(failure) => return ask_failed(failure),
    };
    let dir = log::SessionDir::new(&sessions, &id);
    let admission = crate::session_command::StartupAdmission::for_run(prompt.is_some(), true);
    resume_session(
        log, handover, &sessions, &dir, id, overrides, credential, prompt, admission, true, clock,
        signals, process,
    )
}

/// One function runs every resumed session: it enters the recorded
/// worktree, making it again when it was removed, runs the session, ends
/// a recreated worktree by the same rules, and only then reports a
/// startup failure. `log` holds the session lock; it is released before
/// `end`, whose scan holds the resumed session's own directory, and a
/// signal recorded during `end` reaches `report`.
#[allow(
    clippy::too_many_arguments,
    reason = "one resumed session needs its log, directory, id, mode, clock, signals and recorded executable"
)]
fn resume_session(
    log: Arc<Log>,
    handover: Option<Handover>,
    sessions: &Path,
    dir: &log::SessionDir,
    id: SessionId,
    overrides: Vec<String>,
    credential: Option<String>,
    prompt: Option<String>,
    admission: crate::session_command::StartupAdmission,
    enter_present: bool,
    clock: Arc<dyn contract::clock::Clock>,
    signals: &Arc<doors::Signals>,
    process: &crate::startup::Process,
) -> i32 {
    // One reads for the process, cancelled when this returns whatever the
    // result: the guard drops after `end`, so a signal during the end is
    // still answered.
    let reads = Arc::new(crate::switch::Reads::default());
    let _cancel = crate::switch::CancelOnDrop(Arc::clone(&reads));
    let home = match config::fiber_home_from_env() {
        Ok(home) => home,
        Err(e) => return ask_failed(failed(e.code(), e)),
    };
    let recorded = recorded_worktree(dir.path());
    let env = recorded_env(dir.path());
    let recorded_workspace = recorded
        .as_ref()
        .map(|worktree| std::path::PathBuf::from(&worktree.path))
        .or_else(|| {
            log::started_first(dir.path())
                .ok()
                .and_then(|started| started.workspace)
                .map(std::path::PathBuf::from)
        });
    if let Some(workspace) = recorded_workspace.as_ref()
        && matches!(
            std::fs::symlink_metadata(workspace),
            Err(ref source) if source.kind() == io::ErrorKind::NotFound
        )
        && !recreatable(recorded.as_ref())
    {
        drop(log);
        let error = doors::RecreateError {
            failure: doors::SessionError::Forwarded(failed(
                ErrorCode::IoFailed,
                format!("{} no longer exists", workspace.display()),
            )),
            isolation: None,
        };
        return ask_failed(Failure::from(error.failure));
    }
    let mut held =
        match enter_worktree(recorded, &home, &id, &clock, signals, &reads, enter_present) {
            Ok(held) => held,
            Err(error) => {
                drop(log);
                let isolation = error.isolation;
                return finish(
                    move || {
                        if let Some(isolation) = isolation {
                            isolation.end();
                        }
                    },
                    Err(Failure::from(error.failure)),
                    |failure| crate::session_command::report(signals, failure),
                );
            }
        };
    // A recreated worktree is the session's workspace: configuration
    // reads from there, as a new session's does. A kept worktree keeps
    // the launch directory, as today.
    // The create line's opener is taken before the hold is rebuilt, so
    // the later `resumed_session` opens the same slot `end` reads.
    let mut opened: Option<doors::WorktreeOpener> = None;
    if let Held::Made(isolation) = held {
        opened = Some(isolation.opener());
        let path = isolation.path().to_path_buf();
        if let Err(source) = std::env::set_current_dir(&path) {
            drop(log);
            return finish(
                move || isolation.end(),
                Err(failed(
                    ErrorCode::IoFailed,
                    format!("{}: {}.", path.display(), source.kind()),
                )),
                |failure| crate::session_command::report(signals, failure),
            );
        }
        held = Held::Made(isolation);
    }
    let identity_check = match start_identity_check(dir, recorded_workspace.as_deref()) {
        Ok(check) => check,
        Err(source) => {
            drop(log);
            return finish(
                move || {
                    if let Held::Made(isolation) = held {
                        isolation.end();
                    }
                },
                Err(failed(ErrorCode::IoFailed, source)),
                |failure| crate::session_command::report(signals, failure),
            );
        }
    };
    // Every resume but a recreation keeps the session lock till the
    // process dies, as a resumed session always did: the hub sequences a
    // rewind's next start on the exiting process releasing it, so freeing
    // it at `close` lets the next start overlap this process dying and the
    // hub drops the next session. A recreated worktree takes no hold:
    // `end` must see the session free to remove it.
    if !matches!(held, Held::Made(_)) {
        std::mem::forget(Arc::clone(&log));
    }
    let result = resumed_session(
        log,
        handover,
        sessions,
        dir,
        id,
        env,
        overrides,
        credential,
        prompt,
        admission,
        clock,
        signals,
        process,
        Arc::clone(&reads),
        opened,
        identity_check,
    );
    finish(
        move || {
            if let Held::Made(isolation) = held {
                isolation.end();
            }
        },
        result,
        |failure| crate::session_command::report(signals, failure),
    )
}

fn start_identity_check(
    dir: &log::SessionDir,
    workspace: Option<&Path>,
) -> io::Result<Option<JoinHandle<Result<(), worktree::IdentityError>>>> {
    let Some(workspace) = workspace else {
        return Ok(None);
    };
    let Some(recorded) = log::workspace_identified(dir.path()) else {
        return Ok(None);
    };
    let workspace = workspace.to_path_buf();
    std::thread::Builder::new()
        .name("fiber-resume-identity".to_owned())
        .spawn(move || worktree::check_identity(&workspace, &recorded))
        .map(Some)
}

fn finish_identity_check(
    identity: Option<JoinHandle<Result<(), worktree::IdentityError>>>,
) -> Result<(), Failure> {
    let Some(identity) = identity else {
        return Ok(());
    };
    match identity.join() {
        Ok(Ok(())) => Ok(()),
        Ok(Err(worktree::IdentityError::DifferentRepository { path })) => Err(failed(
            ErrorCode::IoFailed,
            format!("{} now holds a different repository", path.display()),
        )),
        Ok(Err(error)) => Err(failed(ErrorCode::IoFailed, error)),
        Err(_) => Err(failed(
            ErrorCode::IoFailed,
            "the workspace identity check panicked",
        )),
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "one resumed session needs its log, directory, id, mode, clock, signals and recorded executable"
)]
fn resumed_session(
    log: Arc<Log>,
    handover: Option<Handover>,
    sessions: &Path,
    dir: &log::SessionDir,
    id: SessionId,
    env: Vec<String>,
    overrides: Vec<String>,
    credential: Option<String>,
    prompt: Option<String>,
    admission: crate::session_command::StartupAdmission,
    clock: Arc<dyn contract::clock::Clock>,
    signals: &Arc<doors::Signals>,
    process: &crate::startup::Process,
    reads: Arc<crate::switch::Reads>,
    opened: Option<doors::WorktreeOpener>,
    identity_check: Option<JoinHandle<Result<(), worktree::IdentityError>>>,
) -> Result<i32, Failure> {
    let folded = r#loop::resumed(dir.path());
    finish_identity_check(identity_check)?;
    let mut folded = match folded {
        Ok(folded) => folded,
        Err(e) => return Err(failed(e.code(), e)),
    };
    // A per-run model resolves thinking as on a new session; its own suffix
    // still wins, and the folded settings remain for `model_changed.before`.
    if overrides
        .iter()
        .any(|setting| setting.starts_with("model="))
    {
        folded.thinking = None;
    }
    // The per-run layer first (`--model`, then `-c model=`), then the
    // recorded model, then configuration's default. A
    // model that no longer resolves fails here, before any session line is
    // written. Configuration and the project key still come from the launch
    // directory; the workspace is the first `session_started`'s, wherever
    // the resume runs. The recorded thinking level is read before `folded`
    // moves into `Loop::resume`.
    let recorded_thinking = folded
        .thinking
        .as_deref()
        .and_then(|level| level.parse::<contract::ThinkingLevel>().ok());
    crate::shutdown::arm(signals, &reads);
    let fiber_path = process.exe.clone()?;
    // The diagnostic process: a one-turn resume is an ask; a resumed
    // session keeps its session identity.
    let diag_process = if admission != crate::session_command::StartupAdmission::Serve {
        log::diag::Process::Ask
    } else {
        log::diag::Process::Session
    };
    let seed = chain_seed(
        sessions,
        &log::history(dir.path()).map_err(|error| failed(error.code(), error))?,
    )
    .map_err(|error| failed(error.code(), error))?;
    let (home, workspace) = crate::startup::startup()?;
    let sources = config::Sources {
        home,
        workspace: workspace.clone(),
        project: config::ProjectKey::new(log::project_key(&worktree::project(&workspace)))
            .map_err(|error| failed(error.code(), error))?,
        overrides: Vec::new(),
    };
    let (overrides, refusal_notices) = restore_run_overrides(dir.path(), overrides, sources)?;
    let overrides = reviewer_mode_overrides(dir.path(), overrides)
        .map_err(|error| failed(error.code(), error))?;
    let mut parts = crate::parts_with_session(
        overrides,
        folded.model.as_deref(),
        crate::credential::Labels::new(credential.as_deref(), folded.credential.as_deref()),
        recorded_thinking,
        Arc::clone(&clock),
        None,
        Arc::clone(&reads),
        diag_process,
        seed,
        crate::session_extensions::RepositoryScope {
            workspace: Some(std::path::PathBuf::from(&folded.workspace)),
            skipped: folded.skipped(),
        },
        crate::parts::SessionLaunch {
            id: id.clone(),
            reason: contract::events::ExtensionReason::Resume,
            event_cursor: log.count(),
            env,
        },
        fiber_path.clone(),
    )?;
    parts.mcp.notices.extend(refusal_notices);
    // The resumed context keeps what the log's completed file calls saw,
    // through the point it continues from (`docs/tools.md`, "Stale files").
    parts.seen_files = folded.seen_files().clone();
    let resume = crate::session_command::ResumeStart::new(
        log::SessionDir::new(sessions, &id),
        Arc::clone(&log),
        folded,
        opened,
    )?
    .with_handover(handover);
    let inputs = crate::session_command::SessionInputs {
        prompt,
        admission,
        start: crate::session_command::Start::Resume(resume),
        fiber_path: fiber_path.clone(),
        reads: Arc::clone(&reads),
        overrides: Vec::new(),
    };
    crate::session_command::assemble_session(parts, inputs, signals, process)
}

/// The files under `workspace` that this session's completed calls changed
/// and the folder now lacks, across the history it continues. A log that
/// cannot be read names none: the list is only a display aid.
pub(crate) fn gone_changes(dir: &Path, workspace: &Path) -> Vec<String> {
    let mut gone = std::collections::BTreeSet::new();
    for segment in log::history(dir).unwrap_or_default() {
        for line in segment.lines(0).unwrap_or_default() {
            if line.kind() != EventKind::ToolCallCompleted {
                continue;
            }
            let Ok(done) = serde_json::from_value::<contract::events::ToolCallCompleted>(
                serde_json::Value::Object(line.payload),
            ) else {
                continue;
            };
            gone.extend(
                done.changes
                    .unwrap_or_default()
                    .into_iter()
                    .map(|change| change.path)
                    .filter(|path| {
                        let path = Path::new(path);
                        path.starts_with(workspace) && matches!(path.try_exists(), Ok(false))
                    }),
            );
        }
    }
    gone.into_iter().collect()
}

/// The first line's `session_started`, when it can be read. Old logs and
/// unreadable or malformed first lines have no starting event.
fn recorded_session_started(dir: &Path) -> Option<contract::events::SessionStarted> {
    let Some(Ok(line)) = log::lines(dir).ok().and_then(|mut lines| lines.next()) else {
        return None;
    };
    match Event::from_envelope(&line) {
        Ok(Some(Event::SessionStarted(started))) => Some(started),
        Ok(_) | Err(_) => None,
    }
}

/// The first line's `session_started` worktree, when it records one. Any
/// read or parse failure is none; the caller opens the selected session's
/// log and lets resume startup report its own refusal.
fn recorded_worktree(dir: &Path) -> Option<Worktree> {
    recorded_session_started(dir).and_then(|started| started.worktree)
}

/// Appends the session's initial reviewer mode as the last per-run setting,
/// so neither resume flags nor the fresh process configuration can change it.
/// Its presence is read only through the session's first `preamble_built`:
/// later markers are not part of the initial mode. Later resumed-process
/// markers are outside the initial segment and do not rewrite the choice.
pub(crate) fn reviewer_mode_overrides(
    dir: &Path,
    mut overrides: Vec<String>,
) -> Result<Vec<String>, log::Error> {
    let mut enabled = true;
    for line in log::lines(dir)? {
        let line = line?;
        let kind = line.kind();
        if kind == EventKind::PreambleBuilt {
            break;
        }
        if kind == EventKind::FiberStarted
            && line
                .payload
                .get("resumed")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
        {
            break;
        }
        if kind == EventKind::ReviewerDisabled {
            enabled = false;
        }
        if kind == EventKind::FiberExited {
            break;
        }
    }
    overrides.push(format!("reviewer.enabled={enabled}"));
    Ok(overrides)
}

/// The session's run-layer settings, after lifecycle-tracked values, refused
/// settings and ignored keys have been removed. Explicit `sandbox.*` values
/// replace recorded values at the same parsed path before validation.
pub(crate) fn filtered_saved_overrides(
    dir: &Path,
    explicit: &[String],
    sources: config::Sources,
) -> Result<(Vec<String>, Vec<contract::events::Notice>), Failure> {
    let mut saved = recorded_overrides(dir)
        .into_iter()
        .filter_map(without_tracked_override)
        .collect::<Vec<_>>();
    let explicit_sandbox = explicit
        .iter()
        .filter(|arg| {
            parse_override(arg)
                .is_some_and(|parsed| parsed.path.first().is_some_and(|key| key == "sandbox"))
        })
        .cloned()
        .collect::<Vec<_>>();
    remove_explicitly_replaced(&mut saved, &explicit_sandbox);
    let mut notices = Vec::new();
    loop {
        let mut current = sources.clone();
        current.overrides.clone_from(&saved);
        match config::Config::load(current) {
            Ok(config) => {
                for notice in config.notices() {
                    let removed_paths = remove_ignored_notice_paths(&mut saved, notice);
                    if removed_paths.is_empty() {
                        continue;
                    }
                    for removed_path in removed_paths {
                        let key = config::path::display(&removed_path);
                        if removed_path
                            .first()
                            .is_some_and(|segment| segment == "sandbox")
                        {
                            return Err(failed(
                                ErrorCode::ConfigInvalid,
                                format!(
                                    "Recorded `-c` override for `{key}` is ignored because this Fiber does not recognize it."
                                ),
                            ));
                        }
                        notices.push(contract::events::Notice {
                            code: ErrorCode::ConfigInvalid,
                            message: format!(
                                "ignored recorded `-c` override for `{key}` because this Fiber does not recognize it."
                            ),
                            extension: None,
                        });
                    }
                }
                return Ok((saved, notices));
            }
            Err(error) => {
                let key = if let config::ConfigError::WrongType {
                    source_name, key, ..
                } = &error
                {
                    if source_name == "-c" {
                        key.clone()
                    } else {
                        return Err(failed(error.code(), error));
                    }
                } else {
                    return Err(failed(error.code(), error));
                };
                let Some(path) = config::path::parse(&key) else {
                    return Err(failed(error.code(), error));
                };
                if path.first().is_some_and(|segment| segment == "sandbox") {
                    return Err(failed(error.code(), error));
                }
                let mut removed = false;
                while remove_saved_path(&mut saved, &path) {
                    removed = true;
                }
                if !removed {
                    return Err(failed(error.code(), error));
                }
                notices.push(contract::events::Notice {
                    code: ErrorCode::ConfigInvalid,
                    message: format!(
                        "ignored recorded `-c` override for `{key}` because its value is not accepted."
                    ),
                    extension: None,
                });
            }
        }
    }
}

/// Restores the saved run layer, then applies this process's explicit values.
fn restore_run_overrides(
    dir: &Path,
    explicit: Vec<String>,
    sources: config::Sources,
) -> Result<(Vec<String>, Vec<contract::events::Notice>), Failure> {
    let (saved, notices) = filtered_saved_overrides(dir, &explicit, sources)?;
    let overrides = saved.into_iter().chain(explicit).collect();
    Ok((overrides, notices))
}

/// Filters override entries named by an ignored `-c` notice, retaining accepted
/// siblings in an object-form override. Returns each parsed path it removed.
pub(crate) fn remove_ignored_notice_paths(
    overrides: &mut Vec<String>,
    notice: &contract::events::Notice,
) -> Vec<Vec<String>> {
    let Some(path) = ignored_run_path(notice) else {
        return Vec::new();
    };
    remove_ignored_saved_paths(overrides, &path)
}

/// Finds the parsed key named by a `-c` ignored-key notice.
fn ignored_run_path(notice: &contract::events::Notice) -> Option<Vec<String>> {
    if notice.code != ErrorCode::ConfigKeyIgnored {
        return None;
    }
    let text = notice.message.strip_prefix("-c: ignored `")?;
    let (key, _) = text.split_once('`')?;
    config::path::parse(key)
}

/// Removes saved values that an explicit setting replaces, by parsed path.
fn remove_explicitly_replaced(saved: &mut Vec<String>, explicit: &[String]) {
    for arg in explicit {
        let Some(parsed) = parse_override(arg) else {
            continue;
        };
        while remove_saved_path(saved, &parsed.path) {}
        saved.retain(|saved_arg| {
            !parse_override(saved_arg)
                .is_some_and(|saved_override| saved_override.path.starts_with(&parsed.path))
        });
    }
}

struct ParsedOverride {
    path: Vec<String>,
    value: serde_json::Value,
}

/// Parses one `-c key=value`, treating a non-JSON value as a string.
fn parse_override(arg: &str) -> Option<ParsedOverride> {
    let (key, text) = arg.split_once('=')?;
    let path = config::path::parse(key)?;
    let value =
        serde_json::from_str(text).unwrap_or_else(|_| serde_json::Value::String(text.to_owned()));
    Some(ParsedOverride { path, value })
}

/// The path of a saved override as config reads it: an extension's typed
/// short name is expanded to its full name, as config does before it reports
/// a key, so the path compares with the notices config emits.
fn expanded_path(path: &[String]) -> Vec<String> {
    match path {
        [root, name, rest @ ..] if root == "extensions" => {
            let mut expanded = vec![root.clone(), config::full_name(name)];
            expanded.extend_from_slice(rest);
            expanded
        }
        _ => path.to_vec(),
    }
}

/// Removes ignored saved paths and returns the recorded paths it removed.
/// A config notice may name an ignored parent of a dotted override, so it
/// removes those children too and reports their parsed keys. Paths compare
/// in expanded form; a rewritten entry keeps the spelling the person typed.
fn remove_ignored_saved_paths(saved: &mut Vec<String>, ignored: &[String]) -> Vec<Vec<String>> {
    let mut removed_paths = Vec::new();
    for index in (0..saved.len()).rev() {
        let Some(arg) = saved.get(index) else {
            continue;
        };
        let Some(parsed) = parse_override(arg) else {
            continue;
        };
        let path = expanded_path(&parsed.path);
        if path.starts_with(ignored) {
            if !removed_paths.contains(&path) {
                removed_paths.push(path.clone());
            }
            saved.remove(index);
            continue;
        }
        let Some(suffix) = ignored.strip_prefix(path.as_slice()) else {
            continue;
        };
        let mut value = parsed.value;
        if !remove_nested_path(&mut value, suffix) {
            continue;
        }
        if !removed_paths.contains(&ignored.to_vec()) {
            removed_paths.push(ignored.to_vec());
        }
        if let Some(entry) = saved.get_mut(index) {
            *entry = format!("{}={value}", config::path::display(&parsed.path));
        }
    }
    removed_paths.reverse();
    removed_paths
}

/// Removes a refused saved setting from its last object-form or dotted
/// override, leaving sibling settings in the same object intact.
fn remove_saved_path(saved: &mut Vec<String>, target: &[String]) -> bool {
    for index in (0..saved.len()).rev() {
        let Some(arg) = saved.get(index) else {
            continue;
        };
        let Some(parsed) = parse_override(arg) else {
            continue;
        };
        let Some(suffix) = target.strip_prefix(parsed.path.as_slice()) else {
            continue;
        };
        if suffix.is_empty() {
            saved.remove(index);
            return true;
        }
        let mut value = parsed.value;
        if !remove_nested_path(&mut value, suffix) {
            continue;
        }
        let Some(entry) = saved.get_mut(index) else {
            continue;
        };
        *entry = format!("{}={value}", config::path::display(&parsed.path));
        return true;
    }
    false
}

fn remove_nested_path(value: &mut serde_json::Value, path: &[String]) -> bool {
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
            .is_some_and(|child| remove_nested_path(child, rest))
    }
}

/// Removes values whose lifecycle is recorded by model, credential or
/// reviewer events, including leaves nested in an object-form `-c` value.
fn without_tracked_override(arg: String) -> Option<String> {
    let parsed = parse_override(&arg)?;
    let filtered = without_tracked_value(&parsed.path, &parsed.value)?;
    if filtered == parsed.value {
        Some(arg)
    } else {
        Some(format!(
            "{}={filtered}",
            config::path::display(&parsed.path)
        ))
    }
}

/// Keeps an object while removing only its tracked descendants, so unrelated
/// settings in the same object-form override retain their run-layer values.
fn without_tracked_value(path: &[String], value: &serde_json::Value) -> Option<serde_json::Value> {
    if tracked_setting(path) {
        return None;
    }
    let serde_json::Value::Object(object) = value else {
        return Some(value.clone());
    };
    let mut filtered = serde_json::Map::new();
    for (name, value) in object {
        let mut child = path.to_vec();
        child.push(name.clone());
        if let Some(value) = without_tracked_value(&child, value) {
            filtered.insert(name.clone(), value);
        }
    }
    Some(serde_json::Value::Object(filtered))
}

/// Whether the event log carries this key through a dedicated lifecycle
/// record rather than as a starting run-layer override.
fn tracked_setting(path: &[String]) -> bool {
    matches!(path, [key] if key == "model" || key == "thinking")
        || matches!(path, [area, _, key] if area == "models" && key == "thinking")
        || matches!(path, [area, _, key] if area == "providers" && key == "credential")
        || matches!(path, [area, key] if area == "reviewer" && key == "enabled")
}

/// The first line's starting run-layer settings, when it records them. Old
/// logs and unreadable or malformed first lines resume or continue with no
/// saved settings.
pub(crate) fn recorded_overrides(dir: &Path) -> Vec<String> {
    recorded_session_started(dir)
        .map(|started| started.overrides)
        .unwrap_or_default()
}

/// The first line's client environment, when it records one. Old logs and
/// unreadable or malformed first lines resume with no client overrides.
fn recorded_env(dir: &Path) -> Vec<String> {
    recorded_session_started(dir)
        .map(|started| started.env)
        .unwrap_or_default()
}

/// Whether the recorded worktree is recreated: its repository is recorded
/// and its path is gone. Anything else, a present path, another lookup
/// error or no recorded repository, resumes where the worktree is, with
/// no recreation. A dangling symlink at the path exists.
fn recreatable(recorded: Option<&Worktree>) -> bool {
    match recorded {
        Some(worktree) => {
            worktree.repository.is_some()
                && std::fs::symlink_metadata(Path::new(&worktree.path))
                    .is_err_and(|source| source.kind() == std::io::ErrorKind::NotFound)
        }
        None => false,
    }
}

/// What a resumed process holds its worktree with.
enum Held {
    /// No recorded worktree, or one that cannot be recreated: the process
    /// runs without a hold.
    Nothing,
    /// A share of a worktree the process did not make, held for its life:
    /// the hold is the ownership itself, dropped when the process ends.
    Shared { _shared: doors::Shared },
    /// A worktree the process made again, ended by the same rules.
    Made(doors::Isolation),
}

/// Enters the recorded worktree: a present one is shared for the
/// process's life, and a missing one with a recorded repository is made
/// again at the same path and branch before anything else runs. The
/// recreation arms the shutdown first, so a signal during the
/// hook-running `git worktree add` kills it and rolls back. A share or
/// recreation failure carries no isolation: nothing was made. A
/// downgrade failure after the worktree was made reaches the caller, so
/// its isolation is ended after the session lock is released.
// Only a non-NotFound error reaches the other arm; there both arms fail
// opening the lock beside the path with the same IoFailed sentence, so no
// assertion tells them apart.
#[cfg_attr(false, mutants::skip)]
#[allow(
    clippy::result_large_err,
    reason = "the caller matches the isolation out of the error by value"
)]
fn enter_worktree(
    recorded: Option<Worktree>,
    home: &Path,
    id: &SessionId,
    clock: &Arc<dyn contract::clock::Clock>,
    signals: &Arc<doors::Signals>,
    reads: &Arc<crate::switch::Reads>,
    enter_present: bool,
) -> Result<Held, doors::RecreateError> {
    let Some(worktree) = recorded else {
        return Ok(Held::Nothing);
    };
    let path = Path::new(&worktree.path);
    match std::fs::symlink_metadata(path) {
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => match worktree.repository {
            Some(repository) => {
                crate::shutdown::arm(signals, reads);
                // No handle exists yet. A confined call of another session of
                // this project may end while the worktree registers, so a made
                // registration is recorded as Fiber's own under the baseline
                // lock.
                let repository = Path::new(&repository);
                let protection = tools::ProtectedPaths::deferred(home, repository).ok();
                match crate::delegates::registering(
                    protection.as_deref(),
                    repository,
                    || {
                        doors::recreate(
                            repository,
                            path,
                            &worktree.branch,
                            home,
                            id,
                            Arc::clone(clock),
                            &|command| {
                                reads.command(command, crate::switch::COMMAND_BOUND, &**clock)
                            },
                        )
                    },
                    |recreated| match recreated {
                        doors::Recreated::Made(isolation) => Some(isolation.path().to_path_buf()),
                        doors::Recreated::Present(_) => None,
                    },
                ) {
                    Ok(doors::Recreated::Made(isolation)) => Ok(Held::Made(isolation)),
                    Ok(doors::Recreated::Present(shared)) => enter(path, shared, enter_present),
                    Err(tools::Registering::Create(error)) => Err(error),
                    Err(tools::Registering::Protect(cause)) => Err(doors::RecreateError {
                        failure: doors::SessionError::Forwarded(failed(
                            ErrorCode::IoFailed,
                            format!(
                                "The session's worktree was created but could not be recorded as protected: {cause}."
                            ),
                        )),
                        isolation: None,
                    }),
                }
            }
            None => Ok(Held::Nothing),
        },
        Ok(_) | Err(_) => match doors::share(path) {
            Ok(shared) => enter(path, shared, enter_present),
            Err(failure) => Err(doors::RecreateError {
                failure,
                isolation: None,
            }),
        },
    }
}

/// Enters a present worktree: both arms the hub's launch directory can
/// meet, the recreation's Present result and a path present at the
/// metadata check. On the hub path the process runs in the worktree, as a
/// made one does; `ask --resume` keeps the launch directory. A path that
/// vanished after the claim fails with
/// the made arm's sentence and no isolation: the share drops with it.
#[allow(
    clippy::result_large_err,
    reason = "the caller matches the isolation out of the error by value"
)]
fn enter(
    path: &Path,
    shared: doors::Shared,
    enter_present: bool,
) -> Result<Held, doors::RecreateError> {
    if enter_present && let Err(source) = std::env::set_current_dir(path) {
        return Err(doors::RecreateError {
            failure: doors::SessionError::Forwarded(failed(
                ErrorCode::IoFailed,
                format!("{}: {}.", path.display(), source.kind()),
            )),
            isolation: None,
        });
    }
    Ok(Held::Shared { _shared: shared })
}

/// Ends the isolation, then answers the resume's result: a signal
/// recorded during `end` reaches `report`, which the recorded signal
/// answers before it prints, so a failure after recreation and before
/// `fiber_started` exits with the signal's code and silence.
fn finish(
    end: impl FnOnce(),
    result: Result<i32, Failure>,
    report: impl FnOnce(Failure) -> i32,
) -> i32 {
    end();
    match result {
        Ok(code) => code,
        Err(failure) => report(failure),
    }
}

#[cfg(test)]
#[path = "resume_tests.rs"]
mod tests;

#[cfg(test)]
mod stdout_exit_tests {
    use super::attach_stdout_exit_code;
    use std::io;

    #[test]
    fn attach_stdout_exit_code_quiets_only_broken_pipe() {
        assert_eq!(
            attach_stdout_exit_code(io::Error::from(io::ErrorKind::BrokenPipe)),
            0
        );
        assert_eq!(
            attach_stdout_exit_code(io::Error::other("writer failed")),
            1
        );
    }
}

/// The identity-check join maps every completed handle into the resume's
/// answer without waiting on a clock: each arm below fails when it flips,
/// so replacing the body with `Ok(())` fails fast instead of timing out.
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code joins immediately-returning handles"
)]
mod finish_identity_check_tests {
    use super::finish_identity_check;

    #[test]
    fn absent_and_matching_checks_pass() {
        assert!(finish_identity_check(None).is_ok());
        let handle = std::thread::spawn(|| Ok(()));
        assert!(finish_identity_check(Some(handle)).is_ok());
    }

    #[test]
    fn different_repository_is_an_error() {
        let handle = std::thread::spawn(|| {
            Err(worktree::IdentityError::DifferentRepository {
                path: std::path::PathBuf::from("/wt"),
            })
        });
        let Err(failure) = finish_identity_check(Some(handle)) else {
            panic!("a moved repository must fail the resume");
        };
        assert_eq!(failure.code, contract::ErrorCode::IoFailed);
        assert!(
            failure.message.contains("different repository"),
            "unexpected message: {}",
            failure.message
        );
    }

    #[test]
    fn failed_check_is_an_error() {
        let handle = std::thread::spawn(|| {
            Err(worktree::IdentityError::Failed(worktree::Error::GitMissing))
        });
        let Err(failure) = finish_identity_check(Some(handle)) else {
            panic!("a failed git check must fail the resume");
        };
        assert_eq!(failure.code, contract::ErrorCode::IoFailed);
        assert!(
            failure.message.contains("git is not installed"),
            "unexpected message: {}",
            failure.message
        );
    }

    #[test]
    fn panicking_check_is_an_error() {
        let handle = std::thread::spawn(|| -> Result<(), worktree::IdentityError> {
            panic!("identity check exploded")
        });
        let Err(failure) = finish_identity_check(Some(handle)) else {
            panic!("a panicking check must fail the resume");
        };
        assert_eq!(failure.code, contract::ErrorCode::IoFailed);
        assert!(
            failure.message.contains("panicked"),
            "unexpected message: {}",
            failure.message
        );
    }
}
