//! Tests for the loop, and for `run` through a pseudo-terminal.

use super::{Input, Loop, Screen, ScreenFault, hub::Connection};
use crate::app::App;
use crate::catalogue::{Catalogue, ModelEntry};
use crate::keys::Event;
use crate::link::Line;
use crate::pty_watch::{watch, watched};
use crate::stroke::{Code, Mods, Stroke};
use contract::clock::Clock;
use fakes::Deadline;
use ratatui::backend::{Backend, CrosstermBackend, TestBackend};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// The launch description `run` tests start from: `/w`, outside git.
pub(super) fn launch() -> super::Launch {
    let mut launch = crate::app::testkit::launch();
    launch.model = Some("p/m".to_owned());
    launch.models = Some(test_catalogue());
    launch.configure = Some(Arc::new(crate::configure_fake::Fake::new(Vec::new())));
    launch
}

/// A no-provider, no-model launch for first-run tests.
pub(super) fn launch_without_model() -> super::Launch {
    let mut launch = launch();
    launch.model = None;
    launch.models = Some(Arc::new(|_| Ok(Catalogue::default())));
    launch
}

fn test_catalogue() -> crate::ReadModels {
    Arc::new(|_| {
        Ok(Catalogue {
            models: vec![ModelEntry {
                recommended: false,
                reference: "p/m".to_owned(),
                provider: "p".to_owned(),
                id: "m".to_owned(),
                name: None,
                levels: Vec::new(),
                default_level: None,
                configured: None,
                roles: Vec::new(),
                is_new: false,
                price: None,
            }],
            ..Default::default()
        })
    })
}

#[derive(Default)]
struct CursorFailure;

impl crate::screen::SyncEmit for CursorFailure {
    fn emit(&mut self, _begin: bool) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl Backend for CursorFailure {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, _content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
    {
        Ok(())
    }
    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
    fn get_cursor_position(&mut self) -> Result<ratatui::layout::Position, Self::Error> {
        Err(io::Error::other("cursor reply stolen by input reader"))
    }
    fn set_cursor_position<P: Into<ratatui::layout::Position>>(
        &mut self,
        _position: P,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
    fn clear(&mut self) -> Result<(), Self::Error> {
        self.get_cursor_position()?;
        Ok(())
    }
    fn clear_region(
        &mut self,
        _clear_type: ratatui::backend::ClearType,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
    fn size(&self) -> Result<ratatui::layout::Size, Self::Error> {
        Ok(ratatui::layout::Size::new(60, 12))
    }
    fn window_size(&mut self) -> Result<ratatui::backend::WindowSize, Self::Error> {
        Ok(ratatui::backend::WindowSize {
            columns_rows: ratatui::layout::Size::new(60, 12),
            pixels: ratatui::layout::Size::new(0, 0),
        })
    }
    fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[test]
fn logo_repaint_cursor_failure_exits_one() {
    let (mut lp, _) = new_loop(CursorFailure, None);
    lp.app.set_home(launch());
    let tint = crate::graphics::logo::Tint {
        wave: (1, 2, 3),
        stops: [(1, 2, 3); 5],
    };
    lp.logo.after_frame(
        crate::graphics::logo::Protocol::Iterm,
        Some(ratatui::layout::Rect::new(0, 0, 32, 4)),
        false,
        false,
        Some((tint, [0, 0, 0])),
    );
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("logo-repaint-test".to_owned())
        .spawn(move || done.send(lp.logo_step()).unwrap_or(()))
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    assert_eq!(
        (Deadline::after(DEADLINE)
            .recv(&finished)
            .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for logo repaint: {err}")))
        .expect("event loop result succeeds"),
        None
    );
}

#[test]
fn launch_starts_with_configured_test_catalogue() {
    let launch = launch();
    assert_eq!(launch.model.as_deref(), Some("p/m"));
    let catalogue = launch.models.as_ref().unwrap()(crate::Refresh::Cached).unwrap();
    assert!(
        catalogue
            .models
            .iter()
            .any(|model| model.reference == "p/m"),
        "test catalogue contains p/m: {catalogue:?}"
    );
    assert!(catalogue.logged_out.is_empty());
    assert!(launch.configure.is_some());
}

#[test]
fn launch_without_model_has_no_provider_or_catalogue() {
    let launch = launch_without_model();
    assert!(launch.model.is_none());
    let catalogue = launch.models.as_ref().unwrap()(crate::Refresh::Cached).unwrap();
    assert!(catalogue.models.is_empty());
    assert!(catalogue.logged_out.is_empty());
}

/// One named wall-clock deadline for every blocking wait.
pub(super) const DEADLINE: Duration = Duration::from_secs(10);

/// A pty pair: the main side and the slave as a file.
pub(super) struct Pair {
    /// The main side.
    pub(super) main: File,
    /// The slave side, the injected tty.
    pub(super) slave: File,
}

/// Opens a pty pair with a 60x12 window.
#[track_caller]
pub(super) fn open() -> Pair {
    open_at(60, 12)
}

/// Opens a pty pair at `width` by `height`.
#[track_caller]
fn open_at(width: u16, height: u16) -> Pair {
    let (main, path) = fakes::pty::open().unwrap_or_else(|err| panic!("pty open: {err}"));
    let slave = File::options()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap_or_else(|err| panic!("open slave: {err}"));
    rustix::termios::tcsetwinsize(
        &slave,
        rustix::termios::Winsize {
            ws_col: width,
            ws_row: height,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .unwrap_or_else(|err| panic!("winsize: {err}"));
    Pair { main, slave }
}

/// Whether canonical mode, echo and signals are on. Compared flag by flag:
/// the kernel may set `PENDIN` on its own, so a whole-struct equality would
/// be brittle.
fn is_cooked(termios: &rustix::termios::Termios) -> bool {
    use rustix::termios::LocalModes;
    termios.local_modes.contains(LocalModes::ICANON)
        && termios.local_modes.contains(LocalModes::ECHO)
        && termios.local_modes.contains(LocalModes::ISIG)
}

/// Every byte the backend wrote, shared with the test.
#[derive(Clone, Default)]
pub(super) struct Sink(Arc<Mutex<Vec<u8>>>);

impl Sink {
    pub(super) fn len(&self) -> usize {
        self.0.lock().map_or(0, |bytes| bytes.len())
    }

    /// Every byte the backend wrote, oldest first.
    pub(super) fn bytes(&self) -> Vec<u8> {
        self.0
            .lock()
            .map_or_else(|_| Vec::new(), |bytes| bytes.clone())
    }
}

impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Ok(mut held) = self.0.lock() {
            held.extend_from_slice(bytes);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A loop at 60x12 on `backend`, with no tty, that records attaches.
pub(super) fn new_loop<B: Backend + crate::screen::SyncEmit>(
    backend: B,
    tty: Option<File>,
) -> (Loop<B>, Arc<Mutex<Vec<String>>>) {
    new_loop_at(backend, tty, 60, 12)
}

/// A loop at `width` by `height` on `backend`, with no tty.
fn new_loop_at<B: Backend + crate::screen::SyncEmit>(
    backend: B,
    tty: Option<File>,
    width: u16,
    height: u16,
) -> (Loop<B>, Arc<Mutex<Vec<String>>>) {
    let attached = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&attached);
    let mut app = App::new(PathBuf::from("/w"));
    // A home with a model chosen, so Enter sends a `start` instead of
    // opening the model picker.
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: PathBuf::from("/w"),
            project: String::new(),
            git: false,
        };
        test_value.model = Some("test/model".to_owned());
        test_value
    });
    app.set_size(width, height);
    let screen = Screen::new(backend, width, height).unwrap_or_else(|err| panic!("screen: {err}"));
    let mut lp = Loop::for_test(app, screen);
    if let Some(tty) = tty {
        lp.tty = tty;
    }
    lp.on_attach = Box::new(move |session| {
        if let Ok(mut held) = seen.lock() {
            held.push(session.0.clone());
        }
    });
    (lp, attached)
}

/// A retry permit no hub thread waits on, for a test of a connection alone.
pub(super) fn idle_retry() -> Arc<crate::retry::Retry> {
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    crate::retry::Retry::new(&clock)
}

impl<B: Backend> Loop<B> {
    /// A loop on `screen` at today's test defaults: a fake clock, a read-only
    /// `/dev/null` for a tty (every write to it fails and it has no size) and
    /// a reader on it, hover on and no environment. A test sets
    /// any other value by assigning the field.
    pub(super) fn for_test(app: App, screen: Screen<B>) -> Self {
        // The receiver is dropped: a worker's answer finds the channel
        // closed and is lost, and the channel `run` reads is the test's own.
        let (files_out, _) = mpsc::channel();
        let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
        let tty = File::open("/dev/null").unwrap_or_else(|err| panic!("/dev/null: {err}"));
        // Its thread reads the end of the file at once and ends, so a pause
        // returns and a resume does nothing.
        let reader = super::Reader::spawn(&tty, files_out.clone())
            .unwrap_or_else(|err| panic!("the reader started: {err}"));
        Self {
            #[cfg(test)]
            screen_fault: None,
            app,
            parser: crate::keys::Parser::default(),
            screen,
            logo: crate::graphics::logo::Emit::default(),
            hub: Connection::new(crate::retry::Retry::new(&clock)),
            kitty_writer: None,
            tty_lock: Arc::new(super::kitty_writer::TtyLock::new()),
            kitty_failed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            handover_retained: Vec::new(),
            pending_resume: false,
            tty,
            on_attach: Box::new(|_| {}),
            clock,
            timing: crate::timing::Timing::info(),
            diag: crate::timing::info_diag(),
            attached_frame: None,
            summary_span: None,
            files_out,
            search: None,
            reader,
            model_reader: crate::catalogue::Reader::new(None),
            pointer: crate::mouse::Pointer::default(),
            hover: true,
            var: Box::new(|_| None),
            editor_setting: None,
            programs: super::Programs::default(),
            title: crate::osc::Title::default(),
            shape: crate::osc::Shape::default(),
            tick: crate::tick::TickThread::idle(),
            close_deadline: None,
        }
    }
}

/// Sends a barrier to `lp`'s Kitty writer and waits for its ack, within
/// the deadline: every delete pushed so far is on the wire when this
/// returns. Tests only. With no writer nothing was ever handed off, so
/// nothing is in flight and this is a no-op.
#[track_caller]
pub(super) fn flush_kitty<B: Backend>(lp: &Loop<B>) {
    if let Some(writer) = lp.kitty_writer.as_ref() {
        assert!(writer.barrier(), "the writer acks the barrier");
    }
}

/// Runs `lp` over `inputs`, then with every sender gone. With no inputs it
/// returns before drawing, so a test that captures a frame feeds at least one
/// input first.
#[track_caller]
pub(super) fn feed<B: Backend>(lp: &mut Loop<B>, inputs: Vec<Input>) -> i32 {
    taken(lp, inputs).0
}

/// Runs `lp` over `inputs` as [`feed`] does (which wraps this), and returns
/// the exit code with how many of the inputs `run` took off the channel.
#[track_caller]
fn taken<B: Backend>(lp: &mut Loop<B>, inputs: Vec<Input>) -> (i32, usize) {
    let (tx, rx) = mpsc::channel();
    let sent = inputs.len();
    for input in inputs {
        tx.send(input).unwrap_or_else(|err| panic!("send: {err}"));
    }
    drop(tx);
    let code = lp
        .run(&rx)
        .expect("loop completes without a terminal failure");
    (code, sent - rx.try_iter().count())
}

pub(super) fn hello() -> contract::HubLine {
    contract::HubLine {
        kind: contract::HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }
}

/// A connect that hands out `hub` and `hello` once, and fails after.
pub(super) fn once(hub: UnixStream, hello: contract::HubLine) -> crate::Connect {
    let mut held = Some((hub, hello));
    Box::new(move || {
        held.take()
            .ok_or_else(|| io::Error::other("the test's one connection is used"))
    })
}

/// Reads one command line the loop wrote to the hub, with one deadline,
/// and hands the reader back.
#[track_caller]
pub(super) fn command(
    reader: BufReader<UnixStream>,
    what: &str,
) -> (BufReader<UnixStream>, serde_json::Value) {
    command_by(reader, what, Deadline::after(DEADLINE))
}

/// [`command`] under `wait`, the deadline of a wait that takes several
/// lines.
#[track_caller]
fn command_by(
    mut reader: BufReader<UnixStream>,
    what: &str,
    wait: Deadline,
) -> (BufReader<UnixStream>, serde_json::Value) {
    let (reader, line) = fakes::within(what, wait, move || {
        let mut line = String::new();
        let read = reader.read_line(&mut line);
        (reader, read.map(|_| line))
    });
    let line = line.unwrap_or_else(|err| panic!("{what}: {err}"));
    let value = serde_json::from_str(&line).unwrap_or_else(|err| panic!("{what}: {err}: {line:?}"));
    (reader, value)
}

/// Answers startup `mcp_servers` progress queries with an empty snapshot,
/// then reads the next command. The fixtures have no configured servers.
/// One deadline covers every line: no line follows because of an answer,
/// which nothing reads until the test's next step.
#[track_caller]
pub(super) fn command_past_mcp_progress(
    reader: BufReader<UnixStream>,
    what: &str,
) -> (BufReader<UnixStream>, serde_json::Value) {
    command_past_mcp_progress_by(reader, what, Deadline::after(DEADLINE))
}

/// [`command_past_mcp_progress`] under `wait`.
#[track_caller]
fn command_past_mcp_progress_by(
    mut reader: BufReader<UnixStream>,
    what: &str,
    wait: Deadline,
) -> (BufReader<UnixStream>, serde_json::Value) {
    loop {
        let (mut back, value) = command_by(reader, what, wait);
        if value["command"] == "mcp_servers" {
            assert!(value["session_id"].is_string());
            let accepted = crate::app::testkit::envelope_with_metadata(
                contract::events::EventKind::CommandAccepted,
                contract::SessionId(value["session_id"].as_str().unwrap().to_owned()),
                0,
                None,
                None,
                None,
                serde_json::json!({
                    "command_id": value["id"],
                    "result": {"servers": []},
                })
                .as_object()
                .cloned()
                .unwrap_or_default(),
            );
            let mut line = serde_json::to_vec(&accepted)
                .unwrap_or_else(|err| panic!("serialize MCP progress answer: {err}"));
            line.push(b'\n');
            back.get_mut()
                .write_all(&line)
                .unwrap_or_else(|err| panic!("write MCP progress answer: {err}"));
            reader = back;
            continue;
        }
        return (back, value);
    }
}

/// [`command`], past startup reads (`feed`, `recent`, `directories`) that
/// home sends on `hub_hello` and any acknowledged MCP progress queries.
#[track_caller]
pub(super) fn command_past_reads(
    reader: BufReader<UnixStream>,
    what: &str,
) -> (BufReader<UnixStream>, serde_json::Value) {
    command_past_reads_by(reader, what, Deadline::after(DEADLINE))
}

/// [`command_past_reads`] under `wait`.
#[track_caller]
fn command_past_reads_by(
    mut reader: BufReader<UnixStream>,
    what: &str,
    wait: Deadline,
) -> (BufReader<UnixStream>, serde_json::Value) {
    loop {
        let (back, value) = command_past_mcp_progress_by(reader, what, wait);
        if !matches!(
            value["command"].as_str(),
            Some("feed" | "recent" | "directories")
        ) {
            return (back, value);
        }
        reader = back;
    }
}

#[test]
fn models_diagnostic_records_post_apply_catalogue_size() {
    let home = fakes::TempDir::new("tui-models-applied");
    let diag = Arc::new(diag::diag::Diag::new(
        home.path(),
        diag::diag::Process::Tui,
        diag::diag::Level::Debug,
        fakes::clock::FakeClock::new(),
    ));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    lp.diag = diag;
    lp.handle_inner(Input::Models(Err("failed read".to_owned())))
        .expect("applying a failed model read does not stop the loop");
    let text = std::fs::read_to_string(
        home.path()
            .join("logs")
            .join(format!("tui-{}.log", std::process::id())),
    )
    .unwrap();
    let line = text
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|line| line["code"] == "models_applied")
        .expect("models_applied is recorded");
    assert_eq!(line["code"], "models_applied");
    // docs/state.md, “Diagnostic logs”: the applied catalogue size is its
    // current length; the failed read leaves this controlled catalogue empty.
    assert_eq!(line["data"], serde_json::json!({"catalogue_size":0}));
}

#[test]
fn models_diagnostic_records_nonempty_post_apply_catalogue_size() {
    let home = fakes::TempDir::new("tui-models-applied-nonempty");
    let diag = Arc::new(diag::diag::Diag::new(
        home.path(),
        diag::diag::Process::Tui,
        diag::diag::Level::Debug,
        fakes::clock::FakeClock::new(),
    ));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    lp.diag = diag;
    lp.handle_inner(Input::Models(Ok(Catalogue {
        models: vec![ModelEntry {
            recommended: false,
            reference: "p/m".to_owned(),
            provider: "p".to_owned(),
            id: "m".to_owned(),
            name: None,
            levels: Vec::new(),
            default_level: None,
            configured: None,
            roles: Vec::new(),
            is_new: false,
            price: None,
        }],
        ..Catalogue::default()
    })))
    .expect("applying a model catalogue does not stop the loop");
    let text = std::fs::read_to_string(
        home.path()
            .join("logs")
            .join(format!("tui-{}.log", std::process::id())),
    )
    .unwrap();
    let line: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
    assert_eq!(line["code"], "models_applied");
    // docs/state.md, “Diagnostic logs”: models_applied records catalogue_size;
    // this controlled input applies exactly one model.
    assert_eq!(line["data"], serde_json::json!({"catalogue_size":1}));
}

#[test]
fn inputs_wake_the_loop_once_each_and_no_ops_write_nothing() {
    let sink = Sink::default();
    let (mut lp, _) = new_loop(CrosstermBackend::new(sink.clone()), None);
    lp.screen
        .draw(&mut lp.app, None)
        .unwrap_or_else(|err| panic!("draw: {err}"));
    let first = sink.len();
    assert!(first > 0);
    // Unknown sequences, which the parser drops, and an Enter on an empty
    // draft: three wakeups, no visible change, no byte.
    let quiet = vec![
        Input::Bytes(b"\x1b[99X".to_vec()),
        Input::Bytes(b"\r".to_vec()),
        Input::Bytes(b"\x1b[?62;22c".to_vec()),
    ];
    // Every sender gone, the loop's `recv` returns: it was parked there.
    assert_eq!(taken(&mut lp, quiet), (0, 3));
    assert_eq!(sink.len(), first);
    // A key that changes a row writes it.
    assert_eq!(taken(&mut lp, vec![Input::Bytes(b"a".to_vec())]), (0, 1));
    assert!(sink.len() > first);
}

#[test]
fn a_kitty_reply_is_recorded() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    feed(&mut lp, vec![Input::Bytes(b"\x1b[?5u".to_vec())]);
    assert!(lp.app.kitty());
    // No tty took the push, so a lone ESC ending a read is still Esc.
    assert_eq!(
        lp.parser.feed(b"\x1b"),
        vec![Event::Stroke(Stroke {
            code: Code::Esc,
            mods: Mods::NONE,
        })]
    );
}

#[test]
fn the_first_kitty_reply_pushes_the_flags_once() {
    let pair = open();
    let frames = watch(&pair.main, vec![b"END" as &[u8]]);
    let tty = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), Some(tty));
    // A second reply pushes nothing more: after the push and the first
    // frame's title, the next bytes on the tty are the marker written
    // after it.
    feed(
        &mut lp,
        vec![
            Input::Bytes(b"\x1b[?0u".to_vec()),
            Input::Bytes(b"\x1b[?1u".to_vec()),
        ],
    );
    (&pair.slave)
        .write_all(b"END")
        .unwrap_or_else(|err| panic!("write: {err}"));
    assert_eq!(
        watched(&frames, "the kitty push", &Deadline::after(DEADLINE)),
        [
            b"\x1b[>1u".to_vec(),
            crate::osc::title("fiber"),
            b"END".to_vec()
        ]
        .concat()
    );
    assert_eq!(crate::term::KITTY_PUSH, b"\x1b[>1u");
    // Once pushed, Esc is `CSI 27u`: a lone ESC ending a read is held.
    assert!(lp.parser.feed(b"\x1b").is_empty());
    assert_eq!(
        lp.parser.feed(b"[27u"),
        vec![Event::Stroke(Stroke {
            code: Code::Esc,
            mods: Mods::NONE,
        })]
    );
}

#[test]
fn ctrl_c_once_on_empty_box() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    let (_tx, rx) = mpsc::channel();
    assert_eq!(
        (lp.step(Input::Bytes(vec![0x03]), &rx)).expect("event loop result succeeds"),
        None
    );
    assert!(lp.app.hint(), "the first Ctrl+C arms the documented quit");
}

#[test]
fn ctrl_c_twice_quits_with_zero() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    let (tx, rx) = mpsc::channel();
    tx.send(Input::Bytes(vec![0x03]))
        .unwrap_or_else(|err| panic!("send: {err}"));
    tx.send(Input::Bytes(vec![0x03]))
        .unwrap_or_else(|err| panic!("send: {err}"));
    // The sender stays: the loop returns on the quit, not on a closed
    // channel.
    let (code, left) = fakes::within("the loop to quit", Deadline::after(DEADLINE), move || {
        let code = lp.run(&rx);
        (code, rx.try_iter().count())
    });
    assert_eq!(code.expect("event loop result succeeds"), 0);
    assert_eq!(left, 0);
    drop(tx);
}

#[test]
fn a_rebound_new_session_answers_its_new_key() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    lp.app
        .attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    let mut user = serde_json::Map::new();
    user.insert("new_session".to_owned(), serde_json::json!("ctrl+t"));
    lp.app.set_keys(crate::KeysSetup { user });
    let (_, rx) = mpsc::channel();
    // `0x0e` is Ctrl+N: with `new_session` rebound it does nothing.
    assert_eq!(
        (lp.step(Input::Bytes(vec![0x0e]), &rx)).expect("event loop result succeeds"),
        None
    );
    assert!(lp.app.session().is_some());
    // `0x14` is Ctrl+T: it goes home.
    assert_eq!(
        (lp.step(Input::Bytes(vec![0x14]), &rx)).expect("event loop result succeeds"),
        None
    );
    assert!(lp.app.session().is_none());
}

#[test]
fn the_hub_connection_starts_attaches_and_subscribes() {
    let (mut lp, attached) = new_loop(TestBackend::new(60, 12), None);
    let (ours, theirs) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    let reader = BufReader::new(theirs);
    // Enter before the hub connects: `start` goes out with `hub_hello`.
    feed(
        &mut lp,
        vec![
            Input::Bytes(b"hi\r".to_vec()),
            Input::Connected(ours, hello()),
        ],
    );
    let (reader, start) = command_past_reads(reader, "the start command");
    assert_eq!(start["command"], "start");
    assert_eq!(start["args"]["workspace"], "/w");
    assert!(start["args"].get("content").is_none());
    let accepted = contract::HubLine {
        kind: contract::HubEventKind::CommandAccepted,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({"command_id": start["id"], "result": {"session_id": "s_aaaaaaaaaaaaaaaa"}})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    };
    let seen = || attached.lock().map(|held| held.clone()).unwrap_or_default();
    // The attach is reported when `start` is accepted, once.
    feed(&mut lp, vec![Input::Hub(Line::Hub(accepted.clone()))]);
    assert_eq!(seen(), vec!["s_aaaaaaaaaaaaaaaa".to_owned()]);
    feed(&mut lp, vec![Input::Hub(Line::Hub(accepted))]);
    assert_eq!(seen(), vec!["s_aaaaaaaaaaaaaaaa".to_owned()]);
    let wait = Deadline::after(DEADLINE);
    let (reader, subscribe) = command_past_reads_by(reader, "the subscribe command", wait);
    assert_eq!(subscribe["command"], "subscribe");
    assert_eq!(subscribe["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(subscribe["args"]["level"], "full");
    let (reader, asked) = command_past_reads_by(reader, "the commands command", wait);
    assert_eq!(asked["command"], "commands");
    let (_, prompt) = command_past_reads_by(reader, "the first prompt", wait);
    assert_eq!(prompt["command"], "prompt");
    assert_eq!(prompt["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(prompt["args"]["content"][0]["text"], "hi");
}

#[test]
fn connect_failure_and_disconnect_are_notices() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    feed(&mut lp, vec![Input::ConnectFailed("refused".to_owned())]);
    assert_eq!(lp.app.notice(), Some("Could not reach the hub: refused"));
    let (ours, _theirs) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    feed(
        &mut lp,
        vec![Input::Connected(ours, hello()), Input::Disconnected],
    );
    assert_eq!(lp.app.notice(), Some("Connection lost."));
    assert!(!lp.hub.has_stream());
}

/// A clone of `ours`, as the hub reader thread holds one, that waits
/// at most [`DEADLINE`] per read.
fn reader_of(ours: &UnixStream) -> UnixStream {
    let reader = ours
        .try_clone()
        .unwrap_or_else(|err| panic!("clone: {err}"));
    reader
        .set_read_timeout(Some(DEADLINE))
        .unwrap_or_else(|err| panic!("timeout: {err}"));
    reader
}

/// Whether `reader` sees the end at once: its stream was shut down for
/// reading. A stream still open waits out [`DEADLINE`] and fails.
fn sees_the_end(mut reader: UnixStream, what: &str) {
    let mut byte = [0u8; 1];
    match reader.read(&mut byte) {
        Ok(0) => {}
        Ok(_) => panic!("{what}: a byte instead of the end"),
        Err(err) => panic!("waited {DEADLINE:?} for {what}: {err}"),
    }
}

#[test]
fn a_failed_write_hangs_up_and_returns_the_draft() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    // The hub end stays open: only the write side fails, so the reader
    // ends only if the loop shuts its stream down.
    let (ours, _theirs) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    let reader = reader_of(&ours);
    ours.shutdown(std::net::Shutdown::Write)
        .unwrap_or_else(|err| panic!("shutdown: {err}"));
    // Enter before the hub connects: the `start` goes out with the
    // hello's reads, and the write that fails hangs the stream up.
    feed(
        &mut lp,
        vec![
            Input::Bytes(b"hi\r".to_vec()),
            Input::Connected(ours, hello()),
        ],
    );
    assert!(!lp.hub.has_stream());
    sees_the_end(reader, "the reader to see the hang-up");
    assert_eq!(lp.app.notice(), Some("Connection lost."));
    assert_eq!(lp.app.input().expand(), "hi");
    assert_eq!(lp.app.draft(), "hi");
    // Enter on a lost connection keeps the draft.
    feed(
        &mut lp,
        vec![Input::Bytes(b"\r".to_vec()), Input::Disconnected],
    );
    assert_eq!(lp.app.draft(), "hi");
}

#[test]
fn a_schema_mismatch_says_so_and_hangs_up() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    let (ours, _theirs) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    let reader = reader_of(&ours);
    let mut newer = hello();
    newer.schema_version = contract::SCHEMA_VERSION + 1;
    feed(&mut lp, vec![Input::Connected(ours, newer)]);
    assert!(!lp.hub.has_stream());
    sees_the_end(reader, "the reader to see the hang-up");
    // The reader's end arrives next; the version notice stays.
    feed(&mut lp, vec![Input::Disconnected]);
    assert!(
        lp.app
            .notice()
            .is_some_and(|notice| notice.contains("schema version"))
    );
}

#[test]
fn restore_puts_back_what_setup_changed() {
    let pair = open();
    let start = "\x1b[?1049h\x1b[22;2t\x1b[?2004h\x1b[?1000h\x1b[?1002h\x1b[?1006h\x1b[?1004h\x1b[?1003h\x1b]11;?\x1b\\\x1b[?2031h\x1b[?996n\x1b[?u\x1b[>0q\x1b[c\x1b_Gi=31,a=q,s=1,v=1,f=24,m=0;AAAA\x1b\\";
    let end = "\x1b[<u\x1b[?2004l\x1b[?1003l\x1b[?1006l\x1b[?1002l\x1b[?1000l\x1b[?1004l\x1b[?2031l\x1b]22;default\x1b\\\x1b[23;2t\x1b[?1049l\x1b[?25h";
    let frames = watch(&pair.main, vec![start.as_bytes(), end.as_bytes()]);
    crate::term::setup(&pair.slave, true).unwrap_or_else(|err| panic!("setup: {err}"));
    assert_eq!(
        watched(&frames, "the start bytes", &Deadline::after(DEADLINE)),
        start.as_bytes()
    );
    crate::restore();
    assert_eq!(
        watched(&frames, "the restore bytes", &Deadline::after(DEADLINE)),
        end.as_bytes()
    );
    assert!(is_cooked(
        &rustix::termios::tcgetattr(&pair.slave).unwrap_or_else(|err| panic!("attr: {err}"))
    ));
}

#[test]
fn resize_redraws_at_the_new_size() {
    let pair = open();
    // The test never reads the pty: the watcher drains it to end of file.
    let _frames = watch(&pair.main, Vec::new());
    rustix::termios::tcsetwinsize(
        &pair.slave,
        rustix::termios::Winsize {
            ws_col: 40,
            ws_row: 10,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .unwrap_or_else(|err| panic!("winsize: {err}"));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), Some(pair.slave));
    lp.app
        .attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    feed(&mut lp, vec![Input::Bytes(b"hi".to_vec()), Input::Resize]);
    // The input line draws one row above the new last row, under its top
    // edge; the test backend keeps its 60x12 buffer, cleared by the
    // resize.
    let shown = crate::view::text(lp.screen.backend().buffer());
    let rows: Vec<&str> = shown.lines().collect();
    // The first column is the grip's.
    assert_eq!(rows.get(6).copied(), Some("⋮▌ › hi"), "{rows:?}");
    assert!(
        rows.get(9)
            .is_some_and(|row| row.chars().skip(1).all(|ch| ch == '▀')),
        "{rows:?}"
    );
    assert!(rows.iter().skip(10).all(|row| row.is_empty()));
}

#[test]
fn run_quits_on_double_ctrl_c_with_the_reader_blocked() {
    let mut pair = open();
    let before =
        rustix::termios::tcgetattr(&pair.slave).unwrap_or_else(|err| panic!("attr: {err}"));
    let slave = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let clock = fakes::clock::FakeClock::new();
    let (hub, _held) =
        std::os::unix::net::UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    let hello = contract::HubLine {
        kind: contract::HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: Default::default(),
    };
    // The watcher starts before `run`, and is the only reader from the
    // first frame to end of file.
    let frames = watch(
        &pair.main,
        vec![b"shortcuts", b"Press", b"Ctrl+C", b"again to", RESTORE],
    );
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("lib-run".to_owned())
        .spawn(move || {
            let code = super::run(
                slave,
                launch(),
                once(hub, hello),
                Box::new(|_| {}),
                clock,
                crate::timing::info_diag(),
                None,
            )
            .unwrap_or_else(|error| panic!("run: {error}"));
            match done.send(code) {
                Ok(()) | Err(_) => {}
            }
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    // On home the input line is not on the last row: the first frame is
    // read through the placeholder, whose letters are written together.
    // The start bytes are checked inside the first marker's chunk.
    let first = watched(&frames, "the first frame", &Deadline::after(DEADLINE));
    assert!(
        first.starts_with(START),
        "the first chunk starts with the start bytes: {first:?}"
    );
    // The slave is in raw mode while running.
    let raw = rustix::termios::tcgetattr(&pair.slave).unwrap_or_else(|err| panic!("attr: {err}"));
    assert!(is_cooked(&before));
    assert!(!is_cooked(&raw));
    // "Reader blocked" means the terminal's input thread: the test writes only two 0x03 bytes, and the return wait below bounds the block. The watcher keeps draining the output, so the test's own reader adds no second block.
    // The first press must visibly arm first: waiting for its hint proves the
    // reader delivered a byte and the loop drew again.
    pair.main
        .write_all(&[0x03])
        .unwrap_or_else(|err| panic!("write: {err}"));
    pair.main
        .flush()
        .unwrap_or_else(|err| panic!("flush: {err}"));
    // The armed frame foots the quit hint, which no earlier frame
    // holds. Its fragments are watched in order: the incremental
    // redraw splits the hint around the cells the unarmed foot already
    // holds, so the whole hint never arrives in one run, but every
    // fragment does.
    let wait = Deadline::after(DEADLINE);
    watched(&frames, "the armed quit hint's Press", &wait);
    watched(&frames, "the armed quit hint's Ctrl+C", &wait);
    watched(&frames, "the armed quit hint's again to", &wait);
    pair.main
        .write_all(&[0x03])
        .unwrap_or_else(|err| panic!("write: {err}"));
    pair.main
        .flush()
        .unwrap_or_else(|err| panic!("flush: {err}"));
    let code = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for run to return: {err}"));
    assert_eq!(code, 0);
    let after = rustix::termios::tcgetattr(&pair.slave).unwrap_or_else(|err| panic!("attr: {err}"));
    assert!(is_cooked(&after));
    // After the last frame the output holds the restore bytes.
    let tail = watched(&frames, "the restore bytes", &Deadline::after(DEADLINE));
    assert_eq!(
        tail.get(tail.len().saturating_sub(RESTORE.len())..),
        Some(RESTORE)
    );
}

#[test]
fn run_shows_a_failed_connect_and_still_quits_restored() {
    let mut pair = open();
    let slave = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    // The watcher starts before `run`, and is the only reader from the
    // first frame to end of file.
    let frames = watch(&pair.main, vec![b"refused" as &[u8], b"mark" as &[u8]]);
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("lib-run".to_owned())
        .spawn(move || {
            let code = super::run(
                slave,
                launch(),
                Box::new(|| Err(io::Error::other("refused"))),
                Box::new(|_| {}),
                fakes::clock::FakeClock::new(),
                crate::timing::info_diag(),
                None,
            )
            .unwrap_or_else(|error| panic!("run: {error}"));
            done.send(code).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    // Unchanged cells are skipped, spaces included, so one word is matched.
    // The start bytes are checked inside the first marker's chunk.
    let notice = watched(&frames, "the connect notice", &Deadline::after(DEADLINE));
    assert!(
        notice.starts_with(START),
        "the first chunk starts with the start bytes: {notice:?}"
    );
    pair.main
        .write_all(&[0x03, 0x03])
        .unwrap_or_else(|err| panic!("write: {err}"));
    let code = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for run to return: {err}"));
    assert_eq!(code, 0);
    assert!(is_cooked(
        &rustix::termios::tcgetattr(&pair.slave).unwrap_or_else(|err| panic!("attr: {err}"))
    ));
    // The screen's drop shows the cursor inside a closed synchronized
    // block after the restore; a second restore then writes nothing, so
    // the next bytes are the test's own.
    crate::restore();
    (&pair.slave)
        .write_all(b"mark")
        .unwrap_or_else(|err| panic!("write: {err}"));
    let tail = watched(&frames, "the mark", &Deadline::after(DEADLINE));
    let dropped: &[u8] = b"\x1b[?2026h\x1b[?25h\x1b[?2026l";
    let expected = [RESTORE, dropped, b"mark".as_slice()].concat();
    assert_eq!(
        tail.get(tail.len().saturating_sub(expected.len())..),
        Some(expected.as_slice())
    );
}

#[test]
fn run_redraws_on_sigwinch_at_the_new_size() {
    let mut pair = open();
    let slave = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    // The first synchronized frame is the readiness signal before resizing.
    // Afterward, the 40-column footer starts on row 10 and ends with `quit`.
    let frame_end: &'static [u8] = b"\x1b[?2026l";
    let foot_marker: &'static [u8] = b"\x1b[10;1H";
    let footer_marker: &'static [u8] = b"quit";
    let frames = watch(&pair.main, vec![frame_end, foot_marker, footer_marker]);
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("lib-run".to_owned())
        .spawn(move || {
            let code = super::run(
                slave,
                launch(),
                Box::new(|| Err(io::Error::other("refused"))),
                Box::new(|_| {}),
                fakes::clock::FakeClock::new(),
                crate::timing::info_diag(),
                None,
            )
            .unwrap_or_else(|error| panic!("run: {error}"));
            done.send(code).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    // The first complete frame lets the terminal catch the resize signal.
    let first_frame = watched(
        &frames,
        "the first synchronized frame",
        &Deadline::after(DEADLINE),
    );
    assert!(
        first_frame.starts_with(START),
        "the first frame starts with the start bytes: {first_frame:?}"
    );
    rustix::termios::tcsetwinsize(
        &pair.slave,
        rustix::termios::Winsize {
            ws_col: 40,
            ws_row: 10,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .unwrap_or_else(|err| panic!("winsize: {err}"));
    // Each test runs in its own process, so the signal reaches only this
    // test's `run`.
    signal_hook::low_level::raise(signal_hook::consts::SIGWINCH)
        .unwrap_or_else(|err| panic!("raise: {err}"));
    // The resized footer starts on row 10 after SIGWINCH.
    let wait = Deadline::after(DEADLINE);
    let _row_move = watched(&frames, "the ruled footer's row-10 cursor move", &wait);
    let footer = watched(&frames, "the 40-column footer", &wait);
    assert!(
        footer
            .windows(b"Enter".len())
            .any(|bytes| bytes == b"Enter")
            && footer.windows(b"F1".len()).any(|bytes| bytes == b"F1")
            && footer
                .windows(b"Ctrl+C".len())
                .any(|bytes| bytes == b"Ctrl+C"),
        "the 40-column footer shows its key hints after the row-10 move: {footer:?}"
    );
    pair.main
        .write_all(&[0x03, 0x03])
        .unwrap_or_else(|err| panic!("write: {err}"));
    let code = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for run to return: {err}"));
    assert_eq!(code, 0);
}

#[test]
fn run_returns_one_when_the_tty_cannot_be_set_up() {
    // `/dev/null` is no terminal: `term::setup` fails before any frame,
    // so `run` returns its setup error without reading the hub or drawing.
    // The thread plus [`DEADLINE`] keeps a regression hanging the suite into
    // a failure instead.
    let tty = File::open("/dev/null").unwrap_or_else(|err| panic!("open /dev/null: {err}"));
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("lib-run".to_owned())
        .spawn(move || {
            let result = super::run(
                tty,
                launch(),
                Box::new(|| Err(io::Error::other("unused"))),
                Box::new(|_| {}),
                fakes::clock::FakeClock::new(),
                crate::timing::info_diag(),
                None,
            );
            done.send(result).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    let result = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for run to return: {err}"));
    let error = result.unwrap_err();
    assert!(
        error.to_string().contains("terminal") && !error.to_string().contains("could not continue"),
        "the returned error keeps the setup cause: {error}"
    );
}

#[test]
fn failed_reader_start_returns_io_failed() {
    let pair = open();
    let slave = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    // The watcher drains what the first frame writes, so no write blocks.
    let title = watch(&pair.main, vec![b"\x1b]2;fiber\x07" as &[u8]]);
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("lib-run".to_owned())
        .spawn(move || {
            let result = super::run_with(
                slave,
                launch(),
                Box::new(|| Err(io::Error::other("refused"))),
                Box::new(|_| {}),
                fakes::clock::FakeClock::new(),
                |tty, tx| {
                    super::Reader::spawn_with(
                        tty,
                        tx,
                        |_| Err(io::Error::other("no reader")),
                        io::pipe,
                        |builder, body| builder.spawn(body),
                    )
                },
                |builder, body| builder.spawn(body),
                crate::timing::info_diag(),
                None,
            );
            done.send(result).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    let result = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for run to return: {err}"));
    let error = result.unwrap_err();
    assert_eq!(error.code(), contract::ErrorCode::IoFailed);
    assert!(
        error.to_string().starts_with("terminal:"),
        "the message names the terminal: {:?}",
        error.to_string()
    );
    // The title was written before the reader failed to start.
    Deadline::after(DEADLINE)
        .recv(&title)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the title: {err}"));
    // The failure return restores the terminal: the slave is cooked again.
    assert!(is_cooked(
        &rustix::termios::tcgetattr(&pair.slave).unwrap_or_else(|err| panic!("attr: {err}"))
    ));
}

#[test]
fn failed_tick_start_returns_io_failed() {
    let pair = open();
    let slave = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    // The watcher drains what the first frame writes, so no write blocks.
    let title = watch(&pair.main, vec![b"\x1b]2;fiber\x07" as &[u8]]);
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("lib-run".to_owned())
        .spawn(move || {
            let result = super::run_with(
                slave,
                launch(),
                Box::new(|| Err(io::Error::other("refused"))),
                Box::new(|_| {}),
                fakes::clock::FakeClock::new(),
                super::Reader::spawn,
                |_, _| Err(io::Error::other("no thread")),
                crate::timing::info_diag(),
                None,
            );
            done.send(result).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    let result = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for run to return: {err}"));
    let error = result.unwrap_err();
    assert_eq!(error.code(), contract::ErrorCode::IoFailed);
    assert_eq!(
        error.to_string(),
        "terminal: could not start the terminal's timer: no thread"
    );
    // The title was written before the timer failed to start.
    Deadline::after(DEADLINE)
        .recv(&title)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the title: {err}"));
    // The failure return restores the terminal: the slave is cooked again.
    assert!(is_cooked(
        &rustix::termios::tcgetattr(&pair.slave).unwrap_or_else(|err| panic!("attr: {err}"))
    ));
}

/// A review request offering the rule `npm test`, as the hub relays it.
pub(super) fn offering(request: &str) -> Input {
    let payload = serde_json::json!({
        "request_id": request, "effects": ["executes"], "reversible": true, "step": "review",
        "rule": {"subject": "npm test --watch", "prefix": "npm test"},
    });
    Input::Hub(Line::Session({
        crate::app::testkit::envelope_with_metadata(
            contract::events::EventKind::PermissionRequested,
            contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
            0,
            None,
            Some(contract::ActionId(format!("a_{request}"))),
            None,
            payload.as_object().cloned().unwrap_or_default(),
        )
    }))
}

fn one_question(payload: serde_json::Value) -> Input {
    Input::Hub(Line::Session({
        crate::app::testkit::envelope_with_metadata(
            contract::events::EventKind::InteractionRequested,
            contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
            0,
            None,
            None,
            None,
            payload.as_object().cloned().unwrap_or_default(),
        )
    }))
}

/// Feeds each of `keys` as its own read, 500 ms apart, so each Enter
/// answers its own request (`docs/tui.md`, "Approvals and questions").
#[track_caller]
fn feed_apart<const N: usize>(lp: &mut Loop<TestBackend>, keys: [&[u8]; N]) {
    let clock = fakes::clock::FakeClock::new();
    lp.clock = clock.clone();
    for bytes in keys {
        feed(lp, vec![Input::Bytes(bytes.to_vec())]);
        #[allow(
            clippy::disallowed_methods,
            reason = "no code under test waits on the clock (ruling 6179406086)"
        )]
        clock.advance(Duration::from_millis(500));
    }
}

#[test]
fn each_approval_choice_goes_to_the_hub_as_a_reply() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    let (ours, theirs) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    let reader = BufReader::new(theirs);
    feed(
        &mut lp,
        vec![
            Input::Connected(ours, hello()),
            Input::Bytes(b"hi\r".to_vec()),
        ],
    );
    let (reader, start) = command_past_reads(reader, "the start command");
    let accepted = contract::HubLine {
        kind: contract::HubEventKind::CommandAccepted,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({"command_id": start["id"], "result": {"session_id": "s_aaaaaaaaaaaaaaaa"}})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    };
    feed(&mut lp, vec![Input::Hub(Line::Hub(accepted))]);
    let wait = Deadline::after(DEADLINE);
    let (reader, _) = command_past_reads_by(reader, "the subscribe command", wait);
    let (reader, asked) = command_past_reads_by(reader, "the commands command", wait);
    assert_eq!(asked["command"], "commands");
    let (mut reader, _) = command_past_reads_by(reader, "the first prompt", wait);
    feed(
        &mut lp,
        ["r_1", "r_2", "r_3", "r_4"]
            .map(offering)
            .into_iter()
            .collect(),
    );
    // Allow once; for this session; in this project; deny with feedback.
    let keys: [&[u8]; 4] = [b"\r", b"\x1b[B\r", b"\x1b[B\x1b[B\r", b"no\r"];
    feed_apart(&mut lp, keys);
    let remember = |scope: &str| serde_json::json!({"scope": scope, "prefix": "npm test"});
    let expected = [
        serde_json::json!({"request_id": "r_1", "decision": "allow"}),
        serde_json::json!({"request_id": "r_2", "decision": "allow", "remember": remember("session")}),
        serde_json::json!({"request_id": "r_3", "decision": "allow", "remember": remember("project")}),
        serde_json::json!({"request_id": "r_4", "decision": "deny", "feedback": "no"}),
    ];
    let wait = Deadline::after(DEADLINE);
    for args in expected {
        let (next, reply) = command_past_reads_by(reader, "a reply", wait);
        reader = next;
        assert_eq!(reply["command"], "reply");
        assert_eq!(reply["session_id"], "s_aaaaaaaaaaaaaaaa");
        assert_eq!(reply["args"], args);
    }
    assert!(lp.app.panel().is_none());
}

#[track_caller]
fn connected_loop() -> (Loop<TestBackend>, BufReader<UnixStream>) {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    let (ours, theirs) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    let reader = BufReader::new(theirs);
    feed(
        &mut lp,
        vec![
            Input::Connected(ours, hello()),
            Input::Bytes(b"hi\r".to_vec()),
        ],
    );
    let (reader, start) = command_past_reads(reader, "the start command");
    let accepted = contract::HubLine {
        kind: contract::HubEventKind::CommandAccepted,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({"command_id": start["id"],
            "result": {"session_id": "s_aaaaaaaaaaaaaaaa"}})
        .as_object()
        .cloned()
        .unwrap_or_default(),
    };
    feed(&mut lp, vec![Input::Hub(Line::Hub(accepted))]);
    let wait = Deadline::after(DEADLINE);
    let (reader, _) = command_past_reads_by(reader, "the subscribe command", wait);
    let (reader, commands) = command_past_reads_by(reader, "the commands command", wait);
    assert_eq!(commands["command"], "commands");
    let (reader, prompt) = command_past_reads_by(reader, "the first prompt", wait);
    assert_eq!(prompt["command"], "prompt");
    (lp, reader)
}

#[test]
fn each_one_question_kind_goes_to_the_hub_as_a_reply() {
    let (mut lp, mut reader) = connected_loop();
    feed(
        &mut lp,
        vec![
            one_question(serde_json::json!({"request_id": "r_c", "kind": "confirm",
                "prompt": "Continue?"})),
            one_question(serde_json::json!({"request_id": "r_s", "kind": "select",
                "prompt": "Pick one?", "options": [{"label": "a"}, {"label": "b"}]})),
            one_question(
                serde_json::json!({"request_id": "r_m", "kind": "multi_select",
                "prompt": "Pick some?", "options": [{"label": "a"}, {"label": "b"},
                    {"label": "c"}]}),
            ),
            one_question(
                serde_json::json!({"request_id": "r_t", "kind": "text_input",
                "prompt": "What?"}),
            ),
        ],
    );
    feed_apart(
        &mut lp,
        [
            b"\r".as_slice(),
            b"\x1b[B\r".as_slice(),
            b" \x1b[B\x1b[B \r".as_slice(),
            b"hi\r".as_slice(),
        ],
    );
    let expected = [
        serde_json::json!({"request_id": "r_c", "confirmed": true}),
        serde_json::json!({"request_id": "r_s", "labels": ["b"]}),
        serde_json::json!({"request_id": "r_m", "labels": ["a", "c"]}),
        serde_json::json!({"request_id": "r_t", "text": "hi"}),
    ];
    let wait = Deadline::after(DEADLINE);
    for args in expected {
        let (next, reply) = command_past_reads_by(reader, "a one-question reply", wait);
        reader = next;
        assert_eq!(reply["command"], "reply");
        assert_eq!(reply["session_id"], "s_aaaaaaaaaaaaaaaa");
        assert_eq!(reply["args"], args);
    }
    assert!(lp.app.panel().is_none());
}

#[test]
fn esc_on_each_one_question_kind_declines_to_the_hub() {
    let (mut lp, mut reader) = connected_loop();
    feed(
        &mut lp,
        vec![
            one_question(serde_json::json!({"request_id": "r_c", "kind": "confirm",
                "prompt": "Continue?"})),
            one_question(serde_json::json!({"request_id": "r_s", "kind": "select",
                "prompt": "Pick one?", "options": [{"label": "a"}, {"label": "b"}]})),
            one_question(
                serde_json::json!({"request_id": "r_m", "kind": "multi_select",
                "prompt": "Pick some?", "options": [{"label": "a"}, {"label": "b"},
                    {"label": "c"}]}),
            ),
            one_question(
                serde_json::json!({"request_id": "r_t", "kind": "text_input",
                "prompt": "What?"}),
            ),
        ],
    );
    feed(
        &mut lp,
        (0..4).map(|_| Input::Bytes(b"\x1b".to_vec())).collect(),
    );
    let wait = Deadline::after(DEADLINE);
    for request_id in ["r_c", "r_s", "r_m", "r_t"] {
        let (next, reply) = command_past_reads_by(reader, "a declined one-question reply", wait);
        reader = next;
        assert_eq!(reply["command"], "reply");
        assert_eq!(reply["session_id"], "s_aaaaaaaaaaaaaaaa");
        assert_eq!(
            reply["args"],
            serde_json::json!({"request_id": request_id,
            "declined": true})
        );
    }
    assert!(lp.app.panel().is_none());
}

/// The hub accepting command `id` from `s_aaaaaaaaaaaaaaaa`.
fn session_accepted(id: &serde_json::Value) -> Input {
    Input::Hub(Line::Session({
        crate::app::testkit::envelope_with_metadata(
            contract::events::EventKind::CommandAccepted,
            contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
            0,
            None,
            None,
            None,
            serde_json::json!({"command_id": id})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        )
    }))
}

/// The two-question form `r_c`, plus `extra` keys.
fn form_with(extra: &serde_json::Value) -> serde_json::Value {
    let mut payload = serde_json::json!({"request_id": "r_c", "kind": "form",
        "fields": [
            {"header": "Base", "question": "Which branch?", "options": [
                {"label": "main"}, {"label": "dev"}]},
            {"header": "Name", "question": "What name?"}]});
    merge(&mut payload, extra);
    payload
}

/// The `confirm` `r_c`, plus `extra` keys.
fn confirm_with(extra: &serde_json::Value) -> serde_json::Value {
    let mut payload = serde_json::json!({"request_id": "r_c", "kind": "confirm",
        "prompt": "Continue?"});
    merge(&mut payload, extra);
    payload
}

/// Adds the keys of `extra` to `payload`.
fn merge(payload: &mut serde_json::Value, extra: &serde_json::Value) {
    if let (Some(map), Some(more)) = (payload.as_object_mut(), extra.as_object()) {
        map.extend(more.clone());
    }
}

/// Esc on a `confirm`, and Esc and Esc from the Submit tab on a form,
/// each with `extra` keys: the request and the bytes that decline it. The
/// Submit tab's Chat button declines on click, covered in the panel's
/// own tests: no keyboard cursor lands on it.
fn declines(extra: &serde_json::Value) -> Vec<(serde_json::Value, Vec<u8>)> {
    vec![
        (confirm_with(extra), b"\x1b".to_vec()),
        (form_with(extra), b"\x1b".to_vec()),
        (form_with(extra), b"\x09\x09\x1b".to_vec()),
    ]
}

/// Declining `payload` with `keys`, with a turn running or not: the
/// declined reply, its accept, then a prompt typed after it. The command
/// that follows the reply on the hub's socket.
#[track_caller]
fn command_after_decline(
    running: bool,
    payload: serde_json::Value,
    keys: &[u8],
) -> serde_json::Value {
    let (mut lp, mut reader) = connected_loop();
    if running {
        feed(
            &mut lp,
            vec![Input::Hub(Line::Session({
                crate::app::testkit::envelope_with_metadata(
                    contract::events::EventKind::TurnStarted,
                    contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
                    0,
                    None,
                    None,
                    None,
                    serde_json::json!({"input": [{"type": "message",
                        "source": "driver",
                        "content": [{"type": "text", "text": "go"}]}]})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                )
            }))],
        );
        // The turn asks `commands` again: answer with no rows so the
        // decline's reply stays next on the socket.
        let (next, asked) = command_past_reads(reader, "the turn's commands");
        reader = next;
        assert_eq!(asked["command"], "commands");
        feed(
            &mut lp,
            vec![Input::Hub(Line::Session({
                crate::app::testkit::envelope_with_metadata(
                    contract::events::EventKind::CommandAccepted,
                    contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
                    0,
                    None,
                    None,
                    None,
                    serde_json::json!({"command_id": asked["id"],
                        "result": {"commands": []}})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                )
            }))],
        );
    }
    feed(&mut lp, vec![one_question(payload)]);
    feed(&mut lp, vec![Input::Bytes(keys.to_vec())]);
    let (reader, reply) = command_past_reads(reader, "the declined reply");
    assert_eq!(reply["command"], "reply");
    assert_eq!(
        reply["args"],
        serde_json::json!({"request_id": "r_c", "declined": true})
    );
    feed(&mut lp, vec![session_accepted(&reply["id"])]);
    feed(&mut lp, vec![Input::Bytes(b"next\r".to_vec())]);
    let (_, after) = command_past_reads(reader, "the command after the decline");
    after
}

#[test]
fn a_decline_of_a_tool_calls_question_is_followed_by_a_cancel() {
    let extra = serde_json::json!({"action_ids": ["a_1"]});
    for running in [false, true] {
        for (payload, keys) in declines(&extra) {
            let after = command_after_decline(running, payload, &keys);
            assert_eq!(after["command"], "cancel", "running {running}");
            assert_eq!(after["session_id"], "s_aaaaaaaaaaaaaaaa");
        }
    }
}

#[test]
fn a_decline_of_a_question_no_tool_call_raised_sends_no_cancel() {
    let extra = serde_json::json!({});
    for running in [false, true] {
        for (payload, keys) in declines(&extra) {
            let after = command_after_decline(running, payload, &keys);
            assert_ne!(after["command"], "cancel", "running {running}");
        }
    }
}

#[test]
fn the_screen_shows_the_cursor_at_the_draft() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    lp.app
        .attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    feed(&mut lp, vec![Input::Bytes(b"ab\x1b[D".to_vec())]);
    let backend = lp.screen.backend_mut();
    assert!(backend.cursor_visible());
    backend.assert_cursor_position((6, 8));
}

#[test]
fn a_cursor_move_alone_writes_and_a_still_frame_writes_nothing() {
    let sink = Sink::default();
    let (mut lp, _) = new_loop(CrosstermBackend::new(sink.clone()), None);
    feed(&mut lp, vec![Input::Bytes(b"ab".to_vec())]);
    let typed = sink.len();
    // ← changes no cell, only the cursor.
    feed(&mut lp, vec![Input::Bytes(b"\x1b[D".to_vec())]);
    let moved = sink.len();
    assert!(moved > typed);
    // ← at the start changes nothing: no byte.
    feed(&mut lp, vec![Input::Bytes(b"\x1b[D\x1b[D".to_vec())]);
    let start = sink.len();
    feed(&mut lp, vec![Input::Bytes(b"\x1b[D".to_vec())]);
    assert_eq!(sink.len(), start);
}

/// The next bytes the reader sends, with one deadline.
#[track_caller]
fn next_bytes(rx: &mpsc::Receiver<Input>, what: &str, wait: &Deadline) -> Vec<u8> {
    match wait.recv(rx) {
        Ok(Input::Bytes(bytes)) => bytes,
        Ok(_) => panic!("{what}: not bytes"),
        Err(err) => panic!("waited {DEADLINE:?} for {what}: {err}"),
    }
}

#[test]
fn hand_over_gives_the_terminal_and_its_input_to_the_program() {
    let mut pair = open();
    let start = "\x1b[?1049h\x1b[22;2t\x1b[?2004h\x1b[?1000h\x1b[?1002h\x1b[?1006h\x1b[?1004h\x1b[?1003h\x1b]11;?\x1b\\\x1b[?2031h\x1b[?996n\x1b[?u\x1b[>0q\x1b[c";
    let restore = "\x1b[<u\x1b[?2004l\x1b[?1003l\x1b[?1006l\x1b[?1002l\x1b[?1000l\x1b[?1004l\x1b[?2031l\x1b]22;default\x1b\\\x1b[23;2t\x1b[?1049l\x1b[?25h";
    let frames = watch(&pair.main, vec![restore.as_bytes(), b"ENDMARK" as &[u8]]);
    crate::term::setup(&pair.slave, true).unwrap_or_else(|err| panic!("setup: {err}"));
    let tty = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), Some(tty));
    let (tx, rx) = mpsc::channel();
    lp.reader = super::Reader::spawn(&pair.slave, tx)
        .unwrap_or_else(|error| panic!("the reader started: {error}"));
    lp.parser.set_kitty();
    let slave = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let mut main = pair
        .main
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    // The pause inside blocks: the loop runs on a thread, with a deadline.
    let (lp, code, seen) = fakes::within("the hand-over", Deadline::after(DEADLINE), move || {
        let mut seen = None;
        lp.write_title();
        let code = lp.hand_over(|| {
            let cooked =
                rustix::termios::tcgetattr(&slave).unwrap_or_else(|err| panic!("attr: {err}"));
            // A line typed now goes to the program, not to the paused reader.
            main.write_all(b"typed\n")
                .unwrap_or_else(|err| panic!("write: {err}"));
            // The program's read is bounded by the hand-over's own wait.
            let mut line = String::new();
            let read = BufReader::new(slave).read_line(&mut line);
            seen = Some((is_cooked(&cooked), read.map(|_| line).unwrap_or_default()));
            None
        });
        // The same title is written again after the program.
        lp.write_title();
        (lp, code, seen)
    });
    drop(lp);
    assert_eq!((code).expect("event loop result succeeds"), None);
    assert_eq!(seen, Some((true, "typed\n".to_owned())));
    assert!(!is_cooked(
        &rustix::termios::tcgetattr(&pair.slave).unwrap_or_else(|err| panic!("attr: {err}"))
    ));
    // The terminal was restored, then set up again with hover and kitty's
    // flags. The mark is written after the hand-over returns.
    (&pair.slave)
        .write_all(b"ENDMARK")
        .unwrap_or_else(|err| panic!("write: {err}"));
    let wait = Deadline::after(DEADLINE);
    let suspended = watched(&frames, "the restore bytes", &wait);
    assert!(
        suspended.starts_with(start.as_bytes()),
        "the restore chunk starts with the start bytes: {suspended:?}"
    );
    // In between, the cooked terminal echoed the program's line.
    let resumed = "typed\r\n\x1b[?1049h\x1b[22;2t\x1b[?2004h\x1b[?1000h\x1b[?1002h\x1b[?1006h\x1b[?1004h\x1b[?1003h\x1b[>1u\x1b]11;?\x1b\\\x1b[?2031h\x1b[?996n";
    let title = crate::osc::title("fiber");
    assert_eq!(
        watched(&frames, "the mark", &wait),
        [resumed.as_bytes(), title.as_slice(), b"ENDMARK".as_slice()].concat()
    );
    // The reader runs again.
    pair.main
        .write_all(b"k")
        .unwrap_or_else(|err| panic!("write: {err}"));
    assert_eq!(
        next_bytes(&rx, "a key after the program", &Deadline::after(DEADLINE)),
        b"k"
    );
    crate::term::restore();
}

#[test]
fn hand_over_that_cannot_take_the_terminal_back_quits_with_one() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    // The handover blocks on the reader's pause with no bound of its own.
    let (result, ran) = fakes::within("the hand-over", Deadline::after(DEADLINE), move || {
        let mut ran = false;
        let result = lp.hand_over(|| {
            ran = true;
            None
        });
        (result, ran)
    });
    let error = result.expect_err("a missing terminal setup prevents handover");
    assert_eq!(
        error.to_string(),
        "terminal: could not take the terminal back: the terminal was never set up"
    );
    assert!(ran);
}

#[test]
fn ctrl_c_or_ctrl_backslash_in_a_cooked_terminal_leaves_fiber_running() {
    // Each test runs in its own process, so the signals reach only this
    // test; uncaught, either would end it.
    super::catch_interrupts();
    signal_hook::low_level::raise(signal_hook::consts::SIGINT)
        .unwrap_or_else(|err| panic!("raise: {err}"));
    signal_hook::low_level::raise(signal_hook::consts::SIGQUIT)
        .unwrap_or_else(|err| panic!("raise: {err}"));
}

/// A fake editor and what keeps it in check.
struct FakeEditor {
    /// Holds the script.
    _dir: fakes::TempDir,
    /// The script's path: every editor process's command line names it.
    script: String,
    /// Kills any editor process left when the test ends or dies.
    _watchdog: fakes::Watchdog,
}

impl FakeEditor {
    /// Asserts no editor process is left.
    fn assert_gone(&self) {
        let left = fakes::matching(&self.script, fakes::MUST_SUCCEED_WITHIN / 2)
            .unwrap_or_else(|err| panic!("ps: {err}"));
        assert!(left.is_empty(), "editor processes left: {left:?}");
    }
}

/// A fake editor whose script is `body`, run as `/bin/sh <script>`, under a
/// watchdog matching its path; and an environment reader naming it as
/// `$EDITOR`.
fn fake_editor(body: &str) -> (FakeEditor, super::Var) {
    let dir = fakes::TempDir::new("editor");
    let script = dir.path().join("editor.sh");
    std::fs::write(&script, body).unwrap_or_else(|err| panic!("script: {err}"));
    let command = format!("/bin/sh {}", script.display());
    let script = script.display().to_string();
    let watchdog = fakes::Watchdog::matching(&script);
    (
        FakeEditor {
            _dir: dir,
            script,
            _watchdog: watchdog,
        },
        Box::new(move |name| (name == "EDITOR").then(|| command.clone())),
    )
}

/// Runs `lp` over `inputs` on a thread with one deadline: the exit code
/// and the draft.
#[track_caller]
fn feed_within(
    mut lp: Loop<TestBackend>,
    inputs: Vec<Input>,
) -> (Result<i32, super::ExitCause>, String) {
    fakes::within("the loop", Deadline::after(DEADLINE), move || {
        let (tx, rx) = mpsc::channel();
        for input in inputs {
            tx.send(input).unwrap_or_else(|err| panic!("send: {err}"));
        }
        drop(tx);
        let code = lp.run(&rx);
        (code, lp.app.draft())
    })
}

/// Opens `file` in the editor on a thread with one deadline: the loop
/// back, and the result.
#[track_caller]
fn open_file_within(
    mut lp: Loop<TestBackend>,
    file: crate::editor::OpenFile,
) -> (Loop<TestBackend>, Result<Option<i32>, super::ExitCause>) {
    fakes::within("the file editor", Deadline::after(DEADLINE), move || {
        let code = lp.open_file(file);
        (lp, code)
    })
}

#[test]
fn ctrl_g_puts_the_editors_text_in_the_draft_and_the_loop_reads_on() {
    let pair = open();
    // The watcher drains what the terminal is sent, so no write blocks.
    let _frames = watch(&pair.main, Vec::new());
    crate::term::setup(&pair.slave, true).unwrap_or_else(|err| panic!("setup: {err}"));
    let tty = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), Some(tty));
    let (editor, var) = fake_editor("printf 'edited' > \"$1\"\n");
    lp.var = var;
    let inputs = ["a", "\x07", "!"].map(|bytes| Input::Bytes(bytes.as_bytes().to_vec()));
    let (code, draft) = feed_within(lp, inputs.into());
    assert_eq!(code.expect("editor returns the terminal"), 0);
    assert_eq!(draft, "edited!");
    editor.assert_gone();
    crate::term::restore();
}

/// Each Ctrl+G on a paste token opens the editor and returns: the token
/// holds the editor's lines and no more, and the cursor is at the draft's
/// end, where the next key types.
#[test]
fn ctrl_g_on_a_paste_token_again_and_again_adds_no_line_and_ends_at_the_draft_end() {
    let pair = open();
    // The watcher drains what the terminal is sent, so no write blocks.
    let _frames = watch(&pair.main, Vec::new());
    crate::term::setup(&pair.slave, true).unwrap_or_else(|err| panic!("setup: {err}"));
    let tty = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), Some(tty));
    // The editor adds one line, ended as editors end a file.
    let (editor, var) = fake_editor("printf 'x\\n' >> \"$1\"\n");
    lp.var = var;
    let pasted = "l\n".repeat(11);
    let paste = format!("\x1b[200~{pasted}\x1b[201~");
    let left = "\x1b[D";
    // Type after the token, step back beside it, edit it, then type.
    let inputs = [
        paste.as_str(),
        "a",
        left,
        "\x07",
        "b",
        left,
        left,
        "\x07",
        "c",
    ]
    .map(|bytes| Input::Bytes(bytes.as_bytes().to_vec()));
    let (code, draft) = fakes::within("the loop", Deadline::after(DEADLINE), move || {
        let (tx, rx) = mpsc::channel();
        for input in inputs {
            tx.send(input).unwrap_or_else(|err| panic!("send: {err}"));
        }
        drop(tx);
        let code = lp.run(&rx);
        (code, lp.app.input().expand())
    });
    assert_eq!(code.expect("editor returns the terminal"), 0);
    assert_eq!(draft, format!("{pasted}x\nx\nabc"));
    editor.assert_gone();
    crate::term::restore();
}

/// A shutdown signal while the editor runs quits with 128 plus its
/// number: the blocked editor is acknowledged first, so the raise cannot
/// land before the wait is active. The handover takes the terminal back,
/// the draft is unchanged, and the live session keeps its resume line.
/// Each test runs in its own process, so the raise reaches only this test.
#[test]
fn a_shutdown_signal_while_the_editor_runs_quits_with_128_plus_it() {
    use signal_hook::consts::SIGTERM;
    let pair = open();
    // The watcher drains what the terminal is sent, so no write blocks.
    let _frames = watch(&pair.main, Vec::new());
    crate::term::setup(&pair.slave, true).unwrap_or_else(|err| panic!("setup: {err}"));
    let tty = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), Some(tty));
    lp.app.set_home(launch());
    // A blocking editor that acknowledges the block: `exec` makes the
    // sleep the process waited on, so the acknowledgement names the
    // editor pid itself.
    let dir = fakes::TempDir::new("editor");
    let ready = fakes::children::Ready::new(dir.path());
    let script = dir.path().join("editor.sh");
    std::fs::write(
        &script,
        format!("echo $$ > {}\nexec sleep 30\n", ready.path().display()),
    )
    .unwrap_or_else(|err| panic!("script: {err}"));
    let command = format!("exec /bin/sh {}", script.display());
    let script = script.display().to_string();
    let watchdog = fakes::Watchdog::matching(&script);
    lp.var = Box::new(move |name| (name == "EDITOR").then(|| command.clone()));
    let session = contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned());
    lp.app.attach(session.clone());
    let inputs = ["a", "\x07"].map(|bytes| Input::Bytes(bytes.as_bytes().to_vec()));
    // The loop blocks in the editor: it runs on a thread with one
    // deadline, and the raise below waits for the acknowledgement first.
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("lib-editor-signal".to_owned())
        .spawn(move || {
            let code = feed(&mut lp, inputs.into());
            match done.send((code, lp.app.draft(), lp.app.exit_lines())) {
                Ok(()) | Err(_) => {}
            }
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    let live = ready.wait(fakes::Deadline::after(DEADLINE));
    assert_eq!(
        live.len(),
        1,
        "the acknowledgement names the editor: {live:?}"
    );
    signal_hook::low_level::raise(SIGTERM).unwrap_or_else(|err| panic!("raise: {err}"));
    let (code, draft, lines) = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the loop to quit: {err}"));
    assert_eq!(code, 143);
    assert_eq!(draft, "a");
    assert_eq!(
        lines,
        [format!("{}  fiber resume {}", session.0, session.0)]
    );
    // The handover gave the terminal back suspended (cooked, primary
    // screen): the quit path resumes nothing, and the run's restore
    // keeps what suspend left. The acknowledged editor pid is gone.
    assert!(is_cooked(
        &rustix::termios::tcgetattr(&pair.slave).unwrap_or_else(|err| panic!("attr: {err}"))
    ));
    assert!(
        fakes::pids_exit(&live, fakes::Deadline::after(DEADLINE)),
        "the editor outlived the shutdown: {live:?}"
    );
    watchdog.stand_down(fakes::Deadline::after(DEADLINE));
    crate::term::restore();
}

/// A shutdown signal while a file editor runs quits with 128 plus its
/// number, as for the draft editor: the blocked file editor is
/// acknowledged first, so the raise cannot land before the wait is
/// active. Each test runs in its own process, so the raise reaches only
/// this test.
#[test]
fn a_shutdown_signal_while_a_file_editor_runs_quits_with_128_plus_it() {
    use signal_hook::consts::SIGTERM;
    let pair = open();
    // The watcher drains what the terminal is sent, so no write blocks.
    let _frames = watch(&pair.main, Vec::new());
    crate::term::setup(&pair.slave, true).unwrap_or_else(|err| panic!("setup: {err}"));
    let tty = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), Some(tty));
    // A blocking editor that acknowledges the block: `exec` makes the
    // sleep the process waited on, so the acknowledgement names the
    // editor pid itself.
    let dir = fakes::TempDir::new("editor");
    let ready = fakes::children::Ready::new(dir.path());
    let script = dir.path().join("editor.sh");
    std::fs::write(
        &script,
        format!("echo $$ > {}\nexec sleep 30\n", ready.path().display()),
    )
    .unwrap_or_else(|err| panic!("script: {err}"));
    let command = format!("exec /bin/sh {}", script.display());
    let script = script.display().to_string();
    let watchdog = fakes::Watchdog::matching(&script);
    lp.var = Box::new(move |name| (name == "EDITOR").then(|| command.clone()));
    let file = dir.path().join("config.json");
    // The file editor blocks the loop: it runs on a thread with one
    // deadline, and the raise below waits for the acknowledgement first.
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("lib-file-editor-signal".to_owned())
        .spawn(move || {
            match done.send(lp.open_file(crate::editor::OpenFile {
                path: file,
                line: None,
            })) {
                Ok(()) | Err(_) => {}
            }
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    let live = ready.wait(fakes::Deadline::after(DEADLINE));
    assert_eq!(
        live.len(),
        1,
        "the acknowledgement names the editor: {live:?}"
    );
    signal_hook::low_level::raise(SIGTERM).unwrap_or_else(|err| panic!("raise: {err}"));
    let code = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the file editor to quit: {err}"));
    assert_eq!((code).expect("event loop result succeeds"), Some(143));
    // As above: suspended, not resumed, and the acknowledged editor pid
    // is gone.
    assert!(is_cooked(
        &rustix::termios::tcgetattr(&pair.slave).unwrap_or_else(|err| panic!("attr: {err}"))
    ));
    assert!(
        fakes::pids_exit(&live, fakes::Deadline::after(DEADLINE)),
        "the editor outlived the shutdown: {live:?}"
    );
    watchdog.stand_down(fakes::Deadline::after(DEADLINE));
    crate::term::restore();
}

/// A clean file-editor return with no line rereads the open config view:
/// the no-line close stays on the config path. The instant editor needs
/// the terminal setup the handover suspends, as above. Each test runs in
/// its own process.
#[test]
fn a_clean_file_editor_return_without_a_line_rereads_the_config_view() {
    let pair = open();
    // The watcher drains what the terminal is sent, so no write blocks.
    let _frames = watch(&pair.main, Vec::new());
    crate::term::setup(&pair.slave, true).unwrap_or_else(|err| panic!("setup: {err}"));
    let tty = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), Some(tty));
    lp.var = Box::new(|name| (name == "EDITOR").then(|| ":".to_owned()));
    lp.app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        };
        test_value
    });
    let seam = std::sync::Arc::new(crate::configure_fake::Fake::new(vec![]));
    lp.app
        .set_configure(seam.clone() as std::sync::Arc<dyn crate::Configure>);
    let now = contract::clock::Clock::now(fakes::clock::FakeClock::new().as_ref());
    for ch in "/settings".chars() {
        lp.app.on_key(crate::keys::Key::Char(ch), now);
    }
    lp.app.on_key(crate::keys::Key::Enter, now);
    assert!(lp.app.config_view_open());
    let before = seam.reads().len();
    let (lp, code) = open_file_within(
        lp,
        crate::editor::OpenFile {
            path: PathBuf::from("/w/settings.json"),
            line: None,
        },
    );
    assert_eq!(code.expect("event loop result succeeds"), None);
    assert_eq!(lp.app.notices.newest(), None);
    assert_eq!(seam.reads().len(), before + 1);
    crate::term::restore();
}

/// A Changed-files editor return while offline marks the diff not
/// connected: the line close re-sends the diff request, whose offline
/// fold is the notice text, while the figures request sends nothing.
#[test]
fn a_changed_file_return_while_offline_marks_the_diff_not_connected() {
    let pair = open();
    // The watcher drains what the terminal is sent, so no write blocks.
    let _frames = watch(&pair.main, Vec::new());
    crate::term::setup(&pair.slave, true).unwrap_or_else(|err| panic!("setup: {err}"));
    let tty = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), Some(tty));
    lp.var = Box::new(|name| (name == "EDITOR").then(|| ":".to_owned()));
    lp.app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        };
        test_value.panel_cards = vec!["changed_files".to_owned()];
        test_value
    });
    lp.app
        .attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    lp.app.on_line(crate::app::testkit::session_line(
        "s_aaaaaaaaaaaaaaaa",
        "tool_call_completed",
        serde_json::json!({"status": "completed", "content": [],
            "changes": [{"path": "src/file-0.rs", "added": 1, "removed": 0}]}),
        Some("a_1"),
    ));
    assert_eq!(
        lp.app
            .open_session_view(crate::app::SessionView::ChangedFiles),
        crate::app::Effect::None
    );
    assert!(lp.app.session_view_open());
    let (lp, code) = open_file_within(
        lp,
        crate::editor::OpenFile {
            path: PathBuf::from("/w/src/file-0.rs"),
            line: Some(1),
        },
    );
    assert_eq!(code.expect("event loop result succeeds"), None);
    assert_eq!(lp.app.notices.newest(), None);
    let frame = lp.app.session_view_screen(0).expect("changed-files frame");
    let text: String = frame
        .rows
        .iter()
        .flat_map(|row| row.iter().map(|cell| cell.0.as_str()))
        .collect();
    assert!(text.contains("Not connected."), "{text:?}");
    crate::term::restore();
}

/// A remote Changed files editor return stores the temporary copy
/// through the close path: the scripted hub answers the fetch and the
/// write, the write carries the edited text with the fetched version,
/// and no notice shows.
#[test]
fn a_remote_changed_file_return_stores_the_copy_through_the_close_path() {
    let pair = open();
    let _frames = watch(&pair.main, Vec::new());
    crate::term::setup(&pair.slave, true).unwrap_or_else(|err| panic!("setup: {err}"));
    let tty = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), Some(tty));
    lp.var = Box::new(|name| (name == "EDITOR").then(|| ":".to_owned()));
    lp.app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Remote {
            hub: "box".to_owned(),
        };
        test_value.panel_cards = vec!["changed_files".to_owned()];
        test_value
    });
    lp.app
        .attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    lp.app.on_line(crate::app::testkit::session_line(
        "s_aaaaaaaaaaaaaaaa",
        "session_status",
        serde_json::json!({
            "name": "work", "workspace": "/w", "project": "-w", "state": "idle",
            "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2}, "cost": 0.0, "subscription_cost": 0.0},
            "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
        }),
        Some("a_1"),
    ));
    let router = crate::remote::Router::new();
    let seam: std::sync::Arc<dyn crate::Configure> =
        std::sync::Arc::new(crate::configure_fake::Fake::new(Vec::new()));
    lp.app
        .set_remote(std::sync::Arc::new(crate::remote::Remote::new(
            seam,
            "/client".into(),
            std::sync::Arc::clone(&router),
        )));
    let (client, hub) = UnixStream::pair().unwrap();
    router.attach(client);
    hub.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap_or_else(|err| panic!("read timeout: {err}"));
    let mut asked = std::io::BufReader::new(hub);
    lp.app.on_line(crate::app::testkit::session_line(
        "s_aaaaaaaaaaaaaaaa",
        "tool_call_completed",
        serde_json::json!({"status": "completed", "content": [],
            "changes": [{"path": "src/file-0.rs", "added": 1, "removed": 0}]}),
        Some("a_1"),
    ));
    drop(
        lp.app
            .open_session_view(crate::app::SessionView::ChangedFiles),
    );
    assert!(lp.app.session_view_open());
    // Ctrl+G fetches the hub file on a thread; the script answers the
    // read, and the pressed effect opens the temporary copy.
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let mut lp = lp;
        let effect = lp
            .app
            .on_key(crate::keys::Key::CtrlG, crate::app::testkit::now());
        tx.send((effect, lp)).unwrap_or(());
    });
    let mut line = String::new();
    asked
        .read_line(&mut line)
        .unwrap_or_else(|err| panic!("the workspace read: {err}"));
    let read: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(read["command"], "read_workspace_file");
    let accepted = serde_json::json!({"kind":"command_accepted","ts":1,"schema_version":1,
        "payload":{"command_id":read["id"],"result":{"text":"hub text\n","version":"v9"}}});
    assert!(router.route(&crate::link::Line::Hub(
        serde_json::from_value(accepted).unwrap()
    )));
    let (effect, mut lp) =
        Deadline::after(Duration::from_secs(10)).recv_or_fail(&rx, "the Ctrl+G return");
    handle.join().unwrap();
    let crate::app::Effect::OpenFile(opened) = effect else {
        panic!("Ctrl+G opens the hub copy, got {effect:?}");
    };
    assert_ne!(opened.path, PathBuf::from("/w/src/file-0.rs"));
    // The editor appends a line to the copy; returning it stores the
    // copy through the close path, on a thread for the blocking write.
    let (editor, var) = fake_editor("printf 'edited\n' >> \"$2\"\n");
    lp.var = var;
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let code = lp.open_file(opened);
        tx.send((code, lp)).unwrap_or(());
    });
    line.clear();
    asked
        .read_line(&mut line)
        .unwrap_or_else(|err| panic!("the workspace write: {err}"));
    let written: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(written["command"], "write_workspace_file");
    assert_eq!(
        written["args"],
        serde_json::json!({"workspace": "/w", "path": "src/file-0.rs",
            "text": "hub text\nedited\n", "version": "v9"})
    );
    let accepted = serde_json::json!({"kind":"command_accepted","ts":1,"schema_version":1,
        "payload":{"command_id":written["id"],"result":{}}});
    assert!(router.route(&crate::link::Line::Hub(
        serde_json::from_value(accepted).unwrap()
    )));
    let (code, lp) =
        Deadline::after(Duration::from_secs(10)).recv_or_fail(&rx, "the editor return");
    handle.join().unwrap();
    assert_eq!((code).expect("event loop result succeeds"), None);
    assert_eq!(lp.app.notices.newest(), None);
    drop(editor);
    crate::term::restore();
}

#[test]
fn ctrl_g_uses_the_editor_setting_captured_at_terminal_start() {
    let pair = open();
    let frames = watch(&pair.main, vec![b"\x1b]2;fiber\x07", b"captured"]);
    let mut main = pair.main;
    let slave = pair.slave;
    let (captured, captured_var) = fake_editor("printf 'captured' > \"$1\"\n");
    let (live, live_var) = fake_editor("printf 'live' > \"$1\"\n");
    let captured_command = captured_var("EDITOR").expect("the captured fake editor command");
    let live_command = live_var("EDITOR").expect("the live fake editor command");
    let setting_row = |command: &str| {
        crate::configure_fake::row(
            "tui.editor",
            crate::configure::Shown::Value(
                serde_json::Value::String(command.to_owned()).to_string(),
            ),
            "project",
            crate::configure::WriteScope::PersonFiles,
        )
    };
    let settings = Arc::new(crate::configure_fake::Fake::new(vec![setting_row(
        &captured_command,
    )]));
    let mut launch = launch();
    launch.configure = Some(Arc::clone(&settings) as Arc<dyn crate::Configure>);
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("lib-editor-snapshot".to_owned())
        .spawn(move || {
            let result = super::run_with(
                slave,
                launch,
                Box::new(|| Err(io::Error::other("refused"))),
                Box::new(|_| {}),
                fakes::clock::FakeClock::new(),
                super::Reader::spawn,
                |builder, body| builder.spawn(body),
                crate::timing::info_diag(),
                None,
            );
            done.send(result).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));

    let _first = watched(&frames, "the first frame", &Deadline::after(DEADLINE));
    *settings.rows.lock().expect("fixture settings lock") = Ok(vec![setting_row(&live_command)]);
    main.write_all(b"\x07")
        .unwrap_or_else(|err| panic!("write Ctrl-G: {err}"));
    let draft = watched(
        &frames,
        "the launch-time editor draft",
        &Deadline::after(DEADLINE),
    );
    assert!(
        draft.ends_with(b"captured"),
        "the resumed screen contains the launch-time draft: {draft:?}"
    );
    signal_hook::low_level::raise(signal_hook::consts::SIGTERM)
        .unwrap_or_else(|err| panic!("raise SIGTERM: {err}"));
    let result = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for run_with to return: {err}"));
    assert_eq!(
        result.expect("run_with handles SIGTERM"),
        128 + signal_hook::consts::SIGTERM
    );
    captured.assert_gone();
    live.assert_gone();
}

#[test]
fn ctrl_g_that_cannot_take_the_terminal_back_quits_with_one() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    let (editor, var) = fake_editor("printf 'edited' > \"$1\"\n");
    lp.var = var;
    let inputs = ["a", "\x07", "!"].map(|bytes| Input::Bytes(bytes.as_bytes().to_vec()));
    let (error, draft) = feed_within(lp, inputs.into());
    let error = error.expect_err("the terminal cannot be resumed without setup");
    assert_eq!(
        error.to_string(),
        "terminal: could not take the terminal back: the terminal was never set up"
    );
    assert_eq!(draft, "a");
    editor.assert_gone();
}

#[test]
fn ctrl_g_with_no_editor_says_so_and_the_loop_reads_on() {
    let (lp, _) = new_loop(TestBackend::new(60, 12), None);
    let inputs = ["a", "\x07", "!"].map(|bytes| Input::Bytes(bytes.as_bytes().to_vec()));
    let (lp, code) = fakes::within("the loop", Deadline::after(DEADLINE), move || {
        let mut lp = lp;
        let code = feed(&mut lp, inputs.into());
        (lp, code)
    });
    assert_eq!(code, 0);
    assert_eq!(lp.app.draft(), "a!");
    assert_eq!(lp.app.notice(), Some(crate::editor::NO_EDITOR));
}

#[test]
fn a_copy_writes_osc_52_and_pipes_the_code_to_the_command() {
    let pair = open();
    let frames = watch(&pair.main, vec![b"\x1b]52;c;bGV0IGEgPSAxOw==\x07" as &[u8]]);
    let dir = fakes::TempDir::new("tui-copy");
    let out = dir.path().join("copied").display().to_string();
    let ready = fakes::children::Ready::new(dir.path());
    let watchdog = fakes::Watchdog::matching(&out);
    let tty = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), Some(tty));
    let ready_path = ready.path().display().to_string();
    lp.programs.copy = Some(
        [
            "/bin/sh",
            "-c",
            "cat > \"$0\"; echo $$ > \"$1\"",
            &out,
            &ready_path,
        ]
        .map(str::to_owned)
        .to_vec(),
    );
    let session = contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned());
    lp.app.attach(session.clone());
    let line = |kind: &str, payload: serde_json::Value, action: Option<&str>| {
        Input::Hub(Line::Session({
            crate::app::testkit::envelope_with_metadata(
                contract::events::EventKind::from_name(kind),
                session.clone(),
                0,
                None,
                action.map(|id| contract::ActionId(id.to_owned())),
                None,
                payload.as_object().cloned().unwrap_or_default(),
            )
        }))
    };
    let started = serde_json::json!({"input": [{"type": "message", "source": "driver",
        "content": [{"type": "text", "text": "hi"}]}]});
    let reply = serde_json::json!({"text": "```rust\nlet a = 1;\n```"});
    feed(
        &mut lp,
        vec![
            line("turn_started", started, None),
            line("assistant_message_delta", reply, Some("a_1")),
        ],
    );
    let shown = crate::view::text(lp.screen.backend().buffer());
    let row = shown
        .lines()
        .position(|line| line.contains("click to copy"))
        .and_then(|row| u16::try_from(row).ok())
        .unwrap_or_else(|| panic!("no copy target on\n{shown}"));
    // SGR reports are 1-based. A wheel, a right click, hover, a left click
    // off `copy` and a press on `copy` released elsewhere copy nothing.
    let at = |button: u8, col: u16, row: u16, end: char| {
        Input::Bytes(format!("\x1b[<{button};{};{}{end}", col + 1, row + 1).into_bytes())
    };
    feed(
        &mut lp,
        vec![
            at(64, 57, row, 'M'),
            at(2, 57, row, 'M'),
            at(2, 57, row, 'm'),
            at(35, 57, row, 'M'),
            at(0, 10, row, 'M'),
            at(0, 10, row, 'm'),
            at(0, 57, row, 'M'),
            at(0, 57, row + 1, 'm'),
        ],
    );
    assert!(
        !lp.app.copied(),
        "a report other than a click on copy copied"
    );
    // The wheel above may have scrolled the taller reply: find the
    // header's row again for the click.
    let shown = crate::view::text(lp.screen.backend().buffer());
    let row = shown
        .lines()
        .position(|line| line.contains("click to copy"))
        .and_then(|row| u16::try_from(row).ok())
        .unwrap_or_else(|| panic!("no copy target on\n{shown}"));
    feed(&mut lp, vec![at(0, 57, row, 'M'), at(0, 57, row, 'm')]);
    assert!(lp.app.copied());
    // A left click off any target, here on blank cells, clears "Copied".
    feed(&mut lp, vec![at(0, 2, 0, 'M'), at(0, 2, 0, 'm')]);
    assert!(!lp.app.copied());
    // The first frame's title, then the copy.
    let osc = [
        crate::osc::title("fiber"),
        b"\x1b]52;c;bGV0IGEgPSAxOw==\x07".to_vec(),
    ]
    .concat();
    assert_eq!(
        watched(&frames, "the OSC 52 bytes", &Deadline::after(DEADLINE)),
        osc
    );
    ready.wait(fakes::Deadline::after(DEADLINE));
    assert_eq!(
        std::fs::read_to_string(&out).ok().as_deref(),
        Some("let a = 1;")
    );
    watchdog.stand_down(fakes::Deadline::after(DEADLINE));
}

#[test]
fn a_non_left_press_keeps_copied_and_a_left_press_clears_it() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    let session = contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned());
    lp.app.attach(session.clone());
    let line = |kind: &str, payload: serde_json::Value, action: Option<&str>| {
        Input::Hub(Line::Session({
            crate::app::testkit::envelope_with_metadata(
                contract::events::EventKind::from_name(kind),
                session.clone(),
                0,
                None,
                action.map(|id| contract::ActionId(id.to_owned())),
                None,
                payload.as_object().cloned().unwrap_or_default(),
            )
        }))
    };
    let started = serde_json::json!({"input": [{"type": "message", "source": "driver",
        "content": [{"type": "text", "text": "hi"}]}]});
    let reply = serde_json::json!({"text": "```rust\nlet a = 1;\n```"});
    feed(
        &mut lp,
        vec![
            line("turn_started", started, None),
            line("assistant_message_delta", reply, Some("a_1")),
        ],
    );
    let shown = crate::view::text(lp.screen.backend().buffer());
    let row = shown
        .lines()
        .position(|line| line.contains("click to copy"))
        .and_then(|row| u16::try_from(row).ok())
        .unwrap_or_else(|| panic!("no copy target on\n{shown}"));
    // SGR reports are 1-based.
    let at = |button: u8, col: u16, row: u16, end: char| {
        Input::Bytes(format!("\x1b[<{button};{};{}{end}", col + 1, row + 1).into_bytes())
    };
    // A left click on `copy` shows "Copied".
    feed(&mut lp, vec![at(0, 57, row, 'M'), at(0, 57, row, 'm')]);
    assert!(lp.app.copied());
    // A right press on blank cells is not a click: "Copied" stays.
    feed(&mut lp, vec![at(2, 2, 0, 'M'), at(2, 2, 0, 'm')]);
    assert!(lp.app.copied());
    // A left press on blank cells clears "Copied".
    feed(&mut lp, vec![at(0, 2, 0, 'M'), at(0, 2, 0, 'm')]);
    assert!(!lp.app.copied());
}

#[test]
fn opening_a_row_by_key_calls_on_attach() {
    let (mut lp, attached) = new_loop_at(TestBackend::new(60, 14), None, 60, 14);
    lp.app.set_home(launch());
    let (ours, theirs) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    let reader = BufReader::new(theirs);
    feed(&mut lp, vec![Input::Connected(ours, hello())]);
    // The hello fans out feed and an unscoped recent; no doc promises
    // their order or count, so collect until both kinds appear.
    let mut reader = reader;
    let mut hello_lines: Vec<serde_json::Value> = Vec::new();
    let wait = Deadline::after(DEADLINE);
    while !(hello_lines.iter().any(|line| line["command"] == "feed")
        && hello_lines.iter().any(|line| {
            line["command"] == "recent" && line.get("args") == Some(&serde_json::json!({}))
        }))
    {
        let (next, line) = command_by(reader, "a hello command", wait);
        reader = next;
        hello_lines.push(line);
    }
    assert!(
        hello_lines.iter().any(|line| line["command"] == "feed"),
        "a feed went out: {hello_lines:?}"
    );
    assert!(
        hello_lines
            .iter()
            .any(|line| line["command"] == "recent"
                && line.get("args") == Some(&serde_json::json!({}))),
        "an unscoped recent went out: {hello_lines:?}"
    );
    let status = crate::app::testkit::status_with_state("s_aaaaaaaaaaaaaaaa", "streaming");
    feed(&mut lp, vec![Input::Hub(Line::Session(status))]);
    // The introducing status queues its project's scoped ask; no doc
    // promises its position, so collect until that kind appears.
    let wait = Deadline::after(DEADLINE);
    let scoped = loop {
        let (next, line) = command_by(reader, "the scoped command", wait);
        reader = next;
        if line["command"] == "recent" && line["args"]["project"] == "-w" {
            break line;
        }
    };
    // `docs/tui.md`, "The session list" (scoped recent for the project; `docs/invocation.md`, "What the hub speaks").
    assert_eq!(scoped["command"], "recent");
    // `docs/tui.md`, "The session list" (scoped recent for the project; `docs/invocation.md`, "What the hub speaks").
    assert_eq!(scoped["args"]["project"], "-w");
    // The first session row follows the project heading on row 7: a
    // press then a release on it opens the session.
    feed(
        &mut lp,
        vec![
            Input::Bytes(b"\x1b[<0;1;7M".to_vec()),
            Input::Bytes(b"\x1b[<0;1;7m".to_vec()),
        ],
    );
    // The archived scoped ask rides beside the scoped one ahead of the
    // open; `command_past_reads` steps past both `recent` lines.
    let (reader, subscribe) = command_past_reads(reader, "the subscribe command");
    assert_eq!(subscribe["command"], "subscribe");
    assert_eq!(subscribe["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(subscribe["args"]["level"], "summary");
    feed(&mut lp, vec![session_accepted(&subscribe["id"])]);
    let (_, commands) = command(reader, "the commands command after subscribe acceptance");
    assert_eq!(commands["command"], "commands");
    assert_eq!(commands["session_id"], "s_aaaaaaaaaaaaaaaa");
    let seen = || attached.lock().map(|held| held.clone()).unwrap_or_default();
    assert_eq!(seen(), vec!["s_aaaaaaaaaaaaaaaa".to_owned()]);
}

/// A live `session_status` for `session` in `state`.
fn live_status(session: &str, state: &str) -> Line {
    Line::Session(crate::app::testkit::status_with_state(session, state))
}

#[test]
fn an_exit_sends_its_lines_then_quits() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    lp.app.set_home(launch());
    let (ours, theirs) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    let reader = BufReader::new(theirs);
    let (_tx, rx) = mpsc::channel();
    assert_eq!(
        (lp.step(Input::Connected(ours, hello()), &rx)).expect("event loop result succeeds"),
        None
    );
    assert_eq!(
        (lp.step(
            Input::Hub(live_status("s_aaaaaaaaaaaaaaaa", "streaming")),
            &rx
        ))
        .expect("event loop result succeeds"),
        None
    );
    // Ctrl+C twice asks while the session works, and `c` closes all.
    assert_eq!(
        (lp.step(Input::Bytes(vec![0x03]), &rx)).expect("event loop result succeeds"),
        None
    );
    assert_eq!(
        (lp.step(Input::Bytes(vec![0x03]), &rx)).expect("event loop result succeeds"),
        None
    );
    // The hello fanned out feed and an unscoped recent; no doc promises
    // their order or count, so collect until both kinds appear.
    let mut reader = reader;
    let mut hello_lines: Vec<serde_json::Value> = Vec::new();
    let wait = Deadline::after(DEADLINE);
    while !(hello_lines.iter().any(|line| line["command"] == "feed")
        && hello_lines.iter().any(|line| {
            line["command"] == "recent" && line.get("args") == Some(&serde_json::json!({}))
        }))
    {
        let (next, line) = command_by(reader, "a hello command", wait);
        reader = next;
        hello_lines.push(line);
    }
    assert!(
        hello_lines.iter().any(|line| line["command"] == "feed"),
        "a feed went out: {hello_lines:?}"
    );
    assert!(
        hello_lines
            .iter()
            .any(|line| line["command"] == "recent"
                && line.get("args") == Some(&serde_json::json!({}))),
        "an unscoped recent went out: {hello_lines:?}"
    );
    // The introducing status queues its project's scoped ask; no doc
    // promises its position, so collect until that kind appears.
    let scoped = loop {
        let (next, line) = command_by(reader, "the scoped", wait);
        reader = next;
        if line["command"] == "recent" && line["args"]["project"] == "-w" {
            break line;
        }
    };
    // `docs/tui.md`, "The session list" (scoped recent for the project; `docs/invocation.md`, "What the hub speaks").
    assert_eq!(scoped["command"], "recent");
    // `docs/tui.md`, "The session list" (scoped recent for the project; `docs/invocation.md`, "What the hub speaks").
    assert_eq!(scoped["args"]["project"], "-w");
    // The close lines reach the far end, and the overlay stays with
    // `closing…` until the close is answered (`docs/tui.md`, "Quit").
    assert_eq!(
        (lp.step(Input::Bytes(b"c".to_vec()), &rx)).expect("event loop result succeeds"),
        None
    );
    assert!(
        drawn(&lp).contains("closing…"),
        "the quit overlay shows closing…: {}",
        drawn(&lp)
    );
    // The archived scoped ask rides beside the scoped one; `command_past_reads`
    // steps past both `recent` lines.
    let wait = Deadline::after(DEADLINE);
    let (reader, subscribe) = command_past_reads_by(reader, "the subscribe", wait);
    assert_eq!(subscribe["command"], "subscribe");
    assert_eq!(subscribe["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(subscribe["args"]["level"], "summary");
    let (_, close) = command_by(reader, "the close", wait);
    assert_eq!(close["command"], "close");
    assert_eq!(close["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(close["args"], serde_json::json!({"now": true}));
    // The subscribe's answer settles no close: the overlay stays.
    assert_eq!(
        (lp.step(session_accepted(&subscribe["id"]), &rx)).expect("event loop result succeeds"),
        None
    );
    // The accepted close is the last answer: the step quits with 0.
    assert_eq!(
        (lp.step(session_accepted(&close["id"]), &rx)).expect("event loop result succeeds"),
        Some(0)
    );
}

/// The loop's last drawn screen as text.
fn drawn(lp: &Loop<TestBackend>) -> String {
    let (width, height) = (60, 12);
    let area = ratatui::layout::Rect::new(0, 0, width, height);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    crate::view::render(&lp.app, area, &mut buf, None);
    crate::view::text(&buf)
}

/// A hub `command_rejected` for command `id`.
fn hub_rejected(id: &serde_json::Value) -> contract::HubLine {
    contract::HubLine {
        kind: contract::HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({"command_id": id, "code": "closing", "message": "closing"})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    }
}

#[test]
fn run_close_all_exits_at_unanswered_deadline() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    let clock = fakes::clock::FakeClock::new();
    lp.clock = clock.clone();
    lp.app.set_home(launch());
    let (ours, theirs) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    let mut reader = BufReader::new(theirs);
    // The tick thread runs on the fake clock and posts its tick on the
    // channel the steps read.
    let (tx, rx) = mpsc::channel();
    let shared: Arc<dyn Clock> = clock.clone();
    lp.tick
        .start(shared, tx)
        .unwrap_or_else(|err| panic!("tick start: {err}"));
    let step = |lp: &mut Loop<TestBackend>, input: Input| {
        lp.step(input, &rx).expect("event loop result succeeds")
    };
    assert_eq!(step(&mut lp, Input::Connected(ours, hello())), None);
    for session in ["s_aaaaaaaaaaaaaaaa", "s_bbbbbbbbbbbbbbbb"] {
        assert_eq!(
            step(&mut lp, Input::Hub(live_status(session, "streaming"))),
            None
        );
    }
    assert_eq!(step(&mut lp, Input::Bytes(vec![0x03])), None);
    assert_eq!(step(&mut lp, Input::Bytes(vec![0x03])), None);
    let pressed = clock.now();
    assert_eq!(step(&mut lp, Input::Bytes(b"c".to_vec())), None);
    // The one deadline arms the tick 2 seconds after `c`.
    let deadline = pressed
        .checked_add(Duration::from_secs(2))
        .expect("after the press");
    assert_eq!(lp.tick.armed(), Some(deadline));
    let mut closes = Vec::new();
    let wait = Deadline::after(DEADLINE);
    while closes.len() < 2 {
        let (next, line) = command_by(reader, "a close", wait);
        reader = next;
        if line["command"] == "close" {
            closes.push(line);
        }
    }
    // One close is rejected a second in; the other is never answered.
    clock.advance_when_parked(
        Some(deadline),
        None,
        Duration::from_secs(1),
        &Deadline::after(DEADLINE),
    );
    let first = Input::Hub(Line::Hub(hub_rejected(&closes[0]["id"])));
    assert_eq!(step(&mut lp, first), None);
    // An answer does not restart the deadline.
    assert_eq!(lp.tick.armed(), Some(deadline));
    assert!(drawn(&lp).contains("closing…"), "{}", drawn(&lp));
    // Just before the deadline the overlay holds.
    clock.advance_when_parked(
        Some(deadline),
        None,
        Duration::from_millis(999),
        &Deadline::after(DEADLINE),
    );
    assert_eq!(step(&mut lp, Input::Resize), None);
    assert_eq!(lp.tick.armed(), Some(deadline));
    // At the deadline the tick fires and the terminal quits.
    clock.advance_when_parked(
        Some(deadline),
        None,
        Duration::from_millis(1),
        &Deadline::after(DEADLINE),
    );
    let tick = Deadline::after(DEADLINE)
        .recv(&rx)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the tick: {err}"));
    assert!(matches!(tick, Input::Tick));
    assert_eq!(step(&mut lp, tick), Some(0));
    lp.tick.stop();
}

/// A hub `session_status` line for `session` in `state`.
fn hub_status(session: &str, state: &str) -> String {
    serde_json::to_string(&crate::app::testkit::status_with_state(session, state))
        .unwrap_or_else(|err| panic!("status: {err}"))
}

/// The terminal's start bytes, before its first frame.
const START: &[u8] =
    b"\x1b[?1049h\x1b[22;2t\x1b[?2004h\x1b[?1000h\x1b[?1002h\x1b[?1006h\x1b[?1004h\x1b[?1003h\x1b]11;?\x1b\\\x1b[?2031h\x1b[?996n\x1b[?u\x1b[>0q\x1b[c";

/// The terminal's restore bytes, after its last frame.
const RESTORE: &[u8] =
    b"\x1b[<u\x1b[?2004l\x1b[?1003l\x1b[?1006l\x1b[?1002l\x1b[?1000l\x1b[?1004l\x1b[?2031l\x1b]22;default\x1b\\\x1b[23;2t\x1b[?1049l\x1b[?25h";

/// Runs the terminal on a pty from `started`, for a launch carrying the
/// person's `keys`: the pty pair, the exit code once it quits, and the
/// watched pty chunks. The pty is 220 columns wide so the whole foot
/// hint shows, naming the rebound key: the merged foot outgrew 200
/// columns with the project and archive parts beside each other.
#[track_caller]
fn spawn_run_with_launch(
    hub: UnixStream,
    markers: Vec<&'static [u8]>,
    started: super::Launch,
) -> (Pair, mpsc::Receiver<i32>, Receiver<Vec<u8>>) {
    spawn_run_with_launch_at_height(hub, markers, started, 220, 12)
}

/// Runs the terminal at a height that leaves its home rows visible.
#[track_caller]
fn spawn_run_with_launch_at_height(
    hub: UnixStream,
    markers: Vec<&'static [u8]>,
    started: super::Launch,
    width: u16,
    height: u16,
) -> (Pair, mpsc::Receiver<i32>, Receiver<Vec<u8>>) {
    let pair = open_at(width, height);
    let frames = watch(&pair.main, markers);
    let slave = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let hello = hello();
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("lib-run".to_owned())
        .spawn(move || {
            let code = super::run(
                slave,
                started,
                once(hub, hello),
                Box::new(|_| {}),
                fakes::clock::FakeClock::new(),
                crate::timing::info_diag(),
                None,
            )
            .unwrap_or_else(|error| panic!("run: {error}"));
            match done.send(code) {
                Ok(()) | Err(_) => {}
            }
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    (pair, finished, frames)
}

#[test]
fn run_home_names_the_key_maps_bound_key() {
    let mut keys = serde_json::Map::new();
    keys.insert("key_map".to_owned(), serde_json::json!("f2"));
    let mut started = launch();
    started.keys = crate::KeysSetup { user: keys };
    let (hub, held) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    let (mut pair, finished, frames) = spawn_run_with_launch(hub, vec![b"quit" as &[u8]], started);
    let first = watched(&frames, "the first frame", &Deadline::after(DEADLINE));
    assert!(
        first.starts_with(START),
        "the first chunk starts with the start bytes: {first:?}"
    );
    // `docs/tui.md`, "Home": the key map and quit hints follow the promised footer order.
    let text = String::from_utf8_lossy(&first);
    let mut rest = &*text;
    for word in ["F2", "keys", "Ctrl+C"] {
        let Some(at) = rest.find(word) else {
            panic!("home names the rebound key: {word:?} missing in {first:?}");
        };
        rest = &rest[at + word.len()..];
    }
    // Nothing works: Ctrl+C twice quits at once.
    pair.main
        .write_all(&[0x03, 0x03])
        .unwrap_or_else(|err| panic!("write: {err}"));
    pair.main
        .flush()
        .unwrap_or_else(|err| panic!("flush: {err}"));
    assert_eq!(
        Deadline::after(DEADLINE)
            .recv(&finished)
            .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for run to return: {err}")),
        0
    );
    drop(held);
}

#[test]
fn run_prints_a_resume_line_per_live_session_after_restoring() {
    let line = b"s_aaaaaaaaaaaaaaaa  fiber resume s_aaaaaaaaaaaaaaaa";
    let (hub, held) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    let (mut pair, finished, frames) = spawn_run_with_launch_at_height(
        hub,
        vec![b"parser" as &[u8], line as &[u8]],
        launch(),
        60,
        14,
    );
    crate::link::write_line(&held, &hub_status("s_aaaaaaaaaaaaaaaa", "idle"))
        .unwrap_or_else(|err| panic!("write: {err}"));
    // The test waits for the session's name on screen before quitting.
    // The start bytes are checked inside the first marker's chunk.
    let row = watched(&frames, "the session row", &Deadline::after(DEADLINE));
    assert!(
        row.starts_with(START),
        "the first chunk starts with the start bytes: {row:?}"
    );
    assert!(
        row.windows(b"shortcuts".len())
            .any(|window| window == b"shortcuts"),
        "the first chunk holds the first frame: {row:?}"
    );
    // An idle session works nothing: Ctrl+C twice quits at once.
    pair.main
        .write_all(&[0x03, 0x03])
        .unwrap_or_else(|err| panic!("write: {err}"));
    pair.main
        .flush()
        .unwrap_or_else(|err| panic!("flush: {err}"));
    assert_eq!(
        Deadline::after(DEADLINE)
            .recv(&finished)
            .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for run to return: {err}")),
        0
    );
    let tail = watched(&frames, "the resume line", &Deadline::after(DEADLINE));
    let Some(at) = tail
        .windows(RESTORE.len())
        .position(|window| window == RESTORE)
    else {
        panic!("the restore bytes before the resume line: {tail:?}");
    };
    assert_eq!(
        tail.get(at + RESTORE.len()..),
        Some(line.as_slice()),
        "exactly the resume line follows the restore bytes"
    );
    drop(held);
}

#[test]
fn run_close_all_sends_summary_and_close_now_and_prints_no_line_for_it() {
    let (hub, held) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    let write = held.try_clone().unwrap_or_else(|err| panic!("dup: {err}"));
    let (mut pair, finished, frames) = spawn_run_with_launch_at_height(
        hub,
        vec![b"parser" as &[u8], b"ENDMARK" as &[u8]],
        launch(),
        60,
        14,
    );
    crate::link::write_line(&write, &hub_status("s_aaaaaaaaaaaaaaaa", "streaming"))
        .unwrap_or_else(|err| panic!("write: {err}"));
    // The start bytes are checked inside the first marker's chunk.
    let row = watched(&frames, "the session row", &Deadline::after(DEADLINE));
    assert!(
        row.starts_with(START),
        "the first chunk starts with the start bytes: {row:?}"
    );
    // Ctrl+C twice asks while the session works, and `c` closes all:
    // one write, so the loop asks before it closes.
    pair.main
        .write_all(&[0x03, 0x03, b'c'])
        .unwrap_or_else(|err| panic!("write: {err}"));
    pair.main
        .flush()
        .unwrap_or_else(|err| panic!("flush: {err}"));
    // The far end reads the close lines the quit question sent. The
    // introducing status's scoped ask arrives on the same connection, but
    // no doc promises its position among the other commands, so assert
    // presence, not order or total count.
    let hub = BufReader::new(held);
    let lines: Vec<serde_json::Value> =
        fakes::within("the close commands", Deadline::after(DEADLINE), move || {
            let mut hub = hub;
            let mut lines = Vec::new();
            loop {
                let mut line = String::new();
                hub.read_line(&mut line)
                    .unwrap_or_else(|err| panic!("read: {err}"));
                let value: serde_json::Value =
                    serde_json::from_str(&line).unwrap_or_else(|err| panic!("{line:?}: {err}"));
                let is_close = value["command"] == "close";
                lines.push(value);
                if is_close {
                    break;
                }
            }
            lines
        });
    assert!(
        lines.iter().any(|line| line["command"] == "feed"),
        "a feed went out: {lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line["command"] == "recent"
                && line.get("args") == Some(&serde_json::json!({}))),
        "an unscoped recent went out: {lines:?}"
    );
    // One scoped ask for the newly seen project.
    assert!(
        lines
            .iter()
            .any(|line| line["command"] == "recent" && line["args"]["project"] == "-w"),
        "a scoped recent for -w went out: {lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line["command"] == "subscribe" && line["args"]["level"] == "summary"),
        "a summary subscribe went out: {lines:?}"
    );
    let close = lines
        .iter()
        .find(|line| line["command"] == "close")
        .unwrap_or_else(|| panic!("the close command: {lines:?}"));
    assert_eq!(close["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(close["args"], serde_json::json!({"now": true}));
    // The terminal waits for the close's answer: a rejection settles
    // it as an acceptance would, and the run returns.
    let rejected = serde_json::to_string(&hub_rejected(&close["id"]))
        .unwrap_or_else(|err| panic!("rejected: {err}"));
    crate::link::write_line(&write, &rejected).unwrap_or_else(|err| panic!("write: {err}"));
    assert_eq!(
        Deadline::after(DEADLINE)
            .recv(&finished)
            .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for run to return: {err}")),
        0
    );
    // A closed session prints no resume line: the mark bounds the bytes
    // after the restore, and none names the session.
    (&pair.slave)
        .write_all(b"ENDMARK")
        .unwrap_or_else(|err| panic!("write: {err}"));
    let tail = watched(&frames, "the mark", &Deadline::after(DEADLINE));
    let Some(at) = tail
        .windows(RESTORE.len())
        .position(|window| window == RESTORE)
    else {
        panic!("the restore bytes before the mark: {tail:?}");
    };
    assert!(
        !tail[at..]
            .windows(12)
            .any(|window| window == b"fiber resume"),
        "no resume line follows the restore bytes: {tail:?}"
    );
}

#[test]
fn run_close_all_with_a_lost_hub_still_prints_the_resume_line() {
    let line = b"s_aaaaaaaaaaaaaaaa  fiber resume s_aaaaaaaaaaaaaaaa";
    let (hub, held) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    let write = held.try_clone().unwrap_or_else(|err| panic!("dup: {err}"));
    let (mut pair, finished, frames) = spawn_run_with_launch_at_height(
        hub,
        vec![b"parser" as &[u8], b"lost" as &[u8], line as &[u8]],
        launch(),
        60,
        14,
    );
    crate::link::write_line(&write, &hub_status("s_aaaaaaaaaaaaaaaa", "streaming"))
        .unwrap_or_else(|err| panic!("write: {err}"));
    // The start bytes are checked inside the first marker's chunk.
    let row = watched(&frames, "the session row", &Deadline::after(DEADLINE));
    assert!(
        row.starts_with(START),
        "the first chunk starts with the start bytes: {row:?}"
    );
    // The hub is lost fast: its far end drops after the status draws, and
    // the test waits for `lost` on screen.
    drop(write);
    drop(held);
    watched(&frames, "the lost notice", &Deadline::after(DEADLINE));
    // Ctrl+C twice asks, and `c` with the link down quits and closes
    // nothing: one write, so the loop asks before it closes. The session
    // keeps its resume line.
    pair.main
        .write_all(&[0x03, 0x03, b'c'])
        .unwrap_or_else(|err| panic!("write: {err}"));
    pair.main
        .flush()
        .unwrap_or_else(|err| panic!("flush: {err}"));
    assert_eq!(
        Deadline::after(DEADLINE)
            .recv(&finished)
            .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for run to return: {err}")),
        0
    );
    let tail = watched(&frames, "the resume line", &Deadline::after(DEADLINE));
    let Some(at) = tail
        .windows(RESTORE.len())
        .position(|window| window == RESTORE)
    else {
        panic!("the restore bytes before the resume line: {tail:?}");
    };
    assert_eq!(
        tail.get(tail.len().saturating_sub(line.len())..),
        Some(line.as_slice())
    );
    assert!(
        at + RESTORE.len() <= tail.len() - line.len(),
        "the restore bytes come before the resume line: {tail:?}"
    );
}

#[test]
fn run_writes_the_title_once_until_it_changes() {
    let pair = open();
    let frames = watch(&pair.main, vec![b"ENDMARK" as &[u8]]);
    let tty = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), Some(tty));
    lp.app.set_home(launch());
    let (_tx, rx) = mpsc::channel();
    // Two frames on home, one title; a status for the attached session
    // renames it, and the same status again writes nothing.
    assert_eq!(
        (lp.step(Input::Bytes(Vec::new()), &rx)).expect("event loop result succeeds"),
        None
    );
    assert_eq!(
        (lp.step(Input::Bytes(Vec::new()), &rx)).expect("event loop result succeeds"),
        None
    );
    lp.app
        .attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    for _ in 0..2 {
        assert_eq!(
            (lp.step(Input::Hub(live_status("s_aaaaaaaaaaaaaaaa", "idle")), &rx))
                .expect("event loop result succeeds"),
            None
        );
    }
    (&pair.slave)
        .write_all(b"ENDMARK")
        .unwrap_or_else(|err| panic!("write: {err}"));
    let written = watched(&frames, "the mark", &Deadline::after(DEADLINE));
    let expected = [
        crate::osc::title("fiber"),
        crate::osc::title("✓ fix the parser · fiber"),
        b"ENDMARK".to_vec(),
    ]
    .concat();
    assert_eq!(written, expected);
}

fn owned(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|path| (*path).to_owned()).collect()
}

/// Runs git with `args` in `dir`, which must succeed.
#[track_caller]
fn git(dir: &Path, args: &[&str]) {
    let dir = dir.to_path_buf();
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let what = format!("git {}", args.join(" "));
    let status = fakes::within(&what, Deadline::after(DEADLINE), move || {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(&args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
    })
    .unwrap_or_else(|err| panic!("{what}: {err}"));
    assert!(status.success(), "{what}: {status}");
}

/// A repository with `a.txt` and `sub/b.rs` tracked and `c.txt` not.
#[track_caller]
fn repository() -> fakes::TempDir {
    let dir = fakes::TempDir::new("tui-files");
    let root = dir.path();
    std::fs::create_dir(root.join("sub")).unwrap_or_else(|err| panic!("mkdir: {err}"));
    for file in ["a.txt", "sub/b.rs", "c.txt"] {
        std::fs::write(root.join(file), "x").unwrap_or_else(|err| panic!("{file}: {err}"));
    }
    git(root, &["init", "-q"]);
    git(root, &["add", "a.txt", "sub/b.rs"]);
    dir
}

/// The next result the worker posts, within [`DEADLINE`].
#[track_caller]
fn next_result(
    rx: &Receiver<Input>,
    what: &str,
    wait: &Deadline,
) -> (u64, Result<Vec<String>, String>) {
    match wait.recv(rx) {
        Ok(Input::Files { generation, result }) => (generation, result),
        Ok(_) => panic!("{what}: not a file search result"),
        Err(err) => panic!("waited {DEADLINE:?} for {what}: {err}"),
    }
}

#[test]
fn the_loop_lists_searches_and_drops_the_worker_on_close() {
    let dir = repository();
    let mut app = App::new(dir.path().to_path_buf());
    app.set_size(60, 12);
    let (out, rx) = mpsc::channel();
    let screen =
        Screen::new(TestBackend::new(60, 12), 60, 12).unwrap_or_else(|err| panic!("screen: {err}"));
    let mut lp = Loop::for_test(app, screen);
    lp.files_out = out;
    // No hub: a frame fetches no history, so nothing arrives here.
    let (_hub, idle) = mpsc::channel();
    assert_eq!(
        (lp.step(Input::Bytes(b"@".to_vec()), &idle)).expect("event loop result succeeds"),
        None
    );
    assert!(lp.search.is_some());
    let (generation, result) = next_result(
        &rx,
        "the listing's first search",
        &Deadline::after(DEADLINE),
    );
    assert_eq!(generation, lp.app.generation());
    assert_eq!(
        (lp.step(Input::Files { generation, result }, &idle)).expect("event loop result succeeds"),
        None
    );
    let shown = lp.app.completions().map(|c| c.lines()).unwrap_or_default();
    assert_eq!(shown, owned(&["a.txt", "sub/b.rs"]));
    assert_eq!(
        (lp.step(Input::Bytes(b"b".to_vec()), &idle)).expect("event loop result succeeds"),
        None
    );
    let (generation, result) = next_result(&rx, "the search for b", &Deadline::after(DEADLINE));
    assert_eq!(result, Ok(owned(&["sub/b.rs"])));
    assert_eq!(
        (lp.step(Input::Files { generation, result }, &idle)).expect("event loop result succeeds"),
        None
    );
    assert_eq!(
        (lp.step(Input::Bytes(b"\t".to_vec()), &idle)).expect("event loop result succeeds"),
        None
    );
    assert_eq!(lp.app.draft(), "sub/b.rs ");
    assert!(lp.search.is_none());
}

/// A session of three pages with `xyzzy` on its first page, seqs from 1.
fn search_session() -> Vec<contract::Envelope> {
    let session = contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned());
    let mut lines = Vec::new();
    let mut seq = 0u64;
    let mut push = |kind: &str, action: Option<&str>, payload: serde_json::Value| {
        seq += 1;
        lines.push({
            crate::app::testkit::envelope_with_metadata(
                contract::events::EventKind::from_name(kind),
                session.clone(),
                0,
                None,
                action.map(|id| contract::ActionId(id.to_owned())),
                Some(contract::Seq(seq)),
                payload.as_object().cloned().unwrap_or_default(),
            )
        });
    };
    let prompt = || {
        serde_json::json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": "go"}]}]})
    };
    let mut turn = |replies: &[&str]| {
        push("turn_started", None, prompt());
        for reply in replies {
            push(
                "text_completed",
                Some("a_m"),
                serde_json::json!({"text": reply}),
            );
        }
        push(
            "turn_completed",
            None,
            serde_json::json!({"outcome": "completed"}),
        );
    };
    turn(&["xyzzy here"]);
    let filler = ["f"; 8];
    for _ in 0..8 {
        turn(&filler);
    }
    turn(&["middle"]);
    for _ in 0..8 {
        turn(&filler);
    }
    turn(&["tail"]);
    lines
}

#[test]
fn the_pause_thread_sends_find_due_on_the_fake_clock() {
    let clock = fakes::clock::FakeClock::new();
    let origin = clock.origin();
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    lp.clock = clock.clone();
    lp.app.on_line(Line::Hub(hello()));
    lp.app
        .attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    for envelope in search_session() {
        lp.app.on_line(Line::Session(envelope));
    }
    assert!(lp.app.pages().page_count() > 2);
    assert!(lp.app.pages().part(0).is_none(), "the first page dropped");
    let (hub, theirs) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    lp.hub.store(hub);
    let (found, due) = mpsc::channel();
    lp.files_out = found;
    let (_, main) = mpsc::channel::<Input>();
    // Ctrl+F and three keystrokes in one read: three pauses, one
    // generation each.
    assert_eq!(
        (lp.step(Input::Bytes(vec![0x06, b'x', b'y', b'z']), &main))
            .expect("event loop result succeeds"),
        None
    );
    // Each pause sleeps on the injected clock, then sends its generation.
    let mut generations = Vec::new();
    let wait = Deadline::after(DEADLINE);
    for _ in 0..3 {
        match wait
            .recv(&due)
            .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for FindDue: {err}"))
        {
            Input::FindDue(generation) => generations.push(generation),
            Input::Tick => panic!("a pause sent a tick"),
            Input::Converted { .. } => panic!("a pause sent something else"),
            Input::Bytes(_)
            | Input::Hub(_)
            | Input::Connected(..)
            | Input::ConnectFailed(_)
            | Input::Disconnected
            | Input::WriteFailed(_)
            | Input::Resize
            | Input::Signal(_)
            | Input::Files { .. }
            | Input::Models(_)
            | Input::Install { .. }
            | Input::HooksOfferNames { .. }
            | Input::HooksInstalled { .. }
            | Input::Login { .. }
            | Input::Image { .. }
            | Input::Feedback(_)
            | Input::Viewed { .. }
            | Input::LinkFailed(_)
            | Input::KittyFailed => panic!("a pause sent something else"),
        }
    }
    generations.sort();
    assert_eq!(generations, [1, 2, 3]);
    // The three sleeps moved the fake clock by three pauses. A mutant
    // that skips the sleep leaves it still.
    assert_eq!(
        clock.now(),
        origin
            .checked_add(Duration::from_millis(750))
            .expect("750ms after the origin")
    );
    // A mutant that drops the send fails above, within `DEADLINE`.
    let (_, main) = mpsc::channel::<Input>();
    for generation in generations {
        assert_eq!(
            (lp.step(Input::FindDue(generation), &main)).expect("event loop result succeeds"),
            None
        );
    }
    // Only the current generation scans: exactly one `history` command
    // reaches the hub.
    theirs
        .set_read_timeout(Some(DEADLINE))
        .unwrap_or_else(|err| panic!("timeout: {err}"));
    let mut reader = BufReader::new(theirs);
    let mut text = String::new();
    reader
        .read_line(&mut text)
        .unwrap_or_else(|err| panic!("read: {err}"));
    let command: serde_json::Value =
        serde_json::from_str(&text).unwrap_or_else(|err| panic!("{text:?}: {err}"));
    assert_eq!(command["command"], "history");
    assert_eq!(command["session_id"], "s_aaaaaaaaaaaaaaaa");
    let range = lp
        .app
        .pages()
        .index()
        .pages()
        .first()
        .map(|page| (page.first_seq.0, page.last_seq.0))
        .expect("a first page");
    assert_eq!(
        (
            command["args"]["from_seq"].as_u64().unwrap_or(0),
            command["args"]["to_seq"].as_u64().unwrap_or(0)
        ),
        range
    );
    // Nothing more goes out: the stale generations send nothing.
    let mut stream = reader.into_inner();
    stream
        .set_nonblocking(true)
        .unwrap_or_else(|err| panic!("nonblocking: {err}"));
    let mut byte = [0u8; 1];
    match stream.read(&mut byte) {
        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
        read => panic!("more than one command reached the hub: {read:?}"),
    }
}

#[test]
fn keys_typed_while_a_reveal_loads_its_page_are_handled_after_in_order() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    lp.app.on_line(Line::Hub(hello()));
    lp.app
        .attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    let log = search_session();
    for envelope in &log {
        lp.app.on_line(Line::Session(envelope.clone()));
    }
    assert!(lp.app.pages().page_count() > 2);
    assert!(lp.app.pages().part(0).is_none(), "the first page dropped");
    // The bar searches for the first page's word, answered from the log:
    // the current match sits on the dropped page and the reveal scrolled
    // to it.
    let now = lp.clock.now();
    assert_eq!(
        lp.app.on_key(crate::keys::Key::CtrlF, now),
        crate::app::Effect::None
    );
    let mut generation = 0u64;
    for ch in "xyz".chars() {
        generation += 1;
        assert!(matches!(
            lp.app.on_key(crate::keys::Key::Char(ch), now),
            crate::app::Effect::FindPause { .. }
        ));
    }
    let mut outgoing = lp.app.find_due(generation);
    while let Some(line) = outgoing.into_iter().next() {
        let command: serde_json::Value = serde_json::from_str(&line).expect("a command line");
        let id = command["id"].as_str().unwrap_or_default().to_owned();
        let from = command["args"]["from_seq"].as_u64().unwrap_or(0);
        let to = command["args"]["to_seq"].as_u64().unwrap_or(u64::MAX);
        let held: Vec<contract::Envelope> = log
            .iter()
            .filter(|line| line.seq.is_some_and(|seq| from <= seq.0 && seq.0 <= to))
            .cloned()
            .collect();
        let answer = Line::Session({
            crate::app::testkit::envelope_with_metadata(
                contract::events::EventKind::CommandAccepted,
                contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
                0,
                None,
                None,
                None,
                serde_json::json!({"command_id": id, "result": {"lines": held}})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            )
        });
        outgoing = lp.app.on_line(answer);
    }
    assert!(lp.app.pages().part(0).is_none());
    // The reveal scrolled to the dropped page holding the match.
    let start = lp.app.pages().index().start(0);
    assert_eq!(lp.app.top(), Some(start));
    // The loop runs on its own thread with the fake hub on a socket pair.
    let (ours, theirs) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    lp.hub.store(ours);
    let (tx, rx) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("lib-find-run".to_owned())
        .spawn(move || {
            let code = lp.run(&rx);
            done.send((code, lp)).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    // Enter moves to the match again: the reveal loads its dropped page
    // inside the frame, holding the keys typed meanwhile for after.
    tx.send(Input::Bytes(b"\r".to_vec()))
        .unwrap_or_else(|err| panic!("send: {err}"));
    // The fake hub reads the reveal's request before anything else goes
    // out, within `DEADLINE`.
    theirs
        .set_read_timeout(Some(DEADLINE))
        .unwrap_or_else(|err| panic!("timeout: {err}"));
    let mut reader = BufReader::new(theirs);
    let mut text = String::new();
    reader
        .read_line(&mut text)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the reveal's request: {err}"));
    let command: serde_json::Value =
        serde_json::from_str(&text).unwrap_or_else(|err| panic!("{text:?}: {err}"));
    assert_eq!(command["command"], "history");
    // Only then are two characters typed: the frame holds them for after
    // the answer.
    tx.send(Input::Bytes(b"ab".to_vec()))
        .unwrap_or_else(|err| panic!("send: {err}"));
    let from = command["args"]["from_seq"].as_u64().unwrap_or(0);
    let to = command["args"]["to_seq"].as_u64().unwrap_or(u64::MAX);
    let held: Vec<contract::Envelope> = log
        .iter()
        .filter(|line| line.seq.is_some_and(|seq| from <= seq.0 && seq.0 <= to))
        .cloned()
        .collect();
    tx.send(Input::Hub(Line::Session({
        crate::app::testkit::envelope_with_metadata(
            contract::events::EventKind::CommandAccepted,
            contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
            0,
            None,
            None,
            None,
            serde_json::json!({"command_id": command["id"], "result": {"lines": held}})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        )
    })))
    .unwrap_or_else(|err| panic!("send: {err}"));
    tx.send(Input::Bytes(vec![0x03, 0x03]))
        .unwrap_or_else(|err| panic!("send: {err}"));
    let (code, lp) = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the loop to quit: {err}"));
    assert_eq!((code).expect("event loop result succeeds"), 0);
    assert!(lp.app.pages().part(0).is_some(), "the revealed page loaded");
    assert_eq!(
        lp.app.find_bar().map(|bar| bar.query).unwrap_or_default(),
        "xyzab"
    );
}

#[test]
fn a_cached_read_after_the_first_frame_fills_the_catalogue() {
    let mut pair = open_at(60, 14);
    // Each chunk is the bytes after the previous marker, up to and
    // including this one.
    let frames = watch(
        &pair.main,
        vec![
            b"shortcuts" as &[u8],
            b"the lists" as &[u8],
            b"are in" as &[u8],
        ],
    );
    let slave = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_in = Arc::clone(&seen);
    let (release, held) = mpsc::channel();
    let held = Arc::new(Mutex::new(held));
    let held_in = Arc::clone(&held);
    // The cached lists answer with one model and one notice, only after
    // the test releases the read following the first frame.
    let read: crate::ReadModels = Arc::new(move |refresh| {
        Deadline::after(DEADLINE)
            .recv(&held_in.lock().unwrap())
            .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the cached read release: {err}"));
        seen_in.lock().unwrap().push(refresh);
        Ok(crate::Catalogue {
            installable: Vec::new(),
            models: vec![crate::ModelEntry {
                recommended: false,
                reference: "acme/m1".to_owned(),
                provider: "acme".to_owned(),
                id: "m1".to_owned(),
                levels: Vec::new(),
                default_level: None,
                configured: None,
                roles: Vec::new(),
                is_new: false,
                name: None,
                price: None,
            }],
            notices: vec![contract::events::Notice {
                code: contract::ErrorCode::ModelInvalid,
                message: "the lists are in".to_owned(),
                extension: None,
            }],
            lists: Vec::new(),
            left_out: Vec::new(),
            ..Default::default()
        })
    });
    let mut started = launch();
    started.models = Some(read);
    let (done, finished) = mpsc::channel();
    // The hub stays unreached until the notice markers match: its
    // refused notice would take the row the catalogue notice takes,
    // and the frame diff would split the markers across cursor moves
    // wherever the two rows share a cell.
    let (hub_release, hub_held) = mpsc::channel();
    std::thread::Builder::new()
        .name("lib-run".to_owned())
        .spawn(move || {
            let code = super::run(
                slave,
                started,
                Box::new(move || {
                    match hub_held.recv() {
                        Ok(()) | Err(_) => {}
                    }
                    Err(io::Error::other("refused"))
                }),
                Box::new(|_| {}),
                fakes::clock::FakeClock::new(),
                crate::timing::info_diag(),
                None,
            )
            .unwrap_or_else(|error| panic!("run: {error}"));
            match done.send(code) {
                Ok(()) | Err(_) => {}
            }
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    let first = watched(&frames, "the first frame", &Deadline::after(DEADLINE));
    assert!(
        first.starts_with(START),
        "the first chunk starts with the start bytes: {first:?}"
    );
    assert!(
        first
            .windows(b"shortcuts".len())
            .any(|window| window == b"shortcuts"),
        "the first chunk holds the first frame: {first:?}"
    );
    // The cached read cannot answer until the first frame is seen.
    release
        .send(())
        .unwrap_or_else(|err| panic!("release the cached read: {err}"));
    // Both halves sit on one notice row over blank rows, drawn in
    // row-major order, so `the lists` comes first and `are in` follows
    // it; the hub waits below, so no other row shares their cells.
    let wait = Deadline::after(DEADLINE);
    let lists = watched(&frames, "the cached read's notice text", &wait);
    assert!(
        lists.ends_with(b"the lists"),
        "the chunk ends with the notice text: {lists:?}"
    );
    let ending = watched(&frames, "the cached read's notice ending", &wait);
    assert!(
        ending.ends_with(b"are in"),
        "the chunk ends with the notice ending: {ending:?}"
    );
    assert_eq!(*seen.lock().unwrap(), [crate::Refresh::Cached]);
    // Now the hub may fail; its notice and banner draw after the
    // markers, past every assertion on them.
    match hub_release.send(()) {
        Ok(()) | Err(_) => {}
    }
    pair.main
        .write_all(&[0x03, 0x03])
        .unwrap_or_else(|err| panic!("write: {err}"));
    let code = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for run to return: {err}"));
    assert_eq!(code, 0);
}

#[test]
fn opening_the_picker_asks_stale_through_the_loop() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_in = Arc::clone(&seen);
    let read: crate::ReadModels = Arc::new(move |refresh: crate::Refresh| {
        seen_in.lock().unwrap().push(refresh);
        Ok(crate::Catalogue::default())
    });
    lp.model_reader = crate::catalogue::Reader::new(Some(read));
    let (tx, rx) = mpsc::channel();
    lp.files_out = tx;
    let (_, idle) = mpsc::channel();
    assert_eq!(
        (lp.step(Input::Bytes(vec![0x0c]), &idle)).expect("event loop result succeeds"),
        None
    );
    assert!(lp.app.model_picker_open());
    let answer = Deadline::after(DEADLINE)
        .recv(&rx)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the stale read: {err}"));
    assert!(matches!(answer, Input::Models(Ok(_))));
    assert_eq!(*seen.lock().unwrap(), [crate::Refresh::Stale]);
    // The answer folds with no read owed.
    assert_eq!(
        (lp.step(answer, &idle)).expect("event loop result succeeds"),
        None
    );
    assert_eq!(lp.app.take_reads(), None);
}

#[path = "lib_motion_tests.rs"]
mod motion;

/// One installed model with no levels, named to stand out on the
/// terminal: no other frame draws `qq`.
fn one_model() -> crate::Catalogue {
    crate::Catalogue {
        installable: Vec::new(),
        models: vec![crate::ModelEntry {
            recommended: false,
            reference: "zz/qq".to_owned(),
            provider: "zz".to_owned(),
            id: "qq".to_owned(),
            levels: Vec::new(),
            default_level: None,
            configured: None,
            roles: Vec::new(),
            is_new: false,
            name: None,
            price: None,
        }],
        notices: Vec::new(),
        lists: Vec::new(),
        left_out: Vec::new(),
        ..Default::default()
    }
}

/// Quits a running terminal: Ctrl+C twice, waiting for 0 with one named
/// deadline.
#[track_caller]
fn quit(pair: &mut Pair, finished: &mpsc::Receiver<i32>, wait: &Deadline) {
    pair.main
        .write_all(&[0x03, 0x03])
        .unwrap_or_else(|err| panic!("write: {err}"));
    pair.main
        .flush()
        .unwrap_or_else(|err| panic!("flush: {err}"));
    let code = match wait.recv(finished) {
        Ok(code) => code,
        Err(err) => panic!("waited {DEADLINE:?} for run to return: {err}"),
    };
    assert_eq!(code, 0);
}

#[test]
fn with_no_model_the_picker_opens_at_start() {
    // `docs/tui.md`, "First run": with no configured model, home draws
    // before the catalogue resolves, then the picker opens with no row
    // chosen and no implicit save.
    let mut pair = open();
    // The watcher drains the terminal past its markers, so later frames
    // never fill the pty: home before the held catalogue resolves, its
    // unselected picker row, then the home chips naming the chosen model.
    let frames = watch(&pair.main, vec![b"shortcuts", b"qq", b"[zz/qq]"]);
    let slave = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let seam = std::sync::Arc::new(crate::configure_fake::Fake::new(vec![]));
    let (release, held) = mpsc::channel();
    let held = std::sync::Arc::new(std::sync::Mutex::new(held));
    let held_in = std::sync::Arc::clone(&held);
    let released = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let released_in = std::sync::Arc::clone(&released);
    // The first read answers one model once the test releases it after
    // the first frame; a wider read queued behind it answers at once,
    // so no reader outlives the test.
    let read: crate::ReadModels = std::sync::Arc::new(move |_| {
        if !released_in.swap(true, std::sync::atomic::Ordering::SeqCst) {
            Deadline::after(DEADLINE)
                .recv(&held_in.lock().unwrap_or_else(|err| panic!("lock: {err}")))
                .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the read release: {err}"));
        }
        Ok(one_model())
    });
    let mut launch = launch_without_model();
    launch.models = Some(read);
    launch.configure = Some(seam.clone() as std::sync::Arc<dyn crate::Configure>);
    let (done, finished) = mpsc::channel();
    let clock = fakes::clock::FakeClock::new();
    let (hub, _held) =
        std::os::unix::net::UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    std::thread::Builder::new()
        .name("lib-run".to_owned())
        .spawn(move || {
            let code = super::run(
                slave,
                launch,
                once(hub, hello()),
                Box::new(|_| {}),
                clock,
                crate::timing::info_diag(),
                None,
            )
            .unwrap_or_else(|error| panic!("run: {error}"));
            match done.send(code) {
                Ok(()) | Err(_) => {}
            }
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    // The catalogue is still held: home, not the picker, draws first.
    watched(
        &frames,
        "home before the catalogue resolves",
        &Deadline::after(DEADLINE),
    );
    assert!(seam.writes().is_empty());
    release
        .send(())
        .unwrap_or_else(|err| panic!("release: {err}"));
    // The resolved catalogue opens the picker with its one model and no
    // implicit save. Move onto that row explicitly before choosing it.
    watched(
        &frames,
        "the answered catalogue and unselected picker",
        &Deadline::after(DEADLINE),
    );
    assert!(seam.writes().is_empty());
    pair.main
        .write_all(b"\x1b[B")
        .unwrap_or_else(|err| panic!("write: {err}"));
    pair.main
        .write_all(b"\r")
        .unwrap_or_else(|err| panic!("write: {err}"));
    pair.main
        .flush()
        .unwrap_or_else(|err| panic!("flush: {err}"));
    // Choosing writes through the seam before the home chips name the
    // model, so their frame proves the write went out: one named
    // deadline for it.
    watched(&frames, "the chosen home chips", &Deadline::after(DEADLINE));
    assert_eq!(
        seam.writes(),
        vec![(
            PathBuf::from("/w"),
            crate::configure::Layer::Global,
            "model".to_owned(),
            "zz/qq".to_owned()
        )]
    );
    quit(&mut pair, &finished, &Deadline::after(DEADLINE));
}

#[test]
fn with_a_model_home_opens_as_before() {
    let mut pair = open();
    let slave = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let (done, finished) = mpsc::channel();
    let clock = fakes::clock::FakeClock::new();
    let (hub, _held) =
        std::os::unix::net::UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    // The watcher starts before `run`.
    let frames = watch(&pair.main, vec![b"shortcuts" as &[u8]]);
    std::thread::Builder::new()
        .name("lib-run".to_owned())
        .spawn(move || {
            let code = super::run(
                slave,
                launch(),
                once(hub, hello()),
                Box::new(|_| {}),
                clock,
                crate::timing::info_diag(),
                None,
            )
            .unwrap_or_else(|error| panic!("run: {error}"));
            match done.send(code) {
                Ok(()) | Err(_) => {}
            }
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    // Home draws with no picker over it: the first frame names the
    // shortcuts the picker would cover.
    watched(&frames, "home at start", &Deadline::after(DEADLINE));
    quit(&mut pair, &finished, &Deadline::after(DEADLINE));
}

/// A signal quits the loop with 128 plus its number, closing nothing
/// first: 143 for SIGTERM and 129 for SIGHUP (`docs/invocation.md`, "Lifecycle").
#[test]
fn a_signal_quits_with_128_plus_its_number() {
    use signal_hook::consts::{SIGHUP, SIGTERM};
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    assert_eq!(feed(&mut lp, vec![Input::Signal(SIGTERM)]), 143);
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    assert_eq!(feed(&mut lp, vec![Input::Signal(SIGHUP)]), 129);
}

/// Two signals queued at once: the loop quits with the first queued one's
/// code, in channel order.
#[test]
fn the_first_queued_signal_wins() {
    use signal_hook::consts::{SIGHUP, SIGTERM};
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    assert_eq!(
        feed(&mut lp, vec![Input::Signal(SIGTERM), Input::Signal(SIGHUP)]),
        143
    );
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    assert_eq!(
        feed(&mut lp, vec![Input::Signal(SIGHUP), Input::Signal(SIGTERM)]),
        129
    );
}

/// A signal while a frame waits for history is held for after the frame:
/// the wait ends as lost at once instead of waiting past it, and the
/// held signal quits the loop next.
#[test]
fn a_signal_ends_a_history_wait_at_once() {
    use signal_hook::consts::SIGTERM;
    let (lp, _) = new_loop(TestBackend::new(60, 12), None);
    let (tx, rx) = mpsc::channel();
    tx.send(Input::Signal(SIGTERM))
        .unwrap_or_else(|err| panic!("send: {err}"));
    // `answer` blocks in `recv`: it runs on a thread of its own and its
    // result arrives through one deadline, so a wait that never ends
    // fails here instead of hanging the suite.
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("lib-signal-wait".to_owned())
        .spawn(move || {
            let mut lp = lp;
            // No command is routed here: only the signal arrives, so no
            // `stream_reopened` ever compares against this target.
            let target = contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned());
            let result = lp.hub.answer(
                &rx,
                "a_1",
                &target,
                &mut lp.app,
                &lp.tick,
                lp.clock.as_ref(),
                lp.tick.armed(),
            );
            done.send((result, lp.hub.stashed().len())).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    let (result, held) = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the history wait to end: {err}"));
    assert_eq!(result, Err(super::hub::LOST.to_owned()));
    assert_eq!(held, 1, "the signal is held for after the frame");
}

/// The signal thread maps each taken signal to [`Input::Signal`] with its
/// number. SIGUSR1 stands in for the watched pair: nothing else in this
/// test binary registers it, so the raise reaches only this thread.
#[test]
fn the_signal_thread_sends_each_taken_signal() {
    use signal_hook::consts::SIGUSR1;
    let (tx, rx) = mpsc::channel();
    let signals = signal_hook::iterator::Signals::new([SIGUSR1])
        .unwrap_or_else(|err| panic!("register: {err}"));
    super::spawn_signal(signals, tx);
    signal_hook::low_level::raise(SIGUSR1).unwrap_or_else(|err| panic!("raise: {err}"));
    match Deadline::after(DEADLINE)
        .recv(&rx)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the signal: {err}"))
    {
        Input::Signal(got) => assert_eq!(got, SIGUSR1),
        Input::Converted { .. } => panic!("the signal thread sent something else"),
        Input::Bytes(_)
        | Input::Hub(_)
        | Input::Connected(..)
        | Input::ConnectFailed(_)
        | Input::Disconnected
        | Input::WriteFailed(_)
        | Input::Resize
        | Input::Files { .. }
        | Input::FindDue(_)
        | Input::Image { .. }
        | Input::Feedback(_)
        | Input::Viewed { .. }
        | Input::Models(_)
        | Input::Install { .. }
        | Input::HooksOfferNames { .. }
        | Input::HooksInstalled { .. }
        | Input::Login { .. }
        | Input::Tick
        | Input::LinkFailed(_)
        | Input::KittyFailed => panic!("the signal thread sent something else"),
    }
}

/// A session draw and live stream do not finish the guard before the
/// launch open has fetched and installed its history.
#[test]
fn attached_frame_waits_for_a_completed_tail_read() {
    let home = fakes::TempDir::new("event-loop-attached-frame");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let diag = Arc::new(diag::diag::Diag::new(
        home.path(),
        diag::diag::Process::Tui,
        diag::diag::Level::Debug,
        clock,
    ));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    lp.app = crate::app::testkit::attached(60, 12);
    let mut seq = 0;
    crate::app::testkit::long_turns(&mut lp.app, &mut seq, 1);
    let (stream, _peer) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    lp.hub.store(stream);
    lp.timing = crate::timing::Timing::new(diag);
    lp.attached_frame = lp.timing.attached_frame();
    let (_tx, rx) = mpsc::channel();
    assert_eq!(
        (lp.frame_inner(&rx)).expect("event loop result succeeds"),
        None
    );
    assert!(
        lp.attached_frame.is_some(),
        "a session draw before the open tail read leaves the guard open"
    );
    crate::timing::discard(lp.attached_frame.take());
    let path = home
        .path()
        .join("logs")
        .join(format!("tui-{}.log", std::process::id()));
    // `docs/state.md`, "What each part holds" ends the scope only at the installed-history draw.
    assert!(!path.exists(), "no completed tail read means no line");
}

/// A home frame with a hub stream does not finish the attached-frame
/// guard; loop teardown discards it without a line.
#[test]
fn attached_frame_waits_for_an_attached_session() {
    let home = fakes::TempDir::new("event-loop-attached-frame-home");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let diag = Arc::new(diag::diag::Diag::new(
        home.path(),
        diag::diag::Process::Tui,
        diag::diag::Level::Debug,
        clock,
    ));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    let (stream, _peer) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    lp.hub.store(stream);
    lp.timing = crate::timing::Timing::new(diag);
    lp.attached_frame = lp.timing.attached_frame();
    let (_tx, rx) = mpsc::channel();
    assert_eq!(
        (lp.frame_inner(&rx)).expect("event loop result succeeds"),
        None
    );
    assert!(
        lp.attached_frame.is_some(),
        "a home draw does not stop the guard"
    );
    crate::timing::discard(lp.attached_frame.take());
    let path = home
        .path()
        .join("logs")
        .join(format!("tui-{}.log", std::process::id()));
    // `docs/state.md`, "What each part holds" ends the scope at a draw holding attached-session history.
    assert!(!path.exists(), "a home frame writes no attached-frame line");
}

/// A drawn attached screen with no stream leaves the attached-frame guard
/// open, then discards it at loop teardown.
#[test]
fn attached_frame_is_discarded_without_a_stream() {
    let home = fakes::TempDir::new("event-loop-attached-frame-no-stream");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let diag = Arc::new(diag::diag::Diag::new(
        home.path(),
        diag::diag::Process::Tui,
        diag::diag::Level::Debug,
        clock,
    ));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    lp.app = crate::app::testkit::attached(60, 12);
    let mut seq = 0;
    crate::app::testkit::long_turns(&mut lp.app, &mut seq, 1);
    lp.timing = crate::timing::Timing::new(diag);
    lp.attached_frame = lp.timing.attached_frame();
    let (_tx, rx) = mpsc::channel();
    assert_eq!(
        (lp.frame_inner(&rx)).expect("event loop result succeeds"),
        None
    );
    assert!(
        lp.attached_frame.is_some(),
        "a missing stream leaves the guard open"
    );
    crate::timing::discard(lp.attached_frame.take());
    let path = home
        .path()
        .join("logs")
        .join(format!("tui-{}.log", std::process::id()));
    // `docs/state.md`, "What each part holds": an attach with no stream writes no line.
    assert!(!path.exists(), "no stream means no attached-frame line");
}

/// Typing `/feedback` plus Enter hands the writer the workspace current
/// at submission, the screen's ring, and typed description: the snapshot
/// the worker receives equals the ring as of the `Effect::Feedback`
/// handling.
#[test]
fn feedback_hands_the_screen_ring_to_the_writer() {
    use contract::feedback::FrameShape;
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    lp.app
        .attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    let done = crate::FeedbackDone {
        path: PathBuf::from("/w/fiber-feedback-7.md"),
        link: "https://example.test/new?title=x".to_owned(),
        attach: false,
    };
    let (tx, rx) = mpsc::channel();
    let writer: crate::WriteFeedback = Arc::new(
        move |description: &str,
              workspace: Option<&Path>,
              session: Option<&contract::SessionId>,
              shapes: &[FrameShape]| {
            tx.send((
                description.to_owned(),
                workspace.map(Path::to_path_buf),
                session.cloned(),
                shapes.to_vec(),
            ))
            .unwrap_or_else(|err| panic!("record shapes: {err}"));
            Ok(done.clone())
        },
    );
    lp.app.set_feedback(Some(writer));
    lp.screen
        .draw(&mut lp.app, None)
        .unwrap_or_else(|err| panic!("draw: {err}"));
    let want = lp.screen.frame_shapes();
    assert!(!want.is_empty(), "the draw captured a frame");
    let mut events: Vec<crate::keys::Event> = "/feedback hi"
        .chars()
        .map(|ch| crate::keys::Event::Key(crate::keys::Key::Char(ch)))
        .collect();
    events.push(crate::keys::Event::Key(crate::keys::Key::Enter));
    assert_eq!(
        (lp.handle_events_inner(events)).expect("event loop result succeeds"),
        None
    );
    let (description, workspace, session, shapes) =
        Deadline::after(DEADLINE).recv_or_fail(&rx, "feedback shapes");
    assert_eq!(description, "hi");
    assert_eq!(workspace, Some(PathBuf::from("/w")));
    assert_eq!(
        session,
        Some(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()))
    );
    assert_eq!(shapes, want);
}

#[test]
fn loop_exit_cause_displays_family_and_optional_source() {
    for family in [
        "terminal: could not send an image to the terminal",
        "terminal: could not draw the screen",
        "terminal: could not draw the logo",
        "terminal: could not take the terminal back",
    ] {
        let sourceless = super::ExitCause::new(family, None);
        assert_eq!(sourceless.to_string(), family);

        let sourced = super::ExitCause::new(family, Some(io::Error::other("write failed")));
        assert_eq!(sourced.to_string(), format!("{family}: write failed"));
    }
}

#[test]
fn frame_draw_failure_carries_source_and_io_failed_code() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    lp.screen_fault = Some(ScreenFault::Frame);
    let (_tx, rx) = mpsc::channel();

    let cause = lp.frame_inner(&rx).expect_err("injected frame draw fails");
    assert_eq!(
        cause.to_string(),
        "terminal: could not draw the screen: injected screen failure"
    );
    assert_eq!(
        super::Error::LoopExit(io::Error::other(cause)).code(),
        contract::ErrorCode::IoFailed
    );
}

#[test]
fn resize_failure_carries_screen_draw_cause() {
    let pair = open();
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), Some(pair.slave));
    lp.screen_fault = Some(ScreenFault::Resize);

    let cause = lp
        .handle_inner(Input::Resize)
        .expect_err("injected resize fails");
    assert_eq!(
        cause.to_string(),
        "terminal: could not draw the screen: injected screen failure"
    );
}

#[test]
fn logo_tty_write_failure_carries_logo_cause() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    let (reader, writer) = UnixStream::pair().unwrap_or_else(|err| panic!("pipe pair: {err}"));
    drop(reader);
    lp.tty = File::from(std::os::fd::OwnedFd::from(writer));

    let cause = lp
        .logo_write(
            crate::graphics::logo::Protocol::Iterm,
            crate::graphics::logo::After {
                bytes: b"logo".to_vec(),
                repaint: false,
            },
        )
        .expect_err("the full terminal rejects the logo write");
    let message = cause.to_string();
    assert!(
        message.starts_with("terminal: could not draw the logo: "),
        "cause includes its logo family and write source: {message}"
    );
    assert!(
        std::error::Error::source(&cause).is_some(),
        "a tty write failure retains its source"
    );
    assert_eq!(
        super::Error::LoopExit(io::Error::other(cause)).code(),
        contract::ErrorCode::IoFailed
    );
}

#[test]
fn logo_repaint_and_draw_failures_carry_logo_cause() {
    for fault in [ScreenFault::LogoRepaint, ScreenFault::LogoDraw] {
        let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
        lp.logo.after_frame(
            crate::graphics::logo::Protocol::Iterm,
            Some(ratatui::layout::Rect::new(0, 0, 32, 4)),
            false,
            false,
            Some((
                crate::graphics::logo::Tint {
                    wave: (1, 2, 3),
                    stops: [(1, 2, 3); 5],
                },
                [0, 0, 0],
            )),
        );
        lp.screen_fault = Some(fault);

        let cause = lp
            .logo_step()
            .expect_err("injected logo screen operation fails");
        assert_eq!(
            cause.to_string(),
            "terminal: could not draw the logo: injected screen failure"
        );
    }
}

#[test]
fn consuming_model_error_starts_queued_read() {
    let (read, started_rx, release_tx) = crate::catalogue::controlled_read();
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    lp.model_reader = crate::catalogue::Reader::new(Some(read));
    let (tx, rx) = mpsc::channel();
    lp.files_out = tx.clone();

    lp.model_reader.ask(crate::Refresh::Cached, &tx);
    let first = Deadline::after(DEADLINE)
        .recv(&started_rx)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the first read to start: {err}"));
    assert_eq!(first, crate::Refresh::Cached);
    lp.model_reader.ask(crate::Refresh::Stale, &tx);

    release_tx
        .send(Err("the first read failed".to_owned()))
        .expect("the first read is waiting for its error");
    let answer = Deadline::after(DEADLINE)
        .recv(&rx)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the first error answer: {err}"));
    let Input::Models(Err(error)) = &answer else {
        panic!("the first read answers with Input::Models(Err)");
    };
    assert_eq!(error, "the first read failed");
    assert_eq!(
        lp.handle_inner(answer)
            .expect("the loop consumes a failed model read"),
        None
    );

    let queued = Deadline::after(DEADLINE)
        .recv(&started_rx)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the queued read to start: {err}"));
    assert_eq!(queued, crate::Refresh::Stale);
    release_tx
        .send(Ok(Catalogue::default()))
        .expect("the queued read is waiting for its answer");
    let queued_answer = Deadline::after(DEADLINE)
        .recv(&rx)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the queued read's answer: {err}"));
    assert!(matches!(queued_answer, Input::Models(Ok(_))));
}

/// Screen frames and synchronous Loop writes share a PTY slave. The test drains
/// its master into `Sink` before comparing each settled frame, so cell, cursor,
/// clear, synchronized-output and raw Loop bytes enter one captured stream.
/// `app::links::raw_links` computes click targets but emits no OSC 8, and this
/// TUI has no scroll-region writer. The fixture enters the Loop directly, so
/// terminal setup, restore and exit-resume writes are outside the stream.
/// Clipboard and editor handover use separate routes. The asynchronous Kitty
/// image writer uses a cloned tty; neither route runs in this scroll fixture.
struct DifferentialBackend<W: Write = Sink> {
    grid: TestBackend,
    output: crate::screen::FrameBackend<W>,
}

fn infallible<T>(result: Result<T, std::convert::Infallible>) -> T {
    match result {
        Ok(value) => value,
        Err(never) => match never {},
    }
}

impl<W: Write> Backend for DifferentialBackend<W> {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
    {
        let cells: Vec<_> = content.map(|(x, y, cell)| (x, y, cell.clone())).collect();
        infallible(
            self.grid
                .draw(cells.iter().map(|(x, y, cell)| (*x, *y, cell))),
        );
        self.output
            .draw(cells.iter().map(|(x, y, cell)| (*x, *y, cell)))
    }

    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        infallible(self.grid.hide_cursor());
        self.output.hide_cursor()
    }

    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        infallible(self.grid.show_cursor());
        self.output.show_cursor()
    }

    fn get_cursor_position(&mut self) -> Result<ratatui::layout::Position, Self::Error> {
        Ok(infallible(self.grid.get_cursor_position()))
    }

    fn set_cursor_position<P: Into<ratatui::layout::Position>>(
        &mut self,
        position: P,
    ) -> Result<(), Self::Error> {
        let position = position.into();
        infallible(self.grid.set_cursor_position(position));
        self.output.set_cursor_position(position)
    }

    fn clear(&mut self) -> Result<(), Self::Error> {
        infallible(self.grid.clear());
        self.output.clear()
    }

    fn clear_region(&mut self, clear_type: ratatui::backend::ClearType) -> Result<(), Self::Error> {
        infallible(self.grid.clear_region(clear_type));
        self.output.clear_region(clear_type)
    }

    fn size(&self) -> Result<ratatui::layout::Size, Self::Error> {
        Ok(infallible(self.grid.size()))
    }

    fn window_size(&mut self) -> Result<ratatui::backend::WindowSize, Self::Error> {
        Ok(infallible(self.grid.window_size()))
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        infallible(self.grid.flush());
        self.output.flush()
    }
}

impl<W: Write> crate::screen::SyncEmit for DifferentialBackend<W> {
    fn emit(&mut self, begin: bool) -> Result<(), Self::Error> {
        crate::screen::SyncEmit::emit(&mut self.output, begin)
    }
}

fn vt100_color(color: ratatui::style::Color) -> vt100::Color {
    use ratatui::style::Color;
    match color {
        Color::Reset => vt100::Color::Default,
        Color::Indexed(index) => vt100::Color::Idx(index),
        Color::Rgb(red, green, blue) => vt100::Color::Rgb(red, green, blue),
        Color::Black => vt100::Color::Idx(0),
        Color::Red => vt100::Color::Idx(1),
        Color::Green => vt100::Color::Idx(2),
        Color::Yellow => vt100::Color::Idx(3),
        Color::Blue => vt100::Color::Idx(4),
        Color::Magenta => vt100::Color::Idx(5),
        Color::Cyan => vt100::Color::Idx(6),
        Color::Gray => vt100::Color::Idx(7),
        Color::DarkGray => vt100::Color::Idx(8),
        Color::LightRed => vt100::Color::Idx(9),
        Color::LightGreen => vt100::Color::Idx(10),
        Color::LightYellow => vt100::Color::Idx(11),
        Color::LightBlue => vt100::Color::Idx(12),
        Color::LightMagenta => vt100::Color::Idx(13),
        Color::LightCyan => vt100::Color::Idx(14),
        Color::White => vt100::Color::Idx(15),
    }
}

fn compare_grids(
    glyph_grid: &ratatui::buffer::Buffer,
    style_grid: &ratatui::buffer::Buffer,
    terminal: &vt100::Screen,
    seed: u64,
    step: &str,
) -> Result<(), String> {
    let (rows, columns) = terminal.size();
    if (columns, rows) != (glyph_grid.area.width, glyph_grid.area.height) {
        return Err(format!(
            "seed={seed} step={step}: replay geometry ({columns}, {rows}) differs from Fiber grid ({}, {})",
            glyph_grid.area.width, glyph_grid.area.height
        ));
    }
    if style_grid.area != glyph_grid.area {
        return Err(format!(
            "seed={seed} step={step}: style grid area {:?} differs from Fiber glyph grid {:?}",
            style_grid.area, glyph_grid.area
        ));
    }

    for y in 0..rows {
        let fiber_row = (0..columns)
            .map(|x| {
                let symbol = glyph_grid[(x, y)].symbol();
                if symbol.is_empty() { " " } else { symbol }
            })
            .collect::<Vec<_>>()
            .concat();
        let terminal_row = (0..columns)
            .map(|x| {
                terminal.cell(y, x).map_or(" ", |cell| {
                    if cell.contents().is_empty() {
                        " "
                    } else {
                        cell.contents()
                    }
                })
            })
            .collect::<Vec<_>>()
            .concat();
        let mut skip_continuations_until = 0;
        for x in 0..columns {
            if x < skip_continuations_until {
                continue;
            }
            let expected_glyph = glyph_grid[(x, y)].symbol();
            let width = u16::try_from(crate::format::width(expected_glyph))
                .expect("a rendered grapheme fits in a terminal row");
            if width >= 2 {
                // The terminal paints a wide symbol's continuation with its lead cell.
                skip_continuations_until = x.saturating_add(width);
            }
            let expected_symbol = if expected_glyph.is_empty() {
                " "
            } else {
                expected_glyph
            };
            let actual = terminal
                .cell(y, x)
                .unwrap_or_else(|| panic!("vt100 has no cell at ({x}, {y})"));
            let actual_symbol = if actual.contents().is_empty() {
                " "
            } else {
                actual.contents()
            };
            let glyph_matches =
                expected_glyph.chars().count() > 1 || expected_symbol == actual_symbol;
            let expected_cell_style = &style_grid[(x, y)];
            let modifiers = expected_cell_style.modifier;
            let fiber_style = (
                vt100_color(expected_cell_style.fg),
                vt100_color(expected_cell_style.bg),
                modifiers.contains(ratatui::style::Modifier::BOLD),
                modifiers.contains(ratatui::style::Modifier::DIM),
                modifiers.contains(ratatui::style::Modifier::REVERSED),
            );
            let terminal_style = (
                actual.fgcolor(),
                actual.bgcolor(),
                actual.bold(),
                actual.dim(),
                actual.inverse(),
            );
            let style_matches = fiber_style == terminal_style;
            if !glyph_matches || !style_matches {
                return Err(format!(
                    "seed={seed} step={step}: first mismatch at row={y} col={x}: Fiber={expected_symbol:?} terminal={actual_symbol:?} style_matches={style_matches} Fiber style={fiber_style:?} terminal style={terminal_style:?}\n  Fiber row: {fiber_row}\n  vt100 row: {terminal_row}"
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn differential_comparison_exempts_equal_width_graphemes_and_checks_following_cells() {
    use ratatui::buffer::CellWidth as _;

    let fiber_width = crate::format::width("स्ते");
    let symbol_width = usize::from("स्ते".cell_width());
    assert_eq!(
        (fiber_width, symbol_width),
        (2, 2),
        "Fiber and symbol widths agree at two columns for स्ते"
    );

    let area = ratatui::layout::Rect::new(0, 0, 16, 1);
    let mut glyphs = ratatui::buffer::Buffer::empty(area);
    glyphs[(0, 0)].set_symbol("A");
    glyphs[(1, 0)].set_symbol("e\u{301}");
    glyphs[(2, 0)].set_symbol("2");
    glyphs[(3, 0)].set_symbol("a\u{301}\u{302}");
    glyphs[(4, 0)].set_symbol("3");
    glyphs[(5, 0)].set_symbol("👩\u{200d}💻");
    glyphs[(5, 0)].fg = ratatui::style::Color::Red;
    glyphs[(7, 0)].set_symbol("漢");
    glyphs[(7, 0)].fg = ratatui::style::Color::Blue;
    glyphs[(9, 0)].set_symbol("W");
    glyphs[(10, 0)].set_symbol("abc");
    glyphs[(13, 0)].set_symbol("Q");
    assert_eq!(glyphs[(1, 0)].symbol().chars().count(), 2);
    assert_eq!(glyphs[(3, 0)].symbol().chars().count(), 3);
    assert_eq!(glyphs[(5, 0)].symbol().cell_width(), 2);
    assert_eq!(crate::format::width("👩‍💻"), 2);
    assert_eq!(crate::format::width("漢"), 2);
    assert_eq!(crate::format::width("abc"), 3);
    let styles = glyphs.clone();

    let replay = |changed_marker: Option<u16>| {
        let mut parser = vt100::Parser::new(1, 16, 0);
        parser.process(
            b"\x1b[1;1HA\x1b[1;2Hx\x1b[1;3H2\x1b[1;4Hy\x1b[1;5H3\x1b[1;6H\x1b[31mxy\x1b[0m\x1b[1;8H\x1b[34m\xE6\xBC\xA2\x1b[0m\x1b[1;10HW\x1b[1;11Habc\x1b[1;14HQ",
        );
        if let Some(column) = changed_marker {
            let overwrite = format!("\x1b[1;{}HX", column + 1);
            parser.process(overwrite.as_bytes());
        }
        parser
    };

    compare_grids(
        &glyphs,
        &styles,
        replay(None).screen(),
        4058,
        "grapheme fixture",
    )
    .expect("multi-code-point text and wide-symbol continuation styles are exempt");
    for column in [2, 4, 7, 9, 13] {
        let mismatch = compare_grids(
            &glyphs,
            &styles,
            replay(Some(column)).screen(),
            4058,
            "shifted following marker",
        )
        .expect_err("a marker outside the skipped cells must be compared");
        assert!(
            mismatch.contains(&format!("row=0 col={column}")),
            "reports the first following-cell mismatch at column {column}: {mismatch}"
        );
    }
    let mismatch = compare_grids(
        &glyphs,
        &styles,
        replay(Some(7)).screen(),
        4058,
        "single-code-point wide lead text",
    )
    .expect_err("single-code-point wide lead text remains compared");
    assert!(
        mismatch.contains("row=0 col=7"),
        "reports its lead: {mismatch}"
    );

    let mut changed_styles = styles.clone();
    changed_styles[(5, 0)].fg = ratatui::style::Color::Green;
    let mismatch = compare_grids(
        &glyphs,
        &changed_styles,
        replay(None).screen(),
        4058,
        "multi-code-point lead style",
    )
    .expect_err("multi-code-point lead style remains compared");
    assert!(
        mismatch.contains("row=0 col=5"),
        "reports its lead: {mismatch}"
    );
    assert!(
        mismatch.contains("Fiber style="),
        "reports both styles: {mismatch}"
    );

    let mut changed_styles = styles.clone();
    changed_styles[(7, 0)].fg = ratatui::style::Color::Red;
    let mismatch = compare_grids(
        &glyphs,
        &changed_styles,
        replay(None).screen(),
        4058,
        "single-code-point wide lead style",
    )
    .expect_err("single-code-point wide lead style remains compared");
    assert!(
        mismatch.contains("row=0 col=7"),
        "reports its lead: {mismatch}"
    );
    let split_area = ratatui::layout::Rect::new(0, 0, 4, 1);
    let mut split_glyphs = ratatui::buffer::Buffer::empty(split_area);
    let split_grapheme = "स\u{94d}त\u{947}";
    let split_width = u16::try_from(crate::format::width(split_grapheme))
        .expect("a rendered grapheme fits in a terminal row");
    split_glyphs[(0, 0)].set_symbol(split_grapheme);
    split_glyphs[(split_width, 0)].set_symbol("M");
    let split_styles = split_glyphs.clone();
    let split_replay = |changed_marker: bool| {
        let mut parser = vt100::Parser::new(1, 4, 0);
        let output = format!(
            "\x1b[1;1H{split_grapheme}\x1b[1;{}H{}",
            split_width.saturating_add(1),
            if changed_marker { "X" } else { "M" }
        );
        parser.process(output.as_bytes());
        parser
    };
    compare_grids(
        &split_glyphs,
        &split_styles,
        split_replay(false).screen(),
        4058,
        "vt100 splits a Fiber grapheme",
    )
    .expect("the remaining grapheme text is not a following Fiber cell");
    let mismatch = compare_grids(
        &split_glyphs,
        &split_styles,
        split_replay(true).screen(),
        4058,
        "split grapheme with shifted marker",
    )
    .expect_err("the marker after a split grapheme must still be compared");
    assert!(
        mismatch.contains(&format!("row=0 col={split_width}")),
        "reports the marker at Fiber's column: {mismatch}"
    );
}

fn capture_pty_output(
    pair: &RustixPty,
    sink: &Sink,
    replayed: usize,
    step: &str,
) -> Result<(), String> {
    let bytes = pair.drain.drained(replayed, step);
    if !bytes.is_empty() {
        let mut output = sink.clone();
        output
            .write_all(&bytes)
            .map_err(|error| format!("capture PTY output at {step}: {error}"))?;
    }
    Ok(())
}

fn compare_captured_frame<W: Write>(
    lp: &Loop<DifferentialBackend<W>>,
    pair: &RustixPty,
    sink: &Sink,
    parser: &mut vt100::Parser,
    replayed: &mut usize,
    seed: u64,
    step: &str,
) -> Result<(), String> {
    capture_pty_output(pair, sink, *replayed, step)?;
    let bytes = sink.bytes();
    parser.process(&bytes[*replayed..]);
    *replayed = bytes.len();
    let painted = lp
        .screen
        .painted_last()
        .expect("a settled screen has a last rendered frame");
    compare_grids(&painted, &painted, parser.screen(), seed, step)
}

#[test]
fn seeded_scroll_oracle_matches_a_settled_frame() {
    let seed = 4058;
    let pair = rustix_pty(60, 12);
    let sink = Sink::default();
    let backend = DifferentialBackend {
        grid: TestBackend::new(60, 12),
        output: crate::screen::backend(
            pair.terminal
                .try_clone()
                .unwrap_or_else(|err| panic!("clone pty output: {err}")),
        ),
    };
    let tty = pair
        .terminal
        .try_clone()
        .unwrap_or_else(|err| panic!("clone pty tty: {err}"));
    let (mut lp, _) = new_loop_at(backend, Some(tty), 60, 12);
    let (_tx, rx) = mpsc::channel();
    let mut parser = vt100::Parser::new(12, 60, 0);
    let mut replayed = 0;

    assert_eq!(
        lp.step(Input::Bytes(b"hi".to_vec()), &rx)
            .expect("the test step draws"),
        None
    );
    compare_captured_frame(
        &lp,
        &pair,
        &sink,
        &mut parser,
        &mut replayed,
        seed,
        "initial",
    )
    .unwrap_or_else(|error| panic!("{error}"));

    let mut broken_grid = lp
        .screen
        .painted_last()
        .expect("a settled screen has a last rendered frame");
    let original = broken_grid[(0, 0)].symbol().to_owned();
    let wrong_symbol = if original == "\u{e000}" {
        "\u{e001}"
    } else {
        "\u{e000}"
    };
    broken_grid[(0, 0)].set_symbol(wrong_symbol);
    let mismatch = compare_grids(
        &broken_grid,
        &broken_grid,
        parser.screen(),
        seed,
        "broken symbol",
    )
    .expect_err("a deliberately broken grid must fail the differential oracle");
    assert!(
        mismatch.contains("first mismatch at row=0 col=0"),
        "mismatch points at the first cell and frame: {mismatch}"
    );

    broken_grid[(0, 0)].set_symbol(&original);
    let original_fg = broken_grid[(0, 0)].fg;
    broken_grid[(0, 0)].fg = if original_fg == ratatui::style::Color::Reset {
        ratatui::style::Color::White
    } else {
        ratatui::style::Color::Reset
    };
    let mismatch = compare_grids(
        &broken_grid,
        &broken_grid,
        parser.screen(),
        seed,
        "broken style",
    )
    .expect_err("a deliberately broken style must fail the differential oracle");
    assert!(
        mismatch.contains("style_matches=false"),
        "mismatch reports a style difference: {mismatch}"
    );
}

/// A deterministic generator whose output does not depend on thread scheduling.
struct ScrollRng(u64);

impl ScrollRng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    }

    fn index(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(bound).expect("bound fits u64"))
            .expect("index fits usize")
    }
}

/// One production Loop with its test grid, shared output capture and terminal replay.
struct ScrollOracle {
    seed: u64,
    step: usize,
    lp: Loop<DifferentialBackend<File>>,
    sink: Sink,
    parser: vt100::Parser,
    replayed: usize,
    pair: RustixPty,
}

impl ScrollOracle {
    fn new(seed: u64, width: u16, height: u16) -> Self {
        let pair = rustix_pty(width, height);
        let sink = Sink::default();
        let backend = DifferentialBackend {
            grid: TestBackend::new(width, height),
            output: crate::screen::backend(
                pair.terminal
                    .try_clone()
                    .unwrap_or_else(|err| panic!("clone pty output: {err}")),
            ),
        };
        let tty = pair
            .terminal
            .try_clone()
            .unwrap_or_else(|err| panic!("clone pty tty: {err}"));
        let (lp, _) = new_loop_at(backend, Some(tty), width, height);
        Self {
            seed,
            step: 0,
            lp,
            sink,
            parser: vt100::Parser::new(height, width, 0),
            replayed: 0,
            pair,
        }
    }

    fn compare(&mut self, action: &str) {
        self.step = self.step.saturating_add(1);
        let step = format!("{} {action}", self.step);
        compare_captured_frame(
            &self.lp,
            &self.pair,
            &self.sink,
            &mut self.parser,
            &mut self.replayed,
            self.seed,
            &step,
        )
        .unwrap_or_else(|error| panic!("{error}"));
    }

    fn settle(&mut self, input: Input, action: &str) {
        let (_tx, rx) = mpsc::channel();
        let result = self
            .lp
            .step(input, &rx)
            .unwrap_or_else(|cause| panic!("seed={} step={action}: {cause}", self.seed));
        assert_eq!(result, None, "seed={} step={action} continues", self.seed);
        self.compare(action);
    }

    /// Folds one hub batch as the production Loop does, then checks its settled frame.
    fn settle_hub_batch(&mut self, lines: Vec<Line>, action: &str) {
        let (_tx, rx) = mpsc::channel();
        self.lp.app.begin_batch();
        for line in lines {
            let result = self
                .lp
                .handle(Input::Hub(line))
                .unwrap_or_else(|cause| panic!("seed={} step={action}: {cause}", self.seed));
            assert_eq!(result, None, "seed={} step={action} continues", self.seed);
        }
        self.lp.app.end_batch();
        let result = self
            .lp
            .frame(&rx)
            .unwrap_or_else(|cause| panic!("seed={} step={action}: {cause}", self.seed));
        assert_eq!(result, None, "seed={} step={action} continues", self.seed);
        self.compare(action);
    }

    fn resize(&mut self, width: u16, height: u16) {
        rustix::termios::tcsetwinsize(
            &self.pair.terminal,
            rustix::termios::Winsize {
                ws_col: width,
                ws_row: height,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        )
        .unwrap_or_else(|err| panic!("seed={} resize pty: {err}", self.seed));
        self.lp.screen.backend_mut().grid = TestBackend::new(width, height);
        self.parser.screen_mut().set_size(height, width);
        self.settle(Input::Resize, &format!("resize {width}x{height}"));
    }
}

fn scroll_line(
    session: &str,
    sequence: &mut u64,
    kind: &str,
    action: Option<&str>,
    payload: serde_json::Value,
) -> Line {
    let mut envelope = crate::app::testkit::envelope(session, kind, payload);
    envelope.ts = *sequence;
    envelope.seq = Some(contract::Seq(*sequence));
    envelope.action_id = action.map(|id| contract::ActionId(id.to_owned()));
    *sequence = sequence.saturating_add(1);
    Line::Session(envelope)
}

fn scroll_transcript(count: usize, rng: &mut ScrollRng, sequence: &mut u64) -> Vec<Line> {
    const FRAGMENTS: [&str; 6] = [
        "café e\u{301}",
        "漢字かなカナ",
        "Ελληνικά",
        "العَرَبِيَّة",
        "नमस्ते",
        "👩‍💻 ☀️",
    ];
    let session = "s_aaaaaaaaaaaaaaaa";
    let mut lines = Vec::with_capacity(count.saturating_mul(5));
    for index in 0..count {
        let action = format!("a_m{index}");
        let prompt = format!(
            "Question {index}: {} {}",
            FRAGMENTS[rng.index(FRAGMENTS.len())],
            FRAGMENTS[rng.index(FRAGMENTS.len())]
        );
        let reply = format!(
            "Answer {index}: {} — {} {}",
            FRAGMENTS[rng.index(FRAGMENTS.len())],
            FRAGMENTS[rng.index(FRAGMENTS.len())],
            FRAGMENTS[rng.index(FRAGMENTS.len())]
        );
        lines.push(scroll_line(
            session,
            sequence,
            "turn_started",
            None,
            serde_json::json!({"input": [{"type":"message", "source":"driver",
                "content":[{"type":"text", "text":prompt}]}]}),
        ));
        lines.push(scroll_line(
            session,
            sequence,
            "assistant_message_started",
            Some(&action),
            serde_json::json!({}),
        ));
        lines.push(scroll_line(
            session,
            sequence,
            "assistant_message_delta",
            Some(&action),
            serde_json::json!({"text":reply}),
        ));
        lines.push(scroll_line(
            session,
            sequence,
            "assistant_message_completed",
            Some(&action),
            serde_json::json!({"outcome":"completed"}),
        ));
        lines.push(scroll_line(
            session,
            sequence,
            "turn_completed",
            None,
            serde_json::json!({"outcome":"completed"}),
        ));
    }
    lines
}

fn append_scroll_transcript(
    oracle: &mut ScrollOracle,
    count: usize,
    rng: &mut ScrollRng,
    sequence: &mut u64,
) {
    let session = "s_aaaaaaaaaaaaaaaa";
    let lines = scroll_transcript(count, rng, sequence);
    oracle
        .lp
        .app
        .attach(contract::SessionId(session.to_owned()));
    oracle.settle_hub_batch(lines, &format!("{count}-message transcript"));
}

/// How long one assertion read waits for the drain pump to move a settled
/// frame's bytes out of the PTY queue: a hang guard, not a timing assertion.
/// The 120 s harness kill stays the outermost bound.
const PTY_DRAIN_WAIT: Duration = Duration::from_secs(30);

/// One drain pass: `read` moves every waiting byte, then the generation the
/// test asked for is reported drained. The request is read before the pass:
/// one that arrives while `read` runs may follow writes this pass missed, so
/// it waits for the next pass, which its wake byte starts. Each flag has one
/// writer, so no update is ever lost. False when `read` failed.
fn drain_pass(
    want: &std::sync::atomic::AtomicU64,
    done: &std::sync::atomic::AtomicU64,
    read: impl FnOnce() -> bool,
) -> bool {
    use std::sync::atomic::Ordering::SeqCst;
    let generation = want.load(SeqCst);
    if !read() {
        return false;
    }
    if generation != 0 {
        done.store(generation, SeqCst);
    }
    true
}

#[test]
fn a_drain_asked_for_during_a_pass_is_reported_by_the_next_one() {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    let want = AtomicU64::new(0);
    let done = AtomicU64::new(0);
    assert!(drain_pass(&want, &done, || {
        want.store(1, SeqCst);
        true
    }));
    assert_eq!(done.load(SeqCst), 0, "this pass may have missed bytes");
    assert!(drain_pass(&want, &done, || true));
    assert_eq!(done.load(SeqCst), 1);
}

/// The draining reader behind a test PTY master.
///
/// macOS holds at most 1024 bytes in the PTY queue with no reader, so a
/// frame's blocking `write_all` stalls until the test side reads. The pump
/// thread starts before the first frame write and moves every byte into
/// `collected`, which the assertion reads below consume; the writer never
/// blocks. The pump stops when the test releases it: the test owns the
/// release pipe's write end, and dropping it (pass or panic) releases the
/// pump too, which the test then joins.
struct PtyDrain {
    collected: Arc<Mutex<Vec<u8>>>,
    release: Option<std::os::fd::OwnedFd>,
    reader: Option<std::thread::JoinHandle<()>>,
    /// Next drain generation: the test hands one out per assertion read.
    next: Arc<std::sync::atomic::AtomicU64>,
    /// Generation the test asked the pump to drain (0 = none). The test
    /// is the only writer.
    want: Arc<std::sync::atomic::AtomicU64>,
    /// Generation the pump drained. The pump is the only writer.
    done: Arc<std::sync::atomic::AtomicU64>,
    /// Wakes the pump's poll so a parked pump drains on request.
    wake: std::os::fd::OwnedFd,
}

impl PtyDrain {
    /// Starts the pump draining `master` before the first frame write.
    fn spawn(master: &std::os::fd::OwnedFd) -> Self {
        use std::os::fd::AsFd as _;

        let reader = master
            .as_fd()
            .try_clone_to_owned()
            .unwrap_or_else(|err| panic!("dup pty master: {err}"));
        let (release_read, release) =
            rustix::pipe::pipe().unwrap_or_else(|err| panic!("open pty drain release: {err}"));
        let (wake_read, wake) =
            rustix::pipe::pipe().unwrap_or_else(|err| panic!("open pty drain wake: {err}"));
        // Nonblocking like the master: a poll wakeup with no byte waiting
        // ends the consume loop instead of hanging the pump.
        let wake_flags = rustix::fs::fcntl_getfl(&wake_read)
            .unwrap_or_else(|err| panic!("read pty drain wake flags: {err}"));
        rustix::fs::fcntl_setfl(&wake_read, wake_flags | rustix::fs::OFlags::NONBLOCK)
            .unwrap_or_else(|err| panic!("set pty drain wake nonblocking: {err}"));
        let collected = Arc::new(Mutex::new(Vec::new()));
        let pump = collected.clone();
        let want = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let done = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let pump_want = want.clone();
        let pump_done = done.clone();
        let reader = std::thread::Builder::new()
            .name("pty-drain".to_owned())
            .spawn(move || {
                let mut chunk = [0u8; 8192];
                loop {
                    let mut fds = [
                        rustix::event::PollFd::new(&reader, rustix::event::PollFlags::IN),
                        rustix::event::PollFd::new(&release_read, rustix::event::PollFlags::IN),
                        rustix::event::PollFd::new(&wake_read, rustix::event::PollFlags::IN),
                    ];
                    match rustix::event::poll(&mut fds, None) {
                        Err(rustix::io::Errno::INTR) => continue,
                        Err(_) => return,
                        Ok(_) => {}
                    }
                    if !fds[1].revents().is_empty() {
                        return;
                    }
                    if !fds[2].revents().is_empty() {
                        // Consume the wake bytes: one per drain request.
                        // The read end is nonblocking, so a wakeup with no
                        // byte waiting ends the loop instead of hanging.
                        let mut one = [0u8; 64];
                        loop {
                            match rustix::io::read(&wake_read, &mut one) {
                                Ok(_) => continue,
                                Err(rustix::io::Errno::INTR) => continue,
                                Err(rustix::io::Errno::AGAIN) => break,
                                Err(_) => return,
                            }
                        }
                    }
                    let pass = drain_pass(&pump_want, &pump_done, || {
                        // One lock hold dequeues every available byte into
                        // the buffer: the dup is nonblocking, so read
                        // returns instead of waiting.
                        let Ok(mut held) = pump.lock() else {
                            return false;
                        };
                        loop {
                            match rustix::io::read(&reader, &mut chunk) {
                                Ok(0) => return false,
                                Ok(count) => held.extend_from_slice(&chunk[..count]),
                                Err(rustix::io::Errno::INTR) => continue,
                                Err(rustix::io::Errno::AGAIN) => return true,
                                Err(_) => return false,
                            }
                        }
                    });
                    if !pass {
                        return;
                    }
                }
            })
            .unwrap_or_else(|err| panic!("spawn pty drain: {err}"));
        Self {
            collected,
            release: Some(release),
            reader: Some(reader),
            next: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            want,
            done,
            wake,
        }
    }

    #[track_caller]
    fn lock_collected(&self, step: &str) -> std::sync::MutexGuard<'_, Vec<u8>> {
        match self.collected.lock() {
            Ok(held) => held,
            Err(_) => panic!("PTY drain lock poisoned at {step}"),
        }
    }

    /// The bytes the pump drained since `replayed`: the test hands the
    /// pump a drain generation after its step's writes finished, wakes it,
    /// and waits until the pump reports that generation drained. The pump
    /// is the only reader, so the pass past the request collects every
    /// byte the step wrote; the snapshot never asks the kernel how many
    /// bytes the queue holds. Fails naming `step` past the drain wait.
    #[track_caller]
    fn drained(&self, replayed: usize, step: &str) -> Vec<u8> {
        use std::sync::atomic::Ordering::SeqCst;
        let generation = self.next.fetch_add(1, SeqCst) + 1;
        self.want.store(generation, SeqCst);
        let wake = [1u8; 1];
        loop {
            match rustix::io::write(&self.wake, &wake) {
                Ok(_) => break,
                Err(rustix::io::Errno::INTR) => continue,
                Err(err) => panic!("wake pty drain at {step}: {err}"),
            }
        }
        let wait = Deadline::after(Duration::from_secs(30));
        loop {
            if self.done.load(SeqCst) == generation {
                break;
            }
            if wait.left().is_zero() {
                panic!("waited {PTY_DRAIN_WAIT:?} for the PTY drain at {step}");
            }
            std::thread::yield_now();
        }
        let held = self.lock_collected(step);
        held[replayed..].to_vec()
    }
}

impl Drop for PtyDrain {
    fn drop(&mut self) {
        // Drop the write end first: the pump's read end sees end of file
        // and returns, so the join below always terminates, on pass or panic.
        self.release.take();
        if let Some(reader) = self.reader.take() {
            // The pump returns on every path instead of panicking, so the
            // join carries no payload the test could report.
            drop(reader.join());
        }
    }
}

struct RustixPty {
    terminal: File,
    drain: PtyDrain,
}

fn rustix_pty(width: u16, height: u16) -> RustixPty {
    use std::os::unix::ffi::OsStrExt as _;

    let master =
        rustix::pty::openpt(rustix::pty::OpenptFlags::RDWR | rustix::pty::OpenptFlags::NOCTTY)
            .unwrap_or_else(|err| panic!("open rustix pty: {err}"));
    rustix::io::fcntl_setfd(&master, rustix::io::FdFlags::CLOEXEC)
        .unwrap_or_else(|err| panic!("mark pty master close-on-exec: {err}"));
    rustix::pty::grantpt(&master).unwrap_or_else(|err| panic!("grant pty: {err}"));
    rustix::pty::unlockpt(&master).unwrap_or_else(|err| panic!("unlock pty: {err}"));
    let name = rustix::pty::ptsname(&master, Vec::new())
        .unwrap_or_else(|err| panic!("name pty slave: {err}"));
    let path = PathBuf::from(std::ffi::OsStr::from_bytes(name.as_bytes()));
    let terminal = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap_or_else(|err| panic!("open pty slave: {err}"));
    rustix::termios::tcsetwinsize(
        &terminal,
        rustix::termios::Winsize {
            ws_col: width,
            ws_row: height,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .unwrap_or_else(|err| panic!("size pty: {err}"));
    let mut termios = rustix::termios::tcgetattr(&terminal)
        .unwrap_or_else(|err| panic!("read pty termios: {err}"));
    termios.make_raw();
    rustix::termios::tcsetattr(&terminal, rustix::termios::OptionalActions::Now, &termios)
        .unwrap_or_else(|err| panic!("set pty raw: {err}"));
    let flags = rustix::fs::fcntl_getfl(&master)
        .unwrap_or_else(|err| panic!("read pty master flags: {err}"));
    rustix::fs::fcntl_setfl(&master, flags | rustix::fs::OFlags::NONBLOCK)
        .unwrap_or_else(|err| panic!("set pty master nonblocking: {err}"));
    let drain = PtyDrain::spawn(&master);
    RustixPty { terminal, drain }
}

/// Feeds one settled frame's drained bytes to the parser: the writer is done,
/// so an empty queue means the frame is complete. `replayed` marks the bytes
/// a previous step already consumed, so the caller threads it from before
/// the first frame write. Fails naming `step` when no frame arrives within
/// the drain wait.
fn read_pty_frame(pair: &RustixPty, parser: &mut vt100::Parser, replayed: &mut usize, step: &str) {
    let bytes = pair.drain.drained(*replayed, step);
    if bytes.is_empty() {
        panic!("PTY output timed out at {step}");
    }
    parser.process(&bytes);
    *replayed += bytes.len();
}

#[test]
fn pty_replay_of_seed_4058_reaches_the_same_scroll_frame() {
    const SEED: u64 = 4058;
    let mut rng = ScrollRng(SEED);
    let count = 40 + rng.index(161);
    let mut sequence = 0;
    let lines = scroll_transcript(count, &mut rng, &mut sequence);
    let pair = rustix_pty(60, 12);
    let backend = DifferentialBackend {
        grid: TestBackend::new(60, 12),
        output: crate::screen::backend(
            pair.terminal
                .try_clone()
                .unwrap_or_else(|err| panic!("clone pty output: {err}")),
        ),
    };
    let tty = pair
        .terminal
        .try_clone()
        .unwrap_or_else(|err| panic!("clone pty tty: {err}"));
    let (mut lp, _) = new_loop_at(backend, Some(tty), 60, 12);
    lp.app
        .attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    let (_tx, rx) = mpsc::channel();
    lp.app.begin_batch();
    for line in lines {
        assert_eq!(
            lp.handle(Input::Hub(line))
                .expect("the transcript input is handled"),
            None
        );
    }
    lp.app.end_batch();
    assert_eq!(lp.frame(&rx).expect("the transcript frame draws"), None);
    let mut parser = vt100::Parser::new(12, 60, 0);
    let mut replayed = 0;
    read_pty_frame(&pair, &mut parser, &mut replayed, "transcript");

    for page in 0..2 {
        assert_eq!(
            lp.step(Input::Bytes(b"\x1b[5~".to_vec()), &rx)
                .expect("the page-up step draws"),
            None
        );
        let step = format!("page-up {page}");
        read_pty_frame(&pair, &mut parser, &mut replayed, &step);
    }
    let painted = lp
        .screen
        .painted_last()
        .expect("the final frame is settled");
    let result = compare_grids(&painted, &painted, parser.screen(), SEED, "3 page-up 1");
    result.unwrap_or_else(|error| panic!("seed={SEED} PTY replay differs: {error}"));
}

/// A deterministic generator whose output does not depend on thread scheduling.
fn scroll_seed_count() -> usize {
    match std::env::var("FIBER_SCROLL_SEEDS") {
        Ok(value) => value
            .parse::<usize>()
            .unwrap_or_else(|err| panic!("FIBER_SCROLL_SEEDS must be a count: {err}")),
        Err(std::env::VarError::NotPresent) => 0,
        Err(err) => panic!("FIBER_SCROLL_SEEDS: {err}"),
    }
}

fn run_scroll_seed(seed: u64) {
    let mut rng = ScrollRng(seed);
    let count = 40 + rng.index(161);
    assert!(
        (40..=200).contains(&count),
        "seed={seed} message count={count}"
    );
    let mut oracle = ScrollOracle::new(seed, 60, 12);
    let mut sequence = 0;
    append_scroll_transcript(&mut oracle, count, &mut rng, &mut sequence);
    assert!(
        oracle.lp.app.scroll().1 > usize::from(oracle.lp.screen.area().height),
        "seed={seed} transcript grows past the viewport"
    );

    for page in 0..8 {
        oracle.settle(
            Input::Bytes(b"\x1b[5~".to_vec()),
            &format!("page-up {page}"),
        );
    }
    assert!(
        oracle.lp.app.top().is_some(),
        "seed={seed} page-up scrolls above bottom"
    );

    let resize_count = 1 + rng.index(2);
    let mut sizes = [(48, 10), (72, 14)];
    if rng.index(2) == 1 {
        sizes.swap(0, 1);
    }
    for &(width, height) in sizes.iter().take(resize_count) {
        oracle.resize(width, height);
    }

    let max_page_downs = oracle.lp.app.scroll().1.saturating_add(1);
    for page in 0..max_page_downs {
        if oracle.lp.app.top().is_none() {
            break;
        }
        oracle.settle(
            Input::Bytes(b"\x1b[6~".to_vec()),
            &format!("page-down {page}"),
        );
    }
    oracle.settle(Input::Bytes(b"\x1b[6~".to_vec()), "page-down past bottom");
    assert!(
        oracle.lp.app.top().is_none(),
        "seed={seed} page-down follows bottom"
    );
    oracle.settle(
        Input::Bytes(b"\x1b[5~".to_vec()),
        "page-up before streamed reply",
    );
    assert!(
        oracle.lp.app.top().is_some(),
        "seed={seed} remains scrolled up for the streamed reply"
    );

    let session = "s_aaaaaaaaaaaaaaaa";
    let action = "a_stream";
    oracle.settle(
        Input::Hub(scroll_line(
            session,
            &mut sequence,
            "turn_started",
            None,
            serde_json::json!({"input":[{"type":"message", "source":"driver",
                "content":[{"type":"text", "text":"streaming café 漢字"}]}]}),
        )),
        "streamed reply turn starts",
    );
    oracle.settle(
        Input::Hub(scroll_line(
            session,
            &mut sequence,
            "assistant_message_started",
            Some(action),
            serde_json::json!({}),
        )),
        "streamed reply starts",
    );
    for (index, chunk) in ["Hello ", "漢字 👩‍💻 ", "e\u{301} done."]
        .into_iter()
        .enumerate()
    {
        oracle.settle(
            Input::Hub(scroll_line(
                session,
                &mut sequence,
                "assistant_message_delta",
                Some(action),
                serde_json::json!({"text":chunk}),
            )),
            &format!("streamed reply delta {index}"),
        );
    }
    oracle.settle(
        Input::Hub(scroll_line(
            session,
            &mut sequence,
            "assistant_message_completed",
            Some(action),
            serde_json::json!({"outcome":"completed"}),
        )),
        "streamed reply message completes",
    );
    oracle.settle(
        Input::Hub(scroll_line(
            session,
            &mut sequence,
            "turn_completed",
            None,
            serde_json::json!({"outcome":"completed"}),
        )),
        "streamed reply completes",
    );
    let max_return_pages = oracle.lp.app.scroll().1.saturating_add(1);
    for page in 0..max_return_pages {
        if oracle.lp.app.top().is_none() {
            break;
        }
        oracle.settle(
            Input::Bytes(b"\x1b[6~".to_vec()),
            &format!("return to bottom {page}"),
        );
    }
    assert!(
        oracle.lp.app.top().is_none(),
        "seed={seed} follows the streamed reply"
    );
}

#[test]
fn seeded_scroll_transcripts_match_terminal_output_after_each_step() {
    // This fixed corpus always runs in CI; FIBER_SCROLL_SEEDS adds seeds 0..n locally.
    const CI_SEEDS: [u64; 6] = [4058, 1, 17, 42, 9999, 283];
    for seed in CI_SEEDS {
        run_scroll_seed(seed);
    }
    for seed in 0..scroll_seed_count() {
        run_scroll_seed(u64::try_from(seed).expect("seed fits u64"));
    }
}
