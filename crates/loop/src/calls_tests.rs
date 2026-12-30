//! The tool seam's registration, fast paths, what a person's allow remembers,
//! and the job lines a call returns.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test code"
)]

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use contract::RequestId;
use contract::SessionId;
use contract::clock::Wake;
use contract::commands::{Remember, RememberScope, ReplyAnswer};
use contract::emit::Emit;
use contract::events::{
    DecidedBy, Decision, DelegateFinished, DelegateStarted, EventKind, Grant, JobCompleted,
    JobStarted, McpServerFailed, McpServerReady, Outcome, RuleOffer, ServerFailure, TextDelta,
    ToolCallArgumentsDelta, ToolCallRequested, ToolReplaced, TurnOutcome,
};
use contract::inbox::{Ack, Answer, Delivery, Message};
use contract::jobs::Taken;
use contract::provider::{Delta, Input, ModelRequest, Provider, ReplyAction, ToolDefinition};
use contract::rules::{Rules, RulesError, StandingRules};
use contract::shapes::{ContentPart, DeclaredEffects, Effect, Failure, Origin, Process, Sender};
use contract::tool::{Cancel, Effects, EffectsError, Output, ServerRecord, Settle, Tool};
use contract::{ActionId, CommandId, Envelope, ErrorCode, JobId};
use fakes::Deadline;
use fakes::event_kinds::{COUNT_DOC, Relation, assert_kinds_multiset, assert_order};
use serde_json::{Map, Value, json};

use super::register;
use crate::permission::{Verdict, fast_path, judge};
use crate::{Loop, Model, TurnCancel};
use log::Log;

/// A tool known only by its name and description.
struct Named(&'static str, &'static str);

impl Tool for Named {
    fn edit_path(&self, arguments: &Map<String, Value>) -> Option<String> {
        arguments
            .get("path")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.0.to_owned(),
            description: self.1.to_owned(),
            input_schema: json!({"type": "object"}),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
        unreachable!("registration never asks for effects")
    }

    fn run(&self, _: &Map<String, Value>, _: &dyn Cancel, _: &dyn contract::emit::Emit) -> Output {
        unreachable!("registration never runs a tool")
    }
}

fn by(registered_by: &str, tool: Named) -> (String, Arc<dyn Tool>) {
    (registered_by.to_owned(), Arc::new(tool))
}

#[test]
fn each_tool_is_registered_with_who_registered_it() {
    let (tools, replaced) = register(vec![
        by("builtin", Named("read", "Reads.")),
        by("github", Named("mcp__github__search", "Searches.")),
    ]);
    let owners: Vec<(&str, &str)> = tools
        .iter()
        .map(|(name, (by, _, _))| (name.as_str(), by.as_str()))
        .collect();
    assert_eq!(
        owners,
        [("mcp__github__search", "github"), ("read", "builtin")]
    );
    assert!(replaced.is_empty());
}

#[test]
fn a_later_tool_of_a_taken_name_replaces_the_earlier_and_is_recorded() {
    let (tools, replaced) = register(vec![
        by("builtin", Named("read", "Reads.")),
        by("lint", Named("read", "Reads, linted.")),
        by("builtin", Named("write", "Writes.")),
        by("audit", Named("read", "Reads, audited.")),
    ]);
    let (owner, _, definition) = &tools["read"];
    assert_eq!(owner, "audit");
    assert_eq!(definition.description, "Reads, audited.");
    assert_eq!(tools.len(), 2);
    let step = |from: &str, to: &str| ToolReplaced {
        name: "read".to_owned(),
        from: from.to_owned(),
        to: to.to_owned(),
    };
    assert_eq!(replaced, [step("builtin", "lint"), step("lint", "audit")]);
}

/// A fresh workspace, symlinks resolved, holding `real/` and a link `out`
/// to a directory outside it, beside a Fiber home holding nothing yet.
fn workspace() -> (fakes::TempDir, PathBuf, PathBuf) {
    let root = fakes::TempDir::new("fiber-calls");
    let canon = root.path().canonicalize().unwrap();
    let workspace = canon.join("ws");
    let home = canon.join("home");
    std::fs::create_dir_all(workspace.join("real")).unwrap();
    ::support::private_fs::create_private_dir(&home).unwrap();
    std::fs::create_dir_all(canon.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(canon.join("elsewhere"), workspace.join("out")).unwrap();
    (root, workspace, home)
}

fn declared(effects: &[Effect], paths: Option<&[&str]>) -> DeclaredEffects {
    DeclaredEffects {
        effects: effects.to_vec(),
        reversible: false,
        paths: paths.map(|p| p.iter().map(|s| (*s).to_owned()).collect()),
        confined: false,
    }
}

#[test]
fn reads_and_no_effect_take_the_fast_path_wherever_they_point() {
    let (_root, ws, home) = workspace();
    assert!(fast_path(&declared(&[], None), &ws, &[], &home));
    assert!(fast_path(
        &declared(&[Effect::Reads], Some(&["/etc/hosts"])),
        &ws,
        &[],
        &home
    ));
}

#[test]
fn a_write_takes_the_fast_path_only_inside_the_workspace_and_outside_git_and_fiber() {
    let (_root, ws, home) = workspace();
    let writes = |paths: &[&str]| {
        fast_path(
            &declared(&[Effect::Reads, Effect::Writes], Some(paths)),
            &ws,
            &[],
            &home,
        )
    };
    let inside = ws.join("real/new/file.rs").display().to_string();
    assert!(writes(&["real/a.rs", "new.rs", &inside]));
    for outside in [
        "/tmp/x",
        "../x",
        "real/../../x",
        // Through a link that leaves the workspace.
        "out/x",
        "out/../x",
        // `..` past a directory that does not exist yet.
        "new/../real/x",
        ".git/config",
        "real/.git/hooks/pre-commit",
        ".fiber/config.json",
    ] {
        assert!(!writes(&[outside]), "{outside}");
    }
    assert!(!writes(&["real/a.rs", ".git/x"]));
    // No paths, or none declared, is reviewed.
    assert!(!writes(&[]));
    assert!(!fast_path(
        &declared(&[Effect::Writes], None),
        &ws,
        &[],
        &home
    ));
}

#[test]
fn executes_and_network_never_take_the_fast_path() {
    let (_root, ws, home) = workspace();
    for effect in [Effect::Executes, Effect::Network] {
        assert!(!fast_path(
            &declared(&[Effect::Reads, effect], Some(&["real/a"])),
            &ws,
            &[],
            &home
        ));
    }
}

/// A Fiber home holding a machine data directory `data/n/` and a project
/// data directory `projects/k/data/n/`, with a link `out` to a directory
/// outside the home, a link `link.md` to an outside Markdown file and a
/// link `code.md` to a Lua file inside, beside a workspace elsewhere.
fn data_dirs() -> (fakes::TempDir, PathBuf, PathBuf) {
    let root = fakes::TempDir::new("fiber-data");
    let canon = root.path().canonicalize().unwrap();
    let home = canon.join("home");
    let workspace = canon.join("ws");
    let outside = canon.join("outside");
    std::fs::create_dir_all(home.join("data/n")).unwrap();
    std::fs::create_dir_all(home.join("projects/k/data/n")).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(home.join("data/n/x.md"), "kept\n").unwrap();
    std::fs::write(home.join("data/n/x.lua"), "return {}\n").unwrap();
    std::fs::write(home.join("projects/k/data/n/x.md"), "kept\n").unwrap();
    std::fs::write(outside.join("x.md"), "away\n").unwrap();
    std::os::unix::fs::symlink(&outside, home.join("data/n/out")).unwrap();
    std::os::unix::fs::symlink(outside.join("x.md"), home.join("data/n/link.md")).unwrap();
    std::os::unix::fs::symlink(home.join("data/n/x.lua"), home.join("data/n/code.md")).unwrap();
    (root, workspace, home)
}

/// A `writes` call over `paths` spelled against the data-directory home.
fn data_writes(
    workspace: &std::path::Path,
    home: &std::path::Path,
    effects: &[Effect],
    paths: &[&str],
) -> bool {
    fast_path(&declared(effects, Some(paths)), workspace, &[], home)
}

#[test]
fn markdown_writes_in_extension_data_directories_take_the_fast_path() {
    let (_root, ws, home) = data_dirs();
    let path = |rest: &str| home.join(rest).display().to_string();
    let kept = path("data/n/x.md");
    let fresh = path("data/n/new.md");
    let nested = path("data/n/sub/new.md");
    for single in [&kept, &fresh, &nested] {
        assert!(
            data_writes(&ws, &home, &[Effect::Writes], &[single.as_str()]),
            "{single}"
        );
    }
    let project = path("projects/k/data/n/x.md");
    assert!(
        data_writes(
            &ws,
            &home,
            &[Effect::Reads, Effect::Writes],
            &[project.as_str()]
        ),
        "{project}"
    );
    let (first, second) = (path("data/n/a.md"), path("projects/k/data/n/b.md"));
    assert!(
        data_writes(
            &ws,
            &home,
            &[Effect::Writes],
            &[first.as_str(), second.as_str()]
        ),
        "{first} + {second}"
    );
}

#[test]
fn other_writes_do_not_take_the_data_directory_fast_path() {
    let (_root, ws, home) = data_dirs();
    let path = |rest: &str| home.join(rest).display().to_string();
    let outside = ws
        .parent()
        .unwrap()
        .join("outside/x.md")
        .display()
        .to_string();
    for single in [
        path("data/n/x.lua"),
        // `y.MD` has no lowercase sibling, so no file system folds it to
        // `y.md`: the extension check sees `MD` everywhere. A `DATA/`
        // spelling is checked below.
        path("data/n/y.MD"),
        path("data/n/x.markdown"),
        path("data/n/.md"),
        path("data/x.md"),
        path("projects/k/data/x.md"),
        path("projects/k/notdata/n/x.md"),
        path("projects/data/n/x.md"),
        path("x.md"),
        outside,
        path("data/n/out/x.md"),
        path("data/n/link.md"),
        path("data/n/code.md"),
        path("data/n/new/../../../x.md"),
        path("data/n/../../x.md"),
    ] {
        assert!(
            !data_writes(&ws, &home, &[Effect::Writes], &[single.as_str()]),
            "{single}"
        );
    }
    // A case spelling of the data directory. Where the file system folds
    // case it resolves to the real `data/` and is genuinely inside; where it
    // does not, it names nothing and is reviewed. The verdict follows the
    // resolved path on every platform.
    let upper = path("DATA/n/x.md");
    let folded = std::fs::canonicalize(&upper).is_ok_and(|p| p.starts_with(home.join("data/n")));
    assert_eq!(
        data_writes(&ws, &home, &[Effect::Writes], &[upper.as_str()]),
        folded,
        "{upper}"
    );
    let kept = path("data/n/a.md");
    let lua = path("data/n/b.lua");
    assert!(
        !data_writes(
            &ws,
            &home,
            &[Effect::Writes],
            &[kept.as_str(), lua.as_str()]
        ),
        "{kept} + {lua}"
    );
    let workspace_file = ws.join("a.rs").display().to_string();
    assert!(
        !data_writes(
            &ws,
            &home,
            &[Effect::Writes],
            &[kept.as_str(), workspace_file.as_str()]
        ),
        "{kept} + {workspace_file}"
    );
    assert!(!data_writes(&ws, &home, &[Effect::Writes], &[]), "[]");
    assert!(
        !fast_path(&declared(&[Effect::Writes], None), &ws, &[], &home),
        "no paths"
    );
    for effect in [Effect::Executes, Effect::Network] {
        assert!(
            !data_writes(&ws, &home, &[Effect::Writes, effect], &[kept.as_str()]),
            "{kept} + {effect:?}"
        );
    }
}

/// Standing rules in memory that record what was remembered, and optionally
/// fail: what a project remember is checked against.
#[derive(Default)]
struct FakeRules {
    /// Every (`tool`, `prefix`, `session`) remembered, in order.
    remembered: Mutex<Vec<(String, String, SessionId)>>,
    /// What `remember` fails with, once set.
    fail: Mutex<Option<RulesError>>,
}

impl FakeRules {
    /// `remember` fails with `error` from now on.
    fn fail(&self, error: RulesError) {
        *self.fail.lock().unwrap() = Some(error);
    }
}

impl Rules for FakeRules {
    fn read(&self) -> Result<StandingRules, RulesError> {
        Ok(StandingRules::default())
    }

    fn remember(&self, tool: &str, prefix: &str, session: &SessionId) -> Result<(), RulesError> {
        if let Some(error) = self.fail.lock().unwrap().clone() {
            return Err(error);
        }
        self.remembered
            .lock()
            .unwrap()
            .push((tool.into(), prefix.into(), session.clone()));
        Ok(())
    }
}

/// A loop on a fresh log with the fakes clock, holding `rules`: the session
/// is `s_test`. The returned directories keep the log's files alive.
fn start(rules: Arc<FakeRules>) -> (Loop, fakes::TempDir, PathBuf, PathBuf) {
    let home = fakes::TempDir::new("fiber-remember");
    let workspace = home.path().join("workspace");
    let credentials = home.path().join("credentials");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&credentials).unwrap();
    let clock: Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
    let log = Arc::new(
        Log::create(
            home.path(),
            SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
            Arc::clone(&clock),
        )
        .unwrap(),
    );
    let (_inbox, rx) = mpsc::channel::<Delivery>();
    let rules: Arc<dyn Rules> = rules;
    let prompt_clock: Arc<dyn contract::clock::Clock> = clock;
    let looped = Loop::start(
        crate::Session {
            log,
            provider: Arc::new(fakes::ScriptedProvider::new(Vec::new())),
            model: Model {
                reference: "fake/model".into(),
                cost: None,
                subscription: false,
            },
            prompt: crate::prompt::PromptInputs::new(
                home.path().to_path_buf(),
                "/bin/sh".into(),
                home.path()
                    .join("s_05c85dd431fb8428/events.jsonl")
                    .display()
                    .to_string(),
                prompt_clock,
                fakes::CONTEXT_WINDOW,
            ),
            inbox: rx,
            tools: Vec::new(),
            permissions: crate::Permissions {
                workspace: workspace.display().to_string(),
                credentials: credentials.clone(),
                credential_files: Vec::new(),
                rules,
            },
        },
        None,
    )
    .unwrap();
    (looped, home, workspace, credentials)
}

/// The rule a reviewer will offer (#294): the subject `npm test --watch`,
/// widened to `npm test`.
fn offer() -> RuleOffer {
    RuleOffer {
        subject: "npm test --watch".into(),
        prefix: "npm test".into(),
    }
}

/// An allow remembering `prefix` in `scope`.
fn allow(scope: RememberScope, prefix: &str) -> ReplyAnswer {
    ReplyAnswer::Approval {
        decision: Decision::Allow,
        feedback: None,
        remember: Some(Remember {
            scope,
            prefix: prefix.into(),
        }),
    }
}

/// An `executes` call of `tool` with `subject`, declaring no paths.
fn judged(subject: &str) -> Effects {
    Effects {
        deny_paths: Vec::new(),
        declared: DeclaredEffects {
            effects: vec![Effect::Executes],
            reversible: false,
            paths: None,
            confined: false,
        },
        subject: Some(subject.into()),
        prefix: None,
        always_reviewed: false,
        review_when_confined: false,
        hosts: None,
    }
}

#[test]
fn a_session_remember_adds_a_grant_the_next_call_judged_matches() {
    let (mut looped, home, workspace, credentials) = start(Arc::new(FakeRules::default()));
    let answered = looped
        .answered(
            "shell",
            Some(&offer()),
            &allow(RememberScope::Session, "npm test"),
        )
        .unwrap();
    assert_eq!(
        answered.grant,
        Some(Grant {
            tool: "shell".into(),
            prefix: "npm test".into(),
        })
    );
    assert_eq!(answered.rule, None);
    assert_eq!(answered.reason, None);
    // The next call judged in the same step matches the added grant.
    let standing: Result<StandingRules, RulesError> = Ok(StandingRules::default());
    let verdict = judge(
        "shell",
        &judged("npm test --watch"),
        &standing,
        &looped.grants,
        &crate::known_hosts::KnownHosts::default(),
        &workspace,
        &[],
        home.path(),
        &credentials,
        &[],
    );
    assert!(matches!(
        verdict,
        Verdict::Allow(Some(DecidedBy::SessionGrant))
    ));
}

#[test]
fn restore_after_only_failed_edits_preserves_earlier_work() {
    struct RestoreProbe {
        name: &'static str,
        workspace: PathBuf,
    }
    impl Tool for RestoreProbe {
        fn edit_path(&self, arguments: &Map<String, Value>) -> Option<String> {
            (self.name == "repair").then(|| arguments["path"].as_str().unwrap().to_owned())
        }
        fn restore_paths(&self, _: &Map<String, Value>) -> Vec<PathBuf> {
            if self.name == "discard" {
                vec![self.workspace.join("person.txt")]
            } else {
                Vec::new()
            }
        }

        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: self.name.into(),
                description: "Failed edit or working-tree restore.".into(),
                input_schema: json!({"type": "object"}),
                deferred: false,
                hosted: None,
            }
        }
        fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
            if self.name == "repair" {
                let mut effects = reads();
                effects.declared = declared(&[Effect::Writes], Some(&["person.txt"]));
                Ok(effects)
            } else {
                Ok(judged("git restore -- person.txt"))
            }
        }
        fn run(&self, _: &Map<String, Value>, _: &dyn Cancel, _: &dyn Emit) -> Output {
            if self.name == "repair" {
                Output {
                    error: Some(Failure {
                        code: ErrorCode::InvalidArguments,
                        message: "old_text did not match; file unchanged".into(),
                        provider: None,
                        retry_after_ms: None,
                    }),
                    ..Output::default()
                }
            } else {
                let status = std::process::Command::new("git")
                    .args(["restore", "--", "person.txt"])
                    .current_dir(&self.workspace)
                    .status()
                    .unwrap();
                assert!(status.success());
                Output::default()
            }
        }
    }
    let (mut looped, _home, workspace, _credentials) = start(Arc::new(FakeRules::default()));
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(&workspace)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
    };
    git(&["init", "-q"]);
    std::fs::write(workspace.join("person.txt"), "committed\n").unwrap();
    git(&["add", "person.txt"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        "fixture",
    ]);
    std::fs::write(workspace.join("person.txt"), "earlier uncommitted work\n").unwrap();
    let scripted_call = |name: &str, arguments: Value| {
        let mut reply = calls("", &[name]);
        if let Delta::ToolCallArguments(delta) = &mut reply.deltas[1] {
            delta.text = arguments.to_string();
        }
        reply.end.as_mut().unwrap().actions[0] = ReplyAction::ToolCall(ToolCallRequested {
            name: name.into(),
            arguments,
            provider_id: None,
            repair: None,
            ran_by: None,
            provider_item: None,
        });
        reply
    };
    looped.provider = Arc::new(fakes::ScriptedProvider::new(vec![
        scripted_call(
            "repair",
            json!({"path": "person.txt", "edits": [{"old_text": "missing", "new_text": "replacement"}]}),
        ),
        scripted_call("discard", json!({"command": "git restore -- person.txt"})),
        fakes::Scripted::text("done"),
    ]));
    let tools: Vec<(String, Arc<dyn Tool>)> = ["repair", "discard"]
        .into_iter()
        .map(|name| {
            (
                "builtin".into(),
                Arc::new(RestoreProbe {
                    name,
                    workspace: workspace.clone(),
                }) as Arc<dyn Tool>,
            )
        })
        .collect();
    looped.tools = register(tools).0;
    looped = looped.reviewer(
        Ok(crate::Reviewer {
            provider: Arc::new(fakes::ScriptedProvider::new(vec![
                fakes::Scripted::text("allow"),
                fakes::Scripted::text("allow"),
            ])),
            model: Model {
                reference: "fake/reviewer".into(),
                cost: None,
                subscription: false,
            },
            thinking_levels: Vec::new(),
            cache_lifetime: contract::events::CacheLifetime::OneHour,
            context_window: fakes::CONTEXT_WINDOW,
        }),
        crate::BlockLimits::default(),
    );
    let (inbox, rx) = mpsc::channel();
    looped.inbox = crate::inbox::queue::Queue::new(rx);
    inbox
        .send(Delivery::Prompt(
            Message {
                content: vec![ContentPart::Text {
                    text: "Try the edit, then undo only your own work.".into(),
                }],
                sender: Sender {
                    origin: Origin::Driver,
                    command_id: Some(CommandId("c_restore".into())),
                },
            },
            Ack(Box::new(|_| {})),
        ))
        .unwrap();
    looped.turn().unwrap();
    let lines = log::read(&_home.path().join("s_05c85dd431fb8428")).unwrap();
    let events: Vec<Value> = lines
        .iter()
        .map(|line| serde_json::to_value(line).unwrap())
        .collect();
    assert!(
        events
            .iter()
            .any(|line| line["kind"] == "tool_call_completed"
                && line["payload"]["status"] == "failed"),
        "the edit really failed: {events:#?}"
    );
    eprintln!(
        "reviewer allowed restore: {}",
        events
            .iter()
            .any(|line| line["kind"] == "permission_resolved"
                && line["payload"]["decision"] == "allow"
                && line["payload"]["decided_by"] == "reviewer")
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("person.txt")).unwrap(),
        "earlier uncommitted work\n",
        "a failed edit must not authorize discarding earlier work"
    );
}

fn requested_edit_path(call: &ToolCallRequested) -> Option<String> {
    call.arguments
        .get("path")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

#[test]
fn restore_guard_matches_symlink_edit_and_success_paths_after_resume() {
    use contract::events::FileChange;
    for successful in [false, true] {
        let (mut looped, home, workspace, _) = start(Arc::new(FakeRules::default()));
        std::fs::write(workspace.join("person.txt"), "earlier work").unwrap();
        std::os::unix::fs::symlink("person.txt", workspace.join("alias.txt")).unwrap();
        std::os::unix::fs::symlink(&workspace, workspace.join("directory")).unwrap();
        let action = ActionId("a_alias_edit".into());
        looped
            .write(
                &contract::events::Event::ToolCallRequested(ToolCallRequested {
                    name: "edit".into(),
                    arguments: json!({"path": "alias.txt"}),
                    provider_id: None,
                    repair: None,
                    ran_by: None,
                    provider_item: None,
                }),
                None,
                Some(&action),
            )
            .unwrap();
        let mut done = crate::completion::completed(String::new(), None);
        if successful {
            done.changes = Some(vec![FileChange {
                path: "person.txt".into(),
                added: 1,
                removed: 1,
            }]);
        } else {
            done.status = contract::events::CallStatus::Failed;
        }
        looped
            .write(
                &contract::events::Event::ToolCallCompleted(done),
                None,
                Some(&action),
            )
            .unwrap();
        for resumed in [false, true] {
            if resumed {
                let lines = log::read(&home.path().join("s_05c85dd431fb8428")).unwrap();
                looped.compaction.carry = crate::conversation::rebuild_and_sent(
                    &lines,
                    "fake/model",
                    &std::collections::HashSet::new(),
                    Default::default(),
                )
                .unwrap()
                .3;
            }
            for path in [
                "person.txt",
                "alias.txt",
                "directory/person.txt",
                "directory/alias.txt",
            ] {
                assert_eq!(
                    looped
                        .compaction
                        .carry
                        .restore_guard
                        .refused(&[workspace.join(path)], &workspace, requested_edit_path,)
                        .is_some(),
                    !successful,
                    "success={successful}, resumed={resumed}: {path}"
                );
            }
        }
    }
}

#[test]
fn restore_guard_uses_durable_edit_evidence_across_resume() {
    use contract::events::{CallStatus, Event, FileChange};

    // Lost work has many command and outcome cases; exercise admission without
    // spawning a shell for every spelling. The regression above runs real git.
    for tool in ["edit", "write"] {
        for outcome in [
            None,
            Some(CallStatus::Failed),
            Some(CallStatus::Denied),
            Some(CallStatus::Completed),
        ] {
            let (mut looped, home, workspace, _) = start(Arc::new(FakeRules::default()));
            let action = ActionId("a_edit_evidence".into());
            looped
                .write(
                    &Event::ToolCallRequested(ToolCallRequested {
                        name: tool.into(),
                        arguments: json!({"path": "person.txt"}),
                        provider_id: None,
                        repair: None,
                        ran_by: None,
                        provider_item: None,
                    }),
                    None,
                    Some(&action),
                )
                .unwrap();
            if let Some(status) = outcome {
                let mut done = crate::completion::completed(String::new(), None);
                done.status = status;
                // A failed completion must not count even if it carries changes.
                done.changes = Some(vec![FileChange {
                    path: "person.txt".into(),
                    added: 1,
                    removed: 1,
                }]);
                looped
                    .write(&Event::ToolCallCompleted(done), None, Some(&action))
                    .unwrap();
            }
            // A later failed edit must not erase an earlier success line.
            let later = ActionId("a_later_failed_edit".into());
            looped
                .write(
                    &Event::ToolCallRequested(ToolCallRequested {
                        name: tool.into(),
                        arguments: json!({"path": "person.txt"}),
                        provider_id: None,
                        repair: None,
                        ran_by: None,
                        provider_item: None,
                    }),
                    None,
                    Some(&later),
                )
                .unwrap();
            let mut failed = crate::completion::completed(String::new(), None);
            failed.status = CallStatus::Failed;
            looped
                .write(&Event::ToolCallCompleted(failed), None, Some(&later))
                .unwrap();
            let targets = [("person.txt", true), ("other.txt", false), (".", false)];
            for resumed in [false, true] {
                if resumed {
                    let lines = log::read(&home.path().join("s_05c85dd431fb8428")).unwrap();
                    let (_, _, _, carry) = crate::conversation::rebuild_and_sent(
                        &lines,
                        "fake/model",
                        &std::collections::HashSet::new(),
                        Default::default(),
                    )
                    .unwrap();
                    looped.compaction.carry = carry;
                    // Reviewer text is not the source of the guard's evidence.
                    looped.reviewed.clear();
                }
                for (path, destructive) in targets {
                    let expected = destructive && outcome != Some(CallStatus::Completed);
                    let refused = looped.compaction.carry.restore_guard.refused(
                        &[workspace.join(path)],
                        &workspace,
                        requested_edit_path,
                    );
                    assert_eq!(
                        refused.is_some(),
                        expected,
                        "{tool}: {outcome:?}, resumed={resumed}: {path}"
                    );
                }
            }
        }
    }
}

#[test]
fn restore_guard_compaction_and_no_change_success_do_not_invent_edit_evidence() {
    use contract::events::{CompactionCompleted, Event};
    let (mut looped, _home, workspace, _) = start(Arc::new(FakeRules::default()));
    assert_eq!(
        looped.compaction.carry.restore_guard.refused(
            &[workspace.join("person.txt")],
            &workspace,
            requested_edit_path
        ),
        None
    );
    let action = ActionId("a_no_change".into());
    looped
        .write(
            &Event::ToolCallRequested(ToolCallRequested {
                name: "edit".into(),
                arguments: json!({"path": "person.txt"}),
                provider_id: None,
                repair: None,
                ran_by: None,
                provider_item: None,
            }),
            None,
            Some(&action),
        )
        .unwrap();
    looped
        .write(
            &Event::ToolCallCompleted(crate::completion::completed(String::new(), None)),
            None,
            Some(&action),
        )
        .unwrap();
    assert!(
        looped
            .compaction
            .carry
            .restore_guard
            .refused(
                &[workspace.join("person.txt")],
                &workspace,
                requested_edit_path
            )
            .is_some()
    );
    for outcome in [Outcome::Failed, Outcome::Completed] {
        looped
            .write(
                &Event::CompactionCompleted(CompactionCompleted {
                    outcome,
                    error: None,
                    note: None,
                    tokens_before: 1000,
                    instructions: None,
                }),
                None,
                None,
            )
            .unwrap();
        assert_eq!(
            looped
                .compaction
                .carry
                .restore_guard
                .refused(
                    &[workspace.join("person.txt")],
                    &workspace,
                    requested_edit_path
                )
                .is_some(),
            outcome == Outcome::Failed
        );
    }
}

#[test]
fn codemode_inner_restore_cannot_discard_work_after_a_failed_edit() {
    use contract::events::{CallStatus, Event};
    struct CodeMode;
    impl Tool for CodeMode {
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: "codemode".into(),
                description: "Code mode host seam.".into(),
                input_schema: json!({"type": "object"}),
                deferred: false,
                hosted: None,
            }
        }
        fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
            Ok(reads())
        }
        fn run(
            &self,
            _: &Map<String, Value>,
            _: &dyn Cancel,
            _: &dyn contract::emit::Emit,
        ) -> Output {
            unreachable!()
        }
        fn run_with_effects(
            &self,
            _: &Map<String, Value>,
            _: &Effects,
            _: &dyn Cancel,
            _: &dyn contract::emit::Emit,
            ask: &dyn contract::tool::Ask,
        ) -> Output {
            // The seam used by host.tool in a codemode script, not a model call.
            let done = ask
                .inner_calls()
                .unwrap()
                .run(
                    "codemode",
                    "shell",
                    json!({"command": "git restore -- person.txt"}),
                )
                .unwrap();
            assert_eq!(done.status, CallStatus::Denied);
            assert!(format!("{:?}", done.content).contains("no success line"));
            Output::default()
        }
    }
    struct Shell(PathBuf);
    impl Tool for Shell {
        fn restore_paths(&self, _: &Map<String, Value>) -> Vec<PathBuf> {
            vec![self.0.join("person.txt")]
        }
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: "shell".into(),
                description: "Must never run.".into(),
                input_schema: json!({"type": "object"}),
                deferred: false,
                hosted: None,
            }
        }
        fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
            Ok(judged("git restore -- person.txt"))
        }
        fn run(
            &self,
            _: &Map<String, Value>,
            _: &dyn Cancel,
            _: &dyn contract::emit::Emit,
        ) -> Output {
            panic!("inner restore discarded earlier work")
        }
    }
    let (mut looped, _home, workspace, _) = start(Arc::new(FakeRules::default()));
    looped
        .write(
            &Event::ToolCallRequested(ToolCallRequested {
                name: "edit".into(),
                arguments: json!({"path": "person.txt"}),
                provider_id: None,
                repair: None,
                ran_by: None,
                provider_item: None,
            }),
            None,
            Some(&ActionId("a_failed_edit".into())),
        )
        .unwrap();
    looped.tools = register(vec![
        ("builtin".into(), Arc::new(CodeMode) as Arc<dyn Tool>),
        (
            "builtin".into(),
            Arc::new(Shell(workspace)) as Arc<dyn Tool>,
        ),
        (
            "builtin".into(),
            Arc::new(Named("edit", "Edit declaration.")) as Arc<dyn Tool>,
        ),
    ])
    .0;
    looped.provider = Arc::new(fakes::ScriptedProvider::new(vec![
        calls("", &["codemode"]),
        fakes::Scripted::text("done"),
    ]));
    let (inbox, rx) = mpsc::channel();
    looped.inbox = crate::inbox::queue::Queue::new(rx);
    inbox
        .send(Delivery::Prompt(
            Message {
                content: vec![ContentPart::Text {
                    text: "Run the script.".into(),
                }],
                sender: Sender {
                    origin: Origin::Driver,
                    command_id: Some(CommandId("c_code_restore".into())),
                },
            },
            Ack(Box::new(|_| {})),
        ))
        .unwrap();
    looped.turn().unwrap();
}

#[test]
fn reviewer_disabled_allows_the_reviewer_fallback() {
    let (looped, _home, _workspace, _credentials) = start(Arc::new(FakeRules::default()));
    let looped = looped.reviewer_enabled(false);
    assert!(matches!(
        looped.judge_call("shell", &judged("npm test")),
        Verdict::Allow(Some(DecidedBy::ReviewerDisabled))
    ));
}

#[test]
fn a_project_remember_appends_a_rule_and_names_it_on_the_line() {
    let rules = Arc::new(FakeRules::default());
    let (mut looped, _home, _workspace, _credentials) = start(Arc::clone(&rules));
    let answered = looped
        .answered(
            "shell",
            Some(&offer()),
            &allow(RememberScope::Project, "npm test"),
        )
        .unwrap();
    assert_eq!(answered.grant, None);
    assert_eq!(
        answered.rule,
        Some(Grant {
            tool: "shell".into(),
            prefix: "npm test".into(),
        })
    );
    assert_eq!(answered.reason, None);
    assert_eq!(
        *rules.remembered.lock().unwrap(),
        [(
            "shell".to_owned(),
            "npm test".to_owned(),
            SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID")
        )]
    );
}

#[test]
fn a_failing_project_remember_still_allows_the_call_and_says_why() {
    let rules = Arc::new(FakeRules::default());
    rules.fail(RulesError("projects/k/rules:1: bad line".into()));
    let (mut looped, _home, _workspace, _credentials) = start(Arc::clone(&rules));
    let answered = looped
        .answered(
            "shell",
            Some(&offer()),
            &allow(RememberScope::Project, "npm test"),
        )
        .unwrap();
    assert_eq!(answered.grant, None);
    assert_eq!(answered.rule, None);
    let reason = answered.reason.unwrap();
    assert!(reason.contains("could not be saved"), "{reason}");
    assert!(reason.contains("projects/k/rules:1: bad line"), "{reason}");
    assert!(rules.remembered.lock().unwrap().is_empty());
}

#[test]
fn a_standing_ask_passes_no_offer_so_a_remember_does_not_fit() {
    let (mut looped, _home, _workspace, _credentials) = start(Arc::new(FakeRules::default()));
    assert!(
        looped
            .answered("shell", None, &allow(RememberScope::Session, "npm test"))
            .is_none()
    );
    assert!(looped.grants.is_empty());
}

#[test]
fn a_persons_allow_line_carries_what_was_remembered() {
    let remembered = |grant: Option<Grant>, rule: Option<Grant>, reason: Option<String>| {
        super::Answered {
            decision: Decision::Allow,
            feedback: None,
            grant,
            rule,
            reason,
        }
        .allow(RequestId("r_1".into()), None)
    };
    let grant = Grant {
        tool: "shell".into(),
        prefix: "npm test".into(),
    };
    // A remembered session grant rides `grant`.
    let line = remembered(Some(grant.clone()), None, None);
    assert_eq!(line.request_id, Some(RequestId("r_1".into())));
    assert_eq!(line.decision, Decision::Allow);
    assert_eq!(line.decided_by, DecidedBy::Person);
    assert_eq!(line.grant, Some(grant));
    assert_eq!(line.rule, None);
    assert_eq!(line.reason, None);
    // A remembered project rule rides `rule`.
    let line = remembered(
        None,
        Some(Grant {
            tool: "shell".into(),
            prefix: "npm test".into(),
        }),
        None,
    );
    assert_eq!(line.grant, None);
    assert_eq!(
        line.rule,
        Some(Grant {
            tool: "shell".into(),
            prefix: "npm test".into(),
        })
    );
    assert_eq!(line.reason, None);
    // A rule that could not be saved rides `reason`, with no `rule`.
    let line = remembered(None, None, Some("The rule could not be saved.".into()));
    assert_eq!(line.grant, None);
    assert_eq!(line.rule, None);
    assert_eq!(line.reason, Some("The rule could not be saved.".into()));
}

const TURN_DEADLINE: Duration = Duration::from_secs(10);

/// A tool whose result carries `jobs` and nothing else the model sees.
struct Lines {
    name: &'static str,
    jobs: Vec<contract::jobs::JobRecord>,
    settle: Option<Settle>,
}

impl Tool for Lines {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.to_owned(),
            description: "Returns job lines.".to_owned(),
            input_schema: json!({"type": "object", "additionalProperties": false}),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
        Ok(reads())
    }

    fn run(&self, _: &Map<String, Value>, _: &dyn Cancel, _: &dyn Emit) -> Output {
        Output {
            content: vec![ContentPart::Text {
                text: "ok\n".into(),
            }],
            jobs: self.jobs.clone(),
            settle: self.settle.clone(),
            ..Output::default()
        }
    }
}

/// Wakes the condvar a cancelled call waits on. The call holds that mutex
/// across the check and the wait, so a cancel cannot notify nobody.
struct Nudge(Arc<(Mutex<bool>, Condvar)>);

impl Wake for Nudge {
    fn wake(&self) {
        let (lock, cv) = &*self.0;
        let _guard = lock.lock().unwrap();
        cv.notify_all();
    }
}

/// A call that returns `jobs` only after the turn cancels it.
struct Hold {
    jobs: Vec<contract::jobs::JobRecord>,
    settle: Option<Settle>,
    /// The error the call returns once cancelled, if any.
    error: Option<Failure>,
    started: Arc<(Mutex<bool>, Condvar)>,
}

impl Tool for Hold {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "jobber".to_owned(),
            description: "Returns job lines after cancel.".to_owned(),
            input_schema: json!({"type": "object", "additionalProperties": false}),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
        Ok(reads())
    }

    fn run(&self, _: &Map<String, Value>, cancel: &dyn Cancel, _: &dyn Emit) -> Output {
        let (lock, cv) = &*self.started;
        let mut guard = lock.lock().unwrap();
        *guard = true;
        cv.notify_all();
        let wake: Arc<dyn Wake> = Arc::new(Nudge(Arc::clone(&self.started)));
        cancel.subscribe(Arc::downgrade(&wake));
        while !cancel.is_cancelled() {
            let _alive = &wake;
            guard = cv.wait(guard).unwrap();
        }
        Output {
            content: vec![ContentPart::Text {
                text: "ok\n".into(),
            }],
            error: self.error.clone(),
            jobs: self.jobs.clone(),
            settle: self.settle.clone(),
            ..Output::default()
        }
    }
}

fn reads() -> Effects {
    Effects {
        deny_paths: Vec::new(),
        declared: DeclaredEffects {
            effects: vec![Effect::Reads],
            reversible: true,
            paths: None,
            confined: false,
        },
        subject: Some(String::new()),
        prefix: None,
        always_reviewed: false,
        review_when_confined: false,
        hosts: None,
    }
}

/// A reply that calls `names`, each with `{}`, after `text`.
fn calls(text: &str, names: &[&str]) -> fakes::Scripted {
    let mut end = fakes::reply(text);
    let mut deltas = vec![Delta::Text(TextDelta { text: text.into() })];
    for (index, name) in names.iter().enumerate() {
        let arguments = json!({});
        deltas.push(Delta::ToolCallArguments(ToolCallArgumentsDelta {
            index: u32::try_from(index).unwrap(),
            name: Some((*name).into()),
            text: arguments.to_string(),
        }));
        end.actions.push(ReplyAction::ToolCall(ToolCallRequested {
            name: (*name).into(),
            arguments,
            provider_id: None,
            repair: None,
            ran_by: None,
            provider_item: None,
        }));
    }
    fakes::Scripted {
        deltas,
        end: Ok(end),
    }
}

fn started_line(id: &str) -> contract::jobs::JobRecord {
    contract::jobs::JobRecord::Started(JobStarted {
        job_id: JobId(id.into()),
        tool: Some("shell".into()),
        extension: None,
        description: "npm test".into(),
        output_path: format!("artifacts/{id}.log"),

        pgid: None,
        start_time: None,
        kind: None,
    })
}

fn delegate_started_line(id: &str) -> contract::jobs::JobRecord {
    contract::jobs::JobRecord::DelegateStarted(DelegateStarted {
        job_id: JobId(id.into()),
        delegate_session_id: SessionId::parse(("s_d000000000000001".to_owned()).as_str())
            .expect("canonical session ID"),
        model: "fiber:fake/m".into(),
        workspace: "/w".into(),
        worktree: None,
        forked_from: None,
    })
}

fn delegate_finished_line(id: &str) -> contract::jobs::JobRecord {
    contract::jobs::JobRecord::DelegateFinished(DelegateFinished {
        job_id: JobId(id.into()),
        text: "Done.".into(),
        artifact: None,
        artifact_absolute: None,
        questions: None,
        usage: contract::shapes::Usage {
            tokens: contract::shapes::Tokens {
                input: 0,
                cache_read: 0,
                cache_write: std::collections::BTreeMap::new(),
                output: 0,
            },
            cost: Some(0.0),
            subscription_cost: 0.0,
        },
        worktree: None,

        changed_by: None,
        branches: None,
    })
}

fn failed_line(id: &str) -> contract::jobs::JobRecord {
    contract::jobs::JobRecord::Completed(JobCompleted {
        job_id: JobId(id.into()),
        status: Outcome::Failed,
        error: Some(Failure {
            code: ErrorCode::NonzeroExit,
            message: "Exit code 1.".into(),
            retry_after_ms: None,
            provider: None,
        }),
        process: Some(Process {
            exit_code: Some(1),
            signal: None,
            timed_out: false,
        }),
        output_tail: Some("1 failing\n".into()),

        notice: None,
        changed_by: None,
        protected_paths: None,
    })
}

struct Ran {
    outcome: Option<TurnOutcome>,
    requests: Vec<ModelRequest>,
    lines: Vec<Envelope>,
    homes: Vec<String>,
    turns_left: usize,
}

#[track_caller]
fn run_turn(
    tools: Vec<Arc<dyn Tool>>,
    script: Vec<fakes::Scripted>,
    cancel: Arc<crate::TurnCancel>,
) -> Ran {
    let home = fakes::TempDir::new("fiber-job-lines");
    let workspace = home.path().join("workspace");
    let credentials = home.path().join("credentials");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&credentials).unwrap();
    let clock: Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
    let log = Arc::new(
        Log::create(
            home.path(),
            SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
            Arc::clone(&clock),
        )
        .unwrap(),
    );
    let provider = Arc::new(fakes::ScriptedProvider::new(script));
    let (inbox, rx) = mpsc::channel();
    inbox
        .send(Delivery::Prompt(
            Message {
                content: vec![ContentPart::Text { text: "go".into() }],
                sender: Sender {
                    origin: Origin::Driver,
                    command_id: Some(CommandId("c_go".into())),
                },
            },
            Ack(Box::new(|_| {})),
        ))
        .unwrap();
    let rules: Arc<dyn Rules> = Arc::new(FakeRules::default());
    let mut looped = Loop::start(
        crate::Session {
            log,
            provider: Arc::clone(&provider) as Arc<dyn Provider>,
            model: Model {
                reference: "fake/model".into(),
                cost: None,
                subscription: false,
            },
            prompt: crate::prompt::PromptInputs::new(
                home.path().to_path_buf(),
                "/bin/sh".into(),
                home.path()
                    .join("s_05c85dd431fb8428/events.jsonl")
                    .display()
                    .to_string(),
                Arc::clone(&clock),
                fakes::CONTEXT_WINDOW,
            ),
            inbox: rx,
            tools: tools
                .into_iter()
                .map(|tool| ("builtin".to_owned(), tool))
                .collect(),
            permissions: crate::Permissions {
                workspace: workspace.display().to_string(),
                credentials,
                credential_files: Vec::new(),
                rules,
            },
        },
        None,
    )
    .unwrap()
    .cancelled_by(cancel);
    let (done_tx, done_rx) = mpsc::channel();
    thread::spawn(move || {
        let outcome = looped.turn();
        let _sent = done_tx.send((outcome, looped.call_turns.len()));
    });
    let (outcome, turns_left) = Deadline::after(TURN_DEADLINE)
        .recv(&done_rx)
        .expect("the turn ended");
    let outcome = outcome.unwrap();
    drop(inbox);
    let lines = log::read(&home.path().join("s_05c85dd431fb8428")).unwrap();
    Ran {
        outcome,
        requests: provider.requests(),
        lines,
        homes: home_spellings(home.path()),
        turns_left,
    }
}

fn home_spellings(path: &std::path::Path) -> Vec<String> {
    let raw = path.display().to_string();
    let canonical = path
        .canonicalize()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| raw.clone());
    let mut homes = vec![raw, canonical];
    homes.sort_by_key(|home| std::cmp::Reverse(home.len()));
    homes.dedup();
    homes
}

fn scrub(text: &str, homes: &[String]) -> String {
    let mut text = text.to_owned();
    for home in homes {
        text = text.replace(home.as_str(), "$HOME");
    }
    text
}

/// The conversation with this run's paths and action ids removed, so two
/// runs can be compared. Job lines render nothing, so they must not appear.
fn scrubbed(request: &ModelRequest, homes: &[String]) -> (Option<usize>, Vec<Input>) {
    let mut conversation = request.conversation.to_vec();
    for input in &mut conversation {
        match input {
            Input::User { text, .. } => *text = scrub(text, homes),
            Input::Assistant {
                text,
                provider_item,
                ..
            } => {
                *text = scrub(text, homes);
                if let Some(item) = provider_item {
                    *item = serde_json::from_str(&scrub(&item.to_string(), homes)).unwrap();
                }
            }
            Input::Reasoning {
                text,
                provider_item,
                ..
            } => {
                *text = scrub(text, homes);
                if let Some(item) = provider_item {
                    *item = serde_json::from_str(&scrub(&item.to_string(), homes)).unwrap();
                }
            }
            Input::ToolCall {
                action_id, call, ..
            } => {
                action_id.0 = "a_".into();
                call.arguments =
                    serde_json::from_str(&scrub(&call.arguments.to_string(), homes)).unwrap();
            }
            Input::ToolSearchResult { action_id, .. } => action_id.0 = "a_".into(),
            Input::ToolResult {
                action_id, text, ..
            } => {
                action_id.0 = "a_".into();
                *text = scrub(text, homes);
            }
        }
    }
    (request.previous_end, conversation)
}

fn durable(lines: &[Envelope]) -> Vec<&Envelope> {
    lines.iter().filter(|line| line.seq.is_some()).collect()
}

fn kinds(lines: &[Envelope]) -> Vec<EventKind> {
    lines.iter().map(|line| line.kind()).collect()
}

const TURN_PREFIX: [EventKind; 4] = [
    EventKind::SessionStarted,
    EventKind::PreambleBuilt,
    EventKind::OpeningMessage,
    EventKind::TurnStarted,
];
const CALL_STEP: [EventKind; 6] = [
    EventKind::StepStarted,
    EventKind::AssistantMessageStarted,
    EventKind::TextCompleted,
    EventKind::ToolCallRequested,
    EventKind::UsageRecorded,
    EventKind::AssistantMessageCompleted,
];
const FINAL_STEP: [EventKind; 6] = [
    EventKind::StepStarted,
    EventKind::AssistantMessageStarted,
    EventKind::TextCompleted,
    EventKind::UsageRecorded,
    EventKind::AssistantMessageCompleted,
    EventKind::TurnCompleted,
];

/// `job_started`, `job_completed`, `tool_call_completed` for `id`, consecutive
/// and under one action.
fn assert_job_triplet(lines: &[Envelope], id: &str, status: &str) -> ActionId {
    let lines = durable(lines);
    let index = lines
        .iter()
        .position(|line| line.kind() == EventKind::JobStarted && line.payload["job_id"] == id)
        .unwrap_or_else(|| panic!("no job_started for {id}"));
    let three = &lines[index..index + 3];
    assert_eq!(three[0].kind(), EventKind::JobStarted);
    assert_eq!(three[1].kind(), EventKind::JobCompleted);
    assert_eq!(three[2].kind(), EventKind::ToolCallCompleted);
    let action = three[0].action_id.clone().unwrap();
    assert!(action.0.starts_with("a_"), "{}", action.0);
    assert_eq!(three[1].action_id.as_ref(), Some(&action));
    assert_eq!(three[2].action_id.as_ref(), Some(&action));
    assert_eq!(three[0].payload["tool"], "shell");
    assert!(three[0].payload.get("extension").is_none());
    assert_eq!(three[0].payload["description"], "npm test");
    assert_eq!(
        three[0].payload["output_path"],
        format!("artifacts/{id}.log")
    );
    assert_eq!(three[1].payload["job_id"], id);
    assert_eq!(three[1].payload["status"], "failed");
    assert_eq!(three[1].payload["error"]["code"], "nonzero_exit");
    assert_eq!(three[1].payload["error"]["message"], "Exit code 1.");
    assert_eq!(three[1].payload["process"]["exit_code"], 1);
    assert_eq!(three[1].payload["process"]["timed_out"], false);
    assert!(three[1].payload["process"].get("signal").is_none());
    assert_eq!(three[1].payload["output_tail"], "1 failing\n");
    assert_eq!(three[2].payload["status"], status);
    assert_eq!(three[2].payload["content"][0]["text"], "ok\n");
    action
}

#[test]
fn a_calls_job_lines_are_written_before_its_completion_and_render_nothing() {
    let id = "j_5e10c0ffee123456";
    let with = run_turn(
        vec![Arc::new(Lines {
            name: "jobber",
            jobs: vec![started_line(id), failed_line(id)],
            settle: None,
        })],
        vec![
            calls("Checking.", &["jobber"]),
            fakes::Scripted::text("Done."),
        ],
        Arc::new(crate::TurnCancel::default()),
    );
    let without = run_turn(
        vec![Arc::new(Lines {
            name: "jobber",
            jobs: Vec::new(),
            settle: None,
        })],
        vec![
            calls("Checking.", &["jobber"]),
            fakes::Scripted::text("Done."),
        ],
        Arc::new(crate::TurnCancel::default()),
    );
    assert_eq!(with.outcome, Some(TurnOutcome::Completed));
    assert_eq!(without.outcome, Some(TurnOutcome::Completed));
    let expected = [
        &TURN_PREFIX[..],
        &CALL_STEP[..],
        &[
            EventKind::ToolCallStarted,
            EventKind::JobStarted,
            EventKind::JobCompleted,
            EventKind::ToolCallCompleted,
        ][..],
        &FINAL_STEP[..],
    ]
    .concat();
    assert_kinds_multiset(&kinds(&with.lines), &expected, &[], None, COUNT_DOC);
    let expected = [
        &TURN_PREFIX[..],
        &CALL_STEP[..],
        &[EventKind::ToolCallStarted, EventKind::ToolCallCompleted][..],
        &FINAL_STEP[..],
    ]
    .concat();
    assert_kinds_multiset(&kinds(&without.lines), &expected, &[], None, COUNT_DOC);
    assert_job_triplet(&with.lines, id, "completed");
    assert_eq!(with.requests.len(), 2);
    assert_eq!(
        scrubbed(&with.requests[1], &with.homes),
        scrubbed(&without.requests[1], &without.homes)
    );
}

#[test]
fn a_calls_delegate_records_are_written_in_order_under_its_action() {
    let id = "j_de1e6a7e12345678";
    let with = run_turn(
        vec![Arc::new(Lines {
            name: "jobber",
            jobs: vec![
                started_line(id),
                delegate_started_line(id),
                delegate_finished_line(id),
                failed_line(id),
            ],
            settle: None,
        })],
        vec![
            calls("Checking.", &["jobber"]),
            fakes::Scripted::text("Done."),
        ],
        Arc::new(crate::TurnCancel::default()),
    );
    assert_eq!(with.outcome, Some(TurnOutcome::Completed));
    let lines = durable(&with.lines);
    let index = lines
        .iter()
        .position(|line| line.kind() == EventKind::JobStarted)
        .expect("a job_started line");
    let five = &lines[index..index + 5];
    assert_eq!(
        [
            five[0].kind(),
            five[1].kind(),
            five[2].kind(),
            five[3].kind(),
            five[4].kind()
        ],
        [
            EventKind::JobStarted,
            EventKind::DelegateStarted,
            EventKind::DelegateFinished,
            EventKind::JobCompleted,
            EventKind::ToolCallCompleted
        ]
    );
    let action = five[0].action_id.clone().unwrap();
    assert!(action.0.starts_with("a_"));
    for line in &five[..4] {
        assert_eq!(line.action_id.as_ref(), Some(&action));
    }
    assert_eq!(five[1].payload["delegate_session_id"], "s_d000000000000001");
    assert_eq!(five[1].payload["model"], "fiber:fake/m");
    assert_eq!(five[2].payload["job_id"], id);
    assert_eq!(five[2].payload["text"], "Done.");
    assert!(five[2].payload.get("artifact").is_none());
    assert_eq!(five[3].payload["status"], "failed");
}

#[test]
fn two_calls_write_their_job_lines_in_request_order() {
    let first = "j_aaaaaaaaaaaaaaaa";
    let second = "j_bbbbbbbbbbbbbbbb";
    let ran = run_turn(
        vec![
            Arc::new(Lines {
                name: "first",
                jobs: vec![started_line(first), failed_line(first)],
                settle: None,
            }),
            Arc::new(Lines {
                name: "second",
                jobs: vec![started_line(second), failed_line(second)],
                settle: None,
            }),
        ],
        vec![
            calls("Checking.", &["first", "second"]),
            fakes::Scripted::text("Done."),
        ],
        Arc::new(crate::TurnCancel::default()),
    );
    assert_eq!(ran.outcome, Some(TurnOutcome::Completed));
    let expected = [
        &TURN_PREFIX[..],
        &[
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::ToolCallRequested,
            EventKind::ToolCallRequested,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
        ][..],
        &[
            EventKind::ToolCallStarted,
            EventKind::ToolCallStarted,
            EventKind::JobStarted,
            EventKind::JobCompleted,
            EventKind::ToolCallCompleted,
            EventKind::JobStarted,
            EventKind::JobCompleted,
            EventKind::ToolCallCompleted,
        ][..],
        &FINAL_STEP[..],
    ]
    .concat();
    assert_kinds_multiset(&kinds(&ran.lines), &expected, &[], None, COUNT_DOC);
    assert_order(
        &kinds(&ran.lines),
        ("tool_call_completed", "job_started"),
        Relation::After,
        "Return every result to the model in the order the calls were requested, and take the next step.",
    );
    let lines = durable(&ran.lines);
    let first_at = lines
        .iter()
        .position(|line| line.kind() == EventKind::JobStarted)
        .unwrap();
    let second_at = lines
        .iter()
        .rposition(|line| line.kind() == EventKind::JobStarted)
        .unwrap();
    assert_eq!(lines[first_at].payload["job_id"], first);
    assert_eq!(lines[second_at].payload["job_id"], second);
    let first_action = lines[first_at].action_id.clone().unwrap();
    let second_action = lines[second_at].action_id.clone().unwrap();
    assert_ne!(first_action, second_action);
    for offset in 0..3 {
        assert_eq!(
            lines[first_at + offset].action_id.as_ref(),
            Some(&first_action)
        );
        assert_eq!(
            lines[second_at + offset].action_id.as_ref(),
            Some(&second_action)
        );
    }
    assert!(lines[second_at].seq > lines[first_at + 2].seq);
}

#[test]
fn a_cancelled_call_still_writes_its_job_lines() {
    let id = "j_5e10c0ffee123456";
    let started = Arc::new((Mutex::new(false), Condvar::new()));
    let watch = Arc::clone(&started);
    let cancel = Arc::new(crate::TurnCancel::default());
    let cancel_watch = Arc::clone(&cancel);
    let watcher = thread::spawn(move || {
        let (lock, cv) = &*watch;
        let guard = lock.lock().unwrap();
        let (guard, timeout) = cv
            .wait_timeout_while(guard, TURN_DEADLINE, |started| !*started)
            .unwrap();
        assert!(!timeout.timed_out() && *guard, "the call did not start");
        drop(guard);
        assert!(cancel_watch.cancel());
    });
    let ran = run_turn(
        vec![Arc::new(Hold {
            jobs: vec![started_line(id), failed_line(id)],
            error: None,
            started,
            settle: None,
        })],
        vec![
            calls("Checking.", &["jobber"]),
            fakes::Scripted::text("Done."),
        ],
        cancel,
    );
    watcher.join().unwrap();
    assert_eq!(ran.outcome, Some(TurnOutcome::Interrupted));
    let expected = [
        &TURN_PREFIX[..],
        &CALL_STEP[..],
        &[
            EventKind::ToolCallStarted,
            EventKind::JobStarted,
            EventKind::JobCompleted,
            EventKind::ToolCallCompleted,
            EventKind::TurnCompleted,
        ][..],
    ]
    .concat();
    assert_kinds_multiset(&kinds(&ran.lines), &expected, &[], None, COUNT_DOC);
    assert_job_triplet(&ran.lines, id, "cancelled");
}

/// A call whose server failed to start, or died and came back, on this
/// call: carrying the server lines the loop writes, failed with `error`.
struct Broken {
    name: &'static str,
    error: Option<Failure>,
    servers: Vec<ServerRecord>,
}

impl Tool for Broken {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.to_owned(),
            description: "Starts a server that never answers.".to_owned(),
            input_schema: json!({"type": "object", "additionalProperties": false}),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
        Ok(reads())
    }

    fn run(&self, _: &Map<String, Value>, _: &dyn Cancel, _: &dyn Emit) -> Output {
        Output {
            content: vec![ContentPart::Text {
                text: "unavailable\n".into(),
            }],
            error: self.error.clone(),
            servers: self.servers.clone(),
            ..Output::default()
        }
    }
}

#[test]
fn a_calls_server_failed_is_written_under_its_action_before_its_completion() {
    let failed = McpServerFailed {
        server: "fx".into(),
        reason: ServerFailure::Deadline,
        will_restart: false,
        error: Failure {
            code: ErrorCode::McpServerUnavailable,
            message: "The MCP server `fx` did not answer before its startup deadline of 5000 ms. Raise `startup_timeout_ms` under `mcp.servers.fx` if it needs longer.".into(),
            retry_after_ms: None,
            provider: None,
        },
    };
    let ran = run_turn(
        vec![Arc::new(Broken {
            name: "breaker",
            error: Some(failed.error.clone()),
            servers: vec![ServerRecord::Failed(failed.clone())],
        })],
        vec![
            calls("Checking.", &["breaker"]),
            fakes::Scripted::text("Done."),
        ],
        Arc::new(crate::TurnCancel::default()),
    );
    assert_eq!(ran.outcome, Some(TurnOutcome::Completed));
    let expected = [
        &TURN_PREFIX[..],
        &CALL_STEP[..],
        &[
            EventKind::ToolCallStarted,
            EventKind::McpServerFailed,
            EventKind::ToolCallCompleted,
        ][..],
        &FINAL_STEP[..],
    ]
    .concat();
    assert_kinds_multiset(&kinds(&ran.lines), &expected, &[], None, COUNT_DOC);
    let lines = durable(&ran.lines);
    let index = lines
        .iter()
        .position(|line| line.kind() == EventKind::McpServerFailed)
        .unwrap_or_else(|| panic!("no mcp_server_failed"));
    let pair = &lines[index..index + 2];
    assert_eq!(pair[0].kind(), EventKind::McpServerFailed);
    assert_eq!(pair[1].kind(), EventKind::ToolCallCompleted);
    let action = pair[0].action_id.clone().unwrap();
    assert!(action.0.starts_with("a_"), "{}", action.0);
    assert_eq!(pair[1].action_id.as_ref(), Some(&action));
    assert_eq!(pair[0].payload["server"], "fx");
    assert_eq!(pair[0].payload["reason"], "deadline");
    assert_eq!(pair[0].payload["will_restart"], false);
    assert_eq!(pair[0].payload["error"]["code"], "mcp_server_unavailable");
    assert_eq!(pair[1].payload["status"], "failed");
    assert_eq!(pair[1].payload["error"]["code"], "mcp_server_unavailable");
}

#[test]
fn a_calls_server_lines_are_written_in_order_under_its_action() {
    let failed = McpServerFailed {
        server: "fx".into(),
        reason: ServerFailure::Died,
        will_restart: true,
        error: Failure {
            code: ErrorCode::McpServerUnavailable,
            message: "The MCP server `fx` exited; Fiber restarts it on the next call.".into(),
            retry_after_ms: None,
            provider: None,
        },
    };
    let ran = run_turn(
        vec![Arc::new(Broken {
            name: "breaker",
            error: None,
            servers: vec![
                ServerRecord::Failed(failed),
                ServerRecord::Ready(McpServerReady {
                    server: "fx".into(),
                }),
            ],
        })],
        vec![
            calls("Checking.", &["breaker"]),
            fakes::Scripted::text("Done."),
        ],
        Arc::new(crate::TurnCancel::default()),
    );
    assert_eq!(ran.outcome, Some(TurnOutcome::Completed));
    let expected = [
        &TURN_PREFIX[..],
        &CALL_STEP[..],
        &[
            EventKind::ToolCallStarted,
            EventKind::McpServerFailed,
            EventKind::McpServerReady,
            EventKind::ToolCallCompleted,
        ][..],
        &FINAL_STEP[..],
    ]
    .concat();
    assert_kinds_multiset(&kinds(&ran.lines), &expected, &[], None, COUNT_DOC);
    let lines = durable(&ran.lines);
    let index = lines
        .iter()
        .position(|line| line.kind() == EventKind::McpServerFailed)
        .unwrap_or_else(|| panic!("no mcp_server_failed"));
    let three = &lines[index..index + 3];
    assert_eq!(
        three.iter().map(|line| line.kind()).collect::<Vec<_>>(),
        [
            EventKind::McpServerFailed,
            EventKind::McpServerReady,
            EventKind::ToolCallCompleted,
        ],
    );
    let action = three[0].action_id.clone().unwrap();
    assert!(action.0.starts_with("a_"), "{}", action.0);
    assert_eq!(three[1].action_id.as_ref(), Some(&action));
    assert_eq!(three[2].action_id.as_ref(), Some(&action));
    assert_eq!(three[0].payload["reason"], "died");
    assert_eq!(three[0].payload["will_restart"], true);
    assert_eq!(three[1].payload["server"], "fx");
    assert_eq!(three[2].payload["status"], "completed");
}

#[test]
fn a_call_that_returns_an_error_after_its_turn_is_cancelled_ends_failed() {
    let started = Arc::new((Mutex::new(false), Condvar::new()));
    let watch = Arc::clone(&started);
    let cancel = Arc::new(crate::TurnCancel::default());
    let cancel_watch = Arc::clone(&cancel);
    let watcher = thread::spawn(move || {
        let (lock, cv) = &*watch;
        let guard = lock.lock().unwrap();
        let (guard, timeout) = cv
            .wait_timeout_while(guard, TURN_DEADLINE, |started| !*started)
            .unwrap();
        assert!(!timeout.timed_out() && *guard, "the call did not start");
        drop(guard);
        assert!(cancel_watch.cancel());
    });
    let ran = run_turn(
        vec![Arc::new(Hold {
            jobs: Vec::new(),
            error: Some(Failure {
                code: ErrorCode::McpCancelRequested,
                message: "The call to `echo` on the MCP server `fx` was cancelled; the server may still act on it.".into(),
                retry_after_ms: None,
                provider: None,
            }),
            started,
            settle: None,
        })],
        vec![
            calls("Checking.", &["jobber"]),
            fakes::Scripted::text("Done."),
        ],
        cancel,
    );
    watcher.join().unwrap();
    assert_eq!(ran.outcome, Some(TurnOutcome::Interrupted));
    let expected = [
        &TURN_PREFIX[..],
        &CALL_STEP[..],
        &[
            EventKind::ToolCallStarted,
            EventKind::ToolCallCompleted,
            EventKind::TurnCompleted,
        ][..],
    ]
    .concat();
    assert_kinds_multiset(&kinds(&ran.lines), &expected, &[], None, COUNT_DOC);
    let lines = durable(&ran.lines);
    let completed = lines
        .iter()
        .find(|line| line.kind() == EventKind::ToolCallCompleted)
        .unwrap_or_else(|| panic!("no tool_call_completed"));
    assert_eq!(completed.payload["status"], "failed");
    assert_eq!(completed.payload["error"]["code"], "mcp_cancel_requested");
}

/// A `Settle` returning `taken` and counting its calls in `runs`.
fn counting(taken: Vec<Taken>, runs: &Arc<Mutex<usize>>) -> Settle {
    let runs = Arc::clone(runs);
    Settle(Arc::new(move || {
        *runs.lock().unwrap() += 1;
        taken.clone()
    }))
}

#[test]
fn a_call_settle_is_written_before_its_jobs_under_its_action() {
    let done = "j_cccccccccccccccc";
    let started = "j_dddddddddddddddd";
    let runs = Arc::new(Mutex::new(0usize));
    let ran = run_turn(
        vec![Arc::new(Lines {
            name: "jobber",
            jobs: vec![started_line(started)],
            settle: Some(counting(
                vec![Taken {
                    record: failed_line(done),
                    action: None,
                }],
                &runs,
            )),
        })],
        vec![
            calls("Checking.", &["jobber"]),
            fakes::Scripted::text("Done."),
        ],
        Arc::new(crate::TurnCancel::default()),
    );
    assert_eq!(ran.outcome, Some(TurnOutcome::Completed));
    assert_eq!(*runs.lock().unwrap(), 1, "the settle ran once");
    let expected = [
        &TURN_PREFIX[..],
        &CALL_STEP[..],
        &[
            EventKind::ToolCallStarted,
            EventKind::JobCompleted,
            EventKind::JobStarted,
            EventKind::ToolCallCompleted,
        ][..],
        &FINAL_STEP[..],
    ]
    .concat();
    assert_kinds_multiset(&kinds(&ran.lines), &expected, &[], None, COUNT_DOC);
    let lines = durable(&ran.lines);
    let at = lines
        .iter()
        .position(|line| line.kind() == EventKind::ToolCallStarted)
        .expect("a tool_call_started line");
    let four = &lines[at..at + 4];
    assert_eq!(
        [
            four[0].kind(),
            four[1].kind(),
            four[2].kind(),
            four[3].kind()
        ],
        [
            EventKind::ToolCallStarted,
            EventKind::JobCompleted,
            EventKind::JobStarted,
            EventKind::ToolCallCompleted
        ]
    );
    let action = four[0].action_id.clone().unwrap();
    assert_eq!(four[1].action_id.as_ref(), Some(&action));
    assert_eq!(four[2].action_id.as_ref(), Some(&action));
    assert_eq!(four[1].payload["job_id"], done);
    assert_eq!(four[2].payload["job_id"], started);
}

#[test]
fn a_call_settle_writes_a_foreign_action_under_that_action_and_its_own_turn() {
    let done = "j_eeeeeeeeeeeeeeee";
    let resumed = "j_ffffffffffffffff";
    let other = ActionId("a_ffffffffffffffff".into());
    let runs = Arc::new(Mutex::new(0usize));
    let ran = run_turn(
        vec![Arc::new(Lines {
            name: "jobber",
            jobs: Vec::new(),
            settle: Some(counting(
                vec![
                    Taken {
                        record: failed_line(done),
                        action: None,
                    },
                    Taken {
                        record: started_line(resumed),
                        action: Some(other.clone()),
                    },
                    Taken {
                        record: delegate_started_line(resumed),
                        action: Some(other.clone()),
                    },
                ],
                &runs,
            )),
        })],
        vec![
            calls("Checking.", &["jobber"]),
            fakes::Scripted::text("Done."),
        ],
        Arc::new(crate::TurnCancel::default()),
    );
    assert_eq!(ran.outcome, Some(TurnOutcome::Completed));
    assert_eq!(*runs.lock().unwrap(), 1, "the settle ran once");
    let expected = [
        &TURN_PREFIX[..],
        &CALL_STEP[..],
        &[
            EventKind::ToolCallStarted,
            EventKind::JobCompleted,
            EventKind::JobStarted,
            EventKind::DelegateStarted,
            EventKind::ToolCallCompleted,
        ][..],
        &FINAL_STEP[..],
    ]
    .concat();
    assert_kinds_multiset(&kinds(&ran.lines), &expected, &[], None, COUNT_DOC);
    let lines = durable(&ran.lines);
    let at = lines
        .iter()
        .position(|line| line.kind() == EventKind::ToolCallStarted)
        .expect("a tool_call_started line");
    let five = &lines[at..at + 5];
    let action = five[0].action_id.clone().unwrap();
    let turn = five[0].turn_id.clone().unwrap();
    // The call's own record keeps the call's action; the queued starts
    // carry the queuing call's, all under the call's turn.
    assert_eq!(five[1].action_id.as_ref(), Some(&action));
    assert_eq!(five[2].action_id.as_ref(), Some(&other));
    assert_eq!(five[3].action_id.as_ref(), Some(&other));
    assert_ne!(other, action);
    for line in &five[..4] {
        assert_eq!(line.turn_id.as_ref(), Some(&turn));
    }
    assert_eq!(five[4].action_id.as_ref(), Some(&action));
}

#[test]
fn call_turns_is_empty_after_a_turn_whose_calls_all_reached_finish() {
    let id = "j_5e10c0ffee123457";
    let started = Arc::new((Mutex::new(false), Condvar::new()));
    let watch = Arc::clone(&started);
    let cancel = Arc::new(crate::TurnCancel::default());
    let cancel_watch = Arc::clone(&cancel);
    let watcher = thread::spawn(move || {
        let (lock, cv) = &*watch;
        let guard = lock.lock().unwrap();
        let (guard, timeout) = cv
            .wait_timeout_while(guard, TURN_DEADLINE, |started| !*started)
            .unwrap();
        assert!(!timeout.timed_out() && *guard, "the call did not start");
        drop(guard);
        assert!(cancel_watch.cancel());
    });
    let ran = run_turn(
        vec![
            Arc::new(Lines {
                name: "quick",
                jobs: Vec::new(),
                settle: None,
            }),
            Arc::new(Hold {
                jobs: vec![started_line(id), failed_line(id)],
                error: None,
                started,
                settle: None,
            }),
        ],
        vec![
            calls("Checking.", &["quick", "jobber"]),
            fakes::Scripted::text("Done."),
        ],
        cancel,
    );
    watcher.join().unwrap();
    assert_eq!(ran.outcome, Some(TurnOutcome::Interrupted));
    assert_eq!(ran.turns_left, 0, "every call reached finish");
}

/// A call that blocks until the test releases it, then returns `settle`.
struct Gate {
    name: &'static str,
    release: Mutex<mpsc::Receiver<()>>,
    settle: Option<Settle>,
}

impl Tool for Gate {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.to_owned(),
            description: "Blocks until released.".to_owned(),
            input_schema: json!({"type": "object", "additionalProperties": false}),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
        Ok(reads())
    }

    fn run(&self, _: &Map<String, Value>, _: &dyn Cancel, _: &dyn Emit) -> Output {
        self.release.lock().unwrap().recv().unwrap();
        Output {
            content: vec![ContentPart::Text {
                text: "ok\n".into(),
            }],
            settle: self.settle.clone(),
            ..Output::default()
        }
    }
}

/// A call that tells the test it returned, then returns at once.
struct Signal {
    name: &'static str,
    done: mpsc::Sender<()>,
}

impl Tool for Signal {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.to_owned(),
            description: "Signals its return.".to_owned(),
            input_schema: json!({"type": "object", "additionalProperties": false}),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
        Ok(reads())
    }

    fn run(&self, _: &Map<String, Value>, _: &dyn Cancel, _: &dyn Emit) -> Output {
        let _sent = self.done.send(());
        Output {
            content: vec![ContentPart::Text {
                text: "ok\n".into(),
            }],
            ..Output::default()
        }
    }
}

#[test]
fn two_calls_settles_write_under_their_own_actions() {
    let settled = "j_1111111111111111";
    let (release_tx, release_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let runs = Arc::new(Mutex::new(0usize));
    let releaser = thread::spawn(move || {
        Deadline::after(TURN_DEADLINE)
            .recv(&done_rx)
            .expect("the second call returned");
        release_tx.send(()).unwrap();
    });
    let ran = run_turn(
        vec![
            Arc::new(Gate {
                name: "first",
                release: Mutex::new(release_rx),
                settle: Some(counting(
                    vec![Taken {
                        record: failed_line(settled),
                        action: None,
                    }],
                    &runs,
                )),
            }),
            Arc::new(Signal {
                name: "second",
                done: done_tx,
            }),
        ],
        vec![
            calls("Checking.", &["first", "second"]),
            fakes::Scripted::text("Done."),
        ],
        Arc::new(crate::TurnCancel::default()),
    );
    releaser.join().unwrap();
    assert_eq!(ran.outcome, Some(TurnOutcome::Completed));
    assert_eq!(*runs.lock().unwrap(), 1, "the settle ran once");
    let lines = durable(&ran.lines);
    let starts: Vec<&&Envelope> = lines
        .iter()
        .filter(|line| line.kind() == EventKind::ToolCallStarted)
        .collect();
    assert_eq!(starts.len(), 2);
    let first_action = starts[0].action_id.clone().unwrap();
    let second_action = starts[1].action_id.clone().unwrap();
    assert_ne!(first_action, second_action);
    let completed = lines
        .iter()
        .find(|line| line.kind() == EventKind::JobCompleted)
        .expect("a settled job_completed");
    assert_eq!(completed.payload["job_id"], settled);
    assert_eq!(
        completed.action_id.as_ref(),
        Some(&first_action),
        "the settle writes under its own call's action"
    );
    assert_ne!(completed.action_id.as_ref(), Some(&second_action));
}

#[test]
fn a_call_whose_settle_returns_nothing_writes_only_its_jobs() {
    let id = "j_2222222222222222";
    let runs = Arc::new(Mutex::new(0usize));
    let ran = run_turn(
        vec![Arc::new(Lines {
            name: "jobber",
            jobs: vec![started_line(id), failed_line(id)],
            settle: Some(counting(Vec::new(), &runs)),
        })],
        vec![
            calls("Checking.", &["jobber"]),
            fakes::Scripted::text("Done."),
        ],
        Arc::new(crate::TurnCancel::default()),
    );
    assert_eq!(ran.outcome, Some(TurnOutcome::Completed));
    assert_eq!(*runs.lock().unwrap(), 1, "the settle ran once");
    let expected = [
        &TURN_PREFIX[..],
        &CALL_STEP[..],
        &[
            EventKind::ToolCallStarted,
            EventKind::JobStarted,
            EventKind::JobCompleted,
            EventKind::ToolCallCompleted,
        ][..],
        &FINAL_STEP[..],
    ]
    .concat();
    assert_kinds_multiset(&kinds(&ran.lines), &expected, &[], None, COUNT_DOC);
    assert_job_triplet(&ran.lines, id, "completed");
}

/// A call that records its return and its settle call in order, telling
/// the test when it returned when given `done`.
struct Ordered {
    name: &'static str,
    release: Option<Mutex<mpsc::Receiver<()>>>,
    done: Option<mpsc::Sender<()>>,
    returned: Arc<Mutex<Vec<String>>>,
    settled: Arc<Mutex<Vec<(String, bool)>>>,
}

impl Tool for Ordered {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.to_owned(),
            description: "Records return and settle order.".to_owned(),
            input_schema: json!({"type": "object", "additionalProperties": false}),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
        Ok(reads())
    }

    fn run(&self, _: &Map<String, Value>, _: &dyn Cancel, _: &dyn Emit) -> Output {
        if let Some(release) = &self.release {
            release.lock().unwrap().recv().unwrap();
        }
        self.returned.lock().unwrap().push(self.name.to_owned());
        if let Some(done) = &self.done {
            let _sent = done.send(());
        }
        let name = self.name.to_owned();
        let returned = Arc::clone(&self.returned);
        let settled = Arc::clone(&self.settled);
        Output {
            content: vec![ContentPart::Text {
                text: "ok\n".into(),
            }],
            settle: Some(Settle(Arc::new(move || {
                let both = returned.lock().unwrap().len() == 2;
                settled.lock().unwrap().push((name.clone(), both));
                Vec::new()
            }))),
            ..Output::default()
        }
    }
}

#[test]
fn settles_run_at_write_time_in_request_order_after_both_calls_returned() {
    let (release_tx, release_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let returned = Arc::new(Mutex::new(Vec::new()));
    let settled = Arc::new(Mutex::new(Vec::new()));
    // The second call returns first; the test releases the first once it
    // did. Both settles run after both calls returned, in request order.
    let releaser = thread::spawn(move || {
        Deadline::after(TURN_DEADLINE)
            .recv(&done_rx)
            .expect("the second call returned");
        release_tx.send(()).unwrap();
    });
    let second_returned = Arc::clone(&returned);
    let ran = run_turn(
        vec![
            Arc::new(Ordered {
                name: "first",
                release: Some(Mutex::new(release_rx)),
                done: None,
                returned: Arc::clone(&returned),
                settled: Arc::clone(&settled),
            }),
            Arc::new(Ordered {
                name: "second",
                release: None,
                done: Some(done_tx),
                returned: second_returned,
                settled: Arc::clone(&settled),
            }),
        ],
        vec![
            calls("Checking.", &["first", "second"]),
            fakes::Scripted::text("Done."),
        ],
        Arc::new(crate::TurnCancel::default()),
    );
    releaser.join().unwrap();
    assert_eq!(ran.outcome, Some(TurnOutcome::Completed));
    assert_eq!(
        returned.lock().unwrap().as_slice(),
        ["second", "first"],
        "the second tool returned first"
    );
    assert_eq!(
        settled
            .lock()
            .unwrap()
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"],
        "settles ran in request order"
    );
    assert!(
        settled.lock().unwrap().iter().all(|(_, both)| *both),
        "each settle ran after both calls returned"
    );
}

#[test]
fn a_cancelled_call_still_runs_its_settle_before_its_completion() {
    let id = "j_3333333333333333";
    let settled = "j_4444444444444444";
    let started = Arc::new((Mutex::new(false), Condvar::new()));
    let watch = Arc::clone(&started);
    let cancel = Arc::new(crate::TurnCancel::default());
    let cancel_watch = Arc::clone(&cancel);
    let watcher = thread::spawn(move || {
        let (lock, cv) = &*watch;
        let guard = lock.lock().unwrap();
        let (guard, timeout) = cv
            .wait_timeout_while(guard, TURN_DEADLINE, |started| !*started)
            .unwrap();
        assert!(!timeout.timed_out() && *guard, "the call did not start");
        drop(guard);
        assert!(cancel_watch.cancel());
    });
    let runs = Arc::new(Mutex::new(0usize));
    let ran = run_turn(
        vec![Arc::new(Hold {
            jobs: vec![started_line(id), failed_line(id)],
            error: None,
            started,
            settle: Some(counting(
                vec![Taken {
                    record: failed_line(settled),
                    action: None,
                }],
                &runs,
            )),
        })],
        vec![
            calls("Checking.", &["jobber"]),
            fakes::Scripted::text("Done."),
        ],
        cancel,
    );
    watcher.join().unwrap();
    assert_eq!(ran.outcome, Some(TurnOutcome::Interrupted));
    assert_eq!(*runs.lock().unwrap(), 1, "the settle ran once");
    let expected = [
        &TURN_PREFIX[..],
        &CALL_STEP[..],
        &[
            EventKind::ToolCallStarted,
            EventKind::JobCompleted,
            EventKind::JobStarted,
            EventKind::JobCompleted,
            EventKind::ToolCallCompleted,
            EventKind::TurnCompleted,
        ][..],
    ]
    .concat();
    assert_kinds_multiset(&kinds(&ran.lines), &expected, &[], None, COUNT_DOC);
    let lines = durable(&ran.lines);
    let at = lines
        .iter()
        .position(|line| line.kind() == EventKind::ToolCallStarted)
        .expect("a tool_call_started line");
    let five = &lines[at..at + 5];
    assert_eq!(five[1].payload["job_id"], settled);
    assert_eq!(five[2].payload["job_id"], id);
    assert_eq!(five[3].payload["job_id"], id);
    assert_eq!(five[4].payload["status"], "cancelled");
    let action = five[0].action_id.clone().unwrap();
    for line in &five[1..] {
        assert_eq!(line.action_id.as_ref(), Some(&action));
    }
}

/// A tool returning `output`, cancelling the turn first when `cancel` is
/// set, so a cancelled call still returns at once.
struct Searching {
    output: Output,
    cancel: Option<Arc<TurnCancel>>,
}

impl Tool for Searching {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "searcher".to_owned(),
            description: "Returns a search-shaped output.".to_owned(),
            input_schema: json!({"type": "object", "additionalProperties": false}),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
        Ok(reads())
    }

    fn run(&self, _: &Map<String, Value>, _: &dyn Cancel, _: &dyn Emit) -> Output {
        if let Some(cancel) = &self.cancel {
            assert!(cancel.cancel());
        }
        self.output.clone()
    }
}

/// One `searcher` call returning `output`, then `Done.`. When `cancel_turn`
/// is set the tool cancels the turn before it returns.
fn search_turn(output: Output, cancel_turn: bool) -> Ran {
    let cancel = Arc::new(TurnCancel::default());
    let tool = Searching {
        output,
        cancel: cancel_turn.then(|| Arc::clone(&cancel)),
    };
    run_turn(
        vec![Arc::new(tool)],
        vec![
            calls("Checking.", &["searcher"]),
            fakes::Scripted::text("Done."),
        ],
        cancel,
    )
}

/// The `tool_call_completed` of `ran`, which holds exactly one.
fn searched_completed(ran: &Ran) -> &Envelope {
    ran.lines
        .iter()
        .filter(|line| line.seq.is_some())
        .find(|line| line.kind() == EventKind::ToolCallCompleted)
        .expect("a tool_call_completed")
}

#[test]
fn a_completed_call_preserves_its_protected_paths_report() {
    let ran = search_turn(
        Output {
            content: vec![ContentPart::Text {
                text: "Protected paths checked.".into(),
            }],
            protected_paths: Some(contract::shapes::ProtectedPaths {
                restored: vec![".fiber/config.json".into()],
                failed: vec![contract::shapes::ProtectedPathFailure {
                    path: ".git/config".into(),
                    message: "permission denied".into(),
                }],
            }),
            ..Output::default()
        },
        false,
    );
    assert_eq!(ran.outcome, Some(TurnOutcome::Completed));

    // `docs/loop.md`, "One step": one call, then a reply without calls ends
    // the turn. Compare kinds with counts, without imposing an order.
    let expected = [
        &TURN_PREFIX[..],
        &CALL_STEP[..],
        &[EventKind::ToolCallStarted, EventKind::ToolCallCompleted][..],
        &FINAL_STEP[..],
    ]
    .concat();
    assert_kinds_multiset(&kinds(&ran.lines), &expected, &[], None, COUNT_DOC);

    // `docs/events.md`, "`tool_call_completed`": the report survives into
    // the durable completion, including a restore that failed.
    let completed = searched_completed(&ran);
    assert_eq!(completed.payload["status"], "completed");
    assert_eq!(
        completed.payload["protected_paths"],
        json!({
            "restored": [".fiber/config.json"],
            "failed": [{"path": ".git/config", "message": "permission denied"}],
        })
    );
}

#[test]
fn a_completed_search_carries_its_loaded_names() {
    let ran = search_turn(
        Output {
            content: vec![ContentPart::Text {
                text: "Loaded: b, a.".into(),
            }],
            loaded: Some(vec!["b".into(), "a".into()]),
            ..Output::default()
        },
        false,
    );
    assert_eq!(ran.outcome, Some(TurnOutcome::Completed));
    let expected = [
        &TURN_PREFIX[..],
        &CALL_STEP[..],
        &[EventKind::ToolCallStarted, EventKind::ToolCallCompleted][..],
        &FINAL_STEP[..],
    ]
    .concat();
    assert_kinds_multiset(&kinds(&ran.lines), &expected, &[], None, COUNT_DOC);
    let completed = searched_completed(&ran);
    assert_eq!(completed.payload["status"], "completed");
    assert_eq!(completed.payload["loaded"], json!(["b", "a"]));
    assert_eq!(
        completed.payload["content"],
        json!([{"type": "text", "text": "Loaded: b, a."}])
    );
}

#[test]
fn a_completed_search_with_no_match_writes_an_empty_loaded() {
    let ran = search_turn(
        Output {
            content: vec![ContentPart::Text {
                text: "No deferred tool matched the query.".into(),
            }],
            loaded: Some(vec![]),
            ..Output::default()
        },
        false,
    );
    assert_eq!(ran.outcome, Some(TurnOutcome::Completed));
    let completed = searched_completed(&ran);
    assert_eq!(completed.payload["status"], "completed");
    assert_eq!(completed.payload["loaded"], json!([]));
}

#[test]
fn a_failed_search_carries_no_loaded() {
    let ran = search_turn(
        Output {
            content: vec![ContentPart::Text {
                text: "Loaded: b, a.".into(),
            }],
            loaded: Some(vec!["b".into(), "a".into()]),
            error: Some(Failure {
                code: ErrorCode::ToolError,
                message: "boom".into(),
                retry_after_ms: None,
                provider: None,
            }),
            ..Output::default()
        },
        false,
    );
    assert_eq!(ran.outcome, Some(TurnOutcome::Completed));
    let completed = searched_completed(&ran);
    assert_eq!(completed.payload["status"], "failed");
    assert!(completed.payload.get("loaded").is_none());
    assert_eq!(
        completed.payload["content"],
        json!([{"type": "text", "text": "Loaded: b, a."}])
    );
}

#[test]
fn a_cancelled_search_completes_with_the_cancel_line() {
    let ran = search_turn(
        Output {
            content: vec![
                ContentPart::Text {
                    text: "Loaded: a.".into(),
                },
                ContentPart::Image {
                    path: "artifacts/shot.png".into(),
                    mime_type: "image/png".into(),
                    width: 1,
                    height: 1,
                },
            ],
            loaded: Some(vec!["a".into()]),
            ..Output::default()
        },
        true,
    );
    assert_eq!(ran.outcome, Some(TurnOutcome::Interrupted));
    let expected = [
        &TURN_PREFIX[..],
        &CALL_STEP[..],
        &[
            EventKind::ToolCallStarted,
            EventKind::ToolCallCompleted,
            EventKind::TurnCompleted,
        ][..],
    ]
    .concat();
    assert_kinds_multiset(&kinds(&ran.lines), &expected, &[], None, COUNT_DOC);
    let completed = searched_completed(&ran);
    assert_eq!(completed.payload["status"], "cancelled");
    assert!(completed.payload.get("loaded").is_none());
    assert_eq!(
        completed.payload["content"],
        json!([{"type": "text", "text": "The search was cancelled; no tool was loaded."}])
    );
}

#[test]
fn a_cancelled_search_with_no_match_completes_with_the_cancel_line() {
    let ran = search_turn(
        Output {
            content: vec![ContentPart::Text {
                text: "No deferred tool matched the query.".into(),
            }],
            loaded: Some(vec![]),
            ..Output::default()
        },
        true,
    );
    assert_eq!(ran.outcome, Some(TurnOutcome::Interrupted));
    let completed = searched_completed(&ran);
    assert_eq!(completed.payload["status"], "cancelled");
    assert!(completed.payload.get("loaded").is_none());
    assert_eq!(
        completed.payload["content"],
        json!([{"type": "text", "text": "The search was cancelled; no tool was loaded."}])
    );
}

#[test]
fn a_cancelled_call_without_loaded_keeps_its_content() {
    let ran = search_turn(
        Output {
            content: vec![ContentPart::Text {
                text: "ok\n".into(),
            }],
            ..Output::default()
        },
        true,
    );
    assert_eq!(ran.outcome, Some(TurnOutcome::Interrupted));
    let completed = searched_completed(&ran);
    assert_eq!(completed.payload["status"], "cancelled");
    assert!(completed.payload.get("loaded").is_none());
    assert_eq!(
        completed.payload["content"],
        json!([{"type": "text", "text": "ok\n"}])
    );
}

/// An acknowledgement recording its answer, failing the test past the
/// deadline: every blocking wait carries one, so a bug fails instead of
/// hanging.
fn capture() -> (Ack, mpsc::Receiver<Answer>) {
    let (tx, rx) = mpsc::channel();
    (
        Ack(Box::new(move |answer| {
            drop(tx.send(answer));
        })),
        rx,
    )
}

fn answered(rx: &mpsc::Receiver<Answer>) -> Answer {
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(rx)
        .expect("the ack runs")
}

fn writes(paths: &[String]) -> Effects {
    Effects {
        deny_paths: Vec::new(),
        declared: DeclaredEffects {
            effects: vec![Effect::Writes],
            reversible: false,
            paths: Some(paths.to_vec()),
            confined: false,
        },
        subject: Some(String::new()),
        prefix: None,
        always_reviewed: false,
        review_when_confined: false,
        hosts: None,
    }
}

#[test]
fn a_call_judged_after_adding_a_folder_sees_the_added_root() {
    let (mut looped, home, _workspace, _credentials) = start(Arc::new(FakeRules::default()));
    let shared = home.path().join("shared");
    std::fs::create_dir_all(&shared).unwrap();
    let target = shared.join("new.rs").display().to_string();
    // Before the folder is added the write is reviewed.
    assert!(matches!(
        looped.judge_call("write", &writes(std::slice::from_ref(&target))),
        Verdict::Review
    ));
    let (ack, rx) = capture();
    looped
        .take_add_directory(
            contract::commands::AddDirectoryArgs {
                path: shared.display().to_string(),
            },
            ack,
        )
        .unwrap();
    assert!(matches!(answered(&rx), Ok(None)));
    // After the event is written the same write takes the fast path.
    assert!(matches!(
        looped.judge_call("write", &writes(&[target])),
        Verdict::Allow(None)
    ));
}
