//! The server against the fixture and a fake clock: every wait carries
//! a named deadline, and the clock advances only after `await_parked`
//! proves the caller is waiting on it.

use std::collections::BTreeMap;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use contract::clock::Clock;
use fakes::Deadline;
use fakes::TempDir;

#[test]
fn the_initialized_ack_is_the_id_below_the_reserved_max() {
    assert_eq!(super::INITIALIZED_ACK, u64::MAX - 1);
    assert_ne!(super::INITIALIZED_ACK, u64::MAX);
}
use fakes::clock::FakeClock;
use serde_json::{Value, json};

use super::{CallError, Server, StartError};
use crate::rpc::{Named, TOOLS_CALL};
use crate::test_support::{Setup, WITHIN, silent_script};

fn echo_tools() -> Value {
    json!([{
        "name": "echo",
        "description": "Echoes.",
        "inputSchema": {
            "type": "object",
            "properties": {"text": {"type": "string"}},
            "required": ["text"],
        },
        "annotations": {"readOnlyHint": true},
    }])
}

fn call_tool(
    server: &Server,
    tool: &str,
    args: serde_json::Value,
    timeout: Duration,
    cancel: &dyn contract::tool::Cancel,
) -> Result<serde_json::Value, CallError> {
    let binding = args;
    let empty;
    let arguments = match binding.as_object() {
        Some(map) => map,
        None => {
            empty = serde_json::Map::new();
            &empty
        }
    };
    let params = Named {
        arguments,
        name: tool,
    };
    server.call(TOOLS_CALL, &params, timeout, cancel)
}

#[test]
fn initialize_and_list_succeed() {
    let setup = Setup::with_tools(&echo_tools());
    setup.result("echo", r#"{"content":[{"type":"text","text":"hi"}]}"#);
    let opened = setup.start_expect(Duration::from_secs(5));
    assert_eq!(opened.listed.tools.len(), 1);
    let tool = opened.listed.tools[0].clone();
    assert_eq!(tool.name, "echo");
    assert_eq!(tool.description, "Echoes.");
    assert_eq!(tool.hints().read_only, Some(true));
    assert_eq!(tool.hints().destructive, None);
    // The start sends `notifications/initialized`: without it the fixture's
    // log would miss the notification.
    let log = std::fs::read_to_string(setup.dir.path().join("requests.log")).expect("requests");
    assert!(
        log.contains("notifications/initialized"),
        "missing initialized notification: {log}"
    );
    // The handshake advertises form elicitation and nothing else: the
    // logged `initialize` line's `params.capabilities` is exactly
    // `{"elicitation":{}}` (`docs/mcp.md`, "Elicitation, sampling and roots").
    let initialize = log
        .lines()
        .find(|line| line.contains(r#""method":"initialize""#))
        .expect("the log holds the initialize line");
    let logged: Value = serde_json::from_str(initialize).expect("the initialize line parses");
    assert_eq!(
        logged
            .get("params")
            .and_then(|params| params.get("capabilities"))
            .cloned()
            .unwrap_or(Value::Null),
        json!({"elicitation": {}}),
        "the initialize capabilities advertise form elicitation only: {initialize}"
    );
    Deadline::after(WITHIN)
        .recv(&stopping(opened.server))
        .unwrap_or_else(|_| panic!("the stop ends within {WITHIN:?}"));
}

#[test]
fn a_call_round_trips() {
    let setup = Setup::with_tools(&echo_tools());
    setup.result("echo", r#"{"content":[{"type":"text","text":"hi"}]}"#);
    let opened = setup.start_expect(Duration::from_secs(5));
    // Calling code that blocks is a wait too (`docs/testing.md`, "Waits and
    // timeouts"): the call runs on a thread and its result is received
    // with a deadline naming the wait.
    let (answer, opened) =
        fakes::within("the call to `echo`", Deadline::after(WITHIN), move || {
            let answer = call_tool(
                &opened.server,
                "echo",
                json!({"text": "hi"}),
                Duration::from_secs(30),
                &fakes::CancelToken::new(),
            );
            (answer, opened)
        });
    assert_eq!(
        answer.expect("the call answers"),
        json!({"content": [{"type": "text", "text": "hi"}]})
    );
    let log = std::fs::read_to_string(setup.dir.path().join("requests.log")).expect("requests");
    assert!(log.contains(r#""method":"tools/call""#));
    assert!(log.contains(r#""name":"echo""#));
    Deadline::after(WITHIN)
        .recv(&stopping(opened.server))
        .unwrap_or_else(|_| panic!("the stop ends within {WITHIN:?}"));
}

#[test]
fn two_concurrent_calls_resolve_by_id_out_of_order() {
    let tools = json!([{"name": "slow"}, {"name": "fast"}]);
    let setup = Setup::with_tools(&tools);
    setup.result("slow", r#"{"content":[{"type":"text","text":"slow"}]}"#);
    setup.result("fast", r#"{"content":[{"type":"text","text":"fast"}]}"#);
    for name in ["held-slow", "release-slow"] {
        fakes::fifo(setup.dir.path().join(name));
    }
    let opened = setup.start_expect(Duration::from_secs(5));
    let server = std::sync::Arc::new(opened.server);
    let (done, results) = mpsc::channel();
    {
        let server = std::sync::Arc::clone(&server);
        let done = done.clone();
        thread::spawn(move || {
            let answer = call_tool(
                &server,
                "slow",
                json!({}),
                Duration::from_secs(30),
                &fakes::CancelToken::new(),
            );
            done.send(("slow".to_owned(), answer)).expect("collected");
        });
    }
    {
        let held_path = setup.dir.path().join("held-slow");
        let (held_done, held) = mpsc::channel();
        thread::spawn(move || {
            let content = std::fs::read_to_string(&held_path).expect("held");
            held_done.send(content).expect("collected");
        });
        let ack = Deadline::after(WITHIN)
            .recv(&held)
            .unwrap_or_else(|_| panic!("the fake holds the slow call within {WITHIN:?}"));
        assert_eq!(
            ack, "held\n",
            "the fake holds the slow call before the fast one starts",
        );
    }
    {
        let server = std::sync::Arc::clone(&server);
        let done = done.clone();
        thread::spawn(move || {
            let answer = call_tool(
                &server,
                "fast",
                json!({}),
                Duration::from_secs(30),
                &fakes::CancelToken::new(),
            );
            done.send(("fast".to_owned(), answer)).expect("collected");
        });
    }
    drop(done);
    let first: (String, Result<Value, CallError>) =
        Deadline::after(WITHIN).recv(&results).unwrap_or_else(|_| {
            panic!("the fast call answers while the slow one is held within {WITHIN:?}")
        });
    assert_eq!(
        (first.0, first.1.expect("no call fails"),),
        (
            "fast".to_owned(),
            json!({"content": [{"type": "text", "text": "fast"}]}),
        ),
        "the fast call answers while the slow one is held",
    );
    {
        let release_path = setup.dir.path().join("release-slow");
        let (released_done, released) = mpsc::channel();
        thread::spawn(move || {
            std::fs::write(&release_path, "release\n").expect("release");
            released_done.send(()).expect("collected");
        });
        Deadline::after(WITHIN)
            .recv(&released)
            .unwrap_or_else(|_| panic!("the slow release completes within {WITHIN:?}"));
    }
    let second: (String, Result<Value, CallError>) = Deadline::after(WITHIN)
        .recv(&results)
        .unwrap_or_else(|_| panic!("the slow call answers once released within {WITHIN:?}"));
    assert_eq!(
        (second.0, second.1.expect("no call fails"),),
        (
            "slow".to_owned(),
            json!({"content": [{"type": "text", "text": "slow"}]}),
        ),
        "the slow call answers once released",
    );
}

#[test]
fn a_hang_tool_times_out_only_after_the_clock_advances() {
    let setup = Setup::with_tools(&json!([{"name": "hang"}]));
    setup.result("hang", "hang");
    let opened = setup.start_expect(Duration::from_secs(5));
    let timeout = Duration::from_secs(60);
    let deadline = setup.fake.now().checked_add(timeout).expect("deadline");
    let (done, result) = mpsc::channel();
    thread::spawn(move || {
        let answer = call_tool(
            &opened.server,
            "hang",
            json!({}),
            timeout,
            &fakes::CancelToken::new(),
        );
        done.send(answer).expect("collected");
    });
    let mark = setup.fake.advance_when_parked(
        Some(deadline),
        None,
        Duration::from_secs(59),
        &Deadline::after(WITHIN),
    );
    assert!(
        setup
            .fake
            .await_parked_since(&mark, Some(deadline), fakes::Deadline::after(WITHIN)),
        "the call waits again a second before its deadline within {WITHIN:?}"
    );
    assert!(
        result.try_recv().is_err(),
        "the call is still waiting a second before its deadline"
    );
    setup.fake.advance_when_parked(
        Some(deadline),
        None,
        Duration::from_secs(1),
        &Deadline::after(WITHIN),
    );
    assert_eq!(
        Deadline::after(WITHIN)
            .recv(&result)
            .unwrap_or_else(|_| panic!("the timed-out call answers within {WITHIN:?}")),
        Err(CallError::Timeout),
    );
}

#[test]
fn cancel_ends_the_wait_and_sends_cancelled() {
    let setup = Setup::with_tools(&json!([{"name":"hang"},{"name":"echo"}]));
    setup.result("hang", "hang");
    setup.result("echo", r#"{"content":[]}"#);
    let opened = setup.start_expect(Duration::from_secs(5));
    let timeout = Duration::from_secs(60);
    let deadline = setup.fake.now().checked_add(timeout).expect("deadline");
    let cancel = fakes::CancelToken::new();
    let (done, result) = mpsc::channel();
    // Detached holding a clone: the server stays alive until the log below
    // was read, so the fixture cannot die under the assertion
    // (`Server::drop` kills it). Detached, not scoped: a caller parked on
    // the fake clock would otherwise keep the scope's implicit join waiting
    // after a failed assertion, so the test would hang instead of failing.
    let server = std::sync::Arc::new(opened.server);
    {
        let server = std::sync::Arc::clone(&server);
        let cancel = cancel.clone();
        thread::spawn(move || {
            let answer = call_tool(&server, "hang", json!({}), timeout, &cancel);
            done.send(answer).expect("collected");
        });
    }
    assert!(
        setup
            .fake
            .await_parked(deadline, fakes::Deadline::after(WITHIN)),
        "the caller waits on the call deadline within {WITHIN:?}",
    );
    cancel.cancel();
    // The wake proves the bridge: without it the waiter would sit
    // parked until the clock moves. On a miss, move the clock so the
    // parked caller can still answer, then fail naming the wake.
    match Deadline::after(WITHIN).recv(&result) {
        Ok(answer) => assert_eq!(answer, Err(CallError::Cancelled)),
        Err(_) => {
            setup
                .fake
                .advance_when_parked(Some(deadline), None, timeout, &Deadline::after(WITHIN));
            match Deadline::after(WITHIN).recv(&result) {
                Ok(_) | Err(_) => {}
            }
            panic!("cancel did not wake the waiter within {WITHIN:?} without a clock move");
        }
    }
    // The fixture reads stdin in order and logs each line before it
    // handles it; the waiter wrote `notifications/cancelled` before it
    // answered, so the answer to a later call proves it is logged.
    let after = std::sync::Arc::clone(&server);
    let answer = fakes::within(
        "a call after the cancel",
        Deadline::after(WITHIN),
        move || {
            call_tool(
                &after,
                "echo",
                json!({}),
                Duration::from_secs(30),
                &fakes::CancelToken::new(),
            )
        },
    );
    assert_eq!(answer.expect("echo answers"), json!({"content": []}));
    let log = std::fs::read_to_string(setup.dir.path().join("requests.log")).expect("requests");
    let cancelled = log
        .find("notifications/cancelled")
        .unwrap_or_else(|| panic!("no notifications/cancelled: {log}"));
    let echo = log
        .find(r#""name":"echo""#)
        .expect("the echo call is logged");
    assert!(
        cancelled < echo,
        "cancelled is logged before the later call: {log}"
    );
}

#[test]
fn a_non_object_initialize_reply_fails_the_start() {
    // A `result` that is not an object is not a handshake: the start
    // fails naming `initialize`, rather than moving on to `tools/list`.
    // The script runs as `bash -c`, never as a file written and executed
    // here: macOS can hold the first exec of a newly written executable
    // in `_dyld_start` for seconds (seen on #754), which no deadline
    // short of the nextest kill covers.
    let dir = TempDir::new("fiber-mcp-bad-init");
    let script = "IFS= read -r line\nid=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\nprintf '%s\\n' \"{\\\"jsonrpc\\\":\\\"2.0\\\",\\\"id\\\":$id,\\\"result\\\":42}\"\n";
    let workspace = dir.path().to_path_buf();
    let fake = FakeClock::new();
    let clock: std::sync::Arc<dyn Clock> = fake;
    let error = Setup::start_result(
        "/bin/bash",
        &["-c".to_owned(), script.to_owned()],
        &workspace,
        &clock,
        Duration::from_secs(5),
    )
    .err()
    .expect("a non-object initialize fails");
    match error {
        StartError::StartFailed(message) => assert!(
            message.contains("initialize"),
            "unexpected message: {message}"
        ),
        StartError::Deadline => panic!("a fast non-object reply is not a deadline"),
        StartError::Login(_) => panic!("a child reply cannot require an HTTP login"),
        StartError::SecretMissing { .. } | StartError::SecretUnreadable { .. } => {
            panic!("a child reply names no secret")
        }
    }
}

#[test]
fn a_command_that_does_not_exist_fails_the_start() {
    let setup = Setup::with_tools(&json!([]));
    let workspace = setup.dir.path().to_path_buf();
    let error = Setup::start_result(
        "/no/such/command",
        &[],
        &workspace,
        &setup.clock(),
        Duration::from_secs(5),
    )
    .err()
    .expect("an unknown command fails");
    assert!(matches!(error, StartError::StartFailed(_)));
}

#[test]
fn a_server_that_exits_at_once_fails_the_start() {
    let setup = Setup::with_tools(&json!([]));
    let workspace = setup.dir.path().to_path_buf();
    let clock = setup.clock();
    let error = Setup::start_result("/bin/true", &[], &workspace, &clock, Duration::from_secs(5))
        .err()
        .expect("an instant exit fails");
    assert!(matches!(error, StartError::StartFailed(_)));
}

#[test]
fn a_server_that_misses_its_startup_deadline_is_left_out() {
    let setup = Setup::with_tools(&json!([]));
    let workspace = setup.dir.path().to_path_buf();
    // Silent: `sleep` answers nothing, so only the deadline ends the
    // start. Armed before the start: the marker survives `exec` as
    // argv[0], so a failure below still kills the detached group.
    let marker = workspace.display().to_string();
    let watchdog = fakes::Watchdog::matching(&marker);
    let ready = fakes::children::Ready::new(&workspace);
    let script = silent_script(ready.path(), &marker);
    let timeout = Duration::from_secs(5);
    let deadline = setup.fake.now().checked_add(timeout).expect("deadline");
    let clock = setup.clock();
    let (done, result) = mpsc::channel();
    thread::spawn(move || {
        let error = Server::start(
            "/bin/bash",
            &["-c".to_owned(), script],
            &BTreeMap::new(),
            &workspace,
            &clock,
            timeout,
            "0.0.0",
        )
        .err()
        .expect("a silent server misses its deadline");
        done.send(error).expect("collected");
    });
    ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    setup
        .fake
        .advance_when_parked(Some(deadline), None, timeout, &Deadline::after(WITHIN));
    assert_eq!(
        Deadline::after(WITHIN)
            .recv(&result)
            .unwrap_or_else(|_| panic!("the missed-deadline start ends within {WITHIN:?}")),
        StartError::Deadline,
    );
    watchdog.stand_down(fakes::Deadline::after(WITHIN));
}

#[test]
fn a_server_killed_mid_call_is_gone() {
    let setup = Setup::with_tools(&json!([{"name": "hang"}]));
    setup.result("hang", "hang");
    let opened = setup.start_expect(Duration::from_secs(5));
    let shared = std::sync::Arc::clone(&opened.server.inner.shared);
    fakes::kill_pid(setup.pid(), "KILL").expect("the server dies");
    await_gone(&shared);
    // Gone is set, so the call answers without parking on the clock.
    let answer = fakes::within(
        "a call to a gone server",
        Deadline::after(WITHIN),
        move || {
            call_tool(
                &opened.server,
                "hang",
                json!({}),
                Duration::from_secs(1),
                &fakes::CancelToken::new(),
            )
        },
    );
    assert_eq!(answer, Err(CallError::Gone));
}

#[test]
fn garbage_on_stdout_is_ignored() {
    let setup = Setup::with_tools(&echo_tools());
    setup.result("echo", r#"{"content":[{"type":"text","text":"hi"}]}"#);
    setup.write("noise", "not json at all\n[1, 2, 3]\n");
    let opened = setup.start_expect(Duration::from_secs(5));
    let (answer, opened) = fakes::within(
        "the call to `echo` past garbage on stdout",
        Deadline::after(WITHIN),
        move || {
            let answer = call_tool(
                &opened.server,
                "echo",
                json!({"text": "hi"}),
                Duration::from_secs(30),
                &fakes::CancelToken::new(),
            );
            (answer, opened)
        },
    );
    assert_eq!(
        answer.expect("calls work past the garbage"),
        json!({"content": [{"type": "text", "text": "hi"}]})
    );
    Deadline::after(WITHIN)
        .recv(&stopping(opened.server))
        .unwrap_or_else(|_| panic!("the stop ends within {WITHIN:?}"));
}

#[test]
fn closing_stdin_lets_the_server_exit_on_eof() {
    // The reader holds only a `Weak` sender, so `shutdown` closes stdin
    // and the fixture's `read` loop sees EOF and exits on its own: the
    // next call sees `gone` without any kill. With a strong sender in the
    // reader the channel would stay open and every call would time out.
    let setup = Setup::with_tools(&json!([{"name": "hang"}]));
    setup.result("hang", "hang");
    let opened = setup.start_expect(Duration::from_secs(5));
    let shared = std::sync::Arc::clone(&opened.server.inner.shared);
    opened.server.shutdown();
    await_gone(&shared);
    // Gone is set, so the call answers without parking on the clock.
    let answer = fakes::within(
        "a call to a gone server",
        Deadline::after(WITHIN),
        move || {
            call_tool(
                &opened.server,
                "hang",
                json!({}),
                Duration::from_secs(1),
                &fakes::CancelToken::new(),
            )
        },
    );
    assert_eq!(answer, Err(CallError::Gone));
}

#[test]
fn dropping_the_server_reaps_the_child() {
    // Without `Drop`'s kill and reap the child would stay (as a zombie:
    // `kill -0` still finds it) after the handles are gone.
    let setup = Setup::with_tools(&json!([{"name": "hang"}]));
    setup.result("hang", "hang");
    let opened = setup.start_expect(Duration::from_secs(5));
    let pid = setup.pid();
    assert!(
        fakes::kill_pid(pid, "0").expect("probe"),
        "the server runs before the drop",
    );
    fakes::within(
        "the drop to kill and reap the server",
        Deadline::after(WITHIN),
        move || drop(opened.server),
    );
    assert!(
        !fakes::kill_pid(pid, "0").expect("probe"),
        "pid {pid} is still there after the drop"
    );
}

#[test]
fn server_requests_are_answered_ping_ok_and_unknown_32601() {
    let setup = Setup::with_tools(&json!([{"name": "echo"}]));
    setup.result("echo", r#"{"content":[]}"#);
    setup.write("ping-on-start", "");
    let opened = setup.start_expect(Duration::from_secs(5));
    // The fixture prints `ping` and `bogus` before it reads anything. The
    // reader answers each one through the shared writer channel before it
    // reads the `initialize` reply, and `start` returns only after that
    // reply. So once `start` returns, the answers are already logged.
    let (answer, opened) = fakes::within(
        "a call after the server's requests",
        Deadline::after(WITHIN),
        move || {
            let answer = call_tool(
                &opened.server,
                "echo",
                json!({}),
                Duration::from_secs(30),
                &fakes::CancelToken::new(),
            );
            (answer, opened)
        },
    );
    assert_eq!(answer.expect("echo answers"), json!({"content": []}));
    let log = std::fs::read_to_string(setup.dir.path().join("requests.log")).expect("requests");
    assert!(
        log.contains("\"id\":\"probe\""),
        "missing ping probe: {log}"
    );
    assert!(log.contains("\"result\":{}"), "missing ping result: {log}");
    assert!(
        log.contains("\"id\":\"bogus\""),
        "missing bogus probe: {log}"
    );
    assert!(
        log.contains("-32601"),
        "missing unknown-method error: {log}"
    );
    Deadline::after(WITHIN)
        .recv(&stopping(opened.server))
        .unwrap_or_else(|_| panic!("the stop ends within {WITHIN:?}"));
}

#[test]
fn sampling_and_roots_requests_are_answered_method_not_found() {
    // Fiber never advertises sampling or roots (`docs/mcp.md`,
    // "Elicitation, sampling and roots"), so a server asking for either
    // gets `-32601`, as any unknown method does.
    let setup = Setup::with_tools(&json!([{"name": "echo"}]));
    setup.result("echo", r#"{"content":[]}"#);
    setup.write(
        "noise",
        "{\"jsonrpc\":\"2.0\",\"id\":\"s1\",\"method\":\"sampling/createMessage\",\"params\":{}}\n{\"jsonrpc\":\"2.0\",\"id\":\"r1\",\"method\":\"roots/list\",\"params\":{}}\n",
    );
    let opened = setup.start_expect(Duration::from_secs(5));
    // The fixture prints `noise` before it reads anything, and `start`
    // returns only after the `initialize` reply, so once `start` returns
    // both answers are already logged.
    let log = std::fs::read_to_string(setup.dir.path().join("requests.log")).expect("requests");
    for id in ["s1", "r1"] {
        let line = log
            .lines()
            .find(|line| line.contains(&format!(r#""id":"{id}""#)) && line.contains("-32601"))
            .unwrap_or_else(|| panic!("missing -32601 under {id}: {log}"));
        assert!(
            line.contains(r#""error""#),
            "the {id} line is an error answer: {line}"
        );
    }
    Deadline::after(WITHIN)
        .recv(&stopping(opened.server))
        .unwrap_or_else(|_| panic!("the stop ends within {WITHIN:?}"));
}

#[test]
fn elicitations_with_no_call_in_flight_are_declined_unlogged() {
    // An elicitation that arrives with no call in flight on its server
    // is declined, and nothing is logged for it (`docs/mcp.md`,
    // "Elicitation, sampling and roots"): the reader answers at once.
    // A malformed one is answered `-32602` instead.
    let setup = Setup::with_tools(&json!([{"name": "echo"}]));
    setup.result("echo", r#"{"content":[]}"#);
    setup.write(
        "noise",
        concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":\"n1\",\"method\":\"elicitation/create\",",
            "\"params\":{\"message\":\"m\",\"requestedSchema\":{\"type\":\"object\",",
            "\"properties\":{\"a\":{\"type\":\"boolean\"}}}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":\"n2\",\"method\":\"elicitation/create\",",
            "\"params\":{\"message\":\"m\",\"requestedSchema\":{\"type\":\"object\",",
            "\"properties\":{}}}}\n",
        ),
    );
    let opened = setup.start_expect(Duration::from_secs(5));
    // The fixture prints `noise` before it reads anything, but the
    // answers reach `requests.log` through the writer thread: an echo
    // round trip proves every earlier line is logged.
    let (echo, opened) = fakes::within(
        "a call after the elicitations",
        Deadline::after(WITHIN),
        move || {
            let answer = call_tool(
                &opened.server,
                "echo",
                json!({}),
                Duration::from_secs(30),
                &fakes::CancelToken::new(),
            );
            (answer, opened)
        },
    );
    echo.expect("echo answers");
    let log = std::fs::read_to_string(setup.dir.path().join("requests.log")).expect("requests");
    let declined = log
        .lines()
        .find(|line| line.contains(r#""id":"n1""#))
        .unwrap_or_else(|| panic!("missing the n1 answer: {log}"));
    assert!(
        declined.contains(r#""action":"decline""#),
        "the valid elicitation is declined: {declined}"
    );
    let malformed = log
        .lines()
        .find(|line| line.contains(r#""id":"n2""#))
        .unwrap_or_else(|| panic!("missing the n2 answer: {log}"));
    assert!(
        malformed.contains("-32602") && malformed.contains("Fiber cannot show this elicitation"),
        "the malformed one is answered -32602: {malformed}"
    );
    Deadline::after(WITHIN)
        .recv(&stopping(opened.server))
        .unwrap_or_else(|_| panic!("the stop ends within {WITHIN:?}"));
}

#[test]
fn stop_leaves_no_running_child() {
    let setup = Setup::with_tools(&json!([{"name": "hang"}]));
    setup.result("hang", "hang");
    let opened = setup.start_expect(Duration::from_secs(5));
    let pid = setup.pid();
    assert!(
        fakes::kill_pid(pid, "0").expect("probe"),
        "the server runs before the stop",
    );
    Deadline::after(WITHIN)
        .recv(&stopping(opened.server))
        .unwrap_or_else(|_| panic!("the stop ends within {WITHIN:?}"));
    assert!(
        !fakes::kill_pid(pid, "0").expect("probe"),
        "pid {pid} is still there after the stop"
    );
}

#[test]
fn a_stopped_server_takes_its_grandchild_with_it() {
    // The grandchild ignores SIGTERM and holds stdout open past the
    // server's exit: only a signal to the server's process group takes
    // it with the server.
    let setup = Setup::with_tools(&json!([{"name": "hang"}]));
    setup.result("hang", "hang");
    setup.write("grandchild", "");
    let opened = setup.start_expect(Duration::from_secs(5));
    let grandchild = setup.grandchild();
    let stopped = stopping(opened.server);
    // The grandchild holds stdout open, so the stop waits out the grace
    // on the clock: move the clock past it.
    let grace = setup
        .fake
        .now()
        .checked_add(support::group::GRACE)
        .expect("grace");
    setup.fake.advance_when_parked(
        Some(grace),
        None,
        support::group::GRACE,
        &Deadline::after(WITHIN),
    );
    Deadline::after(WITHIN)
        .recv(&stopped)
        .unwrap_or_else(|_| panic!("the stop returned within {WITHIN:?}"));
    assert!(
        fakes::pids_exit(&[grandchild], fakes::Deadline::after(WITHIN)),
        "the grandchild {grandchild} outlived the stop"
    );
}

fn greet_prompts() -> serde_json::Value {
    serde_json::json!([{
        "name": "greet",
        "description": "Greets someone.",
        "arguments": [{"name": "who", "required": true}, {"name": "tone"}],
    }])
}

#[test]
fn a_server_with_prompts_lists_them_at_start() {
    let setup = Setup::new();
    setup.tools(&json!([{"name": "echo"}]));
    setup.prompts(&greet_prompts());
    let open = setup.start_expect(Duration::from_secs(5));
    assert_eq!(
        open.listed.prompts,
        serde_json::from_value::<Vec<crate::server_json::ListedPrompt>>(greet_prompts())
            .expect("prompts read")
    );
    assert_eq!(open.listed.tools.len(), 1);
    assert_eq!(open.listed.tools[0].name, "echo");
    let log = setup.requests();
    let initialized = log
        .find("notifications/initialized")
        .expect("the handshake notifies initialized");
    let listed = log
        .find(r#""method":"prompts/list""#)
        .expect("the handshake lists prompts");
    assert!(
        initialized < listed,
        "prompts/list runs after notifications/initialized",
    );
    open.server.stop();
}

#[test]
fn a_server_without_the_prompts_capability_is_never_asked_for_prompts() {
    let setup = Setup::new();
    setup.tools(&json!([{"name": "echo"}]));
    let open = setup.start_expect(Duration::from_secs(5));
    assert!(open.listed.prompts.is_empty());
    assert!(
        !setup.requests().contains(r#""method":"prompts/list""#),
        "no prompts/list without the capability",
    );
    open.server.stop();
}

#[test]
fn tool_listing_follows_the_tools_capability() {
    let present = Setup::new();
    present.tools(&json!([{"name": "echo"}]));
    let open = present.start_expect(Duration::from_secs(5));
    assert_eq!(open.listed.tools.len(), 1);
    assert!(
        present.requests().contains(r#""method":"tools/list""#),
        "the handshake lists tools when advertised",
    );
    open.server.stop();
    let absent = Setup::new();
    absent.write("tools.json", "error");
    let open = absent.start_expect(Duration::from_secs(5));
    assert!(open.listed.tools.is_empty());
    assert!(
        !absent.requests().contains(r#""method":"tools/list""#),
        "no tools/list without the capability",
    );
    open.server.stop();
}

#[test]
fn a_prompt_only_server_lists_prompts_with_no_tools() {
    let setup = Setup::new();
    setup.write("tools.json", "error");
    setup.prompts(&greet_prompts());
    let open = setup.start_expect(Duration::from_secs(5));
    assert!(open.listed.tools.is_empty());
    assert_eq!(
        open.listed.prompts,
        serde_json::from_value::<Vec<crate::server_json::ListedPrompt>>(greet_prompts())
            .expect("prompts read")
    );
    let log = setup.requests();
    assert!(
        log.contains(r#""method":"prompts/list""#),
        "the handshake lists prompts: {log}"
    );
    assert!(
        !log.contains(r#""method":"tools/list""#),
        "the handshake never lists tools: {log}"
    );
    open.server.stop();
}

#[test]
fn a_failing_prompt_list_leaves_the_server_started_with_no_prompts() {
    let setup = Setup::new();
    setup.tools(&json!([{"name": "echo"}]));
    setup.prompts_raw("error");
    let open = setup.start_expect(Duration::from_secs(5));
    assert!(open.listed.prompts.is_empty());
    assert_eq!(open.listed.tools.len(), 1, "the tools still list");
    open.server.stop();
}

#[test]
fn endless_pages_end_at_the_startup_deadline() {
    for method in ["tools/list", "prompts/list"] {
        let setup = Setup::new();
        setup.tools(&json!([{"name": "echo"}]));
        setup.prompts(&greet_prompts());
        setup.write("cursor-forever", method);
        let timeout = Duration::from_secs(5);
        let script = fakes::mcp_fixture().display().to_string();
        let workspace = setup.dir.path().to_path_buf();
        let arg = workspace.display().to_string();
        let clock = setup.clock();
        let deadline = setup.fake.now().checked_add(timeout).expect("deadline");
        let (done, result) = mpsc::channel();
        thread::spawn(move || {
            let outcome = Server::start(
                &script,
                &[arg],
                &BTreeMap::new(),
                &workspace,
                &clock,
                timeout,
                "0.0.0",
            );
            done.send(outcome).expect("collected");
        });
        setup.await_requests(&format!(r#""method":"{method}""#), 2);
        let pid = setup.pid();
        setup
            .fake
            .advance_when_parked(Some(deadline), None, timeout, &Deadline::after(WITHIN));
        let outcome = Deadline::after(WITHIN)
            .recv(&result)
            .unwrap_or_else(|_| panic!("the paging start ends within {WITHIN:?}"));
        assert!(
            matches!(outcome, Err(StartError::Deadline)),
            "endless {method} pages end at the startup deadline",
        );
        assert!(
            fakes::pids_exit(&[pid], fakes::Deadline::after(WITHIN)),
            "pid {pid} to be reaped"
        );
        assert!(!fakes::pid_alive(pid), "pid {pid} to be reaped");
    }
}

/// A server that keeps running after its stdin ends: the fixture under a
/// shell that loops once it returns. `term` is the shell's TERM trap:
/// `exit 0` to end on SIGTERM, empty to ignore it.
#[track_caller]
fn lingering(setup: &Setup, term: &str) -> super::OpenServer {
    let script = format!("trap '{term}' TERM\n\"$1\" \"$2\"\nwhile :; do sleep 0.05; done\n");
    let fixture = fakes::mcp_fixture().display().to_string();
    let workspace = setup.dir.path().to_path_buf();
    let clock = setup.clock();
    let (done, result) = mpsc::channel();
    thread::spawn(move || {
        let outcome = Server::start(
            "/bin/bash",
            &[
                "-c".to_owned(),
                script,
                "lingering".to_owned(),
                fixture,
                workspace.display().to_string(),
            ],
            &BTreeMap::new(),
            &workspace,
            &clock,
            Duration::from_secs(5),
            "0.0.0",
        );
        done.send(outcome).expect("collected");
    });
    Deadline::after(WITHIN)
        .recv_or_fail(&result, "the lingering server starts")
        .expect("the lingering server starts")
}

/// Runs `stop` on its own thread; the receiver hears when it returns.
fn stopping(server: super::Server) -> mpsc::Receiver<()> {
    let (done, stopped) = mpsc::channel();
    thread::spawn(move || {
        server.stop();
        done.send(()).expect("collected");
    });
    stopped
}

#[test]
fn a_server_that_ignores_end_of_input_stops_on_sigterm_before_the_grace() {
    let setup = Setup::with_tools(&json!([{"name": "hang"}]));
    let opened = lingering(&setup, "exit 0");
    let stopped = stopping(opened.server);
    // The clock never moves: only the SIGTERM ends the server.
    Deadline::after(WITHIN).recv(&stopped).unwrap_or_else(|_| {
        panic!("the stop returned without the grace passing within {WITHIN:?}")
    });
}

#[test]
fn kill_every_server_kills_one_that_ignores_sigterm() {
    let setup = Setup::with_tools(&json!([{"name": "hang"}]));
    let opened = lingering(&setup, "");
    let grace = setup.fake.now() + support::group::GRACE;
    let stopped = stopping(opened.server);
    assert!(
        setup
            .fake
            .await_parked(grace, fakes::Deadline::after(WITHIN)),
        "the stop waits out the grace on a server ignoring SIGTERM"
    );
    support::group::kill_every_group();
    // Killed, its output ends: the stop returns with the clock unmoved.
    Deadline::after(WITHIN).recv(&stopped).unwrap_or_else(|_| {
        panic!("the stop returned once the server was killed within {WITHIN:?}")
    });
}

#[test]
fn a_server_is_listed_until_its_reap() {
    let setup = Setup::with_tools(&json!([{"name": "hang"}]));
    setup.result("hang", "hang");
    let opened = setup.start_expect(Duration::from_secs(5));
    assert_eq!(support::group::live().len(), 1);
    Deadline::after(WITHIN)
        .recv(&stopping(opened.server))
        .unwrap_or_else(|_| panic!("the stop returned within {WITHIN:?}"));
    assert!(support::group::live().is_empty());
}

/// What [`super::before_pass`] runs in this test process, if anything:
/// the hook a test installs to hold a registered call before its first
/// view, taken once so later passes run free.
static BEFORE_PASS: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    std::sync::Mutex::new(None);

/// Runs the hook [`install_before_pass`] installed, if any, then clears
/// it: `before_pass` runs on every pass of every request, so a held
/// gate opens once and never stalls a later barrier call.
pub(crate) fn before_pass() {
    let hook = super::lock(&BEFORE_PASS).take();
    if let Some(hook) = hook {
        hook();
    }
}

/// Holds the next pass of any request on `hook`.
pub(crate) fn install_before_pass(hook: impl FnOnce() + Send + 'static) {
    *super::lock(&BEFORE_PASS) = Some(Box::new(hook));
}

/// What [`super::before_signal`] runs in this test process, if anything.
static BEFORE_SIGNAL: std::sync::Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>> =
    std::sync::Mutex::new(None);

pub(crate) fn before_signal() {
    let hook = super::lock(&BEFORE_SIGNAL).clone();
    if let Some(hook) = hook {
        hook();
    }
}

/// What [`crate::registry::before_spawn`] runs in this test process, if
/// anything.
static BEFORE_SPAWN: std::sync::Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>> =
    std::sync::Mutex::new(None);

pub(crate) fn before_spawn() {
    let hook = super::lock(&BEFORE_SPAWN).clone();
    if let Some(hook) = hook {
        hook();
    }
}

/// What [`crate::registry::after_spawn`] runs in this test process, if
/// anything.
static AFTER_SPAWN: std::sync::Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>> =
    std::sync::Mutex::new(None);

pub(crate) fn after_spawn() {
    let hook = super::lock(&AFTER_SPAWN).clone();
    if let Some(hook) = hook {
        hook();
    }
}

/// What [`crate::registry::after_hand_over`] and
/// [`crate::registry::before_claim`] run next in this test process, if
/// anything.
static AFTER_HAND_OVER: Hook = std::sync::Mutex::new(None);
static BEFORE_CLAIM: Hook = std::sync::Mutex::new(None);

type Hook = std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>;

pub(crate) fn after_hand_over() {
    run_once(&AFTER_HAND_OVER);
}

pub(crate) fn before_claim() {
    run_once(&BEFORE_CLAIM);
}

fn run_once(hook: &Hook) {
    let hook = super::lock(hook).take();
    if let Some(hook) = hook {
        hook();
    }
}

/// Where [`crate::registry::after_late_reap`] reports, if anywhere.
static AFTER_LATE_REAP: std::sync::Mutex<Option<mpsc::Sender<u32>>> = std::sync::Mutex::new(None);

pub(crate) fn after_late_reap(pid: u32) {
    if let Some(tx) = super::lock(&AFTER_LATE_REAP).as_ref() {
        tx.send(pid).unwrap_or(());
    }
}

/// A start held before its process is started: `reached` hears the start
/// arrive, `release` lets it go on, and `reaped` hears the pid of a child
/// that appeared too late, once it is reaped.
struct HeldSpawn {
    reached: mpsc::Receiver<()>,
    release: mpsc::Sender<()>,
    reaped: mpsc::Receiver<u32>,
}

/// Holds the next process start until [`HeldSpawn::release`] is sent, or
/// [`WITHIN`] passes.
fn hold_the_spawn() -> HeldSpawn {
    let (reached_tx, reached) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let (reaped_tx, reaped) = mpsc::channel();
    let reached_tx = std::sync::Mutex::new(reached_tx);
    let release_rx = std::sync::Mutex::new(release_rx);
    *super::lock(&BEFORE_SPAWN) = Some(std::sync::Arc::new(move || {
        super::lock(&reached_tx).send(()).unwrap_or(());
        // A dropped sender, or the bound, lets the start go on.
        match Deadline::after(fakes::MUST_SUCCEED_WITHIN).recv(&super::lock(&release_rx)) {
            Ok(()) | Err(_) => {}
        }
    }));
    *super::lock(&AFTER_LATE_REAP) = Some(reaped_tx);
    HeldSpawn {
        reached,
        release,
        reaped,
    }
}

/// A silent server that never reads its input, so only a kill ends it: end
/// of input, which the reap's wait sends, does not. Started under `timeout`,
/// with its start held before the process is started. `marker` is its argv[0]
/// for the caller's watchdog.
fn starting_held(
    setup: &Setup,
    marker: &str,
    timeout: Duration,
) -> (
    HeldSpawn,
    mpsc::Receiver<Result<super::OpenServer, StartError>>,
) {
    let held = hold_the_spawn();
    let result = starting(
        "/bin/bash",
        &[
            "-c".to_owned(),
            "exec -a \"$0\" /bin/sleep 300".to_owned(),
            marker.to_owned(),
        ],
        &setup.clock(),
        setup.dir.path(),
        timeout,
    );
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&held.reached)
        .unwrap_or_else(|_| panic!("the start reaches its spawn within {WITHIN:?}"));
    (held, result)
}

/// Lets the held start go on and checks the late child is killed and reaped.
#[track_caller]
fn release_and_await_the_late_reap(held: HeldSpawn) {
    held.release.send(()).unwrap_or(());
    let pid = Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&held.reaped)
        .unwrap_or_else(|_| panic!("the late child is reaped within {WITHIN:?}"));
    assert!(
        !support::group::alive(pid),
        "the late child's group {pid} is still there"
    );
}

#[test]
fn a_held_spawn_ends_the_start_at_its_deadline() {
    let setup = Setup::with_tools(&json!([]));
    let marker = setup.dir.path().display().to_string();
    let watchdog = fakes::Watchdog::matching(&marker);
    let timeout = Duration::from_secs(5);
    let deadline = setup.fake.now().checked_add(timeout).expect("deadline");
    let (held, result) = starting_held(&setup, &marker, timeout);
    setup.fake.advance_when_parked(
        Some(deadline),
        None,
        timeout,
        &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
    );
    let outcome = Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&result)
        .unwrap_or_else(|_| panic!("the held start ends at its deadline within {WITHIN:?}"));
    assert_eq!(outcome.err(), Some(StartError::Deadline));
    release_and_await_the_late_reap(held);
    assert!(support::group::live().is_empty());
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_stop_during_a_held_spawn_ends_the_start() {
    let setup = Setup::with_tools(&json!([]));
    let marker = setup.dir.path().display().to_string();
    let watchdog = fakes::Watchdog::matching(&marker);
    let (held, result) = starting_held(&setup, &marker, Duration::from_secs(600));
    crate::registry::stop_every_start();
    let grace = setup
        .fake
        .now()
        .checked_add(support::group::GRACE)
        .expect("grace");
    // The start may still be parked on its startup deadline: wait for it to
    // see the stop before the clock moves.
    assert!(
        setup
            .fake
            .await_parked(grace, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "the stopped start waits out the grace"
    );
    setup.fake.advance_when_parked(
        Some(grace),
        None,
        support::group::GRACE,
        &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
    );
    assert_shutdown_failed(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&result)
            .unwrap_or_else(|_| {
                panic!("the held start ends once the grace passes within {WITHIN:?}")
            }),
    );
    release_and_await_the_late_reap(held);
    assert!(support::group::live().is_empty());
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

/// A running server whose hand-over to its start is held: `release` lets it
/// go on. The server writes `marker` when it gets SIGTERM.
struct HeldHandOver {
    setup: Setup,
    watchdog: fakes::Watchdog,
    marker: std::path::PathBuf,
    release: mpsc::Sender<()>,
    result: mpsc::Receiver<Result<super::OpenServer, StartError>>,
}

/// Starts the server under `timeout` with its hand-over held. It reports on
/// the returned [`fakes::children::Ready`] once it runs.
fn starting_with_a_held_hand_over(timeout: Duration) -> (HeldHandOver, fakes::children::Ready) {
    let setup = Setup::with_tools(&json!([]));
    let workspace = setup.dir.path().to_path_buf();
    let watchdog = fakes::Watchdog::matching(&workspace.display().to_string());
    let ready = fakes::children::Ready::new(&workspace);
    let marker = workspace.join("got-term");
    let quoted = |path: &std::path::Path| path.display().to_string().replace('\'', "'\\''");
    // The background sleep inherits the ignored SIGTERM, so the group's
    // signal cannot end the `wait` before the shell's own trap runs.
    let script = format!(
        "trap '' TERM\nsleep 300 & child=$!\n\
         trap 'echo term > \"{}\"; kill -KILL \"$child\"; exit 0' TERM\n\
         echo $$ > '{}'\nwait",
        marker.display(),
        quoted(ready.path()),
    );
    let (release, held) = mpsc::channel::<()>();
    let held = std::sync::Mutex::new(held);
    *super::lock(&AFTER_SPAWN) = Some(std::sync::Arc::new(move || {
        // A dropped sender, or the bound, lets the hand-over go on.
        match Deadline::after(fakes::MUST_SUCCEED_WITHIN).recv(&super::lock(&held)) {
            Ok(()) | Err(_) => {}
        }
    }));
    let result = starting(
        "/bin/bash",
        &["-c".to_owned(), script],
        &setup.clock(),
        &workspace,
        timeout,
    );
    let held = HeldHandOver {
        setup,
        watchdog,
        marker,
        release,
        result,
    };
    (held, ready)
}

/// Starts the server, waits until it runs, and stops every start while the
/// hand-over is held, returning once the start waits out its grace.
fn stopped_during_a_held_hand_over() -> HeldHandOver {
    let (held, ready) = starting_with_a_held_hand_over(Duration::from_secs(600));
    ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    crate::registry::stop_every_start();
    await_the_grace(&held.setup);
    held
}

/// Waits until the stopped start waits out its grace.
#[track_caller]
fn await_the_grace(setup: &Setup) {
    let grace = setup
        .fake
        .now()
        .checked_add(support::group::GRACE)
        .expect("grace");
    assert!(
        setup
            .fake
            .await_parked(grace, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "the stopped start waits for its running server"
    );
}

#[test]
fn a_stop_while_a_running_server_is_handed_over_sends_it_sigterm() {
    let held = stopped_during_a_held_hand_over();
    held.release.send(()).expect("the hand-over is held");
    assert_shutdown_failed(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&held.result)
            .expect("the stopped start ends"),
    );
    let got = std::fs::read_to_string(&held.marker);
    assert_eq!(
        got.ok().as_deref(),
        Some("term\n"),
        "the server saw SIGTERM"
    );
    assert!(support::group::live().is_empty());
    held.watchdog
        .stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_stop_seen_as_the_startup_deadline_passes_still_sends_sigterm() {
    let (claiming, claim) = mpsc::channel();
    let (stopped, stop) = mpsc::channel::<()>();
    // The start has already looked for a stop when this holds it, and its
    // deadline, the fake clock's now, has passed.
    *super::lock(&BEFORE_CLAIM) = Some(Box::new(move || {
        claiming.send(()).unwrap_or(());
        match Deadline::after(fakes::MUST_SUCCEED_WITHIN).recv(&stop) {
            Ok(()) | Err(_) => {}
        }
    }));
    let (held, ready) = starting_with_a_held_hand_over(Duration::ZERO);
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&claim)
        .expect("the start is about to look for its server");
    ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    crate::registry::stop_every_start();
    stopped.send(()).expect("the start is held");
    await_the_grace(&held.setup);
    held.release.send(()).expect("the hand-over is held");
    assert_shutdown_failed(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&held.result)
            .expect("the stopped start ends"),
    );
    let got = std::fs::read_to_string(&held.marker);
    assert_eq!(
        got.ok().as_deref(),
        Some("term\n"),
        "the server saw SIGTERM"
    );
    assert!(support::group::live().is_empty());
    held.watchdog
        .stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_server_handed_over_after_the_grace_is_killed_without_another_stop() {
    let held = stopped_during_a_held_hand_over();
    let (claiming, claim) = mpsc::channel();
    let (look, looking) = mpsc::channel::<()>();
    *super::lock(&BEFORE_CLAIM) = Some(Box::new(move || {
        claiming.send(()).unwrap_or(());
        match Deadline::after(fakes::MUST_SUCCEED_WITHIN).recv(&looking) {
            Ok(()) | Err(_) => {}
        }
    }));
    let (handed, handed_over) = mpsc::channel();
    *super::lock(&AFTER_HAND_OVER) = Some(Box::new(move || handed.send(()).unwrap_or(())));
    let grace = held
        .setup
        .fake
        .now()
        .checked_add(support::group::GRACE)
        .expect("grace");
    held.setup.fake.advance_when_parked(
        Some(grace),
        None,
        support::group::GRACE,
        &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
    );
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&claim)
        .expect("the start is about to look for its server");
    held.release.send(()).expect("the hand-over is held");
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&handed_over)
        .expect("the server is handed over");
    look.send(()).expect("the start is held");
    assert_shutdown_failed(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&held.result)
            .expect("the stopped start ends"),
    );
    assert!(!held.marker.exists(), "a late server got the normal stop");
    assert!(support::group::live().is_empty());
    held.watchdog
        .stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

/// Where [`super::before_lock`] reports, if anywhere.
static BEFORE_LOCK: std::sync::Mutex<Option<mpsc::Sender<&'static str>>> =
    std::sync::Mutex::new(None);

pub(crate) fn before_lock(which: &'static str) {
    if let Some(tx) = super::lock(&BEFORE_LOCK).as_ref() {
        tx.send(which).unwrap_or(());
    }
}

/// Reports each lock a reap is about to take, and the group KILL it
/// sends (`kill`): a reap that skips its signal reports no `kill`.
fn watch_reap_locks() -> mpsc::Receiver<&'static str> {
    let (tx, rx) = mpsc::channel();
    *super::lock(&BEFORE_LOCK) = Some(tx);
    rx
}

/// Waits, under one [`WITHIN`], until a reap reports it is about to take
/// `which`. The loop is one wait: it takes what remains of `wait`, never a
/// fresh bound per take.
#[track_caller]
fn await_lock(locks: mpsc::Receiver<&'static str>, which: &'static str, wait: &Deadline) {
    let wait = *wait;
    fakes::within(
        "the reap to reach its lock",
        Deadline::after(WITHIN),
        move || {
            loop {
                let reached =
                    wait.recv_or_fail(&locks, &format!("the reap reached the {which} lock"));
                if reached == which {
                    return;
                }
            }
        },
    );
}

/// Pauses the next signaller at [`super::before_signal`]: `entered` hears
/// it arrive, and it goes on once `go` is sent.
fn pause_signallers() -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (entered_tx, entered) = mpsc::channel();
    let (go, go_rx) = mpsc::channel::<()>();
    let entered_tx = std::sync::Mutex::new(entered_tx);
    let go_rx = std::sync::Mutex::new(go_rx);
    *super::lock(&BEFORE_SIGNAL) = Some(std::sync::Arc::new(move || {
        super::lock(&entered_tx)
            .send(())
            .expect("the test is waiting");
        super::lock(&go_rx)
            .recv()
            .unwrap_or_else(|_| panic!("the test let the signaller go"));
    }));
    (entered, go)
}

/// Waits, at most [`WITHIN`], until the server's output has ended.
fn await_gone(shared: &super::Shared) {
    let state = super::lock(&shared.inner);
    let (state, _) = shared
        .cv
        .wait_timeout_while(state, WITHIN, |state| !state.gone)
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(state.gone, "the server's output ended within {WITHIN:?}");
}

#[test]
fn a_reap_unlists_under_the_shared_list_lock_before_it_waits() {
    let setup = Setup::with_tools(&json!([{"name": "hang"}]));
    setup.result("hang", "hang");
    let opened = setup.start_expect(Duration::from_secs(5));
    let pid = setup.pid();
    // Held while the stop runs: the reap cannot unlist under it, so it
    // waits with the child still unreaped.
    let live = support::group::live();
    let locks = watch_reap_locks();
    let (stopped_tx, stopped) = mpsc::channel();
    thread::spawn(move || {
        opened.server.stop();
        stopped_tx.send(()).expect("collected");
    });
    let wait = Deadline::after(WITHIN);
    await_lock(locks, "live", &wait);
    assert!(
        fakes::kill_pid(pid, "0").expect("probe"),
        "the pid was reaped while the shared list was held"
    );
    drop(live);
    Deadline::after(WITHIN)
        .recv(&stopped)
        .unwrap_or_else(|_| panic!("the stop returned within {WITHIN:?}"));
    assert!(
        !fakes::kill_pid(pid, "0").expect("probe"),
        "pid {pid} is still there after the stop"
    );
    assert!(
        !support::group::live().contains(pid),
        "pid {pid} is still listed after its reap"
    );
}

#[test]
fn stop_holds_the_child_unreaped_while_it_sends_sigterm() {
    let setup = Setup::with_tools(&json!([{"name": "hang"}]));
    let opened = lingering(&setup, "exit 0");
    let server = std::sync::Arc::new(opened.server);
    let shared = std::sync::Arc::clone(&server.inner.shared);
    let pid = match &server.inner.peer {
        super::Peer::Child(child) => super::lock(child).as_ref().expect("unreaped").0.id(),
        super::Peer::Remote(_) => panic!("a stdio-only test met a remote server"),
    };
    let (entered, go) = pause_signallers();
    let stopping = std::sync::Arc::clone(&server);
    let (stopped_tx, stopped) = mpsc::channel();
    thread::spawn(move || {
        stopping.stop();
        stopped_tx.send(()).expect("collected");
    });
    Deadline::after(WITHIN)
        .recv(&entered)
        .unwrap_or_else(|_| panic!("stop reached its SIGTERM within {WITHIN:?}"));
    // A reap races the paused SIGTERM: it cannot take the child while stop
    // holds it, so the server is neither killed nor reaped yet.
    let locks = watch_reap_locks();
    let reaping = std::sync::Arc::clone(&server);
    let (reaped_tx, reaped) = mpsc::channel();
    thread::spawn(move || {
        reaping.reap();
        reaped_tx.send(()).expect("collected");
    });
    let wait = Deadline::after(WITHIN);
    await_lock(locks, "child", &wait);
    assert!(
        fakes::kill_pid(pid, "0").expect("probe"),
        "the server was reaped while stop held it"
    );
    assert!(
        reaped.try_recv().is_err(),
        "the reap finished under the SIGTERM"
    );
    assert!(!super::lock(&shared.inner).gone, "the server still runs");
    go.send(()).expect("stop waits");
    // The SIGTERM ends the server: the clock never moves.
    Deadline::after(WITHIN)
        .recv(&stopped)
        .unwrap_or_else(|_| panic!("stop returned within {WITHIN:?}"));
    Deadline::after(WITHIN)
        .recv(&reaped)
        .unwrap_or_else(|_| panic!("the reap finished within {WITHIN:?}"));
    assert!(!support::group::live().contains(pid));
}

#[test]
fn a_reap_after_an_observed_child_exit_sends_no_group_kill() {
    // The leader exits while a grandchild holds its stdout open, so the
    // reader never sees EOF and the wait loop observes the exit through
    // `try_wait`, which reaps the leader: the pid is then free for reuse,
    // so the later reap must skip its group KILL. Without the guard the
    // KILL would reach the grandchild's group. The reap reports each lock
    // it takes and the kill it sends on one channel; the failed start's
    // drop already ran its reap, so draining finds the full sequence with
    // no wait.
    let setup = Setup::with_tools(&json!([]));
    let workspace = setup.workspace();
    let grandchild = workspace.join("grandchild.pid");
    let quoted = grandchild.display().to_string().replace('\'', "'\\''");
    let script = format!("sleep 30 & echo $! > '{quoted}'; exit 1");
    let locks = watch_reap_locks();
    let error = Setup::start_result(
        "/bin/bash",
        &["-c".to_owned(), script],
        &workspace,
        &setup.clock(),
        Duration::from_secs(5),
    )
    .err()
    .expect("an exit with a held stdout fails the start");
    assert!(
        matches!(error, StartError::StartFailed(_)),
        "unexpected error: {error}"
    );
    let mut saw_live = false;
    let mut saw_kill = false;
    while let Ok(which) = locks.try_recv() {
        saw_live |= which == "live";
        saw_kill |= which == "kill";
    }
    assert!(saw_live, "the reap unlisted under the shared list's lock");
    assert!(
        !saw_kill,
        "the reap sent no group KILL after the observed exit"
    );
    // The skipped KILL leaves the grandchild alive: its pid may be reused,
    // so no group signal may use it. The write runs before the leader's
    // exit, so the file is there once the start has failed.
    let pid: u32 = std::fs::read_to_string(&grandchild)
        .expect("grandchild pid")
        .trim()
        .parse()
        .expect("a pid");
    assert!(
        fakes::kill_pid(pid, "0").expect("probe"),
        "the grandchild outlives the skipped KILL"
    );
    // Hygiene for the teardown: kill it so no holder outlives the fixture.
    // SIGKILL is fatal, so the holder wait below ends on its death.
    fakes::kill_pid(pid, "KILL").expect("the grandchild is killed");
}

/// A server start on its own thread; the receiver hears the outcome.
fn starting(
    command: &str,
    args: &[String],
    clock: &std::sync::Arc<dyn Clock>,
    workspace: &std::path::Path,
    timeout: Duration,
) -> mpsc::Receiver<Result<super::OpenServer, StartError>> {
    let command = command.to_owned();
    let args = args.to_owned();
    let clock = std::sync::Arc::clone(clock);
    let workspace = workspace.to_path_buf();
    let (done, result) = mpsc::channel();
    thread::spawn(move || {
        let outcome = Server::start(
            &command,
            &args,
            &BTreeMap::new(),
            &workspace,
            &clock,
            timeout,
            "0.0.0",
        );
        done.send(outcome).expect("collected");
    });
    result
}

/// A server that never answers and ignores SIGTERM: `trap '' TERM` is
/// inherited across `exec`, so `sleep` holds its stdout pipe open until it
/// is killed. The script writes its pid to `ready` after installing the
/// trap and reading the client's first line, so the wait below proves the
/// trap is set and the start's spawn has returned before the stop signals
/// it. The workspace path rides along as argv[0], surviving the `exec`:
/// the test arms a watchdog matching it before the start.
fn starting_silent_ignoring(
    ready: &std::path::Path,
    clock: &std::sync::Arc<dyn Clock>,
    workspace: &std::path::Path,
    timeout: Duration,
) -> mpsc::Receiver<Result<super::OpenServer, StartError>> {
    let quoted = ready.display().to_string().replace('\'', "'\\''");
    let marker = workspace.display().to_string().replace('\'', "'\\''");
    let script =
        format!("trap '' TERM\nread -r _\necho $$ > '{quoted}'\nexec -a '{marker}' sleep 300");
    starting(
        "/bin/bash",
        &["-c".to_owned(), script],
        clock,
        workspace,
        timeout,
    )
}

fn assert_shutdown_failed(outcome: Result<super::OpenServer, StartError>) {
    match outcome {
        Err(StartError::StartFailed(message)) => assert_eq!(
            message, "Fiber is shutting down.",
            "unexpected message: {message}"
        ),
        Err(StartError::Deadline) => panic!("a stopped start is not a deadline"),
        Err(StartError::Login(_)) => panic!("a stopped child cannot require an HTTP login"),
        Err(StartError::SecretMissing { .. } | StartError::SecretUnreadable { .. }) => {
            panic!("a stopped start names no secret")
        }
        Ok(_) => panic!("a stopped start does not open"),
    }
}

#[test]
fn a_stopped_start_waits_out_the_grace_before_its_kill() {
    // Without the grace wait the stop would kill at once, as a plain
    // shutdown and reap does: the probe below pins the wait.
    let setup = Setup::with_tools(&json!([]));
    let workspace = setup.dir.path().to_path_buf();
    let ready = fakes::children::Ready::new(setup.dir.path());
    // Armed before the start on the marker the script carries as argv[0]:
    // a failure below still kills the detached group.
    let watchdog = fakes::Watchdog::matching(&workspace.display().to_string());
    let result = starting_silent_ignoring(
        ready.path(),
        &setup.clock(),
        &workspace,
        Duration::from_secs(600),
    );
    let pid = ready
        .wait(fakes::Deadline::after(WITHIN))
        .into_iter()
        .next()
        .expect("the ready line holds the server's pid");
    // The script writes its pid only once `trap '' TERM` is set, so the
    // stop below cannot signal before it ignores SIGTERM, and only after
    // the client's first line, so it cannot land while the spawn runs.
    crate::registry::stop_every_start();
    let grace = setup
        .fake
        .now()
        .checked_add(support::group::GRACE)
        .expect("grace");
    assert!(
        setup
            .fake
            .await_parked(grace, fakes::Deadline::after(WITHIN)),
        "the stop waits out the grace within {WITHIN:?}"
    );
    assert!(
        fakes::kill_pid(pid, "0").expect("probe"),
        "the server was killed before the grace passed"
    );
    setup.fake.advance_when_parked(
        Some(grace),
        None,
        support::group::GRACE,
        &Deadline::after(WITHIN),
    );
    assert_shutdown_failed(
        Deadline::after(WITHIN)
            .recv(&result)
            .unwrap_or_else(|_| panic!("the start ends once the grace passes within {WITHIN:?}")),
    );
    assert!(
        !fakes::kill_pid(pid, "0").expect("probe"),
        "the server was reaped after the grace"
    );
    assert!(support::group::live().is_empty());
    watchdog.stand_down(fakes::Deadline::after(WITHIN));
}

#[test]
fn a_stopped_start_whose_server_exits_on_sigterm_returns_without_the_clock_moving() {
    let setup = Setup::with_tools(&json!([]));
    let workspace = setup.dir.path().to_path_buf();
    // Silent, but SIGTERM ends it: its output ends inside the grace.
    // Armed before the start: the marker survives `exec` as argv[0], so
    // a failure below still kills the detached group.
    let marker = workspace.display().to_string();
    let watchdog = fakes::Watchdog::matching(&marker);
    let ready = fakes::children::Ready::new(&workspace);
    let script = silent_script(ready.path(), &marker);
    let start_deadline = setup
        .fake
        .now()
        .checked_add(Duration::from_secs(600))
        .expect("deadline");
    let result = starting(
        "/bin/bash",
        &["-c".to_owned(), script],
        &setup.clock(),
        &workspace,
        Duration::from_secs(600),
    );
    ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    assert!(
        setup
            .fake
            .await_parked(start_deadline, fakes::Deadline::after(WITHIN)),
        "the start waits on its startup deadline within {WITHIN:?}"
    );
    assert_eq!(
        support::group::live().len(),
        1,
        "the start listed its child before it waited"
    );
    let before = setup.fake.now();
    crate::registry::stop_every_start();
    assert_shutdown_failed(
        Deadline::after(WITHIN).recv(&result).unwrap_or_else(|_| {
            panic!("the start ends without the clock moving within {WITHIN:?}")
        }),
    );
    assert_eq!(setup.fake.now(), before, "the clock never moved");
    assert!(support::group::live().is_empty());
    watchdog.stand_down(fakes::Deadline::after(WITHIN));
}

#[test]
fn a_start_after_stop_every_start_spawns_nothing() {
    let setup = Setup::with_tools(&json!([]));
    crate::registry::stop_every_start();
    let workspace = setup.dir.path().to_path_buf();
    let result = starting(
        "/bin/true",
        &[],
        &setup.clock(),
        &workspace,
        Duration::from_secs(5),
    );
    assert_shutdown_failed(
        Deadline::after(WITHIN)
            .recv(&result)
            .unwrap_or_else(|_| panic!("the start returns at once within {WITHIN:?}")),
    );
    assert!(
        support::group::live().is_empty(),
        "nothing spawned after the stop"
    );
}

#[test]
fn is_gone_turns_true_once_the_server_exits() {
    let setup = Setup::with_tools(&json!([{"name": "hang"}]));
    let opened = setup.start_expect(Duration::from_secs(5));
    assert!(!opened.server.is_gone(), "a running server is not gone");
    let shared = std::sync::Arc::clone(&opened.server.inner.shared);
    fakes::kill_pid(setup.pid(), "KILL").expect("the server dies");
    await_gone(&shared);
    assert!(opened.server.is_gone());
}

#[test]
fn a_server_that_stops_reading_stdin_ends_every_call_gone() {
    let setup = Setup::new();
    setup.tools(&json!([{"name": "big"}]));
    let fixture = fakes::mcp_fixture().display().to_string();
    let dir = setup.dir.path().display().to_string();
    let script = "if [ -e \"$2/started\" ]; then exit 1; fi\ntouch \"$2/started\"\ni=0; while [ $i -lt 3 ] && IFS= read -r line; do printf '%s\\n' \"$line\"; i=$((i+1)); done | \"$1\" \"$2\"\nread -r _ < \"$2/hold\"\n";
    let hold = setup.dir.path().join("hold");
    fakes::fifo(&hold);
    let mut spec = setup.spec("fx");
    spec.stdio_mut().command = "/bin/bash".to_owned();
    spec.stdio_mut().args = vec![
        "-c".to_owned(),
        script.to_owned(),
        "wedged".to_owned(),
        fixture,
        dir,
    ];
    let started = setup.start(vec![spec]);
    assert!(started.failed.is_empty());
    let tool = setup.tool(&started, "mcp__fx__big");
    let pad = "x".repeat(128 * 1024);
    let mut arguments = serde_json::Map::new();
    arguments.insert("pad".to_owned(), serde_json::Value::from(pad));
    let arguments = std::sync::Arc::new(arguments);
    let calls = super::WRITE_QUEUE + 2;
    let (done, results) = mpsc::channel();
    for _ in 0..calls {
        let done = done.clone();
        let tool = std::sync::Arc::clone(&tool);
        let arguments = std::sync::Arc::clone(&arguments);
        std::thread::spawn(move || {
            let output = tool.run(
                &arguments,
                &fakes::CancelToken::new(),
                &fakes::Recorder::default(),
            );
            done.send(output).expect("collected");
        });
    }
    drop(done);
    let outputs = fakes::within(
        "every wedged call to end",
        Deadline::after(WITHIN),
        move || results.into_iter().collect::<Vec<_>>(),
    );
    assert_eq!(outputs.len(), calls);
    for output in &outputs {
        assert_eq!(
            output.error.as_ref().map(|error| &error.code),
            Some(&contract::ErrorCode::McpServerUnavailable),
            "every call ends unavailable",
        );
    }
    let died = outputs
        .iter()
        .flat_map(|output| output.servers.iter())
        .filter(|record| {
            matches!(
                record,
                contract::tool::ServerRecord::Failed(failed)
                    if failed.reason == contract::events::ServerFailure::Died
            )
        })
        .count();
    assert_eq!(died, 1, "exactly one death is recorded");
    setup.stop(started.servers);
}

#[test]
fn a_secret_start_error_names_the_secret_never_its_value() {
    let missing = format!(
        "{:?}",
        StartError::SecretMissing {
            name: "mcp.fx.S".to_owned(),
        }
    );
    assert!(missing.contains("mcp.fx.S"), "{missing}");
    let unreadable = format!(
        "{:?}",
        StartError::SecretUnreadable {
            name: "mcp.fx.S".to_owned(),
            why: "denied".to_owned(),
        }
    );
    assert!(unreadable.contains("mcp.fx.S"), "{unreadable}");
    assert!(unreadable.contains("denied"), "{unreadable}");
}

#[test]
fn error_enums_report_each_case_as_a_sentence() {
    assert_eq!(
        format!("{}", StartError::Deadline),
        "The server did not answer before its startup deadline.",
    );
    assert_eq!(
        format!(
            "{}",
            CallError::JsonRpc {
                code: -32601,
                message: "Method not found.".to_owned(),
            }
        ),
        "The server answered JSON-RPC error -32601: Method not found.",
    );
}
