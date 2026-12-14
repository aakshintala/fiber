//! A session that exits before its first turn must stop showing MCP startup
//! progress and surface the process's real error instead of the hub's generic
//! `closing` and `session_not_found` rejections.

use std::fs;
use std::path::PathBuf;

use contract::ErrorCode;
use ratatui::backend::TestBackend;
use serde_json::{Value, json};

use crate::app::commands::commands_testkit;
use crate::app::{App, NoticeLine};
use crate::keys::Key;

const SESSION: &str = commands_testkit::SESSION;

struct StartFailure {
    code: &'static str,
    message: &'static str,
}

fn app_with_failed_session(failure: &StartFailure) -> (App, fakes::TempDir) {
    let home = fakes::TempDir::new("tui-startup-failure");
    let session_dir = home
        .path()
        .join("projects")
        .join("-w")
        .join("sessions")
        .join(SESSION);
    fs::create_dir_all(&session_dir).expect("create the failed session directory");
    let exited = json!({
        "kind": "fiber_exited",
        "session_id": SESSION,
        "ts": 1,
        "schema_version": contract::SCHEMA_VERSION,
        "payload": {
            "exit_code": 1,
            "error": {"code": failure.code, "message": failure.message},
        },
    });
    fs::write(session_dir.join("events.jsonl"), format!("{exited}\n"))
        .expect("write the process's real start error to its session log");
    fs::write(
        home.path().join("recent.jsonl"),
        format!("{}\n", json!({"session_id": SESSION, "project": "-w"})),
    )
    .expect("index the exited session's project");

    let mut app = App::new_with_home(PathBuf::from("/w"), Some(home.path().to_path_buf()));
    let mut launch = crate::app::testkit::launch();
    launch.hover = false;
    launch.version.clear();
    launch.logo_glyph.clear();
    launch.rail_share = 0.0;
    launch.panel_share = 0.0;
    app.set_home(launch);
    app.set_size(80, 24);
    app.set_now(commands_testkit::now(), 0);
    let asked = app.on_line(commands_testkit::hub_line("hub_hello", json!({})));
    assert_eq!(
        asked
            .iter()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["command"].clone())
            .collect::<Vec<_>>(),
        ["feed", "recent"]
    );
    (app, home)
}

fn lines(lines: Vec<String>) -> Vec<Value> {
    lines
        .iter()
        .map(|line| serde_json::from_str(line).expect("a session command"))
        .collect()
}

fn command<'a>(lines: &'a [Value], name: &str) -> &'a Value {
    lines
        .iter()
        .find(|line| line["command"] == name)
        .unwrap_or_else(|| panic!("no {name} command in {lines:?}"))
}

fn required_stdio_failure_ends_connecting_and_keeps_the_prompt(failure: StartFailure) {
    let (mut app, _home) = app_with_failed_session(&failure);
    let start = commands_testkit::sent(commands_testkit::enter(&mut app, "Reply ok."));
    assert_eq!(start.len(), 1);
    assert_eq!(start[0]["command"], "start");

    let started = app.on_line(commands_testkit::hub_line(
        "command_accepted",
        json!({
            "command_id": start[0]["id"],
            "result": {"session_id": SESSION},
        }),
    ));
    let started = lines(started);
    let subscribe = command(&started, "subscribe");
    let mcp_query = command(&started, "mcp_servers");
    let prompt = command(&started, "prompt");

    app.on_line(commands_testkit::session_line(
        "command_accepted",
        json!({
            "command_id": mcp_query["id"],
            "result": {"servers": [{
                "name": "required-stdio",
                "layer": "project",
                "state": "starting",
                "reason": "",
                "tools": 0,
                "approved": true,
                "auth_url": null,
            }]},
        }),
    ));
    assert_eq!(
        app.working_line().and_then(|line| line.connecting),
        Some(1),
        "the required stdio server is still connecting before it fails"
    );

    // The process exits before the subscribe answer. The hub rejects the
    // subscribe as `closing`, then the prompt to the now-unlisted session as
    // `session_not_found`; deliberately feed no `fiber_exited` or `SessionLeft`
    // line to the TUI.
    app.on_line(commands_testkit::hub_line(
        "command_rejected",
        json!({
            "command_id": subscribe["id"],
            "session_id": SESSION,
            "code": "closing",
            "message": "The session ended before answering",
        }),
    ));
    app.on_line(commands_testkit::hub_line(
        "command_rejected",
        json!({
            "command_id": prompt["id"],
            "code": "session_not_found",
            "message": "No such session.",
        }),
    ));

    let notice_lines = app.notices.lines();
    let draft = app.input().expand();
    assert_eq!(
        app.working_line().and_then(|line| line.connecting),
        None,
        "a pre-first-turn rejection ends the connecting state; notices={notice_lines:?}; draft={draft:?}"
    );
    assert!(
        notice_lines.iter().any(|line| matches!(
            line,
            NoticeLine::Notice { code, text, .. }
                if code.name() == failure.code && text == failure.message
        )),
        "the notice must come from the session log, got {notice_lines:?}"
    );
    assert!(
        !notice_lines.iter().any(|line| matches!(
            line,
            NoticeLine::Notice { code, text, .. }
                if (*code == ErrorCode::Closing && text == "The session ended before answering")
                    || (*code == ErrorCode::SessionNotFound && text == "No such session.")
        )),
        "generic hub rejections must not replace the session's start error: {notice_lines:?}"
    );
    assert_eq!(draft, "Reply ok.");

    let retry = commands_testkit::sent(app.on_key(Key::Enter, commands_testkit::now()));
    assert_eq!(retry.len(), 1);
    assert_eq!(retry[0]["command"], "prompt");
    assert_eq!(retry[0]["args"]["content"][0]["text"], "Reply ok.");
}

#[test]
fn failed_start_screen_matches_snapshot() {
    let failure = StartFailure {
        code: "mcp_required_server_failed",
        message: "The required MCP server `required-stdio` failed to start before its startup deadline.",
    };
    let (mut app, _home) = app_with_failed_session(&failure);
    let start = commands_testkit::sent(commands_testkit::enter(&mut app, "Reply ok."));
    let started = lines(app.on_line(commands_testkit::hub_line(
        "command_accepted",
        json!({
            "command_id": start[0]["id"],
            "result": {"session_id": SESSION},
        }),
    )));
    let subscribe_id = command(&started, "subscribe")["id"]
        .as_str()
        .expect("the startup subscription id")
        .to_owned();
    let mcp_query_id = command(&started, "mcp_servers")["id"]
        .as_str()
        .expect("the startup MCP query id")
        .to_owned();
    let prompt_id = command(&started, "prompt")["id"]
        .as_str()
        .expect("the first prompt id")
        .to_owned();
    app.on_line(commands_testkit::session_line(
        "command_accepted",
        json!({
            "command_id": mcp_query_id,
            "result": {"servers": [{
                "name": "required-stdio",
                "layer": "project",
                "state": "starting",
                "reason": "",
                "tools": 0,
                "approved": true,
                "auth_url": null,
            }]},
        }),
    ));
    app.on_line(commands_testkit::hub_line(
        "command_rejected",
        json!({
            "command_id": subscribe_id,
            "session_id": SESSION,
            "code": "closing",
            "message": "The session ended before answering",
        }),
    ));
    app.on_line(commands_testkit::hub_line(
        "command_rejected",
        json!({
            "command_id": prompt_id,
            "code": "session_not_found",
            "message": "No such session.",
        }),
    ));
    assert_eq!(app.input().expand(), "Reply ok.");

    let mut screen = crate::screen::Screen::new(TestBackend::new(80, 24), 80, 24)
        .expect("create the test screen");
    screen
        .draw(&mut app, None)
        .expect("draw the failed-start screen");
    insta::assert_snapshot!(
        "required_mcp_start_failed_80x24",
        crate::view::text(screen.backend().buffer())
    );
}

#[test]
fn rejected_startup_query_ends_progress_and_ignores_a_late_answer() {
    let (mut app, _home) = app_with_failed_session(&StartFailure {
        code: "mcp_required_server_failed",
        message: "required MCP server failed",
    });
    let start = commands_testkit::sent(commands_testkit::enter(&mut app, "Reply ok."));
    let started = app.on_line(commands_testkit::hub_line(
        "command_accepted",
        json!({
            "command_id": start[0]["id"],
            "result": {"session_id": SESSION},
        }),
    ));
    let query_id = command(&lines(started), "mcp_servers")["id"]
        .as_str()
        .expect("the startup MCP query id")
        .to_owned();
    assert!(
        app.outbox.startup_mcp.is_some(),
        "startup progress is armed while its first query waits"
    );

    app.on_line(commands_testkit::session_line(
        "command_rejected",
        json!({
            "command_id": query_id,
            "code": "session_not_found",
            "message": "No such session.",
        }),
    ));
    assert!(
        app.working_line().is_none(),
        "a rejected progress query ends startup"
    );

    app.on_line(commands_testkit::session_line(
        "command_accepted",
        json!({
            "command_id": query_id,
            "result": {"servers": [{
                "name": "required-stdio",
                "layer": "project",
                "state": "starting",
                "reason": "",
                "tools": 0,
                "approved": true,
                "auth_url": null,
            }]},
        }),
    ));
    assert!(
        app.working_line().is_none(),
        "a late MCP answer cannot restart progress after the session ended"
    );
}

#[test]
fn required_stdio_deadline_failure_ends_connecting_and_keeps_the_prompt() {
    required_stdio_failure_ends_connecting_and_keeps_the_prompt(StartFailure {
        code: "mcp_required_server_failed",
        message: "The required MCP server `required-stdio` failed to start before its startup deadline.",
    });
}

#[test]
fn required_stdio_exit_failure_ends_connecting_and_keeps_the_prompt() {
    required_stdio_failure_ends_connecting_and_keeps_the_prompt(StartFailure {
        code: "mcp_required_server_failed",
        message: "The required MCP server `required-stdio` failed to start: process exited.",
    });
}

#[test]
fn required_stdio_not_approved_ends_connecting_and_keeps_the_prompt() {
    required_stdio_failure_ends_connecting_and_keeps_the_prompt(StartFailure {
        code: "mcp_server_unapproved",
        message: "The repository requires the MCP server `required-stdio`. Run `fiber approve` in the repository, then start a new session.",
    });
}
