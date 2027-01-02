//! The shipped codex package in the built binary (`docs/testing.md`,
//! "Model calls"): loaded by local path, one turn against a scripted
//! Responses stream, a usage-limit reply, and no stored credential. The
//! package copy rewrites the ChatGPT origin to the fake server; the OAuth
//! origin is untouched, and no token endpoint is ever reached.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

use fakes::{ProviderServer, Request, Response, fingerprint};
use serde_json::{Value, json};
use support::{Deadline, KillGroup, Run, Setup, hello_inline_completed as hello};

trait SetupExt: Sized {
    fn new_with_fx_root() -> Self;
    fn install(&self, server: &ProviderServer);
    fn store(&self, token: &str, account: &str);
    fn codex_command(&self, args: &[&str]) -> Command;
    fn codex_run_with_input(&self, args: &[&str], input: &str) -> Run;
}

impl SetupExt for Setup {
    fn new_with_fx_root() -> Self {
        let deadline = Deadline::start();
        let root = fakes::TempDir::new("fx");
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

    /// Installs the codex package copy with the ChatGPT origin rewritten to
    /// `server`, with `fiber extension install`.
    #[track_caller]
    fn install(&self, server: &ProviderServer) {
        let to = self.root.path().join("pkg-codex");
        support::package::copy_package("codex", &to, "https://chatgpt.com", &server.url());
        let run = self.codex_run_with_input(&["extension", "install", to.to_str().unwrap()], "");
        assert_eq!(run.code, Some(0), "{}", run.stderr);
    }

    /// Stores the codex credential under `default`, mode 0600.
    fn store(&self, token: &str, account: &str) {
        let dir = self.home().join("credentials/codex");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("default");
        fs::write(
            &file,
            json!({
                "token": token,
                "expires_at": 4_102_444_800u64,
                "refresh_token": "rt_1",
                "account_id": account,
            })
            .to_string(),
        )
        .unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn codex_command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(crate::support::fiber_release_binary());
        command
            .args(args)
            .current_dir(self.root.path().join("w"))
            .env_clear()
            .envs(fakes::child_env())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.root.path())
            .env("FIBER_HOME", self.home());
        command
    }

    /// Runs `fiber` with `args` to completion under the deadline, in its own
    /// process group with a watchdog beside it.
    #[track_caller]
    fn codex_run_with_input(&self, args: &[&str], input: &str) -> Run {
        let mut command = self.codex_command(args);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.process_group(0).spawn().unwrap();
        let group = child.id();
        let guard = KillGroup(group);
        let watchdog = fakes::Watchdog::group(group);
        feed(&mut child, input);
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
        assert!(!fakes::group_alive(group), "`fiber` left a process behind");
        std::mem::forget(guard);
        watchdog.stand_down(self.deadline.cleanup_phase());
        let stdout = String::from_utf8(output.stdout).unwrap();
        Run {
            code: output.status.code(),
            lines: stdout
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }
}

trait RunExt: Sized {
    fn codex_last(&self) -> &Value;
}

impl RunExt for Run {
    fn codex_last(&self) -> &Value {
        self.lines.last().unwrap()
    }
}

/// Writes `input` to the child's stdin on a thread and closes it.
fn feed(child: &mut std::process::Child, input: &str) {
    use std::io::Write;
    let mut pipe = child.stdin.take().unwrap();
    let input = input.to_owned();
    thread::spawn(move || match pipe.write_all(input.as_bytes()) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
        Err(e) => panic!("writing to the stdin of `fiber`: {e}"),
    });
}

/// The turn's own requests. The background quota() fetch races the turn: it
/// may or may not be recorded yet, so it is left out, as is the model
/// listing `models()` asks for at startup.
fn turn_requests(server: &ProviderServer) -> Vec<Request> {
    server
        .requests()
        .into_iter()
        .filter(|request| request.path != "/backend-api/wham/usage")
        .filter(|request| {
            let path = request.path.split('?').next().unwrap_or_default();
            (request.method.as_str(), path) != ("GET", "/backend-api/codex/models")
        })
        .collect()
}

/// A stored codex token carrying `account`, expiring in 2100.
fn token(account: &str) -> String {
    fakes::jwt(&json!({
        "https://api.openai.com/auth": { "chatgpt_account_id": account },
        "exp": 4_102_444_800u64,
    }))
}

#[test]
fn a_codex_turn_sends_the_codex_wire_shape() {
    let setup = Setup::new_with_fx_root();
    let server = support::package::codex_ask_server(vec![hello()]);
    setup.install(&server);
    let access = token("acct_secret");
    setup.store(&access, "acct_secret");

    let run = setup.codex_run_with_input(&["ask", "--model", "codex/gpt-6-luna", "hi"], "");

    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(run.codex_last()["payload"]["text"], "Hello.");
    let calls = turn_requests(&server);
    assert_eq!(calls.len(), 1);
    let request: &Request = &calls[0];
    assert_eq!(request.path, "/backend-api/codex/responses");
    let bearer = fingerprint(&format!("Bearer {access}"));
    assert_eq!(request.header("authorization"), Some(bearer.as_str()));
    assert_eq!(request.header("chatgpt-account-id"), Some("acct_secret"));
    assert_eq!(request.header("originator"), Some("fiber"));
    assert!(request.header("openai-beta").is_none());
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(
        request.header("session_id"),
        body["prompt_cache_key"].as_str()
    );
    assert_eq!(body["store"], false);
    assert!(body.get("include").is_some());
    assert!(body.get("temperature").is_none());
    assert!(body.get("service_tier").is_none());
    let recorded: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "usage_recorded")
        .collect();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0]["payload"]["subscription"], true);
}

#[test]
fn a_codex_usage_limit_is_quota_exceeded_with_its_wait_and_not_retried() {
    let setup = Setup::new_with_fx_root();
    let server = support::package::codex_ask_server(vec![Response::status(
        429,
        r#"{"error":{"type":"usage_limit_reached","message":"The usage limit has been reached","plan_type":"plus","resets_at":1791396000}}"#,
    )
    .header("date", "Wed, 07 Oct 2026 16:00:00 GMT")]);
    setup.install(&server);
    setup.store(&token("acct_secret"), "acct_secret");

    let run = setup.codex_run_with_input(&["ask", "--model", "codex/gpt-6-luna", "hi"], "");

    assert_eq!(run.code, Some(1), "{}", run.stderr);
    let error = &run.codex_last()["payload"]["error"];
    assert_eq!(error["code"], "quota_exceeded");
    assert_eq!(error["retry_after_ms"], 7_200_000);
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("2026-10-07 18:00 UTC"),
        "{error}"
    );
    let calls = turn_requests(&server);
    assert_eq!(calls.len(), 1);
}

#[test]
fn a_thinking_suffix_is_sent_and_an_undeclared_level_is_invalid_arguments() {
    let setup = Setup::new_with_fx_root();
    let server = support::package::codex_ask_server(vec![hello()]);
    setup.install(&server);
    setup.store(&token("acct_secret"), "acct_secret");

    let run = setup.codex_run_with_input(&["ask", "--model", "codex/gpt-6-luna:xhigh", "hi"], "");
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(run.codex_last()["payload"]["text"], "Hello.");
    let calls = turn_requests(&server);
    assert_eq!(calls.len(), 1);
    let body: Value = serde_json::from_slice(&calls[0].body).unwrap();
    assert_eq!(
        body["reasoning"],
        json!({"effort": "xhigh", "summary": "auto"})
    );

    let bad = setup.codex_run_with_input(&["ask", "--model", "codex/gpt-6-luna:minimal", "hi"], "");
    assert_eq!(bad.code, Some(1), "{}", bad.stderr);
    assert_eq!(
        bad.codex_last()["payload"]["error"]["code"],
        "invalid_arguments"
    );
    let calls = turn_requests(&server);
    assert_eq!(calls.len(), 1, "no second request is sent");
}

#[test]
fn a_codex_ask_with_nothing_stored_is_credential_missing_before_the_session() {
    let setup = Setup::new_with_fx_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.install(&server);

    let run = setup.codex_run_with_input(&["ask", "--model", "codex/gpt-6-luna", "hi"], "");

    assert_eq!(run.code, Some(1), "{}", run.stderr);
    let error = &run.codex_last()["payload"]["error"];
    assert_eq!(error["code"], "credential_missing");
    assert_eq!(run.kinds(), ["fiber_exited"]);
    assert!(run.codex_last().get("session_id").is_none());
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("fiber login codex"),
        "{error}"
    );
    assert!(server.requests().is_empty());
}
