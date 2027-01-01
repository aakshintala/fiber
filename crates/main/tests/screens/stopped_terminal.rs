//! Screen regressions for Close all and an explicit `fiber stop`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

mod report;

use crate::support;

use std::fs;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use fakes::ProviderServer;
use report::{Report, record_diagnostics};
use serde_json::{Value, json};
use support::Setup;
use support::pty::Run;

const STOPPED: &str = "Fiber was stopped · send a prompt to start it again";

/// The project's sessions directory.
fn sessions_dir(setup: &Setup) -> PathBuf {
    let workspace = fs::canonicalize(setup.workspace()).unwrap();
    setup
        .home()
        .join("projects")
        .join(log::project_key(&workspace))
        .join("sessions")
}

fn session_ids(setup: &Setup) -> Vec<String> {
    let entries = fs::read_dir(sessions_dir(setup)).unwrap();
    let mut ids: Vec<String> = entries
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    ids.sort();
    ids
}

/// The only session created by one of these screen journeys.
fn only_session(setup: &Setup) -> String {
    let ids = session_ids(setup);
    assert_eq!(ids.len(), 1, "one session: {ids:?}");
    ids[0].clone()
}

/// Starts the terminal and waits for its first usable frame.
fn terminal(setup: &Setup, report: &Report, name: &str) -> Run {
    record_diagnostics(setup);
    let mut run = Run::spawn(setup, 120, 32, &[], &[]);
    report.terminal(&run, name);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    run.ready();
    run
}

/// Runs `fiber stop` and checks its completed stop report.
fn stop_fiber(setup: &Setup, report: &Report) {
    let output = stop(setup, report);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "Stopped 1 session and the hub.\n"
    );
}

/// Runs `fiber stop`, recording when and by which process.
fn stop(setup: &Setup, report: &Report) -> std::process::Output {
    report.stopping();
    support::run_to_exit_noting(
        setup.deadline,
        "fiber stop",
        setup.fiber(&["stop"]),
        |pid| report.client(pid, "fiber stop"),
    )
}

/// The completed session log's final event.
fn assert_exited(setup: &Setup, id: &str) {
    let events = fs::read_to_string(support::session_dir(setup, id).join("events.jsonl")).unwrap();
    let lines = support::complete_lines(&events);
    assert_eq!(
        lines.last().and_then(|line| line["kind"].as_str()),
        Some("fiber_exited"),
        "the last process line closes the session: {lines:?}"
    );
}

/// Waits for this run's hub to stop: its socket goes and its `hub serve`
/// process exits.
fn reap_hub(setup: &Setup, what: &str) {
    support::pty::until_hub_exits(setup.deadline, &setup.hub_socket(), &setup.home(), what);
}

/// Stops whatever runs and reaps the hub: `fiber stop` must find the
/// resumed session and the hub it started.
fn stop_and_reap(setup: &Setup, report: &Report, what: &str) {
    stop_fiber(setup, report);
    reap_hub(setup, what);
}

/// No process start follows the session's first `fiber_exited`: nothing
/// resumed it after the stop.
fn assert_not_resumed(setup: &Setup, id: &str) {
    let events = fs::read_to_string(support::session_dir(setup, id).join("events.jsonl")).unwrap();
    let lines = support::complete_lines(&events);
    let exit = lines
        .iter()
        .position(|line| line["kind"] == "fiber_exited")
        .unwrap_or_else(|| panic!("{id} logged its exit: {lines:?}"));
    let resumed: Vec<&Value> = lines
        .iter()
        .skip(exit)
        .filter(|line| line["kind"] == "fiber_started")
        .collect();
    assert!(
        resumed.is_empty(),
        "nothing resumed {id} after its exit: {resumed:?}"
    );
}

/// Waits until the same session has written its next process-start line.
fn wait_for_process_runs(setup: &Setup, id: &str, count: usize) {
    let path = support::session_dir(setup, id).join("events.jsonl");
    fakes::wait_until("the session to resume", setup.deadline, move || {
        fs::read_to_string(&path).is_ok_and(|events| {
            events
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|line| line["kind"] == "fiber_started")
                .count()
                >= count
        })
    });
}

/// The state `fiber sessions` reports for `id` while an observer keeps the hub up.
fn listed_state(setup: &Setup, report: &Report, id: &str) -> String {
    let mut command = setup.fiber(&["sessions", "--json", "--all"]);
    command.current_dir(setup.workspace());
    let output = support::run_to_exit_noting(
        setup.deadline,
        "fiber sessions --json --all",
        command,
        |pid| report.client(pid, "fiber sessions"),
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "fiber sessions --json --all: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    for line in stdout.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        if row["id"].as_str() == Some(id) {
            return row["state"].as_str().unwrap().to_owned();
        }
    }
    panic!("fiber sessions --json --all lists {id}: {stdout}");
}

/// Installs a scripted shell call that waits for an approval.
fn configure_approval(setup: &Setup) {
    support::write_json(
        &setup.workspace().join("s.json"),
        &json!({"steps": [{"tool_calls": [{"name": "shell", "arguments": {"command": "printf approval"}}]}]}),
    );
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "scripted/s.json", "hub": {"idle_exit_ms": 200}}),
    );
    let project = worktree::project(&setup.workspace());
    let key = log::project_key(&project);
    let rules = setup.home().join("projects").join(key).join("rules");
    fs::create_dir_all(rules.parent().unwrap()).unwrap();
    fs::write(
        rules,
        format!(
            "{}\n",
            json!({"decision": "ask", "tool": "shell", "prefix": "printf"})
        ),
    )
    .unwrap();
}

/// The quit overlay's Close all exits sessions in two terminals instead of
/// leaving the other terminal's hub rows idle.
#[test]
fn close_all_exits_every_selected_session_when_one_is_open_elsewhere() {
    let setup = Setup::new();
    let server = ProviderServer::start([
        support::text_reply("First working turn."),
        support::text_reply("Second working turn."),
    ])
    .unwrap();
    setup.provider(&server);
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "hub": {"idle_exit_ms": 1000}}),
    );
    server.hold();
    let report = Report::new(&setup);

    let mut first = terminal(&setup, &report, "the first terminal");
    let first_prompt = first.write(b"work first\r");
    assert!(
        server.await_requests(1, setup.deadline),
        "the first session is working"
    );
    let first_id = only_session(&setup);
    first.wait_screen(first_prompt, "the first working session", |grid| {
        grid.contents.contains("work first") && grid.contents.contains("Esc to interrupt")
    });

    let mut second = terminal(&setup, &report, "the second terminal");
    let _guard = report.guard();
    let second_prompt = second.write(b"work second\r");
    assert!(
        server.await_requests(2, setup.deadline),
        "the second session is working"
    );
    let ids = session_ids(&setup);
    assert_eq!(ids.len(), 2, "two sessions: {ids:?}");
    let second_id = ids
        .into_iter()
        .find(|id| id != &first_id)
        .unwrap_or_else(|| panic!("the second session differs from {first_id}"));
    second.wait_screen(second_prompt, "the second working session", |grid| {
        grid.contents.contains("work second") && grid.contents.contains("Esc to interrupt")
    });

    let quit = first.write(b"\x03\x03");
    first.wait_screen(quit, "the quit question", |grid| {
        grid.contents.contains("Quit")
            && grid.contents.contains("2 sessions working")
            && grid.contents.contains("1 also open elsewhere")
    });
    let close_all = first.write(b"c");
    first.wait_bytes(close_all, b"\x1b[?1049l", "the first terminal restore");

    support::wait_for_path_gone(
        setup.deadline,
        &setup.session_socket(&first_id),
        "the attached Close all session to exit",
    );
    assert_exited(&setup, &first_id);
    assert_eq!(
        listed_state(&setup, &report, &first_id),
        "exited",
        "session {first_id}"
    );

    support::wait_for_path_gone(
        setup.deadline,
        &setup.session_socket(&second_id),
        "the session open in the other terminal to exit",
    );
    assert_exited(&setup, &second_id);
    assert_eq!(
        listed_state(&setup, &report, &second_id),
        "exited",
        "session {second_id}"
    );

    second.write(b"\x03\x03\r");
    let second_output = second.wait();
    assert_eq!(second_output.status.code(), Some(0));
    let first_output = first.wait();
    assert_eq!(first_output.status.code(), Some(0));

    // Nothing is left to stop: a session the terminals resumed after Close
    // all would be counted here. The hub may already have idled out.
    let output = stop(&setup, &report);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout == "Stopped 0 sessions and the hub.\n" || stdout == "Nothing running.\n",
        "no session survived Close all: {stdout}"
    );
    reap_hub(&setup, "the idle hub to stop");
    assert_not_resumed(&setup, &first_id);
    assert_not_resumed(&setup, &second_id);
}

/// An active turn, its conversation and a draft survive `fiber stop`. One
/// Enter after the stop resumes the same session and starts the draft's turn.
#[test]
fn fiber_stop_during_an_active_turn_waits_for_a_prompt() {
    let setup = Setup::new();
    let server = ProviderServer::start([
        support::text_reply("First answer."),
        support::text_reply("Second answer."),
        support::text_reply("Third answer."),
    ])
    .unwrap();
    setup.provider(&server);
    server.hold();
    let report = Report::new(&setup);
    let mut run = terminal(&setup, &report, "the terminal");
    let _guard = report.guard();

    let first = run.write(b"first\r");
    assert!(
        server.await_requests(1, setup.deadline),
        "the first turn reaches the provider"
    );
    let id = only_session(&setup);
    server.release_one();
    run.wait_screen(first, "the first completed answer", |grid| {
        grid.contents.contains("First answer.") && grid.contents.contains("completed")
    });
    assert!(
        server.await_idle(setup.deadline),
        "the first provider response attempt finishes"
    );

    let second = run.write(b"second\r");
    assert!(
        server.await_requests(2, setup.deadline),
        "the second turn reaches the provider"
    );
    run.wait_screen(second, "the second working turn", |grid| {
        grid.contents.contains("second") && grid.contents.contains("Esc to interrupt")
    });
    let draft = run.write(b"draft text");
    run.wait_screen(draft, "the unsubmitted draft", |grid| {
        grid.contents.contains("draft text")
    });

    stop_fiber(&setup, &report);
    server.release_one();
    assert!(
        server.await_idle(setup.deadline),
        "the stopped provider response attempt finishes"
    );
    let stopped = run.wait_screen(draft, "the final stop banner", |grid| {
        grid.contents.contains(STOPPED)
            && grid.contents.contains("First answer.")
            && grid.contents.contains("draft text")
            && grid.contents.contains("interrupted")
    });
    assert!(
        // settled: `stopped` is the grid returned by the wait above.
        stopped.contents.contains("second"),
        "the active prompt remains visible"
    );
    reap_hub(&setup, "the stopped hub to exit");
    assert!(
        UnixStream::connect(setup.hub_socket()).is_err(),
        "the hub stays stopped"
    );
    assert!(
        UnixStream::connect(setup.session_socket(&id)).is_err(),
        "the session stays exited"
    );
    assert_exited(&setup, &id);
    assert_not_resumed(&setup, &id);

    let prompt = run.write(b"\r");
    wait_for_process_runs(&setup, &id, 2);
    assert!(
        server.await_requests(3, setup.deadline),
        "the one Enter starts the draft's turn"
    );
    server.release_one();
    let resumed = run.wait_screen(prompt, "the resumed session's new turn", |grid| {
        grid.contents.contains("First answer.")
            && grid.contents.contains("draft text")
            && grid.contents.contains("Third answer.")
            && !grid.contents.contains(STOPPED)
    });
    assert!(
        // settled: `resumed` is the grid returned by the wait above.
        resumed.contents.contains("second"),
        "the prior turn remains in the conversation"
    );
    assert!(
        UnixStream::connect(setup.hub_socket()).is_ok(),
        "the prompt starts the hub"
    );
    assert!(
        UnixStream::connect(setup.session_socket(&id)).is_ok(),
        "the prompt resumes the same session"
    );
    stop_and_reap(&setup, &report, "the replacement hub to exit");
}

/// `/delete`'s question open over the attached session closes when
/// `fiber stop` ends that session, the stopped banner shows over the
/// conversation, and nothing resumes it.
#[test]
fn fiber_stop_with_a_delete_question_does_not_retry() {
    let setup = Setup::new();
    let server = ProviderServer::start([support::text_reply("Finished.")]).unwrap();
    setup.provider(&server);
    let report = Report::new(&setup);
    let mut run = terminal(&setup, &report, "the terminal");
    let _guard = report.guard();
    let prompt = run.write(b"first\r");
    assert!(
        server.await_requests(1, setup.deadline),
        "the first turn reaches the provider"
    );
    let id = only_session(&setup);
    run.wait_screen(prompt, "the completed session", |grid| {
        grid.contents.contains("Finished.") && grid.contents.contains("completed")
    });
    assert!(
        server.await_idle(setup.deadline),
        "the completed provider response attempt finishes"
    );

    let delete = run.write(b"/delete\r");
    run.wait_screen(delete, "the delete question over the session", |grid| {
        grid.contents.contains("permanently") && grid.contents.contains("Esc keep")
    });

    stop_fiber(&setup, &report);
    run.wait_screen(delete, "the stop banner over the conversation", |grid| {
        grid.contents.contains(STOPPED)
            && grid.contents.contains("Finished.")
            && !grid.contents.contains("permanently")
    });
    reap_hub(&setup, "the stopped hub to exit");
    assert!(
        UnixStream::connect(setup.hub_socket()).is_err(),
        "the hub stays stopped"
    );
    assert!(
        UnixStream::connect(setup.session_socket(&id)).is_err(),
        "the session stays exited"
    );
    assert_exited(&setup, &id);
    assert_not_resumed(&setup, &id);
}

/// An approval stays closed after `fiber stop` and returns only when a prompt
/// explicitly resumes the session.
#[test]
fn fiber_stop_with_an_open_approval_waits_for_a_prompt() {
    let setup = Setup::new();
    configure_approval(&setup);
    let report = Report::new(&setup);
    let mut run = terminal(&setup, &report, "the terminal");
    let _guard = report.guard();
    let prompt = run.write(b"run it\r");
    let waiting = run.wait_bytes(prompt, support::pty::WAITING_TITLE, "the approval wait");
    run.wait_screen(waiting, "the open approval", |grid| {
        grid.contents.contains("Approval 1 of 1 · run it")
    });
    let id = only_session(&setup);

    stop_fiber(&setup, &report);
    run.wait_screen(
        waiting,
        "the stopped terminal without an approval",
        |grid| grid.contents.contains(STOPPED) && !grid.contents.contains("Approval 1 of 1"),
    );
    reap_hub(&setup, "the stopped hub to exit");
    assert!(
        UnixStream::connect(setup.hub_socket()).is_err(),
        "the hub stays stopped"
    );
    assert!(
        UnixStream::connect(setup.session_socket(&id)).is_err(),
        "the session stays exited"
    );
    assert_exited(&setup, &id);
    assert_not_resumed(&setup, &id);

    let resume = run.write(b"resume\r");
    wait_for_process_runs(&setup, &id, 2);
    // The resumed session raises the approval again.
    run.wait_screen(resume, "the approval after the explicit prompt", |grid| {
        grid.contents.contains("Approval 1 of 1 · run it")
    });
    assert!(
        UnixStream::connect(setup.hub_socket()).is_ok(),
        "the prompt starts the hub"
    );
    assert!(
        UnixStream::connect(setup.session_socket(&id)).is_ok(),
        "the prompt resumes the same session"
    );
    stop_and_reap(&setup, &report, "the replacement hub to exit");
}

/// A test that fails before its `fiber stop` leaves no hub behind: unwinding
/// stops the hub the terminal started, even one nothing can connect to.
#[test]
fn a_failed_terminal_test_leaves_no_hub_running() {
    let mut home = String::new();
    let listing = std::time::Duration::from_secs(10);
    let hubs = |home: &str| support::pty::hub_pids(&support::pty::list_processes(listing), home);

    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let setup = Setup::new();
        let server = ProviderServer::start([]).unwrap();
        setup.provider(&server);
        let report = Report::new(&setup);
        let _run = terminal(&setup, &report, "the terminal");
        home = setup.home().to_string_lossy().into_owned();
        // The first frame does not wait for the hub: wait until it listens,
        // so it cannot bind the socket again after the removal below.
        let socket = setup.hub_socket();
        fakes::wait_until("the hub to listen", setup.deadline, move || {
            UnixStream::connect(&socket).is_ok()
        });
        assert_eq!(hubs(&home).len(), 1, "the terminal started a hub");
        fs::remove_file(setup.hub_socket()).unwrap();
        panic!("the test fails with its hub running");
    }));

    let left = hubs(&home);
    // Clean up before asserting, so this failure leaks nothing itself.
    for pid in &left {
        drop(fakes::kill_group(*pid, "KILL"));
    }
    let message = failed.unwrap_err();
    assert_eq!(
        message.downcast_ref::<&str>(),
        Some(&"the test fails with its hub running")
    );
    assert!(left.is_empty(), "hubs left running: {left:?}");
}
