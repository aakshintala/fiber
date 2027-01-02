//! Current `fiber stop` closes a Part 1 session and its crash-surviving keeper
//! (`docs/invocation.md`, "Commands and flags").
#![cfg(target_os = "linux")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "binary test assertions"
)]

use crate::support::{
    Deadline, KillGroup, Setup, SystemClock, complete_lines, group_has_live_members, run_to_exit,
    spawn_watched, wait_for_path_gone, write_json,
};
use contract::clock::Clock;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

fn older_binary(value: Option<&OsStr>) -> Result<PathBuf, String> {
    let invalid = |reason| {
        format!(
            "FIBER_OLDER_BIN {reason}; build the pinned Part 1 binary as described in docs/testing/running.md"
        )
    };
    let path = PathBuf::from(value.ok_or_else(|| invalid("is unset"))?);
    if !path.is_absolute() {
        return Err(invalid("must be absolute"));
    }
    let canonical = path.canonicalize().map_err(|_| invalid("must exist"))?;
    let metadata = canonical
        .metadata()
        .map_err(|_| invalid("must be readable"))?;
    if !metadata.is_file() {
        return Err(invalid("must be a file"));
    }
    if metadata.permissions().mode() & 0o111 == 0 {
        return Err(invalid("must be executable"));
    }
    let current = crate::support::fiber_release_binary()
        .canonicalize()
        .unwrap();
    if canonical == current {
        return Err(invalid("must not resolve to the current binary"));
    }
    let current = current.metadata().unwrap();
    if (metadata.dev(), metadata.ino()) == (current.dev(), current.ino()) {
        return Err(invalid("must not be a hard link to the current binary"));
    }
    Ok(canonical)
}

#[test]
fn older_binary_rejects_invalid_paths_and_current_binary_aliases() {
    let setup = Setup::new();
    let reject = |value: Option<&OsStr>, expected: &str| {
        let error = older_binary(value).unwrap_err();
        assert!(error.contains("FIBER_OLDER_BIN"), "{error}");
        assert!(error.contains(expected), "{error}");
    };
    reject(None, "unset");
    reject(Some(OsStr::new("relative")), "absolute");
    reject(Some(setup.workspace().join("absent").as_os_str()), "exist");
    reject(Some(setup.workspace().as_os_str()), "file");
    let fixture = setup.workspace().join("older");
    fs::write(&fixture, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&fixture, fs::Permissions::from_mode(0o600)).unwrap();
    reject(Some(fixture.as_os_str()), "executable");
    // Each executable bit is sufficient, not only the owner's bit.
    for mode in [0o601, 0o610, 0o700] {
        fs::set_permissions(&fixture, fs::Permissions::from_mode(mode)).unwrap();
        assert_eq!(older_binary(Some(fixture.as_os_str())).unwrap(), fixture);
    }
    let current = crate::support::fiber_release_binary();
    reject(Some(current.as_os_str()), "resolve");
    let alias = setup.workspace().join("alias");
    std::os::unix::fs::symlink(&current, &alias).unwrap();
    reject(Some(alias.as_os_str()), "resolve");
    let hard_link = setup.workspace().join("hard-link");
    fs::hard_link(&current, &hard_link).unwrap();
    reject(Some(hard_link.as_os_str()), "hard link");
}

fn script(setup: &Setup, name: &str, steps: Value) {
    write_json(&setup.workspace().join(name), &json!({"steps": steps}));
}

fn seed(setup: &Setup, older: &Path) -> String {
    let mut command = setup.fiber_at(older, &["ask", "seed"]);
    command.current_dir(setup.workspace());
    let output = run_to_exit(setup.deadline.start_wait(), "older fiber ask seed", command);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let lines = complete_lines(&String::from_utf8(output.stdout).unwrap());
    lines[0]["session_id"].as_str().unwrap().to_owned()
}

fn stdout(child: &mut Child) -> mpsc::Receiver<String> {
    let out = child.stdout.take().unwrap();
    let (send, lines) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(out).lines() {
            if send.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    lines
}

fn event(lines: &mpsc::Receiver<String>, kind: &str, deadline: Deadline) {
    let wait = deadline.start_wait();
    loop {
        let text = wait.recv_or_fail(lines, kind);
        let line: Value = serde_json::from_str(&text).unwrap();
        if line["kind"] == kind {
            return;
        }
    }
}

fn reap(mut child: Child, deadline: Deadline) -> std::process::ExitStatus {
    let (send, result) = mpsc::channel();
    thread::spawn(move || {
        drop(send.send(child.wait()));
    });
    deadline
        .start_wait()
        .recv_or_fail(&result, "older session exit")
        .unwrap()
}

/// A caught panic's message: a wait panics with a formatted string, so
/// either string shape reads.
fn keeper_wait_message(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else {
        "the older keeper socket wait failed".to_owned()
    }
}

/// The session's directory, searched for, not derived: the older build names
/// its project folder differently from the current one.
fn session_directory(home: &Path, id: &str) -> Option<PathBuf> {
    fs::read_dir(home.join("projects"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|project| project.path().join("sessions").join(id))
        .find(|session| session.is_dir())
}

/// A watch on the crash session's keeper, armed while it is alive, so a
/// timeout can say how it ended and who held `session.lock`. A failed lookup
/// is text for the timeout message.
fn keeper_watch(home: &Path, id: &str, lookup_bound: Duration) -> Result<fakes::ExitWatch, String> {
    let pids = fakes::matching(&format!("keeper --id {id}"), lookup_bound)
        .map_err(|error| format!("keeper lookup before the kill failed: {error}"))?;
    let &[pid] = pids.as_slice() else {
        return Err(format!(
            "keeper lookup before the kill matched {pids:?}, not one process"
        ));
    };
    let session = session_directory(home, id)
        .ok_or_else(|| "session directory not found before the kill".to_owned())?;
    Ok(fakes::ExitWatch::arm(pid, session.join("session.lock")))
}

/// How far the keeper's takeover got, read from the crashed session's
/// directory. The older keeper's stderr is discarded and its exit status is
/// not the test's to read, so these two files are what says where it ended:
/// `session.lock` names the last holder that did not release it, and the log
/// holds `keeper_started` once the keeper opened it and `keeper_bound` once
/// its socket was bound (`docs/tools.md`, "The keeper").
fn keeper_takeover_evidence(home: &Path, id: &str) -> String {
    let Some(session) = session_directory(home, id) else {
        return "session directory not found".to_owned();
    };
    let lock = match fs::read_to_string(session.join("session.lock")) {
        Ok(label) => format!("{:?}", label.trim_end()),
        Err(error) => format!("unreadable: {error}"),
    };
    let markers = match fs::read_to_string(session.join("events.jsonl")) {
        Ok(log) => ["keeper_started", "keeper_bound"]
            .map(|kind| {
                let found = log.contains(&format!("\"kind\":\"{kind}\""));
                format!("{kind}={found}")
            })
            .join(" "),
        Err(error) => format!("log unreadable: {error}"),
    };
    format!("session.lock={lock}; {markers}")
}

#[test]
fn keeper_takeover_evidence_reports_what_the_session_directory_holds() {
    let setup = Setup::new();
    let home = setup.home();
    let id = "s_crashed";
    assert_eq!(
        keeper_takeover_evidence(&home, id),
        "session directory not found"
    );

    // Another session's directory in the first project is not this one's.
    fs::create_dir_all(home.join("projects/a/sessions/s_other")).unwrap();
    let session = home.join("projects/b/sessions").join(id);
    fs::create_dir_all(&session).unwrap();
    let missing = keeper_takeover_evidence(&home, id);
    assert!(
        missing.starts_with("session.lock=unreadable: "),
        "{missing}"
    );
    assert!(missing.contains("; log unreadable: "), "{missing}");

    fs::write(session.join("session.lock"), "keeper 42\n").unwrap();
    for (log, markers) in [
        ("", "keeper_started=false keeper_bound=false"),
        (
            "{\"kind\":\"keeper_started\"}\n",
            "keeper_started=true keeper_bound=false",
        ),
        (
            "{\"kind\":\"keeper_started\"}\n{\"kind\":\"keeper_bound\"}\n",
            "keeper_started=true keeper_bound=true",
        ),
    ] {
        fs::write(session.join("events.jsonl"), log).unwrap();
        assert_eq!(
            keeper_takeover_evidence(&home, id),
            format!("session.lock=\"keeper 42\"; {markers}")
        );
    }
}

/// Timeout context for the older-keeper socket wait, gathered once after the
/// wait expired: whether a keeper for `crash_id` is alive or gone, the socket path it
/// was given and whether that path exists, and the time from the crash
/// session's spawn and from the wait's start. The single `matching` lookup
/// is the only process started here, bounded by the test deadline's
/// remainder; the liveness probes start none.
fn keeper_socket_diagnostics(
    crash_id: &str,
    keeper_socket: &Path,
    crash_spawned: Instant,
    keeper_wait_started: Instant,
    lookup_bound: Duration,
) -> String {
    let keeper = match fakes::matching(&format!("keeper --id {crash_id}"), lookup_bound) {
        Ok(pids) if !pids.is_empty() => pids
            .iter()
            .map(|pid| {
                if fakes::pid_alive(*pid) {
                    format!("alive pid={pid}")
                } else {
                    format!("gone pid={pid}")
                }
            })
            .collect::<Vec<_>>()
            .join(", "),
        Ok(_) => "gone (no matching keeper process)".to_owned(),
        Err(error) => format!("keeper lookup failed: {error}"),
    };
    format!(
        "keeper {keeper}; socket path={} exists={}; elapsed since crash spawn={:?}; elapsed waiting for keeper socket={:?}",
        keeper_socket.display(),
        keeper_socket.exists(),
        SystemClock.now().saturating_duration_since(crash_spawned),
        SystemClock
            .now()
            .saturating_duration_since(keeper_wait_started),
    )
}

#[test]
fn current_stop_stops_a_part_one_session_and_keeper() {
    let value = std::env::var_os("FIBER_OLDER_BIN");
    let older = older_binary(value.as_deref()).unwrap_or_else(|error| panic!("{error}"));
    let setup = Setup::new();
    script(&setup, "seed.json", json!([{"text": "Ready."}]));
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "scripted/seed.json", "sandbox": {"enabled": false}}),
    );
    let live_id = seed(&setup, &older);
    let crash_id = seed(&setup, &older);
    let keeper_watchdog = fakes::Watchdog::matching(&format!("keeper --id {crash_id}"));
    let live_ready_path = setup.workspace().join("live-ready.fifo");
    let job_ready_path = setup.workspace().join("job-ready.fifo");
    let foreground_ready_path = setup.workspace().join("foreground-ready.fifo");
    for path in [&live_ready_path, &job_ready_path, &foreground_ready_path] {
        fakes::fifo(path);
    }
    let live_ready = fakes::children::Ready::at(&live_ready_path, &|| setup.deadline.left());
    let job_ready = fakes::children::Ready::at(&job_ready_path, &|| setup.deadline.left());
    let foreground_ready =
        fakes::children::Ready::at(&foreground_ready_path, &|| setup.deadline.left());
    let live_hold = setup.workspace().join("live.fifo");
    let job_hold = setup.workspace().join("job.fifo");
    fakes::fifo(&live_hold);
    fakes::fifo(&job_hold);
    let live_command = format!(
        "sh -c 'echo $$ > {}; cat {}'",
        live_ready.path().display(),
        live_hold.display()
    );
    let job_command = format!(
        "sh -c 'echo $$ > {}; cat {}'",
        job_ready.path().display(),
        job_hold.display()
    );
    let foreground = format!(
        "sh -c 'echo $$ > {}; cat {}'",
        foreground_ready.path().display(),
        live_hold.display()
    );
    script(
        &setup,
        "live.json",
        json!([
            {"tool_calls": [{"name": "shell", "arguments": {"command": live_command}}]}
        ]),
    );
    script(
        &setup,
        "job.json",
        json!([
            {"tool_calls": [{"name": "shell", "arguments": {"command": job_command, "run_in_background": true}}]},
            {"tool_calls": [{"name": "shell", "arguments": {"command": foreground}}]}
        ]),
    );
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n{}\n{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": live_command}),
            json!({"decision": "allow", "tool": "shell", "prefix": job_command}),
            json!({"decision": "allow", "tool": "shell", "prefix": foreground}),
        ),
    )
    .unwrap();
    let mut live = setup.fiber_at(
        &older,
        &[
            "ask",
            "--resume",
            &live_id,
            "--model",
            "scripted/live.json",
            "run",
        ],
    );
    live.current_dir(setup.workspace());
    let (mut live, live_watchdog) = spawn_watched(&mut live);
    let live_guard = KillGroup(live.id());
    let live_lines = stdout(&mut live);
    event(&live_lines, "tool_call_started", setup.deadline);
    let live_tool = live_ready.wait(setup.deadline.start_wait())[0];
    let live_tool_guard = KillGroup(live_tool);
    let live_socket = setup.session_socket(&live_id);
    let accepting = live_socket.clone();
    fakes::wait_until(
        "live older session socket accepting",
        setup.deadline.start_wait(),
        move || UnixStream::connect(&accepting).is_ok(),
    );

    // The keeper's spawn instant is approximated: the keeper starts inside
    // the older session's startup, so the timeout counts from the crash
    // session's spawn.
    let crash_spawned = SystemClock.now();
    let mut crash = setup.fiber_at(
        &older,
        &[
            "ask",
            "--resume",
            &crash_id,
            "--model",
            "scripted/job.json",
            "run",
        ],
    );
    crash.current_dir(setup.workspace());
    let (mut crash, crash_watchdog) = spawn_watched(&mut crash);
    let crash_group = crash.id();
    let crash_guard = KillGroup(crash_group);
    let crash_lines = stdout(&mut crash);
    event(&crash_lines, "job_started", setup.deadline);
    let job = job_ready.wait(setup.deadline.start_wait())[0];
    let foreground_group = foreground_ready.wait(setup.deadline.start_wait())[0];
    let foreground_guard = KillGroup(foreground_group);
    assert!(job > 1, "the job records a nonzero, signal-safe group id");
    let job_guard = KillGroup(job);
    assert!(
        group_has_live_members(job),
        "the job group is alive before the crash"
    );
    let keeper_watch = keeper_watch(&setup.home(), &crash_id, setup.deadline.left());
    let killed = SystemClock.now();
    fakes::kill_group(crash_group, "KILL").unwrap();
    let keeper_observer = keeper_watch.map(|watch| watch.observe(killed));
    assert!(!reap(crash, setup.deadline).success());
    assert!(fakes::group_empties(
        crash_group,
        setup.deadline.start_wait()
    ));
    std::mem::forget(crash_guard);
    crash_watchdog.stand_down(setup.deadline.cleanup_phase());
    let keeper_socket = setup.session_socket(&crash_id);
    let accepting = keeper_socket.clone();
    let keeper_wait = setup.deadline.start_wait();
    let keeper_wait_started = SystemClock.now();
    let waited = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        fakes::wait_until("older keeper socket accepting", keeper_wait, move || {
            UnixStream::connect(&accepting).is_ok()
        });
    }));
    if let Err(payload) = waited {
        // Once, after expiry only: the poll itself starts no process. The
        // single lookup below is bounded by the test deadline's remainder,
        // never a fresh wait, and a snapshot panic cannot hide the timeout.
        let original = keeper_wait_message(&payload);
        let lookup_bound = setup.deadline.left();
        let diagnostics = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            keeper_socket_diagnostics(
                &crash_id,
                &keeper_socket,
                crash_spawned,
                keeper_wait_started,
                lookup_bound,
            )
        }))
        .unwrap_or_else(|_| "timeout diagnostics unavailable (snapshot panicked)".to_owned());
        let takeover = keeper_takeover_evidence(&setup.home(), &crash_id);
        let end = keeper_observer.map_or_else(|error| error, fakes::Observing::report);
        panic!("{original}\nkeeper diagnostics: {diagnostics}; {takeover}; {end}");
    }
    assert!(
        live_socket.exists(),
        "the live session socket existed before stop"
    );
    assert!(
        keeper_socket.exists(),
        "the keeper socket existed before stop"
    );
    assert!(
        group_has_live_members(job),
        "the keeper retains the running job"
    );

    let output = run_to_exit(
        setup.deadline.start_wait(),
        "current fiber stop",
        setup.fiber(&["stop"]),
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = String::from_utf8_lossy(&output.stdout);
    for category in ["1 session", "keeper", "hub"] {
        assert!(output.contains(category), "missing {category} in {output}");
    }
    wait_for_path_gone(
        setup.deadline.start_wait(),
        &live_socket,
        "older session socket removal",
    );
    wait_for_path_gone(
        setup.deadline.start_wait(),
        &keeper_socket,
        "older keeper socket removal",
    );
    wait_for_path_gone(
        setup.deadline.start_wait(),
        &setup.hub_socket(),
        "transient hub socket removal",
    );
    fakes::wait_until(
        "keeper-held job group empty",
        setup.deadline.start_wait(),
        move || !group_has_live_members(job),
    );
    std::mem::forget(job_guard);
    drop(foreground_guard);
    keeper_watchdog.stand_down(setup.deadline.cleanup_phase());
    drop(live_guard);
    drop(live_tool_guard);
    let _status = reap(live, setup.deadline);
    live_watchdog.stand_down(setup.deadline.cleanup_phase());
}
