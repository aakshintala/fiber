//! Command-line details a socket test cannot see.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

#[allow(clippy::duplicate_mod, reason = "unit tests share the socket fixture")]
#[path = "../tests/support/mod.rs"]
mod support;

/// Tests for the `import` driver command. Each runs in a child process
/// with a private `HOME` holding fake source homes: the process
/// environment cannot be pointed at a temporary home in-process
/// (`unsafe_code` is denied), so the parent builds the person home,
/// re-runs the test with `HOME` pointing at it, and the child drives
/// the session and exits. A child panic fails the parent through its
/// exit code.
mod import_tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        reason = "test helpers; a failure is the test's"
    )]

    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use fakes::{Client, Deadline, TempDir};
    use serde_json::Value;

    use super::support::{Opened, kind, rejection, response, send, subscribe};

    /// The child's case marker: set, the test runs the named case in the
    /// child and returns, so the parent proves the dispatch against a
    /// private `HOME`.
    const CHILD: &str = "FIBER_DOORS_IMPORT_CHILD";

    /// How long a re-run child may run: opening a session and importing
    /// local files only. Twice it stays inside half of nextest's per-test
    /// timeout (`docs/testing.md`, "Waits and timeouts").
    const CHILD_WITHIN: Duration = Duration::from_secs(30);

    fn child_name() -> String {
        module_path!().split_once("::").unwrap().1.to_owned()
    }

    /// Writes `content` to `rel` under `root`, creating parents.
    fn write(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// A fake `~/.claude`: a skill, a flat command, instruction content,
    /// two mapped servers and an unmapped secret.
    fn claude_home(root: &Path) {
        write(
            root,
            ".claude/skills/review/SKILL.md",
            "---\nname: review\ndescription: Reviews code.\n---\n\nBody.\n",
        );
        write(root, ".claude/commands/greet.md", "Hello there.\n");
        write(root, ".claude/CLAUDE.md", "Be kind.\n");
        write(
            root,
            ".claude/settings.json",
            &serde_json::json!({
                "model": "opus",
                "mcpServers": {
                    "notes": {"command": "notes-server", "args": ["--fast"]},
                    "remote": {"url": "https://mcp.example.com/x"},
                },
            })
            .to_string(),
        );
        write(root, ".claude/auth.json", "{\"token\": \"x\"}\n");
    }

    /// A fake `~/.codex`: a skill, a flat prompt, instruction content, two
    /// mapped servers and a secret.
    fn codex_home(root: &Path) {
        write(
            root,
            ".codex/skills/lint/SKILL.md",
            "---\nname: lint\ndescription: Lints.\n---\n\nLint body.\n",
        );
        write(root, ".codex/prompts/plan.md", "Plan it.\n");
        write(root, ".codex/AGENTS.md", "Be thorough.\n");
        write(
            root,
            ".codex/config.toml",
            "[mcp_servers.alpha]\n\
             command = \"alpha-server\"\n\
             \n\
             [mcp_servers.beta]\n\
             url = \"https://beta.example.com/mcp\"\n",
        );
        write(root, ".codex/auth.json", "{\"token\": \"x\"}\n");
    }

    /// The accepted `result` of the `id` command.
    #[track_caller]
    fn accepted(client: &Client, id: &str) -> Value {
        let line = response(client, id);
        assert_eq!(kind(&line), "command_accepted", "{line}");
        line["payload"]["result"].clone()
    }

    /// The names the import copied, in answer order.
    fn imported(result: &Value) -> (Vec<&str>, Vec<&str>, Vec<&str>, Vec<&str>) {
        let imported = &result["imported"];
        (
            strings(&imported["skills"]),
            strings(&imported["commands"]),
            strings(&imported["instructions"]),
            strings(&imported["mcp_servers"]),
        )
    }

    fn strings(value: &Value) -> Vec<&str> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap())
            .collect()
    }

    /// Opens a session, subscribes, and runs `drive` with the client and
    /// the Fiber home. Wire assertions happen inside `run`; disk checks
    /// after `close` keep the temporary home alive through the returned
    /// holder.
    /// Opens a session, subscribes, and runs `drive` with the client and
    /// the Fiber home. Every wire and disk assertion happens inside `run`,
    /// before `close` removes the temporary home.
    #[track_caller]
    fn with_session(drive: impl FnOnce(&Client, &Path)) {
        let opened = Opened::open(Vec::new());
        let socket = opened.socket.clone();
        let home = opened.home.clone();
        opened
            .session
            .run(Vec::new(), Arc::new(|| false), move |_| {
                let client = Client::connect(&socket).unwrap();
                subscribe(&client, "sub", "summary");
                drive(&client, &home);
                Ok(())
            })
            .unwrap();
        opened.close();
    }

    /// Re-runs the current test in a child with `HOME` pointing at
    /// `person`: the child's exit code proves the case.
    #[track_caller]
    fn parent(test: &str, case: &str, person: Option<&Path>) {
        let output = fakes::rerun_prepared(
            &format!("{}::{test}", child_name()),
            &[(CHILD, case)],
            Deadline::after(CHILD_WITHIN),
            |command| match person {
                Some(dir) => {
                    command.env("HOME", dir);
                }
                None => {
                    command.env_remove("HOME");
                }
            },
        );
        assert_eq!(
            output.status.code(),
            Some(0),
            "child {case} failed: stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    /// The child's entry: the parent's `HOME` holds the fake person home
    /// the case reads.
    fn run_child(case: &str) {
        match case {
            "bare" => bare(),
            "one" => one(),
            "unknown" => unknown(),
            "failed" => failed(),
            "missing" => missing(),
            "nohome" => nohome(),
            "relative-home" => relative_home(),
            other => panic!("unknown import case {other}"),
        }
    }

    /// A bare `import` runs both sources: the accepted report names every
    /// landed item, the receipts exist, and the files match the sources.
    #[track_caller]
    fn bare() {
        with_session(|client, home| {
            let agents_skills =
                PathBuf::from(std::env::var_os("HOME").unwrap()).join(".agents/skills");
            send(client, r#"{"id":"imp","command":"import"}"#);
            let result = accepted(client, "imp");
            assert_eq!(
                imported(&result),
                (
                    vec!["review", "lint"],
                    vec!["greet", "plan"],
                    vec!["CLAUDE.md", "AGENTS.md"],
                    vec!["notes", "remote", "alpha", "beta"],
                ),
                "{result}"
            );
            let mut left: Vec<&str> = result["left_behind"]
                .as_array()
                .unwrap()
                .iter()
                .map(|left| left["item"].as_str().unwrap())
                .collect();
            left.sort();
            assert_eq!(left, vec!["auth.json", "auth.json", "settings.json model"]);
            for left in result["left_behind"].as_array().unwrap() {
                assert!(!left["reason"].as_str().unwrap().is_empty());
            }
            assert_eq!(
                std::fs::read(agents_skills.join("review/SKILL.md")).unwrap(),
                b"---\nname: review\ndescription: Reviews code.\n---\n\nBody.\n"
            );
            assert!(!home.join("skills").exists());
            assert_eq!(
                std::fs::read(home.join("CLAUDE.md")).unwrap(),
                b"Be kind.\n"
            );
            assert_eq!(
                std::fs::read(home.join("AGENTS.md")).unwrap(),
                b"Be thorough.\n"
            );
            let servers: Value =
                serde_json::from_str(&std::fs::read_to_string(home.join("config.json")).unwrap())
                    .unwrap();
            assert_eq!(
                servers.pointer("/mcp/servers/notes").unwrap(),
                &serde_json::json!({"command": "notes-server", "args": ["--fast"]})
            );
            assert_eq!(
                servers.pointer("/mcp/servers/alpha").unwrap(),
                &serde_json::json!({"command": "alpha-server"})
            );
        });
    }

    /// `{"source":"codex"}` imports only Codex: no Claude receipt, no
    /// Claude files.
    #[track_caller]
    fn one() {
        with_session(|client, home| {
            send(
                client,
                r#"{"id":"imp","command":"import","args":{"source":"codex"}}"#,
            );
            let result = accepted(client, "imp");
            assert_eq!(
                imported(&result),
                (
                    vec!["lint"],
                    vec!["plan"],
                    vec!["AGENTS.md"],
                    vec!["alpha", "beta"],
                ),
                "{result}"
            );
            let agents_skills =
                PathBuf::from(std::env::var_os("HOME").unwrap()).join(".agents/skills");
            assert!(agents_skills.join("plan/SKILL.md").exists());
            assert!(!home.join("skills").exists());
            assert!(!agents_skills.join("review").exists());
        });
    }

    /// An unknown `source` is refused `invalid_arguments` naming both
    /// sources; a non-string `source` never reaches the dispatch.
    #[track_caller]
    fn unknown() {
        with_session(|client, _| {
            send(
                client,
                r#"{"id":"bad","command":"import","args":{"source":"vim"}}"#,
            );
            assert_eq!(
                rejection(&response(client, "bad")),
                (
                    "invalid_arguments",
                    "`source` must be `claude-code` or `codex`.",
                )
            );
            send(
                client,
                r#"{"id":"unfit","command":"import","args":{"source":1}}"#,
            );
            assert_eq!(rejection(&response(client, "unfit")).0, "invalid_arguments");
            // A bad source beside an extra key stays UNFIT: the
            // structural checks run before the source-name lookup.
            send(
                client,
                r#"{"id":"misfit","command":"import","args":{"source":"vim","extra":true}}"#,
            );
            assert_eq!(
                rejection(&response(client, "misfit")),
                ("invalid_arguments", super::super::UNFIT)
            );
            send(
                client,
                r#"{"id":"extra","command":"import","args":{"future":true}}"#,
            );
            assert_eq!(rejection(&response(client, "extra")).0, "invalid_arguments");
        });
    }

    /// A failed run writes no receipt, and a retry completes: a directory
    /// where the global file goes aborts the import before anything is
    /// written, exactly as `fiber import` fails there.
    #[track_caller]
    fn failed() {
        with_session(|client, home| {
            std::fs::create_dir_all(home.join("config.json")).unwrap();
            let agents_skills =
                PathBuf::from(std::env::var_os("HOME").unwrap()).join(".agents/skills");
            assert!(!agents_skills.join("review/SKILL.md").exists());
            send(
                client,
                r#"{"id":"imp1","command":"import","args":{"source":"claude-code"}}"#,
            );
            assert_eq!(rejection(&response(client, "imp1")).0, "io_failed");
            assert!(!home.join("import-claude-code.json").exists());
            assert!(!home.join("skills").exists());
            assert!(!agents_skills.join("review/SKILL.md").exists());
            std::fs::remove_dir_all(home.join("config.json")).unwrap();
            send(
                client,
                r#"{"id":"imp2","command":"import","args":{"source":"claude-code"}}"#,
            );
            let result = accepted(client, "imp2");
            assert_eq!(imported(&result).0, vec!["review"]);
            assert!(home.join("import-claude-code.json").exists());
            assert!(agents_skills.join("review/SKILL.md").exists());
            assert!(!home.join("skills").exists());
        });
    }

    /// A missing source home imports nothing: absent paths mean nothing
    /// to import, never an error, and the receipt records the empty run.
    #[track_caller]
    fn missing() {
        with_session(|client, home| {
            send(
                client,
                r#"{"id":"imp","command":"import","args":{"source":"codex"}}"#,
            );
            let result = accepted(client, "imp");
            assert_eq!(
                imported(&result),
                (Vec::new(), Vec::new(), Vec::new(), Vec::new()),
                "{result}"
            );
            assert!(result["left_behind"].as_array().unwrap().is_empty());
            assert!(!home.join("import-codex.json").exists());
        });
    }

    #[track_caller]
    fn relative_home() {
        assert_eq!(
            std::env::var_os("HOME").as_deref(),
            Some(std::ffi::OsStr::new("relative-home"))
        );
        with_session(|client, _| {
            send(client, r#"{"id":"imp","command":"import"}"#);
            assert_eq!(
                rejection(&response(client, "imp")),
                (
                    "io_failed",
                    "HOME must be an absolute path, so the source home cannot be found.",
                )
            );
        });
    }

    #[test]
    fn relative_home_is_refused_io_failed() {
        if let Some(case) = std::env::var_os(CHILD) {
            run_child(case.to_str().unwrap());
            return;
        }
        parent(
            "relative_home_is_refused_io_failed",
            "relative-home",
            Some(Path::new("relative-home")),
        );
    }

    /// Without `HOME` the dispatch refuses `io_failed`, as `fiber import`
    /// does, rather than reading the wrong home.
    #[track_caller]
    fn nohome() {
        assert!(std::env::var_os("HOME").is_none());
        with_session(|client, _| {
            send(client, r#"{"id":"imp","command":"import"}"#);
            assert_eq!(
                rejection(&response(client, "imp")),
                (
                    "io_failed",
                    "HOME is not set, so the source home cannot be found.",
                )
            );
        });
    }

    #[test]
    fn bare_import_runs_both_sources() {
        if let Some(case) = std::env::var_os(CHILD) {
            run_child(case.to_str().unwrap());
            return;
        }
        let person = TempDir::new("fiber-import-person");
        claude_home(person.path());
        codex_home(person.path());
        parent("bare_import_runs_both_sources", "bare", Some(person.path()));
    }

    #[test]
    fn sourced_import_runs_one_source_only() {
        if let Some(case) = std::env::var_os(CHILD) {
            run_child(case.to_str().unwrap());
            return;
        }
        let person = TempDir::new("fiber-import-person");
        claude_home(person.path());
        codex_home(person.path());
        parent(
            "sourced_import_runs_one_source_only",
            "one",
            Some(person.path()),
        );
    }

    #[test]
    fn unknown_source_is_refused_naming_both_sources() {
        if let Some(case) = std::env::var_os(CHILD) {
            run_child(case.to_str().unwrap());
            return;
        }
        let person = TempDir::new("fiber-import-person");
        parent(
            "unknown_source_is_refused_naming_both_sources",
            "unknown",
            Some(person.path()),
        );
    }

    #[test]
    fn failed_import_writes_no_receipt_and_retry_completes() {
        if let Some(case) = std::env::var_os(CHILD) {
            run_child(case.to_str().unwrap());
            return;
        }
        let person = TempDir::new("fiber-import-person");
        claude_home(person.path());
        parent(
            "failed_import_writes_no_receipt_and_retry_completes",
            "failed",
            Some(person.path()),
        );
    }

    #[test]
    fn missing_source_home_imports_nothing() {
        if let Some(case) = std::env::var_os(CHILD) {
            run_child(case.to_str().unwrap());
            return;
        }
        let person = TempDir::new("fiber-import-person");
        parent(
            "missing_source_home_imports_nothing",
            "missing",
            Some(person.path()),
        );
    }

    #[test]
    fn missing_home_is_refused_io_failed() {
        if std::env::var_os(CHILD).is_some() {
            nohome();
            return;
        }
        parent("missing_home_is_refused_io_failed", "nohome", None);
    }
}

#[test]
fn reload_delivers_an_ack_that_accepts_rejects_or_closes_when_dropped() {
    use contract::ErrorCode;
    use contract::inbox::{Delivery, Rejection};
    use fakes::{Client, Deadline};
    use std::sync::Arc;
    use support::{DEADLINE, Opened, rejection, response, send};
    for answer in ["accept", "reject", "drop"] {
        let opened = Opened::open(Vec::new());
        let socket = opened.socket.clone();
        opened
            .session
            .run(Vec::new(), Arc::new(|| false), move |inbox| {
                let client = Client::connect(&socket).unwrap();
                send(
                    &client,
                    r#"{"id":"sub","command":"subscribe","args":{"level":"summary"}}"#,
                );
                send(&client, r#"{"id":"reload","command":"reload"}"#);
                let Delivery::Reload(ack) = Deadline::after(DEADLINE)
                    .recv(&inbox)
                    .expect("reload reached the inbox")
                else {
                    panic!("reload delivery");
                };
                match answer {
                    "accept" => ack.0(Ok(None)),
                    "reject" => ack.0(Err(Rejection {
                        code: ErrorCode::ConfigInvalid,
                        message: "bad config file".into(),
                    })),
                    _ => drop(ack),
                }
                let line = response(&client, "reload");
                match answer {
                    "accept" => {
                        assert_eq!(support::kind(&line), "command_accepted");
                        assert!(line["payload"].get("result").is_none());
                    }
                    "reject" => assert_eq!(rejection(&line), ("config_invalid", "bad config file")),
                    _ => assert_eq!(rejection(&line).0, "closing"),
                }
                send(
                    &client,
                    r#"{"id":"args","command":"reload","args":{"unexpected":true}}"#,
                );
                assert_eq!(rejection(&response(&client, "args")).0, "invalid_arguments");
                Ok(())
            })
            .unwrap();
        opened.close();
    }
}

#[test]
fn mcp_servers_answers_the_installed_snapshot_rows() {
    use contract::events::{McpServerLayer, McpServerRow, McpServerState};
    use fakes::Client;
    use std::sync::Arc;
    use support::{Opened, response, send};
    let rows = vec![
        McpServerRow {
            name: "down".into(),
            layer: McpServerLayer::Global,
            state: McpServerState::Failed,
            reason: "boom".into(),
            tools: Some(0),
            approved: true,
            auth_url: None,
        },
        McpServerRow {
            name: "remote".into(),
            layer: McpServerLayer::Repository,
            state: McpServerState::NeedsLogin,
            reason: "log in".into(),
            tools: Some(3),
            approved: false,
            auth_url: Some("https://auth.example/authorize".into()),
        },
    ];
    let opened = Opened::open(Vec::new());
    let socket = opened.socket.clone();
    opened
        .session
        .mcp_servers(Arc::new(move |_tools| Ok(rows.clone())));
    opened
        .session
        .run(Vec::new(), Arc::new(|| false), move |_inbox| {
            let client = Client::connect(&socket).unwrap();
            send(
                &client,
                r#"{"id":"sub","command":"subscribe","args":{"level":"summary"}}"#,
            );
            send(&client, r#"{"id":"list","command":"mcp_servers"}"#);
            let line = response(&client, "list");
            assert_eq!(support::kind(&line), "command_accepted");
            assert_eq!(
                line["payload"]["result"]["servers"],
                serde_json::json!([
                    {
                        "name": "down",
                        "layer": "global",
                        "state": "failed",
                        "reason": "boom",
                        "tools": 0,
                        "approved": true,
                    },
                    {
                        "name": "remote",
                        "layer": "repository",
                        "state": "needs-login",
                        "reason": "log in",
                        "tools": 3,
                        "approved": false,
                        "auth_url": "https://auth.example/authorize",
                    },
                ])
            );
            Ok(())
        })
        .unwrap();
    opened.close();
}

/// The installed hooks seam answers `hooks` with its rows through the
/// client dispatch: without the seam the command is unknown, so replacing
/// the gate lookup with `None` would refuse it, and the rows it returns
/// are the seam's.
struct RowsHooks;

impl contract::hook::Hooks for RowsHooks {
    fn after_tool(
        &self,
        _call: &contract::hook::AfterToolCall<'_>,
    ) -> contract::hook::AfterToolAnswer {
        contract::hook::AfterToolAnswer {
            outcome: contract::hook::AfterToolOutcome::Unchanged,
            changed_by: Vec::new(),
            notices: Vec::new(),
        }
    }

    fn before_tool(
        &self,
        _call: &contract::hook::BeforeToolCall<'_>,
    ) -> contract::hook::BeforeToolAnswer {
        contract::hook::BeforeToolAnswer {
            outcome: contract::hook::BeforeToolOutcome::Unchanged,
            notices: Vec::new(),
        }
    }

    fn check_tool(
        &self,
        _call: &contract::hook::BeforeToolCall<'_>,
    ) -> contract::hook::CheckAnswer {
        contract::hook::CheckAnswer {
            outcome: contract::hook::CheckOutcome::Passed,
            notices: Vec::new(),
        }
    }

    fn before_message(
        &self,
        _message: &contract::hook::BeforeMessage<'_>,
    ) -> contract::hook::BeforeMessageAnswer {
        contract::hook::BeforeMessageAnswer {
            outcome: contract::hook::BeforeMessageOutcome::Passed {
                replaced: None,
                context: Vec::new(),
            },
            notices: Vec::new(),
        }
    }

    fn session_start(
        &self,
        _start: &contract::hook::SessionStart<'_>,
    ) -> contract::hook::ContextAnswer {
        contract::hook::ContextAnswer {
            outcome: contract::hook::ContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }

    fn turn_start(&self, _turn: &contract::hook::TurnStart<'_>) -> contract::hook::ContextAnswer {
        contract::hook::ContextAnswer {
            outcome: contract::hook::ContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }

    fn before_model_call(
        &self,
        _call: &contract::hook::BeforeModelCall<'_>,
    ) -> contract::hook::CheckAnswer {
        contract::hook::CheckAnswer {
            outcome: contract::hook::CheckOutcome::Passed,
            notices: Vec::new(),
        }
    }

    fn turn_end(&self, _end: &contract::hook::TurnEnd<'_>) -> contract::hook::ContextAnswer {
        contract::hook::ContextAnswer {
            outcome: contract::hook::ContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }

    fn before_compaction(
        &self,
        _compaction: &contract::hook::BeforeCompaction<'_>,
    ) -> contract::hook::BeforeCompactionAnswer {
        fakes::no_note()
    }

    fn deliver_to(&self, _inbox: std::sync::mpsc::Sender<contract::inbox::Delivery>) {}

    fn registrations(&self) -> Vec<contract::events::HookInfo> {
        vec![
            contract::events::HookInfo::Hook {
                extension: "ext".into(),
                entry: None,
                point: "before_tool".into(),
                on_failure: "blocking".into(),
                phase: None,
            },
            contract::events::HookInfo::Watcher {
                extension: "ext".into(),
                entry: None,
                kinds: vec!["turn_completed".into()],
            },
        ]
    }
}

#[test]
fn hooks_answers_the_installed_seam_rows() {
    use fakes::Client;
    use std::sync::Arc;
    use support::{Opened, response, send};
    let opened = Opened::open(Vec::new());
    let socket = opened.socket.clone();
    opened.session.hooks(Arc::new(RowsHooks));
    opened
        .session
        .run(Vec::new(), Arc::new(|| false), move |_inbox| {
            let client = Client::connect(&socket).unwrap();
            send(
                &client,
                r#"{"id":"sub","command":"subscribe","args":{"level":"summary"}}"#,
            );
            send(&client, r#"{"id":"list","command":"hooks"}"#);
            let line = response(&client, "list");
            assert_eq!(support::kind(&line), "command_accepted");
            // The `hooks` result shape follows (`docs/events.md`, "`command_accepted`").
            assert_eq!(
                line["payload"]["result"]["hooks"],
                serde_json::json!([
                    {
                        "kind": "hook",
                        "extension": "ext",
                        "point": "before_tool",
                        "on_failure": "blocking",
                    },
                    {
                        "kind": "watcher",
                        "extension": "ext",
                        "kinds": ["turn_completed"],
                    },
                ])
            );
            Ok(())
        })
        .unwrap();
    opened.close();
}

#[test]
fn mcp_login_answers_on_its_thread_without_holding_the_reader() {
    use fakes::Client;
    use std::sync::Arc;
    use support::{Opened, response, send};
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = std::sync::Mutex::new(held);
    let (entered_tx, entered) = std::sync::mpsc::channel::<()>();
    let opened = Opened::open(Vec::new());
    let socket = opened.socket.clone();
    opened
        .session
        .mcp_servers(Arc::new(move |_tools| Ok(Vec::new())));
    opened.session.mcp_login(Arc::new(move |_server, _deliver| {
        entered_tx.send(()).unwrap();
        held.lock().unwrap().recv().unwrap();
        Ok(())
    }));
    opened
        .session
        .run(Vec::new(), Arc::new(|| false), move |_inbox| {
            let client = Client::connect(&socket).unwrap();
            send(
                &client,
                r#"{"id":"sub","command":"subscribe","args":{"level":"summary"}}"#,
            );
            send(
                &client,
                r#"{"id":"first","command":"mcp_login","args":{"server":"remote"}}"#,
            );
            // The login parks on its own thread; the reader still
            // answers other commands while it waits.
            entered.recv().unwrap();
            send(&client, r#"{"id":"list","command":"mcp_servers"}"#);
            let list = response(&client, "list");
            assert_eq!(support::kind(&list), "command_accepted", "{list}");
            release.send(()).unwrap();
            assert_eq!(
                support::kind(&response(&client, "first")),
                "command_accepted"
            );
            Ok(())
        })
        .unwrap();
    opened.close();
}

#[test]
fn mcp_login_maps_a_busy_failure_to_a_busy_rejection() {
    use contract::ErrorCode;
    use fakes::Client;
    use std::sync::Arc;
    use support::{Opened, rejection, response, send};
    let opened = Opened::open(Vec::new());
    let socket = opened.socket.clone();
    opened.session.mcp_login(Arc::new(|_server, _deliver| {
        Err(contract::shapes::Failure {
            code: ErrorCode::Busy,
            message: "in flight".into(),
            retry_after_ms: None,
            provider: None,
        })
    }));
    opened
        .session
        .run(Vec::new(), Arc::new(|| false), move |_inbox| {
            let client = Client::connect(&socket).unwrap();
            send(
                &client,
                r#"{"id":"sub","command":"subscribe","args":{"level":"summary"}}"#,
            );
            send(
                &client,
                r#"{"id":"again","command":"mcp_login","args":{"server":"remote"}}"#,
            );
            assert_eq!(
                rejection(&response(&client, "again")),
                ("busy", "in flight")
            );
            Ok(())
        })
        .unwrap();
    opened.close();
}

#[test]
fn mcp_login_maps_unknown_and_unapproved_servers() {
    use contract::ErrorCode;
    use fakes::Client;
    use std::sync::Arc;
    use support::{Opened, rejection, response, send};
    let opened = Opened::open(Vec::new());
    let socket = opened.socket.clone();
    opened.session.mcp_login(Arc::new(|server, _deliver| {
        if server == "repo" {
            return Err(contract::shapes::Failure {
                code: ErrorCode::McpServerUnapproved,
                message: "`repo` is declared by the repository but not approved; run `fiber approve` in the repository.".into(),
                retry_after_ms: None,
                provider: None,
            });
        }
        Err(contract::shapes::Failure {
            code: ErrorCode::InvalidArguments,
            message: format!("unknown server `{server}`"),
            retry_after_ms: None,
            provider: None,
        })
    }));
    opened
        .session
        .run(Vec::new(), Arc::new(|| false), move |_inbox| {
            let client = Client::connect(&socket).unwrap();
            send(
                &client,
                r#"{"id":"sub","command":"subscribe","args":{"level":"summary"}}"#,
            );
            send(
                &client,
                r#"{"id":"nope","command":"mcp_login","args":{"server":"nope"}}"#,
            );
            assert_eq!(
                rejection(&response(&client, "nope")),
                ("invalid_arguments", "unknown server `nope`")
            );
            send(
                &client,
                r#"{"id":"unapproved","command":"mcp_login","args":{"server":"repo"}}"#,
            );
            let denied = response(&client, "unapproved");
            let (code, message) = rejection(&denied);
            assert_eq!(code, "mcp_server_unapproved");
            assert!(message.contains("fiber approve"), "{message}");
            Ok(())
        })
        .unwrap();
    opened.close();
}

#[test]
fn mcp_reconnect_delivers_the_server_to_the_inbox() {
    use contract::inbox::Delivery;
    use fakes::{Client, Deadline};
    use std::sync::Arc;
    use support::{DEADLINE, Opened, response, send};
    let opened = Opened::open(Vec::new());
    let socket = opened.socket.clone();
    opened
        .session
        .run(Vec::new(), Arc::new(|| false), move |inbox| {
            let client = Client::connect(&socket).unwrap();
            send(
                &client,
                r#"{"id":"sub","command":"subscribe","args":{"level":"summary"}}"#,
            );
            send(
                &client,
                r#"{"id":"again","command":"mcp_reconnect","args":{"server":"flaky"}}"#,
            );
            let Delivery::McpReconnect(args, ack) = Deadline::after(DEADLINE)
                .recv(&inbox)
                .expect("the reconnect arrives")
            else {
                panic!("mcp_reconnect delivers");
            };
            assert_eq!(args.server, "flaky");
            ack.0(Ok(None));
            assert_eq!(
                support::kind(&response(&client, "again")),
                "command_accepted"
            );
            Ok(())
        })
        .unwrap();
    opened.close();
}

#[test]
fn until_carries_the_shared_must_succeed_bound() {
    assert_eq!(
        support::UNTIL,
        fakes::MUST_SUCCEED_WITHIN,
        "until's whole-wait bound matches the shared must-succeed bound"
    );
    assert_eq!(
        contract::keeper::LIFELINE_QUERY_BOUND,
        support::UNTIL,
        "keeper queries keep the existing bounded-check interval"
    );
}

/// Tests for the session-socket attribution boundary: the session-process
/// pids on the peer walk, foreign-owner skipping without argument reads,
/// and the unreadable pid in an incomplete walk.
mod attribution_tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        reason = "test helpers; a failure is the test's"
    )]

    use super::super::{
        Attribution, FromSessionRefusal, attribute_peer as attribute_peer_clocked,
        attribute_peer_until as attribute_peer_until_clocked, command_attribution,
        from_session_message, hub_pid_for, take_forwarded_peer_pid, unreadable_target_message,
    };

    fn attribute_peer(
        peer: Result<support::peer::Pid, support::peer::PeerCredentialError>,
        read: &dyn support::peer::ProcessRead,
    ) -> Attribution {
        attribute_peer_clocked(peer, read, support::clock::Manual::new().as_ref())
    }

    fn attribute_peer_until(
        peer: Result<support::peer::Pid, support::peer::PeerCredentialError>,
        boundary: Option<support::peer::Pid>,
        read: &dyn support::peer::ProcessRead,
    ) -> Attribution {
        attribute_peer_until_clocked(peer, boundary, read, support::clock::Manual::new().as_ref())
    }

    fn ask_argv() -> Vec<Vec<u8>> {
        ["/path/to/fiber", "ask", "--prompt=hi"]
            .iter()
            .map(|word| word.as_bytes().to_vec())
            .collect()
    }

    fn extension_case_argv() -> Vec<Vec<u8>> {
        ["/path/to/fiber", "extension-case", "casefile"]
            .iter()
            .map(|word| word.as_bytes().to_vec())
            .collect()
    }

    /// An `ask` or `extension-case` above the peer marks it without any
    /// session id: the shared predicate recognizes the session host.
    fn host_walk(argv: Vec<Vec<u8>>) -> PeerScript {
        PeerScript {
            current: support::peer::EffectiveUid(1000),
            parents: [
                (support::peer::Pid(10), support::peer::Pid(20)),
                (support::peer::Pid(20), support::peer::Pid(1)),
                (support::peer::Pid(1), support::peer::Pid(0)),
            ]
            .into_iter()
            .collect(),
            euids: [
                (support::peer::Pid(20), support::peer::EffectiveUid(1000)),
                (support::peer::Pid(1), support::peer::EffectiveUid(1000)),
            ]
            .into_iter()
            .collect(),
            argvs: [
                (support::peer::Pid(20), argv),
                (support::peer::Pid(1), vec![b"/sbin/init".to_vec()]),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn ask_argv_on_the_caller_walk_marks_the_session_process_pid() {
        let attribution = attribute_peer(
            Ok(support::peer::Pid(10)),
            &fakes::process_read::ProcessReadScript::scripted(host_walk(ask_argv())),
        );
        let Attribution::Local {
            session_process_pids,
            ..
        } = attribution
        else {
            panic!("an ask descendant is a local session-caller peer");
        };
        assert!(session_process_pids.contains(&support::peer::Pid(20)));
    }

    #[test]
    fn extension_case_argv_on_the_caller_walk_marks_the_session_process_pid() {
        let attribution = attribute_peer(
            Ok(support::peer::Pid(10)),
            &fakes::process_read::ProcessReadScript::scripted(host_walk(extension_case_argv())),
        );
        let Attribution::Local {
            session_process_pids,
            ..
        } = attribution
        else {
            panic!("an extension-case descendant is a local session-caller peer");
        };
        assert!(session_process_pids.contains(&support::peer::Pid(20)));
    }

    type PeerScript = fakes::process_read::ScriptedReads;

    fn session_argv(id: &str) -> Vec<Vec<u8>> {
        [
            "/path/to/fiber",
            "session",
            &format!("--id={id}"),
            "--workspace=/w",
        ]
        .iter()
        .map(|word| word.as_bytes().to_vec())
        .collect()
    }

    fn two_hub_tree() -> PeerScript {
        PeerScript {
            current: support::peer::EffectiveUid(1000),
            parents: [
                (support::peer::Pid(10), support::peer::Pid(20)),
                (support::peer::Pid(20), support::peer::Pid(30)),
                (support::peer::Pid(30), support::peer::Pid(40)),
                (support::peer::Pid(40), support::peer::Pid(1)),
                (support::peer::Pid(1), support::peer::Pid(0)),
            ]
            .into_iter()
            .collect(),
            euids: [
                (support::peer::Pid(20), support::peer::EffectiveUid(1000)),
                (support::peer::Pid(30), support::peer::EffectiveUid(1000)),
                (support::peer::Pid(40), support::peer::EffectiveUid(1000)),
                (support::peer::Pid(1), support::peer::EffectiveUid(0)),
            ]
            .into_iter()
            .collect(),
            argvs: [
                (support::peer::Pid(20), session_argv("s_0123456789abcdef")),
                (support::peer::Pid(30), vec![b"/bin/sh".to_vec()]),
                (support::peer::Pid(40), session_argv("s_fedcba9876543210")),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn bounded_walk_counts_only_session_processes_before_its_hub() {
        let opened = super::support::Opened::open(Vec::new());
        let gate = std::sync::Arc::clone(opened.session.gate_for_test());
        *::support::lock(&gate.hub_pid) = Some(support::peer::Pid(30));
        *::support::lock(&gate.test_read) = Some(std::sync::Arc::new(
            fakes::process_read::ProcessReadScript::scripted(two_hub_tree()),
        ));
        let caller = Attribution::Local {
            peer_pid: support::peer::Pid(10),
            session_process_pids: vec![support::peer::Pid(20), support::peer::Pid(40)],
        };
        let Attribution::Local {
            session_process_pids,
            ..
        } = command_attribution(&gate, Some(&caller), "prompt", false).unwrap()
        else {
            panic!("a complete boundary walk is local");
        };
        assert_eq!(session_process_pids, [support::peer::Pid(20)]);
        assert_eq!(
            command_attribution(&gate, Some(&caller), "reply", true),
            Some(Attribution::Local {
                peer_pid: support::peer::Pid(10),
                session_process_pids: vec![support::peer::Pid(20)],
            }),
            "approval attribution remains bounded by a known hub"
        );
        let incomplete = Attribution::Incomplete {
            peer_pid: None,
            pid: None,
            peer_error: Some("credential failed".to_owned()),
            walk: None,
        };
        assert_eq!(
            command_attribution(&gate, Some(&incomplete), "prompt", false),
            Some(incomplete)
        );
        drop(gate);
        opened.close();
    }

    #[test]
    fn a_missing_hub_does_not_attribute_sessions_from_an_unknown_hub() {
        let opened = super::support::Opened::open(Vec::new());
        let gate = std::sync::Arc::clone(opened.session.gate_for_test());
        *::support::lock(&gate.hub_pid) = None;
        let caller = Attribution::Local {
            peer_pid: support::peer::Pid(10),
            session_process_pids: vec![support::peer::Pid(20), support::peer::Pid(40)],
        };
        assert_eq!(
            command_attribution(&gate, Some(&caller), "prompt", false),
            Some(Attribution::Local {
                peer_pid: support::peer::Pid(10),
                session_process_pids: Vec::new(),
            })
        );
        assert_eq!(
            command_attribution(&gate, Some(&caller), "reply", true),
            Some(caller.clone()),
            "approval attribution survives when the hub boundary is unavailable"
        );
        drop(gate);
        opened.close();
    }

    #[test]
    fn a_late_hub_identity_is_cached_for_command_attribution() {
        let opened = super::support::Opened::open(Vec::new());
        let gate = std::sync::Arc::clone(opened.session.gate_for_test());
        *::support::lock(&gate.hub_pid) = None;
        let run = gate.home.join("run");
        std::fs::create_dir_all(&run).unwrap();
        let listener = std::os::unix::net::UnixListener::bind(run.join("hub")).unwrap();
        let hub_pid = support::peer::Pid(std::process::id());

        assert_eq!(hub_pid_for(&gate), Some(hub_pid));
        drop(listener);
        assert_eq!(hub_pid_for(&gate), Some(hub_pid));

        drop(gate);
        opened.close();
    }

    #[test]
    fn a_complete_boundary_miss_has_no_session_attribution() {
        let read = PeerScript {
            current: support::peer::EffectiveUid(1000),
            parents: [
                (support::peer::Pid(10), support::peer::Pid(20)),
                (support::peer::Pid(20), support::peer::Pid(1)),
                (support::peer::Pid(1), support::peer::Pid(0)),
            ]
            .into_iter()
            .collect(),
            euids: [
                (support::peer::Pid(20), support::peer::EffectiveUid(1000)),
                (support::peer::Pid(1), support::peer::EffectiveUid(0)),
            ]
            .into_iter()
            .collect(),
            argvs: [(support::peer::Pid(20), session_argv("s_0123456789abcdef"))]
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let Attribution::Local {
            session_process_pids,
            ..
        } = attribute_peer_until(
            Ok(support::peer::Pid(10)),
            Some(support::peer::Pid(30)),
            &fakes::process_read::ProcessReadScript::scripted(read),
        )
        else {
            panic!("a complete boundary miss remains local");
        };
        assert!(session_process_pids.is_empty());
    }

    #[test]
    fn a_missing_session_hub_boundary_fails_closed() {
        let attribution = attribute_peer_until(
            Ok(support::peer::Pid(10)),
            None,
            &fakes::process_read::ProcessReadScript::scripted(PeerScript::default()),
        );
        assert!(matches!(attribution, Attribution::Incomplete { .. }));
    }

    #[test]
    fn non_json_without_forwarded_marker_is_left_untouched() {
        let bytes = b"plain text that is not json and has no marker at all";
        let temp = fakes::TempDir::new("d");
        assert_eq!(
            take_forwarded_peer_pid(bytes, temp.path(), None, None),
            Ok(None)
        );
    }

    #[test]
    fn forwarded_peer_pid_is_stripped_only_from_the_session_hub() {
        let bytes = br#"{"id":"c_1","command":"prompt","__fiber_caller_pid":10}"#;
        let temp = fakes::TempDir::new("d");
        let home = temp.path();
        let run = home.join("run");
        std::fs::create_dir_all(&run).unwrap();
        let hub_pid = support::peer::Pid(std::process::id());
        let _hub = std::os::unix::net::UnixListener::bind(run.join("hub")).unwrap();
        let (line, peer_pid, hub_pid) =
            take_forwarded_peer_pid(bytes, home, Some(hub_pid), Some(hub_pid))
                .unwrap()
                .unwrap();
        assert_eq!(peer_pid, support::peer::Pid(10));
        assert_eq!(hub_pid, support::peer::Pid(std::process::id()));
        let value: serde_json::Value = serde_json::from_slice(&line).unwrap();
        assert!(value.get("__fiber_caller_pid").is_none());
        assert_eq!(value["command"], "prompt");
    }

    #[test]
    fn a_recorded_hub_match_authenticates_without_reopening_the_hub_socket() {
        let bytes = br#"{"id":"c_1","command":"prompt","__fiber_caller_pid":10}"#;
        let temp = fakes::TempDir::new("d");
        let hub_pid = support::peer::Pid(30);
        assert!(!temp.path().join("run/hub").exists());

        let (_, forwarded_pid, authenticated_hub_pid) =
            take_forwarded_peer_pid(bytes, temp.path(), Some(hub_pid), Some(hub_pid))
                .unwrap()
                .expect("the recorded hub matches the kernel-reported socket peer");
        assert_eq!(forwarded_pid, support::peer::Pid(10));
        assert_eq!(authenticated_hub_pid, hub_pid);
    }

    #[test]
    fn a_stale_recorded_hub_uses_the_kernel_authenticated_hub_identity() {
        let bytes = br#"{"id":"c_1","command":"prompt","__fiber_caller_pid":10}"#;
        let temp = fakes::TempDir::new("d");
        let run = temp.path().join("run");
        std::fs::create_dir_all(&run).unwrap();
        let socket_peer_pid = support::peer::Pid(std::process::id());
        let recorded_hub_pid = support::peer::Pid(socket_peer_pid.0.checked_add(1).unwrap());
        let _hub = std::os::unix::net::UnixListener::bind(run.join("hub")).unwrap();

        let (_, forwarded_pid, authenticated_hub_pid) = take_forwarded_peer_pid(
            bytes,
            temp.path(),
            Some(recorded_hub_pid),
            Some(socket_peer_pid),
        )
        .unwrap()
        .expect("the hub socket authenticates the caller's recorded hub");
        assert_eq!(forwarded_pid, support::peer::Pid(10));
        assert_eq!(authenticated_hub_pid, socket_peer_pid);
    }

    #[test]
    fn a_non_hub_session_client_gets_malformed_for_a_forwarded_peer_pid() {
        use std::sync::Arc;

        use super::support::{Opened, next, send};

        let opened = Opened::open(Vec::new());
        let socket_peer = support::peer::Pid(std::process::id());
        let read = PeerScript {
            current: support::peer::EffectiveUid(1000),
            parents: [
                (socket_peer, support::peer::Pid(1)),
                (support::peer::Pid(1), support::peer::Pid(0)),
            ]
            .into_iter()
            .collect(),
            euids: [
                (socket_peer, support::peer::EffectiveUid(1000)),
                (support::peer::Pid(1), support::peer::EffectiveUid(1000)),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        *opened.session.gate_for_test().test_read.lock().unwrap() = Some(Arc::new(
            fakes::process_read::ProcessReadScript::scripted(read),
        ));

        opened.run(|opened, _| {
            let client = fakes::Client::connect(&opened.socket).unwrap();
            send(
                &client,
                r#"{"id":"c_1","command":"subscribe","args":{"level":"summary"},"__fiber_caller_pid":10}"#,
            );
            let rejected = next(&client);
            assert_eq!(rejected["kind"], "command_rejected");
            assert_eq!(rejected["payload"]["code"], "malformed");
            Ok(())
        });
    }

    #[test]
    fn a_non_hub_peer_cannot_supply_a_forwarded_peer_pid() {
        let bytes = br#"{"id":"c_1","command":"prompt","__fiber_caller_pid":10}"#;
        let temp = fakes::TempDir::new("d");
        let home = temp.path();
        let run = home.join("run");
        std::fs::create_dir_all(&run).unwrap();
        let _hub = std::os::unix::net::UnixListener::bind(run.join("hub")).unwrap();
        let hub_pid = support::peer::Pid(std::process::id());
        let fake_peer_pid = support::peer::Pid(hub_pid.0.checked_add(1).unwrap());
        assert!(take_forwarded_peer_pid(bytes, home, Some(hub_pid), Some(fake_peer_pid)).is_err());
    }

    #[test]
    fn a_forwarded_peer_can_be_authenticated_when_the_hub_appears_late() {
        let bytes = br#"{"id":"c_1","command":"prompt","__fiber_caller_pid":10}"#;
        let temp = fakes::TempDir::new("d");
        let home = temp.path();
        let run = home.join("run");
        std::fs::create_dir_all(&run).unwrap();
        let peer_pid = support::peer::Pid(std::process::id());
        let recorded_hub_pid = None;

        assert!(!run.join("hub").exists());
        let _hub = std::os::unix::net::UnixListener::bind(run.join("hub")).unwrap();
        let forwarded = take_forwarded_peer_pid(bytes, home, recorded_hub_pid, Some(peer_pid))
            .unwrap()
            .expect("the socket peer matches the hub started after the session");
        assert_eq!(forwarded.1, support::peer::Pid(10));
        assert_eq!(forwarded.2, peer_pid);
        let value: serde_json::Value = serde_json::from_slice(&forwarded.0).unwrap();
        assert!(value.get("__fiber_caller_pid").is_none());
    }

    #[test]
    fn a_missing_recorded_hub_makes_a_forwarded_peer_pid_malformed() {
        let bytes = br#"{"id":"c_1","command":"prompt","__fiber_caller_pid":10}"#;
        let temp = fakes::TempDir::new("d");
        let home = temp.path();
        assert!(take_forwarded_peer_pid(bytes, home, None, Some(support::peer::Pid(30)),).is_err());
    }

    #[test]
    fn a_malformed_forwarded_peer_pid_is_rejected() {
        let bytes = br#"{"id":"c_1","command":"prompt","__fiber_caller_pid":0}"#;
        let temp = fakes::TempDir::new("d");
        let home = temp.path();
        assert!(
            take_forwarded_peer_pid(
                bytes,
                home,
                Some(support::peer::Pid(30)),
                Some(support::peer::Pid(30)),
            )
            .is_err()
        );
    }

    #[test]
    fn the_walk_collects_session_hosts() {
        let id = "s_0123456789abcdef";
        let read = PeerScript {
            current: support::peer::EffectiveUid(1000),
            parents: [
                (support::peer::Pid(10), support::peer::Pid(20)),
                (support::peer::Pid(20), support::peer::Pid(30)),
                (support::peer::Pid(30), support::peer::Pid(1)),
                (support::peer::Pid(1), support::peer::Pid(0)),
            ]
            .into_iter()
            .collect(),
            euids: [
                (support::peer::Pid(20), support::peer::EffectiveUid(1000)),
                (support::peer::Pid(30), support::peer::EffectiveUid(2000)),
                (support::peer::Pid(1), support::peer::EffectiveUid(1000)),
            ]
            .into_iter()
            .collect(),
            argvs: [
                (support::peer::Pid(20), session_argv(id)),
                (support::peer::Pid(1), session_argv(id)),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let Attribution::Local {
            session_process_pids,
            ..
        } = attribute_peer(
            Ok(support::peer::Pid(10)),
            &fakes::process_read::ProcessReadScript::scripted(read),
        )
        else {
            panic!("a session descendant is a local session-caller peer");
        };
        // Pid 30 shares no owner with the caller, so it is not collected
        // even though its arguments name a session.
        assert!(session_process_pids.contains(&support::peer::Pid(20)));
        assert!(session_process_pids.contains(&support::peer::Pid(1)));
    }

    #[test]
    fn an_unreadable_caller_walk_keeps_the_unreadable_pid() {
        let id = "s_0123456789abcdef";
        let unreadable = PeerScript {
            current: support::peer::EffectiveUid(1000),
            parents: [
                (support::peer::Pid(10), support::peer::Pid(20)),
                (support::peer::Pid(20), support::peer::Pid(1)),
                (support::peer::Pid(1), support::peer::Pid(0)),
            ]
            .into_iter()
            .collect(),
            euids: [
                (support::peer::Pid(20), support::peer::EffectiveUid(1000)),
                (support::peer::Pid(1), support::peer::EffectiveUid(1000)),
            ]
            .into_iter()
            .collect(),
            argvs: [(support::peer::Pid(1), session_argv(id))]
                .into_iter()
                .collect(),
            unreadable_euid: [support::peer::Pid(20)].into_iter().collect(),
            ..Default::default()
        };
        assert_eq!(
            attribute_peer(
                Ok(support::peer::Pid(10)),
                &fakes::process_read::ProcessReadScript::scripted(unreadable)
            ),
            Attribution::Incomplete {
                peer_pid: Some(support::peer::Pid(10)),
                pid: Some(support::peer::Pid(20)),
                peer_error: None,
                walk: Some(support::peer::IncompleteWalk {
                    pid: support::peer::Pid(20),
                    what: "euid",
                    error_kind: std::io::ErrorKind::Other,
                    raw_os_error: None,
                    depth: 1,
                    child: support::peer::Pid(10),
                }),
            }
        );
        let unreadable = PeerScript {
            current: support::peer::EffectiveUid(1000),
            parents: [
                (support::peer::Pid(10), support::peer::Pid(20)),
                (support::peer::Pid(20), support::peer::Pid(1)),
                (support::peer::Pid(1), support::peer::Pid(0)),
            ]
            .into_iter()
            .collect(),
            euids: [
                (support::peer::Pid(20), support::peer::EffectiveUid(1000)),
                (support::peer::Pid(1), support::peer::EffectiveUid(1000)),
            ]
            .into_iter()
            .collect(),
            argvs: [(support::peer::Pid(1), session_argv(id))]
                .into_iter()
                .collect(),
            unreadable_argv: [support::peer::Pid(20)].into_iter().collect(),
            ..Default::default()
        };
        assert_eq!(
            attribute_peer(
                Ok(support::peer::Pid(10)),
                &fakes::process_read::ProcessReadScript::scripted(unreadable)
            ),
            Attribution::Incomplete {
                peer_pid: Some(support::peer::Pid(10)),
                pid: Some(support::peer::Pid(20)),
                peer_error: None,
                walk: Some(support::peer::IncompleteWalk {
                    pid: support::peer::Pid(20),
                    what: "argv",
                    error_kind: std::io::ErrorKind::Other,
                    raw_os_error: None,
                    depth: 1,
                    child: support::peer::Pid(10),
                }),
            }
        );
    }

    #[test]
    fn refusal_messages_name_the_target_pid_and_peer_error() {
        let target = contract::SessionId::parse("s_fedcba9876543210").expect("valid session ID");
        let local = Attribution::Local {
            peer_pid: support::peer::Pid(555),
            session_process_pids: vec![support::peer::Pid(20)],
        };
        let approval =
            from_session_message(&local, FromSessionRefusal::Approval { target: &target });
        assert!(approval.contains("inside a session"), "{approval}");
        assert!(approval.contains("reply"), "{approval}");
        assert!(approval.contains("s_fedcba9876543210"), "{approval}");
        assert!(
            !approval.contains("s_0123456789abcdef"),
            "no caller session is named: {approval}"
        );
        let command = from_session_message(
            &local,
            FromSessionRefusal::SessionCommand {
                command: "steer",
                target: &target,
            },
        );
        assert!(command.contains("s_fedcba9876543210"), "{command}");
        assert!(
            !command.contains("s_0123456789abcdef"),
            "no caller session is named: {command}"
        );
        let incomplete = Attribution::Incomplete {
            peer_pid: Some(support::peer::Pid(555)),
            pid: Some(support::peer::Pid(999)),
            peer_error: None,
            walk: None,
        };
        let incomplete = from_session_message(
            &incomplete,
            FromSessionRefusal::Approval { target: &target },
        );
        assert!(incomplete.contains("999"), "{incomplete}");
        let unknown = Attribution::Incomplete {
            peer_pid: None,
            pid: None,
            peer_error: Some("injected credential failure".to_owned()),
            walk: None,
        };
        let unknown = from_session_message(
            &unknown,
            FromSessionRefusal::SessionCommand {
                command: "steer",
                target: &target,
            },
        );
        assert!(unknown.contains("injected credential failure"), "{unknown}");
        assert!(unknown.ends_with("`steer` is refused."), "{unknown}");
        let unreadable = unreadable_target_message(&target, "steer");
        assert!(unreadable.contains("s_fedcba9876543210"), "{unreadable}");
    }
}

/// Refusal-predicate tests at the dispatch seam: fabricated caller
/// attribution with scripted target reads, covering every command class on
/// the own session, a delegate, and an unrelated session.
mod refusal_tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        reason = "test helpers; a failure is the test's"
    )]

    use std::sync::Arc;

    use super::super::{
        Attribution, SessionRefusalContext, TargetBoundary,
        attribute_peer as attribute_peer_clocked, session_command_refusal_at_boundary,
        session_command_refusal_inner, unreadable_target_message,
    };

    fn attribute_peer(
        peer: Result<support::peer::Pid, support::peer::PeerCredentialError>,
        read: &dyn support::peer::ProcessRead,
    ) -> Attribution {
        attribute_peer_clocked(peer, read, support::clock::Manual::new().as_ref())
    }

    use contract::RequestId;
    use contract::SessionId;
    use contract::commands::{Command, ContentArgs, Reply, ReplyAnswer, SentPart};
    use contract::events::Decision;

    const PEER: support::peer::Pid = support::peer::Pid(555);
    const TARGET_PID: support::peer::Pid = support::peer::Pid(777);
    const HOST: support::peer::Pid = support::peer::Pid(440);
    const UNREADABLE: support::peer::Pid = support::peer::Pid(999);
    const OWNED: &str = "s_0123456789abcdef";
    const OTHER: &str = "s_fedcba9876543210";

    fn owned_id() -> SessionId {
        SessionId::parse(OWNED).expect("valid session ID")
    }

    fn other_id() -> SessionId {
        SessionId::parse(OTHER).expect("valid session ID")
    }

    /// Scripted kernel reads: the refusal paths answer from these tables,
    /// and a missing entry reads as unreadable.
    type Script = fakes::process_read::ScriptedReads;

    fn session_argv(id: &str) -> Vec<Vec<u8>> {
        [
            "/path/to/fiber",
            "session",
            &format!("--id={id}"),
            "--workspace=/w",
        ]
        .iter()
        .map(|word| word.as_bytes().to_vec())
        .collect()
    }

    fn ask_argv() -> Vec<Vec<u8>> {
        ["/path/to/fiber", "ask", "--prompt=hi"]
            .iter()
            .map(|word| word.as_bytes().to_vec())
            .collect()
    }

    fn extension_case_argv() -> Vec<Vec<u8>> {
        ["/path/to/fiber", "extension-case", "casefile"]
            .iter()
            .map(|word| word.as_bytes().to_vec())
            .collect()
    }

    /// The target's walk with no session above it: the target session
    /// itself decides.
    fn plain_target() -> fakes::process_read::ProcessReadScript {
        fakes::process_read::ProcessReadScript::scripted(Script {
            current: support::peer::EffectiveUid(1000),
            parents: [
                (TARGET_PID, support::peer::Pid(1)),
                (support::peer::Pid(1), support::peer::Pid(0)),
            ]
            .into_iter()
            .collect(),
            euids: [
                (TARGET_PID, support::peer::EffectiveUid(1000)),
                (support::peer::Pid(1), support::peer::EffectiveUid(1000)),
            ]
            .into_iter()
            .collect(),
            argvs: [(support::peer::Pid(1), vec![b"/sbin/init".to_vec()])]
                .into_iter()
                .collect(),
            ..Default::default()
        })
    }

    /// A target whose direct parent is its keeper, itself a child of the
    /// session process that owns it.
    fn keeper_parent_target(parent: support::peer::Pid) -> fakes::process_read::ProcessReadScript {
        fakes::process_read::ProcessReadScript::scripted(Script {
            current: support::peer::EffectiveUid(1000),
            parents: [
                (TARGET_PID, parent),
                (parent, HOST),
                (HOST, PEER),
                (PEER, support::peer::Pid(1)),
                (support::peer::Pid(1), support::peer::Pid(0)),
            ]
            .into_iter()
            .collect(),
            euids: [
                (parent, support::peer::EffectiveUid(1000)),
                (HOST, support::peer::EffectiveUid(1000)),
                (PEER, support::peer::EffectiveUid(1000)),
                (support::peer::Pid(1), support::peer::EffectiveUid(0)),
            ]
            .into_iter()
            .collect(),
            argvs: [
                (parent, vec![b"/path/fiber-keeper".to_vec()]),
                (HOST, session_argv(OWNED)),
                (PEER, session_argv(OWNED)),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        })
    }

    fn host_target(argv: Vec<Vec<u8>>) -> fakes::process_read::ProcessReadScript {
        fakes::process_read::ProcessReadScript::scripted(Script {
            current: support::peer::EffectiveUid(1000),
            parents: [
                (TARGET_PID, HOST),
                (HOST, support::peer::Pid(1)),
                (support::peer::Pid(1), support::peer::Pid(0)),
            ]
            .into_iter()
            .collect(),
            euids: [
                (HOST, support::peer::EffectiveUid(1000)),
                (support::peer::Pid(1), support::peer::EffectiveUid(1000)),
            ]
            .into_iter()
            .collect(),
            argvs: [
                (HOST, argv),
                (support::peer::Pid(1), vec![b"/sbin/init".to_vec()]),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        })
    }

    /// The target's direct parent is the peer, but a bare shell parent
    /// does not satisfy the keeper parent-of-parent exception.
    fn parent_target() -> fakes::process_read::ProcessReadScript {
        fakes::process_read::ProcessReadScript::scripted(Script {
            current: support::peer::EffectiveUid(1000),
            parents: [
                (TARGET_PID, PEER),
                (PEER, HOST),
                (HOST, support::peer::Pid(1)),
                (support::peer::Pid(1), support::peer::Pid(0)),
            ]
            .into_iter()
            .collect(),
            euids: [
                (PEER, support::peer::EffectiveUid(1000)),
                (HOST, support::peer::EffectiveUid(1000)),
                (support::peer::Pid(1), support::peer::EffectiveUid(0)),
            ]
            .into_iter()
            .collect(),
            argvs: [
                (PEER, vec![b"/bin/sh".to_vec()]),
                (HOST, session_argv(OWNED)),
                (support::peer::Pid(1), vec![b"/sbin/init".to_vec()]),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        })
    }

    /// A keeper-parented target whose keeper's kernel parent is the peer.
    fn keeper_grandparent_target() -> fakes::process_read::ProcessReadScript {
        fakes::process_read::ProcessReadScript::scripted(Script {
            current: support::peer::EffectiveUid(1000),
            parents: [
                (TARGET_PID, HOST),
                (HOST, PEER),
                (PEER, support::peer::Pid(1)),
                (support::peer::Pid(1), support::peer::Pid(0)),
            ]
            .into_iter()
            .collect(),
            euids: [
                (HOST, support::peer::EffectiveUid(1000)),
                (PEER, support::peer::EffectiveUid(1000)),
                (support::peer::Pid(1), support::peer::EffectiveUid(0)),
            ]
            .into_iter()
            .collect(),
            argvs: [
                (HOST, vec![b"/path/fiber-keeper".to_vec()]),
                (PEER, session_argv(OWNED)),
                (support::peer::Pid(1), vec![b"/sbin/init".to_vec()]),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        })
    }

    fn local(peer: support::peer::Pid, matches: &[support::peer::Pid]) -> Attribution {
        Attribution::Local {
            peer_pid: peer,
            session_process_pids: matches.to_vec(),
        }
    }

    fn incomplete(
        peer: Option<support::peer::Pid>,
        pid: Option<support::peer::Pid>,
    ) -> Attribution {
        Attribution::Incomplete {
            peer_pid: peer,
            pid,
            peer_error: None,
            walk: None,
        }
    }

    fn prompt() -> Command {
        Command::Prompt(ContentArgs {
            content: vec![SentPart::Text { text: "hi".into() }],
        })
    }

    fn steer() -> Command {
        Command::Steer(ContentArgs {
            content: vec![SentPart::Text { text: "hi".into() }],
        })
    }

    fn approval_reply() -> Command {
        Command::Reply(Reply {
            request_id: RequestId("r_1".into()),
            answer: ReplyAnswer::Approval {
                decision: Decision::Allow,
                feedback: None,
                remember: None,
            },
        })
    }

    fn question_reply() -> Command {
        Command::Reply(Reply {
            request_id: RequestId("r_1".into()),
            answer: ReplyAnswer::Confirmed { confirmed: true },
        })
    }

    fn labels_reply() -> Command {
        Command::Reply(Reply {
            request_id: RequestId("r_1".into()),
            answer: ReplyAnswer::Labels {
                labels: vec!["a".into()],
            },
        })
    }

    fn message() -> Command {
        Command::Message(contract::commands::Message {
            from_session_id: owned_id(),
            parent_session_id: None,
            text: "hi".into(),
        })
    }

    fn refused(
        attribution: &Attribution,
        command: &Command,
        target: &SessionId,
        read: &dyn support::peer::ProcessRead,
    ) -> Option<super::super::Refused> {
        session_command_refusal_inner(attribution, command, target, TARGET_PID, read, None, &[])
    }

    #[test]
    fn a_caller_below_a_handed_over_keeper_is_refused_on_the_resumed_socket() {
        let refused = session_command_refusal_inner(
            &local(PEER, &[HOST]),
            &steer(),
            &owned_id(),
            TARGET_PID,
            &fakes::process_read::ProcessReadScript::default(),
            None,
            &[HOST],
        )
        .expect("the old keeper peer remains a refusal source");
        assert_eq!(refused.code, contract::ErrorCode::FromSession);
        assert!(refused.message.contains("steer"), "{}", refused.message);
    }

    #[test]
    fn only_a_live_matching_keeper_query_grants_the_keeper_parent_exception() {
        let parent = support::peer::Pid(
            u32::try_from(rustix::process::getppid().expect("parent").as_raw_pid())
                .expect("pid fits"),
        );
        let script = keeper_parent_target(parent);
        let clock: Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
        let signals = Arc::new(crate::signals::Signals::new(clock, Box::new(|_| {}), None));
        let (reader, mut keeper) = std::os::unix::net::UnixStream::pair().expect("lifeline pair");
        let reader_clone = reader.try_clone().expect("lifeline writer");
        let _query = signals.lifeline(Box::new(reader), Some(Box::new(reader_clone)));
        let query = signals.lifeline_query().expect("installed lifeline query");
        let server = std::thread::spawn(move || {
            use std::io::Write as _;
            for reply_pid in [PEER.0, PEER.0 + 1] {
                let mut request = [0; contract::keeper::LIFELINE_QUERY.len()];
                std::io::Read::read_exact(&mut keeper, &mut request).expect("query frame");
                assert_eq!(&request, contract::keeper::LIFELINE_QUERY);
                let mut reply = [b'P', 0, 0, 0, 0];
                reply[1..].copy_from_slice(&reply_pid.to_le_bytes());
                keeper.write_all(&reply).expect("query reply");
            }
        });
        let allowed_with_live_keeper = session_command_refusal_inner(
            &local(PEER, &[PEER]),
            &steer(),
            &other_id(),
            TARGET_PID,
            &script,
            Some(&query),
            &[],
        );
        assert!(
            allowed_with_live_keeper.is_none(),
            "a live matching keeper query grants the exception"
        );
        let allowed_without_session_caller = session_command_refusal_inner(
            &local(PEER, &[]),
            &steer(),
            &other_id(),
            TARGET_PID,
            &script,
            None,
            &[],
        );
        assert!(
            allowed_without_session_caller.is_none(),
            "a caller with no session process remains allowed"
        );
        let shell = session_command_refusal_inner(
            &local(support::peer::Pid(441), &[PEER, parent]),
            &steer(),
            &other_id(),
            TARGET_PID,
            &script,
            None,
            &[],
        );
        assert!(shell.is_some(), "a shell under the keeper stays refused");

        let mismatched_query = session_command_refusal_inner(
            &local(PEER, &[PEER]),
            &steer(),
            &other_id(),
            TARGET_PID,
            &script,
            Some(&query),
            &[],
        );
        let mismatched_query =
            mismatched_query.expect("a mismatched live keeper reply fails closed");
        assert_eq!(mismatched_query.code, contract::ErrorCode::FromSession);
        server.join().expect("keeper query server");
        assert!(
            session_command_refusal_inner(
                &local(PEER, &[PEER]),
                &steer(),
                &other_id(),
                TARGET_PID,
                &script,
                None,
                &[],
            )
            .is_some(),
            "without a live keeper query the keeper-parent exception fails closed"
        );
    }

    #[test]
    fn an_approval_reply_from_a_session_caller_is_refused_on_any_session() {
        let script = plain_target();
        for target in [owned_id(), other_id()] {
            let refused = refused(&local(PEER, &[HOST]), &approval_reply(), &target, &script)
                .expect("an approval answer is refused");
            assert_eq!(refused.code, contract::ErrorCode::FromSession);
            assert!(
                refused.message.contains("inside a session"),
                "{}",
                refused.message
            );
        }
    }

    #[test]
    fn an_approval_reply_has_no_parent_exception() {
        // The peer is the target's kernel parent, which exempts refusal 2:
        // refusal 1 still fires.
        let script = parent_target();
        let refused = refused(
            &local(PEER, &[HOST]),
            &approval_reply(),
            &other_id(),
            &script,
        )
        .expect("an approval answer is refused without exception");
        assert_eq!(refused.code, contract::ErrorCode::FromSession);
        assert!(
            refused.message.contains("inside a session"),
            "{}",
            refused.message
        );
    }

    #[test]
    fn a_question_reply_sharing_a_session_process_is_refused() {
        let script = host_target(session_argv(OWNED));
        for command in [question_reply(), labels_reply()] {
            let refused = refused(&local(PEER, &[HOST]), &command, &other_id(), &script)
                .expect("a question answer sharing a session process is refused");
            assert_eq!(refused.code, contract::ErrorCode::FromSession);
            assert!(refused.message.contains(OTHER), "{}", refused.message);
        }
    }

    fn sandbox(enabled: bool) -> Command {
        Command::Sandbox(contract::commands::SandboxArgs { enabled })
    }

    #[test]
    fn sandbox_sharing_a_session_process_is_refused_by_name() {
        let script = host_target(session_argv(OWNED));
        for command in [sandbox(true), sandbox(false)] {
            let refused = refused(&local(PEER, &[HOST]), &command, &other_id(), &script)
                .expect("a sandbox toggle sharing a session process is refused");
            assert_eq!(refused.code, contract::ErrorCode::FromSession);
            assert!(refused.message.contains("sandbox"), "{}", refused.message);
            assert!(refused.message.contains(OTHER), "{}", refused.message);
        }
    }

    #[test]
    fn socket_refuses_exactly_the_shared_from_session_set() {
        use contract::commands::{SubscribeArgs, SubscribeLevel};
        fn line_for(command: &str) -> Command {
            match command {
                "prompt" => prompt(),
                "steer" => steer(),
                "reply" => labels_reply(),
                "sandbox" => sandbox(true),
                _ => unreachable!("the shared set names its members"),
            }
        }
        for command in contract::commands::FROM_SESSION_COMMANDS {
            let script = host_target(session_argv(OWNED));
            let denied = refused(
                &local(PEER, &[HOST]),
                &line_for(command),
                &other_id(),
                &script,
            )
            .unwrap_or_else(|| panic!("{command} sharing a session process is refused"));
            assert_eq!(denied.code, contract::ErrorCode::FromSession, "{command}");
            assert!(
                denied.message.contains(command),
                "{command}: {}",
                denied.message
            );
            assert!(
                denied.message.contains(OTHER),
                "{command}: {}",
                denied.message
            );
        }
        // Commands outside the shared set stay reachable, including an
        // unrecognized wire name and the near miss of the newest member
        // (both read as `Unknown`, never refused).
        let script = host_target(session_argv(OWNED));
        let subscribe = Command::Subscribe(SubscribeArgs {
            level: SubscribeLevel::Full,
            credential: None,
        });
        for command in [message(), subscribe, Command::Cancel, Command::Unknown] {
            assert!(
                refused(&local(PEER, &[HOST]), &command, &other_id(), &script).is_none(),
                "a command outside the shared set is never refused"
            );
        }
    }

    #[test]
    fn prompt_and_steer_sharing_a_session_process_are_refused() {
        let script = host_target(session_argv(OWNED));
        for command in [prompt(), steer(), labels_reply()] {
            let refused = refused(&local(PEER, &[HOST]), &command, &other_id(), &script)
                .expect("a command sharing a session process is refused");
            assert_eq!(refused.code, contract::ErrorCode::FromSession);
            assert!(refused.message.contains(OTHER), "{}", refused.message);
        }
    }

    #[test]
    fn unrelated_and_unowned_commands_are_allowed() {
        let script = plain_target();
        // An approval answer is refused on every session, related or not;
        // everything else stays reachable on an unrelated one.
        let unrelated = [
            prompt(),
            steer(),
            question_reply(),
            labels_reply(),
            message(),
        ];
        for command in unrelated {
            assert!(
                refused(&local(PEER, &[HOST]), &command, &other_id(), &script).is_none(),
                "an unrelated session stays reachable"
            );
        }
        let unrelated_approval = refused(
            &local(PEER, &[HOST]),
            &approval_reply(),
            &other_id(),
            &script,
        )
        .expect("an approval answer is refused on an unrelated session");
        assert_eq!(unrelated_approval.code, contract::ErrorCode::FromSession);
        let unowned = local(PEER, &[]);
        let shared = host_target(session_argv(OWNED));
        for command in [prompt(), steer(), approval_reply(), message()] {
            assert!(
                refused(&unowned, &command, &owned_id(), &shared).is_none(),
                "a connection passing no session process is never refused"
            );
        }
        assert!(
            refused(&local(PEER, &[HOST]), &message(), &owned_id(), &script).is_none(),
            "a message is never refused"
        );
    }

    #[test]
    fn steer_refused_when_the_target_walk_passes_an_ask_host() {
        for argv in [ask_argv(), extension_case_argv()] {
            let script = host_target(argv);
            let refused = refused(&local(PEER, &[HOST]), &steer(), &other_id(), &script)
                .expect("a steer to a target below an ask host is refused");
            assert_eq!(refused.code, contract::ErrorCode::FromSession);
        }
    }

    #[test]
    fn question_reply_refused_when_the_target_walk_passes_an_ask_host() {
        for argv in [ask_argv(), extension_case_argv()] {
            let script = host_target(argv);
            let refused = refused(
                &local(PEER, &[HOST]),
                &question_reply(),
                &other_id(),
                &script,
            )
            .expect("a reply to a target below an ask host is refused");
            assert_eq!(refused.code, contract::ErrorCode::FromSession);
        }
    }

    #[test]
    fn other_commands_are_never_refused() {
        use contract::commands::{SubscribeArgs, SubscribeLevel};
        let script = host_target(session_argv(OWNED));
        let subscribe = Command::Subscribe(SubscribeArgs {
            level: SubscribeLevel::Full,
            credential: None,
        });
        assert!(
            refused(&local(PEER, &[HOST]), &subscribe, &owned_id(), &script).is_none(),
            "subscribe is never refused"
        );
    }

    #[test]
    fn the_direct_parent_does_not_reach_its_session_or_an_approval() {
        let script = parent_target();
        for command in [
            prompt(),
            steer(),
            question_reply(),
            labels_reply(),
            sandbox(true),
        ] {
            let denied = refused(&local(PEER, &[HOST]), &command, &other_id(), &script)
                .expect("a shell that directly parents a session is refused");
            assert_eq!(denied.code, contract::ErrorCode::FromSession);
        }
        let refused = refused(
            &local(PEER, &[HOST]),
            &approval_reply(),
            &other_id(),
            &script,
        )
        .expect("an approval answer has no parent exception");
        assert_eq!(refused.code, contract::ErrorCode::FromSession);
    }

    #[test]
    fn an_incomplete_caller_without_the_exception_names_its_pid() {
        let script = plain_target();
        let refused = refused(
            &incomplete(Some(PEER), Some(UNREADABLE)),
            &steer(),
            &other_id(),
            &script,
        )
        .expect("an incomplete walk fails closed");
        assert_eq!(refused.code, contract::ErrorCode::FromSession);
        assert!(
            refused.message.contains(&UNREADABLE.to_string()),
            "{}",
            refused.message
        );
    }

    #[test]
    fn an_incomplete_caller_cannot_use_a_bare_parent_exception() {
        let script = parent_target();
        let denied = refused(
            &incomplete(Some(PEER), Some(UNREADABLE)),
            &steer(),
            &other_id(),
            &script,
        )
        .expect("an incomplete caller's bare parent is refused");
        assert_eq!(denied.code, contract::ErrorCode::FromSession);
    }

    #[test]
    fn an_incomplete_caller_keeps_the_keeper_grandparent_exception() {
        let script = keeper_grandparent_target();
        assert!(
            refused(
                &incomplete(Some(PEER), Some(UNREADABLE)),
                &steer(),
                &other_id(),
                &script
            )
            .is_none(),
            "a complete target keeper chain admits the known peer"
        );
    }

    #[test]
    fn a_keeper_below_a_shell_does_not_exempt_its_session_grandparent() {
        let script = fakes::process_read::ProcessReadScript::scripted(Script {
            current: support::peer::EffectiveUid(1000),
            parents: [
                (TARGET_PID, HOST),
                (HOST, UNREADABLE),
                (UNREADABLE, PEER),
                (PEER, support::peer::Pid(1)),
                (support::peer::Pid(1), support::peer::Pid(0)),
            ]
            .into_iter()
            .collect(),
            euids: [
                (HOST, support::peer::EffectiveUid(1000)),
                (UNREADABLE, support::peer::EffectiveUid(1000)),
                (PEER, support::peer::EffectiveUid(1000)),
                (support::peer::Pid(1), support::peer::EffectiveUid(0)),
            ]
            .into_iter()
            .collect(),
            argvs: [
                (HOST, vec![b"/path/fiber-keeper".to_vec()]),
                (UNREADABLE, vec![b"/bin/sh".to_vec()]),
                (PEER, session_argv(OWNED)),
                (support::peer::Pid(1), vec![b"/sbin/init".to_vec()]),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        });
        let denied = refused(&local(PEER, &[PEER, HOST]), &steer(), &other_id(), &script)
            .expect("the keeper's shell parent is not the session peer");
        assert_eq!(denied.code, contract::ErrorCode::FromSession);
    }

    #[test]
    fn a_socket_accept_dispatches_an_accepted_command_and_a_refusal() {
        use super::support::{Opened, kind, rejection, response, send, subscribe};

        let opened = Opened::open(Vec::new());
        let peer = support::peer::Pid(std::process::id());
        let host = support::peer::Pid(440);
        let init = support::peer::Pid(1);
        let script = fakes::process_read::ProcessReadScript::scripted(Script {
            current: support::peer::EffectiveUid(1000),
            parents: [(peer, host), (host, init), (init, support::peer::Pid(0))]
                .into_iter()
                .collect(),
            euids: [
                (host, support::peer::EffectiveUid(1000)),
                (init, support::peer::EffectiveUid(0)),
            ]
            .into_iter()
            .collect(),
            argvs: [
                (host, session_argv(opened.id.as_str())),
                (init, vec![b"/sbin/init".to_vec()]),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        });
        *support::lock(&opened.session.gate_for_test().test_read) = Some(Arc::new(script));
        let socket = opened.socket.clone();
        opened
            .session
            .run(Vec::new(), Arc::new(|| false), move |_| {
                let client = fakes::Client::connect(&socket).expect("connect session socket");
                subscribe(&client, "sub", "summary");
                send(&client, r#"{"id":"commands","command":"commands"}"#);
                let accepted = response(&client, "commands");
                assert_eq!(kind(&accepted), "command_accepted", "{accepted}");

                send(
                    &client,
                    r#"{"id":"refused","command":"prompt","args":{"content":[{"type":"text","text":"hi"}]}}"#,
                );
                let refused = response(&client, "refused");
                let (code, _message) = rejection(&refused);
                assert_eq!(code, "from_session");
                Ok(())
            })
            .expect("session run");
        opened.close();
    }

    #[test]
    fn a_failed_credential_read_renders_its_error() {
        let attribution = Attribution::Incomplete {
            peer_pid: None,
            pid: None,
            peer_error: Some("injected credential failure".to_owned()),
            walk: None,
        };
        let script = plain_target();
        let refused = refused(&attribution, &steer(), &other_id(), &script)
            .expect("a failed credential read fails closed");
        assert_eq!(refused.code, contract::ErrorCode::FromSession);
        assert!(
            refused.message.contains("injected credential failure"),
            "{}",
            refused.message
        );
    }

    #[test]
    fn an_unreadable_target_names_the_target_session() {
        let script = fakes::process_read::ProcessReadScript::scripted(Script::default());
        let refused = refused(&local(PEER, &[HOST]), &steer(), &other_id(), &script)
            .expect("an unreadable target fails closed");
        assert_eq!(refused.code, contract::ErrorCode::FromSession);
        assert!(refused.message.contains(OTHER), "{}", refused.message);
    }

    #[test]
    fn a_missing_hub_peer_fails_closed_without_walking_an_unbounded_target() {
        let target = other_id();
        let script = plain_target();
        let refused = session_command_refusal_at_boundary(
            &local(PEER, &[HOST]),
            &steer(),
            SessionRefusalContext {
                target: &target,
                target_pid: TARGET_PID,
                boundary: TargetBoundary::Missing,
                read: &script,
                clock: support::clock::Manual::new().as_ref(),
                lifeline: None,
                handover_peers: &[],
            },
        )
        .expect("a missing kernel-authenticated hub fails closed");
        assert_eq!(refused.code, contract::ErrorCode::FromSession);
        assert_eq!(refused.message, unreadable_target_message(&target, "steer"));
    }

    #[test]
    fn a_direct_handover_peer_is_not_lost_when_its_ancestry_is_unreadable() {
        let target = other_id();
        let read = fakes::process_read::ProcessReadScript::scripted(Script {
            current: support::peer::EffectiveUid(1000),
            ..Default::default()
        });
        let refused = session_command_refusal_at_boundary(
            &local(PEER, &[]),
            &steer(),
            SessionRefusalContext {
                target: &target,
                target_pid: TARGET_PID,
                boundary: TargetBoundary::Known(HOST),
                read: &read,
                clock: support::clock::Manual::new().as_ref(),
                lifeline: None,
                handover_peers: &[PEER],
            },
        )
        .expect("the kernel peer itself identifies a handed-over caller");
        assert_eq!(refused.code, contract::ErrorCode::FromSession);
        assert_eq!(refused.message, unreadable_target_message(&target, "steer"));
    }

    #[test]
    fn an_empty_handover_set_does_not_walk_peer_ancestors() {
        let parent_reads = Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let read = fakes::process_read::ProcessReadScript::scripted(Script {
            current: support::peer::EffectiveUid(1000),
            parents: [
                (PEER, support::peer::Pid(550)),
                (support::peer::Pid(550), support::peer::Pid(0)),
            ]
            .into_iter()
            .collect(),
            euids: [(support::peer::Pid(550), support::peer::EffectiveUid(1000))]
                .into_iter()
                .collect(),
            parent_reads: Arc::clone(&parent_reads),
            ..Default::default()
        });
        let target = other_id();

        assert!(
            session_command_refusal_at_boundary(
                &local(PEER, &[]),
                &steer(),
                SessionRefusalContext {
                    target: &target,
                    target_pid: TARGET_PID,
                    boundary: TargetBoundary::Unbounded,
                    read: &read,
                    clock: support::clock::Manual::new().as_ref(),
                    lifeline: None,
                    handover_peers: &[],
                },
            )
            .is_none()
        );
        assert!(
            support::lock(&parent_reads).is_empty(),
            "an empty handover set does not need a peer ancestry walk"
        );
    }

    #[test]
    fn an_unrelated_handover_ancestor_does_not_walk_the_target() {
        let parent_reads = Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let read = fakes::process_read::ProcessReadScript::scripted(Script {
            current: support::peer::EffectiveUid(1000),
            parents: [
                (PEER, support::peer::Pid(550)),
                (support::peer::Pid(550), support::peer::Pid(0)),
                (TARGET_PID, support::peer::Pid(0)),
            ]
            .into_iter()
            .collect(),
            euids: [(support::peer::Pid(550), support::peer::EffectiveUid(1000))]
                .into_iter()
                .collect(),
            parent_reads: Arc::clone(&parent_reads),
            ..Default::default()
        });
        let target = other_id();

        assert!(
            session_command_refusal_at_boundary(
                &local(PEER, &[]),
                &steer(),
                SessionRefusalContext {
                    target: &target,
                    target_pid: TARGET_PID,
                    boundary: TargetBoundary::Unbounded,
                    read: &read,
                    clock: support::clock::Manual::new().as_ref(),
                    lifeline: None,
                    handover_peers: &[HOST],
                },
            )
            .is_none()
        );
        assert!(
            !support::lock(&parent_reads).contains_key(&TARGET_PID),
            "an unrelated handover ancestor leaves the target walk untouched"
        );
    }

    #[test]
    fn a_complete_boundary_miss_is_not_a_valid_target_walk() {
        let target = other_id();
        let read = fakes::process_read::ProcessReadScript::scripted(Script {
            current: support::peer::EffectiveUid(1000),
            parents: [(TARGET_PID, support::peer::Pid(0))].into_iter().collect(),
            ..Default::default()
        });
        let refused = session_command_refusal_at_boundary(
            &local(PEER, &[HOST]),
            &steer(),
            SessionRefusalContext {
                target: &target,
                target_pid: TARGET_PID,
                boundary: TargetBoundary::Known(HOST),
                read: &read,
                clock: support::clock::Manual::new().as_ref(),
                lifeline: None,
                handover_peers: &[],
            },
        )
        .expect("a target outside the session host boundary is refused");
        assert_eq!(refused.code, contract::ErrorCode::FromSession);
        assert_eq!(refused.message, unreadable_target_message(&target, "steer"));
    }

    #[test]
    fn attribute_peer_names_the_unreadable_owner_and_keeps_the_error() {
        let read = fakes::process_read::ProcessReadScript::scripted(Script {
            current: support::peer::EffectiveUid(1000),
            parents: [(PEER, UNREADABLE)].into_iter().collect(),
            ..Default::default()
        });
        assert_eq!(
            attribute_peer(Ok(PEER), &read),
            Attribution::Incomplete {
                peer_pid: Some(PEER),
                pid: Some(UNREADABLE),
                peer_error: None,
                walk: Some(support::peer::IncompleteWalk {
                    pid: UNREADABLE,
                    what: "euid",
                    error_kind: std::io::ErrorKind::Other,
                    raw_os_error: None,
                    depth: 1,
                    child: PEER,
                }),
            }
        );
        let error = support::peer::PeerCredentialError::Unavailable(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "no peering",
        ));
        let kept = error.to_string();
        assert_eq!(
            attribute_peer(Err(error), &read),
            Attribution::Incomplete {
                peer_pid: None,
                pid: None,
                peer_error: Some(kept),
                walk: None,
            }
        );
    }

    #[test]
    fn an_unreadable_owner_walk_fails_closed_with_its_pid() {
        let read = fakes::process_read::ProcessReadScript::scripted(Script {
            current: support::peer::EffectiveUid(1000),
            parents: [(support::peer::Pid(1), support::peer::Pid(0))]
                .into_iter()
                .collect(),
            euids: [(support::peer::Pid(1), support::peer::EffectiveUid(1000))]
                .into_iter()
                .collect(),
            ..Default::default()
        });
        let attribution = attribute_peer(Ok(PEER), &read);
        let script = plain_target();
        let refused = refused(&attribution, &steer(), &other_id(), &script)
            .expect("an unreadable owner fails closed");
        assert!(
            refused.message.contains(&PEER.to_string()),
            "{}",
            refused.message
        );
    }

    #[test]
    fn refusal_nested_hub_ignores_a_shared_other_hub_session_host() {
        use super::super::{Conn, Sink, command_attribution, dispatch_with_attribution};
        use contract::commands::CommandLine;
        use contract::inbox::Ack;
        use contract::shapes::Origin;

        let opened = super::support::Opened::open(Vec::new());
        let gate = std::sync::Arc::clone(opened.session.gate_for_test());
        let target_pid = support::peer::Pid(std::process::id());
        let read: std::sync::Arc<dyn support::peer::ProcessRead + Send + Sync> =
            std::sync::Arc::new(fakes::process_read::ProcessReadScript::scripted(Script {
                current: support::peer::EffectiveUid(1000),
                parents: [
                    (PEER, HOST),
                    (target_pid, HOST),
                    (HOST, support::peer::Pid(1)),
                    (support::peer::Pid(1), support::peer::Pid(0)),
                ]
                .into_iter()
                .collect(),
                euids: [
                    (HOST, support::peer::EffectiveUid(1000)),
                    (support::peer::Pid(1), support::peer::EffectiveUid(1000)),
                ]
                .into_iter()
                .collect(),
                argvs: [
                    (HOST, session_argv(OWNED)),
                    (support::peer::Pid(1), vec![b"/sbin/init".to_vec()]),
                ]
                .into_iter()
                .collect(),
                ..Default::default()
            }));
        *support::lock(&gate.test_read) = Some(std::sync::Arc::clone(&read));
        *support::lock(&gate.hub_pid) = None;

        let peer_attribution = attribute_peer(Ok(PEER), read.as_ref());
        let attribution = command_attribution(&gate, Some(&peer_attribution), "prompt", false)
            .expect("a local peer keeps its attribution");
        let (answer_tx, answer_rx) = std::sync::mpsc::channel();
        let mut conn = Conn {
            id: 1,
            gate,
            sink: Sink::Driven {
                answer: Ack(Box::new(move |answer| {
                    answer_tx.send(answer).unwrap_or(());
                })),
                origin: Origin::Driver,
            },
            full: false,
            gone: false,
            attribution: Some(attribution.clone()),
        };
        let line = CommandLine {
            id: contract::CommandId("c_nested".to_owned()),
            command: prompt(),
        };
        dispatch_with_attribution(&mut conn, line, "prompt", Some(&attribution));
        let answer = answer_rx.try_recv();
        assert!(
            !matches!(answer, Ok(Err(ref rejection)) if rejection.code == contract::ErrorCode::FromSession),
            "a foreign-hub session host must not reject this prompt: {answer:?}"
        );
        drop(conn);
        opened.close();
    }
}
