//! The driver shell `builtin` returns runs a command.

use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use contract::clock::{Clock, Wake};
use contract::emit::Emit;
use contract::events::{Event, JobCompleted, JobKind, JobStarted, Outcome};
use contract::jobs::Jobs as _;
use contract::tool::Cancel;
use fakes::Deadline;
use fakes::NoSkills;

struct Never;

impl Cancel for Never {
    fn is_cancelled(&self) -> bool {
        false
    }

    fn subscribe(&self, _waker: Weak<dyn Wake>) {}
}

struct Quiet;

impl Emit for Quiet {
    fn emit(&self, _event: &Event) {}
}

fn event_line(session: &str, seq: u64, event: &Event) -> contract::Envelope {
    contract::Envelope {
        kind: contract::events::EventKind::from_name(event.kind()),
        session_id: contract::SessionId(session.to_owned()),
        ts: seq,
        schema_version: contract::SCHEMA_VERSION,
        turn_id: None,
        action_id: None,
        seq: Some(contract::Seq(seq)),
        payload: event.payload().unwrap(),
    }
}

fn live_group() -> (Child, u32, u64, fakes::Watchdog) {
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg("exec sleep 60")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let child = command.spawn().unwrap();
    let pgid = child.id();
    let watchdog = fakes::Watchdog::group(pgid);
    let deadline = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    fakes::wait_until("detached test group is alive", deadline, move || {
        fakes::group_alive(pgid)
    });
    let start_time = support::group::start_time(pgid).expect("group leader identity");
    (child, pgid, start_time, watchdog)
}

fn started_detached(
    id: &str,
    path: &std::path::Path,
    pgid: Option<u32>,
    start_time: Option<u64>,
) -> Event {
    Event::JobStarted(JobStarted {
        job_id: contract::JobId(id.to_owned()),
        tool: Some("shell".to_owned()),
        extension: None,
        description: "detached test process".to_owned(),
        output_path: path.to_string_lossy().into_owned(),
        pgid,
        start_time,
        kind: Some(JobKind::Detached),
    })
}

fn completed_detached(id: &str) -> Event {
    Event::JobCompleted(JobCompleted {
        job_id: contract::JobId(id.to_owned()),
        status: Outcome::Failed,
        error: None,
        process: None,
        output_tail: None,
        notice: None,
        changed_by: None,
        protected_paths: None,
    })
}

/// The delegates the `builtin` calls declare tools for: no model
/// resolves, so `delegate_spawn` is declared but never runs one.
pub(super) fn delegates() -> crate::delegates::Delegates {
    let root = fakes::TempDir::new("fiber-builtin-delegate");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    crate::delegates::Delegates::new(
        root.path().join("fiber-stub"),
        root.path().join("home"),
        contract::SessionId("s_test".into()),
        root.path().to_path_buf(),
        root.path().join("sessions"),
        jobs,
        clock,
        jobs::Resolve {
            lookup: Arc::new(|_| Err(String::new())),
            catalogue: Arc::from(""),
            roles: Arc::from("Roles: none"),
            closest: Arc::new(|_| Vec::new()),
            credential: Arc::new(|_| Ok(None)),
        },
        Arc::new(std::sync::Mutex::new(tools::SandboxSettings {
            enabled: false,
            allow_write: Vec::new(),
            deny_read: Vec::new(),
            fiber_home: std::path::PathBuf::new(),
        })),
        Vec::new(),
    )
}

pub(super) fn skills() -> Arc<dyn contract::skills::Skills> {
    Arc::new(NoSkills)
}
/// How long a test waits for one builtin tool call, in real time.
///
/// Each wrapped call starts a child (bash for the driver shell; the image
/// child for `read`), and a fresh exec can stall for seconds on macOS
/// (`docs/testing.md`, "Waits and timeouts"). One call per test = 10 s,
/// within half of nextest's 120 s kill. A passing run never waits on it;
/// it only bounds a hang.
const CALL_WITHIN: Duration = Duration::from_secs(10);
const LOG_ADMISSION_FAILURE_IDS: [&str; 6] = [
    "j_missing_file",
    "j_directory",
    "j_nested",
    "j_outside",
    "j_symlink",
    "j_fifo",
];

/// Runs one builtin tool call on its own thread and returns its output.
/// Calling code that blocks is a wait too (`docs/testing.md`, "Waits and
/// timeouts"): on expiry the test fails naming the call.
fn ran(
    tool: Arc<dyn contract::tool::Tool>,
    arguments: serde_json::Map<String, serde_json::Value>,
) -> contract::tool::Output {
    let name = tool.definition().name;
    fakes::within(
        &format!("the {name} call"),
        Deadline::after(CALL_WITHIN),
        move || tool.run(&arguments, &Never, &Quiet),
    )
}

#[test]
fn builtin_restores_only_outstanding_live_detached_rows_before_returning_tools() {
    let root = fakes::TempDir::new("fiber-builtin-detached-restore");
    let home = root.path().join("home");
    let detached = home.join("detached");
    std::fs::create_dir_all(&detached).unwrap();
    let session = log::SessionDir::new(
        &log::sessions_dir(&home, root.path()),
        &contract::SessionId("s_test".into()),
    );
    std::fs::create_dir_all(session.path()).unwrap();
    let valid_path = detached.join("d_valid.log");
    let contradicted_path = detached.join("d_contradicted.log");
    let ended_path = detached.join("d_ended.log");
    let unreadable_path = detached.join("d_unreadable.log");
    std::fs::write(&valid_path, b"kept\n").unwrap();
    std::fs::write(&contradicted_path, b"").unwrap();
    std::fs::write(&ended_path, b"").unwrap();
    std::fs::write(&unreadable_path, b"").unwrap();
    let (mut valid_child, valid_pgid, valid_start, valid_watchdog) = live_group();
    let mut admission_groups: Vec<_> = (0..LOG_ADMISSION_FAILURE_IDS.len())
        .map(|_| live_group())
        .collect();
    let (mut contradicted_child, contradicted_pgid, contradicted_start, contradicted_watchdog) =
        live_group();
    let (mut ended_child, ended_pgid, ended_start, ended_watchdog) = live_group();
    let (mut unreadable_child, unreadable_pgid, _, unreadable_watchdog) = live_group();
    let (mut dead_child, dead_pgid, dead_start, dead_watchdog) = live_group();
    let (mut no_row_child, no_row_pgid, _, no_row_watchdog) = live_group();
    assert!(fakes::kill_group(dead_pgid, "KILL").unwrap());
    let _status = dead_child.wait().expect("reap dead process");
    assert!(fakes::group_empties(
        dead_pgid,
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
    ));
    dead_watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    let missing_path = detached.join("d_missing.log");
    let directory_path = detached.join("d_directory.log");
    std::fs::create_dir(&directory_path).unwrap();
    let nested_root = detached.join("nested");
    std::fs::create_dir(&nested_root).unwrap();
    let nested_path = nested_root.join("d_nested.log");
    std::fs::write(&nested_path, b"nested").unwrap();
    let outside_path = home.join("outside.log");
    std::fs::write(&outside_path, b"outside").unwrap();
    let symlink_path = detached.join("d_symlink.log");
    std::os::unix::fs::symlink(&outside_path, &symlink_path).unwrap();
    let fifo_path = detached.join("d_fifo.log");
    #[cfg(unix)]
    fakes::fifo(&fifo_path);
    let rows = [
        event_line(
            "s_test",
            1,
            &started_detached("j_valid", &missing_path, None, None),
        ),
        event_line(
            "s_test",
            2,
            &started_detached("j_valid", &valid_path, Some(valid_pgid), Some(valid_start)),
        ),
        event_line(
            "s_test",
            3,
            &started_detached(
                "j_contradicted",
                &contradicted_path,
                Some(contradicted_pgid),
                Some(contradicted_start.wrapping_add(1)),
            ),
        ),
        event_line(
            "s_test",
            4,
            &Event::JobStarted(JobStarted {
                job_id: contract::JobId("j_ordinary".into()),
                tool: Some("shell".into()),
                extension: None,
                description: "ordinary".into(),
                output_path: valid_path.to_string_lossy().into_owned(),
                pgid: Some(valid_pgid),
                start_time: Some(valid_start),
                kind: Some(JobKind::Job),
            }),
        ),
        event_line(
            "s_test",
            5,
            &started_detached("j_no_pgid", &valid_path, None, Some(valid_start)),
        ),
        event_line(
            "s_test",
            6,
            &started_detached(
                "j_missing_file",
                &missing_path,
                Some(admission_groups[0].1),
                Some(admission_groups[0].2),
            ),
        ),
        event_line(
            "s_test",
            7,
            &started_detached(
                "j_completed",
                &ended_path,
                Some(ended_pgid),
                Some(ended_start),
            ),
        ),
        event_line("s_test", 8, &completed_detached("j_completed")),
        event_line(
            "s_test",
            9,
            &started_detached(
                "j_unreadable",
                &unreadable_path,
                Some(unreadable_pgid),
                None,
            ),
        ),
        event_line(
            "s_test",
            10,
            &started_detached("j_dead", &ended_path, Some(dead_pgid), Some(dead_start)),
        ),
        event_line(
            "s_test",
            11,
            &started_detached(
                "j_directory",
                &directory_path,
                Some(admission_groups[1].1),
                Some(admission_groups[1].2),
            ),
        ),
        event_line(
            "s_test",
            12,
            &started_detached(
                "j_nested",
                &nested_path,
                Some(admission_groups[2].1),
                Some(admission_groups[2].2),
            ),
        ),
        event_line(
            "s_test",
            13,
            &started_detached(
                "j_outside",
                &outside_path,
                Some(admission_groups[3].1),
                Some(admission_groups[3].2),
            ),
        ),
        event_line(
            "s_test",
            14,
            &started_detached(
                "j_symlink",
                &symlink_path,
                Some(admission_groups[4].1),
                Some(admission_groups[4].2),
            ),
        ),
        #[cfg(unix)]
        event_line(
            "s_test",
            15,
            &started_detached(
                "j_fifo",
                &fifo_path,
                Some(admission_groups[5].1),
                Some(admission_groups[5].2),
            ),
        ),
    ];
    let mut log_text = String::new();
    for row in rows {
        log_text.push_str(&serde_json::to_string(&row).unwrap());
        log_text.push('\n');
    }
    std::fs::write(session.path().join("events.jsonl"), log_text).unwrap();

    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let artifacts = root.path().join("artifacts");
    std::fs::create_dir(&artifacts).unwrap();
    let registry = jobs::Registry::new(
        artifacts,
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let (_tools, _infos, _driver, _forget, _images) = super::builtin(
        root.path().join("fiber-stub"),
        contract::SessionId("s_test".into()),
        &home,
        root.path(),
        &root.path().join("artifacts"),
        &clock,
        &registry,
        &Arc::new(tools::PathLocks::new()),
        None,
        &delegates(),
        skills(),
    )
    .unwrap();
    let jobs_tool = _tools
        .iter()
        .find(|(_, tool)| tool.definition().name == "jobs")
        .map(|(_, tool)| Arc::clone(tool))
        .expect("jobs tool is registered");
    let listed = ran(
        Arc::clone(&jobs_tool),
        serde_json::json!({"action":"list"})
            .as_object()
            .unwrap()
            .clone(),
    );
    let text = fakes::text_of(&listed);
    assert!(text.contains("j_valid"), "restore is synchronous: {text}");
    for admitted in LOG_ADMISSION_FAILURE_IDS {
        assert!(
            text.contains(admitted),
            "invalid log path dropped {admitted}: {text}"
        );
    }
    assert!(
        text.contains("j_unreadable"),
        "unknown identity remains listed for review: {text}"
    );
    for omitted in [
        "j_contradicted",
        "j_ordinary",
        "j_no_pgid",
        "j_completed",
        "j_dead",
        "no_row",
    ] {
        assert!(
            !text.contains(omitted),
            "{omitted} was not restored: {text}"
        );
    }
    let identities = registry.owned_identities();
    assert_eq!(identities.len(), 7, "every surviving path case is owned");
    let mut admission_groups = admission_groups
        .drain(..)
        .map(|(mut child, pgid, start_time, watchdog)| {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _sent = tx.send(child.wait());
            });
            (pgid, start_time, watchdog, rx)
        })
        .collect::<Vec<_>>();
    for id in LOG_ADMISSION_FAILURE_IDS {
        let args = serde_json::json!({"action":"stop", "job_id":id});
        let effects = jobs_tool.effects(args.as_object().unwrap()).unwrap();
        assert!(
            effects.declared.effects.is_empty(),
            "confirmed identity stop is direct for {id}"
        );
        let stopped = ran(Arc::clone(&jobs_tool), args.as_object().unwrap().clone());
        assert!(
            stopped.error.is_none(),
            "jobs stop failed for {id}: {}",
            fakes::text_of(&stopped)
        );
        let (pgid, _, watchdog, reaped) = admission_groups.remove(0);
        assert!(
            fakes::group_empties(pgid, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
            "jobs stop did not reach {id}'s process group"
        );
        let _status = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&reaped)
            .expect("reap stopped admission-failure process")
            .expect("wait admission-failure process");
        watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    }
    assert!(
        fakes::group_alive(valid_pgid),
        "restore never signals survivors"
    );
    assert!(
        fakes::group_alive(contradicted_pgid),
        "contradicted rows are dropped without signal"
    );
    assert!(
        fakes::group_alive(ended_pgid),
        "completed rows are dropped without signal"
    );
    assert!(
        fakes::group_alive(unreadable_pgid),
        "unreadable identity is retained without signalling"
    );
    assert!(
        fakes::group_alive(no_row_pgid),
        "a live process with no durable start row is not restored or signalled"
    );

    for pgid in [
        valid_pgid,
        contradicted_pgid,
        ended_pgid,
        unreadable_pgid,
        no_row_pgid,
    ] {
        assert!(fakes::kill_group(pgid, "KILL").unwrap());
    }
    let _valid_status = valid_child.wait().expect("reap valid process");
    let _contradicted_status = contradicted_child
        .wait()
        .expect("reap contradicted process");
    let _ended_status = ended_child.wait().expect("reap ended process");
    let _unreadable_status = unreadable_child.wait().expect("reap unreadable process");
    valid_watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    contradicted_watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    ended_watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    unreadable_watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    let _no_row_status = no_row_child.wait().expect("reap no-row process");
    no_row_watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn read_is_wired_to_the_image_child() {
    let root = fakes::TempDir::new("fiber-read-wired");
    std::fs::write(root.path().join("a.png"), b"\x89PNG\r\n\x1a\nrest").unwrap();
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    // A child that takes the image on stdin and prints the one line a stored
    // image has.
    let fiber = fakes::script(
        root.path(),
        "fiber-stub",
        "cat >/dev/null; printf '{\"file\":\"%s.png\",\"mime_type\":\"image/png\",\"width\":1,\"height\":1}\\n' \"$4\"",
    );
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let (tools, _infos, _driver, _forget, _images) = super::builtin(
        fiber,
        contract::SessionId("s_test".into()),
        &root.path().join("home"),
        root.path(),
        &root.path().join("artifacts"),
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        None,
        &delegates(),
        skills(),
    )
    .unwrap();
    let (_, read) = tools
        .iter()
        .find(|(_, tool)| tool.definition().name == "read")
        .expect("read is registered");
    let mut arguments = serde_json::Map::new();
    arguments.insert(
        "path".to_owned(),
        serde_json::Value::String("a.png".to_owned()),
    );
    let output = ran(Arc::clone(read), arguments);
    assert_eq!(output.error, None);
    assert!(
        matches!(
            output.content.get(1),
            Some(contract::shapes::ContentPart::Image { .. })
        ),
        "{:?}",
        output.content
    );
}

#[test]
fn the_forget_callback_clears_what_the_file_tools_have_seen() {
    let root = fakes::TempDir::new("fiber-forget");
    std::fs::write(root.path().join("a.txt"), "old\n").unwrap();
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let (tools, _infos, _driver, forget, _images) = super::builtin(
        root.path().join("fiber-stub"),
        contract::SessionId("s_test".into()),
        &root.path().join("home"),
        root.path(),
        &root.path().join("artifacts"),
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        None,
        &delegates(),
        skills(),
    )
    .unwrap();
    let tool = |name: &str| {
        tools
            .iter()
            .find(|(_, tool)| tool.definition().name == name)
            .map(|(_, tool)| Arc::clone(tool))
            .unwrap()
    };
    let arguments = |value: serde_json::Value| value.as_object().unwrap().clone();
    let read = arguments(serde_json::json!({"path": "a.txt"}));
    let write = arguments(serde_json::json!({"path": "a.txt", "content": "new\n"}));
    tool("read").run(&read, &Never, &Quiet);

    forget();

    // What was read is forgotten, so the write is stale.
    let output = tool("write").run(&write, &Never, &Quiet);
    assert_eq!(
        output.error.map(|error| error.code),
        Some(contract::ErrorCode::StaleFile)
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("a.txt")).unwrap(),
        "old\n"
    );
}

#[test]
fn without_the_forget_callback_the_same_write_goes_through() {
    let root = fakes::TempDir::new("fiber-no-forget");
    std::fs::write(root.path().join("a.txt"), "old\n").unwrap();
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let (tools, _infos, _driver, _forget, _images) = super::builtin(
        root.path().join("fiber-stub"),
        contract::SessionId("s_test".into()),
        &root.path().join("home"),
        root.path(),
        &root.path().join("artifacts"),
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        None,
        &delegates(),
        skills(),
    )
    .unwrap();
    let tool = |name: &str| {
        tools
            .iter()
            .find(|(_, tool)| tool.definition().name == name)
            .map(|(_, tool)| Arc::clone(tool))
            .unwrap()
    };
    let arguments = |value: serde_json::Value| value.as_object().unwrap().clone();
    tool("read").run(
        &arguments(serde_json::json!({"path": "a.txt"})),
        &Never,
        &Quiet,
    );

    let output = tool("write").run(
        &arguments(serde_json::json!({"path": "a.txt", "content": "new\n"})),
        &Never,
        &Quiet,
    );

    assert!(output.error.is_none(), "{:?}", output.error);
    assert_eq!(
        std::fs::read_to_string(root.path().join("a.txt")).unwrap(),
        "new\n"
    );
}

#[test]
fn builtin_registers_the_tools_in_name_order_then_jobs() {
    let root = fakes::TempDir::new("fiber-builtin-jobs");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let (tools, infos, _driver, _forget, _images) = super::builtin(
        root.path().join("fiber-stub"),
        contract::SessionId("s_test".into()),
        &root.path().join("home"),
        root.path(),
        &root.path().join("artifacts"),
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        None,
        &delegates(),
        skills(),
    )
    .unwrap();
    let names: Vec<String> = tools
        .iter()
        .map(|(who, tool)| {
            assert_eq!(who, "builtin");
            tool.definition().name
        })
        .collect();
    assert_eq!(
        names,
        [
            "ask_user",
            "compact",
            "delegate_message",
            "delegate_models",
            "delegate_spawn",
            "delegate_fork",
            "edit",
            "name_session",
            "read",
            "reviewer_notes_save",
            "session_list",
            "session_message",
            "session_search",
            "shell",
            "skill",
            "web_fetch",
            "write",
            "jobs"
        ]
    );
    let listed: Vec<&str> = infos.iter().map(|info| info.name.as_str()).collect();
    assert_eq!(
        listed,
        [
            "ask_user",
            "compact",
            "delegate_message",
            "delegate_models",
            "delegate_spawn",
            "delegate_fork",
            "edit",
            "name_session",
            "read",
            "reviewer_notes_save",
            "session_list",
            "session_message",
            "session_search",
            "shell",
            "skill",
            "web_fetch",
            "write",
            "jobs"
        ]
    );
}

/// `session_search` reads the session's own project under Fiber home: the
/// key of the workspace's identity, which outside a repository is the
/// workspace itself.
#[test]
fn session_search_declares_reads_on_the_workspace_project_in_fiber_home() {
    let root = fakes::TempDir::new("fiber-builtin-session-search");
    let home = root.path().join("home");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let (tools, _infos, _driver, _forget, _images) = super::builtin(
        root.path().join("fiber-stub"),
        contract::SessionId("s_test".into()),
        &home,
        root.path(),
        &root.path().join("artifacts"),
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        None,
        &delegates(),
        skills(),
    )
    .unwrap();
    let (_, search) = tools
        .iter()
        .find(|(_, tool)| tool.definition().name == "session_search")
        .expect("session_search is registered");
    let search = Arc::clone(search);
    let mut arguments = serde_json::Map::new();
    arguments.insert("text".to_owned(), serde_json::Value::from("x"));

    // The identity check runs git, a child process.
    let effects = fakes::within(
        "the session_search effects",
        Deadline::after(CALL_WITHIN),
        move || search.effects(&arguments),
    )
    .unwrap();

    let identity = root.path().canonicalize().unwrap();
    let mut own = home
        .join("projects")
        .join(log::project_key(&identity))
        .into_os_string();
    own.push("/");
    assert_eq!(effects.declared.effects, [contract::shapes::Effect::Reads]);
    assert_eq!(
        effects.declared.paths,
        Some(vec![own.to_string_lossy().into_owned()])
    );
}

/// `builtin` serves only `fiber ask`, a non-interactive run, so its
/// model shell allows a monitor 10 minutes at most.
#[test]
fn the_model_shell_is_non_interactive() {
    let root = fakes::TempDir::new("fiber-builtin-monitor");
    let marker = root.path().join("marker");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let (tools, _infos, _driver, _forget, _images) = super::builtin(
        root.path().join("fiber-stub"),
        contract::SessionId("s_test".into()),
        &root.path().join("home"),
        root.path(),
        &root.path().join("artifacts"),
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        None,
        &delegates(),
        skills(),
    )
    .unwrap();
    let shell = tools
        .iter()
        .map(|(_, tool)| tool)
        .find(|tool| tool.definition().name == "shell")
        .expect("a shell tool");
    let mut arguments = serde_json::Map::new();
    arguments.insert(
        "command".to_owned(),
        serde_json::Value::String(format!("touch {}", marker.display())),
    );
    arguments.insert("monitor".to_owned(), serde_json::Value::Bool(true));
    arguments.insert("timeout_ms".to_owned(), serde_json::json!(700_000));
    let output = shell.run(&arguments, &Never, &Quiet);
    let error = output.error.expect("a refusal");
    assert_eq!(error.code, contract::ErrorCode::InvalidArguments);
    assert!(error.message.contains("600000"), "{}", error.message);
    assert!(!marker.exists());
}

/// The model-facing shell schema has one limit argument: `timeout_ms`, with
/// no `deadline_ms`, and a closed shape.
#[test]
fn the_shell_schema_is_closed_and_excludes_deadline_ms() {
    let root = fakes::TempDir::new("fiber-builtin-shell-schema");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let (tools, _infos, _driver, _forget, _images) = super::builtin(
        root.path().join("fiber-stub"),
        contract::SessionId("s_test".into()),
        &root.path().join("home"),
        root.path(),
        &root.path().join("artifacts"),
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        None,
        &delegates(),
        skills(),
    )
    .unwrap();
    let shell = tools
        .iter()
        .map(|(_, tool)| tool)
        .find(|tool| tool.definition().name == "shell")
        .expect("a shell tool");
    let schema = shell.definition().input_schema;
    assert!(
        schema["properties"].get("deadline_ms").is_none(),
        "{schema}"
    );
    assert!(schema["properties"].get("timeout_ms").is_some(), "{schema}");
    assert_eq!(schema["additionalProperties"], serde_json::json!(false));
    assert!(schema["properties"].get("unconfined").is_some(), "{schema}");
    assert_eq!(
        schema["properties"]["unconfined"]["type"],
        serde_json::json!(["boolean", "null"]),
        "{schema}"
    );
    let required = schema["required"].as_array().expect("required names");
    assert!(required.iter().any(|name| name == "timeout_ms"), "{schema}");
    assert!(required.iter().any(|name| name == "unconfined"), "{schema}");
    assert!(
        !required.iter().any(|name| name == "deadline_ms"),
        "{schema}"
    );
}

/// The names and hosted types `builtin` registers for `web_search`.
fn registered_with(web_search: Option<&str>) -> (Vec<(String, Option<String>)>, Vec<String>) {
    let root = fakes::TempDir::new("fiber-hosted-search");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let web_search = super::web_search(&Default::default(), web_search, None).unwrap();
    let (tools, infos, _driver, _forget, _images) = super::builtin(
        root.path().join("fiber-stub"),
        contract::SessionId("s_test".into()),
        &root.path().join("home"),
        root.path(),
        &root.path().join("artifacts"),
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        web_search,
        &delegates(),
        skills(),
    )
    .unwrap();
    let definitions = tools
        .iter()
        .map(|(_, tool)| {
            let definition = tool.definition();
            (definition.name, definition.hosted)
        })
        .collect();
    (
        definitions,
        infos.into_iter().map(|info| info.name).collect(),
    )
}

#[test]
fn a_hosted_search_type_registers_web_search_and_its_info() {
    let (definitions, infos) = registered_with(Some("web_search_20250305"));

    assert!(
        definitions.contains(&(
            "web_search".to_owned(),
            Some("web_search_20250305".to_owned())
        )),
        "{definitions:?}"
    );
    assert!(infos.contains(&"web_search".to_owned()), "{infos:?}");
}

#[test]
fn no_hosted_search_type_registers_no_web_search() {
    let (definitions, infos) = registered_with(None);

    assert!(definitions.iter().all(|(name, _)| name != "web_search"));
    assert!(!infos.contains(&"web_search".to_owned()), "{infos:?}");
}

#[test]
fn hosted_is_what_builtin_registers_for_web_search() {
    let root = fakes::TempDir::new("fiber-hosted-alone");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let (tools, infos, _driver, _forget, _images) = super::builtin(
        root.path().join("fiber-stub"),
        contract::SessionId("s_test".into()),
        root.path(),
        root.path(),
        &root.path().join("artifacts"),
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        super::web_search(&Default::default(), Some("web_search_20250305"), None).unwrap(),
        &delegates(),
        skills(),
    )
    .unwrap();
    let (tool, info) = super::hosted("web_search_20250305").unwrap();
    let registered = tools
        .iter()
        .map(|(by, tool)| (by.clone(), tool.definition()))
        .find(|(_, definition)| definition.name == "web_search")
        .unwrap();
    assert_eq!(registered, ("builtin".to_owned(), tool.definition()));
    let listed = infos.iter().find(|info| info.name == "web_search").unwrap();
    assert_eq!(
        serde_json::to_value(listed).unwrap(),
        serde_json::to_value(&info).unwrap()
    );
}

/// The keywords `docs/dependencies.md` ("Tool arguments are checked
/// against a subset of JSON Schema") lists, plus `description`.
const SUBSET: &[&str] = &[
    "type",
    "properties",
    "required",
    "additionalProperties",
    "enum",
    "items",
    "minimum",
    "maximum",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "anyOf",
    "$ref",
    "description",
];

/// Every keyword outside the subset in `node` and the schemas below it,
/// each as `path: keyword`.
fn outside_subset(node: &serde_json::Value, path: &str, found: &mut Vec<String>) {
    let Some(map) = node.as_object() else {
        return;
    };
    for (key, value) in map {
        if !SUBSET.contains(&key.as_str()) {
            found.push(format!("{path}: {key}"));
        }
        match key.as_str() {
            "properties" => {
                for (name, property) in value.as_object().into_iter().flatten() {
                    outside_subset(property, &format!("{path}.{name}"), found);
                }
            }
            "items" | "additionalProperties" => {
                outside_subset(value, &format!("{path}[]"), found);
            }
            "anyOf" => {
                for (index, branch) in value.as_array().into_iter().flatten().enumerate() {
                    outside_subset(branch, &format!("{path}|{index}"), found);
                }
            }
            _ => {}
        }
    }
}

#[test]
fn outside_subset_names_a_keyword_at_any_depth() {
    let schema = serde_json::json!({
        "type": "object",
        "properties": {
            "a": {"type": "array", "items": {"type": "string", "pattern": "x"}},
            "b": {"anyOf": [{"type": "string"}, {"type": "integer", "format": "f"}]},
            "pattern": {"type": "string"}
        },
        "additionalProperties": false,
        "default": 1
    });
    let mut found = Vec::new();
    outside_subset(&schema, "$", &mut found);
    found.sort();
    assert_eq!(
        found,
        ["$.a[]: pattern", "$.b|1: format", "$: default"],
        "a property named like a keyword is not a keyword"
    );
}

#[test]
fn every_builtin_schema_keeps_to_the_documented_subset() {
    let root = fakes::TempDir::new("fiber-builtin-subset");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let (tools, _infos, _driver, _forget, _images) = super::builtin(
        root.path().join("fiber-stub"),
        contract::SessionId("s_test".into()),
        &root.path().join("home"),
        root.path(),
        &root.path().join("artifacts"),
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        super::web_search(&Default::default(), Some("web_search_20250305"), None).unwrap(),
        &delegates(),
        skills(),
    )
    .unwrap();
    assert!(tools.len() >= 9, "web_search and jobs register too");
    let mut found = Vec::new();
    for (_, tool) in &tools {
        let definition = tool.definition();
        outside_subset(&definition.input_schema, &definition.name, &mut found);
    }
    assert!(found.is_empty(), "outside the subset: {found:?}");
}

/// The keywords of the strict subset (`provider::strict::fits`, without its
/// size limits).
const STRICT_KEYWORDS: &[&str] = &[
    "type",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "enum",
    "description",
];

/// Tools whose `docs/tools.md` section says they are sent with
/// `strict: false`.
const NOT_STRICT: &[&str] = &[
    "ask_user",        // "Asking the person", "The call"
    "delegate_fork",   // "Background jobs"
    "delegate_models", // "Background jobs"
    "delegate_spawn",  // "Background jobs"
    "jobs",            // "Background jobs"
    "name_session",    // "Naming the session"
    "session_search",  // "Searching past sessions"
    "shell",           // "Shell", "Running a command"
    "web_search",      // "Web fetch and web search", "web_search"
];

/// Whether `schema` fits the vendor's strict subset: scalar nullable unions
/// only at required property positions, otherwise one string `type`, every
/// object listing each property once in `required` and closing with
/// `additionalProperties: false`, and no keyword outside the subset.
fn strict(schema: &serde_json::Value) -> bool {
    schema.get("type").and_then(serde_json::Value::as_str) == Some("object")
        && strict_node(schema, false)
}

fn strict_node(schema: &serde_json::Value, property: bool) -> bool {
    use serde_json::Value;
    let Some(map) = schema.as_object() else {
        return false;
    };
    if map
        .keys()
        .any(|key| !STRICT_KEYWORDS.contains(&key.as_str()))
    {
        return false;
    }
    match map.get("type").and_then(Value::as_str) {
        Some("object") => {
            let Some(properties) = map.get("properties").and_then(Value::as_object) else {
                return false;
            };
            let Some(required) = map.get("required").and_then(Value::as_array) else {
                return false;
            };
            let mut names: Vec<&str> = required.iter().filter_map(Value::as_str).collect();
            names.sort_unstable();
            names.dedup();
            names.len() == required.len()
                && names.len() == properties.len()
                && names.iter().all(|name| properties.contains_key(*name))
                && map.get("additionalProperties") == Some(&Value::Bool(false))
                && properties.values().all(|p| strict_node(p, true))
        }
        Some("array") => map
            .get("items")
            .is_some_and(|items| strict_node(items, false)),
        Some("string" | "number" | "integer" | "boolean" | "null") => {
            !map.contains_key("properties") && !map.contains_key("items")
        }
        _ => {
            let Some(types) = map.get("type").and_then(Value::as_array) else {
                return false;
            };
            let names: Vec<_> = types.iter().filter_map(Value::as_str).collect();
            property
                && types.len() == 2
                && names.contains(&"null")
                && names
                    .iter()
                    .any(|name| matches!(*name, "integer" | "string" | "boolean"))
                && !map.contains_key("enum")
                && !map.contains_key("properties")
                && !map.contains_key("items")
        }
    }
}

#[test]
fn the_strict_walker_rejects_what_the_wire_rejects() {
    use serde_json::json;
    let fits = json!({"type": "object", "properties": {"name": {"type": "string"}},
        "required": ["name"], "additionalProperties": false});
    assert!(strict(&fits));
    let property = |p| json!({"type": "object", "properties": {"name": p}, "required": ["name"], "additionalProperties": false});
    for types in [
        json!(["integer", "null"]),
        json!(["null", "string"]),
        json!(["boolean", "null"]),
    ] {
        let nullable = json!({"type": types});
        assert!(strict(&property(nullable.clone())));
        assert!(strict(&property(property(nullable.clone()))));
        assert!(!strict(&nullable));
        assert!(!strict(&property(
            json!({"type": "array", "items": nullable})
        )));
    }
    for p in [
        json!({"type": []}),
        json!({"type": ["null"]}),
        json!({"type": ["null", "null"]}),
        json!({"type": ["integer", "string"]}),
        json!({"type": ["integer", "null", "string"]}),
        json!({"type": ["object", "null"]}),
        json!({"type": ["array", "null"]}),
        json!({"type": ["number", "null"]}),
        json!({"type": ["integer", "null"], "enum": [1, null]}),
        json!({"type": ["integer", "null"], "properties": {}}),
        json!({"type": ["integer", "null"], "items": {"type": "integer"}}),
    ] {
        assert!(!strict(&property(p.clone())), "{p}");
    }
    let mut optional = property(json!({"type": ["integer", "null"]}));
    optional["required"] = json!([]);
    assert!(!strict(&optional));
    for (label, schema) in [
        (
            "minLength",
            json!({"type": "object", "properties": {"name":
            {"type": "string", "minLength": 1}}, "required": ["name"],
            "additionalProperties": false}),
        ),
        (
            "optional property",
            json!({"type": "object", "properties": {"name":
            {"type": "string"}}, "required": [], "additionalProperties": false}),
        ),
        (
            "open object",
            json!({"type": "object", "properties": {"name":
            {"type": "string"}}, "required": ["name"]}),
        ),
        ("scalar root", json!({"type": "string"})),
        (
            "non-string required entry",
            json!({"type": "object", "properties": {"name": {"type": "string"}},
            "required": ["name", 1], "additionalProperties": false}),
        ),
        (
            "properties on a scalar",
            json!({"type": "object", "properties": {"name":
            {"type": "string", "properties": {}}}, "required": ["name"],
            "additionalProperties": false}),
        ),
    ] {
        assert!(!strict(&schema), "{label}");
    }
}

#[test]
fn every_builtin_fits_the_strict_shape_unless_its_section_says_strict_false() {
    let root = fakes::TempDir::new("fiber-builtin-strict");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let backend = stub_backend();
    let (tools, _infos, _driver, _forget, _images) = super::builtin(
        root.path().join("fiber-stub"),
        contract::SessionId("s_test".into()),
        &root.path().join("home"),
        root.path(),
        &root.path().join("artifacts"),
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        super::web_search(&Default::default(), None, Some(&backend)).unwrap(),
        &delegates(),
        skills(),
    )
    .unwrap();
    let mut walked = Vec::new();
    for (_, tool) in &tools {
        let definition = tool.definition();
        assert_eq!(definition.hosted, None, "{}", definition.name);
        assert_eq!(
            strict(&definition.input_schema),
            !NOT_STRICT.contains(&definition.name.as_str()),
            "{}: fits the strict shape exactly when its section does not say `strict: false`",
            definition.name
        );
        walked.push(definition.name);
    }
    walked.sort();
    let listed: Vec<&str> = contract::tool::BUILT_IN_TOOLS
        .iter()
        .filter(|name| **name != "tool_search")
        .copied()
        .collect();
    assert_eq!(walked, listed);
}

/// The names an extension must list in `replaces` are exactly the names
/// `builtin` can register: `web_search` included whether or not the
/// model hosts a search.
#[test]
fn built_in_tools_is_every_name_builtin_registers() {
    let names = |web_search| {
        let (definitions, _) = registered_with(web_search);
        let mut names: Vec<String> = definitions.into_iter().map(|(name, _)| name).collect();
        names.sort();
        names
    };
    let listed: Vec<String> = contract::tool::BUILT_IN_TOOLS
        .iter()
        .filter(|name| **name != "tool_search")
        .map(|name| (*name).to_owned())
        .collect();
    assert_eq!(names(Some("web_search_20250305")), listed);
    let mut without = names(None);
    without.push("web_search".to_owned());
    without.sort();
    assert_eq!(without, listed);
}

/// `tool_search` is a built-in name in sorted place after `skill`, though
/// `builtin` never registers it: the loop builds it over the deferred tools.
#[test]
fn built_in_tools_holds_tool_search_after_skill() {
    let list = contract::tool::BUILT_IN_TOOLS;
    assert!(list.contains(&"tool_search"), "{list:?}");
    let mut sorted = list.to_vec();
    sorted.sort();
    assert_eq!(sorted, list, "{list:?}");
    let skill = list.iter().position(|name| *name == "skill").unwrap();
    assert_eq!(list[skill + 1], "tool_search", "{list:?}");
}

/// The factory builds the search tool over the catalogue, naming its
/// sources in the description; with none, no such sentence.
#[test]
fn tool_search_factory_builds_the_search_naming_its_sources() {
    let factory = super::tool_search_factory();
    let search = factory(&[], &["fx".to_owned()]);
    let definition = search.definition();
    assert_eq!(definition.name, contract::provider::TOOL_SEARCH);
    assert!(!definition.deferred);
    assert!(
        definition
            .description
            .ends_with("Deferred tools come from: fx."),
        "{}",
        definition.description
    );
    let bare = factory(&[], &[]);
    assert_eq!(bare.definition().name, contract::provider::TOOL_SEARCH);
    assert!(
        !bare
            .definition()
            .description
            .contains("Deferred tools come from"),
        "{}",
        bare.definition().description
    );
}

/// The rows adapter publishes built-ins' rows, every removal and every
/// state move; another source's row keeps what its registration gave it.
#[test]
fn tool_rows_forwards_built_in_rows_every_removal_and_every_state() {
    let declared = Arc::new(std::sync::Mutex::new(Vec::new()));
    let moved = Arc::new(std::sync::Mutex::new(Vec::new()));
    let store = Arc::clone(&declared);
    let declare: doors::Declare = Arc::new(move |name: &str, info| {
        store
            .lock()
            .unwrap()
            .push((name.to_owned(), info.is_some()));
    });
    let moves = Arc::clone(&moved);
    #[allow(
        clippy::type_complexity,
        reason = "the setter type is doors' closure type, named at neither end"
    )]
    let state: Arc<dyn Fn(&str, contract::events::ToolState) + Send + Sync> =
        Arc::new(move |name: &str, state| {
            moves.lock().unwrap().push((name.to_owned(), state));
        });
    let rows = super::tool_rows(declare, state, Arc::new(|_| {}));
    let info = || contract::events::ToolInfo {
        name: "tool_search".to_owned(),
        source: contract::events::ToolSource::Builtin,
        state: contract::events::ToolState::Full,
        bytes: 1,
        tokens: None,
    };
    let server = contract::events::ToolInfo {
        name: "mcp__fx__echo".to_owned(),
        source: contract::events::ToolSource::Mcp {
            server: "fx".to_owned(),
            tool: "echo".to_owned(),
        },
        ..info()
    };
    (rows.declare)("mcp__fx__echo", Some(server));
    assert!(declared.lock().unwrap().is_empty());
    (rows.declare)("tool_search", Some(info()));
    (rows.declare)("read", Some(info()));
    (rows.declare)("tool_search", None);
    (rows.declare)("mcp__fx__echo", None);
    assert_eq!(
        *declared.lock().unwrap(),
        [
            ("tool_search".to_owned(), true),
            ("read".to_owned(), true),
            ("tool_search".to_owned(), false),
            ("mcp__fx__echo".to_owned(), false)
        ]
    );
    (rows.state)("mcp__fx__echo", contract::events::ToolState::Loaded);
    (rows.state)("tool_search", contract::events::ToolState::Deferred);
    assert_eq!(
        *moved.lock().unwrap(),
        [
            (
                "mcp__fx__echo".to_owned(),
                contract::events::ToolState::Loaded
            ),
            (
                "tool_search".to_owned(),
                contract::events::ToolState::Deferred
            ),
        ]
    );
}

/// A search backend answering nothing, for choosing what `builtin`
/// declares.
struct StubBackend;

impl contract::search::SearchBackend for StubBackend {
    fn search(
        &self,
        _query: &str,
        _domains: &contract::search::Domains,
        _cancel: &dyn contract::tool::Cancel,
    ) -> Result<Option<Vec<contract::search::SearchResult>>, contract::shapes::Failure> {
        Ok(Some(Vec::new()))
    }
}

fn stub_backend() -> Arc<dyn contract::search::SearchBackend> {
    Arc::new(StubBackend)
}

#[test]
fn a_hosted_search_wins_over_an_installed_backend() {
    let backend = stub_backend();
    let (tool, _) = super::web_search(
        &Default::default(),
        Some("web_search_20250305"),
        Some(&backend),
    )
    .unwrap()
    .expect("a search is declared");
    assert_eq!(
        tool.definition().hosted.as_deref(),
        Some("web_search_20250305")
    );
}

#[test]
fn no_hosted_search_with_a_backend_declares_fibers_own_tool() {
    let backend = stub_backend();
    let (tool, info) = super::web_search(&Default::default(), None, Some(&backend))
        .unwrap()
        .expect("a search is declared");
    let definition = tool.definition();
    assert_eq!(definition.name, "web_search");
    assert_eq!(definition.hosted, None);
    assert_eq!(info.name, "web_search");
    assert!(
        matches!(info.source, contract::events::ToolSource::Builtin),
        "{:?}",
        info.source
    );
}

#[test]
fn session_list_declares_reads_on_run_in_fiber_home() {
    let root = fakes::TempDir::new("fiber-session-list");
    let home = root.path().join("home");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let (tools, _, _, _, _) = super::builtin(
        root.path().join("fiber-stub"),
        contract::SessionId("s_test".into()),
        &home,
        root.path(),
        &root.path().join("artifacts"),
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        None,
        &delegates(),
        skills(),
    )
    .unwrap();
    let (_, tool) = tools
        .iter()
        .find(|(_, tool)| tool.definition().name == "session_list")
        .expect("session_list is registered");
    let effects = tool.effects(&serde_json::Map::new()).unwrap();
    assert_eq!(effects.declared.effects, [contract::shapes::Effect::Reads]);
    assert_eq!(
        effects.declared.paths,
        Some(vec![format!("{}/run/", home.display())])
    );
}

#[test]
fn session_message_declares_writes_with_no_paths() {
    let root = fakes::TempDir::new("fiber-session-message");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let (tools, _, _, _, _) = super::builtin(
        root.path().join("fiber-stub"),
        contract::SessionId("s_test".into()),
        &root.path().join("home"),
        root.path(),
        &root.path().join("artifacts"),
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        None,
        &delegates(),
        skills(),
    )
    .unwrap();
    let (_, tool) = tools
        .iter()
        .find(|(_, tool)| tool.definition().name == "session_message")
        .expect("session_message is registered");
    let mut arguments = serde_json::Map::new();
    arguments.insert(
        "id".to_owned(),
        serde_json::Value::from("s_0000000000000001"),
    );
    arguments.insert("text".to_owned(), serde_json::Value::from("hi"));
    let effects = tool.effects(&arguments).unwrap();
    // With no paths, `fast_path` in `crates/loop/src/permission.rs` cannot
    // pass a `writes` call: it reads only what is declared here.
    assert_eq!(effects.declared.effects, [contract::shapes::Effect::Writes]);
    assert!(!effects.declared.reversible);
    assert_eq!(effects.declared.paths, None);
    assert!(!effects.always_reviewed);
}

/// `delegate_fork` is always judged by the parent's reviewer: no fast path,
/// session grant or standing allow skips it (`docs/delegates.md`,
/// "Permissions"), as `delegate_spawn` is.
#[test]
fn delegate_fork_declares_always_reviewed() {
    let root = fakes::TempDir::new("fiber-builtin-fork-reviewed");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let (tools, _, _, _, _) = super::builtin(
        root.path().join("fiber-stub"),
        contract::SessionId("s_test".into()),
        &root.path().join("home"),
        root.path(),
        &root.path().join("artifacts"),
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        None,
        &delegates(),
        skills(),
    )
    .unwrap();
    let (_, tool) = tools
        .iter()
        .find(|(_, tool)| tool.definition().name == "delegate_fork")
        .expect("delegate_fork is registered");
    let mut arguments = serde_json::Map::new();
    arguments.insert("description".to_owned(), serde_json::Value::from("scan"));
    arguments.insert("prompt".to_owned(), serde_json::Value::from("hi"));
    let effects = tool.effects(&arguments).unwrap();
    assert!(effects.always_reviewed);
}

#[test]
fn no_hosted_search_and_no_backend_declares_nothing() {
    assert!(
        super::web_search(&Default::default(), None, None)
            .unwrap()
            .is_none()
    );
}

#[test]
fn builtin_registers_the_web_search_it_is_given() {
    let root = fakes::TempDir::new("fiber-backend-search");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let backend = stub_backend();
    let given = super::web_search(&Default::default(), None, Some(&backend)).unwrap();
    let (tools, infos, _driver, _forget, _images) = super::builtin(
        root.path().join("fiber-stub"),
        contract::SessionId("s_test".into()),
        &root.path().join("home"),
        root.path(),
        &root.path().join("artifacts"),
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        given,
        &delegates(),
        skills(),
    )
    .unwrap();
    let registered = tools
        .iter()
        .map(|(by, tool)| (by.clone(), tool.definition()))
        .find(|(_, definition)| definition.name == "web_search")
        .expect("web_search is registered");
    assert_eq!(registered.0, "builtin");
    assert_eq!(registered.1.hosted, None);
    assert!(infos.iter().any(|info| info.name == "web_search"));
}

#[test]
fn the_model_shell_carries_no_sandbox_when_off() {
    let root = fakes::TempDir::new("fiber-builtin-sandbox-off");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let (tools, _infos, _driver, _forget, _images) = super::builtin(
        root.path().join("fiber-stub"),
        contract::SessionId("s_test".into()),
        &root.path().join("home"),
        root.path(),
        &root.path().join("artifacts"),
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        None,
        &delegates(),
        skills(),
    )
    .unwrap();
    let shell = tools
        .iter()
        .find(|(_, tool)| tool.definition().name == "shell")
        .expect("shell is registered");
    let args = {
        let mut map = serde_json::Map::new();
        map.insert(
            "command".into(),
            serde_json::Value::String("echo hi".into()),
        );
        map
    };
    let effects = shell.1.effects(&args).unwrap();
    assert!(!effects.declared.confined);
}

/// The session handle built into the tools reaches the file tools and
/// the shell: an approved write through them advances the baseline, so
/// a confined shell change restores to the approved content, not the
/// original. Confinement runs only on Linux.
#[cfg(target_os = "linux")]
#[test]
fn builtin_tools_carry_the_protection_handle_to_files_and_shell() {
    let root = fakes::TempDir::new("fiber-builtin-protected");
    let fiber = root.path().join(".fiber");
    std::fs::create_dir_all(&fiber).unwrap();
    std::fs::write(fiber.join("keep.txt"), "original\n").unwrap();
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    // Protection state lives under the real home, never the temp dir,
    // in a `TempDir` so the test removes it on every path past this point.
    let home_base = std::env::var_os("HOME").map_or_else(
        || std::path::PathBuf::from("/tmp"),
        std::path::PathBuf::from,
    );
    let home_dir = fakes::TempDir::under(&home_base, "fiber-builtin-protected");
    let fiber_home = home_dir.path().to_path_buf();
    let handle = tools::ProtectedPaths::open(
        &fiber_home,
        root.path(),
        "git",
        tools::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("protection opens")
    .0;
    let artifacts = root.path().join("artifacts");
    let images = super::session_images(root.path().join("fiber-stub"), &artifacts, None);
    let (tools, _infos, _driver, _forget, _images) = super::builtin_timed(
        root.path().join("fiber-stub"),
        contract::SessionId("s_test".into()),
        &root.path().join("home"),
        root.path(),
        &artifacts,
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        images,
        None,
        &delegates(),
        skills(),
        None,
        Default::default(),
        Default::default(),
        std::sync::Arc::new(std::sync::Mutex::new(tools::SandboxSettings {
            enabled: true,
            allow_write: Vec::new(),
            deny_read: Vec::new(),
            fiber_home: fiber_home.clone(),
        })),
        Some(Arc::clone(&handle)),
        std::collections::BTreeMap::new(),
        None,
    )
    .unwrap();
    let tool = |name: &str| {
        tools
            .iter()
            .find(|(_, tool)| tool.definition().name == name)
            .map(|(_, tool)| Arc::clone(tool))
            .unwrap()
    };
    let arguments = |value: serde_json::Value| value.as_object().unwrap().clone();
    // A quiet confined call takes the baseline; the later approved write
    // advances it, and a second confined change restores to the approved
    // content. Without the file-tools leg the restore would land on the
    // original; without the shell leg nothing would restore at all.
    let output = tool("shell").run(
        &arguments(serde_json::json!({"command": "true"})),
        &Never,
        &Quiet,
    );
    assert!(output.error.is_none(), "the baseline call runs");
    tool("read").run(
        &arguments(serde_json::json!({"path": ".fiber/keep.txt"})),
        &Never,
        &Quiet,
    );
    let output = tool("write").run(
        &arguments(serde_json::json!({"path": ".fiber/keep.txt", "content": "approved\n"})),
        &Never,
        &Quiet,
    );
    assert!(output.error.is_none(), "the approved write lands");
    let output = tool("shell").run(
        &arguments(serde_json::json!({"command": "tee .fiber/keep.txt < /dev/null"})),
        &Never,
        &Quiet,
    );
    assert!(output.error.is_none(), "the shell change runs");
    let report = output.protected_paths.expect("the confined call reports");
    assert_eq!(report.restored, vec![".fiber".to_owned()]);
    assert_eq!(
        std::fs::read(fiber.join("keep.txt")).unwrap(),
        b"approved\n",
        "the end restores the approved write"
    );
}

#[test]
fn the_model_shell_marks_confined_when_on_and_available() {
    let root = fakes::TempDir::new("fiber-builtin-sandbox-on");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let home_base = std::env::var_os("HOME").map_or_else(
        || std::path::PathBuf::from("/tmp"),
        std::path::PathBuf::from,
    );
    let fiber_home = home_base.join(format!("fiber-builtin-sandbox-on-{}", std::process::id()));
    let sandbox = std::sync::Arc::new(std::sync::Mutex::new(tools::SandboxSettings {
        enabled: true,
        allow_write: Vec::new(),
        deny_read: Vec::new(),
        fiber_home,
    }));
    let fiber = root.path().join("fiber-stub");
    let artifacts = root.path().join("artifacts");
    let images = super::session_images(fiber.clone(), &artifacts, None);
    let (tools, _infos, _driver, _forget, _images) = super::builtin_timed(
        fiber,
        contract::SessionId("s_test".into()),
        &root.path().join("home"),
        root.path(),
        &artifacts,
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        images,
        None,
        &delegates(),
        skills(),
        None,
        None,
        Default::default(),
        sandbox,
        None,
        std::collections::BTreeMap::new(),
        None,
    )
    .unwrap();
    let shell = tools
        .iter()
        .find(|(_, tool)| tool.definition().name == "shell")
        .expect("shell is registered");
    let args = {
        let mut map = serde_json::Map::new();
        map.insert(
            "command".into(),
            serde_json::Value::String("echo hi".into()),
        );
        map
    };
    let effects = shell.1.effects(&args).unwrap();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    assert!(effects.declared.confined);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    assert!(!effects.declared.confined);
}

// The `sleep 60` this test started, verified by its parent chain: the row
// must read exactly `sleep 60`, its parent must run this test's command,
// and that parent must be a child of this test process. A same-named
// sleep from another test in this binary or another lane fails one of
// the three checks, so it can never arm the failure path's cleanup.
fn select_our_sleep(
    me: u32,
    candidates: &[u32],
    row: &dyn Fn(u32) -> Option<(u32, u32, String)>,
) -> (Option<u32>, String) {
    for &pid in candidates {
        let Some(process) = row(pid) else {
            continue;
        };
        let (ppid, pgid, args) = (process.0, process.1, process.2);
        if args != "sleep 60" {
            continue;
        }
        let Some(parent) = row(ppid) else {
            continue;
        };
        if parent.0 != me || !parent.2.contains("true; sleep 60") {
            continue;
        }
        return (Some(pgid), format!("sleep child {pid} in group {pgid}"));
    }
    (
        None,
        format!(
            "no sleep child of this test among {} candidates",
            candidates.len()
        ),
    )
}

// The group holding this test's `sleep 60`, or why it cannot be named.
// The candidate listing comes from `pgrep`; every candidate is verified
// by its parent chain before its group is trusted.
fn our_sleep_group() -> (Option<u32>, String) {
    match fakes::matching("sleep 60", fakes::MUST_SUCCEED_WITHIN) {
        Ok(candidates) => select_our_sleep(std::process::id(), &candidates, &|pid| {
            fakes::process_row(pid)
                .ok()
                .flatten()
                .map(|row| (row.ppid, row.pgid, row.args))
        }),
        Err(error) => (None, format!("pgrep for the sleep child failed: {error}")),
    }
}

/// The selector accepts only the sleep child parented by this test's command.
#[test]
fn select_our_sleep_trusts_only_the_parent_chain() {
    let me = 4242;
    let cases = [
        (
            "the sleep whose parent runs this test's command is trusted",
            me,
            "sleep 60",
            "sh -c true; sleep 60",
            Some(60),
        ),
        (
            "a same-named sleep running another command is not trusted",
            6,
            "sleep 61",
            "sh -c true; sleep 60",
            None,
        ),
        (
            "a sleep parented outside this test process is not trusted",
            9999,
            "sleep 60",
            "sh -c true; sleep 60",
            None,
        ),
        (
            "a sleep whose parent runs another command is not trusted",
            me,
            "sleep 60",
            "sh -c exec sleep 60",
            None,
        ),
    ];
    for (message, parent, sleep_args, parent_args, expected) in cases {
        let rows = [
            (7, 6, 60, sleep_args.to_owned()),
            (6, parent, 60, parent_args.to_owned()),
        ];
        let row = |pid: u32| {
            rows.iter()
                .find(|(id, _, _, _)| *id == pid)
                .map(|(_, ppid, pgid, args)| (*ppid, *pgid, args.clone()))
        };
        assert_eq!(select_our_sleep(me, &[7], &row).0, expected, "{message}");
    }
    let no_rows = |_: u32| None;
    assert_eq!(
        select_our_sleep(me, &[], &no_rows).0,
        None,
        "no candidates names no group"
    );
}

/// The person's `!` command runs with no foreground timeout: advancing the
/// clock past the agent's 10-minute default moves nothing, and a cancel
/// still stops the run.
#[test]
fn driver_shell_has_no_foreground_default() {
    let root = fakes::TempDir::new("fiber-driver-no-timeout");
    let fake = fakes::clock::FakeClock::new();
    let clock: Arc<dyn Clock> = fake.clone();
    let jobs = jobs::Registry::new(
        root.path().join("artifacts"),
        Arc::clone(&clock),
        Arc::new(fakes::Recorder::default()),
    );
    let (_tools, _infos, driver, _forget, _images) = super::builtin(
        root.path().join("fiber-stub"),
        contract::SessionId("s_test".into()),
        &root.path().join("home"),
        root.path(),
        &root.path().join("artifacts"),
        &clock,
        &jobs,
        &Arc::new(tools::PathLocks::new()),
        None,
        &delegates(),
        skills(),
    )
    .unwrap();
    let mut arguments = serde_json::Map::new();
    arguments.insert(
        "command".to_owned(),
        serde_json::Value::String("true; sleep 60".to_owned()),
    );
    let cancel = fakes::CancelToken::new();
    // The driver sees a cancel that records whether the call ever observed
    // cancellation: `is_cancelled` sets the flag the timeout branch reads.
    // The test still cancels the underlying token.
    struct ObservingCancel {
        inner: fakes::CancelToken,
        observed: Arc<AtomicBool>,
    }
    impl Cancel for ObservingCancel {
        fn is_cancelled(&self) -> bool {
            let cancelled = self.inner.is_cancelled();
            if cancelled {
                self.observed.store(true, Ordering::Relaxed);
            }
            cancelled
        }

        fn subscribe(&self, waker: Weak<dyn Wake>) {
            self.inner.subscribe(waker);
        }
    }
    let observed = Arc::new(AtomicBool::new(false));
    let run_cancel = ObservingCancel {
        inner: cancel.clone(),
        observed: Arc::clone(&observed),
    };
    struct RecordingEmit {
        events: Arc<fakes::EventLog>,
        clock: fakes::clock::SystemClock,
        origin: std::time::Instant,
        starting: std::sync::Mutex<Option<Duration>>,
    }
    impl Emit for RecordingEmit {
        fn emit(&self, event: &Event) {
            self.events.emit(event);
        }

        fn starting(&self) -> bool {
            *self.starting.lock().unwrap() = Some(self.clock.now().duration_since(self.origin));
            true
        }
    }
    // Keep the event log registered before the driver thread starts, and
    // record shell-start independently because it is not a driver event.
    let recorded = Arc::new(fakes::EventLog::default());
    let clock = fakes::clock::SystemClock;
    let origin = clock.now();
    let emitter = Arc::new(RecordingEmit {
        events: Arc::clone(&recorded),
        clock,
        origin,
        starting: std::sync::Mutex::new(None),
    });
    let (done, finished) = std::sync::mpsc::channel();
    let sent = emitter.clock.now().duration_since(origin);
    let driver_thread = match std::thread::Builder::new()
        .name("fiber-driver-no-timeout".to_owned())
        .spawn({
            let emitter = Arc::clone(&emitter);
            move || {
                let output = driver.run(&arguments, &run_cancel, emitter.as_ref());
                done.send(output).unwrap_or(());
            }
        }) {
        Ok(handle) => handle.thread().id(),
        Err(err) => panic!("could not start a thread for the driver call: {err}"),
    };
    // The start marker: the driver waits on the clock with no deadline. A
    // parked caller alone never moves the clock (`docs/testing.md`, "Waits
    // and timeouts"); the park is the signal the assertions below read.
    let (parked_tx, parked_rx) = std::sync::mpsc::channel();
    // One wait for one park signal: the observer receives on this wait's
    // behalf, so observer and receive share the one deadline made here
    // (`docs/testing.md`, "Waits and timeouts").
    let bound = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    std::thread::Builder::new()
        .name("fiber-driver-parked".to_owned())
        .spawn({
            let fake = fake.clone();
            move || {
                loop {
                    let parked = fake.parked();
                    if parked.contains(&None) {
                        parked_tx.send(()).unwrap_or(());
                        return;
                    }
                    if bound.left().is_zero() {
                        panic!("the driver call never waited with no deadline: {parked:?}");
                    }
                    std::thread::yield_now();
                }
            }
        })
        .unwrap();
    bound.recv_or_fail(&parked_rx, "the driver call to wait with no deadline");
    // The 10-minute foreground default parks nowhere: the driver's only
    // park carries no deadline. A moved default parks at some instant and
    // fails the second assertion.
    let parked = fake.parked();
    assert!(
        parked.contains(&None),
        "the driver call waits with no deadline: {parked:?}"
    );
    assert!(
        !parked.iter().any(|until| until.is_some()),
        "no foreground default parks the driver call: {parked:?}"
    );
    // Advancing past the agent's default moves nothing: the call stays
    // parked until the cancel below stops it.
    let advance = Duration::from_millis(600_000);
    fake.advance_when_parked(
        None,
        Some(driver_thread),
        advance,
        &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
    );
    assert!(
        finished.try_recv().is_err(),
        "the driver call returned after a clock advance with no deadline"
    );
    let (group, group_detail) = our_sleep_group();
    cancel.cancel();
    let stop = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    let output = match stop.recv(&finished) {
        Ok(output) => output,
        Err(error) => {
            let cancel_seen_at_deadline = observed.load(Ordering::Relaxed);
            let seen = recorded.events();
            // Dropping the watchdog on unwind kills the verified group; no cleanup probe can delay the failure report.
            let _watchdog = group.map(fakes::Watchdog::group);
            let group_state = group
                .map(|pgid| {
                    if fakes::group_alive(pgid) {
                        "alive"
                    } else {
                        "dead"
                    }
                })
                .unwrap_or("unknown");
            let diagnostics = format!(
                "shell started at {:?}; driver thread start at {:?} (sampled before spawn, not done.send); driver saw cancel: {}; sleep group {group_state} ({group_detail}); {count} driver events seen, last: {last}\nevents in order:\n{events}",
                *emitter.starting.lock().unwrap(),
                sent,
                cancel_seen_at_deadline,
                count = seen.len(),
                last = seen
                    .last()
                    .map(|event| format!("{} {event:?}", event.kind()))
                    .unwrap_or_else(|| "none".to_owned()),
                events = if seen.is_empty() {
                    "none".to_owned()
                } else {
                    seen.iter()
                        .map(|event| format!("{} {event:?}", event.kind()))
                        .collect::<Vec<_>>()
                        .join("\n")
                },
            );
            match error {
                std::sync::mpsc::RecvTimeoutError::Timeout => {
                    panic!("waited until the deadline for the driver call\n{diagnostics}");
                }
                std::sync::mpsc::RecvTimeoutError::Disconnected => {
                    panic!("the sender for the driver call hung up before sending\n{diagnostics}");
                }
            }
        }
    };
    let text = match output.content.first() {
        Some(contract::shapes::ContentPart::Text { text }) => text.clone(),
        _ => String::new(),
    };
    assert!(
        output.error.is_none(),
        "cancel carries no error, only its closing line: {text}"
    );
    assert_eq!(text, "Cancelled and stopped.\n");
    assert!(
        !text.contains("Timed out after"),
        "no foreground default reaches the driver call: {text}"
    );
}

#[test]
fn a_script_only_web_search_never_declares_the_hosted_search() {
    let mut modes = r#loop::ToolModes::default();
    modes
        .tools
        .insert("web_search".to_owned(), r#loop::ToolMode::ScriptOnly);
    let kind = Some("web_search_20250305");
    let backend = stub_backend();
    for given in [kind, None] {
        let (tool, _) = super::web_search(&modes, given, Some(&backend))
            .unwrap()
            .unwrap();
        assert_eq!(tool.definition().hosted, None);
        assert!(super::web_search(&modes, given, None).unwrap().is_none());
    }
    let notice = super::script_search_notice(&modes, false, false).unwrap();
    assert_eq!(notice.code, contract::ErrorCode::WebSearchUnavailable);
    assert!(super::script_search_notice(&modes, true, false).is_none());
    assert!(super::script_search_notice(&modes, false, true).is_none());
    assert!(super::script_search_notice(&Default::default(), false, false).is_none());
}
