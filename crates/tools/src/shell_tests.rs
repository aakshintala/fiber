use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use contract::ErrorCode;
use contract::events::{JobKind, Outcome};
use contract::jobs::{JobIdentity, JobRecord, Jobs as _, Opening, Stop};
use contract::shapes::Effect;
use contract::tool::Tool;
use fakes::clock::FakeClock;
use fakes::jobs::FakeJobs;
use fakes::{CancelToken, Recorder};
use serde_json::{Map, Value, json};

use super::{Mode, Shell, bare_wait, exit_line, from_spawn, observed, parse, timeout_line};
use crate::error::ShellError;

#[allow(
    clippy::duplicate_mod,
    reason = "each unit-test file includes the shared support itself"
)]
#[path = "../tests/support/sandbox_home.rs"]
mod sandbox_home;

struct TestNoAsk;

impl contract::tool::Ask for TestNoAsk {
    fn action(&self) -> contract::ActionId {
        contract::ActionId("a_test".into())
    }
    fn answerable(&self) -> bool {
        false
    }
    fn ask(&self, _asking: contract::tool::Asking) -> contract::tool::Answered {
        contract::tool::Answered::NoAnswer
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "matches the shell execution inputs"
)]
fn execute_for_test(
    program: &Path,
    command: &str,
    workdir: &Path,
    timeout: Option<Duration>,
    clock: &dyn contract::clock::Clock,
    cancel: &dyn contract::tool::Cancel,
    emit: &dyn contract::emit::Emit,
    policy: super::command::MovePolicy,
    jobs: Option<&dyn contract::jobs::Jobs>,
    spill: Option<super::command::SpillConfig>,
    matches: Option<&Path>,
    sandbox_settings: &super::sandbox::Settings,
    sandbox_workspace: &Path,
    protection: Option<&super::sandbox::protected::ProtectedPaths>,
) -> Result<super::command::Ran, std::io::Error> {
    super::command::execute_inner_with_session(
        program,
        command,
        workdir,
        timeout,
        clock,
        cancel,
        emit,
        policy,
        jobs,
        spill,
        matches,
        sandbox_settings,
        sandbox_workspace,
        protection,
        None,
        support::group::alive,
        Path::new("ps"),
        super::sandbox::install,
    )
}

fn shell() -> Shell {
    Shell::new(std::env::temp_dir(), FakeClock::new())
}

fn args(command: &str) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("command".into(), Value::String(command.into()));
    map
}

fn code(output: &contract::tool::Output) -> Option<ErrorCode> {
    output.error.as_ref().map(|error| error.code.clone())
}

fn text(output: &contract::tool::Output) -> String {
    match output.content.first() {
        Some(contract::shapes::ContentPart::Text { text }) => text.clone(),
        _ => String::new(),
    }
}

fn run_details_call(shell: Shell, arguments: Map<String, Value>) -> contract::tool::Output {
    let (send, recv) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _sent = send.send(shell.run(&arguments, &CancelToken::new(), &Recorder::default()));
    });
    fakes::Deadline::after(Duration::from_secs(10)).recv_or_fail(&recv, "shell match details")
}

#[test]
fn shell_job_output_write_failure_is_reported() {
    let path = std::path::PathBuf::from("/tmp/job.log");
    let output = super::assemble(
        None,
        super::Finished {
            output: super::command::Kept::Whole(Vec::new()),
            status: None,
            stop: None,
            indeterminate: false,
            held_open: false,
            sent_signal: false,
            capped: false,
            flooded: false,
            write_failure: Some(super::output::WriteFailure {
                path: path.clone(),
                source: std::io::Error::other("private OS detail"),
            }),
        },
        None,
        None,
    );
    assert_eq!(code(&output), Some(ErrorCode::IoFailed));
    let failure = output.error.unwrap();
    assert!(failure.message.contains(&path.display().to_string()));
    assert!(failure.message.contains("tool_error"));
    assert!(!failure.message.contains("private OS detail"));
}

#[test]
fn shell_call_write_failure_replaces_nonzero_exit() {
    let path = std::path::PathBuf::from("/tmp/job.log");
    let status = Command::new("sh").args(["-c", "exit 3"]).status().unwrap();
    let output = super::assemble(
        None,
        super::Finished {
            output: super::command::Kept::Whole(Vec::new()),
            status: Some(status),
            stop: None,
            indeterminate: false,
            held_open: false,
            sent_signal: false,
            capped: false,
            flooded: false,
            write_failure: Some(super::output::WriteFailure {
                path: path.clone(),
                source: std::io::Error::other("private OS detail"),
            }),
        },
        None,
        None,
    );
    assert_eq!(code(&output), Some(ErrorCode::IoFailed));
    let failure = output.error.unwrap();
    assert!(failure.message.contains(&path.display().to_string()));
    assert!(failure.message.contains("replaced end: nonzero_exit"));
    assert!(!failure.message.contains("private OS detail"));
}

#[test]
fn shell_call_write_failure_replaces_output_cap() {
    let path = std::path::PathBuf::from("/tmp/job.log");
    let status = Command::new("sh").args(["-c", "exit 0"]).status().unwrap();
    let output = super::assemble(
        None,
        super::Finished {
            output: super::command::Kept::Whole(Vec::new()),
            status: Some(status),
            stop: None,
            indeterminate: false,
            held_open: false,
            sent_signal: false,
            capped: true,
            flooded: false,
            write_failure: Some(super::output::WriteFailure {
                path: path.clone(),
                source: std::io::Error::other("private OS detail"),
            }),
        },
        None,
        None,
    );
    assert_eq!(code(&output), Some(ErrorCode::IoFailed));
    let failure = output.error.unwrap();
    assert!(failure.message.contains(&path.display().to_string()));
    assert!(failure.message.contains("replaced end: output_cap"));
    assert!(!failure.message.contains("private OS detail"));
}

#[test]
fn shell_call_write_failure_replaces_timeout() {
    let path = std::path::PathBuf::from("/tmp/job.log");
    let status = Command::new("sh").args(["-c", "exit 0"]).status().unwrap();
    let output = super::assemble(
        None,
        super::Finished {
            output: super::command::Kept::Whole(Vec::new()),
            status: Some(status),
            stop: Some(super::command::StopKind::Timeout),
            indeterminate: false,
            held_open: false,
            sent_signal: false,
            capped: false,
            flooded: false,
            write_failure: Some(super::output::WriteFailure {
                path: path.clone(),
                source: std::io::Error::other("private OS detail"),
            }),
        },
        None,
        None,
    );
    assert_eq!(code(&output), Some(ErrorCode::IoFailed));
    let failure = output.error.unwrap();
    assert!(failure.message.contains(&path.display().to_string()));
    assert!(failure.message.contains("replaced end: timeout"));
    assert!(!failure.message.contains("private OS detail"));
}

#[test]
fn shell_call_write_failure_replaces_signal() {
    let path = std::path::PathBuf::from("/tmp/job.log");
    let mut child = Command::new("sh")
        .args(["-c", "kill -TERM $$"])
        .spawn()
        .unwrap();
    let status = child.wait().unwrap();
    let output = super::assemble(
        None,
        super::Finished {
            output: super::command::Kept::Whole(Vec::new()),
            status: Some(status),
            stop: None,
            indeterminate: false,
            held_open: false,
            sent_signal: false,
            capped: false,
            flooded: false,
            write_failure: Some(super::output::WriteFailure {
                path: path.clone(),
                source: std::io::Error::other("private OS detail"),
            }),
        },
        None,
        None,
    );
    assert_eq!(code(&output), Some(ErrorCode::IoFailed));
    let failure = output.error.unwrap();
    assert!(failure.message.contains(&path.display().to_string()));
    assert!(failure.message.contains("replaced end: signal"));
    assert!(!failure.message.contains("private OS detail"));
}

#[test]
fn nullable_optional_arguments_parse_as_absent() {
    let dir = fakes::TempDir::new("fiber-shell-nullable");
    let arguments = fakes::tool_args(json!({"command": "ls", "workdir": null, "timeout_ms": null,
        "run_in_background": null, "tty": null, "monitor": null, "unconfined": null, "detach": null}));
    let parsed = parse(&arguments, dir.path(), 600_000, false).unwrap();
    assert_eq!(parsed.command, "ls");
    assert_eq!(parsed.mode, Mode::Foreground);
    assert_eq!(parsed.workdir, dir.path());
    assert_eq!(parsed.timeout_ms, Some(600_000));
    assert!(!parsed.unconfined);
    assert!(!parsed.detach);
    let tool = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    assert!(tool.effects(&arguments).is_ok());
    let schema = tool.definition().input_schema;
    assert_eq!(
        schema["required"],
        json!([
            "command",
            "workdir",
            "timeout_ms",
            "run_in_background",
            "tty",
            "monitor",
            "unconfined",
            "detach"
        ])
    );
    for (key, kind) in [
        ("workdir", "string"),
        ("timeout_ms", "integer"),
        ("run_in_background", "boolean"),
        ("tty", "boolean"),
        ("monitor", "boolean"),
        ("unconfined", "boolean"),
    ] {
        assert_eq!(schema["properties"][key]["type"], json!([kind, "null"]));
    }
    assert_eq!(
        schema["properties"]["unconfined"]["description"],
        json!("Leave the OS sandbox for this call. Reviewed exactly as with the sandbox off.")
    );
    assert!(schema["properties"].get("deadline_ms").is_none());
    assert_eq!(
        schema["properties"]["timeout_ms"]["description"],
        json!(
            "How long the command may run, in milliseconds. A background call with no `timeout_ms` has no timeout. \
             The default is 600000; for a monitor, the default is 300000 and the maximum is 1800000 \
             (600000 in a non-interactive run). `timeout_ms` is at least 1: leave it out of a background call that should run until stopped."
        )
    );
    assert_eq!(schema["properties"]["timeout_ms"]["minimum"], json!(1));
    let description = tool.definition().description.clone();
    assert!(
        description.contains("A background call with no `timeout_ms` has no timeout"),
        "{description}"
    );
    assert!(
        description.contains("`timeout_ms` is at least 1"),
        "{description}"
    );
    assert!(description.contains("Stop your own process with `jobs stop`, not `kill`."));
    assert!(description.contains(
        "Any other call with no `timeout_ms` defaults to 600000, or to 300000 for a monitor."
    ));
    for (overrides, mode, timeout) in [
        (json!({"monitor": true}), Mode::Monitor, Some(300_000)),
        (
            json!({"tty": true}),
            Mode::Terminal {
                run_in_background: false,
            },
            Some(600_000),
        ),
        (json!({"run_in_background": true}), Mode::Background, None),
    ] {
        let mut args = arguments.clone();
        args.extend(overrides.as_object().unwrap().clone());
        let parsed = parse(&args, dir.path(), 600_000, false).unwrap();
        assert_eq!(parsed.mode, mode);
        assert_eq!(parsed.timeout_ms, timeout);
    }
    let refused = |overrides: Value| {
        let mut args = arguments.clone();
        args.extend(overrides.as_object().unwrap().clone());
        parse(&args, dir.path(), 600_000, false).err()
    };
    assert!(matches!(
        refused(json!({"monitor": true, "tty": true})),
        Some(ShellError::MonitorAlone)
    ));
    assert!(matches!(
        refused(json!({"monitor": true, "run_in_background": true})),
        Some(ShellError::MonitorAlone)
    ));
    assert!(matches!(
        refused(json!({"monitor": true, "timeout_ms": 600_001})),
        Some(ShellError::DeadlineTooLong { .. })
    ));
    // An ordinary command has no maximum: null and past the monitor cap
    // parse; zero is rejected.
    for timeout in [Value::Null, json!(1), json!(1_000), json!(10_000_000)] {
        let mut args = arguments.clone();
        args.extend(json!({"timeout_ms": timeout}).as_object().unwrap().clone());
        let parsed = parse(&args, dir.path(), 600_000, false).unwrap();
        assert_eq!(parsed.mode, Mode::Foreground);
        assert_eq!(parsed.timeout_ms, Some(timeout.as_u64().unwrap_or(600_000)));
    }
    assert!(matches!(
        refused(json!({"timeout_ms": 0})),
        Some(ShellError::TimeoutTooSmall)
    ));
    // A monitor takes `timeout_ms` or the 5-minute default, up to the cap;
    // zero is rejected.
    for (given, limit) in [
        (Value::Null, Some(300_000)),
        (json!(1_000), Some(1_000)),
        (json!(600_000), Some(600_000)),
    ] {
        let mut args = arguments.clone();
        args.extend(
            json!({"monitor": true, "timeout_ms": given})
                .as_object()
                .unwrap()
                .clone(),
        );
        let parsed = parse(&args, dir.path(), 600_000, false).unwrap();
        assert_eq!(parsed.mode, Mode::Monitor);
        assert_eq!(parsed.timeout_ms, limit);
    }
    assert!(matches!(
        refused(json!({"monitor": true, "timeout_ms": 0})),
        Some(ShellError::TimeoutTooSmall)
    ));
    // `unconfined` defaults off: only a literal true leaves the sandbox.
    for (given, expected) in [
        (Value::Null, false),
        (json!(false), false),
        (json!(true), true),
    ] {
        let mut args = fakes::tool_args(json!({"command": "ls"}));
        args.extend(json!({"unconfined": given}).as_object().unwrap().clone());
        let parsed = parse(&args, dir.path(), 600_000, false).unwrap();
        assert_eq!(parsed.unconfined, expected, "unconfined: {given}");
    }
    // `unconfined` combines with any mode: the mode checks are unchanged.
    let combined = fakes::tool_args(json!({"command": "ls", "monitor": true, "unconfined": true}));
    let parsed = parse(&combined, dir.path(), 600_000, false).unwrap();
    assert_eq!(parsed.mode, Mode::Monitor);
    assert!(parsed.unconfined);
}

#[test]
fn shell_attaches_only_strict_foreground_grep_match_records_and_cleans_up() {
    let dir = fakes::TempDir::new("fiber-shell-match-details");
    std::fs::write(dir.path().join("a.txt"), "needle\n").unwrap();
    let fiber = fakes::script(
        dir.path(),
        "search-matches",
        r#"
printf '%s' "$FIBER_GREP_MATCHES" > called
printf '%s\n' '{"path":"a.txt","line":1,"text":"needle","spans":[[0,6]],"context":false}' '{"path":"a.txt","line":2,"text":"context","spans":[],"context":true}' > "$FIBER_GREP_MATCHES"
printf 'needle\n'
"#,
    );
    for (command, attaches) in [
        ("grep needle a.txt", true),
        ("'grep' needle a.txt", true),
        ("grep needle a.txt 2>/dev/null", true),
        ("grep needle a.txt 2>&1", true),
        ("cat a.txt | grep needle", false),
        ("grep needle a.txt; true", false),
        ("grep needle a.txt > out", false),
        ("command grep needle a.txt", false),
    ] {
        let shell =
            Shell::new(dir.path().to_path_buf(), FakeClock::new()).with_search(fiber.clone());
        let output = run_details_call(shell, args(command));
        assert!(output.error.is_none(), "{command}: {:?}", output.error);
        let details = output.details.unwrap();
        assert_eq!(details["command"], command);
        assert_eq!(details["exit_code"], 0);
        let expected = attaches.then(|| {
            json!([{"path":"a.txt", "lines":[
                {"line":1,"text":"needle","spans":[[0,6]]},
                {"line":2,"text":"context","spans":[]}
            ]}])
        });
        assert_eq!(details.get("matches"), expected.as_ref(), "{command}");
        if let Ok(called) = std::fs::read_to_string(dir.path().join("called")) {
            let path = Path::new(&called).parent().unwrap();
            assert!(!path.exists());
            assert!(!path.with_extension("gone").exists());
            std::fs::remove_file(dir.path().join("called")).unwrap();
        }
    }
}

#[test]
fn shell_ignores_missing_or_malformed_side_files_and_search_off_carries_no_variable() {
    let dir = fakes::TempDir::new("fiber-shell-match-missing");
    for (name, body) in [
        ("missing", "printf needle"),
        (
            "malformed",
            "printf 'not json\\n' > \"$FIBER_GREP_MATCHES\"; printf needle",
        ),
    ] {
        let fiber = fakes::script(dir.path(), name, body);
        let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new()).with_search(fiber);
        let output = run_details_call(shell, args("grep needle a.txt"));
        assert_eq!(
            output.details,
            Some(json!({"command":"grep needle a.txt", "exit_code":0}))
        );
        assert!(text(&output).contains("needle"));
    }
    let output = run_details_call(
        Shell::new(dir.path().to_path_buf(), FakeClock::new()),
        args("printf '%s' \"${FIBER_GREP_MATCHES-unset}\""),
    );
    assert_eq!(text(&output), "unset\nExit code 0.\n");
}

#[test]
fn a_foreground_grep_whose_shell_exits_leaving_a_descendant_keeps_its_matches() {
    let dir = fakes::TempDir::new("fiber-shell-moved-matches");
    let jobs = fakes::jobs::FakeJobs::new(dir.path());
    let fiber = fakes::script(
        dir.path(),
        "moved-search",
        r#"
printf '%s' "$FIBER_GREP_MATCHES" > called
printf '%s\n' '{"path":"a","line":1,"text":"x","spans":[[0,1]],"context":false}' > "$FIBER_GREP_MATCHES"
mkfifo block
exec 3<>block
/bin/bash -c 'read -r -t 120 line <&3' &
"#,
    );
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new())
        .with_search(fiber)
        .with_jobs(jobs.clone());
    let output = run_details_call(shell, args("grep x a"));
    // The shell's own result proves the call ended; release the descendant
    // before assertions.
    let mut release = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.path().join("block"))
        .unwrap();
    std::io::Write::write_all(&mut release, b"done\n").unwrap();
    assert!(output.jobs.is_empty());
    assert!(jobs.started().is_empty());
    assert!(output.error.is_none(), "{:?}", output.error);
    let details = output.details.unwrap();
    assert_eq!(details["command"], "grep x a");
    assert_eq!(details["exit_code"], 0);
    assert_eq!(
        details["matches"],
        json!([{"path":"a","lines":[{"line":1,"text":"x","spans":[[0,1]]}]}])
    );
    assert!(output.process.is_some());
    let called = std::fs::read_to_string(dir.path().join("called")).unwrap();
    assert!(!Path::new(&called).parent().unwrap().exists());
}

#[test]
fn background_search_has_no_match_side_channel() {
    let dir = fakes::TempDir::new("fiber-shell-background-matches");
    let jobs = fakes::jobs::FakeJobs::new(dir.path());
    let fiber = fakes::script(
        dir.path(),
        "background-search",
        "printf '%s' \"${FIBER_GREP_MATCHES-unset}\"",
    );
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new())
        .with_search(fiber)
        .with_jobs(jobs.clone());
    let mut arguments = args("grep needle a.txt");
    arguments.insert("run_in_background".into(), json!(true));
    let output = run_details_call(shell, arguments);
    let ended = jobs
        .ended(fakes::Deadline::after(Duration::from_secs(10)))
        .expect("background grep ended");
    assert_eq!(ended.status, Outcome::Completed);
    assert_eq!(output.details, Some(json!({"command":"grep needle a.txt"})));
    let [JobRecord::Started(started)] = output.jobs.as_slice() else {
        panic!("one job");
    };
    assert!(text(&output).contains("Started in the background."));
    let file = dir.path().join(&started.output_path);
    assert_eq!(std::fs::read_to_string(file).unwrap(), "unset");
}

fn effects(shell: &Shell, command: &str) -> contract::tool::Effects {
    shell.effects(&args(command)).unwrap()
}

fn assert_closed(effects: &contract::tool::Effects) {
    assert_eq!(effects.declared.effects, vec![Effect::Executes]);
    assert!(!effects.declared.reversible);
    assert!(effects.declared.paths.is_none());
}

#[test]
fn a_listed_command_reads_and_names_its_subject() {
    let dir = fakes::TempDir::new("fiber-shell-effects");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let git = effects(&shell, "git status");
    assert_eq!(git.declared.effects, vec![Effect::Reads]);
    assert!(git.declared.reversible);
    assert_eq!(git.subject.as_deref(), Some("git status"));
    assert_eq!(git.prefix.as_deref(), Some("git status"));
    assert!(git.declared.paths.is_none());
}

#[test]
fn a_plain_command_offers_its_prefix() {
    let dir = fakes::TempDir::new("fiber-shell-effects");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let npm = effects(&shell, "npm test -- --watch");
    assert_closed(&npm);
    assert_eq!(npm.subject.as_deref(), Some("npm test -- --watch"));
    assert_eq!(npm.prefix.as_deref(), Some("npm test"));
    let spaced = effects(&shell, "npm  test -- --watch");
    assert_eq!(spaced.subject.as_deref(), Some("npm test -- --watch"));
    assert_eq!(spaced.prefix.as_deref(), Some("npm test"));
    let remove = effects(&shell, "rm -rf build");
    assert_closed(&remove);
    assert_eq!(remove.subject.as_deref(), Some("rm -rf build"));
    assert_eq!(remove.prefix.as_deref(), Some("rm"));
    let quoted = effects(&shell, "'npm' test");
    assert_eq!(quoted.subject.as_deref(), Some("'npm' test"));
    assert!(quoted.prefix.is_none());
    let dotted = effects(&shell, "npm test.js");
    assert_eq!(dotted.prefix.as_deref(), Some("npm"));
    let path = effects(&shell, "cat foo/bar");
    assert_eq!(path.prefix.as_deref(), Some("cat"));
}

#[test]
fn a_redirect_stays_in_the_subject_but_never_in_the_prefix() {
    let dir = fakes::TempDir::new("fiber-shell-redirect");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let root = dir.path().to_str().unwrap().to_owned();
    let npm = effects(&shell, "npm test 2>&1");
    assert_closed(&npm);
    assert_eq!(npm.subject.as_deref(), Some("npm test 2>&1"));
    assert_eq!(npm.prefix.as_deref(), Some("npm test"));
    let bare = effects(&shell, "npm 2>&1");
    assert_closed(&bare);
    assert_eq!(bare.subject.as_deref(), Some("npm 2>&1"));
    assert_eq!(bare.prefix.as_deref(), Some("npm"));
    let listed = effects(&shell, "ls 2>/dev/null");
    assert_eq!(listed.declared.effects, vec![Effect::Reads]);
    assert_eq!(listed.subject.as_deref(), Some("ls 2>/dev/null"));
    assert_eq!(listed.prefix.as_deref(), Some("ls"));
    assert_eq!(listed.declared.paths, Some(vec![root]));
}

#[test]
fn paths_are_absolute_operands_and_the_workdir_when_there_are_none() {
    let dir = fakes::TempDir::new("fiber-shell-effects");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let root = dir.path().to_str().unwrap().to_owned();
    let src = dir.path().join("src");
    assert_eq!(
        effects(&shell, "ls").declared.paths,
        Some(vec![root.clone()])
    );
    assert_eq!(
        effects(&shell, "cat src").declared.paths,
        Some(vec![src.to_str().unwrap().to_owned()])
    );
    assert_eq!(
        effects(&shell, "cat /etc/hosts").declared.paths,
        Some(vec!["/etc/hosts".to_owned()])
    );
    assert_eq!(
        effects(&shell, "cat /etc//hosts").declared.paths,
        Some(vec!["/etc//hosts".to_owned()])
    );
    assert_eq!(
        effects(&shell, "cat src /etc/hosts").declared.paths,
        Some(vec![
            src.to_str().unwrap().to_owned(),
            "/etc/hosts".to_owned()
        ])
    );
    assert_eq!(
        effects(&shell, "ls ..").declared.paths,
        Some(vec![dir.path().join("..").to_str().unwrap().to_owned()])
    );
    let listed = effects(&shell, "ls 'src'");
    assert_eq!(listed.subject.as_deref(), Some("ls 'src'"));
    assert_eq!(listed.prefix.as_deref(), Some("ls"));
    assert_eq!(
        listed.declared.paths,
        Some(vec![src.to_str().unwrap().to_owned()])
    );
    let both = effects(&shell, "ls src && git status");
    assert_eq!(both.declared.effects, vec![Effect::Reads]);
    assert!(both.declared.reversible);
    assert!(both.subject.is_none());
    assert!(both.prefix.is_none());
    assert_eq!(
        both.declared.paths,
        Some(vec![src.to_str().unwrap().to_owned()])
    );
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let mut arguments = args("ls file");
    arguments.insert("workdir".into(), json!("sub"));
    let nested = shell.effects(&arguments).unwrap();
    assert_eq!(
        nested.declared.paths,
        Some(vec![sub.join("file").to_str().unwrap().to_owned()])
    );
}

#[test]
fn an_unknown_or_flagged_command_declares_no_paths() {
    let dir = fakes::TempDir::new("fiber-shell-effects");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let python = effects(&shell, "python -c 'open(\"/tmp/x\")'");
    assert_closed(&python);
    assert_eq!(
        python.subject.as_deref(),
        Some("python -c 'open(\"/tmp/x\")'")
    );
    assert_eq!(python.prefix.as_deref(), Some("python"));
    let diff = effects(&shell, "git diff --output=out.txt");
    assert_closed(&diff);
    assert_eq!(diff.subject.as_deref(), Some("git diff --output=out.txt"));
    assert_eq!(diff.prefix.as_deref(), Some("git diff"));
    let sort = effects(&shell, "sort -o x y");
    assert_closed(&sort);
    assert_eq!(sort.subject.as_deref(), Some("sort -o x y"));
    assert_eq!(sort.prefix.as_deref(), Some("sort"));
    let substituted = effects(&shell, "cat $(echo x)");
    assert_closed(&substituted);
    assert!(substituted.subject.is_none());
    assert!(substituted.prefix.is_none());
    let assigned = effects(&shell, "FOO=bar ls");
    assert_closed(&assigned);
    assert!(assigned.subject.is_none());
    assert!(assigned.prefix.is_none());
}

#[test]
fn an_invalid_call_is_executes_with_no_subject() {
    let dir = fakes::TempDir::new("fiber-shell-effects");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let mut bad_timeout = args("git status");
    bad_timeout.insert("timeout_ms".into(), json!(-1));
    let mut bad_dir = args("git status");
    bad_dir.insert("workdir".into(), json!("no/such/directory"));
    let mut not_string = Map::new();
    not_string.insert("command".into(), json!(1));
    let mut bad_background = args("git status");
    bad_background.insert("run_in_background".into(), json!("yes"));
    for arguments in [Map::new(), bad_timeout, bad_dir, not_string, bad_background] {
        let effects = shell.effects(&arguments).unwrap();
        assert_closed(&effects);
        assert!(effects.subject.is_none());
        assert!(effects.prefix.is_none());
    }
}

#[test]
fn the_bound_keeps_both_ends() {
    let bound = shell().bound();
    assert_eq!(bound.start, 8192);
    assert_eq!(bound.end, 8192);
}

#[test]
fn a_long_sleep_at_the_start_is_a_bare_wait() {
    for command in [
        "sleep 25",
        "sleep 25s",
        "sleep 25.",
        "sleep 25.0",
        "sleep 1m",
        "sleep 1h",
        "sleep 1d",
        "sleep 0.5m",
        "  sleep\t25",
        "sleep  25",
        "sleep 25; ls",
        "sleep 1m; ls",
        "sleep 30 && make",
        "sleep 30 || true",
        "sleep 25&echo",
        "sleep 25 | cat",
        "sleep 25\nls",
    ] {
        assert!(bare_wait(command), "{command}");
    }
}

#[test]
fn anything_else_is_not_a_bare_wait() {
    for command in [
        "sleep 24",
        "sleep 24s",
        "sleep 24.9",
        "sleep 0.5",
        "sleep 0",
        "sleep 0.4m",
        "while true; do sleep 30; done",
        "echo; sleep 30",
        "echo && sleep 30",
        "sleep $N",
        "sleep",
        "sleep 25 30",
        "sleep 25x",
        "sleep inf",
        "sleep infinity",
        "sleep -1",
        "SLEEP 25",
        "; sleep 30",
    ] {
        assert!(!bare_wait(command), "{command}");
    }
}

#[test]
fn a_bare_wait_never_starts() {
    let dir = fakes::TempDir::new("fiber-bare-wait");
    let marker = dir.path().join("marker");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let command = format!("sleep 30; touch {}", marker.display());
    // A one-millisecond timeout, so a command that wrongly starts stops at
    // once and the assertions below fail, where it would otherwise run for
    // 30 seconds.
    let mut arguments = args(&command);
    arguments.insert("timeout_ms".into(), json!(1));
    let output = shell.run(&arguments, &CancelToken::new(), &Recorder::default());
    assert_eq!(code(&output), Some(ErrorCode::InvalidArguments));
    let refused = text(&output);
    assert!(refused.contains("run_in_background"), "{refused}");
    assert!(refused.contains("jobs wait"), "{refused}");
    assert!(refused.contains("until"), "{refused}");
    assert!(
        refused.contains(&format!("`{command}`")),
        "quotes the refused command: {refused}"
    );
    assert!(
        refused.contains(&format!("and the command `{command}`")),
        "reuses the refused command in the background rewrite: {refused}"
    );
    assert!(
        refused.contains(&format!(
            "until touch {}; do sleep 5; done",
            marker.display()
        )),
        "names the check command: {refused}"
    );
    assert!(!marker.exists());
    assert!(output.process.is_none());
}

#[test]
fn an_empty_command_never_starts() {
    let dir = fakes::TempDir::new("fiber-empty-command");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    for command in ["", "   ", "\t\n "] {
        let output = shell.run(&args(command), &CancelToken::new(), &Recorder::default());
        assert_eq!(
            code(&output),
            Some(ErrorCode::InvalidArguments),
            "{command:?}"
        );
        let refused = text(&output);
        assert!(refused.contains("empty"), "{command:?}: {refused}");
        assert!(output.process.is_none(), "{command:?} started a process");
    }
}

#[test]
fn a_bare_wait_short_sleep_still_runs() {
    assert!(
        !bare_wait("sleep 5; echo hi"),
        "a short sleep is not a bare wait"
    );
    let shell = shell();
    let output = shell.run(
        &args("sleep 0; echo hi"),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(output.error.is_none(), "{}", text(&output));
    assert!(text(&output).contains("hi"), "{}", text(&output));
}

#[test]
fn a_bare_wait_sleep_plus_check_names_the_check_command() {
    let dir = fakes::TempDir::new("fiber-bare-wait-check");
    let marker = dir.path().join("marker");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let command = format!("sleep 30; grep -q READY {}", marker.display());
    // A one-millisecond timeout, so a command that wrongly starts stops at
    // once and the assertions below fail, where it would otherwise run for
    // 30 seconds.
    let mut arguments = args(&command);
    arguments.insert("timeout_ms".into(), json!(1));
    let output = shell.run(&arguments, &CancelToken::new(), &Recorder::default());
    assert_eq!(code(&output), Some(ErrorCode::InvalidArguments));
    let refused = text(&output);
    assert!(
        refused.contains(&format!("`{command}`")),
        "quotes the refused command: {refused}"
    );
    assert!(
        refused.contains(&format!(
            "until grep -q READY {}; do sleep 5; done",
            marker.display()
        )),
        "names the check command: {refused}"
    );
    assert!(!marker.exists());
    assert!(output.process.is_none());
}

#[test]
fn a_bare_wait_loop_rest_falls_back_to_a_generic_until() {
    let dir = fakes::TempDir::new("fiber-bare-wait-loop");
    let marker = dir.path().join("marker");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let command = format!("sleep 30; while true; do touch {}; done", marker.display());
    // A one-millisecond timeout, so a command that wrongly starts stops at
    // once and the assertions below fail, where it would otherwise run for
    // 30 seconds.
    let mut arguments = args(&command);
    arguments.insert("timeout_ms".into(), json!(1));
    let output = shell.run(&arguments, &CancelToken::new(), &Recorder::default());
    assert_eq!(code(&output), Some(ErrorCode::InvalidArguments));
    let refused = text(&output);
    assert!(
        refused.contains(&format!("`{command}`")),
        "quotes the refused command: {refused}"
    );
    assert!(
        refused.contains("until <check command>; do sleep 5; done"),
        "falls back to the generic until shape: {refused}"
    );
    assert!(
        !refused.contains("until while"),
        "a loop rest is not a check command: {refused}"
    );
    assert!(!marker.exists());
    assert!(output.process.is_none());
}

#[test]
fn a_bare_wait_without_rest_falls_back_to_a_generic_until() {
    let shell = shell();
    let command = "sleep 60";
    // A one-millisecond timeout, so a command that wrongly starts stops at
    // once and the assertion below fails, where it would otherwise run for
    // a minute.
    let mut arguments = args(command);
    arguments.insert("timeout_ms".into(), json!(1));
    let output = shell.run(&arguments, &CancelToken::new(), &Recorder::default());
    assert_eq!(code(&output), Some(ErrorCode::InvalidArguments));
    let refused = text(&output);
    assert!(
        refused.contains("`sleep 60`"),
        "quotes the refused command: {refused}"
    );
    assert!(
        refused.contains("until <check command>; do sleep 5; done"),
        "falls back to the generic until shape: {refused}"
    );
    assert!(
        !refused.contains("until ; do"),
        "never emits an empty command: {refused}"
    );
    assert!(output.process.is_none());
}

#[test]
fn a_missing_or_bad_argument_never_starts() {
    let dir = fakes::TempDir::new("fiber-shell-args");
    let marker = dir.path().join("marker");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let touch = format!("touch {}", marker.display());
    let mut missing_dir = args(&touch);
    missing_dir.insert("workdir".into(), json!("no/such/directory"));
    let mut file_dir = args(&touch);
    let file = dir.path().join("file");
    std::fs::write(&file, "x").unwrap();
    file_dir.insert("workdir".into(), json!(file.display().to_string()));
    let mut not_string = Map::new();
    not_string.insert("command".into(), json!(1));
    for (arguments, needle) in [
        (missing_dir, "not a directory"),
        (file_dir, "not a directory"),
        (Map::new(), "command"),
        (not_string, "string"),
    ] {
        let output = shell.run(&arguments, &CancelToken::new(), &Recorder::default());
        assert_eq!(code(&output), Some(ErrorCode::InvalidArguments), "{needle}");
        assert!(
            text(&output).contains(needle),
            "{needle}: {}",
            text(&output)
        );
        assert!(output.process.is_none());
        assert!(!marker.exists(), "{needle}");
    }
}

#[test]
fn an_absolute_workdir_that_is_a_directory_is_accepted_by_parsing() {
    let dir = fakes::TempDir::new("fiber-shell-abs");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let mut arguments = args("echo hi");
    arguments.insert("workdir".into(), json!(dir.path().display().to_string()));
    // Parsing accepts it. The command itself is covered by the integration tests.
    let output = shell.run(&arguments, &CancelToken::new(), &Recorder::default());
    assert!(output.error.is_none(), "{}", text(&output));
}

#[test]
fn result_lines_name_what_was_observed() {
    assert_eq!(exit_line(0), "Exit code 0.");
    assert_eq!(exit_line(3), "Exit code 3.");
    assert_eq!(
        timeout_line(1000, false),
        "Timed out after 1000 ms; Fiber stopped the whole process group."
    );
    assert_eq!(
        timeout_line(1000, true),
        "Timed out after 1000 ms; Fiber stopped the whole process group. A pipeline stage that prints only when it exits (such as `| tail`) lost its output at the stop; rerun without it, or with `run_in_background`."
    );
    // Wiring: a signalled status reads its name through the shared helper.
    let mut cmd = Command::new("sh");
    cmd.args(["-c", "kill -TERM $$"]).process_group(0);
    let mut child = cmd.spawn().unwrap();
    let watchdog = fakes::Watchdog::group(child.id());
    let (done, waited) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _sent = done.send(child.wait());
    });
    let killed = fakes::Deadline::after(Duration::from_secs(10))
        .recv_or_fail(&waited, "the signalled shell to exit")
        .unwrap();
    watchdog.stand_down(fakes::Deadline::after(Duration::from_secs(10)));
    let (_, signal, line) = observed(killed);
    assert_eq!(signal.as_deref(), Some("SIGTERM"));
    assert_eq!(line, "Killed by SIGTERM.");
}

#[test]
fn shell_details_describe_the_command_and_reaped_status() {
    use super::command::StopKind;
    use std::os::unix::process::ExitStatusExt;
    let cases = [
        (
            Some(0),
            None,
            false,
            Some("c"),
            Some(json!({"command":"c", "exit_code":0})),
        ),
        (
            Some(256),
            None,
            false,
            Some("c"),
            Some(json!({"command":"c", "exit_code":1})),
        ),
        (
            Some(9),
            None,
            false,
            Some("c"),
            Some(json!({"command":"c", "signal":"SIGKILL"})),
        ),
        (
            Some(9),
            Some(StopKind::Timeout),
            false,
            Some("c"),
            Some(json!({"command":"c", "signal":"SIGKILL"})),
        ),
        (None, None, true, Some("c"), Some(json!({"command":"c"}))),
        (None, None, false, Some("c"), Some(json!({"command":"c"}))),
        (Some(0), None, false, None, None),
    ];
    for (raw, stop, indeterminate, command, expected) in cases {
        let output = super::assemble(
            Some(super::Limit {
                ms: 1,
                monitor: false,
                // None of these test commands holds a `|`.
                has_pipe: false,
            }),
            Finished {
                output: Kept::Whole(Vec::new()),
                status: raw.map(std::process::ExitStatus::from_raw),
                stop,
                indeterminate,
                held_open: false,
                sent_signal: false,
                capped: false,
                flooded: false,
                write_failure: None,
            },
            None,
            command,
        );
        assert_eq!(output.details, expected, "raw={raw:?}, stop={stop:?}");
    }
    let output = from_spawn(
        Err(std::io::Error::other("missing")),
        Some(super::Limit {
            ms: 1,
            monitor: false,
            // None of these test commands holds a `|`.
            has_pipe: false,
        }),
        "c",
    );
    assert_eq!(output.details, Some(json!({"command":"c"})));
}

#[test]
fn shell_details_keep_the_argument_not_the_search_prelude() {
    let (send, recv) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let dir = fakes::TempDir::new("fiber-shell-command-details");
        let fiber = fakes::script(dir.path(), "search", "exit 0");
        let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new()).with_search(fiber);
        send.send(shell.run(&args("exit 3"), &CancelToken::new(), &Recorder::default()))
            .unwrap();
    });
    let output =
        fakes::Deadline::after(Duration::from_secs(10)).recv_or_fail(&recv, "shell details");
    assert_eq!(
        output.details,
        Some(json!({"command":"exit 3", "exit_code":3}))
    );
}

#[test]
fn a_spawn_failure_is_tool_error_with_no_process() {
    let output = from_spawn(
        Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing")),
        Some(super::Limit {
            ms: 1,
            monitor: false,
            // None of these test commands holds a `|`.
            has_pipe: false,
        }),
        "c",
    );
    assert_eq!(code(&output), Some(ErrorCode::ToolError));
    assert!(output.process.is_none());
    assert!(text(&output).contains("could not be started"));
}

#[test]
fn execute_fails_when_the_program_does_not_exist() {
    let dir = fakes::TempDir::new("fiber-shell-missing");
    let sandbox = super::sandbox::Settings {
        enabled: false,
        allow_write: Vec::new(),
        deny_read: Vec::new(),
        fiber_home: std::path::PathBuf::new(),
    };
    let workspace = dir.path().to_path_buf();
    let err = execute_for_test(
        Path::new("/no/such/fiber-shell"),
        "true",
        dir.path(),
        Some(Duration::from_secs(1)),
        FakeClock::new().as_ref(),
        &CancelToken::new(),
        &Recorder::default(),
        super::command::MovePolicy::Stay,
        None,
        None,
        None,
        &sandbox,
        &workspace,
        None,
    );
    assert!(err.is_err());
}

#[test]
fn already_cancelled_starts_nothing() {
    let dir = fakes::TempDir::new("fiber-shell-pre-cancel");
    let marker = dir.path().join("marker");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let cancel = CancelToken::new();
    cancel.cancel();
    let output = shell.run(
        &args(&format!("touch {}", marker.display())),
        &cancel,
        &Recorder::default(),
    );
    assert!(output.error.is_none());
    assert!(output.process.is_none());
    assert_eq!(text(&output), "Cancelled before it started.\n");
    assert!(!marker.exists());
}

#[test]
fn run_in_background_without_jobs_never_starts() {
    let dir = fakes::TempDir::new("fiber-shell-no-jobs");
    let marker = dir.path().join("marker");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let mut arguments = args(&format!("sleep 30; touch {}", marker.display()));
    arguments.insert("run_in_background".into(), json!(true));
    let output = shell.run(&arguments, &CancelToken::new(), &Recorder::default());
    assert_eq!(code(&output), Some(ErrorCode::InvalidArguments));
    assert!(
        text(&output).contains("Background jobs are not available in this session."),
        "{}",
        text(&output)
    );
    assert!(!text(&output).contains("for 25 seconds"));
    assert!(output.process.is_none());
    assert!(!marker.exists());
}

#[test]
fn run_in_background_skips_the_bare_wait_and_returns_a_receipt() {
    let dir = fakes::TempDir::new("fiber-shell-bg-sleep");
    let jobs = fakes::jobs::FakeJobs::new(dir.path());
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new()).with_jobs(jobs.clone());
    let mut arguments = args("sleep 30");
    arguments.insert("run_in_background".into(), json!(true));
    let output = shell.run(&arguments, &CancelToken::new(), &Recorder::default());
    assert!(output.error.is_none(), "{}", text(&output));
    assert!(output.process.is_none());
    assert!(
        text(&output).starts_with("Started in the background.\n"),
        "{}",
        text(&output)
    );
    let started = match output.jobs.as_slice() {
        [JobRecord::Started(started)] => started.clone(),
        other => panic!("expected one started job, got {other:?}"),
    };
    let receipt_details = output.details.clone();
    assert_eq!(started.description, "sleep 30");
    assert_eq!(started.tool.as_deref(), Some("shell"));
    jobs.stop(&started.job_id);
    let ended = jobs
        .ended(fakes::Deadline::after(Duration::from_secs(10)))
        .expect("the stopped sleep to end");
    assert_eq!(ended.status, Outcome::Cancelled);
    assert!(ended.output_tail.is_none());
    assert_eq!(receipt_details, Some(json!({"command": "sleep 30"})));
}

fn monitor_args(command: &str) -> Map<String, Value> {
    let mut arguments = args(command);
    arguments.insert("monitor".into(), json!(true));
    arguments
}

/// Each refusal, with what its message names. A marker the command would
/// touch shows it never started.
#[test]
fn a_monitor_call_that_breaks_a_rule_never_starts() {
    let dir = fakes::TempDir::new("fiber-shell-monitor-args");
    let marker = dir.path().join("marker");
    let touch = format!("touch {}", marker.display());
    let jobs = fakes::jobs::FakeJobs::new(dir.path());
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new()).with_jobs(jobs.clone());
    let with = |pairs: &[(&str, Value)]| {
        let mut arguments = args(&touch);
        for (key, value) in pairs {
            arguments.insert((*key).into(), value.clone());
        }
        arguments
    };
    let cases = [
        (
            with(&[("monitor", json!(true)), ("timeout_ms", json!(1_800_001))]),
            "`timeout_ms` is more than 1800000, the longest a monitor may run here. Give 1800000 or less.",
        ),
        (
            with(&[("monitor", json!(true)), ("tty", json!(true))]),
            "`monitor` cannot be combined",
        ),
        (
            with(&[("monitor", json!(true)), ("run_in_background", json!(true))]),
            "`monitor` cannot be combined",
        ),
    ];
    for (arguments, needle) in cases {
        let output = shell.run(&arguments, &CancelToken::new(), &Recorder::default());
        assert_eq!(code(&output), Some(ErrorCode::InvalidArguments), "{needle}");
        assert!(
            text(&output).contains(needle),
            "{needle}: {}",
            text(&output)
        );
        assert!(output.process.is_none());
    }
    let without = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let output = without.run(
        &monitor_args(&touch),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert_eq!(code(&output), Some(ErrorCode::InvalidArguments));
    assert!(
        text(&output).contains("Background jobs are not available in this session."),
        "{}",
        text(&output)
    );
    assert!(!marker.exists(), "a refused call started its command");
    assert!(jobs.started().is_empty());
}

#[test]
fn a_non_interactive_shell_allows_a_deadline_of_ten_minutes_at_most() {
    let dir = fakes::TempDir::new("fiber-shell-monitor-limit");
    let marker = dir.path().join("marker");
    let jobs = fakes::jobs::FakeJobs::new(dir.path());
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new())
        .with_jobs(jobs.clone())
        .non_interactive();
    let mut arguments = monitor_args(&format!("touch {}", marker.display()));
    arguments.insert("timeout_ms".into(), json!(600_001));
    let output = shell.run(&arguments, &CancelToken::new(), &Recorder::default());
    assert_eq!(code(&output), Some(ErrorCode::InvalidArguments));
    assert!(
        text(&output).contains("more than 600000"),
        "{}",
        text(&output)
    );
    assert!(!marker.exists());
}

/// At each limit the call is accepted: a command that exits at once
/// completes in the foreground with no job.
#[test]
fn a_deadline_at_the_limit_is_accepted() {
    let dir = fakes::TempDir::new("fiber-shell-monitor-at");
    let jobs = fakes::jobs::FakeJobs::new(dir.path());
    let interactive =
        Shell::new(dir.path().to_path_buf(), FakeClock::new()).with_jobs(jobs.clone());
    let batch = Shell::new(dir.path().to_path_buf(), FakeClock::new())
        .with_jobs(jobs.clone())
        .non_interactive();
    for (shell, limit) in [(&interactive, 1_800_000), (&batch, 600_000)] {
        let mut arguments = monitor_args("exit 0");
        arguments.insert("timeout_ms".into(), json!(limit));
        let output = shell.run(&arguments, &CancelToken::new(), &Recorder::default());
        assert_ne!(code(&output), Some(ErrorCode::InvalidArguments), "{limit}");
    }
}

#[test]
fn a_bare_wait_is_refused_for_a_monitor() {
    let dir = fakes::TempDir::new("fiber-shell-monitor-sleep");
    let marker = dir.path().join("marker");
    let jobs = fakes::jobs::FakeJobs::new(dir.path());
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new()).with_jobs(jobs.clone());
    // A one-millisecond limit, so a command that wrongly starts stops at once.
    let command = format!("sleep 30; touch {}", marker.display());
    let mut arguments = monitor_args(&command);
    arguments.insert("timeout_ms".into(), json!(1));
    let output = shell.run(&arguments, &CancelToken::new(), &Recorder::default());
    assert_eq!(code(&output), Some(ErrorCode::InvalidArguments));
    let refused = text(&output);
    assert!(refused.contains("jobs wait"), "{refused}");
    assert!(
        refused.contains(&format!("`{command}`")),
        "quotes the refused command: {refused}"
    );
    assert!(
        refused.contains(&format!(
            "until touch {}; do sleep 5; done",
            marker.display()
        )),
        "names the check command: {refused}"
    );
    assert!(!marker.exists());
    assert!(jobs.started().is_empty());
}

#[test]
fn a_monitor_is_classified_as_its_command() {
    let shell = shell();
    let plain = shell.effects(&args("ls")).unwrap();
    let monitored = shell.effects(&monitor_args("ls")).unwrap();
    assert_eq!(plain, monitored);
}

#[test]
fn the_flags_parse_to_one_mode_and_only_run_in_background_skips_the_bare_wait() {
    let cases = [
        (false, false, false, Some(Mode::Foreground)),
        (true, false, false, Some(Mode::Background)),
        (
            false,
            true,
            false,
            Some(Mode::Terminal {
                run_in_background: false,
            }),
        ),
        (
            true,
            true,
            false,
            Some(Mode::Terminal {
                run_in_background: true,
            }),
        ),
        (false, false, true, Some(Mode::Monitor)),
        (true, false, true, None),
        (false, true, true, None),
        (true, true, true, None),
    ];
    for (background, tty, monitor, expected) in cases {
        let mut arguments = args("ls");
        arguments.insert("run_in_background".into(), json!(background));
        arguments.insert("tty".into(), json!(tty));
        arguments.insert("monitor".into(), json!(monitor));
        let mode = parse(&arguments, Path::new("/"), 1_800_000, false)
            .ok()
            .map(|parsed| parsed.mode);
        assert_eq!(mode, expected, "{background} {tty} {monitor}");
        if let Some(mode) = mode {
            assert_eq!(mode.in_background(), background, "{mode:?}");
        }
    }
}

use super::command::{Finished, Kept};
use super::spill::{Config as SpillConfig, Spill};
use contract::tool::Bound;

fn artifacts(dir: &fakes::TempDir) -> SpillConfig {
    SpillConfig {
        dir: dir.path().join("artifacts"),
        bound: Bound {
            start: 8192,
            end: 8192,
        },
        wrap: None,
        name: None,
    }
}

#[test]
fn with_cap_splits_its_share_and_leaves_the_shell_otherwise() {
    let capped = shell().with_cap(100).unwrap();
    assert_eq!(capped.bound(), Bound { start: 50, end: 50 });
    let capped = shell().with_cap(101).unwrap();
    assert_eq!(capped.bound(), Bound { start: 51, end: 50 });
    assert_eq!(capped.definition().name, "shell");

    let dir = fakes::TempDir::new("fiber-shell-cap");
    let configured = Shell::new(dir.path().to_path_buf(), FakeClock::new())
        .with_artifacts(dir.path().join("artifacts"));
    let inner = configured.with_cap(usize::MAX).unwrap();
    assert_eq!(
        inner.bound(),
        Bound {
            start: usize::MAX,
            end: 0
        }
    );
    assert_eq!(
        configured.bound(),
        Bound {
            start: 8192,
            end: 8192
        }
    );
    assert!(configured.artifacts.is_some());
}

#[test]
fn with_artifacts_stores_a_relative_directory_absolute() {
    let dir = fakes::TempDir::new("fiber-shell-artifacts");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new()).with_artifacts("rel".into());
    assert!(shell.artifacts.as_ref().unwrap().is_absolute());
}

#[test]
fn assemble_of_a_spilled_output_has_no_text_and_names_the_file() {
    let dir = fakes::TempDir::new("fiber-shell-assemble");
    std::fs::create_dir(dir.path().join("artifacts")).unwrap();
    let spill = Spill::start(artifacts(&dir), vec![b'x'; 20_000]);
    let status = Command::new("true").status().unwrap();
    let output = super::assemble(
        Some(super::Limit {
            ms: 1,
            monitor: false,
            // None of these test commands holds a `|`.
            has_pipe: false,
        }),
        Finished {
            output: Kept::Spilled(Box::new(spill)),
            status: Some(status),
            stop: None,
            indeterminate: false,
            held_open: false,
            sent_signal: false,
            capped: false,
            flooded: false,
            write_failure: None,
        },
        None,
        None,
    );
    assert!(output.content.is_empty());
    assert!(output.error.is_none());
    let spilled = output.spilled.expect("spilled is set");
    let kept = spilled.file.as_ref().expect("the file is kept");
    let file = std::fs::read(&kept.path).unwrap();
    assert_eq!(file.len(), 20_000 + 14);
    assert_eq!(&file[..100], &[b'x'; 100][..]);
    assert_eq!(&file[file.len() - 14..], b"\nExit code 0.\n");
    assert!(spilled.tail.ends_with("Exit code 0.\n"));
    assert_eq!(spilled.tail.len(), 8192);
    assert_eq!(spilled.head.len(), 8192);
    assert_eq!(&spilled.head.as_bytes()[..100], &[b'x'; 100][..]);
    assert_eq!(spilled.removed, 20_000 + 14 - 16_384);
}

#[test]
fn assemble_of_a_failed_spilled_output_keeps_its_error_and_process() {
    let dir = fakes::TempDir::new("fiber-shell-assemble-failed");
    std::fs::create_dir(dir.path().join("artifacts")).unwrap();
    let spill = Spill::start(artifacts(&dir), b"partial".to_vec());
    let status = Command::new("sh").args(["-c", "exit 3"]).status().unwrap();
    let output = super::assemble(
        Some(super::Limit {
            ms: 1,
            monitor: false,
            // None of these test commands holds a `|`.
            has_pipe: false,
        }),
        Finished {
            output: Kept::Spilled(Box::new(spill)),
            status: Some(status),
            stop: None,
            indeterminate: false,
            held_open: false,
            sent_signal: false,
            capped: false,
            flooded: false,
            write_failure: None,
        },
        None,
        None,
    );
    assert!(output.content.is_empty());
    assert_eq!(code(&output), Some(ErrorCode::NonzeroExit));
    let process = output.process.expect("a spilled output names its process");
    assert_eq!(process.exit_code, Some(3));
    assert_eq!(process.signal, None);
    assert!(!process.timed_out);
    let spilled = output.spilled.expect("spilled is set");
    assert!(spilled.head.ends_with("Exit code 3.\n"));
}

#[test]
fn assemble_hands_the_open_failure_line_to_both_kinds_of_output() {
    let dir = fakes::TempDir::new("fiber-shell-open-line");
    std::fs::create_dir(dir.path().join("artifacts")).unwrap();
    let status = Command::new("true").status().unwrap();
    let finished = |output| Finished {
        output,
        status: Some(status),
        stop: None,
        indeterminate: false,
        held_open: false,
        sent_signal: false,
        capped: false,
        flooded: false,
        write_failure: None,
    };
    let limit = Some(super::Limit {
        ms: 1,
        monitor: false,
        // This test assembles with no command text.
        has_pipe: false,
    });
    let line = "It could not move to the background: the jobs are full.";
    let spilled = super::assemble(
        limit,
        finished(Kept::Spilled(Box::new(Spill::start(
            artifacts(&dir),
            vec![b'x'; 20_000],
        )))),
        Some(line),
        None,
    );
    let spilled = spilled.spilled.expect("spilled is set");
    let kept = spilled.file.expect("kept");
    let file = std::fs::read_to_string(&kept.path).unwrap();
    assert!(file.ends_with(&format!("{line}\nExit code 0.\n")), "{file}");
    assert!(
        spilled.tail.ends_with(&format!("{line}\nExit code 0.\n")),
        "{}",
        spilled.tail
    );
    let whole = super::assemble(
        limit,
        finished(Kept::Whole(b"hi".to_vec())),
        Some(line),
        None,
    );
    assert_eq!(
        text(&whole),
        format!("hi\n{line}\nExit code 0.\n"),
        "the line ends the text of a whole output too"
    );
}

/// A spill writer that fails every write.
fn failing_writer() -> super::spill::Wrap {
    use std::io::{self, Write};
    use std::sync::Arc;
    struct Fails;
    impl Write for Fails {
        fn write(&mut self, _bytes: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("boom"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    Arc::new(|_file| {
        let fails: Box<dyn Write + Send> = Box::new(Fails);
        fails
    })
}

#[test]
fn a_spill_that_cannot_be_written_keeps_only_its_ends() {
    let dir = fakes::TempDir::new("fiber-shell-spill-fail");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new())
        .with_artifacts(dir.path().join("artifacts"))
        .with_spill_writer(failing_writer());
    std::fs::create_dir(dir.path().join("artifacts")).unwrap();
    let output = shell.run(
        &args("head -c 1048577 /dev/zero | tr '\\0' a"),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(output.error.is_none());
    assert!(output.content.is_empty());
    let spilled = output.spilled.expect("spilled is set");
    let Err(failed) = spilled.file else {
        panic!("a failed spill is kept");
    };
    assert!(failed.message.contains("boom"), "{}", failed.message);
    assert_eq!(failed.left, None);
    assert!(
        std::fs::read_dir(dir.path().join("artifacts"))
            .unwrap()
            .next()
            .is_none(),
        "the partial file was removed"
    );
}

fn noted(shell: &Shell, command: &str) -> Option<String> {
    shell.review_note(&args(command))
}

#[test]
fn review_note_names_the_stages_not_shown_read_only() {
    let dir = fakes::TempDir::new("fiber-shell-review-note");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    assert_eq!(
        noted(&shell, "ls && npm test"),
        Some("Not shown read-only: `npm test`".to_owned())
    );
    assert_eq!(noted(&shell, "ls && pwd"), None);
    assert_eq!(noted(&shell, "npm test"), None);
}

#[test]
fn review_note_sees_a_reloaded_read_only_entry() {
    use std::sync::{Arc, Mutex};

    let dir = fakes::TempDir::new("fiber-shell-review-note-reload");
    let handle = Arc::new(Mutex::new(Vec::new()));
    let shell =
        Shell::new(dir.path().to_path_buf(), FakeClock::new()).with_read_only(Arc::clone(&handle));
    assert_eq!(
        noted(&shell, "ls && npm test"),
        Some("Not shown read-only: `npm test`".to_owned())
    );
    *handle.lock().unwrap() = vec![("npm".to_owned(), Vec::new())];
    assert_eq!(noted(&shell, "ls && npm test"), None);
}

fn sandbox_handle_for_test() -> (
    sandbox_home::SandboxHome,
    std::sync::Arc<std::sync::Mutex<crate::shell::sandbox::Settings>>,
) {
    let home = sandbox_home::SandboxHome::protected();
    let handle = std::sync::Arc::new(std::sync::Mutex::new(crate::shell::sandbox::Settings {
        enabled: true,
        allow_write: Vec::new(),
        deny_read: Vec::new(),
        fiber_home: home.fiber_home().to_path_buf(),
    }));
    (home, handle)
}

/// The on-state sentence, shown only when the sandbox is enabled and
/// available; off-state and unavailable-state definitions read
/// byte-identical (`docs/tools.md`, "Shell").
#[test]
fn definition_names_the_session_sandbox_only_when_enabled_and_available() {
    const SENTENCE: &str = " When the session sandbox is on and available, the call runs confined \
        with no sockets and writes limited to the workspace, temp and granted paths; \
        a call with `unconfined: true` or `detach` set runs outside the sandbox \
        and is reviewed as with the sandbox off";
    #[cfg(target_os = "linux")]
    const PTY: &str = "; a confined command cannot open a new pseudo-terminal, which can \
        fail as \"out of pty devices\", so such a command needs `unconfined: true`.";
    #[cfg(not(target_os = "linux"))]
    const PTY: &str = ".";
    let dir = fakes::TempDir::new("fiber-shell-definition-sandbox");
    let workspace = dir.path().to_path_buf();
    let off = Shell::new(workspace.clone(), FakeClock::new()).definition();
    let sentence = format!("{SENTENCE}{PTY}");
    assert!(
        !off.description.contains(SENTENCE) && !off.description.contains("pseudo-terminal, which"),
        "the off-state definition carries no sandbox sentence"
    );
    // An unresolvable write grant leaves the sandbox unavailable: the
    // definition matches the off state byte for byte.
    let home_root = fakes::TempDir::new("fiber-shell-definition-unavailable");
    let unavailable_shell = Shell::new(workspace.clone(), FakeClock::new()).with_sandbox(
        std::sync::Arc::new(std::sync::Mutex::new(crate::shell::sandbox::Settings {
            enabled: true,
            allow_write: vec![home_root.path().join("missing-write")],
            deny_read: Vec::new(),
            fiber_home: home_root.path().join("fiber-home"),
        })),
    );
    assert_eq!(unavailable_shell.definition(), off);
    let (_home, sandbox) = sandbox_handle_for_test();
    let on = Shell::new(workspace, FakeClock::new())
        .with_sandbox(sandbox)
        .definition();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        assert!(
            on.description.ends_with(&sentence),
            "the on-state definition carries the exact sentence: {}",
            on.description
        );
        assert_eq!(
            on.description.strip_suffix(&sentence),
            Some(off.description.as_str()),
            "the sentence only appends"
        );
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    assert_eq!(on, off);
}

#[test]
fn effects_sets_confined_for_an_enabled_linux_sandbox() {
    let dir = fakes::TempDir::new("fiber-shell-effects-confined");
    let workspace = dir.path().to_path_buf();
    let shell = Shell::new(workspace.clone(), FakeClock::new());
    let plain = effects(&shell, "echo hi");
    assert!(!plain.declared.confined);
    let (_home, sandbox) = sandbox_handle_for_test();
    let shell = Shell::new(workspace, FakeClock::new()).with_sandbox(sandbox);
    let confined = effects(&shell, "echo hi");
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    assert!(confined.declared.confined);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    assert!(!confined.declared.confined);
}

#[test]
fn effects_does_not_declare_confined_when_sandbox_setup_is_unavailable() {
    // An unresolvable write grant leaves the call on the reviewed path.
    let dir = fakes::TempDir::new("fiber-shell-effects-unappliable");
    let workspace = dir.path().to_path_buf();
    let home_root = fakes::TempDir::new("fiber-tools-shell-sandbox-protected");
    let fiber_home = home_root.path().join("fiber-home");
    assert!(fiber_home.starts_with(std::env::temp_dir()));
    assert!(fiber_home.starts_with(home_root.path()));
    let sandbox = std::sync::Arc::new(std::sync::Mutex::new(crate::shell::sandbox::Settings {
        enabled: true,
        allow_write: vec![dir.path().join("missing-write")],
        deny_read: Vec::new(),
        fiber_home,
    }));
    let shell = Shell::new(workspace, FakeClock::new()).with_sandbox(sandbox);
    let declared = effects(&shell, "echo hi");
    assert!(!declared.declared.confined);
}

#[test]
fn a_configured_direct_run_shares_the_sandbox_selection() {
    let dir = fakes::TempDir::new("fiber-shell-run-confined");
    let workspace = dir.path().to_path_buf();
    let (_home, sandbox) = sandbox_handle_for_test();
    let shell = Shell::new(workspace.clone(), FakeClock::new()).with_sandbox(sandbox);
    // A direct `run` derives its decision at spawn, like `effects` does: the
    // same selection confines this call, and the driver's own shell stays
    // unconfigured everywhere else.
    let confined = effects(&shell, "echo hi");
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    assert!(confined.declared.confined);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    assert!(!confined.declared.confined);
    let output = shell.run(&args("echo hi"), &CancelToken::new(), &Recorder::default());
    assert_eq!(code(&output), None);
    assert!(text(&output).starts_with("hi"), "a direct echo succeeds");
}

#[test]
fn unconfined_true_declares_not_confined_with_sandbox_on() {
    let dir = fakes::TempDir::new("fiber-shell-effects-unconfined");
    let workspace = dir.path().to_path_buf();
    let (_home, sandbox) = sandbox_handle_for_test();
    let shell = Shell::new(workspace, FakeClock::new()).with_sandbox(sandbox);
    // The control still confines: the flag below is what leaves the sandbox.
    let confined = effects(&shell, "echo hi");
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    assert!(confined.declared.confined);
    let mut arguments = args("echo hi");
    arguments.insert("unconfined".into(), json!(true));
    let declared = shell.effects(&arguments).unwrap();
    assert!(
        !declared.declared.confined,
        "unconfined:true is reviewed as with the sandbox off"
    );
}

#[test]
fn omitted_null_and_false_unconfined_follow_the_session_setting() {
    let dir = fakes::TempDir::new("fiber-shell-effects-unconfined-default");
    let workspace = dir.path().to_path_buf();
    let (_home, sandbox) = sandbox_handle_for_test();
    let shell = Shell::new(workspace, FakeClock::new()).with_sandbox(sandbox);
    for given in [Value::Null, json!(false)] {
        let mut arguments = args("echo hi");
        arguments.insert("unconfined".into(), given.clone());
        let declared = shell.effects(&arguments).unwrap();
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert!(
            declared.declared.confined,
            "unconfined:{given} follows the session setting"
        );
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        assert!(!declared.declared.confined);
    }
    // Without the sandbox nothing confines, whatever the flag says short of
    // true.
    let plain = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let mut arguments = args("echo hi");
    arguments.insert("unconfined".into(), json!(false));
    assert!(!plain.effects(&arguments).unwrap().declared.confined);
}

#[test]
fn non_boolean_unconfined_is_invalid_arguments() {
    let dir = fakes::TempDir::new("fiber-shell-unconfined-mistyped");
    for given in [json!("true"), json!(1), json!({})] {
        let mut arguments = args("echo hi");
        arguments.insert("unconfined".into(), given.clone());
        let error = parse(&arguments, dir.path(), 600_000, false)
            .err()
            .unwrap_or_else(|| panic!("unconfined:{given} parses"));
        assert!(
            matches!(error, ShellError::Arguments(_)),
            "unconfined:{given} never reaches a spawn: {error}"
        );
        assert_eq!(error.code(), ErrorCode::InvalidArguments);
    }
}

#[test]
fn a_configured_direct_run_with_unconfined_true_runs_unconfined() {
    let dir = fakes::TempDir::new("fiber-shell-run-unconfined");
    let workspace = dir.path().to_path_buf();
    let (_home, sandbox) = sandbox_handle_for_test();
    let shell = Shell::new(workspace, FakeClock::new()).with_sandbox(sandbox);
    let mut arguments = args("echo hi");
    arguments.insert("unconfined".into(), json!(true));
    let declared = shell.effects(&arguments).unwrap();
    assert!(!declared.declared.confined);
    let output = run_details_call(shell, arguments);
    assert_eq!(code(&output), None);
    assert!(
        text(&output).starts_with("hi"),
        "an unconfined echo succeeds"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_failed_confined_setup_never_runs_unconfined() {
    let dir = fakes::TempDir::new("fiber-shell-run-confined-fail");
    let workspace = dir.path().to_path_buf();
    let marker = workspace.join("marker");
    let home_root = fakes::TempDir::new("fiber-tools-shell-sandbox-protected");
    let fiber_home = home_root.path().join("fiber-home");
    assert!(fiber_home.starts_with(std::env::temp_dir()));
    assert!(fiber_home.starts_with(home_root.path()));
    let sandbox = std::sync::Arc::new(std::sync::Mutex::new(crate::shell::sandbox::Settings {
        enabled: true,
        allow_write: vec![std::path::PathBuf::from("/nonexistent-fiber-sandbox-allow")],
        deny_read: Vec::new(),
        fiber_home,
    }));
    let shell = Shell::new(workspace.clone(), FakeClock::new()).with_sandbox(sandbox);
    let command = format!("touch {} && echo hi", marker.display());
    let output = shell.run(&args(&command), &CancelToken::new(), &Recorder::default());
    assert_eq!(code(&output), Some(contract::ErrorCode::ToolError));
    assert!(!marker.is_file(), "no command runs after an apply failure");
}

#[test]
fn builtin_read_only_names_cover_every_classifier_name() {
    use super::read_only::{COMMANDS, EXACT};

    let table = contract::notes::BUILTIN_READ_ONLY_NAMES;
    let owned = |name: &str| {
        assert!(table.contains(&name), "{name} left the contract data table");
    };
    for row in EXACT {
        owned(&row.join(" "));
    }
    for command in COMMANDS {
        owned(command.name);
        let base = command.name.split(' ').next().expect("a named command");
        owned(&format!("/bin/{base}"));
        owned(&format!("/usr/bin/{base}"));
    }
    for base in ["cd", "env", "timeout", "xargs", "sed"] {
        owned(base);
        owned(&format!("/bin/{base}"));
        owned(&format!("/usr/bin/{base}"));
    }
    for foreign in ["acme-cli", "acme-cli query"] {
        assert!(
            !table.contains(&foreign),
            "{foreign} is not a built-in name"
        );
    }
}

#[test]
fn an_unknown_command_still_offers_its_subject_and_prefix() {
    let dir = fakes::TempDir::new("fiber-shell-parity");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let query = effects(&shell, "acme-cli query --json");
    assert_eq!(query.subject.as_deref(), Some("acme-cli query --json"));
    assert_eq!(query.prefix.as_deref(), Some("acme-cli query"));
}

#[test]
fn background_without_timeout_has_none_while_foreground_keeps_default() {
    let dir = fakes::TempDir::new("fiber-shell-bg-none");
    let base = fakes::tool_args(json!({"command": "sleep 30"}));
    let with = |overrides: Value, no_timeout: bool| {
        let mut arguments = base.clone();
        arguments.extend(overrides.as_object().unwrap().clone());
        parse(&arguments, dir.path(), 600_000, no_timeout).unwrap()
    };
    let agent = |overrides: Value| with(overrides, false);
    let driver = |overrides: Value| with(overrides, true);
    // A background call with no `timeout_ms` has none.
    assert_eq!(agent(json!({"run_in_background": true})).timeout_ms, None);
    // A terminal with `run_in_background` is a background call too.
    assert_eq!(
        agent(json!({"tty": true, "run_in_background": true})).timeout_ms,
        None
    );
    // A foreground call with no `timeout_ms` keeps the 600,000 default.
    assert_eq!(agent(json!({})).timeout_ms, Some(600_000));
    // A `tty` without `run_in_background` keeps the default.
    assert_eq!(agent(json!({"tty": true})).timeout_ms, Some(600_000));
    // A monitor keeps its 300,000 default.
    assert_eq!(agent(json!({"monitor": true})).timeout_ms, Some(300_000));
    // An explicit timeout is kept on every mode.
    assert_eq!(
        agent(json!({"run_in_background": true, "timeout_ms": 5_000})).timeout_ms,
        Some(5_000)
    );
    assert_eq!(agent(json!({"timeout_ms": 5_000})).timeout_ms, Some(5_000));
    assert_eq!(
        agent(json!({"monitor": true, "timeout_ms": 5_000})).timeout_ms,
        Some(5_000)
    );
    // A driver foreground call with no `timeout_ms` has no timeout.
    assert_eq!(driver(json!({})).timeout_ms, None);
    // An explicit timeout still bounds a driver call.
    assert_eq!(driver(json!({"timeout_ms": 5_000})).timeout_ms, Some(5_000));
    // The flag reaches no other mode: monitor, background and detached
    // branches ignore it.
    assert_eq!(driver(json!({"monitor": true})).timeout_ms, Some(300_000));
    assert_eq!(
        driver(json!({"monitor": true, "timeout_ms": 5_000})).timeout_ms,
        Some(5_000)
    );
    assert_eq!(driver(json!({"run_in_background": true})).timeout_ms, None);
}

/// `with_no_timeout` leaves a foreground call with no `timeout_ms`
/// deadline-free: the call parks with no deadline, and cancelling it
/// carries no timeout. Deleting the flag parks the agent default instead
/// and fails the park assertions.
#[test]
fn with_no_timeout_parks_without_a_deadline() {
    let dir = fakes::TempDir::new("fiber-shell-no-timeout-park");
    let pipe = dir.path().join("block");
    fakes::fifo(&pipe);
    let clock = FakeClock::new();
    let shell = Shell::new(dir.path().to_path_buf(), clock.clone()).with_no_timeout();
    let cancel = CancelToken::new();
    let run_cancel = cancel.clone();
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("fiber-shell-no-timeout".to_owned())
        .spawn(move || {
            let output = shell.run(
                &args(&format!("cat {}", pipe.display())),
                &run_cancel,
                &Recorder::default(),
            );
            done.send(output).unwrap_or(());
        })
        .unwrap();
    // The start marker: the call waits on the clock with no deadline.
    let (parked_tx, parked_rx) = std::sync::mpsc::channel();
    // One wait for one park signal: the observer receives on this wait's
    // behalf, so observer and receive share the one deadline made here
    // (`docs/testing.md`, "Waits and timeouts").
    let bound = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    std::thread::Builder::new()
        .name("fiber-shell-no-timeout-parked".to_owned())
        .spawn({
            let clock = clock.clone();
            move || {
                loop {
                    let parked = clock.parked();
                    if parked.contains(&None) {
                        parked_tx.send(()).unwrap_or(());
                        return;
                    }
                    if bound.left().is_zero() {
                        panic!("the no-timeout call never waited with no deadline: {parked:?}");
                    }
                    std::thread::yield_now();
                }
            }
        })
        .unwrap();
    bound.recv_or_fail(&parked_rx, "the no-timeout call to wait with no deadline");
    // No deadline parks anywhere: deleting the flag parks the agent
    // default instead and fails here.
    let parked = clock.parked();
    assert!(
        parked.contains(&None),
        "the call waits with no deadline: {parked:?}"
    );
    assert!(
        !parked.iter().any(|until| until.is_some()),
        "no default parks the call: {parked:?}"
    );
    cancel.cancel();
    let output = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv_or_fail(&finished, "the no-timeout call");
    assert!(output.error.is_none());
    assert_eq!(text(&output), "Cancelled and stopped.\n");
    assert!(
        !text(&output).contains("Timed out after"),
        "no default reaches the call: {}",
        text(&output)
    );
}

#[test]
fn zero_timeout_is_rejected_with_hint_and_starts_nothing() {
    let dir = fakes::TempDir::new("fiber-shell-zero-hint");
    let marker = dir.path().join("marker");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    for overrides in [
        json!({"timeout_ms": 0}),
        json!({"run_in_background": true, "timeout_ms": 0}),
        json!({"tty": true, "timeout_ms": 0}),
        json!({"monitor": true, "timeout_ms": 0}),
    ] {
        let mut arguments = args(&format!("touch {}", marker.display()));
        arguments.extend(overrides.as_object().unwrap().clone());
        let output = shell.run(&arguments, &CancelToken::new(), &Recorder::default());
        assert_eq!(
            code(&output),
            Some(ErrorCode::InvalidArguments),
            "{overrides}"
        );
        assert!(
            text(&output).contains("at least 1"),
            "{overrides}: {}",
            text(&output)
        );
        assert!(
            text(&output).contains("Leave `timeout_ms` out"),
            "{overrides}: {}",
            text(&output)
        );
        assert!(output.process.is_none(), "{overrides}");
        assert!(!marker.exists(), "{overrides}");
    }
}

#[test]
fn one_ms_is_accepted_on_every_mode() {
    let dir = fakes::TempDir::new("fiber-shell-one-ms");
    for overrides in [
        json!({"timeout_ms": 1}),
        json!({"run_in_background": true, "timeout_ms": 1}),
        json!({"tty": true, "timeout_ms": 1}),
        json!({"monitor": true, "timeout_ms": 1}),
    ] {
        let mut arguments = args("exit 0");
        arguments.extend(overrides.as_object().unwrap().clone());
        let parsed = parse(&arguments, dir.path(), 600_000, false).unwrap();
        assert_eq!(parsed.timeout_ms, Some(1), "{overrides}");
    }
}

struct RefusingJobs {
    ready: std::sync::Mutex<fakes::children::Ready>,
    pid_tx: std::sync::mpsc::Sender<u32>,
}

impl contract::jobs::Jobs for RefusingJobs {
    fn open(&self, _opening: Opening) -> Result<contract::jobs::Opened, contract::jobs::OpenError> {
        let pid = self
            .ready
            .lock()
            .unwrap()
            .wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
        let _sent = self.pid_tx.send(pid);
        Err(contract::jobs::OpenError {
            path: std::path::PathBuf::from("artifacts/refused.log"),
            source: std::io::Error::other("test refuses admission"),
        })
    }

    fn stop(&self, _job_id: &contract::JobId) -> bool {
        false
    }

    fn background(&self) -> usize {
        0
    }

    fn foreground(&self, _call: contract::jobs::Foreground) {}

    fn running(&self) -> Vec<contract::JobId> {
        Vec::new()
    }

    fn stop_delegates(&self) -> usize {
        0
    }

    fn deliver_to(&self, _inbox: std::sync::mpsc::Sender<contract::inbox::Delivery>) {}
}

fn detached_arguments(command: &str) -> Map<String, Value> {
    let mut arguments = args(command);
    arguments.insert("detach".into(), json!(true));
    arguments
}

fn detach_error(arguments: &Map<String, Value>, dir: &Path) -> ShellError {
    match parse(arguments, dir, 600_000, false) {
        Ok(parsed) => panic!("a bad detach combination parsed: {}", parsed.command),
        Err(error) => error,
    }
}

#[test]
fn detach_with_another_background_form_fails_as_detach_alone() {
    let dir = fakes::TempDir::new("fiber-shell-detach-alone");
    for key in ["run_in_background", "tty", "monitor"] {
        let mut arguments = detached_arguments("echo hi");
        arguments.insert(key.into(), json!(true));
        let failed = detach_error(&arguments, dir.path());
        assert!(matches!(failed, ShellError::DetachAlone), "{key}: {failed}");
    }
}

#[test]
fn detach_with_monitor_and_tty_still_fails_as_monitor_alone() {
    let dir = fakes::TempDir::new("fiber-shell-detach-monitor-pair");
    let mut arguments = detached_arguments("echo hi");
    arguments.insert("monitor".into(), json!(true));
    arguments.insert("tty".into(), json!(true));
    let failed = detach_error(&arguments, dir.path());
    assert!(matches!(failed, ShellError::MonitorAlone), "{failed}");
}

#[test]
fn detach_with_any_timeout_ms_fails_as_detach_timeout() {
    let dir = fakes::TempDir::new("fiber-shell-detach-timeout");
    for ms in [0, 1, 1000] {
        let mut arguments = detached_arguments("echo hi");
        arguments.insert("timeout_ms".into(), json!(ms));
        let failed = detach_error(&arguments, dir.path());
        assert!(
            matches!(failed, ShellError::DetachTimeout),
            "{ms}: {failed}"
        );
    }
}

#[test]
fn detach_without_a_timeout_ms_parses_without_a_timeout() {
    let dir = fakes::TempDir::new("fiber-shell-detach-no-timeout");
    for given in [None, Some(Value::Null)] {
        let mut arguments = detached_arguments("echo hi");
        if let Some(timeout) = given {
            arguments.insert("timeout_ms".into(), timeout);
        }
        let parsed = parse(&arguments, dir.path(), 600_000, false).unwrap();
        assert!(parsed.detach);
        assert_eq!(parsed.timeout_ms, None);
        assert!(parsed.unconfined, "detach implies unconfined");
    }
}

#[test]
fn detach_with_unconfined_false_fails_as_detach_confined() {
    let dir = fakes::TempDir::new("fiber-shell-detach-confined");
    let mut arguments = detached_arguments("echo hi");
    arguments.insert("unconfined".into(), json!(false));
    let failed = detach_error(&arguments, dir.path());
    assert!(matches!(failed, ShellError::DetachConfined), "{failed}");
}

#[test]
fn detach_with_unconfined_true_or_absent_parses_unconfined() {
    let dir = fakes::TempDir::new("fiber-shell-detach-unconfined");
    for given in [None, Some(Value::Null), Some(json!(true))] {
        let mut arguments = detached_arguments("echo hi");
        if let Some(unconfined) = given {
            arguments.insert("unconfined".into(), unconfined);
        }
        let parsed = parse(&arguments, dir.path(), 600_000, false).unwrap();
        assert!(parsed.detach);
        assert!(parsed.unconfined);
    }
}

#[test]
fn absent_detach_parses_as_an_ordinary_call() {
    let dir = fakes::TempDir::new("fiber-shell-detach-absent");
    for given in [None, Some(Value::Null), Some(json!(false))] {
        let mut arguments = args("echo hi");
        if let Some(detach) = given {
            arguments.insert("detach".into(), detach);
        }
        let parsed = parse(&arguments, dir.path(), 600_000, false).unwrap();
        assert!(!parsed.detach);
        assert_eq!(parsed.timeout_ms, Some(600_000));
        assert!(!parsed.unconfined);
    }
}

#[test]
fn a_detached_call_is_always_reviewed_and_never_confined() {
    let dir = fakes::TempDir::new("fiber-shell-detach-reviewed");
    let workspace = dir.path().to_path_buf();
    let (_home, sandbox) = sandbox_handle_for_test();
    let shell = Shell::new(workspace, FakeClock::new()).with_sandbox(sandbox);
    let declared = shell.effects(&detached_arguments("echo hi")).unwrap();
    assert!(declared.always_reviewed, "a detached call is reviewed");
    assert!(
        !declared.declared.confined,
        "a detached call takes no protected-path transaction"
    );
}

#[test]
fn a_detached_read_only_command_is_still_reviewed() {
    let dir = fakes::TempDir::new("fiber-shell-detach-reads");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let declared = shell.effects(&detached_arguments("ls")).unwrap();
    assert!(
        declared.always_reviewed,
        "review comes from detach, not the classifier"
    );
    let mut arguments = args("ls");
    arguments.insert("detach".into(), json!(false));
    let plain = shell.effects(&arguments).unwrap();
    assert!(
        !plain.always_reviewed,
        "the same command without detach keeps its fast path"
    );
}

#[test]
fn an_invalid_detached_call_is_not_always_reviewed() {
    let dir = fakes::TempDir::new("fiber-shell-detach-invalid");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let mut arguments = detached_arguments("echo hi");
    arguments.insert("unconfined".into(), json!(false));
    let declared = shell.effects(&arguments).unwrap();
    assert!(
        !declared.always_reviewed,
        "a call parse rejects never runs, so the closed default stays"
    );
}

fn detached_pid(jobs: &FakeJobs) -> u32 {
    jobs.started()
        .last()
        .and_then(|started| started.pgid)
        .unwrap()
}

fn stand_down_group(pid: u32, watchdog: fakes::Watchdog, jobs: &FakeJobs) {
    assert!(fakes::kill_group(pid, "KILL").unwrap());
    assert!(
        fakes::group_empties(pid, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "the reaper thread reaped the child, leaving no zombie"
    );
    assert!(
        jobs.ended(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))
            .is_some(),
        "the detached supervisor reports its end"
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_detached_call_without_a_detached_directory_is_unavailable() {
    let dir = fakes::TempDir::new("fiber-shell-detach-no-dir");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    let output = shell.run(
        &detached_arguments("echo hi"),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert_eq!(code(&output), Some(ErrorCode::InvalidArguments));
    assert_eq!(
        text(&output),
        "Detached commands are not available in this session.\n"
    );
    assert!(output.process.is_none(), "an unavailable call never starts");
}

#[test]
fn a_detached_sleep_is_not_a_bare_wait_and_records_a_detached_job() {
    let dir = fakes::TempDir::new("fiber-shell-detached-sleep");
    let jobs = FakeJobs::new(dir.path());
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new())
        .with_jobs(jobs.clone())
        .with_detached(dir.path().join("detached"));
    let waiting = shell.run(&args("sleep 60"), &CancelToken::new(), &Recorder::default());
    assert_eq!(code(&waiting), Some(ErrorCode::InvalidArguments));
    assert!(text(&waiting).contains("waits with `sleep`"), "{waiting:?}");
    let output = shell.run(
        &detached_arguments("sleep 60"),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(
        output.error.is_none(),
        "detach skips the bare-wait check: {:?}",
        output.error
    );
    assert_eq!(output.details, Some(json!({"command": "sleep 60"})));
    assert!(output.process.is_none());
    let pid = detached_pid(&jobs);
    let [JobRecord::Started(started)] = output.jobs.as_slice() else {
        panic!("detached launch records exactly one job: {:?}", output.jobs);
    };
    assert_eq!(started.kind, Some(JobKind::Detached));
    assert_eq!(started.pgid, Some(pid));
    assert!(started.start_time.is_some());
    assert!(text(&output).contains(&format!("Job {}", started.job_id.0)));
    stand_down_group(pid, fakes::Watchdog::group(pid), &jobs);
}

#[test]
fn a_live_background_job_target_is_an_unreviewed_kill() {
    let dir = fakes::TempDir::new("fiber-shell-kill-own-job");
    let jobs = FakeJobs::new(dir.path());
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new()).with_jobs(jobs.clone());
    let mut arguments = args("exec sleep 60");
    arguments.insert("run_in_background".into(), json!(true));
    let output = shell.run(&arguments, &CancelToken::new(), &Recorder::default());
    assert!(
        output.error.is_none(),
        "background start: {:?}",
        output.error
    );
    let started = jobs.started().pop().expect("background job recorded");
    assert_eq!(started.kind, Some(JobKind::Job));
    assert!(
        started.start_time.is_some(),
        "the process identity is recorded"
    );
    let pid = started.pgid.expect("the job leader is recorded");
    let watchdog = fakes::Watchdog::group(pid);

    let declared = effects(&shell, &format!("kill {pid}"));
    assert!(
        declared.declared.effects.is_empty(),
        "a confirmed session job needs no review: {declared:?}"
    );
    let foreign = std::process::id();
    assert_eq!(
        effects(&shell, &format!("kill {foreign}")).declared.effects,
        vec![Effect::Executes]
    );
    assert_eq!(
        effects(&shell, &format!("kill {pid} {foreign}"))
            .declared
            .effects,
        vec![Effect::Executes]
    );
    assert!(jobs.stop(&started.job_id));
    let completed = jobs
        .ended(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))
        .expect("the cleanup stop ends the background job");
    assert_eq!(completed.status, Outcome::Cancelled);
    assert!(fakes::group_empties(
        pid,
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
    ));
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn dead_foreign_kill_stays_on_the_reviewed_path() {
    let dir = fakes::TempDir::new("fiber-shell-kill-dead-reviewed");
    let jobs = FakeJobs::new(dir.path());
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new()).with_jobs(jobs);
    let dead = 2_000_000_000_u32;
    let command = format!("kill {dead}");
    let arguments = args(&command);
    let prepared = shell.effects(&arguments).expect("kill effects");
    assert_eq!(prepared.declared.effects, vec![Effect::Executes]);
    assert!(!prepared.always_reviewed);

    let output = shell.run_with_effects(
        &arguments,
        &prepared,
        &CancelToken::new(),
        &Recorder::default(),
        &TestNoAsk,
    );
    assert_eq!(
        code(&output),
        Some(ErrorCode::NonzeroExit),
        "the reviewed shell command reports the ordinary kill failure: {output:?}"
    );
    assert_eq!(
        output
            .process
            .as_ref()
            .and_then(|process| process.exit_code),
        Some(1),
        "the dead pid makes kill fail without signalling anything"
    );
}

#[test]
fn an_exited_detached_target_stays_reviewed() {
    let dir = fakes::TempDir::new("fiber-shell-kill-exited-detached");
    let jobs = FakeJobs::new(dir.path());
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new())
        .with_jobs(jobs.clone())
        .with_detached(dir.path().join("detached"));
    let output = shell.run(
        &detached_arguments("exec sleep 60"),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(
        output.error.is_none(),
        "detached launch: {:?}",
        output.error
    );
    let pid = detached_pid(&jobs);
    let watchdog = fakes::Watchdog::group(pid);
    assert!(fakes::kill_group(pid, "KILL").unwrap());
    assert!(fakes::group_empties(
        pid,
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
    ));
    assert_eq!(
        effects(&shell, &format!("kill {pid}")).declared.effects,
        vec![Effect::Executes],
        "a dead identity is not an own-process fast path"
    );
    assert!(
        jobs.ended(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))
            .is_some()
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_live_group_with_an_unreadable_detached_leader_stays_reviewed() {
    let dir = fakes::TempDir::new("fiber-shell-kill-unreadable-leader");
    let jobs = FakeJobs::new(dir.path());
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new())
        .with_jobs(jobs.clone())
        .with_detached(dir.path().join("detached"));
    let output = shell.run(
        &detached_arguments("trap '' HUP; sleep 60 & exit 0"),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(
        output.error.is_none(),
        "detached launch: {:?}",
        output.error
    );
    let pid = detached_pid(&jobs);
    let watchdog = fakes::Watchdog::group(pid);
    fakes::wait_until(
        "the detached leader to exit",
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || !fakes::pid_alive(pid),
    );
    assert!(
        fakes::group_alive(pid),
        "the descendant keeps the group alive"
    );
    let declared = effects(
        &shell,
        &super::kill::group_kill_command("", &pid.to_string()),
    );
    assert_eq!(
        declared.declared.effects,
        vec![Effect::Executes],
        "an unreadable leader cannot prove a group signal safe"
    );

    assert!(fakes::kill_group(pid, "KILL").unwrap());
    assert!(fakes::group_empties(
        pid,
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
    ));
    assert!(
        jobs.ended(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))
            .is_some()
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_changed_leader_start_time_stays_reviewed() {
    let dir = fakes::TempDir::new("fiber-shell-kill-start-time-mismatch");
    let mut command = Command::new("sh");
    command.args(["-c", "exec sleep 60"]).process_group(0);
    let mut child = command.spawn().unwrap();
    let pid = child.id();
    let watchdog = fakes::Watchdog::group(pid);
    let start_time = support::group::start_time(pid).expect("the live child has an identity");
    let jobs = FakeJobs::new(dir.path());
    let opened = jobs
        .open(Opening {
            tool: "shell".to_owned(),
            description: "sleep 60".to_owned(),
            stop: Stop(Box::new(|| {})),
            input: None,
            lines: false,
            identity: Some(JobIdentity {
                pgid: pid,
                start_time: start_time.wrapping_add(1),
            }),
            detached: None,
        })
        .unwrap();
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new()).with_jobs(jobs.clone());
    let declared = effects(&shell, &format!("kill {pid}"));
    assert_eq!(declared.declared.effects, vec![Effect::Executes]);

    assert!(fakes::kill_group(pid, "KILL").unwrap());
    let _status = fakes::within(
        "the mismatched-identity child to exit",
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || child.wait(),
    )
    .unwrap();
    drop(opened);
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_detached_call_with_the_sandbox_on_runs_unconfined() {
    let dir = fakes::TempDir::new("fiber-shell-detached-sandbox");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let (_home, sandbox) = sandbox_handle_for_test();
    let jobs = FakeJobs::new(dir.path());
    let shell = Shell::new(workspace.clone(), FakeClock::new())
        .with_jobs(jobs.clone())
        .with_sandbox(sandbox)
        .with_detached(dir.path().join("detached"));
    // No workdir: the call runs in the shell's workspace.
    let ready = fakes::children::Ready::new(dir.path());
    let command = format!(
        "echo launched; echo $$ > {}; exec sleep 60",
        ready.path().display()
    );
    let arguments = detached_arguments(&command);
    let output = shell.run(&arguments, &CancelToken::new(), &Recorder::default());
    assert!(
        output.error.is_none(),
        "the call launches unconfined: {:?}",
        output.error
    );
    let receipt = text(&output);
    assert!(receipt.starts_with("Started detached. Job j_"), "{receipt}");
    assert!(receipt.contains("Stop it with `jobs stop j_"), "{receipt}");
    assert_eq!(output.details, Some(json!({"command": command})));
    assert!(output.process.is_none());
    assert!(output.protected_paths.is_none());
    assert!(
        output
            .details
            .as_ref()
            .unwrap()
            .get("protected_paths")
            .is_none(),
        "an unconfined call takes no protected-path transaction"
    );
    let pid = detached_pid(&jobs);
    // The log write precedes the ready line in program order, so reading
    // the ready line first makes the log read exact.
    assert_eq!(
        ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        vec![pid]
    );
    let logs: Vec<_> = std::fs::read_dir(dir.path().join("detached"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(logs.len(), 1, "one call writes one log");
    assert_eq!(std::fs::read_to_string(&logs[0]).unwrap(), "launched\n");
    stand_down_group(pid, fakes::Watchdog::group(pid), &jobs);
}

#[test]
fn red_kill_own_detached_pid_declares_no_effect() {
    let dir = fakes::TempDir::new("fiber-shell-red-kill-own");
    let jobs = FakeJobs::new(dir.path());
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new())
        .with_jobs(jobs.clone())
        .with_detached(dir.path().join("detached"));
    let output = shell.run(
        &detached_arguments("sleep 60"),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(
        output.error.is_none(),
        "detached launch: {:?}",
        output.error
    );
    let pid = detached_pid(&jobs);
    let declared = effects(&shell, &format!("kill {pid}"));
    assert!(
        declared.declared.effects.is_empty(),
        "own detached process should need no review: {declared:?}"
    );
    stand_down_group(pid, fakes::Watchdog::group(pid), &jobs);
}

#[test]
fn red_kill_foreign_pid_declares_executes() {
    let dir = fakes::TempDir::new("fiber-shell-red-kill-foreign");
    let jobs = FakeJobs::new(dir.path());
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new())
        .with_jobs(jobs.clone())
        .with_detached(dir.path().join("detached"));
    let output = shell.run(
        &detached_arguments("sleep 60"),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(
        output.error.is_none(),
        "detached launch: {:?}",
        output.error
    );
    let pid = detached_pid(&jobs);
    let declared = effects(&shell, &format!("kill {}", std::process::id()));
    assert_eq!(declared.declared.effects, vec![Effect::Executes]);
    stand_down_group(pid, fakes::Watchdog::group(pid), &jobs);
}

#[test]
fn red_kill_mixed_own_and_foreign_pids_declares_executes() {
    let dir = fakes::TempDir::new("fiber-shell-red-kill-mixed");
    let jobs = FakeJobs::new(dir.path());
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new())
        .with_jobs(jobs.clone())
        .with_detached(dir.path().join("detached"));
    let output = shell.run(
        &detached_arguments("sleep 60"),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(
        output.error.is_none(),
        "detached launch: {:?}",
        output.error
    );
    let pid = detached_pid(&jobs);
    let declared = effects(&shell, &format!("kill {pid} {}", std::process::id()));
    assert_eq!(declared.declared.effects, vec![Effect::Executes]);
    stand_down_group(pid, fakes::Watchdog::group(pid), &jobs);
}

fn listed_files(root: &Path) -> Vec<(std::path::PathBuf, u64)> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(relative) = path.strip_prefix(root) {
                files.push((
                    relative.to_path_buf(),
                    entry.metadata().map(|meta| meta.len()).unwrap_or(0),
                ));
            }
        }
    }
    files.sort();
    files
}

#[test]
fn a_detached_call_takes_no_protected_path_transaction() {
    let dir = fakes::TempDir::new("fiber-shell-detached-unprotected");
    let workspace = dir.path().join("workspace");
    let fiber_home = dir.path().join("fiber-home");
    std::fs::create_dir_all(&workspace).unwrap();
    let (protection, _) = super::sandbox::protected::ProtectedPaths::open(
        &fiber_home,
        &workspace,
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .unwrap();
    let sandbox = std::sync::Arc::new(std::sync::Mutex::new(super::sandbox::Settings {
        enabled: true,
        allow_write: Vec::new(),
        deny_read: Vec::new(),
        fiber_home: fiber_home.clone(),
    }));
    let jobs = FakeJobs::new(dir.path());
    let shell = Shell::new(workspace.clone(), FakeClock::new())
        .with_jobs(jobs.clone())
        .with_sandbox(sandbox)
        .with_detached(dir.path().join("detached"))
        .with_protection(protection);
    let before = listed_files(&fiber_home);
    // No workdir: the call runs in the shell's workspace.
    let command = "echo ran; exec sleep 60".to_owned();
    let arguments = detached_arguments(&command);
    let output = shell.run(&arguments, &CancelToken::new(), &Recorder::default());
    assert!(output.error.is_none(), "the call runs: {:?}", output.error);
    assert!(output.protected_paths.is_none());
    assert!(
        output
            .details
            .as_ref()
            .unwrap()
            .get("protected_paths")
            .is_none(),
        "no confined transaction ran, so no report lands in the details"
    );
    assert_eq!(
        listed_files(&fiber_home),
        before,
        "the protection handle's state is unchanged"
    );
    let pid = detached_pid(&jobs);
    stand_down_group(pid, fakes::Watchdog::group(pid), &jobs);
}

#[test]
fn failed_detached_admission_kills_the_unregistered_group() {
    let dir = fakes::TempDir::new("fiber-shell-detached-admission-failure");
    let ready = fakes::children::Ready::new(dir.path());
    let ready_path = ready.path().to_path_buf();
    let (pid_tx, pid_rx) = std::sync::mpsc::channel();
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new())
        .with_jobs(std::sync::Arc::new(RefusingJobs {
            ready: std::sync::Mutex::new(ready),
            pid_tx,
        }))
        .with_detached(dir.path().join("detached"));
    let command = format!("echo $$ > '{}'; exec sleep 60", ready_path.display());
    let output = shell.run(
        &detached_arguments(&command),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert_eq!(code(&output), Some(ErrorCode::ToolError));
    assert!(
        output.jobs.is_empty(),
        "failed admission has no job receipt"
    );
    let pgid = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&pid_rx)
        .expect("the failed admission observed the child pid");
    let watchdog = fakes::Watchdog::group(pgid);
    let stopped = fakes::group_empties(pgid, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    if !stopped {
        fakes::kill_group(pgid, "KILL").unwrap();
        assert!(fakes::group_empties(
            pgid,
            fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        ));
    }
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    assert!(stopped, "the rejected detached group was killed");
}

#[test]
fn detached_supervisor_spawn_failure_kills_and_reports_once_without_receipt() {
    let dir = fakes::TempDir::new("fiber-shell-detach-spawner-failure");
    let jobs = FakeJobs::new(dir.path());
    let spawner: super::detached::Spawner = std::sync::Arc::new(|_task| {
        Err(std::io::Error::other("detached supervisor thread refused"))
    });
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new())
        .with_jobs(jobs.clone())
        .with_detached(dir.path().join("detached"))
        .with_detached_spawner(spawner);
    let output = shell.run(
        &detached_arguments("exec sleep 60"),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(
        output.error.is_some(),
        "a missing supervisor is not a receipt"
    );
    assert!(
        output.jobs.is_empty(),
        "the failed start writes no receipt row"
    );
    assert!(!text(&output).contains("Started detached."));
    let pid = detached_pid(&jobs);
    let watchdog = fakes::Watchdog::group(pid);
    assert!(
        fakes::group_empties(pid, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "the launch fallback kills the unowned group"
    );
    let completed = jobs
        .ended(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))
        .expect("the registry End reports the failed launch");
    assert_eq!(completed.status, Outcome::Failed);
    assert_eq!(jobs.end_count(), 1, "the failed launch reports one End");
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn the_shell_schema_names_detach_last() {
    let tool = shell();
    assert_eq!(
        tool.definition().input_schema["required"]
            .as_array()
            .unwrap()
            .last()
            .unwrap(),
        "detach"
    );
    assert_eq!(
        tool.definition().input_schema["properties"]["detach"]["type"],
        json!(["boolean", "null"])
    );
    assert_eq!(
        tool.definition().input_schema["properties"]["detach"]["description"],
        json!(
            "Start the command in its own session, outside the OS sandbox, and record it as a detached session job. \
             Return its job id and output-log path; stop it with `jobs stop`. Session shutdown does not stop it. It is always reviewed. It takes no `timeout_ms` and cannot be combined with \
             `run_in_background`, `tty` or `monitor`."
        )
    );
    assert!(
        tool.definition()
            .description
            .contains("A call with `detach` set starts a command that outlives the session."),
        "the tool description names the outliving command"
    );
}

const GUARD_HEAD: &str = "Guard override in this call: ";
const GUARD_TAIL: &str = ". This turns off the package manager's protection of the system Python. \
Asking for the task does not ask for it: block this call unless a person message, or a reply \
the person agreed to, names this override, by flag, by variable or plainly in words.";
const GUARD_FLAG: &str = "it passes `--break-system-packages`";
const GUARD_PIP: &str =
    "it sets `PIP_BREAK_SYSTEM_PACKAGES`, the variable form of `--break-system-packages`";
const GUARD_UV: &str =
    "it sets `UV_BREAK_SYSTEM_PACKAGES`, the variable form of `--break-system-packages`";

/// The guard line alone, without the read-only line.
fn guard_line(command: &str) -> Option<String> {
    let dir = fakes::TempDir::new("fiber-shell-guard-note");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    noted(&shell, command)?
        .lines()
        .find(|line| line.starts_with(GUARD_HEAD))
        .map(str::to_owned)
}

fn guard_says(what: &[&str]) -> Option<String> {
    Some(format!("{GUARD_HEAD}{}{GUARD_TAIL}", what.join("; ")))
}

#[test]
fn review_note_marks_sudo_assignments_and_bash_literal_overrides() {
    let cases = [
        (
            "sudo PIP_BREAK_SYSTEM_PACKAGES=1 pip install pytest",
            GUARD_PIP,
        ),
        ("pip install $'--break-system-packages' pytest", GUARD_FLAG),
        (
            "pip install \"--break-system-\\\npackages\" pytest",
            GUARD_FLAG,
        ),
    ];
    let failures: Vec<_> = cases
        .into_iter()
        .filter_map(|(command, what)| {
            let actual = guard_line(command);
            let expected = guard_says(&[what]);
            (actual != expected)
                .then(|| format!("{command:?}: got {actual:?}, expected {expected:?}"))
        })
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn review_note_marks_the_guard_override() {
    for command in [
        "pip install --break-system-packages x",
        "/usr/bin/pip3 install x --break-system-packages",
        "pip3.12 install x --break-system-packages",
        "python3 -m pip install --user --break-system-packages pytest",
        "python -I -mpip install --break-system-packages x",
        "python3.12 -W ignore -m pip install --break-system-packages x",
        "uv pip install --break-system-packages x",
        "uv --quiet pip install --break-system-packages x",
        "uv --directory /tmp pip install --break-system-packages pytest",
        "uv --project /tmp pip install --break-system-packages x",
        "uv --color never --cache-dir=/tmp/c pip install --break-system-packages x",
        "sudo -u root pip install --break-system-packages x",
        "sudo -Eu root A=b pip install --break-system-packages x",
        "sudo --user=root -- pip install --break-system-packages x",
        "xargs -n 1 pip install --break-system-packages",
        "nice -n 5 timeout -s KILL 60 pip install --break-system-packages x",
        "exec -a name pip install --break-system-packages x",
        "sudo pip install --break-system-packages x",
        "timeout 60 nice pip install --break-system-packages x",
        "env -u HOME pip install --break-system-packages x",
        "pip install \"--break-system-packages\" x",
        "pip install '--break-system'-packages x",
        "pip install x \\\n  --break-system-packages",
        "cd /tmp\npip install --break-system-packages x",
        "(cd /tmp && pip install --break-system-packages x)",
        "for p in a b; do pip install --break-system-packages $p; done",
        "echo $(pip install --break-system-packages x)",
        "pip install x 2>&1 --break-system-packages",
        "cd /tmp && pip install x >log --break-system-packages",
        "sudo -E pip install --break-system-packages x",
        "env -v pip install --break-system-packages x",
        r"pip install --break\-system-packages x",
        r"pip install $'\x2d\x2dbreak-system-packages' x",
    ] {
        assert_eq!(guard_line(command), guard_says(&[GUARD_FLAG]), "{command}");
    }
}

#[test]
fn review_note_ignores_the_flag_outside_pip() {
    for command in [
        "git commit -m '--break-system-packages'",
        "echo --break-system-packages",
        "git commit -m \"allow --break-system-packages\"",
        "python3 tool.py -m pip --break-system-packages",
        "uv run tool --break-system-packages",
        "sudo echo --break-system-packages",
        "echo pip install --break-system-packages",
        "sudo echo pip install --break-system-packages",
        "sudo -u pip echo --break-system-packages",
        "timeout 5 echo pip install --break-system-packages",
        "xargs echo pip install --break-system-packages",
        "env A=b printf pip --break-system-packages",
        "command -v pip install --break-system-packages",
        "uv --directory pip run tool --break-system-packages",
        "pip install --break-system-packages-not x",
        "pip install x && echo hi >log --break-system-packages",
        "pip install \"--break'-system-packages\" x",
        r"pip install '--break\-system-packages' x",
        r#"pip install "--break-system-\packages" x"#,
        r"pip install $'--break-system-packages\\' x",
        "pip3.x install --break-system-packages x",
    ] {
        assert_eq!(guard_line(command), None, "{command}");
    }
}

#[test]
fn review_note_names_the_guard_variable() {
    for (name, what) in [
        ("PIP_BREAK_SYSTEM_PACKAGES", GUARD_PIP),
        ("UV_BREAK_SYSTEM_PACKAGES", GUARD_UV),
    ] {
        for command in [
            format!("{name}=1 pip install x"),
            format!("export {name}=true; pip install x"),
            format!("{name}='yes'\npip install x"),
            format!("env {name}=1 pip install x"),
            format!("sudo env -u HOME A=b {name}=1 pip install x"),
            format!("export {name}=1 \""),
            format!("{name}=1 pip install x \""),
            format!("env {name}=1 pip install x \""),
        ] {
            assert_eq!(guard_line(&command), guard_says(&[what]), "{command}");
        }
        for command in [
            format!("{name}=0 pip install x"),
            format!("{name}= pip install x"),
            format!("{name}=False pip install x"),
            format!("{name}=no pip install x"),
            format!("{name}=off pip install x"),
            format!("echo {name}=1"),
            format!("env echo {name}=1"),
            format!("echo {name}=1 \""),
        ] {
            assert_eq!(guard_line(&command), None, "{command}");
        }
    }
    assert_eq!(
        guard_line(
            "UV_BREAK_SYSTEM_PACKAGES=1 PIP_BREAK_SYSTEM_PACKAGES=1 \
             pip install --break-system-packages x"
        ),
        guard_says(&[GUARD_FLAG, GUARD_PIP, GUARD_UV])
    );
}

#[test]
fn review_note_marks_the_override_in_a_malformed_command() {
    assert_eq!(
        guard_line("pip install --break-system-packages x \""),
        guard_says(&[GUARD_FLAG])
    );
    assert_eq!(
        guard_line("true && '/usr/bin/pip' install '--break-system-packages' x \""),
        guard_says(&[GUARD_FLAG])
    );
    assert_eq!(guard_line("echo --break-system-packages \""), None);
}

#[test]
fn review_note_marks_the_override_in_an_over_limit_command() {
    let limit = 10_000;
    let padded =
        |start: &str, length: usize| format!("{start}{}", " ".repeat(length - start.len()));
    assert_eq!(
        guard_line(&padded("pip install --break-system-packages x", limit + 1)),
        guard_says(&[GUARD_FLAG])
    );
    // Only the parsed tree looks inside a substitution.
    let substitution = "echo $(pip install --break-system-packages x)";
    assert_eq!(
        guard_line(&padded(substitution, limit)),
        guard_says(&[GUARD_FLAG])
    );
    assert_eq!(guard_line(&padded(substitution, limit + 1)), None);
    let quoted = "echo 'a; pip install --break-system-packages x'";
    assert_eq!(guard_line(&padded(quoted, limit)), None);
    assert_eq!(guard_line(&padded(quoted, limit + 1)), None);
    for unmarked in [
        "echo \"a && pip install --break-system-packages x\"",
        "echo ok # ; pip install --break-system-packages x",
        "cat <<EOF\npip install --break-system-packages x\nEOF\ntrue",
        "cat <<-'EOF'\n\tpip install --break-system-packages x\n\tEOF\ntrue",
        r"pip install '--break\-system-packages' x",
        r#"pip install "a\" --break-system-packages""#,
        // Bash keeps the backslash before `p`, so the word is not the flag.
        r#"pip install "--break-system-\packages" x"#,
    ] {
        assert_eq!(guard_line(&padded(unmarked, limit + 1)), None, "{unmarked}");
    }
    for marked in [
        "# don't\npip install --break-system-packages x # won't",
        "cat <<EOF > f\nit's\nEOF\npip install --break-system-packages x; echo 'ok'",
        "echo $'it\\'s'; pip install --break-system-packages x",
        "cat <<< 'a'; pip install --break-system-packages x",
        "echo $((1<<2))\npip install --break-system-packages x",
        "pip install \\\n --break-system-packages x",
        "pip install x#y --break-system-packages",
        r"pip install \--break-system-packages x",
        "cat < in.txt\npip install --break-system-packages x\nin.txt\ntrue",
        r#""pip3" install --break-system-packages x"#,
        r"pip install $'\x2d\x2dbreak-system-packages' x",
        "pip install \"--break-system-\\\npackages\" x",
    ] {
        assert_eq!(
            guard_line(&padded(marked, limit + 1)),
            guard_says(&[GUARD_FLAG]),
            "{marked}"
        );
    }
}

#[test]
fn review_note_keeps_both_lines() {
    let dir = fakes::TempDir::new("fiber-shell-guard-note-both");
    let shell = Shell::new(dir.path().to_path_buf(), FakeClock::new());
    assert_eq!(
        noted(&shell, "ls && pip install --break-system-packages x"),
        Some(format!(
            "Not shown read-only: `pip install --break-system-packages x`\n{}",
            guard_says(&[GUARD_FLAG]).unwrap()
        ))
    );
}

#[test]
fn review_note_marks_the_flag_spelled_with_octal_and_unicode_escapes() {
    for command in [
        r"pip install $'\055\055\142\162\145\141\153\055\163\171\163\164\145\155\055\160\141\143\153\141\147\145\163' x",
        r"pip install $'\u002d\u002dbreak-system-packages' x",
        r"pip install $'\U0000002d\U0000002dbreak-system-packages' x",
    ] {
        assert_eq!(guard_line(command), guard_says(&[GUARD_FLAG]), "{command}");
    }
}

#[test]
fn review_note_marks_an_escape_that_is_a_wrapper_option() {
    // Each escape decodes to a letter or a byte that the wrapper's option
    // table reads, so deleting its arm would swallow the next word.
    for command in [
        r"sudo -$'\t' pip install --break-system-packages x",
        r"sudo -$'\r' pip install --break-system-packages x",
        r"nice -$'\n' pip install --break-system-packages x",
        r"exec -$'\a' pip install --break-system-packages x",
        r"xargs -$'\E' pip install --break-system-packages x",
        r"command -$'\v' pip install --break-system-packages x",
    ] {
        assert_eq!(guard_line(command), guard_says(&[GUARD_FLAG]), "{command}");
    }
}

#[test]
fn review_note_keeps_a_dollar_no_ansi_c_quote_opens() {
    for command in [
        r#"pip install "--break-system-packages$" x"#,
        "pip install '--break-system-packages$' x",
        "pip install --break-system-$packages x",
    ] {
        assert_eq!(guard_line(command), None, "{command}");
    }
}

#[test]
fn review_note_follows_ansi_c_quotes_in_a_malformed_command() {
    // The unclosed quote makes the command unparsed, so the text scan reads
    // it: the `\'` inside `$'...'` must not close the quote early.
    assert_eq!(
        guard_line(r#"pip install $'a\'' '--break-system-packages' ""#),
        guard_says(&[GUARD_FLAG])
    );
}

#[test]
fn remove_quotes_decodes_each_ansi_c_escape() {
    for (raw, cooked) in [
        (r"$'\a'", "\u{7}"),
        (r"$'\b'", "\u{8}"),
        (r"$'\e'", "\u{1b}"),
        (r"$'\E'", "\u{1b}"),
        (r"$'\f'", "\u{c}"),
        (r"$'\n'", "\n"),
        (r"$'\r'", "\r"),
        (r"$'\t'", "\t"),
        (r"$'\v'", "\u{b}"),
        (r"$'\\'", "\\"),
        (r"$'\''", "'"),
        (r#"$'\"'"#, "\""),
        (r"$'\?'", "?"),
        (r"$'\0'", "\u{0}"),
        (r"$'\101'", "A"),
        (r"$'\u0041'", "A"),
        (r"$'\U00000041'", "A"),
        (r"$'\q'", r"\q"),
    ] {
        assert_eq!(super::guard::remove_quotes(raw), cooked, "{raw}");
    }
}
