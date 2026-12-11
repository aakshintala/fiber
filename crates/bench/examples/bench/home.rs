//! The fixture every workload runs in: a temporary root holding a copy of
//! the binary under test and its colocated keeper binary, a Fiber home and a
//! workspace. The home holds a
//! data-only `openai-responses` provider whose base URL is a fake server on
//! `127.0.0.1`: the default load of a fresh install (`docs/performance.md`,
//! "What a budget covers").

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use fakes::{ProviderServer, Request, Response, TempDir, Watchdog};
use serde_json::{Value, json};

use crate::run::{STOP, System};

/// The fake provider's credential variable.
pub(crate) const KEY_VAR: &str = "FIBER_TEST_FAKE_KEY";

/// How long a session with nothing to do stays running: past any workload.
const SESSION_IDLE_EXIT_MS: u64 = 3_600_000;

/// How long the hub a terminal started stays up after its last client
/// leaves, as `crates/main/tests/screens/terminal.rs` sets it.
const HUB_IDLE_EXIT_MS: u64 = 1_000;

/// Every log text read from a diagnostic home's `logs/`, or why one could
/// not be read.
pub(crate) type DiagnosticLogs = Rc<RefCell<Vec<Result<String, String>>>>;

/// One paced drip after another: 80 bytes every 16 ms, about 5,000 body
/// bytes per second. The relay drips at this steady rate so a scripted
/// reply streams past the session the way a live model sends it, instead
/// of arriving in one loopback burst the terminal would render as one
/// frame.
const DRIP_BYTES: usize = 80;
const DRIP_EVERY: Duration = Duration::from_millis(16);

/// A read's bytes at a time: the relay's largest single read from the
/// provider, split into drips below.
const RELAY_READ: usize = 65_536;

/// The provider's address in a `http://host:port` URL: the fake server
/// serves `http://127.0.0.1:<port>`, with no path. Anything else is a
/// setup error naming the URL, never a default address.
fn upstream_addr(url: &str) -> Result<SocketAddr, String> {
    url.strip_prefix("http://")
        .and_then(|rest| rest.split('/').next())
        .ok_or_else(|| format!("the provider URL has no http:// address: {url:?}"))?
        .parse()
        .map_err(|_| format!("the provider URL holds no host:port: {url:?}"))
}

/// The base URL the install points at the fake provider through: the
/// relay's address when the home paces its provider, the server's own
/// URL otherwise.
fn provider_base_url(server_url: &str, relay: Option<SocketAddr>) -> String {
    match relay {
        Some(addr) => format!("http://{addr}"),
        None => server_url.to_owned(),
    }
}

/// Copies the provider's reply to the session one drip at a time, so the
/// reply streams: reads from `up` and writes each [`DRIP_BYTES`]-sized
/// piece to `down`, pausing `sleep` past every piece. `sleep` is wall
/// time in the workload and a recording no-op under test, so no test
/// waits on the real clock (`docs/testing.md`, "Waits and timeouts").
fn drip_down(
    down: &mut impl Write,
    up: &mut impl Read,
    sleep: &mut impl FnMut(Duration),
) -> std::io::Result<()> {
    let mut buf = [0u8; RELAY_READ];
    loop {
        let n = up.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        for piece in buf.get(..n).unwrap_or_default().chunks(DRIP_BYTES) {
            down.write_all(piece)?;
            sleep(DRIP_EVERY);
        }
    }
}

/// Wall time for the relay's drips: the paced replay runs on the real
/// clock, and the workload never asserts the drip rate.
fn wall_sleep(d: Duration) {
    #[allow(
        clippy::disallowed_methods,
        reason = "the pacing relay drips in wall time; the workload never asserts its rate"
    )]
    thread::sleep(d);
}

/// One relayed connection: the session's request crosses to the provider
/// verbatim on a thread, while the provider's reply drips back here. The
/// copy thread idles in its read once the request has crossed; it leaves
/// when the session closes, after the dripped reply ends. A connection
/// the relay cannot serve ends the replay's turn with the session's own
/// error, so relay failures return silently here.
fn relay_conn(down: TcpStream, upstream: SocketAddr) {
    let Ok(up) = TcpStream::connect(upstream) else {
        return;
    };
    let mut down_read = match down.try_clone() {
        Ok(read) => read,
        Err(_) => return,
    };
    let mut down_write = down;
    let mut up_write = match up.try_clone() {
        Ok(write) => write,
        Err(_) => return,
    };
    thread::spawn(move || {
        #[allow(
            clippy::let_underscore_must_use,
            reason = "a relay copy's failure surfaces as the session's own error"
        )]
        let _ = std::io::copy(&mut down_read, &mut up_write);
    });
    let mut up_read = up;
    let mut sleep = wall_sleep;
    #[allow(
        clippy::let_underscore_must_use,
        reason = "a relay copy's failure surfaces as the session's own error"
    )]
    let _ = drip_down(&mut down_write, &mut up_read, &mut sleep);
}

/// The relay's accept loop: every connection the install pointed at the
/// relay's address relays to the provider. The loop's thread is detached:
/// it ends with the harness process, like the reader threads
/// (`run.rs`, `read_on_thread`).
fn accept_loop(listener: TcpListener, upstream: SocketAddr) {
    for down in listener.incoming() {
        let Ok(down) = down else {
            continue;
        };
        thread::spawn(move || relay_conn(down, upstream));
    }
}

/// Serves the fake provider at `upstream` through a pacing relay on
/// loopback: returns the relay's address, which the install points the
/// provider at instead of the server's own URL.
fn spawn_relay(upstream: &str) -> Result<SocketAddr, String> {
    let addr: SocketAddr = upstream_addr(upstream)?;
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|err| format!("binding the pacing relay: {err}"))?;
    let relay = listener
        .local_addr()
        .map_err(|err| format!("reading the pacing relay's address: {err}"))?;
    thread::spawn(move || accept_loop(listener, addr));
    Ok(relay)
}

/// The temporary root, removed on drop. The copy of `fiber` gives every
/// process the harness starts, the hub and its sessions included, one
/// unique path on its command line, which the matching watchdog kills. If
/// `fiber-keeper` is beside the source binary, it is copied beside this one.
pub(crate) struct Home {
    root: TempDir,
    fiber: PathBuf,
    watchdog: Option<Watchdog>,
    // Held so the provider's base URL answers for the whole run.
    server: ProviderServer,
    // Bypassed background compaction notes served by this home's provider.
    background_notes: Arc<AtomicUsize>,
    // Set on a home built by `debug` and on each child of one: the sink
    // this home's `logs/` are read into when it drops.
    diagnostic_logs: Option<DiagnosticLogs>,
}

const COMPACTION_NOTE_REQUEST: &str =
    "Fiber is about to restart your context. Write a compaction note.";

/// Whether the request's final user input asks Fiber to write a compaction note.
fn is_compaction_note_request(request: &Request) -> bool {
    if request.path.split('?').next() != Some("/v1/responses") {
        return false;
    }
    let Ok(body) = serde_json::from_slice::<Value>(&request.body) else {
        return false;
    };
    let Some(input) = body.get("input").and_then(Value::as_array) else {
        return false;
    };
    let Some(last) = input.last() else {
        return false;
    };
    last.get("role").and_then(Value::as_str) == Some("user")
        && last
            .get("content")
            .and_then(Value::as_str)
            .is_some_and(|text| text.starts_with(COMPACTION_NOTE_REQUEST))
}

/// Whether the next scripted response is a foreground compaction's note.
fn is_compaction_note_reply(response: &Response) -> bool {
    response
        .headers
        .iter()
        .any(|(name, _)| name == "x-fiber-bench-note")
}

/// Answers a background note without advancing the turn's ordered reply script.
fn response_for_request(
    request: &Request,
    replies: &Mutex<VecDeque<Response>>,
    background_notes: &AtomicUsize,
) -> Response {
    let mut replies = replies.lock().unwrap_or_else(PoisonError::into_inner);
    if is_compaction_note_request(request) && !replies.front().is_some_and(is_compaction_note_reply)
    {
        background_notes.fetch_add(1, Ordering::Relaxed);
        return crate::busy::text_reply(crate::busy::COMPACTION_NOTE, 0);
    }
    replies.pop_front().unwrap_or_else(|| {
        Response::status(
            500,
            r#"{"error":"fakes: no scripted response left for this request"}"#,
        )
    })
}

impl Home {
    /// Copies `fiber` into a new root and installs the provider and the
    /// configuration with no turn replies scripted.
    pub(crate) fn new(fiber: &Path) -> Result<Self, String> {
        Self::start(fiber, [], None, None, false)
    }

    /// [`Home::new`] with `diagnostics.level` set to `debug`. The home's
    /// `logs/` are read into the returned sink when it drops.
    pub(crate) fn debug(fiber: &Path) -> Result<(Self, DiagnosticLogs), String> {
        let logs = DiagnosticLogs::default();
        let home = Self::start(fiber, [], Some(Rc::clone(&logs)), None, false)?;
        Ok((home, logs))
    }

    /// A new home from this home's copy of `fiber`. Background compaction-note
    /// requests are answered separately; every other request consumes the next
    /// response of `script`. It shares this home's sink, so it is debug when
    /// this home is.
    pub(crate) fn child(&self, script: impl IntoIterator<Item = Response>) -> Result<Self, String> {
        self.child_with_paced(script, false)
    }

    /// A new home from this home's copy of `fiber`, its provider
    /// answering through a pacing relay: the session reads the script's
    /// reply in steady drips instead of one loopback burst, so a paced
    /// replay renders the way a live stream does. It shares this home's
    /// sink, so it is debug when this home is.
    pub(crate) fn child_paced(
        &self,
        script: impl IntoIterator<Item = Response>,
    ) -> Result<Self, String> {
        self.child_with_paced(script, true)
    }

    /// A child home whose provider answers through a pacing relay when
    /// `paced`, directly otherwise.
    fn child_with_paced(
        &self,
        script: impl IntoIterator<Item = Response>,
        paced: bool,
    ) -> Result<Self, String> {
        Self::start(
            self.fiber(),
            script,
            self.diagnostic_logs.clone(),
            None,
            paced,
        )
    }

    /// A child home configured for the listing workload.
    pub(crate) fn listing_with_keep_exited(
        &self,
        script: impl IntoIterator<Item = Response>,
        keep_exited: Option<usize>,
    ) -> Result<Self, String> {
        Self::start(
            self.fiber(),
            script,
            self.diagnostic_logs.clone(),
            keep_exited,
            false,
        )
    }

    fn start(
        fiber: &Path,
        script: impl IntoIterator<Item = Response>,
        diagnostic_logs: Option<DiagnosticLogs>,
        keep_exited: Option<usize>,
        paced: bool,
    ) -> Result<Self, String> {
        let replies = Mutex::new(script.into_iter().collect::<VecDeque<_>>());
        let background_notes = Arc::new(AtomicUsize::new(0));
        let response_notes = Arc::clone(&background_notes);
        let server = ProviderServer::start_responding(move |request| {
            response_for_request(request, &replies, &response_notes)
        })
        .map_err(|err| format!("starting the fake provider: {err}"))?;
        let relay = if paced {
            Some(
                spawn_relay(&server.url())
                    .map_err(|err| format!("starting the pacing relay: {err}"))?,
            )
        } else {
            None
        };
        let root = TempDir::new("fb");
        for dir in ["h", "w"] {
            create(&root.path().join(dir))?;
        }
        let copy = root.path().join("fiber");
        fs::copy(fiber, &copy)
            .map_err(|err| format!("copying {} into the root: {err}", fiber.display()))?;
        let source_keeper = fiber.with_file_name("fiber-keeper");
        match fs::copy(&source_keeper, root.path().join("fiber-keeper")) {
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!(
                    "copying {} into the root: {err}",
                    source_keeper.display()
                ));
            }
        }
        let pattern = copy
            .to_str()
            .ok_or_else(|| format!("{} is not UTF-8", copy.display()))?;
        let watchdog = Watchdog::matching(pattern);
        let home = Self {
            root,
            fiber: copy,
            watchdog: Some(watchdog),
            server,
            background_notes,
            diagnostic_logs,
        };
        home.install(&provider_base_url(&home.server.url(), relay), keep_exited)?;
        home.seed_models_dev_cache()?;
        Ok(home)
    }

    fn seed_models_dev_cache(&self) -> Result<(), String> {
        // Keep benchmark homes from fetching the catalogue during a timed run.
        let cache = self.home().join("cache/models.dev");
        fs::create_dir_all(&cache).map_err(|err| format!("creating {}: {err}", cache.display()))?;
        let file = cache.join("api.json");
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)
            .and_then(|mut file| std::io::Write::write_all(&mut file, b"{}"))
            .map_err(|err| format!("writing {}: {err}", file.display()))
    }

    fn install(&self, base_url: &str, keep_exited: Option<usize>) -> Result<(), String> {
        let source = self.root.path().join("src");
        write(
            &source.join("extension.json"),
            &json!({
                "name": "fake",
                "version": "v0.0.0",
                "fiber": "0.0.0",
                "api": 1,
                "providers": {"fake": [format!("{base_url}/v1")]}
            }),
        )?;
        write(
            &source.join("providers/fake.json"),
            &json!({
                "name": "fake",
                "credential": {"env": KEY_VAR},
                "models": [{
                    "id": "m",
                    "protocol": "openai-responses",
                    "base_url": format!("{base_url}/v1"),
                    "context_window": fakes::CONTEXT_WINDOW
                }]
            }),
        )?;
        extensions::plan(
            &self.home(),
            &extensions::Request::Path(source),
            "0.0.0",
            &extensions::Origin::github(),
            &System,
        )
        .map_err(|err| format!("planning the provider install: {err:?}"))?
        .commit()
        .map_err(|err| format!("installing the provider: {err:?}"))?;
        write_config(
            &self.home().join("config.json"),
            self.diagnostic_logs.is_some(),
            keep_exited,
        )
    }

    /// The fake provider, which records every request it received.
    pub(crate) fn server(&self) -> &ProviderServer {
        &self.server
    }

    /// The number of background compaction notes this home bypassed from its script.
    pub(crate) fn background_notes(&self) -> usize {
        self.background_notes.load(Ordering::Relaxed)
    }

    pub(crate) fn root(&self) -> &Path {
        self.root.path()
    }

    pub(crate) fn home(&self) -> PathBuf {
        self.root.path().join("h")
    }

    pub(crate) fn workspace(&self) -> PathBuf {
        self.root.path().join("w")
    }

    /// The copy of the binary under test.
    pub(crate) fn fiber(&self) -> &Path {
        &self.fiber
    }

    /// A session's socket.
    pub(crate) fn socket(&self, id: &str) -> PathBuf {
        self.home().join("run").join(id)
    }

    /// The hub's socket, removed when the hub exits.
    pub(crate) fn hub_socket(&self) -> PathBuf {
        self.home().join("run").join("hub")
    }

    /// Kills every process still running the copy, and errs naming them:
    /// at the end of the run no child of the harness remains.
    pub(crate) fn finish(mut self) -> Result<(), String> {
        let pattern = self.fiber.to_string_lossy().into_owned();
        let left = fakes::matching(&pattern, fakes::MUST_SUCCEED_WITHIN / 2)
            .map_err(|err| format!("listing processes: {err}"))?;
        if !left.is_empty() {
            fakes::kill_matching(&pattern, fakes::MUST_SUCCEED_WITHIN / 2)
                .map_err(|err| format!("killing processes: {err}"))?;
        }
        if let Some(watchdog) = self.watchdog.take() {
            watchdog.stand_down(fakes::Deadline::after(STOP));
        }
        if left.is_empty() {
            Ok(())
        } else {
            Err(format!("processes {left:?} outlived their workloads"))
        }
    }
}

impl Drop for Home {
    /// Reads this home's `logs/` before the root is removed, so a home
    /// dropped without `finish` still contributes its lines.
    fn drop(&mut self) {
        if let Some(sink) = &self.diagnostic_logs {
            let logs = read_logs(&self.home().join("logs"));
            sink.borrow_mut().extend(logs);
        }
    }
}

/// The `config.json` a home installs. `diagnostics.level` is `debug` only
/// when the harness reads the home's log lines back.
fn config(debug: bool, keep_exited: Option<usize>) -> Value {
    let mut config = json!({
        "model": "fake/m",
        "session": {"idle_exit_ms": SESSION_IDLE_EXIT_MS},
        "hub": {"idle_exit_ms": HUB_IDLE_EXIT_MS}
    });
    if let Some(keep_exited) = keep_exited
        && let Some(session) = config.get_mut("session").and_then(Value::as_object_mut)
    {
        session.insert("keep_exited".to_owned(), json!(keep_exited));
    }
    if let Some(fields) = config.as_object_mut().filter(|_| debug) {
        fields.insert("diagnostics".to_owned(), json!({"level": "debug"}));
    }
    config
}

/// The text of every direct `*.log` file in `dir`, in file-name order. A
/// file that cannot be read is an `Err` naming it; a missing `dir` holds
/// no logs. Rotated `*.log.1` files and subdirectories are not read.
fn read_logs(dir: &Path) -> Vec<Result<String, String>> {
    let mut paths = match fs::read_dir(dir).and_then(|entries| {
        entries
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()
    }) {
        Ok(paths) => paths,
        Err(err) if err.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(err) => return vec![Err(format!("listing {}: {err}", dir.display()))],
    };
    paths.retain(|path| path.extension() == Some(OsStr::new("log")));
    paths.sort();
    paths
        .iter()
        .map(|path| {
            fs::read_to_string(path).map_err(|err| format!("reading {}: {err}", path.display()))
        })
        .collect()
}

fn create(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|err| format!("creating {}: {err}", dir.display()))
}

fn write_config(file: &Path, debug: bool, keep_exited: Option<usize>) -> Result<(), String> {
    write(file, &config(debug, keep_exited))
}

fn write(file: &Path, value: &Value) -> Result<(), String> {
    if let Some(parent) = file.parent() {
        create(parent)?;
    }
    fs::write(file, value.to_string()).map_err(|err| format!("writing {}: {err}", file.display()))
}

#[cfg(test)]
#[path = "home_tests.rs"]
mod tests;
