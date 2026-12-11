//! What the kernel says about a process: peak RSS and context switches
//! from `/proc/<pid>/status` and `/proc/<pid>/task/*/status`, and the
//! connected Unix sockets from `/proc/net/unix` (`docs/performance.md`,
//! "Measuring"). The parsers take text and run on every platform; only the
//! reads need Linux.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::{Value, json};

/// One thread's context switch counters, its name when it could be read,
/// and its state: `S` while it sleeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) voluntary: u64,
    pub(crate) involuntary: u64,
    pub(crate) name: Option<String>,
    pub(crate) state: char,
}

/// The number at the start of `name`'s value in kernel text. A missing
/// field is an error, never 0: a zero would pass an exact budget.
fn field(text: &str, name: &str) -> Result<u64, String> {
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
        .ok_or_else(|| format!("the text has no {name} field"))?;
    let number = line.split_whitespace().next().unwrap_or_default();
    number
        .parse()
        .map_err(|err| format!("{name} is not a number ({number:?}): {err}"))
}

/// `VmHWM`, the kernel's peak resident set size, in KiB.
pub(crate) fn vm_hwm_kib(status: &str) -> Result<u64, String> {
    field(status, "VmHWM")
}

/// `RssAnon` and `RssFile`, the anonymous and file-backed parts of the
/// resident set, in KiB. A status without them is an error, never 0: a
/// zero would invent a diagnostic.
pub(crate) fn rss_split_kib(status: &str) -> Result<(u64, u64), String> {
    Ok((field(status, "RssAnon")?, field(status, "RssFile")?))
}

/// `Private_Dirty`, the private dirty pages in `/proc/<pid>/smaps_rollup`, in KiB.
pub(crate) fn private_dirty_kib(smaps_rollup: &str) -> Result<u64, String> {
    field(smaps_rollup, "Private_Dirty")
}

/// The first character of the `State:` value, `S` in `S (sleeping)`. A
/// missing or empty value is an error, never a default.
fn state(status: &str) -> Result<char, String> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("State:"))
        .and_then(|value| value.trim_start().chars().next())
        .ok_or_else(|| "the status has no State value".to_owned())
}

/// A thread's voluntary and involuntary context switch counts and state.
pub(crate) fn switches(status: &str) -> Result<Counts, String> {
    Ok(Counts {
        voluntary: field(status, "voluntary_ctxt_switches")?,
        involuntary: field(status, "nonvoluntary_ctxt_switches")?,
        name: None,
        state: state(status)?,
    })
}

/// Every thread that has not settled between two readings, in tid order:
/// one awake in `second`, one whose counters moved, and one present in only
/// one reading. Empty when every thread sleeps and none switched between
/// them.
pub(crate) fn unsettled(
    first: &BTreeMap<u32, Counts>,
    second: &BTreeMap<u32, Counts>,
) -> Vec<String> {
    let tids: std::collections::BTreeSet<&u32> = first.keys().chain(second.keys()).collect();
    tids.into_iter()
        .filter_map(|tid| match (first.get(tid), second.get(tid)) {
            (Some(_), None) => Some(format!("{tid} exited")),
            (None, Some(_)) => Some(format!("{tid} started")),
            (Some(start), Some(end)) => {
                let who = match end.name.as_ref().or(start.name.as_ref()) {
                    Some(name) => format!("{tid} ({name})"),
                    None => tid.to_string(),
                };
                if end.state != 'S' {
                    Some(format!("{who} is {}", end.state))
                } else if (start.voluntary, start.involuntary) != (end.voluntary, end.involuntary) {
                    Some(format!("{who} switched"))
                } else {
                    None
                }
            }
            (None, None) => None,
        })
        .collect()
}

/// A thread's name from its `comm` text: the one line, without its newline.
pub(crate) fn comm(text: &str) -> Result<String, String> {
    let name = text.strip_suffix('\n').unwrap_or(text);
    if name.is_empty() || name.contains('\n') {
        return Err(format!("comm is not one name: {text:?}"));
    }
    Ok(name.to_owned())
}

/// The switches each thread made between `before` and `after`, one
/// `{"tid", "voluntary", "involuntary"}` entry per thread present in both,
/// with `"name"` when the thread's name was read.
/// A thread present in only one, or a counter that went backwards, cannot
/// be compared: it is noted in `notes` as a self-check failure.
pub(crate) fn idle_switches(
    before: &BTreeMap<u32, Counts>,
    after: &BTreeMap<u32, Counts>,
    notes: &mut Vec<String>,
) -> Vec<Value> {
    let mut deltas = Vec::new();
    for (tid, start) in before {
        let Some(end) = after.get(tid) else {
            let name = start.name.as_deref().unwrap_or("name unavailable");
            notes.push(format!(
                "thread {tid} ({name}) exited during the idle window"
            ));
            continue;
        };
        match (
            end.voluntary.checked_sub(start.voluntary),
            end.involuntary.checked_sub(start.involuntary),
        ) {
            (Some(voluntary), Some(involuntary)) => {
                let mut delta = serde_json::Map::new();
                delta.insert("tid".to_owned(), json!(tid));
                delta.insert("voluntary".to_owned(), json!(voluntary));
                delta.insert("involuntary".to_owned(), json!(involuntary));
                if let Some(name) = end.name.as_ref().or(start.name.as_ref()) {
                    delta.insert("name".to_owned(), json!(name));
                }
                deltas.push(Value::Object(delta));
            }
            _ => notes.push(format!("thread {tid}'s switch counters went backwards")),
        }
    }
    for tid in after.keys().filter(|tid| !before.contains_key(tid)) {
        notes.push(format!("thread {tid} started during the idle window"));
    }
    deltas
}

/// Whether a snapshot contains a thread with `name`.
pub(crate) fn has_thread_named(threads: &BTreeMap<u32, Counts>, name: &str) -> bool {
    threads
        .values()
        .any(|counts| counts.name.as_deref() == Some(name))
}

/// Whether `/proc/net/unix` text holds a connected socket (state `03`)
/// bound to `socket`: the server side of a connection the listener at
/// `socket` accepted carries its path.
pub(crate) fn hub_connected(net_unix: &str, socket: &Path) -> bool {
    let Some(socket) = socket.to_str() else {
        return false;
    };
    net_unix.lines().skip(1).any(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        fields.get(5) == Some(&"03") && fields.get(7..).is_some_and(|path| path.join(" ") == socket)
    })
}

fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|err| format!("reading {}: {err}", path.display()))
}

/// `pid`'s private dirty pages in KiB.
pub(crate) fn process_private_dirty_kib(pid: u32) -> Result<u64, String> {
    private_dirty_kib(&read(
        &Path::new("/proc")
            .join(pid.to_string())
            .join("smaps_rollup"),
    )?)
}

/// `pid`'s peak RSS in KiB.
pub(crate) fn peak_rss_kib(pid: u32) -> Result<u64, String> {
    vm_hwm_kib(&read(
        &Path::new("/proc").join(pid.to_string()).join("status"),
    )?)
}

/// Ticks per second in `/proc/<pid>/stat` CPU fields: Linux counts user
/// and system time at 100 Hz on every architecture, and the harness runs
/// on Linux alone (the `bench` usage in `main.rs`).
pub(crate) const USER_HZ: u64 = 100;

/// The CPU tick fields of a `/proc/<pid>/stat` line: the user and system
/// time of the process and of its waited-for children, in ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CpuTicks {
    pub(crate) utime: u64,
    pub(crate) stime: u64,
    pub(crate) cutime: u64,
    pub(crate) cstime: u64,
}

impl CpuTicks {
    /// Every tick the four fields hold, saturating: a difference of two
    /// readings is the CPU the process tree spent in the window.
    pub(crate) fn total(self) -> u64 {
        self.utime
            .saturating_add(self.stime)
            .saturating_add(self.cutime)
            .saturating_add(self.cstime)
    }
}

/// The CPU ticks a `CpuTicks` total holds, in whole milliseconds, through
/// [`USER_HZ`].
pub(crate) fn ticks_ms(total: u64) -> u64 {
    total.saturating_mul(1000).saturating_div(USER_HZ)
}

/// The CPU tick fields in `stat`'s text: fields 14 through 17 past the
/// command name, which stays parenthesized and may itself hold spaces and
/// parentheses, so the fields start past its last `)`. A line without
/// one, with fewer fields, or with a non-number where a tick belongs is
/// an error naming the shape, never a zero: a zero would pass a CPU
/// comparison.
pub(crate) fn cpu_stat_ticks(stat: &str) -> Result<CpuTicks, String> {
    let shape = || format!("the stat line has no CPU tick fields: {stat:?}");
    let after = stat
        .rfind(')')
        .and_then(|end| stat.get(end + 1..))
        .ok_or_else(shape)?;
    // Fields 3 through 13 are the state through the children's major
    // faults; skipping those eleven leaves the 14th field, the user
    // time, at the head, with the system and children's times behind it.
    let mut ticks = after.split_whitespace().skip(11);
    let mut tick = || ticks.next().ok_or_else(shape)?.parse().map_err(|_| shape());
    let first: u64 = tick()?;
    Ok(CpuTicks {
        utime: first,
        stime: tick()?,
        cutime: tick()?,
        cstime: tick()?,
    })
}

/// `pid`'s CPU ticks: its user and system time and its waited-for
/// children's, from one read of its stat file.
pub(crate) fn cpu_ticks(pid: u32) -> Result<CpuTicks, String> {
    let path = Path::new("/proc").join(pid.to_string()).join("stat");
    let stat = read(&path)?;
    cpu_stat_ticks(&stat)
}

/// `RssAnon` and `RssFile` in KiB, or why the status does not report them.
type RssSplit = Result<(u64, u64), String>;

/// `pid`'s peak RSS in KiB and its anon/file split, from one read of its
/// status, so the peak and the split describe the same moment. A missing
/// split is carried, never fatal: a diagnostic must not fail a run.
pub(crate) fn rss_kib(pid: u32) -> Result<(u64, RssSplit), String> {
    let status = read(&Path::new("/proc").join(pid.to_string()).join("status"))?;
    Ok((vm_hwm_kib(&status)?, rss_split_kib(&status)))
}

/// Every thread of `pid` and its switch counters and name, by thread id. A
/// name that cannot be read is left out, and a thread whose status vanished
/// after the directory scan is omitted. A malformed status fails the whole
/// call; an error is returned if no thread survives with a readable, parseable
/// status.
pub(crate) fn threads(pid: u32) -> Result<BTreeMap<u32, Counts>, String> {
    let dir = Path::new("/proc").join(pid.to_string()).join("task");
    threads_in(&dir)
}

fn thread_vanished(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound
        || error.raw_os_error() == Some(rustix::io::Errno::SRCH.raw_os_error())
}

fn threads_in(dir: &Path) -> Result<BTreeMap<u32, Counts>, String> {
    threads_in_with(dir, |path| fs::read_to_string(path))
}

fn threads_in_with(
    dir: &Path,
    mut read_status: impl FnMut(&Path) -> std::io::Result<String>,
) -> Result<BTreeMap<u32, Counts>, String> {
    let entries = fs::read_dir(dir).map_err(|err| format!("reading {}: {err}", dir.display()))?;
    let mut threads = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|err| format!("reading {}: {err}", dir.display()))?;
        let name = entry.file_name();
        let Some(tid) = name.to_str().and_then(|name| name.parse().ok()) else {
            continue;
        };
        let status_path = entry.path().join("status");
        let status = match read_status(&status_path) {
            Ok(status) => status,
            // The thread may exit after read_dir lists its TID.
            Err(err) if thread_vanished(&err) => continue,
            Err(err) => return Err(format!("reading {}: {err}", status_path.display())),
        };
        let mut counts = switches(&status)?;
        counts.name = read(&entry.path().join("comm"))
            .and_then(|text| comm(&text))
            .ok();
        threads.insert(tid, counts);
    }
    if threads.is_empty() {
        return Err(format!("no readable thread statuses in {}", dir.display()));
    }
    Ok(threads)
}

/// The current `/proc/net/unix`.
pub(crate) fn net_unix() -> Result<String, String> {
    read(Path::new("/proc/net/unix"))
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;
