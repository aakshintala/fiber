//! Helpers the binary-level tests share: the test's one deadline, Fiber
//! home and a fake provider, `fiber` invocations in their own process
//! group, the hub process, socket clients with deadlines, process signals
//! bounded by the deadline, and the guard that kills every session a test
//! started.

#![allow(
    dead_code,
    reason = "each test binary uses its own subset of the helpers"
)]
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]
use std::fs;
use std::io::{self, BufRead, BufReader, ErrorKind, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use contract::clock::Clock;
use fakes::{ProviderServer, Watchdog};
use serde_json::{Value, json};

#[allow(
    clippy::print_stderr,
    reason = "test cleanup outcomes must remain visible during unwinding"
)]
fn report_cleanup_outcome(message: impl std::fmt::Display) {
    eprintln!("{message}");
}

pub(crate) fn is_f_txt_changed_row(row: &str) -> bool {
    row.contains("f.txt") && row.contains("+1 −1")
}

/// Reads a directory's entries, preserving only an expected absence as not-yet.
pub(crate) fn read_dir_entries<I>(
    path: &Path,
    entries: io::Result<I>,
    missing_is_not_yet: bool,
) -> Option<Vec<fs::DirEntry>>
where
    I: IntoIterator<Item = io::Result<fs::DirEntry>>,
{
    let entries = match entries {
        Ok(entries) => entries,
        Err(error) if missing_is_not_yet && error.kind() == ErrorKind::NotFound => return None,
        Err(error) => panic!("failed to read directory {}: {error}", path.display()),
    };
    Some(
        entries
            .into_iter()
            .map(|entry| {
                entry.unwrap_or_else(|error| {
                    panic!("failed to read an entry from {}: {error}", path.display())
                })
            })
            .collect(),
    )
}

pub(crate) mod first_frame;
pub(crate) mod hold;
pub(crate) mod journey;
pub(crate) mod lived_home;
pub(crate) mod package;
pub(crate) mod pty;
pub(crate) mod repo_provider;
pub(crate) mod review_sweep;
pub(crate) mod workspace_identity;

#[allow(
    unused_imports,
    reason = "each test binary uses its own subset of the helpers"
)]
pub(crate) use fakes::wire::{
    function_call, hello, hello_inline_completed, hello_item_done, hello_single_delta, stream,
    text_reply,
};
#[allow(
    unused_imports,
    reason = "each test binary uses its own subset of the helpers"
)]
pub(crate) use fakes::write_record;

/// Resolves the release-gate binary override, falling back to the debug
/// binary unless it names an existing executable file.
pub(crate) fn fiber_binary_for(release_bin: Option<&std::ffi::OsStr>) -> PathBuf {
    let fallback = PathBuf::from(env!("CARGO_BIN_EXE_fiber"));
    let Some(release_bin) = release_bin.filter(|path| !path.is_empty()) else {
        return fallback;
    };
    let Ok(path) = fs::canonicalize(Path::new(release_bin)) else {
        return fallback;
    };
    if fs::metadata(&path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    {
        path
    } else {
        fallback
    }
}

/// The release artifact when the gate supplied a valid override; otherwise
/// the current test build's binary. This reads the test process environment,
/// never a child's environment.
pub(crate) fn fiber_release_binary() -> PathBuf {
    fiber_binary_for(std::env::var_os("FIBER_RELEASE_BIN").as_deref())
}

/// The test's one deadline and its bounds, shared from `fakes`
/// (`docs/testing.md`, "Waits and timeouts").
pub(crate) use fakes::clock::SystemClock;
pub(crate) use fakes::deadline::Deadline;
#[allow(
    unused_imports,
    reason = "only the deadline test reads the bounds; each test binary compiles its own subset"
)]
pub(crate) use fakes::deadline::{BUDGET, CLEANUP, WAITS};

/// A `TimedOut` error naming `what`.
fn timed_out(what: &str) -> io::Error {
    io::Error::new(
        ErrorKind::TimedOut,
        format!("waited until the deadline for {what}"),
    )
}

/// One line from `reader`, with its newline, bounded as a whole by one
/// wait started at entry. A full line already buffered is returned without
/// reading. Otherwise every read subdivides that wait, and at zero it
/// returns a `TimedOut` error naming `what` without reading. `Ok(None)` is
/// the end of the stream before any byte; a partial line at the end is a
/// line.
pub(crate) fn read_line(
    reader: &mut BufReader<UnixStream>,
    deadline: Deadline,
    what: &str,
) -> io::Result<Option<String>> {
    let wait = deadline.start_wait();
    read_line_through(reader, &wait, what)
}

/// One line from `reader` through one started wait's bound: a loop helper's
/// socket reads subdivide the wait it started at entry.
pub(crate) fn read_line_through(
    reader: &mut BufReader<UnixStream>,
    wait: &Deadline,
    what: &str,
) -> io::Result<Option<String>> {
    let mut line = Vec::new();
    loop {
        let buffered = reader.buffer();
        if let Some(end) = buffered.iter().position(|byte| *byte == b'\n') {
            line.extend_from_slice(buffered.get(..=end).unwrap_or_default());
            reader.consume(end + 1);
            break;
        }
        let taken = buffered.len();
        line.extend_from_slice(buffered);
        reader.consume(taken);
        let left = wait.left();
        if left.is_zero() {
            return Err(timed_out(what));
        }
        // macOS refuses a timeout with EINVAL once the peer has closed; a
        // read of a closed socket does not block, so it goes ahead.
        match reader.get_ref().set_read_timeout(Some(left)) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::InvalidInput => {}
            Err(error) => return Err(error),
        }
        match reader.fill_buf() {
            Ok([]) if line.is_empty() => return Ok(None),
            Ok([]) => break,
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error)
                if error.kind() == ErrorKind::TimedOut || error.kind() == ErrorKind::WouldBlock =>
            {
                return Err(timed_out(what));
            }
            Err(error) => return Err(error),
        }
    }
    String::from_utf8(line)
        .map(Some)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))
}

/// Writes all of `bytes` to `stream` in chunks of at most 4 KiB, each
/// bounded by one wait started at entry. At zero it returns a `TimedOut`
/// error naming `what` without writing.
#[track_caller]
pub(crate) fn write_line(
    stream: &mut UnixStream,
    deadline: Deadline,
    bytes: &[u8],
    what: &str,
) -> io::Result<()> {
    let wait = deadline.start_wait();
    write_line_through(stream, &wait, bytes, what)
}

/// Writes all of `bytes` through an already-started wait, without renewing
/// its bound. At zero, it returns a `TimedOut` error naming `what` without
/// writing.
#[track_caller]
pub(crate) fn write_line_through(
    stream: &mut UnixStream,
    wait: &Deadline,
    bytes: &[u8],
    what: &str,
) -> io::Result<()> {
    let mut rest = bytes;
    while !rest.is_empty() {
        let left = wait.left();
        if left.is_zero() {
            return Err(timed_out(what));
        }
        stream.set_write_timeout(Some(left))?;
        let chunk = rest.get(..4096).unwrap_or(rest);
        match stream.write(chunk) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(written) => rest = rest.get(written..).unwrap_or_default(),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error)
                if error.kind() == ErrorKind::TimedOut || error.kind() == ErrorKind::WouldBlock =>
            {
                return Err(timed_out(what));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Runs the blocking call `work` (a connect, a terminal write) on a thread
/// and returns its value, waiting `deadline.left()`: on expiry it panics
/// naming `what`, and a panic in `work` is raised again naming `what`. It
/// never joins the thread.
#[track_caller]
pub(crate) fn bounded<T: Send + 'static>(
    deadline: Deadline,
    what: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> T {
    fakes::within(what, deadline, work)
}

/// `fakes::kill_matching` bounded by `deadline.cleanup()`.
#[track_caller]
pub(crate) fn kill_matching(deadline: Deadline, text: &str) -> io::Result<()> {
    let text = text.to_owned();
    let outer = deadline.cleanup_phase();
    // The listing step is half the enclosing cleanup wait's remaining, read
    // at entry, so a stalled listing expires inside the wait and the failure
    // names the `pgrep` step instead of the outer wait.
    let step = outer.left() / 2;
    fakes::within(
        &format!("killing every process matching {text}"),
        outer,
        move || fakes::kill_matching(&text, step),
    )
}

/// For `Drop` impls: kills every process whose command line holds
/// `text`, and its process group, on a thread that returns at once,
/// never waiting and never panicking. A thread that cannot start
/// sends nothing; the group's watchdog still kills it when the test
/// process exits.
pub(crate) fn kill_matching_detached(text: &str) {
    let text = text.to_owned();
    let spawned = thread::Builder::new().spawn(move || {
        match fakes::kill_matching(&text, fakes::MUST_SUCCEED_WITHIN / 2) {
            Ok(()) | Err(_) => {}
        }
    });
    match spawned {
        Ok(_) | Err(_) => {}
    }
}

/// The timeout branch of a wait for a started process's exit: kills
/// `group`, reaps through `reap` and checks the group empties, each within
/// `deadline.cleanup()`, then panics naming `what`.
#[track_caller]
pub(crate) fn expired<T>(
    deadline: Deadline,
    group: u32,
    reap: &mpsc::Receiver<T>,
    what: &str,
) -> ! {
    // A kill that fails shows as the group not emptying below.
    match fakes::kill_group(group, "KILL") {
        Ok(_) | Err(_) => {}
    }
    let reaped = deadline.cleanup_phase().recv(reap).is_ok();
    assert!(
        fakes::group_empties(group, deadline.cleanup_phase()),
        "waited until the deadline for {what}, and its group outlived the kill"
    );
    panic!("waited until the deadline for {what} (reaped after the kill: {reaped})")
}

/// A temporary root holding Fiber home and the workspace, removed on drop,
/// and the test's deadline. Its name is short: a session's socket path must
/// fit in 103 bytes on macOS.
pub(crate) struct Setup {
    pub(crate) root: fakes::TempDir,
    pub(crate) deadline: Deadline,
    pub(crate) hub_slots: Mutex<Vec<Arc<Mutex<Option<HubProc>>>>>,
}

/// Keeper argv has no workspace: reap only ids recorded in this test's home.
/// Setup owns this fallback for invocations with no SessionGuard and for
/// workspaces nested below the test root. Run before the home is removed.
pub(crate) struct Keepers(pub(crate) PathBuf);

impl Drop for Keepers {
    fn drop(&mut self) {
        for session in log::started_sessions(&self.0) {
            kill_matching_detached(&format!("fiber-keeper {}", session.id.0));
        }
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        drop(Keepers(self.home()));
        let slots = self
            .hub_slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Hubs inherit the test root as their cwd. An idle exit writes
        // `hub_stopped` through `Diag::resources_then_info`; `Diag::append`
        // creates `logs/` on each write, so stop hubs before TempDir removes
        // their working directory.
        for slot in slots.iter() {
            let hub = slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(hub) = hub {
                if std::thread::panicking() {
                    let group = hub.group;
                    // Do not replace the test panic with a cleanup panic.
                    let cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        hub.kill_and_wait();
                    }));
                    match cleanup {
                        Ok(()) => report_cleanup_outcome(format!(
                            "hub group {group} cleanup completed during test unwinding"
                        )),
                        Err(_) => report_cleanup_outcome(format!(
                            "hub group {group} cleanup panicked during test unwinding; preserving the original panic"
                        )),
                    }
                } else {
                    hub.kill_and_wait();
                }
            }
        }
    }
}

impl Setup {
    /// Starts the test's deadline before any setup work.
    pub(crate) fn new() -> Self {
        Self::new_under(&std::env::temp_dir())
    }

    /// As [`Setup::new`], looking up the shared MCP fixture before the
    /// deadline starts: the lookup warms the script past its first-exec
    /// stall under its own bound, so the stall never eats the test's own
    /// wait margin. Tests that never start the fixture keep [`Setup::new`].
    pub(crate) fn new_with_mcp_fixture() -> Self {
        fakes::mcp_fixture();
        Self::new()
    }

    /// As [`Setup::new`], rooted under `parent` for a short socket path.
    pub(crate) fn new_under(parent: &Path) -> Self {
        let setup = Self::new_without_provider_under(parent);
        setup.install_test_provider();
        setup
    }

    /// A home with no provider credentials or configured model, for tests
    /// that exercise first-run behavior.
    pub(crate) fn without_provider() -> Self {
        Self::new_without_provider_under(&std::env::temp_dir())
    }

    fn new_without_provider_under(parent: &Path) -> Self {
        let deadline = Deadline::start();
        let root = fakes::TempDir::under(parent, "fh");
        fs::create_dir_all(root.path().join("h")).unwrap();
        fs::set_permissions(
            root.path().join("h"),
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
        )
        .unwrap();
        fs::create_dir_all(root.path().join("w")).unwrap();
        Self {
            root,
            deadline,
            hub_slots: Mutex::new(Vec::new()),
        }
    }

    fn track_hub(&self, hub: &Arc<Mutex<Option<HubProc>>>) {
        self.hub_slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Arc::clone(hub));
    }

    fn install_test_provider(&self) {
        let server = ProviderServer::start_responding(|_| text_reply("ok")).unwrap();
        self.provider(&server);
        let url = "http://127.0.0.1:1/v1";
        let source = self.root.path().join("test-provider");
        for extension in [self.home().join("extensions/fake"), source.clone()] {
            let manifest_path = extension.join("extension.json");
            let mut manifest: Value =
                serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
            manifest["providers"]["fake"][0] = json!(url);
            write_json(&manifest_path, &manifest);
        }
        self.update_test_provider_model("base_url", json!(url));
    }

    fn update_test_provider_model(&self, field: &str, value: Value) {
        for path in [
            self.home().join("extensions/fake/providers/fake.json"),
            self.root.path().join("test-provider/providers/fake.json"),
        ] {
            let mut provider: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            provider["models"][0][field] = value.clone();
            write_json(&path, &provider);
        }
    }

    pub(crate) fn home(&self) -> PathBuf {
        self.root.path().join("h")
    }

    pub(crate) fn workspace(&self) -> PathBuf {
        self.root.path().join("w")
    }

    /// Installs a provider `fake` with model `m` on `openai-responses` at the
    /// fake server, and makes `fake/m` the configured model.
    pub(crate) fn provider(&self, server: &ProviderServer) {
        let source = self.root.path().join("test-provider");
        write_json(
            &source.join("extension.json"),
            &json!({"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1, "providers": {"fake": [format!("{}/v1", server.url())]}}),
        );
        write_json(
            &source.join("providers/fake.json"),
            &json!({
                "name": "fake",
                "credential": {"env": "FIBER_TEST_FAKE_KEY"},
                "models": [{"id": "m", "protocol": "openai-responses", "base_url": format!("{}/v1", server.url()), "context_window": 100000}]
            }),
        );
        let request = extensions::Request::Path(source);
        install_with_retry(
            &self.home(),
            self.deadline.start_wait(),
            &request,
            "0.0.0",
            None,
        );
        write_json(
            &self.home().join("config.json"),
            &json!({"model": "fake/m", "model_lists": {"models_dev": false}}),
        );
    }

    /// Declares the installed test model `m` as a route that ignores a
    /// declared tool, so the reviewer asks and reads in prose
    /// (`docs/permissions.md`, "Its verdict"). A test whose fake server
    /// scripts the reviewer's replies as text, and tells a reviewer request
    /// from the session's by its lack of tools, calls this after
    /// [`Setup::provider`].
    pub(crate) fn reviewer_in_prose(&self) {
        self.update_test_provider_model("compat", json!({"tool_choice": "ignored"}));
    }

    /// As [`Setup::provider`], with the model's data setting
    /// `deferred_tools` as `deferred` says: the deferral tests run the
    /// provider with deferral on, and the no-deferral case with it off.
    /// Existing callers of [`Setup::provider`] are unchanged.
    pub(crate) fn provider_with_deferral(&self, server: &ProviderServer, deferred: bool) {
        self.provider(server);
        if deferred {
            self.update_test_provider_model("deferred_tools", json!(true));
        }
    }

    /// One `fiber` invocation with `args`: the environment every test
    /// runs under. Release gates may set `FIBER_RELEASE_BIN` to the unpacked
    /// artifact; local and PR runs use the current test build. Session
    /// spawns are refused under a Fiber session ancestor. Stdio is piped;
    /// the caller decides how to wait.
    pub(crate) fn fiber(&self, args: &[&str]) -> Command {
        let executable = fiber_release_binary();
        self.fiber_at(&executable, args)
    }

    /// One invocation of the debug test build. `keeper_child.rs` sets the
    /// debug-only `keeper_bound` from `FIBER_KEEPER_BOUND_MS`, which the
    /// release binary ignores.
    pub(crate) fn fiber_debug_build(&self, args: &[&str]) -> Command {
        self.fiber_at(Path::new(env!("CARGO_BIN_EXE_fiber")), args)
    }

    /// One invocation of an explicitly supplied Fiber executable, with the
    /// same environment and process-group boundary as [`Self::fiber`].
    pub(crate) fn fiber_at(&self, executable: &Path, args: &[&str]) -> Command {
        if args.first() == Some(&"session") {
            let pid = support::peer::Pid(std::process::id());
            let walk = support::peer::walk_ancestors(
                pid,
                &support::peer::KernelProcessRead,
                ::support::clock::Manual::new().as_ref(),
                |argv| {
                    argv.first().is_some_and(|arg| {
                        std::path::Path::new(std::ffi::OsStr::from_bytes(arg)).file_name()
                            == Some(std::ffi::OsStr::new("fiber"))
                    }) && argv.get(1).is_some_and(|arg| arg == b"session")
                },
                |_| false,
            );
            let walk = walk.unwrap_or_else(|incomplete| {
                panic!("Could not inspect ancestor pid {}", incomplete.pid.0)
            });
            if let Some(ancestor) = walk.matched_pids.first() {
                panic!(
                    "Run the suite from a shell outside any Fiber session. Ancestor pid: {}",
                    ancestor.0
                );
            }
        }
        let mut command = Command::new(executable);
        command
            .args(args)
            .current_dir(self.root.path())
            .env_clear()
            .envs(fakes::child_env())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.root.path())
            .env("FIBER_HOME", self.home())
            .env("FIBER_TEST_FAKE_KEY", "sk-test")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        #[cfg(target_os = "linux")]
        if std::env::var_os("FIBER_DEADLINE_BACKTRACE").as_deref()
            == Some(std::ffi::OsStr::new("1"))
        {
            let parent = rustix::process::getpid();
            #[allow(
                unsafe_code,
                reason = "grant the test parent ptrace access before exec for timeout diagnostics"
            )]
            // SAFETY: pre_exec only invokes the async-signal-safe prctl syscall and
            // returns its error; it touches no shared state after fork.
            unsafe {
                command.pre_exec(move || {
                    rustix::process::set_ptracer(rustix::process::PTracer::ProcessID(parent))
                        .map_err(std::io::Error::from)
                });
            }
        }
        command
    }

    pub(crate) fn hub_socket(&self) -> PathBuf {
        self.home().join("run").join("hub")
    }

    pub(crate) fn session_socket(&self, id: &str) -> PathBuf {
        self.home().join("run").join(id)
    }

    pub(crate) fn hub_log(&self) -> String {
        fs::read_to_string(self.home().join("logs").join("hub.log")).unwrap_or_default()
    }
}

/// Plans and commits `request` at `version` against `home`, retrying a
/// transient [`extensions::Error::Busy`] on the test deadline instead
/// of failing at once: under the fake clock's instant sleep a
/// same-home process briefly holding the extensions lock fails `plan`
/// at once, so the helper yields and retries while `wait` has time
/// left. Each retried `Busy` sends on `probe` when one is given, so a
/// test holding the lock knows its hold is what the retry waits out. A
/// lock held past the deadline still fails naming it, keeping the
/// helper-unwrap style. An uncontended install never waits.
pub(crate) fn install_with_retry(
    home: &Path,
    wait: Deadline,
    request: &extensions::Request,
    version: &str,
    probe: Option<mpsc::Sender<()>>,
) {
    loop {
        let clock = fakes::clock::FakeClock::new();
        match extensions::plan(
            home,
            request,
            version,
            &extensions::Origin::github(),
            &*clock,
        ) {
            Err(extensions::Error::Busy) if !wait.left().is_zero() => {
                if let Some(probe) = probe.as_ref() {
                    let _ = probe.send(()).ok();
                }
                std::thread::yield_now();
            }
            Err(extensions::Error::Busy) => {
                panic!("waited until the deadline for the extensions lock");
            }
            plan => {
                plan.unwrap().commit().unwrap();
                return;
            }
        }
    }
}

/// How the last park inside a wait ended. `NeverParked` means a reread
/// satisfied `ready` before any park ran.
// No `#[must_use]`: both existing callers drop this in statement position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParkExit {
    NeverParked,
    Event,
    Expired,
}

/// A `hub.log` wait that wakes on a native file-change notification
/// (Linux inotify, macOS kqueue, through `rustix`): registered before
/// the event-producing command, it rereads the snapshot after
/// registration and after each signal, so an append landing between
/// registration and the first wait is never lost. It returns only after
/// `ready` holds for a fresh reread, or the deadline expires: no polling
/// interval or sleep is introduced.
pub(crate) struct HubLogWatch {
    log: PathBuf,
    watch: PlatformWatch,
}

impl HubLogWatch {
    /// Registers the native change watch on `log`: a reread after this
    /// returns sees every line appended later.
    pub(crate) fn register(log: &Path) -> io::Result<Self> {
        Ok(Self {
            log: log.to_path_buf(),
            watch: PlatformWatch::register(log)?,
        })
    }

    /// Blocks until `ready` holds for a reread of the log, or the wait
    /// started at entry expires: each wake rereads and re-parks under the
    /// wait's remainder, and expiry fails naming `what`. Reports how the
    /// last park ended: a reread that satisfies `ready` before any park ran
    /// reports `NeverParked`, and a park that ran to its bound without a
    /// signal reports `Expired` even though the wait itself succeeded.
    pub(crate) fn wait_until(
        &self,
        deadline: Deadline,
        what: &str,
        ready: impl Fn(&str) -> bool,
    ) -> io::Result<ParkExit> {
        let wait = deadline.start_wait();
        let mut last = ParkExit::NeverParked;
        loop {
            let text = fs::read_to_string(&self.log).unwrap_or_default();
            if ready(&text) {
                return Ok(last);
            }
            let left = wait.left();
            if left.is_zero() {
                return Err(timed_out(what));
            }
            last = self.watch.wait_once(left)?;
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) struct PlatformWatch {
    notify: rustix::fd::OwnedFd,
}

#[cfg(target_os = "linux")]
impl PlatformWatch {
    pub(crate) fn register(log: &Path) -> io::Result<Self> {
        let notify = rustix::fs::inotify::init(
            rustix::fs::inotify::CreateFlags::CLOEXEC | rustix::fs::inotify::CreateFlags::NONBLOCK,
        )?;
        rustix::fs::inotify::add_watch(&notify, log, rustix::fs::inotify::WatchFlags::MODIFY)?;
        Ok(Self { notify })
    }

    pub(crate) fn wait_once(&self, timeout: Duration) -> io::Result<ParkExit> {
        let mut fds = [rustix::event::PollFd::new(
            &self.notify,
            rustix::event::PollFlags::IN,
        )];
        let spec = rustix::event::Timespec {
            tv_sec: timeout.as_secs().min(i64::MAX as u64).cast_signed(),
            tv_nsec: timeout.subsec_nanos() as _,
        };
        // The park itself is the wait: a woken fd and an expired wait end
        // it, and the reread decides correctness; the count only reports
        // how this park ended. A park failure is the wait's error, never
        // an expiry: only a zero count maps to `Expired`.
        let fired = rustix::event::poll(&mut fds, Some(&spec))?;
        // Drain the queued change reports so the next wait parks instead
        // of spinning on a still-readable descriptor.
        let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 512];
        let mut reader = rustix::fs::inotify::Reader::new(&self.notify, &mut buf);
        loop {
            match reader.next() {
                Ok(_) => {}
                Err(error) if error == rustix::io::Errno::AGAIN => break,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(if fired > 0 {
            ParkExit::Event
        } else {
            ParkExit::Expired
        })
    }
}

#[cfg(target_os = "macos")]
pub(crate) struct PlatformWatch {
    queue: rustix::fd::OwnedFd,
    file: rustix::fd::OwnedFd,
}

#[cfg(target_os = "macos")]
impl PlatformWatch {
    // Mutants run on Linux, where this is not compiled; the macOS test job runs it.
    #[cfg_attr(false, mutants::skip)]
    #[allow(
        unsafe_code,
        reason = "kqueue registration for hub.log writes on macOS: the registered vnode fd is the watch's own open file, alive for every wait, and the event buffer is an empty stack array the kernel writes nothing into"
    )]
    pub(crate) fn register(log: &Path) -> io::Result<Self> {
        use rustix::event::kqueue::{Event, EventFilter, EventFlags, VnodeEvents, kevent, kqueue};
        let file = rustix::fs::open(
            log,
            rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )?;
        let queue = kqueue()?;
        // Registration adds the vnode `WRITE` kevent itself, so a write
        // after this returns queues an event: a reread after registration
        // plus a `wait_once` cannot miss it.
        let change = Event::new(
            EventFilter::Vnode {
                vnode: std::os::unix::io::AsRawFd::as_raw_fd(&file),
                flags: VnodeEvents::WRITE,
            },
            EventFlags::ADD | EventFlags::CLEAR,
            std::ptr::null_mut(),
        );
        let mut registered: [std::mem::MaybeUninit<Event>; 0] = [];
        // SAFETY: `file` stays open for the watch's lifetime, so the
        // registered vnode fd is valid; `registered` is an empty stack
        // array the kernel fills with no event, the zero timeout returns
        // at once, and the null udata is never dereferenced.
        unsafe {
            kevent(
                &queue,
                std::slice::from_ref(&change),
                &mut registered,
                Some(Duration::ZERO),
            )
        }?;
        Ok(Self { queue, file })
    }

    // Mutants run on Linux, where this is not compiled; the macOS test job runs it.
    #[cfg_attr(false, mutants::skip)]
    #[allow(
        unsafe_code,
        reason = "kqueue waits for hub.log writes on macOS: the registered vnode fd is the watch's own open file, alive for every wait, and the event buffer is a stack array the kernel writes only within its length"
    )]
    pub(crate) fn wait_once(&self, timeout: Duration) -> io::Result<ParkExit> {
        use rustix::event::kqueue::{Event, kevent};
        let mut events = [std::mem::MaybeUninit::<Event>::uninit(); 1];
        // SAFETY: registration added the vnode `WRITE` kevent in
        // `register`, and `self.file` stays open for the watch's lifetime,
        // so the knote is valid for every wait; the change list is empty,
        // and `events` is a stack array the kernel fills with at most one
        // event.
        let fired = unsafe { kevent(&self.queue, &[], &mut events, Some(timeout)) }?;
        // `kevent` reports through the buffer: the initialized prefix
        // holds the events, so its length is the count.
        Ok(if !fired.0.is_empty() {
            ParkExit::Event
        } else {
            ParkExit::Expired
        })
    }
}

/// A finished `fiber` run whose stdout is one JSON line per line: every
/// binary-level `ask` test reads the same shape, so the event kinds and
/// the session id are shared here (`docs/testing.md`, "Levels").
#[derive(Debug)]
pub(crate) struct Run {
    pub(crate) code: Option<i32>,
    pub(crate) lines: Vec<Value>,
    pub(crate) stderr: String,
}

/// Parses process output into a run, skipping status lines and requiring valid JSON.
pub(crate) fn run_from(output: std::process::Output) -> Run {
    let lines = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter(|line| !is_status(line))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    Run {
        code: output.status.code(),
        lines,
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

impl Run {
    pub(crate) fn session_id(&self) -> &str {
        self.lines[0]["session_id"].as_str().unwrap()
    }

    pub(crate) fn kinds(&self) -> Vec<&str> {
        kinds(&self.lines)
    }

    pub(crate) fn first(&self, kind: &str) -> &Value {
        self.lines
            .iter()
            .find(|line| line["kind"] == kind)
            .unwrap_or_else(|| panic!("no {kind} line"))
    }

    pub(crate) fn all(&self, kind: &str) -> Vec<&Value> {
        self.lines
            .iter()
            .filter(|line| line["kind"] == kind)
            .collect()
    }
}

/// A finished `fiber` run that keeps stdout's text alongside its parsed
/// lines: every binary-level test that pins stdout text while reading
/// parsed events shares this shape (`docs/testing.md`, "Levels").
/// `session_status` lines are dropped; file-specific readers live in local
/// `impl` blocks.
#[derive(Debug)]
pub(crate) struct StdoutRun {
    pub(crate) run: Run,
    pub(crate) stdout: String,
}

impl std::ops::Deref for StdoutRun {
    type Target = Run;

    fn deref(&self) -> &Self::Target {
        &self.run
    }
}

impl From<std::process::Output> for StdoutRun {
    fn from(output: std::process::Output) -> Self {
        let stdout = String::from_utf8(output.stdout).unwrap();
        let lines = stdout
            .lines()
            .filter(|l| !is_status(l))
            .map(|line| serde_json::from_str(line).unwrap_or(Value::Null))
            .collect();
        Self {
            run: Run {
                code: output.status.code(),
                lines,
                stderr: String::from_utf8(output.stderr).unwrap(),
            },
            stdout,
        }
    }
}

/// A finished `fiber` run with stdout and stderr as text: every
/// binary-level text test reads the same shape, so the exit code and the
/// two streams are shared here (`docs/testing.md`, "Levels").
pub(crate) struct Output {
    pub(crate) code: Option<i32>,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

impl From<std::process::Output> for Output {
    fn from(output: std::process::Output) -> Self {
        Self {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }
}

pub(crate) fn write_json(file: &Path, value: &Value) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, value.to_string()).unwrap();
}

/// Every regular file under `roots` holding `needle`, sorted: the
/// secret-output invariant's probe (`import.rs`, `mcp_commands.rs`). A
/// root that cannot be read holds nothing, and symlinked directories are
/// not descended into, so a linked tree cannot loop the walk.
pub(crate) fn files_holding(roots: &[PathBuf], needle: &[u8]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut dirs: Vec<PathBuf> = roots.to_vec();
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if !path.is_symlink() {
                    dirs.push(path);
                }
            } else if path.is_file()
                && fs::read(&path)
                    .map(|bytes| {
                        needle.is_empty()
                            || bytes.windows(needle.len()).any(|window| window == needle)
                    })
                    .unwrap_or(false)
            {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// The hub stderr a [`HubProc::spawn_command_captured`] drain thread keeps:
/// the live text plus the drain's EOF completion, so a teardown read waits
/// for the drain instead of racing it. Rides beside `HubProc`, so no struct
/// field is added and every existing construction and destructure stays
/// unchanged.
pub(crate) struct CapturedStderr {
    pub(crate) snapshot: Arc<Mutex<String>>,
    pub(crate) drained: mpsc::Receiver<()>,
}

impl CapturedStderr {
    /// An already-drained capture holding `text`: for callers with no drain
    /// thread, whose snapshot is complete by construction.
    pub(crate) fn drained_text(text: String) -> Self {
        let (done_tx, drained) = mpsc::channel();
        done_tx.send(()).unwrap_or(());
        Self {
            snapshot: Arc::new(Mutex::new(text)),
            drained,
        }
    }

    /// The drained text: waits for the drain thread's EOF under `bound`,
    /// then clones the complete snapshot, yielding what was captured even
    /// when the lock is poisoned. On a missed bound clones what arrived
    /// with an incompleteness marker instead of replacing the caller's
    /// panic: EOF is already available (every write end is closed once the
    /// child is reaped), so only thread scheduling is outstanding.
    pub(crate) fn text(&self, bound: Deadline) -> String {
        let complete = bound.recv(&self.drained).is_ok();
        let mut text = self
            .snapshot
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone());
        if !complete {
            text.push_str("(stderr drain incomplete: showing what arrived)\n");
        }
        text
    }
}

/// A hub the test started: killed on drop unless forgotten after a clean wait.
pub(crate) struct HubProc {
    pub(crate) child: Option<Child>,
    pub(crate) watchdog: Option<Watchdog>,
    pub(crate) group: u32,
    pub(crate) deadline: Deadline,
}

impl HubProc {
    /// Spawns `fiber hub serve` in its own process group.
    pub(crate) fn spawn(setup: &Setup) -> Self {
        Self::spawn_command(setup.deadline, &mut setup.fiber(&["hub", "serve"]))
    }

    /// Spawns the `hub serve` command `serve`, which runs in its own
    /// process group.
    pub(crate) fn spawn_command(deadline: Deadline, serve: &mut Command) -> Self {
        let mut child = serve.spawn().unwrap();
        let group = child.id();
        let _ = child.stdout.take();
        let _ = child.stderr.take();
        let watchdog = Watchdog::group(group);
        Self {
            child: Some(child),
            watchdog: Some(watchdog),
            group,
            deadline,
        }
    }

    /// Spawns the `hub serve` command `serve` like
    /// [`spawn_command`](Self::spawn_command), keeping its piped stderr: a
    /// drain thread appends every chunk to the returned capture as it
    /// arrives, plus the first read error as its own trailing marker, then
    /// signals EOF and exits with no join. The capture rides beside
    /// `HubProc`, so no struct field is added and every existing
    /// construction and destructure stays unchanged.
    pub(crate) fn spawn_command_captured(
        deadline: Deadline,
        serve: &mut Command,
    ) -> (Self, CapturedStderr) {
        let mut child = serve.spawn().unwrap();
        let group = child.id();
        let _ = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let snapshot = Arc::new(Mutex::new(String::new()));
        let (done_tx, drained) = mpsc::channel();
        if let Some(mut pipe) = stderr_pipe {
            let copy = Arc::clone(&snapshot);
            thread::spawn(move || {
                let (_, error) = drain_stderr_to_snapshot_reported(&mut pipe, &copy);
                if let Some(error) = error {
                    let marker = format!("hub stderr drain error: {error}\n");
                    match copy.lock() {
                        Ok(mut guard) => guard.push_str(&marker),
                        Err(poisoned) => poisoned.into_inner().push_str(&marker),
                    }
                }
                done_tx.send(()).unwrap_or(());
            });
        } else {
            done_tx.send(()).unwrap_or(());
        }
        let watchdog = Watchdog::group(group);
        (
            Self {
                child: Some(child),
                watchdog: Some(watchdog),
                group,
                deadline,
            },
            CapturedStderr { snapshot, drained },
        )
    }

    #[track_caller]
    pub(crate) fn kill(&self, signal: &'static str) {
        fakes::kill_group(self.group, signal).unwrap();
    }

    /// Waits under the test's [`Deadline`] for a hub that exits on its own,
    /// then asserts nothing remains in its group.
    #[track_caller]
    pub(crate) fn wait(mut self) -> ExitStatus {
        let mut child = self.child.take().expect("the hub child is still owned");
        let group = self.group;
        let deadline = self.deadline;
        let (done, finished) = mpsc::channel();
        thread::spawn(move || done.send(child.wait()).unwrap());
        let status = match deadline.recv(&finished) {
            Ok(status) => status.unwrap(),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                expired(deadline, group, &finished, "the hub to exit")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("the hub's wait thread ended before the hub exited")
            }
        };
        assert!(
            !fakes::group_alive(group),
            "the hub left a process in its group behind"
        );
        self.watchdog
            .take()
            .expect("the hub watchdog is still owned")
            .stand_down(deadline.cleanup_phase());
        status
    }

    /// Kills the hub's group, then waits under the test's [`Deadline`] for
    /// the hub to exit. For a test-sent SIGKILL: the hub's exit is proved by
    /// reaping it, and other members are not waited on.
    #[track_caller]
    pub(crate) fn kill_and_wait(mut self) -> ExitStatus {
        fakes::kill_group(self.group, "KILL").unwrap();
        let mut child = self.child.take().expect("the hub child is still owned");
        let group = self.group;
        let deadline = self.deadline;
        let (done, finished) = mpsc::channel();
        thread::spawn(move || done.send(child.wait()).unwrap());
        let status = match deadline.recv(&finished) {
            Ok(status) => status.unwrap(),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                expired(deadline, group, &finished, "the killed hub to exit")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("the hub's wait thread ended before the hub exited")
            }
        };
        self.watchdog
            .take()
            .expect("the hub watchdog is still owned")
            .stand_down(deadline.cleanup_phase());
        status
    }
}

impl Drop for HubProc {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let panicking = thread::panicking();
        let cleanup = self.deadline.cleanup_phase();
        let signalled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            fakes::kill_group(self.group, "KILL")
        }));
        let (done, finished) = mpsc::channel();
        thread::spawn(move || match done.send(child.wait()) {
            Ok(()) | Err(_) => {}
        });
        let reaped = cleanup.recv(&finished);
        if panicking {
            let group_emptied = fakes::group_empties(self.group, cleanup);
            report_cleanup_outcome(format!(
                "HubProc drop during test unwinding (group {}): kill={:?}, child_reap={:?}, group_empty={group_emptied}",
                self.group,
                signalled
                    .as_ref()
                    .map_err(|_| "panic")
                    .map(|result| result.as_ref().map(|_| ())),
                reaped
                    .as_ref()
                    .map(|result| result.as_ref().map(|status| status.to_string())),
            ));
            return;
        }
        match signalled {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => panic!("could not send KILL to hub group {}: {error}", self.group),
            Err(payload) => std::panic::resume_unwind(payload),
        }
        match reaped {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => panic!(
                "could not reap hub in process group {}: {error}",
                self.group
            ),
            Err(_) => panic!(
                "waited until the cleanup deadline for hub group {} to exit",
                self.group
            ),
        }
        assert!(
            fakes::group_empties(self.group, cleanup),
            "hub process group {} still has a live member at the cleanup deadline",
            self.group
        );
        if let Some(watchdog) = self.watchdog.take() {
            watchdog.stand_down(cleanup);
        }
    }
}

/// Installs the fake provider and spawns the terminal at 120 by 32.
pub(crate) fn with_provider(setup: &Setup, server: &ProviderServer) -> DetachedTerminal {
    setup.provider(server);
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m"}),
    );
    let hub = Arc::new(Mutex::new(None));
    let (client, _) = connect_detached_hub(setup, &hub);
    let run = pty::Run::spawn(
        setup,
        120,
        32,
        &[],
        &[
            ("FIBER_TEST_FAKE_KEY", "sk-test"),
            ("TERM", "xterm-256color"),
        ],
    );
    DetachedTerminal::new(run, hub, client)
}

/// Takes ownership of the detached hub while locked, then stops it without
/// holding the mutex.
pub(crate) fn stop_detached(hub: &Mutex<Option<DetachedHub>>) {
    let mut detached = hub
        .lock()
        .unwrap()
        .take()
        .expect("the detached hub started");
    detached.stop();
}

/// A pty run attached to the test's per-home detached hub.
pub(crate) struct DetachedTerminal {
    pub(crate) run: pty::Run,
    hub: Arc<Mutex<Option<DetachedHub>>>,
    client: Option<Socket>,
}

impl DetachedTerminal {
    pub(crate) fn new(run: pty::Run, hub: Arc<Mutex<Option<DetachedHub>>>, client: Socket) -> Self {
        Self {
            run,
            hub,
            client: Some(client),
        }
    }

    pub(crate) fn spawn(
        setup: &Setup,
        cols: u16,
        rows: u16,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> Self {
        let hub = Arc::new(Mutex::new(None));
        let (client, _) = connect_detached_hub(setup, &hub);
        let run = pty::Run::spawn(setup, cols, rows, args, env);
        Self::new(run, hub, client)
    }

    pub(crate) fn stop_hub(&mut self) {
        drop(self.client.take());
        stop_detached(&self.hub);
    }
}

impl std::ops::Deref for DetachedTerminal {
    type Target = pty::Run;
    fn deref(&self) -> &Self::Target {
        &self.run
    }
}

impl std::ops::DerefMut for DetachedTerminal {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.run
    }
}

/// Copies a command's program, arguments, working directory and environment
/// into a shell command that invokes it through `"$@"`.
pub(crate) fn inherit_command(shell: &mut Command, command: &Command) {
    shell.arg(command.get_program()).args(command.get_args());
    if let Some(dir) = command.get_current_dir() {
        shell.current_dir(dir);
    }
    for (key, value) in command.get_envs() {
        if let Some(value) = value {
            shell.env(key, value);
        } else {
            shell.env_remove(key);
        }
    }
}

/// A hub started below a short-lived shell, so its process tree no longer
/// shares the test process's session ancestry after the shell exits.
pub(crate) struct DetachedHub {
    pub(crate) group: u32,
    pub(crate) hub_pid: u32,
    deadline: Deadline,
    watchdog: Option<Watchdog>,
    stopped: bool,
}

impl DetachedHub {
    /// Starts `serve` in a new process group through a shell that exits after
    /// recording the hub pid. The shell backgrounds the command without job
    /// control, keeping it in the shell's group, then is reaped here.
    pub(crate) fn spawn_command(deadline: Deadline, serve: &mut Command) -> Self {
        let pidfile_dir = fakes::TempDir::under(&std::env::temp_dir(), "fiber-detached-hub");
        let pidfile = pidfile_dir.path().join("hub.pid");
        let mut shell = Command::new("/bin/sh");
        shell
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .arg("-c")
            .arg("\"$@\" & echo $! > \"$0\"")
            .arg(&pidfile)
            .process_group(0);
        inherit_command(&mut shell, serve);
        let mut child = shell
            .spawn()
            .unwrap_or_else(|error| panic!("could not start detached hub shell: {error}"));
        let group = child.id();
        let watchdog = Watchdog::group(group);
        let (done, exited) = mpsc::channel();
        thread::spawn(move || done.send(child.wait()).unwrap_or(()));
        match deadline.recv(&exited) {
            Ok(Ok(status)) if status.success() => {}
            Ok(Ok(status)) => panic!("detached hub shell exited with {status}"),
            Ok(Err(error)) => panic!("could not reap detached hub shell {group}: {error}"),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                match fakes::kill_group(group, "KILL") {
                    Ok(true) => {}
                    Ok(false) if !fakes::group_alive(group) => {}
                    Ok(false) => panic!("could not kill detached hub shell group {group}"),
                    Err(error) => {
                        panic!("could not kill detached hub shell group {group}: {error}")
                    }
                }
                panic!("waited past the deadline for detached hub shell {group} to exit");
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("detached hub shell {group} wait ended without a result")
            }
        }
        let hub_pid = fs::read_to_string(&pidfile)
            .unwrap_or_else(|error| {
                panic!("could not read detached hub pidfile {pidfile:?}: {error}")
            })
            .trim()
            .parse::<u32>()
            .unwrap_or_else(|error| panic!("invalid detached hub pidfile {pidfile:?}: {error}"));
        assert!(hub_pid > 1, "detached hub pid {hub_pid} is not signalable");
        assert_eq!(
            process_group_id(hub_pid),
            group,
            "detached hub {hub_pid} did not remain in shell process group {group}"
        );
        Self {
            group,
            hub_pid,
            deadline,
            watchdog: Some(watchdog),
            stopped: false,
        }
    }

    /// Terminates the group's members and proves no live member remains.
    #[track_caller]
    pub(crate) fn stop(&mut self) {
        if self.stopped {
            return;
        }
        let panicking = thread::panicking();
        let cleanup = self.deadline.cleanup_phase();
        // If TERM does not remove the group, the bounded exit wait below
        // escalates to KILL and reports a group that remains alive.
        let term = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            fakes::kill_group(self.group, "TERM")
        }));
        if panicking {
            report_cleanup_outcome(format!(
                "detached hub group {} TERM during test unwinding: {:?}",
                self.group,
                term.as_ref()
                    .map_err(|_| "panic")
                    .map(|result| result.as_ref().map(|_| ())),
            ));
        }
        if !panicking {
            match term {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => panic!(
                    "could not send TERM to detached hub group {}: {error}",
                    self.group
                ),
                Err(payload) => std::panic::resume_unwind(payload),
            }
        }
        let grace = cleanup.within(cleanup.left() / 4);
        let grace_emptied = fakes::group_empties(self.group, grace);
        if panicking {
            report_cleanup_outcome(format!(
                "detached hub group {} empty after TERM during test unwinding: {grace_emptied}",
                self.group
            ));
        }
        if !grace_emptied {
            // If KILL does not remove the group, report the live members
            // after the cleanup deadline.
            let killed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                fakes::kill_group(self.group, "KILL")
            }));
            if panicking {
                report_cleanup_outcome(format!(
                    "detached hub group {} KILL during test unwinding: {:?}",
                    self.group,
                    killed
                        .as_ref()
                        .map_err(|_| "panic")
                        .map(|result| result.as_ref().map(|_| ())),
                ));
            }
            if !panicking {
                match killed {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => panic!(
                        "could not send KILL to detached hub group {}: {error}",
                        self.group
                    ),
                    Err(payload) => std::panic::resume_unwind(payload),
                }
            }
            let emptied = fakes::group_empties(self.group, cleanup);
            if panicking {
                report_cleanup_outcome(format!(
                    "detached hub group {} empty after KILL during test unwinding: {emptied}",
                    self.group
                ));
            }
            if !panicking {
                assert!(
                    emptied,
                    "process group {} still has a live member at the cleanup deadline",
                    self.group
                );
            }
        }
        if let Some(watchdog) = self.watchdog.take() {
            if panicking {
                drop(watchdog);
            } else {
                watchdog.stand_down(cleanup);
            }
        }
        self.stopped = true;
    }
}

impl Drop for DetachedHub {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn group_has_live_members(group: u32) -> bool {
    fs::read_dir("/proc")
        .unwrap_or_else(|error| panic!("could not scan /proc for process group {group}: {error}"))
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_string_lossy().parse::<u32>().ok())
        .any(|pid| {
            fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| {
                    let fields = stat
                        .rsplit_once(')')?
                        .1
                        .split_whitespace()
                        .collect::<Vec<_>>();
                    Some(fields.first()? != &"Z" && fields.get(2)?.parse::<u32>().ok()? == group)
                })
                .unwrap_or(false)
        })
}

#[cfg(target_os = "macos")]
pub(crate) fn group_has_live_members(group: u32) -> bool {
    fakes::group_alive(group)
}

fn process_group_id(pid: u32) -> u32 {
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
    u32::try_from(rustix::process::getpgid(Some(pid)).unwrap().as_raw_pid()).unwrap()
}

/// `fiber ask` with its stdout kept drained and its stderr kept for a failure.
pub(crate) struct Running {
    pub(crate) child: Child,
    pub(crate) watchdog: Watchdog,
    pub(crate) group: u32,
    pub(crate) stdout: mpsc::Receiver<String>,
    pub(crate) stderr: Arc<Mutex<String>>,
    pub(crate) deadline: Deadline,
}

/// Sends each line of `pipe`, mapped by `map`, on a thread until the pipe or
/// the receiver closes. A read or `map` that panics ends the channel.
pub(crate) fn line_channel<T: Send + 'static>(
    pipe: impl io::Read + Send + 'static,
    map: impl Fn(String) -> T + Send + 'static,
) -> mpsc::Receiver<T> {
    let (tx, lines) = mpsc::channel();
    thread::spawn(move || {
        for line in io::BufReader::new(pipe).lines() {
            if tx.send(map(line.unwrap())).is_err() {
                break;
            }
        }
    });
    lines
}

/// [`line_channel`] over `child`'s piped stdout.
pub(crate) fn stdout_lines(child: &mut Child) -> mpsc::Receiver<String> {
    line_channel(child.stdout.take().unwrap(), |line| line)
}

/// Sends each line of `pipe` as written, its newline kept, until the pipe
/// ends, a read fails or the receiver closes.
pub(crate) fn raw_line_channel(pipe: impl io::Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (tx, lines) = mpsc::channel();
    thread::spawn(move || {
        let mut reader = io::BufReader::new(pipe);
        loop {
            let mut line = Vec::new();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    lines
}

/// Reads `pipe` to its end on a thread, then sends its text once, with the
/// read error if there was one.
pub(crate) fn text_channel(
    mut pipe: impl io::Read + Send + 'static,
) -> mpsc::Receiver<(String, Option<io::Error>)> {
    let (tx, text) = mpsc::channel();
    thread::spawn(move || {
        let mut read = String::new();
        let error = pipe.read_to_string(&mut read).err();
        match tx.send((read, error)) {
            Ok(()) | Err(_) => {}
        }
    });
    text
}

/// Runs the blocking wait `reap` on a thread and sends what it returns.
pub(crate) fn reaping<T: Send + 'static>(
    reap: impl FnOnce() -> T + Send + 'static,
) -> mpsc::Receiver<T> {
    let (done, finished) = mpsc::channel();
    thread::spawn(move || match done.send(reap()) {
        Ok(()) | Err(_) => {}
    });
    finished
}

/// Waits under `deadline` for `reap`, the wait on a child of `group`. A
/// timeout or a lost wait thread goes through [`expired`], naming `what`.
#[track_caller]
pub(crate) fn exit_within<T: Send + 'static>(
    deadline: Deadline,
    group: u32,
    what: &str,
    reap: impl FnOnce() -> T + Send + 'static,
) -> T {
    let finished = reaping(reap);
    match deadline.recv(&finished) {
        Ok(reaped) => reaped,
        Err(_) => expired(deadline, group, &finished, what),
    }
}

/// Waits for `child` to exit, within one fresh wait of `deadline`.
#[track_caller]
pub(crate) fn reap(mut child: Child, deadline: Deadline) -> ExitStatus {
    let finished = reaping(move || child.wait());
    deadline
        .start_wait()
        .recv_or_fail(&finished, "the process to exit")
        .unwrap()
}

/// The next stdout line of `kind`, within one fresh wait of `deadline`.
#[track_caller]
pub(crate) fn live_event(lines: &mpsc::Receiver<String>, kind: &str, deadline: Deadline) -> Value {
    let wait = deadline.start_wait();
    loop {
        let text = wait
            .recv(lines)
            .unwrap_or_else(|error| panic!("waiting for live stdout {kind}: {error}"));
        let line: Value = serde_json::from_str(&text).unwrap();
        if line["kind"] == kind {
            return line;
        }
    }
}

/// Hands `each` the lines left in `lines` until its pipe ends.
#[track_caller]
pub(crate) fn rest_of_stdout<T>(
    deadline: Deadline,
    lines: &mpsc::Receiver<T>,
    mut each: impl FnMut(T),
) {
    loop {
        match deadline.recv(lines) {
            Ok(line) => each(line),
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("waited until the deadline for the rest of stdout")
            }
        }
    }
}

/// The whole stderr a [`text_channel`] sends once its pipe ends.
#[track_caller]
pub(crate) fn whole_stderr(
    deadline: Deadline,
    stderr: &mpsc::Receiver<(String, Option<io::Error>)>,
) -> String {
    match deadline.recv(stderr) {
        Ok((text, _)) => text,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            panic!("waited until the deadline for the session's stderr")
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("the stderr reader ended without its text")
        }
    }
}

/// `fiber` with `args` in the workspace, in a watched group, its stdout
/// drained line by line and its stderr kept for a failure.
#[track_caller]
pub(crate) fn start_streaming(setup: &Setup, args: &[&str]) -> Running {
    let mut command = setup.fiber(args);
    command.current_dir(setup.workspace());
    let (mut child, watchdog) = spawn_watched(&mut command);
    let group = child.id();
    let stdout = stdout_lines(&mut child);
    let mut pipe = child.stderr.take().unwrap();
    let stderr = Arc::new(Mutex::new(String::new()));
    let stderr_copy = Arc::clone(&stderr);
    thread::spawn(move || {
        let mut text = String::new();
        match io::Read::read_to_string(&mut pipe, &mut text) {
            Ok(_) | Err(_) => {}
        }
        *stderr_copy.lock().unwrap() = text;
    });
    Running {
        child,
        watchdog,
        group,
        stdout,
        stderr,
        deadline: setup.deadline,
    }
}

/// Waits for a [`start_streaming`] process to exit 0 with its group empty.
#[track_caller]
pub(crate) fn finish_streaming(running: Running) {
    let Running {
        mut child,
        watchdog,
        group,
        stdout,
        stderr,
        deadline,
    } = running;
    let finished = reaping(move || child.wait());
    let status = match deadline.recv(&finished) {
        Ok(status) => status.unwrap(),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            expired(deadline, group, &finished, "fiber to exit")
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("fiber's wait thread ended before fiber exited")
        }
    };
    assert_clean_exit(status, &stderr, group);
    drop(stdout);
    watchdog.stand_down(deadline.cleanup_phase());
}

#[track_caller]
fn assert_clean_exit(status: ExitStatus, stderr: &Mutex<String>, group: u32) {
    assert!(status.success(), "stderr: {}", stderr.lock().unwrap());
    assert!(
        !fakes::group_alive(group),
        "fiber left a process in its group"
    );
}

/// A [`Running`] whose group a second guard kills until it is seen empty.
pub(crate) struct Guarded {
    running: Running,
    guard: KillGroup,
}

impl std::ops::Deref for Guarded {
    type Target = Running;

    fn deref(&self) -> &Running {
        &self.running
    }
}

/// [`start_streaming`] with that second guard.
#[track_caller]
pub(crate) fn start_guarded(setup: &Setup, args: &[&str]) -> Guarded {
    let running = start_streaming(setup, args);
    let guard = KillGroup(running.group);
    Guarded { running, guard }
}

/// [`finish_streaming`] for a [`Guarded`], killing the group on a lost wait
/// thread as on a timeout.
#[track_caller]
pub(crate) fn finish_guarded(guarded: Guarded) {
    let Guarded {
        running:
            Running {
                mut child,
                watchdog,
                group,
                stdout,
                stderr,
                deadline,
            },
        guard,
    } = guarded;
    let status = exit_within(deadline, group, "fiber to exit", move || child.wait()).unwrap();
    assert_clean_exit(status, &stderr, group);
    // The group is empty. Skip the drop, which would kill it again.
    std::mem::forget(guard);
    drop(stdout);
    watchdog.stand_down(deadline.cleanup_phase());
}

/// A client on the hub's socket or a session's. Every read and write takes
/// what remains of the test's [`Deadline`]: expiry panics naming what was
/// awaited, while the far end closing the socket ends [`until_close`] and
/// panics from [`recv`] and [`until`] naming the wait the close cut short.
pub(crate) struct Socket {
    pub(crate) write: Mutex<UnixStream>,
    pub(crate) read: Mutex<BufReader<UnixStream>>,
    /// Lines [`recv_answer`] read past, returned by [`Socket::next`] first.
    kept: Mutex<std::collections::VecDeque<Value>>,
    /// Set by [`Socket::pumped`]: the lines a reader thread took off the
    /// socket, `None` once the far end closed it.
    pump: Option<Mutex<mpsc::Receiver<Option<Value>>>>,
    /// Context for the timeout dump, set once after connect at the sites
    /// that hold a session's stderr snapshot and log directory.
    diag: Option<Diag>,
    deadline: Deadline,
}

/// What a session-socket wait prints when the deadline expires: the live
/// stderr snapshot the drain thread keeps, and the directory holding the
/// session's `events.jsonl`. The snapshot rides an `Arc` so the drain
/// thread appends while the wait reads.
pub(crate) struct Diag {
    stderr: Arc<Mutex<String>>,
    log_dir: PathBuf,
    pid: Option<u32>,
}

impl Diag {
    pub(crate) fn new(stderr: Arc<Mutex<String>>, log_dir: PathBuf) -> Self {
        Self {
            stderr,
            log_dir,
            pid: None,
        }
    }

    pub(crate) fn with_pid(mut self, pid: u32) -> Self {
        self.pid = Some(pid);
        self
    }

    /// The timeout message for `what` with the lines `got` so far: the old
    /// first line, then the stderr snapshot, then the session-log tail. The
    /// stderr lock is released before the log file is read, and a poisoned
    /// lock yields what was captured, so the dump never replaces the
    /// timeout panic with its own.
    pub(crate) fn report(&self, what: &str, got: &[Value]) -> String {
        let stderr = self
            .stderr
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone());
        let mut message = timeout_message(what, got, &stderr, &session_log_tail(&self.log_dir));
        if let Some(trace) = self.pid.and_then(::support::deadline::child_backtrace) {
            message.push_str("\nfiber child thread backtrace:\n");
            message.push_str(&trace);
        }
        message
    }

    /// The closed-socket message for `what` with the lines `got` so far:
    /// the old first line, then the stderr snapshot and the session-log
    /// tail, with the received-lines dump last so a long dump cannot push
    /// the diagnostics past the CI output cap. The stderr lock is released
    /// before the log file is read, and a poisoned lock yields what was
    /// captured, so the dump never replaces the closed panic with its own.
    pub(crate) fn report_closed(&self, what: &str, got: &[Value]) -> String {
        let stderr = self
            .stderr
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone());
        closed_message(what, got, &stderr, &session_log_tail(&self.log_dir))
    }
}

/// The session-log lines a timeout dump shows: the last 20 complete lines
/// of `dir/events.jsonl`, mirroring the hub-start report's tail. A trailing
/// fragment without its newline is still being written, so it is dropped;
/// a missing log reads as empty.
pub(crate) fn session_log_tail(dir: &Path) -> String {
    const TAIL: usize = 20;
    let text = fs::read_to_string(dir.join("events.jsonl")).unwrap_or_default();
    let complete = text.rfind('\n').map_or("", |end| &text[..=end]);
    let lines: Vec<&str> = complete.lines().collect();
    let start = lines.len().saturating_sub(TAIL);
    lines[start..].join("\n")
}

/// The session-log tails a failure report shows: one `session <name>:`
/// block per session directory under `sessions`, sorted by name, each
/// holding that session's [`session_log_tail`]. A missing or unreadable
/// directory reads as empty, and a stray non-directory entry is skipped;
/// an empty block means "unreadable or absent", never evidence of an
/// absent job. It never panics, so it is safe on a failing run's path.
pub(crate) fn session_logs_tail(sessions: &Path) -> String {
    let Ok(entries) = fs::read_dir(sessions) else {
        return String::new();
    };
    let mut names: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        if entry.path().is_dir() {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort();
    names
        .iter()
        .map(|name| {
            format!(
                "session {name}:\n{}",
                session_log_tail(&sessions.join(name))
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The timeout message: the old first line naming `what` and `got`, then
/// the stderr snapshot (or the still-running marker when nothing was
/// captured yet), then the session-log tail.
pub(crate) fn timeout_message(what: &str, got: &[Value], stderr: &str, log_tail: &str) -> String {
    let stderr = if stderr.is_empty() {
        "(still running: no stderr captured yet)"
    } else {
        stderr
    };
    format!(
        "waited until the deadline for {what}; got {got:?}\n\
         fiber stderr:\n\
         {stderr}\n\
         session log tail (events.jsonl, last 20 lines):\n\
         {log_tail}"
    )
}

/// The closed-socket message: the old first line naming `what`, then the
/// stderr snapshot (or the captured-nothing marker when it is empty),
/// then the session-log tail, with the received-lines dump last so a long
/// dump cannot push the diagnostics past the CI output cap. The empty
/// marker never says the session is still running: the socket already
/// closed.
fn closed_message(what: &str, got: &[Value], stderr: &str, log_tail: &str) -> String {
    let stderr = if stderr.is_empty() {
        "(no stderr captured)"
    } else {
        stderr
    };
    format!(
        "the socket closed while waiting for {what}\n\
         fiber stderr:\n\
         {stderr}\n\
         session log tail (events.jsonl, last 20 lines):\n\
         {log_tail}\n\
         got {got:?}"
    )
}

/// Reads `pipe` to its end like [`drain_stderr_to_snapshot`], also
/// returning the first read error's text: the hub-hello capture prints it
/// as its own section, while existing callers keep the wrapper that drops
/// it. The text and the snapshot hold exactly what the wrapper would.
pub(crate) fn drain_stderr_to_snapshot_reported(
    pipe: &mut impl io::Read,
    snapshot: &Arc<Mutex<String>>,
) -> (String, Option<String>) {
    let mut text = String::new();
    let mut first_error: Option<String> = None;
    let mut chunk = [0_u8; 4096];
    let mut pending: Vec<u8> = Vec::new();
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                pending.extend_from_slice(&chunk[..read]);
                let piece = take_decoded_prefix(&mut pending);
                text.push_str(&piece);
                match snapshot.lock() {
                    Ok(mut guard) => guard.push_str(&piece),
                    Err(poisoned) => poisoned.into_inner().push_str(&piece),
                }
            }
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(error.to_string());
                }
                break;
            }
        }
    }
    if !pending.is_empty() {
        let piece = String::from_utf8_lossy(&pending);
        text.push_str(&piece);
        match snapshot.lock() {
            Ok(mut guard) => guard.push_str(&piece),
            Err(poisoned) => poisoned.into_inner().push_str(&piece),
        }
    }
    (text, first_error)
}

/// Reads `pipe` to its end, appending every chunk to `snapshot` as it
/// arrives while returning the full text: the timeout dump sees stderr
/// written before the timeout, and the caller still gets the whole stream
/// once at EOF. A multibyte character split across two reads is kept whole:
/// trailing bytes that do not yet decode wait for the next read, so neither
/// the text nor the snapshot ever holds a replacement character for one.
/// An unreadable or empty stream snapshots as empty.
pub(crate) fn drain_stderr_to_snapshot(
    pipe: &mut impl io::Read,
    snapshot: &Arc<Mutex<String>>,
) -> String {
    drain_stderr_to_snapshot_reported(pipe, snapshot).0
}

/// Moves every complete character out of `pending`, leaving only trailing
/// bytes that may complete a character once more arrive: the valid prefix,
/// with each invalid byte replaced. A trailing fragment with no error
/// length is an incomplete character, so it stays for the next read.
fn take_decoded_prefix(pending: &mut Vec<u8>) -> String {
    let mut piece = String::new();
    loop {
        match str::from_utf8(pending) {
            Ok(valid) => {
                piece.push_str(valid);
                pending.clear();
                return piece;
            }
            Err(error) => {
                let up_to = error.valid_up_to();
                if up_to > 0 {
                    // `valid_up_to` is always a character boundary.
                    let valid = str::from_utf8(&pending[..up_to]).unwrap_or_default();
                    piece.push_str(valid);
                    pending.drain(..up_to);
                    continue;
                }
                match error.error_len() {
                    Some(len) => {
                        piece.push('\u{FFFD}');
                        pending.drain(..len);
                    }
                    None => return piece,
                }
            }
        }
    }
}

impl Socket {
    /// Connects to `path` on a thread bounded by the deadline.
    #[track_caller]
    pub(crate) fn connect(deadline: Deadline, path: &Path) -> Self {
        let target = path.to_owned();
        let stream = bounded(
            deadline,
            &format!("a connection to {}", path.display()),
            move || UnixStream::connect(target),
        );
        Self::from(
            deadline,
            stream.expect("the socket accepted before the deadline"),
        )
    }

    #[track_caller]
    pub(crate) fn send(&self, line: &str) {
        let mut bytes = line.as_bytes().to_vec();
        if !line.ends_with('\n') {
            bytes.push(b'\n');
        }
        let mut write = self.write.lock().unwrap();
        if let Err(error) = write_line(&mut write, self.deadline, &bytes, "sending a line") {
            panic!("writing the socket: {error}");
        }
    }

    /// Writes one socket line through an already-started wait without
    /// renewing its bound.
    #[track_caller]
    pub(crate) fn send_through(&self, wait: &Deadline, line: &str) {
        let mut bytes = line.as_bytes().to_vec();
        if !line.ends_with('\n') {
            bytes.push(b'\n');
        }
        let mut write = self.write.lock().unwrap();
        if let Err(error) = write_line_through(&mut write, wait, &bytes, "sending a line") {
            panic!("writing the socket: {error}");
        }
    }

    /// One socket line: a line, or `None` when the far end closed the
    /// socket. Neither by the deadline panics naming `what`, with the lines
    /// before it.
    pub(crate) fn next(&self, what: &str, got: &[Value]) -> Option<Value> {
        self.next_through(&self.deadline, what, got)
    }

    /// Fixes one wait's bound now on this socket's deadline: a loop helper
    /// takes every line of its wait through the result.
    pub(crate) fn start_wait(&self) -> Deadline {
        self.deadline.start_wait()
    }

    /// One socket line through one started wait's bound instead of the
    /// root's: a loop helper takes every line of its wait through the wait
    /// it started at entry.
    pub(crate) fn next_through(&self, wait: &Deadline, what: &str, got: &[Value]) -> Option<Value> {
        if let Some(line) = self.kept.lock().unwrap().pop_front() {
            return Some(line);
        }
        if let Some(pump) = &self.pump {
            return match wait.recv(&pump.lock().unwrap()) {
                Ok(line) => line,
                Err(mpsc::RecvTimeoutError::Timeout) => match &self.diag {
                    Some(diag) => panic!("{}", diag.report(what, got)),
                    None => panic!("waited until the deadline for {what}; got {got:?}"),
                },
                Err(mpsc::RecvTimeoutError::Disconnected) => None,
            };
        }
        match read_line_through(&mut self.read.lock().unwrap(), wait, what) {
            Ok(None) => None,
            Ok(Some(buf)) => {
                let line = buf.trim_end_matches(&['\r', '\n'][..]).to_owned();
                Some(serde_json::from_str(&line).unwrap_or(Value::String(line)))
            }
            Err(error) if error.kind() == ErrorKind::TimedOut => match &self.diag {
                Some(diag) => panic!("{}", diag.report(what, got)),
                None => panic!("waited until the deadline for {what}; got {got:?}"),
            },
            Err(error) => panic!("reading the socket while waiting for {what}: {error}"),
        }
    }
}

pub(crate) fn recv(client: &Socket, what: &str) -> Value {
    match client.next(what, &[]) {
        Some(line) => line,
        None => panic!("the socket closed while waiting for {what}"),
    }
}

/// The answer to command `id`: the line whose `payload.command_id` is `id`.
/// `docs/invocation.md` orders no other line against it, so a feed line may
/// come first: lines before it stay for the caller's next [`recv`] or
/// [`until`], in order, except `attention` lines, which are dropped too.
#[track_caller]
pub(crate) fn recv_answer(client: &Socket, id: &str, what: &str) -> Value {
    let wait = client.deadline.start_wait();
    let mut passed = Vec::new();
    let answer = loop {
        match client.next_through(&wait, what, &passed) {
            // A shell run's own lines carry its command id too, and none of
            // them is its answer.
            Some(line)
                if matches!(
                    line.get("kind").and_then(Value::as_str),
                    Some("shell_command_started" | "shell_command_delta" | "shell_command")
                ) =>
            {
                passed.push(line);
            }
            Some(line) if line["payload"]["command_id"] == id => break line,
            Some(line) if line.get("kind").and_then(Value::as_str) == Some("attention") => {}
            Some(line) => passed.push(line),
            None => panic!("the socket closed while waiting for {what}; got {passed:?}"),
        }
    };
    let mut kept = client.kept.lock().unwrap();
    for line in passed.into_iter().rev() {
        kept.push_front(line);
    }
    answer
}

/// Collects socket lines until `done`, every line through one wait
/// started at entry: expiry panics naming `what`, and the socket closing
/// first panics too. To wait for a live line written after a subscription,
/// skipping the fold's replay, use [`until_after`]; [`until_replayed`]
/// waits for a replayed line instead.
pub(crate) fn until(
    client: &Socket,
    what: &str,
    mut done: impl FnMut(&Value) -> bool,
) -> Vec<Value> {
    let wait = client.deadline.start_wait();
    let mut lines = Vec::new();
    loop {
        let line = match client.next_through(&wait, what, &lines) {
            Some(line) => line,
            None => match &client.diag {
                Some(diag) => panic!("{}", diag.report_closed(what, &lines)),
                None => panic!("the socket closed while waiting for {what}; got {lines:?}"),
            },
        };
        let stop = done(&line);
        lines.push(line);
        if stop {
            return lines;
        }
    }
}

/// Collects socket lines until the far end closes the socket, every line
/// through one wait started at entry.
pub(crate) fn until_close(client: &Socket) -> Vec<Value> {
    let wait = client.deadline.start_wait();
    let mut lines = Vec::new();
    while let Some(line) = client.next_through(&wait, "the socket to close", &lines) {
        lines.push(line);
    }
    lines
}

/// A `full` subscription and the bound its acknowledgement carries: a wait
/// for a live event starts after this `last_seq`, and an answer is matched
/// by its command id (`docs/invocation.md`, "What each command does").
pub(crate) struct Subscribed {
    /// The `command_accepted` acknowledgement.
    pub(crate) ack: Value,
    /// `ack["payload"]["result"]["last_seq"]` as `u64`: the `seq` of the
    /// last line the fold sends before the stream goes live, `None` when
    /// `result` is absent on an empty log.
    pub(crate) last_seq: Option<u64>,
    /// The `session_id` the subscribe named, `None` on a direct socket.
    pub(crate) session: Option<String>,
}

/// Subscribes `full` to `session` through the hub.
#[track_caller]
pub(crate) fn subscribe(client: &Socket, session: &str) -> Subscribed {
    subscribe_as(client, "c_sub", session)
}

/// Subscribes `full` to `session` through the hub under the caller's
/// command id.
#[track_caller]
pub(crate) fn subscribe_as(client: &Socket, id: &str, session: &str) -> Subscribed {
    subscribe_through(client, id, Some(session))
}

/// Subscribes `full` on a session's own socket, which takes no
/// `session_id`.
#[track_caller]
pub(crate) fn subscribe_direct(client: &Socket) -> Subscribed {
    subscribe_through(client, "c_sub", None)
}

/// Sends the subscribe line with `id`, naming `session` through the hub
/// and none on a direct socket, and takes the acknowledgement: lines
/// before it stay for the caller's next [`recv`] or [`until`] in order
/// ([`recv_answer`]'s contract).
fn subscribe_through(client: &Socket, id: &str, session: Option<&str>) -> Subscribed {
    match session {
        Some(session) => client.send(&format!(
            "{{\"id\":\"{id}\",\"session_id\":\"{session}\",\"command\":\"subscribe\",\"args\":{{\"level\":\"full\"}}}}"
        )),
        None => client.send(&format!(
            "{{\"id\":\"{id}\",\"command\":\"subscribe\",\"args\":{{\"level\":\"full\"}}}}"
        )),
    }
    let ack = recv_answer(client, id, "the subscribe acknowledgement");
    assert_eq!(ack["kind"], "command_accepted", "{ack}");
    accepted(ack, session.map(str::to_owned))
}

/// The subscription an accepted acknowledgement carries.
pub(crate) fn accepted(ack: Value, session: Option<String>) -> Subscribed {
    let last_seq = ack["payload"]["result"]["last_seq"].as_u64();
    Subscribed {
        ack,
        last_seq,
        session,
    }
}

impl Subscribed {
    /// The subscription a hand-sent subscribe's accepted acknowledgement
    /// carries: the bound for waits after a subscribe the caller sent and
    /// read itself instead of through [`subscribe`]. The caller checked
    /// the acknowledgement; only its `result.last_seq` is read here.
    pub(crate) fn from_ack(session: Option<&str>, ack: Value) -> Subscribed {
        accepted(ack, session.map(str::to_owned))
    }
}

/// Subscribes `full` on a fake session socket, waiting for the
/// acknowledgement under the caller's deadline alone.
#[track_caller]
pub(crate) fn subscribe_client(deadline: Deadline, client: &fakes::Client) -> Subscribed {
    if let Err(error) = client.send_by(
        r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
        &|| deadline.left(),
    ) {
        panic!("writing the socket: {error}");
    }
    let Some(ack) = client.recv_until(deadline, |line| {
        line.get("kind").and_then(Value::as_str) == Some("command_accepted")
            && line["payload"]["command_id"] == "c_sub"
    }) else {
        panic!("no subscribe acknowledgement arrived before the deadline");
    };
    accepted(ack, None)
}

/// Collects socket lines until `done`, every line through one wait started
/// at entry, like [`until`]: expiry and the socket closing panic as
/// [`until`] does. A line the fold replayed never reaches `done`: only a
/// line written after the subscription's [`Subscribed::last_seq`] for the
/// subscribed session does. Lines without `seq` reach `done` unchanged, as
/// do lines of another session on a hub connection. Every line read is
/// returned, replayed ones included.
#[track_caller]
pub(crate) fn until_after(
    client: &Socket,
    since: &Subscribed,
    what: &str,
    done: impl FnMut(&Value) -> bool,
) -> Vec<Value> {
    until_matching(client, since, what, done, false)
}

/// Collects socket lines until `done`, like [`until_after`], and follows a
/// reopened stream by rebinding its replay bound to `stream_reopened`'s
/// `payload.last_seq`. The reopen line itself does not reach `done`.
#[track_caller]
pub(crate) fn until_after_reopen(
    client: &Socket,
    since: &Subscribed,
    what: &str,
    mut done: impl FnMut(&Value) -> bool,
) -> Vec<Value> {
    let wait = client.start_wait();
    let mut bound = since.last_seq;
    let mut lines = Vec::new();
    loop {
        let line = match client.next_through(&wait, what, &lines) {
            Some(line) => line,
            None => match &client.diag {
                Some(diag) => panic!("{}", diag.report_closed(what, &lines)),
                None => panic!("the socket closed while waiting for {what}; got {lines:?}"),
            },
        };
        let reopens_since = line["kind"] == "stream_reopened"
            && since
                .session
                .as_deref()
                .is_some_and(|session| line["payload"]["session_id"].as_str() == Some(session));
        if reopens_since {
            bound =
                Some(line["payload"]["last_seq"].as_u64().unwrap_or_else(|| {
                    panic!("stream_reopened line has no payload.last_seq: {line}")
                }));
        }
        let replayed = !reopens_since
            && bound.is_some_and(|bound| {
                line.get("seq")
                    .and_then(Value::as_u64)
                    .is_some_and(|seq| seq <= bound)
                    && match &since.session {
                        Some(session) => {
                            line.get("session_id").and_then(Value::as_str) == Some(session)
                        }
                        None => true,
                    }
            });
        let stop = !reopens_since && !replayed && done(&line);
        lines.push(line);
        if stop {
            return lines;
        }
    }
}

/// Collects socket lines until `done`, every line through one wait started
/// at entry, like [`until_after`], but only a line the fold replayed
/// reaches `done`: a line carrying a `seq` at or below the subscription's
/// [`Subscribed::last_seq`] for the subscribed session.
#[track_caller]
pub(crate) fn until_replayed(
    client: &Socket,
    since: &Subscribed,
    what: &str,
    done: impl FnMut(&Value) -> bool,
) -> Vec<Value> {
    until_matching(client, since, what, done, true)
}

/// Collects socket lines through one wait started at entry, like [`until`]:
/// expiry and the socket closing panic as [`until`] does. When `replayed`
/// only a replayed line reaches `done`, else only a live one; every line
/// read is returned either way, ending on the first line `done` accepts.
fn until_matching(
    client: &Socket,
    since: &Subscribed,
    what: &str,
    mut done: impl FnMut(&Value) -> bool,
    replayed: bool,
) -> Vec<Value> {
    let wait = client.start_wait();
    let mut lines = Vec::new();
    loop {
        let line = match client.next_through(&wait, what, &lines) {
            Some(line) => line,
            None => match &client.diag {
                Some(diag) => panic!("{}", diag.report_closed(what, &lines)),
                None => panic!("the socket closed while waiting for {what}; got {lines:?}"),
            },
        };
        if is_reopened(&line, since) {
            let session = since.session.as_deref().unwrap_or("the session");
            panic!(
                "read stream_reopened for {session} while waiting for {what}; \
                 the new fold restarts seq, so take a new Subscribed"
            );
        }
        let stop = if is_replayed(&line, since) == replayed {
            done(&line)
        } else {
            false
        };
        lines.push(line);
        if stop {
            return lines;
        }
    }
}

/// Whether `line` is a line the fold replayed: it carries a `seq` at or
/// below the subscription's bound, for the subscribed session. Without a
/// bound nothing is replayed; a line without `seq` is ephemeral
/// (`docs/events.md`, "Durable and ephemeral") and never replayed. A
/// subscription naming no session matches every line.
fn is_replayed(line: &Value, since: &Subscribed) -> bool {
    let Some(bound) = since.last_seq else {
        return false;
    };
    let Some(seq) = line.get("seq").and_then(Value::as_u64) else {
        return false;
    };
    if seq > bound {
        return false;
    }
    match &since.session {
        None => true,
        Some(session) => line.get("session_id").and_then(Value::as_str) == Some(session),
    }
}

/// Whether `line` reopens the subscribed session with a new fold: a
/// `stream_reopened` carries no `seq`, and its `payload` holds the
/// `session_id` the new fold belongs to. A subscription naming no session
/// matches every reopening.
fn is_reopened(line: &Value, since: &Subscribed) -> bool {
    line.get("kind").and_then(Value::as_str) == Some("stream_reopened")
        && match &since.session {
            None => true,
            Some(session) => line["payload"]["session_id"].as_str() == Some(session.as_str()),
        }
}

/// A peer that reads the subscribe line, reports it, then writes `lines`:
/// every assertion on the reported line stays on the test thread, where a
/// failure fails the test.
pub(crate) fn subscribe_peer(lines: Vec<&'static str>) -> (Socket, mpsc::Receiver<String>) {
    let deadline = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    let (mine, peer) = UnixStream::pair().unwrap();
    let (sent_tx, sent) = mpsc::channel();
    thread::spawn(move || {
        let mut peer = peer;
        let mut reader = BufReader::new(peer.try_clone().unwrap());
        let line = read_line(&mut reader, deadline, "the subscribe line")
            .unwrap()
            .unwrap();
        sent_tx.send(line).unwrap_or(());
        for line in lines {
            write_line(&mut peer, deadline, line.as_bytes(), "the fixed lines").unwrap();
        }
    });
    (Socket::from(deadline, mine), sent)
}

/// A peer that writes `lines` without reading: for waits, where the test
/// sends nothing first.
pub(crate) fn replay_peer(lines: Vec<&'static str>) -> Socket {
    let deadline = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    let (mine, peer) = UnixStream::pair().unwrap();
    thread::spawn(move || {
        let mut peer = peer;
        for line in lines {
            write_line(&mut peer, deadline, line.as_bytes(), "the fixed lines").unwrap();
        }
    });
    Socket::from(deadline, mine)
}

pub(crate) fn subscribed_since(last_seq: Option<u64>, session: Option<&str>) -> Subscribed {
    Subscribed {
        ack: json!({}),
        last_seq,
        session: session.map(str::to_owned),
    }
}

/// The `hub.log` lines a startup-failure report shows, matching the
/// installed-hub start helper's tail.
pub(crate) const HUB_LOG_TAIL: usize = 20;

/// The tail of `log`: its last [`HUB_LOG_TAIL`] lines, or the whole log
/// when shorter. An empty log stays empty.
pub(crate) fn hub_log_tail(log: &str) -> String {
    let lines: Vec<&str> = log.lines().collect();
    lines[lines.len().saturating_sub(HUB_LOG_TAIL)..].join("\n")
}

/// What a hub that did not start left behind: the child status a
/// `try_wait` snapshots (`None` for a hub still running or never spawned)
/// and the tail of `hub.log`. The snapshot neither waits on the child nor
/// kills it; the watchdog `HubProc::spawn_command` arms stays the teardown
/// owner.
fn hub_start_report(setup: &Setup, hub: &Mutex<Option<HubProc>>) -> String {
    let status = hub
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_mut()
        .and_then(|process| process.child.as_mut()?.try_wait().ok().flatten());
    let state = match status {
        Some(status) => format!("exited ({status})"),
        None => "was still running".to_owned(),
    };
    format!(
        "{state}; hub.log tail (last {HUB_LOG_TAIL} lines):\n{}",
        hub_log_tail(&setup.hub_log())
    )
}

/// Reports whether a detached hub's process group still has a live member.
pub(crate) fn detached_hub_start_report(
    _setup: &Setup,
    hub: &Mutex<Option<DetachedHub>>,
) -> String {
    match hub
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
    {
        Some(hub) if group_has_live_members(hub.group) => {
            format!("process group {} still has a live member", hub.group)
        }
        Some(hub) => format!("process group {} has no live members", hub.group),
        None => "was not started".to_owned(),
    }
}

/// Connects to the hub through `doors::hub::connect`, starting
/// `fiber hub serve` when none runs. The starter records the hub for the
/// caller to kill and wait. Returns the client and the `hub_hello`.
#[track_caller]
pub(crate) fn connect_hub(setup: &Setup, hub: &Arc<Mutex<Option<HubProc>>>) -> (Socket, Value) {
    connect_hub_within(setup, hub, setup.deadline.left())
}

pub(crate) struct HubConnect<T, Start, Report> {
    pub(crate) serve: Command,
    pub(crate) wait: Duration,
    pub(crate) bound: Deadline,
    pub(crate) name: &'static str,
    pub(crate) stretched: bool,
    pub(crate) start: Start,
    pub(crate) report: Report,
    pub(crate) marker: std::marker::PhantomData<fn() -> T>,
}

/// Connects to a hub through `doors::hub::connect`, starting it when none
/// runs. `start` owns the hub-specific spawn operation; `report` describes
/// the hub if startup or the handshake fails.
#[track_caller]
pub(crate) fn connect_hub_started<T: Send + 'static, Start, Report>(
    setup: &Setup,
    hub: &Arc<Mutex<Option<T>>>,
    config: HubConnect<T, Start, Report>,
) -> (Socket, Value)
where
    Start: FnMut(Deadline, &mut Command) -> T + Send + 'static,
    Report: Fn(&Setup, &Mutex<Option<T>>) -> String,
{
    let HubConnect {
        mut serve,
        wait,
        bound,
        name,
        stretched,
        mut start,
        report,
        ..
    } = config;
    let slot = Arc::clone(hub);
    let deadline = setup.deadline;
    let home = setup.home();
    let (done, connected) = mpsc::channel();
    thread::spawn(move || {
        let mut spawn = move || {
            *slot.lock().unwrap() = Some(start(deadline, &mut serve));
            Ok(())
        };
        let result = if stretched {
            let clock = StretchedClock {
                anchor: SystemClock.now(),
                scale: u32::try_from(wait.as_millis() / doors::hub::CONNECT_DEADLINE.as_millis())
                    .unwrap_or(1)
                    .max(1),
            };
            doors::hub::connect(&home, &mut spawn, &clock)
        } else {
            doors::hub::connect(&home, &mut spawn, &SystemClock)
        };
        done.send(result).unwrap();
    });
    let connected = match bound.recv(&connected) {
        Ok(Ok(connected)) => connected,
        Ok(Err(error)) => panic!(
            "hub connect failed with {error} waiting for the {name} to start and say hub_hello: the hub {}",
            report(setup, hub)
        ),
        Err(mpsc::RecvTimeoutError::Timeout) => panic!(
            "waited {wait:?} for the {name} to start and say hub_hello: the hub {}",
            report(setup, hub)
        ),
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!(
            "the {name} connect thread ended without a result: the hub {}",
            report(setup, hub)
        ),
    };
    let hello = serde_json::to_value(&connected.1).unwrap();
    (Socket::from(deadline, connected.0), hello)
}

/// Connects to a hub whose parent shell is reaped as soon as it starts the hub.
#[track_caller]
pub(crate) fn connect_detached_hub(
    setup: &Setup,
    hub: &Arc<Mutex<Option<DetachedHub>>>,
) -> (Socket, Value) {
    let serve = setup.fiber(&["hub", "serve"]);
    connect_detached_hub_started(setup, hub, serve, true)
}

/// Connects to a detached hub using a caller-configured `serve` command.
#[track_caller]
pub(crate) fn connect_detached_hub_with_serve(
    setup: &Setup,
    hub: &Arc<Mutex<Option<DetachedHub>>>,
    serve: Command,
    stretched: bool,
) -> Socket {
    let (client, hello) = connect_detached_hub_started(setup, hub, serve, stretched);
    assert_eq!(hello["kind"], "hub_hello");
    client
}

fn connect_detached_hub_started(
    setup: &Setup,
    hub: &Arc<Mutex<Option<DetachedHub>>>,
    serve: Command,
    stretched: bool,
) -> (Socket, Value) {
    connect_hub_started(
        setup,
        hub,
        HubConnect {
            serve,
            wait: setup.deadline.left(),
            bound: setup.deadline,
            name: "detached hub",
            stretched,
            start: DetachedHub::spawn_command,
            report: detached_hub_start_report,
            marker: std::marker::PhantomData,
        },
    )
}

/// The process clock running `scale` times slower, so the product's 5 s
/// connect deadline spans the test's own: a hub started from a freshly
/// built executable can take longer than 5 s on a loaded machine.
struct StretchedClock {
    anchor: std::time::Instant,
    scale: u32,
}

impl Clock for StretchedClock {
    fn now(&self) -> std::time::Instant {
        self.anchor + SystemClock.now().saturating_duration_since(self.anchor) / self.scale
    }

    fn wall(&self) -> std::time::SystemTime {
        SystemClock.wall()
    }

    fn sleep(&self, d: Duration) {
        SystemClock.sleep(d);
    }

    fn wait_until(
        &self,
        until: Option<std::time::Instant>,
        wait: &mut dyn FnMut(Option<Duration>),
    ) {
        let bound = until.map(|until| until.saturating_duration_since(self.now()) * self.scale);
        wait(bound);
    }

    #[track_caller]
    fn subscribe(&self, _waker: std::sync::Weak<dyn contract::clock::Wake>) {}
}

/// [`connect_hub`] with the whole connect, the hub's start and the
/// `hub_hello` read included, bounded by `wait` on the wall clock. `connect`
/// blocks, so it runs on a thread whose result the test receives with the
/// deadline. A zero `wait` keeps the clock's scale at 1.
#[track_caller]
pub(crate) fn connect_hub_within(
    setup: &Setup,
    hub: &Arc<Mutex<Option<HubProc>>>,
    wait: Duration,
) -> (Socket, Value) {
    setup.track_hub(hub);
    let serve = setup.fiber(&["hub", "serve"]);
    connect_hub_started(
        setup,
        hub,
        HubConnect {
            serve,
            wait,
            bound: setup.deadline.within(wait),
            name: "hub",
            stretched: true,
            start: HubProc::spawn_command,
            report: hub_start_report,
            marker: std::marker::PhantomData,
        },
    )
}

impl Socket {
    pub(crate) fn from(deadline: Deadline, stream: UnixStream) -> Self {
        let read = stream.try_clone().unwrap();
        Self {
            write: Mutex::new(stream),
            read: Mutex::new(BufReader::new(read)),
            kept: Mutex::default(),
            pump: None,
            diag: None,
            deadline,
        }
    }

    /// Registers the timeout dump's context: the stderr snapshot the drain
    /// thread keeps and the session's log directory. Without it the timeout
    /// branch keeps the old message, so other `Socket` users are unaffected.
    pub(crate) fn set_diag(&mut self, diag: Diag) {
        self.diag = Some(diag);
    }

    /// Replaces the socket's deadline: a test that proved one wait expires
    /// proves it on a zero or short bound instead of spending what remains
    /// of the test's own deadline (`docs/testing.md`, "Waits and timeouts").
    pub(crate) fn set_deadline(&mut self, deadline: Deadline) {
        self.deadline = deadline;
    }

    /// Reads the socket on a thread from now on, so a client the test holds
    /// open and does not read never fills its socket buffer and wedges the
    /// hub's relay (macOS buffers 8 KiB per Unix socket, Linux ~212 KiB).
    /// [`Socket::next`] takes the lines from the thread, still bounded by
    /// the deadline. Call it before the first line is read.
    pub(crate) fn pumped(mut self) -> Self {
        let stream = self.write.lock().unwrap().try_clone().unwrap();
        let (lines, pump) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stream);
            let mut buf = String::new();
            loop {
                buf.clear();
                let line = match reader.read_line(&mut buf) {
                    Ok(0) | Err(_) => None,
                    Ok(_) => {
                        let line = buf.trim_end_matches(&['\r', '\n'][..]).to_owned();
                        Some(serde_json::from_str(&line).unwrap_or(Value::String(line)))
                    }
                };
                let closed = line.is_none();
                if lines.send(line).is_err() || closed {
                    return;
                }
            }
        });
        self.pump = Some(Mutex::new(pump));
        self
    }
}

pub(crate) fn finish_detached<F>(guard: SessionGuard, stop: F)
where
    F: FnOnce(),
{
    stop();
    guard.wait_gone();
}

/// Guards every session the hub starts in `workspace`: each carries the
/// workspace path on its command line. Dropping it kills every process
/// whose command line holds the path, and its process group; its watchdog
/// does the same if the test process dies. Armed before `start` is sent,
/// so a session stuck in setup, or a start that fails or times out, leaves
/// nothing behind.
pub(crate) struct SessionGuard {
    pub(crate) workspace: String,
    pub(crate) watchdog: Option<Watchdog>,
    pub(crate) deadline: Deadline,
}

impl SessionGuard {
    pub(crate) fn arm(deadline: Deadline, workspace: &str) -> Self {
        Self {
            workspace: workspace.to_owned(),
            watchdog: Some(Watchdog::matching(workspace)),
            deadline,
        }
    }

    /// Stands the watchdog down, leaving the drop's kill as the only one.
    #[track_caller]
    pub(crate) fn stand_down_watchdog(&mut self) {
        if let Some(watchdog) = self.watchdog.take() {
            watchdog.stand_down(self.deadline.cleanup_phase());
        }
    }

    /// Called after the signal that every session in the workspace is ending
    /// (its socket closed, its session_left, or the guard's SIGKILL): waits
    /// under the test's [`Deadline`] for every process holding the workspace
    /// path to exit, then stands the guard down.
    #[track_caller]
    pub(crate) fn wait_gone(mut self) {
        match fakes::try_matching_exits(&self.workspace, self.deadline) {
            Ok(()) => {}
            Err(err) => panic!(
                "waited until the deadline for every process holding the workspace path to exit: {err}"
            ),
        }
        self.stand_down_watchdog();
    }
}

impl Drop for SessionGuard {
    /// Kills on a thread and waits for it up to `cleanup()`, so the session
    /// is dead when the drop returns; a drop never blocks past that or panics.
    fn drop(&mut self) {
        let text = self.workspace.clone();
        // The drop owns no caller budget to halve; its deadline is the
        // cleanup phase it receives on, halved for the listing step.
        let wait = self.deadline.cleanup_phase();
        let step = wait.left() / 2;
        let (done, finished) = mpsc::channel();
        let spawned = thread::Builder::new().spawn(move || {
            let killed = fakes::kill_matching(&text, step);
            match done.send(killed) {
                Ok(()) | Err(_) => {}
            }
        });
        if spawned.is_ok() {
            match wait.recv(&finished) {
                Ok(_) | Err(_) => {}
            }
        }
        // Setup places ordinary workspaces beside h. Its own drop also
        // covers nested/custom workspaces without changing arm's interface.
        if let Some(root) = Path::new(&self.workspace).parent() {
            drop(Keepers(root.join("h")));
        }
    }
}

/// Starts a session through the hub with `content`, and returns its id.
/// The caller arms a [`SessionGuard`] first.
#[track_caller]
pub(crate) fn start_session(client: &Socket, workspace: &str, content: &str) -> String {
    client.send(&format!(
        "{{\"id\":\"c_start\",\"command\":\"start\",\"args\":{{\"workspace\":\"{workspace}\",\"content\":[{{\"type\":\"text\",\"text\":\"{content}\"}}]}}}}"
    ));
    let ack = recv_answer(client, "c_start", "the start acknowledgement");
    assert_eq!(ack["kind"], "command_accepted", "{ack}");
    ack["payload"]["result"]["session_id"]
        .as_str()
        .expect("the start answers with a session id")
        .to_owned()
}

/// Waits for the fake provider's first model request under `deadline`:
/// the session sends it only after the pre-send fsync, which is the
/// fsync that makes the appended `session_started` first line durable.
/// A stop after this point always leaves a record the resume finds.
/// A subscribe ack proves only that the loop serves, not that the line
/// reached the disk, so it cannot stand in for this wait.
#[track_caller]
pub(crate) fn await_first_request(server: &ProviderServer, deadline: Deadline) {
    assert!(
        server.await_requests(1, deadline),
        "the session sends its first model request"
    );
}

/// Closes the session on the direct socket, and waits for it to leave.
#[track_caller]
pub(crate) fn close_session(socket: &Socket) {
    socket.send(r#"{"id":"c_close_sub","command":"subscribe","args":{"level":"full"}}"#);
    let ack = recv_answer(socket, "c_close_sub", "the subscribe acknowledgement");
    assert_eq!(ack["kind"], "command_accepted", "{ack}");
    socket.send(r#"{"id":"c_close","command":"close"}"#);
    until_close(socket);
}

/// Closes the session on a socket that already holds a `full` subscription,
/// and waits for it to leave. The caller must already be subscribed at
/// `full` on this socket: [`until_close`] needs the session's leaving event,
/// which only a `full` subscription delivers. A socket that is not, or is
/// subscribed lower, uses [`close_session`].
#[track_caller]
pub(crate) fn close_subscribed_session(socket: &Socket) {
    socket.send(r#"{"id":"c_close","command":"close"}"#);
    until_close(socket);
}

/// Runs `command`, which runs in its own process group, to its exit under
/// the test's [`Deadline`], naming `what` on expiry, and checks it left no
/// process in its group.
#[track_caller]
pub(crate) fn run_to_exit(
    deadline: Deadline,
    what: &str,
    mut command: Command,
) -> std::process::Output {
    let child = command.spawn().unwrap();
    let group = child.id();
    let watchdog = Watchdog::group(group);
    let (done, finished) = mpsc::channel();
    thread::spawn(move || done.send(child.wait_with_output()).unwrap());
    let output = match deadline.recv(&finished) {
        Ok(output) => output.unwrap(),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            expired(deadline, group, &finished, &format!("{what} to exit"))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("the wait thread of {what} ended before it exited")
        }
    };
    assert!(
        !fakes::group_alive(group),
        "{what} left a process in its group behind:\n{}",
        Command::new("ps")
            .args(["-A", "-o", "pid=,ppid=,pgid=,stat=,command="])
            .output()
            .map(|listing| {
                let group = group.to_string();
                String::from_utf8_lossy(&listing.stdout)
                    .lines()
                    .filter(|row| row.split_whitespace().nth(2) == Some(group.as_str()))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_else(|error| format!("could not list processes: {error}"))
    );
    watchdog.stand_down(deadline.cleanup_phase());
    output
}

/// What the log holds of one writer at a time: one `session_started`,
/// `fiber_started` lines of which only the first is not resumed, and
/// `seq` carrying on without a gap.
pub(crate) fn assert_one_continued_log(lines: &[Value], started: usize) {
    let count = |kind: &str| lines.iter().filter(|line| line["kind"] == kind).count();
    assert_eq!(count("session_started"), 1);
    let fibers: Vec<&Value> = lines
        .iter()
        .filter(|line| line["kind"] == "fiber_started")
        .collect();
    assert_eq!(fibers.len(), started, "{lines:?}");
    assert_eq!(fibers[0]["payload"]["resumed"], false);
    assert!(
        fibers[1..]
            .iter()
            .all(|line| line["payload"]["resumed"] == true)
    );
    let seqs: Vec<u64> = lines
        .iter()
        .map(|line| line["seq"].as_u64().unwrap())
        .collect();
    assert!(
        seqs.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "{seqs:?}"
    );
}

/// A `session_status` line: ephemeral, and written by an observer thread, so
/// where it falls among the loop's own lines is not what these tests pin.
/// `tests/hub_daemon/socket.rs` reads it.
pub(crate) fn is_status(line: &str) -> bool {
    line.contains(r#""kind":"session_status""#)
}

pub(crate) fn tool_names(body: &[u8]) -> Vec<String> {
    let body: Value = serde_json::from_slice(body).unwrap();
    body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

/// The first stdout line, waited for under the test's [`Deadline`]. With a
/// [`Diag`], expiry panics with the #3325 dump; without one it panics with
/// the receive error rendered into the wait text.
#[track_caller]
pub(crate) fn first_line(
    deadline: Deadline,
    stdout: &mpsc::Receiver<String>,
    diag: Option<&Diag>,
) -> Value {
    let line = match (deadline.recv(stdout), diag) {
        (Ok(line), _) => line,
        (Err(mpsc::RecvTimeoutError::Timeout), Some(diag)) => {
            panic!("{}", diag.report("fiber_started", &[]))
        }
        (Err(error), _) => panic!("waited until the deadline for fiber_started: {error:?}"),
    };
    serde_json::from_str(&line).unwrap()
}

/// Event-kind segments shared by model-switch integration tests.
pub(crate) const MODEL_SWITCH_START: &[&str] = &[
    "command_accepted",
    "session_started",
    "fiber_started",
    "extensions_loaded",
];

/// The initial turn setup, including the opening message.
pub(crate) const OPENING_TURN: &[&str] = &["preamble_built", "opening_message", "turn_started"];

/// A text-only reply after `step_started` and `assistant_message_started`.
pub(crate) const TEXT_REPLY: &[&str] = &[
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];

/// The event kinds for a model request that returns a `name_session` call.
pub(crate) const MODEL_NAME_CALL_REQUEST: &[&str] = &[
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
];

/// The event kinds for a model call that successfully changes the session name.
pub(crate) const MODEL_NAME_CALL_APPLIED: &[&str] =
    &["tool_call_started", "session_named", "tool_call_completed"];

/// The tool-call events when a model name change is refused because a person pinned it.
pub(crate) const PINNED_MODEL_NAME_CALL: &[&str] = &["tool_call_started", "tool_call_completed"];

/// A person changing the session name writes one `session_named` event.
pub(crate) const PERSON_NAME_CHANGE: &[&str] = &["session_named"];

/// The start of a resumed session's first turn, before its model request.
pub(crate) const RESUMED_TURN_START: &[&str] = &[
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "turn_started",
];

/// The durable completion kinds following a text reply's `assistant_message_started`.
pub(crate) const DURABLE_TEXT_REPLY: &[&str] = &[
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];

/// The session start of a turn answered by [`hello`] through the streamed
/// reply fragments.
const HELLO_OPEN: [&str; 10] = [
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
];

/// The reply's completion through the process exit.
const HELLO_CLOSE: [&str; 5] = [
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];

/// The event kinds of a turn answered by [`hello`].
pub(crate) const HELLO_KINDS: [&str; 15] = {
    let mut kinds = [""; 15];
    let mut i = 0;
    while i < HELLO_OPEN.len() {
        kinds[i] = HELLO_OPEN[i];
        i += 1;
    }
    let mut j = 0;
    while j < HELLO_CLOSE.len() {
        kinds[HELLO_OPEN.len() + j] = HELLO_CLOSE[j];
        j += 1;
    }
    kinds
};

/// A 1x1 PNG, 69 bytes: within every cap, so the image child stores it byte
/// for byte (as in `tests/tool_calls/tools.rs`).
pub(crate) const PIXEL: [u8; 69] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0xc9, 0xfe, 0x92, 0xef, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e,
    0x44, 0xae, 0x42, 0x60, 0x82,
];

/// [`PIXEL`] as base64.
pub(crate) const PIXEL_BASE64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";

/// The prompt a started session runs, and the marker the log must never hold.
pub(crate) const PROMPT: &str = "the-volume-of-the-meeting-room";

/// The query every test searches for.
pub(crate) const QUERY: &str = "retry budget";

pub(crate) const ROOT: &str = "s_00000000000000d1";

/// The result of an `ask_user` call whose questions went to the driver.
pub(crate) const SENT: &str =
    "The questions went to the driver. The answers arrive as the next prompt.";

/// The session start of a text-only turn through the reply's open.
const SESSION_OPEN: [&str; 8] = [
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
];

/// The reply's completion through the process exit.
const SESSION_CLOSE: [&str; 5] = [
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];

/// The session kinds spelled as one array, so the slice below keeps its value.
const SESSION_ALL: [&str; 13] = {
    let mut kinds = [""; 13];
    let mut i = 0;
    while i < SESSION_OPEN.len() {
        kinds[i] = SESSION_OPEN[i];
        i += 1;
    }
    let mut j = 0;
    while j < SESSION_CLOSE.len() {
        kinds[SESSION_OPEN.len() + j] = SESSION_CLOSE[j];
        j += 1;
    }
    kinds
};

pub(crate) const SESSION_KINDS: &[&str] = &SESSION_ALL;

/// Truecolour env for the layout runs.
pub(crate) const TRUECOLOUR: [(&str, &str); 3] = [
    ("TERM", "xterm-256color"),
    ("COLORTERM", "truecolor"),
    ("TERM_PROGRAM", "ghostty"),
];

pub(crate) fn answered<'a>(lines: &'a [Value], id: &str) -> &'a Value {
    lines
        .iter()
        .find(|line| line["payload"]["command_id"] == id)
        .unwrap_or_else(|| panic!("no answer for {id}"))
}

/// The tool outputs the second request carries, in order.
pub(crate) fn outputs_sent(server: &ProviderServer) -> Vec<String> {
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let second: Value = serde_json::from_slice(&requests[1].body).unwrap();
    second["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == "function_call_output")
        .map(|item| item["output"].as_str().unwrap().to_owned())
        .collect()
}

/// Every file's bytes under `dir`, as text, joined.
pub(crate) fn on_disk(dir: &Path) -> String {
    let mut all = String::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.is_file() {
                all.push_str(&String::from_utf8_lossy(&fs::read(&path).unwrap()));
            }
        }
    }
    all
}

/// Whether `bytes` holds `marker`.
pub(crate) fn holds_marker(bytes: &[u8], marker: &str) -> bool {
    let marker = marker.as_bytes();
    bytes.windows(marker.len()).any(|window| window == marker)
}

/// The session's directory, from its id.
pub(crate) fn session_dir(setup: &Setup, id: &str) -> PathBuf {
    log::sessions_dir(&setup.home(), &worktree::project(&setup.workspace())).join(id)
}

/// The newline-terminated lines of `text` as JSON: a trailing fragment
/// without its `\n` is still being written, so it is dropped. A complete
/// line that fails to parse still panics.
pub(crate) fn complete_lines(text: &str) -> Vec<Value> {
    let complete = text.rfind('\n').map_or("", |end| &text[..=end]);
    complete
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// Runs the system `git` in `dir`, in its own process group, to its exit
/// under the test's [`Deadline`].
#[track_caller]
pub(crate) fn git(deadline: Deadline, dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    command
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
        .args(["-c", "init.defaultBranch=main"])
        .args(args)
        .current_dir(dir)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = run_to_exit(deadline, &format!("git {args:?}"), command);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

pub(crate) use fakes::event_kinds::{
    COUNT_DOC, KindName, Relation, UNORDERED_KINDS, assert_kinds_multiset,
};

/// The ordered event kinds, setting aside independently triggered lines.
pub(crate) fn kinds(lines: &[Value]) -> Vec<&str> {
    lines
        .iter()
        .map(|line| line["kind"].as_str().unwrap())
        .filter(|name| {
            let kind = contract::events::EventKind::from_name(name);
            !UNORDERED_KINDS.contains(&kind)
        })
        .collect()
}

/// Asserts ask event kinds from named segments as a set with counts.
#[track_caller]
pub(crate) fn assert_ask_kinds(lines: &[Value], segments: &[&[&str]]) {
    assert_kinds_multiset(lines, &segments.concat(), &[], None, COUNT_DOC);
}

/// Asserts an exact kind pair in every run of one job. Runs are delimited
/// from each `job_started` for `job_id` through its matching `job_completed`,
/// or the end of the stream when the run never completed. A later run cannot
/// borrow the pair from an earlier one. `doc` is the verbatim source line
/// promising the order.
#[track_caller]
pub(crate) fn assert_promised_order(
    lines: &[Value],
    job_id: &str,
    pair: (&str, &str),
    relation: Relation,
    doc: &str,
) {
    fn job_of(line: &Value) -> Option<&str> {
        line.get("payload")
            .and_then(|payload| payload.get("job_id"))
            .and_then(Value::as_str)
    }
    fn kind_of(line: &Value) -> contract::events::EventKind {
        line["kind"].as_str().unwrap().kind()
    }
    let job_started = contract::events::EventKind::from_name("job_started");
    let job_completed = contract::events::EventKind::from_name("job_completed");
    let barrier = contract::events::EventKind::from_name("\0");
    let has_job = lines.iter().any(|line| job_of(line) == Some(job_id));
    assert!(
        !lines.is_empty() && has_job,
        "no lines for job {job_id}: {doc}",
    );
    let starts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| kind_of(line) == job_started && job_of(line) == Some(job_id))
        .map(|(i, _)| i)
        .collect();
    assert!(
        !starts.is_empty(),
        "no run for job {job_id}: no `job_started` for it ({doc})",
    );
    let mut spans: Vec<(usize, usize)> = Vec::with_capacity(starts.len());
    for start in &starts {
        let end = lines[*start..]
            .iter()
            .position(|line| kind_of(line) == job_completed && job_of(line) == Some(job_id))
            .map(|at| start + at + 1)
            .unwrap_or(lines.len());
        spans.push((*start, end));
    }
    for (start, end) in &spans {
        let span = &lines[*start..*end];
        // Other jobs cannot supply the pair; for `JustBefore` they remain barriers.
        let scoped: Vec<contract::events::EventKind> = match relation {
            Relation::After => span
                .iter()
                .map(|line| {
                    if job_of(line) == Some(job_id) {
                        kind_of(line)
                    } else {
                        barrier.clone()
                    }
                })
                .collect(),
            Relation::JustBefore => span
                .iter()
                .map(|line| {
                    let kind = kind_of(line);
                    if job_of(line) == Some(job_id) || UNORDERED_KINDS.contains(&kind) {
                        kind
                    } else {
                        barrier.clone()
                    }
                })
                .collect(),
        };
        fakes::event_kinds::assert_order(&scoped, pair, relation, doc);
    }
}

/// Asserts a complete session log's lifecycle edges: the log is filtered to
/// one `session_id`, its first ordered kind is `session_started`, every
/// `fiber_started` opens a process run its `fiber_exited` closes, and the
/// last ordered kind is `fiber_exited`. Tests whose socket or stdout capture
/// holds only a resumed process pass that session's complete durable log
/// here; a partial stream never claims an exit. The helper takes the three
/// verbatim source lines it enforces. It does not model `rewound` or
/// `moved` endings, which these sites do not exercise.
#[track_caller]
pub(crate) fn assert_session_process_boundaries(
    lines: &[Value],
    session_id: &str,
    session_first_doc: &str,
    process_start_doc: &str,
    process_end_doc: &str,
) {
    let mine: Vec<&Value> = lines
        .iter()
        .filter(|line| line.get("session_id").and_then(Value::as_str) == Some(session_id))
        .collect();
    assert!(
        !mine.is_empty(),
        "no lines for session {session_id}: {session_first_doc}",
    );
    let ordered: Vec<&str> = mine
        .iter()
        .map(|line| line["kind"].as_str().unwrap())
        .filter(|name| !UNORDERED_KINDS.contains(&contract::events::EventKind::from_name(name)))
        .collect();
    assert_eq!(
        ordered.first(),
        Some(&"session_started"),
        "session {session_id} log does not start with `session_started`: {session_first_doc}; got {ordered:?}",
    );
    assert!(
        ordered.contains(&"fiber_started"),
        "session {session_id} log holds no `fiber_started`: {process_start_doc}; got {ordered:?}",
    );
    let mut open = false;
    for kind in &ordered[1..] {
        match (*kind, open) {
            ("fiber_started", false) => open = true,
            ("fiber_started", true) => panic!(
                "session {session_id}: `fiber_started` while a process run is still open \
                 (missing `fiber_exited`): {process_end_doc}; got {ordered:?}",
            ),
            ("fiber_exited", true) => open = false,
            ("fiber_exited", false) => panic!(
                "session {session_id}: `fiber_exited` with no process run open \
                 (missing `fiber_started`): {process_end_doc}; got {ordered:?}",
            ),
            _ => {}
        }
    }
    assert!(
        !open,
        "session {session_id}: last process run never closed with `fiber_exited`: {process_end_doc}; got {ordered:?}",
    );
    assert_eq!(
        ordered.last(),
        Some(&"fiber_exited"),
        "session {session_id} log does not end with the process exit: {process_end_doc}; got {ordered:?}",
    );
}

/// Asserts exact multiset membership strictly between identity-selected
/// anchors. Callers separately assert the anchors and any promised order.
pub(crate) fn assert_set_between(lines: &[Value], lo: usize, hi: usize, expected: &[&str]) {
    assert!(lo < hi, "anchors must increase: {lo}, {hi}");
    assert!(
        hi < lines.len(),
        "anchor {hi} outside {} lines",
        lines.len()
    );
    let mut actual = kinds(&lines[lo + 1..hi]);
    let mut expected = expected.to_vec();
    actual.sort_unstable();
    expected.sort_unstable();
    assert_eq!(
        actual,
        expected,
        "event window {lo}..{hi}: {:?}",
        kinds(lines)
    );
}

pub(crate) fn spawn_watched(command: &mut Command) -> (Child, Watchdog) {
    let child = command.process_group(0).spawn().unwrap();
    let group = child.id();
    let guard = KillGroup(group);
    let watchdog = Watchdog::group(group);
    std::mem::forget(guard);
    (child, watchdog)
}

/// Kills process group `group` on drop. After the child is reaped and the
/// group is empty, [`std::mem::forget`] skips that kill.
// The group kill needs the id where the guard is armed, so the field is
// visible to the tests sharing this guard.
pub(crate) struct KillGroup(pub(crate) u32);

impl Drop for KillGroup {
    fn drop(&mut self) {
        drop(fakes::kill_group(self.0, "KILL"));
    }
}

pub(crate) fn expected(kinds: &[&str]) -> Vec<Value> {
    kinds.iter().map(|kind| json!({"kind": kind})).collect()
}

/// The request's tool order: the loop keys tools by name, so this is name
/// order, whatever order `main` pushes them in.
pub(crate) const TOOL_NAMES: [&str; 18] = [
    "ask_user",
    "compact",
    "delegate_fork",
    "delegate_message",
    "delegate_models",
    "delegate_spawn",
    "edit",
    "jobs",
    "name_session",
    "read",
    "reviewer_notes_save",
    "session_list",
    "session_message",
    "session_search",
    "shell",
    "skill",
    "web_fetch",
    "write",
];

/// The session start of a reads-only tool turn through the first reply's
/// requested call and its usage.
const READ_REQUEST: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
];

/// The first reply's completion, its call's run, and the second reply's open.
const READ_CALL_REPLY: &[&str] = &[
    "assistant_message_completed",
    "tool_call_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
];

/// The event kinds of a turn whose first reply calls one reads-only tool
/// and whose second is [`hello`]: no `permission_` line is written, as for
/// a reads-only workspace call (`docs/permissions.md`, "Fast paths").
pub(crate) fn read_kinds() -> Vec<&'static str> {
    let mut kinds = [READ_REQUEST, READ_CALL_REPLY].concat();
    kinds.extend(["assistant_message_delta"; 2]);
    kinds.extend([
        "text_completed",
        "usage_recorded",
        "assistant_message_completed",
        "turn_completed",
        "fiber_exited",
    ]);
    kinds
}

/// The Session card once its `cost` row shows a figure: the reserved row
/// draws its label from the first frame with a dim dash, so a wait that
/// supplies panel coordinates for a later write, or that snapshots the
/// card, holds until the figure lands (`crates/tui/src/view/panel.rs`,
/// `session_rows`). The `cost` label draws with the reserved row too:
/// the row counts only once its value is not the dash. `cost on
/// subscription` draws without it, so its `cost` prefix does not count.
/// `left` is the panel's first column: a `cost` elsewhere (a
/// conversation echo, another card) does not count.
pub(crate) fn session_cost_drawn(grid: &pty::Grid, left: u16) -> bool {
    let (width, _) = grid.size();
    (0..grid.rows.len()).any(|row| {
        let Some(y) = u16::try_from(row).ok() else {
            return false;
        };
        // The reserved row ends in the dim dash; a figured row does not.
        let figured = grid
            .rows
            .get(row)
            .is_none_or(|line| !line.trim_end().ends_with('—'));
        figured
            && (left..width.saturating_sub(3)).any(|x| {
                // Four cells spell `cost`: `x + 3` stays below `width`, so no
                // cell read leaves the grid.
                let spells = ["c", "o", "s", "t"]
                    .iter()
                    .zip(0..4u16)
                    .all(|(want, dx)| grid.cell(x + dx, y).symbol == *want);
                // A whole word: the cells around the match hold no word char.
                let before_ok = x == 0
                    || grid
                        .cell(x - 1, y)
                        .symbol
                        .chars()
                        .last()
                        .is_none_or(|c| !c.is_alphanumeric() && c != '_');
                let after_ok = x + 4 >= width
                    || grid
                        .cell(x + 4, y)
                        .symbol
                        .chars()
                        .next()
                        .is_none_or(|c| !c.is_alphanumeric() && c != '_');
                // The label ends there: the subscription label continues
                // ` on subscription`, with its value always after it, so
                // sixteen cells fit while the row is the subscription one;
                // `&&` short-circuits the cell reads otherwise.
                let continued = width - x >= 20
                    && " on subscription"
                        .chars()
                        .zip(4..20u16)
                        .all(|(want, dx)| grid.cell(x + dx, y).symbol == want.to_string());
                spells && before_ok && after_ok && !continued
            })
    })
}

/// Waits under `deadline` until `path` is gone from the filesystem, polling
/// with no new process per pass (`docs/testing.md`, "Waits and timeouts"):
/// a session's socket path after its process exits, or a record a revoke
/// deletes. Expiry fails naming `what`.
#[track_caller]
pub(crate) fn wait_for_path_gone(deadline: Deadline, path: &Path, what: &str) {
    let path = path.to_owned();
    let what = what.to_owned();
    fakes::wait_until(&what, deadline, move || {
        fs::symlink_metadata(&path).is_err()
    });
}

/// Waits under `deadline` until `dir`'s session lock is free: a probe
/// `try_hold` succeeds, and the probe guard drops at once. A session
/// unlinks its socket and releases its lock at exit (`docs/state.md`, "What each part holds"), and `fiber_exited` only proves the exit, so a test that
/// deletes or resumes next waits here first. Expiry fails naming `what`.
#[track_caller]
pub(crate) fn wait_for_lock_released(deadline: Deadline, dir: &Path, what: &str) {
    let dir = dir.to_owned();
    let what = what.to_owned();
    fakes::wait_until(&what, deadline, move || {
        matches!(log::try_hold(&dir), Ok(log::Hold::Held(_)))
    });
}

/// Collects socket lines through `next` until the command's effect after
/// its `command_accepted`, matched by `id`: every line takes what remains
/// of the test's deadline through the socket's own read, so expiry names
/// the effect, not the acceptance. `next` is the socket's line reader, so
/// every client type with a `next` fits. The acceptance only arms the wait;
/// the completing line must carry the same command id and satisfy
/// `is_effect`, so an unrelated event for another command never completes
/// it. A test that stops at the acceptance and then asserts the effect
/// races the command's run; this waits past the acceptance for the
/// id-matched effect instead.
#[track_caller]
pub(crate) fn wait_for_effect_after_accept(
    what: &str,
    id: &str,
    mut next: impl FnMut(&str, &[Value]) -> Option<Value>,
    mut is_effect: impl FnMut(&Value) -> bool,
) -> Vec<Value> {
    let mut lines = Vec::new();
    let mut accepted = false;
    loop {
        let line = match next(what, &lines) {
            Some(line) => line,
            None => panic!("the socket closed while waiting for {what}; got {lines:?}"),
        };
        if line["kind"] == "command_accepted" && line["payload"]["command_id"] == id {
            accepted = true;
        }
        let done = accepted && line["payload"]["command_id"] == id && is_effect(&line);
        lines.push(line);
        if done {
            return lines;
        }
    }
}

/// Registers the native change watch on the log at `log`: the session's
/// diagnostic record of a detached fetch, or `hub.log` after a
/// client-visible pairing event. The file may not exist yet when the
/// emitter starts it: the registration first waits under `deadline` for
/// the file to appear, then registers, so the watch always precedes the
/// wait and the reread after registration never loses a line. Call this
/// before starting the emitter whose line the test waits for. Each expiry
/// fails naming `what`.
#[track_caller]
pub(crate) fn watch_log(log: &Path, deadline: Deadline, what: &str) -> HubLogWatch {
    let pending = log.to_owned();
    fakes::wait_until(&format!("{what}: the log to appear"), deadline, move || {
        pending.exists()
    });
    HubLogWatch::register(log)
        .unwrap_or_else(|error| panic!("watching {} for {what}: {error}", log.display()))
}

/// Blocks on a registered watch until `ready` holds for a reread of its
/// log, or the wait started at entry expires: every wake rereads the whole
/// file, so a line landing between registration and the first wait is never
/// lost. Expiry fails naming `what`.
#[track_caller]
pub(crate) fn wait_for_watched_line(
    watch: &HubLogWatch,
    deadline: Deadline,
    what: &str,
    ready: impl Fn(&str) -> bool,
) {
    watch
        .wait_until(deadline, what, ready)
        .unwrap_or_else(|error| panic!("{error}"));
}

/// Waits under `deadline` for every process matching `pattern` to exit:
/// the detached refresh child after `fiber models` returns, which rewrites
/// the cache before it exits. On expiry kills each match and its group,
/// checks they are gone, and fails naming the pattern.
#[track_caller]
pub(crate) fn wait_for_refresh_exit(deadline: Deadline, pattern: &str) {
    if fakes::matching_exits(pattern, deadline) {
        return;
    }
    match kill_matching(deadline, pattern) {
        Ok(()) | Err(_) => {}
    }
    fakes::try_matching_exits(pattern, deadline.cleanup_phase()).unwrap_or_else(|err| {
        panic!("the refresh child outlived SIGKILL past the cleanup deadline: {err}")
    });
    panic!("waited until the deadline for the refresh child to exit: {pattern}");
}

/// Runs a held-then-released wait once, for the six tests on the
/// entered/release skeleton: the waiter signals `entered`, the test runs
/// `release`, and the released wait's
/// report arrives first, under `fakes::WHOLE_SUBSYSTEM_WITHIN`, so a stall
/// fails naming `what`, the waiter's own step, with whether the waiter is
/// still running. The inner deadline is made before the waiter spawns, so
/// it expires first. A waiter panic is caught on the waiter thread and
/// re-raised here, so the failure names `what`. The waiter is joined only
/// after its report arrived, so no join is unbounded (`docs/testing.md`,
/// "Waits and timeouts").
#[track_caller]
pub(crate) fn held_wait_passes_after_release<R: Send + 'static>(
    what: &str,
    inner: Duration,
    waiter: impl FnOnce(Deadline) -> R + Send + 'static,
    release: impl FnOnce(),
) -> R {
    let what = what.to_owned();
    let (entered_tx, entered) = mpsc::channel::<()>();
    let (done_tx, done) = mpsc::channel::<Result<R, String>>();
    let deadline = Deadline::after(inner); // ruling: #4075
    let thread_what = what.clone();
    let waiter = thread::spawn(move || {
        entered_tx.send(()).unwrap_or(());
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| waiter(deadline)));
        done_tx
            .send(outcome.map_err(|payload| {
                if let Some(text) = payload.downcast_ref::<&str>() {
                    (*text).to_owned()
                } else if let Some(text) = payload.downcast_ref::<String>() {
                    text.clone()
                } else {
                    format!("the waiter for {thread_what} panicked with a non-string payload")
                }
            }))
            .unwrap_or(());
    });
    // The waiter signals it entered before the release goes out, so the wait
    // below answers the release, never a thread that never ran.
    Deadline::after(inner) // ruling: #4075
        .recv(&entered)
        .expect("the waiter entered its wait");
    release();
    // The released wait's report arrives first, under the outer bound, so a
    // stall fails naming the inner step: the inner deadline expires first.
    match Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN) // ruling: #4311
        .recv(&done)
    {
        Ok(outcome) => {
            // The report arrived, so the waiter ended and the join returns
            // at once; a waiter panic re-raises with its own text.
            match waiter.join() {
                Ok(()) => {}
                Err(payload) => std::panic::resume_unwind(payload),
            }
            outcome.unwrap_or_else(|text| panic!("the waiter for {what} panicked: {text}"))
        }
        Err(mpsc::RecvTimeoutError::Timeout) if waiter.is_finished() => {
            panic!(
                "the waiter outlived twice its budget waiting for {what}: the waiter finished but sent no report"
            );
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            panic!(
                "the waiter outlived twice its budget waiting for {what}: the waiter is still running at the outer timeout"
            );
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("the waiter thread ended without reporting {what}");
        }
    }
}
