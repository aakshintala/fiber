//! `open_in_editor`, Ctrl+G: the draft or file in `tui.editor`, `$VISUAL` or
//! `$EDITOR` (`docs/tui.md`, "The editor").

use std::ffi::c_int;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use contract::clock::Clock;
use rustix::process::Signal;
use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};

/// The notice when neither variable names an editor.
pub(crate) const NO_EDITOR: &str = "No editor set. Choose one in /settings: Editor.";

/// How many names [`TempFile::create`] tries before giving up.
const ATTEMPTS: usize = 16;

/// How long one wait poll sleeps: a shutdown signal ends the wait within
/// this after arriving, and an exited editor is noticed within this.
const POLL: Duration = Duration::from_millis(20);

/// Grace polls a TERM'd editor gets before SIGKILL: 800 ms, the grace
/// `docs/tools.md` gives a stop ("Stopping a command"). An injected clock
/// advances through them at once, so tests never wait it out.
const TERM_GRACE_POLLS: u32 = 40;

/// How an editor run ended: what the editor returned, or the shutdown
/// signal that ended the wait while the editor still ran.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome<T> {
    /// The editor exited: its result.
    Done(T),
    /// SIGTERM or SIGHUP arrived first: the signal's number.
    Stopped(c_int),
}

/// What [`open`] opens in the editor: a file, at its first changed line
/// when `line` names one (`docs/tui.md`, "Swapped views").
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenFile {
    /// The file to open; the editor creates it when missing.
    pub(crate) path: PathBuf,
    /// The first line to show, passed as `+N` ahead of the path. None
    /// opens at the top, on the command line byte-for-byte as before.
    pub(crate) line: Option<u64>,
}

/// The next temporary file's number in this process.
static NEXT: AtomicU64 = AtomicU64::new(0);

/// What the editor opens, and where its text goes back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    /// The whole draft, every token expanded.
    Draft,
    /// The paste token with this number.
    Token(usize),
    /// A focused conversation item, read only: what the editor returns
    /// is dropped.
    Item,
}

/// The non-empty `$VISUAL` or `$EDITOR` fallback, in priority order.
pub(crate) fn fallback(var: impl Fn(&str) -> Option<String>) -> Option<(&'static str, String)> {
    ["VISUAL", "EDITOR"].into_iter().find_map(|name| {
        var(name)
            .filter(|value| !value.trim().is_empty())
            .map(|value| (name, value))
    })
}

/// The editor command: the configured value when non-empty, else `$VISUAL`,
/// then `$EDITOR` when non-empty, read through `var`.
pub(crate) fn command(
    configured: Option<String>,
    var: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    configured
        .filter(|value| !value.trim().is_empty())
        .or_else(|| fallback(var).map(|(_, value)| value))
}

/// Runs `command` on a new temporary file holding `text`, in the
/// foreground with this process's stdio, and returns the file's text
/// afterwards. The file ends with a line break: the text's own, else one
/// added here, which is dropped from what is read back. So a file left as
/// it was returns the same text, and the editor's last line is the text's
/// last line. An error is the notice naming the
/// cause; the file is removed on every path. A shutdown signal ends the
/// wait with [`Outcome::Stopped`]: the editor is ended and the draft is
/// unchanged.
pub(crate) fn run(
    command: &str,
    text: &str,
    clock: &Arc<dyn Clock>,
) -> Outcome<Result<String, String>> {
    run_in(&std::env::temp_dir(), command, text, clock)
}

/// [`run`] with the temporary file in `dir`.
fn run_in(
    dir: &Path,
    command: &str,
    text: &str,
    clock: &Arc<dyn Clock>,
) -> Outcome<Result<String, String>> {
    let created = |err: io::Error| format!("Could not write a file for the editor: {err}");
    let (temp, mut file) = match TempFile::create(dir) {
        Ok(created) => created,
        Err(err) => return Outcome::Done(Err(created(err))),
    };
    let failed = |err: io::Error| Outcome::Done(Err(created(err)));
    let added = !text.ends_with('\n');
    let end: &[u8] = if added { b"\n" } else { b"" };
    if let Err(err) = file
        .write_all(text.as_bytes())
        .and_then(|()| file.write_all(end))
        .and_then(|()| file.flush())
    {
        return failed(err);
    }
    drop(file);
    match launch(command, &temp.0, None, clock, "; the draft is unchanged.") {
        Outcome::Done(Ok(())) => {}
        Outcome::Done(Err(message)) => return Outcome::Done(Err(message)),
        Outcome::Stopped(signal) => return Outcome::Stopped(signal),
    }
    let mut edited = match fs::read_to_string(&temp.0) {
        Ok(edited) => edited,
        Err(err) => {
            return Outcome::Done(Err(format!("Could not read the edited file: {err}")));
        }
    };
    if added && edited.ends_with('\n') {
        edited.pop();
    }
    Outcome::Done(Ok(edited))
}

/// Runs `command` on `path`, in the foreground with this process's stdio:
/// Ctrl+G on a configuration view's file (`docs/tui.md`, "Swapped
/// views"). The file need not exist; the editor creates it. An error is
/// the notice naming the cause. A shutdown signal ends the wait with
/// [`Outcome::Stopped`]: the editor is ended.
pub(crate) fn open(
    command: &str,
    path: &Path,
    line: Option<u64>,
    clock: &Arc<dyn Clock>,
) -> Outcome<Result<(), String>> {
    launch(command, path, line, clock, ".")
}

/// Runs `command` on `path` in the foreground and waits for it. A spawn or
/// wait error, a signal and a non-zero exit are the notice naming the
/// cause, a signal or exit ending with `ended`; a shutdown signal ends the
/// wait with [`Outcome::Stopped`].
fn launch(
    command: &str,
    path: &Path,
    line: Option<u64>,
    clock: &Arc<dyn Clock>,
    ended: &str,
) -> Outcome<Result<(), String>> {
    // Registered once per process, before the spawn, so an acknowledged
    // editor implies installed handlers. The clear sits before the spawn:
    // any signal after the clear is observed by the wait; anything before
    // it is stale by definition. Clearing on wait entry instead would
    // discard a signal arriving after the spawn but before the wait.
    let forward = forwarded();
    forward.int.swap(false, Ordering::SeqCst);
    forward.quit.swap(false, Ordering::SeqCst);
    forward.term.swap(false, Ordering::SeqCst);
    forward.hup.swap(false, Ordering::SeqCst);
    // `sh` splits the command, so a value with arguments such as `code -w`
    // works; the path goes in as `$1`, never through the split. A line
    // travels as its own `+N` positional ahead of the path, which stays
    // positional `$1`; with no line the command line stays byte-for-byte
    // what it was. The shell runs in Fiber's group, as on main: the wait
    // signals the shell pid alone, never the group.
    let script = match line {
        Some(n) => format!("{command} \"+{n}\" \"$1\""),
        None => format!("{command} \"$1\""),
    };
    let mut child = match support::spawn::spawn(
        Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .arg("sh")
            .arg(path),
    ) {
        Ok(child) => child,
        Err(err) => {
            return Outcome::Done(Err(format!("Could not start the editor: {err}")));
        }
    };
    let pid = child.id();
    let waited = wait(&mut child, clock, pid);
    let status = match waited {
        Ok(Waited::Exited(status)) => status,
        Ok(Waited::Stopped(signal)) => {
            return Outcome::Stopped(signal);
        }
        Err(err) => {
            return Outcome::Done(Err(format!("Could not start the editor: {err}")));
        }
    };
    if let Some(signal) = status.signal() {
        return Outcome::Done(Err(format!(
            "The editor was ended by signal {signal}{ended}"
        )));
    }
    if !status.success() {
        let code = status.code().unwrap_or_default();
        return Outcome::Done(Err(format!("The editor exited with status {code}{ended}")));
    }
    Outcome::Done(Ok(()))
}

/// How the editor wait ended: the editor's exit status, or the shutdown
/// signal that ended the wait while the editor still ran.
enum Waited {
    /// The editor exited: its status.
    Exited(std::process::ExitStatus),
    /// SIGTERM or SIGHUP arrived first: the signal's number.
    Stopped(c_int),
}

/// Waits for the editor `child` to exit, polling with `clock`. The shell
/// runs in Fiber's group, as on main, so a shutdown signal ends the shell
/// pid alone: a group send would signal Fiber itself. The wait SIGTERMs
/// the pid, polls `try_wait` through the grace, then SIGKILLs it with
/// [`Child::kill`] and reaps it, and ends with the signal's number, so
/// the loop quits with its code. SIGINT and SIGQUIT keep their behaviour:
/// the terminal's foreground signals reach this process, and the wait
/// forwards each one caught (`int`, `quit`) to the editor pid, so Ctrl+C
/// or Ctrl+\ typed while the editor has the terminal in cooked mode still
/// ends only the editor, and its death by one reads back as its signal,
/// as before.
fn wait(child: &mut Child, clock: &Arc<dyn Clock>, pid: u32) -> io::Result<Waited> {
    let forward = forwarded();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Waited::Exited(status));
        }
        // Co-pending shutdown signals resolve in no guaranteed order,
        // as on the loop's signal thread: the wait takes whichever flag
        // it observes first.
        let stopped = if forward.term.swap(false, Ordering::SeqCst) {
            SIGTERM
        } else if forward.hup.swap(false, Ordering::SeqCst) {
            SIGHUP
        } else {
            0
        };
        if stopped != 0 {
            // The editor may have exited already, and its status below
            // is dropped either way.
            match support::group::signal_process(pid, Signal::TERM) {
                Ok(()) | Err(_) => {}
            }
            // One ignoring SIGTERM survives it: force it down after the
            // grace, then reap the shell, which is the confirmation.
            for _ in 0..TERM_GRACE_POLLS {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) | Err(_) => clock.sleep(POLL),
                }
            }
            match child.kill() {
                Ok(_) | Err(_) => {}
            }
            drop(child.wait());
            return Ok(Waited::Stopped(stopped));
        }
        for (caught, signal) in [(&forward.int, Signal::INT), (&forward.quit, Signal::QUIT)] {
            if caught.swap(false, Ordering::SeqCst) {
                match support::group::signal_process(pid, signal) {
                    Ok(()) | Err(_) => {}
                }
            }
        }
        clock.sleep(POLL);
    }
}

/// The process's signal forwarding: the flags [`wait`] polls. Registered
/// once and never unregistered, so there is nothing to clean up and
/// nothing to leak. Each run clears the flags before its spawn, so a
/// signal from before the run never stops it.
struct Forwarded {
    int: Arc<AtomicBool>,
    quit: Arc<AtomicBool>,
    term: Arc<AtomicBool>,
    hup: Arc<AtomicBool>,
}

/// The process's forwarding, registered on first use.
static FORWARDED: OnceLock<Forwarded> = OnceLock::new();

/// Registers the process's forwarding on first use, before the spawn, so
/// an acknowledged editor implies installed handlers: an interrupt raised
/// after the acknowledgement is always forwarded, and a shutdown signal
/// always ends the wait, never missed. SIGINT and SIGQUIT forward to the
/// editor pid, and the shutdown signals end [`wait`] itself. A failed
/// registration leaves its flag unset, as before.
fn forwarded() -> &'static Forwarded {
    FORWARDED.get_or_init(|| {
        let flag = |signal| {
            let caught = Arc::new(AtomicBool::new(false));
            match signal_hook::flag::register(signal, Arc::clone(&caught)) {
                Ok(_) | Err(_) => {}
            }
            caught
        };
        let int = flag(SIGINT);
        let quit = flag(SIGQUIT);
        let term = flag(SIGTERM);
        let hup = flag(SIGHUP);
        Forwarded {
            int,
            quit,
            term,
            hup,
        }
    })
}

/// The temporary file the editor opens, removed when dropped.
struct TempFile(PathBuf);

impl TempFile {
    /// Creates `fiber-draft-<pid>-<n>.md` in `dir`, new and readable by
    /// this user alone, trying the next `n` when the name is taken.
    fn create(dir: &Path) -> io::Result<(Self, File)> {
        let mut taken = None;
        for _ in 0..ATTEMPTS {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("fiber-draft-{}-{n}.md", std::process::id()));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(file) => return Ok((Self(path), file)),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => taken = Some(err),
                Err(err) => return Err(err),
            }
        }
        Err(taken.unwrap_or_else(|| io::Error::other("no free name")))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        fs::remove_file(&self.0).unwrap_or(());
    }
}

#[cfg(test)]
#[path = "editor_tests.rs"]
mod tests;
