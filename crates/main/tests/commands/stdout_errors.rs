//! Closed stdout handling for attach, session copy and list output.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use std::fs;
use std::io;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use crate::support::{self, DetachedHub, HubConnect, Setup, Socket, connect_detached_hub};
use fakes::{MUST_SUCCEED_WITHIN, ProviderServer, WHOLE_SUBSYSTEM_WITHIN};

use crate::hub_start;
use serde_json::{Value, json};

fn set_hub_port(setup: &Setup, port: u16) {
    let path = setup.home().join("config.json");
    let mut config: Value = fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(json!({}));
    let root = config.as_object_mut().unwrap();
    let hub = root.entry("hub").or_insert_with(|| json!({}));
    hub.as_object_mut()
        .unwrap()
        .insert("port".to_owned(), json!(port));
    support::write_json(&path, &config);
}

fn installed_hub(setup: &Setup) -> (Socket, Arc<Mutex<Option<DetachedHub>>>) {
    let port = hub_start::free_port();
    set_hub_port(setup, port);
    let hub = Arc::new(Mutex::new(None));
    let serve = setup.fiber(&["hub", "serve", "--installed"]);
    let (client, hello) = support::connect_hub_started(
        setup,
        &hub,
        HubConnect::<DetachedHub, _, _> {
            serve,
            wait: MUST_SUCCEED_WITHIN,
            bound: setup.deadline.within(WHOLE_SUBSYSTEM_WITHIN),
            name: "installed hub",
            stretched: true,
            start: DetachedHub::spawn_command,
            report: |_: &Setup, hub: &Mutex<Option<DetachedHub>>| {
                hub.lock().unwrap().as_ref().map_or_else(
                    || "was not started".to_owned(),
                    |hub| format!("group {}", hub.group),
                )
            },
            marker: std::marker::PhantomData,
        },
    );
    assert_eq!(hello.get("kind").and_then(Value::as_str), Some("hub_hello"));
    (client, hub)
}

fn run_with_hub(args: &[&str], stdout: Stdio) -> std::process::Output {
    let setup = Setup::new();
    let (client, hub) = installed_hub(&setup);
    let mut command = setup.fiber(args);
    command.stdout(stdout);
    let output = support::run_to_exit(setup.deadline, "command with redirected stdout", command);
    drop(client);
    support::stop_detached(&hub);
    output
}

fn ask_with_stdout(stdout: Stdio) -> std::process::Output {
    let setup = Setup::new();
    let server = ProviderServer::start([support::hello()]).unwrap();
    setup.provider(&server);
    let hub = Arc::new(Mutex::new(None::<DetachedHub>));
    let (client, _) = connect_detached_hub(&setup, &hub);
    let mut command = setup.fiber(&["ask", "say hello"]);
    command.stdout(stdout);
    let output = support::run_to_exit(setup.deadline, "ask with redirected stdout", command);
    drop(client);
    support::stop_detached(&hub);
    output
}

fn live_attach_with_stdout(stdout: Stdio) -> std::process::Output {
    let setup = Setup::new();
    let server = ProviderServer::start([support::hello()]).unwrap();
    setup.provider(&server);
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "session": {"idle_exit_ms": 3600000}}),
    );
    let (hub_client, hub) = installed_hub(&setup);

    let id = "s_0123456789abcdef";
    let workspace = setup.workspace();
    let holder_command = setup.fiber(&[
        "session",
        "--id",
        id,
        "--workspace",
        workspace.to_str().unwrap(),
    ]);
    let stdout_path = setup.root.path().join("holder.stdout");
    let pid_path = setup.root.path().join("holder.pid");
    let status_path = setup.root.path().join("holder.status");
    let script = format!(
        "\"$@\" > {} 2>/dev/null &\npid=$!\nprintf '%s\\n' \"$pid\" > {}\nwait \"$pid\"\nstatus=$?\nprintf '%s\\n' \"$status\" > {}\n",
        fakes::shell_quote(&stdout_path),
        fakes::shell_quote(&pid_path),
        fakes::shell_quote(&status_path),
    );
    let mut detached_command = Command::new("/bin/sh");
    detached_command
        .arg("-c")
        .arg(script)
        .arg("detached-session")
        .arg(holder_command.get_program())
        .args(holder_command.get_args());
    if let Some(dir) = holder_command.get_current_dir() {
        detached_command.current_dir(dir);
    }
    for (key, value) in holder_command.get_envs() {
        if let Some(value) = value {
            detached_command.env(key, value);
        } else {
            detached_command.env_remove(key);
        }
    }
    let holder = Arc::new(Mutex::new(Some(DetachedHub::spawn_command(
        setup.deadline,
        &mut detached_command,
    ))));
    let (group, _) = {
        let guard = holder.lock().unwrap();
        let holder = guard.as_ref().expect("the detached session holder started");
        (holder.group, holder.hub_pid)
    };

    let stdout_ready = stdout_path.clone();
    fakes::wait_until(
        "the session's first stdout line",
        setup.deadline,
        move || {
            fs::read_to_string(&stdout_ready)
                .ok()
                .is_some_and(|text| text.lines().next().is_some())
        },
    );
    let ready = fs::read_to_string(&stdout_path)
        .unwrap()
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    assert!(!ready.is_empty(), "the session emitted its startup line");
    drop(support::Socket::connect(
        setup.deadline,
        &setup.session_socket(id),
    ));

    let mut command = setup.fiber(&["ask", "--resume", id, "hello"]);
    command.current_dir(&workspace);
    command.stdout(stdout);
    let output = support::run_to_exit(setup.deadline, "attach to a live session", command);

    let holder_pid = fs::read_to_string(&pid_path)
        .unwrap()
        .trim()
        .parse::<u32>()
        .unwrap();
    fakes::kill_pid(holder_pid, "TERM").unwrap();
    let status_ready = status_path.clone();
    fakes::wait_until("the live session to exit", setup.deadline, move || {
        status_ready.is_file()
    });
    let status = fs::read_to_string(&status_path)
        .unwrap()
        .trim()
        .parse::<i32>()
        .unwrap();
    assert_eq!(status, 143);
    assert!(fakes::group_empties(
        group,
        fakes::Deadline::after(MUST_SUCCEED_WITHIN)
    ));
    support::stop_detached(&holder);
    drop(hub_client);
    support::stop_detached(&hub);
    output
}

fn closed_stdout(args: &[&str]) -> std::process::Output {
    let (reader, writer) = io::pipe().unwrap();
    drop(reader);
    run_with_hub(args, Stdio::from(writer))
}

#[test]
fn attach_closed_stdout_exits_quietly() {
    let (reader, writer) = io::pipe().unwrap();
    drop(reader);
    let output = live_attach_with_stdout(Stdio::from(writer));
    assert_eq!(
        output.status.code(),
        Some(0),
        "attach with closed stdout should exit quietly, got {:?} stderr: {:?}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "{:?}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn session_copy_closed_stdout_exits_quietly() {
    let (reader, writer) = io::pipe().unwrap();
    drop(reader);
    let output = ask_with_stdout(Stdio::from(writer));
    assert_eq!(
        output.status.code(),
        Some(0),
        "session copy with closed stdout should exit quietly, got {:?} stderr: {:?}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "{:?}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn attach_full_stdout_is_reported_once() {
    let full = fs::File::options().write(true).open("/dev/full").unwrap();
    let output = live_attach_with_stdout(Stdio::from(full));
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        "fiber: stdout could not be written: No space left on device (os error 28)"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn session_copy_full_stdout_is_reported_once() {
    let full = fs::File::options().write(true).open("/dev/full").unwrap();
    let output = ask_with_stdout(Stdio::from(full));
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        "fiber: stdout could not be written: No space left on device (os error 28)"
    );
}

#[test]
fn sessions_closed_stdout_exits_quietly() {
    let output = closed_stdout(&["sessions"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(
        output.stderr.is_empty(),
        "{:?}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn hub_token_list_closed_stdout_exits_quietly() {
    let output = closed_stdout(&["hub", "token", "list"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(
        output.stderr.is_empty(),
        "{:?}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn doctor_closed_stdout_exits_quietly() {
    let setup = Setup::new();
    let (reader, writer) = io::pipe().unwrap();
    drop(reader);
    let mut command = setup.fiber(&["doctor"]);
    command.stdout(Stdio::from(writer));
    let output = support::run_to_exit(setup.deadline, "doctor with closed stdout", command);
    assert_eq!(output.status.code(), Some(0));
    assert!(
        output.stderr.is_empty(),
        "{:?}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn full_stdout_remains_an_error() {
    let full = fs::File::options().write(true).open("/dev/full").unwrap();
    let output = run_with_hub(&["sessions"], Stdio::from(full));
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        "fiber: standard output: No space left on device (os error 28)"
    );
}
