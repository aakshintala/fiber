//! Binary-level tests of the first-party `memory` extension with its shipped
//! manifest (`docs/memory.md`, "Testing"; `docs/testing.md`, "Levels"): the
//! built `fiber` runs in its own process group with its own `FIBER_HOME`,
//! holding a path install of the repo's `extensions/memory` and an ordinary
//! provider whose base URL is the fake server.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

use fakes::{ProviderServer, Response};
use serde_json::{Value, json};
use support::{
    Deadline, HELLO_KINDS, KillGroup, Setup, StdoutRun, bounded, function_call, hello,
    spawn_watched, stream, write_json,
};

/// The shipped extension's full name.
const MEMORY: &str = "github.com/aakshintala/fiber/extensions/memory";

const MEMORY_SESSION_START: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
];
const MEMORY_TOOL_REPLY: &[&str] = &[
    "assistant_message_completed",
    "tool_call_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
];
const MEMORY_TURN_END: &[&str] = &["turn_completed", "fiber_exited"];
const MEMORY_EXPECTED_SEGMENTS: &[&[&str]] =
    &[MEMORY_SESSION_START, MEMORY_TOOL_REPLY, MEMORY_TURN_END];

/// Its directory name in Fiber home: its short name (`docs/state.md`,
/// "What each part holds").
const SLUG: &str = "memory";

trait SetupExt: Sized {
    fn memory_new_with_fm_root() -> Self;
    fn memory(&self);
    fn key(&self) -> String;
    fn memory_machine_file(&self, name: &str, content: &str) -> PathBuf;
    fn project_file(&self, name: &str, content: &str) -> PathBuf;
    fn memory_run(&self, args: &[&str]) -> StdoutRun;
    fn memory_remove_in_terminal(&self) -> String;
    fn memory_ask(&self, responses: Vec<Response>) -> (StdoutRun, ProviderServer);
}

impl SetupExt for Setup {
    fn memory_new_with_fm_root() -> Self {
        let deadline = Deadline::start();
        let root = fakes::TempDir::new("fm");
        fs::create_dir_all(root.path().join("h")).unwrap();
        fs::set_permissions(
            root.path().join("h"),
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
        )
        .unwrap();
        fs::create_dir_all(root.path().join("w")).unwrap();
        Self {
            deadline,
            root,
            hub_slots: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Installs the repo's shipped `extensions/memory` package from its
    /// path.
    fn memory(&self) {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions/memory");
        let request = extensions::Request::Path(source);
        support::install_with_retry(
            &self.home(),
            self.deadline.start_wait(),
            &request,
            "0.0.0",
            None,
        );
    }

    /// The project's persisted key for its canonical workspace.
    fn key(&self) -> String {
        log::project_key(&fs::canonicalize(self.workspace()).unwrap())
    }

    /// Writes `content` to the memory extension's machine data directory.
    fn memory_machine_file(&self, name: &str, content: &str) -> PathBuf {
        let path = self.home().join("data").join(SLUG).join(name);
        write_text(&path, content);
        path
    }

    /// Writes `content` to the memory extension's project data directory.
    fn project_file(&self, name: &str, content: &str) -> PathBuf {
        let path = self
            .home()
            .join("projects")
            .join(self.key())
            .join("data")
            .join(SLUG)
            .join(name);
        write_text(&path, content);
        path
    }

    /// Runs `fiber` in its own process group, waits for it under the
    /// test's [`Deadline`], and asserts that nothing it started is left in the
    /// group. A watchdog beside it kills that group if this process dies
    /// first.
    #[track_caller]
    fn memory_run(&self, args: &[&str]) -> StdoutRun {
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
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, watchdog) = spawn_watched(&mut command);
        drop(child.stdin.take());
        let group = child.id();
        let guard = KillGroup(group);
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
            "`fiber` left a process in its group behind"
        );
        std::mem::forget(guard);
        watchdog.stand_down(self.deadline.cleanup_phase());
        StdoutRun::from(output)
    }

    /// Runs removal on a pseudo-terminal, answers the prompt with `y`, and
    /// returns the terminal output.
    #[track_caller]
    fn memory_remove_in_terminal(&self) -> String {
        let (master, slave_path) = fakes::pty::open().unwrap();
        let answer = master.try_clone().unwrap();
        let terminal = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(slave_path)
            .unwrap();
        let mut command = Command::new(crate::support::fiber_release_binary());
        command
            .args(["extension", "remove", "memory"])
            .current_dir(self.workspace())
            .env_clear()
            .envs(fakes::child_env())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.root.path())
            .env("FIBER_HOME", self.home())
            .env("FIBER_TEST_FAKE_KEY", "sk-test")
            .stdin(Stdio::from(terminal.try_clone().unwrap()))
            .stdout(Stdio::from(terminal.try_clone().unwrap()))
            .stderr(Stdio::from(terminal.try_clone().unwrap()));
        let (mut child, watchdog) = spawn_watched(&mut command);
        drop(terminal);
        let group = child.id();
        let guard = KillGroup(group);
        enum Event {
            Output(Vec<u8>),
            Exited(std::process::ExitStatus),
        }

        let (events_tx, events) = mpsc::channel();
        let reader_tx = events_tx.clone();
        fakes::pty::read_to_eof(master, move |bytes| {
            reader_tx.send(Event::Output(bytes.to_vec())).unwrap_or(());
        });
        thread::spawn(move || {
            if let Ok(status) = child.wait() {
                events_tx.send(Event::Exited(status)).unwrap_or(());
            }
        });

        let prompt = b"Go ahead? [y/N] ";
        let mut output = Vec::new();
        let mut answer = Some(answer);
        let mut answered = false;
        let status = loop {
            match self.deadline.recv(&events) {
                Ok(Event::Output(bytes)) => {
                    output.extend_from_slice(&bytes);
                    if !answered && output.windows(prompt.len()).any(|bytes| bytes == prompt) {
                        let answer = answer.take().unwrap();
                        bounded(
                            self.deadline.start_wait(),
                            "answering the extension removal prompt",
                            move || {
                                let mut answer = answer;
                                answer.write_all(b"y\n")
                            },
                        )
                        .unwrap();
                        answered = true;
                    }
                }
                Ok(Event::Exited(status)) => break status,
                Err(_) => {
                    let transcript = String::from_utf8_lossy(&output);
                    support::expired(
                        self.deadline,
                        group,
                        &events,
                        &format!("`fiber extension remove memory`; output: {transcript}"),
                    )
                }
            }
        };
        assert!(answered, "removal exited before asking: {output:?}");
        assert!(status.success(), "removal exited with {status}");
        assert!(
            !fakes::group_alive(group),
            "`fiber` left a process in its group behind"
        );
        std::mem::forget(guard);
        watchdog.stand_down(self.deadline.cleanup_phase());
        String::from_utf8_lossy(&output).replace("\r\n", "\n")
    }

    /// Starts a server answering `responses`, installs the provider, and
    /// runs `fiber ask`.
    #[track_caller]
    fn memory_ask(&self, responses: Vec<Response>) -> (StdoutRun, ProviderServer) {
        let server = ProviderServer::start(responses).unwrap();
        self.provider(&server);
        let run = self.memory_run(&["ask", "hi"]);
        assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
        (run, server)
    }
}

fn write_text(file: &Path, text: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

/// Whether `extensions_loaded` lists the memory extension.
fn loads_memory(run: &StdoutRun) -> bool {
    run.first("extensions_loaded")["payload"]["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == MEMORY)
}

#[test]
fn a_fresh_install_lists_memory_enabled_and_starts_no_vm() {
    let setup = Setup::memory_new_with_fm_root();
    setup.memory();

    let installed = setup.home().join("extensions").join(SLUG);
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(installed.join("extension.json")).unwrap())
            .unwrap();
    let version = manifest["version"].as_str().unwrap();
    let listed = setup.memory_run(&["extension", "list"]);
    assert_eq!(listed.code, Some(0), "stderr: {}", listed.stderr);
    assert!(
        listed
            .stdout
            .lines()
            .any(|line| line == format!("{MEMORY} {version} local")),
        "list output: {}",
        listed.stdout
    );

    // The shipped package holds no code: no entry script, no TUI scripts,
    // and no process program in its manifest.
    assert!(!installed.join("init.lua").exists());
    assert!(!installed.join("tui").exists());
    assert!(manifest.get("process").is_none());

    let (run, _) = setup.memory_ask(vec![hello()]);
    // The plain HELLO sequence: no `extension_failed`, no review.
    support::assert_ask_kinds(&run.lines, &[&HELLO_KINDS[..]]);
    assert!(loads_memory(&run));
    // An empty store adds nothing to the opening message.
    assert!(
        run.first("opening_message")["payload"]
            .get("extension_sections")
            .is_none()
    );
}

#[test]
fn a_scripted_page_write_takes_the_fast_path() {
    let setup = Setup::memory_new_with_fm_root();
    setup.memory();
    let page = setup
        .home()
        .join("data")
        .join(SLUG)
        .join("page.md")
        .display()
        .to_string();
    let server = ProviderServer::start([
        stream(&[function_call(
            "write_page",
            "write",
            &json!({"path": page, "content": "first\n"}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);

    let run = setup.memory_run(&["ask", "keep notes"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    support::assert_kinds_multiset(
        &run.lines,
        &MEMORY_EXPECTED_SEGMENTS.concat(),
        &[],
        None,
        support::COUNT_DOC,
    );
    super::assert_session_order(&run.lines);
    assert_eq!(
        run.first("tool_call_completed")["payload"]["status"],
        "completed"
    );
    assert_eq!(
        fs::read_to_string(setup.home().join("data").join(SLUG).join("page.md")).unwrap(),
        "first\n"
    );
    // The fast path writes no `permission_` line and asks no reviewer: the
    // provider server saw exactly the session's two replies.
    assert!(
        run.lines
            .iter()
            .all(|line| !line["kind"].as_str().unwrap().starts_with("permission_"))
    );
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn an_over_budget_store_ends_the_section_with_the_prune_line() {
    let setup = Setup::memory_new_with_fm_root();
    setup.memory();
    let machine = "m".repeat(15_000);
    let project = "p".repeat(15_000);
    let machine_path = setup.memory_machine_file("index.md", &machine);
    let project_path = setup.project_file("index.md", &project);
    let (run, server) = setup.memory_ask(vec![hello()]);
    assert_eq!(run.kinds(), HELLO_KINDS);

    // `opening_message` records both files, machine first, with the budget.
    assert_eq!(
        run.first("opening_message")["payload"]["extension_sections"],
        json!([{
            "extension": MEMORY,
            "files": [
                {"path": machine_path.display().to_string(), "content": machine},
                {"path": project_path.display().to_string(), "content": project},
            ],
            "budget_bytes": 25000,
        }])
    );
    let body = String::from_utf8(server.requests()[0].body.clone()).unwrap();
    assert!(
        body.contains(
            "Fiber: these files are 30000 bytes, over their budget of 25000 bytes. Prune them."
        ),
        "{body}"
    );
}

#[test]
fn after_remove_memory_the_opening_message_has_no_memory_section() {
    let setup = Setup::memory_new_with_fm_root();
    setup.memory();
    setup.memory_machine_file("index.md", "- [[notes]] — what matters\n");
    let project = setup.project_file("index.md", "- [[here]] — this project\n");
    let settings = setup.home().join("config/memory.json");
    write_text(&settings, "{}");

    // Piped stdin is not a terminal, so removal must refuse without --yes.
    let removed = setup.memory_run(&["extension", "remove", "memory"]);
    assert_eq!(removed.code, Some(2), "stderr: {}", removed.stderr);
    assert!(removed.stderr.contains("--yes"), "{}", removed.stderr);
    assert!(setup.home().join("extensions").join(SLUG).is_dir());
    assert!(setup.home().join("data").join(SLUG).is_dir());
    assert!(project.parent().unwrap().is_dir());
    assert!(settings.is_file());
}

#[test]
fn after_remove_memory_with_yes_the_opening_message_has_no_memory_section() {
    let setup = Setup::memory_new_with_fm_root();
    setup.memory();
    setup.memory_machine_file("index.md", "- [[notes]] — what matters\n");
    let project = setup.project_file("index.md", "- [[here]] — this project\n");
    let settings = setup.home().join("config/memory.json");
    write_text(&settings, "{}");

    let removed = setup.memory_run(&["extension", "remove", "memory", "--yes"]);
    assert_eq!(removed.code, Some(0), "stderr: {}", removed.stderr);
    assert!(!setup.home().join("extensions").join(SLUG).exists());
    assert!(!setup.home().join("data").join(SLUG).exists());
    assert!(!project.parent().unwrap().exists());
    assert!(!settings.exists());

    let (run, server) = setup.memory_ask(vec![hello()]);
    assert_eq!(run.kinds(), HELLO_KINDS);
    assert!(
        run.first("opening_message")["payload"]
            .get("extension_sections")
            .is_none()
    );
    let body = String::from_utf8(server.requests()[0].body.clone()).unwrap();
    assert!(!body.contains("extensions/memory"), "{body}");
}

#[test]
fn after_remove_memory_in_a_terminal_lists_the_store_and_goes_ahead_on_yes() {
    let setup = Setup::memory_new_with_fm_root();
    setup.memory();
    setup.memory_machine_file("index.md", "- [[notes]] — what matters\n");

    let output = setup.memory_remove_in_terminal();
    let store = setup.home().join("data").join(SLUG).display().to_string();
    assert!(output.contains(&format!("Remove {MEMORY}\n")), "{output}");
    assert!(output.contains(&format!("Delete {store}\n")), "{output}");
    assert!(output.contains("Go ahead? [y/N] "), "{output}");
    assert!(!setup.home().join("extensions").join(SLUG).exists());
    assert!(!setup.home().join("data").join(SLUG).exists());
}

#[test]
fn disabling_memory_by_its_short_name_stops_it_loading_and_keeps_its_store() {
    let setup = Setup::memory_new_with_fm_root();
    setup.memory();
    let page = setup.memory_machine_file("index.md", "- [[notes]] — what matters\n");
    let server = ProviderServer::start(vec![hello()]).unwrap();
    setup.provider(&server);
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "extensions": {"memory": {"enabled": false}}}),
    );
    let run = setup.memory_run(&["ask", "hi"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(!loads_memory(&run));
    assert!(
        run.first("opening_message")["payload"]
            .get("extension_sections")
            .is_none()
    );
    assert!(page.is_file());
}
