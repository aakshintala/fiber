//! The TUI path for a blocked `before_message` hook: a refused first
//! prompt ends startup progress, keeps its draft and leaves Enter usable.

use serde_json::json;

use crate::app::commands::commands_testkit;
use crate::app::testkit::{SESSION, live};
use crate::keys::Key;

#[test]
fn blocked_before_message_keeps_the_draft_and_allows_the_next_prompt() {
    let mut app = commands_testkit::connected();
    app.set_size(80, 24);
    app.set_now(commands_testkit::now(), 0);

    let start = commands_testkit::sent(commands_testkit::enter(&mut app, "keep this message"));
    assert_eq!(start.len(), 1);
    assert_eq!(start[0]["command"], "start");
    let started = app.on_line(commands_testkit::hub_line(
        "command_accepted",
        json!({
            "command_id": start[0]["id"],
            "result": {"session_id": SESSION},
        }),
    ));
    let commands: Vec<_> = started
        .iter()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("session command"))
        .collect();
    let mcp = commands
        .iter()
        .find(|line| line["command"] == "mcp_servers")
        .expect("the new session starts MCP progress");
    let prompt = commands
        .iter()
        .find(|line| line["command"] == "prompt")
        .expect("the start sends its first prompt");
    app.on_line(commands_testkit::session_line(
        "command_accepted",
        json!({
            "command_id": mcp["id"],
            "result": {"servers": []},
        }),
    ));
    assert!(
        app.working_line().is_some(),
        "a settled MCP query with no starting servers still arms the startup working line"
    );

    app.on_line(commands_testkit::session_line(
        "command_rejected",
        json!({
            "command_id": prompt["id"],
            "code": "hook_failed",
            "message": "blocking before_message failed",
        }),
    ));

    assert!(
        app.working_line().is_none(),
        "the rejected first prompt ended startup progress"
    );
    assert_eq!(app.input().expand(), "keep this message");
    assert!(
        crate::app::testkit::rendered_rows(&app)
            .iter()
            .any(|row| row.contains("blocking before_message failed"))
    );

    let follow_up = commands_testkit::sent(app.on_key(Key::Enter, commands_testkit::now()));
    assert_eq!(follow_up.len(), 1);
    assert_eq!(follow_up[0]["command"], "prompt");
    assert_eq!(
        follow_up[0]["args"]["content"][0]["text"],
        "keep this message"
    );
}

#[test]
fn a_blocked_steer_keeps_the_running_turn_working() {
    let mut app = commands_testkit::attached();
    app.set_size(80, 24);
    app.on_line(live(contract::SessionId(SESSION.to_owned())));
    commands_testkit::turn_starts(&mut app);
    assert!(app.working_line().is_some(), "the session is working");

    let steer = commands_testkit::sent(commands_testkit::enter(&mut app, "keep working"));
    assert_eq!(steer.len(), 1);
    assert_eq!(steer[0]["command"], "steer");
    app.on_line(commands_testkit::session_line(
        "command_rejected",
        json!({
            "command_id": steer[0]["id"],
            "code": "hook_failed",
            "message": "blocking before_message failed",
        }),
    ));

    assert!(
        app.working_line().is_some(),
        "a rejected steer does not end its existing turn"
    );
}
