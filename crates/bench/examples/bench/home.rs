//! The fixture every workload runs in: a temporary root holding a copy of
//! the binary under test and its colocated keeper binary, a Fiber home and a
//! workspace. The home holds a
//! data-only `openai-responses` provider whose base URL is a fake server on
//! `127.0.0.1`: the default load of a fresh install (`docs/performance.md`,
//! "What a budget covers").

use std::cell::RefCell;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use fakes::{ProviderServer, Response, TempDir, Watchdog};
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
    // Set on a home built by `debug` and on each child of one: the sink
    // this home's `logs/` are read into when it drops.
    diagnostic_logs: Option<DiagnosticLogs>,
}

impl Home {
    /// Copies `fiber` into a new root and installs the provider and the
    /// configuration. The provider answers no request.
    pub(crate) fn new(fiber: &Path) -> Result<Self, String> {
        Self::start(fiber, [], None, None)
    }

    /// [`Home::new`] with `diagnostics.level` set to `debug`. The home's
    /// `logs/` are read into the returned sink when it drops.
    pub(crate) fn debug(fiber: &Path) -> Result<(Self, DiagnosticLogs), String> {
        let logs = DiagnosticLogs::default();
        let home = Self::start(fiber, [], Some(Rc::clone(&logs)), None)?;
        Ok((home, logs))
    }

    /// A new home from this home's copy of `fiber`, its provider answering
    /// each request with the next response of `script`. It shares this
    /// home's sink, so it is debug when this home is.
    pub(crate) fn child(&self, script: impl IntoIterator<Item = Response>) -> Result<Self, String> {
        Self::start(self.fiber(), script, self.diagnostic_logs.clone(), None)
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
        )
    }

    fn start(
        fiber: &Path,
        script: impl IntoIterator<Item = Response>,
        diagnostic_logs: Option<DiagnosticLogs>,
        keep_exited: Option<usize>,
    ) -> Result<Self, String> {
        let server = ProviderServer::start(script)
            .map_err(|err| format!("starting the fake provider: {err}"))?;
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
            diagnostic_logs,
        };
        home.install(keep_exited)?;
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

    fn install(&self, keep_exited: Option<usize>) -> Result<(), String> {
        let source = self.root.path().join("src");
        write(
            &source.join("extension.json"),
            &json!({
                "name": "fake",
                "version": "v0.0.0",
                "fiber": "0.0.0",
                "api": 1,
                "providers": {"fake": [format!("{}/v1", self.server.url())]}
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
                    "base_url": format!("{}/v1", self.server.url()),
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
