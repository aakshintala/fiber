//! The refusal, the probe, the signals, the list, the spawn window, the
//! shared kill and the signal names. No test passes 0 or 1 to [`signal`](super::signal)
//! or [`signal_process`](super::signal_process): the refusal is pinned through
//! [`refused`](super::refused) alone, and [`alive`](super::alive) of 0 or 1
//! sends nothing, so a mutant that removes the check sends nothing either.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code"
)]

use std::ffi::OsStr;
use std::io::{BufRead, BufReader};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use crate::deadline::Deadline;
use crate::test_support::Watchdog;
use rustix::process::Signal;

use super::{
    Error, GROUP_POLL, alive, detach, kill_every_group, live, refused, signal, signal_name,
    signal_process, spawn, start_time,
};

/// How long a test waits on a child before it fails.
const DEADLINE: Duration = Duration::from_secs(10);

/// An id no process holds in these tests: above `pid_max` on Linux and
/// macOS, so the list is only read and written for it, never signalled.
const UNUSED: u32 = 999_999_001;

/// A second such id, so two list-only tests never share an entry.
const UNUSED_TWO: u32 = 999_999_002;

/// An id no process holds in these tests, used to check a failed spawn.
const NEVER_LISTED: u32 = 999_999_003;

/// An id past what a pid holds: no conversion reaches a syscall for it.
const PAST_PID: u32 = u32::MAX;

fn open_pty() -> std::io::Result<(std::fs::File, PathBuf)> {
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};

    let map = |what: &'static str| {
        move |errno: rustix::io::Errno| std::io::Error::other(format!("{what}: {errno}"))
    };
    let master =
        openpt(OpenptFlags::RDWR.union(OpenptFlags::NOCTTY)).map_err(map("opening a pty"))?;
    rustix::io::fcntl_setfd(&master, rustix::io::FdFlags::CLOEXEC)
        .map_err(map("marking the pty close-on-exec"))?;
    grantpt(&master).map_err(map("granting the pty"))?;
    unlockpt(&master).map_err(map("unlocking the pty"))?;
    let name = ptsname(&master, Vec::new()).map_err(map("naming the pty"))?;
    Ok((
        std::fs::File::from(master),
        PathBuf::from(OsStr::from_bytes(name.as_bytes())),
    ))
}

/// Starts `sleep 60` as a group leader and returns the child and its group.
fn sleep() -> std::process::Child {
    Command::new("sleep")
        .arg("60")
        .process_group(0)
        .spawn()
        .expect("sleep started")
}

/// Reaps `child` on a thread: the wait always ends under [`DEADLINE`].
#[track_caller]
fn reap(mut child: std::process::Child) -> std::process::ExitStatus {
    let (done, waited) = mpsc::channel();
    thread::spawn(move || {
        let _sent = done.send(child.wait());
    });
    Deadline::after(DEADLINE)
        .recv(&waited)
        .expect("the child answered")
        .expect("the wait succeeded")
}

#[test]
fn start_time_composes_seconds_and_microseconds() {
    let seconds = 3_u64;
    let microseconds = 5_u64;
    assert_eq!(
        super::compose_start_time(seconds, microseconds),
        (seconds << 32) + microseconds
    );
}

#[cfg(target_os = "macos")]
#[test]
fn start_time_is_available_for_an_exited_unreaped_child() {
    let mut child = Command::new("sh")
        .args(["-c", "cat >/dev/null"])
        .stdin(Stdio::piped())
        .spawn()
        .expect("child started");
    let pid = child.id();
    let live_identity = start_time(pid).expect("live child's identity is readable");
    drop(child.stdin.take().expect("child stdin is piped"));

    let pid_id = rustix::process::Pid::from_raw(i32::try_from(pid).expect("pid fits"))
        .expect("pid is valid");
    let exited = rustix::process::waitid(
        rustix::process::WaitId::Pid(pid_id),
        rustix::process::WaitIdOptions::EXITED | rustix::process::WaitIdOptions::NOWAIT,
    )
    .expect("waitid succeeds");
    assert!(exited.is_some(), "child exited without being reaped");
    assert_eq!(start_time(pid), Some(live_identity));
    assert!(child.wait().expect("child reaped").success());
    assert_eq!(start_time(pid), None);
}

#[test]
fn start_time_is_stable_for_the_callers_process() {
    let pid = std::process::id();
    let first = start_time(pid).expect("own process has a start time");
    let second = start_time(pid).expect("own process has a start time");
    assert_eq!(first, second);
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let fields: Vec<_> = stat
            .split_once(") ")
            .unwrap()
            .1
            .split_ascii_whitespace()
            .collect();
        assert_eq!(first, fields[19].parse::<u64>().unwrap());
    }
}

#[test]
fn start_time_is_absent_for_a_reaped_process_and_refused_ids() {
    let child = sleep();
    let pid = child.id();
    let watchdog = Watchdog::group(pid);
    assert!(
        start_time(pid).is_some(),
        "the live child's identity is readable"
    );
    signal(pid, Signal::KILL).unwrap();
    reap(child);
    assert!(
        !alive(pid),
        "the child is reaped before probing its identity"
    );
    assert_eq!(start_time(pid), None);
    assert_eq!(start_time(0), None);
    assert_eq!(start_time(1), None);
    watchdog.stand_down(Deadline::after(DEADLINE));
}

#[test]
fn refused_pins_the_boundary_without_signalling() {
    assert!(refused(0));
    assert!(refused(1));
    assert!(!refused(2));
    assert!(!refused(u32::MAX));
}

#[test]
fn alive_sends_nothing_for_a_refused_id() {
    assert!(!alive(0));
    assert!(!alive(1));
    assert!(!alive(PAST_PID));
}

#[test]
fn pid_alive_reads_the_callers_own_pid_as_live() {
    assert!(super::pid_alive(std::process::id()));
}

#[test]
fn pid_alive_reads_an_unused_pid_as_dead() {
    assert!(!super::pid_alive(i32::MAX as u32));
}

#[test]
fn pid_alive_sends_nothing_for_an_id_past_a_pid() {
    assert!(!super::pid_alive(PAST_PID));
}

#[test]
fn pid_alive_refuses_zero_without_signalling() {
    assert!(!super::pid_alive(0));
}

#[test]
fn pid_alive_reads_pid_one_as_live() {
    assert!(super::pid_alive(1));
}

#[test]
fn signal_kill_ends_a_live_group() {
    let child = sleep();
    let pgid = child.id();
    let watchdog = Watchdog::group(pgid);
    assert!(alive(pgid), "the running group probes live");

    assert!(signal(pgid, Signal::KILL).is_ok(), "the kill landed");
    assert_eq!(reap(child).signal(), Some(9));
    assert!(!alive(pgid), "the reaped group probes empty");
    watchdog.stand_down(Deadline::after(DEADLINE));
}

#[test]
fn a_killed_child_keeps_its_group_alive_until_reaped() {
    let child = sleep();
    let pgid = child.id();
    let watchdog = Watchdog::group(pgid);

    assert!(signal(pgid, Signal::KILL).is_ok(), "the kill landed");
    assert!(alive(pgid), "the killed, unreaped group still probes live");
    reap(child);
    assert!(!alive(pgid), "the reaped group probes empty");
    watchdog.stand_down(Deadline::after(DEADLINE));
}

#[test]
fn signal_to_a_gone_group_is_ok() {
    assert!(
        signal(UNUSED, Signal::TERM).is_ok(),
        "a gone group reads as Ok"
    );
}

#[test]
fn signal_refuses_an_id_past_a_pid() {
    assert!(matches!(signal(PAST_PID, Signal::TERM), Err(Error::Refused(id)) if id == PAST_PID));
    assert!(matches!(
        signal_process(PAST_PID, Signal::TERM),
        Err(Error::Refused(id)) if id == PAST_PID
    ));
}

#[test]
fn signal_process_term_ends_a_plain_child() {
    let child = sleep();
    let pid = child.id();
    let watchdog = Watchdog::group(pid);
    assert!(signal_process(pid, Signal::TERM).is_ok(), "the kill landed");
    assert_eq!(reap(child).signal(), Some(Signal::TERM.as_raw()));
    watchdog.stand_down(Deadline::after(DEADLINE));
}

#[test]
fn spawn_lists_the_new_group() {
    let mut cmd = Command::new("sleep");
    cmd.arg("60").process_group(0);
    let (child, listing) = spawn(&mut cmd).expect("sleep spawned");
    let pgid = child.id();
    let watchdog = Watchdog::group(pgid);
    assert_eq!(listing.pgid(), pgid);
    assert!(live().contains(pgid), "the new group is listed");

    assert!(signal(pgid, Signal::KILL).is_ok(), "the kill landed");
    assert_eq!(reap(child).signal(), Some(9));
    live().unlist(listing);
    assert!(!live().contains(pgid), "the unlisted group leaves the list");
    watchdog.stand_down(Deadline::after(DEADLINE));
}

#[test]
fn spawn_failure_lists_nothing() {
    assert!(
        !live().contains(NEVER_LISTED),
        "the sentinel starts unlisted"
    );
    let mut cmd = Command::new("fiber-support-no-such-program");
    let result = spawn(&mut cmd);
    assert!(
        matches!(&result, Err(Error::Spawn(source)) if source.kind() == std::io::ErrorKind::NotFound),
        "a missing program fails with a NotFound spawn error"
    );
    assert!(
        !live().contains(NEVER_LISTED),
        "a failed spawn leaves the sentinel unlisted"
    );
}

#[test]
fn list_refuses_zero_and_one() {
    assert!(live().list(0).is_none());
    assert!(live().list(1).is_none());
    assert!(!live().contains(0), "zero is not listed");
    assert!(!live().contains(1), "one is not listed");
}

#[test]
fn two_listings_are_two_entries() {
    let first = live().list(UNUSED_TWO).expect("listed");
    let second = live().list(UNUSED_TWO).expect("listed again");
    assert!(live().contains(UNUSED_TWO), "the id is listed twice");

    live().unlist(first);
    assert!(
        live().contains(UNUSED_TWO),
        "unlisting one entry keeps the id"
    );
    live().unlist(second);
    assert!(!live().contains(UNUSED_TWO), "unlisting both drops the id");
}

#[test]
fn unlisting_by_serial_survives_an_id_reuse() {
    let old = live().list(UNUSED).expect("listed");
    // The group holds nothing, so the shared kill prunes the entry.
    kill_every_group();
    assert!(!live().contains(UNUSED), "the empty group was pruned");
    let new = live().list(UNUSED).expect("the reused id lists again");

    live().unlist(old);
    assert!(
        live().contains(UNUSED),
        "the old run's unlist keeps the new registration"
    );
    live().unlist(new);
    assert!(!live().contains(UNUSED));
}

#[test]
fn spawn_takes_no_list_lock_across_fork_and_exec() {
    let (output, child_output) = std::io::pipe().expect("a pipe for child readiness");
    let (child_input, release) = std::io::pipe().expect("a pipe to hold the child open");
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg("trap '' TERM; printf '%s\\n' \"$$\"; IFS= read -r _")
        .stdin(Stdio::from(child_input))
        .stdout(Stdio::from(child_output))
        .stderr(Stdio::null())
        .process_group(0);
    // The list stays locked: a spawn that took it across fork and exec
    // could never start its child past this point.
    let guard = live();
    let (listed, result) = mpsc::channel();
    thread::spawn(move || {
        let _sent = listed.send(spawn(&mut cmd));
    });

    // The child started while the guard was still held.
    let (ready, started) = mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        let _read = BufReader::new(output).read_line(&mut line);
        let _sent = ready.send(line);
    });
    let pgid: u32 = Deadline::after(DEADLINE)
        .recv(&started)
        .expect("child readiness arrived")
        .trim()
        .parse()
        .expect("child readiness names its process group");
    let watchdog = Watchdog::group(pgid);
    // The spawn waits only to list.
    assert!(
        matches!(
            Deadline::after(Duration::from_millis(200)).recv(&result),
            Err(RecvTimeoutError::Timeout)
        ),
        "spawn returns only once it can list"
    );
    drop(guard);

    let (child, listing) = Deadline::after(DEADLINE)
        .recv(&result)
        .expect("spawn answered after the lock released")
        .expect("spawn succeeded");
    assert!(live().contains(child.id()), "the child is listed");
    assert!(signal(child.id(), Signal::KILL).is_ok(), "the kill landed");
    assert_eq!(reap(child).signal(), Some(9));
    live().unlist(listing);
    drop(release);
    watchdog.stand_down(Deadline::after(DEADLINE));
}

#[test]
fn spawn_after_a_kill_is_killed_at_its_listing() {
    kill_every_group();
    let mut cmd = Command::new("sleep");
    cmd.arg("60").process_group(0);
    let (child, listing) = spawn(&mut cmd).expect("a spawn after a kill still returns Ok");
    let pgid = child.id();
    let watchdog = Watchdog::group(pgid);

    assert_eq!(
        reap(child).signal(),
        Some(9),
        "the shutdown kill reached it"
    );
    live().unlist(listing);
    watchdog.stand_down(Deadline::after(DEADLINE));
}

#[test]
fn kill_every_group_kills_a_listed_live_group() {
    let child = sleep();
    let pgid = child.id();
    let watchdog = Watchdog::group(pgid);
    let listing = live().list(pgid).expect("listed");
    assert!(!live().is_empty());

    kill_every_group();
    assert_eq!(reap(child).signal(), Some(9));
    assert!(
        live().contains(pgid),
        "a killed group stays listed until reaped"
    );

    // Reaped, the group is empty: the next kill drops it unsignalled.
    // The probe can lag the reap (see [`alive`]'s doc): poll it until the kill prunes.
    let deadline = Deadline::after(DEADLINE);
    let (tick, ticked) = mpsc::channel::<()>();
    while alive(pgid) {
        assert!(
            !deadline.left().is_zero(),
            "waited {DEADLINE:?} for group {pgid} to read not alive"
        );
        let _waited = Deadline::after(GROUP_POLL).recv(&ticked); // ruling: #5455
    }
    drop(tick);
    kill_every_group();
    assert!(!live().contains(pgid), "an empty group leaves the list");
    live().unlist(listing);
    watchdog.stand_down(Deadline::after(DEADLINE));
}

#[test]
fn kill_every_group_drops_an_empty_group() {
    assert!(live().is_empty(), "nothing is listed in a fresh process");
    let listing = live().list(UNUSED).expect("listed");
    kill_every_group();
    assert!(!live().contains(UNUSED), "the empty group was dropped");
    assert!(live().is_empty(), "the dropped group was the only entry");
    live().unlist(listing);
}

#[test]
fn kill_every_group_holds_the_lock_while_it_signals() {
    let child = sleep();
    let pgid = child.id();
    let watchdog = Watchdog::group(pgid);
    let listing = live().list(pgid).expect("listed");

    // The list stays locked: the kill cannot probe or signal past this point.
    let guard = live();
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        kill_every_group();
        let _sent = done.send(());
    });
    assert!(
        matches!(
            Deadline::after(GROUP_POLL * 10).recv(&finished),
            Err(RecvTimeoutError::Timeout)
        ),
        "the kill waits for the lock"
    );
    assert!(alive(pgid), "the child still runs while the lock is held");
    drop(guard);

    Deadline::after(DEADLINE)
        .recv(&finished)
        .expect("the kill ran after the lock released");
    assert_eq!(reap(child).signal(), Some(9));
    live().unlist(listing);
    watchdog.stand_down(Deadline::after(DEADLINE));
}

#[test]
fn detach_without_a_terminal_makes_the_child_a_session_leader() {
    let mut cmd = Command::new("sleep");
    cmd.arg("60")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    detach(&mut cmd, false);
    let child = cmd.spawn().expect("sleep spawned");
    let pid = child.id();
    let watchdog = Watchdog::group(pid);
    let raw = i32::try_from(pid).expect("a test pid fits in an i32");
    let leader = rustix::process::Pid::from_raw(raw).expect("a live pid converts");
    let sid = rustix::process::getsid(Some(leader)).expect("the session id reads");
    assert_eq!(sid, leader, "the child leads its own session");
    assert!(signal(pid, Signal::KILL).is_ok(), "the kill landed");
    assert_eq!(reap(child).signal(), Some(9));
    watchdog.stand_down(Deadline::after(DEADLINE));
}

/// Runs `sh -c script` detached with `controlling_tty`, and returns its
/// piped standard output and status. With `terminal_stdin` the child's
/// stdin is a pty secondary; without it, null. On macOS a session leader
/// holding the secondary already has it as its controlling terminal, so
/// the control for no terminal uses a non-terminal stdin, where `/dev/tty`
/// has nothing to resolve to.
#[track_caller]
fn run_on_pty(
    script: &str,
    controlling_tty: bool,
    terminal_stdin: bool,
) -> (String, std::process::ExitStatus) {
    let (_master, slave) = open_pty().expect("a pty opened");
    let stdin = if terminal_stdin {
        let secondary = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&slave)
            .expect("the secondary opened");
        Stdio::from(secondary)
    } else {
        Stdio::null()
    };
    let (mut read, write) = std::io::pipe().expect("a pipe for the child's output");
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(script)
        .stdin(stdin)
        .stdout(Stdio::from(write))
        .stderr(Stdio::null());
    detach(&mut cmd, controlling_tty);
    let mut child = cmd.spawn().expect("sh spawned");
    // The parent drops every write end, so EOF arrives when the last
    // holder exits; until then the watchdog would inherit it and the
    // read below would never end.
    drop(cmd);
    let watchdog = Watchdog::group(child.id());
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let status = child.wait().expect("sh reaped");
        let mut output = String::new();
        std::io::Read::read_to_string(&mut read, &mut output).expect("the output read");
        let _sent = done.send((output, status));
    });
    let (output, status) =
        Deadline::after(DEADLINE).recv_or_fail(&finished, "the pty child to end");
    watchdog.stand_down(Deadline::after(DEADLINE));
    (output, status)
}

#[test]
fn detach_with_a_terminal_gives_the_child_a_controlling_terminal() {
    let (output, status) = run_on_pty("exec 3</dev/tty && echo ok", true, true);
    assert!(status.success(), "the open of /dev/tty worked");
    assert!(
        output.contains("ok"),
        "the child read its controlling terminal: {output:?}"
    );
}

#[test]
fn detach_with_a_terminal_foregrounds_the_childs_group() {
    // `ps` names the terminal's foreground group: the child's own, so a
    // background read never stops it with `SIGTTIN` (the macOS-only hang
    // of the install script's `/dev/tty` questions).
    let (output, status) = run_on_pty("echo $$; ps -o tpgid= -p $$", true, true);
    assert!(status.success(), "the pid and foreground group printed");
    let mut lines = output.lines();
    let pid: i32 = lines
        .next()
        .unwrap_or("")
        .trim()
        .parse()
        .expect("the child printed its pid");
    let foreground: i32 = lines
        .next()
        .unwrap_or("")
        .trim()
        .parse()
        .expect("ps named the foreground group");
    assert_eq!(
        foreground, pid,
        "the child leads the terminal's foreground group: {output:?}"
    );
}

#[test]
fn detach_without_a_terminal_leaves_the_child_without_one() {
    let (output, status) = run_on_pty("exec 3</dev/tty && echo ok", false, false);
    assert!(!status.success(), "the open of /dev/tty failed");
    assert!(
        !output.contains("ok"),
        "nothing printed without a terminal: {output:?}"
    );
}

#[test]
fn signal_name_names_every_known_signal() {
    for (signal, name) in [
        (Signal::HUP, "SIGHUP"),
        (Signal::INT, "SIGINT"),
        (Signal::QUIT, "SIGQUIT"),
        (Signal::ILL, "SIGILL"),
        (Signal::TRAP, "SIGTRAP"),
        (Signal::ABORT, "SIGABRT"),
        (Signal::BUS, "SIGBUS"),
        (Signal::FPE, "SIGFPE"),
        (Signal::KILL, "SIGKILL"),
        (Signal::USR1, "SIGUSR1"),
        (Signal::SEGV, "SIGSEGV"),
        (Signal::USR2, "SIGUSR2"),
        (Signal::PIPE, "SIGPIPE"),
        (Signal::ALARM, "SIGALRM"),
        (Signal::TERM, "SIGTERM"),
        (Signal::CHILD, "SIGCHLD"),
        (Signal::CONT, "SIGCONT"),
        (Signal::STOP, "SIGSTOP"),
        (Signal::TSTP, "SIGTSTP"),
        (Signal::TTIN, "SIGTTIN"),
        (Signal::TTOU, "SIGTTOU"),
        (Signal::URG, "SIGURG"),
        (Signal::XCPU, "SIGXCPU"),
        (Signal::XFSZ, "SIGXFSZ"),
        (Signal::VTALARM, "SIGVTALRM"),
        (Signal::PROF, "SIGPROF"),
        (Signal::WINCH, "SIGWINCH"),
        (Signal::SYS, "SIGSYS"),
    ] {
        assert_eq!(signal_name(signal.as_raw()), name);
    }
}

#[test]
fn signal_name_numbers_the_unknown() {
    assert_eq!(signal_name(0), "SIG0");
    assert_eq!(signal_name(999), "SIG999");
}

#[test]
fn from_spawn_keeps_the_io_error() {
    let converted = std::io::Error::from(Error::Spawn(std::io::Error::from(
        std::io::ErrorKind::NotFound,
    )));
    assert_eq!(converted.kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn from_refused_reads_the_list_message() {
    let converted = std::io::Error::from(Error::Refused(5));
    assert_eq!(converted.to_string(), "refusing to list process group 5");
}

#[test]
fn from_signal_keeps_the_source() {
    let converted = std::io::Error::from(Error::Signal {
        id: 9,
        source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
    });
    assert_eq!(converted.kind(), std::io::ErrorKind::PermissionDenied);
}
