//! The MCP client talks to `fiber mcp serve` over its process pipes: only a
//! delegate environment sees session tools, and session messages retain the
//! delegate identity (`docs/delegates.md`, "Delegates on another harness").
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    reason = "the test client and its process fixtures fail at the assertion"
)]

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};

use fakes::{Deadline, TempDir, Watchdog};
use serde_json::{Value, json};

const DELEGATE: &str = "s_1111111111111111";
const PARENT: &str = "s_2222222222222222";
const TARGET: &str = "s_3333333333333333";
const MESSAGE: &str = "MCP session message";

#[derive(Debug)]
enum Line {
    Text(String),
    Eof,
    Error(String),
}

struct StdioServer {
    stdin: Option<ChildStdin>,
    stdout: Option<Receiver<Line>>,
    stderr: Receiver<Line>,
    exit: Receiver<io::Result<ExitStatus>>,
    readers: Vec<JoinHandle<()>>,
    waiter: Option<JoinHandle<()>>,
    watchdog: Option<Watchdog>,
    group: u32,
    stderr_seen: Vec<String>,
    finished: bool,
}

impl StdioServer {
    fn start(home: &Path, delegate: Option<&str>, parent: Option<&str>) -> Self {
        Self::start_with_stdout(home, delegate, parent, true)
    }

    fn start_with_stdout(
        home: &Path,
        delegate: Option<&str>,
        parent: Option<&str>,
        read_stdout: bool,
    ) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_fiber"));
        command
            .args(["mcp", "serve"])
            .env_clear()
            .envs(fakes::child_env())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", home)
            .env("FIBER_HOME", home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        if let Some(delegate) = delegate {
            command.env("FIBER_DELEGATE_ID", delegate);
        }
        if let Some(parent) = parent {
            command.env("FIBER_DELEGATE_PARENT", parent);
        }

        let mut child = command.spawn().expect("fiber mcp serve starts");
        let group = child.id();
        let watchdog = Watchdog::group(group);
        let stdin = child.stdin.take().expect("the server has piped stdin");
        let stdout = child.stdout.take().expect("the server has piped stdout");
        let mut readers = Vec::new();
        let stdout = if read_stdout {
            let (receiver, reader) = read_lines(stdout);
            readers.push(reader);
            Some(receiver)
        } else {
            drop(stdout);
            None
        };
        let (stderr, stderr_reader) = read_lines(child.stderr.take().unwrap());
        readers.push(stderr_reader);
        let (exit_tx, exit) = mpsc::channel();
        let waiter = thread::spawn(move || {
            let _wait_result_sent = exit_tx.send(child.wait()).is_ok();
        });
        Self {
            stdin: Some(stdin),
            stdout,
            stderr,
            exit,
            readers,
            waiter: Some(waiter),
            watchdog: Some(watchdog),
            group,
            stderr_seen: Vec::new(),
            finished: false,
        }
    }

    fn initialize(&mut self) {
        let response = self.request(
            1,
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "fiber-mcp-test", "version": "1"}
            }),
        );
        assert_eq!(response["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(response["result"]["serverInfo"]["name"], "fiber");
        self.notify("notifications/initialized");
    }

    fn tools(&mut self) -> Value {
        self.request(2, "tools/list", json!({}))
    }

    fn call(&mut self, id: u64, name: &str, arguments: Value) -> Value {
        self.request(
            id,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        )
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }));
        let line = self.stdout_line("an MCP response");
        serde_json::from_str(&line).expect("the response is JSON")
    }

    fn notify(&mut self, method: &str) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": {}}));
    }

    fn send(&mut self, value: Value) {
        let stdin = self.stdin.as_mut().expect("server stdin remains open");
        writeln!(stdin, "{value}").expect("the MCP request is written");
        stdin.flush().expect("the MCP request is flushed");
    }

    fn stderr_line(&mut self) -> String {
        let line = next_line(&self.stderr, "a server diagnostic");
        self.stderr_seen.push(line.clone());
        line
    }

    fn finish(self) -> Vec<String> {
        let (status, stderr) = self.finish_with_status();
        assert!(
            status.success(),
            "fiber mcp serve exits successfully: {status}"
        );
        stderr
    }

    fn finish_with_status(mut self) -> (ExitStatus, Vec<String>) {
        drop(self.stdin.take());
        let status = Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&self.exit, "fiber mcp serve to exit after stdin closes")
            .expect("the child wait succeeds");
        assert!(
            !fakes::group_alive(self.group),
            "fiber mcp serve leaves no process in its group"
        );
        if let Some(stdout) = &self.stdout {
            assert!(matches!(next_event(stdout, "stdout EOF"), Line::Eof));
        }
        let mut stderr = std::mem::take(&mut self.stderr_seen);
        loop {
            match next_event(&self.stderr, "stderr EOF") {
                Line::Text(line) => stderr.push(line),
                Line::Eof => break,
                Line::Error(error) => panic!("reading server stderr: {error}"),
            }
        }
        for reader in self.readers.drain(..) {
            reader.join().expect("a pipe reader exits");
        }
        self.waiter
            .take()
            .expect("the child waiter is owned")
            .join()
            .expect("the child waiter exits");
        self.watchdog
            .take()
            .expect("the child watchdog is owned")
            .stand_down(Deadline::after(fakes::MUST_SUCCEED_WITHIN));
        self.finished = true;
        (status, stderr)
    }

    fn stdout_line(&self, what: &str) -> String {
        next_line(
            self.stdout.as_ref().expect("stdout reader is configured"),
            what,
        )
    }
}

impl Drop for StdioServer {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        drop(self.stdin.take());
        let panicking = thread::panicking();
        if let Err(error) = fakes::kill_group(self.group, "KILL")
            && !panicking
        {
            panic!(
                "killing fiber mcp serve process group {}: {error}",
                self.group
            );
        }
        let cleanup = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
        let reaped = cleanup.recv(&self.exit).is_ok();
        if let Some(watchdog) = self.watchdog.take()
            && reaped
        {
            watchdog.stand_down(Deadline::after(fakes::MUST_SUCCEED_WITHIN));
        }
        if reaped {
            for reader in self.readers.drain(..) {
                assert!(reader.join().is_ok() || panicking, "a pipe reader exits");
            }
            if let Some(waiter) = self.waiter.take() {
                assert!(waiter.join().is_ok() || panicking, "the child waiter exits");
            }
        } else if !panicking {
            panic!("fiber mcp serve process group {} did not exit", self.group);
        }
    }
}

fn read_lines<R: Read + Send + 'static>(reader: R) -> (Receiver<Line>, JoinHandle<()>) {
    let (sender, receiver) = mpsc::channel();
    let thread = thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => {
                    let _receiver_gone = sender.send(Line::Eof).is_err();
                    return;
                }
                Ok(_) => {
                    let line = line.trim_end_matches(['\r', '\n']);
                    if sender.send(Line::Text(line.to_owned())).is_err() {
                        return;
                    }
                }
                Err(error) => {
                    let _receiver_gone = sender.send(Line::Error(error.to_string())).is_err();
                    return;
                }
            }
        }
    });
    (receiver, thread)
}

fn next_event(receiver: &Receiver<Line>, what: &str) -> Line {
    Deadline::after(fakes::MUST_SUCCEED_WITHIN).recv_or_fail(receiver, what)
}

fn next_line(receiver: &Receiver<Line>, what: &str) -> String {
    match next_event(receiver, what) {
        Line::Text(line) => line,
        Line::Eof => panic!("stdout closed before {what}"),
        Line::Error(error) => panic!("reading {what}: {error}"),
    }
}

fn assert_no_tools(delegate: Option<&str>, parent: Option<&str>, diagnostic: Option<&str>) {
    let temp = TempDir::new("mcp-serve");
    let home = temp.path().join("fiber");
    fs::create_dir_all(&home).unwrap();
    let mut server = StdioServer::start(&home, delegate, parent);
    let diagnostic_line = diagnostic.map(|name| {
        let line = server.stderr_line();
        assert!(line.contains(name));
        line
    });
    server.initialize();
    assert_eq!(server.tools()["result"]["tools"], json!([]));
    let stderr = server.finish();
    match diagnostic_line {
        Some(line) => assert_eq!(stderr, [line], "one diagnostic names the bad variable"),
        None => assert!(stderr.is_empty(), "no diagnostic is expected: {stderr:?}"),
    }
}

#[test]
fn no_delegate_or_empty_delegate_environment_lists_no_tools() {
    assert_no_tools(None, None, None);
    assert_no_tools(Some(""), Some(PARENT), None);
}

#[test]
fn malformed_or_incomplete_delegate_environment_lists_no_tools() {
    assert_no_tools(
        Some("not-a-session"),
        Some(PARENT),
        Some("FIBER_DELEGATE_ID"),
    );
    assert_no_tools(Some(DELEGATE), None, None);
    assert_no_tools(
        Some(DELEGATE),
        Some("not-a-session"),
        Some("FIBER_DELEGATE_PARENT"),
    );
}

#[test]
fn delegate_tools_use_the_environment_identity_and_exit_at_stdin_eof() {
    let temp = TempDir::new("mcp-serve");
    let home = temp.path().join("fiber");
    fs::create_dir_all(&home).unwrap();
    let mut server = StdioServer::start(&home, Some(DELEGATE), Some(PARENT));
    server.initialize();

    let listed = server.tools();
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["session_list", "session_message"]
    );
    assert_eq!(
        tools[1]["inputSchema"]["properties"]["from"],
        Value::Null,
        "the built-in schema has no sender argument"
    );

    let listed_sessions = server.call(3, "session_list", json!({}));
    assert_eq!(listed_sessions["result"]["isError"], false);
    assert_eq!(listed_sessions["result"]["content"][0]["text"], "[]");

    let target = TargetSocket::start(&home, TARGET);
    let called = server.call(
        4,
        "session_message",
        json!({"id": TARGET, "text": MESSAGE, "from": "s_ffffffffffffffff"}),
    );
    assert_eq!(called["result"]["isError"], false);
    assert_eq!(called["result"]["content"][0]["text"], "delivered");
    let message = target.message();
    assert_eq!(message["command"], "message");
    assert_eq!(message["args"]["from_session_id"], DELEGATE);
    assert_eq!(message["args"]["parent_session_id"], PARENT);
    assert_eq!(message["args"]["text"], MESSAGE);
    target.join();

    assert!(
        server.finish().is_empty(),
        "protocol responses stay on stdout"
    );
}

#[test]
fn a_closed_stdout_is_reported_and_exits_nonzero() {
    let temp = TempDir::new("mcp-serve-broken-stdout");
    let home = temp.path().join("fiber");
    fs::create_dir_all(&home).unwrap();
    let mut server = StdioServer::start_with_stdout(&home, Some(DELEGATE), Some(PARENT), false);
    server.send(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {"protocolVersion": "2025-06-18"}
    }));

    let (status, stderr) = server.finish_with_status();
    assert_eq!(status.code(), Some(1));
    assert!(
        stderr
            .iter()
            .any(|line| line.contains("could not write MCP response")),
        "the broken pipe is reported on stderr: {stderr:?}"
    );
}

struct TargetSocket {
    path: PathBuf,
    message: Receiver<Value>,
    server: Option<JoinHandle<()>>,
}

impl TargetSocket {
    fn start(home: &Path, id: &str) -> Self {
        let run = home.join("run");
        fs::create_dir_all(&run).unwrap();
        let id = id.to_owned();
        let path = run.join(&id);
        let listener = UnixListener::bind(&path).unwrap();
        let (sent, message) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(fakes::MUST_SUCCEED_WITHIN))
                .unwrap();
            stream
                .set_write_timeout(Some(fakes::MUST_SUCCEED_WITHIN))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut subscribe = String::new();
            reader.read_line(&mut subscribe).unwrap();
            let subscribe: Value = serde_json::from_str(&subscribe).unwrap();
            write_ack(
                &mut stream,
                &id,
                subscribe["id"].as_str().unwrap(),
                "subscribe",
            );

            let mut command = String::new();
            reader.read_line(&mut command).unwrap();
            let command: Value = serde_json::from_str(&command).unwrap();
            sent.send(command.clone()).unwrap();
            write_ack(&mut stream, &id, command["id"].as_str().unwrap(), "message");
        });
        Self {
            path,
            message,
            server: Some(server),
        }
    }

    fn message(&self) -> Value {
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&self.message, "the target session's message")
    }

    fn join(mut self) {
        self.server
            .take()
            .expect("the target socket thread is owned")
            .join()
            .expect("the target socket answers the message");
    }
}

impl Drop for TargetSocket {
    fn drop(&mut self) {
        let Some(server) = self.server.take() else {
            return;
        };
        if !server.is_finished()
            && let Ok(mut stream) = UnixStream::connect(&self.path)
        {
            let _sent_subscribe = writeln!(
                stream,
                r#"{{"id":"c_cleanup_sub","command":"subscribe","args":{{"level":"summary"}}}}"#
            )
            .is_ok();
            let _sent_message = writeln!(
                stream,
                r#"{{"id":"c_cleanup_message","command":"message","args":{{"from_session_id":"{DELEGATE}","parent_session_id":"{PARENT}","text":"cleanup"}}}}"#
            )
            .is_ok();
        }
        assert!(
            server.join().is_ok() || thread::panicking(),
            "the target socket thread exits during cleanup"
        );
    }
}

fn write_ack(stream: &mut UnixStream, session: &str, command_id: &str, command: &str) {
    writeln!(
        stream,
        "{}",
        json!({
            "kind": "command_accepted",
            "session_id": session,
            "ts": 1,
            "schema_version": contract::SCHEMA_VERSION,
            "payload": {"command_id": command_id, "command": command}
        })
    )
    .unwrap();
}
