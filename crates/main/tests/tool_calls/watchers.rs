//! Binary-level tests of the session-end watcher drain (`docs/testing.md`,
//! "Levels"): the built `fiber` runs in its own process group with its own
//! `FIBER_HOME`, holding an ordinary provider whose base URL is the fake
//! server, and `fiber ask` runs to its exit under the test's deadline.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;
use std::path::Path;
use std::process::Output;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

#[cfg(target_os = "macos")]
use std::os::unix::process::CommandExt as _;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};

use fakes::{ProviderServer, RequestMark, Response};
use serde_json::{Value, json};
use support::{
    KillGroup, Setup, expired, function_call, hello, is_status, run_to_exit, spawn_watched, stream,
    text_reply,
};

/// Runs `fiber ask` with `args` to its exit: its exit code, parsed stdout
/// lines and stderr text. The exit wait gets its own bound, minted here,
/// so one slow step does not use up a later step's time.
fn run_ask(setup: &Setup, args: &[&str]) -> (Option<i32>, Vec<Value>, String) {
    let mut command = setup.fiber(args);
    command.current_dir(setup.workspace());
    let wait = setup.deadline.start_wait();
    let output = run_to_exit(wait, &format!("fiber {} to exit", args.join(" ")), command);
    let lines = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter(|line| !is_status(line))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    (
        output.status.code(),
        lines,
        String::from_utf8(output.stderr).unwrap(),
    )
}

/// The session's log file, from the ask's first stdout line.
fn events_file(setup: &Setup, lines: &[Value]) -> std::path::PathBuf {
    let workspace = fs::canonicalize(setup.root.path().join("w")).unwrap();
    let key = log::project_key(&workspace);
    setup
        .home()
        .join("projects")
        .join(key)
        .join("sessions")
        .join(lines[0]["session_id"].as_str().unwrap())
        .join("events.jsonl")
}

/// A failing session-end watcher writes its data-directory file and prints
/// under `fiber_exited`: the drain collects the failure for stderr in every
/// session instead of a notice, and seal-passing writes still land.
#[test]
fn a_failing_session_end_watcher_writes_its_data_directory_and_prints_under_fiber_exited() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    let sentinel = setup.workspace().join("sentinel");
    setup.lua(
        "watched",
        &format!(
            "fiber.watch({{\"fiber_exited\"}}, {{ timeout = 2000, run = function(ev) local dir = host.data_dir(\"machine\") host.fs.write(dir .. \"/drained\", \"drained:\" .. ev.kind) host.fs.write({sentinel:?}, dir) error(\"boom\") end }})"
        ),
    );
    let (code, _, stderr) = run_ask(&setup, &["ask", "hi"]);
    assert_eq!(code, Some(0));
    // Under `fiber_exited` the failing watcher is named with its failure.
    assert!(
        stderr.contains("fiber.test/watched")
            && stderr.contains("watcher:0")
            && stderr.contains("boom"),
        "{stderr:?}"
    );
    // Its seal-passing write landed in its machine data directory.
    let dir = fs::read_to_string(&sentinel).unwrap();
    assert_eq!(
        fs::read_to_string(std::path::Path::new(&dir).join("drained")).unwrap(),
        "drained:fiber_exited"
    );
}

/// A watcher subscribed only to the final turn still reports its timeout,
/// even though no later subscribed event remains for the drain to replay.
#[test]
fn a_fifo_stuck_final_turn_watcher_reports_its_failure() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    let blocked = setup.workspace().join("blocked.fifo");
    fakes::fifo(&blocked);
    let healthy_done = setup.workspace().join("healthy-done");
    setup.lua(
        "a-stuck",
        &format!(
            "fiber.watch({{\"turn_completed\"}}, {{ timeout = 1000, run = function() host.fs.read({blocked:?}) end }})"
        ),
    );
    setup.lua(
        "z-healthy",
        &format!(
            "fiber.watch({{\"fiber_exited\"}}, {{ timeout = 5000, run = function(ev) host.fs.write({healthy_done:?}, ev.kind) end }})"
        ),
    );
    let (code, _, stderr) = run_ask(&setup, &["ask", "hi"]);
    assert_eq!(code, Some(0), "{stderr:?}");
    assert_eq!(fs::read_to_string(&healthy_done).unwrap(), "fiber_exited");
    let failures: Vec<_> = stderr
        .lines()
        .filter(|line| line.contains("failed at session end"))
        .collect();
    assert_eq!(failures.len(), 1, "one final-turn failure: {stderr:?}");
    assert!(
        failures[0].contains("fiber.test/a-stuck") && failures[0].contains("watcher:0"),
        "{failures:?}"
    );
}

/// A timer blocked in an uninterruptible read cannot hold up the watcher
/// queued behind it or prevent another extension's final watcher from running.
#[test]
fn a_fifo_stuck_timer_does_not_hold_the_session_end_drain() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    let blocked = setup.workspace().join("timer.fifo");
    fakes::fifo(&blocked);
    let entered = setup.workspace().join("timer-entered.fifo");
    fakes::fifo(&entered);
    let healthy_done = setup.workspace().join("healthy-timer-done");
    setup.lua(
        "a-stuck-timer",
        &format!(
            r#"fiber.watch({{"turn_started"}}, {{ timeout = 5000, run = function()
  host.after(0, function() host.fs.write({entered:?}, "entered\n") host.fs.read({blocked:?}) end, {{ timeout = 1000 }})
  host.exec("sh", {{"-c", "read _ < \"$1\"", "timer-signal", {entered:?}}})
end }})
fiber.watch({{"turn_completed"}}, {{ timeout = 5000, run = function() end }})"#
        ),
    );
    setup.lua(
        "z-healthy",
        &format!(
            "fiber.watch({{\"fiber_exited\"}}, {{ timeout = 5000, run = function(ev) host.fs.write({healthy_done:?}, ev.kind) end }})"
        ),
    );
    server.hold();
    let (opened, writer) = mpsc::channel();
    thread::spawn(move || {
        let _sent = opened.send(fs::OpenOptions::new().write(true).open(blocked));
    });
    let ((code, _, stderr), writer) = thread::scope(|scope| {
        let ask = scope.spawn(|| run_ask(&setup, &["ask", "hi"]));
        // Keep the model held until the timer is inside its native read,
        // not merely armed or finished writing its entry signal.
        let opened = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN).recv(&writer);
        server.release();
        let writer = opened
            .expect("the timer opened the FIFO for reading")
            .unwrap();
        (ask.join().unwrap(), writer)
    });
    assert_eq!(code, Some(0), "{stderr:?}");
    assert_eq!(fs::read_to_string(&healthy_done).unwrap(), "fiber_exited");
    for index in [0, 1] {
        let prefix =
            format!("fiber: fiber.test/a-stuck-timer watcher:{index} failed at session end:");
        let failures: Vec<_> = stderr
            .lines()
            .filter(|line| line.starts_with(&prefix))
            .collect();
        assert_eq!(failures.len(), 1, "{stderr:?}");
        assert!(failures[0].contains("timer 0"), "{stderr:?}");
    }
    drop(writer);
}

/// The project's sessions directory, through the canonical workspace,
/// as the project key names it.
fn sessions_dir(setup: &Setup) -> std::path::PathBuf {
    let workspace = fs::canonicalize(setup.workspace()).unwrap();
    let key = log::project_key(&workspace);
    setup.home().join("projects").join(key).join("sessions")
}

/// The marker file's bytes, or its absence: a partially written watcher's
/// write shows here as fewer bytes than a full run wrote.
fn marker_state(marker: &std::path::Path) -> String {
    match fs::read(marker) {
        Ok(bytes) => format!("present {} bytes: {bytes:?}", bytes.len()),
        Err(error) => format!("absent ({error})"),
    }
}

/// The tail of this test's sole session `events.jsonl`
/// (`docs/extensions.md`, "When a session ends", "When a session ends"): the isolated
/// `FIBER_HOME` holds one project and one session. A watcher timeout notice
/// lands in this log, which tells a timed-out parked run apart from a queued
/// delivery that never arrived; a missing directory or log is itself the
/// state found.
fn events_tail(setup: &Setup) -> String {
    const TAIL_LINES: usize = 20;
    let dir = sessions_dir(setup);
    let ids: Vec<String> = match fs::read_dir(&dir) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(error) => {
            return format!("sessions dir {} unreadable ({error})", dir.display());
        }
    };
    if ids.len() != 1 {
        return format!(
            "sessions dir {} holds {} session(s) [{}]",
            dir.display(),
            ids.len(),
            ids.join(", ")
        );
    }
    let path = dir.join(&ids[0]).join("events.jsonl");
    match fs::read_to_string(&path) {
        Ok(text) => {
            let lines: Vec<&str> = text.lines().collect();
            let start = lines.len().saturating_sub(TAIL_LINES);
            format!(
                "session {}: last {} of {} lines:\n{}",
                ids[0],
                lines.len() - start,
                lines.len(),
                lines[start..].join("\n")
            )
        }
        Err(error) => format!(
            "session {}: {} unreadable ({error})",
            ids[0],
            path.display()
        ),
    }
}

/// Held and model request counts, marker bytes and the session event-log
/// tail: every wait failure names the state it found, so the next sighting
/// tells a timed-out parked run apart from a missing queued delivery. The
/// held count is a snapshot taken before the held server is dropped; the
/// model server stays alive, so its count is read fresh.
fn diagnose(
    setup: &Setup,
    marker: &std::path::Path,
    held_requests: usize,
    model: &ProviderServer,
    model_mark: &RequestMark,
) -> String {
    format!(
        "held requests: {held_requests}, model requests: {}, marker {}: {}, {}",
        model.requests_since(model_mark).len(),
        marker.display(),
        marker_state(marker),
        events_tail(setup)
    )
}

fn ask_process_diagnostic(pid: u32) -> String {
    format!(
        "`fiber ask` process state: {};\n{}",
        ask_process_state(pid),
        ask_threads(pid)
    )
}

#[cfg(target_os = "linux")]
fn linux_process_state(stat: &str) -> Option<String> {
    stat.rsplit_once(')')
        .and_then(|(_, fields)| fields.split_whitespace().next())
        .map(str::to_owned)
}

#[cfg(target_os = "linux")]
fn ask_process_state(pid: u32) -> String {
    let path = format!("/proc/{pid}/stat");
    format!(
        "state from {path}: {:?}",
        fs::read_to_string(&path).map(|stat| linux_process_state(&stat))
    )
}

#[cfg(target_os = "macos")]
fn ask_process_state(pid: u32) -> String {
    let mut command = Command::new("ps");
    command.args(["-o", "stat=", "-p"]).arg(pid.to_string());
    sample_ask_command(pid, "process state", "ps", command)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn ask_process_state(pid: u32) -> String {
    format!("process state for pid {pid} unsupported on this platform")
}

#[cfg(target_os = "linux")]
const THREAD_STATE_LIMIT: usize = 1500;

#[cfg(target_os = "linux")]
fn cap_thread_state(state: String) -> String {
    let mut chars = state.chars();
    let captured: String = chars.by_ref().take(THREAD_STATE_LIMIT).collect();
    if chars.next().is_some() {
        format!("{captured}...")
    } else {
        captured
    }
}

#[cfg(target_os = "linux")]
fn ask_threads(pid: u32) -> String {
    let tasks_path = format!("/proc/{pid}/task");
    let tasks = fs::read_dir(&tasks_path).map(|entries| {
        let mut tids: Vec<u32> = entries
            .flatten()
            .filter_map(|entry| entry.file_name().to_string_lossy().parse().ok())
            .collect();
        tids.sort_unstable();
        tids.into_iter()
            .map(|tid| {
                let task_path = format!("{tasks_path}/{tid}");
                let wchan = fs::read_to_string(format!("{task_path}/wchan"))
                    .map(|text| text.trim().to_owned());
                let stack = fs::read_to_string(format!("{task_path}/stack"));
                format!("task {tid} wchan {wchan:?}\nstack {stack:?}")
            })
            .collect::<Vec<_>>()
            .join("\n")
    });
    cap_thread_state(format!("Linux thread wait state for pid {pid}:\n{tasks:?}"))
}

#[cfg(target_os = "macos")]
fn sample_ask_command(pid: u32, capture: &str, tool: &str, mut command: Command) -> String {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return format!("{tool} {capture} for pid {pid} not started: {error}"),
    };
    let wait_for = format!("capture `fiber ask` {capture} with {tool}");
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        fakes::wait_output(child, &wait_for)
    })) {
        Ok(output) => format!(
            "{tool} {capture} for pid {pid} (exit {}):\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
        Err(_) => format!(
            "{tool} {capture} for pid {pid} failed or exceeded {:?}",
            fakes::MUST_SUCCEED_WITHIN
        ),
    }
}

#[cfg(target_os = "macos")]
fn ask_threads(pid: u32) -> String {
    let mut command = Command::new("/usr/bin/sample");
    command.arg(pid.to_string()).arg("1");
    sample_ask_command(pid, "thread state", "/usr/bin/sample", command)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn ask_threads(pid: u32) -> String {
    format!("thread capture for pid {pid} unsupported on this platform")
}

#[cfg(target_os = "linux")]
#[test]
fn process_state_diagnostic_distinguishes_live_and_zombie_states() {
    assert_eq!(
        linux_process_state("123 (fiber ask) S 1 2 3").as_deref(),
        Some("S")
    );
    assert_eq!(
        linux_process_state("123 (fiber ask (helper)) Z 1 2 3").as_deref(),
        Some("Z")
    );
    assert_eq!(linux_process_state("not a proc stat line"), None);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_thread_diagnostic_reads_per_thread_wait_state() {
    let pid = std::process::id();
    let state = ask_process_state(pid);
    assert!(state.contains("Ok(Some("), "{state}");
    let threads = ask_threads(pid);
    assert!(threads.contains(&format!("task {pid} wchan")), "{threads}");
    assert!(threads.contains("stack"), "{threads}");
    let missing = u32::MAX;
    assert!(ask_process_state(missing).contains("Err("));
    assert!(ask_threads(missing).contains("Err("));
}

#[cfg(target_os = "linux")]
#[test]
fn linux_thread_state_diagnostic_is_capped_at_its_limit() {
    let at_limit = "x".repeat(THREAD_STATE_LIMIT);
    assert_eq!(cap_thread_state(at_limit.clone()), at_limit);
    assert_eq!(
        cap_thread_state("x".repeat(THREAD_STATE_LIMIT + 1)),
        format!("{}...", "x".repeat(THREAD_STATE_LIMIT))
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_process_state_diagnostic_uses_ps() {
    let state = ask_process_state(std::process::id());
    assert!(state.contains("ps process state"), "{state}");
    assert!(state.contains("stdout:\n"), "{state}");
}

/// A parked mid-session offer prints nothing and drains nothing: the drain
/// replays only what the mid-session offer did not already cover, and the
/// cursor the live offer recorded pins exactly that. The model's second
/// reply stays held until the watcher parks, so the session cannot exit
/// before the mid-session run happened.
#[test]
fn a_parked_mid_session_offer_prints_nothing_and_drains_nothing() {
    let setup = Setup::new_with_fm_root();
    let marker = setup.workspace().join("marker");
    // The second call answers at once. The turn stays alive on the held
    // third model response while the mid-session run is awaited, so the
    // session cannot end before every live run printed and the drain can
    // replay none.
    let unblock = "echo hi";
    let model = ProviderServer::start([
        stream(&[
            json!({"type": "response.output_item.done", "item": {
                "type": "message", "content": [{"type": "output_text", "text": "one"}]}}),
            function_call("call_1", "shell", &json!({"command": "echo hi"})),
            json!({"type": "response.completed", "response": {
                "id": "resp_1", "status": "completed",
                "usage": {"input_tokens": 10, "output_tokens": 3}}}),
        ]),
        stream(&[
            json!({"type": "response.output_item.done", "item": {
                "type": "message", "content": [{"type": "output_text", "text": "two"}]}}),
            function_call("call_2", "shell", &json!({"command": unblock})),
            json!({"type": "response.completed", "response": {
                "id": "resp_2", "status": "completed",
                "usage": {"input_tokens": 10, "output_tokens": 3}}}),
        ]),
        text_reply("three"),
    ])
    .unwrap();
    model.hold_from(2, fakes::deadline::BUDGET);
    setup.provider(&model);
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": "echo hi"})
        ),
    )
    .unwrap();
    let held = ProviderServer::start([]).unwrap();
    held.hold();
    let held_mark = held.mark();
    let held_url = held.url();
    setup.lua(
        "parked",
        &format!(
            "fiber.watch({{\"text_completed\"}}, {{ timeout = 2000, run = function(ev) local ok, old = pcall(host.fs.read, {marker:?}) if not ok then old = \"\" end host.fs.write({marker:?}, old .. \"run\\n\") host.http({{ url = \"{held_url}\" }}) end }})"
        ),
    );
    let mut command = setup.fiber(&["ask", "hi"]);
    command.current_dir(setup.workspace());
    let model_mark = model.mark();
    let (child, watchdog) = spawn_watched(&mut command);
    let group = child.id();
    let guard = KillGroup(group);
    // The thread holds no bound: the exit wait mints its own after the final
    // release, so the spawn does not start its clock.
    let (done_tx, done_rx) = mpsc::channel();
    thread::spawn(move || {
        let _ignored = done_tx.send(child.wait_with_output());
    });
    // The first run parked on the held server; the mid-session run happened
    // exactly once. This wait's bound is minted here; the held fake's own
    // limit outlasts it, so the fake's 500 never fires first.
    let park_wait = setup.deadline.start_wait();
    if !held.await_requests(1, park_wait) {
        panic!(
            "waited for the watcher to park mid-session; {}",
            diagnose(
                &setup,
                &marker,
                held.requests_since(&held_mark).len(),
                &model,
                &model_mark
            )
        );
    }
    // `docs/extensions.md`, "When a session ends" ("When a session ends"): the drain replays
    // each watcher's `(cursor, end]` range, one run per line, so one parked
    // run means one marker line. The read fails with the same diagnostic
    // payload the assertion carries, so a missing marker names the state.
    let parked = match fs::read_to_string(&marker) {
        Ok(text) => text,
        Err(error) => panic!(
            "the parked run's marker line was unreadable ({error}); {}",
            diagnose(
                &setup,
                &marker,
                held.requests_since(&held_mark).len(),
                &model,
                &model_mark
            )
        ),
    };
    assert_eq!(
        parked,
        "run\n",
        "the watcher parked exactly once; {}",
        diagnose(
            &setup,
            &marker,
            held.requests_since(&held_mark).len(),
            &model,
            &model_mark
        )
    );
    // Free exactly one held model response while the hold stays on, so the
    // third request stays held. Only the second request can be waiting: the
    // first was answered at once and the third is unsent until stream 2 is
    // consumed and call_2 returns (`docs/loop.md`, "One step").
    model.release_one();
    // The third model request proves stream 2 was consumed and call_2 ran
    // while the ask stays alive. Its bound is minted here.
    let model_wait = setup.deadline.start_wait();
    if !model.await_requests(3, model_wait) {
        panic!(
            "waited for the third model request after the model permit, proving stream 2 was consumed and call_2 ran while the ask stays alive; {}",
            diagnose(
                &setup,
                &marker,
                held.requests_since(&held_mark).len(),
                &model,
                &model_mark
            )
        );
    }
    // Free every held callback: if the first run is still parked it ends
    // here, and if it already timed out the second run already parked. Both
    // orders reach the held second request while the third model request
    // stays held, which proves live execution: the ask cannot exit and the
    // drain cannot run while the third model request stays held.
    held.release();
    // The mid-session run's held request proves it executed live, not as a
    // drain replay. Its bound is minted here. Marker bytes ride in the
    // wait-failure diagnostics; no mid-session marker count is asserted.
    let held_wait = setup.deadline.start_wait();
    if !held.await_requests(2, held_wait) {
        panic!(
            "waited for the mid-session run's held request while the third model response stays held; {}",
            diagnose(
                &setup,
                &marker,
                held.requests_since(&held_mark).len(),
                &model,
                &model_mark
            )
        );
    }
    // Freeing the last held model response lets the turn end: the queued
    // offer executes once live while the turn waits on it, so both live
    // runs print before the exit and the drain replays neither.
    model.release();
    let held_requests_at_release = held.requests_since(&held_mark).len();
    // Keep the server listening until the final live offer has completed;
    // dropping it here can turn that offer into a post-seal connection error.
    // The exit wait's bound is minted here, after the final release.
    let completion_wait = setup.deadline.start_wait();
    let output = match completion_wait.recv(&done_rx) {
        Ok(output) => output.unwrap(),
        // The state text is built before the kill, so it names what was found.
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let process = ask_process_diagnostic(group);
            expired(
                completion_wait,
                group,
                &done_rx,
                &format!(
                    "`fiber ask` to exit; {}; {process}",
                    diagnose(
                        &setup,
                        &marker,
                        held_requests_at_release,
                        &model,
                        &model_mark
                    )
                ),
            )
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!(
            "the sender for `fiber ask` to exit hung up before sending; {}",
            diagnose(
                &setup,
                &marker,
                held_requests_at_release,
                &model,
                &model_mark
            )
        ),
    };
    drop(held);
    assert!(
        !fakes::group_alive(group),
        "`fiber ask` left a process in its group behind"
    );
    // The group is empty: skip the guard's kill and tell the watchdog to
    // exit without signalling.
    std::mem::forget(guard);
    watchdog.stand_down(completion_wait.cleanup_phase());
    assert!(output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        !stderr.contains("failed at session end"),
        "the drain printed nothing: {stderr:?}"
    );
    // Every live run executed; the drain replayed none
    // (`docs/extensions.md`, "When a session ends", "When a session ends": one run per
    // watcher per line in `(cursor, end]`, so the two queued offers plus the
    // parked run mean three marker lines and no drain replay).
    let drained = match fs::read_to_string(&marker) {
        Ok(text) => text,
        Err(error) => panic!(
            "the final marker was unreadable ({error}); {}",
            diagnose(
                &setup,
                &marker,
                held_requests_at_release,
                &model,
                &model_mark
            )
        ),
    };
    assert_eq!(
        drained,
        "run\nrun\nrun\n",
        "every live run executed and the drain replayed none; {}",
        diagnose(
            &setup,
            &marker,
            held_requests_at_release,
            &model,
            &model_mark
        )
    );
}

/// An ephemeral kind the turn never appends replays nothing post-exit: the
/// last line stays `fiber_exited`, and the watcher's run never happens.
#[test]
fn an_unappended_ephemeral_kind_replays_nothing_post_exit() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    let marker = setup.workspace().join("marker");
    setup.lua(
        "quiet",
        &format!(
            "fiber.watch({{\"tool_call_delta\"}}, {{ timeout = 2000, run = function(ev) host.fs.write({marker:?}, \"replayed\") end }})"
        ),
    );
    let (code, lines, stderr) = run_ask(&setup, &["ask", "hi"]);
    assert_eq!(code, Some(0), "{stderr:?}");
    assert!(!marker.exists(), "nothing replayed the unappended kind");
    let events = fs::read_to_string(events_file(&setup, &lines)).unwrap();
    let last: Value = serde_json::from_str(events.lines().last().unwrap()).unwrap();
    assert_eq!(last["kind"], "fiber_exited");
}

struct AskExit {
    group: u32,
    watchdog: fakes::Watchdog,
    guard: KillGroup,
    done: mpsc::Receiver<std::io::Result<Output>>,
}

fn start_ask(setup: &Setup) -> AskExit {
    let mut command = setup.fiber(&["ask", "hi"]);
    command.current_dir(setup.workspace());
    let (child, watchdog) = spawn_watched(&mut command);
    let group = child.id();
    let guard = KillGroup(group);
    let (done_tx, done) = mpsc::channel();
    thread::spawn(move || {
        let _ignored = done_tx.send(child.wait_with_output());
    });
    AskExit {
        group,
        watchdog,
        guard,
        done,
    }
}

fn finish_ask(setup: &Setup, running: AskExit) -> Output {
    let AskExit {
        group,
        watchdog,
        guard,
        done,
    } = running;
    let wait = setup.deadline.start_wait();
    let output = match wait.recv(&done) {
        Ok(output) => output.unwrap(),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let process = ask_process_diagnostic(group);
            expired(
                wait,
                group,
                &done,
                &format!("`fiber ask` to exit; {process}"),
            )
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("the wait thread of `fiber ask` ended before it exited")
        }
    };
    assert!(
        !fakes::group_alive(group),
        "`fiber ask` left a process in its group behind"
    );
    std::mem::forget(guard);
    watchdog.stand_down(wait.cleanup_phase());
    output
}

fn three_message_model() -> ProviderServer {
    let model = ProviderServer::start([
        stream(&[
            json!({"type": "response.output_item.done", "item": {
                "type": "message", "content": [{"type": "output_text", "text": "one"}]}}),
            function_call("call_1", "shell", &json!({"command": "echo hi"})),
            json!({"type": "response.completed", "response": {
                "id": "resp_1", "status": "completed",
                "usage": {"input_tokens": 10, "output_tokens": 3}}}),
        ]),
        stream(&[
            json!({"type": "response.output_item.done", "item": {
                "type": "message", "content": [{"type": "output_text", "text": "two"}]}}),
            function_call("call_2", "shell", &json!({"command": "echo hi"})),
            json!({"type": "response.completed", "response": {
                "id": "resp_2", "status": "completed",
                "usage": {"input_tokens": 10, "output_tokens": 3}}}),
        ]),
        text_reply("three"),
    ])
    .unwrap();
    model.hold_from(3, fakes::deadline::BUDGET);
    model
}

fn setup_three_message_ask(
    setup: &Setup,
    model: &ProviderServer,
    watcher_url: &str,
    marker: &Path,
) -> AskExit {
    setup.provider(model);
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": "echo hi"})
        ),
    )
    .unwrap();
    setup.lua(
        "third-request",
        &format!(
            "fiber.watch({{\"text_completed\"}}, {{ timeout = 2000, run = function() local ok, old = pcall(host.fs.read, {marker:?}) if not ok then old = \"\" end host.fs.write({marker:?}, old .. \"run\\n\") host.http({{ url = \"{watcher_url}\" }}) end }})"
        ),
    );
    start_ask(setup)
}

fn before_final_message(setup: &Setup, model: &ProviderServer, watcher: &ProviderServer) {
    assert!(
        model.await_requests(3, setup.deadline.start_wait()),
        "waited for the third model request while its response stays held"
    );
    assert!(
        watcher.await_requests(2, setup.deadline.start_wait()),
        "waited for the first two watcher HTTP requests"
    );
    assert!(
        watcher.await_idle(setup.deadline.start_wait()),
        "waited for the first two watcher HTTP responses"
    );
}

fn release_final_message(setup: &Setup, model: &ProviderServer) {
    model.release();
    assert!(
        model.await_idle(setup.deadline.start_wait()),
        "waited for the final model response"
    );
}

fn assert_three_watcher_runs(setup: &Setup, marker: &Path) {
    // `docs/extensions.md`, "When a session ends": "Each watcher runs once per line
    // within its declared timeout." The three `text_completed` lines therefore
    // produce exactly three marker lines.
    assert_eq!(
        fs::read_to_string(marker).unwrap(),
        "run\nrun\nrun\n",
        "each of the three text completions reached its watcher; {}",
        events_tail(setup)
    );
}

fn third_request_to_an_unanswered_server_does_not_strand_exit() {
    let setup = Setup::new_with_fm_root();
    let watcher = ProviderServer::start([
        Response::status(200, "first"),
        Response::status(200, "second"),
        Response::status(200, "held"),
    ])
    .unwrap();
    watcher.hold_from(3, fakes::deadline::BUDGET);
    let marker = setup.workspace().join("marker");
    let model = three_message_model();
    let running = setup_three_message_ask(&setup, &model, &watcher.url(), &marker);
    before_final_message(&setup, &model, &watcher);
    release_final_message(&setup, &model);
    assert!(
        watcher.await_requests(3, setup.deadline.start_wait()),
        "waited for the third watcher HTTP request to be accepted"
    );
    let output = finish_ask(&setup, running);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !watcher.await_idle(fakes::Deadline::after(Duration::ZERO)),
        "the third HTTP response remained unanswered after `fiber ask` exited"
    );
    assert_three_watcher_runs(&setup, &marker);
    watcher.release();
    assert!(
        watcher.await_idle(setup.deadline.start_wait()),
        "waited for the held HTTP response to release during cleanup"
    );
}

fn third_request_to_a_partial_close_does_not_strand_exit() {
    let setup = Setup::new_with_fm_root();
    let watcher = ProviderServer::start([
        Response::status(200, "first"),
        Response::status(200, "second"),
        Response::stall(200, b"partial".to_vec(), 100),
    ])
    .unwrap();
    let marker = setup.workspace().join("marker");
    let model = three_message_model();
    let running = setup_three_message_ask(&setup, &model, &watcher.url(), &marker);
    before_final_message(&setup, &model, &watcher);
    release_final_message(&setup, &model);
    assert!(
        watcher.await_requests(3, setup.deadline.start_wait()),
        "waited for the third watcher HTTP request to be accepted"
    );
    assert!(
        watcher.await_partial(1, setup.deadline.start_wait()),
        "waited for the third watcher HTTP response's partial body"
    );
    let output = finish_ask(&setup, running);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        watcher.await_closed(1, setup.deadline.start_wait()),
        "waited for the third watcher HTTP request's partial response to close"
    );
    assert_three_watcher_runs(&setup, &marker);
}

fn third_request_to_a_refused_server_does_not_strand_exit() {
    let setup = Setup::new_with_fm_root();
    let watcher = ProviderServer::start([
        Response::status(200, "first"),
        Response::status(200, "second"),
    ])
    .unwrap();
    let watcher_url = watcher.url();
    let marker = setup.workspace().join("marker");
    let model = three_message_model();
    let running = setup_three_message_ask(&setup, &model, &watcher_url, &marker);
    before_final_message(&setup, &model, &watcher);
    drop(watcher);
    release_final_message(&setup, &model);
    let output = finish_ask(&setup, running);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_three_watcher_runs(&setup, &marker);
}

/// Checks the third watcher HTTP request at session exit against a server
/// that leaves it unanswered, closes it part way, or has already stopped.
#[test]
fn the_third_watcher_http_shutdown_outcomes_do_not_strand_fiber_ask() {
    third_request_to_an_unanswered_server_does_not_strand_exit();
    third_request_to_a_partial_close_does_not_strand_exit();
    third_request_to_a_refused_server_does_not_strand_exit();
}

fn fiber_exited_log(sessions: &Path) -> Option<(std::path::PathBuf, String)> {
    let entries: Vec<_> = fs::read_dir(sessions).ok()?.flatten().collect();
    let [session] = entries.as_slice() else {
        return None;
    };
    let path = session.path().join("events.jsonl");
    let text = fs::read_to_string(&path).ok()?;
    let last = serde_json::from_str::<Value>(text.lines().last()?).ok()?;
    (last["kind"] == "fiber_exited").then_some((path, text))
}

/// A stuck Lua C matcher keeps a live watcher busy across `fiber_exited`.
/// The marker proves the `turn_completed` delivery started first. The durable
/// `fiber_exited` line remains last and one failure is reported on stderr
/// (`docs/extensions.md`, "When a session ends"; `docs/testing.md`, "Event
/// streams"). A second extension still drains its watcher.
#[test]
fn a_c_stuck_session_end_watcher_does_not_strand_fiber_ask() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    let stuck_started = setup.workspace().join("stuck-started");
    let healthy_done = setup.workspace().join("healthy-done");
    setup.lua(
        "a-stuck",
        &format!(
            "fiber.watch({{\"turn_completed\", \"fiber_exited\"}}, {{ timeout = 1000, run = function(ev) if ev.kind == \"turn_completed\" then host.fs.write({stuck_started:?}, \"started\") string.find(string.rep(\"a\", 100000), \"a*a*a*a*b\") end end }})"
        ),
    );
    setup.lua(
        "z-healthy",
        &format!(
            "fiber.watch({{\"fiber_exited\"}}, {{ timeout = 5000, run = function(ev) host.fs.write({healthy_done:?}, ev.kind) end }})"
        ),
    );
    let sessions = sessions_dir(&setup);
    let marker = stuck_started.clone();
    let (done_tx, done_rx) = mpsc::channel();

    thread::scope(|scope| {
        let run_setup = &setup;
        scope.spawn(move || {
            let _sent = done_tx.send(run_ask(run_setup, &["ask", "hi"]));
        });
        fakes::wait_until(
            "the session-end watcher to start its C call",
            setup.deadline.start_wait(),
            move || marker.exists(),
        );
        let log_dir = sessions.clone();
        fakes::wait_until(
            "the durable `fiber_exited` line before the stuck watcher",
            setup.deadline.start_wait(),
            move || fiber_exited_log(&log_dir).is_some(),
        );
        let (log_path, closed_log) =
            fiber_exited_log(&sessions).expect("the last durable line is `fiber_exited`");
        let last: Value = serde_json::from_str(closed_log.lines().last().unwrap()).unwrap();
        assert_eq!(last["kind"], "fiber_exited");

        let result = setup
            .deadline
            .start_wait()
            .recv_or_fail(&done_rx, "the bounded `fiber ask` result from `run_ask`");
        let (code, lines, stderr) = result;
        assert_eq!(code, Some(0), "{stderr:?}");
        let failures: Vec<&str> = stderr
            .lines()
            .filter(|line| line.contains("failed at session end"))
            .collect();
        assert_eq!(
            failures.len(),
            1,
            "one post-exit watcher failure: {stderr:?}"
        );
        assert!(
            failures[0].contains("fiber.test/a-stuck") && failures[0].contains("watcher:0"),
            "the stuck watcher is named once: {failures:?}"
        );
        assert_eq!(
            fs::read_to_string(&healthy_done).unwrap(),
            "fiber_exited",
            "another extension's session-end watcher completed"
        );
        assert_eq!(
            fs::read_to_string(events_file(&setup, &lines)).unwrap(),
            closed_log,
            "the log has no append after `fiber_exited`"
        );
        assert_eq!(
            fs::read_to_string(log_path).unwrap(),
            closed_log,
            "the same closed log remains unchanged"
        );
    });
}
