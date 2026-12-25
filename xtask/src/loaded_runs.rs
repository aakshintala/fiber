//! `cargo xtask loaded-runs`: the 30 loaded runs a flaky-test fix shows
//! (`docs/testing/running.md`, "Flaky tests"). It builds, makes a steady load
//! with busy threads of its own process, which stop when it returns, and runs
//! one module or binary until 30 runs count.
//!
//! Usage: `loaded-runs --package P --binary B [--module M] --runner NAME
//! --summary FILE`

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

/// The runs that must count.
const COUNTED: u32 = 30;
/// The most runs made to reach [`COUNTED`].
const MAX_RUNS: u32 = 60;
/// The most five-second waits for the load to reach the CPU count before the
/// first run.
const WARM_UP_POLLS: u32 = 60;
/// Nextest's exit status when the filter selects no test.
const NO_TESTS: i32 = 4;

/// The programs the runs start.
pub(crate) trait Host {
    /// Runs `program` and returns its standard output; a failure is an error.
    fn stdout(&mut self, program: &str, args: &[&str]) -> Result<String, String>;
    /// Runs `program` with this process's output and returns its exit status,
    /// `None` when a signal ended it.
    fn status(&mut self, program: &str, args: &[&str]) -> Result<Option<i32>, String>;
}

pub(crate) struct System;

impl Host for System {
    fn stdout(&mut self, program: &str, args: &[&str]) -> Result<String, String> {
        let out = Command::new(program)
            .args(args)
            .output()
            .map_err(|e| format!("{program}: {e}"))?;
        if !out.status.success() {
            return Err(format!("{program} failed: {}", out.status));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn status(&mut self, program: &str, args: &[&str]) -> Result<Option<i32>, String> {
        Command::new(program)
            .args(args)
            .status()
            .map(|status| status.code())
            .map_err(|e| format!("{program}: {e}"))
    }
}

struct Inputs {
    package: String,
    filter: String,
    runner: String,
    summary: PathBuf,
}

impl Inputs {
    fn parse(args: &[String]) -> Result<Self, String> {
        let value = |name: &str| crate::optional(args, name).unwrap_or_default();
        let package = name("--package", value("--package"), "")?;
        let binary = name("--binary", value("--binary"), "")?;
        let module = value("--module");
        let mut filter = format!("binary(={binary})");
        if !module.is_empty() {
            let module = name("--module", module, ":")?;
            filter = format!("{filter} & test(/^{module}::/)");
        }
        Ok(Self {
            package,
            filter,
            runner: name("--runner", value("--runner"), ".")?,
            summary: PathBuf::from(crate::flag(args, "--summary")?),
        })
    }
}

/// `value` when it is a plain name, so it cannot change the filter or a
/// command line: ASCII letters, digits, `_`, `-` and the characters of `more`.
fn name(flag: &str, value: String, more: &str) -> Result<String, String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-".contains(c) || more.contains(c);
    if value.is_empty() || value.starts_with('-') || !value.chars().all(plain) {
        return Err(format!("{flag}: {value:?} is not a name"));
    }
    Ok(value)
}

/// Threads that call `work` until this is dropped.
struct BusyThreads {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl BusyThreads {
    fn start<F: Fn() + Clone + Send + 'static>(count: u32, work: F) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let threads = (0..count)
            .map(|_| {
                let (stop, work) = (Arc::clone(&stop), work.clone());
                thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        work();
                    }
                })
            })
            .collect();
        Self { stop, threads }
    }
}

impl Drop for BusyThreads {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for thread in self.threads.drain(..) {
            // A panic in `work` has already been printed by its thread.
            drop(thread.join());
        }
    }
}

/// The online CPUs, read as `scripts/check` reads them.
fn cpus(host: &mut impl Host) -> Result<u32, String> {
    let out = host.stdout("getconf", &["_NPROCESSORS_ONLN"])?;
    out.trim()
        .parse()
        .map_err(|e| format!("CPU count {:?}: {e}", out.trim()))
}

/// The one-minute load, read as `scripts/check` reads it on `os`.
fn load(host: &mut impl Host, os: &str) -> Result<f64, String> {
    let out = if os == "macos" {
        host.stdout("sysctl", &["-n", "vm.loadavg"])?
    } else {
        host.stdout("cat", &["/proc/loadavg"])?
    };
    out.split_whitespace()
        .find(|field| *field != "{")
        .and_then(|field| field.parse().ok())
        .ok_or_else(|| format!("no load in {:?}", out.trim()))
}

/// Prints `line` and appends it to the job summary at once, so a run cut off
/// by the job's time limit still leaves its table.
fn emit(inputs: &Inputs, line: &str) -> Result<(), String> {
    println!("{line}");
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(&inputs.summary)
        .and_then(|mut file| writeln!(file, "{line}"))
        .map_err(|e| format!("{}: {e}", inputs.summary.display()))
}

/// Builds everything the runs start, then loads the host and runs. Ok(false)
/// means a run failed or too few runs counted.
fn loaded_runs<F: Fn() + Clone + Send + 'static>(
    inputs: &Inputs,
    host: &mut impl Host,
    os: &str,
    work: F,
) -> Result<bool, String> {
    let (package, filter) = (inputs.package.as_str(), inputs.filter.as_str());
    // Binary-level tests start these examples, which nextest does not build.
    let builds: [&[&str]; 3] = [
        &["build", "-p", "fakes", "--example", "process-extension"],
        &["build", "-p", package, "--examples"],
        &["nextest", "list", "-p", package, "-E", filter],
    ];
    for args in builds {
        if host.status("cargo", args)? != Some(0) {
            return Err(format!("cargo {} failed", args.join(" ")));
        }
    }

    let cpus = cpus(host)?;
    let count = cpus + cpus.div_ceil(2);
    emit(inputs, &format!("## Loaded runs on {}", inputs.runner))?;
    emit(inputs, "")?;
    emit(
        inputs,
        &format!(
            "`cargo nextest run -p {package} -E '{filter}'`. Load made by {count} busy threads \
             in `cargo xtask loaded-runs` on {cpus} CPUs."
        ),
    )?;
    emit(inputs, "")?;
    emit(inputs, "| Run | CPUs | Load | Result |")?;
    emit(inputs, "| --- | --- | --- | --- |")?;

    let _busy = BusyThreads::start(count, work);
    for _ in 0..WARM_UP_POLLS {
        if load(host, os)? >= f64::from(cpus) {
            break;
        }
        host.status("sleep", &["5"])?;
    }

    let mut counted = 0;
    for run in 1..=MAX_RUNS {
        let load = load(host, os)?;
        println!("== run {run}: {cpus} CPUs, load {load:.2}");
        let status = host.status(
            "cargo",
            &[
                "nextest",
                "run",
                "-p",
                package,
                "-E",
                filter,
                "--no-tests=fail",
            ],
        )?;
        let loaded = load >= f64::from(cpus);
        let result = match status {
            Some(0) if loaded => "passed".to_owned(),
            Some(0) => "passed, not counted: load below the CPU count".to_owned(),
            Some(NO_TESTS) => "failed: the filter selects no test on this runner".to_owned(),
            Some(code) => format!("failed (exit {code})"),
            None => "failed (ended by a signal)".to_owned(),
        };
        emit(
            inputs,
            &format!("| {run} | {cpus} | {load:.2} | {result} |"),
        )?;
        if status != Some(0) {
            emit(inputs, "")?;
            emit(inputs, &format!("**Failed** at run {run}."))?;
            return Ok(false);
        }
        counted += u32::from(loaded);
        if counted == COUNTED {
            emit(inputs, "")?;
            emit(inputs, &format!("**Passed**: {counted} counted runs."))?;
            return Ok(true);
        }
    }
    emit(inputs, "")?;
    emit(
        inputs,
        &format!("**Failed**: only {counted} of {COUNTED} runs counted in {MAX_RUNS}."),
    )?;
    Ok(false)
}

/// The command: parses `args`, then makes the runs on `host`, a machine of
/// `os`, with `work` as the load.
pub(crate) fn run<F: Fn() + Clone + Send + 'static>(
    args: &[String],
    host: &mut impl Host,
    os: &str,
    work: F,
) -> Result<bool, String> {
    loaded_runs(&Inputs::parse(args)?, host, os, work)
}

#[cfg(test)]
#[path = "loaded_runs_tests.rs"]
mod tests;
