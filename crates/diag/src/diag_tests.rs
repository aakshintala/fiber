//! The diagnostic writer (`docs/state.md`, "What each part holds"): line bytes,
//! the debug level, file naming before and after `attach`, rotation, and a
//! line racing `attach`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code"
)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, SystemTime};

use contract::JobId;
use contract::clock::Wake;
use contract::diag::{Op, ProviderPurpose, TimingName};

use super::*;
use fakes::Deadline;

type Reader = fn() -> Option<ResourcesSample>;

/// A deterministic sample: the caller names the peak, and the disk
/// counters are non-zero, so a writer that hard-codes zeros fails.
fn sample(peak_kib: u64) -> ResourcesSample {
    ResourcesSample {
        peak_kib,
        current_kib: peak_kib,
        disk_read_bytes: 4096,
        disk_write_bytes: 8192,
    }
}

/// The wall-clock limit on every channel receive below.
const LIMIT: Duration = Duration::from_secs(30);

struct Home {
    held: fakes::TempDir,
}

impl Home {
    fn new(name: &str) -> Self {
        Self {
            held: fakes::TempDir::new(name),
        }
    }

    fn path(&self) -> &Path {
        self.held.path()
    }

    fn diag(&self, process: Process, level: Level) -> Diag {
        Diag::new(
            self.path(),
            process,
            level,
            fakes::clock::FakeClock::new() as Arc<dyn Clock>,
        )
    }

    fn file(&self, name: &str) -> PathBuf {
        self.path().join("logs").join(name)
    }

    fn text(&self, name: &str) -> String {
        fs::read_to_string(self.file(name)).unwrap()
    }
}

fn pid_file(kind: &str) -> String {
    format!("{kind}-{}.log", std::process::id())
}

fn session() -> SessionId {
    SessionId::parse("s_0123456789abcdef").unwrap()
}

fn request() -> HttpRequest {
    let mut request = HttpRequest::for_provider("fake", ProviderPurpose::ModelCall);
    request.model = Some("m".into());
    request.host = Some("127.0.0.1:50731".into());
    request.status = Some(200);
    request.request_bytes = 2214;
    request.response_bytes = 913;
    request.headers_ms = Some(41);
    request.total_ms = 180;
    request
}

#[test]
fn a_hub_info_line_has_today_s_bytes() {
    let home = Home::new("ld-hub-info");
    let diag = home.diag(Process::Hub, Level::Info);
    diag.line(Severity::Info, None, "hub_started", "The hub started.");
    diag.line(
        Severity::Warn,
        Some(&session()),
        "io_failed",
        "Session could not start.",
    );
    diag.line(Severity::Error, None, "config_invalid", "Not JSON.");
    assert_eq!(
        home.text("hub.log"),
        "{\"ts\":1700000000000,\"level\":\"info\",\"process\":\"hub\",\
         \"code\":\"hub_started\",\"message\":\"The hub started.\"}\n\
         {\"ts\":1700000000000,\"level\":\"warn\",\"process\":\"hub\",\
         \"session_id\":\"s_0123456789abcdef\",\"code\":\"io_failed\",\
         \"message\":\"Session could not start.\"}\n\
         {\"ts\":1700000000000,\"level\":\"error\",\"process\":\"hub\",\
         \"code\":\"config_invalid\",\"message\":\"Not JSON.\"}\n"
    );
}

#[test]
fn a_session_info_line_has_today_s_bytes_and_creates_logs_mode_0700() {
    let home = Home::new("ld-session-info");
    let diag = home.diag(Process::Session, Level::Info);
    diag.attach(&SessionId::parse("s_0000000000000001").unwrap());
    assert!(!home.path().join("logs").exists());
    diag.line(
        Severity::Info,
        None,
        "extension_log",
        "fiber.test/notes: a\nb\"c",
    );
    let mode = fs::metadata(home.path().join("logs"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700);
    assert_eq!(
        home.text("session-s_0000000000000001.log"),
        "{\"ts\":1700000000000,\"level\":\"info\",\"process\":\"session\",\
         \"session_id\":\"s_0000000000000001\",\"code\":\"extension_log\",\
         \"message\":\"fiber.test/notes: a\\nb\\\"c\"}\n"
    );
}

#[test]
fn at_info_debug_lines_write_nothing_and_create_nothing() {
    let debug_home = Home::new("ld-info-debug-event-control");
    debug_home.diag(Process::Tui, Level::Debug).debug_event(
        "models_applied",
        "Models were applied.",
        &serde_json::json!({"catalogue_size":2}),
    );
    assert!(debug_home.text(&pid_file("tui")).contains("models_applied"));

    let home = Home::new("ld-info-quiet");
    for process in [
        Process::Hub,
        Process::Session,
        Process::Ask,
        Process::Tui,
        Process::Cli,
    ] {
        let diag = home
            .diag(process, Level::Info)
            .with_resources(|| Some(sample(7)));
        assert!(!diag.debugging());
        diag.http_request(&request());
        diag.resources();
        diag.debug_event(
            "models_applied",
            "Models were applied.",
            &serde_json::json!({"catalogue_size":2}),
        );
    }
    assert!(!home.path().join("logs").exists());
}

#[test]
fn debug_event_writes_structured_code_and_data() {
    let home = Home::new("ld-debug-event");
    let diag = home.diag(Process::Tui, Level::Debug);
    diag.debug_event(
        "models_read_done",
        "Model lists were read.",
        &serde_json::json!({"kind":"cached","lists":3}),
    );
    let lines = home.text(&pid_file("tui"));
    let line: serde_json::Value = serde_json::from_str(lines.trim()).unwrap();
    assert_eq!(line["level"], "debug");
    assert_eq!(line["process"], "tui");
    assert_eq!(line["code"], "models_read_done");
    assert_eq!(line["message"], "Model lists were read.");
    assert_eq!(line["data"], serde_json::json!({"kind":"cached","lists":3}));
    assert_eq!(
        line.as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["code", "data", "level", "message", "process", "ts"]
    );
}

#[test]
fn at_debug_an_http_request_is_one_line_with_data_last() {
    let home = Home::new("ld-debug-request");
    let diag = home.diag(Process::Ask, Level::Debug);
    assert!(diag.debugging());
    diag.attach(&SessionId::parse("s_0000000000000002").unwrap());
    diag.http_request(&request());
    assert_eq!(
        home.text("ask-s_0000000000000002.log"),
        "{\"ts\":1700000000000,\"level\":\"debug\",\"process\":\"ask\",\
         \"session_id\":\"s_0000000000000002\",\"code\":\"http_request\",\
         \"message\":\"An HTTP request ended.\",\"data\":{\"provider\":\"fake\",\
         \"model\":\"m\",\"purpose\":\"model_call\",\"host\":\"127.0.0.1:50731\",\
         \"status\":200,\"attempt\":1,\"request_bytes\":2214,\"response_bytes\":913,\
         \"headers_ms\":41,\"total_ms\":180}}\n"
    );
}

#[test]
fn at_debug_resources_writes_the_reader_s_values_as_given() {
    let readers: [(Reader, &str, &str); 2] = [
        (|| Some(sample(0)), "0", "0"),
        (|| Some(sample(11_840)), "11840", "11840"),
    ];
    for (peak, peak_want, current_want) in readers {
        let home = Home::new("ld-debug-peak");
        let diag = home
            .diag(Process::Hub, Level::Info)
            .with_level(Level::Debug)
            .with_resources(peak);
        diag.resources();
        assert_eq!(
            home.text("hub.log"),
            format!(
                "{{\"ts\":1700000000000,\"level\":\"debug\",\"process\":\"hub\",\
                 \"code\":\"resources\",\"message\":\"The process's memory and disk I/O so far.\",\
                 \"data\":{{\"peak_kib\":{peak_want},\"current_kib\":{current_want},\
                 \"disk_read_bytes\":4096,\"disk_write_bytes\":8192}}}}\n"
            ),
            "{peak_want}"
        );
    }
}

#[test]
fn a_failed_resources_read_writes_nothing() {
    let home = Home::new("ld-peak-none");
    let diag = home
        .diag(Process::Session, Level::Debug)
        .with_resources(|| None);
    diag.resources();
    assert!(!home.path().join("logs").exists());
}

#[test]
fn each_process_names_its_file_before_and_after_attach() {
    for (process, kind, attaches) in [
        (Process::Session, "session", true),
        (Process::Ask, "ask", true),
        (Process::Tui, "tui", false),
    ] {
        let home = Home::new("ld-names");
        let diag = home.diag(process, Level::Info);
        diag.line(Severity::Info, None, "first", "First.");
        diag.attach(&session());
        diag.line(Severity::Info, None, "second", "Second.");
        let before = home.text(&pid_file(kind));
        assert!(before.contains("\"code\":\"first\""), "{kind}: {before}");
        assert!(!before.contains("session_id"), "{kind}: {before}");
        let attached = format!("{kind}-s_0123456789abcdef.log");
        if attaches {
            let after = home.text(&attached);
            assert!(after.contains("\"code\":\"second\""), "{kind}: {after}");
            assert!(
                after.contains("\"session_id\":\"s_0123456789abcdef\""),
                "{kind}: {after}"
            );
            assert!(!before.contains("second"), "{kind}");
        } else {
            assert!(before.contains("\"code\":\"second\""), "{kind}: {before}");
            assert!(!before.contains("session_id"), "{kind}");
            assert!(!home.file(&attached).exists(), "{kind}");
        }
    }
    let home = Home::new("ld-names-hub");
    let diag = home.diag(Process::Hub, Level::Info);
    diag.attach(&session());
    diag.line(Severity::Info, None, "hub_started", "The hub started.");
    assert!(!home.text("hub.log").contains("session_id"));
    assert_eq!(fs::read_dir(home.path().join("logs")).unwrap().count(), 1);
}

#[test]
fn a_named_session_wins_over_the_attached_one() {
    let home = Home::new("ld-named");
    let diag = home.diag(Process::Session, Level::Info);
    diag.attach(&SessionId::parse("s_0000000000000001").unwrap());
    diag.line(
        Severity::Warn,
        Some(&SessionId::parse("s_0000000000000002").unwrap()),
        "w",
        "Warned.",
    );
    assert!(
        home.text("session-s_0000000000000001.log")
            .contains("\"session_id\":\"s_0000000000000002\"")
    );
}

#[test]
fn without_rotating_a_large_file_is_never_renamed() {
    let home = Home::new("ld-no-rotate");
    fs::create_dir_all(home.path().join("logs")).unwrap();
    fs::write(home.file("hub.log"), vec![b'x'; 10 * 1024 * 1024 + 1]).unwrap();
    home.diag(Process::Hub, Level::Info).line(
        Severity::Info,
        None,
        "hub_started",
        "The hub started.",
    );
    assert!(!home.file("hub.log.1").exists());
}

#[test]
fn rotating_renames_only_a_file_over_the_limit() {
    let home = Home::new("ld-rotate");
    fs::create_dir_all(home.path().join("logs")).unwrap();
    fs::write(home.file("hub.log"), vec![b'x'; 100]).unwrap();
    let diag = home.diag(Process::Hub, Level::Info).rotating(100);
    diag.line(Severity::Info, None, "a", "A.");
    assert!(!home.file("hub.log.1").exists(), "exactly the limit stays");
    diag.line(Severity::Info, None, "b", "B.");
    let previous = fs::read(home.file("hub.log.1")).unwrap();
    assert!(previous.len() > 100);
    assert!(home.text("hub.log").contains("\"code\":\"b\""));
    assert!(!home.text("hub.log").contains("\"code\":\"a\""));
}

#[test]
fn a_failed_write_is_silent() {
    let home = Home::new("ld-unwritable");
    fs::write(home.path().join("logs"), b"not a directory").unwrap();
    let diag = home
        .diag(Process::Session, Level::Debug)
        .with_resources(|| Some(sample(1)));
    diag.line(Severity::Info, None, "extension_log", "x: y");
    diag.http_request(&request());
    diag.resources();
    assert_eq!(
        fs::read(home.path().join("logs")).unwrap(),
        b"not a directory"
    );
}

/// A line from another thread and `attach`, in both orders, each forced by
/// a channel handshake.
#[test]
fn a_removed_logs_directory_is_made_again_on_the_next_line() {
    let home = Home::new("ld-remade");
    let diag = home.diag(Process::Hub, Level::Info);
    diag.line(Severity::Info, None, "first", "First.");
    fs::remove_dir_all(home.path().join("logs")).unwrap();
    diag.line(Severity::Info, None, "second", "Second.");
    let text = home.text("hub.log");
    assert!(text.contains("\"code\":\"second\""), "{text}");
    assert!(!text.contains("\"code\":\"first\""), "{text}");
    let mode = fs::metadata(home.path().join("logs"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700);
}

/// A line from another thread and `attach`, in both orders, each forced by
/// a channel handshake.
#[test]
fn a_line_racing_attach_lands_whole_in_the_file_its_order_implies() {
    let home = Home::new("ld-race");
    let diag = Arc::new(home.diag(Process::Session, Level::Info));
    let (wrote_tx, wrote_rx) = mpsc::channel::<()>();
    let (attached_tx, attached_rx) = mpsc::channel::<()>();
    let writer = {
        let diag = Arc::clone(&diag);
        thread::Builder::new()
            .name("log-test-diag".to_owned())
            .spawn(move || {
                diag.line(Severity::Info, None, "before", "Before attach.");
                wrote_tx.send(()).unwrap();
                Deadline::after(LIMIT).recv(&attached_rx).unwrap();
                diag.line(Severity::Info, None, "after", "After attach.");
                wrote_tx.send(()).unwrap();
            })
            .unwrap()
    };
    Deadline::after(LIMIT).recv(&wrote_rx).unwrap();
    diag.attach(&session());
    attached_tx.send(()).unwrap();
    Deadline::after(LIMIT).recv(&wrote_rx).unwrap();
    writer.join().unwrap();
    let before: serde_json::Value =
        serde_json::from_str(home.text(&pid_file("session")).trim_end()).unwrap();
    assert_eq!(before["code"], "before");
    assert!(before.get("session_id").is_none());
    let after: serde_json::Value =
        serde_json::from_str(home.text("session-s_0123456789abcdef.log").trim_end()).unwrap();
    assert_eq!(after["code"], "after");
    assert_eq!(after["session_id"], "s_0123456789abcdef");
}

/// A one-shot command's writer: `logs/cli-<pid>.log` with `process`
/// `cli` and no `session_id`, and `attach` leaves its file alone because
/// such a command never has a session.
#[test]
fn a_cli_writer_names_its_pid_file_and_carries_no_session() {
    let home = Home::new("ld-cli");
    let diag = home.diag(Process::Cli, Level::Debug);
    assert!(diag.debugging());
    diag.attach(&session());
    diag.line(Severity::Info, None, "first", "First.");
    diag.resources();
    let name = pid_file("cli");
    let text = home.text(&name);
    for line in text.lines() {
        let parsed: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(parsed["process"], "cli");
        assert!(parsed.get("session_id").is_none(), "{line}");
    }
    assert!(text.contains("\"code\":\"resources\""), "{text}");
}
/// `for_session` writes to the session's file with its id and leaves the
/// original writing the pid-named file with none: the complete contents
/// of both files, byte for byte.
#[test]
fn for_session_writes_the_session_file_and_leaves_the_original_unattached() {
    let home = Home::new("ld-for-session");
    let diag = home.diag(Process::Session, Level::Info);
    let bound = diag.for_session(&session());
    bound.line(
        Severity::Error,
        None,
        "timeout",
        "The shutdown reached its bound.",
    );
    diag.line(Severity::Info, None, "first", "First.");
    assert_eq!(
        home.text("session-s_0123456789abcdef.log"),
        "{\"ts\":1700000000000,\"level\":\"error\",\"process\":\"session\",\
         \"session_id\":\"s_0123456789abcdef\",\"code\":\"timeout\",\
         \"message\":\"The shutdown reached its bound.\"}\n"
    );
    assert_eq!(
        home.text(&pid_file("session")),
        "{\"ts\":1700000000000,\"level\":\"info\",\"process\":\"session\",\
         \"code\":\"first\",\"message\":\"First.\"}\n"
    );
}

/// A second writer waits while a pair holds the files lock: the pair's
/// seam holds the lock until the test releases it, the competing writer
/// itself observes `WouldBlock` on the files lock and signals what it
/// saw before writing, and its completion stays unreceived while the
/// pair is still parked holding the lock. After the pair returns the
/// line lands after both lines of the pair: the whole ordered file.
#[test]
fn a_second_writer_waits_for_the_pair() {
    let home = Home::new("ld-pair-waits");
    let (seam_tx, seam_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let between: Arc<dyn Fn(bool) + Send + Sync> = Arc::new(move |_held| {
        seam_tx.send(()).unwrap();
        let release_rx = release_rx.lock().unwrap();
        Deadline::after(LIMIT).recv_or_fail(&release_rx, "the test releases the pair callback");
    });
    let pair = home
        .diag(Process::Hub, Level::Debug)
        .with_resources(|| Some(sample(7)))
        .with_between(between);
    let worker = thread::Builder::new()
        .name("log-test-pair".to_owned())
        .spawn(move || {
            pair.resources_then_info("hub_stopped", "The hub stopped.");
        })
        .unwrap();
    Deadline::after(LIMIT).recv_or_fail(&seam_rx, "the pair pauses between its two appends");
    let second = home.diag(Process::Hub, Level::Debug);
    let (observed_tx, observed_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let writer = thread::Builder::new()
        .name("log-test-second".to_owned())
        .spawn(move || {
            // The test waits for the pair's pause before spawning this
            // thread, so the pair holds the files lock here: the
            // observation below, not this thread's arrival, proves the
            // competing write ran while the pair was parked.
            assert!(
                matches!(FILES.try_lock(), Err(std::sync::TryLockError::WouldBlock)),
                "the pair holds the files lock while the second writer waits"
            );
            observed_tx.send(()).unwrap();
            second.line(Severity::Info, None, "second", "Second.");
            done_tx.send(()).unwrap_or(());
        })
        .unwrap();
    Deadline::after(LIMIT).recv_or_fail(
        &observed_rx,
        "the second writer observes the files lock held",
    );
    // The pair is still parked in its seam with the files lock held, so
    // the competing write cannot have landed yet.
    assert!(
        FILES.try_lock().is_err(),
        "the pair still holds the files lock while the second writer waits"
    );
    assert!(
        done_rx.try_recv().is_err(),
        "a second writer waits while the pair holds the files lock"
    );
    release_tx.send(()).unwrap();
    Deadline::after(LIMIT).recv_or_fail(&done_rx, "the second writer finishes after the release");
    writer.join().unwrap();
    worker.join().unwrap();
    // docs/state.md promises `resources` just before each
    // `hub_stopped` at debug; the controlled pause holds the files lock
    // until the release above, so the competing `second` line lands after
    // that documented pair.
    assert_eq!(
        home.text("hub.log"),
        "{\"ts\":1700000000000,\"level\":\"debug\",\"process\":\"hub\",\
         \"code\":\"resources\",\"message\":\"The process's memory and disk I/O so far.\",\
         \"data\":{\"peak_kib\":7,\"current_kib\":7,\
         \"disk_read_bytes\":4096,\"disk_write_bytes\":8192}}\n\
         {\"ts\":1700000000000,\"level\":\"info\",\"process\":\"hub\",\
         \"code\":\"hub_stopped\",\"message\":\"The hub stopped.\"}\n\
         {\"ts\":1700000000000,\"level\":\"info\",\"process\":\"hub\",\
         \"code\":\"second\",\"message\":\"Second.\"}\n"
    );
}

/// `resources_then_info` holds one lock across both lines: the seam
/// runs between the pair's two appends and reports whether the state
/// lock is still held, which only the single-lock implementation can
/// satisfy. No threads, no waits: the property is read directly off
/// the lock.
#[test]
fn resources_then_info_writes_its_pair_with_nothing_between() {
    let home = Home::new("ld-pair-forced");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let between: Arc<dyn Fn(bool) + Send + Sync> = Arc::new({
        let calls = Arc::clone(&calls);
        move |held| calls.lock().unwrap().push(held)
    });
    home.diag(Process::Hub, Level::Debug)
        .with_resources(|| Some(sample(7)))
        .with_between(between)
        .resources_then_info("hub_stopped", "The hub stopped: signal.");
    assert_eq!(*calls.lock().unwrap(), [true]);
    let lines: Vec<serde_json::Value> = fs::read_to_string(home.file("hub.log"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        lines
            .iter()
            .map(|line| line["code"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["resources", "hub_stopped"],
    );
    assert_eq!(lines[0]["data"]["peak_kib"], 7);
    assert_eq!(lines[0]["data"]["current_kib"], 7);
    assert_eq!(lines[0]["data"]["disk_read_bytes"], 4096);
    assert_eq!(lines[0]["data"]["disk_write_bytes"], 8192);
}

/// A clock that counts its monotonic reads, proving `timed` reads none
/// at `info`.
struct SpyClock {
    inner: Arc<fakes::clock::FakeClock>,
    reads: AtomicUsize,
}

impl SpyClock {
    fn new() -> (Arc<fakes::clock::FakeClock>, Arc<Self>) {
        let inner = fakes::clock::FakeClock::new();
        let spy = Arc::new(Self {
            inner: Arc::clone(&inner),
            reads: AtomicUsize::new(0),
        });
        (inner, spy)
    }

    fn reads(spy: &Arc<Self>) -> usize {
        spy.reads.load(Ordering::SeqCst)
    }
}

impl Clock for SpyClock {
    fn now(&self) -> Instant {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.now()
    }

    fn wall(&self) -> SystemTime {
        self.inner.wall()
    }

    fn sleep(&self, d: Duration) {
        self.inner.sleep(d);
    }

    fn wait_until(&self, until: Option<Instant>, wait: &mut dyn FnMut(Option<Duration>)) {
        self.inner.wait_until(until, wait);
    }

    fn subscribe(&self, waker: Weak<dyn Wake>) {
        self.inner.subscribe(waker);
    }
}

fn debug_diag(home: &Home, spy: &Arc<SpyClock>) -> Diag {
    Diag::new(
        home.path(),
        Process::Hub,
        Level::Debug,
        Arc::clone(spy) as Arc<dyn Clock>,
    )
}

fn op_line(home: &Home, name: &str) -> serde_json::Value {
    let text = home.text(name);
    let mut lines = text.lines();
    let line: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    assert!(lines.next().is_none(), "one line: {text}");
    line
}

#[test]
fn at_info_timed_reads_no_clock_and_writes_nothing() {
    let home = Home::new("ld-timed-info");
    let (_inner, spy) = SpyClock::new();
    let diag = Diag::new(
        home.path(),
        Process::Session,
        Level::Info,
        Arc::clone(&spy) as Arc<dyn Clock>,
    );
    assert!(timed(&diag, Op::TurnRequest, None, None).is_none());
    assert!(diag.timings()(Op::TurnRequest, None, None).is_none());
    assert_eq!(SpyClock::reads(&spy), 0);
    assert!(!home.path().join("logs").exists());
}

#[test]
fn at_debug_a_dropped_guard_writes_one_line_and_no_file_before() {
    let home = Home::new("ld-timed-drop");
    let (inner, spy) = SpyClock::new();
    let diag = debug_diag(&home, &spy);
    let start = inner.now();
    // No code under test waits on the clock here; it stamps elapsed time (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    inner.advance(Duration::from_millis(7));
    let timer = timed(&diag, Op::ToolRun, Some("read"), Some(start));
    assert!(timer.is_some(), "a debug guard is active");
    assert!(!home.path().join("logs").exists(), "no file before drop");
    drop(timer);
    let text = home.text("hub.log");
    let head = "{\"ts\":1700000000007,\"level\":\"debug\",\"process\":\"hub\",\
                \"code\":\"op_timing\",\"message\":\"An operation ended.\",\
                \"data\":{\"op\":\"tool.run\",\"ms\":7,\"tool\":\"read\"";
    // An `alloc-stats` build follows `tool` with the alloc keys, whose values
    // this binary does not pin.
    #[cfg(not(feature = "alloc-stats"))]
    assert_eq!(text, format!("{head}}}}}\n"));
    #[cfg(feature = "alloc-stats")]
    {
        let alloc = format!("{head},\"alloc_bytes\":");
        assert!(text.starts_with(&alloc), "{text}");
        assert!(text.ends_with("}}\n"), "{text}");
        assert_eq!(text.lines().count(), 1, "{text}");
        let parsed: serde_json::Value = serde_json::from_str(text.trim_end()).unwrap();
        assert_timing_data(&parsed, "tool.run", Some("read"), None);
    }
}

fn early_return(diag: &Diag, stop: bool) -> u32 {
    let _timer = timed(diag, Op::TurnRequest, None, None);
    if stop {
        return 7;
    }
    0
}

fn propagated_error(diag: &Diag, fail: bool) -> Result<u32, &'static str> {
    let _timer = timed(diag, Op::TurnRequest, None, None);
    if fail {
        return Err("boom");
    }
    Ok(0)
}

#[test]
fn an_early_return_and_a_propagated_error_each_emit_once() {
    let home = Home::new("ld-timed-scope");
    let diag = home.diag(Process::Hub, Level::Debug);
    assert_eq!(early_return(&diag, true), 7);
    assert_eq!(
        propagated_error(&diag, true).unwrap_err(),
        "boom",
        "the error still propagates"
    );
    let text = fs::read_to_string(home.file("hub.log")).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "one line per scope");
    for line in lines {
        let parsed: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(parsed["code"], "op_timing");
        assert_eq!(parsed["data"]["op"], "turn.request");
    }
}

#[test]
fn stop_stamps_completion_and_drop_emits_it() {
    let home = Home::new("ld-timed-stop");
    let (inner, spy) = SpyClock::new();
    let diag = debug_diag(&home, &spy);
    let start = inner.now();
    // No code under test waits on the clock here; it stamps elapsed time (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    inner.advance(Duration::from_millis(5));
    let mut timer = timed(&diag, Op::TurnModelCall, None, Some(start)).expect("debug guard");
    // No code under test waits on the clock here; it stamps elapsed time (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    inner.advance(Duration::from_millis(100));
    timer.stop();
    // No code under test waits on the clock here; it stamps elapsed time (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    inner.advance(Duration::from_secs(1));
    drop(timer);
    let line = op_line(&home, "hub.log");
    assert_eq!(line["data"]["op"], "turn.model_call");
    assert_eq!(line["data"]["ms"], 105);
}

#[test]
fn a_discarded_timer_writes_no_line() {
    let home = Home::new("ld-timed-discard");
    let (inner, spy) = SpyClock::new();
    let diag = debug_diag(&home, &spy);
    // Stopped, then discarded: no line, though an end was stamped.
    let start = inner.now();
    // No code under test waits on the clock here; it stamps elapsed time (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    inner.advance(Duration::from_millis(5));
    let mut timer = timed(&diag, Op::TurnRequest, None, Some(start)).expect("debug guard");
    // No code under test waits on the clock here; it stamps elapsed time (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    inner.advance(Duration::from_millis(100));
    timer.stop();
    timer.discard();
    // Discarded without a stop: no line either.
    let timer = timed(&diag, Op::TurnRequest, None, None).expect("debug guard");
    timer.discard();
    assert!(!home.path().join("logs").exists(), "no line yet");
    // Stopped, then dropped: one line with the stamped `ms`.
    let start = inner.now();
    // No code under test waits on the clock here; it stamps elapsed time (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    inner.advance(Duration::from_millis(5));
    let mut timer = timed(&diag, Op::TurnRequest, None, Some(start)).expect("debug guard");
    // No code under test waits on the clock here; it stamps elapsed time (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    inner.advance(Duration::from_millis(100));
    timer.stop();
    drop(timer);
    let line = op_line(&home, "hub.log");
    assert_eq!(line["data"]["op"], "turn.request");
    assert_eq!(line["data"]["ms"], 105);
}

#[test]
fn a_failed_timing_write_is_silent() {
    let home = Home::new("ld-timed-unwritable");
    fs::write(home.path().join("logs"), b"not a directory").unwrap();
    let diag = home.diag(Process::Hub, Level::Debug);
    let timer = timed(&diag, Op::HubSessionStart, None, None);
    assert!(timer.is_some(), "a debug guard is active");
    drop(timer);
    assert_eq!(
        fs::read(home.path().join("logs")).unwrap(),
        b"not a directory"
    );
}

#[test]
fn every_process_shape_writes_through_the_same_writer() {
    for (process, kind) in [
        (Process::Hub, "hub"),
        (Process::Session, "session"),
        (Process::Ask, "ask"),
        (Process::Tui, "tui"),
    ] {
        let home = Home::new("ld-timed-shapes");
        let diag = home.diag(process, Level::Debug);
        drop(timed(&diag, Op::NetConnect, None, None).expect("debug guard"));
        let name = if kind == "hub" {
            "hub.log".to_owned()
        } else {
            pid_file(kind)
        };
        let line = op_line(&home, &name);
        assert_eq!(line["level"], "debug", "{kind}");
        assert_eq!(line["process"], kind, "{kind}");
        assert_eq!(line["code"], "op_timing", "{kind}");
        assert_eq!(line["message"], "An operation ended.", "{kind}");
        assert_eq!(line["data"]["op"], "net.connect", "{kind}");
        assert!(line["data"]["ms"].is_u64(), "{kind}: {line}");
    }
}

#[test]
fn the_callable_times_without_a_second_check_and_emits_once() {
    let home = Home::new("ld-timed-callable");
    let (inner, spy) = SpyClock::new();
    let diag = debug_diag(&home, &spy);
    let time = diag.timings();
    let start = inner.now();
    // No code under test waits on the clock here; it stamps elapsed time (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    inner.advance(Duration::from_millis(3));
    let guard = time(Op::StartupConfig, None, Some(start)).expect("debug guard");
    // No code under test waits on the clock here; it stamps elapsed time (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    inner.advance(Duration::from_millis(100));
    drop(guard);
    let line = op_line(&home, "hub.log");
    assert_eq!(line["data"]["op"], "startup.config");
    assert_eq!(line["data"]["ms"], 103);
}

#[test]
fn whole_milliseconds_truncate_and_saturate() {
    for (elapsed, want) in [
        (Duration::ZERO, 0),
        (Duration::from_nanos(999_999), 0),
        (Duration::from_nanos(1_000_000), 1),
        (Duration::from_nanos(1_999_999), 1),
        (Duration::from_millis(u64::MAX - 1), u64::MAX - 1),
        (Duration::from_millis(u64::MAX), u64::MAX),
    ] {
        assert_eq!(duration_ms(elapsed), want, "{elapsed:?}");
    }
    let past_max = Duration::from_millis(u64::MAX)
        .checked_add(Duration::from_millis(1))
        .expect("one millisecond past the maximum");
    assert_eq!(duration_ms(past_max), u64::MAX);
}

/// Runs one guard for `elapsed` on the fake clock and returns the file's
/// text: empty when nothing was written.
fn timed_text(op: Op, elapsed: Duration) -> String {
    let home = Home::new("ld-timed-ms");
    let inner = fakes::clock::FakeClock::new();
    let clock: Arc<dyn Clock> = inner.clone();
    let diag = Diag::new(home.path(), Process::Hub, Level::Debug, clock);
    let start = inner.now();
    // No code under test waits on the clock here; it stamps elapsed time (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    inner.advance(elapsed);
    drop(timed(&diag, op, None, Some(start)).expect("debug guard"));
    fs::read_to_string(home.file("hub.log")).unwrap_or_default()
}

#[test]
fn a_backwards_clock_contributes_zero() {
    let home = Home::new("ld-timed-backwards");
    let inner = fakes::clock::FakeClock::new();
    let clock: Arc<dyn Clock> = inner.clone();
    let diag = Diag::new(home.path(), Process::Hub, Level::Debug, clock);
    let start = inner
        .now()
        .checked_add(Duration::from_secs(1))
        .expect("one second ahead");
    drop(timed(&diag, Op::TurnCompaction, None, Some(start)).expect("debug guard"));
    let line = op_line(&home, "hub.log");
    assert_eq!(line["data"]["op"], "turn.compaction");
    assert_eq!(line["data"]["ms"], 0);
}

#[test]
fn a_frame_within_budget_writes_nothing_and_one_past_writes_sixteen() {
    let frame = Duration::from_millis(16);
    let within = timed_text(
        Op::TuiFrame,
        frame
            .checked_sub(Duration::from_nanos(1))
            .expect("one less"),
    );
    assert!(
        within.is_empty(),
        "16 ms minus 1 ns writes nothing: {within}"
    );
    let at = timed_text(Op::TuiFrame, frame);
    assert!(at.is_empty(), "16 ms writes nothing: {at}");
    let past = timed_text(Op::TuiFrame, frame + Duration::from_nanos(1));
    let line: serde_json::Value = serde_json::from_str(past.trim_end()).unwrap();
    assert_eq!(line["data"]["op"], "tui.frame");
    assert_eq!(line["data"]["ms"], 16);
    let other = timed_text(Op::TurnRequest, frame);
    let line: serde_json::Value = serde_json::from_str(other.trim_end()).unwrap();
    assert_eq!(line["data"]["ms"], 16, "the budget binds frames only");
}

/// Every operation with and without a tool, plus the job-keyed timers:
/// the op, the tool the line carries, and the job id it carries. A timer
/// names one subject only: a row carries a tool or a job, never both.
fn every_timed_case() -> Vec<(Op, Option<&'static str>, Option<&'static str>, &'static str)> {
    use Op::*;
    let bare = [
        (StartupConfig, "startup.config"),
        (StartupExtensions, "startup.extensions"),
        (StartupPreamble, "startup.preamble"),
        (StartupSocket, "startup.socket"),
        (StartupRouting, "startup.routing"),
        (RoutingSwitch, "routing.switch"),
        (TuiLogRead, "tui.log_read"),
        (TuiTranscript, "tui.transcript"),
        (TuiFirstRender, "tui.first_render"),
        (TuiAttachedFrame, "tui.attached_frame"),
        // `TuiFrame` at rest writes no line; the frame test above times it.
        (TuiExtensions, "tui.extensions"),
        (TuiAttachSummary, "tui.attach_summary"),
        (TuiTailWait, "tui.tail_wait"),
        (TuiPreviewFold, "tui.preview_fold"),
        (TuiTailInstall, "tui.tail_install"),
        (TuiAttachSetup, "tui.attach_setup"),
        (TuiAttachWait, "tui.attach_wait"),
        (TuiAttachTail, "tui.attach_tail"),
        (TuiAttachPrepare, "tui.attach_prepare"),
        (TuiAttachDraw, "tui.attach_draw"),
        (TuiStartup, "tui.startup"),
        (LogAppend, "log.append"),
        (LogFsync, "log.fsync"),
        (ToolPermission, "tool.permission"),
        (ToolReviewer, "tool.reviewer"),
        (ToolHooks, "tool.hooks"),
        (ToolRun, "tool.run"),
        (TurnRequest, "turn.request"),
        (TurnModelCall, "turn.model_call"),
        (TurnCompaction, "turn.compaction"),
        (McpConnect, "mcp.connect"),
        (JobsStart, "jobs.start"),
        (JobsReceive, "jobs.receive"),
        (JobsDeliver, "jobs.deliver"),
        (WorktreeCreate, "worktree.create"),
        (WorktreeRemove, "worktree.remove"),
        (PictureRun, "picture.run"),
        (HubSessionStart, "hub.session_start"),
        (HubResume, "hub.resume"),
        (HubSubscribeReplay, "hub.subscribe_replay"),
        (NetConnect, "net.connect"),
    ];
    let mut cases = Vec::new();
    for (op, want) in bare {
        cases.push((op, None, None, want));
        cases.push((op, Some("shell"), None, want));
    }
    use contract::diag::HookChain::*;
    for (chain, want) in [
        (SessionStart, "hook.session_start"),
        (TurnStart, "hook.turn_start"),
        (BeforeMessage, "hook.before_message"),
        (BeforeModelCall, "hook.before_model_call"),
        (TurnEnd, "hook.turn_end"),
    ] {
        cases.push((Hook(chain), None, None, want));
        cases.push((Hook(chain), Some("shell"), None, want));
    }
    // The job timers carry the job id and no tool: the receive precedes
    // the delivery for one job id.
    cases.push((JobsReceive, None, Some("job-1"), "jobs.receive"));
    cases.push((JobsDeliver, None, Some("job-1"), "jobs.deliver"));
    cases
}

/// The `data` keys an `alloc-stats` build adds when a timer ends on the thread
/// that started it. The one list every key-set check reads.
#[cfg(feature = "alloc-stats")]
const ALLOC_KEYS: [&str; 3] = ["alloc_bytes", "allocs", "live_delta_bytes"];

/// Asserts the closed `data` key set on one parsed `op_timing` line: `op`
/// and `ms`, plus `tool` or `job` exactly when the guard carried one, plus
/// `ALLOC_KEYS` in an `alloc-stats` build. Every timing test passes its lines
/// through here.
fn assert_timing_data(line: &serde_json::Value, op: &str, tool: Option<&str>, job: Option<&str>) {
    assert_eq!(line["code"], "op_timing");
    let data = line["data"].as_object().expect("data is an object");
    let mut keys: Vec<&str> = data.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut want = vec!["ms", "op"];
    if tool.is_some() {
        want.push("tool");
    }
    if job.is_some() {
        want.push("job");
    }
    #[cfg(feature = "alloc-stats")]
    want.extend(ALLOC_KEYS);
    want.sort_unstable();
    assert_eq!(keys, want, "closed data keys: {line}");
    assert_eq!(data["op"], op);
    assert!(data["ms"].is_u64(), "{line}");
    #[cfg(feature = "alloc-stats")]
    {
        assert!(data["alloc_bytes"].is_u64(), "{line}");
        assert!(data["allocs"].is_u64(), "{line}");
        assert!(data["live_delta_bytes"].is_i64(), "{line}");
    }
    match tool {
        Some(tool) => assert_eq!(data["tool"], tool),
        None => assert!(data.get("tool").is_none(), "{line}"),
    }
    match job {
        Some(job) => assert_eq!(data["job"], job),
        None => assert!(data.get("job").is_none(), "{line}"),
    }
}

#[test]
fn op_timing_data_holds_only_op_ms_tool_and_job() {
    let home = Home::new("ld-timed-data");
    let inner = fakes::clock::FakeClock::new();
    let clock: Arc<dyn Clock> = inner.clone();
    let diag = Diag::new(home.path(), Process::Hub, Level::Debug, clock);
    let cases = every_timed_case();
    for (op, tool, job, _) in &cases {
        let start = inner.now();
        match job {
            // `timed` keeps the tool slot: job-keyed timers go through
            // the seam's closure, which stamps the job id onto the guard.
            Some(job) => {
                let id = JobId((*job).to_owned());
                let timing = diag.timings();
                drop(timing(*op, Some(TimingName::Job(&id)), Some(start)).expect("debug guard"));
            }
            None => drop(timed(&diag, *op, *tool, Some(start)).expect("debug guard")),
        }
    }
    let text = home.text("hub.log");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), cases.len(), "one line per guard");
    for (line, (_, tool, job, want)) in lines.iter().zip(&cases) {
        // The raw bytes pin the subject key order. In an `alloc-stats` build,
        // the alloc keys follow the subject; their order is not pinned.
        #[cfg(feature = "alloc-stats")]
        let tail = ",\"alloc_bytes\":";
        #[cfg(not(feature = "alloc-stats"))]
        let tail = "}";
        let subject = match (tool, job) {
            (Some(tool), None) => format!(",\"tool\":\"{tool}\""),
            (None, Some(job)) => format!(",\"job\":\"{job}\""),
            (None, None) => String::new(),
            (Some(_), Some(_)) => panic!("a timer names one subject: {line}"),
        };
        let data = format!("\"data\":{{\"op\":\"{want}\",\"ms\":0{subject}{tail}");
        assert!(line.contains(&data), "{line}");
        let parsed: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_timing_data(&parsed, want, *tool, *job);
    }
}

#[test]
fn every_process_shape_writes_the_closed_data_keys() {
    for (process, kind) in [
        (Process::Hub, "hub"),
        (Process::Session, "session"),
        (Process::Ask, "ask"),
        (Process::Tui, "tui"),
    ] {
        let home = Home::new("ld-timed-keys");
        let inner = fakes::clock::FakeClock::new();
        let clock: Arc<dyn Clock> = inner.clone();
        let diag = Diag::new(home.path(), process, Level::Debug, clock);
        for (op, tool, want) in [
            (Op::ToolRun, Some("shell"), "tool.run"),
            (Op::TurnRequest, None, "turn.request"),
        ] {
            let start = inner.now();
            drop(timed(&diag, op, tool, Some(start)).expect("debug guard"));
            let name = if kind == "hub" {
                "hub.log".to_owned()
            } else {
                pid_file(kind)
            };
            let text = home.text(&name);
            let parsed: serde_json::Value =
                serde_json::from_str(text.lines().last().unwrap()).unwrap();
            assert_timing_data(&parsed, want, tool, None);
        }
    }
}

#[test]
fn info_warn_and_error_lines_carry_no_data() {
    let home = Home::new("ld-timed-nodata");
    let diag = home.diag(Process::Hub, Level::Debug);
    diag.line(Severity::Info, None, "hub_started", "The hub started.");
    diag.line(Severity::Warn, None, "slow", "Slow.");
    diag.line(Severity::Error, None, "failed", "Failed.");
    for line in home.text("hub.log").lines() {
        let parsed: serde_json::Value = serde_json::from_str(line).unwrap();
        assert!(parsed.get("data").is_none(), "{line}");
    }
}

/// A guard dropped on another thread keeps `op` and `ms` and omits every
/// allocation field: the fields need the starting thread's endpoint, and
/// are absent there, never zero.
#[test]
fn cross_thread_timer_writes_no_alloc_fields() {
    let home = Home::new("ld-timed-cross-drop");
    let (inner, spy) = SpyClock::new();
    let diag = debug_diag(&home, &spy);
    let start = inner.now();
    // No code under test waits on the clock here; it stamps elapsed time (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    inner.advance(Duration::from_millis(7));
    let timer = timed(&diag, Op::ToolRun, Some("read"), Some(start)).expect("debug guard");
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let child = thread::Builder::new()
        .name("log-test-cross-drop".to_owned())
        .spawn(move || {
            drop(timer);
            done_tx.send(()).unwrap();
        })
        .unwrap();
    Deadline::after(LIMIT).recv_or_fail(&done_rx, "cross-thread drop");
    child.join().unwrap();
    let line = op_line(&home, "hub.log");
    assert_eq!(line["data"]["op"], "tool.run");
    assert!(line["data"]["ms"].is_u64(), "ms: {line}");
    assert!(
        line["data"].get("alloc_bytes").is_none(),
        "no alloc_bytes: {line}"
    );
    assert!(line["data"].get("allocs").is_none(), "no allocs: {line}");
    assert!(
        line["data"].get("live_delta_bytes").is_none(),
        "no live_delta_bytes: {line}"
    );
}

/// A guard stopped on another thread and dropped on its starting thread
/// keeps `op` and `ms` and still omits every allocation field: a
/// cross-thread stamp stores no snapshot, and the drop never repairs it.
#[test]
fn cross_thread_stop_then_parent_drop_writes_no_alloc_fields() {
    let home = Home::new("ld-timed-cross-stop");
    let (inner, spy) = SpyClock::new();
    let diag = debug_diag(&home, &spy);
    let start = inner.now();
    // No code under test waits on the clock here; it stamps elapsed time (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    inner.advance(Duration::from_millis(7));
    let timer = timed(&diag, Op::ToolRun, Some("read"), Some(start)).expect("debug guard");
    let (stopped_tx, stopped_rx) = mpsc::channel::<Timer>();
    let child = thread::Builder::new()
        .name("log-test-cross-stop".to_owned())
        .spawn(move || {
            let mut timer = timer;
            timer.stop();
            stopped_tx.send(timer).unwrap();
        })
        .unwrap();
    let timer = Deadline::after(LIMIT).recv_or_fail(&stopped_rx, "cross-thread stop");
    child.join().unwrap();
    drop(timer);
    let line = op_line(&home, "hub.log");
    assert_eq!(line["data"]["op"], "tool.run");
    assert!(line["data"]["ms"].is_u64(), "ms: {line}");
    assert!(
        line["data"].get("alloc_bytes").is_none(),
        "no alloc_bytes: {line}"
    );
    assert!(line["data"].get("allocs").is_none(), "no allocs: {line}");
    assert!(
        line["data"].get("live_delta_bytes").is_none(),
        "no live_delta_bytes: {line}"
    );
}

/// A guard dropped on its starting thread carries every allocation field
/// together: `alloc_bytes`, `allocs` and `live_delta_bytes` are one
/// flattened value, so the wire holds all three or none, never a partial
/// set, and no nested `alloc` key leaks.
#[cfg(feature = "alloc-stats")]
#[test]
fn same_thread_timer_writes_all_alloc_fields_together() {
    let home = Home::new("ld-timed-same-alloc");
    let (inner, spy) = SpyClock::new();
    let diag = debug_diag(&home, &spy);
    let start = inner.now();
    // No code under test waits on the clock here; it stamps elapsed time (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    inner.advance(Duration::from_millis(7));
    drop(timed(&diag, Op::ToolRun, Some("read"), Some(start)).expect("debug guard"));
    let line = op_line(&home, "hub.log");
    assert_eq!(line["data"]["op"], "tool.run");
    assert!(line["data"]["ms"].is_u64(), "ms: {line}");
    assert!(
        line["data"]["alloc_bytes"].is_u64(),
        "numeric alloc_bytes: {line}"
    );
    assert!(line["data"]["allocs"].is_u64(), "numeric allocs: {line}");
    assert!(
        line["data"]["live_delta_bytes"].is_i64(),
        "numeric live_delta_bytes: {line}"
    );
    assert!(
        line["data"].get("alloc").is_none(),
        "flattened, no nested alloc: {line}"
    );
}

#[test]
fn diagnostics_tighten_the_logs_directory_and_create_private_files() {
    let home = Home::new("ld-private-modes");
    let logs = home.path().join("logs");
    fs::create_dir(&logs).unwrap();
    fs::set_permissions(&logs, fs::Permissions::from_mode(0o755)).unwrap();

    home.diag(Process::Session, Level::Info).line(
        Severity::Info,
        None,
        "session_started",
        "The session started.",
    );

    assert_eq!(
        fs::metadata(&logs).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(home.file(&pid_file("session")))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}
