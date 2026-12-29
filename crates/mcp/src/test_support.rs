//! One harness for the crate's tests: the fixture directory, the fake
//! clock, and every wait with its named deadline.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use contract::clock::Clock;
use contract::tool::Tool;
use fakes::Deadline;
use fakes::TempDir;
use fakes::clock::FakeClock;
use serde_json::Value;

use crate::prompt::Prompts;
use crate::server::{OpenServer, StartError};
use crate::slot::{Served, Slot};
use crate::start::{
    DEFAULT_CALL_TIMEOUT, DEFAULT_STARTUP_TIMEOUT, ServerSpec, Servers, StartProgress, StartState,
    Started, StdioSpec, Transport,
};

impl ServerSpec {
    /// The stdio half of the spec, panicking for a remote one: tests
    /// that only run stdio servers read every declaration field through
    /// here, so the transport enum stays exhaustive at each site.
    pub(crate) fn stdio(&self) -> &StdioSpec {
        match &self.transport {
            Transport::Stdio(stdio) => stdio,
            Transport::Http { .. } => panic!("a stdio-only test met a remote spec"),
        }
    }

    /// The mutable stdio half of the spec, panicking for a remote one.
    pub(crate) fn stdio_mut(&mut self) -> &mut StdioSpec {
        match &mut self.transport {
            Transport::Stdio(stdio) => stdio,
            Transport::Http { .. } => panic!("a stdio-only test met a remote spec"),
        }
    }
}

/// How long a test waits for a thread or a child, in real time.
///
/// The largest round value that keeps every test's serial deadlines within
/// half of nextest's 120 s kill: the worst test,
/// `a_reap_unlists_under_the_shared_list_lock_before_it_waits`, makes three
/// (start, the lock wait, and the stop: 3 x 10 s = 30 s). A passing run
/// never waits on it; it only bounds a hang.
pub(crate) const WITHIN: Duration = fakes::MUST_SUCCEED_WITHIN;

/// One real-time poll of a file or a child's exit.
const POLL: Duration = Duration::from_millis(50);

/// A `bash -c` script for a server that reads the client's first line,
/// writes its pid to `ready`, and then stays silent under `marker` as
/// argv[0], which survives the `exec`. The pid line proves the start's spawn
/// has returned, since the client sends nothing before that: a test waits
/// for it before it moves the clock to the startup deadline.
pub(crate) fn silent_script(ready: &std::path::Path, marker: &str) -> String {
    let quote = |text: &str| text.replace('\'', "'\\''");
    format!(
        "read -r _\necho $$ > '{}'\nexec -a '{}' /bin/sleep 30",
        quote(&ready.display().to_string()),
        quote(marker)
    )
}

/// One fixture directory and the fake clock every test drives. The setup
/// arms a watchdog matching the fixture directory before any test starts
/// a server: every fixture server runs with the directory as its
/// argument, so a failure or a timeout still kills the detached groups
/// when the setup drops.
pub(crate) struct Setup {
    /// The fixture directory: `tools.json`, `prompts.json`, results.
    pub dir: TempDir,
    /// The fake clock the server waits on.
    pub fake: Arc<FakeClock>,
    /// Kills every process whose command line names the fixture
    /// directory, and their groups, when the setup drops.
    #[allow(dead_code, reason = "held only for its drop")]
    guard: fakes::Watchdog,
}

impl Setup {
    /// A fresh directory and clock, with the guard armed before any
    /// start: the directory is known here, while no server pid is.
    pub(crate) fn new() -> Self {
        let dir = TempDir::new("fiber-mcp-support");
        let guard = fakes::Watchdog::matching(&dir.path().display().to_string());
        Self {
            dir,
            fake: FakeClock::new(),
            guard,
        }
    }

    /// A fresh directory holding `tools`, with a new clock.
    pub(crate) fn with_tools(tools: &Value) -> Self {
        let setup = Self::new();
        setup.tools(tools);
        setup
    }

    /// The clock as the server sees it.
    pub(crate) fn clock(&self) -> Arc<dyn Clock> {
        self.fake.clone()
    }

    /// The fixture directory.
    pub(crate) fn workspace(&self) -> std::path::PathBuf {
        self.dir.path().to_path_buf()
    }

    /// The cache directory for session starts.
    pub(crate) fn cache(&self) -> std::path::PathBuf {
        self.dir.path().join("cache")
    }

    /// The session artifacts directory for binary content.
    pub(crate) fn artifacts(&self) -> std::path::PathBuf {
        self.dir.path().join("artifacts")
    }

    /// Writes `body` to `name` under the fixture directory.
    pub(crate) fn write(&self, name: &str, body: &str) {
        let path = self.dir.path().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("fixture parent");
        }
        std::fs::write(path, body).expect("fixture file");
    }

    /// Writes `tools.json`.
    pub(crate) fn tools(&self, tools: &Value) {
        self.write("tools.json", &tools.to_string());
    }

    /// Writes `prompts.json` from a value.
    pub(crate) fn prompts(&self, prompts: &Value) {
        self.write("prompts.json", &prompts.to_string());
    }

    /// Writes `prompts.json` from a raw body (including `error`).
    pub(crate) fn prompts_raw(&self, body: &str) {
        self.write("prompts.json", body);
    }

    /// Writes one `call-<tool>.json` result body.
    pub(crate) fn result(&self, tool: &str, body: &str) {
        self.write(&format!("call-{tool}.json"), body);
    }

    /// Writes one `prompt-<name>.json` result body.
    pub(crate) fn prompt_result(&self, name: &str, body: &str) {
        self.write(&format!("prompt-{name}.json"), body);
    }

    /// A remote spec for `url` on this directory's cache and clock.
    pub(crate) fn remote_spec(&self, name: &str, url: &str) -> ServerSpec {
        self.remote_spec_with(name, url, Arc::new(FakeTokens::default()))
    }

    pub(crate) fn remote_spec_with(
        &self,
        name: &str,
        url: &str,
        tokens: Arc<dyn contract::mcp_tokens::TokenFiles>,
    ) -> ServerSpec {
        ServerSpec {
            name: name.to_owned(),
            transport: Transport::Http {
                url: url.to_owned(),
                tokens,
            },
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            call_timeout: DEFAULT_CALL_TIMEOUT,
            enabled: None,
            disabled: Vec::new(),
            hints: BTreeMap::new(),
            required: false,
        }
    }

    /// A spec running the shared fixture on this directory.
    pub(crate) fn spec(&self, name: &str) -> ServerSpec {
        ServerSpec {
            name: name.to_owned(),
            transport: Transport::Stdio(StdioSpec {
                command: fakes::mcp_fixture().display().to_string(),
                args: vec![self.dir.path().display().to_string()],
                env: BTreeMap::new(),
                secrets: BTreeMap::new(),
                reader: std::sync::Arc::new(|_| Err(crate::SecretError::Missing)),
                run: None,
            }),
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            call_timeout: DEFAULT_CALL_TIMEOUT,
            enabled: None,
            disabled: Vec::new(),
            hints: BTreeMap::new(),
            required: false,
        }
    }

    /// Starts `specs` through the public `start`, with a deadline naming the wait.
    #[track_caller]
    pub(crate) fn start(&self, specs: Vec<ServerSpec>) -> Started {
        self.start_with_images(specs, FakeImages::ok())
    }

    /// Starts `specs` through the public `start` with `images` as the
    /// image child, with a deadline naming the wait.
    #[track_caller]
    pub(crate) fn start_with_images(
        &self,
        specs: Vec<ServerSpec>,
        images: std::sync::Arc<FakeImages>,
    ) -> Started {
        self.start_with_images_within(specs, images, WITHIN)
    }

    /// As [`start_with_images`], with a caller-given `within` for the
    /// guard; the default stays [`WITHIN`].
    #[track_caller]
    pub(crate) fn start_with_images_within(
        &self,
        specs: Vec<ServerSpec>,
        images: std::sync::Arc<FakeImages>,
        within: Duration,
    ) -> Started {
        self.start_guarded(specs, images, &[], within)
    }

    /// As [`start_with_images_within`](Self::start_with_images_within), but
    /// the guard's `within` begins only once every server in `after` has
    /// reported, so a short guard cannot race those reports.
    #[track_caller]
    pub(crate) fn start_guarded(
        &self,
        specs: Vec<ServerSpec>,
        images: std::sync::Arc<FakeImages>,
        after: &[&str],
        within: Duration,
    ) -> Started {
        let workspace = self.workspace();
        let artifacts = self.artifacts();
        let cache = self.cache();
        let clock = self.clock();
        let images: std::sync::Arc<dyn contract::images::Images> = images;
        // The progress snapshot holds the exact session-start names that
        // have not reported. The bounded result channel lets the ordinary
        // JoinHandle path surface a worker panic without a recovery guard.
        let progress = StartProgress::default();
        let watching = progress.clone();
        let (done, finished) = std::sync::mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("mcp-start".to_owned())
            .spawn(move || {
                done.send(crate::start::start_observed_tracked(
                    specs,
                    &workspace,
                    &artifacts,
                    images,
                    &cache,
                    &clock,
                    "0.0.0",
                    None,
                    None,
                    Some(watching),
                ))
                .unwrap_or(());
            })
            .expect("a thread for the start");
        for name in after.iter().map(|name| (*name).to_owned()) {
            let progress = progress.clone();
            await_until("a server reports before the guard", move || {
                matches!(
                    progress.state(&name),
                    Some(StartState::Failed | StartState::Ready)
                )
            });
        }
        match Deadline::after(within).recv(&finished) {
            Ok(started) => {
                worker.join().expect("the MCP start worker exits");
                started
            }
            Err(_) => match finished.try_recv() {
                Ok(started) => {
                    worker.join().expect("the MCP start worker exits");
                    started
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    worker
                        .join()
                        .expect("the MCP start worker completes without panic");
                    panic!("the MCP start worker exited without a result");
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    let waiting = progress
                        .snapshot()
                        .into_iter()
                        .filter_map(|(name, state)| (state == StartState::Starting).then_some(name))
                        .collect::<Vec<_>>()
                        .join(", ");
                    panic!("waited {within:?} for the start, waiting on [{waiting}]");
                }
            },
        }
    }

    /// Starts the fixture directly, expecting success, with a deadline naming the wait.
    #[track_caller]
    pub(crate) fn start_expect(&self, timeout: Duration) -> OpenServer {
        let script = fakes::mcp_fixture().display().to_string();
        let workspace = self.workspace();
        let arg = workspace.display().to_string();
        Self::start_result(&script, &[arg], &workspace, &self.clock(), timeout)
            .expect("the fixture server starts")
    }

    /// Starts `command` with an explicit workspace and clock, with a deadline naming the wait.
    #[track_caller]
    pub(crate) fn start_result(
        command: &str,
        args: &[String],
        workspace: &std::path::Path,
        clock: &Arc<dyn Clock>,
        timeout: Duration,
    ) -> Result<OpenServer, StartError> {
        let command = command.to_owned();
        let args = args.to_owned();
        let workspace = workspace.to_path_buf();
        let clock = Arc::clone(clock);
        fakes::within("the server start", Deadline::after(WITHIN), move || {
            crate::server::Server::start(
                &command,
                &args,
                &BTreeMap::new(),
                &workspace,
                &clock,
                timeout,
                "0.0.0",
            )
        })
    }

    /// Finds `name` among `started`'s tools.
    pub(crate) fn tool(&self, started: &Started, name: &str) -> Arc<dyn Tool> {
        started
            .tools
            .iter()
            .find(|(_, tool)| tool.definition().name == name)
            .unwrap_or_else(|| panic!("tool {name} is declared"))
            .1
            .clone()
    }

    /// Runs `tool` with no arguments, with a deadline naming the wait.
    #[track_caller]
    pub(crate) fn run(&self, tool: &Arc<dyn Tool>) -> contract::tool::Output {
        let tool = Arc::clone(tool);
        fakes::within("the call", Deadline::after(WITHIN), move || {
            tool.run(
                &Default::default(),
                &fakes::CancelToken::new(),
                &fakes::Recorder::default(),
            )
        })
    }

    /// Runs `prompts.get`, with a deadline naming the wait.
    #[track_caller]
    pub(crate) fn get(
        &self,
        prompts: &Prompts,
        server: &str,
        prompt: &str,
        arguments: &str,
        cancel: &fakes::CancelToken,
    ) -> contract::tool::Output {
        let prompts = prompts.clone();
        let server = server.to_owned();
        let prompt = prompt.to_owned();
        let arguments = arguments.to_owned();
        let cancel = cancel.clone();
        fakes::within("the prompt get", Deadline::after(WITHIN), move || {
            prompts.get(&server, &prompt, &arguments, &cancel)
        })
    }

    /// Serves `slot`, with a deadline naming the wait.
    #[track_caller]
    pub(crate) fn serve(&self, slot: &Arc<Slot>) -> Served {
        let slot = Arc::clone(slot);
        fakes::within("the serve", Deadline::after(WITHIN), move || slot.serve())
    }

    /// Stops `servers`, with a deadline naming the wait.
    #[track_caller]
    pub(crate) fn stop(&self, servers: Servers) {
        fakes::within("the stop", Deadline::after(WITHIN), move || {
            servers.stop();
        });
    }

    /// The fixture's child pid.
    pub(crate) fn pid(&self) -> u32 {
        std::fs::read_to_string(self.dir.path().join("pid.txt"))
            .expect("pid.txt")
            .trim()
            .parse()
            .expect("a pid")
    }

    /// The fixture's grandchild pid, when the `grandchild` switch is set:
    /// `<dir>/grandchild.txt` holds it on one line.
    pub(crate) fn grandchild(&self) -> u32 {
        std::fs::read_to_string(self.dir.path().join("grandchild.txt"))
            .expect("grandchild.txt")
            .trim()
            .parse()
            .expect("a pid")
    }

    /// Whether the fixture spawned (its `pid.txt` exists).
    pub(crate) fn spawned(&self) -> bool {
        self.dir.path().join("pid.txt").exists()
    }

    /// Clears the spawn signal, so a test can tell whether a later call spawns.
    pub(crate) fn forget_spawn(&self) {
        std::fs::remove_file(self.dir.path().join("pid.txt")).expect("pid.txt");
    }

    /// The fixture's request log.
    pub(crate) fn requests(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("requests.log")).unwrap_or_default()
    }

    /// Marks the current end of the fixture's newline-delimited request log.
    pub(crate) fn mark(&self) -> RequestLogMark {
        RequestLogMark {
            line: self.requests().lines().count(),
        }
    }

    /// Returns the fixture's request lines after `after`, in file order.
    pub(crate) fn requests_since(&self, after: &RequestLogMark) -> Vec<String> {
        self.requests()
            .lines()
            .skip(after.line)
            .map(str::to_owned)
            .collect()
    }

    /// Waits for the first request line after `after` matching `predicate`.
    /// The returned mark points immediately after the matching line.
    #[track_caller]
    pub(crate) fn await_request(
        &self,
        after: &RequestLogMark,
        predicate: impl Fn(&str) -> bool + Send + 'static,
    ) -> (String, RequestLogMark) {
        let path = self.dir.path().join("requests.log");
        let mut line = after.line;
        let result = std::sync::Arc::new(std::sync::Mutex::new(None));
        let found = std::sync::Arc::clone(&result);
        await_until("a matching MCP request", move || {
            let log = std::fs::read_to_string(&path).unwrap_or_default();
            for (index, request) in log.lines().enumerate().skip(line) {
                line = index + 1;
                if predicate(request) {
                    *found.lock().expect("the request mark result") =
                        Some((request.to_owned(), RequestLogMark { line }));
                    return true;
                }
            }
            false
        });
        let result = match std::sync::Arc::try_unwrap(result) {
            Ok(result) => result,
            Err(_) => panic!("the request wait released its result"),
        };
        let result = match result.into_inner() {
            Ok(result) => result,
            Err(_) => panic!("the request mark result is not poisoned"),
        };
        match result {
            Some(result) => result,
            None => panic!("the request wait found its line"),
        }
    }

    /// Waits until the log holds `count` lines naming `method`.
    #[track_caller]
    pub(crate) fn await_requests(&self, method: &str, count: usize) {
        let path = self.dir.path().join("requests.log");
        let method = method.to_owned();
        await_until(&format!("{count} `{method}` lines"), move || {
            std::fs::read_to_string(&path)
                .unwrap_or_default()
                .matches(method.as_str())
                .count()
                >= count
        });
    }
}

/// One fake image child: records the bytes each call was given and answers
/// the configured result immediately, so no test waits on a child process.
pub(crate) struct FakeImages {
    calls: std::sync::Mutex<Vec<Vec<u8>>>,
    result: Result<contract::provider::ImageRef, contract::images::ImageError>,
}

impl FakeImages {
    /// One that answers `result`.
    pub(crate) fn with(
        result: Result<contract::provider::ImageRef, contract::images::ImageError>,
    ) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            calls: std::sync::Mutex::new(Vec::new()),
            result,
        })
    }

    /// One that answers a 2x3 PNG reference.
    pub(crate) fn ok() -> std::sync::Arc<Self> {
        Self::with(Ok(contract::provider::ImageRef {
            path: "artifacts/mcp-fake.png".to_owned(),
            mime_type: "image/png".to_owned(),
            width: 2,
            height: 3,
        }))
    }

    /// The bytes each call was given, in order.
    pub(crate) fn calls(&self) -> Vec<Vec<u8>> {
        self.calls.lock().expect("fake images").clone()
    }

    /// How many calls the image child saw.
    pub(crate) fn call_count(&self) -> usize {
        self.calls.lock().expect("fake images").len()
    }
}

impl contract::images::Images for FakeImages {
    fn process(
        &self,
        bytes: &[u8],
        _cancel: &dyn contract::tool::Cancel,
    ) -> Result<contract::provider::ImageRef, contract::images::ImageError> {
        self.calls.lock().expect("fake images").push(bytes.to_vec());
        self.result.clone()
    }
}

/// In-memory credential files; channels force lock races without sleeps.
#[derive(Clone, Default)]
pub(crate) struct FakeTokens {
    pub(crate) state: Arc<std::sync::Mutex<FakeTokenState>>,
}
#[derive(Default)]
pub(crate) struct FakeTokenState {
    pub(crate) records: BTreeMap<String, Value>,
    pub(crate) held: bool,
    pub(crate) locks: usize,
    pub(crate) writes: usize,
    pub(crate) failure: Option<bool>,
    pub(crate) unreadable: bool,
    pub(crate) busy: Option<std::sync::mpsc::Sender<()>>,
    pub(crate) written: Option<std::sync::mpsc::Sender<()>>,
}
struct FakeHeld {
    files: FakeTokens,
    key: String,
}
impl Drop for FakeHeld {
    fn drop(&mut self) {
        self.files.state.lock().unwrap().held = false;
    }
}
impl contract::mcp_tokens::TokenFiles for FakeTokens {
    fn read(&self, key: &str) -> Result<Option<Value>, contract::mcp_tokens::TokenFileError> {
        let state = self.state.lock().unwrap();
        if state.unreadable {
            return Err(contract::mcp_tokens::TokenFileError::Unreadable(
                "credential path".into(),
            ));
        }
        Ok(state.records.get(key).cloned())
    }
    fn try_lock(
        &self,
        key: &str,
    ) -> Result<
        Option<Box<dyn contract::mcp_tokens::HeldTokenFile>>,
        contract::mcp_tokens::TokenFileError,
    > {
        let mut state = self.state.lock().unwrap();
        state.locks += 1;
        if state.held {
            if let Some(busy) = state.busy.take() {
                busy.send(()).unwrap();
            }
            return Ok(None);
        }
        state.held = true;
        Ok(Some(Box::new(FakeHeld {
            files: self.clone(),
            key: key.into(),
        })))
    }
}
impl contract::mcp_tokens::HeldTokenFile for FakeHeld {
    fn read(&self) -> Result<Option<Value>, contract::mcp_tokens::TokenFileError> {
        contract::mcp_tokens::TokenFiles::read(&self.files, &self.key)
    }
    fn write(&self, value: &Value) -> Result<(), contract::mcp_tokens::TokenFileError> {
        use contract::mcp_tokens::TokenFileError;
        let mut state = self.files.state.lock().unwrap();
        if state.failure == Some(false) {
            return Err(TokenFileError::Unwritable("credential path".into()));
        }
        state.records.insert(self.key.clone(), value.clone());
        state.writes += 1;
        if let Some(written) = state.written.take() {
            written.send(()).unwrap();
        }
        if state.failure == Some(true) {
            return Err(TokenFileError::Unsynced("credential path".into()));
        }
        Ok(())
    }
}

/// An opaque cursor into one setup's newline-delimited request log.
#[derive(Clone, Copy)]
pub(crate) struct RequestLogMark {
    line: usize,
}

/// Waits until `probe` holds, polling inside one `within`: the crate's one
/// poll loop. `probe` runs on the watcher's thread; the deadline names the
/// wait and the failure names what was waited for.
#[track_caller]
pub(crate) fn await_until(what: &str, mut probe: impl FnMut() -> bool + Send + 'static) {
    fakes::within(what, Deadline::after(WITHIN), move || {
        loop {
            if probe() {
                return;
            }
            let (_held, probe) = std::sync::mpsc::channel::<()>();
            match Deadline::after(POLL).recv(&probe) {
                Ok(()) | Err(_) => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::Setup;

    #[test]
    fn request_log_marks_preserve_order_and_stop_after_the_first_match() {
        let setup = Setup::new();
        setup.write("requests.log", "{\"method\":\"before\"}\n");
        let after = setup.mark();
        let unmatched = "{\"method\":\"unmatched\"}";
        let first_match = "{\"method\":\"wanted\",\"id\":1}";
        let later_match = "{\"method\":\"wanted\",\"id\":2}";
        let mut log = std::fs::OpenOptions::new()
            .append(true)
            .open(setup.dir.path().join("requests.log"))
            .expect("requests.log opens for append");
        use std::io::Write as _;
        writeln!(log, "{unmatched}").expect("unmatched request appends");
        writeln!(log, "{first_match}").expect("first matching request appends");
        writeln!(log, "{later_match}").expect("later matching request appends");

        assert_eq!(
            setup.requests_since(&after),
            vec![unmatched, first_match, later_match],
            "requests since a mark retain file order",
        );
        let (matched, cursor) =
            setup.await_request(&after, |line| line.contains("\"method\":\"wanted\""));
        assert_eq!(
            matched, first_match,
            "the earliest matching line is returned"
        );
        assert_eq!(
            setup.requests_since(&cursor),
            vec![later_match],
            "the returned cursor is immediately after the matching line",
        );
    }
}
