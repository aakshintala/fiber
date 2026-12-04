//! `read` of an image (`docs/tools.md`, "read"): one child process, `fiber
//! image`, processes the file once and writes the result to the session's
//! `artifacts/` (`docs/model-routing.md`, "Image limits"). The session runs no
//! image code (`docs/invocation.md`, "Processes").

use std::io::Read;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output as Collected, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use contract::diag::{Op, Timing};
use contract::images::{ImageError, Images};
use contract::provider::ImageRef;
use contract::shapes::ContentPart;
use contract::tool::{Cancel, Output};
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
/// thread joins a new process group and reports the child's pid, so the test
/// arms that group's watchdog. Production grouping and cancellation are
/// unchanged, and release builds hold no hook.
#[cfg(test)]
pub(crate) mod test_spawn {
    use std::cell::RefCell;
    use std::os::unix::process::CommandExt as _;
    use std::process::Command;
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

    /// Joins the spawn to a new group when reporting is installed.
    pub(crate) fn before_spawn(command: &mut Command) {
        REPORT.with(|slot| {
            if slot.borrow().is_some() {
                command.process_group(0);
            }
        });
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
        #[cfg(test)]
        test_spawn::before_spawn(&mut command);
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
        let out = process.stdout.take().map(drain);
        let err = process.stderr.take().map(drain);
        let stdin = process.stdin.take();
        // The writer runs on a scoped thread borrowing `bytes`, so no copy;
        // the drains are already running, so neither pipe fills while the
        // other is read. The calling thread runs the same cancel-and-wait
        // loop as `read`, so a cancel while the write is blocked still
        // kills and reaps the child, then joins the writer.
        let (status, write) = thread::scope(|scope| {
            let writer = scope.spawn(move || {
                let Some(mut stdin) = stdin else {
                    return Ok(());
                };
                stdin.write_all(bytes)
            });
            let status = loop {
                if cancel.is_cancelled() {
                    // `Child::kill` signals this one pid: the child is not
                    // a group leader, so no group signal is involved.
                    // Already exited, or killed here: either way it is
                    // reaped. The writer's next write then fails with
                    // EPIPE, and the scope joins it.
                    drop(process.kill());
                    drop(process.wait());
                    break None;
                }
                match process.try_wait() {
                    Ok(Some(status)) => break Some(Ok(status)),
                    Ok(None) => {
                        // The wait is for a child's exit or a cancel, which an
                        // injected clock sees neither of.
                        self.clock.sleep(POLL);
                    }
                    Err(error) => break Some(Err(error)),
                }
            };
            let write = match writer.join() {
                Ok(result) => result,
                Err(_) => Err(std::io::Error::other("the image writer panicked")),
            };
            (status, write)
        });
        let Some(status) = status else {
            return Err(ImageError::Cancelled);
        };
        let status = match status {
            Ok(status) => status,
            Err(error) => {
                return Err(ImageError::Failed(format!(
                    "the image child could not start: {error}."
                )));
            }
        };
        let join = |handle: Option<thread::JoinHandle<Vec<u8>>>| {
            handle
                .and_then(|handle| handle.join().ok())
                .unwrap_or_default()
        };
        let collected = Collected {
            status,
            stdout: join(out),
            stderr: join(err),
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
#[cfg(test)]
const DRAIN_BOUND: Duration = Duration::from_secs(2);

#[cfg(test)]
const DRAIN_TIMEOUT_MESSAGE: &str = "the image child did not finish before its drain bound.";

/// Reads a pipe to its end on its own thread, so neither pipe fills while
/// the other is read.
fn drain(mut pipe: impl Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        // A read error ends the capture with what arrived.
        let _ended = pipe.read_to_end(&mut bytes);
        bytes
    })
}

/// Runs `command` to its end: the PDF child and `pdftoppm`
/// share this cancel-and-wait loop (`docs/tools.md`, "read"). `None` when
/// the call was cancelled: the process is then killed and reaped, and its
/// output is dropped.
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
    #[cfg(test)]
    test_spawn::before_spawn(&mut *command);
    let spawned = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut process = match spawned {
        Ok(process) => process,
        Err(error) => return Some(Err(error)),
    };
    #[cfg(test)]
    test_spawn::after_spawn(process.id());
    let out = process.stdout.take().map(drain);
    let err = process.stderr.take().map(drain);
    let status = loop {
        if cancel.is_cancelled() {
            // `Child::kill` signals this one pid: the child is not a group
            // leader, so no group signal is involved. Already exited, or
            // killed here: either way it is reaped. The pipe threads are left
            // to end with the pipes.
            drop(process.kill());
            // A `wait` failure is dropped: the output is dropped too, and
            // the error has no caller to act on it.
            drop(process.wait());
            return None;
        }
        match process.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                // The wait is for a child's exit or a cancel, which an
                // injected clock sees neither of.
                clock.sleep(POLL);
            }
            Err(error) => break Err(error),
        }
    };
    let join = |handle: Option<thread::JoinHandle<Vec<u8>>>| {
        handle
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default()
    };
    Some(status.map(|status| Collected {
        status,
        stdout: join(out),
        stderr: join(err),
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
