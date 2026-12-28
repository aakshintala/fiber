//! Scripted host calls cross the Lua host boundary (`docs/testing.md`, "Testing an extension").

use crate::common;

use fakes::MUST_SUCCEED_WITHIN;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc;

use common::{Setup, install, write};
use config::{Config, ProjectKey, Sources};
use contract::ErrorCode;
use contract::files::PathLock;
use contract::hook::Hooks;
use contract::inbox::Delivery;
use contract::shapes::Process;
use extensions::{
    Error, ExecEnd, ExecEntry, ExecReply, HostScript, HttpEntry, LuaExtension, ModelsArg,
    SessionExtensions,
};
use fakes::ProviderServer;
use fakes::clock::FakeClock;
use fakes::{Deadline, NoLock};
use serde_json::json;

struct Attended;
#[allow(
    clippy::panic,
    reason = "the test fails if a scripted OAuth call reaches the real browser boundary"
)]
impl extensions::Browser for Attended {
    fn open(&self, _: &str) {
        panic!("scripted open must not reach the browser");
    }
    fn show(&self, _: &str, _: &str) {
        panic!("scripted show must not reach the browser");
    }
    fn attended(&self) -> bool {
        true
    }
}

#[test]
fn oauth_script_reaches_pkce_open_show_and_callback_without_external_work() {
    let setup = Setup::new();
    let dir = setup.root().join("oauth-script");
    write(
        &dir.join("init.lua"),
        r#"
        fiber.command("oauth", { timeout = 1000, run = function()
            local p = host.oauth.pkce()
            host.oauth.open("https://example.test/" .. p.challenge)
            host.oauth.show("https://example.test/device", p.verifier)
            local query = host.oauth.callback({port = 1})
            local ok, err = pcall(host.oauth.callback, {port = 1})
            return json.encode({ verifier = p.verifier, code = query.code, failed = not ok, error = err.code })
        end })
    "#,
    );
    let script = HostScript::new(
        vec![],
        vec![],
        vec![
            json!({"pkce": {"verifier": "v", "challenge": "c"}}),
            json!({"open": {"url": "https://example.test/c"}}),
            json!({"show": {"url": "https://example.test/device", "code": "v"}}),
            json!({"callback": {"reply": {"query": {"code": "yes"}}}}),
            json!({"callback": {"error": {"code": "io_failed", "message": "busy"}}}),
        ],
    );
    let extension = Arc::new(
        LuaExtension::new("oauth-script", dir, setup.home(), FakeClock::new())
            .with_host_script(script.clone())
            .with_browser(Arc::new(Attended)),
    );
    let (sent, received) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        drop(sent.send(extension.command("oauth", "")));
    });
    let returned = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&received)
        .expect("scripted OAuth command returns")
        .unwrap();
    worker.join().unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&returned).unwrap(),
        json!({"verifier": "v", "code": "yes", "failed": true, "error": "io_failed"})
    );
    assert!(script.unmet().is_empty(), "{:?}", script.unmet());
}

#[allow(
    clippy::unwrap_used,
    reason = "a test fixture helper; setup failures fail the test"
)]
fn copy_tree(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let from = entry.path();
        let to = destination.join(entry.file_name());
        if from.is_dir() {
            copy_tree(&from, &to);
        } else {
            fs::copy(from, to).unwrap();
        }
    }
}

#[allow(
    clippy::unwrap_used,
    reason = "a test fixture helper; setup failures fail the test"
)]
fn config(setup: &Setup) -> Config {
    Config::load(Sources {
        home: setup.home(),
        workspace: setup.workspace(),
        project: ProjectKey::new("host-script-test").unwrap(),
        overrides: Vec::new(),
    })
    .unwrap()
}

#[test]
fn fixture_entry_and_callback_calls_use_the_script_and_never_open_a_socket_or_process() {
    let setup = Setup::new();
    let server = ProviderServer::start([]).unwrap();
    let exec_program = setup
        .workspace()
        .join("fiber-scripted-exec-must-not-run")
        .display()
        .to_string();
    assert!(!Path::new(&exec_program).exists());
    let source = setup.root().join("fixture");
    copy_tree(&fakes::lua_fixture(), &source);
    // The script below registers `host-script` at the test server's URL;
    // the manifest declares it (and `fixture` at the same URL) so the
    // session loads the extension.
    let manifest_file = source.join("extension.json");
    let mut copied: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&manifest_file).unwrap()).unwrap();
    copied["providers"] = serde_json::json!({
        "fixture": [format!("{}/v1", server.url())],
        "host-script": [format!("{}/v1", server.url())],
    });
    fs::write(&manifest_file, copied.to_string()).unwrap();
    let provider = format!(
        r#"
local entry_reply = host.http({{
  method = "GET", url = "{base}/entry", headers = {{["X-Case"] = "entry"}}
}})
fiber.provider("host-script", {{ models = {{
  timeout = 1000,
  run = function()
    local response = host.http({{
      method = "GET", url = "{base}/models", headers = {{["X-Case"] = "models"}}
    }})
    local run = host.exec("{exec_program}", {{"one"}}, {{cwd = ".", env = {{FIBER_X = "1"}}}})
    return {{{{
      id = entry_reply.status .. ":" .. entry_reply.body .. "|" ..
        response.status .. ":" .. response.body .. "|" .. run.exit_code .. ":" ..
        run.stdout .. ":" .. run.stderr,
      protocol = "openai-responses", base_url = "{base}/v1", context_window = 1000
    }}}}
  end
}} }})
"#,
        base = server.url(),
        exec_program = exec_program
    );
    write(&source.join("providers/host-script.lua"), &provider);
    install(&setup.home(), &source, "0.1.0").unwrap();

    let script = HostScript::new(
        vec![
            HttpEntry {
                request: json!({
                    "method": "GET",
                    "url": format!("{}/entry", server.url()),
                    "headers": {"X-CaSe": "entry"},
                    "body": null
                }),
                reply: Ok((201, b"entry".to_vec())),
            },
            HttpEntry {
                request: json!({
                    "method": "GET",
                    "url": format!("{}/models", server.url()),
                    "headers": {"X-CASE": "models"},
                    "body": null
                }),
                reply: Ok((200, b"models".to_vec())),
            },
        ],
        vec![ExecEntry {
            request: json!({
                "program": exec_program,
                "args": ["one"],
                "cwd": setup.workspace().join(".").display().to_string(),
                "env": {"FIBER_X": "1"}
            }),
            reply: Ok(ExecReply::Completed {
                end: ExecEnd::Code(7),
                stdout: "out".to_owned(),
                stderr: "err".to_owned(),
            }),
        }],
        Vec::new(),
    );
    let config = config(&setup);
    let home = setup.home();
    let host_script = Arc::clone(&script);
    let (loaded_tx, loaded_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let locks: Arc<dyn PathLock> = Arc::new(NoLock);
        let loaded =
            SessionExtensions::load(&home, &config, FakeClock::new(), locks, Some(host_script));
        let _sent = loaded_tx.send(loaded);
    });
    let extensions = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&loaded_rx)
        .expect("waited for the scripted extension to load");
    let (inbox_tx, inbox_rx) = mpsc::channel();
    extensions.deliver_to(inbox_tx);
    let provider = extensions
        .lua_providers()
        .iter()
        .find(|(_, provider)| provider.name() == "host-script")
        .map(|(_, provider)| Arc::clone(provider))
        .expect("loaded the host-script provider");
    let (models_tx, models_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _sent = models_tx.send(provider.models(&ModelsArg::default()));
    });
    let models = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&models_rx)
        .expect("waited for scripted host calls")
        .unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "201:entry|200:models|7:out:err");

    let delivery = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&inbox_rx)
        .expect("waited for the scripted exec delivery");
    let Delivery::ExtensionExec(event) = delivery else {
        panic!("host.exec did not deliver extension_exec: {delivery:?}");
    };
    assert_eq!(event.extension, "fiber.test/lua-fixture");
    assert_eq!(event.program, exec_program);
    assert_eq!(event.args, ["one"]);
    assert_eq!(event.cwd, setup.workspace().join(".").display().to_string());
    assert_eq!(
        event.process,
        Process {
            exit_code: Some(7),
            signal: None,
            timed_out: false,
        }
    );
    assert!(script.unmet().is_empty(), "{:?}", script.unmet());
    assert!(server.requests().is_empty(), "{:?}", server.requests());
}

#[test]
fn an_unscripted_http_call_fails_in_lua_and_is_reported_as_a_miss() {
    let setup = Setup::new();
    let server = ProviderServer::start([]).unwrap();
    let dir = setup.root().join("unscripted");
    write(
        &dir.join("init.lua"),
        &format!(
            "fiber.command(\"fetch\", {{ timeout = 1000, run = function()\n\
             return host.http({{ url = \"{}\" }})\n\
             end }})\n",
            server.url()
        ),
    );
    let script = HostScript::new(Vec::new(), Vec::new(), Vec::new());
    let extension = Arc::new(
        LuaExtension::new("unscripted", dir, setup.home(), FakeClock::new())
            .with_host_script(Arc::clone(&script)),
    );
    let (result_tx, result_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _sent = result_tx.send(extension.command("fetch", ""));
    });
    let error = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&result_rx)
        .expect("waited for unscripted host.http to fail")
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ExtensionFailed);
    let Error::Lua { message, .. } = error else {
        panic!("expected the uncaught host failure to be a Lua error");
    };
    assert!(
        message.contains("host.http: the case scripts no reply for this request"),
        "{message}"
    );
    let unmet = script.unmet();
    assert_eq!(unmet.len(), 1);
    assert!(unmet[0].contains("host.http[1]"), "{}", unmet[0]);
    assert!(unmet[0].contains(&server.url()), "{}", unmet[0]);
    assert!(server.requests().is_empty(), "{:?}", server.requests());
}

#[test]
fn a_mismatched_env_fails_the_scripted_exec() {
    let setup = Setup::new();
    let dir = setup.root().join("env-mismatch");
    write(
        &dir.join("init.lua"),
        "fiber.command(\"run\", { timeout = 1000, run = function()\n\
         return host.exec(\"sh\", {\"-c\", \"exit 0\"}, {env = {FIBER_X = \"2\"}})\n\
         end })\n",
    );
    let script = HostScript::new(
        Vec::new(),
        vec![ExecEntry {
            request: json!({
                "program": "sh",
                "args": ["-c", "exit 0"],
                "env": {"FIBER_X": "1"}
            }),
            reply: Ok(ExecReply::Completed {
                end: ExecEnd::Code(0),
                stdout: "ok".to_owned(),
                stderr: String::new(),
            }),
        }],
        Vec::new(),
    );
    let extension = Arc::new(
        LuaExtension::new("env-mismatch", dir, setup.home(), FakeClock::new())
            .with_host_script(Arc::clone(&script)),
    );
    let (result_tx, result_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _sent = result_tx.send(extension.command("run", ""));
    });
    let error = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&result_rx)
        .expect("waited for mismatched scripted env to fail")
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ExtensionFailed);
    let Error::Lua { message, .. } = error else {
        panic!("expected the uncaught host failure to be a Lua error");
    };
    assert!(
        message.contains("host.exec: the case scripts no reply for this request"),
        "{message}"
    );
    let unmet = script.unmet();
    assert_eq!(unmet.len(), 2);
    assert!(unmet[0].contains("host.exec[1]"), "{}", unmet[0]);
    assert!(unmet[0].contains("FIBER_X"), "{}", unmet[0]);
    assert!(unmet[1].contains("unused"), "{}", unmet[1]);
}
