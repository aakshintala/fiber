//! A session-owned process is refused `from_session` when it answers an
//! approval, steers its own session, or asks for a pairing code
//! (`docs/permissions.md`, "Sessions on the sockets"). The socket client in
//! each test is a shell the session itself runs, so the kernel sees a
//! session process in its ancestry; a client the test process opens
//! directly is never session-owned.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::print_stderr,
    reason = "test helpers; a failure is the test's; a skip prints its reason"
)]

use crate::support;

use std::fs;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use serde_json::{Value, json};
use support::{
    HubProc, SessionGuard, Setup, Socket, connect_hub, function_call, hello, recv_answer,
    start_session, stream, subscribe, text_reply, until, until_after,
};

/// A probe the session's own `shell` runs: it opens the hub socket, sends
/// one command line, and prints the command's answer. The probe is a child
/// of the session process, so the kernel walk from its socket passes a
/// session process.
const PROBE: &str = r#"import json, socket, sys
path = sys.argv[1]
target = sys.argv[2]
sub_id = sys.argv[3]
lines = [json.loads(a) for a in sys.argv[4:]]
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(path)
f = s.makefile("r")
f.readline()


def wait_for(cid):
    while True:
        l = f.readline()
        if not l:
            print("SOCKET_CLOSED")
            sys.exit(0)
        try:
            v = json.loads(l)
        except Exception:
            continue
        p = v.get("payload", {})
        if isinstance(p, dict) and p.get("command_id") == cid:
            return v


if sub_id != "-":
    sub = {"id": sub_id, "session_id": target, "command": "subscribe", "args": {"level": "full"}}
    s.sendall((json.dumps(sub) + "\n").encode())
    wait_for(sub_id)
for line in lines:
    cid = line["id"]
    s.sendall((json.dumps(line) + "\n").encode())
    if line is lines[-1]:
        print(json.dumps(wait_for(cid)))
    else:
        wait_for(cid)
"#;

/// Starts a nested hub below the caller session, then asks that hub to start
/// and prompt a session. A successful socket connection is the readiness
/// signal; the probe does not sleep on a real clock.
const FOREIGN_HUB_PROBE: &str = r#"import json, os, socket, subprocess, sys
fiber, root, home, workspace = sys.argv[1:]
env = os.environ.copy()
env.update({"HOME": root, "FIBER_HOME": home, "FIBER_TEST_FAKE_KEY": "sk-test"})
hub = subprocess.Popen([fiber, "hub", "serve"], cwd=root, env=env,
                       stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                       stderr=subprocess.DEVNULL)
s = None
session = None
session_file = None
target = None
direct_target = None

def wait_for(reader, cid):
    while True:
        line = reader.readline()
        if not line:
            raise RuntimeError("the nested socket closed before its answer")
        try:
            value = json.loads(line)
        except Exception:
            continue
        payload = value.get("payload", {})
        if isinstance(payload, dict) and payload.get("command_id") == cid:
            return value

try:
    path = os.path.join(home, "run", "hub")
    while True:
        if hub.poll() is not None:
            raise RuntimeError("the nested hub exited before accepting a connection")
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            s.connect(path)
            break
        except (FileNotFoundError, ConnectionRefusedError):
            s.close()
            s = None
    f = s.makefile("r")
    if not f.readline():
        raise RuntimeError("the nested hub closed before its greeting")

    def send(value):
        s.sendall((json.dumps(value) + "\n").encode())
        return wait_for(f, value["id"])

    started = send({"id": "c_nested_start", "command": "start",
                    "args": {"workspace": workspace}})
    if started.get("kind") != "command_accepted":
        raise RuntimeError("nested session did not start: " + json.dumps(started))
    target = started["payload"]["result"]["session_id"]
    subscribed = send({"id": "c_nested_sub", "session_id": target,
                       "command": "subscribe", "args": {"level": "full"}})
    if subscribed.get("kind") != "command_accepted":
        raise RuntimeError("nested session did not subscribe: " + json.dumps(subscribed))

    started_direct = send({"id": "c_nested_start_direct", "command": "start",
                           "args": {"workspace": workspace}})
    if started_direct.get("kind") != "command_accepted":
        raise RuntimeError("direct-route session did not start: " + json.dumps(started_direct))
    direct_target = started_direct["payload"]["result"]["session_id"]
    direct_subscribed = send({"id": "c_nested_direct_sub", "session_id": direct_target,
                              "command": "subscribe", "args": {"level": "full"}})
    if direct_subscribed.get("kind") != "command_accepted":
        raise RuntimeError("direct-route session did not subscribe: " + json.dumps(direct_subscribed))

    answer = send({"id": "c_foreign_hub_prompt", "session_id": target,
                   "command": "prompt",
                   "args": {"content": [{"type": "text", "text": "from another hub"}]}})
    session = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    session.connect(os.path.join(home, "run", direct_target))
    session_file = session.makefile("r")
    session.sendall((json.dumps({"id": "c_nested_session_sub", "command": "subscribe",
                                 "args": {"level": "full"}}) + "\n").encode())
    wait_for(session_file, "c_nested_session_sub")
    direct_command = {"id": "c_foreign_direct_prompt", "command": "prompt",
                      "args": {"content": [{"type": "text", "text": "from another hub"}]}}
    session.sendall((json.dumps(direct_command) + "\n").encode())
    direct_answer = wait_for(session_file, "c_foreign_direct_prompt")
    session.sendall((json.dumps({"id": "c_nested_close_direct", "command": "close"}) + "\n").encode())
    wait_for(session_file, "c_nested_close_direct")
    while session_file.readline():
        pass
    session.close()
    session = None
    send({"id": "c_nested_close_hub", "session_id": target, "command": "close"})
    print(json.dumps({"hub": answer, "direct": direct_answer}), flush=True)
finally:
    if session is not None:
        try:
            session.sendall((json.dumps({"id": "c_nested_cleanup", "command": "close"}) + "\n").encode())
            while session_file.readline():
                pass
        except Exception:
            pass
        session.close()
    if s is not None:
        s.close()
    if hub.poll() is None:
        hub.kill()
    hub.wait()
"#;

/// Writes the probe beside the workspace and returns its path.
fn write_probe(setup: &Setup) -> String {
    let path = setup.workspace().join("probe.py");
    fs::write(&path, PROBE).unwrap();
    path.to_string_lossy().into_owned()
}

/// A probe the session's shell runs to steer an ask session the same shell
/// started in the background: the ask's stdout is a fifo, so the probe
/// blocks reading its first lines until the ask session's id appears, then
/// subscribes to the ask and steers it. Both the ask and the probe are
/// children of the shell, so neither is the other's parent.
const PROBE_FIFO: &str = r#"import json, socket, sys, threading
fifo_path = sys.argv[1]
hub_path = sys.argv[2]
fifo = open(fifo_path)
ask_id = None
for line in fifo:
    try:
        v = json.loads(line)
    except Exception:
        continue
    if isinstance(v, dict) and v.get("session_id"):
        ask_id = v["session_id"]
        break
print(json.dumps({"ask_session": ask_id}), flush=True)

def drain():
    for _ in fifo:
        pass
threading.Thread(target=drain, daemon=True).start()

s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(hub_path)
f = s.makefile("r")
f.readline()
sub = {"id": "c_fifo_sub", "session_id": ask_id, "command": "subscribe", "args": {"level": "full"}}
s.sendall((json.dumps(sub) + "\n").encode())
while True:
    v = json.loads(f.readline())
    if isinstance(v, dict) and v.get("payload", {}).get("command_id") == "c_fifo_sub":
        break
steer = {"id": "c_fifo_steer", "session_id": ask_id, "command": "steer", "args": {"content": [{"type": "text", "text": "from the shell"}]}}
s.sendall((json.dumps(steer) + "\n").encode())
while True:
    v = json.loads(f.readline())
    if isinstance(v, dict) and v.get("payload", {}).get("command_id") == "c_fifo_steer":
        print(json.dumps(v), flush=True)
        break
"#;

/// Writes the fifo probe beside the workspace and returns its path.
fn write_fifo_probe(setup: &Setup) -> String {
    let path = setup.workspace().join("probe_fifo.py");
    fs::write(&path, PROBE_FIFO).unwrap();
    path.to_string_lossy().into_owned()
}

/// A `fiber ask` child of the test with its stdout lines sent over a
/// channel: the test reads the ask session's id off the stream while the
/// drain keeps the ask from blocking on a full pipe. Stderr is drained the
/// same way and dropped.
struct Ask {
    child: Child,
    group: u32,
    lines: mpsc::Receiver<String>,
}

/// Starts `fiber ask` with `args` as a child of the test, in its own
/// process group. The prompt names the workspace so the workspace guard
/// reaps the child when the test fails before its explicit wait.
fn spawn_ask(setup: &Setup, args: &[&str]) -> Ask {
    use std::os::unix::process::CommandExt as _;
    let mut command = Command::new(crate::support::fiber_release_binary());
    command
        .args(args)
        .current_dir(setup.workspace())
        .env_clear()
        .envs(fakes::child_env())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", setup.home().parent().unwrap())
        .env("FIBER_HOME", setup.home())
        .env("FIBER_TEST_FAKE_KEY", "sk-test")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = command.spawn().unwrap();
    let group = child.id();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, lines) = mpsc::channel();
    thread::spawn(move || {
        use std::io::BufRead as _;
        for line in std::io::BufReader::new(stdout).lines() {
            match tx.send(line.unwrap_or_default()) {
                Ok(()) => {}
                Err(mpsc::SendError(_)) => break,
            }
        }
    });
    thread::spawn(move || {
        use std::io::Read as _;
        let mut sink = Vec::new();
        let _drained = std::io::BufReader::new(stderr).read_to_end(&mut sink);
    });
    Ask {
        child,
        group,
        lines,
    }
}

/// The ask session's id, read off the ask child's stdout stream within the
/// one deadline: every receive takes what remains of it, and expiry names
/// the wait.
fn ask_session_id(ask: &Ask, deadline: fakes::Deadline) -> String {
    loop {
        match deadline.recv(&ask.lines) {
            Ok(line) => {
                if let Ok(value) = serde_json::from_str::<Value>(&line)
                    && let Some(id) = value.get("session_id").and_then(Value::as_str)
                {
                    return id.to_owned();
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                panic!("waited until the deadline for the ask session's id")
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("the ask child exited before printing its session id")
            }
        }
    }
}

/// Waits under the deadline for the ask child to exit, killing its group
/// when it does not.
fn wait_ask(ask: Ask, deadline: fakes::Deadline, what: &str) {
    let Ask {
        mut child,
        group,
        lines: _,
    } = ask;
    let (done, finished) = mpsc::channel();
    thread::spawn(move || done.send(child.wait()).unwrap());
    match deadline.recv(&finished) {
        Ok(status) => {
            status.expect("the ask child's wait keeps its status");
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            support::expired(deadline, group, &finished, &format!("{what} to exit"));
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            panic!("the wait thread of {what} ended before it exited")
        }
    }
    assert!(
        !fakes::group_alive(group),
        "{what} left a process in its group behind"
    );
}

/// Sends `shell` running the probe with `line` to `session` through the
/// hub, and returns the probe's printed answer line.
fn probe_answer(
    client: &Socket,
    session: &str,
    probe: &str,
    hub_socket: &str,
    line: &Value,
) -> Value {
    probe_answer_via(client, session, probe, hub_socket, true, line)
}

/// As [`probe_answer`], subscribing the probe's own hub connection to
/// `session` first when `subscribe_first`: relayed session commands need
/// the connection subscribed, and the refusal under test applies after
/// that check.
fn probe_answer_via(
    client: &Socket,
    session: &str,
    probe: &str,
    hub_socket: &str,
    subscribe_first: bool,
    line: &Value,
) -> Value {
    probe_answer_full(
        client,
        session,
        session,
        &format!("python3 {probe} {hub_socket}"),
        subscribe_first,
        line,
    )
}

/// Starts the hub, arms the workspace guard, and starts one idle session.
fn start_hub_and_session(
    setup: &Setup,
    server: &fakes::ProviderServer,
    content: &str,
) -> (
    Arc<Mutex<Option<HubProc>>>,
    Socket,
    SessionGuard,
    String,
    support::Subscribed,
) {
    setup.provider(server);
    let hub: Arc<Mutex<Option<HubProc>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_hub(setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let session = start_session(&client, &workspace, content);
    let sub = subscribe(&client, &session);
    (hub, client, guard, session, sub)
}

fn close_all(client: &Socket, sessions: &[&str], subs: &[&support::Subscribed]) {
    for (n, session) in sessions.iter().enumerate() {
        let id = format!("c_close_{n}");
        client.send(&json!({"id": id, "session_id": session, "command": "close"}).to_string());
        let closed = recv_answer(client, &id, "the close acknowledgement");
        assert_eq!(closed["kind"], "command_accepted", "{closed}");
    }
    // Wait for every session to exit before killing the hub: a close the
    // hub never forwards leaves the session up and `wait_gone` times out.
    // One wait collects every requested exit: `until` consumes the lines
    // it reads, so a wait per session drops another session's exit when
    // it arrives first and the next wait times out.
    let mut remaining: Vec<&str> = sessions.to_vec();
    // One bound per session: a line the fold replayed for its own session
    // never ends the wait, mirroring [`until_after`]'s skip rule, which
    // takes a single subscription and cannot cover every session here.
    support::until(client, "the sessions exited", |line| {
        let replayed = line.get("seq").and_then(Value::as_u64).is_some_and(|seq| {
            subs.iter().any(|sub| {
                sub.session.as_deref() == line.get("session_id").and_then(Value::as_str)
                    && sub.last_seq.is_some_and(|last| seq <= last)
            })
        });
        if !replayed
            && line["kind"] == "fiber_exited"
            && let Some(exited) = line["session_id"].as_str()
            && let Some(pos) = remaining.iter().position(|wanted| *wanted == exited)
        {
            remaining.remove(pos);
        }
        remaining.is_empty()
    });
}

#[track_caller]
fn finish(
    hub: Arc<Mutex<Option<HubProc>>>,
    client: Socket,
    guard: SessionGuard,
    sessions: &[&str],
    subs: &[&support::Subscribed],
) {
    close_all(&client, sessions, subs);
    drop(client);
    hub.lock().unwrap().take().unwrap().kill_and_wait();
    guard.wait_gone();
}

/// A `delegate_spawn` call for `model`: the parent's first reply.
fn spawn_call(model: &str) -> Value {
    function_call(
        "call_delegate",
        "delegate_spawn",
        &json!({"description": "scan", "prompt": "say hello", "model": model}),
    )
}

/// The job id the `Started delegate <id>.` receipt names.
fn job_id_of(text: &str) -> String {
    let marker = "Started delegate ";
    let start = text.find(marker).unwrap() + marker.len();
    text[start..]
        .split([' ', '.', '"', '\\'])
        .next()
        .unwrap()
        .to_owned()
}

/// Sends `command` to `session` through the hub's `shell` and returns the
/// probe's printed answer line: the dispatch and answer parsing shared by
/// the hub-socket and session-socket probes.
#[track_caller]
fn run_probe_command(client: &Socket, session: &str, command: String) -> Value {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_SHELL_ID: AtomicU64 = AtomicU64::new(0);
    // Command ids are admitted once across connections, so each dispatch
    // mints a fresh shell id instead of reusing the probe line's id.
    let shell_id = format!(
        "c_shell_probe_{}",
        NEXT_SHELL_ID.fetch_add(1, Ordering::Relaxed)
    );
    client.send(
        &json!({
            "id": shell_id,
            "session_id": session,
            "command": "shell",
            "args": {"command": command, "send": false},
        })
        .to_string(),
    );
    let ack = recv_answer(client, &shell_id, "the shell acknowledgement");
    assert_eq!(ack["kind"], "command_accepted", "{ack}");
    let result = &ack["payload"]["result"];
    let text = result
        .get("output")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| result.to_string());
    let printed = text
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with('{'))
        .unwrap_or_else(|| panic!("the shell printed no answer line: {ack}"));
    serde_json::from_str(printed).unwrap()
}

/// As [`probe_answer`], but the probe's parent runs `runner` with the quoted
/// command lines appended (instead of `python3 {probe} {hub_socket}`), and
/// the probe subscribes to `target` while the shell runs in `session`: a
/// fake session ancestor for runners like `xargs sh session ...`.
fn probe_answer_full(
    client: &Socket,
    session: &str,
    target: &str,
    runner: &str,
    subscribe_first: bool,
    line: &Value,
) -> Value {
    // The subscribe id is unique to this probe call: command ids are
    // admitted once across connections, so a second probe reusing
    // `c_probe_sub` would be rejected and proceed unsubscribed.
    let sub_id = if subscribe_first {
        format!("c_sub_{}", line["id"].as_str().unwrap())
    } else {
        "-".to_owned()
    };
    let command = format!("{runner} '{target}' '{sub_id}' '{line}'");
    run_probe_command(client, session, command)
}

/// Runs the probe as a direct child of the test, with `program` and `args`
/// naming the whole command line: the child runs in its own process group,
/// and its first `{` line is the command's answer. A hang kills the whole
/// group at the one deadline instead of hanging the test. Unlike the
/// session-shell probes, this child's only session-shaped ancestor is the
/// fake `fiber` the arguments name, so it isolates what the fake adds.
/// `program` is an absolute path, so no PATH lookup is involved.
fn run_probe_direct(setup: &Setup, program: &std::path::Path, args: &[&str]) -> Value {
    use std::io::BufRead as _;
    use std::os::unix::process::CommandExt as _;
    let mut child = Command::new(program)
        .args(args)
        .current_dir(setup.workspace())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let group = child.id();
    let stdout = child.stdout.take().unwrap();
    let (tx, lines) = mpsc::channel();
    thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            match tx.send(line.unwrap_or_default()) {
                Ok(()) => {}
                Err(mpsc::SendError(_)) => break,
            }
        }
    });
    let deadline = setup.deadline;
    let printed = loop {
        match deadline.recv(&lines) {
            Ok(line) => {
                let trimmed = line.trim().to_owned();
                if trimmed.starts_with('{') {
                    break trimmed;
                }
            }
            Err(_) => {
                match fakes::kill_group(group, "KILL") {
                    Ok(_) | Err(_) => {}
                }
                let _reaped = child.wait();
                panic!("waited until the deadline for the direct probe to answer");
            }
        }
    };
    match fakes::kill_group(group, "KILL") {
        Ok(_) | Err(_) => {}
    }
    let _reaped = child.wait();
    serde_json::from_str(&printed).unwrap()
}

/// The probe subscribes to `target` while running in `session`'s shell.
fn probe_answer_to(
    client: &Socket,
    session: &str,
    target: &str,
    probe: &str,
    hub_socket: &str,
    line: &Value,
) -> Value {
    probe_answer_full(
        client,
        session,
        target,
        &format!("python3 {probe} {hub_socket}"),
        true,
        line,
    )
}

/// Installs provider `name` with model `m` at `server`'s URL.
fn install_model(setup: &Setup, name: &str, server: &fakes::ProviderServer) {
    let source = setup.root.path().join(format!("src-{name}"));
    let mut manifest = json!({"name": name, "version": "v0.0.0", "fiber": "0.0.0", "api": 1});
    manifest["providers"] = Value::Object(
        [(name.to_owned(), json!([format!("{}/v1", server.url())]))]
            .into_iter()
            .collect(),
    );
    support::write_json(&source.join("extension.json"), &manifest);
    support::write_json(
        &source.join(format!("providers/{name}.json")),
        &json!({
            "name": name,
            "credential": {"env": "FIBER_TEST_FAKE_KEY"},
            "models": [{"id": "m", "protocol": "openai-responses", "base_url": format!("{}/v1", server.url()), "context_window": 100000}]
        }),
    );
    let request = extensions::Request::Path(source);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.0.0",
        None,
    );
}

/// Points the home at `pa/m` with a `pa/m` reviewer and a far idle exit so
/// delegates stay up, and allows the delegate tools plus the probe shell.
fn configure_delegates(setup: &Setup) {
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m"},
            "session": {"idle_exit_ms": 3600000}}),
    );
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n{}\n{}\n",
            json!({"decision": "allow", "tool": "delegate_spawn", "prefix": ""}),
            json!({"decision": "allow", "tool": "delegate_message", "prefix": ""}),
            json!({"decision": "allow", "tool": "shell", "prefix": ""}),
        ),
    )
    .unwrap();
}

#[test]
fn shell_child_reply_to_approval_is_refused_from_session() {
    let setup = Setup::new();
    fs::write(
        setup.home().join("rules"),
        serde_json::json!({"decision": "ask", "tool": "shell", "prefix": "echo"}).to_string(),
    )
    .unwrap();
    let server = fakes::ProviderServer::start([
        stream(&[function_call(
            "call_1",
            "shell",
            &json!({"command": "echo hi"}),
        )]),
        hello(),
        hello(),
        hello(),
    ])
    .unwrap();
    let probe = write_probe(&setup);
    let hub_socket = setup.hub_socket().to_string_lossy().into_owned();
    let (hub, client, guard, session, sub) = start_hub_and_session(&setup, &server, "run it");
    let requested = until(&client, "the approval request", |line| {
        line["kind"] == "permission_requested"
    });
    let request_id = requested
        .iter()
        .find(|line| line["kind"] == "permission_requested")
        .expect("the approval was raised")["payload"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let answer = probe_answer(
        &client,
        &session,
        &probe,
        &hub_socket,
        &json!({
            "id": "c_probe_reply",
            "session_id": session,
            "command": "reply",
            "args": {"request_id": request_id, "decision": "allow"},
        }),
    );
    assert_eq!(answer["kind"], "command_rejected", "{answer}");
    assert_eq!(answer["payload"]["code"], "from_session", "{answer}");

    // The request stays pending: the person's own client can still answer it.
    client.send(
        &json!({
            "id": "c_person_reply",
            "session_id": session,
            "command": "reply",
            "args": {"request_id": request_id, "decision": "deny"},
        })
        .to_string(),
    );
    let resolved = recv_answer(&client, "c_person_reply", "the person's reply");
    assert_eq!(resolved["kind"], "command_accepted", "{resolved}");
    finish(hub, client, guard, &[&session], &[&sub]);
}

#[test]
fn shell_child_pairing_code_is_refused_from_session() {
    let setup = Setup::new();
    let server = fakes::ProviderServer::start([hello(), hello()]).unwrap();
    let probe = write_probe(&setup);
    let hub_socket = setup.hub_socket().to_string_lossy().into_owned();
    let (hub, client, guard, session, sub) = start_hub_and_session(&setup, &server, "hello");
    let answer = probe_answer_via(
        &client,
        &session,
        &probe,
        &hub_socket,
        false,
        &json!({"id": "c_probe_pair", "command": "pairing_code", "args": {"device": "probe"}}),
    );
    assert_eq!(answer["kind"], "command_rejected", "{answer}");
    assert_eq!(answer["payload"]["code"], "from_session", "{answer}");
    finish(hub, client, guard, &[&session], &[&sub]);
}

#[test]
fn shell_child_steer_of_own_session_is_refused_from_session() {
    let setup = Setup::new();
    let server = fakes::ProviderServer::start([hello(), hello(), hello()]).unwrap();
    let probe = write_probe(&setup);
    let hub_socket = setup.hub_socket().to_string_lossy().into_owned();
    let (hub, client, guard, session, sub) = start_hub_and_session(&setup, &server, "hello");
    let answer = probe_answer(
        &client,
        &session,
        &probe,
        &hub_socket,
        &json!({
            "id": "c_probe_steer",
            "session_id": session,
            "command": "steer",
            "args": {"content": [{"type": "text", "text": "from the shell"}]},
        }),
    );
    assert_eq!(answer["kind"], "command_rejected", "{answer}");
    assert_eq!(answer["payload"]["code"], "from_session", "{answer}");
    finish(hub, client, guard, &[&session], &[&sub]);
}

#[test]
fn shell_child_prompt_and_question_reply_to_own_session_are_refused() {
    let setup = Setup::new();
    let server = fakes::ProviderServer::start([hello(), hello(), hello()]).unwrap();
    let probe = write_probe(&setup);
    let hub_socket = setup.hub_socket().to_string_lossy().into_owned();
    let (hub, client, guard, session, sub) = start_hub_and_session(&setup, &server, "hello");
    let answer = probe_answer(
        &client,
        &session,
        &probe,
        &hub_socket,
        &json!({
            "id": "c_probe_prompt",
            "session_id": session,
            "command": "prompt",
            "args": {"content": [{"type": "text", "text": "from the shell"}]},
        }),
    );
    assert_eq!(answer["kind"], "command_rejected", "{answer}");
    assert_eq!(answer["payload"]["code"], "from_session", "{answer}");
    assert!(
        answer["payload"]["message"]
            .as_str()
            .unwrap()
            .contains(&session),
        "{answer}"
    );
    let answer = probe_answer(
        &client,
        &session,
        &probe,
        &hub_socket,
        &json!({
            "id": "c_probe_reply",
            "session_id": session,
            "command": "reply",
            "args": {"request_id": "r_1", "confirmed": true},
        }),
    );
    assert_eq!(answer["kind"], "command_rejected", "{answer}");
    assert_eq!(answer["payload"]["code"], "from_session", "{answer}");
    assert!(
        answer["payload"]["message"]
            .as_str()
            .unwrap()
            .contains(&session),
        "{answer}"
    );
    finish(hub, client, guard, &[&session], &[&sub]);
}

/// A probe the session's own `shell` runs against the session socket: it
/// subscribes without a session id (direct sockets name none), sends one
/// command line, and prints the command's answer. The probe is a child of
/// the session process, so the walk from its socket passes a session
/// process.
const PROBE_SESSION: &str = r#"import json, socket, sys
path = sys.argv[1]
line = json.loads(sys.argv[2])
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(path)
f = s.makefile("r")


def wait_for(cid):
    while True:
        l = f.readline()
        if not l:
            print("SOCKET_CLOSED")
            sys.exit(0)
        try:
            v = json.loads(l)
        except Exception:
            continue
        p = v.get("payload", {})
        if isinstance(p, dict) and p.get("command_id") == cid:
            return v


sub = {"id": "c_direct_sub", "command": "subscribe", "args": {"level": "full"}}
s.sendall((json.dumps(sub) + "\n").encode())
wait_for("c_direct_sub")
cid = line["id"]
s.sendall((json.dumps(line) + "\n").encode())
print(json.dumps(wait_for(cid)))
"#;

/// Writes the session-socket probe beside the workspace and returns its path.
fn write_session_probe(setup: &Setup) -> String {
    let path = setup.workspace().join("probe_session.py");
    fs::write(&path, PROBE_SESSION).unwrap();
    path.to_string_lossy().into_owned()
}

/// Sends `line` to the session socket from the session's own shell, and
/// returns the printed answer line.
fn probe_answer_session_socket(
    client: &Socket,
    session: &str,
    probe: &str,
    socket: &str,
    line: &Value,
) -> Value {
    let command = format!("python3 {probe} {socket} '{line}'");
    run_probe_command(client, session, command)
}

#[test]
fn shell_child_sandbox_to_own_session_is_refused_from_session() {
    let setup = Setup::new();
    let server = fakes::ProviderServer::start([hello(), hello(), hello(), hello()]).unwrap();
    let probe = write_probe(&setup);
    let session_probe = write_session_probe(&setup);
    let hub_socket = setup.hub_socket().to_string_lossy().into_owned();
    let (hub, client, guard, session, sub) = start_hub_and_session(&setup, &server, "hello");
    let refused_shape =
        format!("A connection from inside a session cannot send `sandbox` to session `{session}`.");
    // The subscribed relay path: the probe's hub connection subscribed.
    let answer = probe_answer(
        &client,
        &session,
        &probe,
        &hub_socket,
        &json!({
            "id": "c_probe_sandbox",
            "session_id": session,
            "command": "sandbox",
            "args": {"enabled": true},
        }),
    );
    assert_eq!(answer["kind"], "command_rejected", "{answer}");
    assert_eq!(answer["payload"]["code"], "from_session", "{answer}");
    assert_eq!(
        answer["payload"]["message"].as_str().unwrap(),
        refused_shape,
        "{answer}"
    );
    // A fresh hub connection: the refusal runs before any relay publishes.
    let answer = probe_answer_via(
        &client,
        &session,
        &probe,
        &hub_socket,
        false,
        &json!({
            "id": "c_probe_sandbox_bare",
            "session_id": session,
            "command": "sandbox",
            "args": {"enabled": false},
        }),
    );
    assert_eq!(answer["kind"], "command_rejected", "{answer}");
    assert_eq!(answer["payload"]["code"], "from_session", "{answer}");
    assert_eq!(
        answer["payload"]["message"].as_str().unwrap(),
        refused_shape,
        "{answer}"
    );
    // The session socket: the same sentence names the same session.
    let session_socket = setup
        .session_socket(&session)
        .to_string_lossy()
        .into_owned();
    let answer = probe_answer_session_socket(
        &client,
        &session,
        &session_probe,
        &session_socket,
        &json!({
            "id": "c_probe_sandbox_direct",
            "command": "sandbox",
            "args": {"enabled": true},
        }),
    );
    assert_eq!(answer["kind"], "command_rejected", "{answer}");
    assert_eq!(answer["payload"]["code"], "from_session", "{answer}");
    assert_eq!(
        answer["payload"]["message"].as_str().unwrap(),
        refused_shape,
        "{answer}"
    );
    finish(hub, client, guard, &[&session], &[&sub]);
}

#[test]
fn steer_to_a_hub_started_session_is_allowed() {
    let setup = Setup::new();
    let server = fakes::ProviderServer::start([hello(), hello(), hello(), hello()]).unwrap();
    let probe = write_probe(&setup);
    let hub_socket = setup.hub_socket().to_string_lossy().into_owned();
    setup.provider(&server);
    let hub: Arc<Mutex<Option<support::DetachedHub>>> = Arc::new(Mutex::new(None));
    let (client, _) = support::connect_detached_hub(&setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let first = start_session(&client, &workspace, "first");
    let first_sub = subscribe(&client, &first);
    let second = start_session(&client, &workspace, "second");
    let second_sub = subscribe(&client, &second);
    let answer = probe_answer_to(
        &client,
        &first,
        &second,
        &probe,
        &hub_socket,
        &json!({
            "id": "c_probe_steer",
            "session_id": second,
            "command": "steer",
            "args": {"content": [{"type": "text", "text": "from a sibling"}]},
        }),
    );
    assert_eq!(answer["kind"], "command_accepted", "{answer}");
    close_all(&client, &[&first, &second], &[&first_sub, &second_sub]);
    drop(client);
    support::finish_detached(guard, move || {
        hub.lock().unwrap().take().unwrap().stop();
    });
}

#[test]
fn question_reply_to_a_hub_started_session_is_allowed() {
    let setup = Setup::new();
    let server = fakes::ProviderServer::start_responding(|request: &fakes::Request| {
        let text = String::from_utf8_lossy(&request.body);
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let answered = body["input"].as_array().is_some_and(|input| {
            input
                .iter()
                .any(|item| item["type"] == "function_call_output")
        });
        if answered || !text.contains("second") {
            return hello();
        }
        stream(&[function_call(
            "call_ask",
            "ask_user",
            &json!({"questions": [
                {"header": "Pick", "question": "Which one?",
                 "options": [{"label": "a"}, {"label": "b"}]},
            ]}),
        )])
    })
    .unwrap();
    let probe = write_probe(&setup);
    let hub_socket = setup.hub_socket().to_string_lossy().into_owned();
    setup.provider(&server);
    let hub: Arc<Mutex<Option<support::DetachedHub>>> = Arc::new(Mutex::new(None));
    let (client, _) = support::connect_detached_hub(&setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let first = start_session(&client, &workspace, "first");
    let first_sub = subscribe(&client, &first);
    let second = start_session(&client, &workspace, "second");
    let second_sub = subscribe(&client, &second);
    let asked = until(&client, "the question was asked", |line| {
        line["kind"] == "interaction_requested" && line["session_id"] == second
    });
    let request_id = asked.last().expect("the question arrived")["payload"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let answer = probe_answer_to(
        &client,
        &first,
        &second,
        &probe,
        &hub_socket,
        &json!({
            "id": "c_probe_reply",
            "session_id": second,
            "command": "reply",
            "args": {"request_id": request_id, "answers": [{"labels": ["a"], "text": ""}]},
        }),
    );
    assert_eq!(answer["kind"], "command_accepted", "{answer}");
    let resolved = until(&client, "the question resolved", |line| {
        line["kind"] == "interaction_resolved" && line["session_id"] == second
    });
    assert_eq!(
        resolved.last().expect("the resolution arrived")["payload"]["request_id"],
        request_id.as_str(),
        "{resolved:?}"
    );
    close_all(&client, &[&first, &second], &[&first_sub, &second_sub]);
    drop(client);
    support::finish_detached(guard, move || {
        hub.lock().unwrap().take().unwrap().stop();
    });
}

#[test]
fn session_message_to_itself_is_delivered() {
    let setup = Setup::new();
    // The first turn asks a question and parks on its answer, so the
    // self-message below lands mid-turn on every run instead of racing
    // the first turn's end: an interaction wait reads the inbox, and the
    // queued message joins the turn at its next step boundary
    // (`docs/architecture.md`, "One inbox").
    let asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (seen_self_tx, seen_self_rx) = std::sync::mpsc::channel();
    let server = fakes::ProviderServer::start_responding({
        let asked = Arc::clone(&asked);
        move |request: &fakes::Request| {
            if String::from_utf8_lossy(&request.body).contains("to myself") {
                assert!(
                    seen_self_tx.send(()).is_ok(),
                    "the test awaits the self-message marker"
                );
                return hello();
            }
            if asked.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return hello();
            }
            stream(&[function_call(
                "call_ask",
                "ask_user",
                &json!({"questions": [
                    {"header": "Pick", "question": "Which one?",
                     "options": [{"label": "a"}, {"label": "b"}]},
                ]}),
            )])
        }
    })
    .unwrap();
    let probe = write_probe(&setup);
    let hub_socket = setup.hub_socket().to_string_lossy().into_owned();
    let (hub, client, guard, session, sub) = start_hub_and_session(&setup, &server, "hello");
    let asked_lines = until(&client, "the question was asked", |line| {
        line["kind"] == "interaction_requested" && line["session_id"] == session
    });
    let request_id = asked_lines.last().expect("the question arrived")["payload"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let answer = probe_answer(
        &client,
        &session,
        &probe,
        &hub_socket,
        &json!({
            "id": "c_probe_message",
            "session_id": session,
            "command": "message",
            "args": {"from_session_id": session, "text": "to myself"},
        }),
    );
    assert_eq!(answer["kind"], "command_accepted", "{answer}");
    // The hold releases before the wait below: the answered question lets
    // the turn continue, and its next model call carries the queued
    // message. Judging while still held would fail with the message
    // accepted and no turn started.
    client.send(
        &json!({
            "id": "c_answer_ask",
            "session_id": session,
            "command": "reply",
            "args": {"request_id": request_id, "answers": [{"labels": ["a"], "text": ""}]},
        })
        .to_string(),
    );
    let answered = recv_answer(&client, "c_answer_ask", "the question answer");
    assert_eq!(answered["kind"], "command_accepted", "{answered}");
    let resolved = until(&client, "the question resolved", |line| {
        line["kind"] == "interaction_resolved" && line["session_id"] == session
    });
    assert_eq!(
        resolved.last().expect("the resolution arrived")["payload"]["request_id"],
        request_id.as_str(),
        "{resolved:?}"
    );
    // Both requests are promised (`docs/loop.md`, "Starting a turn" and "One
    // step"): the opening message starts a turn whose first step sends one
    // request — the asked question proves that — and answering it lets the
    // turn continue, so its next step carries the queued message and sends
    // the second. Like every success-path wait, this one shares the test's
    // deadline.
    assert!(
        server.await_requests(2, setup.deadline),
        "the message starts a turn"
    );
    setup.deadline.recv_or_fail(
        &seen_self_rx,
        "the self-message reaches the model's next request",
    );
    finish(hub, client, guard, &[&session], &[&sub]);
}

/// The parent's `delegate_message` to its running delegate is accepted and
/// steers it: the delegate's provider sees a second model call.
#[test]
fn delegate_message_to_a_running_delegate_is_accepted() {
    const MARK: &str = "parent-message-marker-9d3f";
    let setup = Setup::new();
    let server_parent = fakes::ProviderServer::start_responding(|request: &fakes::Request| {
        let text = String::from_utf8_lossy(&request.body);
        if !text.contains(r#""name":"delegate_spawn""#) {
            return text_reply("allow");
        }
        if text.contains("now-message") && !text.contains("call_msg") {
            let job = job_id_of(&text);
            return stream(&[function_call(
                "call_msg",
                "delegate_message",
                &json!({"id": job, "message": MARK}),
            )]);
        }
        if text.contains("Started delegate") {
            return hello();
        }
        stream(&[spawn_call("fiber:pb/m")])
    })
    .unwrap();
    // The delegate's first turn runs a shell held on a fifo, so its run
    // stays open and live while the steer goes out: the shell blocks
    // reading the fifo, and the test holds the write end open with no
    // data until the steer is accepted. The steered message joins the
    // open turn, and the next model call carries it. A real `sleep`
    // would hold the run on the wall clock instead (`docs/testing.md`,
    // "Waits and timeouts").
    let hold = setup.workspace().join("delegate.hold.fifo");
    fakes::fifo(&hold);
    let hold_arg = hold.to_string_lossy().into_owned();
    let (marked_tx, marked_rx) = std::sync::mpsc::channel();
    let server_child = fakes::ProviderServer::start_responding(move |request: &fakes::Request| {
        let text = String::from_utf8_lossy(&request.body);
        if text.contains(MARK) {
            assert!(
                marked_tx.send(()).is_ok(),
                "the test awaits the delegate marker"
            );
            return text_reply("d-two-done");
        }
        stream(&[function_call(
            "call_hold",
            "shell",
            &json!({"command": format!("read line < '{hold_arg}'")}),
        )])
    })
    .unwrap();
    install_model(&setup, "pa", &server_parent);
    install_model(&setup, "pb", &server_child);
    configure_delegates(&setup);
    let hub: Arc<Mutex<Option<HubProc>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_hub(&setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let parent = start_session(&client, &workspace, "run it");
    let sub = subscribe(&client, &parent);
    let started = until(&client, "the delegate started", |line| {
        line["kind"] == "delegate_started"
    });
    let delegate = started.last().expect("the event arrived")["payload"]["delegate_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(delegate, parent, "the delegate is its own session");
    // The prompt goes out only once the parent's first turn has ended: the
    // turn's end proves the parent is idle, so the loop must accept it.
    let first_turn = until(&client, "the parent's first turn to end", |line| {
        line["kind"] == "turn_completed" && line["session_id"] == parent
    });
    first_turn.last().expect("the turn ended");
    // The delegate's first step sends one model call: a step is one
    // round-trip to the model (`docs/loop.md`, "One step", steps 3-4), so
    // the first recorded request proves the delegate's turn started.
    assert!(
        server_child.await_requests(1, setup.deadline),
        "the delegate is running"
    );
    // The writer open is the hold signal: opening for writing blocks until
    // the shell opens the fifo for reading, and the shell's command does
    // that only in its blocking `read` — so the open returning proves the
    // shell is held. The first model call alone only proves the provider
    // was hit, not that the hold runs. The writer stays open with no data
    // until the release below; the blocking open runs on a thread bounded
    // by the deadline, as a blocking wait must (`docs/testing.md`, "Waits
    // and timeouts").
    let hold_open = hold.clone();
    let held = support::bounded(setup.deadline, "the delegate shell to hold", move || {
        fs::OpenOptions::new()
            .write(true)
            .open(&hold_open)
            .expect("the delegate shell opened the fifo")
    });
    client.send(
        &json!({
            "id": "c_prompt_msg",
            "session_id": parent,
            "command": "prompt",
            "args": {"content": [{"type": "text", "text": "now-message please"}]},
        })
        .to_string(),
    );
    let prompted = recv_answer(&client, "c_prompt_msg", "the prompt acknowledgement");
    assert_eq!(prompted["kind"], "command_accepted", "{prompted}");
    let requested = until(&client, "the delegate_message call", |line| {
        line["kind"] == "tool_call_requested" && line["payload"]["name"] == "delegate_message"
    });
    let action = requested.last().expect("the call arrived")["action_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let done = until(&client, "the delegate_message completed", |line| {
        line["kind"] == "tool_call_completed" && line["action_id"] == action
    });
    assert_eq!(
        done.last().expect("the completion arrived")["payload"]["status"],
        "completed",
        "{done:?}"
    );
    // The delegate's second model call has not happened yet: its first
    // turn is still blocked on the held shell, so the steer was accepted
    // while the delegate was live. Results return and the next step — with
    // its request — runs only after every call returns (`docs/loop.md`,
    // "One step", steps 6-7), and the steered message joins at that next
    // step boundary (`docs/delegates.md`, "Talking to a delegate"), so the
    // count is still 1.
    assert_eq!(
        server_child.requests().len(),
        1,
        "the delegate stays live on its held shell through the steer"
    );
    // The test releases the hold after the steer is accepted: the open
    // turn continues, and its next model call carries the steered message
    // (`docs/loop.md`, "One step", step 7; `docs/delegates.md`, "Talking
    // to a delegate"). The writer stayed open with no data until now, so
    // the shell was still blocked in its `read`; the test keeps its end
    // open until the child reads the release (`docs/testing.md`, "Waits
    // and timeouts").
    support::bounded(setup.deadline, "the delegate shell to release", move || {
        std::io::Write::write_all(&mut &held, b"go\n").unwrap();
    });
    assert!(
        server_child.await_requests(2, setup.deadline),
        "the delegate_message steers the delegate"
    );
    setup.deadline.recv_or_fail(
        &marked_rx,
        "the steered message reaches the delegate's next model call",
    );
    // `now` stops the delegate as a stop does; a graceful close waits out
    // the delegate's far idle exit. The guard reaps the delegate, which
    // shares the parent's workspace, once the parent is gone.
    client.send(
        &json!({"id": "c_close_parent", "session_id": parent, "command": "close", "args": {"now": true}}).to_string(),
    );
    let closed = recv_answer(&client, "c_close_parent", "the close acknowledgement");
    assert_eq!(closed["kind"], "command_accepted", "{closed}");
    until_after(&client, &sub, "the parent exited", |line| {
        line["kind"] == "fiber_exited" && line["session_id"] == parent
    });
    drop(client);
    hub.lock().unwrap().take().unwrap().kill_and_wait();
    guard.wait_gone();
}

/// The parent session's `delegate_message` reaches its keeper-parented
/// delegate, while a shell the session starts is refused `steer` to that
/// same delegate. The child stays held across both paths so both observe a
/// live delegate; this exercises the direct process-tree refusal, not a
/// post-resume hub path.
#[test]
fn session_delegate_message_reaches_keeper_child_while_shell_steer_is_refused() {
    const MARK: &str = "keeper-child-message-marker-4a62";
    let setup = Setup::new();
    let server_parent = fakes::ProviderServer::start_responding(|request: &fakes::Request| {
        let text = String::from_utf8_lossy(&request.body);
        if !text.contains(r#""name":"delegate_spawn""#) {
            return text_reply("allow");
        }
        if text.contains("now-message") && !text.contains("call_keeper_child_message") {
            let job = job_id_of(&text);
            return stream(&[function_call(
                "call_keeper_child_message",
                "delegate_message",
                &json!({"id": job, "message": MARK}),
            )]);
        }
        if text.contains("Started delegate") {
            return hello();
        }
        stream(&[spawn_call("fiber:pb/m")])
    })
    .unwrap();
    let hold = setup.workspace().join("keeper-child-message.fifo");
    fakes::fifo(&hold);
    let hold_arg = hold.to_string_lossy().into_owned();
    let (marked_tx, marked_rx) = mpsc::channel();
    let server_child = fakes::ProviderServer::start_responding(move |request: &fakes::Request| {
        let text = String::from_utf8_lossy(&request.body);
        if text.contains(MARK) {
            let _sent = marked_tx.send(());
            return text_reply("message delivered");
        }
        stream(&[function_call(
            "call_hold_keeper_child",
            "shell",
            &json!({"command": format!("read line < '{hold_arg}'")}),
        )])
    })
    .unwrap();
    install_model(&setup, "pa", &server_parent);
    install_model(&setup, "pb", &server_child);
    configure_delegates(&setup);
    let probe = write_probe(&setup);
    let hub_socket = setup.hub_socket().to_string_lossy().into_owned();
    let hub: Arc<Mutex<Option<HubProc>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_hub(&setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let parent = start_session(&client, &workspace, "run it");
    let parent_sub = subscribe(&client, &parent);
    let started = until(&client, "the keeper-parented delegate started", |line| {
        line["kind"] == "delegate_started" && line["session_id"] == parent
    });
    let delegate = started.last().expect("the event arrived")["payload"]["delegate_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(delegate, parent);
    until(&client, "the parent session's first turn to end", |line| {
        line["kind"] == "turn_completed" && line["session_id"] == parent
    });
    assert!(
        server_child.await_requests(1, setup.deadline),
        "the keeper-parented delegate is running"
    );
    let hold_open = hold.clone();
    let held = support::bounded(setup.deadline, "the delegate shell to hold", move || {
        fs::OpenOptions::new()
            .write(true)
            .open(&hold_open)
            .expect("the delegate shell opened the fifo")
    });

    let answer = probe_answer_to(
        &client,
        &parent,
        &delegate,
        &probe,
        &hub_socket,
        &json!({
            "id": "c_keeper_child_shell_steer",
            "session_id": delegate,
            "command": "steer",
            "args": {"content": [{"type": "text", "text": "from the session shell"}]},
        }),
    );
    assert_eq!(answer["kind"], "command_rejected", "{answer}");
    assert_eq!(answer["payload"]["code"], "from_session", "{answer}");
    assert!(
        answer["payload"]["message"]
            .as_str()
            .unwrap()
            .contains(&delegate),
        "the shell's steer is refused for its delegate target"
    );

    client.send(
        &json!({
            "id": "c_keeper_child_prompt",
            "session_id": parent,
            "command": "prompt",
            "args": {"content": [{"type": "text", "text": "now-message please"}]},
        })
        .to_string(),
    );
    let prompted = recv_answer(
        &client,
        "c_keeper_child_prompt",
        "the prompt acknowledgement",
    );
    assert_eq!(prompted["kind"], "command_accepted", "{prompted}");
    let requested = until(&client, "the delegate_message call", |line| {
        line["kind"] == "tool_call_requested"
            && line["session_id"] == parent
            && line["payload"]["name"] == "delegate_message"
    });
    let action = requested.last().expect("the call arrived")["action_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let done = until(&client, "the delegate_message completion", |line| {
        line["kind"] == "tool_call_completed" && line["action_id"] == action
    });
    assert_eq!(
        done.last().expect("the completion arrived")["payload"]["status"],
        "completed"
    );
    assert_eq!(
        server_child.requests().len(),
        1,
        "the delegate remains held through both commands"
    );

    support::bounded(setup.deadline, "the delegate shell to release", move || {
        std::io::Write::write_all(&mut &held, b"go\n").unwrap();
    });
    assert!(
        server_child.await_requests(2, setup.deadline),
        "delegate_message reaches the keeper-parented delegate"
    );
    setup.deadline.recv_or_fail(
        &marked_rx,
        "the delegate_message reaches the delegate's next model call",
    );
    client.send(
        &json!({"id": "c_close_keeper_child_parent", "session_id": parent, "command": "close", "args": {"now": true}}).to_string(),
    );
    let closed = recv_answer(
        &client,
        "c_close_keeper_child_parent",
        "the close acknowledgement",
    );
    assert_eq!(closed["kind"], "command_accepted", "{closed}");
    until_after(&client, &parent_sub, "the parent exited", |line| {
        line["kind"] == "fiber_exited" && line["session_id"] == parent
    });
    drop(client);
    hub.lock().unwrap().take().unwrap().kill_and_wait();
    guard.wait_gone();
}

/// R starts D, D starts G: D's `delegate_message` to G is accepted and
/// steers it, while D's shell child is refused `steer` to G and to R. G's
/// first turn runs a shell the test holds on a fifo, so its run stays open
/// and bound while the probes run, and D waits out its delegate's job;
/// neither gate seals mid-probe. The queued steer reaches G's next model
/// call once the test releases the hold.
#[test]
fn nested_delegate_message_accepted_while_shell_steers_refused() {
    const G_MARK: &str = "nested-message-marker-71ac";
    let setup = Setup::new();
    let server_r = fakes::ProviderServer::start_responding(|request: &fakes::Request| {
        let text = String::from_utf8_lossy(&request.body);
        if !text.contains(r#""name":"delegate_spawn""#) {
            return text_reply("allow");
        }
        if text.contains("Started delegate") {
            return hello();
        }
        stream(&[spawn_call("fiber:pb/m")])
    })
    .unwrap();
    // The grandchild's first turn runs a shell held on a fifo, so the
    // turn and the run stay open while the probes run: the grandchild is
    // never resumed, stays bound, and stays reachable. The shell signals
    // start by writing to the fifo, then blocks reading the release the
    // test writes after the probes. The steered message joins the open
    // turn, and the next model call carries it. A question would not hold
    // the run: the turn ends with questions pending and the socket goes
    // away with it. A real `sleep` would hold the run on the wall clock
    // instead (`docs/testing.md`, "Waits and timeouts").
    let hold = setup.workspace().join("grandchild.hold.fifo");
    fakes::fifo(&hold);
    let hold_arg = hold.to_string_lossy().into_owned();
    let (marked_tx, marked_rx) = std::sync::mpsc::channel();
    let server_g = fakes::ProviderServer::start_responding(move |request: &fakes::Request| {
        let text = String::from_utf8_lossy(&request.body);
        if text.contains(G_MARK) {
            assert!(
                marked_tx.send(()).is_ok(),
                "the test awaits the grandchild marker"
            );
            return text_reply("g-two-done");
        }
        stream(&[function_call(
            "call_hold",
            "shell",
            &json!({"command": format!("echo started > '{hold_arg}'; read line < '{hold_arg}'")}),
        )])
    })
    .unwrap();
    let server_g = std::sync::Arc::new(server_g);
    let gated_g = Arc::clone(&server_g);
    let deadline = setup.deadline;
    let server_d = fakes::ProviderServer::start_responding(move |request: &fakes::Request| {
        let text = String::from_utf8_lossy(&request.body);
        if !text.contains(r#""name":"delegate_spawn""#) {
            return text_reply("allow");
        }
        if text.contains("call_g_msg") {
            return hello();
        }
        if !text.contains("Started delegate") {
            return stream(&[spawn_call("fiber:pc/m")]);
        }
        // The delegate_message goes out only once the grandchild runs:
        // its first model call proves its socket is up.
        assert!(
            gated_g.await_requests(1, deadline),
            "the grandchild runs before it is steered"
        );
        let job = job_id_of(&text);
        stream(&[function_call(
            "call_g_msg",
            "delegate_message",
            &json!({"id": job, "message": G_MARK}),
        )])
    })
    .unwrap();
    install_model(&setup, "pa", &server_r);
    install_model(&setup, "pb", &server_d);
    install_model(&setup, "pc", &server_g);
    configure_delegates(&setup);
    let probe = write_probe(&setup);
    let hub_socket = setup.hub_socket().to_string_lossy().into_owned();
    let hub: Arc<Mutex<Option<HubProc>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_hub(&setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let parent = start_session(&client, &workspace, "run it");
    let parent_sub = subscribe(&client, &parent);
    let d_started = until(&client, "the delegate started", |line| {
        line["kind"] == "delegate_started"
    });
    let delegate = d_started.last().expect("the event arrived")["payload"]["delegate_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        server_d.await_requests(1, setup.deadline),
        "the delegate is running"
    );
    assert!(
        server_g.await_requests(1, setup.deadline),
        "the grandchild is running"
    );
    // The held shell signals start itself: the first model call only proves
    // the provider was hit, not that the hold runs.
    let hold_start = hold.clone();
    let started = support::bounded(setup.deadline, "the grandchild shell to hold", move || {
        fs::read_to_string(&hold_start).unwrap_or_default()
    });
    assert!(
        started.contains("started"),
        "the grandchild shell holds before the probes run"
    );
    // The grandchild's start is durable once it runs: read its id from the
    // delegate's log. Delegates run closed to prompts, so no prompt is
    // sent: the delegate_message goes out on the spawn receipt instead.
    let g_started: Value =
        std::fs::read_to_string(support::session_dir(&setup, &delegate).join("events.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .find(|line: &Value| {
                line["kind"] == "delegate_started" && line["session_id"] == delegate
            })
            .expect("the grandchild started");
    let grandchild = g_started["payload"]["delegate_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Subscribe only now: the replay delivers the requested call. The
    // completion waits past the probes: the steered turn starts only
    // after the release ends the grandchild's first turn.
    subscribe(&client, &delegate);
    let requested = until(&client, "the nested delegate_message call", |line| {
        line["kind"] == "tool_call_requested"
            && line["session_id"] == delegate
            && line["payload"]["name"] == "delegate_message"
    });
    let action = requested.last().expect("the call arrived")["action_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // The probes run while the grandchild waits on its held shell: it is
    // alive, bound, and reachable, and the delegate's gate stays open.
    for (id, target, what) in [
        ("c_probe_steer_g", &grandchild, "to the grandchild"),
        ("c_probe_steer_r", &parent, "to the parent"),
    ] {
        let target: &str = target;
        let answer = probe_answer_to(
            &client,
            &delegate,
            target,
            &probe,
            &hub_socket,
            &json!({
                "id": id,
                "session_id": target,
                "command": "steer",
                "args": {"content": [{"type": "text", "text": "from the delegate shell"}]},
            }),
        );
        assert_eq!(answer["kind"], "command_rejected", "{answer}");
        assert_eq!(answer["payload"]["code"], "from_session", "{answer}");
        assert!(
            answer["payload"]["message"]
                .as_str()
                .unwrap()
                .contains(target),
            "a shell steer {what} is refused for its target: {answer}"
        );
    }
    // The test releases the hold after the probes: the open turn
    // continues, and its next model call carries the steered message.
    let hold_release = hold.clone();
    support::bounded(
        setup.deadline,
        "the grandchild shell to release",
        move || {
            fs::write(&hold_release, "go\n").unwrap();
        },
    );
    assert!(
        server_g.await_requests(2, setup.deadline),
        "the nested delegate_message steers the grandchild"
    );
    setup.deadline.recv_or_fail(
        &marked_rx,
        "the steered message reaches the grandchild's next model call",
    );
    let done = until(&client, "the nested delegate_message completed", |line| {
        line["kind"] == "tool_call_completed" && line["action_id"] == action
    });
    assert_eq!(
        done.last().expect("the event arrived")["payload"]["status"],
        "completed",
        "{done:?}"
    );
    // The delegate exits on its own once the grandchild's job ends; the
    // teardown only closes the parent.
    client.send(
        &json!({"id": "c_close_nested", "session_id": parent, "command": "close", "args": {"now": true}}).to_string(),
    );
    let closed = recv_answer(&client, "c_close_nested", "the close acknowledgement");
    assert_eq!(closed["kind"], "command_accepted", "{closed}");
    until_after(&client, &parent_sub, "the parent exited", |line| {
        line["kind"] == "fiber_exited" && line["session_id"] == parent
    });
    drop(client);
    hub.lock().unwrap().take().unwrap().kill_and_wait();
    guard.wait_gone();
}

/// A fake `fiber session --id=<fake>` ancestor is not a session hosted by
/// this hub. Pairing-code requests remain allowed when no session of this
/// hub sits on the process walk.
#[test]
fn fake_session_argv_ancestor_does_not_refuse_pairing_code() {
    let setup = Setup::new();
    let server = fakes::ProviderServer::start([hello(), hello(), hello(), hello()]).unwrap();
    let probe = write_probe(&setup);
    let hub_socket = setup.hub_socket().to_string_lossy().into_owned();
    setup.provider(&server);
    let hub: Arc<Mutex<Option<HubProc>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_hub(&setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let first = start_session(&client, &workspace, "first");
    let first_sub = subscribe(&client, &first);
    let second = start_session(&client, &workspace, "second");
    let second_sub = subscribe(&client, &second);
    let fake = "s_abcdef0123456789";
    // The symlink and shell preserve a fake `fiber session` argv on the
    // ancestor. They do not make it a process hosting a session of this
    // hub: `docs/permissions.md`, "Sessions on the sockets", counts only
    // sessions belonging to the receiving hub.
    std::os::unix::fs::symlink("/bin/sh", setup.workspace().join("fiber")).unwrap();
    fs::write(setup.workspace().join("session"), "shift\n\"$@\" & wait\n").unwrap();
    // No session of this hub sits on the walk to this pairing-code request,
    // so the hub accepts it. A real same-hub session's refusal is covered by
    // `shell_child_pairing_code_is_refused_from_session`.
    let id_flag = format!("--id={fake}");
    let pairing = json!({
        "id": "c_probe_fake",
        "command": "pairing_code",
        "args": {"device": "probe"},
    })
    .to_string();
    let answer = run_probe_direct(
        &setup,
        &setup.workspace().join("fiber"),
        &[
            "session",
            &id_flag,
            "python3",
            &probe,
            &hub_socket,
            &second,
            "-",
            &pairing,
        ],
    );
    assert_eq!(answer["kind"], "command_accepted", "{answer}");
    let answer = probe_answer_to(
        &client,
        &first,
        &second,
        &probe,
        &hub_socket,
        &json!({
            "id": "c_probe_sibling",
            "session_id": second,
            "command": "steer",
            "args": {"content": [{"type": "text", "text": "from a sibling"}]},
        }),
    );
    assert_eq!(answer["kind"], "command_accepted", "{answer}");
    finish(
        hub,
        client,
        guard,
        &[&first, &second],
        &[&first_sub, &second_sub],
    );
}

/// A client below a session of another hub is not owned by the receiving
/// hub: it can prompt that hub's session without a `from_session` refusal.
#[test]
fn foreign_hub_session_can_prompt_this_hub() {
    let caller = Setup::new();
    let receiver = Setup::new();
    fs::write(
        caller.home().join("rules"),
        json!({"decision": "allow", "tool": "shell", "prefix": "python3"}).to_string(),
    )
    .unwrap();
    let caller_server = fakes::ProviderServer::start([hello(), hello(), hello()]).unwrap();
    let receiver_server = fakes::ProviderServer::start([hello(), hello()]).unwrap();
    receiver.provider(&receiver_server);
    let (hub, client, guard, session, sub) =
        start_hub_and_session(&caller, &caller_server, "caller session");

    let probe = caller.workspace().join("foreign_hub_probe.py");
    fs::write(&probe, FOREIGN_HUB_PROBE).unwrap();
    let fiber = support::fiber_release_binary();
    let command = format!(
        "python3 {} {} {} {} {}",
        fakes::shell_quote(&probe),
        fakes::shell_quote(&fiber),
        fakes::shell_quote(receiver.root.path()),
        fakes::shell_quote(&receiver.home()),
        fakes::shell_quote(&receiver.workspace()),
    );
    let receiver_guard = SessionGuard::arm(
        receiver.deadline,
        &receiver.home(),
        &receiver.workspace().display().to_string(),
    );
    let answer = run_probe_command(&client, &session, command);
    assert_eq!(answer["hub"]["kind"], "command_accepted", "{answer}");
    assert_eq!(answer["direct"]["kind"], "command_accepted", "{answer}");
    receiver_guard.wait_gone();

    finish(hub, client, guard, &[&session], &[&sub]);
}

#[test]
fn fake_fiber_hub_wrapper_does_not_hide_the_session_ancestor() {
    let setup = Setup::new();
    let server = fakes::ProviderServer::start([hello(), hello(), hello(), hello()]).unwrap();
    let probe = write_probe(&setup);
    let direct_probe = write_session_probe(&setup);
    let hub_socket = setup.hub_socket().to_string_lossy().into_owned();
    let (hub, client, guard, session, sub) = start_hub_and_session(&setup, &server, "hello");
    // A symlink makes the wrapper's shell argv start `fiber hub`; the
    // wrapper remains its child's parent so the kernel walk sees it between
    // the socket peer and the real session ancestor.
    std::os::unix::fs::symlink("/bin/sh", setup.workspace().join("fiber")).unwrap();
    fs::write(setup.workspace().join("hub"), "\"$@\" & wait\n").unwrap();
    let line = json!({
        "id": "c_fake_hub_prompt",
        "session_id": session,
        "command": "prompt",
        "args": {"content": [{"type": "text", "text": "from a fake hub"}]},
    });
    let command = format!(
        "cd {} && ./fiber hub python3 {} {} {} - '{}'",
        fakes::shell_quote(&setup.workspace()),
        fakes::shell_quote(std::path::Path::new(&probe)),
        fakes::shell_quote(std::path::Path::new(&hub_socket)),
        fakes::shell_quote(std::path::Path::new(&session)),
        line,
    );
    let answer = run_probe_command(&client, &session, command);
    assert_eq!(answer["kind"], "command_rejected", "{answer}");
    assert_eq!(answer["payload"]["code"], "from_session", "{answer}");

    let direct_line = json!({
        "id": "c_fake_hub_direct_prompt",
        "command": "prompt",
        "args": {"content": [{"type": "text", "text": "from a fake hub"}]},
    });
    let command = format!(
        "cd {} && ./fiber hub python3 {} {} '{}'",
        fakes::shell_quote(&setup.workspace()),
        fakes::shell_quote(std::path::Path::new(&direct_probe)),
        fakes::shell_quote(std::path::Path::new(&setup.session_socket(&session))),
        direct_line,
    );
    let answer = run_probe_command(&client, &session, command);
    assert_eq!(answer["kind"], "command_rejected", "{answer}");
    assert_eq!(answer["payload"]["code"], "from_session", "{answer}");
    finish(hub, client, guard, &[&session], &[&sub]);
}

/// Files under `run/` change nothing: a stray file comes and goes, and the
/// owned steer is still refused.
#[test]
fn run_directory_edits_change_nothing() {
    let setup = Setup::new();
    let server = fakes::ProviderServer::start([hello(), hello(), hello()]).unwrap();
    let probe = write_probe(&setup);
    let hub_socket = setup.hub_socket().to_string_lossy().into_owned();
    let (hub, client, guard, session, sub) = start_hub_and_session(&setup, &server, "hello");
    let run = setup.hub_socket().parent().unwrap().to_path_buf();
    fs::write(run.join("stray-test-file"), "stray").unwrap();
    fs::remove_file(run.join("stray-test-file")).unwrap();
    let answer = probe_answer(
        &client,
        &session,
        &probe,
        &hub_socket,
        &json!({
            "id": "c_probe_steer",
            "session_id": session,
            "command": "steer",
            "args": {"content": [{"type": "text", "text": "from the shell"}]},
        }),
    );
    assert_eq!(answer["kind"], "command_rejected", "{answer}");
    assert_eq!(answer["payload"]["code"], "from_session", "{answer}");
    finish(hub, client, guard, &[&session], &[&sub]);
}

/// A standalone `fiber ask` is not a child of this hub, so its descendant
/// is not attributed to the hub when it answers a fabricated approval. The
/// target session reports the request as stale instead of `from_session`.
/// The ask stays alive on a held shell call until the test releases it.
#[test]
fn standalone_ask_descendant_is_not_owned_by_the_hub_for_an_approval_reply() {
    let setup = Setup::new();
    fs::write(
        setup.home().join("rules"),
        json!({"decision": "allow", "tool": "shell", "prefix": "python3"}).to_string(),
    )
    .unwrap();
    // The ask's shell holds on a fifo the test releases after the probe:
    // the single command signals start itself by writing the marker, so
    // the probe never runs before the hold exists.
    let hold = setup.workspace().join("ask-reply.hold.fifo");
    fakes::fifo(&hold);
    let marker = setup.workspace().join("ask-reply.started.fifo");
    fakes::fifo(&marker);
    let hold_arg = hold.to_string_lossy().into_owned();
    let marker_arg = marker.to_string_lossy().into_owned();
    let server = fakes::ProviderServer::start([
        stream(&[function_call(
            "call_hold",
            "shell",
            &json!({"command": format!("python3 -c \"open('{marker_arg}','w').write('started'); open('{hold_arg}').read()\"")}),
        )]),
        hello(),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let probe = write_probe(&setup);
    let hub_socket = setup.hub_socket().to_string_lossy().into_owned();
    let hub: Arc<Mutex<Option<HubProc>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_hub(&setup, &hub);
    let ask = spawn_ask(&setup, &["ask", &format!("sleeper run it in {workspace}")]);
    let session = ask_session_id(&ask, setup.deadline);
    subscribe(&client, &session);
    assert!(
        server.await_requests(1, setup.deadline),
        "the ask reaches its provider"
    );
    // The provider request only proves the model was hit: the held shell
    // signals start itself by writing the marker, and the probe runs only
    // after that signal.
    let marker_start = marker.clone();
    let started = support::bounded(setup.deadline, "the ask shell to hold", move || {
        fs::read_to_string(&marker_start).unwrap_or_default()
    });
    assert!(
        started.contains("started"),
        "the ask shell holds before the probe runs"
    );

    // The loop answers a stale reply at its next step, so the held call
    // moves to a job now rather than by itself after 30 seconds.
    client.send(
        &json!({"id": "c_background", "session_id": session, "command": "background"}).to_string(),
    );
    let moved = recv_answer(&client, "c_background", "the background acknowledgement");
    assert_eq!(moved["kind"], "command_accepted", "{moved}");

    let answer = probe_answer_to(
        &client,
        &session,
        &session,
        &probe,
        &hub_socket,
        &json!({
            "id": "c_probe_reply",
            "session_id": session,
            "command": "reply",
            "args": {"request_id": "r_1", "decision": "allow"},
        }),
    );
    assert_eq!(answer["kind"], "command_rejected", "{answer}");
    assert_eq!(answer["payload"]["code"], "stale_request", "{answer}");

    // `close` with `now` stops the held job, so the ask exits.
    client.send(
        &json!({"id": "c_close_ask", "session_id": session, "command": "close", "args": {"now": true}})
            .to_string(),
    );
    let closed = recv_answer(&client, "c_close_ask", "the close acknowledgement");
    assert_eq!(closed["kind"], "command_accepted", "{closed}");
    wait_ask(ask, setup.deadline, "the ask child");
    drop(client);
    hub.lock().unwrap().take().unwrap().kill_and_wait();
    guard.wait_gone();
}

/// A standalone `fiber ask` is outside the hub's process tree, so its
/// descendant reaches the ask session without a `from_session` refusal.
/// The one-turn ask rejects a second prompt as `closing`; the test releases
/// its held shell call afterward.
#[test]
fn standalone_ask_descendant_prompt_is_not_refused_from_session() {
    let setup = Setup::new();
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n{}",
            json!({"decision": "allow", "tool": "shell", "prefix": "python3"}),
            json!({"decision": "ask", "tool": "shell", "prefix": "echo"}),
        ),
    )
    .unwrap();
    // The ask's shell holds on a fifo the test releases after the probe:
    // the single command signals start itself by writing the marker, so
    // the probe never runs before the hold exists.
    let hold = setup.workspace().join("ask-prompt.hold.fifo");
    fakes::fifo(&hold);
    let marker = setup.workspace().join("ask-prompt.started.fifo");
    fakes::fifo(&marker);
    let hold_arg = hold.to_string_lossy().into_owned();
    let marker_arg = marker.to_string_lossy().into_owned();
    let server = fakes::ProviderServer::start([
        stream(&[function_call(
            "call_hold",
            "shell",
            &json!({"command": format!("python3 -c \"open('{marker_arg}','w').write('started'); open('{hold_arg}').read()\"")}),
        )]),
        hello(),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let probe = write_probe(&setup);
    let hub_socket = setup.hub_socket().to_string_lossy().into_owned();
    let hub: Arc<Mutex<Option<HubProc>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_hub(&setup, &hub);
    let ask = spawn_ask(&setup, &["ask", &format!("sleeper run it in {workspace}")]);
    let session = ask_session_id(&ask, setup.deadline);
    subscribe(&client, &session);
    assert!(
        server.await_requests(1, setup.deadline),
        "the ask reaches its provider"
    );
    // The provider request only proves the model was hit: the held shell
    // signals start itself by writing the marker, and the probe runs only
    // after that signal.
    let marker_start = marker.clone();
    let started = support::bounded(setup.deadline, "the ask shell to hold", move || {
        fs::read_to_string(&marker_start).unwrap_or_default()
    });
    assert!(
        started.contains("started"),
        "the ask shell holds before the probe runs"
    );

    let answer = probe_answer_to(
        &client,
        &session,
        &session,
        &probe,
        &hub_socket,
        &json!({
            "id": "c_probe_prompt",
            "session_id": session,
            "command": "prompt",
            "args": {"content": [{"type": "text", "text": "from the shell"}]},
        }),
    );
    assert_eq!(answer["kind"], "command_rejected", "{answer}");
    assert_eq!(answer["payload"]["code"], "closing", "{answer}");

    // The test releases the hold after the probe: the open turn continues.
    let hold_release = hold.clone();
    support::bounded(setup.deadline, "the ask shell to release", move || {
        fs::write(&hold_release, "go\n").unwrap();
    });
    client.send(
        &json!({"id": "c_close_ask", "session_id": session, "command": "close", "args": {"now": true}})
            .to_string(),
    );
    let closed = recv_answer(&client, "c_close_ask", "the close acknowledgement");
    assert_eq!(closed["kind"], "command_accepted", "{closed}");
    wait_ask(ask, setup.deadline, "the ask child");
    drop(client);
    hub.lock().unwrap().take().unwrap().kill_and_wait();
    guard.wait_gone();
}

/// A shell under `fiber ask` steers a session the hub started: the target
/// shares no session process with the connection's walk, so the steer is
/// accepted.
#[test]
fn ask_descendant_steering_an_unrelated_hub_started_session_is_allowed() {
    let setup = Setup::new();
    fs::write(
        setup.home().join("rules"),
        json!({"decision": "allow", "tool": "shell", "prefix": "python3"}).to_string(),
    )
    .unwrap();
    // The ask's shell holds on a fifo the test releases after the probe:
    // the single command signals start itself by writing the marker, so
    // the probe never runs before the hold exists.
    let hold = setup.workspace().join("ask-allowed.hold.fifo");
    fakes::fifo(&hold);
    let marker = setup.workspace().join("ask-allowed.started.fifo");
    fakes::fifo(&marker);
    let hold_arg = hold.to_string_lossy().into_owned();
    let marker_arg = marker.to_string_lossy().into_owned();
    let hold_command = format!(
        "python3 -c \"open('{marker_arg}','w').write('started'); open('{hold_arg}').read()\""
    );
    let server = fakes::ProviderServer::start_responding(move |request: &fakes::Request| {
        let text = String::from_utf8_lossy(&request.body);
        if text.contains("sleeper") {
            return stream(&[function_call(
                "call_hold",
                "shell",
                &json!({"command": hold_command}),
            )]);
        }
        hello()
    })
    .unwrap();
    setup.provider(&server);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let probe = write_probe(&setup);
    let hub_socket = setup.hub_socket().to_string_lossy().into_owned();
    let hub: Arc<Mutex<Option<HubProc>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_hub(&setup, &hub);
    let first = start_session(&client, &workspace, "first");
    let first_sub = subscribe(&client, &first);
    let ask = spawn_ask(&setup, &["ask", &format!("sleeper run it in {workspace}")]);
    let session = ask_session_id(&ask, setup.deadline);
    let second_sub = subscribe(&client, &session);
    assert!(
        server.await_requests(1, setup.deadline),
        "the ask reaches its provider"
    );
    // The held shell signals start itself by writing the marker, and the
    // probe runs only after that signal.
    let marker_start = marker.clone();
    let started = support::bounded(setup.deadline, "the ask shell to hold", move || {
        fs::read_to_string(&marker_start).unwrap_or_default()
    });
    assert!(
        started.contains("started"),
        "the ask shell holds before the probe runs"
    );

    let answer = probe_answer_to(
        &client,
        &session,
        &first,
        &probe,
        &hub_socket,
        &json!({
            "id": "c_probe_steer",
            "session_id": first,
            "command": "steer",
            "args": {"content": [{"type": "text", "text": "from a sibling"}]},
        }),
    );
    assert_eq!(answer["kind"], "command_accepted", "{answer}");

    // The test releases the hold after the probe: the open turn continues.
    let hold_release = hold.clone();
    support::bounded(setup.deadline, "the ask shell to release", move || {
        fs::write(&hold_release, "go\n").unwrap();
    });
    client.send(
        &json!({"id": "c_close_ask", "session_id": session, "command": "close", "args": {"now": true}})
            .to_string(),
    );
    let closed = recv_answer(&client, "c_close_ask", "the close acknowledgement");
    assert_eq!(closed["kind"], "command_accepted", "{closed}");
    wait_ask(ask, setup.deadline, "the ask child");
    finish(hub, client, guard, &[&first], &[&first_sub, &second_sub]);
}

/// A session's shell starts `fiber ask` in the background and steers it
/// from a second client the same shell runs: the ask's parent walk passes
/// the parent session, and the steering client is not the ask's direct
/// parent, so the steer is refused `from_session`.
#[test]
fn shell_started_ask_steered_by_the_shell_is_refused_from_session() {
    let setup = Setup::new();
    fs::write(
        setup.home().join("rules"),
        json!({"decision": "allow", "tool": "shell", "prefix": "cat"}).to_string(),
    )
    .unwrap();
    // The ask holds on a FIFO once, until the probe has its answer, and
    // then answers plainly: every later model call still carries the marker
    // in its history, so answering every one with the hold would loop
    // forever and the shell would never complete.
    let hold = setup.workspace().join("ask.hold.fifo");
    fakes::fifo(&hold);
    let hold_command = format!("cat '{}'", hold.display());
    let slept = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let server = fakes::ProviderServer::start_responding({
        let slept = Arc::clone(&slept);
        move |request: &fakes::Request| {
            let text = String::from_utf8_lossy(&request.body);
            if text.contains("ask-target-marker")
                && !slept.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                return stream(&[function_call(
                    "call_sleep",
                    "shell",
                    &json!({"command": hold_command.clone()}),
                )]);
            }
            hello()
        }
    })
    .unwrap();
    setup.provider(&server);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let probe = write_fifo_probe(&setup);
    let hub_socket = setup.hub_socket().to_string_lossy().into_owned();
    let hub: Arc<Mutex<Option<HubProc>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_hub(&setup, &hub);
    let session = start_session(&client, &workspace, "hello");
    let first_sub = subscribe(&client, &session);
    let fiber = crate::support::fiber_release_binary();
    let fiber = fakes::shell_quote(&fiber);
    let fifo = setup
        .workspace()
        .join("ask.fifo")
        .to_string_lossy()
        .into_owned();
    let shell_id = "c_shell_ask";
    let hold = hold.to_string_lossy().into_owned();
    client.send(
        &json!({
            "id": shell_id,
            "session_id": session,
            "command": "shell",
            "args": {"command": format!("rm -f {fifo}; mkfifo {fifo}; {fiber} ask --model fake/m 'ask-target-marker run it in {workspace}' > {fifo} 2>&1 & python3 {probe} {fifo} {hub_socket}; echo go > {hold}"), "send": false},
        })
        .to_string(),
    );
    let ack = recv_answer(&client, shell_id, "the shell acknowledgement");
    assert_eq!(ack["kind"], "command_accepted", "{ack}");
    let output = &ack["payload"]["result"];
    let text = output
        .get("output")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| output.to_string());
    let mut ask_id = None;
    let mut answer = None;
    for line in text
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('{'))
    {
        let value: Value = serde_json::from_str(line).unwrap_or(Value::Null);
        if value.get("ask_session").is_some() {
            ask_id = value["ask_session"].as_str().map(str::to_owned);
        }
        if value.get("kind").is_some() {
            answer = Some(value);
        }
    }
    let ask_id = ask_id.expect("the probe reports the ask session");
    let answer = answer.expect("the probe prints the steer answer");
    assert_eq!(answer["kind"], "command_rejected", "{answer}");
    assert_eq!(answer["payload"]["code"], "from_session", "{answer}");
    assert!(
        answer["payload"]["message"]
            .as_str()
            .unwrap()
            .contains(&ask_id),
        "{answer}"
    );

    let second_sub = subscribe(&client, &ask_id);
    client.send(
        &json!({"id": "c_close_ask", "session_id": ask_id, "command": "close", "args": {"now": true}})
            .to_string(),
    );
    let closed = recv_answer(&client, "c_close_ask", "the close acknowledgement");
    assert_eq!(closed["kind"], "command_accepted", "{closed}");
    finish(hub, client, guard, &[&session], &[&first_sub, &second_sub]);
}

/// A client under a root-owned `sudo` prompts a session that is not its
/// own: the walk reads through the root ancestor, so the prompt is accepted.
/// `sudo -n -u` the caller's own name puts root `sudo` between the test and
/// the probe without a password; without it a local run prints why and
/// returns, while CI fails because it must exercise the test.
#[test]
fn root_ancestor_prompt_to_another_session_is_accepted() {
    let setup = Setup::new();
    let sudo = std::path::Path::new("/usr/bin/sudo");
    let user = support::bounded(setup.deadline, "the test user's name", || {
        std::process::Command::new("id").arg("-un").output()
    })
    .expect("id prints the test user's name");
    assert!(user.status.success(), "id prints the test user's name");
    let user = String::from_utf8(user.stdout)
        .expect("the user name is UTF-8")
        .trim()
        .to_owned();
    let sudo_user = user.clone();
    let probe_sudo = support::bounded(
        setup.deadline,
        "passwordless sudo to the test user",
        move || {
            std::process::Command::new(sudo)
                .args(["-n", "-u", &sudo_user, "true"])
                .status()
        },
    );
    if !probe_sudo.map(|status| status.success()).unwrap_or(false) {
        let reason = "root_ancestor_prompt_to_another_session_is_accepted needs passwordless `sudo -n -u \"$(id -un)\"`";
        if std::env::var_os("CI").is_some() {
            panic!("CI prerequisite unavailable: {reason}");
        }
        eprintln!("SKIP: {reason}");
        return;
    }
    let server = fakes::ProviderServer::start([hello(), hello(), hello(), hello()]).unwrap();
    let probe = write_probe(&setup);
    let hub_socket = setup.hub_socket().to_string_lossy().into_owned();
    let (hub, client, guard, session, sub) = start_hub_and_session(&setup, &server, "run it");
    // The prompt lands once the first turn ends: the turn's end proves the
    // session is idle, so the prompt is queued on an idle loop.
    let first_turn = until(&client, "the session's first turn to end", |line| {
        line["kind"] == "turn_completed" && line["session_id"] == session
    });
    first_turn.last().expect("the turn ended");
    let line = json!({
        "id": "c_sudo_prompt",
        "session_id": session,
        "command": "prompt",
        "args": {"content": [{"type": "text", "text": "from under sudo"}]},
    });
    let answer = run_probe_direct(
        &setup,
        sudo,
        &[
            "-n",
            "-u",
            user.as_str(),
            "python3",
            probe.as_str(),
            hub_socket.as_str(),
            session.as_str(),
            "c_sudo_sub",
            &line.to_string(),
        ],
    );
    assert_eq!(answer["kind"], "command_accepted", "{answer}");
    finish(hub, client, guard, &[&session], &[&sub]);
}

/// A session shell that is the ask's direct kernel parent cannot steer it.
#[test]
fn shell_that_is_its_asks_parent_is_refused_from_session() {
    const PROBE: &str = r#"import json, os, socket, sys, threading
fifo_path = sys.argv[1]
run_dir = sys.argv[2]
fifo = open(fifo_path)
ask_id = None
for line in fifo:
    try:
        value = json.loads(line)
    except Exception:
        continue
    if isinstance(value, dict) and value.get("session_id"):
        ask_id = value["session_id"]
        break
print(json.dumps({"ask_session": ask_id}), flush=True)
threading.Thread(target=lambda: [line for line in fifo], daemon=True).start()
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(os.path.join(run_dir, ask_id))
f = s.makefile("r")
def wait_for(cid):
    while True:
        value = json.loads(f.readline())
        if value.get("payload", {}).get("command_id") == cid:
            return value
sub = {"id": "c_fifo_sub", "command": "subscribe", "args": {"level": "full"}}
s.sendall((json.dumps(sub) + "\n").encode())
wait_for("c_fifo_sub")
steer = {"id": "c_fifo_steer", "command": "steer", "args": {"content": [{"type": "text", "text": "from the shell"}]}}
s.sendall((json.dumps(steer) + "\n").encode())
print(json.dumps(wait_for("c_fifo_steer")), flush=True)
"#;
    let setup = Setup::new();
    let fiber = crate::support::fiber_release_binary();
    let fiber = fakes::shell_quote(&fiber);
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n{}",
            json!({"decision": "allow", "tool": "shell", "prefix": fiber}),
            json!({"decision": "allow", "tool": "shell", "prefix": "python3"}),
        ),
    )
    .unwrap();
    let ask_output = setup.workspace().join("ask-output.fifo");
    let ready = setup.workspace().join("ask-ready.fifo");
    let hold = setup.workspace().join("ask-hold.fifo");
    fakes::fifo(&ask_output);
    fakes::fifo(&ready);
    fakes::fifo(&hold);
    let ready_arg = ready.to_string_lossy().into_owned();
    let hold_arg = hold.to_string_lossy().into_owned();
    let held = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let server = fakes::ProviderServer::start_responding({
        let held = Arc::clone(&held);
        move |request: &fakes::Request| {
            let text = String::from_utf8_lossy(&request.body);
            if text.contains("hold-the-ask")
                && !held.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                stream(&[function_call(
                    "call_hold",
                    "shell",
                    &json!({"command": format!("python3 -c \"open('{ready_arg}','w').write('ready'); open('{hold_arg}').read()\"")}),
                )])
            } else {
                hello()
            }
        }
    })
    .unwrap();
    setup.provider(&server);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let probe_path = setup.workspace().join("probe_fifo_session.py");
    fs::write(&probe_path, PROBE).unwrap();
    let probe = probe_path.to_string_lossy().into_owned();
    let run_dir = setup.home().join("run").to_string_lossy().into_owned();
    let hub: Arc<Mutex<Option<HubProc>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_hub(&setup, &hub);
    let parent = start_session(&client, &workspace, "hello");
    let parent_sub = subscribe(&client, &parent);
    let output_arg = ask_output.to_string_lossy().into_owned();
    let shell_id = "c_shell_ask_parent";
    let command = format!(
        "{fiber} ask --model fake/m 'hold-the-ask run it in {workspace}' > {output_arg} 2>&1 & exec python3 {probe} {output_arg} {run_dir}"
    );
    client.send(
        &json!({
            "id": shell_id,
            "session_id": parent,
            "command": "shell",
            "args": {"command": command, "send": false},
        })
        .to_string(),
    );
    assert!(
        server.await_requests(2, setup.deadline),
        "the ask reaches its provider while the shell is its parent"
    );
    let ready_path = ready.clone();
    let started = support::bounded(
        setup.deadline.within(fakes::MUST_SUCCEED_WITHIN),
        "the ask to hold",
        move || fs::read_to_string(ready_path).unwrap_or_default(),
    );
    assert!(started.contains("ready"), "the ask is held before steering");
    let shell_lines = until(&client, "the shell probe's steer refusal", |line| {
        line["kind"] == "shell_command_delta"
            && line["payload"]["text"].as_str().is_some_and(|text| {
                text.lines().any(|line| {
                    serde_json::from_str::<Value>(line.trim())
                        .ok()
                        .is_some_and(|value| value["payload"]["command_id"] == "c_fifo_steer")
                })
            })
    });
    let mut ask_id = None;
    let mut answer = None;
    for text in shell_lines.iter().filter_map(|line| {
        (line["kind"] == "shell_command_delta")
            .then(|| line["payload"]["text"].as_str())
            .flatten()
    }) {
        for line in text
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with('{'))
        {
            let value: Value = serde_json::from_str(line).unwrap_or(Value::Null);
            if value.get("ask_session").is_some() {
                ask_id = value["ask_session"].as_str().map(str::to_owned);
            }
            if value["payload"]["command_id"] == "c_fifo_steer" {
                answer = Some(value);
            }
        }
    }
    let ask_id = ask_id.expect("the probe reports the ask session");
    let answer = answer.expect("the probe prints the steer answer");
    assert_eq!(answer["kind"], "command_rejected", "{answer}");
    assert_eq!(answer["payload"]["code"], "from_session", "{answer}");

    let hold_release = hold.clone();
    support::bounded(setup.deadline, "the ask shell to release", move || {
        fs::write(hold_release, "go\n").unwrap();
    });
    let ask_sub = subscribe(&client, &ask_id);
    close_all(&client, &[&ask_id], &[&ask_sub]);
    let ack = recv_answer(
        &client,
        shell_id,
        "the shell acknowledgement after ask close",
    );
    assert_eq!(ack["kind"], "command_accepted", "{ack}");
    finish(hub, client, guard, &[&parent], &[&parent_sub]);
}
