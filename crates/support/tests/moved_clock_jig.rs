//! System's environment boundary: offset time and wakeups in a real process.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a test failure belongs to its caller"
)]

use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use support::clock::{Clock, System};
use support::deadline::Deadline;
#[path = "support/mod.rs"]
mod test_support;
use test_support::{MUST_SUCCEED_WITHIN, TempDir, Watchdog};

struct Jig {
    lines: mpsc::Receiver<String>,
    exited: mpsc::Receiver<std::io::Result<ExitStatus>>,
    group: u32,
    watchdog: Option<Watchdog>,
    reaped: bool,
}

impl Jig {
    fn spawn(directory: &TempDir, mode: &str, enabled: bool) -> Self {
        let mut command = Command::new(test_support::jig::executable("moved_clock"));
        command
            .arg(mode)
            .env_remove("FIBER_TEST_CLOCK")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .process_group(0);
        if enabled {
            command.env("FIBER_TEST_CLOCK", directory.path());
        }
        let mut child = command.spawn().unwrap();
        let group = child.id();
        let watchdog = Some(Watchdog::group(group));
        let stdout = child.stdout.take().unwrap();
        let (sent, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if sent.send(line.unwrap()).is_err() {
                    return;
                }
            }
        });
        let (sent, exited) = mpsc::channel();
        thread::spawn(move || {
            let _sent = sent.send(child.wait());
        });
        Self {
            lines,
            exited,
            group,
            watchdog,
            reaped: false,
        }
    }

    fn line(&self) -> String {
        Deadline::after(MUST_SUCCEED_WITHIN).recv_or_fail(&self.lines, "the clock jig's next line")
    }

    fn finish(mut self) {
        let status = Deadline::after(MUST_SUCCEED_WITHIN)
            .recv_or_fail(&self.exited, "the clock jig to exit")
            .unwrap();
        self.reaped = true;
        assert!(status.success(), "{status}");
        self.watchdog
            .take()
            .unwrap()
            .stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
    }
}

impl Drop for Jig {
    fn drop(&mut self) {
        if !self.reaped {
            let _killed = support::group::signal(self.group, rustix::process::Signal::KILL);
            let _reaped = Deadline::after(MUST_SUCCEED_WITHIN).recv(&self.exited);
        }
    }
}

fn advance(directory: &TempDir, nanos: u64) {
    support::atomic::write_atomic(
        &directory.path().join("offset"),
        nanos.to_string().as_bytes(),
        0o600,
    )
    .unwrap();
}

fn parked(directory: &TempDir, offset: u64) {
    let deadline = Deadline::after(MUST_SUCCEED_WITHIN).start_wait();
    let expected = format!(" jig.limit {offset}\n");
    while !fs::read_to_string(directory.path().join("limits"))
        .unwrap_or_default()
        .contains(&expected)
    {
        assert!(
            !deadline.left().is_zero(),
            "the jig did not wait at offset {offset}"
        );
        System.sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_park_and_a_sleep_wake_only_when_the_shared_limit_passes() {
    for mode in ["park", "sleep"] {
        let directory = TempDir::new("moved-clock-jig");
        advance(&directory, 0);
        let jig = Jig::spawn(&directory, mode, true);
        assert!(jig.line().starts_with("ready "));
        parked(&directory, 0);
        advance(&directory, 1_800_000_000_000);
        parked(&directory, 1_800_000_000_000);
        assert!(
            jig.lines.try_recv().is_err(),
            "a half-hour move must not end a one-hour wait"
        );
        advance(&directory, 3_600_000_000_000);
        let line = jig.line();
        let parts: Vec<_> = line.split_whitespace().collect();
        assert_eq!(parts[0], "done");
        assert!(parts[1].parse::<u64>().unwrap() >= 3_600_000, "{line}");
        assert!(parts[2].parse::<u64>().unwrap() >= 3_600_000, "{line}");
        jig.finish();
    }
}

#[test]
fn without_the_variable_system_ignores_an_offset_and_writes_no_record() {
    let directory = TempDir::new("moved-clock-off");
    advance(&directory, 3_600_000_000_000);
    let jig = Jig::spawn(&directory, "off", false);
    let before = System
        .wall()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let ready = jig.line();
    let wall: u128 = ready.strip_prefix("ready ").unwrap().parse().unwrap();
    assert!(
        wall < before + 3_600_000,
        "the disabled clock must not add an hour"
    );
    assert!(jig.line().starts_with("done "));
    jig.finish();
    assert!(!directory.path().join("limits").exists());
}
