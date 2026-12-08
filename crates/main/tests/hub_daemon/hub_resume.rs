//! Binary-level tests of the hub resuming an exited session
//! (`docs/invocation.md`, "Lifecycle" and "What the hub speaks"): the
//! built `fiber` runs `hub serve` in its own process group with its own
//! `FIBER_HOME`, holding an ordinary provider whose base URL is the fake
//! server. A command for a session whose socket accepts no connection
//! resumes it, then is delivered.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;
use std::io::{BufReader, ErrorKind};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use contract::events::{Event, Parent, SessionStarted, Variables, VariablesSource};
use contract::{JobId, SessionId};
use fakes::{ProviderServer, Response, Watchdog};
use serde_json::{Value, json};
use support::{
    Deadline, Setup, SystemClock, assert_one_continued_log, hello_item_done as hello, stream,
    write_json,
};

impl Setup {
    fn new_with_fr_root() -> Self {
        let deadline = Deadline::start();
        let root = fakes::TempDir::new("fr");
        fs::create_dir_all(root.path().join("h")).unwrap();
        fs::create_dir_all(root.path().join("w")).unwrap();
        Self {
            deadline,
            root,
            hub_slots: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn workspace_text(&self) -> String {
        self.workspace().to_string_lossy().into_owned()
    }

    /// The configured model, with `session.idle_exit_ms` when given.
    fn idle(&self, ms: Option<u64>) {
        let config = match ms {
            Some(ms) => json!({"model": "fake/m", "session": {"idle_exit_ms": ms}}),
            None => json!({"model": "fake/m"}),
        };
        write_json(&self.home().join("config.json"), &config);
    }

    /// A standing ask for `shell` with `echo hi`: with a client the loop
    /// asks a person.
    fn standing_ask(&self) {
        fs::write(
            self.home().join("rules"),
            format!(
                "{}\n",
                json!({"decision": "ask", "tool": "shell", "prefix": "echo hi"})
            ),
        )
        .unwrap();
    }

    /// One `fiber` invocation with `args` in the workspace: the environment
    /// every test runs under.
    fn fiber_in_workspace(&self, args: &[&str]) -> Command {
        let mut command = Command::new(crate::support::fiber_release_binary());
        command
            .args(args)
            .current_dir(self.workspace())
            .env_clear()
            .envs(fakes::child_env())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.root.path())
            .env("FIBER_HOME", self.home())
            .env("FIBER_TEST_FAKE_KEY", "sk-test")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        command
    }

    /// Runs `fiber` once with `args` to its exit under the test's
    /// [`Deadline`]: its exit code and stdout lines.
    #[track_caller]
    fn run(&self, args: &[&str]) -> (Option<i32>, Vec<Value>) {
        let child = self.fiber_in_workspace(args).spawn().unwrap();
        let group = child.id();
        let watchdog = Watchdog::group(group);
        let (done, finished) = mpsc::channel();
        thread::spawn(move || done.send(child.wait_with_output()).unwrap());
        let output = match self.deadline.recv(&finished) {
            Ok(output) => output.unwrap(),
            Err(_) => support::expired(
                self.deadline,
                group,
                &finished,
                &format!("`fiber {}` to exit", args.join(" ")),
            ),
        };
        assert!(
            !fakes::group_alive(group),
            "`fiber {}` left a process in its group behind",
            args.join(" ")
        );
        watchdog.stand_down(self.deadline.cleanup_phase());
        let lines = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        (output.status.code(), lines)
    }

    /// The log of session `id`, wherever its project is.
    fn log(&self, id: &str) -> Vec<Value> {
        let projects = self.home().join("projects");
        let log = fs::read_dir(projects)
            .unwrap()
            .map(|entry| {
                entry
                    .unwrap()
                    .path()
                    .join("sessions")
                    .join(id)
                    .join("events.jsonl")
            })
            .find(|log| log.is_file())
            .expect("the session's log exists");
        fs::read_to_string(log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// The `sessions` directory of the workspace's project.
    fn sessions(&self) -> PathBuf {
        self.home()
            .join("projects")
            .join(self.project_key())
            .join("sessions")
    }

    /// The persisted key of the workspace's project.
    fn project_key(&self) -> String {
        log::project_key(&worktree::project(&self.workspace()))
    }
}

/// A hub the test started, and every session process it starts: each
/// carries the workspace path on its command line. Dropping it kills the
/// hub's group and every process holding the path; the watchdogs do the
/// same if the test process dies.
struct Hub {
    child: Option<Child>,
    group: u32,
    watchdog: Option<Watchdog>,
    sessions: Option<Watchdog>,
    workspace: String,
    deadline: Deadline,
}

impl Hub {
    /// Spawns the `hub serve` command `serve`, guarding every session that
    /// holds `workspace` on its command line.
    fn spawn_command(deadline: Deadline, serve: &mut Command, workspace: String) -> Self {
        let sessions = Watchdog::matching(&workspace);
        let mut child = serve.spawn().unwrap();
        let group = child.id();
        let _ = child.stdout.take();
        let _ = child.stderr.take();
        Self {
            child: Some(child),
            group,
            watchdog: Some(Watchdog::group(group)),
            sessions: Some(sessions),
            workspace,
            deadline,
        }
    }

    /// Kills the hub and waits for every matching session to exit before
    /// standing down the group watchdog, so session processes remain guarded.
    #[track_caller]
    fn finish(mut self) {
        fakes::kill_group(self.group, "KILL").unwrap();
        if let Some(mut child) = self.child.take() {
            let (done, finished) = mpsc::channel();
            thread::spawn(move || done.send(child.wait().is_ok()).unwrap_or(()));
            match self.deadline.recv(&finished) {
                Ok(_) => {}
                Err(_) => support::expired(
                    self.deadline,
                    self.group,
                    &finished,
                    "the killed hub to exit",
                ),
            }
        }
        fakes::try_matching_exits(&self.workspace, self.deadline).unwrap_or_else(|err| {
            panic!("waited until the deadline for every session to exit: {err}")
        });
        if let Some(watchdog) = self.watchdog.take() {
            watchdog.stand_down(self.deadline.cleanup_phase());
        }
        if let Some(watchdog) = self.sessions.take() {
            watchdog.stand_down(self.deadline.cleanup_phase());
        }
    }
}

impl Drop for Hub {
    /// Sends the kills without waiting on them, then reaps the hub on a
    /// thread until the cleanup deadline: a drop never blocks past it and
    /// never panics.
    fn drop(&mut self) {
        drop(fakes::kill_group(self.group, "KILL"));
        if let Some(mut child) = self.child.take() {
            let (done, reaped) = mpsc::channel();
            match thread::Builder::new().spawn(move || match done.send(child.wait()) {
                Ok(()) | Err(_) => {}
            }) {
                Ok(_) | Err(_) => {}
            }
            match self.deadline.cleanup_phase().recv(&reaped) {
                Ok(_) | Err(_) => {}
            }
        }
        support::kill_matching_detached(&self.workspace);
    }
}

/// A client on the hub's socket. Every read and write takes what remains
/// of the test's [`Deadline`]: expiry panics naming what was awaited.
struct Socket {
    write: Mutex<UnixStream>,
    read: Mutex<BufReader<UnixStream>>,
    deadline: Deadline,
}

impl Socket {
    fn from(deadline: Deadline, stream: UnixStream) -> Self {
        let read = stream.try_clone().unwrap();
        Self {
            write: Mutex::new(stream),
            read: Mutex::new(BufReader::new(read)),
            deadline,
        }
    }

    #[track_caller]
    fn send(&self, line: &Value) {
        let mut write = self.write.lock().unwrap();
        let mut bytes = serde_json::to_vec(line).unwrap();
        bytes.push(b'\n');
        if let Err(error) = support::write_line(&mut write, self.deadline, &bytes, "sending a line")
        {
            panic!("writing the hub socket: {error}");
        }
    }

    fn next(&self, what: &str, got: &[Value]) -> Value {
        match support::read_line(&mut self.read.lock().unwrap(), self.deadline, what) {
            Ok(None) => panic!("the hub closed the socket while waiting for {what}; got {got:?}"),
            Ok(Some(buf)) => serde_json::from_str(buf.trim_end()).unwrap(),
            Err(error) if error.kind() == ErrorKind::TimedOut => {
                panic!("waited until the deadline for {what}; got {got:?}")
            }
            Err(error) => panic!("reading the hub socket while waiting for {what}: {error}"),
        }
    }
}

/// Collects the hub [`Socket`]'s lines until `done`, each taking what
/// remains of the test's [`Deadline`]..
fn until_hub(client: &Socket, what: &str, mut done: impl FnMut(&Value) -> bool) -> Vec<Value> {
    let mut lines = Vec::new();
    loop {
        let line = client.next(what, &lines);
        let stop = done(&line);
        lines.push(line);
        if stop {
            return lines;
        }
    }
}

/// Connects to the hub, starting `fiber hub serve` when none runs. The
/// connect blocks, so it runs on a thread bounded by the test's
/// [`Deadline`]; the serve command, workspace and home are built first.
#[track_caller]
fn connect_hub(setup: &Setup, hub: &Arc<Mutex<Option<Hub>>>) -> Socket {
    let slot = Arc::clone(hub);
    let deadline = setup.deadline;
    let mut serve = setup.fiber_in_workspace(&["hub", "serve"]);
    let workspace = setup.workspace_text();
    let home = setup.home();
    let connected = support::bounded(deadline, "the hub to start and say hub_hello", move || {
        let mut start = move || {
            *slot.lock().unwrap() =
                Some(Hub::spawn_command(deadline, &mut serve, workspace.clone()));
            Ok(())
        };
        doors::hub::connect(&home, &mut start, &SystemClock)
    });
    let (stream, _hello) = connected.unwrap();
    Socket::from(deadline, stream)
}

fn connect_detached_hub(setup: &Setup, hub: &Arc<Mutex<Option<support::DetachedHub>>>) -> Socket {
    let client = support::connect_detached_hub_with_serve(
        setup,
        hub,
        setup.fiber_in_workspace(&["hub", "serve"]),
        false,
    );
    Socket::from(setup.deadline, client.write.into_inner().unwrap())
}

fn command(id: &str, session: &str, command: &str, args: Value) -> Value {
    json!({"id": id, "session_id": session, "command": command, "args": args})
}

fn subscribe_line(id: &str, session: &str) -> Value {
    command(id, session, "subscribe", json!({"level": "full"}))
}

fn prompt(id: &str, session: &str, text: &str) -> Value {
    command(
        id,
        session,
        "prompt",
        json!({"content": [{"type": "text", "text": text}]}),
    )
}

fn history(id: &str, session: &str, args: Value) -> Value {
    command(id, session, "history", args)
}

/// A hub `archive` line for `session`: a hub command, so it carries no
/// `session_id`.
fn archive(id: &str, session: &str) -> Value {
    json!({"id": id, "command": "archive", "args": {"session": session}})
}

fn close(session: &str) -> Value {
    json!({"id": "c_close", "session_id": session, "command": "close"})
}

fn allow(id: &str, session: &str, request: &str) -> Value {
    command(
        id,
        session,
        "reply",
        json!({"request_id": request, "decision": "allow"}),
    )
}

/// Whether `line` acknowledges command `id`.
fn acknowledges(line: &Value, id: &str) -> bool {
    line["kind"] == "command_accepted" && line["payload"]["command_id"] == id
}

/// A stream asking for `shell` with `echo hi`.
fn echo_call() -> Response {
    stream(&[json!({"type": "response.output_item.done", "item": {
        "type": "function_call",
        "id": "fc_call_1",
        "call_id": "call_1",
        "name": "shell",
        "arguments": json!({"command": "echo hi"}).to_string()
    }})])
}

/// An `openai-responses` stream that writes a file into a worktree.
fn write_call(path: &str, content: &str) -> Response {
    stream(&[json!({"type": "response.output_item.done", "item": {
        "type": "function_call",
        "id": "fc_write_1",
        "call_id": "call_write_1",
        "name": "write",
        "arguments": json!({"path": path, "content": content}).to_string()
    }})])
}

/// Waits for the relayed `fiber_exited`, then for the session process to
/// be gone: until then it still holds its connections and its log, and
/// answers a command `closing`. A subscription bounds the exit wait past
/// the fold.
fn until_exited(client: &Socket, setup: &Setup, since: Option<&support::Subscribed>) -> Vec<Value> {
    // One bound for the subscribed session: a line the fold replayed for
    // it never ends the wait, mirroring [`until_after`]'s skip rule, which
    // cannot take this file's own [`Socket`].
    let lines = until_hub(client, "fiber_exited", |line| {
        let replayed = line.get("seq").and_then(Value::as_u64).is_some_and(|seq| {
            since.is_some_and(|sub| {
                sub.session.as_deref() == line.get("session_id").and_then(Value::as_str)
                    && sub.last_seq.is_some_and(|last| seq <= last)
            })
        });
        !replayed && line["kind"] == "fiber_exited"
    });
    fakes::try_matching_exits(&setup.workspace_text(), setup.deadline).unwrap_or_else(|err| {
        panic!("waited until the deadline for the session process to exit: {err}")
    });
    lines
}

#[test]
fn a_full_resume_announces_its_fold_without_a_subscribe_acknowledgement() {
    let setup = Setup::new_with_fr_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    let (code, lines) = setup.run(&["ask", "one"]);
    assert_eq!(code, Some(0));
    let id = lines[0]["session_id"].as_str().unwrap().to_owned();
    let hub = Arc::new(Mutex::new(None));
    let client = connect_hub(&setup, &hub);
    client.send(&subscribe_line("c_sub", &id));
    let acked = until_hub(&client, "the full subscribe", |line| {
        acknowledges(line, "c_sub")
    });
    let sub = support::Subscribed::from_ack(Some(&id), acked.last().unwrap().clone());
    client.send(&close(&id));
    until_exited(&client, &setup, Some(&sub));
    client.send(&command("c_tools", &id, "tools", json!({})));
    let reopened = until_hub(&client, "the reopened stream", |line| {
        line["kind"] == "stream_reopened"
    });
    let boundary = reopened.last().unwrap();
    assert_eq!(boundary["payload"]["session_id"], id);
    assert!(boundary.get("session_id").is_none());
    assert!(boundary.get("seq").is_none());
    let last = boundary["payload"]["last_seq"]
        .as_u64()
        .expect("a nonempty fold has a boundary");
    let fold = until_hub(&client, "the fold's last line", |line| {
        line["seq"].as_u64() == Some(last)
    });
    let seqs: Vec<_> = fold
        .iter()
        .filter_map(|line| line["seq"].as_u64())
        .collect();
    assert_eq!(seqs, (0..=last).collect::<Vec<_>>());
    let log = setup.log(&id);
    assert_eq!(log.last().unwrap()["seq"], last);
    let acks: Vec<_> = fold
        .iter()
        .filter(|line| {
            matches!(
                line["kind"].as_str(),
                Some("command_accepted" | "command_rejected")
            )
        })
        .collect();
    assert!(
        acks.is_empty(),
        "no subscribe acknowledgement during reopening: {acks:?}"
    );
    let answered = until_hub(&client, "the tools acknowledgement", |line| {
        acknowledges(line, "c_tools")
    });
    assert_eq!(
        answered
            .iter()
            .filter(|line| line["kind"] == "stream_reopened")
            .count(),
        0
    );
    client.send(&close(&id));
    until_exited(&client, &setup, Some(&sub));
    drop(client);
    hub.lock().unwrap().take().expect("the hub ran").finish();
}

#[test]
fn a_prompt_through_the_hub_resumes_an_exited_session() {
    let setup = Setup::new_with_fr_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    let (code, lines) = setup.run(&["ask", "one"]);
    assert_eq!(code, Some(0));
    let id = lines[0]["session_id"].as_str().unwrap().to_owned();

    let workspace = setup.workspace_text();
    let sessions = Watchdog::matching(&workspace);
    let hub = Arc::new(Mutex::new(None::<support::DetachedHub>));
    let client = connect_detached_hub(&setup, &hub);
    client.send(&subscribe_line("c_sub", &id));
    let replay = until_hub(&client, "the subscribe acknowledgement", |line| {
        acknowledges(line, "c_sub")
    });
    assert_eq!(
        replay.len(),
        1,
        "the acknowledgement comes first: {replay:?}"
    );
    let sub = support::Subscribed::from_ack(Some(&id), replay.last().unwrap().clone());
    client.send(&prompt("c_prompt", &id, "two"));
    // The replay holds the first turn; the prompt's turn follows its
    // acknowledgement, after the resumed `fiber_started`.
    let mut resumed = false;
    let mut prompted = false;
    let turn = until_hub(&client, "the resumed turn", |line| {
        resumed |= line["kind"] == "fiber_started" && line["payload"]["resumed"] == true;
        prompted |= acknowledges(line, "c_prompt");
        resumed && prompted && line["kind"] == "turn_completed"
    });
    assert!(
        turn.iter()
            .any(|line| line["kind"] == "text_completed" && line["payload"]["text"] == "Hello."),
        "{turn:?}"
    );

    // A second client finds the session running and attaches.
    let second = connect_detached_hub(&setup, &hub);
    second.send(&subscribe_line("c_sub2", &id));
    until_hub(&second, "the second subscribe", |line| {
        acknowledges(line, "c_sub2")
    });

    // A valid id with no log names no session.
    client.send(&subscribe_line("c_none", "s_0000000000000000"));
    let rejected = until_hub(&client, "the rejection", |line| {
        line["kind"] == "command_rejected"
    });
    let rejected = rejected.last().unwrap();
    assert_eq!(rejected["payload"]["code"], "session_not_found");
    assert_eq!(rejected["payload"]["command_id"], "c_none");

    client.send(&close(&id));
    until_exited(&client, &setup, Some(&sub));
    drop((client, second));
    assert_one_continued_log(&setup.log(&id), 2);
    let log = setup.hub_log();
    assert_eq!(
        log.matches("\"code\":\"session_resumed\"").count(),
        1,
        "{log}"
    );
    assert!(!log.contains(&setup.workspace_text()), "{log}");
    hub.lock().unwrap().take().expect("the hub ran").stop();
    fakes::try_matching_exits(&workspace, setup.deadline)
        .unwrap_or_else(|err| panic!("waited until the deadline for every session to exit: {err}"));
    sessions.stand_down(setup.deadline.cleanup_phase());
}

#[test]
fn a_refused_subscribe_is_not_replayed_when_the_session_resumes() {
    let setup = Setup::new_with_fr_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    let (code, lines) = setup.run(&["ask", "one"]);
    assert_eq!(code, Some(0));
    let id = lines[0]["session_id"].as_str().unwrap().to_owned();

    let hub = Arc::new(Mutex::new(None));
    let first = connect_hub(&setup, &hub);
    first.send(&subscribe_line("c_sub", &id));
    let acked = until_hub(&first, "the first subscribe", |line| {
        acknowledges(line, "c_sub")
    });
    let sub = support::Subscribed::from_ack(Some(&id), acked.last().unwrap().clone());

    // The session refuses a second connection's subscribe under an id it
    // already took, so this connection holds no level on it.
    let second = connect_hub(&setup, &hub);
    second.send(&subscribe_line("c_sub", &id));
    let refused = until_hub(&second, "the refusal", |line| {
        line["kind"] == "command_rejected"
    });
    let refused = refused.last().unwrap();
    assert_eq!(refused["payload"]["command_id"], "c_sub", "{refused}");
    assert_eq!(refused["payload"]["code"], "duplicate_command", "{refused}");

    first.send(&close(&id));
    until_exited(&first, &setup, Some(&sub));

    // The resumed session sees only this subscribe from the second
    // connection, so it is accepted.
    second.send(&subscribe_line("c_sub2", &id));
    let answered = until_hub(&second, "the second subscribe's answer", |line| {
        (line["kind"] == "command_accepted" || line["kind"] == "command_rejected")
            && line["payload"]["command_id"] == "c_sub2"
    });
    let answered = answered.last().unwrap();
    assert!(acknowledges(answered, "c_sub2"), "{answered}");
    let second_sub = support::Subscribed::from_ack(Some(&id), answered.clone());

    second.send(&close(&id));
    until_exited(&second, &setup, Some(&second_sub));
    drop((first, second));
    let log = setup.hub_log();
    assert_eq!(
        log.matches("\"code\":\"session_resumed\"").count(),
        2,
        "{log}"
    );
    hub.lock().unwrap().take().expect("the hub ran").finish();
}

#[test]
fn a_reply_after_the_session_exited_resumes_it_on_the_same_connection() {
    let setup = Setup::new_with_fr_root();
    let server = ProviderServer::start([echo_call(), hello()]).unwrap();
    server.hold();
    setup.provider(&server);
    setup.standing_ask();
    // Long enough to cover the start handshake, short enough to idle out
    // on the approval.
    setup.idle(Some(2000));
    let hub = Arc::new(Mutex::new(None));
    let client = connect_hub(&setup, &hub);
    client.send(&json!({
        "id": "c_start",
        "command": "start",
        "args": {"workspace": setup.workspace_text(), "content": [{"type": "text", "text": "run it"}]},
    }));
    let started = client.next("the start acknowledgement", &[]);
    assert!(acknowledges(&started, "c_start"), "{started}");
    let id = started["payload"]["result"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Subscribed while the model call is held: the approval's idle wait
    // starts only after it.
    client.send(&subscribe_line("c_sub", &id));
    let acked = until_hub(&client, "the subscribe acknowledgement", |line| {
        acknowledges(line, "c_sub")
    });
    let sub = support::Subscribed::from_ack(Some(&id), acked.last().unwrap().clone());
    server.release();
    let asked = until_hub(&client, "permission_requested", |line| {
        line["kind"] == "permission_requested"
    });
    let request = asked.last().unwrap()["payload"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let exited = until_exited(&client, &setup, Some(&sub));
    assert_eq!(
        exited.last().unwrap()["payload"]["suspended_on"],
        request.as_str()
    );
    setup.idle(None);

    client.send(&allow("c_reply", &id, &request));
    let resumed = until_hub(&client, "the resumed turn", |line| {
        line["kind"] == "turn_completed"
    });
    // The hub sent the subscription again; its acknowledgement is not
    // passed on, so the reply's is the only one.
    let acks: Vec<&Value> = resumed
        .iter()
        .filter(|line| line["kind"] == "command_accepted" || line["kind"] == "command_rejected")
        .collect();
    assert_eq!(acks.len(), 1, "{acks:?}");
    assert!(acknowledges(acks[0], "c_reply"), "{acks:?}");
    let raised = resumed
        .iter()
        .rev()
        .find(|line| line["kind"] == "permission_requested")
        .expect("the resumed session raised the request again");
    assert_eq!(raised["payload"]["request_id"], request.as_str());
    let resolved = resumed
        .iter()
        .find(|line| line["kind"] == "permission_resolved")
        .expect("the reply resolved the request");
    assert_eq!(resolved["payload"]["request_id"], request.as_str());
    assert_eq!(resolved["payload"]["decided_by"], "person");
    let completed = resumed
        .iter()
        .rev()
        .find(|line| line["kind"] == "tool_call_completed")
        .expect("the allowed call ran");
    assert_eq!(completed["payload"]["status"], "completed");

    client.send(&close(&id));
    until_exited(&client, &setup, Some(&sub));
    drop(client);
    assert_one_continued_log(&setup.log(&id), 2);
    hub.lock().unwrap().take().expect("the hub ran").finish();
}

#[test]
fn a_fresh_connection_answers_a_request_raised_again_on_resume() {
    let setup = Setup::new_with_fr_root();
    let server = ProviderServer::start([echo_call(), hello()]).unwrap();
    setup.provider(&server);
    setup.standing_ask();
    setup.idle(Some(0));
    let id = ::support::mint("s_");
    let (code, lines) = setup.run(&[
        "session",
        "--id",
        &id,
        "--workspace",
        &setup.workspace_text(),
        "--prompt",
        "run it",
    ]);
    assert_eq!(code, Some(0));
    let request = lines.last().unwrap()["payload"]["suspended_on"]
        .as_str()
        .expect("the session exited suspended on the approval")
        .to_owned();
    setup.idle(None);

    let hub = Arc::new(Mutex::new(None));
    let client = connect_hub(&setup, &hub);
    client.send(&subscribe_line("c_sub", &id));
    let acked = until_hub(&client, "the subscribe acknowledgement", |line| {
        acknowledges(line, "c_sub")
    });
    let sub = support::Subscribed::from_ack(Some(&id), acked.last().unwrap().clone());
    let mut resumed = false;
    until_hub(&client, "the re-raised permission_requested", |line| {
        if line["kind"] == "fiber_started" && line["payload"]["resumed"] == true {
            resumed = true;
        }
        resumed
            && line["kind"] == "permission_requested"
            && line["payload"]["request_id"] == request.as_str()
    });
    client.send(&allow("c_reply", &id, &request));
    let decided = until_hub(&client, "turn_completed", |line| {
        line["kind"] == "turn_completed"
    });
    assert!(decided.iter().any(|line| acknowledges(line, "c_reply")));
    let resolved = decided
        .iter()
        .find(|line| line["kind"] == "permission_resolved")
        .expect("the reply resolved the request");
    assert_eq!(resolved["payload"]["decided_by"], "person");
    assert!(
        decided
            .iter()
            .any(|line| line["kind"] == "text_completed" && line["payload"]["text"] == "Hello."),
        "{decided:?}"
    );

    client.send(&close(&id));
    until_exited(&client, &setup, Some(&sub));
    drop(client);
    assert_one_continued_log(&setup.log(&id), 2);
    hub.lock().unwrap().take().expect("the hub ran").finish();
}

#[test]
fn a_subscribe_through_the_hub_to_an_exited_delegate_is_refused() {
    let setup = Setup::new_with_fr_root();
    let id = "s_00000000000000d1";
    let log = log::Log::create(
        &setup.sessions(),
        SessionId(id.into()),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    log.append(
        &Event::SessionStarted(SessionStarted {
            workspace: fs::canonicalize(setup.workspace())
                .unwrap()
                .display()
                .to_string(),
            variables: Variables {
                path: String::new(),
                names: Vec::new(),
                source: VariablesSource::Inherited,
            },
            parent: Some(Parent {
                session_id: SessionId("s_1111111111111111".into()),
                delegate_id: JobId("j_1".into()),
            }),
            forked_from: None,
            rewind: None,
            worktree: None,
            supervised: false,
        }),
        None,
        None,
    )
    .unwrap();
    drop(log);

    let hub = Arc::new(Mutex::new(None));
    let client = connect_hub(&setup, &hub);
    client.send(&subscribe_line("c_sub", id));
    let rejected = client.next("the rejection", &[]);
    assert_eq!(rejected["kind"], "command_rejected", "{rejected}");
    assert_eq!(rejected["payload"]["code"], "session_not_found");
    assert_eq!(rejected["payload"]["command_id"], "c_sub");
    assert_eq!(
        rejected["payload"]["message"],
        "A delegate resumes only through its parent."
    );
    // No session process started: it would have bound its socket and
    // appended `fiber_started`.
    assert!(!setup.hub_log().contains("session_resumed"));
    assert!(!setup.home().join("run").join(id).exists());
    assert_eq!(setup.log(id).len(), 1);
    drop(client);
    hub.lock().unwrap().take().expect("the hub ran").finish();
}

/// A child log continuing `parent` through its seq 1: `session_started`
/// with the fork point, two turn lines, and the exit mark. Every line
/// carries its seq, as a real log does.
fn write_child_log(setup: &Setup, child: &str, parent: &str, workspace: &str) {
    let dir = setup
        .home()
        .join("projects")
        .join(setup.project_key())
        .join("sessions")
        .join(child);
    fs::create_dir_all(&dir).unwrap();
    let line = |seq: u64, kind: &str, payload: Value| {
        json!({
            "kind": kind, "seq": seq, "session_id": child,
            "ts": 1, "schema_version": 1, "payload": payload,
        })
        .to_string()
    };
    let text = [
        line(
            0,
            "session_started",
            json!({"workspace": workspace, "forked_from": {"session_id": parent, "seq": 1}}),
        ),
        line(1, "turn_started", json!({})),
        line(2, "turn_completed", json!({})),
        line(3, "fiber_exited", json!({})),
    ]
    .join("\n")
        + "\n";
    fs::write(dir.join("events.jsonl"), text).unwrap();
}

#[test]
fn a_full_subscribe_for_a_gone_workspace_replays_its_fold_with_the_missing_path() {
    let setup = Setup::new_with_fr_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    let (code, lines) = setup.run(&["ask", "one"]);
    assert_eq!(code, Some(0));
    let parent = lines[0]["session_id"].as_str().unwrap().to_owned();
    let child = "s_1111111111111111";
    // The live session records its getcwd, which is canonical: on macOS
    // `/var` is a symlink to `/private/var`, so the text form mismatches.
    let workspace = fs::canonicalize(setup.workspace())
        .unwrap()
        .display()
        .to_string();
    write_child_log(&setup, child, &parent, &workspace);
    let hub = Arc::new(Mutex::new(None));
    let client = connect_hub(&setup, &hub);
    // The sessions exited; the plain workspace cannot be made again. The
    // removal lands after the hub started, which runs in the workspace.
    fs::remove_dir_all(setup.workspace()).unwrap();
    // A `full` subscribe answers the fold's boundary and the missing
    // path, then the log's fold in order, and nothing further.
    client.send(&subscribe_line("c_sub", child));
    let acked = until_hub(&client, "the full subscribe", |line| {
        acknowledges(line, "c_sub")
    });
    let accept = acked.last().unwrap();
    assert_eq!(accept["payload"]["command_id"], "c_sub", "{accept}");
    let last = accept["payload"]["result"]["last_seq"]
        .as_u64()
        .expect("a nonempty fold has a boundary");
    assert_eq!(last, 3, "{accept}");
    assert_eq!(
        accept["payload"]["result"]["workspace_gone"].as_str(),
        Some(workspace.as_str()),
        "{accept}"
    );
    // The fold is the whole stored chain, as for a finished delegate:
    // the parent's held lines first, then the session's own lines in
    // order, and nothing further.
    let mut fold = Vec::new();
    for _ in 0..6 {
        fold.push(client.next("the fold", &fold));
    }
    let shape: Vec<_> = fold
        .iter()
        .map(|line| {
            (
                line["session_id"].as_str().unwrap_or("?"),
                line["seq"].as_u64().unwrap_or(u64::MAX),
                line["kind"].as_str().unwrap_or("?"),
            )
        })
        .collect();
    assert_eq!(
        shape,
        [
            (parent.as_str(), 0, "session_started"),
            (parent.as_str(), 1, "fiber_started"),
            (child, 0, "session_started"),
            (child, 1, "turn_started"),
            (child, 2, "turn_completed"),
            (child, 3, "fiber_exited"),
        ],
        "{shape:?}"
    );
    let acks: Vec<_> = fold
        .iter()
        .filter(|line| {
            matches!(
                line["kind"].as_str(),
                Some("command_accepted" | "command_rejected")
            )
        })
        .collect();
    assert!(
        acks.is_empty(),
        "no accept or reject after the ack: {acks:?}"
    );
    // The `prompt` refusal proves the fold completed: a command routed
    // while the replay drains queues on its retiring entry and is
    // passed on only at its end, so the refusal arrives strictly after
    // the whole fold, in command order (`crates/hub/src/relay.rs`: "A
    // command for a retiring relay queues unsent when its thread is
    // alive, and its thread passes the queue on in read order"). The
    // gather holds every line in between: anything but the refusal is
    // a live-tail leak, with no silence wait involved.
    client.send(&prompt("c_prompt", child, "hi"));
    let refused = until_hub(&client, "the prompt refusal", |line| {
        line["kind"] == "command_rejected"
    });
    assert_eq!(
        refused.len(),
        1,
        "no tail between the fold and the refusal: {refused:?}"
    );
    let rejected = refused.last().unwrap();
    assert_eq!(rejected["payload"]["code"], "io_failed", "{rejected}");
    assert_eq!(rejected["payload"]["command_id"], "c_prompt", "{rejected}");
    assert_eq!(
        rejected["payload"]["message"].as_str().unwrap(),
        format!("Session {child} could not resume: {workspace} no longer exists"),
        "{rejected}"
    );
    // No live tail follows the completed fold: the next command's
    // answer is the controlled signal. Its gather holds every line
    // between the refusal and the answer, so anything but the answer
    // is a live-tail leak, with no silence wait involved.
    // `history` pages the gone session's own log and its forked-from
    // parent's, as the session would.
    client.send(&history("c_hist", child, json!({})));
    let answered = until_hub(&client, "the history answer", |line| {
        acknowledges(line, "c_hist")
    });
    assert_eq!(
        answered.len(),
        1,
        "no tail between the refusal and the history answer: {answered:?}"
    );
    let answered = answered.last().unwrap();
    let seqs: Vec<_> = answered["payload"]["result"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, [0, 1, 2, 3], "{answered}");
    client.send(&history(
        "c_par",
        child,
        json!({"session_id": parent, "from_seq": 0}),
    ));
    let answered = until_hub(&client, "the parent page", |line| {
        acknowledges(line, "c_par")
    });
    assert_eq!(
        answered.len(),
        1,
        "no tail between the history answers: {answered:?}"
    );
    let answered = answered.last().unwrap();
    let parent_lines = answered["payload"]["result"]["lines"].as_array().unwrap();
    assert!(
        parent_lines.len() == 2 && parent_lines.iter().all(|line| line["session_id"] == parent),
        "{answered}"
    );
    assert_eq!(
        parent_lines
            .iter()
            .map(|line| line["seq"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [0, 1],
        "{answered}"
    );
    // The `prompt` above already proved any other command still reaches
    // the resume guard. No session process started: nothing bound the
    // socket, and the hub logged no resume.
    assert!(!setup.home().join("run").join(child).exists());
    let log = setup.hub_log();
    assert!(!log.contains("session_resumed"), "{log}");
    // Archiving the gone session is accepted, and it stays archived:
    // nothing resumes it, so nothing unarchives it, and a later prompt
    // is still refused without a process.
    client.send(&archive("c_arch", child));
    let archived = until_hub(&client, "the archive answer", |line| {
        acknowledges(line, "c_arch")
    });
    assert_eq!(
        archived.len(),
        1,
        "no tail between the history page and the archive answer: {archived:?}"
    );
    assert_eq!(archived.last().unwrap()["kind"], "command_accepted");
    let log = setup.log(child);
    assert_eq!(log.last().unwrap()["kind"], "archived", "{log:?}");
    assert!(
        log.iter()
            .skip_while(|line| line["kind"] != "fiber_exited")
            .all(|line| line["kind"] != "fiber_started"),
        "no resume past the exit: {log:?}"
    );
    client.send(&prompt("c_after", child, "hi"));
    let rejected = until_hub(&client, "the second refusal", |line| {
        line["kind"] == "command_rejected"
    });
    assert_eq!(
        rejected.len(),
        1,
        "no tail between the archive answer and the second refusal: {rejected:?}"
    );
    let rejected = rejected.last().unwrap();
    assert_eq!(rejected["payload"]["code"], "io_failed", "{rejected}");
    assert!(!setup.home().join("run").join(child).exists());
    assert!(!setup.hub_log().contains("session_resumed"));
    // An archived-final log still replays: the `full` subscribe is
    // accepted with the missing path, and the fold follows as before
    // with the `archived` marker last. Nothing unarchives the row.
    client.send(&subscribe_line("c_sub2", child));
    let acked = until_hub(&client, "the archived replay", |line| {
        acknowledges(line, "c_sub2")
    });
    assert_eq!(
        acked.len(),
        1,
        "no tail between the second refusal and the archived replay: {acked:?}"
    );
    let accept = acked.last().unwrap();
    assert_eq!(accept["payload"]["command_id"], "c_sub2", "{accept}");
    let last = accept["payload"]["result"]["last_seq"]
        .as_u64()
        .expect("a nonempty fold has a boundary");
    assert_eq!(last, 4, "{accept}");
    assert_eq!(
        accept["payload"]["result"]["workspace_gone"].as_str(),
        Some(workspace.as_str()),
        "{accept}"
    );
    let mut fold = Vec::new();
    for _ in 0..7 {
        fold.push(client.next("the archived fold", &fold));
    }
    let shape: Vec<_> = fold
        .iter()
        .map(|line| {
            (
                line["session_id"].as_str().unwrap_or("?"),
                line["seq"].as_u64().unwrap_or(u64::MAX),
                line["kind"].as_str().unwrap_or("?"),
            )
        })
        .collect();
    assert_eq!(
        shape,
        [
            (parent.as_str(), 0, "session_started"),
            (parent.as_str(), 1, "fiber_started"),
            (child, 0, "session_started"),
            (child, 1, "turn_started"),
            (child, 2, "turn_completed"),
            (child, 3, "fiber_exited"),
            (child, 4, "archived"),
        ],
        "{shape:?}"
    );
    let log = setup.log(child);
    assert_eq!(log.last().unwrap()["kind"], "archived", "{log:?}");
    drop(client);
    hub.lock().unwrap().take().expect("the hub ran").finish();
}

#[test]
fn an_auto_archived_worktree_session_resumes_and_is_listed_unarchived() {
    let setup = Setup::new_with_fr_root();
    let server =
        ProviderServer::start([hello(), write_call("kept.txt", "worktree\n"), hello()]).unwrap();
    setup.provider(&server);
    let repository = setup.workspace();
    support::git(setup.deadline, &repository, &["init", "--quiet"]);
    fs::write(repository.join("tracked.txt"), "base\n").unwrap();
    support::git(setup.deadline, &repository, &["add", "."]);
    support::git(
        setup.deadline,
        &repository,
        &["commit", "--quiet", "-m", "base"],
    );

    let (code, lines) = setup.run(&["ask", "--worktree", "one"]);
    assert_eq!(code, Some(0));
    let id = lines
        .iter()
        .find(|line| line["kind"] == "session_started")
        .expect("session_started was written")["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let original = setup.log(&id);
    let worktree = original
        .iter()
        .find(|line| line["kind"] == "session_started")
        .and_then(|line| line["payload"]["workspace"].as_str())
        .expect("the worktree path is recorded")
        .to_owned();
    assert!(
        !PathBuf::from(&worktree).exists(),
        "clean worktree was removed"
    );
    assert!(
        setup.workspace().join(".git").exists(),
        "repository remains"
    );

    let hub = Arc::new(Mutex::new(None));
    let client = connect_hub(&setup, &hub);
    client.send(&json!({"id": "c_archived", "command": "sessions", "args": {"archived": true}}));
    let archived = until_hub(&client, "the archived listing", |line| {
        acknowledges(line, "c_archived")
    });
    let archived_rows = &archived.last().unwrap()["payload"]["result"]["exited"];
    assert!(
        archived_rows
            .as_array()
            .unwrap()
            .iter()
            .any(|row| { row["session_id"] == id && row["archived"] == true }),
        "the absent worktree was automatically archived: {archived_rows}"
    );

    client.send(&subscribe_line("c_sub", &id));
    let subscribed = until_hub(&client, "the resumed-session subscription", |line| {
        acknowledges(line, "c_sub")
    });
    let sub = support::Subscribed::from_ack(Some(&id), subscribed.last().unwrap().clone());

    client.send(&prompt("c_prompt", &id, "write a file"));
    let mut resumed = false;
    let mut completed = false;
    let turn = until_hub(&client, "the resumed worktree turn", |line| {
        if resumed && line["kind"] == "turn_completed" {
            completed = true;
        }
        resumed |= line["kind"] == "fiber_started" && line["payload"]["resumed"] == true;
        resumed && completed
    });
    assert!(
        turn.iter()
            .any(|line| line["kind"] == "tool_call_completed"),
        "the resumed turn wrote into its worktree: {turn:?}"
    );
    let resumed_path = PathBuf::from(&worktree);
    assert_eq!(
        fs::read_to_string(resumed_path.join("kept.txt")).unwrap(),
        "worktree\n"
    );

    client.send(&close(&id));
    until_exited(&client, &setup, Some(&sub));
    client.send(&json!({"id": "c_unarchived", "command": "sessions", "args": {}}));
    let listed = until_hub(&client, "the unarchived listing", |line| {
        acknowledges(line, "c_unarchived")
    });
    let rows = &listed.last().unwrap()["payload"]["result"]["exited"];
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .any(|row| { row["session_id"] == id && row["archived"] != true }),
        "resuming unarchived the row: {rows}"
    );
    drop(client);
    hub.lock().unwrap().take().expect("the hub ran").finish();
}

/// Turns `dir` into a git repository with one commit.
fn init_repo(dir: &Path) {
    fakes::git::git(dir, &["init", "--quiet"]);
    fs::write(dir.join("file.txt"), "x").unwrap();
    fakes::git::git(dir, &["add", "."]);
    fakes::git::git(dir, &["commit", "--quiet", "-m", "first"]);
}

#[test]
fn a_hub_prompt_into_a_different_repository_is_refused_io_failed() {
    let setup = Setup::new_with_fr_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    init_repo(&setup.workspace());
    let roots = support::git_roots(&setup.workspace());
    assert_eq!(roots.len(), 1);
    // The background thread streams the identity live: waiting for it here
    // proves it arrives while the writing session is still alive, however the
    // turn interleaves.
    let mut command = setup.fiber_in_workspace(&["ask", "one"]);
    let (mut child, watchdog) = support::spawn_watched(&mut command);
    let group = child.id();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (err_tx, err_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut buf = String::new();
        match std::io::Read::read_to_string(&mut reader, &mut buf) {
            Ok(_) | Err(_) => {}
        }
        match err_tx.send(buf) {
            Ok(()) | Err(_) => {}
        }
    });
    let (tx, stdout_rx) = mpsc::channel();
    thread::spawn(move || {
        for line in std::io::BufRead::lines(BufReader::new(stdout)) {
            if tx.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let mut streamed: Vec<Value> = Vec::new();
    loop {
        let line = setup
            .deadline
            .recv(&stdout_rx)
            .expect("waited until the deadline for workspace_identified");
        if support::is_status(&line) {
            continue;
        }
        let line: Value = serde_json::from_str(&line).unwrap();
        streamed.push(line.clone());
        if line["kind"] == "workspace_identified" {
            break;
        }
    }
    let (done, finished) = mpsc::channel();
    thread::spawn(move || done.send(child.wait()).unwrap());
    let status = match setup.deadline.recv(&finished) {
        Ok(status) => status.unwrap(),
        Err(_) => support::expired(setup.deadline, group, &finished, "`fiber ask` to exit"),
    };
    assert!(
        !fakes::group_alive(group),
        "`fiber ask` left a process in its group behind"
    );
    watchdog.stand_down(setup.deadline.cleanup_phase());
    let stderr = setup
        .deadline
        .recv(&err_rx)
        .expect("waited until the deadline for stderr to close");
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    drop(stdout_rx);
    let id = streamed[0]["session_id"].as_str().unwrap().to_owned();
    let log = setup.log(&id);
    assert_eq!(
        log.iter()
            .filter(|line| line["kind"] == "workspace_identified")
            .count(),
        1,
        "one ask records its workspace identity: {log:?}"
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&log),
        ("session_started", "workspace_identified"),
        fakes::event_kinds::Relation::After,
        "`docs/events.md`, \"`workspace_identified`\": written once after `session_started` from a background thread",
    );
    // The live session records its getcwd, which is canonical: on macOS
    // `/var` is a symlink to `/private/var`, so the text form mismatches.
    let workspace = fs::canonicalize(setup.workspace()).unwrap();
    // Swap the workspace for an unrelated repository at the same path.
    fs::remove_dir_all(&workspace).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    fakes::git::git(&workspace, &["init", "--quiet"]);
    fs::write(workspace.join("other.txt"), "other").unwrap();
    fakes::git::git(&workspace, &["add", "."]);
    fakes::git::git(&workspace, &["commit", "--quiet", "-m", "other"]);
    assert_ne!(
        support::git_roots(&workspace),
        roots,
        "the fixture holds different roots"
    );

    let hub = Arc::new(Mutex::new(None));
    let client = connect_hub(&setup, &hub);
    // The hub spawns the resume in the workspace; the spawned child runs
    // the shared identity check and refuses before anything starts; the hub
    // has no check of its own (RULING-5297-5).
    client.send(&prompt("c_prompt", &id, "two"));
    let refused = until_hub(&client, "the prompt refusal", |line| {
        line["kind"] == "command_rejected"
    });
    assert_eq!(refused.len(), 1, "no tail before the refusal: {refused:?}");
    let rejected = refused.last().unwrap();
    assert_eq!(rejected["payload"]["command_id"], "c_prompt", "{rejected}");
    assert_eq!(rejected["payload"]["code"], "io_failed", "{rejected}");
    let message = rejected["payload"]["message"].as_str().unwrap();
    assert!(
        message.contains("now holds a different repository"),
        "{message}"
    );
    assert!(
        message.contains(&workspace.display().to_string()),
        "{message}"
    );
    // Nothing starts: no session process binds the socket, and the hub
    // logs no resume.
    assert!(!setup.home().join("run").join(&id).exists());
    let log = setup.hub_log();
    assert!(!log.contains("session_resumed"), "{log}");
    assert_eq!(server.requests().len(), 1, "no model call runs on resume");
    drop(client);
    hub.lock().unwrap().take().expect("the hub ran").finish();
}

#[test]
fn a_hub_prompt_into_the_same_repository_resumes() {
    let setup = Setup::new_with_fr_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    init_repo(&setup.workspace());
    let roots = support::git_roots(&setup.workspace());
    assert_eq!(roots.len(), 1);
    // The background thread streams the identity live: waiting for it here
    // proves it arrives while the writing session is still alive, however the
    // turn interleaves.
    let mut command = setup.fiber_in_workspace(&["ask", "one"]);
    let (mut child, watchdog) = support::spawn_watched(&mut command);
    let group = child.id();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (err_tx, err_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut buf = String::new();
        match std::io::Read::read_to_string(&mut reader, &mut buf) {
            Ok(_) | Err(_) => {}
        }
        match err_tx.send(buf) {
            Ok(()) | Err(_) => {}
        }
    });
    let (tx, stdout_rx) = mpsc::channel();
    thread::spawn(move || {
        for line in std::io::BufRead::lines(BufReader::new(stdout)) {
            if tx.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let mut streamed: Vec<Value> = Vec::new();
    loop {
        let line = setup
            .deadline
            .recv(&stdout_rx)
            .expect("waited until the deadline for workspace_identified");
        if support::is_status(&line) {
            continue;
        }
        let line: Value = serde_json::from_str(&line).unwrap();
        streamed.push(line.clone());
        if line["kind"] == "workspace_identified" {
            break;
        }
    }
    let (done, finished) = mpsc::channel();
    thread::spawn(move || done.send(child.wait()).unwrap());
    let status = match setup.deadline.recv(&finished) {
        Ok(status) => status.unwrap(),
        Err(_) => support::expired(setup.deadline, group, &finished, "`fiber ask` to exit"),
    };
    assert!(
        !fakes::group_alive(group),
        "`fiber ask` left a process in its group behind"
    );
    watchdog.stand_down(setup.deadline.cleanup_phase());
    let stderr = setup
        .deadline
        .recv(&err_rx)
        .expect("waited until the deadline for stderr to close");
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    drop(stdout_rx);
    let id = streamed[0]["session_id"].as_str().unwrap().to_owned();
    let log = setup.log(&id);
    assert_eq!(
        log.iter()
            .filter(|line| line["kind"] == "workspace_identified")
            .count(),
        1,
        "one ask records its workspace identity: {log:?}"
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&log),
        ("session_started", "workspace_identified"),
        fakes::event_kinds::Relation::After,
        "`docs/events.md`, \"`workspace_identified`\": written once after `session_started` from a background thread",
    );

    let hub = Arc::new(Mutex::new(None));
    let client = connect_hub(&setup, &hub);
    client.send(&subscribe_line("c_sub", &id));
    let replay = until_hub(&client, "the subscribe acknowledgement", |line| {
        acknowledges(line, "c_sub")
    });
    let sub = support::Subscribed::from_ack(Some(&id), replay.last().unwrap().clone());
    client.send(&prompt("c_prompt", &id, "two"));
    let mut resumed = false;
    let mut prompted = false;
    let turn = until_hub(&client, "the resumed turn", |line| {
        resumed |= line["kind"] == "fiber_started" && line["payload"]["resumed"] == true;
        prompted |= acknowledges(line, "c_prompt");
        resumed && prompted && line["kind"] == "turn_completed"
    });
    assert!(
        turn.iter()
            .any(|line| line["kind"] == "text_completed" && line["payload"]["text"] == "Hello."),
        "{turn:?}"
    );
    assert_eq!(server.requests().len(), 2, "the resumed turn runs");
    // A resume never identifies again: the log keeps its single event.
    assert_eq!(
        setup
            .log(&id)
            .iter()
            .filter(|line| line["kind"] == "workspace_identified")
            .count(),
        1,
        "a resume writes no identity of its own"
    );

    client.send(&close(&id));
    until_exited(&client, &setup, Some(&sub));
    drop(client);
    let log = setup.hub_log();
    assert_eq!(
        log.matches("\"code\":\"session_resumed\"").count(),
        1,
        "{log}"
    );
    hub.lock().unwrap().take().expect("the hub ran").finish();
}

#[test]
fn a_hub_prompt_into_a_deleted_workspace_keeps_no_longer_exists() {
    let setup = Setup::new_with_fr_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    init_repo(&setup.workspace());
    let (code, lines) = setup.run(&["ask", "one"]);
    assert_eq!(code, Some(0));
    let id = lines[0]["session_id"].as_str().unwrap().to_owned();
    // `workspace_identified` is zero-or-one: `docs/events.md`, "`workspace_identified`":
    // written once after `session_started` from a background thread, absent
    // when the background write misses its deadline. The missing-path refusal
    // below precedes the identity check, so it holds either way; a present
    // event must follow `session_started`.
    let log = setup.log(&id);
    let identified = log
        .iter()
        .filter(|line| line["kind"] == "workspace_identified")
        .count();
    assert!(identified <= 1, "zero-or-one workspace_identified: {log:?}");
    if identified == 1 {
        fakes::event_kinds::assert_order(
            &support::kinds(&log),
            ("session_started", "workspace_identified"),
            fakes::event_kinds::Relation::After,
            "`docs/events.md`, \"`workspace_identified`\": written once after `session_started` from a background thread",
        );
    }
    // The live session records its getcwd, which is canonical: on macOS
    // `/var` is a symlink to `/private/var`, so the text form mismatches.
    let workspace = fs::canonicalize(setup.workspace()).unwrap();
    let hub = Arc::new(Mutex::new(None));
    let client = connect_hub(&setup, &hub);
    // The sessions exited; the plain workspace cannot be made again. The
    // removal lands after the hub started, which runs in the workspace.
    fs::remove_dir_all(setup.workspace()).unwrap();

    client.send(&prompt("c_prompt", &id, "two"));
    let refused = until_hub(&client, "the prompt refusal", |line| {
        line["kind"] == "command_rejected"
    });
    assert_eq!(refused.len(), 1, "no tail before the refusal: {refused:?}");
    let rejected = refused.last().unwrap();
    assert_eq!(rejected["payload"]["command_id"], "c_prompt", "{rejected}");
    assert_eq!(rejected["payload"]["code"], "io_failed", "{rejected}");
    let message = rejected["payload"]["message"].as_str().unwrap();
    assert!(message.contains("no longer exists"), "{message}");
    assert!(
        message.contains(&workspace.display().to_string()),
        "{message}"
    );
    assert!(
        !message.contains("different repository"),
        "the missing path keeps its own refusal: {message}"
    );
    assert!(!setup.home().join("run").join(&id).exists());
    assert_eq!(server.requests().len(), 1, "no model call runs on resume");
    drop(client);
    hub.lock().unwrap().take().expect("the hub ran").finish();
}
