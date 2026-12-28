//! Binary-level tests of extension sections in the opening message
//! (`docs/system-prompt.md`, "Extension sections"; `docs/testing.md`,
//! "Levels"): the built `fiber` runs in its own process group with its own
//! `FIBER_HOME`, holding an ordinary provider whose base URL is the fake
//! server, and a data-only extension whose manifest names section files.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;
use crate::support::run_from;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

use fakes::ProviderServer;
use serde_json::{Value, json};
use support::{KillGroup, Run, Setup, hello_single_delta, spawn_watched};

/// The fixture extension's name.
const FIXTURE: &str = "fiber.test/notes";

trait SetupExt: Sized {
    fn section_fixture(&self, short: &str, opening: &Value);
    fn prompt_fixture(&self, short: &str, text: &str);
    fn opening_machine_file(&self, name: &str, content: &str) -> PathBuf;
    fn opening_provider_with_extra(&self, server: &ProviderServer, extra: &Value);
    fn opening_run(&self, args: &[&str]) -> Run;
    fn opening_ask(&self, config: &Value) -> (Run, ProviderServer);
}

impl SetupExt for Setup {
    /// Installs `fiber.test/<short>` as a data-only extension whose
    /// manifest `opening` is `opening`.
    fn section_fixture(&self, short: &str, opening: &Value) {
        let source = self.root.path().join("src").join(short);
        write(
            &source.join("extension.json"),
            &json!({"name": format!("fiber.test/{short}"), "version": "v1.0.0",
                "fiber": "0.1.0", "api": 1, "opening": opening})
            .to_string(),
        );
        let request = extensions::Request::Path(source);
        support::install_with_retry(
            &self.home(),
            self.deadline.start_wait(),
            &request,
            "0.1.0",
            None,
        );
    }

    /// Installs `fiber.test/<short>` as a data-only extension whose
    /// manifest names `prompt.md`, holding `text`.
    fn prompt_fixture(&self, short: &str, text: &str) {
        let source = self.root.path().join("src").join(short);
        write(
            &source.join("extension.json"),
            &json!({"name": format!("fiber.test/{short}"), "version": "v1.0.0",
                "fiber": "0.1.0", "api": 1, "prompt": "prompt.md"})
            .to_string(),
        );
        write(&source.join("prompt.md"), text);
        let request = extensions::Request::Path(source);
        support::install_with_retry(
            &self.home(),
            self.deadline.start_wait(),
            &request,
            "0.1.0",
            None,
        );
    }

    /// Writes `content` to the fixture's machine data directory.
    fn opening_machine_file(&self, name: &str, content: &str) -> PathBuf {
        let slug = config::dir_name(FIXTURE);
        let path = self.home().join("data").join(slug).join(name);
        write(&path, content);
        path
    }

    /// Installs a provider `fake` with model `m` on `openai-responses` at the
    /// fake server, and writes configuration naming `fake/m` with `extra`.
    fn opening_provider_with_extra(&self, server: &ProviderServer, extra: &Value) {
        let source = self.root.path().join("src").join("fake");
        write(
            &source.join("extension.json"),
            &json!({"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1, "providers": {"fake": [format!("{}/v1", server.url())]}}).to_string(),
        );
        write(
            &source.join("providers/fake.json"),
            &json!({
                "name": "fake",
                "credential": {"env": "FIBER_TEST_FAKE_KEY"},
                "models": [{"id": "m", "protocol": "openai-responses", "base_url": format!("{}/v1", server.url()), "context_window": 100000}]
            })
            .to_string(),
        );
        let request = extensions::Request::Path(source);
        support::install_with_retry(
            &self.home(),
            self.deadline.start_wait(),
            &request,
            "0.1.0",
            None,
        );
        let mut config = json!({"model": "fake/m"});
        for (key, value) in extra.as_object().into_iter().flatten() {
            config[key] = value.clone();
        }
        write(&self.home().join("config.json"), &config.to_string());
    }

    /// Runs `fiber` in its own process group, waits for it under the
    /// test's [`Deadline`], and asserts that nothing it started is left in the
    /// group. A watchdog beside it kills that group if this process dies
    /// first.
    #[track_caller]
    fn opening_run(&self, args: &[&str]) -> Run {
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
            .stderr(Stdio::piped());
        let (child, watchdog) = spawn_watched(&mut command);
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
            fakes::group_empties(group, self.deadline),
            "`fiber` left a process in its group behind"
        );
        std::mem::forget(guard);
        watchdog.stand_down(self.deadline.cleanup_phase());
        run_from(output)
    }

    /// Starts a server answering `Hello.`, installs the provider, and runs
    /// `fiber ask`.
    #[track_caller]
    fn opening_ask(&self, config: &Value) -> (Run, ProviderServer) {
        let server = ProviderServer::start([hello_single_delta()]).unwrap();
        self.opening_provider_with_extra(&server, config);
        let run = self.opening_run(&["ask", "hi"]);
        assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
        (run, server)
    }
}

fn write(file: &Path, text: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

/// The event kinds of a turn answered by [`hello_single_delta`]: one text fragment.
const HELLO_SESSION_START: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "assistant_message_delta",
    "text_completed",
];
const HELLO_TURN_END: &[&str] = &[
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];
const HELLO_KINDS_SEGMENTS: &[&[&str]] = &[HELLO_SESSION_START, HELLO_TURN_END];

fn assert_hello_kinds(lines: &[Value]) {
    support::assert_kinds_multiset(
        lines,
        &HELLO_KINDS_SEGMENTS.concat(),
        &[],
        None,
        support::COUNT_DOC,
    );
    super::assert_session_order(lines);
}

#[test]
fn an_installed_section_is_recorded_with_its_extension_in_order_and_sent() {
    let setup = Setup::new();
    setup.section_fixture("notes", &json!({"machine": ["b.md", "a.md"]}));
    let a = setup.opening_machine_file("a.md", "First.\n");
    let b = setup.opening_machine_file("b.md", "Second.\n");
    let (run, server) = setup.opening_ask(&json!({}));
    assert_hello_kinds(&run.lines);

    // `opening_message` records both files, in manifest order, with the
    // extension; with no budget the key is absent.
    let opening = run.first("opening_message");
    assert_eq!(
        opening["payload"]["extension_sections"],
        json!([{
            "extension": FIXTURE,
            "files": [
                {"path": b.display().to_string(), "content": "Second.\n"},
                {"path": a.display().to_string(), "content": "First.\n"},
            ],
        }])
    );
    // The first request sends the section after the instruction files.
    let body = String::from_utf8(server.requests()[0].body.clone()).unwrap();
    let heading = body
        .find("# From the fiber.test/notes extension")
        .expect("the section heading");
    assert!(body.contains("###"));
    assert!(body.find("Second.").unwrap() > heading);
    assert!(body.find("First.").unwrap() > heading);
    assert!(!body.contains("Prune"), "{body}");
}

#[test]
fn a_disabled_section_extension_has_no_section() {
    let setup = Setup::new();
    setup.section_fixture("notes", &json!({"machine": ["a.md"]}));
    setup.opening_machine_file("a.md", "First.\n");
    let (run, server) = setup.opening_ask(&json!({"extensions": {FIXTURE: {"enabled": false}}}));
    assert_hello_kinds(&run.lines);

    let opening = run.first("opening_message");
    assert!(opening["payload"].get("extension_sections").is_none());
    let body = String::from_utf8(server.requests()[0].body.clone()).unwrap();
    assert!(!body.contains("fiber.test/notes"), "{body}");
}

#[test]
fn a_removed_section_extension_has_no_section() {
    let setup = Setup::new();
    setup.section_fixture("notes", &json!({"machine": ["a.md"]}));
    setup.opening_machine_file("a.md", "First.\n");
    extensions::removal(&setup.home(), FIXTURE, &*fakes::clock::FakeClock::new())
        .unwrap()
        .commit()
        .unwrap();
    let (run, server) = setup.opening_ask(&json!({}));
    assert_hello_kinds(&run.lines);

    let opening = run.first("opening_message");
    assert!(opening["payload"].get("extension_sections").is_none());
    let body = String::from_utf8(server.requests()[0].body.clone()).unwrap();
    assert!(!body.contains("fiber.test/notes"), "{body}");
}

#[test]
fn an_over_budget_section_ends_with_the_prune_line() {
    let setup = Setup::new();
    setup.section_fixture("notes", &json!({"machine": ["big.md"], "budget_bytes": 5}));
    setup.opening_machine_file("big.md", "123456");
    let (run, server) = setup.opening_ask(&json!({}));
    assert_hello_kinds(&run.lines);

    let opening = run.first("opening_message");
    assert_eq!(
        opening["payload"]["extension_sections"],
        json!([{
            "extension": FIXTURE,
            "files": [{"path": setup.home().join("data/fiber.test-notes/big.md").display().to_string(), "content": "123456"}],
            "budget_bytes": 5,
        }])
    );
    let body = String::from_utf8(server.requests()[0].body.clone()).unwrap();
    assert!(
        body.contains("Fiber: these files are 6 bytes, over their budget of 5 bytes. Prune them."),
        "{body}"
    );
}

#[test]
fn the_model_addendum_and_the_extension_prompt_reach_the_system_prompt() {
    let setup = Setup::new();
    setup.prompt_fixture("guide", "Read before shell.\n");
    let server = ProviderServer::start([hello_single_delta()]).unwrap();
    setup.opening_provider_with_extra(&server, &json!({}));
    // The installed model names an addendum file holding its own text.
    write(
        &setup.home().join("extensions/fake/providers/fake.json"),
        &json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_FAKE_KEY"},
            "models": [{"id": "m", "protocol": "openai-responses",
                        "base_url": format!("{}/v1", server.url()), "context_window": 100000,
                        "prompt_addendum": "prompts/m.md"}]
        })
        .to_string(),
    );
    write(
        &setup.home().join("extensions/fake/prompts/m.md"),
        "Answer with a haiku.\n",
    );
    let run = setup.opening_run(&["ask", "hi"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_hello_kinds(&run.lines);

    // `preamble_built` records the system prompt as sent: the model's
    // addendum after the model line, and the extension's text under a
    // heading naming it.
    let system = run.first("preamble_built")["payload"]["system_prompt"]
        .as_str()
        .unwrap();
    assert!(system.contains("Answer with a haiku."), "{system}");
    assert!(system.contains("Read before shell."), "{system}");
    assert!(system.contains("fiber.test/guide"), "{system}");
}
