//! `tools_default` and `tools."<name>".mode` reach the loop's modes: a
//! name's own mode wins over the default whichever layer set either, and a
//! repository sets neither (`docs/configuration.md`, "Keys").

use r#loop::ToolMode;

use super::tool_modes;
use crate::test_support::Rig;

fn modes(rig: &Rig, overrides: &[&str]) -> r#loop::ToolModes {
    tool_modes(&rig.config(overrides))
}

#[test]
fn absent_keys_leave_every_tool_on() {
    let rig = Rig::new("fiber-tool-modes");
    assert_eq!(modes(&rig, &[]), r#loop::ToolModes::default());
}

#[test]
fn the_default_and_each_name_are_read() {
    let rig = Rig::new("fiber-tool-modes");
    assert_eq!(
        modes(&rig, &["tools_default=script_only"]).default,
        ToolMode::ScriptOnly
    );
    let read = modes(
        &rig,
        &[
            "tools_default=off",
            "tools.\"shell\".mode=on",
            "tools.\"mcp__a__b\".mode=off",
            "tools.\"mcp__a__c\".mode=script_only",
        ],
    );
    assert_eq!(read.default, ToolMode::Off);
    assert_eq!(
        read.tools.into_iter().collect::<Vec<_>>(),
        [
            ("mcp__a__b".to_owned(), ToolMode::Off),
            ("mcp__a__c".to_owned(), ToolMode::ScriptOnly),
            ("shell".to_owned(), ToolMode::On)
        ]
    );
}

#[test]
fn a_global_tool_mode_survives_a_run_default_of_off() {
    let rig = Rig::new("fiber-tool-modes");
    std::fs::write(
        rig.home.join("config.json"),
        r#"{"tools": {"shell": {"mode": "on"}}}"#,
    )
    .unwrap();
    let read = modes(&rig, &["tools_default=off"]);
    assert_eq!(read.default, ToolMode::Off);
    assert_eq!(read.tools.get("shell"), Some(&ToolMode::On));
}

#[test]
fn a_repository_sets_neither_key_and_gets_a_notice_for_each() {
    let rig = Rig::new("fiber-tool-modes");
    let fiber = rig.workspace.join(".fiber");
    std::fs::create_dir_all(&fiber).unwrap();
    std::fs::write(
        fiber.join("config.json"),
        r#"{"tools_default": "off", "tools": {"shell": {"mode": "off"}}}"#,
    )
    .unwrap();
    let config = rig.config(Vec::<String>::new());
    assert_eq!(tool_modes(&config), r#loop::ToolModes::default());
    let notices: Vec<&str> = config
        .notices()
        .iter()
        .map(|n| n.message.as_str())
        .collect();
    for key in ["`tools_default`", "`tools.shell.mode`"] {
        assert!(
            notices.iter().any(|message| message.contains(key)),
            "{key}: {notices:?}"
        );
    }
}

#[test]
fn the_project_file_sets_both_keys_and_a_global_tool_mode_still_wins() {
    let rig = Rig::new("fiber-tool-modes");
    let project = rig.home.join("projects/test");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("config.json"),
        r#"{"tools_default": "off", "tools": {"read": {"mode": "on"}}}"#,
    )
    .unwrap();
    std::fs::write(
        rig.home.join("config.json"),
        r#"{"tools": {"shell": {"mode": "on"}}}"#,
    )
    .unwrap();
    let read = modes(&rig, &[]);
    assert_eq!(read.default, ToolMode::Off);
    assert_eq!(
        read.tools.into_iter().collect::<Vec<_>>(),
        [
            ("read".to_owned(), ToolMode::On),
            ("shell".to_owned(), ToolMode::On)
        ]
    );
}
