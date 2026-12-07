//! The streaming workload (`docs/performance.md`, "Measuring"): one
//! controlled long reply streaming through the current renderer, with the
//! terminal's CPU, its window, and its pty bytes. The fake provider serves
//! 50 text deltas of 2,048 bytes through the pacing relay
//! (`home.rs`, `child_paced`), about 5,000 body bytes per second, while a
//! terminal attached with `fiber resume` on a 160 by 48 pty renders them
//! live. Each run records the resume process's CPU ticks from its tick
//! reading past the first-run offer through the reply's tail plus its
//! settle, the tick window in milliseconds, and the pty bytes the
//! terminal drew. The box wraps the
//! terminal under `strace` for per-write bytes or under `callgrind` for
//! the function profile through `FIBER_BENCH_STREAM_WRAP`; a wrapped run
//! reports the wrapper's numbers instead of a CPU comparison, since a
//! tracer's timing never stands in for the clean run's.

use std::ffi::OsString;
use std::time::Duration;

use contract::clock::Clock;
use serde_json::json;

use crate::busy::{self, READY, TURN, in_home};
use crate::home::Home;
use crate::idle::{self, Ctx, HubExit, Samples, Workload};
use crate::linux;
use crate::pty::Terminal;
use crate::resume;
use crate::run::Session;

/// The workload's one row: the paced streaming reply through the current
/// renderer. It reports diagnostics, never a budget: the profile and the
/// before/after comparison behind the ticket live here.
pub(crate) const WORKLOADS: [Workload; 1] = [Workload {
    name: "terminal stream",
    timing: false,
    run: terminal_stream,
}];

/// The prompt the measured turn sends.
const PROMPT: &str = "go on";

/// The reply in deltas of this many text bytes.
const DELTAS: usize = 50;
const DELTA_BYTES: usize = 2_048;

/// The reply's text bytes: 50 deltas of [`DELTA_BYTES`].
const REPLY_BYTES: usize = DELTAS * DELTA_BYTES;

/// The reply's filler seed: the text stays byte-identical across runs, so
/// one replay compares with the next.
const SEED: u64 = 0;

/// The reply's last word: the screen holds it once the whole reply has
/// rendered. The filler never holds it (its words are turn, tool, call,
/// file, session, context, model and log), and it rides on its own line
/// so no wrap can split it.
const TAIL: &str = "zebras";

/// The terminal's size, in cells: the box's streaming window.
const COLS: u16 = 160;
const ROWS: u16 = 48;

/// How long the terminal may take to reach the reply's tail once the turn
/// completes: the paced stream runs about twenty seconds, and a wrapped
/// run profiles tens of times slower.
const WRAPPED_TAIL: Duration = Duration::from_secs(3_600);

/// The settle past the tail on screen before the CPU and byte readings:
/// the last frame lands before the window closes
/// (`docs/performance.md`, "Measuring").
const SETTLE: Duration = Duration::from_secs(3);

/// How the box wraps the terminal: `strace` counts per-write bytes, and
/// `callgrind` profiles its functions. Set through [`WRAP_VAR`]; unset
/// replays clean.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wrap {
    Strace,
    Callgrind,
}

/// The environment variable naming the box's terminal wrapper: `strace`
/// or `callgrind`, empty when clean. A box-only diagnostic switch, never
/// set in CI: the release job replays clean.
const WRAP_VAR: &str = "FIBER_BENCH_STREAM_WRAP";

/// The wrapper [`WRAP_VAR`] names, or none when the replay runs clean. An
/// unknown value fails naming the variable, never silently clean.
fn wrap_mode(value: Option<&str>) -> Result<Option<Wrap>, String> {
    if value == Some("strace") {
        Ok(Some(Wrap::Strace))
    } else if value == Some("callgrind") {
        Ok(Some(Wrap::Callgrind))
    } else if value.is_none() {
        Ok(None)
    } else {
        Err(format!(
            "{WRAP_VAR} wraps the terminal under strace or callgrind, not {value:?}"
        ))
    }
}

/// The wrapper's program and arguments before the binary under test: the
/// tracer's output lands in the home's root, beside nothing it measures.
/// The terminal's own output stays on the pty either way.
fn wrap_prefix(home: &Home, wrap: Wrap) -> (OsString, Vec<OsString>) {
    let out = |name: &str| home.root().join(name).to_string_lossy().into_owned();
    if wrap == Wrap::Strace {
        (
            OsString::from("strace"),
            vec![
                OsString::from("-f"),
                OsString::from("-y"),
                OsString::from("-e"),
                OsString::from("trace=write"),
                OsString::from("-o"),
                OsString::from(out("stream-writes.txt")),
            ],
        )
    } else {
        (
            OsString::from("valgrind"),
            vec![
                OsString::from("--tool=callgrind"),
                OsString::from(format!("--callgrind-out-file={}", out("stream-cg.out"))),
            ],
        )
    }
}

/// The reply's text: the filler's words and spaces, then the tail on its
/// own blank-separated line. ASCII throughout, so byte chunks never
/// split a character, and exactly [`REPLY_BYTES`] bytes for the
/// [`DELTA_BYTES`]-byte split below.
fn reply_text() -> String {
    let body = busy::filler(REPLY_BYTES - "\n\n".len() - TAIL.len() - "\n".len(), SEED);
    format!("{body}\n\n{TAIL}\n")
}

/// The reply text in [`DELTA_BYTES`]-byte deltas: exactly [`DELTAS`].
fn deltas(text: &str) -> Vec<String> {
    text.as_bytes()
        .chunks(DELTA_BYTES)
        .map(|chunk| chunk.iter().map(|byte| *byte as char).collect())
        .collect()
}

/// The provider's script: the long reply as [`DELTAS`] text deltas, then
/// its completion, on the same event shape as every scripted turn
/// (`busy.rs`, `stream`).
fn script() -> Vec<fakes::Response> {
    let text = reply_text();
    let mut events = Vec::with_capacity(DELTAS + 1);
    for delta in deltas(&text) {
        events.push(json!({"type": "response.output_text.delta", "delta": delta}));
    }
    events.push(json!({"type": "response.output_item.done", "item": {
        "type": "message", "content": [{"type": "output_text", "text": text}]
    }}));
    vec![busy::stream(
        &events,
        PROMPT.len() / busy::BYTES_PER_TOKEN,
        text.len().div_ceil(busy::BYTES_PER_TOKEN),
    )]
}

/// One `strace -y` write line's bytes, when the line is the terminal
/// writing the pty: the return value past the last `=`. Other calls, and
/// unfinished lines that hold no return yet, carry nothing: an
/// interrupted write counts at neither line.
fn write_bytes(line: &str) -> Option<u64> {
    if !line.contains("write(") || !line.contains("/dev/pts/") {
        return None;
    }
    line.rsplit('=').next()?.trim().parse().ok()
}

/// Every terminal pty write's bytes in an `strace -y` capture, in file
/// order. Empty when the capture holds no terminal write: the replay
/// reports that instead of a zero-write distribution.
fn write_sizes(strace: &str) -> Vec<u64> {
    strace.lines().filter_map(write_bytes).collect()
}

/// The per-write byte distribution: the count, total, minimum, median,
/// ninetieth percentile and maximum. Empty input holds no summary.
#[derive(Debug)]
struct WriteSummary {
    writes: u64,
    total: u64,
    min: u64,
    p50: u64,
    p90: u64,
    max: u64,
}

/// The distribution of `sizes`: the count, total, minimum, median,
/// ninetieth percentile and maximum. `None` on empty input, never a zero
/// summary: a run that measured no write reports nothing.
fn summarize(mut sizes: Vec<u64>) -> Option<WriteSummary> {
    if sizes.is_empty() {
        return None;
    }
    sizes.sort_unstable();
    // Every index below stays inside the sorted sizes: the median and
    // ninetieth percentile sit at most nine tenths down a nonempty list.
    let at = |index: usize| sizes.get(index).copied().unwrap_or_default();
    let last = sizes.len() - 1;
    Some(WriteSummary {
        writes: u64::try_from(sizes.len()).unwrap_or_default(),
        total: sizes.iter().sum(),
        min: at(0),
        p50: at(sizes.len() / 2),
        p90: at(sizes.len() * 9 / 10),
        max: at(last),
    })
}

/// The clean run's samples: the terminal's CPU milliseconds, the tick
/// window they ran in, the CPU rate over that window, and the pty bytes
/// the terminal drew (`docs/performance.md`, "Measuring").
fn clean_samples(cpu_ms: u64, window_ms: u64, pty_bytes: usize) -> Samples {
    vec![
        ("terminal_stream_cpu_ms", json!(cpu_ms)),
        ("terminal_stream_window_ms", json!(window_ms)),
        (
            "terminal_stream_ms_per_s",
            json!(cpu_ms as f64 * 1000.0 / window_ms.max(1) as f64),
        ),
        ("terminal_stream_pty_bytes", json!(pty_bytes)),
    ]
}

/// The strace run's samples: the per-write byte distribution and the pty
/// bytes the terminal drew. No CPU row: timing under the tracer never
/// stands in for the clean run's.
fn write_samples(summary: &WriteSummary, pty_bytes: usize) -> Samples {
    vec![
        (
            "terminal_stream_writes",
            json!({
                "writes": summary.writes,
                "total": summary.total,
                "min": summary.min,
                "p50": summary.p50,
                "p90": summary.p90,
                "max": summary.max,
            }),
        ),
        ("terminal_stream_pty_bytes", json!(pty_bytes)),
    ]
}

/// The window's milliseconds from `since` on `clock`, saturating: a
/// window that outgrows the count reports the maximum, never a wrap.
fn window_ms(clock: &dyn Clock, since: std::time::Instant) -> u64 {
    u64::try_from(clock.now().saturating_duration_since(since).as_millis()).unwrap_or(u64::MAX)
}

/// The strace capture's write distribution: reads the capture the wrapper
/// wrote into the home's root and summarizes its terminal pty writes. A
/// capture with no terminal write fails the run instead of reporting a
/// zero-write distribution.
fn strace_summary(home: &Home) -> Result<WriteSummary, String> {
    let path = home.root().join("stream-writes.txt");
    let strace = std::fs::read_to_string(&path)
        .map_err(|err| format!("reading {}: {err}", path.display()))?;
    summarize(write_sizes(&strace)).ok_or_else(|| {
        format!(
            "{} holds no terminal pty write: the replay measured nothing",
            path.display()
        )
    })
}

/// Replays the streaming reply against `home`'s paced provider and reports
/// the terminal's CPU or, under a wrapper, the wrapper's numbers: starts
/// the hub the session and terminal share, attaches the terminal before
/// prompting so the whole reply renders live, then reads the CPU ticks
/// and pty bytes past the tail and its settle. The hub, session and
/// terminal all stop before the home finishes, so no process outlives the
/// run.
fn replay(
    ctx: &Ctx<'_>,
    home: &Home,
    id: &str,
    notes: &mut Vec<String>,
    wrap: Option<Wrap>,
) -> Result<Samples, String> {
    let hub = busy::start_hub(ctx, home)?;
    let measured: Result<Samples, String> = (|| {
        let session = Session::spawn(&mut busy::session(ctx, home, id, &[]), ctx.clock)?;
        let spawned = session.proc.spawned;
        session.wait_started(ctx.clock, ctx.clock.now() + READY)?;
        let mut terminal = match wrap {
            Some(wrap) => {
                let (program, argv) = wrap_prefix(home, wrap);
                Terminal::spawn_prefixed(
                    home,
                    &["resume", id],
                    ctx.path.as_deref(),
                    ctx.clock,
                    COLS,
                    ROWS,
                    Some((program.as_os_str(), &argv)),
                )?
            }
            None => Terminal::spawn_sized(
                home,
                &["resume", id],
                ctx.path.as_deref(),
                ctx.clock,
                COLS,
                ROWS,
            )?,
        };
        terminal.dismiss_first_run_offer(ctx.clock, spawned + READY)?;
        let pid = terminal.proc.pid();
        // The tick window opens at the first tick reading, so the window
        // and the CPU count cover the same span: the session spawn through
        // the attach and dismissal sits outside both.
        let tick_start = ctx.clock.now();
        let ticks_before = linux::cpu_ticks(pid)?;
        let mut client = resume::subscribe(ctx, home, id)?;
        resume::run_turn(
            ctx,
            &mut client,
            "c_stream",
            &resume::command(
                "c_stream",
                "prompt",
                &json!({"content": [{"type": "text", "text": PROMPT}]}),
            ),
        )?;
        let tail_within = if wrap.is_some() { WRAPPED_TAIL } else { TURN };
        terminal.wait_for(ctx.clock, ctx.clock.now() + tail_within, TAIL)?;
        ctx.clock.sleep(SETTLE);
        let ticks_after = linux::cpu_ticks(pid)?;
        let cpu_ms = linux::ticks_ms(ticks_after.total().saturating_sub(ticks_before.total()));
        let measured_window_ms = window_ms(ctx.clock, tick_start);
        let pty_bytes = terminal.byte_count();
        idle::quit(ctx, terminal, notes, HubExit::Keep)?;
        session.proc.stop(ctx.clock)?;
        if wrap == Some(Wrap::Strace) {
            Ok(write_samples(&strace_summary(home)?, pty_bytes))
        } else {
            Ok(clean_samples(cpu_ms, measured_window_ms, pty_bytes))
        }
    })();
    let stopped = hub.stop(ctx.clock);
    let samples = measured?;
    stopped?;
    Ok(samples)
}

/// One paced streaming reply through the current renderer: the terminal's
/// CPU milliseconds with its window and rate, and the pty bytes it drew.
/// Under the strace wrapper the CPU rows give way to the per-write byte
/// distribution, since tracer timing never stands in for clean CPU.
fn terminal_stream(ctx: &Ctx<'_>, notes: &mut Vec<String>) -> Result<Samples, String> {
    let wrap = wrap_mode(std::env::var(WRAP_VAR).ok().as_deref())?;
    let home = ctx.home.child_paced(script())?;
    in_home(home, |home| {
        let id = support::mint("s_");
        let samples = replay(ctx, home, &id, notes, wrap)?;
        busy::expect(notes, "model requests", home.server().requests().len(), 1);
        Ok(samples)
    })
}

#[cfg(test)]
#[path = "streaming_tests.rs"]
mod tests;
