//! `fiber extension test` (`docs/testing.md`, "Testing an extension"): install
//! one package into a fresh Fiber home for each case, run the hidden case child
//! in its own process group, and print one summary.

use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::{CliError, finish_code, write_line};
use contract::clock::{Clock, Wake};
use extensions::{Origin, Request};
use rustix::process::Signal;

const CASE_DEADLINE: Duration = Duration::from_secs(60);
const SECOND_SIGTERM_GAP: Duration = Duration::from_secs(1);
const TERM_GRACE: Duration = Duration::from_secs(5);
const REAP_DEADLINE: Duration = Duration::from_secs(5);

/// The parent process environment passed to each case child.
#[derive(Clone)]
struct ChildEnvironment {
    path: Option<OsString>,
    home: Option<OsString>,
}

impl ChildEnvironment {
    fn from_process() -> Self {
        Self {
            path: std::env::var_os("PATH"),
            home: std::env::var_os("HOME"),
        }
    }
}

/// Time bounds are injected so process handling can be tested without the
/// process clock (`docs/testing.md`, "Waits and timeouts").
#[derive(Clone, Copy)]
struct RunTimeouts {
    case: Duration,
    second_sigterm: Duration,
    term_grace: Duration,
    reap: Duration,
}

impl RunTimeouts {
    fn process() -> Self {
        Self {
            case: CASE_DEADLINE,
            second_sigterm: SECOND_SIGTERM_GAP,
            term_grace: TERM_GRACE,
            reap: REAP_DEADLINE,
        }
    }
}

type GroupSignal = dyn Fn(u32, Signal) -> Result<(), support::group::Error> + Send + Sync;
type GroupProbe = fn(u32) -> bool;

/// Dependencies for one runner invocation. Tests supply the clock,
/// environment and child command prefix instead of mutating process state.
struct RunOptions {
    clock: Arc<dyn Clock>,
    timeouts: RunTimeouts,
    environment: ChildEnvironment,
    temp_root: PathBuf,
    fiber_prefix: Vec<OsString>,
    // Tests inject these separately to cover a live child with an empty-group observation.
    group_signal: Arc<GroupSignal>,
    group_probe: GroupProbe,
}

/// `fiber extension test [<path>]`: run every case in a package directory.
pub fn extension_test(
    path: Option<&Path>,
    fiber: Result<PathBuf, String>,
    fiber_version: &str,
    clock: Arc<dyn Clock>,
) -> i32 {
    let fiber = match fiber {
        Ok(fiber) => fiber,
        // The shared error branch prints the failure and gives code 1.
        Err(error) => return finish_code(Err(CliError::FiberExecutable(error))),
    };
    let options = RunOptions {
        clock,
        timeouts: RunTimeouts::process(),
        environment: ChildEnvironment::from_process(),
        temp_root: std::env::temp_dir(),
        fiber_prefix: Vec::new(),
        group_signal: Arc::new(support::group::signal),
        group_probe: support::group::alive,
    };
    extension_test_with(
        path,
        &fiber,
        fiber_version,
        &options,
        &mut io::stdout().lock(),
        &mut io::stderr().lock(),
    )
}

fn extension_test_with(
    path: Option<&Path>,
    fiber: &Path,
    fiber_version: &str,
    options: &RunOptions,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let planned = longest_planned_socket(&options.temp_root);
    if planned.as_os_str().len() >= MAX_SOCKET_PATH {
        writeln!(
            err,
            "fiber: {} would need a {}-byte session socket path, past the {MAX_SOCKET_PATH}-byte limit; set TMPDIR to a shorter directory",
            options.temp_root.display(),
            planned.as_os_str().len(),
        )
        .unwrap_or(());
        return 2;
    }
    let typed_path = path.unwrap_or_else(|| Path::new("."));
    let package = match typed_path.canonicalize() {
        Ok(package) if package.join("extension.json").is_file() => package,
        Ok(_) | Err(_) => {
            writeln!(
                err,
                "fiber: {} is not an extension package (missing extension.json)",
                typed_path.display()
            )
            .unwrap_or(());
            return 2;
        }
    };
    if let Err(code) = check_credential_declarations(&package, fiber_version, options, err) {
        return code;
    }
    let cases = match discover_cases(&package) {
        Ok(cases) => cases,
        Err(error) => {
            writeln!(err, "fiber: {error}").unwrap_or(());
            return 1;
        }
    };
    if cases.is_empty() {
        write_line(out, &format!("no cases in {}/tests", package.display())).unwrap_or(());
        return 1;
    }

    let mut passed = 0;
    let mut failed = 0;
    for case in cases {
        let fallback_name = case_name(&case);
        match run_case(
            &package,
            &case,
            &fallback_name,
            fiber,
            fiber_version,
            options,
        ) {
            CaseOutcome::Passed { name } => {
                passed += 1;
                write_line(out, &format!("ok {name}")).unwrap_or(());
            }
            CaseOutcome::Failed { name, reasons } => {
                failed += 1;
                write_line(out, &format!("FAIL {name}")).unwrap_or(());
                for reason in reasons {
                    write_line(out, &format!("  {}", reason.trim())).unwrap_or(());
                }
            }
        }
    }
    let summary = summary(passed, failed);
    write_line(out, summary.strip_suffix('\n').unwrap_or(&summary)).unwrap_or(());
    if failed == 0 { 0 } else { 1 }
}

/// The direct case files, ordered by their filename bytes.
fn discover_cases(package: &Path) -> io::Result<Vec<PathBuf>> {
    let tests = package.join("tests");
    let entries = match fs::read_dir(&tests) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut cases = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_file() && entry.path().extension() == Some(OsStr::new("json")) {
            cases.push(entry.path());
        }
    }
    cases.sort_by(|left, right| {
        left.file_name()
            .unwrap_or_default()
            .as_encoded_bytes()
            .cmp(right.file_name().unwrap_or_default().as_encoded_bytes())
    });
    Ok(cases)
}

enum CaseOutcome {
    Passed { name: String },
    Failed { name: String, reasons: Vec<String> },
}

impl CaseOutcome {
    fn failed(name: &str, reason: String) -> Self {
        Self::Failed {
            name: name.to_owned(),
            reasons: vec![reason],
        }
    }
}

fn case_name(path: &Path) -> String {
    path.file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn run_case(
    package: &Path,
    case: &Path,
    fallback_name: &str,
    fiber: &Path,
    fiber_version: &str,
    options: &RunOptions,
) -> CaseOutcome {
    let outcome = |reason: String| CaseOutcome::failed(fallback_name, reason);
    let directory = match RunDirectory::new(&options.temp_root) {
        Ok(directory) => directory,
        Err(error) => return outcome(format!("temporary case directory: {error}")),
    };
    let mut result = (|| {
        // Short names: every byte of the case directory counts against MAX_SOCKET_PATH.
        let home = directory.path.join("h");
        let workspace = directory.path.join("w");
        if let Err(error) = ::support::private_fs::create_private_dir(&home)
            .and_then(|()| fs::create_dir_all(&workspace))
        {
            return outcome(format!("temporary case files: {error}"));
        }
        if let Err(error) = install_package(&home, package, fiber_version, options) {
            return outcome(error);
        }
        let stdout = directory.path.join("o");
        let stderr = directory.path.join("e");
        let output = match run_child(fiber, case, &home, &workspace, &stdout, &stderr, options) {
            Ok(output) => output,
            Err(error) => {
                let mut result = outcome(error);
                append_stderr(&mut result, &stderr);
                return result;
            }
        };
        let mut result = match output {
            ChildOutcome::TimedOut { text } => {
                let lines: Vec<_> = text.lines().collect();
                let (name, _) = parse_verdict(&lines, fallback_name);
                CaseOutcome::Failed {
                    name,
                    reasons: vec![format!("did not finish within {:?}", options.timeouts.case)],
                }
            }
            ChildOutcome::Exited { status, text } => {
                let lines: Vec<&str> = text.lines().collect();
                let (name, reasons) = parse_verdict(&lines, fallback_name);
                let passed = status.success()
                    && reasons.is_empty()
                    && lines.first().is_some_and(|line| line.starts_with("ok "));
                if passed {
                    CaseOutcome::Passed { name }
                } else {
                    let reasons = if reasons.is_empty() {
                        vec![format!(
                            "case child exited with {} without a successful verdict",
                            status_text(status)
                        )]
                    } else {
                        reasons
                    };
                    CaseOutcome::Failed { name, reasons }
                }
            }
        };
        append_stderr(&mut result, &stderr);
        result
    })();
    if let Err(error) = directory.cleanup() {
        let reason = format!("removing temporary case files: {error}");
        result = match result {
            CaseOutcome::Passed { name } => CaseOutcome::Failed {
                name,
                reasons: vec![reason],
            },
            CaseOutcome::Failed { name, mut reasons } => {
                reasons.push(reason);
                CaseOutcome::Failed { name, reasons }
            }
        };
    }
    result
}

/// Adds the case process's stderr lines to a failed case's reasons: a case
/// that failed to set up says why only there. A runner that failed before it
/// made the file has none to add.
fn append_stderr(result: &mut CaseOutcome, stderr: &Path) {
    let CaseOutcome::Failed { reasons, .. } = result else {
        return;
    };
    match fs::read(stderr) {
        Ok(bytes) => reasons.extend(
            String::from_utf8_lossy(&bytes)
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(str::to_owned),
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => reasons.push(format!("reading case child stderr: {error}")),
    }
}

fn install_package(
    home: &Path,
    package: &Path,
    fiber_version: &str,
    options: &RunOptions,
) -> Result<(), String> {
    extensions::plan(
        home,
        &Request::Path(package.to_path_buf()),
        fiber_version,
        &Origin::github(),
        options.clock.as_ref(),
    )
    .and_then(|plan| plan.commit())
    .map(|_notices| ())
    .map_err(|error| format!("installing the package: {error}"))
}

/// Checks each provider that has a data file against its Lua before any
/// case runs (`docs/extensions.md`, "Testing an extension"): `credential()`
/// needs `login` or `credential_label` in the data, and `credential_label`
/// needs `credential()`. A provider with no data file is exempt. Loads the
/// package from a temporary home as a session does and only reads which
/// functions the script registered; no registered function runs. Prints one
/// `fiber: ` line on `err` per drift, or one for a failure to check, and
/// returns the exit code.
fn check_credential_declarations(
    package: &Path,
    fiber_version: &str,
    options: &RunOptions,
    err: &mut dyn Write,
) -> Result<(), i32> {
    let mut fail = |lines: &[String]| {
        for line in lines {
            writeln!(err, "fiber: {line}").unwrap_or(());
        }
        Err(1)
    };
    let providers = match config::read_providers(package) {
        Ok(providers) => providers,
        Err(error) => return fail(&[error.to_string()]),
    };
    if providers.is_empty() {
        return Ok(());
    }
    let manifest = match config::read_manifest(package) {
        Ok(manifest) => manifest,
        Err(error) => return fail(&[error.to_string()]),
    };
    let directory = match RunDirectory::new(&options.temp_root) {
        Ok(directory) => directory,
        Err(error) => return fail(&[format!("temporary provider check directory: {error}")]),
    };
    let home = directory.path.join("h");
    if let Err(error) = ::support::private_fs::create_private_dir(&home) {
        return fail(&[format!("temporary provider check files: {error}")]);
    }
    if let Err(error) = install_package(&home, package, fiber_version, options) {
        return fail(&[error]);
    }
    let dir = config::extensions_dir(&home).join(config::dir_name(&manifest.name));
    let deps = extensions::dep_dirs(&home, &dir, &manifest.depends, false);
    let extension = extensions::LuaExtension::new(
        manifest.name.clone(),
        dir.clone(),
        home,
        Arc::clone(&options.clock),
    )
    .with_dependencies(deps);
    let mut drift = Vec::new();
    for data in &providers {
        let registered = match extension.provider_functions(&data.name) {
            Ok(functions) => functions.iter().any(|function| function == "credential"),
            Err(error) => return fail(&[format!("provider `{}`: {error}", data.name)]),
        };
        let name = &data.name;
        if registered
            && !declares_login(&data.credential_from)
            && !declares_credential_label(&data.credential_from)
        {
            drift.push(format!(
                "provider `{name}` registers credential() but its data declares neither `login` nor `credential_label`: add `credential_label` to providers/{name}.json"
            ));
        } else if !registered && declares_credential_label(&data.credential_from) {
            drift.push(format!(
                "provider `{name}` declares `credential_label` but does not register credential(): remove `credential_label` from providers/{name}.json"
            ));
        }
    }
    if drift.is_empty() {
        Ok(())
    } else {
        fail(&drift)
    }
}

fn declares_login(credential_from: &config::CredentialFrom) -> bool {
    matches!(
        credential_from,
        config::CredentialFrom::Stored { login: Some(_), .. }
    )
}

fn declares_credential_label(credential_from: &config::CredentialFrom) -> bool {
    matches!(credential_from, config::CredentialFrom::Function(_))
}

fn parse_verdict(lines: &[&str], fallback_name: &str) -> (String, Vec<String>) {
    let Some(first) = lines.first() else {
        return (
            fallback_name.to_owned(),
            vec!["case child wrote no verdict".to_owned()],
        );
    };
    let name = first
        .strip_prefix("ok ")
        .or_else(|| first.strip_prefix("FAIL "))
        .unwrap_or(fallback_name)
        .to_owned();
    let reasons = lines
        .iter()
        .skip(1)
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.trim().to_owned())
        .collect();
    (name, reasons)
}

fn status_text(status: ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit code {code}"),
        None => "a signal".to_owned(),
    }
}

fn summary(passed: usize, failed: usize) -> String {
    format!("{passed} passed, {failed} failed\n")
}

fn child_command(
    fiber: &Path,
    case: &Path,
    home: &Path,
    workspace: &Path,
    environment: &ChildEnvironment,
    prefix: &[OsString],
) -> Command {
    let mut command = Command::new(fiber);
    command
        .args(prefix)
        .arg("extension-case")
        .arg(case)
        .current_dir(workspace)
        .env_clear()
        .stdin(Stdio::null())
        .process_group(0);
    if let Some(path) = &environment.path {
        command.env("PATH", path);
    }
    if let Some(home) = &environment.home {
        command.env("HOME", home);
    }
    command.env("FIBER_HOME", home);
    command
}

enum ChildOutcome {
    Exited { status: ExitStatus, text: String },
    TimedOut { text: String },
}

fn run_child(
    fiber: &Path,
    case: &Path,
    home: &Path,
    workspace: &Path,
    stdout: &Path,
    stderr: &Path,
    options: &RunOptions,
) -> Result<ChildOutcome, String> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(stdout)
        .map_err(|error| format!("child stdout file: {error}"))?;
    let mut command = child_command(
        fiber,
        case,
        home,
        workspace,
        &options.environment,
        &options.fiber_prefix,
    );
    // A file, not a pipe, so a descendant holding it open cannot stall the runner.
    let errors = fs::File::create(stderr).map_err(|error| format!("child stderr file: {error}"))?;
    command
        .stdout(Stdio::from(file))
        .stderr(Stdio::from(errors));
    let child = support::spawn::spawn(&mut command)
        .map_err(|error| format!("starting case child: {error}"))?;
    let group = child.id();

    let signal = Arc::new(WaitSignal::default());
    let clock_wake: Arc<dyn Wake> = signal.clone();
    options.clock.subscribe(Arc::downgrade(&clock_wake));
    let (send, receive) = mpsc::channel();
    let reaper_child = Arc::new(Mutex::new(Some(child)));
    let child_for_reaper = Arc::clone(&reaper_child);
    let wake = Arc::clone(&signal);
    let reaper = thread::Builder::new()
        .name("fiber-extension-case-reap".to_owned())
        .spawn(move || {
            let result = lock(&child_for_reaper)
                .take()
                .map(|mut child: Child| child.wait())
                .unwrap_or_else(|| Err(io::Error::other("case child handle was already taken")));
            let _sent = send.send(result);
            wake.wake();
        });
    if let Err(error) = reaper {
        let Some(mut child) = lock(&reaper_child).take() else {
            return Err(format!("starting case child reaper: {error}"));
        };
        let kill_error = (options.group_signal)(group, Signal::KILL).err();
        if kill_error.is_some() {
            let _killed = child.kill();
        }
        let reap_error = child.wait().err();
        let cleanup = [
            kill_error.map(|error| format!("SIGKILL: {error}")),
            reap_error.map(|error| format!("reaping: {error}")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        return Err(if cleanup.is_empty() {
            format!("starting case child reaper: {error}")
        } else {
            format!(
                "starting case child reaper: {error}; cleanup failed: {}",
                cleanup.join(", ")
            )
        });
    }

    let deadline = after(options.clock.as_ref(), options.timeouts.case);
    if let Some(status) = wait_status(&receive, options.clock.as_ref(), deadline, signal.as_ref())?
    {
        let text = read_output(stdout)?;
        return Ok(ChildOutcome::Exited { status, text });
    }

    let started_term = options.clock.now();
    (options.group_signal)(group, Signal::TERM)
        .map_err(|error| format!("sending SIGTERM to case group: {error}"))?;
    let second_term = after(options.clock.as_ref(), options.timeouts.second_sigterm);
    wait_until(options.clock.as_ref(), second_term, signal.as_ref());
    (options.group_signal)(group, Signal::TERM)
        .map_err(|error| format!("sending the second SIGTERM to case group: {error}"))?;

    let grace_deadline = started_term
        .checked_add(options.timeouts.term_grace)
        .unwrap_or(started_term);
    wait_until(options.clock.as_ref(), grace_deadline, signal.as_ref());
    let mut status = wait_status(
        &receive,
        options.clock.as_ref(),
        grace_deadline,
        signal.as_ref(),
    )?;
    let group_remains = (options.group_probe)(group);
    if status.is_none() || group_remains {
        (options.group_signal)(group, Signal::KILL)
            .map_err(|error| format!("sending SIGKILL to case group: {error}"))?;
    }

    let reap_deadline = after(options.clock.as_ref(), options.timeouts.reap);
    if status.is_none() {
        status = wait_status(
            &receive,
            options.clock.as_ref(),
            reap_deadline,
            signal.as_ref(),
        )?;
    }
    if status.is_none() {
        return Err("case child was not reaped after SIGKILL".to_owned());
    }
    Ok(ChildOutcome::TimedOut {
        text: read_output(stdout)?,
    })
}

fn read_output(path: &Path) -> Result<String, String> {
    fs::read(path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .map_err(|error| format!("reading case child output: {error}"))
}

fn wait_status(
    receive: &mpsc::Receiver<io::Result<ExitStatus>>,
    clock: &dyn Clock,
    deadline: Instant,
    signal: &WaitSignal,
) -> Result<Option<ExitStatus>, String> {
    loop {
        signal.prepare_wait();
        match receive.try_recv() {
            Ok(Ok(status)) => return Ok(Some(status)),
            Ok(Err(error)) => return Err(format!("reaping case child: {error}")),
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err("case child reaper stopped without a result".to_owned());
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        if clock.now() >= deadline {
            return Ok(None);
        }
        wait_once(clock, deadline, signal);
    }
}

fn wait_until(clock: &dyn Clock, deadline: Instant, signal: &WaitSignal) {
    loop {
        signal.prepare_wait();
        if clock.now() >= deadline {
            return;
        }
        wait_once(clock, deadline, signal);
    }
}

fn wait_once(clock: &dyn Clock, deadline: Instant, signal: &WaitSignal) {
    let mut wait = |timeout: Option<Duration>| {
        let guard = lock(&signal.notified);
        if *guard {
            return;
        }
        match timeout {
            Some(timeout) => {
                drop(
                    signal
                        .changed
                        .wait_timeout(guard, timeout)
                        .unwrap_or_else(PoisonError::into_inner),
                );
            }
            None => {
                drop(
                    signal
                        .changed
                        .wait(guard)
                        .unwrap_or_else(PoisonError::into_inner),
                );
            }
        }
    };
    clock.wait_until(Some(deadline), &mut wait);
}

fn after(clock: &dyn Clock, duration: Duration) -> Instant {
    clock
        .now()
        .checked_add(duration)
        .unwrap_or_else(|| clock.now())
}

#[derive(Default)]
struct WaitSignal {
    notified: Mutex<bool>,
    changed: Condvar,
}

impl WaitSignal {
    fn prepare_wait(&self) {
        *lock(&self.notified) = false;
    }
}

impl Wake for WaitSignal {
    fn wake(&self) {
        *lock(&self.notified) = true;
        self.changed.notify_all();
    }
}

struct RunDirectory {
    path: PathBuf,
}

/// Bytes a case's session socket path must stay under. `docs/state.md`
/// ("Sockets") gives the platform limits; `doors` refuses longer homes at
/// bind time, so the runner plans the short names below and fails fast in
/// `extension_test_with` instead of letting every case die in session setup.
const MAX_SOCKET_PATH: usize = 100;

/// The case directory's name: short, since every byte of the temp root
/// counts against `MAX_SOCKET_PATH`, and unique per run from 64 mint bits.
fn run_dir_name(mint: &str) -> String {
    format!("fx{mint}")
}

/// The longest socket path a case can bind: `<temp>/fx<mint>/h/run/<id>`.
/// The case session id is always `s_` plus sixteen hex digits (the
/// `support::mint` in the case child), so any mint measures the bound.
fn longest_planned_socket(temp_root: &Path) -> PathBuf {
    temp_root
        .join(run_dir_name(&support::mint("")))
        .join("h")
        .join("run")
        .join(support::mint("s_"))
}

impl RunDirectory {
    fn new(parent: &Path) -> io::Result<Self> {
        fs::create_dir_all(parent)?;
        let path = parent.join(run_dir_name(&support::mint("")));
        fs::create_dir(&path)?;
        // Fiber home is private machine state (`docs/state.md`, "Override").
        if let Err(error) = fs::set_permissions(&path, fs::Permissions::from_mode(0o700)) {
            let _removed = fs::remove_dir_all(&path);
            return Err(error);
        }
        Ok(Self { path })
    }

    fn cleanup(&self) -> io::Result<()> {
        fs::remove_dir_all(&self.path)
    }
}

impl Drop for RunDirectory {
    fn drop(&mut self) {
        let _removed = fs::remove_dir_all(&self.path);
    }
}

use support::lock;

#[cfg(test)]
#[path = "extension_test_tests.rs"]
mod tests;
