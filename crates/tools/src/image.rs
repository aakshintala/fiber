//! `read` of an image (`docs/tools.md`, "read"): one child process, `fiber
//! image`, processes the file once and writes the result to the session's
//! `artifacts/` (`docs/model-routing.md`, "Image limits"). The session runs no
//! image code (`docs/invocation.md`, "Processes").

use std::io::Write as _;
use std::io::{self, Read};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{
    Child, ChildStderr, ChildStdout, Command, ExitStatus, Output as Collected, Stdio,
};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use contract::diag::{Op, Timing};
use contract::images::{ImageError, Images};
use contract::provider::ImageRef;
use contract::shapes::ContentPart;
use contract::tool::{Cancel, Output};
use rustix::event::{PollFd, PollFlags, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::process::Signal;
use serde_json::Value;
use support::clock::{Clock, System};

use crate::error::ImageReadError;
use crate::tool_util::{errored, text_output};

/// How much of the child's standard error a failure message keeps.
const MESSAGE_CAP: usize = 2048;

/// The wiring of one session's image child.
pub struct ImageChild {
    fiber: PathBuf,
    artifacts: PathBuf,
    /// The program that renders a PDF's pages (`docs/tools.md`, "read"):
    /// `pdftoppm` on `PATH` unless [`crate::Files::with_renderer`] said otherwise.
    pub(crate) renderer: PathBuf,
    /// Times one image child's work as `picture.run`, when installed by
    /// [`ImageChild::with_timing`]. Each invocation starts its own scope;
    /// nothing is kept on the driver.
    timing: Option<Timing>,
    /// Times bounded waits while the child runs.
    clock: Arc<dyn Clock>,
}

impl ImageChild {
    /// Runs `fiber image` with `fiber`, the running binary, writing into
    /// `artifacts`, the session's `artifacts/` directory.
    pub fn new(fiber: PathBuf, artifacts: PathBuf) -> Self {
        Self {
            fiber,
            artifacts,
            renderer: PathBuf::from("pdftoppm"),
            timing: None,
            clock: Arc::new(System),
        }
    }

    /// Uses `clock` for bounded child waits in tests.
    #[cfg(test)]
    pub(crate) fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Times one image child's work as `picture.run`, from spawning it to
    /// its answer. Set before the call, as [`crate::Files::with_timing`]
    /// does while building the child: building starts no scope, and each
    /// entered invocation owns its guard.
    #[must_use]
    pub fn with_timing(self, timing: Timing) -> Self {
        Self {
            timing: Some(timing),
            ..self
        }
    }

    /// Starts one `picture.run` scope through the installed timing: `None`
    /// when no timing is installed, or when the installed callable answers
    /// `None`, which never rearms later in the same invocation. The one
    /// shared timing implementation owns the clock and the writer, so no
    /// clock is read and no arithmetic happens here.
    pub(crate) fn timed(&self) -> Option<Box<dyn Send>> {
        self.timing
            .as_ref()
            .and_then(|timing| timing(Op::PictureRun, None, None))
    }

    /// The running binary `read` runs again as the child.
    pub(crate) fn fiber(&self) -> &Path {
        &self.fiber
    }

    /// The session's `artifacts/` directory the child writes into.
    pub(crate) fn artifacts(&self) -> &Path {
        &self.artifacts
    }

    /// The program that renders a PDF's pages.
    pub(crate) fn renderer(&self) -> &Path {
        &self.renderer
    }
}

/// Test-only spawn reporting for unit fixtures: each spawn on an installed
/// thread reports its pid, so the test arms that group's watchdog. The child
/// is always a group leader; release builds hold no reporting hook.
#[cfg(test)]
pub(crate) mod test_spawn {
    use std::cell::RefCell;
    use std::sync::mpsc::Sender;

    thread_local! {
        static REPORT: RefCell<Option<Sender<u32>>> = const { RefCell::new(None) };
    }

    /// Reporting installed until the guard drops. Installed on the thread
    /// that spawns, which is the worker thread for calls that run
    /// off-thread; that thread's exit clears it.
    pub(crate) struct Guard;

    /// Reports every later spawn on this thread to `report` until the
    /// returned guard drops.
    pub(crate) fn install(report: Sender<u32>) -> Guard {
        REPORT.with(|slot| *slot.borrow_mut() = Some(report));
        Guard
    }

    /// Reports one spawned child's pid.
    pub(crate) fn after_spawn(id: u32) {
        REPORT.with(|slot| {
            if let Some(report) = slot.borrow().as_ref() {
                match report.send(id) {
                    Ok(()) | Err(_) => {}
                }
            }
        });
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            REPORT.with(|slot| slot.borrow_mut().take());
        }
    }
}

impl Images for ImageChild {
    fn process(&self, bytes: &[u8], cancel: &dyn Cancel) -> Result<ImageRef, ImageError> {
        if cancel.is_cancelled() {
            return Err(ImageError::Cancelled);
        }
        let stem = fresh_stem("i");
        let mut command = Command::new(&self.fiber);
        command
            .arg("image")
            .arg("/dev/stdin")
            .arg(&self.artifacts)
            .arg(&stem)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // The scope starts after the pre-cancel check, the fresh stem and
        // the command's assembly, immediately before the spawn: a spawn
        // failure is an entered call and drops it once, as every later
        // return after entry does.
        let _timer = self.timed();
        command.process_group(0);
        let spawned = command.spawn();
        #[cfg(test)]
        if let Ok(child) = spawned.as_ref() {
            test_spawn::after_spawn(child.id());
        }
        let mut process = match spawned {
            Ok(process) => process,
            Err(error) => {
                return Err(ImageError::Failed(format!(
                    "the image child could not start: {error}."
                )));
            }
        };
        let started = self.clock.now();
        let (out, err) = match drains(process.stdout.take(), process.stderr.take()) {
            Ok(drains) => drains,
            Err(error) => {
                stop_process_group(&mut process);
                return Err(ImageError::Failed(format!(
                    "the image child could not read its output: {error}."
                )));
            }
        };
        let stdin = process.stdin.take();
        // The writer runs on a scoped thread borrowing `bytes`, so no copy.
        // Its readers drain both pipes as the child writes. Every child wait
        // and pipe drain shares the same bound and cancellation check.
        let (wait, write) = thread::scope(|scope| {
            let writer = scope.spawn(move || {
                let Some(mut stdin) = stdin else {
                    return Ok(());
                };
                stdin.write_all(bytes)
            });
            let wait = wait_for_child(&mut process, cancel, self.clock.as_ref(), started);
            let write = match writer.join() {
                Ok(result) => result,
                Err(_) => Err(io::Error::other("the image writer panicked")),
            };
            (wait, write)
        });
        let status = match wait {
            ChildWait::Exited(status) => status,
            ChildWait::Cancelled => {
                let _discarded = stop_drains(out, err);
                return Err(ImageError::Cancelled);
            }
            ChildWait::TimedOut => {
                let _discarded = stop_drains(out, err);
                return Err(ImageError::Failed(DRAIN_TIMEOUT_MESSAGE.to_owned()));
            }
            ChildWait::Failed(error) => {
                let _discarded = stop_drains(out, err);
                return Err(ImageError::Failed(format!(
                    "the image child could not start: {error}."
                )));
            }
        };
        match wait_for_drains(
            &mut process,
            out.as_ref(),
            err.as_ref(),
            cancel,
            self.clock.as_ref(),
            started,
        ) {
            DrainsWait::Complete => {}
            DrainsWait::Cancelled => {
                let _discarded = stop_drains(out, err);
                return Err(ImageError::Cancelled);
            }
            DrainsWait::TimedOut => {
                let _discarded = stop_drains(out, err);
                return Err(ImageError::Failed(DRAIN_TIMEOUT_MESSAGE.to_owned()));
            }
        }
        let (stdout, stderr) = join_drains(out, err);
        let collected = Collected {
            status,
            stdout,
            stderr,
        };
        map_process(&collected, &stem, write)
    }
}

/// Maps the child's exit and output to the processed reference. A write
/// error after the child exited reports the exit first: an exit the
/// mapping reports wins over the pipe.
fn map_process(
    output: &Collected,
    stem: &str,
    write: std::io::Result<()>,
) -> Result<ImageRef, ImageError> {
    let message = capped(&output.stderr);
    match output.status.code() {
        Some(0) => {
            if let Err(error) = write {
                return Err(ImageError::Failed(format!(
                    "the image child did not take the image: {error}."
                )));
            }
            match parse(&output.stdout, stem) {
                Ok(stored) => Ok(image_ref(&stored)),
                Err(why) => Err(ImageError::Failed(format!("the image child {why}."))),
            }
        }
        Some(1) => Err(ImageError::Unreadable(message)),
        Some(code) => Err(ImageError::Failed(format!(
            "the image child exited with status {code}: {message}"
        ))),
        None => Err(ImageError::Failed(format!(
            "the image child was killed by a signal: {message}"
        ))),
    }
}

/// What the child printed on success.
struct Stored {
    file: String,
    mime_type: String,
    width: u32,
    height: u32,
}

/// Reads `bytes`, already resolved and classified as an image, through
/// the image child on its standard input.
pub(crate) fn read(
    child: Option<&ImageChild>,
    path: &Path,
    bytes: &[u8],
    cancel: &dyn Cancel,
) -> Output {
    let Some(child) = child else {
        return errored(ImageReadError::NotConfigured);
    };
    match child.process(bytes, cancel) {
        Ok(reference) => rendered_ref(&reference),
        Err(ImageError::Unreadable(message)) => errored(ImageReadError::Unreadable {
            path: path.to_path_buf(),
            message,
        }),
        Err(ImageError::Failed(message)) => errored(ImageReadError::ChildFailed { message }),
        Err(ImageError::Cancelled) => text_output("Cancelled and stopped.\n".to_owned()),
    }
}

/// A fresh stem per call: an older log line's path never points at new
/// bytes. `prefix` is `i` for an image and `p` for a PDF.
pub(crate) fn fresh_stem(prefix: &str) -> String {
    support::mint(&format!("{prefix}_"))
}

/// Whether `file` is the name asked for: `<stem>.<ext>`, where `<ext>` is
/// one or more ASCII letters or digits. That shape has no separator, no
/// `..` and no second dot.
fn valid_file(stem: &str, file: &str) -> bool {
    let Some(rest) = file.strip_prefix(stem) else {
        return false;
    };
    let Some(ext) = rest.strip_prefix('.') else {
        return false;
    };
    !ext.is_empty() && ext.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// How often the wait looks for a cancel and for the child's exit. Picked,
/// not measured: a cancel stops the child within one interval.
const POLL: Duration = Duration::from_millis(50);

/// The child and its pipe drains must finish within this clock bound.
const DRAIN_BOUND: Duration = Duration::from_secs(2);

const DRAIN_TIMEOUT_MESSAGE: &str = "the image child did not finish before its drain bound.";

/// One pipe reader that can be woken and joined before its output is dropped.
struct Drain {
    stop: DrainStop,
    reader: Option<thread::JoinHandle<Vec<u8>>>,
}

impl Drain {
    fn is_finished(&self) -> bool {
        self.reader
            .as_ref()
            .is_none_or(thread::JoinHandle::is_finished)
    }

    fn join(mut self) -> Vec<u8> {
        self.join_reader()
    }

    fn stop_and_join(mut self) -> Vec<u8> {
        self.stop.stop();
        self.join_reader()
    }

    fn join_reader(&mut self) -> Vec<u8> {
        self.reader
            .take()
            .and_then(|reader| reader.join().ok())
            .unwrap_or_default()
    }
}

/// Closing the writer wakes the reader's poll without relying on pipe data.
struct DrainStop(Mutex<Option<io::PipeWriter>>);

impl DrainStop {
    fn stop(&self) {
        let writer = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        drop(writer);
    }
}

/// Starts nonblocking readers for both output pipes. If the second reader
/// cannot start, the first is stopped before the caller tears down the child.
fn drains(
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
) -> io::Result<(Option<Drain>, Option<Drain>)> {
    let stdout = stdout.map(drain).transpose()?;
    let stderr = match stderr.map(drain).transpose() {
        Ok(stderr) => stderr,
        Err(error) => {
            if let Some(stdout) = stdout {
                let _discarded = stdout.stop_and_join();
            }
            return Err(error);
        }
    };
    Ok((stdout, stderr))
}

fn drain(pipe: impl Read + AsFd + Send + 'static) -> io::Result<Drain> {
    let (wake, stop) = io::pipe()?;
    fcntl_setfl(&pipe, fcntl_getfl(&pipe)?.union(OFlags::NONBLOCK))?;
    let reader = thread::spawn(move || read_pipe(pipe, wake));
    Ok(Drain {
        stop: DrainStop(Mutex::new(Some(stop))),
        reader: Some(reader),
    })
}

/// Polls a nonblocking child pipe with a wake pipe, so the stop wins even
/// when an escaped grandchild keeps the child's pipe open.
fn read_pipe(mut pipe: impl Read + AsFd, wake: io::PipeReader) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        let mut fds = [
            PollFd::new(&wake, PollFlags::IN),
            PollFd::new(&pipe, PollFlags::IN),
        ];
        match poll(&mut fds, None) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return bytes,
        }
        let [stopped, readable] = &fds;
        if !stopped.revents().is_empty() {
            return bytes;
        }
        if readable.revents().is_empty() {
            continue;
        }
        match pipe.read(&mut buffer) {
            Ok(0) => return bytes,
            Ok(length) => bytes.extend(buffer.iter().take(length).copied()),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return bytes,
        }
    }
}

fn stop_drains(stdout: Option<Drain>, stderr: Option<Drain>) -> (Vec<u8>, Vec<u8>) {
    (
        stdout.map(Drain::stop_and_join).unwrap_or_default(),
        stderr.map(Drain::stop_and_join).unwrap_or_default(),
    )
}

fn join_drains(stdout: Option<Drain>, stderr: Option<Drain>) -> (Vec<u8>, Vec<u8>) {
    (
        stdout.map(Drain::join).unwrap_or_default(),
        stderr.map(Drain::join).unwrap_or_default(),
    )
}

enum ChildWait {
    Exited(ExitStatus),
    Cancelled,
    TimedOut,
    Failed(io::Error),
}

enum DrainsWait {
    Complete,
    Cancelled,
    TimedOut,
}

fn wait_for_child(
    child: &mut Child,
    cancel: &dyn Cancel,
    clock: &dyn Clock,
    started: std::time::Instant,
) -> ChildWait {
    loop {
        if cancel.is_cancelled() {
            stop_process_group(child);
            return ChildWait::Cancelled;
        }
        let elapsed = clock.now().saturating_duration_since(started);
        if elapsed >= DRAIN_BOUND {
            stop_process_group(child);
            return ChildWait::TimedOut;
        }
        match child.try_wait() {
            Ok(Some(status)) => return ChildWait::Exited(status),
            Ok(None) => clock.sleep(POLL.min(DRAIN_BOUND.saturating_sub(elapsed))),
            Err(error) => {
                stop_process_group(child);
                return ChildWait::Failed(error);
            }
        }
    }
}

fn wait_for_drains(
    child: &mut Child,
    stdout: Option<&Drain>,
    stderr: Option<&Drain>,
    cancel: &dyn Cancel,
    clock: &dyn Clock,
    started: std::time::Instant,
) -> DrainsWait {
    loop {
        if cancel.is_cancelled() {
            stop_process_group(child);
            return DrainsWait::Cancelled;
        }
        let elapsed = clock.now().saturating_duration_since(started);
        if elapsed >= DRAIN_BOUND {
            stop_process_group(child);
            return DrainsWait::TimedOut;
        }
        if stdout.is_none_or(Drain::is_finished) && stderr.is_none_or(Drain::is_finished) {
            return DrainsWait::Complete;
        }
        clock.sleep(POLL.min(DRAIN_BOUND.saturating_sub(elapsed)));
    }
}

/// Kills and reaps a child group after cancellation, a drain bound or error.
fn stop_process_group(child: &mut Child) {
    match support::group::signal(child.id(), Signal::KILL) {
        Ok(()) | Err(_) => {}
    }
    match child.kill() {
        Ok(()) | Err(_) => {}
    }
    match child.wait() {
        Ok(_) | Err(_) => {}
    }
}

fn drain_timeout() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, DRAIN_TIMEOUT_MESSAGE)
}

/// Runs `command` to its end: the PDF child and `pdftoppm`
/// share this cancel-and-wait loop (`docs/tools.md`, "read"). `None` means
/// cancellation: the process is killed and reaped, and its output is dropped.
/// A drain timeout is `Some(Err(TimedOut))`, not a cancellation.
pub(crate) fn run_to_end(
    command: &mut Command,
    cancel: &dyn Cancel,
) -> Option<std::io::Result<Collected>> {
    run_to_end_clock(command, cancel, &System)
}

#[cfg(test)]
fn run_to_end_with_clock(
    command: &mut Command,
    cancel: &dyn Cancel,
    clock: &dyn Clock,
) -> Option<std::io::Result<Collected>> {
    run_to_end_clock(command, cancel, clock)
}

fn run_to_end_clock(
    command: &mut Command,
    cancel: &dyn Cancel,
    clock: &dyn Clock,
) -> Option<std::io::Result<Collected>> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let spawned = command.spawn();
    let mut process = match spawned {
        Ok(process) => process,
        Err(error) => return Some(Err(error)),
    };
    #[cfg(test)]
    test_spawn::after_spawn(process.id());
    let started = clock.now();
    let (out, err) = match drains(process.stdout.take(), process.stderr.take()) {
        Ok(drains) => drains,
        Err(error) => {
            stop_process_group(&mut process);
            return Some(Err(error));
        }
    };
    let status = match wait_for_child(&mut process, cancel, clock, started) {
        ChildWait::Exited(status) => status,
        ChildWait::Cancelled => {
            let _discarded = stop_drains(out, err);
            return None;
        }
        ChildWait::TimedOut => {
            let _discarded = stop_drains(out, err);
            return Some(Err(drain_timeout()));
        }
        ChildWait::Failed(error) => {
            let _discarded = stop_drains(out, err);
            return Some(Err(error));
        }
    };
    match wait_for_drains(
        &mut process,
        out.as_ref(),
        err.as_ref(),
        cancel,
        clock,
        started,
    ) {
        DrainsWait::Complete => {}
        DrainsWait::Cancelled => {
            let _discarded = stop_drains(out, err);
            return None;
        }
        DrainsWait::TimedOut => {
            let _discarded = stop_drains(out, err);
            return Some(Err(drain_timeout()));
        }
    }
    let (stdout, stderr) = join_drains(out, err);
    Some(Ok(Collected {
        status,
        stdout,
        stderr,
    }))
}

/// The first [`MESSAGE_CAP`] bytes of `stderr`, cut at a character boundary,
/// without the trailing newline.
pub(crate) fn capped(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let text = text.trim_end();
    text.get(..text.floor_char_boundary(MESSAGE_CAP))
        .unwrap_or_default()
        .to_owned()
}

/// The one JSON line the child prints, or why it is not. The named file
/// must be the one asked for.
fn parse(stdout: &[u8], stem: &str) -> Result<Stored, &'static str> {
    let text = std::str::from_utf8(stdout).map_err(|_| "printed text that is not UTF-8")?;
    let line = text.strip_suffix('\n').unwrap_or(text);
    if line.contains('\n') {
        return Err("printed more than one line");
    }
    let value: Value = serde_json::from_str(line).map_err(|_| "printed a line that is not JSON")?;
    let string = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    let number = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
    };
    match (
        string("file"),
        string("mime_type"),
        number("width"),
        number("height"),
    ) {
        (Some(file), Some(mime_type), Some(width), Some(height)) => {
            if !valid_file(stem, &file) {
                return Err("named a file other than the one asked for");
            }
            Ok(Stored {
                file,
                mime_type,
                width,
                height,
            })
        }
        _ => Err("printed a line without file, mime_type, width and height"),
    }
}

fn image_ref(stored: &Stored) -> ImageRef {
    ImageRef {
        path: format!("artifacts/{}", stored.file),
        mime_type: stored.mime_type.clone(),
        width: stored.width,
        height: stored.height,
    }
}

fn rendered_ref(reference: &ImageRef) -> Output {
    Output {
        content: vec![
            ContentPart::Text {
                text: format!(
                    "Image: {}x{} {}.\n",
                    reference.width, reference.height, reference.mime_type
                ),
            },
            ContentPart::Image {
                path: reference.path.clone(),
                mime_type: reference.mime_type.clone(),
                width: reference.width,
                height: reference.height,
            },
        ],
        ..Output::default()
    }
}

#[cfg(test)]
#[path = "image_tests.rs"]
mod tests;
