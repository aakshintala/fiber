//! Binary-level test of opening a session closed through the hub, with
//! the same hub still running (`docs/invocation.md`, "Lifecycle"): from
//! the Home row, `fiber resume <id>` and `fiber continue`.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use std::fs;
use std::path::Path;

use fakes::ProviderServer;
use serde_json::{Value, json};

use crate::support::pty::{Mark, Run};
use crate::support::{self, text_reply, write_json};

const ENV: &[(&str, &str)] = &[("FIBER_TEST_FAKE_KEY", "sk-test")];
const QUIT: &[u8] = b"\x03\x03\r";

fn terminal(setup: &support::Setup, args: &[&str]) -> Run {
    Run::spawn(setup, 120, 32, args, ENV)
}

/// Types `prompt` into the opened session and waits for `reply` and the
/// finished turn, so the session is idle afterwards.
fn prompt(run: &mut Run, prompt: &str, reply: &str) -> Mark {
    let typed = run.write(format!("{prompt}\r").as_bytes());
    run.wait_screen(typed, reply, |grid| grid.contents.contains(reply));
    run.turn_finished(typed)
}

/// Closes the session on screen with `command` and waits for its process
/// to exit.
fn close(setup: &support::Setup, run: &mut Run, command: &str, socket: &Path) -> Mark {
    let typed = run.write(format!("{command}\r").as_bytes());
    let socket = socket.to_owned();
    fakes::wait_until("the closed session to exit", setup.deadline, move || {
        !socket.exists()
    });
    typed
}

/// Leaves the terminal. Reaping it waits for the hub to exit, so the
/// test reaps every run after the last client has left.
fn quit(run: &mut Run) {
    let ended = run.write(QUIT);
    run.wait_screen(ended, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
}

/// Starts `fiber` with `args`, which must open the session showing
/// `earlier`.
fn opened(setup: &support::Setup, args: &[&str], earlier: &str) -> Run {
    let mut run = terminal(setup, args);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let ready = run.ready();
    run.wait_screen(ready, earlier, |grid| grid.contents.contains(earlier));
    run
}

#[test]
fn a_session_closed_through_the_hub_opens_again_while_the_hub_runs() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([
        text_reply("First."),
        text_reply("Second."),
        text_reply("Third."),
        text_reply("Fourth."),
    ])
    .unwrap();
    setup.provider(&server);
    // The first terminal stays connected to the end, so one hub runs
    // throughout and keeps its closed mark.
    let config = setup.home().join("config.json");
    let mut settings: Value = serde_json::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
    settings["hub"] = json!({"idle_exit_ms": 200});
    write_json(&config, &settings);

    // It starts the hub and the session, then closes it.
    let mut first = terminal(&setup, &[]);
    first.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    first.ready();
    prompt(&mut first, "one", "First.");
    let ids = log::started_sessions(&setup.home());
    let [session] = ids.as_slice() else {
        panic!("one session: {}", ids.len());
    };
    let id = session.id.0.clone();
    let socket = setup.session_socket(&id);
    let closed = close(&setup, &mut first, "/close", &socket);

    // The Home row, over the connection that closed it. `/resume` focuses
    // an exited row, so home must list it as one first.
    first.wait_screen(closed, "the row under exited", |grid| {
        grid.contents.contains("exited · 1")
    });
    let listed = first.write(b"/resume\r");
    first.wait_screen(listed, "the exited row focused", |grid| {
        grid.contents.contains("Delete delete")
    });
    let entered = first.write(b"\r");
    first.wait_screen(entered, "the earlier reply", |grid| {
        grid.contents.contains("First.")
    });
    prompt(&mut first, "two", "Second.");
    close(&setup, &mut first, "/stop", &socket);

    // A terminal that opens nothing leaves the session closed.
    let mut list = terminal(&setup, &["resume"]);
    list.wait_screen_any("the session list", |grid| grid.contents.contains("one"));
    quit(&mut list);
    assert!(!socket.exists(), "nobody opened it");

    let mut run = opened(&setup, &["resume", &id], "Second.");
    prompt(&mut run, "three", "Third.");
    close(&setup, &mut run, "/close", &socket);
    quit(&mut run);

    let mut latest = opened(&setup, &["continue"], "Third.");
    prompt(&mut latest, "four", "Fourth.");
    close(&setup, &mut latest, "/close", &socket);
    quit(&mut latest);

    quit(&mut first);
    for terminal in [list, run, latest, first] {
        assert_eq!(terminal.wait().status.code(), Some(0));
    }
    assert_eq!(server.requests().len(), 4, "each prompt ran one turn");
}

/// A forked conversation remains visible after its closed child is reopened
/// in another terminal while the original client keeps the hub alive.
fn reopened_chain(moved: bool) {
    let setup = support::Setup::new();
    support::repo_provider::git_init(&setup.workspace());
    let target = setup.workspace().join("c");
    fs::create_dir(&target).unwrap();
    let ancestor_reply = format!("{}Ancestor answer.", "An earlier paragraph.\n\n".repeat(12));
    let server = ProviderServer::start([
        text_reply(&ancestor_reply),
        text_reply(if moved {
            "Child answer."
        } else {
            "Rewind point answer."
        }),
        text_reply("Child answer."),
    ])
    .unwrap();
    setup.provider(&server);
    let config = setup.home().join("config.json");
    let mut settings: Value = serde_json::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
    settings
        .as_object_mut()
        .unwrap()
        .insert("hub".to_owned(), json!({"idle_exit_ms": 200}));
    write_json(&config, &settings);

    let mut first = terminal(&setup, &[]);
    first.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    first.ready();
    prompt(&mut first, "ancestor message", "Ancestor answer.");
    let sessions = log::started_sessions(&setup.home());
    let [parent] = sessions.as_slice() else {
        panic!("one ancestor session: {}", sessions.len());
    };
    let parent = parent.id.0.clone();
    if moved {
        let changed = first.write(b"/cd c\r");
        first.wait_screen(changed, "the moved child", |grid| {
            grid.contents.contains("nothing restored")
        });
    } else {
        prompt(&mut first, "rewind point", "Rewind point answer.");
        let rewind = first.write(b"/rewind\r");
        first.wait_screen(rewind, "the rewind points", |grid| {
            grid.contents.contains("before: rewind point")
        });
        let opened = first.click_where("the second turn", |grid| {
            grid.text_at("before: rewind point")
        });
        // The turn opens into its boundaries, which moves the Rewind row:
        // find the button only once that is drawn.
        first.wait_screen(opened, "the opened turn", |grid| {
            grid.contents.contains("start of turn")
        });
        let sent = first.click_where("the Rewind button", |grid| {
            let (y, row) = grid
                // settled: click_where locks the frame used to locate the button.
                .rows
                .iter()
                .enumerate()
                .rfind(|(_, row)| row.trim_start().starts_with("Rewind"))?;
            let x = row.find("Rewind")?;
            Some((
                u16::try_from(row[..x].chars().count()).ok()?,
                u16::try_from(y).ok()?,
            ))
        });
        first.wait_screen(sent, "the rewound child", |grid| {
            grid.contents.contains("nothing restored")
        });
    }
    let child_turn = prompt(&mut first, "child message", "Child answer.");
    let sessions = log::started_sessions(&setup.home());
    assert_eq!(sessions.len(), 2);
    let id = sessions
        .iter()
        .find(|s| s.id.0 != parent)
        .unwrap()
        .id
        .0
        .clone();
    scroll_to_ancestor(&mut first, child_turn);
    let socket = setup.session_socket(&id);
    close(&setup, &mut first, "/close", &socket);
    let mut resumed = opened(&setup, &["resume", &id], "Child answer.");
    let ready = resumed.ready();
    scroll_to_ancestor(&mut resumed, ready);
    close(&setup, &mut resumed, "/close", &socket);
    quit(&mut resumed);
    // A fresh reopen with a newly declared blocking hook must offer to
    // install it even though the summary subscription first retries at full.
    let hooks = setup.home().join("config/hooks.json");
    write_json(
        &hooks,
        &json!({"hooks": {"audit": {
            "point": "session_start", "command": "/bin/true", "args": [],
            "timeout": 5000, "on_failure": "blocking"
        }}}),
    );
    let mut offered = terminal(&setup, &["resume", &id]);
    offered.wait_screen_any("the hooks install offer", |grid| {
        grid.contents.contains("Install hooks?") && grid.contents.contains("audit")
    });
    let declined = offered.write(b"\x1b[27u");
    offered.wait_screen(declined, "the declined hooks offer", |grid| {
        !grid.contents.contains("Install hooks?")
    });
    quit(&mut offered);
    quit(&mut first);
    assert_eq!(offered.wait().status.code(), Some(0));
    assert_eq!(resumed.wait().status.code(), Some(0));
    assert_eq!(first.wait().status.code(), Some(0));
}

/// Waits for the completed history count before paging: the first preview
/// can show the child while scrolling is still frozen. The scroll bar is
/// drawn only after the pass ends and the screen unfreezes.
fn scroll_to_ancestor(run: &mut Run, after: Mark) {
    run.wait_screen(
        after,
        "the counted conversation with its first message off-screen",
        |grid| {
            grid.contents.contains("Child answer.")
                && grid.contents.contains('┃')
                && !grid.contents.contains("ancestor message")
        },
    );
    let paged = run.write(b"\x1b[5~\x1b[5~\x1b[5~");
    run.wait_screen(paged, "the ancestor message after Page Up", |grid| {
        grid.contents.contains("ancestor message")
    });
}

#[test]
fn a_closed_rewind_reopens_with_its_ancestor() {
    reopened_chain(false);
}

#[test]
fn a_closed_workspace_move_reopens_with_its_ancestor() {
    reopened_chain(true);
}

/// The Home delete question calls a session that continues the target by the
/// name its own Home row shows, not by its provisional fork name.
#[test]
fn the_delete_question_names_a_prompted_fork_as_home_does() {
    let setup = support::Setup::new();
    support::repo_provider::git_init(&setup.workspace());
    fs::create_dir(setup.workspace().join("c")).unwrap();
    let server = ProviderServer::start([
        text_reply("Parent answer."),
        text_reply("Middle answer."),
        text_reply("Leaf answer."),
    ])
    .unwrap();
    setup.provider(&server);
    let config = setup.home().join("config.json");
    let mut settings: Value = serde_json::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
    settings["hub"] = json!({"idle_exit_ms": 200});
    write_json(&config, &settings);

    let mut run = terminal(&setup, &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    run.ready();
    prompt(&mut run, "parent prompt", "Parent answer.");
    let forked = run.write(b"/fork\r");
    run.wait_screen(forked, "the forked child", |grid| {
        grid.contents.contains("nothing restored")
    });
    prompt(&mut run, "middle prompt", "Middle answer.");
    // A move closes the middle session and continues it in a third one.
    let moved = run.write(b"/cd c\r");
    run.wait_screen(moved, "the moved child", |grid| {
        grid.contents.contains("nothing restored")
    });
    prompt(&mut run, "leaf prompt", "Leaf answer.");
    let closed = run.write(b"/close\r");
    run.wait_screen(closed, "all three exited rows", |grid| {
        grid.contents.contains("exited · 3")
            && grid.contents.contains("middle prompt")
            && grid.contents.contains("leaf prompt")
    });
    let listed = run.write(b"/resume\r");
    run.wait_screen(listed, "an exited row focused", |grid| {
        grid.contents.contains("Delete delete")
    });
    // `/resume` focuses the leaf, the newest row; the middle one is below it.
    run.write(b"\x1b[B");
    let asked = run.write(b"\x1b[3~");
    run.wait_screen(asked, "the question naming both as Home does", |grid| {
        let text = grid
            .contents
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        text.contains("Delete middle prompt (")
            && text.contains("1 session that continues it: leaf prompt (")
    });
    let kept = run.write(b"\x1b[27u");
    run.wait_screen(kept, "the dismissed question", |grid| {
        !grid.contents.contains("that continues it")
    });
    quit(&mut run);
    assert_eq!(run.wait().status.code(), Some(0));
}
