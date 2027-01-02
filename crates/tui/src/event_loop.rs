//! The event loop (`docs/tui.md`, "History and paging"): `run` sets the
//! terminal up, draws the first frame and starts the input threads; the loop
//! handles one batch of ready inputs at a time, fetches the history pages a frame needs
//! before drawing it, and hands the terminal to the editor.

pub(crate) mod batch;
mod hub;
pub(crate) mod kitty_writer;
#[cfg(test)]
mod pause;

use batch::batchable;
use hub::Connection;
use kitty_writer::{Item, KittyWriter, TtyLock};

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, Sender};

use contract::clock::Clock;
use contract::{ErrorCode, SessionId};
use ratatui::backend::Backend;
use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGWINCH};
use signal_hook::iterator::Signals;

use crate::app::{App, Effect, Kind, Sent};
use crate::catalogue;
use crate::graphics::logo;
use crate::home::Launch;
use crate::keys::{Event, Key, MouseKind, Parser, Reply};
use crate::link::{Feed, Line};
use crate::look::Look;
use crate::mouse::Pointer;
use crate::retry::Retry;
use crate::screen::Screen;
use crate::sources::{Reader, spawn_hub, spawn_resize};
use crate::stroke::Code;
use crate::{Connect, Input, OnAttach, clipboard, editor, files, osc, term};

/// What keeps the terminal from running.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The input reader could not start, so no key would reach the loop.
    #[error(transparent)]
    ReaderStart(#[from] crate::sources::SpawnError),
    /// The working line's timer could not start, so nothing moving on
    /// screen would move.
    #[error("terminal: could not start the terminal's timer: {0}")]
    TimerStart(#[from] std::io::Error),
    /// The terminal loop failed while handling input or drawing.
    #[error(transparent)]
    LoopExit(io::Error),
}

#[derive(Debug)]
pub(crate) struct ExitCause {
    message: &'static str,
    source: Option<io::Error>,
}

impl ExitCause {
    fn new(message: &'static str, source: Option<io::Error>) -> Self {
        Self { message, source }
    }
}

type LoopResult = Result<Option<i32>, ExitCause>;

const CODE_FIELD: &str = "code";

/// How long Close all waits for its closes to be answered before the
/// terminal quits anyway: the hub's 2-second close grace
/// (`docs/invocation.md`, "What the hub speaks").
const CLOSE_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

fn draw_cause(error: impl std::fmt::Display) -> ExitCause {
    ExitCause::new(
        "terminal: could not draw the screen",
        Some(io::Error::other(error.to_string())),
    )
}

fn kitty_cause() -> ExitCause {
    ExitCause::new("terminal: could not send an image to the terminal", None)
}

fn logo_cause(error: io::Error) -> ExitCause {
    ExitCause::new("terminal: could not draw the logo", Some(error))
}

fn handover_cause(error: impl std::fmt::Display) -> ExitCause {
    ExitCause::new(
        "terminal: could not take the terminal back",
        Some(io::Error::other(error.to_string())),
    )
}

impl std::fmt::Display for ExitCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)?;
        if let Some(source) = &self.source {
            write!(f, ": {source}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ExitCause {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_ref().map(|error| error as _)
    }
}

impl Error {
    /// The stable code a consumer switches on (`docs/errors.md`, "Registry").
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::ReaderStart(_) | Self::TimerStart(_) | Self::LoopExit(_) => ErrorCode::IoFailed,
        }
    }
}

/// Runs the terminal on `tty` for `launch`, starting sessions in its
/// workspace. `hover` is `launch.hover`: with it off, mouse mode 1003 is
/// never sent and nothing is tinted under the pointer. `Ok(0)` on quit
/// and an error when the terminal cannot be set up or drawn. The terminal
/// is restored on every return. Timed scopes write through `diag`, the
/// process's diagnostic writer. `startup` is the startup guard, stamped
/// once the level is known and dropped at `run_with` entry so its line
/// covers guard construction through that entry and nothing else.
pub fn run(
    tty: File,
    launch: Launch,
    connect: Connect,
    on_attach: OnAttach,
    clock: Arc<dyn Clock>,
    diag: Arc<diag::diag::Diag>,
    startup: Option<diag::diag::Timer>,
) -> Result<i32, Error> {
    run_with(
        tty,
        launch,
        connect,
        on_attach,
        clock,
        Reader::spawn,
        |builder, body| builder.spawn(body),
        diag,
        startup,
    )
}

/// Runs as [`run`] does, with the input reader's spawn and the working
/// line's timer spawn as functions so tests fail them. A failed spawn
/// returns the failure without entering the loop: the terminal is
/// restored by the [`term::Guard`] drop on that return.
#[allow(
    clippy::too_many_arguments,
    reason = "each seam fails on its own in tests"
)]
pub(crate) fn run_with(
    tty: File,
    launch: Launch,
    connect: Connect,
    on_attach: OnAttach,
    clock: Arc<dyn Clock>,
    spawn_reader: impl FnOnce(&File, Sender<Input>) -> Result<Reader, crate::sources::SpawnError>,
    spawn_tick: impl FnOnce(
        std::thread::Builder,
        Box<dyn FnOnce() + Send + 'static>,
    ) -> std::io::Result<std::thread::JoinHandle<()>>,
    diag: Arc<diag::diag::Diag>,
    startup: Option<diag::diag::Timer>,
) -> Result<i32, Error> {
    // The startup guard drops first: its line covers guard construction
    // through this entry, before any first-render or attach span opens.
    // A `None` guard drops silently.
    drop(startup);
    // The first render's span opens at entry: at `info` this is one level
    // check with no clock read. Every pre-draw return below discards it,
    // so a line there never times setup work as a frame that never drew.
    // The attach setup span opens beside it, and every return that
    // discards the attached frame discards the attach spans with it.
    let event_diag = Arc::clone(&diag);
    let mut timing = crate::timing::Timing::new(diag);
    let first_render = timing.first_render();
    let attached_frame = timing.attached_frame();
    timing.start_attach_setup();
    // SIGWINCH is caught from before the size is read, so no resize is
    // missed; its thread starts after the first frame.
    let signals = Signals::new([SIGWINCH]).ok();
    // SIGTERM and SIGHUP take the normal exit path below: the loop quits
    // with 128 plus the signal's number after restoring the terminal and
    // printing the resume lines. Without the registration a signal would
    // kill the process without restoring, so a refused one fails before
    // any frame.
    let term_signals = match Signals::new([SIGTERM, SIGHUP]) {
        Ok(signals) => signals,
        Err(error) => {
            crate::timing::discard(first_render);
            crate::timing::discard(attached_frame);
            timing.discard_attach_spans();
            return Err(Error::TimerStart(error));
        }
    };
    catch_interrupts();
    let restore = term::Guard;
    // The first frame waits for the opening pass and local TUI loading,
    // never a child process or a tty/hub read.
    let hover = launch.hover;
    let (width, height) = match term::setup(&tty, hover) {
        Ok(size) => size,
        Err(error) => {
            crate::timing::discard(first_render);
            crate::timing::discard(attached_frame);
            timing.discard_attach_spans();
            return Err(Error::TimerStart(error));
        }
    };
    let out = match tty.try_clone() {
        Ok(out) => out,
        Err(error) => {
            crate::timing::discard(first_render);
            crate::timing::discard(attached_frame);
            timing.discard_attach_spans();
            return Err(Error::TimerStart(error));
        }
    };
    let mut screen = match Screen::new(crate::screen::backend(out), width, height) {
        Ok(screen) => screen,
        Err(error) => {
            crate::timing::discard(first_render);
            crate::timing::discard(attached_frame);
            timing.discard_attach_spans();
            return Err(Error::TimerStart(error));
        }
    };
    // `App::new` maps an empty launch directory to no workspace, so a
    // remote home carries none.
    let workspace = launch
        .location
        .workspace()
        .map(std::path::Path::to_path_buf);
    let home = crate::files::Roots::new(
        workspace.clone().unwrap_or_default(),
        std::env::var_os("HOME"),
    )
    .home;
    let mut app = App::new_with_home(workspace, home);
    app.set_zone(jiff::tz::TimeZone::system());
    let mut launch = launch;
    let (look, notice) = Look::new(std::mem::take(&mut launch.theme), &|name| {
        std::env::var(name).ok()
    });
    app.set_logo_depth(look.depth());
    app.set_multiplexed(crate::app::in_multiplexer(&|name| {
        std::env::var_os(name).is_some()
    }));
    screen.set_look(look);
    if let Some(notice) = notice {
        app.push_notice(ErrorCode::ConfigInvalid, notice);
    }
    app.set_keys(std::mem::take(&mut launch.keys));
    // The model lists are read off the loop: taken out before home
    // keeps the launch description.
    let models = std::mem::take(&mut launch.models);
    let router = crate::remote::Router::new();
    let seams = crate::remote::seams(
        &launch.location,
        launch.configure.take(),
        models,
        std::mem::take(&mut launch.doctor_blocker),
        &router,
    );
    let extensions = launch.extensions.clone();
    let models = seams.models;
    let doctor_blocker = seams.doctor_blocker;
    if let Some(remote) = seams.remote {
        app.set_remote(remote);
    } else if let Some(seam) = seams.seam {
        app.set_configure(seam);
    }
    app.set_models(models.clone());
    // The feedback writer `main` injected: taken out before home keeps
    // the launch description, as the model lists are.
    app.set_feedback(std::mem::take(&mut launch.feedback));
    // The doctor report reader `main` injected: taken out beside the
    // writer, for the same reason.
    app.set_doctor(std::mem::take(&mut launch.doctor));
    app.set_doctor_blocker(doctor_blocker);
    // Every home launch defers the first-run flow until the catalogue
    // reports credential state: with no usable credential the login
    // opens on home, and Enter there opens it too (`docs/tui.md`,
    // "First run"). It stays shut when attaching to a session.
    let first_run_at_start = launch.open_at == crate::OpenAt::Home;
    // The viewer's copies live under Fiber home, taken before home
    // keeps the launch description.
    let images_dir = launch.images.clone();
    // The image converter runs the launch's executable again: taken
    // before home keeps the launch description, so a stored JPEG or
    // WebP converts to PNG before Kitty transmission (`docs/tui.md`,
    // "Images").
    let converter = launch.fiber.clone().map(|fiber| {
        vec![
            fiber.into_os_string(),
            OsString::from("image"),
            OsString::from("--png"),
            OsString::from("/dev/stdin"),
        ]
    });
    // Bare `fiber`'s `--model` and `-c`, normalized into the per-run
    // layer: taken out before home keeps the launch description, so
    // each `start` carries them in `overrides`.
    let launch_overrides = std::mem::take(&mut launch.overrides);
    app.set_home(launch);
    // The first-run import offer resolves once, through the same seam
    // the views read: no receipts means the home foot asks.
    let pending = app
        .configure_seam()
        .is_some_and(|seam| seam.import_pending());
    app.set_import_offer(pending);
    app.set_launch_overrides(launch_overrides);
    if first_run_at_start {
        app.defer_first_run();
    }
    // One cell's pixels, for the placeholder grid, from the tty the
    // first frame already sized (`docs/tui.md`, "Images"). The measured
    // cell rides beside it for the logo's Sixel gate, never the
    // fallback (`docs/tui.md`, "The logo").
    app.set_cell(term::cell(term::pixels(&tty), (width, height)));
    app.set_measured_cell(term::measured_cell(term::pixels(&tty), (width, height)));
    app.set_size(width, height);
    let retry = Retry::new(&clock);
    router.set_retry(Arc::clone(&retry));
    let open = crate::opener::command(|name| std::env::var_os(name), clipboard::on_path)
        .map(|argv| argv.into_iter().map(str::to_owned).collect());
    // The viewer opens what an opener opens with: none over SSH or
    // with no opener on PATH, where a click says why.
    let viewer = open
        .as_ref()
        .map(|_| crate::viewer::command(cfg!(target_os = "macos")))
        .unwrap_or_default();
    let programs = Programs {
        copy: clipboard::command(|name| std::env::var_os(name), clipboard::on_path)
            .map(|argv| argv.into_iter().map(str::to_owned).collect()),
        open,
        viewer,
        paste: crate::paste_image::command(
            cfg!(target_os = "macos"),
            |name| std::env::var_os(name),
            clipboard::on_path,
        ),
        images_dir,
        converter,
    };
    app.set_opener(programs.open.is_some());
    let editor_setting = app.editor_setting();
    let var: Var = Box::new(|name| std::env::var(name).ok());
    app.set_osc9(crate::attention::supported(&var));
    // Whether stripes draw is read once, before the first frame.
    crate::surface::init(&|name| std::env::var(name).ok());
    // The first frame's time: elapsed times and animation agree from it.
    app.set_now(clock.now(), contract::clock::wall_ms(clock.wall()));
    // Loading is synchronous: read, compile and initialization share one
    // deadline started before reading. Uninterruptible overruns fail on return.
    // The queries are out; no tty or hub read precedes the first frame.
    if let Some(loader) = extensions {
        // The load is timed but never moved: extensions may change the
        // first frame, so they load before it draws (`docs/tui.md`,
        // "How a TUI extension runs").
        let load = timing.extensions();
        let (renderer, notices) = loader.load();
        drop(load);
        app.use_renderer(renderer);
        for (code, text) in notices {
            app.push_notice(ErrorCode::from_name(&code), text);
        }
    }
    if let Err(error) = screen.draw(&mut app, None) {
        crate::timing::discard(first_render);
        crate::timing::discard(attached_frame);
        timing.discard_attach_spans();
        return Err(Error::TimerStart(error));
    }
    // The frame drew: its line stands, whatever the loop meets after.
    // The setup span ends here and the wait span opens: the initial
    // unattached draw is complete.
    drop(first_render);
    timing.stop_attach_setup();
    timing.start_attach_wait();
    // Startup pushes (config reads, session restores) gain births and
    // wakes before the first arm, so they fade like every other event.
    app.sweep_notices(clock.now());
    // The title goes out before the reader starts, so a failed start
    // still leaves it set.
    let mut title = osc::Title::default();
    if let Some(bytes) = title.next(app.title()) {
        let mut out = &tty;
        out.write_all(&bytes).unwrap_or(());
    }
    let (tx, rx) = mpsc::channel();
    // The cached lists are asked after the first frame, so the first
    // frame draws at once and the picker lists them as soon as the read
    // answers. The ask bypasses the owed picker reads, so it counts as
    // owed, or its answer would clear a meanwhile taken read's mark.
    app.note_catalogue_read();
    let mut model_reader = catalogue::Reader::new(models).with_diag(Arc::clone(&event_diag));
    model_reader.ask(catalogue::Refresh::Cached, &tx);
    // Without the reader no key reaches the loop: fail instead of
    // running deaf. The guard's drop restores the terminal.
    let reader = match spawn_reader(&tty, tx.clone()) {
        Ok(reader) => reader,
        Err(error) => {
            crate::timing::discard(attached_frame);
            timing.discard_attach_spans();
            return Err(error.into());
        }
    };
    let mut terminal = Loop {
        #[cfg(test)]
        screen_fault: None,
        app,
        parser: Parser::default(),
        screen,
        logo: logo::Emit::default(),
        hub: Connection::new(Arc::clone(&retry)),
        kitty_writer: None,
        tty_lock: Arc::new(TtyLock::new()),
        kitty_failed: Arc::new(AtomicBool::new(false)),
        handover_retained: Vec::new(),
        pending_resume: false,
        tty,
        on_attach,
        clock,
        timing,
        diag: event_diag,
        attached_frame,
        summary_span: None,
        files_out: tx.clone(),
        search: None,
        reader,
        model_reader,
        pointer: Pointer::default(),
        hover,
        var,
        editor_setting,
        programs,
        title,
        shape: osc::Shape::default(),
        tick: crate::tick::TickThread::idle(),
        close_deadline: None,
    };
    spawn_hub(
        connect,
        Feed::new(tx.clone(), terminal.hub.credits())
            .routed(Arc::clone(&router))
            .with_diag(Arc::clone(&terminal.diag)),
        retry,
        Arc::clone(&terminal.clock),
    );
    // The tick runs only while something drawn moves: the first frame's
    // asks arm it, and the loop re-arms it after every frame. Without
    // the tick nothing moving on screen moves: fail instead of running
    // still.
    if let Err(error) =
        terminal
            .tick
            .start_with(Arc::clone(&terminal.clock), tx.clone(), spawn_tick)
    {
        crate::timing::discard(terminal.attached_frame.take());
        terminal.timing.discard_attach_spans();
        return Err(error.into());
    }
    terminal.tick.arm(terminal.app.take_wake());
    spawn_signal(term_signals, tx.clone());
    if let Some(signals) = signals {
        spawn_resize(signals, tx);
    }
    let code = terminal.run(&rx);
    crate::timing::discard(terminal.attached_frame.take());
    terminal.timing.discard_attach_spans();
    terminal.tick.stop();
    // The writer goes before the hub hangs up and the guard drops: Stop
    // sends its mandatory abort delete at the next chunk boundary, then
    // drops queued payloads and joins.
    terminal.stop_kitty();
    // One resume line per live session: collected first, then the hub
    // hangs up, the terminal is restored, and the lines print in cooked
    // mode, each ending in a newline.
    let lines = terminal.app.exit_lines();
    // Ends the hub reader thread; the input and resize threads stay
    // blocked and end with the process.
    terminal.hub.hang_up();
    drop(restore);
    let mut tty = &terminal.tty;
    for line in &lines {
        writeln!(tty, "{line}").unwrap_or(());
    }
    code.map_err(|cause| Error::LoopExit(io::Error::other(cause)))
}

/// Turns SIGTERM and SIGHUP into [`Input::Signal`] on their own thread,
/// in the iterator's order, as the session's signal handling takes it
/// (`docs/invocation.md`, "Shutdown"): co-pending
/// signals have no bound order, and no test pins one. Left blocked on
/// quit; it ends with the process.
fn spawn_signal(mut signals: Signals, tx: Sender<Input>) {
    let signal = crate::sources::builder("tui-signal").spawn(move || {
        for signal in signals.forever() {
            if tx.send(Input::Signal(signal)).is_err() {
                return;
            }
        }
    });
    drop(signal);
}

/// Catches SIGINT and SIGQUIT for the rest of the process's life, so `Ctrl+C`
/// or `Ctrl+\` typed while the editor has the terminal in cooked mode ends
/// only the editor. In raw mode the tty sends neither. Never unregistered:
/// unregistering does not restore the default disposition. The editor,
/// after `exec`, has the default one.
fn catch_interrupts() {
    let caught = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGQUIT] {
        match signal_hook::flag::register(signal, Arc::clone(&caught)) {
            Ok(_) | Err(_) => {}
        }
    }
}

/// Reads an environment variable by name.
type Var = Box<dyn Fn(&str) -> Option<String> + Send>;

/// The programs the loop runs for the person, each chosen once at startup.
#[derive(Default)]
struct Programs {
    /// The system clipboard command a copy is piped to, beside OSC 52.
    copy: Option<Vec<String>>,
    /// The program a link click runs with the URL appended, or none over
    /// SSH or with no opener on `PATH` (`docs/tui.md`, "Links").
    open: Option<Vec<String>>,
    /// The program a viewer worker runs with the copy appended, or none
    /// where nothing opens (`docs/tui.md`, "Images").
    viewer: Vec<String>,
    /// The image converter's argv, from the launch's executable path:
    /// `None` leaves JPEG and WebP their one line (`docs/tui.md`,
    /// "Images").
    converter: Option<Vec<OsString>>,
    /// The clipboard image command for this machine, or none where no
    /// clipboard reads.
    paste: Option<crate::paste_image::Reader>,
    /// Where the viewer writes its copies: `cache/images` in Fiber home
    /// (`docs/state.md`).
    images_dir: PathBuf,
}

struct EnterSnapshot {
    pending: HashMap<String, Kind>,
    empty_draft: bool,
    has_image: bool,
    slash_prefix: bool,
    link_up: bool,
    session: Option<SessionId>,
}

/// The loop's state.
struct Loop<B: Backend> {
    #[cfg(test)]
    screen_fault: Option<ScreenFault>,
    app: App,
    parser: Parser,
    screen: Screen<B>,
    /// The logo's emission: once per theme per home visit
    /// (`docs/tui.md`, "The logo").
    logo: logo::Emit,
    /// The hub connection: the stream, the held inputs and the hub
    /// thread's permit, reached only through its interface.
    hub: Connection,
    /// The image writer thread, spawned lazily on the first non-empty
    /// compaction: the sole owner of its teardown.
    kitty_writer: Option<KittyWriter>,
    /// The terminal-output lock arbitrating loop writes against writer
    /// chunks. Guards cover actual tty writes only, never event dispatch.
    tty_lock: Arc<TtyLock>,
    /// Set when a tty write fails: the loop takes the terminal-failure
    /// path from the next frame top, and an idle loop wakes through
    /// [`Input::KittyFailed`].
    kitty_failed: Arc<AtomicBool>,
    /// Image ids the paused writer still holds, taken by `hand_over` for
    /// the post-resume replay.
    handover_retained: Vec<u32>,
    /// Set after a successful resume: the first post-resume frame sends
    /// Resume after its draw.
    pending_resume: bool,
    /// The tty, for its size on resize.
    tty: File,
    on_attach: OnAttach,
    clock: Arc<dyn Clock>,
    /// The diagnostic writer the timed scopes share.
    timing: crate::timing::Timing,
    /// The diagnostic writer for TUI lifecycle events.
    diag: Arc<diag::diag::Diag>,
    /// The first draw with attached-session history, carried from
    /// `run_with`; discarded if the loop ends before that draw.
    attached_frame: Option<diag::diag::Timer>,
    /// The opening summary subscribe's guard, while the open holds that
    /// stage: dropped once the open leaves it, writing one line.
    summary_span: Option<diag::diag::Timer>,
    /// Where workers post their results.
    files_out: Sender<Input>,
    /// The `@` panel's search worker, while the panel is open.
    search: Option<files::Search>,
    /// The tty's reader, paused while the editor has the terminal.
    reader: Reader,
    /// The one model-list read at a time.
    model_reader: catalogue::Reader,
    /// The pointer's last cell and a pending click.
    pointer: Pointer,
    /// `tui.hover`: whether the pointer's cell is recorded and tinted.
    hover: bool,
    /// Reads an environment variable: `$VISUAL` and `$EDITOR` for Ctrl+G.
    var: Var,
    /// `tui.editor`, captured when the terminal starts (`docs/configuration.md`, "Keys").
    editor_setting: Option<String>,
    /// The programs this machine runs for the person.
    programs: Programs,
    /// The window title last written.
    title: osc::Title,
    /// The pointer shape last written.
    shape: osc::Shape,
    /// The working line's timer: armed after every frame with the next
    /// moving frame's deadline (`docs/tui.md`, "The working line").
    tick: crate::tick::TickThread,
    /// After Close all in the quit question: when the terminal quits even
    /// with a close unanswered, set once from the `c` (`docs/tui.md`,
    /// "Quit").
    close_deadline: Option<std::time::Instant>,
}

#[cfg(test)]
#[derive(Clone, Copy, Eq, PartialEq)]
enum ScreenFault {
    Resize,
    Frame,
    LogoRepaint,
    LogoDraw,
}

impl<B: Backend> Loop<B> {
    #[cfg(test)]
    fn take_screen_fault(&mut self, fault: ScreenFault) -> Option<io::Error> {
        if self.screen_fault == Some(fault) {
            self.screen_fault = None;
            Some(io::Error::other("injected screen failure"))
        } else {
            None
        }
    }

    /// Handles inputs until one quits, or every sender is gone: those a
    /// frame held while it waited first, then the channel's. Ready hub
    /// lines and ticks share one frame; anything else ends the batch
    /// for its own. The only wait is `recv` with no timeout.
    fn run(&mut self, rx: &Receiver<Input>) -> Result<i32, ExitCause> {
        loop {
            // Nothing stashed and every sender gone ends the loop.
            let Some(first) = self.hub.take_batch(rx) else {
                return Ok(0);
            };
            // Only a batch starting with a hub line or tick holds: a
            // key, click or resize folds nothing into a held page, and
            // opening a delegate swaps the shown screen, which must
            // never happen mid-hold. A hub batch folds before it counts:
            // the open page is counted once for the batch, not once per
            // changed line, and the batch settles once at its end, when
            // the counts are exact.
            let held = batchable(first.first());
            // The batch's inputs already folded, in arrival order.
            if held {
                self.app.begin_batch();
            }
            let mut code = None;
            // A frame separates two Bytes inputs unless both are
            // wheel-only, so every other input keeps the frame it gets
            // today. `framed` avoids a pre-frame before the first input;
            // non-Bytes batches never enter this branch.
            let mut wheel_prev = false;
            let mut framed = false;
            // A hub batch folds chunk by chunk inside one logical batch:
            // one hold and one frame for the batch, so a stream that
            // never empties still draws, and a key waits only for the
            // hub inputs that arrived before it.
            let mut taken: usize = 0;
            let mut chunk = Some(first);
            while let Some(batch) = chunk.take() {
                #[cfg(test)]
                if held {
                    pause::before_fold();
                }
                for input in batch {
                    #[cfg(test)]
                    pause::page_zero_before(&self.app, &input);
                    taken = taken.saturating_add(1);
                    if let Input::Bytes(bytes) = input {
                        let events = self.parser.feed(&bytes);
                        let wheel = Self::wheel_only(&events);
                        if framed
                            && !(wheel_prev && wheel)
                            && let Some(quit) = self.frame(rx)?
                        {
                            code = Some(quit);
                            break;
                        }
                        framed = true;
                        wheel_prev = wheel;
                        if let Some(quit) = self.handle_events(events)? {
                            code = Some(quit);
                            break;
                        }
                    } else if let Some(quit) = self.handle(input)? {
                        code = Some(quit);
                        break;
                    }
                }
                if code.is_some() {
                    break;
                }
                chunk = if held {
                    self.hub.next_chunk(rx, taken)
                } else {
                    None
                };
            }
            // A handled batch ends here. An error propagated by `?` exits
            // before settlement and can leave the hold set.
            if held {
                self.app.end_batch();
                #[cfg(test)]
                pause::batch_ended(taken);
            }
            if let Some(code) = code {
                return Ok(code);
            }
            if let Some(code) = self.frame(rx)? {
                return Ok(code);
            }
        }
    }

    /// Whether `events` hold only wheel steps: a non-empty run of wheel
    /// reports, so a batch of them shares one frame.
    fn wheel_only(events: &[Event]) -> bool {
        !events.is_empty()
            && events.iter().all(|event| {
                matches!(
                    event,
                    Event::Mouse(mouse)
                        if matches!(mouse.kind, MouseKind::WheelUp | MouseKind::WheelDown)
                )
            })
    }

    /// Handles parsed terminal events: the time, what each does to the
    /// app, and what each sends. `run` parses each read first, so a Bytes
    /// batch can share a frame across a run of wheel steps; `handle`
    /// parses reads itself. Returns the exit code when the terminal
    /// quits, before any frame.
    fn handle_events(&mut self, events: Vec<Event>) -> LoopResult {
        let result = self.handle_events_inner(events)?;
        self.settle_and_send(result)
    }

    /// Settles a Loop boundary and sends the outgoing lines unless it quits.
    fn settle_and_send(&mut self, result: Option<i32>) -> LoopResult {
        let lines = self.app.settle_and_find_outgoing_if_up();
        if result.is_none()
            && let Some(unsent) = self.send_lines(&lines)
        {
            return self.handle(Input::WriteFailed(unsent));
        }
        Ok(result)
    }

    /// Sends lines during an input route, before that input's settlement.
    fn send_inner(&mut self, lines: &[String]) {
        if let Some(unsent) = self.send_lines(lines) {
            self.app.write_failed_inner(&unsent);
        }
    }

    /// Sends command lines and records the TUI's steering writes. The
    /// pre-write connection state and returned unsent suffix distinguish
    /// a completed write from a command held for a later connection.
    fn send_lines(&mut self, lines: &[String]) -> Option<Vec<String>> {
        #[derive(serde::Deserialize)]
        struct SteerIdentity<'a> {
            #[serde(borrow)]
            id: &'a str,
            #[serde(borrow)]
            session_id: &'a str,
        }

        let steering = lines
            .iter()
            .filter_map(|line| {
                let steer: SteerIdentity<'_> = serde_json::from_str(line).ok()?;
                if !matches!(
                    self.app.outbox.pending.get(steer.id),
                    Some((Kind::Steer, _))
                ) {
                    return None;
                }
                Some((steer.id, steer.session_id, line))
            })
            .collect::<Vec<_>>();
        let connected = self.hub.has_stream();
        let unsent = self.hub.send(lines, &mut self.app);
        for (command_id, session, line) in steering {
            let written = connected
                && !unsent
                    .as_ref()
                    .is_some_and(|unsent| unsent.iter().any(|failed| failed == line));
            self.diag
                .for_session(&SessionId(session.to_owned()))
                .debug_event(
                    "steer_sent",
                    "The TUI attempted to write a steering command to the hub.",
                    &serde_json::json!({"command_id":command_id,"written":written}),
                );
        }
        unsent
    }

    /// The pending TUI steer answered by this session line, if any.
    fn steer_answer(
        &self,
        line: &Line,
    ) -> Option<(SessionId, String, &'static str, Option<ErrorCode>)> {
        let Line::Session(envelope) = line else {
            return None;
        };
        let kind = envelope.kind();
        let accepted = kind == contract::events::EventKind::CommandAccepted;
        let rejected = kind == contract::events::EventKind::CommandRejected;
        if !accepted && !rejected {
            return None;
        }
        let outcome = if accepted { "accepted" } else { "rejected" };
        let code = if rejected {
            let value = envelope.payload.get(CODE_FIELD)?.clone();
            Some(serde_json::from_value(value).ok()?)
        } else {
            None
        };
        let command_id = envelope
            .payload
            .get("command_id")
            .and_then(serde_json::Value::as_str)?;
        if !matches!(
            self.app.outbox.pending.get(command_id),
            Some((Kind::Steer, _))
        ) {
            return None;
        }
        Some((
            envelope.session_id.clone(),
            command_id.to_owned(),
            outcome,
            code,
        ))
    }

    /// Records a steer answer only after the app has consumed it.
    fn log_steer_answer(
        &self,
        (session, command_id, outcome, code): (SessionId, String, &'static str, Option<ErrorCode>),
    ) {
        let data = match code {
            Some(code) => serde_json::json!({
                "command_id": command_id,
                "outcome": outcome,
                "code": code.name(),
            }),
            None => serde_json::json!({
                "command_id": command_id,
                "outcome": outcome,
            }),
        };
        self.diag.for_session(&session).debug_event(
            "steer_answered",
            "The TUI consumed a steering command answer.",
            &data,
        );
    }

    /// Logs an Enter diagnostic on its attached session, or at process level on home.
    fn debug_enter_event(
        &self,
        code: &'static str,
        message: &'static str,
        data: &serde_json::Value,
    ) {
        if let Some(session) = self.app.session() {
            self.diag
                .for_session(session)
                .debug_event(code, message, data);
        } else {
            self.diag.debug_event(code, message, data);
        }
    }

    /// Captures the state used to explain what Enter queues.
    fn enter_snapshot(&self) -> EnterSnapshot {
        EnterSnapshot {
            pending: self
                .app
                .outbox
                .pending
                .iter()
                .map(|(id, (kind, _))| (id.clone(), *kind))
                .collect(),
            empty_draft: self.app.input().is_empty(),
            has_image: self.app.input().has_image(),
            slash_prefix: self.app.input().expand().starts_with('/'),
            link_up: self.app.outbox.is_up(),
            session: self.app.session().cloned(),
        }
    }

    /// Records what Enter queued, or why the input box took it without a steer.
    fn log_enter_diagnostics(&self, before: EnterSnapshot) {
        let mut command_ids = self
            .app
            .outbox
            .pending
            .iter()
            .filter_map(|(id, (kind, _))| {
                (*kind == Kind::Steer && before.pending.get(id) != Some(kind)).then_some(id.clone())
            })
            .collect::<Vec<_>>();
        command_ids.sort();
        if !command_ids.is_empty() {
            for command_id in command_ids {
                let data = serde_json::json!({"command_id":command_id});
                self.debug_enter_event(
                    "steer_queued",
                    "The TUI queued a pending steering command.",
                    &data,
                );
            }
            return;
        }
        let has_new_pending =
            |expected| {
                self.app.outbox.pending.iter().any(|(id, (kind, _))| {
                    *kind == expected && before.pending.get(id) != Some(kind)
                })
            };
        let reason = if before.slash_prefix {
            "slash-command"
        } else if !before.link_up {
            "link-down"
        } else if before.empty_draft && !before.has_image {
            "empty-draft"
        } else if has_new_pending(Kind::Prompt) {
            "prompt-queued"
        } else if has_new_pending(Kind::Shell) {
            "shell-command"
        } else if has_new_pending(Kind::Start) {
            "session-start"
        } else if before.session.is_none() {
            "no-session"
        } else {
            "consumed"
        };
        let data = serde_json::json!({"reason":reason});
        self.debug_enter_event(
            "steer_not_queued",
            "The TUI took Enter without queueing a steering command.",
            &data,
        );
    }

    /// Sends tracked lines during an input route, before that input's
    /// settlement: a failure settles by each carried id.
    fn send_tracked_inner(&mut self, lines: &[Sent]) {
        if let Some(unsent) = self.hub.send_tracked(lines, &mut self.app) {
            self.app.write_failed_tracked_inner(&unsent);
        }
    }

    /// Dispatches parsed events without settling; the input boundary owns the layout pass.
    fn handle_events_inner(&mut self, events: Vec<Event>) -> LoopResult {
        self.app.set_now(
            self.clock.now(),
            contract::clock::wall_ms(self.clock.wall()),
        );
        let before = self.app.session().cloned();
        for event in events {
            let quota = if let Event::Focus(true) = event {
                self.app.quota_focus()
            } else if matches!(event, Event::Stroke(_) | Event::Key(_) | Event::Edit(_)) {
                self.app.quota_keypress()
            } else {
                None
            };
            if let Some(line) = quota {
                self.send_inner(&[line]);
            }
            let effect = match event {
                Event::Stroke(stroke) => {
                    let before = (stroke.code == Code::Enter).then(|| self.enter_snapshot());
                    let effect = self.app.on_press_inner(stroke, self.clock.now()).0;
                    if let Some(before) = before {
                        self.log_enter_diagnostics(before);
                    }
                    effect
                }
                Event::Key(key) => {
                    let before = matches!(&key, Key::Enter).then(|| self.enter_snapshot());
                    let effect = self.app.on_key_inner(key, self.clock.now());
                    if let Some(before) = before {
                        self.log_enter_diagnostics(before);
                    }
                    effect
                }
                Event::Edit(edit) => self.app.on_edit_inner(edit),
                Event::Mouse(mouse) => self.app.on_mouse_inner(
                    &mouse,
                    self.screen.targets(),
                    &mut self.pointer,
                    self.hover,
                    self.clock.now(),
                ),
                Event::Reply(Reply::KittyFlags(_)) => {
                    let lock = Arc::clone(&self.tty_lock);
                    let _guard = lock.loop_write();
                    self.kitty();
                    Effect::None
                }
                Event::Reply(Reply::Appearance(appearance)) => {
                    self.screen.appearance(appearance);
                    Effect::None
                }
                Event::Reply(Reply::Graphics { id, ok }) => {
                    if id == logo::ID {
                        // The logo's own transmit: a rejection leaves the
                        // pixel logo with no notice and no retry, touching
                        // no image state (`docs/tui.md`, "The logo").
                        if !ok {
                            self.app.set_logo_rejected();
                        }
                    } else {
                        self.graphics(id, ok);
                    }
                    Effect::None
                }
                Event::Reply(Reply::Version(text)) => {
                    self.version(text);
                    Effect::None
                }
                Event::Reply(Reply::DeviceAttributes { sixel }) => {
                    if sixel {
                        self.app.set_sixel();
                    }
                    Effect::None
                }
                Event::Focus(_) => Effect::None,
            };
            match effect {
                Effect::None => {}
                Effect::Copy(text) => {
                    let lock = Arc::clone(&self.tty_lock);
                    let _guard = lock.loop_write();
                    clipboard::copy(
                        Some(&self.tty),
                        self.programs.copy.as_deref(),
                        text,
                        &self.clock,
                    );
                }
                Effect::OpenLink(url) => self.open_link(url),
                Effect::Send(lines) => self.send_inner(&lines),
                Effect::SendTracked(lines) => self.send_tracked_inner(&lines),
                Effect::Quit => return Ok(Some(0)),
                Effect::ExitTracked(lines) => {
                    // The quit question's tracked closes go out, and the
                    // overlay holds at `closing…` until each is answered,
                    // accepted or rejected, or the one deadline from this
                    // `c` passes: the next frame top quits. A close never
                    // written settles at once and keeps its resume line.
                    // The question takes no key while it waits, so the
                    // deadline is set once.
                    self.send_tracked_inner(&lines);
                    self.close_deadline = self.clock.now().checked_add(CLOSE_GRACE);
                }
                Effect::ListFiles => self.list_files(),
                Effect::ReadImage(ticket) => {
                    if let Some(notice) = crate::paste_image::start(
                        self.programs.paste.as_ref(),
                        &self.clock,
                        Some(&self.files_out),
                        ticket,
                    ) {
                        // Nothing started, so the running ticket's
                        // result can never arrive: landing the
                        // failure shows the notice and clears the
                        // gate for the next press.
                        self.app.on_image_inner(ticket, Err(notice));
                    }
                }
                Effect::Feedback {
                    description,
                    workspace,
                } => {
                    if let Some(notice) = crate::feedback::start(
                        self.app.feedback_writer(),
                        Some(&self.files_out),
                        description,
                        workspace,
                        self.app.session().cloned(),
                        self.screen.frame_shapes(),
                    ) {
                        // Nothing started, so no answer can arrive:
                        // landing the failure shows the notice.
                        self.app.on_feedback_inner(Err(notice));
                    }
                }
                Effect::FindPause { generation, after } => {
                    let clock = Arc::clone(&self.clock);
                    let out = self.files_out.clone();
                    // A pause thread outliving the loop finds
                    // the channel closed and returns.
                    drop(crate::sources::builder("tui-find-pause").spawn(move || {
                        clock.sleep(after);
                        drop(out.send(Input::FindDue(generation)));
                    }));
                }
                Effect::Search { generation, query } => {
                    if let Some(search) = &self.search {
                        search.search(generation, query);
                    }
                }
                Effect::Editor { target, text } => {
                    if let Some(code) = self.open_editor(target, &text)? {
                        return Ok(Some(code));
                    }
                }
                Effect::OpenFile(file) => {
                    if let Some(code) = self.open_file(file)? {
                        return Ok(Some(code));
                    }
                }
            }
            if self.app.take_stopped_resume_request() {
                self.hub.retry_prompt();
            }
        }
        self.after_input(before)
    }

    /// The bookkeeping every handled input ends with: reporting an attach
    /// the input brought, firing the focus handlers a session change
    /// calls for, dropping a closed panel worker, asking a read
    /// the picker owes, and starting a login that waits.
    fn after_input(&mut self, before: Option<SessionId>) -> LoopResult {
        // An attach the input brought is reported once: the session
        // changed to one, from none.
        if before.is_none()
            && let Some(session) = self.app.session()
        {
            (self.on_attach)(session);
        }
        // A changed session fires the focus handlers once, with the
        // session on screen now: attach, home entry and switches each
        // fire once, while a batch that lands where it started fires
        // nothing (`docs/tui.md`, "Input and focus").
        let after = self.app.session().cloned();
        if before != after {
            self.app.fire_focus_change(after);
        }
        // A closed `@` panel drops its worker and the listing it holds.
        if !self.app.files_open() {
            self.search = None;
        }
        // The model-list read the picker owes, if one is owed.
        if let Some(refresh) = self.app.take_reads() {
            self.model_reader.ask(refresh, &self.files_out);
        }
        // The browser login the input asked for, if one waits: its
        // progress and its end arrive as `Input::Login`.
        if let Some(start) = self.app.take_login_start() {
            let worker =
                crate::login_worker::start(start, Arc::clone(&self.clock), self.files_out.clone());
            self.app.login_started(worker);
        }
        // The install the input chose, if one waits: its end arrives as
        // `Input::Install`.
        if let Some(start) = self.app.take_install_start() {
            crate::install_worker::start(start, Arc::clone(&self.clock), self.files_out.clone());
        }
        // The hooks offer's query or install, if one waits: its end
        // arrives as `Input::HooksOfferNames` or `Input::HooksInstalled`.
        if let Some(job) = self.app.take_hooks_job() {
            crate::install_worker::start_hooks(
                job,
                Arc::clone(&self.clock),
                self.files_out.clone(),
            );
        }
        self.save_shares();
        Ok(None)
    }

    /// Handles one input: the time, what it does to the app, and what it
    /// sends. Returns the exit code when the terminal quits, before any
    /// frame, as handling every input in `step` did.
    fn handle(&mut self, input: Input) -> LoopResult {
        match input {
            Input::WriteFailed(unsent) => {
                self.app.set_now(
                    self.clock.now(),
                    contract::clock::wall_ms(self.clock.wall()),
                );
                self.app.on_write_failed(&unsent);
                self.save_shares();
                Ok(None)
            }
            input @ (Input::Bytes(_)
            | Input::Hub(_)
            | Input::Connected(..)
            | Input::ConnectFailed(_)
            | Input::Disconnected
            | Input::Resize
            | Input::Files { .. }
            | Input::FindDue(_)
            | Input::Image { .. }
            | Input::Viewed { .. }
            | Input::Converted { .. }
            | Input::LinkFailed(_)
            | Input::Models(_)
            | Input::Feedback(_)
            | Input::Login { .. }
            | Input::Install { .. }
            | Input::HooksOfferNames { .. }
            | Input::HooksInstalled { .. }
            | Input::Tick
            | Input::Signal(_)
            | Input::KittyFailed) => {
                let result = self.handle_inner(input);
                self.settle_and_send(result?)
            }
        }
    }

    /// Dispatches one input without settling; the input boundary owns the layout pass.
    fn handle_inner(&mut self, input: Input) -> LoopResult {
        self.app.set_now(
            self.clock.now(),
            contract::clock::wall_ms(self.clock.wall()),
        );
        let before = self.app.session().cloned();
        match input {
            // A signal quits with 128 plus its number, closing nothing
            // first: live sessions keep their resume lines.
            Input::Signal(signal) => return Ok(Some(128 + signal)),
            // A failed Kitty write drops every pending image and writes
            // nothing further: the loop quits through the failed-draw
            // exit, closing nothing first.
            Input::KittyFailed => {
                return Err(kitty_cause());
            }
            Input::Bytes(bytes) => {
                let events = self.parser.feed(&bytes);
                return self.handle_events_inner(events);
            }
            Input::Hub(line) => {
                self.hub.heard();
                let steer_answer = self.steer_answer(&line);
                let queue_fold = if let Line::Session(envelope) = &line
                    && envelope.kind() == contract::events::EventKind::SteeringQueue
                {
                    Some((
                        envelope.session_id.clone(),
                        self.app.steering_messages().len(),
                    ))
                } else {
                    None
                };
                let lines = self.app.on_line_inner(line);
                if let Some(answer) = steer_answer
                    && !self.app.outbox.pending.contains_key(&answer.1)
                {
                    self.log_steer_answer(answer);
                }
                if let Some((session, before)) = queue_fold {
                    let count = self.app.steering_messages().len();
                    let message = if before == count {
                        "The TUI folded a steering queue with no count change."
                    } else {
                        "The TUI folded a steering queue with a count change."
                    };
                    self.diag.for_session(&session).debug_event(
                        "steering_queue_folded",
                        message,
                        &serde_json::json!({"count":count}),
                    );
                }
                self.send_inner(&lines);
            }
            Input::Connected(stream, hello) => {
                self.hub.store(stream);
                // A stream whose write timeout would not set is shut
                // down, not adopted: the connection failed, as a refused
                // connect does. The reader's end of it retries like any
                // other lost connection.
                if !self.hub.has_stream() {
                    self.app.connect_failed_inner(
                        "Could not set up the hub connection: its write timeout could not be set"
                            .to_owned(),
                    );
                } else {
                    let lines = self.app.on_line_inner(Line::Hub(hello));
                    // The summary span starts before the send, so the
                    // send through the acceptance is covered; the frame
                    // top keeps it and drops it after it folds.
                    self.poll_summary_span();
                    self.send_inner(&lines);
                    // A `hub_hello` this terminal cannot read leaves it
                    // unconnected: it says so and disconnects.
                    if !self.app.connected() {
                        self.hub.hang_up();
                    }
                }
            }
            Input::ConnectFailed(error) => {
                self.app
                    .connect_failed_inner(format!("Could not reach the hub: {error}"));
                self.hub.retry_later(&mut self.app);
            }
            Input::Disconnected => self.hub.on_disconnected(&mut self.app),
            Input::WriteFailed(unsent) => self.app.write_failed_inner(&unsent),
            Input::Files { generation, result } => self.app.on_files_inner(generation, result),
            Input::LinkFailed(url) => {
                self.app.push_notice(
                    ErrorCode::Other("link".to_owned()),
                    format!("Could not open the link; copied its URL: {url}"),
                );
                let lock = Arc::clone(&self.tty_lock);
                let _guard = lock.loop_write();
                clipboard::copy(
                    Some(&self.tty),
                    self.programs.copy.as_deref(),
                    url,
                    &self.clock,
                );
            }
            Input::Models(result) => {
                self.app.on_models_inner(result);
                self.diag.debug_event(
                    "models_applied",
                    "The model catalogue was applied.",
                    &serde_json::json!({"catalogue_size":self.app.model_catalogue_len()}),
                );
                // The queued read, if one waits, starts on the loop's
                // channel.
                self.model_reader.done(&self.files_out);
            }
            Input::Image { ticket, result } => self.app.on_image_inner(ticket, result),
            Input::Feedback(result) => self.app.on_feedback_inner(result),
            Input::Viewed {
                id,
                name,
                generation,
                result,
            } => self.app.image_viewed(id, &name, generation, result),
            Input::Converted {
                generation,
                id,
                result,
            } => {
                self.app.image_converted(generation, id, result);
                self.start_next_convert();
            }
            Input::FindDue(generation) => {
                let lines = self.app.find_due(generation);
                self.send_inner(&lines);
            }
            // Its frame already drew: the next moving frame arms the
            // tick again below.
            Input::Tick => self.tick.ack(),
            Input::Install { provider, result } => self.app.on_install(provider, result),
            Input::HooksOfferNames { ticket, result } => {
                self.app.on_hooks_offer_names(ticket, result)
            }
            Input::HooksInstalled { ticket, result } => {
                let lines = self.app.on_hooks_installed(ticket, result);
                self.send_inner(&lines);
            }
            Input::Login { ticket, step } => {
                // Only the waiting ticket's `Open` opens anything: any
                // other ticket changes nothing and opens nothing.
                if let Some(url) = self.app.on_login(ticket, step) {
                    self.open_link(url);
                }
            }
            Input::Resize => {
                if let Ok((width, height)) = term::size(&self.tty) {
                    self.app
                        .set_cell(term::cell(term::pixels(&self.tty), (width, height)));
                    self.app.set_measured_cell(term::measured_cell(
                        term::pixels(&self.tty),
                        (width, height),
                    ));
                    self.app.set_size_inner(width, height);
                    let lock = Arc::clone(&self.tty_lock);
                    let _guard = lock.loop_write();
                    #[cfg(test)]
                    if let Some(error) = self.take_screen_fault(ScreenFault::Resize) {
                        return Err(draw_cause(error));
                    }
                    if let Err(error) = self.screen.resize(width, height) {
                        return Err(draw_cause(error));
                    }
                }
            }
        }
        self.after_input(before)
    }

    /// Loads the pages the frame needs, and draws what changed: once per
    /// batch, after every input in it is handled. Returns the exit code
    /// when the terminal cannot be drawn.
    fn frame(&mut self, rx: &Receiver<Input>) -> LoopResult {
        let result = self.frame_inner(rx)?;
        self.settle_and_send(result)
    }

    /// Runs the frame without settling; the frame boundary owns the layout pass.
    fn frame_inner(&mut self, rx: &Receiver<Input>) -> LoopResult {
        // A failed Kitty write ends the loop from the next frame top: no
        // further frame, title, shape, alert or delete write starts. A
        // loop write already running may be attempted before this check,
        // but a failed tty contributes no bytes.
        if self.kitty_failed.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(kitty_cause());
        }
        // Close all quits once every close is answered or its deadline
        // passed, whichever comes first.
        if let Some(at) = self.close_deadline
            && (!self.app.quit_closes_waiting() || self.clock.now() >= at)
        {
            return Ok(Some(0));
        }
        // The summary span opens and closes here: every handled batch
        // ends in a frame, so the send is seen on the next frame top
        // and the acceptance on the frame after it folds.
        self.poll_summary_span();
        // A frame past its 16 ms budget writes `tui.frame`; one within
        // budget writes no line, so scrolling leaves the log small.
        let _frame = self.timing.frame();
        // The reconciler's subscribes go out before the frame pages: an
        // acknowledgement arriving late is reconciled on the step that
        // brings it.
        let now = self.clock.now();
        let due = self.app.items_due(now);
        self.send_inner(&due);
        // A rewind `history` wait past its bound ends as a lost
        // connection, exactly as the loop's own history wait does.
        if self.app.rewind_due(now) {
            self.hub.lost(&mut self.app);
        }
        // A hub that goes silent on an unanswered prompt is a lost
        // connection too (`docs/tui.md`, "A dropped connection").
        let waiting = self.app.awaiting_prompt_answer();
        let silent_at = self.hub.watch_silence(waiting, now, &mut self.app);
        // The open's tail reads before the frame pages: the first frame
        // draws the preview it installs.
        let attached_history = self.open_tail(rx);
        self.page_in(rx);
        self.apply_theme();
        // A selection's copy waiting on dropped pages runs once they load,
        // and a `/copy` waiting on an opening pass once the pass ends.
        if let Some(text) = self.app.take_copy() {
            let lock = Arc::clone(&self.tty_lock);
            let _guard = lock.loop_write();
            clipboard::copy(
                Some(&self.tty),
                self.programs.copy.as_deref(),
                text,
                &self.clock,
            );
        }
        if let Some(text) = self.app.take_owed_copy() {
            let lock = Arc::clone(&self.tty_lock);
            let _guard = lock.loop_write();
            clipboard::copy(
                Some(&self.tty),
                self.programs.copy.as_deref(),
                text,
                &self.clock,
            );
        }
        // A call view's `y` copy waiting on its pages runs once they
        // all land; a failed page aborts it with no write.
        if let Some(text) = self.app.take_call_copy() {
            let lock = Arc::clone(&self.tty_lock);
            let _guard = lock.loop_write();
            clipboard::copy(
                Some(&self.tty),
                self.programs.copy.as_deref(),
                text,
                &self.clock,
            );
        }
        // The viewer opens the loop queued: one worker per view, each
        // answering once with `Input::Viewed`. The display commands and
        // kitty bytes wait for the post-draw drain: the draw queues the
        // frame's fetches.
        self.drain_images();
        // A session change queued deletes for its shown images: they
        // leave the terminal before the draw, so the next session never
        // draws under a stale id (`docs/tui.md`, "Images").
        self.drain_image_deletes();
        // The pre-draw sweep births in-frame pushes (page-in loads,
        // image failures) so the draw sees them; the post-draw sweep
        // births renderer-failure pushes before the arm, so a push
        // already past the fade expires before arming and never draws
        // twice.
        self.app.sweep_notices(self.clock.now());
        // The attached-history draw ends the prepare span and opens the
        // draw span immediately before it; any other frame draws outside
        // both.
        if attached_history {
            self.timing.stop_attach_prepare();
            self.timing.start_attach_draw();
        }
        let lock = Arc::clone(&self.tty_lock);
        let draw_result = {
            let _guard = lock.loop_write();
            #[cfg(test)]
            if let Some(error) = self.take_screen_fault(ScreenFault::Frame) {
                Err(error)
            } else {
                self.screen
                    .draw(&mut self.app, self.pointer.at)
                    .map_err(|error| io::Error::other(error.to_string()))
            }
            #[cfg(not(test))]
            self.screen
                .draw(&mut self.app, self.pointer.at)
                .map_err(|error| io::Error::other(error.to_string()))
        };
        if let Err(error) = draw_result {
            self.timing.discard_attach_spans();
            return Err(draw_cause(error));
        }
        // The attached-session history has landed in the drawn frame:
        // the tail read completed and installed its preview before this
        // draw, or it ended and kept the previous transcript. A frame
        // before that install leaves the guard open; run_with discards
        // it if no such frame arrives.
        if attached_history {
            // The completed draw ends the draw span and writes all five
            // retained spans, before the parent frame line.
            self.timing.stop_attach_draw();
            self.timing.emit_attach_spans();
            drop(self.attached_frame.take());
        }
        // After the first post-handover draw, the writer restarts its
        // retained images whole; the re-fetched requests drain below.
        if self.pending_resume {
            self.pending_resume = false;
            if let Some(writer) = &self.kitty_writer {
                writer.resume_after_handover();
            }
        }
        // The retained count reads after the first frame draws and
        // before the `full` raise goes out below, so no ancestor window
        // is asked before the own-segment screen shows.
        self.count_tail(rx);
        // The display fetches the frame drew go out after it, with the
        // kitty bytes their answers queued (`docs/tui.md`, "Images").
        self.drain_display();
        // The logo's image follows the drawn frame: its bytes position
        // at the drawn rect, or a lost rect repaints and redraws at once
        // (`docs/tui.md`, "The logo").
        if let Some(code) = self.logo_step()? {
            return Ok(Some(code));
        }
        self.app.sweep_notices(self.clock.now());
        // The open's `full` raise goes out after the first frame draws,
        // so no `full` line is written before it.
        if let Some(line) = self.app.take_raise() {
            self.send_inner(&[line]);
        }
        // What the frame asked wakes the tick: nothing moving arms
        // nothing. A Close all deadline wakes it too.
        let wake = self.app.take_wake();
        self.tick.arm(
            [wake, self.close_deadline, silent_at]
                .into_iter()
                .flatten()
                .min(),
        );
        self.write_title();
        self.write_shape();
        self.write_alerts();
        Ok(None)
    }

    /// Handles one input and draws the frame. Tests only: production
    /// code draws once per batch through `run`.
    #[cfg(test)]
    fn step(&mut self, input: Input, rx: &Receiver<Input>) -> LoopResult {
        if let Input::Bytes(bytes) = input {
            let events = self.parser.feed(&bytes);
            if let Some(code) = self.handle_events(events)? {
                return Ok(Some(code));
            }
        } else if let Some(code) = self.handle(input)? {
            return Ok(Some(code));
        }
        self.frame(rx)
    }

    /// Opens the queued viewer copies: one worker per view, each
    /// answering once with `Input::Viewed`. The display commands and
    /// kitty bytes stay queued for the post-draw drain.
    fn drain_images(&mut self) {
        for view in self.app.take_image_views() {
            crate::viewer::spawn(
                &self.programs.viewer,
                &self.programs.images_dir,
                view,
                &self.files_out,
                &self.clock,
            );
        }
    }

    /// Hands the queued session-change deletes to the writer before the
    /// screen draw, then waits for them to reach the wire: a later session
    /// reuses image ids from 1, so its first frame never draws under a
    /// stale image (`docs/tui.md`, "Images"). The ack means every delete
    /// up to the barrier is on the wire, not that payloads are drained;
    /// its bound is at most two chunk writes plus scheduling.
    fn drain_image_deletes(&mut self) {
        let deletes = self.app.take_image_deletes();
        if deletes.is_empty() {
            return;
        }
        if !self.ensure_kitty_writer() {
            return;
        }
        let Some(writer) = &self.kitty_writer else {
            return;
        };
        for delete in deletes {
            if !writer.push(Item::Delete(delete)) {
                self.kitty_failed();
                return;
            }
        }
        // The first post-handover frame restarts the writer after its
        // draw: the writer is still parked, so no barrier waits here, or
        // the frame would never reach the resume. The push above already
        // queued the deletes for the replay.
        if self.pending_resume {
            return;
        }
        if !writer.barrier() {
            self.kitty_failed();
        }
    }

    /// Sends the display `read_file` commands the frame drew, and hands
    /// the kitty transmit and place items their answers queued to the
    /// writer thread, after the screen draw (`docs/tui.md`, "Images").
    /// The purge a session change queued goes before later items. Then
    /// starts the next queued converter while the one worker is free,
    /// without waiting on the child.
    fn drain_display(&mut self) {
        let out = self.app.take_image_out();
        self.send_inner(&out.display);
        if out.purge || !out.items.is_empty() {
            if !self.ensure_kitty_writer() {
                self.start_next_convert();
                return;
            }
            let Some(writer) = &self.kitty_writer else {
                self.start_next_convert();
                return;
            };
            if out.purge && !writer.push_purge() {
                self.kitty_failed();
                self.start_next_convert();
                return;
            }
            for item in out.items {
                if !writer.push(item) {
                    self.kitty_failed();
                    break;
                }
            }
        }
        self.start_next_convert();
    }

    /// Spawns the writer on the first non-empty compaction, cloning the
    /// loop's current tty then. Empty compactions never spawn. False when the
    /// tty cannot be cloned or the thread cannot start: the terminal is
    /// failing, so the loop takes the terminal-failure path.
    fn ensure_kitty_writer(&mut self) -> bool {
        if self.kitty_writer.is_some() {
            return true;
        }
        let Ok(tty) = self.tty.try_clone() else {
            self.kitty_failed();
            return false;
        };
        let gate = Arc::new(kitty_writer::KittyChunkGate::new(false));
        let Some(writer) = KittyWriter::spawn(
            tty,
            gate,
            Arc::clone(&self.kitty_failed),
            self.files_out.clone(),
            Arc::clone(&self.tty_lock),
        ) else {
            self.kitty_failed();
            return false;
        };
        self.kitty_writer = Some(writer);
        true
    }

    /// Takes the terminal-failure path from the loop side: the flag the
    /// next frame top checks, plus a best-effort wake so an idle loop
    /// quits without waiting on its channel.
    fn kitty_failed(&self) {
        self.kitty_failed
            .store(true, std::sync::atomic::Ordering::SeqCst);
        drop(self.files_out.send(Input::KittyFailed));
    }

    /// Sends Stop and joins the writer before the hub hangs up and the
    /// guard drops, so no payload or thread outlives the loop. Joining can
    /// wait for the current chunk's blocking write or write-readiness poll.
    fn stop_kitty(&mut self) {
        if let Some(writer) = self.kitty_writer.take() {
            writer.stop_and_join();
        }
    }

    /// Starts the next queued conversion when the one worker is free:
    /// the worker answers with `Input::Converted`, which frees the slot
    /// and starts the next. Without an executable path the queued
    /// conversion fails at once, freeing the slot for the rest of the
    /// queue (`docs/tui.md`, "Images").
    fn start_next_convert(&mut self) {
        while let Some(convert) = self.app.take_next_convert() {
            let Some(argv) = self.programs.converter.clone() else {
                self.app.image_converted(
                    convert.generation,
                    convert.id,
                    Err("image conversion failed".to_owned()),
                );
                continue;
            };
            crate::convert::spawn(
                &argv,
                convert,
                &self.files_out,
                crate::convert::OUTPUT_CAP,
                crate::convert::CONVERTER_READ_BOUND,
                &self.clock,
            );
            return;
        }
    }

    /// Saves the settings a show, hide or release queued, in order,
    /// through the configuration seam.
    fn save_shares(&mut self) {
        for (key, value) in self.app.take_saves() {
            self.app.save_setting(key, &value);
        }
    }

    /// Writes the app's window title when it changed since the last write.
    fn write_title(&mut self) {
        if let Some(bytes) = self.title.next(self.app.title()) {
            let lock = Arc::clone(&self.tty_lock);
            let _guard = lock.loop_write();
            let mut tty = &self.tty;
            tty.write_all(&bytes).unwrap_or(());
        }
    }

    /// Writes the pointer shape when it changed: the resize arrow over an
    /// edge or while a drag runs, else the default. Nothing with hover
    /// off, where the terminal never reports motion.
    fn write_shape(&mut self) {
        if !self.hover {
            return;
        }
        if let Some(bytes) = self.shape.next(self.app.over_edge(self.pointer.at)) {
            let lock = Arc::clone(&self.tty_lock);
            let _guard = lock.loop_write();
            let mut tty = &self.tty;
            tty.write_all(bytes).unwrap_or(());
        }
    }

    /// Writes the attention bytes this input queued (`docs/tui.md`,
    /// "Getting the person's attention"). A failed write is dropped.
    fn write_alerts(&mut self) {
        let bytes = self.app.take_alerts();
        if bytes.is_empty() {
            return;
        }
        let lock = Arc::clone(&self.tty_lock);
        let _guard = lock.loop_write();
        let mut tty = &self.tty;
        tty.write_all(&bytes).unwrap_or(());
    }

    /// Kitty's graphics reply: the probe's success records graphics
    /// support, so later frames may draw images inline (`docs/tui.md`,
    /// "Images"). An error fails only its matching display image, with
    /// one notice: the line stays, and nothing asks again while its
    /// session's layout lives.
    fn graphics(&mut self, id: u32, ok: bool) {
        if id == term::PROBE_ID {
            // The probe's success records graphics support; its error,
            // like its absence, leaves the one-line form.
            if ok {
                self.app.set_graphics();
            }
            return;
        }
        // An error fails only its matching display image, with one
        // notice: the line stays, and nothing asks again while its
        // session's layout lives (`docs/tui.md`, "Images").
        if !ok {
            self.app.fail_display_image(id);
        }
    }

    /// An XTVERSION reply: an iTerm2-family version names iTerm2's
    /// image protocol, so the logo may draw as an image
    /// (`docs/tui.md`, "The logo"). Any other text changes nothing.
    fn version(&mut self, text: String) {
        if text.starts_with("iTerm2 ") || text.starts_with("WezTerm ") {
            self.app.set_iterm();
        }
    }

    /// Decides this frame's logo emission for the drawn home: the
    /// protocol from the drawn form, the rect, the tint, and whether
    /// the frame wrote.
    fn logo_after(&mut self, repainted: bool) -> (logo::Protocol, logo::After) {
        let rect = crate::view::logo_rect(&self.app, self.screen.area());
        let shown = self.app.home_screen().map(|screen| screen.logo);
        let protocol = match shown {
            Some(logo::Shown::Kitty) => logo::Protocol::Kitty,
            Some(logo::Shown::Blank) => {
                let sixel = if self.app.sixel() {
                    self.app.measured_cell().filter(|cell| logo::cell_ok(*cell))
                } else {
                    None
                };
                logo::select(false, self.app.iterm(), sixel)
            }
            _ => logo::Protocol::None,
        };
        let tint = self
            .screen
            .logo_tint()
            .map(|(tint, (red, green, blue))| (tint, [red, green, blue]));
        let touched = self.screen.take_touched();
        let after = self
            .logo
            .after_frame(protocol, rect, touched, repainted, tint);
        (protocol, after)
    }

    /// The logo's image after the drawn frame: its transmit or
    /// positioned write goes out for the drawn rect, or a lost rect
    /// repaints and the current screen redraws at once. Returns the
    /// quit code when a tty write fails (`docs/tui.md`, "The logo").
    fn logo_step(&mut self) -> LoopResult {
        let (protocol, after) = self.logo_after(false);
        if after.repaint {
            let lock = Arc::clone(&self.tty_lock);
            let _guard = lock.loop_write();
            #[cfg(test)]
            if let Some(error) = self.take_screen_fault(ScreenFault::LogoRepaint) {
                return Err(logo_cause(error));
            }
            if let Err(error) = self.screen.repaint() {
                return Err(logo_cause(io::Error::other(error.to_string())));
            }
            #[cfg(test)]
            if let Some(error) = self.take_screen_fault(ScreenFault::LogoDraw) {
                return Err(logo_cause(error));
            }
            if let Err(error) = self.screen.draw(&mut self.app, self.pointer.at) {
                return Err(logo_cause(io::Error::other(error.to_string())));
            }
            let (protocol, after) = self.logo_after(true);
            return self.logo_write(protocol, after);
        }
        self.logo_write(protocol, after)
    }

    /// Writes one logo emission: the kitty transmit beside its place
    /// bytes through the chunk writer, else the positioned write
    /// straight to the tty.
    fn logo_write(&mut self, protocol: logo::Protocol, after: logo::After) -> LoopResult {
        if after.bytes.is_empty() {
            return Ok(None);
        }
        if protocol == logo::Protocol::Kitty {
            let Some((tint, _)) = self.screen.logo_tint() else {
                return Ok(None);
            };
            if !self.ensure_kitty_writer() {
                return Ok(None);
            }
            let chunks = Self::kitty_logo_chunks(&logo::kitty(&tint));
            let place = after.bytes;
            let Some(writer) = &self.kitty_writer else {
                return Ok(None);
            };
            // Best-effort: a dead writer already reported `KittyFailed`,
            // which quits the loop, so the logo returns `None` either way.
            let _ = writer.push(Item::Image {
                id: logo::ID,
                chunks,
                place,
            });
            return Ok(None);
        }
        let lock = Arc::clone(&self.tty_lock);
        let _guard = lock.loop_write();
        if let Err(error) = self.tty.write_all(&after.bytes) {
            return Err(logo_cause(error));
        }
        Ok(None)
    }

    /// Splits the logo's base64 payload into kitty transmit chunks: the
    /// first names the RGBA raster under the logo's id, the rest
    /// continue it, `m=1` on all but the last, so the writer thread
    /// sends each chunk between loop writes without splitting an
    /// escape (`docs/tui.md`, "Images", "The logo").
    fn kitty_logo_chunks(payload: &[u8]) -> Vec<Vec<u8>> {
        const CHUNK: usize = 4096;
        let mut out = Vec::new();
        let mut pieces = payload.chunks(CHUNK).peekable();
        if pieces.peek().is_none() {
            return out;
        }
        let mut first = true;
        while let Some(piece) = pieces.next() {
            let more = u8::from(pieces.peek().is_some());
            let mut chunk = Vec::new();
            if first {
                chunk.extend_from_slice(
                    format!(
                        "\x1b_Ga=t,f=32,s={},v={},i={},q=2,m={more};",
                        logo::WIDTH,
                        logo::HEIGHT,
                        logo::ID
                    )
                    .as_bytes(),
                );
                first = false;
            } else {
                chunk.extend_from_slice(format!("\x1b_Gm={more};").as_bytes());
            }
            chunk.extend_from_slice(piece);
            chunk.extend_from_slice(b"\x1b\\");
            out.push(chunk);
        }
        out
    }

    /// Kitty's flags reply: the first pushes the flags the bindings need
    /// (`docs/tui.md`, "Keys", "Rules"). A failed write leaves the legacy
    /// keys, which every binding also has.
    fn kitty(&mut self) {
        if self.app.kitty() {
            return;
        }
        self.app.set_kitty();
        let mut tty = &self.tty;
        if io::Write::write_all(&mut tty, term::KITTY_PUSH).is_ok() {
            self.parser.set_kitty();
        }
    }

    /// Starts the `@` panel's search worker on a listing of the workspace,
    /// searching for an empty query at the current generation.
    fn list_files(&mut self) {
        // With no local workspace there is no directory to list.
        let Some(workspace) = self.app.workspace() else {
            return;
        };
        let roots = files::Roots::new(workspace.clone(), std::env::var_os("HOME"));
        let search = files::Search::spawn(
            move || {
                files::list(
                    &workspace,
                    "git",
                    files::FILES_LIST_BOUND,
                    &support::clock::System,
                )
            },
            roots,
            self.files_out.clone(),
        );
        search.search(self.app.generation(), String::new());
        self.search = Some(search);
    }

    /// Starts the attach summary guard while the open's first-stage
    /// summary subscribe is in flight and drops it once the open leaves
    /// that stage, writing one `tui.attach_summary` line per process.
    /// A second open finds the latch set and writes nothing. The guard
    /// only observes: the subscribes and their answers are unchanged.
    fn poll_summary_span(&mut self) {
        if self.app.summary_in_flight() {
            if self.summary_span.is_none() {
                self.summary_span = self.timing.attach_summary();
            }
            return;
        }
        if let Some(span) = self.summary_span.take() {
            drop(span);
        }
    }

    /// Reads the open's tail when one is due: the own-segment history
    /// windows fill it, then the preview installs. No stream means the
    /// tail ended with nothing read; a lost read ends everything
    /// through `disconnected`, with no install. Returns true when the
    /// live-stream tail read reaches its install, so the draw can end the
    /// attached-frame guard; a missing stream or lost read returns false.
    /// The tail wait, each answer fold and the install are timed once per
    /// process; the first fetched page below keeps its own timer. Older
    /// windows and ancestors read after the first frame draws, through the
    /// retained count.
    fn open_tail(&mut self, rx: &Receiver<Input>) -> bool {
        let Some(session) = self.app.tail_due() else {
            return false;
        };
        // The first due attempt ends the wait span and opens the tail
        // span; a later attempt keeps the first attempt's guard, so any
        // lost-attempt interval between stays inside the span.
        self.timing.stop_attach_wait();
        self.timing.start_attach_tail();
        // A new open never installs or counts the old run.
        self.app.clear_tail_read();
        if !self.hub.has_stream() {
            self.app.tail_ended(None);
            self.app.install_tail();
            return false;
        }
        if self
            .hub
            .fetch_history(
                rx,
                &session,
                &mut self.app,
                &self.tick,
                self.clock.as_ref(),
                self.tick.armed(),
                hub::Phase::Tail,
                &mut self.timing,
            )
            .is_err()
        {
            return false;
        }
        // The completed read's install always runs: the open still holds
        // its tail read here (only a lost connection drops it, and that
        // returns above). No page count is compared: a rebuild can
        // hold the same count, and an empty tail still installs its
        // empty preview. The install holds its own guard: it installs
        // the newest candidate without another fold (`docs/tui.md`,
        // "History and paging"); when no answer folded one, it folds
        // the leftover candidate first, under the same guard. An ended
        // read installs nothing: the previous transcript stays, with a
        // notice when the read was rejected (`docs/tui.md`,
        // "History and paging").
        let install = self.timing.tail_install();
        self.app.install_tail();
        drop(install);
        // The install the attempt reached ends the tail span and opens
        // the prepare span: a completed read installs its preview, an
        // ended one keeps the previous transcript, and the pass opens
        // from the shown overlay either way.
        self.timing.stop_attach_tail();
        self.timing.start_attach_prepare();
        true
    }

    /// Reads the retained count after the first frame draws: older
    /// own-segment windows to `seq 0`, then ancestors to the chain
    /// root, folded once above the preview at its end. A lost read ends
    /// everything through `disconnected`, with no count. One answered
    /// request at a time, as before the frame. With no count running
    /// nothing is asked and the count end is a no-op.
    fn count_tail(&mut self, rx: &Receiver<Input>) {
        let Some(session) = self.app.opening_session() else {
            return;
        };
        if self
            .hub
            .fetch_history(
                rx,
                &session,
                &mut self.app,
                &self.tick,
                self.clock.as_ref(),
                self.tick.armed(),
                hub::Phase::Count,
                &mut self.timing,
            )
            .is_err()
        {
            return;
        }
        // The completed count's fold always runs: the count still runs
        // here (only a lost connection drops it, and that returns
        // above). An ended count folds nothing: the installed preview
        // stays (`docs/tui.md`, "History and paging").
        self.app.finish_count();
    }

    /// Loads, one page at a time, every page the frame needs and does not
    /// hold (`docs/tui.md`, "History and paging"). With no hub there is
    /// nothing to ask, and the pages draw blank.
    fn page_in(&mut self, rx: &Receiver<Input>) {
        while let Some((session, range)) = self.app.needs().into_iter().next() {
            if self.app.paging_session().is_none() {
                return;
            }
            if !self.hub.has_stream() {
                return;
            }
            // The first attach's first fetched page is timed once per
            // process, to completion whatever its outcome: an attempted
            // read is work. The guards above return before any attempt,
            // so they consume no latch.
            let log_read = self.timing.log_read();
            // Each range loads under its own segment's session: ancestor
            // and descendant logs both start at `Seq(0)`, so a bare range
            // names no page on its own.
            let fetched = self.hub.fetch(
                rx,
                &session,
                &range,
                &mut self.app,
                &self.tick,
                self.clock.as_ref(),
                self.tick.armed(),
            );
            drop(log_read);
            match fetched {
                Ok(lines) => {
                    // The first successful load folds the page into the
                    // transcript, once per process. A failed fetch never
                    // takes the latch, so it stays for the next load.
                    let transcript = self.timing.transcript();
                    self.app.load_inner(&session, lines);
                    drop(transcript);
                    // An answer that folded nothing into the page would
                    // leave it needed, and the frame asking forever.
                    if self.app.needs().first() == Some(&(session.clone(), range.clone())) {
                        self.app.load_failed_inner(
                            &session,
                            &range,
                            "the answer held none of its lines",
                        );
                    }
                }
                Err(message) => self.app.load_failed_inner(&session, &range, &message),
            }
            // A range still needed after its fail ends this frame's
            // loop: the next frame pages it in again instead of
            // spinning on it here.
            if self.app.needs().contains(&(session, range)) {
                break;
            }
        }
    }

    /// Opens `url` with the terminal's opener: `open` or `xdg-open` on the
    /// terminal's machine. Over SSH or with no opener nothing launches;
    /// the URL is drawn either way and the flow completes when it is
    /// visited (`docs/tui.md`, "Links"). An opener that cannot start or
    /// exits non-zero answers with [`Input::LinkFailed`]; one stopped at
    /// the deadline is not a failure.
    fn open_link(&self, url: String) {
        if let Some(argv) = self.programs.open.clone() {
            let mut argv = argv;
            argv.push(url.clone());
            let clock = Arc::clone(&self.clock);
            let out = self.files_out.clone();
            let failed = url.clone();
            let spawned = crate::sources::builder("tui-open").spawn(move || {
                let opened = match crate::helper::run_bounded(&argv, None, &clock) {
                    Ok(crate::helper::Ended::Exited(status)) => status.success(),
                    Ok(crate::helper::Ended::DeadlinePassed) => true,
                    Err(_) => false,
                };
                if !opened {
                    // A loop that has quit no longer listens.
                    drop(out.send(Input::LinkFailed(failed)));
                }
            });
            if spawned.is_err() {
                drop(self.files_out.send(Input::LinkFailed(url)));
            }
        }
    }

    /// Ctrl+G: opens `text` in the editor `$VISUAL` or `$EDITOR` names,
    /// with the terminal handed over, and gives the app what it returned.
    /// An error when the terminal cannot be taken back. A shutdown signal
    /// while the editor runs quits with 128 plus its number instead, with
    /// no resume: the run's own restore takes the terminal back.
    fn open_editor(&mut self, target: editor::Target, text: &str) -> LoopResult {
        let Some(command) = editor::command(self.editor_setting.clone(), &self.var) else {
            self.app
                .editor_returned(target, Err(editor::NO_EDITOR.to_owned()));
            return Ok(None);
        };
        // The writer pauses before the loop takes its terminal-output
        // priority: the pause closes a partial upload at the next chunk
        // boundary before `term::suspend` writes `1049l`.
        self.pause_kitty();
        let lock = Arc::clone(&self.tty_lock);
        let _guard = lock.loop_write();
        let mut result = editor::Outcome::Done(Err(String::new()));
        let clock = Arc::clone(&self.clock);
        let code = self.hand_over(|| {
            result = editor::run(&command, text, &clock);
            // A shutdown stop quits outright, before any resume: the
            // handover takes it as the quit code.
            match result {
                editor::Outcome::Stopped(signal) => Some(128 + signal),
                editor::Outcome::Done(_) => None,
            }
        })?;
        if code.is_none() {
            // A stop converts to the quit code in the handover above,
            // so only Done reaches here: the draft is unchanged on a
            // kill, and live sessions keep their resume lines.
            if let editor::Outcome::Done(done) = result {
                self.app.editor_returned_inner(target, done);
            }
        }
        Ok(code)
    }

    /// Ctrl+G on a configuration view's file or a Changed files row or
    /// diff: opens `file` in the editor `$VISUAL` or `$EDITOR` names, at
    /// its first changed line when one is given, with the terminal handed
    /// over, and tells the app it returned. An error when the terminal
    /// cannot be taken back. A shutdown signal while the editor runs
    /// quits with 128 plus its number instead, with no resume, as above.
    fn open_file(&mut self, file: editor::OpenFile) -> LoopResult {
        let editor::OpenFile { path, line } = file;
        let Some(command) = editor::command(self.editor_setting.clone(), &self.var) else {
            self.app
                .config_file_closed(Err(editor::NO_EDITOR.to_owned()));
            return Ok(None);
        };
        // As in [`Loop::open_editor`]: pause the writer first so no upload
        // stays open across the foreground program.
        self.pause_kitty();
        let lock = Arc::clone(&self.tty_lock);
        let _guard = lock.loop_write();
        let mut result = editor::Outcome::Done(Err(String::new()));
        let clock = Arc::clone(&self.clock);
        let code = self.hand_over(|| {
            result = editor::open(&command, &path, line, &clock);
            // As in [`Loop::open_editor`]: a shutdown stop converts to
            // the quit code in this handover.
            match result {
                editor::Outcome::Stopped(signal) => Some(128 + signal),
                editor::Outcome::Done(_) => None,
            }
        })?;
        if code.is_none() {
            // A stop converts to the quit code in the handover above,
            // so only Done reaches here: quit with the signal's code,
            // closing nothing first, so live sessions keep their
            // resume lines.
            if let editor::Outcome::Done(done) = result {
                if line.is_some() {
                    // A Changed files row or diff: a returned remote
                    // copy writes back to its hub file first, then the
                    // view reads the file's diff and figures again,
                    // and the loop sends both request lines.
                    let lines = self.app.changed_file_closed(&path, done);
                    self.send_inner(&lines);
                } else {
                    self.app.config_file_closed(done);
                }
            }
        }
        Ok(code)
    }

    /// Applies a theme `/settings` chose, without a restart: the next
    /// frame is painted whole in it, keeping the colour depth. A theme
    /// file that cannot be read follows the terminal, with its notice
    /// (`docs/tui.md`, "Themes").
    fn apply_theme(&mut self) {
        let Some(setting) = self.app.take_theme_choice() else {
            return;
        };
        let (look, notice) = Look::new(setting, &|name| (self.var)(name));
        self.app.set_logo_depth(look.depth());
        self.screen.set_look(look);
        if let Some(notice) = notice {
            self.app.push_notice(ErrorCode::ConfigInvalid, notice);
        }
    }

    /// Pauses the writer before handing the terminal over: a partial upload
    /// closes at the next chunk boundary, so no upload stays open across
    /// the foreground program. The retained ids wait for `hand_over` to
    /// take after a successful resume.
    fn pause_kitty(&mut self) {
        // Idempotent while Resume is pending: a second handover in the same
        // batch skips a second writer Handover, reusing the retained id set
        // until the first post-resume frame sends Resume. Without this the
        // second pause would wait for an ack the parked writer holds until
        // that Resume.
        if self.pending_resume {
            return;
        }
        let Some(writer) = &self.kitty_writer else {
            return;
        };
        match writer.pause_for_handover() {
            Some(ids) => self.handover_retained = ids,
            None => self.kitty_failed(),
        }
    }

    /// Hands the terminal to `program`, run in the foreground on this
    /// thread: the reader paused, the terminal restored, then both taken
    /// back and the whole screen repainted at the size read again. An error
    /// when the terminal cannot be taken back. The caller holds the
    /// loop-priority terminal-output guard across the handover, which the
    /// resize below reuses. After a successful resume the writer's retained
    /// images stay shown while dropped ones are re-asked, and the first
    /// post-resume frame restarts the writer.
    /// After a successful resume, keeps writer-retained images shown and
    /// re-asks dropped ones, once: a second handover before the first
    /// post-resume frame must not reset again, or the retained images the
    /// parked writer will replay are requested and sent twice.
    fn note_handover_resumed(&mut self) {
        if self.pending_resume {
            return;
        }
        let retained = std::mem::take(&mut self.handover_retained);
        self.app.images_after_handover(retained);
        self.pending_resume = true;
    }

    fn hand_over(&mut self, program: impl FnOnce() -> Option<i32>) -> LoopResult {
        self.reader.pause();
        // A failed suspend still runs the program: the terminal may be
        // left part set up, and resume sets it up whole.
        term::suspend().unwrap_or(());
        // A shutdown stop quits outright: there is no terminal use to
        // resume for, and resuming can only fail the quit when the
        // terminal is gone. The reader still resumes, so its thread ends
        // with the test instead of parking past it.
        if let Some(code) = program() {
            self.reader.resume();
            return Ok(Some(code));
        }
        if let Err(error) = term::resume(self.parser.kitty(), self.hover) {
            // A failed resume or a shutdown leaves the writer paused for
            // Stop and join: no Resume is sent.
            return Err(handover_cause(error));
        }
        // The restore popped the title: the next frame writes it again.
        self.title.forget();
        // The restore put the default pointer back: the next frame writes
        // the shape again.
        self.shape.reset();
        self.reader.resume();
        let (width, height) = term::size(&self.tty)
            .unwrap_or_else(|_| (self.screen.area().width, self.screen.area().height));
        self.app.set_size(width, height);
        self.note_handover_resumed();
        match self.screen.resize(width, height) {
            Ok(()) => Ok(None),
            Err(error) => Err(handover_cause(error)),
        }
    }
}

#[cfg(test)]
#[path = "event_loop_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "event_loop_login_tests.rs"]
mod login_tests;

#[cfg(test)]
#[path = "event_loop_install_tests.rs"]
mod install_tests;

#[cfg(test)]
#[path = "event_loop_image_tests.rs"]
mod image_tests;

#[cfg(test)]
#[path = "event_loop_focus_tests.rs"]
mod focus_tests;

#[cfg(test)]
#[path = "event_loop_loop_tests.rs"]
mod loop_tests;

#[cfg(test)]
#[path = "timing_tests.rs"]
mod timing_tests;

#[cfg(test)]
#[path = "event_loop_approval_tests.rs"]
mod approval_tests;

#[cfg(test)]
#[path = "event_loop_mouse_tests.rs"]
mod mouse_tests;

#[cfg(test)]
#[path = "event_loop_delegates_tests.rs"]
mod delegates_tests;
#[cfg(test)]
#[path = "event_loop_panel_tests.rs"]
mod panel_tests;
#[cfg(test)]
#[path = "event_loop_rail_tests.rs"]
mod rail_tests;

#[cfg(test)]
#[path = "event_loop_drag_tests.rs"]
mod drag_tests;

#[cfg(test)]
#[path = "event_loop_attention_tests.rs"]
mod attention_tests;

#[cfg(test)]
#[path = "event_loop_look_tests.rs"]
mod look_tests;

#[cfg(test)]
#[path = "event_loop_settings_tests.rs"]
mod settings_tests;

#[cfg(test)]
#[path = "event_loop_paste_tests.rs"]
mod paste_tests;

#[cfg(test)]
#[path = "event_loop_reconnect_tests.rs"]
mod reconnect_tests;

#[cfg(test)]
#[path = "remote_run_tests.rs"]
mod remote_run_tests;

#[cfg(test)]
mod steer_diagnostic_tests {
    use super::{CODE_FIELD, Input, tests};
    use crate::app::{Kind, Link, testkit};
    use crate::keys::{Event, Key};
    use crate::link::Line;
    use contract::SessionId;
    use diag::diag::{Diag, Level, Process};
    use fakes::clock::FakeClock;
    use ratatui::backend::TestBackend;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::sync::Arc;

    #[test]
    fn steer_debug_records_match_ids_and_are_absent_at_info() {
        for level in [Level::Debug, Level::Info] {
            let home = fakes::TempDir::new("tui-steer-diagnostics");
            let session = SessionId("s_steer_diagnostics".to_owned());
            let (mut lp, _) = tests::new_loop(TestBackend::new(60, 12), None);
            lp.diag = Arc::new(Diag::new(
                home.path(),
                Process::Tui,
                level,
                FakeClock::new(),
            ));
            lp.app.attach(session.clone());
            let ids = [
                "c_steer_accepted",
                "c_steer_rejected",
                "c_steer_unwritten",
                "c_steer_write_failed",
            ];
            for id in ids {
                lp.app
                    .outbox
                    .insert(id.to_owned(), Kind::Steer, Default::default());
            }
            let (stream, peer) = UnixStream::pair().expect("hub stream pair");
            lp.hub.store(stream);
            let lines = ids[..2]
                .iter()
                .map(|id| steer_line(id, &session))
                .collect::<Vec<_>>();
            lp.send_inner(&lines);
            let mut reader = BufReader::new(peer);
            for _ in 0..2 {
                let mut line = String::new();
                reader.read_line(&mut line).expect("steer line was written");
                assert!(!line.is_empty());
            }
            lp.hub.hang_up();
            lp.send_inner(&[steer_line(ids[2], &session)]);
            if level == Level::Debug {
                let (failed_stream, failed_peer) = UnixStream::pair().expect("failed write pair");
                lp.hub.store(failed_stream);
                drop(failed_peer);
                lp.send_inner(&[steer_line(ids[3], &session)]);
            }
            lp.handle_inner(Input::Hub(Line::Session(testkit::envelope(
                &session.0,
                "command_accepted",
                serde_json::json!({"command_id": ids[0]}),
            ))))
            .expect("accepted steer answer folds");
            lp.handle_inner(Input::Hub(Line::Session(testkit::envelope(
                &session.0,
                "command_rejected",
                serde_json::json!({
                    "command_id": ids[1],
                    "code": contract::ErrorCode::Busy,
                    "message": "private rejection text",
                }),
            ))))
            .expect("rejected steer answer folds");
            lp.handle_inner(Input::Hub(Line::Session(testkit::envelope(
                &session.0,
                "steering_queue",
                serde_json::json!({"messages": [{
                    "content": [{"type": "text", "text": "private queue text"}],
                    "source": "driver",
                    "command_id": ids[0],
                }]}),
            ))))
            .expect("steering queue folds");

            let path = home
                .path()
                .join("logs")
                .join(format!("tui-{}.log", session.0));
            if level == Level::Info {
                assert!(!path.exists(), "info does not write steer debug lines");
                continue;
            }
            let text = std::fs::read_to_string(path).expect("debug steer log exists");
            let records = text
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .collect::<Vec<_>>();
            for (id, written) in [
                (ids[0], true),
                (ids[1], true),
                (ids[2], false),
                (ids[3], false),
            ] {
                let sent = records
                    .iter()
                    .find(|line| {
                        line[CODE_FIELD] == "steer_sent" && line["data"]["command_id"] == id
                    })
                    .expect("steer write is recorded");
                assert_eq!(
                    sent["data"],
                    serde_json::json!({
                        "command_id": id,
                        "written": written,
                    })
                );
                assert_eq!(sent["session_id"], session.0);
            }
            for (id, outcome) in [(ids[0], "accepted"), (ids[1], "rejected")] {
                let answered = records
                    .iter()
                    .find(|line| {
                        line[CODE_FIELD] == "steer_answered" && line["data"]["command_id"] == id
                    })
                    .expect("matching steer answer is recorded");
                let data = if outcome == "rejected" {
                    serde_json::json!({
                        "command_id": id,
                        "outcome": outcome,
                        "code": "busy",
                    })
                } else {
                    serde_json::json!({"command_id": id, "outcome": outcome})
                };
                assert_eq!(answered["data"], data);
                assert_eq!(answered["session_id"], session.0);
            }
            let folded = records
                .iter()
                .find(|line| line[CODE_FIELD] == "steering_queue_folded")
                .expect("queue fold is recorded");
            assert_eq!(folded["data"], serde_json::json!({"count": 1}));
            assert_eq!(
                folded["message"],
                "The TUI folded a steering queue with a count change."
            );
            assert_eq!(folded["session_id"], session.0);
            assert!(!text.contains("private"), "steer content stays out");
        }
    }

    fn debug_loop(
        attached: bool,
        busy: bool,
    ) -> (
        super::Loop<TestBackend>,
        fakes::TempDir,
        SessionId,
        UnixStream,
    ) {
        let home = fakes::TempDir::new("tui-enter-diagnostics");
        let session = SessionId("s_enter_diagnostics".to_owned());
        let (mut lp, _) = tests::new_loop(TestBackend::new(60, 12), None);
        lp.diag = Arc::new(Diag::new(
            home.path(),
            Process::Tui,
            Level::Debug,
            FakeClock::new(),
        ));
        let (stream, peer) = UnixStream::pair().expect("hub stream pair");
        lp.hub.store(stream);
        lp.app.outbox.link = Link::Up;
        if attached {
            lp.app.attach(session.clone());
            if busy {
                lp.app.on_line_inner(Line::Session(testkit::envelope(
                    &session.0,
                    "turn_started",
                    serde_json::json!({
                        "input": [{"type": "message", "source": "driver",
                            "content": [{"type": "text", "text": "running"}]}]
                    }),
                )));
            }
        }
        (lp, home, session, peer)
    }

    fn type_text(lp: &mut super::Loop<TestBackend>, text: &str) {
        lp.handle_events_inner(text.chars().map(|ch| Event::Key(Key::Char(ch))).collect())
            .expect("typed input is handled");
    }

    fn enter(lp: &mut super::Loop<TestBackend>, text: &str) {
        let mut events = text
            .chars()
            .map(|ch| Event::Key(Key::Char(ch)))
            .collect::<Vec<_>>();
        events.push(Event::Key(Key::Enter));
        lp.handle_events_inner(events)
            .expect("Enter input is handled");
    }

    fn records(home: &Path) -> Vec<serde_json::Value> {
        let mut records = Vec::new();
        let entries = match std::fs::read_dir(home.join("logs")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return records,
            Err(error) => panic!("diagnostic directory is readable: {error}"),
        };
        for entry in entries {
            let entry = entry.expect("diagnostic entry is readable");
            let text = std::fs::read_to_string(entry.path()).expect("diagnostic file is readable");
            for line in text.lines() {
                records.push(serde_json::from_str(line).expect("diagnostic line is JSON"));
            }
        }
        records
    }

    fn assert_not_queued_reason(home: &Path, expected: &str) {
        let records = records(home);
        let skipped = records
            .iter()
            .filter(|record| {
                record[CODE_FIELD] == "steer_not_queued" && record["data"]["reason"] == expected
            })
            .collect::<Vec<_>>();
        assert_eq!(skipped.len(), 1, "{records:?}");
        assert_eq!(skipped[0]["data"], serde_json::json!({"reason":expected}));
        assert!(
            !records
                .iter()
                .any(|record| record[CODE_FIELD] == "steer_queued")
        );
    }

    #[test]
    fn enter_records_the_id_of_a_new_pending_steer() {
        let (mut lp, home, session, _peer) = debug_loop(true, true);
        assert!(
            lp.app.working_line().is_none(),
            "this fixture has a busy attached session without a drawn working line"
        );
        enter(&mut lp, "steer me");

        let records = records(home.path());
        let queued = records
            .iter()
            .filter(|record| record[CODE_FIELD] == "steer_queued")
            .collect::<Vec<_>>();
        assert_eq!(queued.len(), 1, "{records:?}");
        let command_id = queued[0]["data"]["command_id"]
            .as_str()
            .expect("steer command id is recorded");
        assert!(matches!(
            lp.app.outbox.pending.get(command_id),
            Some((Kind::Steer, _))
        ));
        assert_eq!(queued[0]["session_id"], session.0);
        assert_eq!(
            queued[0]["data"],
            serde_json::json!({"command_id":command_id})
        );
        assert!(
            !records
                .iter()
                .any(|record| record[CODE_FIELD] == "steer_not_queued")
        );
    }

    #[test]
    fn stroke_enter_from_parser_records_new_pending_steer() {
        for bytes in [&b"\r"[..], &b"\x1b[13u"[..]] {
            let (mut lp, home, session, _peer) = debug_loop(true, true);
            type_text(&mut lp, "steer me");
            let events = lp.parser.feed(bytes);
            assert!(matches!(
                events.as_slice(),
                [Event::Stroke(stroke)] if stroke.code == crate::stroke::Code::Enter
            ));
            lp.handle_events_inner(events)
                .expect("parser Enter stroke is handled");

            let records = records(home.path());
            let queued = records
                .iter()
                .filter(|record| record[CODE_FIELD] == "steer_queued")
                .collect::<Vec<_>>();
            assert_eq!(queued.len(), 1, "{records:?}");
            let command_id = queued[0]["data"]["command_id"]
                .as_str()
                .expect("steer command id is recorded");
            assert!(matches!(
                lp.app.outbox.pending.get(command_id),
                Some((Kind::Steer, _))
            ));
            assert_eq!(queued[0]["session_id"], session.0);
            assert_eq!(
                queued[0]["data"],
                serde_json::json!({"command_id":command_id})
            );
            assert!(
                !records
                    .iter()
                    .any(|record| record[CODE_FIELD] == "steer_not_queued")
            );
        }
    }

    #[test]
    fn each_enter_in_a_batch_records_its_new_steer() {
        let (mut lp, home, _, _peer) = debug_loop(true, true);
        lp.handle_events_inner(vec![
            Event::Key(Key::Char('a')),
            Event::Key(Key::Enter),
            Event::Key(Key::Char('b')),
            Event::Key(Key::Enter),
        ])
        .expect("each batched Enter is handled");

        let records = records(home.path());
        let queued = records
            .iter()
            .filter(|record| record[CODE_FIELD] == "steer_queued")
            .collect::<Vec<_>>();
        assert_eq!(queued.len(), 2, "{records:?}");
        let command_ids = queued
            .iter()
            .map(|record| {
                record["data"]["command_id"]
                    .as_str()
                    .expect("steer command id is recorded")
            })
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(command_ids.len(), 2, "{queued:?}");
        assert!(
            command_ids
                .iter()
                .all(|id| matches!(lp.app.outbox.pending.get(*id), Some((Kind::Steer, _))))
        );
        assert!(
            !records
                .iter()
                .any(|record| record[CODE_FIELD] == "steer_not_queued")
        );
    }

    #[test]
    fn enter_without_a_draft_records_empty_draft() {
        let (mut lp, home, _, _peer) = debug_loop(true, true);
        type_text(&mut lp, "x");
        lp.handle_events_inner(vec![Event::Key(Key::Backspace), Event::Key(Key::Enter)])
            .expect("empty draft Enter is handled");

        assert_not_queued_reason(home.path(), "empty-draft");
    }

    #[test]
    fn enter_with_a_down_link_records_link_down_before_empty_draft() {
        let (mut lp, home, _, _peer) = debug_loop(true, true);
        type_text(&mut lp, "x");
        lp.app.outbox.link = Link::Down;
        lp.handle_events_inner(vec![Event::Key(Key::Backspace), Event::Key(Key::Enter)])
            .expect("empty draft with a down link is handled");

        assert_not_queued_reason(home.path(), "link-down");
    }

    #[test]
    fn slash_command_reason_precedes_the_down_link_reason() {
        let (mut lp, home, _, _peer) = debug_loop(true, true);
        lp.app.outbox.link = Link::Down;
        enter(&mut lp, "/unknown");

        assert_not_queued_reason(home.path(), "slash-command");
    }

    #[test]
    fn enter_while_idle_records_prompt_queued() {
        let (mut lp, home, _, _peer) = debug_loop(true, false);
        enter(&mut lp, "a prompt");

        assert_not_queued_reason(home.path(), "prompt-queued");
    }

    #[test]
    fn enter_while_turn_runs_queues_steer() {
        let (mut lp, _, session, _peer) = debug_loop(false, false);
        lp.app.set_now(testkit::now(), 0);
        enter(&mut lp, "go");
        let start_id = lp
            .app
            .outbox
            .pending
            .iter()
            .find_map(|(id, (kind, _))| (*kind == Kind::Start).then_some(id.clone()))
            .expect("the first Enter starts a session");
        lp.app.on_line_inner(Line::Hub(contract::HubLine {
            kind: contract::HubEventKind::CommandAccepted,
            ts: 0,
            schema_version: contract::SCHEMA_VERSION,
            payload: serde_json::json!({
                "command_id": start_id,
                "result": {"session_id": session.0},
            })
            .as_object()
            .cloned()
            .unwrap_or_default(),
        }));
        let mcp_id = lp
            .app
            .outbox
            .startup_mcp
            .as_ref()
            .and_then(|progress| progress.request.clone())
            .expect("session startup requests MCP progress");
        lp.app.on_line_inner(Line::Session(testkit::envelope(
            &session.0,
            "command_accepted",
            serde_json::json!({
                "command_id": mcp_id,
                "result": {"servers": []},
            }),
        )));

        let screen = testkit::rendered_rows(&lp.app).join("\n");
        assert!(screen.contains("Esc to interrupt"), "{screen}");
        enter(&mut lp, "steer me");

        assert!(
            lp.app
                .outbox
                .pending
                .values()
                .any(|(kind, _)| *kind == Kind::Steer),
            "Enter while the interrupt line is visible queues a steer"
        );
    }

    #[test]
    fn enter_with_a_shell_draft_records_shell_command_queued() {
        let (mut lp, home, _, _peer) = debug_loop(true, true);
        enter(&mut lp, "!echo hi");

        assert_not_queued_reason(home.path(), "shell-command");
    }

    #[test]
    fn enter_on_home_records_session_start_queued() {
        let (mut lp, home, _, _peer) = debug_loop(false, false);
        enter(&mut lp, "start a session");

        assert_not_queued_reason(home.path(), "session-start");
    }

    #[test]
    fn enter_while_start_is_pending_records_no_session() {
        let (mut lp, home, _, _peer) = debug_loop(false, false);
        enter(&mut lp, "start a session");
        enter(&mut lp, "still waiting");

        let records = records(home.path());
        assert_eq!(
            records
                .iter()
                .filter(|record| record[CODE_FIELD] == "steer_not_queued")
                .count(),
            2,
            "{records:?}"
        );
        assert_not_queued_reason(home.path(), "session-start");
        assert_not_queued_reason(home.path(), "no-session");
        assert!(
            records
                .iter()
                .filter(|record| record[CODE_FIELD] == "steer_not_queued")
                .all(|record| record.get("session_id").is_none())
        );
    }

    #[test]
    fn enter_taken_by_keymap_records_consumed_and_keeps_the_draft() {
        let (mut lp, home, _, _peer) = debug_loop(true, true);
        type_text(&mut lp, "draft");
        lp.handle_events_inner(vec![Event::Key(Key::F1), Event::Key(Key::Enter)])
            .expect("keymap Enter is handled");

        assert_eq!(lp.app.input().expand(), "draft");
        assert_not_queued_reason(home.path(), "consumed");
    }

    fn steer_line(id: &str, session: &SessionId) -> String {
        serde_json::json!({
            "id": id,
            "session_id": session.0,
            "command": "steer",
            "args": {"content": [{"type": "text", "text": "private steer text"}]},
        })
        .to_string()
    }
}
