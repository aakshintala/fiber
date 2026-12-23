# Rewind terminal test preserved for a separate follow-up

This test was removed from the #6431 terminal journey under RULING-6431-1. The ruling keeps the `/rewind` proof in the TUI fold test and says not to retry a terminal `/rewind` test.

The test used a temporary `rewound_session` variant that accepted launch arguments and used keyboard input for the no-summary path. That helper and its existing callers were restored to main in #6431. `wait_for_real_yolo_child_start`, `permission_mode_drawn`, and `show_session_panel` remain shared journey helpers.

```rust
fn parent_session_id(setup: &Setup, child: &str) -> String {
    let path = support::session_dir(setup, child).join("events.jsonl");
    let text = fs::read_to_string(path).unwrap();
    support::complete_lines(&text)
        .iter()
        .find(|line| line["kind"] == "session_started")
        .and_then(|line| line["payload"]["forked_from"]["session_id"].as_str())
        .unwrap()
        .to_owned()
}

#[test]
fn journey_yolo_rewind_child_keeps_mode_in_both_locations() {
    let setup = Setup::new();
    let server = ProviderServer::start([reply("Hi there."), reply("After rewind.")]).unwrap();
    provider_full(&setup, &json!({}), &server, &json!({}));
    show_session_panel(&setup);
    let env = [("FIBER_TEST_FAKE_KEY", "sk-test")];
    let (child, mut run, sent) = rewound_session(&setup, &env, false, &["--yolo"]);
    let parent = parent_session_id(&setup, &child);
    wait_for_real_yolo_child_start(&setup, &child, &parent);
    let rewound = run.wait_screen(sent, "the yolo rewind child", |screen| {
        shows(screen, "⟲") && permission_mode_drawn(screen, "yolo")
    });
    assert!(
        permission_mode_drawn(&rewound, "yolo"),
        "{}",
        rewound.contents
    );

    let prompt = run.write(b"after rewind\r");
    let answer = run.wait_screen(
        prompt,
        "the first rewind-child answer in yolo mode",
        |screen| shows(screen, "After rewind.") && permission_mode_drawn(screen, "yolo"),
    );
    assert!(
        permission_mode_drawn(&answer, "yolo"),
        "{}",
        answer.contents
    );
    quit_terminal(run);
    assert_eq!(
        server.requests().len(),
        2,
        "the parent and rewind child each ran one turn"
    );
}
```
