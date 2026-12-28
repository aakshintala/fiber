#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use std::fs;
use std::path::PathBuf;
use std::process::Output;
use std::sync::Mutex;
use std::time::Duration;

use fakes::{Hold, ProviderServer};
use serde_json::json;

use crate::support::{self, Deadline};

struct HeldMcp {
    directory: PathBuf,
    command: PathBuf,
    _hold: Hold,
}

impl HeldMcp {
    fn new(setup: &support::Setup) -> Self {
        let directory = setup.root.path().join("mcp-held");
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("tools.json"), "[]").unwrap();
        let release = directory.join("release");
        fakes::fifo(&release);
        let path = directory.to_str().unwrap().to_owned();
        let hold = Hold::on(&release, &path);
        let launchers = setup.root.path().join("launchers");
        fs::create_dir_all(&launchers).unwrap();
        let command = fakes::script(
            &launchers,
            "mcp-held",
            "dir=\"$1\"\nprintf 'held\\n' > \"$dir/held\"\nread -r _ < \"$dir/release\"\nexec \"$2\" \"$dir\"\n",
        );
        Self {
            directory,
            command,
            _hold: hold,
        }
    }

    fn wait_held(&self, deadline: Deadline) {
        let held = self.directory.join("held");
        fakes::wait_until(
            "the resumed session's MCP server to reach its hold",
            deadline,
            move || held.is_file(),
        );
    }
}

fn setup_within(deadline: Deadline) -> support::Setup {
    let root = fakes::TempDir::new("ft");
    fs::create_dir_all(root.path().join("h")).unwrap();
    fs::set_permissions(
        root.path().join("h"),
        <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
    )
    .unwrap();
    fs::create_dir_all(root.path().join("w")).unwrap();
    support::Setup {
        root,
        deadline,
        hub_slots: Mutex::new(Vec::new()),
    }
}

fn sessions(setup: &support::Setup) -> PathBuf {
    let workspace = fs::canonicalize(setup.workspace()).unwrap();
    setup
        .home()
        .join("projects")
        .join(log::project_key(&workspace))
        .join("sessions")
}

fn only_session(setup: &support::Setup) -> String {
    let mut ids: Vec<String> = fs::read_dir(sessions(setup))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(ids.len(), 1, "one seeded session");
    ids.pop().unwrap()
}

fn ask(setup: &support::Setup, clock: &support::moved_clock::MovedClock, args: &[&str]) -> Output {
    let mut command = setup.fiber_debug_build(args);
    let (key, value) = clock.env();
    command.env(key, value);
    command.current_dir(setup.workspace());
    support::run_to_exit(
        setup.deadline,
        &format!("`fiber {}`", args.join(" ")),
        command,
    )
}

fn configure_held_mcp(setup: &support::Setup, held: &HeldMcp) {
    let fixture = fakes::mcp_fixture();
    support::write_json(
        &setup.home().join("config.json"),
        &json!({
            "model": "fake/m",
            "model_lists": {"models_dev": false},
            "hub": {"idle_exit_ms": 200},
            "mcp": {"servers": {
                "held": {
                    "command": held.command.clone(),
                    "args": [held.directory.clone(), fixture],
                    "startup_timeout_ms": 60000
                }
            }}
        }),
    );
}

fn refusal_is_visible(has_id: bool, notice: Option<usize>, input: Option<usize>) -> bool {
    has_id
        && notice
            .zip(input)
            .is_some_and(|(notice, input)| notice < input)
}

fn quit_clean(
    mut run: support::pty::Run,
    clock: &support::moved_clock::MovedClock,
    deadline: Deadline,
) {
    let idle = clock.mark("hub.idle");
    let __pty_mark_1 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_1, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    let record = clock.wait_parked(idle, deadline);
    assert_eq!(
        record.offset, 30_000_000_000,
        "the bind timeout must use moved time rather than sit out its real limit"
    );
    clock.advance(&[&record], Duration::from_secs(60));
    assert_eq!(run.wait().status.code(), Some(0));
}

#[test]
fn bind_timeout_refusal_is_shown_on_screen() {
    assert!(refusal_is_visible(true, Some(3), Some(4)));
    assert!(!refusal_is_visible(true, Some(4), Some(4)));
    assert!(!refusal_is_visible(true, Some(5), Some(4)));
    assert!(!refusal_is_visible(false, Some(3), Some(4)));
    assert!(!refusal_is_visible(true, None, Some(4)));
    assert!(!refusal_is_visible(true, Some(3), None));

    let setup = setup_within(Deadline::start());
    let clock = support::moved_clock::MovedClock::new(setup.root.path());
    let provider = ProviderServer::start([support::hello()]).unwrap();
    setup.provider(&provider);
    support::write_json(
        &setup.home().join("config.json"),
        &json!({
            "model": "fake/m",
            "model_lists": {"models_dev": false},
            "hub": {"idle_exit_ms": 200}
        }),
    );

    let asked = ask(&setup, &clock, &["ask", "say hi"]);
    assert_eq!(asked.status.code(), Some(0));
    let id = only_session(&setup);
    let events = fs::read_to_string(sessions(&setup).join(&id).join("events.jsonl")).unwrap();
    assert!(events.contains("fiber_exited"), "the seeded session exited");

    let held = HeldMcp::new(&setup);
    configure_held_mcp(&setup, &held);
    let bind = clock.mark("hub.bind");
    let mut run = support::pty::Run::spawn_debug_build(
        &setup,
        120,
        32,
        &["resume", &id],
        // Keep the short real-time fallback; moved time passes the bound immediately.
        &[
            ("FIBER_TEST_FAKE_KEY", "sk-test"),
            ("FIBER_BIND_BOUND_MS", "5000"),
            clock.env(),
        ],
    );
    let after = run.ready();
    held.wait_held(setup.deadline);
    let record = clock.wait_parked(bind, setup.deadline);
    clock.advance(&[&record], Duration::from_secs(30));
    run.wait_screen_reporting(
        after,
        "the bind-timeout io_failed refusal notice",
        |grid| {
            let notice = grid.rows.iter().position(|row| row.contains("io_failed"));
            let input = grid
                .rows
                .iter()
                .position(|row| !row.is_empty() && row.chars().all(|ch| ch == '▄'));
            refusal_is_visible(grid.contents.contains(&id), notice, input)
        },
        || {
            format!(
                "hub.log tail after the screen wait:\n{}",
                support::hub_log_tail(&setup.hub_log())
            )
        },
    );

    let hub_log = setup.hub_log();
    assert!(
        hub_log.contains(&format!("Session {id} could not resume: cause=timed_out")),
        "the hub did not reach Bind::TimedOut:\n{}",
        support::hub_log_tail(&hub_log)
    );
    quit_clean(run, &clock, setup.deadline);
}
