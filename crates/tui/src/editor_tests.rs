//! Tests for Ctrl+G: choosing what opens, running the editor on a
//! temporary file, and applying what it returns.

use super::{NEXT, NO_EDITOR, Outcome, Target, TempFile, command, open, run_in};
use crate::app::{App, Effect};
use crate::keys::{Edit, Key};
use contract::clock::Clock;
use fakes::Deadline;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

/// One named wall-clock deadline for every blocking wait.
const DEADLINE: Duration = Duration::from_secs(10);

/// `n` numbered lines joined by line breaks.
fn lines(n: usize) -> String {
    (1..=n)
        .map(|at| format!("l{at}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn visual_wins_then_editor_and_empty_values_do_not_count() {
    let env = |visual: Option<&str>, editor: Option<&str>| {
        let visual = visual.map(str::to_owned);
        let editor = editor.map(str::to_owned);
        command(None, move |name| match name {
            "VISUAL" => visual.clone(),
            "EDITOR" => editor.clone(),
            _ => None,
        })
    };
    assert_eq!(env(Some("code -w"), Some("vi")), Some("code -w".to_owned()));
    assert_eq!(env(None, Some("vi")), Some("vi".to_owned()));
    assert_eq!(env(Some(""), Some("vi")), Some("vi".to_owned()));
    assert_eq!(env(Some(" "), Some("vi")), Some("vi".to_owned()));
    assert_eq!(env(None, Some("")), None);
    assert_eq!(env(None, None), None);
    assert_eq!(
        command(Some("nvim".to_owned()), |_| Some("vi".to_owned())),
        Some("nvim".to_owned())
    );
    assert_eq!(
        command(Some("  ".to_owned()), |_| Some("vi".to_owned())),
        Some("vi".to_owned())
    );
}

/// A fake editor in its own directory, and the directory the temporary
/// files go in. Dropping it kills any process still running its script.
struct Fake {
    /// Holds the script and what it copies out.
    dir: fakes::TempDir,
    /// Where the temporary files are made.
    temp: fakes::TempDir,
    /// The script, run through `/bin/sh`.
    script: PathBuf,
    /// The acknowledgement line the script writes when it blocks, when
    /// its body names `$READY`.
    ready: Option<fakes::children::Ready>,
    watchdog: Option<fakes::Watchdog>,
}

impl Fake {
    /// A fake editor whose script is `body`; `$OUT` in it is the
    /// directory for what it copies out, and `$READY` the line to
    /// acknowledge with when it blocks (`fakes::children::Ready`).
    fn new(body: &str) -> Self {
        let dir = fakes::TempDir::new("editor");
        let temp = fakes::TempDir::new("drafts");
        let ready = body
            .contains("$READY")
            .then(|| fakes::children::Ready::new(dir.path()));
        let script = dir.path().join("editor.sh");
        let body = body.replace("$OUT", &dir.path().display().to_string());
        let body = body.replace(
            "$READY",
            &ready
                .as_ref()
                .map(|ready| ready.path().display().to_string())
                .unwrap_or_default(),
        );
        std::fs::write(&script, body).unwrap_or_else(|err| panic!("script: {err}"));
        let watchdog = Some(fakes::Watchdog::matching(&script.display().to_string()));
        Self {
            dir,
            temp,
            script,
            ready,
            watchdog,
        }
    }

    /// The editor command `/bin/sh <script>`, with `before` ahead of it and
    /// `after` behind it.
    fn command(&self, before: &str, after: &str) -> String {
        format!("{before}/bin/sh {}{after}", self.script.display())
    }

    /// Runs `command` on `text` with one deadline.
    #[track_caller]
    fn run_command(&self, command: String, text: &str) -> Result<String, String> {
        let temp = self.temp.path().to_path_buf();
        let text = text.to_owned();
        let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
        let (done, finished) = mpsc::channel();
        std::thread::Builder::new()
            .name("editor-run".to_owned())
            .spawn(move || {
                done.send(run_in(&temp, &command, &text, &clock))
                    .unwrap_or(())
            })
            .unwrap_or_else(|err| panic!("spawn: {err}"));
        match Deadline::after(DEADLINE).recv(&finished) {
            Ok(Outcome::Done(result)) => result,
            Ok(Outcome::Stopped(signal)) => {
                panic!("the editor wait ended on signal {signal} with no signal raised")
            }
            Err(err) => panic!("waited {DEADLINE:?} for the editor: {err}"),
        }
    }

    /// Runs the editor `/bin/sh <script>` on `text` with one deadline.
    #[track_caller]
    fn run(&self, text: &str) -> Result<String, String> {
        self.run_command(self.command("", ""), text)
    }

    /// Waits one deadline for the script's acknowledgement line, and
    /// returns its pids: the block below is active, so a signal raised
    /// now cannot land before the wait it must end.
    #[track_caller]
    fn wait_ready(&self) -> Vec<u32> {
        match &self.ready {
            Some(ready) => ready.wait(fakes::Deadline::after(DEADLINE)),
            None => panic!("the script names no $READY line to wait for"),
        }
    }

    /// The files left where the temporary files are made.
    fn left(&self) -> Vec<String> {
        names(self.temp.path())
    }

    /// The path of something the script copied out.
    fn out(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        if let Some(watchdog) = self.watchdog.take() {
            watchdog.stand_down(fakes::Deadline::after(DEADLINE));
        }
    }
}

/// The names in `dir`.
fn names(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap_or_else(|err| panic!("read_dir: {err}"))
        .filter_map(Result::ok)
        // This marker belongs to the TempDir helper, not the editor output.
        .filter(|entry| entry.file_name().to_string_lossy() != ".fiber-owner-pid")
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn the_editor_gets_a_private_file_holding_the_text_and_its_edit_returns() {
    let fake = Fake::new(
        "cp -p \"$1\" $OUT/copy\nprintf '%s' \"$1\" > $OUT/path\nprintf 'new\\ntext\\n' > \"$1\"\n",
    );
    assert_eq!(fake.run("old text"), Ok("new\ntext".to_owned()));
    let copy = fake.out("copy");
    assert_eq!(
        std::fs::read_to_string(&copy).unwrap_or_default(),
        "old text\n"
    );
    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(&copy)
            .unwrap_or_else(|err| panic!("metadata: {err}"))
            .permissions(),
    );
    assert_eq!(mode & 0o777, 0o600);
    let path = PathBuf::from(std::fs::read_to_string(fake.out("path")).unwrap_or_default());
    assert_eq!(path.parent(), Some(fake.temp.path()));
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let prefix = format!("fiber-draft-{}-", std::process::id());
    let n = name
        .strip_prefix(&prefix)
        .and_then(|rest| rest.strip_suffix(".md"))
        .unwrap_or_else(|| panic!("{name}"));
    assert!(
        !n.is_empty() && n.bytes().all(|byte| byte.is_ascii_digit()),
        "{name}"
    );
    assert!(fake.left().is_empty());
}

#[test]
fn a_file_left_as_it_was_returns_the_same_text() {
    let fake = Fake::new(":\n");
    for text in ["plain", "kept\n", "a\n", "a\n\n", ""] {
        assert_eq!(fake.run(text), Ok(text.to_owned()), "{text:?}");
    }
    assert!(fake.left().is_empty());
}

#[test]
fn one_trailing_line_break_is_dropped_from_the_edit() {
    // Written without one, the text returns as written.
    let fake = Fake::new("printf 'new' > \"$1\"\n");
    assert_eq!(fake.run("a\n"), Ok("new".to_owned()));
    // Only one is dropped.
    let fake = Fake::new("printf 'new\\n\\n' > \"$1\"\n");
    assert_eq!(fake.run("a"), Ok("new\n".to_owned()));
    // A line added at the end stays, whatever the text ended with.
    let fake = Fake::new("printf '\\n' >> \"$1\"\n");
    assert_eq!(fake.run("a"), Ok("a\n".to_owned()));
    assert_eq!(fake.run("a\n"), Ok("a\n\n".to_owned()));
    assert!(fake.left().is_empty());
}

#[test]
fn a_command_with_arguments_gets_the_file_last() {
    let fake = Fake::new("printf '%s:%s' \"$1\" \"$(cat \"$2\")\" > \"$2\"\n");
    let command = fake.command("", " --wait");
    assert_eq!(fake.run_command(command, "x"), Ok("--wait:x".to_owned()));
}

#[test]
fn a_non_zero_exit_keeps_the_draft_and_names_the_status() {
    let fake = Fake::new("printf 'changed' > \"$1\"\nexit 3\n");
    assert_eq!(
        fake.run("text"),
        Err("The editor exited with status 3; the draft is unchanged.".to_owned())
    );
    assert!(fake.left().is_empty());
}

#[test]
fn an_editor_ended_by_a_signal_keeps_the_draft_and_names_it() {
    // `exec` makes the script the process Fiber waits on, as an editor run
    // by its own name is, so the signal ends that process.
    let fake = Fake::new("printf 'changed' > \"$1\"\nkill -INT $$\n");
    let command = fake.command("exec ", "");
    assert_eq!(
        fake.run_command(command, "text"),
        Err("The editor was ended by signal 2; the draft is unchanged.".to_owned())
    );
    assert!(fake.left().is_empty());
}

/// A shutdown signal ends a blocked editor wait: the editor is ended
/// and the wait ends with the signal's number, so the loop quits with 128
/// plus it instead of waiting out the editor. The script `exec`s the
/// sleeper, so the shell becomes it: the acknowledged pid is the editor
/// pid itself, and nothing outlives it. The script acknowledges before
/// blocking, so the raise cannot land until the sleeper runs: the line
/// carries the shell's pid, which the exit assertion below would pass
/// vacuously over if it never started. Each test runs in its own
/// process, so the raise reaches only this test.
#[test]
fn a_shutdown_signal_ends_a_blocked_editor_wait() {
    use signal_hook::consts::SIGTERM;
    // `exec` makes the sleep the process Fiber waits on, as an editor run
    // by its own name is, so the acknowledgement names the editor pid.
    let fake = Fake::new("echo $$ > \"$READY\"\nexec sleep 30\n");
    let command = fake.command("exec ", "");
    let temp = fake.temp.path().to_path_buf();
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("editor-blocked".to_owned())
        .spawn(move || {
            done.send(run_in(&temp, &command, "text", &clock))
                .unwrap_or(())
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    let live = fake.wait_ready();
    assert_eq!(
        live.len(),
        1,
        "the acknowledgement names the editor: {live:?}"
    );
    signal_hook::low_level::raise(SIGTERM).unwrap_or_else(|err| panic!("raise: {err}"));
    match Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the editor wait to end: {err}"))
    {
        Outcome::Stopped(signal) => assert_eq!(signal, SIGTERM),
        Outcome::Done(result) => panic!("the blocked editor returned {result:?}"),
    }
    assert!(fake.left().is_empty());
    assert!(
        fakes::pids_exit(&live, fakes::Deadline::after(DEADLINE)),
        "the editor outlived the shutdown: {live:?}"
    );
}

/// An editor ignoring SIGTERM is forced down: the TERM grace cannot end
/// it, so only the SIGKILL does, and the wait still ends with the
/// signal's number. The shell traps TERM before replacing itself with the
/// sleeper, and an ignored signal survives `exec`, so the sleeper also
/// ignores it; the pid is acknowledged before the raise. The 40-poll
/// grace always runs whole (the editor stays alive through it), so the
/// run advances at least 800 ms of fake time: a missing grace returns at
/// once. (No upper bound: past the grace the reap runs in real time,
/// which a fake clock cannot observe.)
#[test]
fn a_term_ignoring_editor_is_forced_down_with_sigkill() {
    use signal_hook::consts::SIGTERM;
    let fake = Fake::new("trap '' TERM\necho $$ > \"$READY\"\nexec sleep 30\n");
    let command = fake.command("exec ", "");
    let temp = fake.temp.path().to_path_buf();
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("editor-forced".to_owned())
        .spawn({
            let clock = Arc::clone(&clock);
            move || {
                done.send(run_in(&temp, &command, "text", &clock))
                    .unwrap_or(())
            }
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    let live = fake.wait_ready();
    assert_eq!(
        live.len(),
        1,
        "the acknowledgement names the editor: {live:?}"
    );
    // Measured from the raise: the wait loop busy-spins the fake clock
    // while the test runs, so anything before it is not the run's time.
    let before = clock.now();
    signal_hook::low_level::raise(SIGTERM).unwrap_or_else(|err| panic!("raise: {err}"));
    match Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the editor wait to end: {err}"))
    {
        Outcome::Stopped(signal) => assert_eq!(signal, SIGTERM),
        Outcome::Done(result) => panic!("the blocked editor returned {result:?}"),
    }
    let advanced = clock.now().saturating_duration_since(before);
    assert!(
        advanced >= Duration::from_millis(800),
        "the TERM grace ran whole: {advanced:?}"
    );
    assert!(fake.left().is_empty());
    assert!(
        fakes::pids_exit(&live, fakes::Deadline::after(DEADLINE)),
        "the editor outlived the shutdown: {live:?}"
    );
}

/// A signal from before the run never stops it: a stale shutdown flag is
/// consumed by the pre-spawn clear, so a quick editor still completes.
/// Each test runs in its own process, so the raise reaches only this test.
#[test]
fn a_signal_from_before_the_run_never_stops_it() {
    use signal_hook::consts::SIGTERM;
    use std::sync::atomic::Ordering;
    // Installed before the raise, so the raise sets the flag instead of
    // ending the test process.
    let forward = super::forwarded();
    signal_hook::low_level::raise(SIGTERM).unwrap_or_else(|err| panic!("raise: {err}"));
    // The flag read is a poll with a Deadline: delivery is asynchronous,
    // so the set is awaited, and the run after it is ordinary.
    let deadline = Deadline::after(DEADLINE);
    while !forward.term.load(Ordering::SeqCst) {
        if deadline.left().is_zero() {
            panic!("waited {DEADLINE:?} for the TERM flag to read set");
        }
        std::thread::yield_now();
    }
    let fake = Fake::new(":\n");
    assert_eq!(fake.run("text"), Ok("text".to_owned()));
    assert!(fake.left().is_empty());
}

/// A terminal interrupt while the editor runs ends the editor as its own
/// signal: the wait forwards this process's SIGINT to the editor pid,
/// so Ctrl+C with the terminal handed over still ends only the editor.
/// Each test runs in its own process, so the raise reaches only this test.
#[test]
fn an_interrupt_while_the_editor_runs_ends_it_as_its_signal() {
    use signal_hook::consts::SIGINT;
    // `exec` makes the sleep the process waited on, as an editor run by
    // its own name is, so the forwarded interrupt ends that process as
    // its signal on every platform's shell.
    let fake = Fake::new("echo $$ > \"$READY\"\nexec sleep 30\n");
    let command = fake.command("exec ", "");
    let temp = fake.temp.path().to_path_buf();
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("editor-interrupt".to_owned())
        .spawn(move || {
            done.send(run_in(&temp, &command, "text", &clock))
                .unwrap_or(())
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    fake.wait_ready();
    signal_hook::low_level::raise(SIGINT).unwrap_or_else(|err| panic!("raise: {err}"));
    match Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the editor wait to end: {err}"))
    {
        Outcome::Done(result) => assert_eq!(
            result,
            Err("The editor was ended by signal 2; the draft is unchanged.".to_owned())
        ),
        Outcome::Stopped(signal) => panic!("the interrupted editor stopped on signal {signal}"),
    }
    assert!(fake.left().is_empty());
}

#[test]
fn an_unreadable_file_keeps_the_draft_and_says_so() {
    let fake = Fake::new("rm \"$1\"\n");
    let result = fake.run("text");
    assert!(
        result
            .as_ref()
            .is_err_and(|err| err.starts_with("Could not read the edited file: ")),
        "{result:?}"
    );
    assert!(fake.left().is_empty());
}

impl Fake {
    /// Runs `open` with the editor on `path` at `line`, with one deadline.
    #[track_caller]
    fn open(&self, path: &Path, line: Option<u64>) -> Result<(), String> {
        let command = self.command("", "");
        let path = path.to_path_buf();
        let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
        let (done, finished) = mpsc::channel();
        std::thread::Builder::new()
            .name("editor-open".to_owned())
            .spawn(move || done.send(open(&command, &path, line, &clock)).unwrap_or(()))
            .unwrap_or_else(|err| panic!("spawn: {err}"));
        match Deadline::after(DEADLINE).recv(&finished) {
            Ok(Outcome::Done(result)) => result,
            Ok(Outcome::Stopped(signal)) => {
                panic!("the editor wait ended on signal {signal} with no signal raised")
            }
            Err(err) => panic!("waited {DEADLINE:?} for the editor: {err}"),
        }
    }
}

#[test]
fn open_runs_the_command_on_the_path_even_when_it_does_not_exist() {
    let fake = Fake::new("printf 'opened' >> \"$1\"\n");
    let path = fake.temp.path().join("config.json");
    assert_eq!(fake.open(&path, None), Ok(()));
    assert_eq!(
        std::fs::read_to_string(&path).ok(),
        Some("opened".to_owned())
    );
    // No temporary file is made beside it.
    assert_eq!(fake.left(), ["config.json"]);
}

#[test]
fn open_reports_a_failing_editor() {
    let fake = Fake::new("exit 3\n");
    let path = fake.temp.path().join("config.json");
    assert_eq!(
        fake.open(&path, None),
        Err("The editor exited with status 3.".to_owned())
    );
    let fake = Fake::new("kill -INT $$\n");
    let command = fake.command("exec ", "");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("editor-open-signal".to_owned())
        .spawn(move || done.send(open(&command, &path, None, &clock)).unwrap_or(()))
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    assert_eq!(
        Deadline::after(DEADLINE).recv(&finished).ok(),
        Some(Outcome::Done(Err(
            "The editor was ended by signal 2.".to_owned()
        )))
    );
}

/// The fake editor's argument vector, one argument per line.
fn argv(fake: &Fake) -> String {
    std::fs::read_to_string(fake.out("argv")).unwrap_or_else(|err| panic!("argv: {err}"))
}

#[test]
fn open_with_a_line_passes_plus_n_ahead_of_the_path() {
    let fake = Fake::new("printf '%s\\n' \"$@\" > $OUT/argv\n");
    let path = fake.temp.path().join("config.json");
    assert_eq!(fake.open(&path, Some(12)), Ok(()));
    assert_eq!(argv(&fake), format!("+12\n{}\n", path.display()));
}

#[test]
fn open_without_a_line_passes_only_the_path() {
    let fake = Fake::new("printf '%s\\n' \"$@\" > $OUT/argv\n");
    let path = fake.temp.path().join("config.json");
    assert_eq!(fake.open(&path, None), Ok(()));
    assert_eq!(argv(&fake), format!("{}\n", path.display()));
}

#[test]
fn open_without_a_line_keeps_a_spaced_and_quoted_path_whole() {
    let fake = Fake::new("printf '%s\\n' \"$@\" > $OUT/argv\n");
    let path = fake.temp.path().join("it's \"quoted\".json");
    assert_eq!(fake.open(&path, None), Ok(()));
    assert_eq!(argv(&fake), format!("{}\n", path.display()));
}

#[test]
fn open_with_a_line_keeps_a_command_with_arguments_working() {
    let fake = Fake::new("printf '%s\\n' \"$@\" > $OUT/argv\n");
    let command = fake.command("", " --wait");
    let path = fake.temp.path().join("config.json");
    let want = format!("--wait\n+7\n{}\n", path.display());
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("editor-open-args".to_owned())
        .spawn(move || {
            done.send(open(&command, &path, Some(7), &clock))
                .unwrap_or(())
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    assert_eq!(
        Deadline::after(Duration::from_secs(10))
            .recv(&finished)
            .ok(),
        Some(Outcome::Done(Ok(())))
    );
    assert_eq!(argv(&fake), want);
}

#[test]
fn open_without_a_line_keeps_a_command_with_arguments_working() {
    let fake = Fake::new("printf '%s\\n' \"$@\" > $OUT/argv\n");
    let command = fake.command("", " --wait");
    let path = fake.temp.path().join("config.json");
    let want = format!("--wait\n{}\n", path.display());
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("editor-open-args-none".to_owned())
        .spawn(move || done.send(open(&command, &path, None, &clock)).unwrap_or(()))
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    assert_eq!(
        Deadline::after(Duration::from_secs(10))
            .recv(&finished)
            .ok(),
        Some(Outcome::Done(Ok(())))
    );
    assert_eq!(argv(&fake), want);
}

#[test]
fn no_directory_for_the_file_says_so_and_runs_nothing() {
    let fake = Fake::new("printf 'ran' > $OUT/ran\n");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let missing = fake.temp.path().join("missing");
    let result = run_in(&missing, &fake.command("", ""), "x", &clock);
    let Outcome::Done(result) = result else {
        panic!("the editor wait ended on a signal with no signal raised");
    };
    assert!(
        result
            .as_ref()
            .is_err_and(|err| err.starts_with("Could not write a file for the editor: ")),
        "{result:?}"
    );
    assert!(!fake.out("ran").exists());
}

/// An app in `/w`, 80 columns wide.
fn app() -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_size(80, 24);
    app
}

/// Presses `key`.
fn press(app: &mut App, key: Key) -> Effect {
    app.on_key(key, fakes::clock::FakeClock::new().now())
}

#[test]
fn ctrl_g_opens_the_token_beside_the_cursor_or_the_whole_draft() {
    let mut app = app();
    for ch in "ab".chars() {
        press(&mut app, Key::Char(ch));
    }
    app.on_edit(Edit::Paste(lines(11)));
    app.on_edit(Edit::Paste(lines(12)));
    // After #2.
    assert_eq!(
        press(&mut app, Key::CtrlG),
        Effect::Editor {
            target: Target::Token(2),
            text: lines(12)
        }
    );
    // Between #1 and #2: the one before.
    app.on_edit(Edit::Left);
    assert_eq!(
        press(&mut app, Key::CtrlG),
        Effect::Editor {
            target: Target::Token(1),
            text: lines(11)
        }
    );
    // Between `a` and `b`: the whole draft, tokens expanded.
    app.on_edit(Edit::Left);
    app.on_edit(Edit::Left);
    assert_eq!(
        press(&mut app, Key::CtrlG),
        Effect::Editor {
            target: Target::Draft,
            text: format!("ab{}{}", lines(11), lines(12))
        }
    );
}

#[test]
fn the_whole_draft_comes_back_as_typed_with_the_cursor_at_its_end() {
    let mut app = app();
    app.on_edit(Edit::Paste(lines(11)));
    app.editor_returned(Target::Draft, Ok(format!("{}\r\nend", lines(11))));
    assert_eq!(app.draft(), format!("{}\nend", lines(11)));
    // No token: every line is a row, and the cursor is after `end`.
    assert_eq!(app.input().rows(80).len(), 12);
    assert_eq!(app.input().position(), app.draft().chars().count());
}

#[test]
fn a_tokens_text_comes_back_to_that_token() {
    let mut app = app();
    press(&mut app, Key::Char('a'));
    app.on_edit(Edit::Paste(lines(11)));
    app.editor_returned(Target::Token(1), Ok(lines(13)));
    assert_eq!(app.draft(), format!("a{}", lines(13)));
    assert_eq!(app.input().rows(80), vec!["› a[Pasted text #1 · 13 lines]"]);
}

#[test]
fn an_error_is_the_notice_and_the_draft_stays() {
    let mut app = app();
    press(&mut app, Key::Char('a'));
    app.editor_returned(Target::Draft, Err(NO_EDITOR.to_owned()));
    assert_eq!(app.notice(), Some(NO_EDITOR));
    assert_eq!(app.draft(), "a");
}

#[test]
fn ctrl_g_does_nothing_while_the_search_panel_is_open() {
    let mut app = app();
    press(&mut app, Key::CtrlR);
    assert_eq!(press(&mut app, Key::CtrlG), Effect::None);
    assert!(app.completions().is_some());
}

/// Repeated runs register cleanly: cycling the run exercises registration
/// and unregistration each time, so a leaked handler would accumulate
/// callbacks process-wide instead of ending with the run.
#[test]
fn repeated_editor_runs_register_cleanly() {
    let fake = Fake::new(":\n");
    for _ in 0..5 {
        assert_eq!(fake.run("text"), Ok("text".to_owned()));
    }
    assert!(fake.left().is_empty());
}

/// The name [`TempFile::create`] gives number `n` in `dir`.
fn draft_name(dir: &Path, n: u64) -> PathBuf {
    dir.join(format!("fiber-draft-{}-{n}.md", std::process::id()))
}

#[test]
fn a_taken_name_moves_on_to_the_next() {
    let temp = fakes::TempDir::new("drafts");
    let n = NEXT.load(std::sync::atomic::Ordering::Relaxed);
    for taken in [n, n + 1] {
        std::fs::write(draft_name(temp.path(), taken), "taken")
            .unwrap_or_else(|err| panic!("write: {err}"));
    }
    let (file, _) = TempFile::create(temp.path()).unwrap_or_else(|err| panic!("create: {err}"));
    assert_eq!(file.0, draft_name(temp.path(), n + 2));
    // The files already there are left as they were.
    for taken in [n, n + 1] {
        let text = std::fs::read_to_string(draft_name(temp.path(), taken)).unwrap_or_default();
        assert_eq!(text, "taken");
    }
    drop(file);
    assert!(!draft_name(temp.path(), n + 2).exists());
}

#[test]
fn every_name_taken_or_another_error_gives_up() {
    let temp = fakes::TempDir::new("drafts");
    let n = NEXT.load(std::sync::atomic::Ordering::Relaxed);
    for taken in n..n + 16 {
        std::fs::write(draft_name(temp.path(), taken), "taken")
            .unwrap_or_else(|err| panic!("write: {err}"));
    }
    let kind = TempFile::create(temp.path()).err().map(|err| err.kind());
    assert_eq!(kind, Some(std::io::ErrorKind::AlreadyExists));
    // Any other error stops at the first name, trying no more.
    let n = NEXT.load(std::sync::atomic::Ordering::Relaxed);
    let kind = TempFile::create(&temp.path().join("missing"))
        .err()
        .map(|err| err.kind());
    assert_eq!(kind, Some(std::io::ErrorKind::NotFound));
    assert_eq!(NEXT.load(std::sync::atomic::Ordering::Relaxed), n + 1);
}
