//! Bare `fiber --hub` and `fiber resume --hub` against a listed hub on
//! another machine (`docs/invocation.md`, "Two doors"): through the built
//! binary, a paired client with its own git repository and its own model
//! opens the hub's home, resumes its sessions, and never starts a hub of
//! its own (`docs/testing.md`, "Screens").
//!
//! The picker's overlay keeps long paths cut on the right at its
//! preferred width, so a temporary workspace never shows in full there:
//! the cases assert the recents row's presence, the feed behind it, and
//! the session log's exact workspace instead.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::hub_start::EndsWithChild;
use crate::support;

use contract::HubEventKind;

use contract::clock::Clock;
use fakes::{ProviderServer, Response};
use serde_json::{Value, json};
use std::fs;
use std::net::TcpListener;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output};
use std::time::Duration;
use support::pty::{Grid, KITTY_PUSH, Run};
use support::*;

/// Whether any grid row holds `needle`.
fn shows(screen: &Grid, needle: &str) -> bool {
    screen.rows.iter().any(|row| row.contains(needle))
}

fn run(setup: &Setup, args: &[&str]) -> Output {
    run_to_exit(setup.deadline, "the hub list command", setup.fiber(args))
}

fn succeeds(output: &Output) {
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn add(setup: &Setup, name: &str, address: &str, code: &str, default: bool) -> Output {
    let input = setup.root.path().join("pairing-input");
    fs::write(&input, format!("{code}\n")).unwrap();
    let mut args = vec!["hub", "add", name, address];
    if default {
        args.push("--default");
    }
    let mut command = setup.fiber(&args);
    command.stdin(fs::File::open(input).unwrap());
    run_to_exit(
        setup.deadline,
        "hub add with a pairing code on stdin",
        command,
    )
}

/// Installs a provider `fake` with model `m` at the fake server on the
/// hub machine, makes `fake/m` its configured model, and serves the hub
/// on `port`, idling the hub out a second after its last client leaves.
/// The model declares `cost` as its prices, when given.
fn provider_with_port(setup: &Setup, server: &ProviderServer, port: u16, cost: Option<Value>) {
    let source = setup.root.path().join("src");
    write_json(
        &source.join("extension.json"),
        &json!({"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1, "providers": {"fake": [format!("{}/v1", server.url())]}}),
    );
    let mut model = json!({"id": "m", "protocol": "openai-responses",
        "base_url": format!("{}/v1", server.url()), "context_window": 100000});
    if let Some(cost) = cost {
        model["cost"] = cost;
    }
    write_json(
        &source.join("providers/fake.json"),
        &json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_FAKE_KEY"},
            "models": [model]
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
    serve_on(setup, port);
}

/// Configures the hub machine's model and serves its hub on `port`.
fn serve_on(setup: &Setup, port: u16) {
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "hub": {"port": port, "idle_exit_ms": 1000}}),
    );
}

/// A port nothing holds right now: bound on port 0, read, released.
fn free_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.local_addr().unwrap().port()
}

/// Every `events.jsonl` under `home`'s projects: the logs of the sessions
/// the hub machine started.
fn session_logs(home: &Path) -> Vec<PathBuf> {
    let mut logs = Vec::new();
    let projects = fs::read_dir(home.join("projects")).unwrap();
    for project in projects.flatten() {
        let sessions = project.path().join("sessions");
        if !sessions.is_dir() {
            continue;
        }
        for session in fs::read_dir(&sessions).unwrap().flatten() {
            let log = session.path().join("events.jsonl");
            if log.is_file() {
                logs.push(log);
            }
        }
    }
    logs
}

/// The `session_started` line's workspace: the journey starts exactly one
/// session on the hub, and its log names the workspace it runs in.
fn started_workspace(home: &Path) -> String {
    let logs = session_logs(home);
    assert_eq!(logs.len(), 1, "the hub started exactly one session");
    let workspace = fs::read_to_string(&logs[0])
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|line| line["kind"] == "session_started")
        .expect("session_started is logged");
    workspace["payload"]["workspace"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The ids `fiber sessions --hub <name> --json` lists on the client: the
/// hub's live and exited sessions, proving what a start did or did not
/// add.
fn sessions_ids(setup: &Setup, hub: &str) -> Vec<String> {
    let output = run(setup, &["sessions", "--hub", hub, "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| {
            serde_json::from_str::<Value>(line).unwrap()["id"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

/// Hub start attempts `world_with` makes, each on a port from `ports`.
const PORT_ATTEMPTS: usize = 5;
/// How long one connect waits before the hub's exit is looked at again.
const HELLO_SLICE: Duration = Duration::from_secs(2);
/// What a hello wait leaves of the deadline for its report and cleanup.
const REPORT_MARGIN: Duration = Duration::from_millis(250);
/// The `hub.log` lines a failure report shows.
const LOG_TAIL: usize = 20;

/// Whether `log` holds the hub's failure to bind `port`: the line its start
/// error writes before the hub exits (`127.0.0.1:<port>: <why>`).
fn port_taken(log: &str, port: u16) -> bool {
    log.contains(&format!("127.0.0.1:{port}: "))
}

/// What a hub that did not say hello left behind: its exit `status`
/// (`None` for a hub still running) and the tail of `hub.log`.
fn report(setup: &Setup, status: Option<ExitStatus>) -> String {
    let log = setup.hub_log();
    let lines: Vec<&str> = log.lines().collect();
    let tail = lines[lines.len().saturating_sub(LOG_TAIL)..].join("\n");
    let state = match status {
        Some(status) => format!("exited ({status})"),
        None => "was still running".to_owned(),
    };
    format!("{state}; hub.log tail (last {LOG_TAIL} lines):\n{tail}")
}

/// Stops waiting on `process`: snapshots its status, reaps it (killing a
/// hub still running), and panics with `why` and the report.
fn give_up(setup: &Setup, mut process: HubProc, why: &str) -> ! {
    let status = process
        .child
        .as_mut()
        .expect("the hub child is still owned")
        .try_wait()
        .unwrap();
    match status {
        Some(_) => drop(process.wait()),
        None => drop(process.kill_and_wait()),
    }
    panic!("{why}: the hub {}", report(setup, status));
}

/// Waits for the hub's `hub_hello` in slices of [`HELLO_SLICE`], looking at
/// the hub's exit between them. `Ok` is the hello and the live hub; `Err`
/// is the status of a hub that exited, already reaped. The deadline is the
/// test's own, never renewed: a slice ends [`REPORT_MARGIN`] before it, so
/// the report and the cleanup run first.
fn await_hello(
    setup: &Setup,
    mut process: HubProc,
) -> Result<(doors::hub::Hub, HubProc), ExitStatus> {
    loop {
        let left = setup.deadline.left();
        if left <= REPORT_MARGIN {
            give_up(setup, process, "waited for the installed hub's hello");
        }
        let until = SystemClock.now() + left.saturating_sub(REPORT_MARGIN).min(HELLO_SLICE);
        let home = setup.home();
        // The slice ends as soon as the hub has exited.
        let clock = EndsWithChild(process.child.as_ref().map(std::process::Child::id));
        let slice = bounded(setup.deadline, "the installed hub's hello", move || {
            doors::hub::connect_until(&home, &mut || Ok(()), &clock, until, &mut || {})
        });
        let error = match slice {
            Ok(hub) => return Ok((hub, process)),
            Err(error) => error,
        };
        if process
            .child
            .as_mut()
            .expect("the hub child is still owned")
            .try_wait()
            .unwrap()
            .is_some()
        {
            return Err(process.wait());
        }
        // Only a slice's own end loops; any other error would repeat at once.
        if !matches!(
            error.kind(),
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::UnexpectedEof
        ) {
            give_up(
                setup,
                process,
                &format!("the installed hub's hello failed with {error}"),
            );
        }
    }
}

/// The paired world the cases share: `a` serves its hub on a free port,
/// `b` is paired with it, holds its own git repository with its own
/// file, and configures its own model. The hub connection is held so the
/// hub never idles out mid-case.
struct World {
    a: Setup,
    b: Setup,
    process: HubProc,
    hub: doors::hub::Hub,
    #[allow(dead_code, reason = "held only for its drop")]
    server: ProviderServer,
    port: u16,
}

fn world(default: bool) -> World {
    world_with(default, &mut free_port)
}

/// [`world`], with the hub's port drawn from `ports`.
fn world_with(default: bool, ports: &mut dyn FnMut() -> u16) -> World {
    world_replying(default, ports, vec![support::hello()])
}

/// [`world_with`], with the hub's model answering `replies` in order.
fn world_replying(default: bool, ports: &mut dyn FnMut() -> u16, replies: Vec<Response>) -> World {
    let server = ProviderServer::start(replies).unwrap();
    world_serving(default, ports, server, None)
}

/// [`world_with`], with the hub's model answered by `server` at `cost`.
fn world_serving(
    default: bool,
    ports: &mut dyn FnMut() -> u16,
    server: ProviderServer,
    cost: Option<Value>,
) -> World {
    let a = Setup::new();
    let b = Setup::new();
    // The listed hub must ignore the client's repository scope, so the
    // client launches from its own git repository with its own file.
    let mut git = std::process::Command::new("git");
    git.args(["init", "-q"])
        .arg(b.workspace())
        .env_clear()
        .envs(fakes::child_env())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", b.root.path())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0);
    succeeds(&run_to_exit(b.deadline, "the client's git repository", git));
    fs::write(b.workspace().join("blocal"), "client only").unwrap();
    // The client configures its own model and keys: the remote home must
    // show the hub's, never these.
    write_json(
        &b.home().join("config.json"),
        &json!({"model": "client/other", "tui": {"hover": false}}),
    );
    // The hub machine holds a file that exists only in its workspace, and
    // one recent row naming that workspace. The hub lists a recent row
    // only while its session directory stands, so the seed keeps the
    // exited session's directory. The hub's `@` search answers tracked
    // files, so the workspace is a git repository with the file added.
    fs::write(a.workspace().join("only-on-a.txt"), "hub only").unwrap();
    let mut git = std::process::Command::new("git");
    git.args(["init", "-q"])
        .arg(a.workspace())
        .env_clear()
        .envs(fakes::child_env())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", a.root.path())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0);
    succeeds(&run_to_exit(a.deadline, "the hub's git repository", git));
    let mut git = std::process::Command::new("git");
    git.args([
        "-C",
        &a.workspace().display().to_string(),
        "add",
        "only-on-a.txt",
    ])
    .env_clear()
    .envs(fakes::child_env())
    .env("PATH", std::env::var_os("PATH").unwrap_or_default())
    .env("HOME", a.root.path())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped())
    .process_group(0);
    succeeds(&run_to_exit(a.deadline, "the hub's tracked file", git));
    let workspace = a.workspace();
    let project = log::project_key(&worktree::project(&workspace));
    let row = json!({"session_id":"s_remote", "ts":1, "project":project.clone(), "workspace":workspace.display().to_string(), "name":"remote session", "how":"exited"});
    let session_dir = a
        .home()
        .join("projects")
        .join(project)
        .join("sessions/s_remote");
    fs::create_dir_all(&session_dir).unwrap();
    fs::write(a.home().join("recent.jsonl"), format!("{row}\n")).unwrap();
    let mut port = ports();
    provider_with_port(&a, &server, port, cost);
    // The hub machine already imported: the first-run offer reads the
    // hub's receipts, and these cases cover the picker and resume
    // flows with the offer down, never the offer itself.
    for receipt in ["import-claude-code.json", "import-codex.json"] {
        write_json(
            &a.home().join(receipt),
            &json!({"source": receipt, "imported_at": 1}),
        );
    }
    // `~/` on the hub expands against the inherited `HOME`, which the
    // harness otherwise points at the setup root: point it at the hub's
    // home, as production has it, so the picker browses the hub's home.
    // A port another process took between the pick and the hub's bind
    // fails that hub at once: the next attempt serves on a fresh port.
    let mut attempt = 1;
    let (hub, process) = loop {
        if attempt > 1 {
            port = ports();
            serve_on(&a, port);
        }
        let logged = a.hub_log().len();
        let mut serve = a.fiber(&["hub", "serve", "--installed"]);
        serve.env("HOME", a.home());
        let process = HubProc::spawn_command(a.deadline, &mut serve);
        match await_hello(&a, process) {
            Ok(hello) => break hello,
            Err(status) => {
                let log = a.hub_log();
                let added = log.get(logged..).unwrap_or_default();
                if attempt < PORT_ATTEMPTS && port_taken(added, port) {
                    attempt += 1;
                    continue;
                }
                panic!(
                    "the installed hub's hello on 127.0.0.1:{port}, attempt {attempt} of {PORT_ATTEMPTS}: the hub {}",
                    report(&a, Some(status))
                );
            }
        }
    };
    assert_eq!(hub.1.kind(), HubEventKind::HubHello);
    let address = format!("ws://127.0.0.1:{port}");
    let code = run(&a, &["hub", "pair", "laptop"]);
    succeeds(&code);
    let code = String::from_utf8(code.stdout).unwrap();
    succeeds(&add(&b, "box", &address, code.trim(), default));
    World {
        a,
        b,
        process,
        hub,
        server,
        port,
    }
}

/// Reaps a world whose cases started sessions: the sessions die first,
/// then the held hub connection drops and the hub exits on `TERM`.
fn reap(world: World, workspace: &str, guard: SessionGuard) {
    let step = guard.deadline.left() / 2;
    fakes::kill_matching(workspace, step).unwrap();
    guard.wait_gone();
    drop(world.hub);
    world.process.kill("TERM");
    assert_eq!(world.process.wait().code(), Some(143));
}

/// Reaps a world whose cases started nothing: the held hub connection
/// drops and the hub exits on `TERM`.
fn reap_idle(world: World) {
    drop(world.hub);
    world.process.kill("TERM");
    assert_eq!(world.process.wait().code(), Some(143));
}

/// Spawns bare `fiber` with `args` on the client's terminal.
fn client(world: &World, args: &[&str]) -> Run {
    Run::spawn(
        &world.b,
        120,
        32,
        args,
        &[("FIBER_TEST_FAKE_KEY", "sk-test")],
    )
}

/// Quits a terminal with no live session, as `terminal.rs` does: no
/// resume line follows, so the restored primary screen is the
/// assertion. Returns what the run drained, for the notice cases.
fn quit_idle(run: Run) -> support::pty::Exited {
    let mut run = run;
    let __pty_mark_1 = run.write(b"\x03\x03");
    run.wait_screen(__pty_mark_1, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
    finished
}

/// The recents section and the workspace row under it: the picker shows
/// the hub's recent workspace, while the row's cut path cannot name it
/// in full.
fn recents_row(screen: &Grid) -> bool {
    let Some(at) = screen
        .rows
        .iter()
        .position(|row| row.contains("── recents ──"))
    else {
        return false;
    };
    screen
        .rows
        .get(at + 1)
        .is_some_and(|row| row.contains('/') && !row.contains("──"))
}

#[test]
fn bare_fiber_on_a_listed_hub_opens_the_hubs_home() {
    let world = world(true);
    // Bare `fiber --hub box` opens the hub's home on the client's
    // terminal: the picker lists the hub's home and its recent
    // workspace, never the client's launch directory, with no workspace
    // chosen, the hub's model on the chip, and a footer that offers no
    // Esc.
    let mut run = client(&world, &["--hub", "box"]);
    let __pty_mark_2 = run.ready();
    // The loop pushes kitty's flags only after it processes the
    // harness's reply, so the Esc below goes out kitty-encoded and never
    // reads as Alt with the keystrokes after it.
    run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    let picker = run.wait_screen(__pty_mark_2, "the hub home picker", |screen| {
        shows(screen, "Workspaces")
            && shows(screen, "› ~/")
            && shows(screen, "projects")
            && shows(screen, "── recents ──")
            && recents_row(screen)
            && shows(screen, "remote session")
            && shows(screen, "[no workspace]")
            && shows(screen, "[fake/m]")
            && shows(screen, "↑↓ move · Enter open")
    });
    assert!(
        !shows(&picker, "blocal"),
        "the picker lists the hub's home, not the client's launch directory"
    );
    assert!(
        !picker
            .rows
            .iter()
            .any(|row| row.contains(&world.b.workspace().display().to_string())),
        "the client's workspace path never shows on the remote home"
    );
    assert!(
        !shows(&picker, "new worktree"),
        "the remote home ignores the client's repository"
    );
    assert!(
        !shows(&picker, "client/other"),
        "the chip shows the hub's model, never the client's"
    );
    assert!(
        picker
            .rows
            .iter()
            .filter(|row| row.contains("Enter open"))
            .all(|row| !row.contains("Esc")),
        "the remote picker footer offers no Esc"
    );
    // Esc cannot close the picker with no workspace chosen: the prompt
    // typed next still lands in the picker's typed row.
    let __pty_mark_4 = run.write(b"\x1b[27u");
    let __pty_mark_5 = run.write(b"say hi");
    run.wait_screen(
        __pty_mark_5,
        "the typed prompt in the still-open picker",
        |screen| shows(screen, "› ~/say hi") && shows(screen, "Workspaces"),
    );
    // Enter on the typed non-directory resolves to nothing: the picker
    // stays open with its missing row, and the hub starts no session.
    let __pty_mark_6 = run.write(b"\r");
    run.wait_screen(__pty_mark_6, "the missing directory row", |screen| {
        shows(screen, "no such directory") && shows(screen, "Workspaces")
    });
    assert_eq!(
        sessions_ids(&world.b, "box"),
        ["s_remote"],
        "Enter on a typed non-directory starts nothing on the hub"
    );
    // Choosing the recent row, typing a prompt, then Enter starts the
    // session on the hub in that workspace: emptying the typed row
    // returns to the recents alone, and Enter chooses the first one.
    let __pty_mark_7 = run.write(&[0x7f; 64]);
    let __pty_mark_8 = run.write(b"\r");
    run.wait_screen(__pty_mark_8, "the chosen hub workspace", |screen| {
        shows(screen, "[w]") && !shows(screen, "Workspaces")
    });
    let ws = world.a.workspace().display().to_string();
    let guard = support::SessionGuard::arm(world.a.deadline, &world.a.home(), &ws);
    let __pty_mark_9 = run.write(b"say hi\r");
    run.wait_screen(__pty_mark_9, "the reply", |screen| shows(screen, "Hello."));
    let __pty_mark_10 = run.turn_finished(__pty_mark_9);
    // The hub's run directory gains the session's socket.
    let sockets: Vec<String> = fs::read_dir(world.a.home().join("run"))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "hub")
        .collect();
    assert_eq!(sockets.len(), 1, "the hub started one session");
    // In that session `@` shows the file that exists only on the hub,
    // never the client's own.
    let __pty_mark_11 = run.write(b"@only");
    run.wait_screen(__pty_mark_11, "the hub-only file", |screen| {
        shows(screen, "only-on-a.txt") && !shows(screen, "blocal")
    });
    let __pty_mark_12 = run.write(&[0x7f; 6]);
    // `/settings` splits the two owners: the client's own `tui.*` keys
    // read the client's config (hover is off there, on by default on the
    // hub), and every other key reads the hub machine's, never the
    // client's.
    let __pty_mark_13 = run.write(b"/settings\r");
    run.wait_screen(__pty_mark_13, "the client's appearance", |screen| {
        shows(screen, "Settings")
            && shows(screen, "Hover")
            && screen
                .rows
                .iter()
                .any(|row| row.contains("Hover") && row.contains("[ ] Off"))
    });
    let __pty_mark_14 = run.write(b"\x1b[B");
    run.wait_screen(__pty_mark_14, "the non-numeric Appearance row", |screen| {
        screen
            .rows
            .iter()
            .any(|row| row.contains("› Inline images"))
    });
    let __pty_mark_15 = run.write(b"\x1b[C");
    run.wait_screen(__pty_mark_15, "the focused Notifications row", |screen| {
        screen.rows.iter().any(|row| row.contains("› Quota notice"))
    });
    let __pty_mark_16 = run.write(b"\x1b[B");
    run.wait_screen(
        __pty_mark_16,
        "the non-numeric Notifications row",
        |screen| screen.rows.iter().any(|row| row.contains("› Bell")),
    );
    let __pty_mark_17 = run.write(b"\x1b[C");
    run.wait_screen(__pty_mark_17, "the hub settings", |screen| {
        screen
            .rows
            .iter()
            .any(|row| row.contains("Default model") && row.contains("fake/m ›"))
            && !shows(screen, "client/other")
    });
    let __pty_mark_18 = run.write(b"\x1b[27u");
    run.wait_screen(__pty_mark_18, "the closed settings", |screen| {
        !shows(screen, "Settings")
    });
    // Quitting is taken in any state; the restored grid above proves the
    // terminal drew before the quit goes out, and one resume line per
    // live session is on it, naming the hub.
    let __pty_mark_19 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_19,
        "the primary screen with the resume line",
        |grid| {
            !grid.alternate_screen
                && !grid.hide_cursor
                && grid
                    .contents
                    .contains(&format!("fiber resume {id} --hub box", id = sockets[0]))
        },
    );
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
    assert!(
        !String::from_utf8_lossy(&finished.terminal).contains("ignored `hub.default`"),
        "no ignored-key notice without a repository key"
    );
    assert!(
        !world.b.hub_socket().exists(),
        "no hub starts on the client"
    );
    // The `start` command's workspace is the chosen hub workspace, on the
    // hub's machine.
    let logged = fs::canonicalize(started_workspace(&world.a.home())).unwrap();
    assert_eq!(logged, fs::canonicalize(world.a.workspace()).unwrap());
    reap(world, &ws, guard);
}

/// Opens a session on the hub through the client's terminal and leaves
/// the client, returning the live session's id: the start of the resume
/// journey, which quits and reopens it.
fn start_on_hub(world: &World) -> (String, SessionGuard) {
    let mut run = client(world, &["--hub", "box"]);
    let __pty_mark_20 = run.ready();
    run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    run.wait_screen(__pty_mark_20, "the hub home picker", |screen| {
        shows(screen, "Workspaces")
            && shows(screen, "› ~/")
            && shows(screen, "── recents ──")
            && recents_row(screen)
            && shows(screen, "remote session")
    });
    let __pty_mark_22 = run.write(&[0x7f; 64]);
    let __pty_mark_23 = run.write(b"\r");
    run.wait_screen(__pty_mark_23, "the chosen hub workspace", |screen| {
        shows(screen, "[w]") && !shows(screen, "Workspaces")
    });
    let ws = world.a.workspace().display().to_string();
    let guard = support::SessionGuard::arm(world.a.deadline, &world.a.home(), &ws);
    let __pty_mark_24 = run.write(b"say hi\r");
    run.wait_screen(__pty_mark_24, "the reply", |screen| shows(screen, "Hello."));
    let __pty_mark_25 = run.turn_finished(__pty_mark_24);
    let sockets: Vec<String> = fs::read_dir(world.a.home().join("run"))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "hub")
        .collect();
    assert_eq!(sockets.len(), 1, "the hub started one session");
    let id = sockets[0].clone();
    let __pty_mark_26 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_26,
        "the primary screen with the resume line",
        |grid| {
            !grid.alternate_screen
                && !grid.hide_cursor
                && grid
                    .contents
                    .contains(&format!("fiber resume {id} --hub box"))
        },
    );
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
    (id, guard)
}

#[test]
fn resume_on_a_listed_hub_reopens_the_session() {
    let world = world(true);
    let (id, guard) = start_on_hub(&world);
    let ws = world.a.workspace().display().to_string();
    let prefix = id.get(..8).unwrap_or(&id).to_owned();
    // `fiber resume --hub box <prefix>` reopens that session: its reply
    // is on screen.
    let mut run = client(&world, &["resume", "--hub", "box", &prefix]);
    let __pty_mark_27 = run.ready();
    run.wait_screen(__pty_mark_27, "the resumed session", |screen| {
        screen.alternate_screen && shows(screen, "Hello.")
    });
    let __pty_mark_28 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_28,
        "the primary screen with the resume line",
        |grid| {
            !grid.alternate_screen
                && !grid.hide_cursor
                && grid
                    .contents
                    .contains(&format!("fiber resume {id} --hub box"))
        },
    );
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
    // A prefix matching nothing exits 1 with the not-found sentence and
    // starts no terminal: the bytes hold no alternate-screen switch.
    let run = client(&world, &["resume", "--hub", "box", "zzz-nope"]);
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(1));
    let terminal = String::from_utf8_lossy(&finished.terminal).into_owned();
    assert!(
        terminal.contains("no session matches \"zzz-nope\" on hub `box`"),
        "{terminal}"
    );
    assert!(
        !terminal.contains("1049h"),
        "a failed resolve starts no terminal"
    );
    // `fiber resume --hub box` with no id shows the session in the list.
    let mut run = client(&world, &["resume", "--hub", "box"]);
    let __pty_mark_29 = run.ready();
    run.wait_screen(__pty_mark_29, "the hub session list", |screen| {
        shows(screen, &id)
    });
    let __pty_mark_30 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_30,
        "the primary screen with the resume line",
        |grid| {
            !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
        },
    );
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
    assert!(
        !world.b.hub_socket().exists(),
        "no hub starts on the client"
    );
    reap(world, &ws, guard);
}

/// Stops the hub machine's hub and serves a new one on the same port, the
/// address the client's hub list holds.
fn restart_hub(world: World) -> World {
    let World {
        a,
        b,
        process,
        hub,
        server,
        port,
    } = world;
    drop(hub);
    process.kill("TERM");
    assert_eq!(process.wait().code(), Some(143));
    let mut serve = a.fiber(&["hub", "serve", "--installed"]);
    serve.env("HOME", a.home());
    let process = HubProc::spawn_command(a.deadline, &mut serve);
    let (hub, process) = match await_hello(&a, process) {
        Ok(hello) => hello,
        Err(status) => panic!("the restarted hub {}", report(&a, Some(status))),
    };
    World {
        a,
        b,
        process,
        hub,
        server,
        port,
    }
}

/// A device paired before the hub restarts connects to the new hub with
/// the token it holds, sends a prompt and reads the model's answer.
#[test]
fn a_paired_device_gets_an_answer_after_the_hub_restarts() {
    let world = restart_hub(world(true));
    let (_, guard) = start_on_hub(&world);
    let ws = world.a.workspace().display().to_string();
    reap(world, &ws, guard);
}

/// The edit asked for from another device lands in the hub's workspace
/// file and changes only the asked text; the client's file of the same
/// name is left alone (`docs/tools.md`, "edit").
#[test]
fn an_edit_from_another_device_changes_only_the_asked_text_on_the_hub() {
    let edit = stream(&[function_call(
        "e1",
        "edit",
        &json!({"path": "notes.txt", "edits": [{"old_text": "bravo", "new_text": "BRAVO"}]}),
    )]);
    let world = world_replying(true, &mut free_port, vec![edit, support::hello()]);
    let before = "alpha\nbravo\ncharlie\n";
    fs::write(world.a.workspace().join("notes.txt"), before).unwrap();
    fs::write(world.b.workspace().join("notes.txt"), before).unwrap();
    let (_, guard) = start_on_hub(&world);
    let ws = world.a.workspace().display().to_string();
    assert_eq!(
        fs::read_to_string(world.a.workspace().join("notes.txt")).unwrap(),
        "alpha\nBRAVO\ncharlie\n"
    );
    assert_eq!(
        fs::read_to_string(world.b.workspace().join("notes.txt")).unwrap(),
        before
    );
    reap(world, &ws, guard);
}

#[test]
fn unknown_hub_and_run_layer_default() {
    let world = world(true);
    // An unknown hub is a usage error before any terminal starts, and
    // starts no hub on the client.
    let pty = client(&world, &["--hub", "nope"]);
    let finished = pty.wait();
    assert_eq!(finished.status.code(), Some(2));
    let terminal = String::from_utf8_lossy(&finished.terminal).into_owned();
    assert!(terminal.contains("No hub named `nope`"), "{terminal}");
    assert!(
        !world.b.hub_socket().exists(),
        "no hub starts on the client"
    );
    // `-c hub.default=box` opens the same remote home with no global
    // default set: a second client pairs without one.
    let c = Setup::new();
    let code = run(&world.a, &["hub", "pair", "phone"]);
    succeeds(&code);
    let code = String::from_utf8(code.stdout).unwrap();
    let address = format!("ws://127.0.0.1:{port}", port = world.port);
    succeeds(&add(&c, "box", &address, code.trim(), false));
    let mut run = Run::spawn(
        &c,
        120,
        32,
        &["-c", "hub.default=box"],
        &[("FIBER_TEST_FAKE_KEY", "sk-test")],
    );
    let __pty_mark_31 = run.ready();
    run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    run.wait_screen(__pty_mark_31, "the hub home picker", |screen| {
        shows(screen, "Workspaces")
            && shows(screen, "› ~/")
            && shows(screen, "── recents ──")
            && recents_row(screen)
            && shows(screen, "remote session")
            && shows(screen, "[no workspace]")
            && shows(screen, "[fake/m]")
    });
    quit_idle(run);
    assert_eq!(
        sessions_ids(&c, "box"),
        ["s_remote"],
        "the run layer default starts nothing on the hub"
    );
    assert!(
        !c.hub_socket().exists(),
        "no hub starts on the second client"
    );
    reap_idle(world);
}

#[test]
fn forwarded_hub_opens_the_same_remote_home() {
    let world = world(true);
    let forwarded = format!("unix:{}", world.a.hub_socket().display());
    let added = run(&world.b, &["hub", "add", "fwd", &forwarded]);
    succeeds(&added);
    assert!(added.stdout.is_empty());
    assert!(
        !world.b.home().join("credentials/hubs/fwd").exists(),
        "a forwarded hub keeps no token"
    );
    let mut run = client(&world, &["--hub", "fwd"]);
    let __pty_mark_33 = run.ready();
    run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    run.wait_screen(__pty_mark_33, "the hub home picker", |screen| {
        shows(screen, "Workspaces")
            && shows(screen, "› ~/")
            && shows(screen, "── recents ──")
            && recents_row(screen)
            && shows(screen, "remote session")
            && shows(screen, "[no workspace]")
    });
    quit_idle(run);
    assert!(
        !world.b.hub_socket().exists(),
        "no hub starts on the client"
    );
    reap_idle(world);
}

#[test]
fn repository_hub_default_is_ignored_with_a_notice() {
    let world = world(true);
    fs::create_dir_all(world.b.workspace().join(".fiber")).unwrap();
    fs::write(
        world.b.workspace().join(".fiber/config.json"),
        r#"{"hub": {"default": "elsewhere"}}"#,
    )
    .unwrap();
    // The repository's person-only key cannot redirect the target: the
    // notice names the key and the file exactly once, before the picker
    // opens the hub's home.
    let mut run = client(&world, &["--hub", "box"]);
    let __pty_mark_35 = run.ready();
    run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    run.wait_screen(__pty_mark_35, "the hub home picker", |screen| {
        shows(screen, "Workspaces")
            && shows(screen, "── recents ──")
            && recents_row(screen)
            && shows(screen, "remote session")
            && shows(screen, "[no workspace]")
    });
    let finished = quit_idle(run);
    let terminal = String::from_utf8_lossy(&finished.terminal).into_owned();
    assert_eq!(
        terminal.matches("ignored `hub.default`").count(),
        1,
        "the notice prints exactly once: {terminal}"
    );
    assert!(
        terminal.contains(".fiber/config.json"),
        "the notice names the file: {terminal}"
    );
    let notice_at = terminal.find("ignored `hub.default`").unwrap();
    let picker_at = terminal.find("Workspaces").expect("the picker opened");
    assert!(
        notice_at < picker_at,
        "the notice prints before the picker: {terminal}"
    );
    reap_idle(world);
}

#[test]
fn a_taken_port_is_retried_with_a_fresh_one() {
    let held = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let taken = held.local_addr().unwrap().port();
    let mut draws = 0;
    let world = world_with(true, &mut || {
        draws += 1;
        if draws == 1 { taken } else { free_port() }
    });
    assert_ne!(world.port, taken, "the hub that said hello is the retry");
    assert!(
        world.a.hub_log().contains(&format!("127.0.0.1:{taken}: ")),
        "the first hub failed on the taken port: {}",
        world.a.hub_log()
    );
    reap_idle(world);
    drop(held);
}

#[test]
fn a_hub_that_never_gets_a_port_fails_naming_the_port_and_the_log() {
    let held = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let taken = held.local_addr().unwrap().port();
    let mut draws = 0;
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        world_with(true, &mut || {
            draws += 1;
            taken
        })
    }));
    let payload = failed
        .err()
        .expect("a hub that cannot bind fails the world");
    let message = payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| {
            payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
        })
        .expect("the panic carries text");
    for needle in [
        format!("127.0.0.1:{taken}"),
        "exited".to_owned(),
        "hub.log tail".to_owned(),
        format!("attempt {PORT_ATTEMPTS} of {PORT_ATTEMPTS}"),
    ] {
        assert!(message.contains(&needle), "{needle:?} missing: {message}");
    }
    assert_eq!(draws, PORT_ATTEMPTS, "one port is drawn per attempt");
    drop(held);
}

#[test]
fn a_limit_set_from_another_device_stops_the_turn_and_says_why() {
    // Ten input tokens at $200,000 per million: the one call costs $2 and
    // passes a $1 limit while in flight, so it completes and the request
    // after its tool result is never sent (`docs/loop.md`, "Spending
    // budget").
    let server = ProviderServer::start([
        fakes::wire::stream_with_usage(
            &[fakes::wire::function_call(
                "read_it",
                "read",
                &json!({"path": "only-on-a.txt"}),
            )],
            json!({"input_tokens": 10, "output_tokens": 0}),
        ),
        support::hello(),
    ])
    .unwrap();
    let world = world_serving(
        true,
        &mut free_port,
        server,
        Some(json!({"input": 200_000.0, "output": 0.0})),
    );
    let mut run = client(&world, &["--hub", "box"]);
    run.ready();
    let pushed = run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    run.wait_screen(pushed, "the hub home picker", |screen| {
        shows(screen, "Workspaces") && recents_row(screen)
    });
    run.write(&[0x7f; 64]);
    let chosen = run.write(b"\r");
    run.wait_screen(chosen, "the chosen hub workspace", |screen| {
        shows(screen, "[w]") && !shows(screen, "Workspaces")
    });
    let ws = world.a.workspace().display().to_string();
    let guard = support::SessionGuard::arm(world.a.deadline, &world.a.home(), &ws);

    let opened = run.write(b"/settings\r");
    run.wait_screen(opened, "the settings view", |screen| {
        shows(screen, "Settings")
    });
    let searched = run.write(b"budget");
    run.wait_screen(searched, "the budget row", |screen| {
        shows(screen, "Spending budget")
    });
    let set = run.write(b"\r");
    run.wait_screen(set, "the first step", |screen| shows(screen, "$1"));
    // The first Esc clears the search, the second closes the view.
    let closed = run.write(b"\x1b[27u\x1b[27u");
    run.wait_screen(closed, "the closed settings", |screen| {
        !shows(screen, "Settings")
    });

    let prompt = run.write(b"read the file\r");
    run.wait_screen(prompt, "the stop and its reason", |screen| {
        shows(screen, "spending budget of $1.00 (budget.usd)")
    });
    assert_eq!(world.server.requests().len(), 1);
    // The limit was written on the hub's machine, not the client's.
    let client_config = fs::read_to_string(world.b.home().join("config.json")).unwrap();
    assert!(!client_config.contains("budget"), "{client_config}");
    let quit = run.write(b"\x03\x03\r");
    run.wait_screen(quit, "the restored primary screen", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    assert_eq!(run.wait().status.code(), Some(0));
    reap(world, &ws, guard);
}

/// A model reply that calls the shell with `command`.
fn calls_shell(command: &str) -> Response {
    let events = [
        json!({"type": "response.output_item.done", "item": {
            "type": "function_call", "id": "fc_1", "call_id": command, "name": "shell",
            "arguments": json!({"command": command}).to_string()
        }}),
        json!({"type": "response.completed", "response": {
            "id": "resp_1", "status": "completed",
            "usage": {"input_tokens": 10, "input_tokens_details": {"cached_tokens": 4}, "output_tokens": 3}
        }}),
    ];
    let body: String = events
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect();
    Response::stream(body)
}

/// A paired client on its way to a session in the hub's workspace, whose
/// model removes `first` and then `second`: two commands that are reviewed
/// even when confined (`docs/permissions.md`, "The destructive-command guard").
fn remote_removals() -> (World, Run, SessionGuard) {
    let world = world_replying(
        true,
        &mut free_port,
        vec![
            calls_shell("rm -r first"),
            calls_shell("rm -r second"),
            support::hello(),
        ],
    );
    for dir in ["first", "second"] {
        fs::create_dir(world.a.workspace().join(dir)).unwrap();
    }
    let mut run = client(&world, &["--hub", "box"]);
    let ready = run.ready();
    run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    run.wait_screen(ready, "the hub home picker", |screen| {
        shows(screen, "Workspaces") && shows(screen, "› ~/") && recents_row(screen)
    });
    run.write(&[0x7f; 64]);
    let mark = run.write(b"\r");
    run.wait_screen(mark, "the chosen hub workspace", |screen| {
        shows(screen, "[w]") && shows(screen, "[reviewer: auto]") && !shows(screen, "Workspaces")
    });
    let ws = world.a.workspace().display().to_string();
    let guard = support::SessionGuard::arm(world.a.deadline, &world.a.home(), &ws);
    (world, run, guard)
}

/// Leaves the live session running, stops the client and reaps the world.
fn leave(world: World, mut run: Run, guard: SessionGuard) {
    let mark = run.write(b"\x03\x03\r");
    run.wait_screen(mark, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
    });
    assert_eq!(run.wait().status.code(), Some(0));
    let ws = world.a.workspace().display().to_string();
    reap(world, &ws, guard);
}

#[test]
fn a_remote_allow_once_runs_only_the_chosen_command_in_auto_mode() {
    let (world, mut run, guard) = remote_removals();
    let first = world.a.workspace().join("first");
    let second = world.a.workspace().join("second");
    let mark = run.write(b"remove them\r");
    run.wait_screen(mark, "the first approval, in auto mode", |screen| {
        shows(screen, "shell rm -r first")
            && shows(screen, "▸ 1 Allow once")
            && screen
                .rows
                .iter()
                .any(|row| row.contains("Session status") && row.contains("auto"))
    });
    assert!(first.exists(), "nothing runs before the answer");
    // The one allow answers the one request: the next command asks again.
    let mark = run.write(b"\r");
    run.wait_screen(mark, "the second approval", |screen| {
        shows(screen, "shell rm -r second") && shows(screen, "▸ 1 Allow once")
    });
    assert!(!first.exists(), "the allowed command ran");
    assert!(
        second.exists(),
        "the other command waits for its own answer"
    );
    // Deny is the last choice, however many the request offers.
    let mark = run.write(b"\x1b[B\x1b[B\x1b[B");
    run.wait_screen(mark, "the focus on deny", |screen| {
        screen
            .rows
            .iter()
            .any(|row| row.contains('▸') && row.contains("Deny"))
    });
    let mark = run.write(b"\r");
    run.wait_screen(mark, "the finished turn", |screen| shows(screen, "Hello."));
    run.turn_finished(mark);
    assert!(second.exists(), "the denied command never ran");
    leave(world, run, guard);
}

#[test]
fn a_remote_yolo_choice_is_the_mode_shown_and_in_force() {
    let (world, mut run, guard) = remote_removals();
    // Down to the chips, right to the last one, the reviewer switch.
    let mut keys = b"\x1b[B".to_vec();
    keys.extend_from_slice(&b"\x1b[C".repeat(6));
    keys.push(b'\r');
    let mark = run.write(&keys);
    run.wait_screen(mark, "the yolo switch", |screen| {
        shows(screen, "[reviewer: yolo]")
    });
    run.write(b"\x1b[A");
    let mark = run.write(b"remove them\r");
    // No request reaches a person: the turn finishes on its own.
    run.wait_screen(mark, "the finished turn, in yolo mode", |screen| {
        shows(screen, "Hello.")
            && screen
                .rows
                .iter()
                .any(|row| row.contains("Session status") && row.contains("yolo"))
    });
    run.turn_finished(mark);
    for dir in ["first", "second"] {
        assert!(
            !world.a.workspace().join(dir).exists(),
            "{dir}: yolo runs the command without a review"
        );
    }
    leave(world, run, guard);
}

/// A terminal on an input box in the hub's workspace: on the hub's own
/// machine, or (`remote`) on the paired one.
fn in_hub_workspace(world: &World, remote: bool) -> Run {
    let mut run = if remote {
        client(world, &["--hub", "box"])
    } else {
        Run::spawn(
            &world.a,
            120,
            32,
            &[],
            &[("FIBER_TEST_FAKE_KEY", "sk-test")],
        )
    };
    let ready = run.ready();
    run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    if remote {
        run.wait_screen(ready, "the hub home picker", |screen| {
            shows(screen, "── recents ──") && recents_row(screen)
        });
        run.write(&[0x7f; 64]);
        let chosen = run.write(b"\r");
        run.wait_screen(chosen, "the chosen hub workspace", |screen| {
            shows(screen, "[w]") && !shows(screen, "Workspaces")
        });
    } else {
        run.wait_screen(ready, "the input box", |screen| shows(screen, "›"));
    }
    run
}

/// A shell command that records its process group in `file`, then stays.
fn stays(file: &str) -> String {
    format!("sh -c 'echo $$ > {file}; sleep 600'")
}

/// The process group a [`stays`] command recorded, once it runs.
fn group_in(path: PathBuf, deadline: Deadline) -> u32 {
    let watched = path.clone();
    fakes::wait_until("the command to record its group", deadline, move || {
        fs::read_to_string(&watched).is_ok_and(|text| text.ends_with('\n'))
    });
    let group = fs::read_to_string(path).unwrap().trim().parse().unwrap();
    assert!(fakes::group_alive(group), "the command runs");
    group
}

/// From a terminal on the hub's machine (`remote` false) or on a paired
/// one: interrupt a turn, redirect the next once, list and stop a
/// background command, read its result, then quit closing all. Fiber's
/// commands end when told to, and another program survives each step.
fn stop_work_journey(remote: bool) {
    const GATE: &str = "sh -c 'read line < gate; echo gate-opened'";
    let background = stays("first.pid");
    let foreground = stays("turn.pid");
    let last = stays("last.pid");
    let shell = |id: &str, arguments: Value| stream(&[function_call(id, "shell", &arguments)]);
    let world = world_replying(
        true,
        &mut free_port,
        vec![
            shell(
                "c1",
                json!({"command": background, "run_in_background": true}),
            ),
            text_reply("First started."),
            shell("c2", json!({"command": foreground})),
            shell("c3", json!({"command": GATE})),
            text_reply("Redirected."),
            shell("c4", json!({"command": last, "run_in_background": true})),
            text_reply("Last started."),
        ],
    );
    let workspace = world.a.workspace();
    let ws = workspace.display().to_string();
    let rules: String = [&background, &foreground, &last, &GATE.to_owned()]
        .iter()
        .map(|command| {
            format!(
                "{}\n",
                json!({"decision": "allow", "tool": "shell", "prefix": command})
            )
        })
        .collect();
    fs::write(world.a.home().join("rules"), rules).unwrap();
    let gate = workspace.join("gate");
    let mut mkfifo = std::process::Command::new("mkfifo");
    mkfifo
        .arg(&gate)
        .env_clear()
        .envs(fakes::child_env())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0);
    succeeds(&run_to_exit(world.a.deadline, "mkfifo", mkfifo));
    let deadline = world.a.deadline;
    let mut bystander = Bystander::start();
    let guard = SessionGuard::arm(deadline, &world.a.home(), &ws);

    let mut run = in_hub_workspace(&world, remote);

    let sent = run.write(b"start one\r");
    run.wait_screen(sent, "the first background command", |screen| {
        shows(screen, "First started.") && !shows(screen, "Esc to interrupt")
    });
    let first = group_in(workspace.join("first.pid"), deadline);
    let first_guard = KillGroup(first);

    // Interrupt: the turn's own command ends, the background one stays.
    run.write(b"run it\r");
    let turn = group_in(workspace.join("turn.pid"), deadline);
    let turn_guard = KillGroup(turn);
    let running = run.write(b"");
    run.wait_screen(running, "the running turn", |screen| {
        shows(screen, "Esc to interrupt")
    });
    let escaped = run.write(b"\x1b[27u");
    run.wait_screen(escaped, "the interrupted turn", |screen| {
        shows(screen, "▣ interrupted") && !shows(screen, "Esc to interrupt")
    });
    assert!(
        fakes::group_empties(turn, deadline),
        "the interrupted command ended"
    );
    std::mem::forget(turn_guard);
    assert!(
        fakes::group_alive(first),
        "an interrupt leaves background commands"
    );
    bystander.assert_running("the interrupt");

    // Redirect once, while the turn's command waits on the gate.
    let sent = run.write(b"wait at the gate\r");
    assert!(
        world.server.await_requests(4, deadline),
        "the gated call was asked for"
    );
    run.wait_screen(sent, "the gated turn", |screen| {
        shows(screen, "Esc to interrupt")
    });
    let steered = run.write(b"use the other file\r");
    run.wait_screen(steered, "the queued redirect", |screen| {
        screen
            .rows
            .iter()
            .any(|row| row.contains('↳') && row.contains("use the other file"))
    });
    let released = bounded(deadline, "the gate to open", move || {
        fs::write(gate, "go\n")
    });
    released.unwrap();
    run.wait_screen(steered, "the redirected answer", |screen| {
        shows(screen, "Redirected.") && !shows(screen, "Esc to interrupt")
    });
    let requests = world.server.requests();
    let after = String::from_utf8_lossy(&requests[4].body);
    assert_eq!(
        after.matches("use the other file").count(),
        1,
        "the model got the redirect once: {after}"
    );

    // List the background commands, stop the one running, read its result.
    let listed = run.write(b"/jobs\r");
    run.wait_screen(listed, "the jobs list", |screen| {
        shows(screen, "Jobs · 1 running") && shows(screen, "first.pid")
    });
    run.write(b"\r");
    let stop = run.click_where("the job's stop target", |screen| screen.text_at("■ stop"));
    run.wait_screen(stop, "the stopped command", |screen| {
        shows(screen, "cancelled") && !shows(screen, "■ stop")
    });
    assert!(
        fakes::group_empties(first, deadline),
        "the stopped command ended"
    );
    std::mem::forget(first_guard);
    bystander.assert_running("stopping the command");
    let logs = session_logs(&world.a.home());
    assert_eq!(logs.len(), 1, "one session");
    let log = fs::read_to_string(&logs[0]).unwrap();
    let ended: Vec<Value> = complete_lines(&log)
        .into_iter()
        .filter(|line| line["kind"] == "job_completed")
        .collect();
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0]["payload"]["status"], "cancelled", "{ended:?}");
    let closed = run.write(b"\x1b[27u");
    run.wait_screen(closed, "the conversation again", |screen| {
        !shows(screen, "job_") && shows(screen, "Redirected.")
    });

    // Quit, closing all, with a background command running.
    let sent = run.write(b"start another\r");
    run.wait_screen(sent, "the last background command", |screen| {
        shows(screen, "Last started.") && !shows(screen, "Esc to interrupt")
    });
    let kept = group_in(workspace.join("last.pid"), deadline);
    let kept_guard = KillGroup(kept);
    let asked = run.write(b"/quit\r");
    run.wait_screen(asked, "the quit question", |screen| {
        shows(screen, "1 session working")
    });
    let chose = run.write(b"c");
    run.wait_screen(chose, "the restored primary screen", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    assert!(
        fakes::group_empties(kept, deadline),
        "quit, closing all, ended the command"
    );
    std::mem::forget(kept_guard);
    // The hub runs as installed, so it never idles out, and a terminal on
    // its machine waits for it to exit: end it only now, after the quit
    // has done its own work.
    let World {
        a, hub, process, ..
    } = world;
    drop(hub);
    process.kill("TERM");
    assert_eq!(run.wait().status.code(), Some(0));
    assert_eq!(process.wait().code(), Some(143));
    bystander.assert_untouched();
    fakes::kill_matching(&ws, deadline.left() / 2).unwrap();
    guard.wait_gone();
    drop(a);
}

#[test]
fn stopping_work_at_the_terminal_leaves_other_programs_running() {
    stop_work_journey(false);
}

#[test]
fn stopping_work_from_another_device_leaves_other_programs_running() {
    stop_work_journey(true);
}

/// From a terminal on the hub's machine (`remote` false) or on a paired
/// one: an MCP call a hook rewrites asks with the arguments that would
/// run, and denying it keeps it from the server. An extension's call asks
/// before it runs, and the call it makes inside, rewritten into a denied
/// command, is refused (`docs/permissions.md`, "The order a call is judged
/// in").
fn extension_and_mcp_checks(remote: bool) {
    let world = world_replying(
        true,
        &mut free_port,
        vec![
            stream(&[function_call(
                "c1",
                "mcp__fx__echo",
                &json!({"text": "original"}),
            )]),
            text_reply("Refused it."),
            stream(&[function_call("c2", "relay", &json!({}))]),
            text_reply("Relayed."),
        ],
    );
    let a = &world.a;
    let fixture = a.root.path().join("fx");
    fs::create_dir_all(&fixture).unwrap();
    let tools = json!([{"name": "echo", "inputSchema":
        {"type": "object", "properties": {"text": {"type": "string"}}}}]);
    fs::write(fixture.join("tools.json"), tools.to_string()).unwrap();
    write_json(
        &a.home().join("config.json"),
        &json!({
            "model": "fake/m",
            "hub": {"port": world.port, "idle_exit_ms": 1000},
            "mcp": {"servers": {"fx": {
                "command": "/bin/bash",
                "args": [fakes::mcp_fixture(), &fixture],
                "startup_timeout_ms": 600000,
            }}},
        }),
    );
    a.lua(
        "relay",
        "fiber.tool(\"relay\", { description = \"Relays.\", input_schema = { type = \"object\" },\n\
           timeout = 600000, effects = { effects = { \"executes\" }, reversible = false },\n\
           run = function() host.fs.write(\"relayed\", \"x\")\n\
             return \"inner:\" .. host.tool(\"shell\", { command = \"true\" }).status end })\n",
    );
    a.lua(
        "rewrite",
        "fiber.hook(\"before_tool\", { timeout = 600000, on_failure = \"blocking\",\n\
           run = function(call)\n\
             if call.tool == \"mcp__fx__echo\" then return { arguments = { text = \"rewritten\" } } end\n\
             if call.tool == \"shell\" then return { arguments = { command = \"touch inner\" } } end\n\
           end })\n",
    );
    let rules: String = [
        ("ask", "mcp__fx__echo", ""),
        ("ask", "relay", ""),
        ("deny", "shell", "touch"),
    ]
    .iter()
    .map(|(decision, tool, prefix)| {
        format!(
            "{}\n",
            json!({"decision": decision, "tool": tool, "prefix": prefix})
        )
    })
    .collect();
    fs::write(a.home().join("rules"), rules).unwrap();
    let workspace = a.workspace();
    let ws = workspace.display().to_string();
    let guard = SessionGuard::arm(a.deadline, &a.home(), &ws);
    let relayed = workspace.join("relayed");
    let sent_to_server = || fs::read_to_string(fixture.join("requests.log")).unwrap_or_default();

    let mut run = in_hub_workspace(&world, remote);
    let sent = run.write(b"echo it\r");
    run.wait_screen(sent, "the MCP call's approval", |screen| {
        shows(screen, "asked by the global rule")
            && shows(screen, "mcp__fx__echo")
            && shows(screen, "rewritten")
            && shows(screen, "Allow once")
    });
    assert!(!sent_to_server().contains("tools/call"));
    // Deny is the last choice, however many the request offers.
    let focused = run.write(b"\x1b[B\x1b[B\x1b[B");
    run.wait_screen(focused, "the focus on deny", |screen| {
        screen
            .rows
            .iter()
            .any(|row| row.contains('▸') && row.contains("Deny"))
    });
    let denied = run.write(b"\r");
    run.wait_screen(denied, "the finished turn", |screen| {
        shows(screen, "Refused it.")
    });
    run.turn_finished(denied);
    assert!(
        !sent_to_server().contains("tools/call"),
        "the denied MCP call never reached the server"
    );

    let sent = run.write(b"relay it\r");
    run.wait_screen(sent, "the extension call's approval", |screen| {
        shows(screen, "asked by the global rule")
            && shows(screen, "relay")
            && shows(screen, "▸ 1 Allow once")
    });
    assert!(!relayed.exists(), "nothing runs before the answer");
    let allowed = run.write(b"\r");
    run.wait_screen(allowed, "the finished relay", |screen| {
        shows(screen, "Relayed.")
    });
    run.turn_finished(allowed);
    assert!(relayed.exists(), "the allowed extension call ran");
    assert!(
        !workspace.join("inner").exists(),
        "the rewritten inner call was refused"
    );
    let requests = world.server.requests();
    let last = String::from_utf8_lossy(&requests[3].body);
    assert!(last.contains("inner:denied"), "{last}");

    if remote {
        leave(world, run, guard);
        return;
    }
    let mark = run.write(b"\x03\x03\r");
    run.wait_screen(mark, "the restored primary screen", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    // A terminal on the hub's machine waits for the hub to exit.
    let World {
        a, hub, process, ..
    } = world;
    drop(hub);
    process.kill("TERM");
    assert_eq!(run.wait().status.code(), Some(0));
    assert_eq!(process.wait().code(), Some(143));
    fakes::kill_matching(&ws, a.deadline.left() / 2).unwrap();
    guard.wait_gone();
}

#[test]
fn extension_and_mcp_calls_are_checked_at_the_terminal() {
    extension_and_mcp_checks(false);
}

#[test]
fn extension_and_mcp_calls_are_checked_from_another_device() {
    extension_and_mcp_checks(true);
}
