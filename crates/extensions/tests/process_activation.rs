//! Process extensions in live sessions (`docs/extensions.md`, "Process
//! extensions"): activation with real session context, host services,
//! event forwarding and shutdown.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code; a failure is the test's"
)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use config::{Config, ProjectKey, Sources};
use contract::clock::Wake;
use contract::events::{CallStatus, Event, ExtensionReason};
use contract::extension::ExtensionDoor;
use contract::hook::{AfterToolCall, Hooks};
use contract::tool::{Answered, Ask, Asking, InnerCalls};
use extensions::{
    DataDirBases, Origin, RepositorySet, Request, SessionExtensions, StartContext, plan,
};
use fakes::clock::FakeClock;
use fakes::{CancelToken, Deadline, NoLock, ProcessFixture, Recorder, TempDir};
use serde_json::{Map, Value, json};

/// A process provider needs no Lua file and exposes only its registered
/// callbacks (`docs/extensions.md`, "Process extensions"). Inspection and
/// a missing callback do no work; a positive models call proves dispatch.
#[test]
fn process_provider_handles_inspect_without_calls_and_dispatch_models() {
    let env = Env::new("fiber-process-provider");
    let invoked = env.marker("models.json");
    let mut steps = vec![json!({"read": {}})];
    steps.extend(
        register(
            "fiber.provider",
            "provider",
            json!(["remote", {
                "models": {"timeout": 5000, "run": true}
            }]),
        )
        .as_array()
        .unwrap()
        .clone(),
    );
    steps.push(json!({"send": {"id": "ready", "command": "ready"}}));
    steps.push(
        json!({"read_until": {"path": "kind", "equals": "extension_request", "as": "request"}}),
    );
    steps.push(json!({"write_file": {"path": invoked, "value": {"$ref": "request"}}}));
    steps.push(
        json!({"send": {"id": "answer", "command": "reply", "args": {
            "request_id": {"$ref": "request.payload.request_id"}, "result": []
        }}}),
    );
    steps.push(json!({"loop": [{"read": {}}]}));
    env.install_process(
        "provider",
        &json!({"providers": {"remote": []}}),
        &json!(steps),
    );
    let session = env.load(ExtensionReason::New, 0);
    let provider = session
        .start_provider(
            &env.config(),
            FakeClock::new(),
            Arc::new(NoLock),
            "fiber.test/provider",
            "remote",
        )
        .expect("a process registration supplies the provider without a Lua file");
    assert_eq!(provider.functions().unwrap(), vec!["models"]);
    assert!(!provider.registers("credential").unwrap());
    assert!(
        provider
            .signer(extensions::CredentialPair {
                credential: "remote".into(),
                label: "default".into()
            })
            .unwrap()
            .is_none()
    );
    assert!(
        !invoked.exists(),
        "inspection and no-signer admission run no callback"
    );
    let (sent, received) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        sent.send(provider.list_models(&extensions::ModelsArg::default()))
            .unwrap();
    });
    let (models, returned) = Deadline::after(WAIT)
        .recv_or_fail(&received, "process models callback")
        .unwrap();
    worker.join().unwrap();
    assert!(models.is_empty());
    assert_eq!(returned, json!([]));
    let request = read_json_file(&invoked, "models request");
    assert_eq!(request["payload"]["registration"], "provider");
    assert_eq!(request["payload"]["key"], "models");
    session.finish_processes(&CancelToken::new());
}

/// How long a test waits for the fixture's files before failing.
const WAIT: Duration = Duration::from_secs(20);

struct CancelWake(std::sync::mpsc::Sender<()>);

impl Wake for CancelWake {
    fn wake(&self) {
        let _sent = self.0.send(());
    }
}

#[test]
fn process_command_inner_call_timeout_cancels_wait() {
    let env = Env::new("fiber-process-command-timeout");
    let request_path = env.marker("request.json");
    let answer_path = env.marker("inner-tool-answer.json");
    let mut steps = vec![json!({"read": {}})];
    steps.extend(
        register(
            "fiber.command",
            "command-registration",
            json!(["probe", {"description": "Probe", "timeout": 100, "run": true}]),
        )
        .as_array()
        .unwrap()
        .clone(),
    );
    steps.push(json!({"send": {"id": "ready", "command": "ready"}}));
    steps.push(
        json!({"read_until": {"path": "kind", "equals": "extension_request", "as": "request"}}),
    );
    steps.push(json!({"write_file": {"path": request_path, "value": {"$ref": "request"}}}));
    steps.push(json!({"send": {"id": "inner-tool", "command": "call", "args": {
        "call": "host.tool", "args": ["read", {}], "request_id": {"$ref": "request.payload.request_id"}
    }}}));
    steps.push(json!({"read_until": {"path": "payload.command_id", "equals": "inner-tool", "as": "tool_answer"}}));
    steps.push(json!({"write_file": {"path": answer_path, "value": {"$ref": "tool_answer"}}}));
    steps.push(json!({"loop": [{"read": {}}]}));
    env.install_process(
        "command-timeout",
        &json!({"commands": {"probe": {"description": "Probe"}}}),
        &json!(steps),
    );

    let clock = FakeClock::new();
    let session = env.load_with_clock(&env.config(), ExtensionReason::New, 0, Arc::clone(&clock));
    let (send, inbox) = std::sync::mpsc::channel();
    session.deliver_to(send);
    let release = session
        .command(
            &contract::CommandId("command-invocation".into()),
            "probe",
            "",
        )
        .unwrap();
    release();
    let request = read_json_file(&request_path, "command callback request");
    assert_eq!(request["payload"]["key"], "run");
    let contract::inbox::Delivery::InnerCall(inner) =
        Deadline::after(WAIT).recv_or_fail(&inbox, "process command inner tool")
    else {
        panic!("expected an inner tool call");
    };
    (inner.taken)();

    let until = clock.origin() + Duration::from_millis(100);
    let parked = clock
        .mark_parked(until, Deadline::after(WAIT))
        .expect("the process command callback parks on its declared timeout");
    assert_eq!(
        parked.threads().len(),
        1,
        "only the callback timeout waiter is parked"
    );
    let (woke, woken) = std::sync::mpsc::channel();
    let wake: Arc<dyn Wake> = Arc::new(CancelWake(woke));
    inner.cancel.subscribe(Arc::downgrade(&wake));
    clock.advance_when_parked(
        Some(until),
        parked.threads().first().copied(),
        Duration::from_millis(100),
        &Deadline::after(WAIT),
    );
    Deadline::after(WAIT).recv_or_fail(&woken, "the process command cancellation");
    assert!(inner.cancel.is_cancelled());
    let answer = read_json_file(&answer_path, "cancelled host-tool answer");
    assert_eq!(answer["payload"]["result"]["value"]["status"], "cancelled");
    session.finish_processes(&CancelToken::new());
}

/// A Fiber home and workspace in a temporary directory.
struct Env {
    root: TempDir,
}

impl Env {
    fn new(name: &str) -> Self {
        let root = TempDir::new(name);
        ::support::private_fs::create_private_dir(&root.path().join("home")).unwrap();
        std::fs::create_dir(root.path().join("workspace")).unwrap();
        Self { root }
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn workspace(&self) -> PathBuf {
        self.root.path().join("workspace")
    }

    /// A workspace file the fixture writes, proving what it received.
    fn marker(&self, name: &str) -> PathBuf {
        self.workspace().join(name)
    }

    /// Installs `fiber.test/<short>` with `extra` merged into its manifest;
    /// the process runs the fixture example in `peer` mode with `config`.
    fn install_process(&self, short: &str, extra: &Value, config: &Value) {
        let (program, argv) = ProcessFixture::command("peer", Some(config));
        let args = argv.into_iter().map(Value::String).collect::<Vec<_>>();
        let mut process = serde_json::Map::new();
        process.insert("program".to_owned(), json!(program.display().to_string()));
        process.insert("args".to_owned(), Value::Array(args));
        process.insert("exit_timeout_ms".to_owned(), json!(1000));
        let mut manifest = json!({
            "name": format!("fiber.test/{short}"),
            "version": "v1",
            "fiber": "0.1.0",
            "api": 1,
            "process": process,
        });
        for (key, value) in extra.as_object().unwrap() {
            if key == "process"
                && let (Some(into), Some(from)) = (
                    manifest
                        .get_mut("process")
                        .and_then(|process| process.as_object_mut()),
                    value.as_object(),
                )
            {
                for (inner, replacement) in from {
                    into.insert(inner.clone(), replacement.clone());
                }
                continue;
            }
            manifest
                .as_object_mut()
                .unwrap()
                .insert(key.clone(), value.clone());
        }
        let source = self.root.path().join("src").join(short);
        write(&source.join("extension.json"), &manifest.to_string());
        plan(
            &self.home(),
            &Request::Path(source),
            "0.1.0",
            &Origin::github(),
            &*FakeClock::new(),
        )
        .unwrap()
        .commit()
        .unwrap();
    }

    fn config(&self) -> Config {
        self.config_with(&[] as &[&str])
    }

    fn config_with(&self, overrides: &[&str]) -> Config {
        Config::load(Sources {
            home: self.home(),
            workspace: self.workspace(),
            project: ProjectKey::new("p").unwrap(),
            overrides: overrides
                .iter()
                .map(|override_| (*override_).to_owned())
                .collect(),
        })
        .unwrap()
    }

    /// Loads the installed extensions with `reason` as the session's latest
    /// start reason and `cursor` as the pre-start event cursor.
    fn load(&self, reason: ExtensionReason, cursor: u64) -> Arc<SessionExtensions> {
        self.load_with(&self.config(), reason, cursor)
    }

    fn load_with(
        &self,
        config: &Config,
        reason: ExtensionReason,
        cursor: u64,
    ) -> Arc<SessionExtensions> {
        self.load_with_clock(config, reason, cursor, FakeClock::new())
    }

    /// Loads on the caller's clock, so a test can move time while the load
    /// waits for a silent child.
    fn load_with_clock(
        &self,
        config: &Config,
        reason: ExtensionReason,
        cursor: u64,
        clock: Arc<FakeClock>,
    ) -> Arc<SessionExtensions> {
        let home = self.home();
        let start = StartContext {
            session_id: contract::SessionId::parse("s_0000000000000001").expect("valid session ID"),
            reason,
            workspace: self.workspace(),
            data_dirs: DataDirBases {
                home: home.clone(),
                project: ProjectKey::new("p").unwrap(),
            },
            drive: None,
            event_cursor: cursor,
        };
        let locks: Arc<dyn contract::files::PathLock> = Arc::new(NoLock);
        Arc::new(SessionExtensions::load_session_with_diagnostics(
            &home,
            config,
            clock,
            locks,
            None,
            contract::hook::StateSeed::new(),
            RepositorySet::default(),
            start,
            std::collections::BTreeSet::new(),
            None,
        ))
    }
}

fn read_marker(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).expect("the acknowledged probe writes its marker");
    serde_json::from_str(&text).expect("the marker is one JSON object")
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The first JSON object the fixture writes, waited for under a deadline:
/// the peer writes a marker once it has what the test waits for.
fn read_json_file(path: &Path, what: &str) -> Value {
    let path = path.to_path_buf();
    let watched = path.clone();
    fakes::wait_until(
        &format!("the peer to write {what}"),
        Deadline::after(WAIT),
        move || {
            std::fs::read_to_string(&watched)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .is_some()
        },
    );
    let text = std::fs::read_to_string(&path).expect("the peer writes its marker");
    serde_json::from_str(&text).expect("the marker is one JSON object")
}

/// A valid `fiber.tool` spec with `run`, as JSON: static effects, so no
/// effects function dispatches.
fn tool_spec() -> Value {
    json!({
        "description": "Probes the session.",
        "input_schema": {"type": "object"},
        "effects": {"effects": [], "reversible": true},
        "timeout": 5000,
        "run": true,
    })
}

/// A valid `after_tool` hook spec with `run`, as JSON.
fn hook_spec() -> Value {
    json!({
        "phase": "transform",
        "timeout": 5000,
        "on_failure": "blocking",
        "run": true,
    })
}

/// A valid watcher spec with `run`, as JSON.
fn watcher_spec() -> Value {
    json!({"timeout": 5000, "run": true})
}

/// Sends one registration call, then waits for its answer.
fn register(action: &str, id: &str, args: Value) -> Value {
    json!([
        {"send": {"id": id, "command": "call", "args": {"call": action, "args": args}}},
        {"read_until": {"path": "payload.command_id", "equals": id}},
    ])
}

/// The peer plan registering a tool, an `after_tool` hook and a `notice`
/// watcher, then answering tool and hook requests: the request's
/// registering command id selects the answer.
fn registry_plan(hello: &Path, tool_answer: &Path, hook_answer: &Path) -> Value {
    let tool_branch = json!([
        {"write_file": {"path": tool_answer.to_str().unwrap(), "value": {"$ref": "req"}}},
        {"send": {"id": "a-tool", "command": "reply", "args": {"request_id": {"$ref": "req.payload.request_id"}, "result": "probe-ok"}}},
    ]);
    let hook_branch = json!([
        {"write_file": {"path": hook_answer.to_str().unwrap(), "value": {"$ref": "req"}}},
        {"send": {"id": "state", "command": "call", "args": {"call": "state.set", "args": ["generation", "live"], "request_id": {"$ref": "req.payload.request_id"}}}},
        {"read_until": {"path": "payload.command_id", "equals": "state"}},
        {"send": {"id": "a-hook", "command": "reply", "args": {"request_id": {"$ref": "req.payload.request_id"}, "result": {"content": "hooked-content"}}}},
    ]);
    let command_branch = json!([
        {"write_file": {"path": hello.with_extension("command.json"), "value": {"$ref": "req"}}},
        {"send": {"id": "a-command", "command": "reply", "args": {"request_id": {"$ref": "req.payload.request_id"}, "result": "command-ok"}}},
    ]);
    let dispatch = json!([
        {"if": {"path": "req.payload.registration", "equals": "t1", "then": tool_branch, "else": [
            {"if": {"path": "req.payload.registration", "equals": "h1", "then": hook_branch, "else": [
                {"if": {"path": "req.payload.registration", "equals": "c1", "then": command_branch, "else": [
                    {"append_file": {"path": hello.with_extension("events.jsonl"), "value": {"$ref": "req"}}},
                    {"send": {"id": "a-watch", "command": "reply", "args": {"request_id": {"$ref": "req.payload.request_id"}, "result": null}}},
                ]}},
            ]}},
        ]}},
    ]);
    let serve = json!([
        {"read": {"as": "req"}},
        {"if": {"path": "req.kind", "equals": "extension_request", "then": dispatch}},
    ]);
    let mut plan = vec![
        json!({"read": {"as": "hello"}}),
        json!({"write_file": {"path": hello.to_str().unwrap(), "value": {"$ref": "hello"}}}),
    ];
    for action in register("fiber.tool", "t1", json!(["probe", tool_spec()]))
        .as_array()
        .unwrap()
    {
        plan.push(action.clone());
    }
    for action in register("fiber.hook", "h1", json!(["after_tool", hook_spec()]))
        .as_array()
        .unwrap()
    {
        plan.push(action.clone());
    }
    for action in register("fiber.watch", "w1", json!([["notice"], watcher_spec()]))
        .as_array()
        .unwrap()
    {
        plan.push(action.clone());
    }
    for action in register(
        "fiber.command",
        "c1",
        json!(["reload-probe", {"description": "Probe", "timeout": 5000, "run": true}]),
    )
    .as_array()
    .unwrap()
    {
        plan.push(action.clone());
    }
    plan.push(json!({"send": {"id": "ready1", "command": "ready"}}));
    plan.push(json!({"read": {"expect": {"kind": "command_accepted", "payload": {"command_id": "ready1"}}}}));
    plan.push(json!({"loop": serve}));
    Value::Array(plan)
}

/// A session with the registered fixture tool and hook: the peer plan, the
/// loaded set and the hello the fixture captured.
fn registered_session(
    env: &Env,
    short: &str,
    reason: ExtensionReason,
) -> (Arc<SessionExtensions>, Value) {
    let hello = env.marker(&format!("{short}-hello.json"));
    let tool_answer = env.marker(&format!("{short}-tool.json"));
    let hook_answer = env.marker(&format!("{short}-hook.json"));
    let plan = registry_plan(&hello, &tool_answer, &hook_answer);
    env.install_process(short, &json!({}), &plan);
    let session = env.load(reason, 0);
    let captured = read_json_file(&hello, "the hello line");
    (session, captured)
}

#[test]
fn reload_restarts_process_extension_and_preserves_registrations() {
    let env = Env::new("fiber-process-reload");
    let (mut session, _) = registered_session(&env, "proc", ExtensionReason::New);
    session.session_start(&contract::hook::SessionStart {
        reason: contract::hook::StartReason::Resume,
        session_id: &contract::SessionId("s_0000000000000001".into()),
        workspace: env.workspace().to_str().unwrap(),
        cancel: &CancelToken::new(),
    });
    let hello_path = env.marker("proc-hello.json");
    let event_path = hello_path.with_extension("events.jsonl");
    let mut seq = 19;
    session.deliver_line(&notice_envelope("s_0000000000000001", seq, "before reload"));
    let arguments = Map::new();
    let before_reload = session.after_tool(&AfterToolCall {
        tool: "probe",
        arguments: &arguments,
        status: CallStatus::Completed,
        content: "original",
        details: None,
        process: None,
        spilled: None,
        delivery: None,
        not_regular: false,
    });
    assert!(matches!(
        before_reload.outcome,
        contract::hook::AfterToolOutcome::Changed { .. }
    ));
    let state = session.take_change_state();
    assert_eq!(state.len(), 1, "the real hook changed live state");
    session.admit_state_lines(state);
    for generation in 1..=2 {
        let old_pids = fakes::matching(hello_path.to_str().unwrap(), WAIT).unwrap();
        assert_eq!(old_pids.len(), 1);
        std::fs::remove_file(&hello_path).unwrap();
        let reloaded = Arc::new(session.reload_repository(
            &env.home(),
            &env.config(),
            FakeClock::new(),
            Arc::new(NoLock),
            RepositorySet::default(),
            None,
        ));
        assert_eq!(reloaded.latest_reason(), ExtensionReason::Resume);
        let hello = read_json_file(&hello_path, "replacement hello");
        assert_eq!(hello["kind"], "extension_hello");
        assert_eq!(hello["payload"]["reason"], "resume");
        assert_eq!(hello["payload"]["state"]["generation"], json!("live"));
        reloaded.retire_processes(session).unwrap();
        assert!(fakes::pids_exit(&old_pids, Deadline::after(WAIT)));
        if event_path.exists() {
            std::fs::remove_file(&event_path).unwrap();
        }
        // Durable lines forwarded before the reload must not be replayed by
        // either replacement. A fresh line still reaches its restarted watcher.
        reloaded.deliver_line(&notice_envelope(
            "s_0000000000000001",
            seq,
            "already offered",
        ));
        seq += 1;
        reloaded.deliver_line(&notice_envelope("s_0000000000000001", seq, "after reload"));
        let tools = reloaded.tools();
        let (_, tool) = tools
            .iter()
            .find(|(_, tool)| tool.definition().name == "probe")
            .unwrap();
        let output = tool.run(&Map::new(), &CancelToken::new(), &Recorder::default());
        assert!(
            output.error.is_none(),
            "replacement tool answers: {:?}",
            output.error
        );
        assert_eq!(
            output.content,
            vec![contract::shapes::ContentPart::Text {
                text: "probe-ok".into()
            }]
        );
        let command_path = hello_path.with_extension("command.json");
        if command_path.exists() {
            std::fs::remove_file(&command_path).unwrap();
        }
        let release = reloaded
            .command(
                &contract::CommandId(format!("reload-{generation}")),
                "reload-probe",
                "",
            )
            .unwrap();
        release();
        let request = read_json_file(&command_path, "replacement command invocation");
        assert_eq!(request["payload"]["registration"], "c1");
        let arguments = Map::new();
        let answer = reloaded.after_tool(&AfterToolCall {
            tool: "probe",
            arguments: &arguments,
            status: CallStatus::Completed,
            content: "original",
            details: None,
            process: None,
            spilled: None,
            delivery: None,
            not_regular: false,
        });
        assert!(
            matches!(answer.outcome, contract::hook::AfterToolOutcome::Changed { content: Some(ref content), .. } if content == "hooked-content")
        );
        let text = std::fs::read_to_string(&event_path).unwrap();
        assert_eq!(
            text.lines().count(),
            1,
            "only the fresh durable line forwards: {text}"
        );
        session = reloaded;
    }
}

#[test]
fn dropping_a_session_kills_a_child_without_waiting_on_its_clock() {
    let env = Env::new("fiber-process-drop");
    let marker = env.marker("drop-child.json");
    env.install_process(
        "proc",
        &json!({}),
        &json!([
            {"read": {}},
            {"write_file": {"path": marker, "value": true}},
            {"send": {"id": "ready", "command": "ready"}},
            {"hold": {"release_on": "never"}}
        ]),
    );
    let session = env.load(ExtensionReason::New, 0);
    let pids = fakes::matching(marker.to_str().unwrap(), WAIT).unwrap();
    assert_eq!(pids.len(), 1, "the fixture child is running");
    fakes::within(
        "drop without clock advancement",
        Deadline::after(WAIT),
        move || drop(session),
    );
    assert!(fakes::pids_exit(&pids, Deadline::after(WAIT)));
}

/// An accepted old child that ignores EOF, on a frozen clock.
fn retiring_child(env: &Env) -> (Arc<SessionExtensions>, Arc<FakeClock>, Vec<u32>) {
    let marker = env.marker("retiring-child.json");
    env.install_process(
        "proc",
        &json!({}),
        &json!([
            {"read": {}},
            {"write_file": {"path": marker, "value": true}},
            {"send": {"id": "ready", "command": "ready"}},
            {"hold": {"release_on": "never"}}
        ]),
    );
    let clock = FakeClock::new();
    let old = env.load_with_clock(&env.config(), ExtensionReason::New, 0, clock.clone());
    let pids = fakes::matching(marker.to_str().unwrap(), WAIT).unwrap();
    assert_eq!(pids.len(), 1);
    (old, clock, pids)
}

#[test]
fn dropping_an_installed_set_cancels_retirement_without_clock_advancement() {
    let env = Env::new("fiber-process-retirement-drop");
    let (old, clock, pids) = retiring_child(&env);
    let installed = SessionExtensions::default();
    installed.retire_processes(old).unwrap();
    clock
        .mark_parked(
            clock.origin() + Duration::from_millis(1000),
            Deadline::after(WAIT),
        )
        .expect("the retirement worker waits on the old child's grace off-thread");
    fakes::within(
        "cancel retirement on drop",
        Deadline::after(WAIT),
        move || drop(installed),
    );
    assert!(fakes::pids_exit(&pids, Deadline::after(WAIT)));
}

#[test]
fn retiring_an_empty_set_releases_it_synchronously() {
    let old = Arc::new(SessionExtensions::default());
    let installed = SessionExtensions::default();
    installed.retire_processes(old.clone()).unwrap();
    assert_eq!(Arc::strong_count(&old), 1);
}

#[test]
fn normal_finish_joins_retirement_and_cancellation_ends_its_wait() {
    let env = Env::new("fiber-process-retirement-finish");
    let (old, clock, pids) = retiring_child(&env);
    let installed = Arc::new(SessionExtensions::default());
    installed.retire_processes(old).unwrap();
    let next = SessionExtensions::default();
    // A later reload can remove every process and still inherit a live
    // retirement worker. Session end must retain and join that chain too.
    next.retire_processes(installed).unwrap();
    let installed = next;
    clock
        .mark_parked(
            clock.origin() + Duration::from_millis(1000),
            Deadline::after(WAIT),
        )
        .expect("the retirement worker waits on the old child's grace off-thread");
    let cancel = CancelToken::new();
    let stopping = cancel.clone();
    let (sent, received) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let errors = installed.finish_processes(&stopping);
        sent.send(errors).unwrap();
        installed
    });
    assert!(
        Deadline::after(Duration::from_millis(50))
            .recv(&received)
            .is_err(),
        "normal finish waits for the retired child"
    );
    cancel.cancel();
    let errors = Deadline::after(WAIT).recv_or_fail(&received, "cancelled retirement join");
    assert_eq!(errors.len(), 1);
    assert!(fakes::pids_exit(&pids, Deadline::after(WAIT)));
    drop(worker.join().unwrap());
}

#[test]
fn reload_candidate_cannot_drive_the_session_before_installation() {
    let env = Env::new("fiber-process-reload-drive");
    let (session, _) = registered_session(&env, "proc", ExtensionReason::New);
    let drive = FakeDrive::new();
    session.drive_to(drive.clone());
    let marker = env.marker("candidate-drive.json");
    env.install_process("proc", &json!({}), &json!([
        {"read": {}},
        {"send": {"id": "candidate-drive", "command": "steer", "args": {"content": [{"type": "text", "text": "candidate"}]}}},
        {"read_until": {"path": "payload.command_id", "equals": "candidate-drive", "as": "answer"}},
        {"write_file": {"path": marker, "value": {"$ref": "answer"}}},
        {"send": {"id": "ready", "command": "ready"}},
        {"loop": [{"read": {}}]}
    ]));
    let candidate = session.reload_repository(
        &env.home(),
        &env.config(),
        FakeClock::new(),
        Arc::new(NoLock),
        RepositorySet::default(),
        None,
    );
    assert_eq!(candidate.loaded_names(), vec!["fiber.test/proc"]);
    let answer = read_json_file(&marker, "candidate driver refusal");
    assert_eq!(answer["kind"], "command_rejected");
    assert!(drive.received.lock().unwrap().is_empty());
}

#[test]
fn failed_required_process_reload_keeps_old_child_answering() {
    let env = Env::new("fiber-process-reload-failed");
    let hello = env.marker("required-hello.json");
    let plan = registry_plan(&hello, &env.marker("tool.json"), &env.marker("hook.json"));
    env.install_process("required", &json!({"process": {"required": true}}), &plan);
    let session = env.load(ExtensionReason::New, 0);
    // The replacement never sends ready, regardless of child scheduling.
    env.install_process(
        "required",
        &json!({"process": {"required": true}}),
        &json!([{"read": {}}]),
    );
    let config = env.config_with(&["extensions.\"fiber.test/required\".startup_timeout_ms=0"]);
    let replacement = session.reload_repository(
        &env.home(),
        &config,
        FakeClock::new(),
        Arc::new(NoLock),
        RepositorySet::default(),
        None,
    );
    assert!(
        !replacement
            .loaded_names()
            .contains(&"fiber.test/required".to_owned())
    );
    assert!(
        replacement
            .notices()
            .iter()
            .any(|notice| notice.code == contract::ErrorCode::ExtensionRequiredFailed)
    );
    drop(replacement);
    let tools = session.tools();
    let (_, tool) = tools
        .iter()
        .find(|(_, tool)| tool.definition().name == "probe")
        .unwrap();
    let output = tool.run(&Map::new(), &CancelToken::new(), &Recorder::default());
    assert!(
        output.error.is_none(),
        "old child answers: {:?}",
        output.error
    );
    session.finish_processes(&CancelToken::new());
}

/// A session process callback receives the real result of package-relative
/// `host.exec`, running the executable copied into the installed package.
#[test]
fn session_process_exec_resolves_package_relative_program() {
    let env = Env::new("fiber-process-host-exec");
    let source = env.root.path().join("src").join("exec");
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/session-host-exec/bin/probe");
    std::fs::create_dir_all(source.join("bin")).unwrap();
    std::fs::copy(fixture, source.join("bin/probe")).unwrap();
    // The process executable is the standard peer jig; its plan handles the
    // command callback by calling host.exec and records the actual answer.
    let exec_plan = exec_plan(&env.marker("exec-result.json"));
    env.install_process(
        "exec",
        &json!({"commands": {"probe": {"description": "Run the package probe"}}}),
        &exec_plan,
    );

    let session = env.load(ExtensionReason::New, 0);
    let release = session
        .command(&contract::CommandId("exec-command".into()), "probe", "")
        .unwrap();
    release();
    let result = read_json_file(&env.marker("exec-result.json"), "host.exec result");
    assert_eq!(result["payload"]["result"]["value"]["exit_code"], 0);
    assert_eq!(
        result["payload"]["result"]["value"]["stdout"],
        "c2Vzc2lvbi1ob3N0LWV4ZWMtcHJvYmU="
    );
    session.finish_processes(&CancelToken::new());
}

fn exec_plan(result: &Path) -> Value {
    json!([
        {"read": {}},
        {"send": {"id": "reg", "command": "call", "args": {"call": "fiber.command", "args": ["probe", {"description": "Run", "timeout": 5000, "run": true}]}}},
        {"read": {"expect": {"kind": "command_accepted", "payload": {"command_id": "reg"}}}},
        {"send": {"id": "ready", "command": "ready"}},
        {"read": {"expect": {"kind": "command_accepted", "payload": {"command_id": "ready"}}}},
        {"read_until": {"path": "kind", "equals": "extension_request", "as": "request"}},
        {"send": {"id": "host-exec", "command": "call", "args": {"call": "host.exec", "args": ["bin/probe", [], {}], "request_id": {"$ref": "request.payload.request_id"}}}},
        {"read_until": {"path": "payload.command_id", "equals": "host-exec", "as": "exec_answer"}},
        {"write_file": {"path": result.to_str().unwrap(), "value": {"$ref": "exec_answer"}}},
        {"send": {"id": "callback-answer", "command": "reply", "args": {"request_id": {"$ref": "request.payload.request_id"}, "result": "done"}}},
        {"loop": [{"read": {}}]}
    ])
}

/// A session refuses to start a process whose program escapes its package.
#[test]
fn session_process_start_refuses_package_escape() {
    let env = Env::new("fiber-process-session-escape");
    env.install_process(
        "proc",
        &json!({"process": {"program": "../outside"}}),
        &json!({}),
    );

    let session = env.load(ExtensionReason::New, 0);
    assert!(
        !session
            .loaded_names()
            .iter()
            .any(|name| name == "fiber.test/proc"),
        "the refused process extension is not loaded: {:?}",
        session.loaded_names()
    );
    assert!(
        session.notices().iter().any(|notice| {
            notice.extension.as_deref() == Some("fiber.test/proc")
                && notice.message.contains("cannot start its process")
        }),
        "the session reports the package escape: {:?}",
        session.notices()
    );
}

/// Loading starts the process package: the hello carries the session's
/// identity, reason, workspace, data directories and folded state, the
/// tool and hook register as a Lua extension's do, and both run.
#[test]
fn process_session_load_registers_tool_and_hook_with_complete_hello() {
    let env = Env::new("fiber-process-session-load");
    let (session, captured) = registered_session(&env, "proc", ExtensionReason::New);
    assert!(
        session.notices().is_empty(),
        "the load raises no notice: {:?}",
        session.notices()
    );
    // The hello is the first complete outbound line, with the session's
    // identity, why it started, its workspace, the extension's data
    // directories and its folded state.
    assert_eq!(captured["kind"], json!("extension_hello"));
    let payload = &captured["payload"];
    assert_eq!(payload["session_id"], json!("s_0000000000000001"));
    assert_eq!(payload["reason"], json!("new"));
    assert_eq!(
        payload["workspace"],
        json!(env.workspace().display().to_string())
    );
    assert_eq!(
        payload["data_dirs"]["machine"],
        json!(
            config::extension_data_dir(&env.home(), "fiber.test-proc")
                .display()
                .to_string()
        )
    );
    assert_eq!(
        payload["data_dirs"]["project"],
        json!(
            config::project_data_dir(
                &env.home(),
                &ProjectKey::new("p").unwrap(),
                "fiber.test-proc"
            )
            .display()
            .to_string()
        )
    );
    assert_eq!(payload["state"], json!({}));
    // The tool and hook register behind the same runtime adapters Lua uses.
    let tools = session.tools();
    assert!(
        tools
            .iter()
            .any(|(owner, tool)| owner == "fiber.test/proc" && tool.definition().name == "probe"),
        "the fixture tool registers: {:?}",
        tools
            .iter()
            .map(|(owner, tool)| (owner, tool.definition().name))
            .collect::<Vec<_>>()
    );
    assert!(
        session
            .registrations()
            .iter()
            .any(|hook| matches!(hook, contract::events::HookInfo::Hook { extension, point, .. } if extension == "fiber.test/proc" && point == "after_tool")),
        "the after_tool hook registers"
    );
    // The registered tool runs through the session: the fixture answers.
    let (_, tool) = tools
        .iter()
        .find(|(_, tool)| tool.definition().name == "probe")
        .unwrap();
    let cancel = CancelToken::new();
    let emit = Recorder::default();
    let output = tool.run(&Map::new(), &cancel, &emit);
    assert!(output.error.is_none(), "the tool runs: {:?}", output.error);
    let text: Vec<&str> = output
        .content
        .iter()
        .filter_map(|part| match part {
            contract::shapes::ContentPart::Text { text } => Some(text.as_str()),
            contract::shapes::ContentPart::Image { .. }
            | contract::shapes::ContentPart::Pdf(_)
            | contract::shapes::ContentPart::Unknown => None,
        })
        .collect();
    assert_eq!(text, vec!["probe-ok"]);
    // The hook visibly changes the outcome, as a Lua hook's does.
    let arguments = Map::new();
    let answer = session.after_tool(&AfterToolCall {
        tool: "probe",
        arguments: &arguments,
        status: CallStatus::Completed,
        content: "original",
        details: None,
        process: None,
        spilled: None,
        delivery: None,
        not_regular: false,
    });
    match answer.outcome {
        contract::hook::AfterToolOutcome::Changed { content, .. } => {
            assert_eq!(content.as_deref(), Some("hooked-content"));
        }
        outcome @ contract::hook::AfterToolOutcome::Unchanged
        | outcome @ contract::hook::AfterToolOutcome::Failed(_)
        | outcome @ contract::hook::AfterToolOutcome::Withheld { .. } => {
            panic!("the hook changes the outcome, not {outcome:?}")
        }
    }
    assert_eq!(answer.changed_by, vec!["fiber.test/proc".to_owned()]);
    session.finish_processes(&cancel);
}

/// A fake session model: answers every request with fixed text.
struct FakeModel;

impl contract::model::HostModel for FakeModel {
    fn call(
        &self,
        _extension: &str,
        _request: contract::model::HostModelRequest,
        _bound: contract::model::Bound,
    ) -> Result<contract::model::HostModelReply, contract::shapes::Failure> {
        Ok(contract::model::HostModelReply {
            text: "model-says-hi".to_owned(),
            tokens: contract::shapes::Tokens {
                input: 1,
                cache_read: 0,
                cache_write: Default::default(),
                output: 1,
            },
            cost: None,
        })
    }
}

/// A fake delegate starter: binds and returns a fixed job id.
struct FakeDelegate;

impl contract::extension::HostDelegate for FakeDelegate {
    fn start(
        &self,
        _extension: &str,
        _arguments: &Map<String, Value>,
        bind: &mut dyn FnMut(&contract::JobId),
    ) -> Result<contract::JobId, contract::shapes::Failure> {
        let id = contract::JobId("j_delegate".into());
        bind(&id);
        Ok(id)
    }

    fn retain(&self, _loaded: &[String]) -> usize {
        0
    }

    fn cancel(&self, _jobs: &[contract::JobId]) -> usize {
        0
    }
}

struct ProcessAsk(Arc<dyn InnerCalls>);

impl Ask for ProcessAsk {
    fn action(&self) -> contract::ActionId {
        contract::ActionId("a_process_test".to_owned())
    }

    fn answerable(&self) -> bool {
        false
    }

    fn ask(&self, _asking: Asking) -> Answered {
        Answered::NoAnswer
    }

    fn inner_calls(&self) -> Option<Arc<dyn InnerCalls>> {
        Some(Arc::clone(&self.0))
    }
}

#[derive(Default)]
struct ProcessInnerCalls;

impl InnerCalls for ProcessInnerCalls {
    fn run(
        &self,
        _extension: &str,
        _name: &str,
        _arguments: Value,
    ) -> Result<Box<contract::events::ToolCallCompleted>, String> {
        Ok(Box::new(contract::events::ToolCallCompleted {
            status: CallStatus::Completed,
            reason: None,
            error: None,
            process: None,
            content: Vec::new(),
            details: None,
            artifact: None,
            kept: None,
            changes: None,
            control: None,
            changed_by: None,
            hosts_surfaced: Vec::new(),
            provider_item: None,
            loaded: None,
            protected_paths: None,
        }))
    }
}

struct PairDelegate(std::sync::atomic::AtomicUsize);

impl contract::extension::HostDelegate for PairDelegate {
    fn start(
        &self,
        _extension: &str,
        _arguments: &Map<String, Value>,
        bind: &mut dyn FnMut(&contract::JobId),
    ) -> Result<contract::JobId, contract::shapes::Failure> {
        let next = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let id = contract::JobId(format!("j_pair_{next}"));
        bind(&id);
        Ok(id)
    }

    fn retain(&self, _loaded: &[String]) -> usize {
        0
    }

    fn cancel(&self, jobs: &[contract::JobId]) -> usize {
        jobs.len()
    }
}

/// One command recorded by the fake driver.
type DriveCall = (String, String, Map<String, Value>);

/// A fake driver: records the commands it receives and answers nothing.
struct FakeDrive {
    received: std::sync::Mutex<Vec<DriveCall>>,
}

impl FakeDrive {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            received: std::sync::Mutex::new(Vec::new()),
        })
    }
}

impl contract::extension::Drive for FakeDrive {
    fn drive(
        &self,
        extension: &str,
        command: &str,
        args: Map<String, Value>,
        answer: contract::inbox::Ack,
    ) {
        self.received
            .lock()
            .unwrap()
            .push((extension.to_owned(), command.to_owned(), args));
        (answer.0)(Ok(None));
    }
}

/// Calls one host service, then writes its answer to the marker file.
fn probe(id: &str, command: &str, args: Value, marker: &str) -> Vec<Value> {
    vec![
        json!({"send": {"id": id, "command": "call", "args": {"call": command, "args": args, "request_id": {"$ref": "req.payload.request_id"}}}}),
        json!({"read_until": {"path": "payload.command_id", "equals": id, "append_to": "acks"}}),
        json!({"write_file": {"path": marker, "value": {"$ref": "last"}}}),
    ]
}

/// The peer plan probing the installed session services: each host call's
/// answer is written to its marker file, then the tool answers.
fn services_plan(markers: &Path) -> Value {
    let marker = |name: &str| markers.join(name).to_str().unwrap().to_owned();
    let answer = json!({"send": {"id": "a-tool", "command": "reply", "args": {"request_id": {"$ref": "req.payload.request_id"}, "result": "probed"}}});
    let mut probe_body = Vec::new();
    let calls: Vec<(&str, &str, Value, String)> = vec![
        (
            "l1",
            "host.log",
            json!(["service-probe"]),
            marker("log-ack.json"),
        ),
        (
            "c1",
            "host.config.get",
            json!(["probe_key"]),
            marker("config-ack.json"),
        ),
        (
            "d1",
            "host.data_dir",
            json!(["machine"]),
            marker("data-dir-ack.json"),
        ),
        (
            "m1",
            "host.model",
            json!([{"model": "fake/model", "messages": [{"role": "user", "content": "hi"}], "max_tokens": 8}]),
            marker("model-ack.json"),
        ),
        (
            "g1",
            "host.delegate",
            json!([{}, {"timeout": 1000, "run": true}]),
            marker("delegate-ack.json"),
        ),
        (
            "t2",
            "host.tool",
            json!(["probe", {}]),
            marker("tool-ack.json"),
        ),
    ];
    for (id, command, args, file) in calls {
        probe_body.extend(probe(id, command, args, &file));
    }
    // A driver command rides a forward line, not a call: the command
    // names the driver's command directly.
    probe_body.push(json!({"send": {"id": "v1", "command": "steer", "args": {"content": [{"type": "text", "text": "hi"}]}}}));
    probe_body.push(
        json!({"read_until": {"path": "payload.command_id", "equals": "v1", "append_to": "acks"}}),
    );
    probe_body
        .push(json!({"write_file": {"path": marker("drive-ack.json"), "value": {"$ref": "last"}}}));
    probe_body.push(answer);
    let serve = json!([
        {"read": {"as": "req"}},
        {"if": {"path": "req.kind", "equals": "extension_request", "then": probe_body}},
    ]);
    let mut plan = vec![json!({"read": {"as": "hello"}})];
    for action in register("fiber.tool", "t1", json!(["probe", tool_spec()]))
        .as_array()
        .unwrap()
    {
        plan.push(action.clone());
    }
    plan.push(json!({"send": {"id": "ready1", "command": "ready"}}));
    plan.push(json!({"read": {"expect": {"kind": "command_accepted", "payload": {"command_id": "ready1"}}}}));
    plan.push(json!({"loop": serve}));
    Value::Array(plan)
}

/// Installed session services answer the process host calls, and calls
/// without a session fail with the existing sentences: the model, the
/// delegate and the driver reply through fakes, while `host.tool` with no
/// runner fails `not_available`.
#[test]
fn process_host_calls_reach_session_services_and_unset_ones_fail_closed() {
    let env = Env::new("fiber-process-host-services");
    let markers = env.workspace().join("markers");
    std::fs::create_dir_all(&markers).unwrap();
    let plan = services_plan(&markers);
    env.install_process("svc", &json!({}), &plan);
    let config =
        env.config_with(
            &["extensions.\"fiber.test/svc\".settings.probe_key=\"probe-value\""] as &[&str],
        );
    let session = env.load_with(&config, ExtensionReason::New, 0);
    assert!(
        session.notices().is_empty(),
        "the load raises no notice: {:?}",
        session.notices()
    );
    let emit = Arc::new(Recorder::default());
    session.emit_to(emit.clone());
    session.model_to(Arc::new(FakeModel));
    session.delegate_to(Arc::new(FakeDelegate));
    let drive = FakeDrive::new();
    session.drive_to(drive.clone());
    // The tool dispatch runs the fixture's probe, which exercises every
    // service above before answering.
    let tool = session
        .tools()
        .into_iter()
        .find(|(_, tool)| tool.definition().name == "probe")
        .map(|(_, tool)| tool)
        .unwrap();
    let cancel = CancelToken::new();
    let output = tool.run(&Map::new(), &cancel, &*emit);
    assert!(output.error.is_none(), "the probe runs: {:?}", output.error);
    // host.log emits through the installed emitter.
    let seen = emit.clone();
    fakes::wait_until("the status line", Deadline::after(WAIT), move || {
        seen.events().iter().any(
            |event| matches!(event, Event::ExtensionLog(log) if log.message == "service-probe"),
        )
    });
    let ack = |name: &str| read_json_file(&markers.join(name), name);
    // host.config.get reads the session's configuration.
    assert_eq!(
        ack("config-ack.json")["payload"]["result"]["value"],
        json!("probe-value")
    );
    // host.data_dir returns the extension's machine directory.
    assert_eq!(
        ack("data-dir-ack.json")["payload"]["result"]["value"],
        json!(
            config::extension_data_dir(&env.home(), "fiber.test-svc")
                .display()
                .to_string()
        )
    );
    // host.model answers through the installed session model.
    assert_eq!(
        ack("model-ack.json")["payload"]["result"]["value"]["text"],
        json!("model-says-hi")
    );
    // host.delegate answers through the installed starter.
    assert_eq!(
        ack("delegate-ack.json")["payload"]["result"]["value"],
        json!("j_delegate")
    );
    // The driver command reaches the installed driver.
    assert_eq!(ack("drive-ack.json")["kind"], json!("command_accepted"));
    let received = drive.received.lock().unwrap();
    assert!(
        received
            .iter()
            .any(|(extension, command, _)| extension == "fiber.test/svc" && command == "steer"),
        "the driver receives the command: {received:?}"
    );
    // host.tool with no runner fails closed with the existing sentence.
    assert_eq!(ack("tool-ack.json")["kind"], json!("command_rejected"));
    assert_eq!(
        ack("tool-ack.json")["payload"]["code"],
        json!("not_available")
    );
    let cancel = CancelToken::new();
    session.finish_processes(&cancel);
}

/// Sealing the session clears process model and delegate services before
/// callbacks drain, while the existing callback remains able to answer.
#[test]
fn process_host_tool_model_delegate_live_and_sealed() {
    let env = Env::new("fiber-process-host-seal");
    let markers = env.workspace().join("markers");
    std::fs::create_dir_all(&markers).unwrap();
    env.install_process("svc", &json!({}), &delegate_pair_plan(&markers));
    let config = env.config_with(&[]);
    let session = env.load_with(&config, ExtensionReason::New, 0);
    let emit = Arc::new(Recorder::default());
    session.emit_to(emit.clone());
    session.model_to(Arc::new(FakeModel));
    session.delegate_to(Arc::new(PairDelegate(std::sync::atomic::AtomicUsize::new(
        0,
    ))));
    let tool = session
        .tools()
        .into_iter()
        .find(|(_, tool)| tool.definition().name == "probe")
        .map(|(_, tool)| tool)
        .unwrap();
    let cancel = CancelToken::new();

    let ask = ProcessAsk(Arc::new(ProcessInnerCalls));
    let first = tool.run_asking(&Map::new(), &cancel, &*emit, &ask);
    assert!(
        first.error.is_none(),
        "the live probe runs: {:?}",
        first.error
    );
    let ack = |name: &str| read_json_file(&markers.join(name), name);
    assert_eq!(
        ack("model-ack.json")["payload"]["result"]["value"]["text"],
        "model-says-hi"
    );
    assert_eq!(
        ack("delegate-one.json")["payload"]["result"]["value"],
        "j_pair_1"
    );
    assert_eq!(
        ack("delegate-two.json")["payload"]["result"]["value"],
        "j_pair_2"
    );
    assert_eq!(
        ack("inner-ack.json")["payload"]["result"]["value"]["status"],
        "completed"
    );

    let finish = |job: &str, text: &str| {
        Event::DelegateFinished(contract::events::DelegateFinished {
            job_id: contract::JobId(job.to_owned()),
            text: text.to_owned(),
            artifact: None,
            artifact_absolute: None,
            questions: None,
            usage: contract::shapes::Usage::default(),
            changed_by: None,
            branches: None,
            worktree: None,
        })
    };
    let completed = |job: &str| {
        Event::JobCompleted(contract::events::JobCompleted {
            job_id: contract::JobId(job.to_owned()),
            status: contract::events::Outcome::Completed,
            error: None,
            process: None,
            output_tail: None,
            notice: None,
            changed_by: None,
            protected_paths: None,
        })
    };
    for (job, text) in [("j_pair_1", "first-result"), ("j_pair_2", "second-result")] {
        session.deliver(&finish(job, text), None);
    }
    session.deliver(&completed("j_pair_2"), None);
    let marker = markers.join("delegate-call-two.json");
    fakes::wait_until(
        "the delegate-call-two run callback",
        Deadline::after(WAIT),
        {
            let marker = marker.clone();
            move || marker.exists()
        },
    );
    let route = read_json_file(&marker, "delegate-call-two");
    assert_eq!(route["payload"]["registration"], "delegate-call-two");
    assert_eq!(route["payload"]["args"][0]["job_id"], "j_pair_2");
    assert_eq!(route["payload"]["args"][0]["text"], "second-result");

    session.deliver(&completed("j_pair_1"), None);
    let marker = markers.join("delegate-call-one.json");
    fakes::wait_until(
        "the delegate-call-one run callback",
        Deadline::after(WAIT),
        {
            let marker = marker.clone();
            move || marker.exists()
        },
    );
    let route = read_json_file(&marker, "delegate-call-one");
    assert_eq!(route["payload"]["registration"], "delegate-call-one");
    assert_eq!(route["payload"]["args"][0]["job_id"], "j_pair_1");
    assert_eq!(route["payload"]["args"][0]["text"], "first-result");

    contract::extension::ExtensionDoor::seal(session.as_ref());
    let second = tool.run_asking(&Map::new(), &cancel, &*emit, &ask);
    assert!(
        second.error.is_none(),
        "the draining probe runs: {:?}",
        second.error
    );
    assert_eq!(ack("model-ack.json")["kind"], "command_rejected");
    assert_eq!(ack("model-ack.json")["payload"]["code"], "closing");
    assert_eq!(ack("delegate-one.json")["kind"], "command_rejected");
    assert_eq!(ack("delegate-one.json")["payload"]["code"], "closing");
    assert_eq!(ack("delegate-two.json")["kind"], "command_rejected");
    assert_eq!(ack("delegate-two.json")["payload"]["code"], "closing");
    assert_eq!(
        ack("inner-ack.json")["payload"]["result"]["value"]["status"],
        "completed"
    );

    let drain = notice_envelope("s_0000000000000001", 1, "after-seal");
    let Ok(Some(drain_event)) = Event::from_envelope(&drain) else {
        panic!("the drain notice parses");
    };
    session.deliver_event(&drain_event, &drain);
    let watcher_delegate = read_marker(&markers.join("watch-delegate.json"));
    assert_eq!(watcher_delegate["kind"], "command_rejected");
    assert_eq!(watcher_delegate["payload"]["code"], "not_available");
    assert_eq!(
        watcher_delegate["payload"]["message"],
        "host.delegate: not available here"
    );
    let watcher_tool = read_marker(&markers.join("watch-tool.json"));
    assert_eq!(watcher_tool["kind"], "command_rejected");
    assert_eq!(watcher_tool["payload"]["code"], "not_available");
    assert_eq!(
        watcher_tool["payload"]["message"],
        "host.tool: called outside a running tool call"
    );

    session.finish_processes(&CancelToken::new());
}

fn delegate_pair_plan(markers: &Path) -> Value {
    let marker = |name: &str| markers.join(name).to_str().unwrap().to_owned();
    let mut callback = Vec::new();
    callback.extend(probe(
        "inner-call",
        "host.tool",
        json!(["inner", {}]),
        &marker("inner-ack.json"),
    ));
    callback.extend(probe(
        "model-call",
        "host.model",
        json!([{"model": "fake/model", "messages": [{"role": "user", "content": "hi"}], "max_tokens": 8}]),
        &marker("model-ack.json"),
    ));
    callback.extend(probe(
        "delegate-call-one",
        "host.delegate",
        json!([{"description": "one", "prompt": "one"}, {"timeout": 1000, "run": true}]),
        &marker("delegate-one.json"),
    ));
    callback.extend(probe(
        "delegate-call-two",
        "host.delegate",
        json!([{"description": "two", "prompt": "two"}, {"timeout": 1000, "run": true}]),
        &marker("delegate-two.json"),
    ));
    callback.push(json!({"send": {"id": "a-probe", "command": "reply", "args": {"request_id": {"$ref": "req.payload.request_id"}, "result": "probe-done"}}}));
    let mut watcher = Vec::new();
    watcher.extend(probe(
        "watch-delegate-call",
        "host.delegate",
        json!([{"description": "watcher", "prompt": "watcher"}, {"timeout": 1000, "run": true}]),
        &marker("watch-delegate.json"),
    ));
    watcher.extend(probe(
        "watch-tool-call",
        "host.tool",
        json!(["inner", {}]),
        &marker("watch-tool.json"),
    ));
    watcher.push(json!({"send": {"id": "a-watcher", "command": "reply", "args": {"request_id": {"$ref": "req.payload.request_id"}, "result": null}}}));
    let route = |name: &str| {
        json!([
            {"send": {"id": format!("answer-{name}"), "command": "reply", "args": {"request_id": {"$ref": "req.payload.request_id"}, "result": null}}},
            {"read_until": {"path": "payload.command_id", "equals": format!("answer-{name}")}},
            {"write_file": {"path": marker(name), "value": {"$ref": "req"}}}
        ])
    };
    let serve = json!([
        {"read": {"as": "req"}},
        {"if": {"path": "req.kind", "equals": "extension_request", "then": [
            {"if": {"path": "req.payload.registration", "equals": "t_probe", "then": callback, "else": [
                {"if": {"path": "req.payload.registration", "equals": "t_inner", "then": [
                    {"send": {"id": "a-inner", "command": "reply", "args": {"request_id": {"$ref": "req.payload.request_id"}, "result": "inner-done"}}}
                ], "else": [
                    {"if": {"path": "req.payload.registration", "equals": "delegate-call-one", "then": route("delegate-call-one.json"), "else": [
                        {"if": {"path": "req.payload.registration", "equals": "delegate-call-two", "then": route("delegate-call-two.json")}}
                    ,{"if": {"path": "req.payload.registration", "equals": "w1", "then": watcher}}
                    ]}}
                ]}}
            ]}}
        ]}}
    ]);
    let mut plan = vec![json!({"read": {"as": "hello"}})];
    for action in register("fiber.tool", "t_probe", json!(["probe", tool_spec()]))
        .as_array()
        .unwrap()
    {
        plan.push(action.clone());
    }
    for action in register("fiber.tool", "t_inner", json!(["inner", tool_spec()]))
        .as_array()
        .unwrap()
    {
        plan.push(action.clone());
    }
    for action in register("fiber.watch", "w1", json!([["notice"], watcher_spec()]))
        .as_array()
        .unwrap()
    {
        plan.push(action.clone());
    }
    plan.push(json!({"send": {"id": "ready", "command": "ready"}}));
    plan.push(json!({"read": {"expect": {"kind": "command_accepted", "payload": {"command_id": "ready"}}}}));
    plan.push(json!({"loop": serve}));
    Value::Array(plan)
}

/// The peer plan receiving session events: after `ready`, every line the
/// test forwards is written to its marker, and requests are answered.
fn events_plan(marker: &Path) -> Value {
    let answer = json!({"send": {"id": "a-watch", "command": "reply", "args": {"request_id": {"$ref": "line.payload.request_id"}, "result": null}}});
    let record =
        json!({"append_file": {"path": marker.to_str().unwrap(), "value": {"$ref": "line"}}});
    let on_request = json!([record.clone(), answer]);
    let serve = json!([
        {"read": {"as": "line"}},
        {"if": {"path": "line.kind", "equals": "extension_request", "then": on_request}},
    ]);
    let mut plan = vec![json!({"read": {"as": "hello"}})];
    for action in register("fiber.watch", "w1", json!([["notice"], watcher_spec()]))
        .as_array()
        .unwrap()
    {
        plan.push(action.clone());
    }
    plan.push(json!({"send": {"id": "ready1", "command": "ready"}}));
    plan.push(json!({"read": {"expect": {"kind": "command_accepted", "payload": {"command_id": "ready1"}}}}));
    plan.push(json!({"loop": serve}));
    Value::Array(plan)
}

fn notice_envelope(session_id: &str, seq: u64, message: &str) -> contract::Envelope {
    contract::Envelope {
        kind: contract::events::EventKind::Notice,
        session_id: contract::SessionId::parse(session_id).expect("valid session ID"),
        ts: 1_759_150_000_000 + seq,
        schema_version: contract::SCHEMA_VERSION,
        turn_id: None,
        action_id: None,
        seq: Some(contract::Seq(seq)),
        payload: json!({"code": "test_notice", "message": message})
            .as_object()
            .unwrap()
            .clone(),
    }
}

/// The session forwards every live event envelope to the process owner
/// and replays stored durable lines after hello, while ephemeral events
/// are live-only: the ephemeral envelope arrives once and never replays,
/// the two durable lines after the cursor arrive in order, and
/// redelivering either is a no-op because the cursor already covers it.
/// Each delivery carries the original envelope, with its schema version
/// and its durable `seq` — or no `seq` for the ephemeral line — rather
/// than the filtered watcher argument Lua watchers receive.
#[test]
fn process_event_stream_forwards_live_and_replays_durable_lines() {
    let env = Env::new("fiber-process-event-stream");
    let marker = env.marker("stream.jsonl");
    env.install_process("stream", &json!({}), &events_plan(&marker));
    let session = env.load(ExtensionReason::New, 7);
    // The watcher registered before ready: live events reach it.
    let first = contract::Envelope {
        kind: contract::events::EventKind::Notice,
        session_id: contract::SessionId::parse("s_0000000000000001").expect("valid session ID"),
        ts: 1_759_150_000_000,
        schema_version: contract::SCHEMA_VERSION,
        turn_id: None,
        action_id: None,
        seq: None,
        payload: json!({"code": "test_notice", "message": "live-ephemeral"})
            .as_object()
            .unwrap()
            .clone(),
    };
    let Ok(Some(first_event)) = Event::from_envelope(&first) else {
        panic!("the envelope parses");
    };
    session.deliver_event(&first_event, &first);
    // Two durable lines after the startup cursor replay in order.
    let replayed = [
        notice_envelope("s_0000000000000001", 8, "first"),
        notice_envelope("s_0000000000000001", 9, "second"),
    ];
    for line in &replayed {
        session.deliver_line(line);
    }
    // Redelivering either line is a no-op: the owner's cursor already
    // covers both, so no durable line ever forwards twice.
    for line in &replayed {
        session.deliver_line(line);
    }
    // `docs/extensions.md`, "How an extension runs" (session order is kept, and a
    // process extension keeps the same order, one item at a time);
    // `docs/events.md`, "Command acknowledgements": the fold sends before the
    // stream goes live, in `seq` order. The live envelope arrives first, then
    // the replayed pair, each exactly once.
    let watched = marker.clone();
    fakes::wait_until(
        "the three forwarded lines",
        Deadline::after(WAIT),
        move || {
            std::fs::read_to_string(&watched)
                .map(|text| text.lines().count() >= 3)
                .unwrap_or(false)
        },
    );
    // Finishing closes the child, so nothing more can arrive after this:
    // the marker must hold exactly the live event and the replayed pair.
    let cancel = CancelToken::new();
    session.finish_processes(&cancel);
    let text = std::fs::read_to_string(&marker).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let received: Vec<Value> = lines
        .iter()
        .map(|line| line["payload"]["args"][0].clone())
        .collect();
    assert_eq!(
        received,
        vec![
            serde_json::to_value(&first).unwrap(),
            serde_json::to_value(&replayed[0]).unwrap(),
            serde_json::to_value(&replayed[1]).unwrap(),
        ],
        "the live envelope first, then the replayed pair, each exactly once: {received:?}"
    );
}

/// `finish_processes` shuts every live owner down: the fixture exits when
/// its input closes, so finishing is clean and the child is reaped.
#[test]
fn process_finish_closes_each_live_owner() {
    let env = Env::new("fiber-process-finish");
    let marker = env.marker("stream.jsonl");
    env.install_process("fin", &json!({}), &events_plan(&marker));
    let session = env.load(ExtensionReason::New, 0);
    let cancel = CancelToken::new();
    let errors = session.finish_processes(&cancel);
    assert!(errors.is_empty(), "finishing is clean: {errors:?}");
    assert!(
        session.notices().is_empty(),
        "finishing raises no notice: {:?}",
        session.notices()
    );
}

/// Loads with a zero startup allowance, so the silent child misses its
/// deadline without parking the loader: the fake clock never wakes a
/// parked startup wait, so the timeout path is exercised with the
/// deadline already passed, and the wedged child is killed at once.
fn load_past_deadline(env: &Env, short: &str, required: bool) -> Arc<SessionExtensions> {
    let extra = if required {
        json!({"process": {"required": true}})
    } else {
        json!({})
    };
    env.install_process(short, &extra, &json!([{"read": {}}]));
    let config = env
        .config_with(&[&format!("extensions.\"fiber.test/{short}\".startup_timeout_ms=0") as &str]);
    env.load_with(&config, ExtensionReason::New, 0)
}

/// A required process extension whose child never readies is fatal: the
/// owner is left out and the failure is reported with the required code,
/// while an optional miss and a declined package only skip the owner.
#[test]
fn process_startup_failures_report_required_and_skip_the_rest() {
    // A child that never sends `ready`: the startup deadline passes.
    let env = Env::new("fiber-process-startup-miss");
    let session = load_past_deadline(&env, "miss", true);
    let notices = session.notices();
    assert!(
        notices.iter().any(
            |notice| notice.code == contract::ErrorCode::ExtensionRequiredFailed
                && notice.extension.as_deref() == Some("fiber.test/miss")
        ),
        "the required miss reports: {notices:?}"
    );
    assert!(
        !session
            .loaded_names()
            .contains(&"fiber.test/miss".to_owned()),
        "the missed owner is left out"
    );
    let cancel = CancelToken::new();
    session.finish_processes(&cancel);

    // The same silence from an optional package is not fatal.
    let env = Env::new("fiber-process-startup-optional");
    let session = load_past_deadline(&env, "opt", false);
    assert!(
        session
            .notices()
            .iter()
            .all(|notice| notice.code != contract::ErrorCode::ExtensionRequiredFailed),
        "the optional miss is not fatal: {:?}",
        session.notices()
    );
    assert!(
        !session
            .loaded_names()
            .contains(&"fiber.test/opt".to_owned()),
        "the optional miss is left out"
    );
    let cancel = CancelToken::new();
    session.finish_processes(&cancel);

    // A disabled package never spawns its child at all.
    let env = Env::new("fiber-process-declined");
    env.install_process("off", &json!({}), &json!([{"read": {}}]));
    let config = env.config_with(&["extensions.\"fiber.test/off\".enabled=false"] as &[&str]);
    let session = env.load_with(&config, ExtensionReason::New, 0);
    assert!(
        !session
            .loaded_names()
            .contains(&"fiber.test/off".to_owned()),
        "the declined package never loads"
    );
    let cancel = CancelToken::new();
    session.finish_processes(&cancel);
}

/// A `call` reason never starts a session extension: the contradictory
/// start leaves the owner out with a notice instead of starting a
/// sessionless child behind the session.
#[test]
fn a_call_reason_never_starts_a_session_extension() {
    let env = Env::new("fiber-process-call-reason");
    env.install_process("proc", &json!({}), &json!([{"read": {}}]));
    let session = env.load(ExtensionReason::Call, 0);
    let notices = session.notices();
    assert!(
        notices
            .iter()
            .any(|notice| notice.code == contract::ErrorCode::ExtensionFailed
                && notice.extension.as_deref() == Some("fiber.test/proc")),
        "the contradictory start reports: {notices:?}"
    );
    assert!(
        !session
            .loaded_names()
            .contains(&"fiber.test/proc".to_owned()),
        "the contradictory start is left out"
    );
    let cancel = CancelToken::new();
    session.finish_processes(&cancel);
}

/// A process extension whose child cannot spawn stays out of the loaded
/// set with the spawn failure's notice: an optional failure is not fatal,
/// while a required one reports the required code.
#[test]
fn process_spawn_failure_stays_out_with_its_notice() {
    let missing = || json!({"process": {"program": "fiber-definitely-missing-program"}});
    let env = Env::new("fiber-process-spawn-optional");
    env.install_process("broken", &missing(), &json!([]));
    let session = env.load(ExtensionReason::New, 0);
    assert!(
        !session
            .loaded_names()
            .contains(&"fiber.test/broken".to_owned()),
        "the unspawnable extension is left out"
    );
    assert!(
        session
            .notices()
            .iter()
            .any(
                |notice| notice.extension.as_deref() == Some("fiber.test/broken")
                    && notice.code != contract::ErrorCode::ExtensionRequiredFailed
            ),
        "the optional spawn failure is noticed without the required code: {:?}",
        session.notices()
    );
    session.finish_processes(&CancelToken::new());

    let env = Env::new("fiber-process-spawn-required");
    env.install_process(
        "broken",
        &json!({"process": {
            "program": "fiber-definitely-missing-program",
            "required": true,
        }}),
        &json!([]),
    );
    let session = env.load(ExtensionReason::New, 0);
    assert!(
        session.notices().iter().any(|notice| notice.code
            == contract::ErrorCode::ExtensionRequiredFailed
            && notice.extension.as_deref() == Some("fiber.test/broken")),
        "the required spawn failure reports: {:?}",
        session.notices()
    );
    assert!(
        !session
            .loaded_names()
            .contains(&"fiber.test/broken".to_owned()),
        "the required spawn failure is left out"
    );
    session.finish_processes(&CancelToken::new());
}

/// Each session folds its own state: lines one session admits never reach
/// another session's hello.
#[test]
fn process_sessions_fold_isolated_state() {
    let env = Env::new("fiber-process-state-isolation");
    let first_hello = env.marker("first-hello.json");
    let second_hello = env.marker("second-hello.json");
    let first_plan = json!([
        {"read": {"as": "hello"}},
        {"write_file": {"path": first_hello.to_str().unwrap(), "value": {"$ref": "hello"}}},
        {"send": {"id": "ready1", "command": "ready"}},
        {"read": {}},
    ]);
    env.install_process("iso", &json!({}), &first_plan);
    let first = env.load(ExtensionReason::New, 0);
    let captured = read_json_file(&first_hello, "the first hello");
    assert_eq!(captured["payload"]["state"], json!({}));
    first.admit_state_lines(vec![contract::hook::StateLine {
        extension: "fiber.test/iso".to_owned(),
        key: "k".to_owned(),
        value: Some((json!("v"), contract::events::OnFork::Latest)),
        landing: 0,
    }]);
    first.finish_processes(&CancelToken::new());
    // A second session over the same home folds nothing from the first.
    let second_plan = json!([
        {"read": {"as": "hello"}},
        {"write_file": {"path": second_hello.to_str().unwrap(), "value": {"$ref": "hello"}}},
        {"send": {"id": "ready1", "command": "ready"}},
        {"read": {}},
    ]);
    env.install_process("iso", &json!({}), &second_plan);
    let second = env.load(ExtensionReason::New, 0);
    let captured = read_json_file(&second_hello, "the second hello");
    assert_eq!(captured["payload"]["state"], json!({}));
    second.finish_processes(&CancelToken::new());
}

/// The load records the reason it started with: a fresh session starts new.
#[test]
fn process_session_load_records_its_start_reason() {
    let env = Env::new("fiber-process-start-reason");
    let marker = env.marker("reason-hello.json");
    env.install_process(
        "why",
        &json!({}),
        &json!([
            {"read": {"as": "hello"}},
            {"write_file": {"path": marker.to_str().unwrap(), "value": {"$ref": "hello"}}},
            {"send": {"id": "ready1", "command": "ready"}},
            {"read": {}},
        ]),
    );
    let session = env.load(ExtensionReason::Resume, 0);
    assert_eq!(session.latest_reason(), ExtensionReason::Resume);
    let captured = read_json_file(&marker, "the hello line");
    assert_eq!(captured["payload"]["reason"], json!("resume"));
    let cancel = CancelToken::new();
    session.finish_processes(&cancel);
}
