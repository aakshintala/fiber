//! A session that exits before its first turn ends MCP startup progress and
//! surfaces the streamed start error without losing the prompt.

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

#[derive(Debug)]
struct StartupCommands {
    subscribe: String,
    prompt: String,
    mcp_query: String,
}

fn app() -> App {
    let mut app = App::new_with_home(PathBuf::from("/w"), None);
    let mut launch = crate::app::testkit::launch();
    launch.hover = false;
    launch.version.clear();
    launch.logo_glyph.clear();
    launch.rail_share = 0.0;
    launch.panel_share = 0.0;
    app.set_home(launch);
    app.set_size(80, 24);
    app.set_now(commands_testkit::now(), 0);
    app.on_line(commands_testkit::hub_line("hub_hello", json!({})));
    app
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

fn start_commands(app: &mut App) -> StartupCommands {
    let start_lines = commands_testkit::sent(commands_testkit::enter(app, "Reply ok."));
    let start_id = command(&start_lines, "start")["id"]
        .as_str()
        .expect("the start command id")
        .to_owned();
    let started = lines(app.on_line(commands_testkit::hub_line(
        "command_accepted",
        json!({
            "command_id": start_id,
            "result": {"session_id": SESSION},
        }),
    )));
    StartupCommands {
        subscribe: command(&started, "subscribe")["id"]
            .as_str()
            .expect("the startup subscription id")
            .to_owned(),
        prompt: command(&started, "prompt")["id"]
            .as_str()
            .expect("the first prompt id")
            .to_owned(),
        mcp_query: command(&started, "mcp_servers")["id"]
            .as_str()
            .expect("the startup MCP query id")
            .to_owned(),
    }
}

fn start_with_progress(app: &mut App) -> StartupCommands {
    let startup = start_commands(app);
    app.on_line(commands_testkit::session_line(
        "command_accepted",
        json!({
            "command_id": startup.mcp_query,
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
        "the required stdio server is connecting before it fails"
    );
    startup
}

fn app_after_streamed_failure(failure: &StartFailure) -> App {
    let mut app = app();
    start_with_progress(&mut app);
    app.on_line(commands_testkit::session_line(
        "fiber_exited",
        json!({
            "exit_code": 1,
            "usage": {
                "tokens": {"input": 0, "cache_read": 0, "cache_write": {}, "output": 0},
                "cost": 0.0,
                "subscription_cost": 0.0,
            },
            "error": {"code": failure.code, "message": failure.message},
        }),
    ));

    let notice_lines = app.notices.lines();
    let draft = app.input().expand();
    assert_eq!(
        app.working_line().and_then(|line| line.connecting),
        None,
        "a streamed pre-first-turn exit ends connecting; notices={notice_lines:?}; draft={draft:?}"
    );
    assert!(
        notice_lines.iter().any(|line| matches!(
            line,
            NoticeLine::Notice { code, text, .. }
                if code.name() == failure.code && text == failure.message
        )),
        "the streamed exit error must be shown, got {notice_lines:?}"
    );
    assert_eq!(draft, "Reply ok.");
    app
}

fn assert_enter_retries_the_prompt(app: &mut App) {
    let retry = commands_testkit::sent(app.on_key(Key::Enter, commands_testkit::now()));
    let retry = command(&retry, "prompt");
    assert_eq!(retry["args"]["content"][0]["text"], "Reply ok.");
}

#[test]
fn required_stdio_deadline_failure_ends_connecting_keeps_prompt_and_matches_snapshot() {
    let failure = StartFailure {
        code: "mcp_required_server_failed",
        message: "The required MCP server `required-stdio` failed to start before its startup deadline.",
    };
    let mut app = app_after_streamed_failure(&failure);

    let mut screen = crate::screen::Screen::new(TestBackend::new(80, 24), 80, 24)
        .expect("create the test screen");
    screen
        .draw(&mut app, None)
        .expect("draw the failed-start screen");
    insta::assert_snapshot!(
        "required_mcp_start_failed_80x24",
        crate::view::text(screen.backend().buffer())
    );

    assert_enter_retries_the_prompt(&mut app);
}

#[test]
fn required_stdio_exit_failure_ends_connecting_and_keeps_the_prompt() {
    let failure = StartFailure {
        code: "mcp_required_server_failed",
        message: "The required MCP server `required-stdio` failed to start: process exited.",
    };
    let mut app = app_after_streamed_failure(&failure);
    assert_enter_retries_the_prompt(&mut app);
}

#[test]
fn required_stdio_not_approved_ends_connecting_and_keeps_the_prompt() {
    let failure = StartFailure {
        code: "mcp_server_unapproved",
        message: "The repository requires the MCP server `required-stdio`. Run `fiber approve` in the repository, then start a new session.",
    };
    let mut app = app_after_streamed_failure(&failure);
    assert_enter_retries_the_prompt(&mut app);
}

#[test]
fn rejected_startup_queries_end_progress_and_ignore_a_late_answer() {
    let mut app = app();
    let startup = start_commands(&mut app);
    assert!(
        app.outbox.startup_mcp.is_some(),
        "startup progress is armed while its first query waits"
    );

    app.on_line(commands_testkit::session_line(
        "command_rejected",
        json!({
            "command_id": startup.mcp_query,
            "code": "session_not_found",
            "message": "No such session.",
        }),
    ));
    assert!(
        app.outbox.startup_mcp.is_none(),
        "a rejected progress query ends startup"
    );

    app.on_line(commands_testkit::session_line(
        "command_accepted",
        json!({
            "command_id": startup.mcp_query,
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
        app.outbox.startup_mcp.is_none(),
        "a late MCP answer cannot restart progress after the session ended"
    );
}

#[test]
fn startup_rejection_without_an_exit_keeps_the_hub_notices_and_the_draft() {
    let mut app = app();
    let startup = start_with_progress(&mut app);

    // No streamed exit line: the hub's rejections are the only report.
    app.on_line(commands_testkit::hub_line(
        "command_rejected",
        json!({
            "command_id": startup.subscribe,
            "session_id": SESSION,
            "code": "closing",
            "message": "The session ended before answering",
        }),
    ));
    app.on_line(commands_testkit::hub_line(
        "command_rejected",
        json!({
            "command_id": startup.prompt,
            "code": "session_not_found",
            "message": "No such session.",
        }),
    ));

    let notice_lines = app.notices.lines();
    assert!(app.working_line().is_none(), "startup progress ended");
    assert_eq!(app.input().expand(), "Reply ok.");
    assert!(
        notice_lines.iter().any(|line| matches!(
            line,
            NoticeLine::Notice { code, text, .. }
                if *code == ErrorCode::SessionNotFound && text == "No such session."
        )),
        "the not-found reply remains visible: {notice_lines:?}"
    );
    assert!(
        !notice_lines.iter().any(|line| matches!(
            line,
            NoticeLine::Notice { code, .. }
                if code.name() == "mcp_required_server_failed"
        )),
        "without an exit, no start error can be inferred: {notice_lines:?}"
    );
}
