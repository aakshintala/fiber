//! What a failing `stopped_terminal` test prints: every hub of the test's
//! home with the client that started it, and what each terminal received
//! from `fiber stop` onwards. It reads only what the run left behind, and
//! only once the test is already failing.

use std::cell::{Cell, RefCell};
use std::fmt::Write as _;
use std::fs;
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::{Duration, UNIX_EPOCH};

use contract::clock::Clock;
use serde_json::{Value, json};

use crate::support::pty::{Run, hub_pids, list_processes};
use crate::support::{Deadline, Setup, SystemClock, write_json};

/// Bounds each process listing: the test's own deadline may be spent.
const LISTING: Duration = Duration::from_secs(10);

/// Records the clients a test runs, and prints the report once when the
/// test panics. A [`Report::guard`] declared after the terminals prints it
/// while they still run; the report's own drop covers a panic before that.
pub(super) struct Report<'a> {
    setup: &'a Setup,
    clients: RefCell<Vec<(u32, String)>>,
    stops: RefCell<Vec<u64>>,
    screens: RefCell<Vec<(String, Screen)>>,
    printed: Cell<bool>,
}

/// Reads one terminal's last screen.
type Screen = Box<dyn Fn() -> String>;

/// Prints the report if dropped by a panic.
pub(super) struct Guard<'r, 'a>(&'r Report<'a>);

impl Drop for Guard<'_, '_> {
    fn drop(&mut self) {
        self.0.print_if_panicking();
    }
}

fn now_ms() -> u64 {
    SystemClock
        .wall()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(0))
}

/// Sets `diagnostics.level` to `debug` in the home's config, so the hub
/// records its parent and the terminal what it receives.
pub(super) fn record_diagnostics(setup: &Setup) {
    let path = setup.home().join("config.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    config["diagnostics"] = json!({"level": "debug"});
    write_json(&path, &config);
}

impl<'a> Report<'a> {
    pub(super) fn new(setup: &'a Setup) -> Self {
        Self {
            setup,
            clients: RefCell::default(),
            stops: RefCell::default(),
            screens: RefCell::default(),
            printed: Cell::new(false),
        }
    }

    pub(super) fn guard(&self) -> Guard<'_, 'a> {
        Guard(self)
    }

    /// A process of the test's that may start a hub.
    pub(super) fn client(&self, pid: u32, name: &str) {
        self.clients.borrow_mut().push((pid, name.to_owned()));
    }

    /// A terminal: a client whose last screen the report shows.
    pub(super) fn terminal(&self, run: &Run, name: &str) {
        self.client(run.id(), name);
        self.screens
            .borrow_mut()
            .push((name.to_owned(), run.screen_watch()));
    }

    /// Marks the moment `fiber stop` is about to run.
    pub(super) fn stopping(&self) {
        self.stops.borrow_mut().push(now_ms());
    }

    fn name_of(&self, pid: u64) -> String {
        self.clients
            .borrow()
            .iter()
            .find(|(client, _)| u64::from(*client) == pid)
            .map_or_else(
                || "not a client this test ran".to_owned(),
                |(_, name)| name.clone(),
            )
    }

    /// `ts` in milliseconds relative to each `fiber stop`.
    fn relative(&self, ts: u64) -> String {
        let stops = self.stops.borrow();
        if stops.is_empty() {
            return format!("at {ts} (no fiber stop ran)");
        }
        stops
            .iter()
            .enumerate()
            .map(|(at, stop)| {
                let delta = i128::from(ts) - i128::from(*stop);
                format!("{delta:+} ms from stop {}", at + 1)
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn text(&self) -> String {
        let mut out = String::from("=== stopped_terminal failure report ===\n");
        for (pid, name) in self.clients.borrow().iter() {
            writeln!(out, "client pid {pid}: {name}").unwrap_or(());
        }
        let hub_log = self.setup.hub_log();
        out.push_str("--- hubs that recorded their start ---\n");
        for line in parsed(&hub_log) {
            if line["code"] != "hub_process" {
                continue;
            }
            let parent = line["data"]["parent_pid"].as_u64().unwrap_or(0);
            writeln!(
                out,
                "hub pid {} parent pid {parent} ({}), started {}",
                line["data"]["pid"],
                self.name_of(parent),
                self.relative(line["ts"].as_u64().unwrap_or(0)),
            )
            .unwrap_or(());
        }
        let reachable = UnixStream::connect(self.setup.hub_socket()).is_ok();
        writeln!(
            out,
            "--- hubs running now (socket reachable: {reachable}) ---"
        )
        .unwrap_or(());
        let home = self.setup.home().to_string_lossy().into_owned();
        for pid in hub_pids(&list_processes(LISTING), &home) {
            let row = process_row(pid);
            let parent = row
                .split_whitespace()
                .nth(1)
                .and_then(|word| word.parse::<u32>().ok());
            writeln!(out, "pid ppid elapsed command: {row}").unwrap_or(());
            if let Some(parent) = parent {
                writeln!(
                    out,
                    "  parent now ({}): {}",
                    self.name_of(u64::from(parent)),
                    process_row(parent)
                )
                .unwrap_or(());
            }
        }
        out.push_str("--- hub.log ---\n");
        out.push_str(&hub_log);
        self.terminal_logs(&mut out);
        for (name, screen) in self.screens.borrow().iter() {
            writeln!(out, "--- last screen of {name} ---\n{}", screen()).unwrap_or(());
        }
        out.push_str("=== end of report ===");
        out
    }

    /// Each terminal's connection changes, and the lines it received from
    /// the first `fiber stop` onwards.
    fn terminal_logs(&self, out: &mut String) {
        let first_stop = self.stops.borrow().first().copied().unwrap_or(0);
        for (pid, name) in self.clients.borrow().iter() {
            let path = self
                .setup
                .home()
                .join("logs")
                .join(format!("tui-{pid}.log"));
            let Ok(log) = fs::read_to_string(path) else {
                continue;
            };
            writeln!(out, "--- what {name} (pid {pid}) received ---").unwrap_or(());
            for line in parsed(&log) {
                let code = line["code"].as_str().unwrap_or_default();
                let ts = line["ts"].as_u64().unwrap_or(0);
                let connection = matches!(
                    code,
                    "hub_connected" | "hub_connect_failed" | "hub_disconnected"
                );
                if connection || (code == "hub_line_received" && ts >= first_stop) {
                    writeln!(out, "{} {code} {}", self.relative(ts), line["data"]).unwrap_or(());
                }
            }
        }
    }
}

fn parsed(log: &str) -> impl Iterator<Item = Value> + '_ {
    log.lines()
        .filter_map(|line| serde_json::from_str(line).ok())
}

/// `ps`'s row for `pid`, or why there is none.
fn process_row(pid: u32) -> String {
    let mut command = Command::new("ps");
    command
        .args(["-o", "pid=,ppid=,etime=,command=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    match fakes::within(
        "ps for one process",
        Deadline::after(Duration::from_secs(10)),
        move || command.output(),
    ) {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        }
        Ok(_) => format!("{pid} is gone"),
        Err(error) => format!("ps failed: {error}"),
    }
}

impl Drop for Report<'_> {
    fn drop(&mut self) {
        self.print_if_panicking();
    }
}

impl Report<'_> {
    #[allow(
        clippy::print_stderr,
        reason = "the report must reach the failing test's output during unwinding"
    )]
    fn print_if_panicking(&self) {
        if !std::thread::panicking() || self.printed.replace(true) {
            return;
        }
        // A second panic here would abort and lose the test's own.
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.text())) {
            Ok(report) => eprintln!("{report}"),
            Err(_) => eprintln!("the stopped_terminal failure report could not be built"),
        }
    }
}
