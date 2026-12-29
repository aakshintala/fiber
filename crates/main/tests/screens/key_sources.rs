//! A session started in the terminal keeps the key of every documented
//! source (`docs/model-routing.md`, "Credentials") out of the agent's
//! requests, the screen, the logs and the session files.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::print_stderr,
    reason = "test failures; a failure names its source"
)]

use std::fs;
use std::path::Path;

use crate::support::{self, Setup, function_call, stream, text_reply, write_json};
use fakes::{ProviderServer, Response, fingerprint};
use serde_json::{Value, json};
use support::journey::shows;
use support::pty::{KITTY_PUSH, Run};

/// The key every source yields. No file Fiber installs spells it whole.
const KEY: &str = "sk-canary-4f81c2";
/// A header value a `credential()` function returns beside its token.
const HEADER: &str = "acct-canary-93b7";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    /// Typed into `fiber login` and stored in Fiber home.
    Stored,
    Env,
    File,
    Command,
    /// A provider's `credential()` function.
    Function,
}

fn install(setup: &Setup, server: &ProviderServer, source: Source) {
    let package = setup.root.path().join("src");
    let url = format!("{}/v1", server.url());
    write_json(
        &package.join("extension.json"),
        &json!({"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1, "providers": {"fake": [url]}}),
    );
    let mut data = json!({"name": "fake", "models": [{"id": "m",
        "protocol": "openai-responses", "base_url": url, "context_window": 100000}]});
    if source == Source::Function {
        fs::create_dir_all(package.join("providers")).unwrap();
        // The function draws the token and the header from a file the
        // package declares, which also switches the provider on.
        let secrets = setup.root.path().join("keyfile");
        fs::write(&secrets, format!("{KEY}\n{HEADER}\n")).unwrap();
        data["credential_label"] = json!({"names": "account", "default": "the key file",
            "credential_paths": [{"path": secrets}]});
        fs::write(
            package.join("providers/fake.lua"),
            format!(
                "fiber.provider(\"fake\", {{ credential = {{ timeout = 60000, run = function()\n\
                 local key, account = host.fs.read([[{}]]):match(\"(%S+)%s+(%S+)\")\n\
                 return {{ token = key, expires_at = 4102444800,\n\
                 headers = {{ [\"x-account\"] = account }} }}\n\
                 end }} }})\n",
                secrets.display()
            ),
        )
        .unwrap();
    } else {
        data["credential"] = json!({"env": "FIBER_TEST_FAKE_KEY"});
    }
    write_json(&package.join("providers/fake.json"), &data);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &extensions::Request::Path(package),
        "0.0.0",
        None,
    );

    let mut config = json!({"model": "fake/m", "model_lists": {"models_dev": false},
        "diagnostics": {"level": "debug"}, "hub": {"idle_exit_ms": 200},
        "tui": support::journey::tui_off()});
    let origin = match source {
        Source::File => {
            let path = setup.root.path().join("keyfile");
            fs::write(&path, KEY).unwrap();
            Some(json!({"file": path}))
        }
        // As with a password manager, the configuration names where the
        // command finds the key and holds no part of it.
        Source::Command => {
            let store = setup.root.path().join("keystore");
            fs::write(&store, KEY).unwrap();
            Some(json!({"command": ["cat", store]}))
        }
        Source::Stored | Source::Env | Source::Function => None,
    };
    if let Some(origin) = origin {
        config["providers"] = json!({"fake": {"credentials": {"default": origin}}});
    }
    write_json(&setup.home().join("config.json"), &config);
}

/// Stores [`KEY`] by typing it at `fiber login`'s hidden prompt.
fn login(setup: &Setup) {
    let mut run = Run::spawn(setup, 120, 32, &["login", "fake"], &[]);
    run.wait_bytes_any(b"Key for fake: ", "the key prompt");
    run.wait_screen_any("the key prompt", |screen| shows(screen, "Key for fake:"));
    let mark = run.write(format!("{KEY}\n").as_bytes());
    run.wait_bytes(mark, b"Reviewer, by number or name: ", "the reviewer");
    run.write(b"1\n");
    let exited = run.wait();
    assert_eq!(exited.status.code(), Some(0));
    assert!(
        !support::holds_marker(&exited.terminal, KEY),
        "login shows the key: {}",
        String::from_utf8_lossy(&exited.terminal)
    );
}

/// Every file under `dir` but `credentials/`, where `fiber login` keeps the
/// key.
fn assert_no_secret_under(dir: &Path, source: Source) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_owned();
        if name == "credentials" {
            continue;
        }
        let kind = fs::symlink_metadata(&path).unwrap().file_type();
        if kind.is_dir() {
            assert_no_secret_under(&path, source);
        } else if kind.is_file() {
            assert_no_secret(
                &format!("{source:?}: {}", path.display()),
                &fs::read(&path).unwrap(),
            );
        }
    }
}

fn assert_no_secret(what: &str, bytes: &[u8]) {
    for secret in [KEY, HEADER] {
        assert!(
            !support::holds_marker(bytes, secret),
            "{what} holds {secret}: {}",
            String::from_utf8_lossy(bytes)
        );
    }
}

#[test]
fn no_key_source_reaches_requests_the_screen_logs_or_session_files() {
    for source in [
        Source::Stored,
        Source::Env,
        Source::File,
        Source::Command,
        Source::Function,
    ] {
        eprintln!("key source: {source:?}");
        let setup = Setup::new();
        // Where a tool could read the key back, the model tries to. The
        // credential deny refuses all but the command's configuration.
        let key_path = match source {
            Source::Stored => Some(setup.home().join("credentials/fake/default")),
            Source::File | Source::Function => Some(setup.root.path().join("keyfile")),
            Source::Command => Some(setup.home().join("config.json")),
            Source::Env => None,
        };
        let denied = matches!(source, Source::Stored | Source::File | Source::Function);
        let mut replies = Vec::new();
        if let Some(path) = &key_path {
            replies.push(stream(&[
                function_call("read_0", "read", &json!({"path": path})),
                function_call(
                    "shell_0",
                    "shell",
                    &json!({"command": format!("cat {}", path.display())}),
                ),
            ]));
        }
        replies.push(text_reply("done."));
        // The provider echoes what it was sent, as a rejected key.
        let mut echo = format!("rejected {KEY}");
        if source == Source::Function {
            echo = format!("{echo} for {HEADER}");
        }
        let echo = json!({"error": {"message": echo}});
        replies.push(Response::status(401, echo.to_string()));
        let calls = replies.len();
        let server = ProviderServer::start(replies).unwrap();
        install(&setup, &server, source);
        if source == Source::Stored {
            login(&setup);
        }

        let env: &[(&str, &str)] = if source == Source::Env {
            &[("FIBER_TEST_FAKE_KEY", KEY)]
        } else {
            &[]
        };
        let mut run = Run::spawn(&setup, 120, 40, &[], env);
        run.wait_screen_any("the prompt", |screen| shows(screen, "›"));
        run.ready();
        run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags");
        let sent = run.write(b"show me my key\r");
        run.wait_screen(sent, "the answer", |screen| shows(screen, "done."));
        let sent = run.write(b"again\r");
        let failed = run.wait_screen(sent, "the failed turn", |screen| {
            shows(screen, "▣ failed") && shows(screen, "rejected")
        });
        // settled: the wait saw the failed turn and the echoed error drawn.
        assert_no_secret(&format!("{source:?}: screen"), failed.contents.as_bytes());
        let quit = run.write(b"\x03\x03\r");
        run.wait_screen(quit, "the restored terminal", |screen| {
            !screen.alternate_screen && !screen.hide_cursor
        });
        let exited = run.wait();
        assert_eq!(exited.status.code(), Some(0), "{source:?}");
        assert_no_secret(&format!("{source:?}: terminal output"), &exited.terminal);

        let requests = server.requests();
        assert_eq!(requests.len(), calls, "{source:?}");
        for request in &requests {
            // The key was in use, so the checks below are not vacuous.
            assert_eq!(
                request.header("authorization"),
                Some(fingerprint(&format!("Bearer {KEY}")).as_str()),
                "{source:?}"
            );
            assert_no_secret(&format!("{source:?}: request body"), &request.body);
        }
        if key_path.is_some() {
            let body: Value = serde_json::from_slice(&requests[1].body).unwrap();
            let outputs: Vec<&Value> = body["input"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|item| item["type"] == "function_call_output")
                .collect();
            assert_eq!(outputs.len(), 2, "{source:?}: both reads answered");
            if source == Source::Command {
                for output in outputs {
                    assert!(
                        output["output"].to_string().contains("keystore"),
                        "the configuration was read: {output}"
                    );
                }
            }
        }

        assert_no_secret_under(&setup.home(), source);
        assert_no_secret_under(&setup.workspace(), source);
        let id = support::journey::only_session(&setup);
        let log =
            fs::read_to_string(support::session_dir(&setup, &id).join("events.jsonl")).unwrap();
        assert!(
            log.contains("rejected [redacted]"),
            "{source:?}: the echo is recorded redacted: {log}"
        );
        assert_eq!(
            log.matches("\"decided_by\":\"credential_deny\"").count(),
            if denied { 2 } else { 0 },
            "{source:?}"
        );
        assert!(
            fs::read_dir(setup.home().join("logs")).unwrap().count() > 0,
            "{source:?}: there are diagnostic logs to check"
        );
    }
}
