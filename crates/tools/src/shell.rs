//! The shell tool (`docs/tools.md`, "Shell"): run a command, bound its output,
//! and stop its process group on timeout or cancel.

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use contract::clock::Clock;
use contract::diag::Timing;
use contract::emit::Emit;
use contract::jobs::{JobIdentity, JobRecord, Jobs, Opened, Opening, Stop};
use contract::provider::ToolDefinition;
use contract::shapes::{ContentPart, Effect, Failure, Process};
use contract::tool::{Ask, Bound, Cancel, Effects, Output, Tool};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::error::{ShellError, ToolError, bare_wait_message};
use crate::tool_util::{cancelled_before, errored};

mod background;
pub(crate) mod hosted;
pub(crate) mod restored;

mod command;
mod detached;
mod drive;
mod moved;
mod process_group;
pub(crate) mod sandbox;
mod spawn;

mod monitor;

mod output;

mod prelude;

mod spill;

mod tty;

mod read_only;

mod classify;
mod cwd;
mod entry;
mod gh_owner;
mod git;
pub(crate) mod guard;
mod home;
mod kill;
mod matches;
mod restore_paths;
mod syntax;

#[cfg(test)]
mod restore_paths_tests;
mod wrap;

mod sed;

use classify::{classify_with_owned, review_when_confined};
use command::{Finished, SandboxApply, StopKind};
use sandbox::protected::{ProtectedPaths, Report as ProtectedReport};

#[cfg(test)]
#[path = "shell/run_effects_tests.rs"]
mod run_effects_tests;

/// The default when the model gives no `timeout_ms`: 10 minutes.
const DEFAULT_TIMEOUT_MS: u64 = 600_000;

/// A monitor's deadline when the model gives no `timeout_ms`: 5 minutes
/// (`docs/tools.md`, "Background jobs").
pub(crate) const DEFAULT_DEADLINE_MS: u64 = 300_000;

/// The longest deadline a monitor may have: 30 minutes.
pub(crate) const MAX_DEADLINE_MS: u64 = 1_800_000;

/// The longest deadline in a non-interactive run: 10 minutes.
pub(crate) const MAX_DEADLINE_NON_INTERACTIVE_MS: u64 = 600_000;

const CANCELLED: &str = "Cancelled and stopped.";
pub(crate) const INDETERMINATE: &str =
    "The command was stopped, and Fiber cannot tell whether it completed.";
const HELD_OPEN: &str = "Output was still held open.";

/// One shell tool. Each call has its own process; concurrent calls share nothing mutable.
#[derive(Clone)]
pub struct Shell {
    workspace: PathBuf,
    clock: Arc<dyn Clock>,
    /// The Fiber binary whose hidden search subcommands `grep` and `find`
    /// run in commands; none keeps the system tools.
    search: Option<PathBuf>,
    /// When set, a long command, `run_in_background`, or a shell that exits
    /// with members left becomes a job. Without it, nothing moves.
    jobs: Option<Arc<dyn Jobs>>,
    /// The longest `timeout_ms` a monitor may have.
    max_timeout_ms: u64,
    /// The session's `artifacts/`, when the call spills its output past
    /// 1 MiB into its artifact file (`docs/tools.md`, "Result and output").
    artifacts: Option<PathBuf>,
    /// Times a background start as `jobs.start`, when installed by
    /// [`Shell::with_timing`]. The stamp is read before the spawn work;
    /// the guard is created and dropped once the job runs.
    timing: Option<Timing>,
    /// The person's `shell.read_only` entries, shared with every clone:
    /// replacing the contents changes the next [`Tool::effects`] answer
    /// of this shell and of each clone, including a capped one. The lock
    /// is taken in `effects` only; a poisoned lock keeps its contents.
    #[allow(
        clippy::type_complexity,
        reason = "the shared handle spells its contents; main's settings::ShellReadOnly names the same type"
    )]
    read_only: Arc<Mutex<Vec<(String, Vec<String>)>>>,
    /// The person's OS sandbox settings, shared with every clone:
    /// replacing the contents changes the next [`Tool::effects`] answer and
    /// the next spawn's confinement. The lock is taken in `effects` and
    /// before spawn only; a poisoned lock keeps its contents.
    sandbox: Arc<Mutex<sandbox::Settings>>,
    /// The held ends of a result: the first `start` and the last `end` bytes.
    bound: Bound,
    /// A test's writer around a spill's file, if any.
    spill_wrap: Option<spill::Wrap>,
    /// The session's shared protection handle for the project: confined
    /// Linux spawns take their guard from it. Unconfined and read-only
    /// calls take none.
    protection: Option<Arc<ProtectedPaths>>,
    /// Where a detached call writes its output log (`docs/tools.md`,
    /// "Background jobs"). `None` in a session that offers no detached
    /// commands, such as the driver shell.
    detached: Option<PathBuf>,
    /// The just-launched detached process data waiting for its registry row,
    /// keyed by the unique live leader pid.
    detached_started: Arc<Mutex<HashMap<u32, detached::Started>>>,
    /// The supervisor thread spawner, shared by clones.
    detached_spawner: detached::Spawner,
    /// The person's own commands run with no foreground timeout: a `!` or
    /// `!!` command and the `shell` driver command run until they exit,
    /// until `cancel` stops them, or until the session shuts down. The
    /// agent's `shell` tool calls keep the 10-minute default.
    no_timeout: bool,
    host: Option<Arc<dyn contract::keeper::CommandHost>>,
    session_id: Option<contract::SessionId>,
    session_env: Vec<(String, String)>,
}

impl Shell {
    /// Runs commands in `workspace`, with deadlines read from `clock`.
    pub fn new(workspace: PathBuf, clock: Arc<dyn Clock>) -> Self {
        Self {
            workspace: workspace.clone(),
            clock,
            search: None,
            jobs: None,
            max_timeout_ms: MAX_DEADLINE_MS,
            artifacts: None,
            timing: None,
            read_only: Arc::new(Mutex::new(Vec::new())),
            sandbox: Arc::new(Mutex::new(sandbox::Settings {
                enabled: false,
                allow_write: Vec::new(),
                deny_read: Vec::new(),
                fiber_home: PathBuf::new(),
            })),
            bound: Bound {
                start: 8192,
                end: 8192,
            },
            spill_wrap: None,
            protection: None,
            detached: None,
            detached_started: Arc::new(Mutex::new(HashMap::new())),
            detached_spawner: detached::system_spawner(),
            no_timeout: false,
            host: None,
            session_id: None,
            session_env: Vec::new(),
        }
    }

    /// Sets the owning session id for child processes started by this shell.
    #[must_use]
    pub fn with_session_id(mut self, id: contract::SessionId) -> Self {
        self.session_id = Some(id);
        self
    }

    /// Applies client-supplied environment pairs to tool-command children.
    #[must_use]
    pub fn with_session_env(mut self, env: Vec<(String, String)>) -> Self {
        self.session_env = env;
        self
    }

    /// Runs non-detached commands through the session's keeper.
    pub fn with_host(self, host: Arc<dyn contract::keeper::CommandHost>) -> Self {
        Self {
            host: Some(host),
            ..self
        }
    }

    /// A shell for a non-interactive run: a monitor's deadline is at most
    /// 10 minutes (`docs/tools.md`, "Background jobs").
    pub fn non_interactive(self) -> Self {
        Self {
            max_timeout_ms: MAX_DEADLINE_NON_INTERACTIVE_MS,
            ..self
        }
    }

    /// Routes `grep` and `find` in commands through the Fiber binary's
    /// hidden search subcommands (`docs/tools.md`, "Search").
    pub fn with_search(self, fiber: PathBuf) -> Self {
        Self {
            search: Some(fiber),
            ..self
        }
    }

    /// Moves long commands, `run_in_background`, and a shell that exits with
    /// members left into `jobs` (`docs/tools.md`, "Moving to the background").
    pub fn with_jobs(self, jobs: Arc<dyn Jobs>) -> Self {
        Self {
            jobs: Some(jobs),
            ..self
        }
    }

    /// Spills a foreground call's output past 1 MiB into its artifact file
    /// in `dir` (`docs/tools.md`, "Result and output"). The directory is
    /// stored absolute, as given when that fails.
    pub fn with_artifacts(self, dir: PathBuf) -> Self {
        let dir = std::path::absolute(&dir).unwrap_or(dir);
        Self {
            artifacts: Some(dir),
            ..self
        }
    }

    /// Times a background start as `jobs.start`, from just before its
    /// spawn until the job is recorded and its own thread runs. A call
    /// that never moves writes nothing.
    #[must_use]
    pub fn with_timing(self, timing: Timing) -> Self {
        Self {
            timing: Some(timing),
            ..self
        }
    }

    /// Answers the shell classifier from the person's `shell.read_only`
    /// entries beside the built-in list (`docs/tools.md`, "Other
    /// command-line tools"). The handle is shared: a reload that replaces
    /// its contents reaches this shell and every clone of it. An entry
    /// named exactly a built-in command adds its flags to the built-in's;
    /// a path-qualified entry whose basename is built in, such as
    /// `/usr/bin/grep`, is never consulted.
    #[allow(
        clippy::type_complexity,
        reason = "the shared handle spells its contents; main's settings::ShellReadOnly names the same type"
    )]
    #[must_use]
    pub fn with_read_only(self, entries: Arc<Mutex<Vec<(String, Vec<String>)>>>) -> Self {
        Self {
            read_only: entries,
            ..self
        }
    }

    /// Answers sandbox confinement from the person's `sandbox.*` settings
    /// (`docs/sandbox.md`). The handle is shared: a reload that replaces
    /// its contents reaches this shell and every clone of it.
    #[must_use]
    pub fn with_sandbox(self, settings: Arc<Mutex<sandbox::Settings>>) -> Self {
        Self {
            sandbox: settings,
            ..self
        }
    }

    /// Takes the end-of-call guard for confined Linux spawns from the
    /// session's shared protection handle. Unconfined and read-only calls
    /// take none.
    #[must_use]
    pub fn with_protection(self, protection: Arc<ProtectedPaths>) -> Self {
        Self {
            protection: Some(protection),
            ..self
        }
    }

    /// Writes a detached call's output log under `dir`
    /// (`docs/tools.md`, "Background jobs"). A shell without it rejects a
    /// detached call as unavailable.
    #[must_use]
    pub fn with_detached(self, dir: PathBuf) -> Self {
        Self {
            detached: Some(dir),
            ..self
        }
    }

    /// Runs a foreground call with no `timeout_ms` under no timeout: it runs
    /// until it exits, until `cancel` stops it, or until the session shuts
    /// down. An explicit `timeout_ms` still bounds the call on every mode.
    #[must_use]
    pub fn with_no_timeout(self) -> Self {
        Self {
            no_timeout: true,
            ..self
        }
    }

    /// The value of `name` a command of this shell runs with: the client's
    /// pair, else what the keeper adds to a command it starts, else this
    /// process's own.
    fn shell_value(&self, name: &str, detach: bool) -> Option<OsString> {
        let set = self
            .session_env
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| OsString::from(value));
        set.or_else(|| {
            let host = self.host.as_ref().filter(|_| !detach)?;
            host.added_env()
                .into_iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value)
        })
        .or_else(|| std::env::var_os(name))
    }

    /// The current sandbox settings. `effects` declares a call confined
    /// only when the platform can apply them; a call declared confined then
    /// fails closed if the policy becomes unavailable before spawn
    /// (`docs/sandbox.md`, "When the sandbox is unavailable").
    fn selected(&self) -> sandbox::Settings {
        support::lock(&self.sandbox).clone()
    }

    /// Uses a failing or controlled supervisor spawner in unit tests.
    #[cfg(test)]
    pub(crate) fn with_detached_spawner(mut self, spawner: detached::Spawner) -> Self {
        self.detached_spawner = spawner;
        self
    }

    /// Hands a registry-owned detached `End` and its reaper channel to the
    /// one supervisor thread.
    fn track_detached(&self, opened: Opened, pgid: u32) -> Result<(), std::io::Error> {
        let started = support::lock(&self.detached_started)
            .remove(&pgid)
            .ok_or_else(|| std::io::Error::other("the detached launch was not pending"))?;
        detached::track(
            opened,
            started,
            Arc::clone(&self.clock),
            &self.detached_spawner,
        )
    }

    /// Stop callback and one-shot tracker for a detached group restored from
    /// the session log. The callback only signals after Registry approves it.
    pub fn detached_restore_parts(
        &self,
        pgid: u32,
        log_root: PathBuf,
    ) -> (
        Stop,
        impl FnOnce(Opened) -> Result<(), std::io::Error> + Send + 'static,
    ) {
        let control = detached::StopControl::new();
        let stop_control = Arc::clone(&control);
        let stop = Stop(Box::new(move || stop_control.request_stop(pgid)));
        let clock = Arc::clone(&self.clock);
        let spawner = Arc::clone(&self.detached_spawner);
        let track = move |opened| {
            detached::track_restored(
                opened,
                detached::Restored {
                    pgid,
                    control,
                    log_root,
                    #[cfg(debug_assertions)]
                    liveness: None,
                },
                clock,
                &spawner,
            )
        };
        (stop, track)
    }

    /// Kills the child if registry admission failed; the independent reaper
    /// still owns and waits for its `Child`.
    fn abort_detached(&self, pgid: u32) {
        if let Some(started) = support::lock(&self.detached_started).remove(&pgid) {
            detached::abort(started);
        }
    }

    /// Sends a parsed bare `kill` only while every target is still a
    /// confirmed session-owned leader. The second identity read is adjacent
    /// to each signal; anything doubtful fails closed instead of spawning a
    /// shell command whose target could have been reused.
    fn run_owned_kill(&self, command: &str, parsed: &kill::Parsed) -> Output {
        if !parsed
            .targets
            .iter()
            .all(|target| self.owns_live_leader(target.pgid))
        {
            return errored(ShellError::NotStarted {
                source: std::io::Error::other(
                    "the process identity changed before the signal; nothing was signalled",
                ),
            });
        }
        for target in &parsed.targets {
            if !self.owns_live_leader(target.pgid) {
                return errored(ShellError::NotStarted {
                    source: std::io::Error::other(
                        "the process identity changed before the next signal; no further target was signalled",
                    ),
                });
            }
            if let kill::SignalChoice::Some(signal) = parsed.signal {
                // Both target forms signal the group: a confined job's leader
                // is a relay that ignores a signal sent to it alone.
                if let Err(error) = support::group::signal(target.pgid, signal) {
                    return errored(ShellError::NotStarted {
                        source: std::io::Error::from(error),
                    });
                }
            }
        }
        assemble(
            None,
            Finished {
                output: command::Kept::Whole(Vec::new()),
                status: Some(ExitStatus::from_raw(0)),
                stop: None,
                indeterminate: false,
                held_open: false,
                sent_signal: false,
                capped: false,
                flooded: false,
                write_failure: None,
            },
            None,
            Some(command),
        )
    }

    /// Session process groups whose recorded leader identity still matches.
    /// `Jobs::owned_identities` returns a snapshot, so the registry lock is
    /// released before any process probe.
    fn confirmed_owned_pgids(&self) -> Vec<u32> {
        self.jobs
            .as_ref()
            .map(|jobs| jobs.owned_identities())
            .unwrap_or_default()
            .into_iter()
            .filter(|identity| confirmed_identity(*identity))
            .map(|identity| identity.pgid)
            .collect()
    }

    /// Whether the current leader still proves the recorded job identity.
    fn owns_live_leader(&self, pgid: u32) -> bool {
        self.jobs.as_ref().is_some_and(|jobs| {
            jobs.owned_identities()
                .into_iter()
                .any(|identity| identity.pgid == pgid && confirmed_identity(identity))
        })
    }

    /// Wraps a spill's file in a test's own writer.
    #[cfg(test)]
    pub(crate) fn with_spill_writer(self, wrap: spill::Wrap) -> Self {
        Self {
            spill_wrap: Some(wrap),
            ..self
        }
    }
}

impl Tool for Shell {
    fn restore_paths(&self, arguments: &Map<String, Value>) -> Vec<PathBuf> {
        let Some(command) = arguments.get("command").and_then(Value::as_str) else {
            return Vec::new();
        };
        let directory = arguments
            .get("workdir")
            .and_then(Value::as_str)
            .map_or_else(|| self.workspace.clone(), |path| self.workspace.join(path));
        restore_paths::named(command, &directory)
    }

    fn definition(&self) -> ToolDefinition {
        // The session sandbox state qualifies the definition: only an
        // enabled and available sandbox adds the confinement sentence, so
        // off-state and unavailable-state definitions read byte-identical
        // (`docs/sandbox.md`, "The rule").
        let mut description =
            "Runs a command in a new process session. `command` is the command. \
                 `workdir` defaults to the workspace; a relative path is resolved against it. \
                 A background call with no `timeout_ms` has no timeout: it runs until it exits, \
                 until `jobs stop`, or until the session shuts down. Any other call with no \
                 `timeout_ms` defaults to 600000, or to 300000 for a monitor. `timeout_ms` is at least 1. \
                 A monitor's maximum is 1800000, or 600000 in a non-interactive run. Standard output \
                 and standard error are one stream, except in a monitor, whose standard error goes to its own file. \
                 Stop your own process with `jobs stop`, not `kill`. A call with `detach` set starts a command that outlives the session."
                .to_owned();
        let settings = self.selected();
        if settings.enabled && sandbox::check_available(&settings, &self.workspace).is_ok() {
            description.push_str(
                " When the session sandbox is on and available, the call runs confined \
                 with no sockets and writes limited to the workspace, temp and granted paths; \
                 a call with `unconfined: true` or `detach` set runs outside the sandbox \
                 and is reviewed as with the sandbox off",
            );
            // Linux only: Landlock refuses opening `/dev/ptmx`
            // (`docs/sandbox.md`, "On both platforms").
            if cfg!(target_os = "linux") {
                description.push_str(
                    "; a confined command cannot open a new pseudo-terminal, which can \
                     fail as \"out of pty devices\", so such a command needs `unconfined: true`",
                );
            }
            description.push('.');
        }
        ToolDefinition {
            name: "shell".to_owned(),
            description,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "The command to run."
                    },
                    "workdir": {
                        "type": ["string", "null"],
                        "description": "Where to run it. A relative path is resolved against the workspace."
                    },
                    "timeout_ms": {
                        "type": ["integer", "null"],
                        "minimum": 1,
                        "description": "How long the command may run, in milliseconds. A background call with no `timeout_ms` has no timeout. The default is 600000; for a monitor, the default is 300000 and the maximum is 1800000 (600000 in a non-interactive run). `timeout_ms` is at least 1: leave it out of a background call that should run until stopped."
                    },
                    "run_in_background": {
                        "type": ["boolean", "null"],
                        "description": "Start the command as a job and return its receipt at once."
                    },
                    "tty": {
                        "type": ["boolean", "null"],
                        "description": "Run the command in a pseudo-terminal, as a job, and return its receipt with the first 250 ms of output. Type into it with `jobs` `write`."
                    },
                    "monitor": {
                        "type": ["boolean", "null"],
                        "description": "Start the command as a monitor: a job whose standard output lines reach you in batches. Standard error goes to its own file."
                    },
                    "unconfined": {
                        "type": ["boolean", "null"],
                        "description": "Leave the OS sandbox for this call. Reviewed exactly as with the sandbox off."
                    },
                    "detach": {
                        "type": ["boolean", "null"],
                        "description": "Start the command in its own session, outside the OS sandbox, and record it as a detached session job. Return its job id and output-log path; stop it with `jobs stop`. Session shutdown does not stop it. It is always reviewed. It takes no `timeout_ms` and cannot be combined with `run_in_background`, `tty` or `monitor`."
                    }
                },
                "required": ["command", "workdir", "timeout_ms", "run_in_background", "tty", "monitor", "unconfined", "detach"],
                "additionalProperties": false
            }),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(
        &self,
        arguments: &Map<String, Value>,
    ) -> Result<Effects, contract::tool::EffectsError> {
        // A call `parse` rejects never runs. The closed default keeps a bad
        // `timeout_ms` or `workdir` off the read-only fast path.
        let mut unconfined = false;
        // A detached call is always reviewed, however read-only its
        // command classifies as.
        let mut detach = false;
        // The destructive-command guard reads the raw command text before
        // the parser runs, so a form the parser rejects still declares
        // review (`docs/tools.md`, "What a tool declares").
        let guard = arguments
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(review_when_confined);
        let mut effects = match parse(
            arguments,
            &self.workspace,
            self.max_timeout_ms,
            self.no_timeout,
        ) {
            Ok(parsed) => {
                unconfined = parsed.unconfined;
                detach = parsed.detach;
                let entries = support::lock(&self.read_only).clone();
                let owned_alive = if kill::targets(&parsed.command).is_some() {
                    self.confirmed_owned_pgids()
                } else {
                    Vec::new()
                };
                classify_with_owned(
                    &parsed.command,
                    &self.workspace,
                    &parsed.workdir,
                    &entries,
                    &owned_alive,
                )
            }
            Err(_) => classify::executes(None, None),
        };
        // A call the recogniser would read with its home spellings written
        // out hands those paths to the credential deny alone.
        if effects.declared.effects == [Effect::Executes]
            && let Ok(parsed) = parse(
                arguments,
                &self.workspace,
                self.max_timeout_ms,
                self.no_timeout,
            )
        {
            let home = home::Home::new(
                self.shell_value(home::HOME, parsed.detach),
                self.shell_value(home::FIBER_HOME, parsed.detach),
            );
            let entries = support::lock(&self.read_only).clone();
            effects.deny_paths = home::deny_paths(
                &parsed.command,
                &self.workspace,
                &parsed.workdir,
                &entries,
                &home,
            );
        }
        // A detached call is reviewed however read-only it classifies as:
        // its effects function returns `always_reviewed`
        // (`docs/permissions.md`, "Effects"). A call `parse` rejects never
        // runs, so the closed default stays for a bad combination.
        if detach {
            effects.always_reviewed = true;
        }
        effects.review_when_confined = guard;
        // An unavailable sandbox does not mark the call confined: it stays
        // on the reviewed path. An explicit `unconfined: true` skips the
        // upgrade and is reviewed as with the sandbox off. Once declared
        // confined, run_with_effects carries that decision unchanged and
        // fails closed if availability changes before spawn.
        let settings = self.selected();
        if !unconfined && sandbox::check_available(&settings, &self.workspace).is_ok() {
            effects.declared.confined = true;
        }
        Ok(effects)
    }

    fn run_with_effects(
        &self,
        arguments: &Map<String, Value>,
        effects: &Effects,
        cancel: &dyn Cancel,
        emit: &dyn Emit,
        ask: &dyn Ask,
    ) -> Output {
        let mut output = self.confined_run(arguments, effects, cancel, emit);
        without_off_tools(&mut output, arguments, ask);
        output
    }

    fn run(&self, arguments: &Map<String, Value>, cancel: &dyn Cancel, emit: &dyn Emit) -> Output {
        // A direct call derives its decision now: there is no earlier
        // declaration to preserve. An explicit `unconfined: true` forces
        // the policy off, matching the declared-not-confined path of
        // `run_with_effects`.
        if is_unconfined(arguments) {
            let off = sandbox::Settings {
                enabled: false,
                allow_write: Vec::new(),
                deny_read: Vec::new(),
                fiber_home: PathBuf::new(),
            };
            return self.run_inner(arguments, &off, cancel, emit, None);
        }
        let settings = self.selected();
        self.run_inner(arguments, &settings, cancel, emit, None)
    }

    fn bound(&self) -> Bound {
        self.bound
    }

    fn with_cap(&self, cap: usize) -> Option<Arc<dyn Tool>> {
        let mut shell = self.clone();
        if cap == usize::MAX {
            shell.bound = Bound {
                start: usize::MAX,
                end: 0,
            };
            shell.artifacts = None;
        } else {
            shell.bound = Bound {
                start: cap.saturating_sub(cap / 2),
                end: cap / 2,
            };
        }
        Some(Arc::new(shell))
    }

    fn guidelines(&self) -> Option<String> {
        crate::guidelines::of("shell")
    }

    /// The stages the reviewer was not shown read-only, for the one review
    /// request (`docs/tools.md`, "Shell", "Effects"). The entries are
    /// cloned under the lock and the lock released before classifying, so
    /// no filesystem read runs while it is held.
    fn review_note(&self, arguments: &Map<String, Value>) -> Option<String> {
        let parsed = parse(
            arguments,
            &self.workspace,
            self.max_timeout_ms,
            self.no_timeout,
        )
        .ok()?;
        let entries = support::lock(&self.read_only).clone();
        let lines: Vec<String> = [
            classify::not_shown_read_only(
                &parsed.command,
                &self.workspace,
                &parsed.workdir,
                &entries,
            ),
            guard::guard_note(&parsed.command),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

impl Shell {
    /// Runs the call with the exact prepared `effects`: the decision
    /// `tool_call_started` declared. A declared-confined call either
    /// applies the sandbox or fails before its command; a reload in between
    /// never makes it run unconfined, and there is no unconfined retry. A
    /// declared-not-confined call never applies a newly enabled policy.
    fn confined_run(
        &self,
        arguments: &Map<String, Value>,
        effects: &Effects,
        cancel: &dyn Cancel,
        emit: &dyn Emit,
    ) -> Output {
        if !effects.declared.confined {
            // Declared unconfined: force the policy off, so a reload that
            // turned the sandbox on after the decision cannot confine it.
            let off = sandbox::Settings {
                enabled: false,
                allow_write: Vec::new(),
                deny_read: Vec::new(),
                fiber_home: PathBuf::new(),
            };
            return self.run_inner(arguments, &off, cancel, emit, Some(effects));
        }
        // Declared confined: the frozen settings either still apply, or the
        // call fails here, before any spawn.
        let settings = self.selected();
        if let Err(unavailable) = sandbox::check_available(&settings, &self.workspace) {
            let cause = unavailable.to_string();
            return match parse(
                arguments,
                &self.workspace,
                self.max_timeout_ms,
                self.no_timeout,
            ) {
                Ok(parsed) => {
                    let mut output = errored(ShellError::SandboxApply { cause });
                    output.details = Some(details(&parsed.command, None));
                    output
                }
                Err(error) => errored(error),
            };
        }
        self.run_inner(arguments, &settings, cancel, emit, Some(effects))
    }

    /// Runs the call under `settings`, shared by direct and loop calls. The
    /// settings are a frozen snapshot: `check_available` inside spawn sees
    /// the same value this call was decided on, never a newer reload.
    /// `effects` is the loop's prepared decision, when the loop called:
    /// unconfined and read-only calls take no protected-path transaction.
    fn run_inner(
        &self,
        arguments: &Map<String, Value>,
        settings: &sandbox::Settings,
        cancel: &dyn Cancel,
        emit: &dyn Emit,
        effects: Option<&Effects>,
    ) -> Output {
        if cancel.is_cancelled() {
            return cancelled_before();
        }
        let parsed = match parse(
            arguments,
            &self.workspace,
            self.max_timeout_ms,
            self.no_timeout,
        ) {
            Ok(parsed) => parsed,
            Err(error) => return errored(error),
        };
        if parsed.mode != Mode::Foreground && self.jobs.is_none() {
            return errored(ShellError::NoJobs);
        }
        if !parsed.detach && !parsed.mode.in_background() && bare_wait(&parsed.command) {
            return errored(ShellError::BareWait {
                command: parsed.command.clone(),
            });
        }
        // The functions reach only the model's own command line: `classify`
        // and `effects` saw the original string above.
        let command = match &self.search {
            Some(fiber) => format!("{}\n{}", prelude::define(Some(fiber)), parsed.command),
            None => parsed.command.clone(),
        };
        let program = shell_program();
        // A detached call starts in its own session, records its identity
        // in this session's registry and returns the stoppable receipt. It
        // still never reaches the sandbox or protected-path transaction.
        if parsed.detach {
            let Some(dir) = self.detached.as_deref() else {
                return errored(ShellError::NoDetach);
            };
            let Some(jobs) = self.jobs.as_ref() else {
                return errored(ShellError::NoJobs);
            };
            let started = match detached::launch_with_session_env(
                dir,
                std::process::id(),
                program,
                &command,
                &parsed.workdir,
                self.session_id.as_ref(),
                &self.session_env,
            ) {
                Ok(started) => started,
                Err(source) => return errored(ShellError::NotStarted { source }),
            };
            let pgid = started.pid;
            let identity = started.identity;
            let log = started.log.clone();
            let stop_control = Arc::clone(&started.control);
            let mut pending = support::lock(&self.detached_started);
            if pending.contains_key(&pgid) {
                drop(pending);
                detached::abort(started);
                return errored(ShellError::NotStarted {
                    source: std::io::Error::other("the detached process id is already pending"),
                });
            }
            pending.insert(pgid, started);
            drop(pending);
            let stop = Stop(Box::new(move || stop_control.request_stop(pgid)));
            let opened = match jobs.open(Opening {
                tool: "shell".to_owned(),
                description: background::description_of(&parsed.command),
                stop,
                input: None,
                lines: false,
                identity: Some(identity),
                detached: Some(log.clone()),
            }) {
                Ok(opened) => opened,
                Err(error) => {
                    self.abort_detached(pgid);
                    return errored(ShellError::NotStarted {
                        source: std::io::Error::other(error),
                    });
                }
            };
            let started_row = opened.started.clone();
            let receipt = detached::receipt(&log, &started_row.job_id.0);
            if let Err(source) = self.track_detached(opened, pgid) {
                return errored(ShellError::NotStarted { source });
            }
            let mut output = Output {
                content: vec![ContentPart::Text { text: receipt }],
                jobs: vec![JobRecord::Started(started_row)],
                ..Output::default()
            };
            output.details = Some(details(&parsed.command, None));
            return output;
        }
        if effects
            .is_some_and(|effects| effects.declared.effects.is_empty() && !effects.always_reviewed)
            && let Some(parsed_kill) = kill::parse(&parsed.command)
        {
            return self.run_owned_kill(&parsed.command, &parsed_kill);
        }
        let policy = match (&self.jobs, parsed.mode) {
            (None, _) => command::MovePolicy::Stay,
            (Some(_), Mode::Foreground) => command::MovePolicy::Foreground,
            (Some(_), Mode::Background) => command::MovePolicy::Background,
            (Some(_), Mode::Terminal { .. }) => command::MovePolicy::Terminal,
            (Some(_), Mode::Monitor) => command::MovePolicy::Monitor,
        };
        // `None` is a call with no timeout: an `in_background()` call with
        // no `timeout_ms`, or a person's own foreground call with no
        // `timeout_ms`.
        let limit: Option<Limit> = parsed.timeout_ms.map(|ms| Limit {
            ms,
            monitor: parsed.mode == Mode::Monitor,
            has_pipe: parsed.command.contains('|'),
        });
        let spill = self.artifacts.clone().map(|dir| spill::Config {
            dir,
            bound: self.bound,
            wrap: self.spill_wrap.clone(),
            name: None,
        });
        // The stamp covers the spawn and adoption setup below, never a
        // foreground call's earlier life: only the three background
        // policies stamp here, and `take` stamps a moved foreground call
        // at its own entry. No clock is read without an installed timing.
        let background = matches!(
            policy,
            command::MovePolicy::Background
                | command::MovePolicy::Terminal
                | command::MovePolicy::Monitor
        );
        let started = if background && self.timing.is_some() {
            Some(self.clock.now())
        } else {
            None
        };
        let matches = if self.search.is_some() && parsed.mode == Mode::Foreground {
            matches::MatchDir::create()
        } else {
            None
        };
        let side = matches.as_ref().map(matches::MatchDir::file);
        // Unconfined and read-only calls take no protected-path
        // transaction: a declared-not-confined call never confines, and a
        // read-only call changes nothing to restore.
        let protection = match (&self.protection, effects) {
            (Some(handle), None) => Some(handle.as_ref()),
            (Some(handle), Some(prepared))
                if prepared.declared.confined && !is_read_only(prepared) =>
            {
                Some(handle.as_ref())
            }
            (Some(_), _) | (None, _) => None,
        };
        let execute = |host| {
            hosted::execute(
                host,
                program,
                &command,
                &parsed.workdir,
                parsed.timeout_ms.map(Duration::from_millis),
                self.clock.as_ref(),
                cancel,
                emit,
                policy,
                self.jobs.as_deref(),
                spill.clone(),
                side.as_deref(),
                settings,
                &self.workspace,
                protection,
                self.session_id.as_ref(),
                &self.session_env,
            )
        };
        let ran = match &self.host {
            Some(host) => execute(Arc::clone(host)),
            None => command::execute_inner_with_session_env(
                program,
                &command,
                &parsed.workdir,
                parsed.timeout_ms.map(Duration::from_millis),
                self.clock.as_ref(),
                cancel,
                emit,
                policy,
                self.jobs.as_deref(),
                spill,
                side.as_deref(),
                settings,
                &self.workspace,
                protection,
                self.session_id.as_ref(),
                &self.session_env,
                support::group::alive,
                Path::new("ps"),
                sandbox::install,
            ),
        };
        let mut output = match ran {
            Ok(command::Ran::Finished(finished, report)) => {
                from_spawn_reported(Ok(finished), limit, &parsed.command, report)
            }
            Ok(command::Ran::Moved(moved)) => match &self.jobs {
                // A shell that exited with processes left running is a
                // finished command, not a job (`docs/tools.md`, "When a
                // command ends"). Every other move, and a person's own
                // `background` or terminal call, keeps its job.
                Some(_)
                    if policy == command::MovePolicy::Foreground
                        && matches!(moved.reason, command::MoveReason::ShellExited { .. }) =>
                {
                    let mut moved = moved;
                    let mut carry = std::mem::take(&mut moved.progress.stream_carry);
                    background::finish_inline(
                        *moved,
                        self.clock.as_ref(),
                        limit,
                        &parsed.command,
                        emit,
                        &mut carry,
                    )
                }
                Some(jobs) => background::take(
                    *moved,
                    Arc::clone(jobs),
                    Arc::clone(&self.clock),
                    &parsed.command,
                    limit,
                    matches!(parsed.mode, Mode::Terminal { .. }),
                    cancel,
                    emit,
                    self.timing.as_ref(),
                    started,
                ),
                None => {
                    let (finished, report) = moved.resume(self.clock.as_ref(), cancel, emit);
                    from_spawn_reported(Ok(finished), limit, &parsed.command, report)
                }
            },
            Ok(command::Ran::Declined) => cancelled_before(),
            Err(err) => from_spawn(Err(err), limit, &parsed.command),
        };
        if output.process.is_some()
            && classify::one_grep(&parsed.command)
            && let Some(side) = side
            && let Some(matches) = matches::read(&side, crate::search::matches::LIMIT)
            && let Some(Value::Object(details)) = output.details.as_mut()
        {
            details.insert("matches".into(), matches);
        }
        output
    }
}

/// The call's arguments, checked against the schema before the call runs.
#[derive(Debug, Deserialize)]
struct Args {
    command: String,
    workdir: Option<String>,
    timeout_ms: Option<u64>,
    run_in_background: Option<bool>,
    tty: Option<bool>,
    monitor: Option<bool>,
    unconfined: Option<bool>,
    detach: Option<bool>,
}

struct Parsed {
    command: String,
    workdir: PathBuf,
    /// The command's timeout: `timeout_ms`, or a monitor's deadline. `None`
    /// is a call with no timeout: a background call with no `timeout_ms`,
    /// or a person's own foreground call with no `timeout_ms`.
    timeout_ms: Option<u64>,
    mode: Mode,
    /// Whether the call leaves the OS sandbox: only a literal
    /// `unconfined: true` sets it. Omitted, null and false follow the
    /// session's sandbox setting; any other JSON type fails `parse`.
    unconfined: bool,
    /// Whether the command starts detached: its own session that outlives
    /// the session, with no timeout. `unconfined` is true when `detach` is.
    detach: bool,
}

/// Whether the call leaves the OS sandbox: only a literal
/// `unconfined: true` does. Omitted, null and false follow the session's
/// sandbox setting; any other JSON type fails `parse` as
/// `invalid_arguments` before this is consulted.
fn is_unconfined(arguments: &Map<String, Value>) -> bool {
    arguments
        .get("unconfined")
        .is_some_and(|value| *value == Value::Bool(true))
}

/// How a call runs: the arguments `run_in_background`, `tty` and `monitor`,
/// validated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// None of them: moves only after 30 seconds; a shell exit ends the call.
    Foreground,
    /// `run_in_background`.
    Background,
    /// `tty`, with `run_in_background` or without.
    Terminal { run_in_background: bool },
    /// `monitor`, alone.
    Monitor,
}

impl Mode {
    /// The call set `run_in_background`, the one mode a bare wait may use
    /// (`docs/tools.md`, "Running a command").
    fn in_background(self) -> bool {
        matches!(
            self,
            Self::Background
                | Self::Terminal {
                    run_in_background: true
                }
        )
    }
}

/// How long a command may run, and whether it is a monitor's deadline,
/// which a timeout names as such (`docs/tools.md`, "Background jobs").
/// `None` in place of a limit is a call with no timeout: a background
/// call with no `timeout_ms`, or a person's own foreground call with no
/// `timeout_ms`. The drive never stops it, so a stop always has a limit in
/// hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limit {
    /// Milliseconds.
    pub(crate) ms: u64,
    /// The limit is a monitor's `timeout_ms`.
    pub(crate) monitor: bool,
    /// The command text holds a `|`: a pipeline stage may hold its output
    /// until it exits, which the stop then loses.
    pub(crate) has_pipe: bool,
}

impl Limit {
    /// What a stop at this limit says.
    pub(crate) fn line(self) -> String {
        if self.monitor {
            deadline_line(self.ms)
        } else {
            timeout_line(self.ms, self.has_pipe)
        }
    }

    /// The case a stop at this limit is: the same text as [`Limit::line`].
    pub(crate) fn stopped(self) -> ShellError {
        if self.monitor {
            ShellError::DeadlinePassed { ms: self.ms }
        } else {
            ShellError::TimedOut {
                ms: self.ms,
                has_pipe: self.has_pipe,
            }
        }
    }
}

fn confirmed_identity(identity: JobIdentity) -> bool {
    support::group::alive(identity.pgid)
        && support::group::pid_alive(identity.pgid)
        && support::group::start_time(identity.pgid) == Some(identity.start_time)
}

fn parse(
    arguments: &Map<String, Value>,
    workspace: &Path,
    max_timeout_ms: u64,
    no_timeout: bool,
) -> Result<Parsed, ShellError> {
    let args: Args = crate::tool_util::parsed(arguments)?;
    let command = args.command;
    if command.trim().is_empty() {
        return Err(ShellError::EmptyCommand);
    }
    let workdir = workdir(args.workdir.as_deref(), workspace)?;
    let given_timeout = args.timeout_ms;
    let detach = args.detach.unwrap_or(false);
    let unconfined = args.unconfined.unwrap_or(false) || detach;
    let run_in_background = args.run_in_background.unwrap_or(false);
    let tty = args.tty.unwrap_or(false);
    let monitor = args.monitor.unwrap_or(false);
    let mode = match (monitor, tty, run_in_background) {
        (true, false, false) => Mode::Monitor,
        (true, _, _) => return Err(ShellError::MonitorAlone),
        (false, true, run_in_background) => Mode::Terminal { run_in_background },
        (false, false, true) => Mode::Background,
        (false, false, false) => Mode::Foreground,
    };
    // A detached call is its own mode: it takes no `timeout_ms` and no
    // other background form, so each combination fails as its own case,
    // with the `monitor` pair still reading as `MonitorAlone` above.
    if detach && (run_in_background || tty || monitor) {
        return Err(ShellError::DetachAlone);
    }
    if detach && given_timeout.is_some() {
        return Err(ShellError::DetachTimeout);
    }
    if detach && args.unconfined == Some(false) {
        return Err(ShellError::DetachConfined);
    }
    if given_timeout == Some(0) {
        return Err(ShellError::TimeoutTooSmall);
    }
    let timeout_ms = if detach {
        None
    } else if mode == Mode::Monitor {
        let timeout = given_timeout.unwrap_or(DEFAULT_DEADLINE_MS);
        if timeout > max_timeout_ms {
            return Err(ShellError::DeadlineTooLong {
                max_ms: max_timeout_ms,
            });
        }
        Some(timeout)
    } else if mode.in_background() {
        // A background call with no `timeout_ms` has no timeout.
        given_timeout
    } else if let Some(given) = given_timeout {
        Some(given)
    } else if no_timeout {
        // The person's own commands run with no timeout: until they exit,
        // until `cancel` stops them, or until the session shuts down.
        None
    } else {
        Some(DEFAULT_TIMEOUT_MS)
    };
    Ok(Parsed {
        command,
        workdir,
        timeout_ms,
        mode,
        unconfined,
        detach,
    })
}

fn workdir(workdir: Option<&str>, workspace: &Path) -> Result<PathBuf, ShellError> {
    let path = match workdir {
        None => workspace.to_path_buf(),
        Some(raw) => {
            let given = Path::new(raw);
            if given.is_absolute() {
                given.to_path_buf()
            } else {
                workspace.join(given)
            }
        }
    };
    if path.is_dir() {
        Ok(path)
    } else {
        Err(ShellError::NotADirectory { path })
    }
}

/// The first part is the text before the first `;`, `&`, `|` or newline.
/// It is a bare wait when that part is `sleep` and one duration of 25 seconds
/// or more.
pub(crate) fn bare_wait(command: &str) -> bool {
    let mut words = first_part(command).split_whitespace();
    let Some(word) = words.next() else {
        return false;
    };
    let Some(duration) = words.next() else {
        return false;
    };
    if words.next().is_some() || word != "sleep" {
        return false;
    }
    duration_seconds(duration).is_some_and(|seconds| seconds >= 25.0)
}

fn first_part(command: &str) -> &str {
    let end = command.find(['\n', ';', '&', '|']).unwrap_or(command.len());
    command.get(..end).unwrap_or(command).trim()
}

fn duration_seconds(token: &str) -> Option<f64> {
    let (number, factor) = match token.chars().next_back() {
        Some('s') => (strip_last(token)?, 1.0),
        Some('m') => (strip_last(token)?, 60.0),
        Some('h') => (strip_last(token)?, 3_600.0),
        Some('d') => (strip_last(token)?, 86_400.0),
        Some(last) => {
            // A digit or a trailing dot is seconds. `inf` parses as a
            // number, so a tail that accepts it would treat `sleep inf`
            // as a bare wait.
            if !bare_tail(last) {
                return None;
            }
            (token, 1.0)
        }
        None => return None,
    };
    // A negative or non-finite parse fails `seconds >= 25` in `bare_wait`,
    // so it is not rejected again here.
    number.parse::<f64>().ok().map(|value| value * factor)
}

fn bare_tail(last: char) -> bool {
    last.is_ascii_digit() || last == '.'
}

fn strip_last(token: &str) -> Option<&str> {
    token.get(..token.len().saturating_sub(1))
}

fn shell_program() -> &'static Path {
    if Path::new("/bin/bash").is_file() {
        Path::new("/bin/bash")
    } else {
        Path::new("sh")
    }
}

/// A call whose declared effects are only reads changes nothing, so it
/// takes no protected-path transaction.
fn is_read_only(effects: &Effects) -> bool {
    !effects.declared.effects.is_empty()
        && effects
            .declared
            .effects
            .iter()
            .all(|effect| *effect == Effect::Reads)
}

/// Maps the spawn outcome like [`from_spawn`], carrying the call's
/// end-of-call protected-path report into the foreground result.
fn from_spawn_reported(
    result: Result<Finished, std::io::Error>,
    limit: Option<Limit>,
    command: &str,
    report: Option<ProtectedReport>,
) -> Output {
    match result {
        Ok(finished) => assemble_reported(limit, finished, None, Some(command), report),
        Err(error) => from_spawn(Err(error), limit, command),
    }
}

fn from_spawn(
    result: Result<Finished, std::io::Error>,
    limit: Option<Limit>,
    command: &str,
) -> Output {
    match result {
        Ok(finished) => assemble(limit, finished, None, Some(command)),
        Err(source) => {
            // A sandbox-apply marker fails the call with the sandbox cause;
            // every other spawn failure reads as a command that never
            // started.
            if let Some(apply) = source
                .get_ref()
                .and_then(|error| error.downcast_ref::<SandboxApply>())
            {
                let mut output = errored(ShellError::SandboxApply {
                    cause: apply.cause.clone(),
                });
                output.details = Some(details(command, None));
                return output;
            }
            let mut output = errored(ShellError::NotStarted { source });
            output.details = Some(details(command, None));
            output
        }
    }
}

fn details(command: &str, process: Option<&Process>) -> Value {
    let mut details = Map::new();
    details.insert("command".into(), json!(command));
    if let Some(process) = process {
        if let Some(code) = process.exit_code {
            details.insert("exit_code".into(), json!(code));
        } else if let Some(signal) = &process.signal {
            details.insert("signal".into(), json!(signal));
        }
    }
    Value::Object(details)
}

/// Assembles a foreground result with the protected-path report of its
/// end: the notice names each changed path in the result text, the
/// structured report lands in `details`, and the contract field rides for
/// the completion. Absent when no confined transaction ran.
pub(crate) fn assemble_reported(
    limit: Option<Limit>,
    finished: Finished,
    extra: Option<&str>,
    command: Option<&str>,
    report: Option<ProtectedReport>,
) -> Output {
    assemble_tailed(limit, finished, extra, command, report, None)
}

/// [`assemble_reported`] with `tail`, one line after the closing line, for
/// a whole and a spilled output alike.
pub(crate) fn assemble_tailed(
    limit: Option<Limit>,
    finished: Finished,
    extra: Option<&str>,
    command: Option<&str>,
    report: Option<ProtectedReport>,
    tail: Option<&str>,
) -> Output {
    let notice: Vec<String> = report
        .as_ref()
        .map(ProtectedReport::warning_lines)
        .unwrap_or_default();
    let extra = match (extra, notice.is_empty()) {
        (None, true) => None,
        (None, false) => Some(notice.join("\n")),
        (Some(line), true) => Some(line.to_owned()),
        (Some(line), false) => Some(format!("{line}\n{}", notice.join("\n"))),
    };
    let (mut output, pre_end, write_failure) =
        assemble_output(limit, finished, extra.as_deref(), tail);
    if let Some(write_failure) = write_failure {
        apply_write_failure(&mut output, pre_end, write_failure);
    }
    output.details = command.map(|command| details(command, output.process.as_ref()));
    if let Some(inner) = report
        .as_ref()
        .filter(|report| !report.is_empty())
        .and_then(|report| serde_json::to_value(report).ok())
        && let Some(Value::Object(map)) = output.details.as_mut()
    {
        map.insert("protected_paths".to_owned(), inner);
    }
    output.protected_paths = report.as_ref().filter(|report| !report.is_empty()).cloned();
    output
}

/// The result of a finished command: `extra`, when the job could not be
/// opened, goes before the closing line, for a whole and a spilled output
/// alike. A spilled output carries no text parts: the loop takes its text
/// from the spill alone.
pub(crate) fn assemble(
    limit: Option<Limit>,
    finished: Finished,
    extra: Option<&str>,
    command: Option<&str>,
) -> Output {
    let (mut output, pre_end, write_failure) = assemble_output(limit, finished, extra, None);
    if let Some(write_failure) = write_failure {
        apply_write_failure(&mut output, pre_end, write_failure);
    }
    output.details = command.map(|command| details(command, output.process.as_ref()));
    output
}

/// Reports a stored output write failure on a finished command's output,
/// replacing whatever end it had: the failure is the completion.
fn apply_write_failure(
    output: &mut Output,
    pre_end: ReplacedEnd,
    write_failure: output::WriteFailure,
) {
    output.error = Some(Failure::from(&ToolError::from(ShellError::OutputWrite {
        path: write_failure.path,
        replaced: pre_end,
        source: write_failure.source,
    })));
}

/// The documented end a finished command had before any stored output-write
/// failure replaced it: `completed` or `cancelled` when that was the status,
/// otherwise one of `nonzero_exit`, `signal`, `timeout`, `flooded`,
/// `indeterminate`, `output_cap`, `tool_error` or `keeper_timeout`. The cap
/// wins over every other end, then a flood, then an indeterminate stop;
/// a stop without either is its own kind; without one, a missing status
/// is `tool_error` (the command could not be reaped), a foreign signal is
/// `signal`, a nonzero exit is `nonzero_exit`, and the rest completed.
/// Label only: the exit code and signal stay in `details`. The closed set
/// crosses the crate boundary (the keeper-timeout override in `crates/main`
/// names one), so it is an enum, never a `String` or `&str`
/// (`docs/code-quality.md`, "Types").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplacedEnd {
    /// The command completed with status zero.
    Completed,
    /// The command was cancelled before it ran to an end.
    Cancelled,
    /// The command exited with a nonzero status.
    NonzeroExit,
    /// A foreign signal ended the command.
    Signal,
    /// The command ran past its timeout and was stopped.
    Timeout,
    /// A monitor's output was suppressed too long and it was stopped.
    Flooded,
    /// The command was stopped, and whether it completed is not known.
    Indeterminate,
    /// The output passed the cap and the command was stopped.
    OutputCap,
    /// The command's process could not be reaped.
    ToolError,
    /// The session stayed gone, so its keeper stopped the job.
    KeeperTimeout,
}

impl ReplacedEnd {
    /// The label the completion names: the replaced end's documented name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::NonzeroExit => "nonzero_exit",
            Self::Signal => "signal",
            Self::Timeout => "timeout",
            Self::Flooded => "flooded",
            Self::Indeterminate => "indeterminate",
            Self::OutputCap => "output_cap",
            Self::ToolError => "tool_error",
            Self::KeeperTimeout => "keeper_timeout",
        }
    }
}

pub(crate) fn pre_end_of(finished: &Finished) -> ReplacedEnd {
    if finished.capped {
        ReplacedEnd::OutputCap
    } else if finished.flooded {
        ReplacedEnd::Flooded
    } else if finished.indeterminate {
        ReplacedEnd::Indeterminate
    } else {
        match finished.stop {
            Some(StopKind::Cancel) => ReplacedEnd::Cancelled,
            Some(StopKind::Timeout) => ReplacedEnd::Timeout,
            None => match finished.status {
                None => ReplacedEnd::ToolError,
                Some(status) => {
                    let (code, signal, _) = observed(status);
                    if signal.as_ref().is_some_and(|_| !finished.sent_signal) {
                        ReplacedEnd::Signal
                    } else if code.is_some_and(|code| code != 0) {
                        ReplacedEnd::NonzeroExit
                    } else {
                        ReplacedEnd::Completed
                    }
                }
            },
        }
    }
}

fn assemble_output(
    limit: Option<Limit>,
    mut finished: Finished,
    extra: Option<&str>,
    tail: Option<&str>,
) -> (Output, ReplacedEnd, Option<output::WriteFailure>) {
    let pre_end = pre_end_of(&finished);
    let write_failure = finished.write_failure.take();
    let output = assemble_output_inner(limit, finished, extra, tail);
    (output, pre_end, write_failure)
}

fn assemble_output_inner(
    limit: Option<Limit>,
    finished: Finished,
    extra: Option<&str>,
    tail: Option<&str>,
) -> Output {
    let timed_out = finished.stop == Some(StopKind::Timeout);
    if finished.capped {
        let process = process_of(&finished, timed_out);
        let failure = Failure::from(&ToolError::from(ShellError::Capped));
        let line = failure.message.clone();
        return end(finished, extra, &line, Some(failure), process, false, tail);
    }
    if finished.indeterminate {
        let process = process_of(&finished, timed_out);
        return end(
            finished,
            extra,
            INDETERMINATE,
            Some(Failure::from(&ToolError::from(ShellError::Indeterminate))),
            process,
            false,
            tail,
        );
    }
    // A stop only happens where its deadline fired, so the stop path has
    // a `Limit` in hand; without one there is no timeout to report.
    if finished.stop == Some(StopKind::Timeout)
        && let Some(limit) = limit
    {
        let line = limit.line();
        let error = Some(Failure::from(&ToolError::from(limit.stopped())));
        let process = process_of(&finished, true);
        return end(finished, extra, &line, error, process, false, tail);
    }
    if finished.stop == Some(StopKind::Cancel) {
        let process = process_of(&finished, false);
        return end(finished, extra, CANCELLED, None, process, false, tail);
    }
    let Some(status) = finished.status else {
        return errored(ShellError::NotReaped);
    };
    let (exit_code, signal, line) = observed(status);
    let held_open = finished.held_open;
    let sent_signal = finished.sent_signal;
    let error = if let Some(name) = signal.as_ref().filter(|_| !sent_signal) {
        Some(Failure::from(&ToolError::from(ShellError::Killed {
            signal: name.clone(),
        })))
    } else {
        exit_code
            .filter(|code| *code != 0)
            .map(|code| Failure::from(&ToolError::from(ShellError::Exited { code })))
    };
    end(
        finished,
        extra,
        &line,
        error,
        Process {
            exit_code,
            signal,
            timed_out: false,
        },
        held_open,
        tail,
    )
}

/// `finished` ended with `line` as its closing line and `error`: its whole
/// output gets the line as text, its spilled output as the file's end.
/// `held_open` appends its line to a whole output only: it names bytes the
/// file does not hold. `tail`, when there is one, is the last line, after
/// the closing line.
fn end(
    finished: Finished,
    extra: Option<&str>,
    line: &str,
    error: Option<Failure>,
    process: Process,
    held_open: bool,
    tail: Option<&str>,
) -> Output {
    match finished.output {
        command::Kept::Whole(output) => {
            let mut text = text_of(&output, &closing(extra, line));
            if held_open {
                text.push_str(HELD_OPEN);
                text.push('\n');
            }
            if let Some(tail) = tail {
                text.push_str(tail);
                text.push('\n');
            }
            with_process(text, error, process)
        }
        command::Kept::Spilled(spill) => {
            let spilled = match tail {
                Some(tail) => spill.close(extra, &format!("{line}\n{tail}")),
                None => spill.close(extra, line),
            };
            Output {
                error,
                process: Some(process),
                spilled: Some(spilled),
                ..Output::default()
            }
        }
    }
}

/// The closing lines as text: `extra` before `line`.
fn closing(extra: Option<&str>, line: &str) -> String {
    match extra {
        Some(extra) => format!("{extra}\n{line}"),
        None => line.to_owned(),
    }
}

fn observed(status: ExitStatus) -> (Option<i32>, Option<String>, String) {
    if let Some(number) = status.signal() {
        let name = support::group::signal_name(number);
        let line = killed_line(&name);
        return (None, Some(name), line);
    }
    let code = status.code().unwrap_or(0);
    (Some(code), None, exit_line(code))
}

fn process_of(finished: &Finished, timed_out: bool) -> Process {
    match finished.status {
        Some(status) => {
            let (exit_code, signal, _) = observed(status);
            Process {
                exit_code,
                signal,
                timed_out,
            }
        }
        None => Process {
            exit_code: None,
            signal: None,
            timed_out,
        },
    }
}

pub(crate) fn exit_line(code: i32) -> String {
    format!("Exit code {code}.")
}

/// What a command killed by `name` says.
pub(crate) fn killed_line(name: &str) -> String {
    format!("Killed by {name}.")
}

pub(crate) fn timeout_line(timeout_ms: u64, has_pipe: bool) -> String {
    let line = format!("Timed out after {timeout_ms} ms; Fiber stopped the whole process group.");
    if has_pipe {
        format!(
            "{line} A pipeline stage that prints only when it exits (such as `| tail`) lost its output at the stop; rerun without it, or with `run_in_background`."
        )
    } else {
        line
    }
}

/// Takes the clauses telling the model to use a tool that is off out of a
/// job's receipt and of the bare-wait refusal (`docs/tools.md`, "Which tools
/// the model sees"). Only Fiber's own words change: the refusal is written
/// again from the command in `arguments`, and a receipt's clauses are on the
/// one line naming the job, never in the output it quotes. The shell's
/// definition and guidelines keep their bytes.
fn without_off_tools(output: &mut Output, arguments: &Map<String, Value>, ask: &dyn Ask) {
    let (jobs, read) = (!ask.is_off("jobs"), !ask.is_off("read"));
    if !jobs {
        without_jobs_wait(output, arguments);
    }
    let started = output.jobs.iter().find_map(|record| match record {
        JobRecord::Started(started) => Some(started.job_id.0.as_str()),
        JobRecord::DelegateStarted(_)
        | JobRecord::DelegateFinished(_)
        | JobRecord::Completed(_) => None,
    });
    let (Some(id), Some(ContentPart::Text { text })) = (started, output.content.first_mut()) else {
        return;
    };
    let Some(start) = text.find(&format!("Job {id}. Output: ")) else {
        return;
    };
    let end = text[start..].find('\n').map_or(text.len(), |at| start + at);
    // Fiber's clauses end the line, after the path, so only an ending is
    // cut: the path may hold the same words.
    let wait = " Read it with `read`; `jobs wait` waits for it.";
    let stop = format!(" Stop it with `jobs stop {id}`.");
    let endings = [
        (!jobs && !read, wait, ""),
        (!jobs, stop.as_str(), ""),
        (
            !jobs,
            " Type into it with `jobs write`; `jobs wait` waits for it.",
            "",
        ),
        (!jobs, wait, " Read it with `read`."),
        (!read, wait, " `jobs wait` waits for it."),
    ];
    let line = &text[start..end];
    let cut = endings.iter().find_map(|(off, ending, kept)| {
        let head = line.strip_suffix(ending).filter(|_| *off)?;
        Some(format!("{head}{kept}"))
    });
    if let Some(cut) = cut {
        text.replace_range(start..end, &cut);
    }
}

/// Writes a bare-wait refusal again without its `jobs wait` clause.
fn without_jobs_wait(output: &mut Output, arguments: &Map<String, Value>) {
    let (Some(error), Some(Value::String(command))) =
        (output.error.as_mut(), arguments.get("command"))
    else {
        return;
    };
    if error.message != bare_wait_message(command, true) {
        return;
    }
    error.message = bare_wait_message(command, false);
    if let Some(ContentPart::Text { text }) = output.content.first_mut() {
        *text = format!("{}\n", error.message);
    }
}

/// What a moved job's receipt and kill notice add when the job kept its
/// timeout: how to keep a long-running process instead (`docs/tools.md`,
/// "Moving to the background").
pub(crate) const MOVED_JOB_HINT: &str = "To keep a long-running process such as a server, start it with `run_in_background` and no timeout, or with `detach`.";

/// What a monitor stopped at its deadline says (`docs/tools.md`,
/// "Background jobs").
pub(crate) fn deadline_line(timeout_ms: u64) -> String {
    format!(
        "The monitor's deadline of {timeout_ms} ms passed; start it again if you still need it."
    )
}

fn text_of(output: &[u8], line: &str) -> String {
    let mut text = String::from_utf8_lossy(output).into_owned();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(line);
    text.push('\n');
    text
}

fn with_process(text: String, error: Option<Failure>, process: Process) -> Output {
    Output {
        content: vec![ContentPart::Text { text }],
        error,
        process: Some(process),
        ..Output::default()
    }
}

#[cfg(test)]
#[path = "shell_tests.rs"]
mod tests;
