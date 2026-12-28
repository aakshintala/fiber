//! Moving a running command onto a job (`docs/tools.md`, "Moving to the background").
//! The call thread opens the job and returns the receipt. The job's thread
//! runs the command to the end.

use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use contract::JobId;
use contract::clock::{Clock, Wake};
use contract::diag::{Op, Timing};
use contract::emit::Emit;
use contract::events::{JobCompleted, JobStarted, Outcome};
use contract::jobs::{Foreground, JobRecord, Jobs, Opened, Opening, Stop};
use contract::shapes::{ContentPart, Failure};
use contract::tool::{Cancel, Output};
use support::cancel::Token;

use super::Limit;
use super::command::{Finished, MovePolicy, MoveReason, StopKind};
use super::drive::finish;
use super::monitor::Feed;
use super::moved::Moved;
use super::output::{PacedStream, Shared, align_char_boundary, lock};
use super::sandbox::protected::{Guard as ProtectionGuard, Report as ProtectedReport};
use super::tty;
use crate::error::{ShellError, ToolError};

/// A description longer than this is cut, with `…` as the last character.
/// Picked, not measured.
const DESCRIPTION_LIMIT: usize = 80;

/// `output_tail` keeps this many bytes. Picked, not measured.
const TAIL_BYTES: usize = 2_048;

/// `ps` lists the group within this, or the receipt names no one. Picked,
/// not measured.
pub(super) const PS_BOUND: Duration = Duration::from_secs(2);

/// How often `ps`'s exit is checked once its output closed. Picked, not
/// measured.
const PS_POLL: Duration = Duration::from_millis(10);

const UNNAMED: &str = "Processes are still running in its group.";

const AFTER_THIRTY: &str = "Still running after 30 seconds, so it moved to the background.";
const STARTED: &str = "Started in the background.";
const IN_TERMINAL: &str = "Started in a terminal and moved to the background.";
const COMMANDED: &str = "Moved to the background by the `background` command.";

/// What the running phase does on this pass. Timeout wins over a move at
/// the same instant; a shell that left members wins over moving at once.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Stop the group.
    Stop(StopKind),
    /// The group is empty. Finish in the foreground.
    Drain,
    /// Hand the command to a job.
    Move(MoveReason),
    /// Wait for the next wake.
    Park,
}

/// `shell_exit` is the shell's exit code once it was reaped. `asked` is the
/// `background` command's request (`docs/invocation.md`, "Driver commands").
pub(crate) fn running_step(
    policy: MovePolicy,
    timed_out: bool,
    cancelled: bool,
    seen_empty: bool,
    shell_exit: Option<i32>,
    move_due: bool,
    asked: bool,
) -> Step {
    // A foreground shell already reaped with its group occupied ends the
    // call with its own result: a timeout that falls due while the group is
    // listed must not stop the leftovers (RULING-4238-1).
    if policy == MovePolicy::Foreground
        && !cancelled
        && !seen_empty
        && let Some(code) = shell_exit
    {
        return Step::Move(MoveReason::ShellExited { code });
    }
    if timed_out {
        return Step::Stop(StopKind::Timeout);
    }
    if cancelled {
        return Step::Stop(StopKind::Cancel);
    }
    // A Background, Terminal or Monitor start moves even when the group is
    // already empty: the receipt names the job, and the job's end goes
    // through the normal job path (RULING-4430-3). Foreground and Stay keep
    // the drain: a foreground shell ends with its own result, and a Stay
    // call never moves.
    if seen_empty {
        return match policy {
            MovePolicy::Background | MovePolicy::Terminal | MovePolicy::Monitor => {
                Step::Move(MoveReason::StartedInBackground)
            }
            MovePolicy::Foreground | MovePolicy::Stay => Step::Drain,
        };
    }
    match policy {
        MovePolicy::Stay => Step::Park,
        MovePolicy::Foreground
        | MovePolicy::Background
        | MovePolicy::Terminal
        | MovePolicy::Monitor => {
            if let Some(code) = shell_exit {
                Step::Move(MoveReason::ShellExited { code })
            } else if matches!(
                policy,
                MovePolicy::Background | MovePolicy::Terminal | MovePolicy::Monitor
            ) {
                Step::Move(MoveReason::StartedInBackground)
            } else if asked && policy == MovePolicy::Foreground {
                Step::Move(MoveReason::BackgroundCommand)
            } else if move_due {
                Step::Move(MoveReason::AfterThirtySeconds)
            } else {
                Step::Park
            }
        }
    }
}

pub(crate) fn wait_deadline(
    policy: MovePolicy,
    timeout_at: Option<Instant>,
    move_at: Option<Instant>,
) -> Option<Instant> {
    match policy {
        MovePolicy::Stay | MovePolicy::Background | MovePolicy::Terminal | MovePolicy::Monitor => {
            timeout_at
        }
        MovePolicy::Foreground => match (timeout_at, move_at) {
            (Some(timeout_at), Some(move_at)) => Some(timeout_at.min(move_at)),
            (Some(instant), None) | (None, Some(instant)) => Some(instant),
            (None, None) => None,
        },
    }
}

/// Where the `background` command's request to one foreground call stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ask {
    /// Waiting in the foreground, not asked.
    Waiting,
    /// Asked to move.
    Asked,
    /// Stopping, finished or moved: a request moves nothing.
    Over,
}

/// One foreground call's move request (`docs/invocation.md`, "Driver
/// commands"). The call registers it with the jobs and holds the closure
/// while it waits in the foreground; the drive loop reads [`MoveAsk::asked`].
pub(super) struct MoveAsk {
    state: Mutex<Ask>,
    /// Wakes the drive loop, which then reads [`MoveAsk::asked`].
    wake: Weak<dyn Wake>,
}

type Request = Arc<dyn Fn() -> bool + Send + Sync>;

impl MoveAsk {
    /// Registers a foreground call with `jobs`. `wake` wakes its drive
    /// loop. The caller holds the returned closure for as long as the call
    /// waits in the foreground: the jobs hold it weakly.
    pub(super) fn register(jobs: &dyn Jobs, wake: Weak<dyn Wake>) -> (Arc<Self>, Request) {
        let ask = Arc::new(Self {
            state: Mutex::new(Ask::Waiting),
            wake,
        });
        let this = Arc::clone(&ask);
        let request: Request = Arc::new(move || this.request());
        jobs.foreground(Foreground(Arc::downgrade(&request)));
        (ask, request)
    }

    /// True when the call was still in the foreground and will now move.
    fn request(&self) -> bool {
        {
            let mut state = lock_state(&self.state);
            if *state == Ask::Over {
                return false;
            }
            *state = Ask::Asked;
        }
        // After the state is set, so the loop that wakes reads it.
        if let Some(wake) = self.wake.upgrade() {
            wake.wake();
        }
        true
    }

    pub(super) fn asked(&self) -> bool {
        *lock_state(&self.state) == Ask::Asked
    }

    /// Later requests move nothing.
    pub(super) fn end(&self) {
        *lock_state(&self.state) = Ask::Over;
    }
}

fn lock_state(state: &Mutex<Ask>) -> MutexGuard<'_, Ask> {
    support::lock(state)
}

/// Opens the job and either returns its receipt or, when open fails, the
/// foreground result with one line naming the failure. `terminal` is a
/// `tty` command: its receipt waits for the first output.
#[allow(
    clippy::too_many_arguments,
    reason = "the moved command, the jobs, the clock and the call's own cancel and emit are one hand-off"
)]
pub(crate) fn take(
    moved: Moved,
    jobs: Arc<dyn Jobs>,
    clock: Arc<dyn Clock>,
    command: &str,
    limit: Option<Limit>,
    terminal: bool,
    cancel: &dyn Cancel,
    emit: &dyn Emit,
    timing: Option<&Timing>,
    started: Option<Instant>,
) -> Output {
    let job_cancel = Token::new();
    // A moved foreground call stamps here, so the command's earlier life
    // in the foreground is never counted. No clock is read without an
    // installed timing.
    let start: Option<(&Timing, Instant)> =
        timing.map(|timing| (timing, started.unwrap_or_else(|| clock.now())));
    match jobs.open(Opening {
        tool: "shell".to_owned(),
        description: description_of(command),
        stop: stop_of(&job_cancel),
        input: moved.take_input(),
        lines: limit.is_some_and(|limit| limit.monitor),
        identity: moved.identity(),
        detached: None,
    }) {
        Ok(opened) => {
            let mut output = hand_off(
                moved, opened, job_cancel, clock, limit, terminal, cancel, start,
            );
            output.details = Some(super::details(command, None));
            output
        }
        Err(error) => {
            let line = format!("It could not move to the background: {error}.");
            // The failed open keeps the guard on the resumed path, so the
            // end still compares, restores and reports exactly once.
            let (finished, report) = moved.resume(clock.as_ref(), cancel, emit);
            super::assemble_reported(limit, finished, Some(&line), Some(command), report)
        }
    }
}

/// The shell exited and left processes in its group: the call returns the
/// shell's own result at once, with no job (`docs/tools.md`, "When a
/// command ends"). What the leftovers print from now on goes to a file
/// under the session's artifacts directory, named in one trailing line
/// after the closing line. The group stays on the process-wide list, so
/// session shutdown stops it; nothing else does.
///
/// The artifact is installed as the reader's sink under the reader lock
/// before the result is taken, so each byte lands once, in the result or in
/// the artifact.
pub(crate) fn finish_inline(
    mut moved: Moved,
    _clock: &dyn Clock,
    limit: Option<Limit>,
    command: &str,
    emit: &dyn Emit,
    carry: &mut Vec<u8>,
) -> Output {
    moved.detach_call_cancel();
    let members = moved.progress.members.take();
    let kept = match &moved.spill {
        Some(config) => {
            let path = config.dir.join(format!("{}.txt", support::mint("s_")));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(file) => Ok((file, path)),
                Err(error) => Err(format!(
                    "could not save the output to {}: {error}",
                    path.display()
                )),
            }
        }
        None => Err("the session has no artifacts directory".to_owned()),
    };
    let Moved {
        progress,
        protection,
        cap,
        ..
    } = moved;
    let saved = match kept {
        Ok((file, path)) => {
            let mut inner = lock(&progress.shared.inner);
            inner.file = Some(file);
            inner.output_path = Some(path.clone());
            inner.artifact_sink = true;
            inner.cap = cap;
            format!(
                "Output written after the call returns is in {}.",
                path.display()
            )
        }
        Err(why) => format!("Output written after the call returns could not be saved: {why}."),
    };
    // The reader is still open on the leftovers' pipe, so the end is
    // neither indeterminate nor held open: the shell's exit is the result.
    // Without a sink the finish discards what the reader gets from now on.
    let finished = finish(
        &progress.shared,
        None,
        progress.sent_signal,
        progress.seen_empty,
        false,
        emit,
        carry,
    );
    steward(progress.shared, progress.pgid, progress.listing);
    let report = protection.map(ProtectionGuard::finish);
    let line = leftover_line(members.as_ref(), &saved);
    super::assemble_tailed(limit, finished, None, Some(command), report, Some(&line))
}

/// Looks after what the call leaves behind, on its own thread: closes the
/// artifact file once the reader reaches the end of the pipe, and takes the
/// group off the process-wide list once it is empty. It sends no signal and
/// waits on no clock and no cancel.
fn steward(shared: Arc<Shared>, pgid: u32, listing: Option<Box<support::group::Listing>>) {
    let mut listing = listing;
    let mut closed = false;
    // A thread that cannot start leaves the group listed and the file open
    // until the shared state drops: shutdown still stops the group.
    let _started = std::thread::Builder::new()
        .name("shell-leftovers".to_owned())
        .spawn(move || {
            loop {
                {
                    let mut inner = lock(&shared.inner);
                    if inner.eof {
                        drop(inner.file.take());
                        closed = true;
                    }
                    // The reader wakes this on every chunk and at the end of
                    // the pipe; the timeout is the poll of the group. The
                    // real time bound is a poll pause, not a deadline.
                    drop(shared.cv.wait_timeout(inner, support::group::GROUP_POLL));
                }
                if listing.is_some()
                    && !support::group::alive(pgid)
                    && let Some(listing) = listing.take()
                {
                    support::group::live().unlist(*listing);
                }
                if closed && listing.is_none() {
                    return;
                }
            }
        });
}

/// How many names the trailing line gives.
const FIRST_NAMES: usize = 3;

/// The one line after the closing line of a shell that exited with
/// processes left running: how many, the first few by name, where their
/// later output goes (`saved`), and how to keep a long-running process.
/// A listing that did not answer names no one and invents no count.
fn leftover_line(members: Option<&GroupMembers>, saved: &str) -> String {
    let hint = super::MOVED_JOB_HINT;
    match members {
        Some(GroupMembers::Members(rows)) => {
            let count = rows.len();
            let first: Vec<&str> = rows.iter().take(FIRST_NAMES).map(String::as_str).collect();
            let (number, noun) = if count == 1 {
                ("1".to_owned(), "process")
            } else {
                (count.to_string(), "processes")
            };
            format!(
                "{number} {noun} left running (first: {first}). {saved} {hint}",
                first = first.join(", "),
            )
        }
        Some(GroupMembers::Empty) | Some(GroupMembers::Unavailable) | None => {
            format!("{UNNAMED} {saved} {hint}")
        }
    }
}

/// The job's stop: cancelling the job's own signal. The closure may run
/// more than once and must not wake twice (`Token` idempotence).
fn stop_of(token: &Token) -> Stop {
    let token = token.clone();
    Stop(Box::new(move || token.cancel()))
}

#[allow(
    clippy::too_many_arguments,
    reason = "the moved command, the jobs, the clock and the call's own cancel and emit are one hand-off, with the timing stamp alongside"
)]
fn hand_off(
    mut moved: Moved,
    opened: Opened,
    job_cancel: Token,
    clock: Arc<dyn Clock>,
    limit: Option<Limit>,
    terminal: bool,
    cancel: &dyn Cancel,
    start: Option<(&Timing, Instant)>,
) -> Output {
    let shared = moved.shared();
    let reason = moved.reason.clone();
    // The drive already listed the group before the move and saved the
    // outcome on the run, so the receipt reuses it instead of running
    // `ps` a second time. Only a shell exit with members carries one.
    // Read before the job's thread takes the move.
    let members: Option<String> = match moved.progress.members.as_ref() {
        Some(GroupMembers::Members(rows)) => Some(rows.join(", ")),
        Some(GroupMembers::Empty) | Some(GroupMembers::Unavailable) | None => None,
    };
    // A spill in progress goes to the job's output file; the line names
    // any raw file left behind, for the receipt.
    let spill_line = moved.attach_output(opened.file, &opened.path);
    // Armed before the call's cancel is detached, so a stop that arrives
    // as soon as the job is recorded still wakes the drive loop.
    moved.arm(&job_cancel);
    moved.detach_call_cancel();
    let path = opened.path.clone();
    let job_id = opened.started.job_id.clone();
    let end = opened.end;
    let stream = PacedStream::job(job_id.clone(), opened.emit);
    let errors = errors_path(&opened.path);
    // A monitor's standard error file, or why it could not be created.
    let mut sink = None;
    let feed = opened.lines.map(|lines| {
        sink = Some(
            match OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&errors)
            {
                Ok(file) => {
                    moved.attach_errors(Some(file), Some(errors.clone()));
                    Ok(())
                }
                Err(error) => {
                    moved.attach_errors(None, None);
                    Err(error)
                }
            },
        );
        Feed::new(job_id.clone(), lines, stop_of(&job_cancel), clock.now())
    });
    if let Some(hosted) = &moved.progress.hosted {
        let errors_path = sink
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .map(|()| errors.as_path());
        // The keeper carries the monitor intent itself: a stderr file that
        // could not be created leaves `errors_path` empty, not the lines.
        if hosted
            .host
            .adopt(&hosted.id, &job_id, &path, errors_path, feed.is_some())
            .is_err()
        {
            hosted.host.stop(&hosted.id);
        }
    }
    // The moved job keeps the command's timeout (`docs/tools.md`,
    // "Timeout"), so the receipt names when it fires: the wall clock now
    // plus what is left of the drive's deadline, saturated when the
    // deadline already passed. A keeper-hosted move keeps no drive
    // deadline (`docs/tools.md`, "The keeper"), so the receipt reads the
    // wall the host transfer stored instead. Without a limit, or without a
    // deadline in hand, there is nothing to name. Captured before the job's
    // thread takes the move, beside the saved members above.
    let stop = match (limit, moved.progress.timeout_at) {
        (Some(limit), Some(timeout_at)) => clock
            .wall()
            .checked_add(timeout_at.saturating_duration_since(clock.now()))
            .map(|wall| (limit.ms, wall)),
        (Some(limit), None) => moved
            .progress
            .hosted
            .as_ref()
            .and_then(|hosted| hosted.deadline)
            .map(|wall| (limit.ms, wall)),
        _ => None,
    };
    let job_clock = Arc::clone(&clock);
    // The job's thread starts before the receipt is built, so its timeout
    // and stop hold while the receipt names the saved members.
    thread::spawn(move || {
        // The job's common finish consumes the guard, so the adopted end
        // still compares, restores and reports exactly once.
        let (finished, report) = moved.drive_job(job_clock.as_ref(), &job_cancel, stream, feed);
        let completed = match report {
            Some(report) => to_completed_reported(job_id, &path, finished, limit, Some(report)),
            None => to_completed(job_id, &path, finished, limit),
        };
        (end.0)(completed);
    });
    // The job is recorded running and its own drive thread has been
    // spawned: the start ends here, before any receipt work. The guard
    // writes exactly one `jobs.start` line on drop, with no tool name.
    if let Some((timing, started)) = start {
        drop(timing(Op::JobsStart, None, Some(started)));
    }
    // A monitor always has a limit, so the monitor branch holds one and
    // names its deadline in the receipt.
    if let Some(sink) = sink
        && let Some(limit) = limit
    {
        return with_spill_line(
            monitor_receipt(&opened.started, &opened.path, &errors, &sink, limit.ms),
            spill_line,
        );
    }
    // The receipt carries what the terminal printed in its first 250 ms.
    let first = terminal.then(|| {
        tty::wait_first_output(&shared, clock.as_ref(), cancel);
        tty::output_so_far(&opened.path)
    });
    let output = match first {
        Some(first) => terminal_receipt(
            &opened.started,
            &opened.path,
            &reason,
            members.as_deref(),
            &first,
        ),
        None => receipt(&opened.started, &opened.path, &reason, members.as_deref()),
    };
    // The deadline closes the receipt after any spill line (`docs/tools.md`,
    // "Moving to the background").
    with_deadline(with_spill_line(output, spill_line), stop)
}

/// Appends the timeout's stop line to a shell receipt that kept one, if
/// any. A monitor's receipt names its own deadline; this covers the shell
/// receipts only.
fn with_deadline(mut output: Output, stop: Option<(u64, SystemTime)>) -> Output {
    if let (Some((ms, wall)), Some(ContentPart::Text { text })) = (stop, output.content.first_mut())
    {
        text.push_str(&deadline_note(ms, wall));
        text.push('\n');
    }
    output
}

/// The receipt's closing line for a moved job that kept its timeout: when
/// Fiber stops it, and the timeout it carries. The stop wall renders in
/// UTC, whole seconds, like every other time the model reads.
fn deadline_note(ms: u64, stop: SystemTime) -> String {
    let when = contract::clock::utc_time(contract::clock::wall_ms(stop) / 1_000);
    format!(
        "Fiber stops it at {when} (timeout_ms {ms}). {}",
        super::MOVED_JOB_HINT
    )
}

/// The receipt with the spill's extra line naming a raw file left behind,
/// when there is one.
fn with_spill_line(mut output: Output, line: Option<String>) -> Output {
    if let (Some(line), Some(ContentPart::Text { text })) = (line, output.content.first_mut()) {
        text.push_str(&line);
        text.push('\n');
    }
    output
}

/// A `tty` command's receipt: how to type into it, and `first`, what the
/// terminal printed before the receipt.
fn terminal_receipt(
    started: &JobStarted,
    path: &Path,
    reason: &MoveReason,
    members: Option<&str>,
    first: &str,
) -> Output {
    let why = if matches!(reason, MoveReason::StartedInBackground) {
        IN_TERMINAL.to_owned()
    } else {
        sentence(reason, members)
    };
    let mut text = format!(
        "{why}\nJob {id}. Output: {path}. Type into it with `jobs write`; `jobs wait` waits for it.\n",
        id = started.job_id.0,
        path = path.display(),
    );
    if !first.is_empty() {
        text.push_str("Output so far:\n");
        text.push_str(first);
        if !first.ends_with('\n') {
            text.push('\n');
        }
    }
    Output {
        content: vec![ContentPart::Text { text }],
        jobs: vec![JobRecord::Started(started.clone())],
        ..Output::default()
    }
}

/// A monitor's standard error file: beside its output file, named
/// `<job_id>.stderr.log`. Restored jobs share it for their keeper-side
/// failure path.
pub(super) fn errors_path(output: &Path) -> std::path::PathBuf {
    let stem = output
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    output.with_file_name(format!("{stem}.stderr.log"))
}

/// A monitor's receipt: its files, and how its lines reach the model.
fn monitor_receipt(
    started: &JobStarted,
    path: &Path,
    errors: &Path,
    sink: &std::io::Result<()>,
    timeout_ms: u64,
) -> Output {
    let errors = match sink {
        Ok(()) => format!("Errors: {}.", errors.display()),
        Err(error) => format!(
            "Its standard error is discarded: {} could not be created ({error}).",
            errors.display()
        ),
    };
    let text = format!(
        "Started a monitor.\nJob {id}. Output: {path}. {errors} Lines it prints reach you in batches; its deadline is {timeout_ms} ms.\n",
        id = started.job_id.0,
        path = path.display(),
    );
    Output {
        content: vec![ContentPart::Text { text }],
        jobs: vec![JobRecord::Started(started.clone())],
        ..Output::default()
    }
}

/// `members` names what a shell that exited left running.
fn receipt(
    started: &JobStarted,
    path: &Path,
    reason: &MoveReason,
    members: Option<&str>,
) -> Output {
    let why = sentence(reason, members);
    let text = format!(
        "{why}\nJob {id}. Output: {path}. Read it with `read`; `jobs wait` waits for it.\n",
        id = started.job_id.0,
        path = path.display(),
    );
    Output {
        content: vec![ContentPart::Text { text }],
        jobs: vec![JobRecord::Started(started.clone())],
        ..Output::default()
    }
}

fn sentence(reason: &MoveReason, members: Option<&str>) -> String {
    match reason {
        MoveReason::AfterThirtySeconds => AFTER_THIRTY.to_owned(),
        MoveReason::StartedInBackground => STARTED.to_owned(),
        MoveReason::BackgroundCommand => COMMANDED.to_owned(),
        MoveReason::ShellExited { code } => shell_sentence(*code, members),
    }
}

fn shell_sentence(code: i32, members: Option<&str>) -> String {
    match members {
        Some(names) => format!(
            "The shell exited with code {code}, leaving {names} running, so it moved to the background."
        ),
        None => {
            format!("The shell exited with code {code}, so it moved to the background. {UNNAMED}")
        }
    }
}

/// What a member listing found. A successful listing with no rows is
/// `Empty`; a listing that failed or never answered is `Unavailable`,
/// which is not proof the group is empty.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum GroupMembers {
    /// Member names for the receipt, as `name (pid)`.
    Members(Vec<String>),
    /// A successful listing with no rows: the group is empty.
    Empty,
    /// The listing failed or never answered within [`PS_BOUND`].
    Unavailable,
}

/// The group's members as `name (pid)`, listed by `program` (`ps`).
/// `Empty` when it lists none; `Unavailable` when the listing fails or
/// has not finished within [`PS_BOUND`] on `clock`; then only that `ps`
/// is killed.
pub(super) fn group_members(program: &Path, pgid: u32, clock: &dyn Clock) -> GroupMembers {
    match listed(program, pgid, clock) {
        Some(rows) if rows.is_empty() => GroupMembers::Empty,
        Some(rows) => GroupMembers::Members(format_rows(&rows)),
        None => GroupMembers::Unavailable,
    }
}

/// Retries the read-only member query once after a spawn error, so a transient
/// host resource failure does not discard a valid listing.
fn retry_spawn_once<T>(mut spawn: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    match spawn() {
        Ok(value) => Ok(value),
        Err(_) => {
            thread::yield_now();
            spawn()
        }
    }
}

fn listed(program: &Path, pgid: u32, clock: &dyn Clock) -> Option<Vec<(u32, String)>> {
    let mut child = retry_spawn_once(|| {
        support::spawn::spawn(
            Command::new(program)
                .args(["-A", "-o", "pid=,pgid=,comm="])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null()),
        )
    })
    .ok()?;
    let (tx, rx) = mpsc::channel();
    let tick: Arc<dyn Wake> = Arc::new(Tick(tx.clone()));
    clock.subscribe(Arc::downgrade(&tick));
    let mut stdout = child.stdout.take();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(stdout) = stdout.as_mut() {
            let _read = stdout.read_to_end(&mut bytes);
        }
        let _sent = tx.send(Some(bytes));
    });
    let stdout = until_exited(&mut child, &rx, clock, clock.now().checked_add(PS_BOUND))?;
    Some(parse_ps(&String::from_utf8_lossy(&stdout), pgid))
}

/// `Some(bytes)` is `ps`'s whole output; `None` says the clock moved.
type Listed = Option<Vec<u8>>;

/// Wakes [`until_exited`] when the clock moves.
struct Tick(mpsc::Sender<Listed>);

impl Wake for Tick {
    fn wake(&self) {
        let _sent = self.0.send(None);
    }
}

/// `ps`'s output once its pipe closed and it exited successfully, all
/// before `deadline` on `clock`; else `None`, and at the deadline only this
/// `ps` is killed. A clock at or past the deadline hands the wait a zero
/// bound. Once the pipe closed, the exit is polled every [`PS_POLL`].
fn until_exited(
    child: &mut Child,
    rx: &mpsc::Receiver<Listed>,
    clock: &dyn Clock,
    deadline: Option<Instant>,
) -> Option<Vec<u8>> {
    let mut listed = None;
    let mut due = false;
    loop {
        if listed.is_some()
            && let Ok(Some(status)) = child.try_wait()
        {
            return listed.filter(|_| status.success());
        }
        if due {
            // Std's `Child::kill` signals this `ps` alone, never a group.
            let _killed = child.kill();
            let _reaped = child.wait();
            return None;
        }
        clock.wait_until(deadline, &mut |bound| {
            due = bound == Some(Duration::ZERO);
            let wait = match listed {
                Some(_) => Some(bound.map_or(PS_POLL, |bound| bound.min(PS_POLL))),
                None => bound,
            };
            #[allow(
                clippy::disallowed_methods,
                reason = "the bound the injected clock's wait_until hands this closure"
            )]
            let received = match wait {
                Some(wait) => rx.recv_timeout(wait).ok(),
                None => rx.recv().ok(),
            };
            if let Some(Some(bytes)) = received {
                listed = Some(bytes);
            }
        });
    }
}

fn parse_ps(text: &str, pgid: u32) -> Vec<(u32, String)> {
    let mut rows = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(pid) = parts.next().and_then(|word| word.parse::<u32>().ok()) else {
            continue;
        };
        let Some(group) = parts.next().and_then(|word| word.parse::<u32>().ok()) else {
            continue;
        };
        if group != pgid {
            continue;
        }
        let name = parts.collect::<Vec<_>>().join(" ");
        if name.is_empty() {
            continue;
        }
        rows.push((pid, name));
    }
    rows
}

fn format_rows(rows: &[(u32, String)]) -> Vec<String> {
    rows.iter()
        .map(|(pid, name)| format!("{name} ({pid})"))
        .collect()
}

/// The command's first line, cut to [`DESCRIPTION_LIMIT`] characters.
pub(super) fn description_of(command: &str) -> String {
    let line = command.lines().next().unwrap_or("");
    if line.chars().count() <= DESCRIPTION_LIMIT {
        return line.to_owned();
    }
    let mut cut: String = line.chars().take(DESCRIPTION_LIMIT - 1).collect();
    cut.push('\u{2026}');
    cut
}

/// The end maps as the foreground result does (`assemble`); a stop that
/// was not indeterminate is `cancelled`.
fn to_completed(
    job_id: JobId,
    path: &Path,
    finished: Finished,
    limit: Option<Limit>,
) -> JobCompleted {
    to_completed_reported(job_id, path, finished, limit, None)
}

/// The adopted end with the protected-path report of its guard: the same
/// outcome as [`to_completed`], carrying what the call's end restored.
/// A known stored output-write failure replaces the selected end, whatever
/// it was, with one shared override: the cap wins over every other end,
/// then a flood, then the stop or the process end the foreground maps.
pub(super) fn to_completed_reported(
    job_id: JobId,
    path: &Path,
    finished: Finished,
    limit: Option<Limit>,
    report: Option<ProtectedReport>,
) -> JobCompleted {
    let capped = finished.capped;
    let flooded = finished.flooded;
    // The cap wins over every other end, a cancel included; a flood wins
    // over every other end but the cap.
    let stopped =
        !capped && !flooded && finished.stop == Some(StopKind::Cancel) && !finished.indeterminate;
    // A moved job's timeout carries the hint from its receipt: the same
    // line a foreground kill says, plus how to keep a long-running
    // process. A monitor's deadline names itself; an indeterminate end
    // stays indeterminate, as `assemble_output` reads it first; and the
    // foreground `assemble` above stays byte-identical. The capped and
    // flooded branches below still win when they apply. Read before
    // `assemble_output` consumes the end.
    let moved_limit = match (finished.stop, limit) {
        (Some(StopKind::Timeout), Some(limit)) if !limit.monitor && !finished.indeterminate => {
            Some((limit.ms, limit.has_pipe))
        }
        _ => None,
    };
    let (mut output, pre_end, write_failure) = super::assemble_output(limit, finished, None, None);
    let failed_write = write_failure.is_some();
    if let Some((ms, has_pipe)) = moved_limit {
        output.error = Some(Failure::from(&ToolError::from(ShellError::TimedOutMoved {
            ms,
            has_pipe,
        })));
    }
    output.protected_paths = report.as_ref().filter(|report| !report.is_empty()).cloned();
    if let Some(write_failure) = write_failure {
        output.error = Some(super::hosted::override_write_failure(
            pre_end,
            &write_failure.path,
            flooded,
        ));
    } else if capped {
        output.error = Some(Failure::from(&ToolError::from(ShellError::Capped)));
    } else if flooded {
        output.error = Some(Failure::from(&ToolError::from(ShellError::Flooded)));
    }
    let status = if failed_write {
        Outcome::Failed
    } else if stopped {
        Outcome::Cancelled
    } else if output.error.is_some() {
        Outcome::Failed
    } else {
        Outcome::Completed
    };
    JobCompleted {
        job_id,
        status,
        output_tail: match status {
            Outcome::Failed | Outcome::Completed | Outcome::Cancelled => output_tail(path),
        },
        error: output.error,
        process: output.process,

        notice: None,
        changed_by: None,
        protected_paths: output.protected_paths,
    }
}

/// The last [`TAIL_BYTES`] of the file, read from there, decoded lossily.
pub(super) fn output_tail(path: &Path) -> Option<String> {
    output_tail_from(path, None)
}

/// Reads a detached log only when it is still a regular direct child of its
/// expected root. `O_NOFOLLOW | O_NONBLOCK` closes the symlink/FIFO race.
pub(super) fn output_tail_from(path: &Path, expected_root: Option<&Path>) -> Option<String> {
    if let Some(root) = expected_root
        && (!path.is_absolute() || path.parent() != Some(root) || path.file_name().is_none())
    {
        return None;
    }
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file() {
        return None;
    }
    let flags = rustix::fs::OFlags::RDONLY
        .union(rustix::fs::OFlags::NOFOLLOW)
        .union(rustix::fs::OFlags::NONBLOCK);
    let fd = rustix::fs::open(path, flags, rustix::fs::Mode::empty()).ok()?;
    let mut file = std::fs::File::from(fd);
    let opened = file.metadata().ok()?;
    if opened_file_is_rejected(&metadata, &opened) {
        return None;
    }
    let len = opened.len();
    let window = u64::try_from(TAIL_BYTES).unwrap_or(u64::MAX);
    file.seek(SeekFrom::Start(len.saturating_sub(window)))
        .ok()?;
    let mut bytes = Vec::with_capacity(TAIL_BYTES);
    file.take(window).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(align_char_boundary(&bytes)).into_owned();
    if text.is_empty() { None } else { Some(text) }
}

fn opened_file_is_rejected(metadata: &std::fs::Metadata, opened: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;

    !opened.file_type().is_file()
        || (opened.dev(), opened.ino()) != (metadata.dev(), metadata.ino())
}

#[cfg(test)]
#[path = "background_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "off_tools_tests.rs"]
mod off_tools_tests;
