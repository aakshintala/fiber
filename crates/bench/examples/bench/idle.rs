//! The idle and startup workloads: an idle headless session (peak RSS,
//! context switches, threads with no client and with one), an idle
//! terminal (peak RSS, context switches), session start and the terminal's
//! first frame (`docs/performance.md`, "Budgets").

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use contract::clock::Clock;
use serde_json::{Value, json};

use crate::busy::{self, expect};
use crate::home::Home;
use crate::linux::{self, Counts};
use crate::pty::Terminal;
use crate::resume::{self, Fixture};
use crate::run::{self, Client, Session};

/// How long `fiber` may take to reach a readiness signal: a stdout line,
/// the first frame, a socket line.
const READY: Duration = Duration::from_secs(30);

/// The home prompt the first frame waits for, once the first-run offer
/// is gone.
const FIRST_FRAME_READY: &str = "\u{203a}";
/// The session line the idle terminal waits for, once the first-run
/// offer is gone.
const IDLE_READY: &str = "0 live";

/// How long the hub may take to remove its socket after the terminal exits:
/// it idles out a second after its last client leaves.
const HUB_EXIT: Duration = Duration::from_secs(10);

/// What every workload runs with.
pub(crate) struct Ctx<'a> {
    pub(crate) home: &'a Home,
    pub(crate) clock: &'a dyn Clock,
    pub(crate) idle: Duration,
    pub(crate) path: Option<OsString>,
    /// Timed samples a sampled workload takes per fixture: its run count from `selected`.
    pub(crate) runs: u32,
    /// The `paging` jig, when the harness was given one.
    pub(crate) paging: Option<&'a Path>,
}

/// One run's samples, by metric id.
pub(crate) type Samples = Vec<(&'static str, Value)>;

/// A workload: its name, whether it measures a timing budget (the only
/// workloads the base binary runs), and one run, which notes self-check
/// failures and errs when it cannot finish.
pub(crate) struct Workload {
    pub(crate) name: &'static str,
    pub(crate) timing: bool,
    pub(crate) run: fn(&Ctx<'_>, &mut Vec<String>) -> Result<Samples, String>,
}

pub(crate) const WORKLOADS: [Workload; 4] = [
    Workload {
        name: "session start",
        timing: true,
        run: session_start,
    },
    Workload {
        name: "terminal first frame",
        timing: true,
        run: terminal_first_frame,
    },
    Workload {
        name: "session idle",
        timing: false,
        run: session_idle,
    },
    Workload {
        name: "terminal idle",
        timing: false,
        run: terminal_idle,
    },
];

pub(crate) fn ms(clock: &dyn Clock, since: Instant) -> Value {
    json!(clock.now().saturating_duration_since(since).as_secs_f64() * 1000.0)
}
fn start_session(ctx: &Ctx<'_>) -> Result<(Session, String), String> {
    let id = support::mint("s_");
    let workspace = ctx.home.workspace();
    let mut command = run::command(
        ctx.home.fiber(),
        ctx.home.root(),
        &ctx.home.home(),
        ctx.path.as_deref(),
    );
    command
        .arg("session")
        .arg("--id")
        .arg(&id)
        .arg("--workspace")
        .arg(&workspace);
    Ok((Session::spawn(&mut command, ctx.clock)?, id))
}

/// From just before the spawn to the first complete stdout line, which
/// must be `session_started`.
fn session_start(ctx: &Ctx<'_>, _notes: &mut Vec<String>) -> Result<Samples, String> {
    let (session, _) = start_session(ctx)?;
    let started = session.proc.spawned;
    let first = session.line(ctx.clock, started + READY, "the first stdout line");
    let took = ms(ctx.clock, started);
    let stopped = session.proc.stop(ctx.clock);
    let first = first?;
    if first.get("kind") != Some(&json!("session_started")) {
        return Err(format!(
            "the first stdout line is not session_started: {first}"
        ));
    }
    stopped?;
    Ok(vec![("session_start_ms", took)])
}

/// The window starts once the session's startup has finished: the first
/// `session_status` after `extensions_loaded` is on stdout
/// ([`run::Startup`]). Threads are counted at its end with no client, then
/// again once one `full` client's writer has sent `session_status` with
/// `clients` 1: the subscribe acknowledgement is written before the writer
/// starts, so it is not that signal.
fn session_idle(ctx: &Ctx<'_>, notes: &mut Vec<String>) -> Result<Samples, String> {
    let (session, id) = start_session(ctx)?;
    let measured = measure_session(ctx, &session, &id, notes);
    let stopped = session.proc.stop(ctx.clock);
    let samples = measured?;
    stopped?;
    Ok(samples)
}

fn after_status_git_exit<T>(
    clock: &dyn Clock,
    mut read: impl FnMut() -> Result<BTreeMap<u32, Counts>, String>,
    notes: &mut Vec<String>,
    open_window: impl FnOnce(&mut Vec<String>) -> Result<T, String>,
) -> Result<T, String> {
    run::poll(clock, READY, "status-git thread to exit", || {
        read().map(|threads| !linux::has_thread_named(&threads, "status-git"))
    })
    .inspect_err(|error| notes.push(error.clone()))?;
    open_window(notes)
}

fn measure_session(
    ctx: &Ctx<'_>,
    session: &Session,
    id: &str,
    notes: &mut Vec<String>,
) -> Result<Samples, String> {
    let pid = session.proc.pid();
    session.wait_started(ctx.clock, ctx.clock.now() + READY)?;
    run::poll(
        ctx.clock,
        READY,
        "models.dev refresh thread to exit",
        || linux::threads(pid).map(|threads| !linux::has_thread_named(&threads, "models.dev")),
    )
    .inspect_err(|error| {
        notes.push(error.clone());
    })?;
    run::poll(
        ctx.clock,
        READY,
        "workspace-identity thread to exit",
        || linux::threads(pid).map(|threads| !linux::has_thread_named(&threads, "fiber-workspace")),
    )
    .inspect_err(|error| {
        notes.push(error.clone());
    })?;
    let (switches, rss, split, idle_threads) = after_status_git_exit(
        ctx.clock,
        || linux::threads(pid),
        notes,
        |notes| idle_window(ctx, pid, notes),
    )?;
    let mut client = Client::connect(&ctx.home.socket(id))?;
    client.send(r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#)?;
    let until = ctx.clock.now() + READY;
    let what = "session_status with clients 1";
    loop {
        let line = client.line(ctx.clock, until, what)?;
        if line.get("kind") == Some(&json!("session_status"))
            && line.pointer("/payload/clients") == Some(&json!(1))
        {
            break;
        }
    }
    let attached_threads = linux::threads(pid)?.len();
    drop(client);
    let mut samples = vec![
        ("session_idle_rss_kib", json!(rss)),
        ("session_idle_switches", json!(switches)),
        (
            "session_threads",
            json!([
                {"clients": 0, "threads": idle_threads},
                {"clients": 1, "threads": attached_threads},
            ]),
        ),
    ];
    // The split is diagnostic: it is omitted when the kernel does not
    // report it, and the peak still stands.
    if let Some((anon, file)) = split {
        samples.push(("session_idle_rss_anon_kib", json!(anon)));
        samples.push(("session_idle_rss_file_kib", json!(file)));
    }
    Ok(samples)
}

/// Reads every thread until two readings one [`run::PROBE`] apart find
/// every thread asleep and no counter moved, and returns the second. Errs
/// on a failed read, and once `within` has passed, naming the threads the
/// last two readings found unsettled.
pub(crate) fn settle(
    clock: &dyn Clock,
    within: Duration,
    mut read: impl FnMut() -> Result<BTreeMap<u32, Counts>, String>,
) -> Result<BTreeMap<u32, Counts>, String> {
    let until = clock.now() + within;
    let mut previous = read()?;
    let mut unsettled = vec!["no second reading".to_owned()];
    loop {
        if clock.now() >= until {
            return Err(format!(
                "the threads did not settle within {} ms: {}",
                within.as_millis(),
                unsettled.join(", ")
            ));
        }
        clock.sleep(run::PROBE);
        let next = read()?;
        unsettled = linux::unsettled(&previous, &next);
        if unsettled.is_empty() {
            // Both readings must find every thread asleep: compared with
            // itself, a reading names only its awake threads.
            unsettled = linux::unsettled(&previous, &previous);
        }
        if unsettled.is_empty() {
            return Ok(next);
        }
        previous = next;
    }
}

/// What `idle_window` measures: the per-thread switch deltas, the peak
/// RSS, the anon/file split when the kernel reports it, and the thread
/// count at the end.
type IdleWindow = (Vec<Value>, u64, Option<(u64, u64)>, usize);

/// Reads every thread's switch counters once they settle ([`settle`]),
/// waits the idle window touching nothing, reads them again, then reads the
/// peak RSS and its anon/file split from one status read. Returns the
/// per-thread deltas, the peak RSS, the split when the kernel reports it
/// (`None` when it does not: a diagnostic never fails a run, and a note
/// would count as a failure) and the thread count at the end.
fn idle_window(ctx: &Ctx<'_>, pid: u32, notes: &mut Vec<String>) -> Result<IdleWindow, String> {
    let before = settle(ctx.clock, READY, || linux::threads(pid))?;
    ctx.clock.sleep(ctx.idle);
    let after = linux::threads(pid)?;
    let (rss, split) = linux::rss_kib(pid)?;
    let split = split.ok();
    Ok((
        linux::idle_switches(&before, &after, notes),
        rss,
        split,
        after.len(),
    ))
}

/// Waits until the terminal holds a connection to the hub. The terminal
/// draws nothing new when the hub connects, so the signal is the kernel's:
/// a connected socket carrying the hub socket's path.
fn hub_connected(ctx: &Ctx<'_>) -> Result<(), String> {
    let socket = ctx.home.hub_socket();
    run::poll(
        ctx.clock,
        READY,
        "the terminal to connect to the hub",
        || Ok(linux::hub_connected(&linux::net_unix()?, &socket)),
    )
}

/// Whether quitting the terminal waits for the hub to idle out: sampled
/// workloads keep their own hub across samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HubExit {
    /// Waits for the hub to idle out and remove its socket.
    Wait,
    /// Leaves the hub running.
    Keep,
}

/// Quits the terminal with two Ctrl-C, then waits for the hub to idle out
/// and remove its socket; a hub that does not is killed and noted.
/// [`HubExit::Keep`] skips the wait: the workload stops its own hub.
pub(crate) fn quit(
    ctx: &Ctx<'_>,
    mut terminal: Terminal,
    notes: &mut Vec<String>,
    exit: HubExit,
) -> Result<(), String> {
    let typed = terminal.write(b"\x03\x03");
    let mut proc = terminal.proc;
    if typed.is_err() || !proc.exits(ctx.clock, READY)? {
        notes.push("the terminal did not quit on two Ctrl-C".to_owned());
    }
    proc.stop(ctx.clock)?;
    if exit == HubExit::Keep {
        return Ok(());
    }
    let socket = ctx.home.hub_socket();
    let gone = run::poll(ctx.clock, HUB_EXIT, "the hub to exit", || {
        Ok(!socket.exists())
    });
    if gone.is_err() {
        let pattern = ctx.home.fiber().to_string_lossy().into_owned();
        fakes::kill_matching(&pattern, fakes::MUST_SUCCEED_WITHIN / 2)
            .map_err(|err| format!("killing the hub: {err}"))?;
        notes.push("hub did not exit".to_owned());
    }
    Ok(())
}

/// From just before the spawn to the pty output first holding the home
/// prompt: the first-run offer opens over it in a fresh bench home, so
/// the scenario dismisses the offer first, the way a person does.
fn terminal_first_frame(ctx: &Ctx<'_>, notes: &mut Vec<String>) -> Result<Samples, String> {
    let mut terminal = Terminal::spawn(ctx.home, &[], ctx.path.as_deref(), ctx.clock)?;
    let started = terminal.proc.spawned;
    let dismissed = terminal.dismiss_first_run_offer(ctx.clock, started + READY);
    let framed =
        dismissed.and_then(|()| terminal.wait_for(ctx.clock, started + READY, FIRST_FRAME_READY));
    let took = ms(ctx.clock, started);
    // The hub is up before the quit, so it idles out rather than starting
    // after the terminal has gone.
    let connected = framed.and_then(|()| hub_connected(ctx));
    let quit = quit(ctx, terminal, notes, HubExit::Wait);
    connected?;
    quit?;
    Ok(vec![("terminal_first_frame_ms", took)])
}

/// The session `terminal_idle` closes before it starts the terminal: one
/// short turn, so the session is prompted and its close appends its
/// `recent.jsonl` row.
const SEED: Fixture = Fixture {
    metric: "terminal_idle_seed",
    turns: 1,
    reply_bytes: 64,
    compactions: 0,
};

/// Runs and closes one prompted session in `home`, checking that its
/// `recent.jsonl` row was written and its session socket was removed.
fn seed(ctx: &Ctx<'_>, home: &Home, notes: &mut Vec<String>) -> Result<(), String> {
    let id = support::mint("s_");
    resume::generate(ctx, home, &SEED, &id, notes)?;
    // The script ends with the reply to a resumed run's prompt, which the
    // seed never sends.
    expect(
        notes,
        "seed model requests",
        home.server().requests().len(),
        SEED.script().len() - 1,
    );
    let path = home.home().join("recent.jsonl");
    let recent =
        fs::read_to_string(&path).map_err(|err| format!("reading {}: {err}", path.display()))?;
    let run = home.home().join("run");
    let entries = match fs::read_dir(&run) {
        Ok(entries) => entries
            .map(|entry| {
                entry
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .map_err(|err| format!("reading {}: {err}", run.display()))
            })
            .collect::<Result<Vec<_>, _>>()?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(format!("reading {}: {err}", run.display())),
    };
    if let Some(session) = entries.iter().find(|entry| entry.starts_with("s_")) {
        return Err(format!("run/ still holds session {session}"));
    }
    let has_recent_row = recent
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .any(|row| row.get("session_id") == Some(&json!(id)));
    if !has_recent_row {
        return Err(format!("the seeded session {id} left no recent.jsonl row"));
    }
    Ok(())
}

/// The window starts once home draws the seeded session's project header,
/// which only the answer to its last startup command draws, and two
/// readings in a row find every thread asleep with no counter moved.
fn terminal_idle(ctx: &Ctx<'_>, notes: &mut Vec<String>) -> Result<Samples, String> {
    let home = ctx.home.child(SEED.script())?;
    busy::in_home(home, |home| {
        let ctx = Ctx {
            home,
            clock: ctx.clock,
            idle: ctx.idle,
            path: ctx.path.clone(),
            runs: ctx.runs,
            paging: ctx.paging,
        };
        seed(&ctx, home, notes)?;
        let mut terminal = Terminal::spawn(home, &[], ctx.path.as_deref(), ctx.clock)?;
        // The seeded home holds no receipts, so the first-run offer
        // opens over the session line the idle wait looks for:
        // dismiss it first, the way a person does.
        let pid = terminal.proc.pid();
        let measured = terminal
            .dismiss_first_run_offer(ctx.clock, ctx.clock.now() + READY)
            .and_then(|()| terminal.wait_for(ctx.clock, ctx.clock.now() + READY, IDLE_READY))
            .and_then(|()| idle_window(&ctx, pid, notes));
        let quit = quit(&ctx, terminal, notes, HubExit::Wait);
        let (switches, rss, split, _) = measured?;
        quit?;
        let mut samples = vec![
            ("terminal_idle_rss_kib", json!(rss)),
            ("terminal_idle_switches", json!(switches)),
        ];
        // The split is diagnostic: it is omitted when the kernel does not
        // report it, and the peak still stands.
        if let Some((anon, file)) = split {
            samples.push(("terminal_idle_rss_anon_kib", json!(anon)));
            samples.push(("terminal_idle_rss_file_kib", json!(file)));
        }
        Ok(samples)
    })
}

#[cfg(test)]
#[path = "idle_tests.rs"]
mod tests;
