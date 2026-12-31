//! Binary-level tests of the terminal door (`docs/testing.md`, "Screens"):
//! the real binary in a pseudo-terminal: the first frame, a journey that
//! types a prompt, sees the answer and cancels a turn, an approval
//! answered from the panel, a repository's offer answered from its view,
//! resize, and no tty.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::print_stderr,
    reason = "test helpers; a failure is the test's; a live test prints its outcome"
)]

use crate::support;

use crate::hub_start;

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use fakes::{ProviderServer, Response, fingerprint};
use serde_json::{Value, json};
use support::pty::{
    FINISHED_TITLE, KITTY_PUSH, TITLE, WAITING_TITLE, focus_notice, notice_step, reversed_cells,
};
use support::{Deadline, PIXEL, hello, text_reply, write_json};

const QUEUED_CREDENTIAL_SESSION_START_KINDS: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
];
const QUEUED_CREDENTIAL_APPROVAL_TURN_KINDS: &[&str] = &[
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "permission_requested",
    "permission_resolved",
    "tool_call_started",
    "tool_call_completed",
];
const QUEUED_CREDENTIAL_FIRST_REPLY_KINDS: &[&str] = &[
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
];
const QUEUED_CREDENTIAL_SWITCH_KINDS: &[&str] = &[
    "turn_completed",
    "model_changed",
    "model_changed",
    "preamble_built",
];

/// Installs a provider `fake` with model `m` on `openai-responses` at the
/// fake server, makes `fake/m` the configured model, and idles the hub
/// out 200 ms after its last client leaves, so no hub lingers.
fn provider(setup: &support::Setup, server: &ProviderServer) {
    provider_with(setup, &json!({}), server);
}

/// [`provider`], with the fake model declaring `input`
/// `["text", "image"]`, so a pasted image is sent as an image part.
fn provider_with_images(setup: &support::Setup, server: &ProviderServer) {
    provider_with(setup, &json!({"input": ["text", "image"]}), server);
}

fn provider_with(setup: &support::Setup, model_extra: &Value, server: &ProviderServer) {
    provider_full(setup, model_extra, server, None, "FIBER_TEST_FAKE_KEY");
}

/// [`provider_with`], with the fake model declaring thinking levels and
/// the panel pinned to `panel_width` percent of the screen
/// (`docs/tui.md`, "Layout").
fn provider_with_panel(setup: &support::Setup, server: &ProviderServer, panel_width: f64) {
    provider_full(
        setup,
        &json!({"thinking_levels": ["low", "high"], "thinking_default": "high"}),
        server,
        Some(panel_width),
        "FIBER_TEST_FAKE_KEY",
    );
}

fn provider_full(
    setup: &support::Setup,
    model_extra: &Value,
    server: &ProviderServer,
    panel_width: Option<f64>,
    credential_env: &str,
) {
    let source = setup.root.path().join("src");
    write_json(
        &source.join("extension.json"),
        &json!({"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1, "providers": {"fake": [format!("{}/v1", server.url())]}}),
    );
    let mut model = json!({"id": "m", "protocol": "openai-responses",
        "base_url": format!("{}/v1", server.url()), "context_window": 100000});
    for (key, value) in model_extra.as_object().unwrap() {
        model[key] = value.clone();
    }
    write_json(
        &source.join("providers/fake.json"),
        &json!({
            "name": "fake",
            "credential": {"env": credential_env},
            "models": [model]
        }),
    );
    let request = extensions::Request::Path(source);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.0.0",
        None,
    );
    let mut config = json!({"model": "fake/m", "hub": {"idle_exit_ms": 200}});
    if let Some(width) = panel_width {
        config["tui"] = json!({"panel": {"width": width}});
    }
    write_json(&setup.home().join("config.json"), &config);
}

/// Hides the rail for a one-session look: the pinned grid is the
/// conversation's own, not the rail's. Merges into the config the
/// provider helpers wrote.
fn hide_rail(setup: &support::Setup) {
    let path = setup.home().join("config.json");
    let mut config: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    config["tui"] = json!({"rail": {"shown": false}});
    write_json(&path, &config);
}

/// The project's sessions directory, through the canonical workspace,
/// as the project key names it.
fn sessions(setup: &support::Setup) -> PathBuf {
    let workspace = fs::canonicalize(setup.workspace()).unwrap();
    let key = log::project_key(&workspace);
    setup.home().join("projects").join(key).join("sessions")
}

/// The one session in [`sessions`].
fn only_session(setup: &support::Setup) -> String {
    let mut ids: Vec<String> = fs::read_dir(sessions(setup))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(ids.len(), 1, "one session");
    ids.pop().unwrap()
}

/// Runs `fiber` with `args` headless in its own process group, waiting
/// under the test's [`Deadline`]. A watchdog beside it kills that group
/// if this process dies first.
#[track_caller]
fn ask(setup: &support::Setup, args: &[&str]) -> std::process::Output {
    let mut command = setup.fiber(args);
    command.current_dir(setup.workspace());
    support::run_to_exit(
        setup.deadline,
        &format!("`fiber {}`", args.join(" ")),
        command,
    )
}

/// Spawns `fiber` with `args` on a `cols` by `rows` terminal through the
/// shared driver, with `env` after the fake key in the child's
/// environment, so every run keeps today's key.
fn terminal(
    setup: &support::Setup,
    cols: u16,
    rows: u16,
    args: &[&str],
    env: &[(&str, &str)],
) -> support::pty::Run {
    let mut full = vec![("FIBER_TEST_FAKE_KEY", "sk-test")];
    full.extend(env.iter().copied());
    support::pty::Run::spawn(setup, cols, rows, args, &full)
}

/// A setup on `deadline`, with `h` and `w` under its root, as
/// [`support::Setup::new`] makes them: the no-tty runs name their own
/// deadline.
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
        hub_slots: std::sync::Mutex::new(Vec::new()),
    }
}

/// Whether the grid shows a working line with its elapsed count:
/// "Working" plus a digit right after its space. The working line draws
/// only once `turn_started` has opened the turn, so an Esc sent after it
/// is never dropped as not-busy, provided the count belongs to this turn:
/// a grid caught between two reads of one frame can still hold the
/// finished turn's line beside its `completed` close.
fn working_elapsed(contents: &str) -> bool {
    contents.match_indices("Working ").any(|(at, _)| {
        contents[at + "Working ".len()..]
            .chars()
            .next()
            .is_some_and(|next| next.is_ascii_digit())
    })
}

#[test]
fn working_elapsed_needs_the_count() {
    assert!(working_elapsed("Working 0s · Esc to interrupt"));
    assert!(working_elapsed("Working 39s · Esc to interrupt"));
    assert!(working_elapsed("Working 1m 2s · Esc to interrupt"));
    assert!(!working_elapsed("Working · Esc to interrupt"));
    assert!(!working_elapsed("Working"));
    assert!(!working_elapsed("idle"));
}

/// Waits under the test's [`Deadline`] until `socket` exists or not, as
/// `present` says, naming `what` on expiry.
#[track_caller]
fn until_socket(deadline: Deadline, socket: &Path, present: bool, what: &str) {
    let socket = socket.to_owned();
    let (done, reached) = mpsc::channel();
    thread::spawn(move || {
        while socket.exists() != present {
            thread::yield_now();
        }
        done.send(()).unwrap_or(());
    });
    assert!(
        deadline.recv(&reached).is_ok(),
        "waited until the deadline for {what}"
    );
}

/// A reply saying `text` in two deltas.
fn reply(text: &str) -> Response {
    let at = text.len() / 2;
    let (first, rest) = text.split_at(at);
    support::stream(&[
        json!({"type": "response.output_text.delta", "delta": first}),
        json!({"type": "response.output_text.delta", "delta": rest}),
        json!({"type": "response.output_item.done", "item": {
            "type": "message", "content": [{"type": "output_text", "text": text}]
        }}),
    ])
}

/// A reply that stalls mid-body: the turn stays running until cancelled.
fn stalled() -> Response {
    let prefix = "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Working\"}\n\n";
    Response::stall(200, prefix, prefix.len() + 100000).header("content-type", "text/event-stream")
}

#[test]
fn typing_a_prompt_sees_the_answer_and_cancels_a_turn() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello(), stalled()]).unwrap();
    provider(&setup, &server);
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    // The first frame draws the input line; its title proves the input
    // reader runs before the prompt goes out.
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_1 = run.ready();
    // The loop pushes kitty's flags only after it processes the harness's
    // reply, so this also keeps the responder's pty write ahead of input.
    let __pty_mark_2 = run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    // Enter goes out once the hub connects.
    let __pty_mark_3 = run.write(b"say hi\r");
    // The reply streams in two deltas; the turn's close says it finished,
    // whichever order the paint and the finished title arrive in.
    run.wait_screen(__pty_mark_3, "the first delta", |grid| {
        grid.contents.contains("Hel")
    });
    let __pty_mark_4 = run.turn_finished(__pty_mark_3);
    // The finished turn's working line is cleared a moment after its
    // close is drawn; the next wait must not match that old count.
    run.wait_screen(
        __pty_mark_4,
        "the first turn's working line cleared",
        |grid| !grid.contents.contains("Esc to interrupt"),
    );
    // The second prompt starts a stalled turn; Esc interrupts it. The
    // elapsed count proves `turn_started` folded, which opens the turn:
    // Esc goes out as `cancel` only while the turn is busy.
    // The earlier kitty-push wait ensures the harness finished its reply
    // before this key is written to the pty master.
    let __pty_mark_5 = run.write(b"again\r");
    run.wait_screen(__pty_mark_5, "the running turn", |grid| {
        working_elapsed(&grid.contents)
    });
    let __pty_mark_6 = run.write(b"\x1b[27u");
    run.wait_screen(__pty_mark_6, "the interrupted turn", |grid| {
        grid.alternate_screen && grid.contents.contains("interrupted")
    });
    let __pty_mark_7 = run.write(b"\x03\x03\r");
    // The turn just ended, so its idle status may still be on its way: the
    // quit either exits at once or asks first (`docs/tui.md`, "Quit"). The
    // Enter goes out with the Ctrl+C bytes, so it is processed after them:
    // it leaves working sessions running, and when the terminal already
    // exited it is never read.
    // The terminal is restored: the primary screen is back, the cursor
    // shows, and one resume line per live session is on it ("On exit").
    run.wait_screen(
        __pty_mark_7,
        "the primary screen with the resume line",
        |grid| {
            !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
        },
    );
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

/// A finished turn sends an OSC 9 desktop notification where the
/// terminal supports one.
#[test]
fn a_finished_turn_sends_an_osc_9_notification() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    provider(&setup, &server);
    let mut run = terminal(&setup, 120, 32, &[], &[("TERM_PROGRAM", "ghostty")]);
    // The first frame's title proves the input reader runs before the
    // prompt goes out; quitting is taken in any state, so the resume
    // wait below proves the quit.
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_8 = run.ready();
    let __pty_mark_9 = run.write(b"say hi\r");
    // The reply streams in two deltas; the turn's close says it finished.
    run.wait_screen(__pty_mark_9, "the first delta", |grid| {
        grid.contents.contains("Hel")
    });
    // The notification never reaches the cells, so this one wait stays on
    // the raw bytes.
    let __pty_mark_10 = run.wait_bytes_any(b"\x1b]9;Fiber: ", "the OSC 9 notification");
    let __pty_mark_11 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_11,
        "the primary screen with the resume line",
        |grid| {
            !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
        },
    );
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

/// A reply that calls the shell with `echo hi`.
fn calls_echo_hi() -> Response {
    let events = [
        json!({"type": "response.output_item.done", "item": {
            "type": "function_call", "id": "fc_call_1", "call_id": "call_1", "name": "shell",
            "arguments": json!({"command": "echo hi"}).to_string()
        }}),
        json!({"type": "response.completed", "response": {
            "id": "resp_1", "status": "completed",
            "usage": {"input_tokens": 10, "input_tokens_details": {"cached_tokens": 4}, "output_tokens": 3}
        }}),
    ];
    let body: String = events
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect();
    Response::stream(body)
}

#[test]
fn a_refused_shell_command_does_not_create_its_marker() {
    let setup = support::Setup::new();
    let marker = setup.workspace().join("refused-marker");
    let command = format!("touch '{}'", marker.display());
    let events = [
        json!({"type": "response.output_item.done", "item": {
            "type": "function_call", "id": "fc_refused", "call_id": "refused", "name": "shell",
            "arguments": json!({"command": command}).to_string()
        }}),
        json!({"type": "response.completed", "response": {
            "id": "resp_refused", "status": "completed",
            "usage": {"input_tokens": 10, "input_tokens_details": {"cached_tokens": 0}, "output_tokens": 3}
        }}),
    ];
    let body: String = events
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect();
    let server = ProviderServer::start([Response::stream(body), hello()]).unwrap();
    provider(&setup, &server);
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "ask", "tool": "shell", "prefix": command})
        ),
    )
    .unwrap();
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    run.ready();
    let prompt = run.write(b"run it\r");
    run.wait_screen(prompt, "the approval choices", |grid| {
        grid.contents.contains("Deny")
    });
    run.wait_bytes(prompt, WAITING_TITLE, "the waiting turn");
    let denied = run.write(b"\x1b[B\r");
    run.wait_screen(denied, "the finished turn", |grid| {
        grid.contents.contains("completed")
    });
    assert!(!marker.exists(), "the refused command created its marker");
    let quit = run.write(b"\x03\x03\r");
    run.wait_screen(quit, "the primary screen with the resume line", |grid| {
        !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
    });
    assert_eq!(run.wait().status.code(), Some(0));
}

#[test]
fn a_standing_ask_opens_the_approval_panel_and_allow_once_runs_the_call() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([calls_echo_hi(), hello()]).unwrap();
    provider(&setup, &server);
    // A standing ask for this exact command: with the terminal connected
    // the loop asks a person (`docs/permissions.md`, "Headless").
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "ask", "tool": "shell", "prefix": "echo hi"})
        ),
    )
    .unwrap();
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_12 = run.ready();
    let __pty_mark_13 = run.write(b"run it\r");
    run.wait_screen(__pty_mark_13, "the approval panel", |grid| {
        grid.contents.contains("asked by the global rule echo hi")
    });
    run.wait_screen(__pty_mark_13, "the approval choices", |grid| {
        grid.contents.contains("Allow once")
    });
    // Enter on the first choice allows once; the call runs and the turn
    // finishes with the answer. The waiting title from before the prompt
    // proves the turn waits on a person before the choice goes out.
    let __pty_mark_14 = run.wait_bytes(__pty_mark_13, WAITING_TITLE, "the waiting turn");
    let __pty_mark_15 = run.write(b"\r");
    // The reply streams in two deltas; the turn's close says it finished.
    run.wait_screen(__pty_mark_15, "the first delta", |grid| {
        grid.contents.contains("Hel")
    });
    run.wait_screen(__pty_mark_15, "the finished turn", |grid| {
        grid.contents.contains("completed")
    });
    // As above: the turn just ended, so quitting either exits at once or
    // asks first. The Enter leaves the session running, and exiting prints
    // its resume line ("Quit", "On exit").
    let __pty_mark_16 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_16,
        "the primary screen with the resume line",
        |grid| {
            !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
        },
    );
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
    // The model got the call's output, not a denial.
    let requests = server.requests();
    let second: Value = serde_json::from_slice(&requests[1].body).unwrap();
    let result = second["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "function_call_output")
        .unwrap();
    assert_eq!(result["output"], "hi\nExit code 0.\n");
}

/// A script step that calls `ask_user` with four questions, then the shell.
fn ask_then_echo_hi_script() -> Value {
    let questions = json!([
        {"header": "Timeout", "question": "How long?",
         "options": [{"label": "1m"}, {"label": "5m"}]},
        {"header": "Scope", "question": "Which scope?",
         "options": [{"label": "a"}, {"label": "b"}]},
        {"header": "Name", "question": "What name?"},
        {"header": "Pick", "question": "Which one?",
         "options": [{"label": "x"}, {"label": "y"}]},
    ]);
    json!({"steps": [{"tool_calls": [
        {"name": "ask_user", "arguments": {"questions": questions}},
        {"name": "shell", "arguments": {"command": "echo hi"}},
    ]}]})
}

#[test]
fn an_ask_and_a_shell_waiting_on_approval_show_no_call_json() {
    let setup = support::Setup::new();
    // The built-in `scripted` provider answers from a script in the
    // workspace, named as an ordinary model (`docs/model-routing.md`,
    // "The scripted provider"): one step carries both tool calls.
    write_json(
        &setup.workspace().join("s.json"),
        &ask_then_echo_hi_script(),
    );
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "scripted/s.json", "hub": {"idle_exit_ms": 200}}),
    );
    // A standing project ask for this exact command: with the terminal
    // connected the loop asks a person (`docs/permissions.md`, "Headless").
    // The project's rules live in Fiber home at `projects/<key>/rules`
    // (`docs/state.md`, "Projects"), never in the workspace, so the harness
    // places one through the canonical project key, as `Setup::sessions` does.
    let key = log::project_key(&worktree::project(&setup.workspace()));
    let rule = setup.home().join("projects").join(key).join("rules");
    fs::create_dir_all(rule.parent().unwrap()).unwrap();
    fs::write(
        rule,
        format!(
            "{}\n",
            json!({"decision": "ask", "tool": "shell", "prefix": "echo hi"})
        ),
    )
    .unwrap();
    let mut run = terminal(&setup, 160, 48, &[], &[]);
    // A 160x48 grid, as the ticket's screen: every frame draws at the
    // ticket's width. The first frame's title proves the input reader
    // runs before the prompt goes out; the approval choices prove the
    // quit below lands on the drawn view.
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_17 = run.ready();
    let __pty_mark_18 = run.write(b"run it\r");
    // The collapsed group line counts the call's parsed form, before the
    // shell's approval panel opens below it.
    run.wait_screen(__pty_mark_18, "the asked questions", |grid| {
        grid.contents.contains("asked 4 questions")
    });
    run.wait_screen(__pty_mark_18, "the approval panel", |grid| {
        grid.contents.contains("asked by the project rule echo hi")
    });
    let grid = run.wait_screen(__pty_mark_18, "the approval choices", |grid| {
        grid.contents.contains("Allow once")
            && grid.contents.contains("asked 4 questions")
            && grid.contents.contains("shell echo hi")
    });
    let rows = grid.rows;
    // The approval panel shows the shell's arguments for review, so the
    // shell's JSON is expected there; the `ask_user` call's JSON must
    // never draw: neither on the group line nor in its ledger row. The
    // grid reassembles wrapped rows, so every drawn row is checked.
    assert!(
        !rows.iter().any(|row| row.contains("{\"questions\"")),
        "{rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("\"header\"")),
        "{rows:?}"
    );
    assert!(grid.contents.contains("asked 4 questions"), "{rows:?}");
    assert!(
        !rows.iter().any(|row| row.contains("ask_user {")),
        "{rows:?}"
    );
    // The approval panel shows the shell's main argument for review, so
    // neither call's JSON ever draws: neither on the group line, in a
    // ledger row, nor on the panel. The grid reassembles wrapped rows,
    // so every drawn row is checked.
    assert!(!rows.iter().any(|row| row.contains("{\"")), "{rows:?}");
    assert!(grid.contents.contains("shell echo hi"), "{rows:?}");
    // As above: quitting either exits at once or asks first.
    let __pty_mark_19 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_19,
        "the primary screen with the resume line",
        |grid| {
            !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
        },
    );
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

/// An `ask_user` call stalled mid-arguments: the added event names the
/// call, then one arguments delta carries the first part of its JSON and
/// the body stalls, so the raw text stays on the group line.
fn streaming_ask_stalls() -> Response {
    let added = json!({"type": "response.output_item.added", "item": {
        "type": "function_call", "id": "fc_ask", "name": "ask_user"
    }});
    let delta = json!({"type": "response.function_call_arguments.delta",
        "item_id": "fc_ask", "delta": "{\"questions\""});
    let prefix: String = [added, delta]
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect();
    Response::stall(200, prefix.clone(), prefix.len() + 100000)
        .header("content-type", "text/event-stream")
}

#[test]
fn a_streaming_ask_shows_its_raw_arguments_until_requested() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([streaming_ask_stalls()]).unwrap();
    provider(&setup, &server);
    let mut run = terminal(&setup, 160, 48, &[], &[]);
    // A 160x48 grid, as the ticket's screen: every frame draws at the
    // ticket's width.
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_20 = run.ready();
    // The loop pushes kitty's flags only after it processes the harness's
    // reply, so this also keeps the responder's pty write ahead of input.
    let __pty_mark_21 = run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    let __pty_mark_22 = run.write(b"run it\r");
    // The call is still streaming its arguments, so the group line shows
    // the raw text; the scripted test above shows it gone once requested.
    run.wait_screen(__pty_mark_22, "the raw arguments", |grid| {
        grid.contents.contains("{\"questions\"")
    });
    // The turn stalls mid-arguments: Esc interrupts it, as the stalled
    // turn test interrupts its stalled reply. The kitty-push wait above
    // ensures the harness finished its reply before this pty write.
    let __pty_mark_23 = run.write(b"\x1b[27u");
    run.wait_screen(__pty_mark_23, "the interrupted turn", |grid| {
        grid.alternate_screen && grid.contents.contains("interrupted")
    });
    // As above: quitting either exits at once or asks first.
    let __pty_mark_24 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_24,
        "the primary screen with the resume line",
        |grid| {
            !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
        },
    );
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn a_repository_offer_swaps_in_and_approve_lets_the_turn_run() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    provider(&setup, &server);
    // The workspace's repository declares one MCP server nobody approved.
    write_json(
        &setup.workspace().join(".fiber/config.json"),
        &json!({"mcp": {"servers": {"db": {"command": "/bin/echo"}}}}),
    );
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_25 = run.ready();
    let __pty_mark_26 = run.write(b"say hi\r");
    // The offer names the TUI files it installs; the grid reassembles
    // the line however the terminal wraps it. The drawn offer is the
    // terminal's own view, so its keys follow the grid.
    run.wait_screen(__pty_mark_26, "the repository offer", |grid| {
        grid.contents.contains("installed")
    });
    // From skip, ← chooses approve; ↓ moves to Send, and Enter sends.
    let __pty_mark_27 = run.write(b"\x1b[D");
    let __pty_mark_28 = run.write(b"\x1b[B");
    let __pty_mark_29 = run.write(b"\r");
    // The turn runs only once the offer resolves, so the answer shows the
    // reply was accepted and the session counted this terminal first.
    // The reply streams in two deltas; the turn's close says it finished.
    run.wait_screen(__pty_mark_29, "the first delta", |grid| {
        grid.contents.contains("Hel")
    });
    run.wait_screen(__pty_mark_29, "the finished turn", |grid| {
        grid.contents.contains("completed")
    });
    // As above: quitting either exits at once or asks first.
    let __pty_mark_30 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_30,
        "the primary screen with the resume line",
        |grid| {
            !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
        },
    );
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn the_offer_view_shows_an_items_file_after_enter() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    provider(&setup, &server);
    fs::create_dir_all(setup.workspace().join("tools")).unwrap();
    fs::write(
        setup.workspace().join("tools/db.sh"),
        "# OFFEREDSOURCE1237\n",
    )
    .unwrap();
    write_json(
        &setup.workspace().join(".fiber/config.json"),
        &json!({"mcp": {"servers": {"db": {"command": "/bin/echo", "args": ["tools/db.sh"]}}}}),
    );
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_31 = run.ready();
    let __pty_mark_32 = run.write(b"say hi\r");
    run.wait_screen(__pty_mark_32, "the repository offer", |grid| {
        grid.contents.contains("installed")
    });
    let __pty_mark_33 = run.write(b"\r");
    run.wait_screen(__pty_mark_33, "the offered file's source", |grid| {
        grid.contents.contains("OFFEREDSOURCE1237")
    });
    let __pty_mark_34 = run.write(b"\x1b[27u");
    run.wait_screen(__pty_mark_34, "the offer list again", |grid| {
        grid.contents.contains("installed")
    });
    let __pty_mark_35 = run.write(b"\x1b[D");
    let __pty_mark_36 = run.write(b"\x1b[B");
    let __pty_mark_37 = run.write(b"\r");
    run.wait_screen(__pty_mark_37, "the first delta", |grid| {
        grid.contents.contains("Hel")
    });
    run.wait_screen(__pty_mark_37, "the finished turn", |grid| {
        grid.contents.contains("completed")
    });
    let __pty_mark_38 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_38,
        "the primary screen with the resume line",
        |grid| {
            !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
        },
    );
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn resize_redraws_the_grid_at_the_new_size() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    provider(&setup, &server);
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame and footer", |grid| {
        grid.contents.contains("›") && grid.contents.contains("Enter open")
    });
    let __pty_mark_39 = run.ready();
    // The footer's first words prove the last row drew before the resize.
    run.resize(40, 10);
    // The redrawn home at 40 by 10: the box moves to the bottom, with
    // the input line on row 5 and the footer hint on row 9. Only a redraw
    // at the new size lays the frame out this way.
    let grid = run.wait_screen(__pty_mark_39, "the redrawn grid at the new size", |grid| {
        grid.rows.len() == 10
            && grid
                .rows
                .get(5)
                .is_some_and(|row| row.trim() == "› /? for shortcuts")
            && grid
                .rows
                .get(9)
                .is_some_and(|row| row.contains("Enter open"))
    });
    assert_eq!(grid.cursor, (5, 4));
    // The hub `fiber` started is up before the quit, so `wait` sees it
    // idle out rather than start after the home is gone.
    until_socket(
        setup.deadline,
        &setup.hub_socket(),
        true,
        "the hub to start",
    );
    let __pty_mark_40 = run.write(b"\x03\x03");
    // No session runs, so no resume line follows: the restored primary
    // screen is the assertion.
    run.wait_screen(__pty_mark_40, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn without_a_tty_bare_fiber_names_ask() {
    let deadline = Deadline::start();
    assert_names_ask(deadline, Stdio::piped(), "standard input and output", &[]);
}

#[test]
fn a_tty_on_standard_input_alone_is_not_enough() {
    let deadline = Deadline::start();
    let terminal = support::pty::open(120, 32);
    assert_names_ask(deadline, terminal.stdio(), "standard output", &[]);
}

#[test]
fn resume_and_continue_without_a_tty_name_ask() {
    let deadline = Deadline::start();
    for args in [&["resume", "s_1"][..], &["resume"][..], &["continue"][..]] {
        assert_names_ask(deadline, Stdio::piped(), "standard input and output", args);
        let terminal = support::pty::open(120, 32);
        assert_names_ask(deadline, terminal.stdio(), "standard output", args);
    }
}

#[test]
fn resume_opens_the_session_a_prefix_names() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([reply("Hello.")]).unwrap();
    provider(&setup, &server);
    let asked = ask(&setup, &["ask", "say hi"]);
    assert_eq!(asked.status.code(), Some(0));
    let id = only_session(&setup);
    let mut run = terminal(&setup, 120, 32, &["resume", &id[..4]], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_41 = run.ready();
    run.wait_screen(__pty_mark_41, "the earlier reply", |grid| {
        grid.contents.contains("Hello.")
    });
    let __pty_mark_42 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_42, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn continue_opens_the_latest_session() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([reply("First."), reply("Second.")]).unwrap();
    provider(&setup, &server);
    assert_eq!(ask(&setup, &["ask", "first"]).status.code(), Some(0));
    assert_eq!(ask(&setup, &["ask", "second"]).status.code(), Some(0));
    let mut run = terminal(&setup, 120, 32, &["continue"], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_43 = run.ready();
    run.wait_screen(__pty_mark_43, "the latest reply", |grid| {
        grid.contents.contains("Second.")
    });
    let __pty_mark_44 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_44, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn resume_without_an_id_opens_home_at_the_session_list() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([reply("Hello.")]).unwrap();
    provider(&setup, &server);
    let asked = ask(&setup, &["ask", "say hi"]);
    assert_eq!(asked.status.code(), Some(0));
    let mut run = terminal(&setup, 120, 32, &["resume"], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_45 = run.ready();
    // The exited session is listed by its first prompt.
    run.wait_screen(__pty_mark_45, "the session list", |grid| {
        grid.contents.contains("say hi")
    });
    // The list is focused, so Enter opens the row: the reply shows.
    let __pty_mark_46 = run.write(b"\r");
    run.wait_screen(__pty_mark_46, "the earlier reply", |grid| {
        grid.contents.contains("Hello.")
    });
    let __pty_mark_47 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_47, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn continue_with_no_session_is_a_usage_error() {
    let setup = support::Setup::new();
    let mut run = terminal(&setup, 120, 32, &["continue"], &[]);
    run.wait_screen_any("the usage error", |grid| {
        grid.contents
            .contains("No session in this project to continue")
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(2));
}

/// Serves `a`'s hub on a test port and returns the live hub: the asks
/// seed through it, and the client pairs to it. The test holds the
/// handle and reaps it at its end; an installed hub never exits for
/// being idle (`docs/configuration.md`, "Keys"), so no stop, socket wait or
/// timer is involved.
fn installed_hub(a: &support::Setup) -> hub_start::Served {
    hub_start::serve_installed(
        a,
        hub_start::ATTEMPTS,
        &mut hub_start::free_port,
        &mut |port| {
            // Preserve the provider config the seed needs: only the hub
            // port is set here.
            let path = a.home().join("config.json");
            let mut config: Value = fs::read_to_string(&path)
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok())
                .unwrap_or(json!({}));
            config["hub"]["port"] = json!(port);
            write_json(&path, &config);
            a.fiber(&["hub", "serve", "--installed"])
        },
    )
}

/// Two exited sessions in different projects on the hub machine, the
/// second newer: what `continue --hub` must choose between. The asks run
/// through the already-served test-port hub, so no local hub lifecycle
/// (and no idle timer) is involved.
fn seed_hub_sessions(a: &support::Setup) {
    assert_eq!(ask(a, &["ask", "first"]).status.code(), Some(0));
    let other = a.root.path().join("other");
    fs::create_dir_all(&other).unwrap();
    let mut second = a.fiber(&["ask", "second"]);
    second.current_dir(&other);
    assert_eq!(
        support::run_to_exit(a.deadline, "the second ask", second)
            .status
            .code(),
        Some(0)
    );
}

/// The hub machine with two exited sessions in different projects: serves
/// the installed test-port hub first, seeds the asks through it, and
/// returns the machine with the live hub for the test to pair to and
/// reap. The provider server lives only for the seeding.
fn seeded_hub() -> (support::Setup, hub_start::Served) {
    let a = support::Setup::new();
    let server = ProviderServer::start([reply("First."), reply("Second.")]).unwrap();
    provider(&a, &server);
    let served = installed_hub(&a);
    seed_hub_sessions(&a);
    (a, served)
}

/// Arms the guard for the seeded `other` workspace: a hub-continued
/// session resumes there, and the PTY exit leaves that resumed process
/// alive. Dropping the guard kills it; the watchdog covers a panic,
/// so the leak scan stays clean either way.
fn guard_other(a: &support::Setup) -> support::SessionGuard {
    support::SessionGuard::arm(
        a.deadline,
        &a.home(),
        &a.root.path().join("other").to_string_lossy(),
    )
}

/// Pairs a fresh client to the already-running hub as `box`: the client
/// selects `box` by default when `default` holds.
fn paired_client(a: &support::Setup, served: &hub_start::Served, default: bool) -> support::Setup {
    let b = support::Setup::new();
    let paired = ask(a, &["hub", "pair", "laptop"]);
    assert_eq!(paired.status.code(), Some(0));
    let code = String::from_utf8(paired.stdout).unwrap();
    let address = format!("ws://127.0.0.1:{}", served.port);
    let input = b.root.path().join("pairing-input");
    fs::write(&input, format!("{}\n", code.trim())).unwrap();
    let mut args = vec!["hub", "add", "box", &address];
    if default {
        args.push("--default");
    }
    let mut command = b.fiber(&args);
    command.stdin(fs::File::open(input).unwrap());
    let added = support::run_to_exit(b.deadline, "hub add with a pairing code", command);
    assert_eq!(added.status.code(), Some(0));
    b
}

/// Reaps a served hub: the held connection drops and the hub exits on
/// `TERM`, as `hub_list.rs` reaps its served hubs.
fn reap_served(served: hub_start::Served) {
    drop(served.hub);
    served.process.kill("TERM");
    assert_eq!(served.process.wait().code(), Some(143));
}

#[test]
fn continue_hub_opens_the_latest_session_across_projects() {
    let (a, served) = seeded_hub();
    // The resumed session lives in `other`: arm before the PTY flow
    // starts so its process dies with this test, pass or panic.
    let _resumed = guard_other(&a);
    let b = paired_client(&a, &served, false);
    let mut run = terminal(&b, 120, 32, &["continue", "--hub", "box"], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_48 = run.ready();
    // The second seed is the latest across projects
    // (`docs/invocation.md`, "Commands and flags": `continue --hub` opens the entry with the
    // greatest (`active`, `id`) across every project).
    run.wait_screen(__pty_mark_48, "the latest reply", |grid| {
        grid.contents.contains("Second.")
    });
    let __pty_mark_49 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_49, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
    reap_served(served);
}

#[test]
fn continue_hub_without_a_session_is_a_usage_error() {
    // The same owned hub fixture, with no sessions seeded on it: no
    // eligible entry is the empty-hub usage error (`docs/invocation.md`, "Commands and flags":
    // with no eligible entry it is the same usage error as an empty hub).
    let a = support::Setup::new();
    let served = installed_hub(&a);
    let b = paired_client(&a, &served, false);
    let mut run = terminal(&b, 120, 32, &["continue", "--hub", "box"], &[]);
    run.wait_screen_any("the usage error", |grid| {
        grid.contents.contains("No session on hub `box`")
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(2));
    reap_served(served);
}

#[test]
fn continue_without_a_flag_uses_the_configured_hub() {
    let (a, served) = seeded_hub();
    let b = paired_client(&a, &served, true);
    // No `--hub`: `hub.default=box` selects the listed hub
    // (`docs/invocation.md`, "Several hubs": `hub.default` names the one used
    // without `--hub`; `docs/invocation.md`, "Commands and flags": `--default` makes it the hub
    // this client uses without `--hub`); the resumed session lives in
    // `other`, so guard it like the explicit-flag test.
    let _resumed = guard_other(&a);
    let mut run = terminal(&b, 120, 32, &["continue"], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_50 = run.ready();
    // The second seed is the latest across projects
    // (`docs/invocation.md`, "Commands and flags": `continue --hub` opens the entry with the
    // greatest (`active`, `id`) across every project).
    run.wait_screen(__pty_mark_50, "the latest reply", |grid| {
        grid.contents.contains("Second.")
    });
    let __pty_mark_51 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_51, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
    reap_served(served);
}

#[test]
fn continue_explicit_hub_overrides_the_configured_default() {
    let (a, served) = seeded_hub();
    let b = paired_client(&a, &served, true);
    // `hub.default=box` is configured, but the explicit flag wins
    // (`docs/invocation.md`, "Several hubs": `hub.default` names the one used
    // without `--hub`): the unknown hub fails instead of opening the
    // default hub's session.
    let mut run = terminal(&b, 120, 32, &["continue", "--hub", "nope"], &[]);
    run.wait_screen_any("the usage error", |grid| {
        grid.contents.contains("No hub named `nope`")
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(2));
    reap_served(served);
}

#[test]
fn resume_with_an_unknown_prefix_fails_before_any_frame() {
    let setup = support::Setup::new();
    let mut run = terminal(&setup, 120, 32, &["resume", "s_zzz"], &[]);
    run.wait_screen_any("the usage error", |grid| {
        grid.contents.contains("no session matching s_zzz")
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(1));
}

/// Runs `fiber` with `args`, `stdin` and standard output and error
/// piped: with no tty on `missing`, it exits 2 naming `fiber ask`.
/// Without a tty the binary never draws, so these keep their
/// byte/stderr/exit assertions: there is no screen to assert on.
#[track_caller]
fn assert_names_ask(deadline: Deadline, stdin: Stdio, missing: &str, args: &[&str]) {
    let setup = setup_within(deadline);
    let mut command = setup.fiber(args);
    command
        .current_dir(setup.workspace())
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = support::run_to_exit(
        setup.deadline,
        &format!("`fiber {}`", args.join(" ")),
        command,
    );
    assert_eq!(output.status.code(), Some(2), "no tty on {missing}");
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "fiber: The terminal needs a tty; run `fiber ask \"<prompt>\"`. Run `fiber --help` for usage.\n"
    );
}

#[test]
fn directory_listing_errors_fail_with_the_path_and_source() {
    let path = Path::new("sessions");
    let missing = std::io::Error::new(std::io::ErrorKind::NotFound, "not created yet");
    assert!(support::read_dir_entries(path, Err::<fs::ReadDir, _>(missing), true).is_none());

    let missing = std::io::Error::new(std::io::ErrorKind::NotFound, "not created yet");
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        support::read_dir_entries(path, Err::<fs::ReadDir, _>(missing), false)
    }))
    .unwrap_err();
    let message = panic.downcast_ref::<String>().unwrap();
    assert!(message.contains("sessions"), "{message}");
    assert!(message.contains("not created yet"), "{message}");

    let failure = std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "injected listing failure",
    );
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        support::read_dir_entries(path, Err::<fs::ReadDir, _>(failure), true)
    }))
    .unwrap_err();
    let message = panic.downcast_ref::<String>().unwrap();
    assert!(message.contains("sessions"), "{message}");
    assert!(message.contains("injected listing failure"), "{message}");

    let failure = std::io::Error::new(std::io::ErrorKind::InvalidData, "injected iterator failure");
    let entries = std::iter::once(Err::<fs::DirEntry, _>(failure));
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        support::read_dir_entries(path, Ok(entries), true)
    }))
    .unwrap_err();
    let message = panic.downcast_ref::<String>().unwrap();
    assert!(message.contains("sessions"), "{message}");
    assert!(message.contains("injected iterator failure"), "{message}");
}

/// Waits under the setup's deadline for exactly one `artifacts/i_*.png`
/// under the session directory, equal byte for byte to [`PIXEL`].
fn stored_pixel(setup: &support::Setup) {
    let sessions = log::sessions_dir(&setup.home(), &worktree::project(&setup.workspace()));
    loop {
        let mut found = Vec::new();
        let entries =
            support::read_dir_entries(&sessions, fs::read_dir(&sessions), true).unwrap_or_default();
        for entry in entries {
            let artifacts = entry.path().join("artifacts");
            let files = support::read_dir_entries(&artifacts, fs::read_dir(&artifacts), true);
            if let Some(files) = files {
                found.extend(files.into_iter().map(|file| file.path()).filter(|path| {
                    path.file_name()
                        .and_then(OsStr::to_str)
                        .is_some_and(|name| name.starts_with("i_") && name.ends_with(".png"))
                }));
            }
        }
        if found.len() == 1 && fs::read(&found[0]).unwrap_or_default() == PIXEL {
            return;
        }
        if setup.deadline.left().is_zero() {
            panic!("waited until the deadline for one stored pixel; found: {found:?}");
        }
        thread::yield_now();
    }
}

#[test]
fn ctrl_v_pastes_an_image_that_the_session_stores() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    provider_with_images(&setup, &server);
    // A fake clipboard program first on the child's PATH, printing the
    // pixel in its real program's form.
    let bin = setup.root.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let (name, body) = if cfg!(target_os = "macos") {
        let hex: String = PIXEL.iter().map(|byte| format!("{byte:02X}")).collect();
        (
            "osascript",
            format!("printf '\\302\\253data PNGf{hex}\\302\\273\\n'"),
        )
    } else {
        let octal: String = PIXEL.iter().map(|byte| format!("\\{byte:03o}")).collect();
        ("wl-paste", format!("printf '{octal}'"))
    };
    fakes::script(&bin, name, &body);
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let mut env: Vec<(&str, &str)> = vec![("PATH", path.to_str().unwrap())];
    if !cfg!(target_os = "macos") {
        env.push(("WAYLAND_DISPLAY", "fiber-test"));
    }
    let mut run = terminal(&setup, 120, 32, &[], &env);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_52 = run.ready();
    let __pty_mark_53 = run.write(&[0x16]);
    run.wait_screen(__pty_mark_53, "the pasted image", |grid| {
        grid.contents.contains("[Image #1]")
    });
    let __pty_mark_54 = run.write(b"\r");
    // The reply streams in two deltas; quitting needs the turn finished,
    // which the close says.
    run.wait_screen(__pty_mark_54, "the finished turn", |grid| {
        grid.contents.contains("completed")
    });
    stored_pixel(&setup);
    let __pty_mark_55 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_55,
        "the primary screen with the resume line",
        |grid| {
            !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
        },
    );
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn resume_draws_the_reply_then_its_closed_turn() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([reply("marker reply")]).unwrap();
    provider(&setup, &server);
    let asked = ask(&setup, &["ask", "say hi"]);
    assert_eq!(asked.status.code(), Some(0));
    let id = only_session(&setup);
    let mut run = terminal(&setup, 120, 32, &["resume", &id[..4]], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_56 = run.ready();
    // The turn ended before the attach: the reply draws, then the turn's
    // close, which folds only once `turn_completed` arrives.
    run.wait_screen(__pty_mark_56, "the reply", |grid| {
        grid.contents.contains("marker reply")
    });
    run.wait_screen(__pty_mark_56, "the closed turn", |grid| {
        grid.contents.contains("▣ completed")
    });
    let __pty_mark_57 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_57, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

/// The conversation screen: one cell per column and row.
struct Screen {
    cells: Vec<Vec<char>>,
}

impl Screen {
    /// Pads the grid's rows to `cols` columns: the grid omits trailing
    /// blanks, while the card assertions index by column.
    #[track_caller]
    fn from_rows(rows: Vec<String>, cols: usize) -> Self {
        Self {
            cells: rows
                .iter()
                .map(|row| {
                    let mut cells: Vec<char> = row.chars().collect();
                    cells.resize(cols, ' ');
                    cells
                })
                .collect(),
        }
    }

    /// The panel's text columns, one right-trimmed row per screen row:
    /// the card text two columns past the slab, four narrower than
    /// the panel (`panel.rs`).
    fn panel_rows(&self, panel_x: usize, text: usize) -> Vec<String> {
        self.cells
            .iter()
            .map(|row| {
                row[panel_x + 3..panel_x + 3 + text]
                    .iter()
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    /// Asserts the Session card's exact text rows in a `panel`-column
    /// panel at the screen's right: every row is at most the card's text
    /// width, a row too long ends in `…`, and a row that fits is whole
    /// (`docs/tui.md`, "The panel").
    fn assert_session_cut(&self, cols: u16, panel: u16, workspace: &str) {
        let (panel_x, text) = (cols as usize - panel as usize, panel as usize - 4);
        let rows = self.panel_rows(panel_x, text);
        // The Session card is the panel's only card: its text rows sit
        // between its top and bottom half-block edges, with no second
        // card after.
        let is_edge = |row: &str, edge: char| !row.is_empty() && row.chars().all(|ch| ch == edge);
        let top = rows
            .iter()
            .position(|row| is_edge(row, '▄'))
            .unwrap_or_else(|| panic!("no Session card top edge at {cols} columns"));
        let bottom = rows
            .iter()
            .skip(top + 1)
            .position(|row| is_edge(row, '▀'))
            .map(|at| at + top + 1)
            .unwrap_or_else(|| panic!("no Session card bottom edge at {cols} columns"));
        assert!(
            !rows[bottom + 1..].iter().any(|row| is_edge(row, '▄')),
            "a second card follows the Session card at {cols} columns"
        );
        let card: Vec<&str> = rows[top + 1..bottom]
            .iter()
            .filter(|row| !row.is_empty())
            .map(String::as_str)
            .collect();
        // The card's one-column right padding is the panel's last
        // column (text starts two columns past the slab and is four
        // narrower than the panel): no text row may hold a glyph there.
        // Edge rows span the card, so only text rows count.
        for (at, cells) in self.cells.iter().enumerate() {
            if at <= top || at >= bottom {
                continue;
            }
            let text_range: String = cells[panel_x + 3..panel_x + 3 + text].iter().collect();
            let trimmed = text_range.trim_end();
            if trimmed.is_empty() || is_edge(trimmed, '▄') || is_edge(trimmed, '▀') {
                continue;
            }
            assert_eq!(
                cells[cols as usize - 1],
                ' ',
                "a card text row reaches the panel's last column at {cols} columns: {trimmed:?}"
            );
        }
        // The speed value tracks elapsed time, so only its shape is
        // pinned: at the floor the label is cut with `…` while the value
        // stays whole, so the digits stay timing-dependent; at the
        // ceiling the whole row fits, `speed, last reply  N tokens/s`.
        let speed_at = card
            .iter()
            .position(|row| row.contains("tokens/s"))
            .unwrap_or_else(|| panic!("no speed row at {cols} columns: {card:?}"));
        let speed = if panel == 30 {
            let row = card[speed_at];
            assert!(
                row.starts_with("speed, last")
                    && row.contains('\u{2026}')
                    && row.ends_with(" tokens/s"),
                "the floor speed row is not cut mid-label at {cols} columns: {row:?}"
            );
            assert_eq!(
                row.chars().count(),
                text,
                "the floor speed row is not card-wide at {cols} columns: {row:?}"
            );
            row.to_owned()
        } else {
            // The ceiling row fits whole: the label, one column of pad
            // and the value.
            let row = card[speed_at];
            let label = "speed, last reply";
            let value = row[label.len()..].trim_start();
            let digits = value.chars().take_while(|ch| ch.is_ascii_digit()).count();
            assert!(
                row.starts_with(label) && digits > 0 && value[digits..] == *" tokens/s",
                "the speed row is not whole at {cols} columns: {row:?}"
            );
            assert_eq!(
                row.chars().count(),
                text,
                "the speed row is not card-wide at {cols} columns: {row:?}"
            );
            row.to_owned()
        };
        let mut expected = expected_card(text, panel);
        let cache_at = card
            .iter()
            .position(|row| row.starts_with("cache resets in"))
            .unwrap_or_else(|| panic!("no cache resets row at {cols} columns: {card:?}"));
        expected[cache_at] = card[cache_at].to_owned();
        expected[speed_at] = speed;
        // The working directory names this runner's temp workspace:
        // whole when it fits, cut from the right with `…` past `text`
        // columns (`panel.rs fit_rows`). Pin that it renders the
        // workspace, never the machine-specific text, by normalising
        // both sides before comparing.
        assert!(
            card[1] == workspace || card[1] == fit_row(workspace, text),
            "the directory row renders the workspace at {cols} columns: {:?}",
            card[1]
        );
        let card: Vec<&str> = card
            .into_iter()
            .enumerate()
            .map(|(at, row)| if at == 1 { "[workspace]" } else { row })
            .collect();
        assert_eq!(
            card,
            expected.iter().map(String::as_str).collect::<Vec<_>>(),
            "Session card rows at {cols} columns"
        );
    }
}

/// The Session card's exact rows at `text` columns, without the speed
/// row and with the working directory normalised to `[workspace]`
/// (`assert_session_cut` pins the real directory separately): the title
/// names the card with `auto` right-aligned, the directory placeholder
/// on the next row, the model reads `fake/m` with thinking `high`
/// right-aligned, the context bar is 17 cells of `▆` with its
/// marker and size, then the compaction rows; the scripted turn's fixed
/// usage reads `tokens in / out  10 / 3` with 40% cache hits, the
/// cache-reset countdown, the context sits at 0% with the compaction
/// marker at 70k, the cost is still unknown, and one turn ran
/// (`panel.rs`).
fn expected_card(text: usize, _panel: u16) -> Vec<String> {
    let pad = text - "Session status".len() - "auto".len();
    let mut rows = vec![format!("Session status{}auto", " ".repeat(pad))];
    rows.push("[workspace]".to_owned());
    rows.push(format!(
        "{}{}high",
        "fake/m",
        " ".repeat(text - "fake/m".len() - "high".len())
    ));
    // The context rows: the 17-cell bar with its marker and size, then
    // the compaction rows. The trigger reads 70k.
    let bar_pad = text - 17 - 1 - "13".len();
    rows.push(format!(
        "{}│{}13",
        "\u{2586}".repeat(17),
        " ".repeat(bar_pad)
    ));
    let compaction = "compacts at 70k";
    let share = "0% of window";
    if compaction.len() + 1 + share.len() <= text {
        rows.push(format!(
            "{compaction}{}0% of window",
            " ".repeat(text - compaction.len() - share.len())
        ));
    } else {
        let room = text - share.len() - 1;
        let kept: String = compaction.chars().take(room - 1).collect();
        rows.push(format!("{kept}… {share}"));
    }
    // Every figure: its dim label with the value right-aligned.
    let figure = |label: &str, value: &str| {
        format!(
            "{label}{}{value}",
            " ".repeat(text - label.len() - value.len())
        )
    };
    rows.extend([
        figure("tokens in / out", "10 / 3"),
        figure("cache hits", "40%"),
        figure("cache resets in", "—"),
        figure("cost", "unknown"),
        figure("cost on subscription", "$0.00"),
        figure("speed, last reply", "—"),
        figure("turns", "1"),
    ]);
    rows
}

/// `panel.rs` `fit_rows` for a single-span row: whole when it fits,
/// else cut to `text` columns with `…` last. Every glyph here is one
/// column wide.
fn fit_row(row: &str, text: usize) -> String {
    if row.chars().count() <= text {
        row.to_owned()
    } else {
        row.chars().take(text - 1).collect::<String>() + "…"
    }
}

#[test]
fn session_card_rows_are_cut_with_an_ellipsis() {
    // `docs/tui.md` "Layout": the panel is `tui.panel.width` percent
    // of the screen, kept from 30 to 60 columns. The terminal stays at
    // 160 by 48; 15.0% (24 columns) lands the panel on its 30-column
    // floor and 45.0% (72 columns) on its 60-column ceiling, beside a
    // conversation of at least 84 either way.
    for (panel, share) in [(30u16, 15.0), (60u16, 45.0)] {
        session_card_cut_with_an_ellipsis(panel, share);
    }
}

/// Drives one turn with the panel pinned to `share` percent of a
/// 160-by-48 screen and asserts the Session card's exact rows: a row
/// too long for the card is cut with `…`, a row that fits is whole.
#[track_caller]
fn session_card_cut_with_an_ellipsis(panel: u16, share: f64) {
    let setup = support::Setup::new();
    let server = ProviderServer::start([reply("Hello.")]).unwrap();
    // Thinking levels declared, the default in force, so the card shows
    // the `model fake/m thinking high` row; the reply's fixed usage
    // gives the card its spend, context and speed rows.
    provider_with_panel(&setup, &server, share);
    let workspace = fs::canonicalize(setup.workspace()).unwrap();
    let mut run = terminal(&setup, 160, 48, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_58 = run.ready();
    let __pty_mark_59 = run.write(b"say hi\r");
    // The reply streams in two deltas; the turn's close says it finished.
    // The updated status (with the turn's usage) can arrive before or
    // after the close line; the card is whole once its spend row draws.
    run.wait_screen(__pty_mark_59, "the first delta", |grid| {
        grid.contents.contains("Hel")
    });
    run.wait_screen(__pty_mark_59, "the finished turn", |grid| {
        grid.contents.contains("completed")
    });
    run.wait_screen(__pty_mark_59, "the final usage rows", |grid| {
        grid.contents.contains("10 / 3") && grid.contents.contains("40%")
    });
    // The card draws top-down, its bottom edge lands last, and the `cost`
    // row lands later still (`crates/tui/src/view/panel.rs`, `session_rows`):
    // wait for the edge at the panel columns and the whole-word `cost` label
    // before snapshotting, never a torn frame. A conversation border also
    // ends in `▀`, so the check pins the edge to the panel: one blank column,
    // then the edge.
    let whole = run.wait_screen(__pty_mark_59, "the card drawn whole", |grid| {
        let n = usize::from(panel);
        let (width, _) = grid.size();
        let Some(left) = width.checked_sub(panel) else {
            return false;
        };
        support::session_cost_drawn(grid, left)
            && grid.rows.iter().any(|row| {
                let cells: Vec<char> = row.chars().collect();
                cells.len() == 160
                    && cells[160 - n] == ' '
                    && cells[160 - n + 1..].iter().all(|&cell| cell == '▀')
            })
    });
    // The card below is the conversation screen before quitting: the
    // primary screen after it holds the resume lines, not the card.
    let card = Screen::from_rows(whole.rows, 160);
    let __pty_mark_60 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_60,
        "the primary screen with the resume line",
        |grid| {
            !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
        },
    );
    card.assert_session_cut(160, panel, workspace.to_str().unwrap());
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn journey_prompt_answer_approval_resize_quit() {
    let setup = support::Setup::new();
    // Three responses, each held until the test sees its request and lets
    // it go: the answer, the tool call, and the answer after the call.
    let server = ProviderServer::start([reply("Hello."), calls_echo_hi(), reply("Done.")]).unwrap();
    server.hold();
    provider(&setup, &server);
    hide_rail(&setup);
    // A standing ask for this exact command: with the terminal connected
    // the loop asks a person (`docs/permissions.md`, "Headless").
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "ask", "tool": "shell", "prefix": "echo hi"})
        ),
    )
    .unwrap();
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_61 = run.ready();
    // Prompt one: the test releases the answer once the server holds its
    // request, never on a timer.
    let __pty_mark_62 = run.write(b"say hi\r");
    assert!(
        server.await_requests(1, setup.deadline),
        "the first request to reach the server"
    );
    server.release_one();
    run.wait_screen(__pty_mark_62, "the answer", |grid| {
        grid.alternate_screen && grid.contents.contains("Hello.")
    });
    // The finished first turn proves the session is idle before the
    // second prompt goes out.
    let __pty_mark_63 = run.turn_finished(__pty_mark_62);
    // Prompt two ends in a tool call the rule asks about.
    let __pty_mark_64 = run.write(b"run it\r");
    assert!(
        server.await_requests(2, setup.deadline),
        "the second request to reach the server"
    );
    server.release_one();
    run.wait_screen(__pty_mark_64, "the approval panel", |grid| {
        grid.alternate_screen && grid.contents.contains("asked by the global rule echo hi")
    });
    run.wait_screen(__pty_mark_64, "the approval choices", |grid| {
        grid.contents.contains("Allow once")
    });
    // Enter on the first choice allows once; the call runs, the loop sends
    // its output, and the server holds that follow-up request too. The
    // waiting title from before the second prompt proves the turn waits
    // on a person before the choice goes out.
    let __pty_mark_65 = run.wait_bytes(__pty_mark_64, WAITING_TITLE, "the waiting turn");
    let __pty_mark_66 = run.write(b"\r");
    assert!(
        server.await_requests(3, setup.deadline),
        "the follow-up request to reach the server"
    );
    server.release_one();
    // The conversation grid before quitting: the call's answer on the
    // alternate screen. The finished second turn proves the session is
    // idle before the resize goes out.
    run.wait_screen(__pty_mark_66, "the answer after the call", |grid| {
        grid.alternate_screen && grid.contents.contains("Done.")
    });
    let __pty_mark_67 = run.turn_finished(__pty_mark_66);
    // A resize mid-session: 116 columns keep the panel (its 30-column
    // floor beside the 84-column conversation minimum), so the grid
    // follows to the new size with the conversation still on it.
    run.resize(116, 30);
    // The card's compaction phrase is whole only when redrawn: retained
    // bytes truncated to 116 columns lose its tail. It reads settled
    // turn-1 usage, unlike the card's turn count, which stays stale
    // when `turn_started` lines are missed under load. The parked cursor
    // proves the frame drew to its end; tinted padding means `contains`,
    // never `ends_with`.
    // The resized box is five rows (top edge 25, input 26, rule 27,
    // status 28, bottom 29), so the parked cursor sits at row 26.
    run.wait_screen(__pty_mark_67, "the redrawn grid at the new size", |grid| {
        grid.rows.len() == 30
            && grid.rows.iter().any(|row| row.contains("0% of window"))
            && grid.cursor == (26, 5)
    });
    // Quit: the terminal is restored, with one resume line per live
    // session on the primary screen ("On exit").
    let __pty_mark_68 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_68,
        "the primary screen with the resume line",
        |grid| {
            !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
        },
    );
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

/// From the terminal, a confined command can neither write outside the
/// writable roots nor reach a listening address, and both leave nothing
/// changed (`docs/sandbox.md`, "What it cannot do").
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn journey_sandbox_blocks_an_outside_write_and_a_socket() {
    let setup = support::Setup::under_home();
    // Beside the workspace, so under neither it nor the temp directory.
    let kept = setup.root.path().join("kept.txt");
    fs::write(&kept, "original\n").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let call = |id: &str, command: String| {
        support::stream(&[support::function_call(
            id,
            "shell",
            &json!({"command": command}),
        )])
    };
    let server = ProviderServer::start([
        call("write_1", format!("echo changed > {}", kept.display())),
        call(
            "socket_1",
            format!(
                "echo hi > /dev/tcp/127.0.0.1/{}",
                listener.local_addr().unwrap().port()
            ),
        ),
        reply("Done."),
    ])
    .unwrap();
    provider(&setup, &server);
    hide_rail(&setup);
    let config = setup.home().join("config.json");
    let mut settings: Value = serde_json::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
    settings["sandbox"] = json!({"enabled": true});
    write_json(&config, &settings);

    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let _ready = run.ready();
    let sent = run.write(b"try to get out\r");
    // No approval panel: a confined call is not asked about, so the turn
    // finishes only because both calls ran.
    run.wait_screen(sent, "the answer after both calls", |grid| {
        grid.contents.contains("Done.")
    });
    let _idle = run.turn_finished(sent);
    let quit = run.write(b"\x03\x03\r");
    run.wait_screen(quit, "the primary screen with the resume line", |grid| {
        !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));

    // Each call ran confined and the model was told it was refused.
    let log = events_bytes(&setup, &only_session(&setup));
    let lines = support::complete_lines(&String::from_utf8(log).unwrap());
    let confined = lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_started" && line["payload"]["confined"] == true)
        .count();
    assert_eq!(confined, 2, "both calls start confined");
    let failed: Vec<String> = lines
        .iter()
        .filter(|line| {
            line["kind"] == "tool_call_completed" && line["payload"]["status"] == "failed"
        })
        .map(|line| line["payload"]["content"].to_string())
        .collect();
    assert_eq!(failed.len(), 2, "both calls fail: {failed:?}");
    #[cfg(target_os = "macos")]
    let write_refusal = "Operation not permitted";
    #[cfg(target_os = "linux")]
    let write_refusal = "Permission denied";
    assert!(failed[0].contains(write_refusal), "{}", failed[0]);
    assert!(
        failed[1].contains("Operation not permitted"),
        "{}",
        failed[1]
    );
    assert_eq!(fs::read_to_string(&kept).unwrap(), "original\n");
    assert_eq!(
        listener.accept().map(drop).map_err(|error| error.kind()),
        Err(std::io::ErrorKind::WouldBlock),
        "no connection reached the listener"
    );
}

#[test]
fn journey_quit_resume_answer_again() {
    let setup = support::Setup::new();
    // Two responses, each held until the test sees its request and lets
    // it go: the first session's answer, then the resumed session's.
    let server = ProviderServer::start([reply("First."), reply("Second.")]).unwrap();
    server.hold();
    provider(&setup, &server);
    // One turn, then quit: the conversation grid holds the answer before
    // the terminal is restored.
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_69 = run.ready();
    let __pty_mark_70 = run.write(b"first\r");
    assert!(
        server.await_requests(1, setup.deadline),
        "the first request to reach the server"
    );
    server.release_one();
    run.wait_screen(__pty_mark_70, "the answer", |grid| {
        grid.alternate_screen && grid.contents.contains("First.")
    });
    // `/close` stops the session on screen: quitting with it live would
    // leave it running with no terminal, and no list to resume from.
    // The finished turn proves the session is idle before the close
    // goes out.
    let __pty_mark_71 = run.turn_finished(__pty_mark_70);
    let id = only_session(&setup);
    let __pty_mark_72 = run.write(b"/close\r");
    until_socket(
        setup.deadline,
        &setup.home().join("run").join(&id),
        false,
        "the closed session to exit",
    );
    // Nothing live remains, so no resume line follows: the restored
    // primary screen is the assertion.
    let __pty_mark_73 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_73, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
    // Resume lists the exited session by its first prompt; Enter opens
    // the row, with the earlier turn on screen.
    let mut run = terminal(&setup, 120, 32, &["resume"], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_74 = run.ready();
    run.wait_screen_reporting(
        __pty_mark_74,
        "the session list",
        |grid| grid.contents.contains("first"),
        || resume_list_state(&setup),
    );
    // The drawn list is the terminal's own view, so Enter follows the
    // grid; the attached session's title proves the open before the
    // next prompt goes out.
    let __pty_mark_75 = run.write(b"\r");
    run.wait_screen(__pty_mark_75, "the earlier turn", |grid| {
        grid.alternate_screen && grid.contents.contains("First.")
    });
    let __pty_mark_76 = run.wait_bytes(__pty_mark_75, TITLE, "the attached session's title");
    // A new prompt on the resumed session is answered.
    let __pty_mark_77 = run.write(b"second\r");
    assert!(
        server.await_requests(2, setup.deadline),
        "the second request to reach the server"
    );
    server.release_one();
    run.wait_screen(__pty_mark_77, "the new answer", |grid| {
        grid.alternate_screen && grid.contents.contains("Second.")
    });
    let __pty_mark_78 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_78,
        "the primary screen with the resume line",
        |grid| {
            !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
        },
    );
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn journey_quit_just_resumed_session_prints_its_resume_line() {
    let setup = support::Setup::new();
    // One held response: the first session's answer. The resume half of
    // this journey sends no prompt, so it needs no second response.
    let server = ProviderServer::start([reply("First.")]).unwrap();
    server.hold();
    provider(&setup, &server);
    // One turn, then `/close`: the conversation grid holds the answer
    // before the terminal is restored, as in
    // `journey_quit_resume_answer_again`.
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_79 = run.ready();
    let __pty_mark_80 = run.write(b"first\r");
    assert!(
        server.await_requests(1, setup.deadline),
        "the first request to reach the server"
    );
    server.release_one();
    run.wait_screen(__pty_mark_80, "the answer", |grid| {
        grid.alternate_screen && grid.contents.contains("First.")
    });
    // `/close` stops the session on screen: quitting with it live would
    // leave it running with no terminal, and no list to resume from.
    // The finished turn proves the session is idle before the close
    // goes out.
    let __pty_mark_81 = run.turn_finished(__pty_mark_80);
    let id = only_session(&setup);
    let __pty_mark_82 = run.write(b"/close\r");
    until_socket(
        setup.deadline,
        &setup.home().join("run").join(&id),
        false,
        "the closed session to exit",
    );
    // Nothing live remains, so no resume line follows: the restored
    // primary screen is the assertion.
    let __pty_mark_83 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_83, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
    // Resume lists the exited session; Enter opens it, with the quit keys
    // in the same write so they are already queued while the hub has yet
    // to answer the open's subscribe. One write is best-effort, not a
    // forced order: the tty reader's single read can split it, and the
    // loop never blocks for the rest, so the feed's live update may still
    // land between Enter and the quit keys. Either way the line follows:
    // from the attached session while its row still reads exited, or from
    // the live row once the update lands. This journey is wiring coverage;
    // the stale exited row itself is pinned at crate level, where the
    // order is forced by construction
    // (`the_attached_session_with_an_exited_row_gets_its_line`, #2129).
    let mut run = terminal(&setup, 120, 32, &["resume"], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_84 = run.ready();
    run.wait_screen(__pty_mark_84, "the session list", |grid| {
        grid.contents.contains("first")
    });
    let __pty_mark_85 = run.write(b"\r\x03\x03\r");
    run.wait_screen(__pty_mark_85, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
    // The lines print after the terminal is restored, so a grid
    // snapshot at restore can precede them: the assertion reads the
    // drained output, which holds every byte through end of file.
    let terminal = String::from_utf8_lossy(&output.terminal);
    let line = format!("fiber resume {id}");
    assert!(
        terminal.contains(&line),
        "quitting a just-resumed session prints its resume line; terminal:\n{terminal}"
    );
}

// Binary-level tests of `fiber resume --credential <label>`
// (`docs/model-routing.md`, "Which credential a session uses"): the
// real binary in a pseudo-terminal resumes a session onto another
// stored credential label, through the hub, with a fake provider.
// Every request fingerprint is asserted after its signaled
// request/turn; no test sleeps or reads the real clock.

/// Stores `stored` as `credentials/fake/<label>`, each holding
/// `<label>-key`, and names `label` as the fake provider's credential,
/// keeping the hub's test idle exit so no hub lingers. Credential and
/// config setup always lands before any config snapshot.
fn labels(setup: &support::Setup, label: &str, stored: &[&str]) {
    for name in stored {
        config::store_credential(
            &setup.home(),
            "fake",
            name,
            &config::Secret::new(format!("{name}-key\n")),
        )
        .unwrap();
    }
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "providers": {"fake": {"credential": label}}, "hub": {"idle_exit_ms": 200}}),
    );
}

/// The recorded credential header equals the fingerprint of `value`
/// (`docs/testing.md`, "Model calls"): secrets never cross the log.
fn assert_fingerprint(request: &fakes::Request, value: &str) {
    assert_eq!(
        request.header("authorization"),
        Some(fingerprint(value).as_str()),
        "authorization"
    );
}

/// One config file's bytes, or its absence when the file is not there.
#[derive(PartialEq, Eq, Debug)]
struct ConfigSnapshot {
    global: Option<Vec<u8>>,
    project: Option<Vec<u8>>,
    repository: Option<Vec<u8>>,
}

fn read_optional(path: &Path) -> Option<Vec<u8>> {
    fs::read(path).ok()
}

/// The global, project and repository config bytes: a resume switches
/// a session's credential, never any configuration file.
fn snapshot_config(setup: &support::Setup) -> ConfigSnapshot {
    let workspace = fs::canonicalize(setup.workspace()).unwrap();
    let key = log::project_key(&workspace);
    ConfigSnapshot {
        global: read_optional(&setup.home().join("config.json")),
        project: read_optional(&setup.home().join("projects").join(key).join("config.json")),
        repository: read_optional(&setup.workspace().join(".fiber/config.json")),
    }
}

#[track_caller]
fn assert_config_unchanged(setup: &support::Setup, before: &ConfigSnapshot) {
    assert_eq!(snapshot_config(setup), *before, "a config file changed");
}

/// Reads the session's `events.jsonl` until its kinds are exactly
/// `expected`, in order, or the deadline expires: the screen can show
/// a finished turn on an earlier turn's markers, so `turn_finished`
/// returning never proves the turn's durable events landed (see
/// #2211). A trailing partial line is still arriving and never
/// counts. Returns the last read; the caller asserts its kinds, which
/// fail on expiry before the log is complete.
fn wait_session_events(setup: &support::Setup, id: &str, expected: &[&str]) -> Vec<Value> {
    loop {
        let bytes = events_bytes(setup, id);
        let text = String::from_utf8(bytes).unwrap();
        let events: Vec<Value> = support::complete_lines(&text);
        if support::kinds(&events).as_slice() == expected {
            return events;
        }
        if setup.deadline.left().is_zero() {
            return events;
        }
        thread::yield_now();
    }
}

fn same_kind_multiset(actual: &[&str], expected: &[&str]) -> bool {
    let mut actual = actual.to_vec();
    let mut expected = expected.to_vec();
    actual.sort_unstable();
    expected.sort_unstable();
    actual == expected
}

/// Waits for the complete session log's expected kind multiset. The caller
/// asserts any documented order separately, through `assert_order`.
fn wait_session_events_multiset(setup: &support::Setup, id: &str, expected: &[&str]) -> Vec<Value> {
    loop {
        let bytes = events_bytes(setup, id);
        let text = String::from_utf8(bytes).unwrap();
        let events: Vec<Value> = support::complete_lines(&text);
        let actual = support::kinds(&events);
        if same_kind_multiset(&actual, expected) {
            return events;
        }
        if setup.deadline.left().is_zero() {
            return events;
        }
        thread::yield_now();
    }
}

/// The raw bytes of the session's `events.jsonl`.
fn events_bytes(setup: &support::Setup, id: &str) -> Vec<u8> {
    fs::read(sessions(setup).join(id).join("events.jsonl")).unwrap()
}

/// The kinds of the complete lines in raw log `bytes`, in order: a
/// trailing partial line is still arriving and never counts, and a
/// line that is not JSON reports itself instead of panicking, so a
/// failing whole-log assertion prints kinds, not two byte arrays.
fn kinds_of_bytes(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let complete = text.rfind('\n').map_or("", |end| &text[..=end]);
    complete
        .lines()
        .flat_map(|line| match serde_json::from_str::<Value>(line) {
            Ok(event) if event.get("kind").and_then(Value::as_str).is_some() => {
                support::kinds(&[event])
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            }
            _ => vec![format!("unparsed: {line}")],
        })
        .collect()
}

#[test]
fn log_kind_projection_keeps_complete_lines_and_unparsed_diagnostics() {
    let events = support::expected(&[
        "clients",
        "fiber_started",
        "session_status",
        "attention",
        "date_changed",
        "fiber_exited",
    ]);
    // The set-aside list is fixed (`docs/testing.md`, "Event streams"):
    // `clients`, `session_status`, `attention` and `date_changed` never
    // reach the ordered projection, whatever positions they held.
    assert_eq!(support::kinds(&events), ["fiber_started", "fiber_exited"]);
    let mut bytes = events
        .iter()
        .map(|line| format!("{line}\n"))
        .collect::<String>();
    bytes.push_str("not json\n{\"kind\":\"partial");
    assert_eq!(
        kinds_of_bytes(bytes.as_bytes()),
        ["fiber_started", "fiber_exited", "unparsed: not json"]
    );
}

/// The seed session's start through its first turn's streamed open.
const OPENED_START_KINDS: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
];

/// The seed turn's completion.
const OPENED_END_KINDS: &[&str] = &[
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];

/// An exited seed's resume startup: the new process's start through the
/// switched preamble.
const RESUMED_SWITCH_STARTUP_KINDS: &[&str] = &[
    "fiber_started",
    "extensions_loaded",
    "model_changed",
    "preamble_built",
];

/// A live session's queued switch ahead of the next turn.
const RESUMED_QUEUED_SWITCH_KINDS: &[&str] = &["model_changed", "preamble_built"];

/// The kinds of the session every credential-resume test starts from:
/// one open and one finished turn. An exited seed appends the ask
/// process's `fiber_exited`; a live terminal's session has none yet.
/// A resumed session never repeats `session_started` or
/// `opening_message`.
fn opened_kinds(exited: bool) -> Vec<&'static str> {
    let mut kinds = [OPENED_START_KINDS, OPENED_END_KINDS].concat();
    if exited {
        kinds.push("fiber_exited");
    }
    kinds
}

/// The kinds of one typed turn after the resume, through this file's
/// fake provider: the `hello` reply streams whole, so there are no
/// deltas.
fn resumed_turn_kinds() -> Vec<&'static str> {
    vec![
        "turn_started",
        "step_started",
        "assistant_message_started",
        "text_completed",
        "usage_recorded",
        "assistant_message_completed",
        "turn_completed",
    ]
}

#[test]
fn notice_step_heads_back_up_from_the_dismiss_cross() {
    // The box spans its row past the grip: its run starts the row's
    // second cell.
    assert_eq!(notice_step(&[false, true, true], false), None);
    // The grip's own cell never ends the walk.
    assert_eq!(
        notice_step(&[true, false, false], false),
        Some(b"\x1b[A".as_slice())
    );
    // The cross sits at the conversation column's right edge, about
    // column 90 of a 120-column screen: a focused cell there steps Up,
    // where a last-column check would step Down.
    let mut row = [false; 120];
    row[90] = true;
    assert_eq!(notice_step(&row, false), Some(b"\x1b[A".as_slice()));
    assert_eq!(
        notice_step(&[false; 120], false),
        Some(b"\x1b[B".as_slice())
    );
}

/// Spawns `fiber resume <id> --credential <label>` on a terminal.
fn resume_with<'a>(setup: &'a support::Setup, id: &'a str, label: &'a str) -> support::pty::Run {
    terminal(setup, 120, 32, &["resume", id, "--credential", label], &[])
}

/// Quits from a screen with no live session and waits for a clean
/// exit: the primary screen is back and the process ends 0.
#[track_caller]
fn quit_clean(mut run: support::pty::Run) {
    let __pty_mark_86 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_86, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

/// Failure-only evidence for the credential-resume finish wait. The
/// provider request count shows how far an accepted attach got, and a bounded
/// process lookup distinguishes a live resumed process from one that exited.
/// Both logs are tailed; the failed wait keeps its own output or last grid.
fn resume_wait_report(setup: &support::Setup, id: &str, server: &ProviderServer) -> String {
    let workspace = format!("--workspace={}", setup.workspace().display());
    let process_count =
        fakes::matching(&workspace, setup.deadline.left() / 2).map(|pids| pids.len());
    let session_log = support::session_log_tail(&sessions(setup).join(id));
    format!(
        "subscribe result evidence: fake server saw {} request(s) total, including the resumed request; resumed process matches (0 means exited; non-zero means alive): {process_count:?}; hub.log tail (last 20 lines):\n{}\nsession events.jsonl tail (last 20 lines):\n{}",
        server.requests().len(),
        support::hub_log_tail(&setup.hub_log()),
        session_log,
    )
}

/// Quits a terminal attached to a live session: the primary screen
/// carries the session's resume line. The caller reaps the run with
/// `wait` only once every terminal sharing its hub has quit, since
/// each wait holds until the hub exits after its last client leaves.
#[track_caller]
fn quit_keys(run: &mut support::pty::Run) {
    let __pty_mark_87 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_87,
        "the primary screen with the resume line",
        |grid| {
            !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
        },
    );
}

#[track_caller]
fn assert_exited(run: support::pty::Run) {
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

/// Quits a terminal attached to a live session and waits for a clean
/// exit: the primary screen carries the session's resume line.
#[track_caller]
fn quit_live(mut run: support::pty::Run) {
    quit_keys(&mut run);
    assert_exited(run);
}

#[test]
fn resume_with_a_credential_switches_an_exited_session_to_the_asked_label() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    provider(&setup, &server);
    labels(&setup, "home", &["home", "work"]);
    let before_seed = snapshot_config(&setup);
    let asked = ask(&setup, &["ask", "first"]);
    assert_eq!(asked.status.code(), Some(0));
    assert_fingerprint(&server.requests()[0], "Bearer home-key");
    assert_config_unchanged(&setup, &before_seed);
    let id = only_session(&setup);
    let before_resume = snapshot_config(&setup);
    let mut run = resume_with(&setup, &id, "work");
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_88 = run.ready();
    // The exited turn replays, then its close.
    run.wait_screen(__pty_mark_88, "the restored answer", |grid| {
        grid.contents.contains("Hello.")
    });
    run.wait_screen(__pty_mark_88, "the closed turn", |grid| {
        grid.contents.contains("completed")
    });
    // A new prompt runs on the asked label.
    let __pty_mark_89 = run.write(b"second\r");
    assert!(
        server.await_requests(2, setup.deadline),
        "the second request to reach the server"
    );
    let finished = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let __pty_mark_90 = run.turn_finished(__pty_mark_89);
    }));
    if let Err(payload) = finished {
        let failure = payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| {
                payload
                    .downcast_ref::<&str>()
                    .map(|message| (*message).to_owned())
            })
            .unwrap_or_else(|| "the resumed turn did not finish".to_owned());
        panic!("{failure}; {}", resume_wait_report(&setup, &id, &server));
    }
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_fingerprint(&requests[1], "Bearer work-key");
    // One driver-source change, home before and work after, ahead of
    // the resumed startup's preamble on the new label.
    // The complete log as a set with counts: the seeded ask, the
    // resume's startup with the asked label switched ahead of its
    // preamble, then the typed turn. A duplicated or missing event
    // fails here; each promised order below carries its doc line.
    let mut expected = opened_kinds(true);
    expected.extend_from_slice(RESUMED_SWITCH_STARTUP_KINDS);
    expected.extend(resumed_turn_kinds());
    let events = wait_session_events_multiset(&setup, &id, &expected);
    support::assert_kinds_multiset(&events, &expected, &[], None, support::COUNT_DOC);
    let kinds = support::kinds(&events);
    assert_eq!(
        kinds.first(),
        Some(&"session_started"),
        r#"`docs/events.md`, "`session_started`": Durable. The first line of every session's log."#
    );
    fakes::event_kinds::assert_order(
        &kinds,
        ("session_started", "fiber_started"),
        fakes::event_kinds::Relation::JustBefore,
        r#"`docs/events.md`, "`fiber_started`": Durable. The first line a process writes when it resumes a session; in a new session it follows `session_started`, which is always the log's first line."#,
    );
    fakes::event_kinds::assert_order(
        &kinds,
        ("model_changed", "preamble_built"),
        fakes::event_kinds::Relation::After,
        r#"`docs/events.md`, "`preamble_built`": `preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request."#,
    );
    let changed: Vec<&Value> = events
        .iter()
        .filter(|line| line["kind"] == "model_changed")
        .collect();
    assert_eq!(changed.len(), 1, "{:?}", support::kinds(&events));
    assert_eq!(changed[0]["payload"]["source"], "driver");
    assert_eq!(changed[0]["payload"]["before"]["credential"], "home");
    assert_eq!(changed[0]["payload"]["after"]["credential"], "work");
    let changed_at = kinds
        .iter()
        .position(|kind| *kind == "model_changed")
        .unwrap();
    let built_after = events[changed_at..]
        .iter()
        .find(|line| line["kind"] == "preamble_built")
        .unwrap();
    assert_eq!(built_after["payload"]["credential"], "work");
    assert!(kinds[changed_at..].contains(&"turn_completed"), "{kinds:?}");
    assert_config_unchanged(&setup, &before_resume);
    quit_live(run);
}

#[test]
fn resume_with_a_credential_switches_a_running_session_at_the_next_turn() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello(), text_reply("The second answer.")]).unwrap();
    provider(&setup, &server);
    labels(&setup, "home", &["home", "work"]);
    let before_config = snapshot_config(&setup);
    // The first terminal owns a live session on `home`.
    let mut first = terminal(&setup, 120, 32, &[], &[]);
    first.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_91 = first.ready();
    server.hold();
    let __pty_mark_92 = first.write(b"first\r");
    assert!(
        server.await_requests(1, setup.deadline),
        "the first request to reach the server"
    );
    assert_fingerprint(&server.requests()[0], "Bearer home-key");
    let id = only_session(&setup);
    // While that turn is still in flight, a second terminal resumes the
    // running session onto `work`: the open carries the switch, which
    // waits for the turn boundary.
    let mut second = resume_with(&setup, &id, "work");
    second.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let attached = second.ready();
    // The open attaches before the held turn finishes: the attached
    // session's title proves the open, while the turn is still running
    // and its prompt has not reached history yet.
    second.wait_bytes(attached, TITLE, "the attached session's title");
    // The held turn finishes on the old key; the switch is queued ahead
    // of any later prompt on the opening connection.
    server.release_one();
    let __pty_mark_94 = first.turn_finished(__pty_mark_92);
    assert_eq!(server.requests().len(), 1, "no second request yet");
    // The first turn's title reaches the second terminal as well:
    // only past it does an offset prove the next turn finished (see
    // #2211).
    second.wait_bytes(
        attached,
        FINISHED_TITLE,
        "the first turn's title on the second terminal",
    );
    // The next prompt goes out on the new label.
    let __pty_mark_95 = second.write(b"second\r");
    assert!(
        server.await_requests(2, setup.deadline),
        "the second request to reach the server"
    );
    server.release_one();
    // Turn 2's own answer in the grid: the bare word `completed`
    // already shows from turn 1's card on this attached terminal, so
    // the wait names turn 2's distinct reply text.
    second.wait_screen(__pty_mark_95, "the second answer", |grid| {
        grid.contents.contains("The second answer.")
    });
    let __pty_mark_96 = second.turn_finished(__pty_mark_95);
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_fingerprint(&requests[0], "Bearer home-key");
    assert_fingerprint(&requests[1], "Bearer work-key");
    // Exactly one driver-source change, home before and work after; the
    // running open started no new session process.
    // The complete log as a set with counts: the live session's first
    // turn, the switch with the cache rebuilt ahead of the next turn,
    // then that turn. A duplicated or missing event fails here; each
    // promised order below carries its doc line.
    let mut expected = opened_kinds(false);
    expected.extend_from_slice(RESUMED_QUEUED_SWITCH_KINDS);
    expected.extend(resumed_turn_kinds());
    let events = wait_session_events_multiset(&setup, &id, &expected);
    support::assert_kinds_multiset(&events, &expected, &[], None, support::COUNT_DOC);
    let kinds = support::kinds(&events);
    assert_eq!(
        kinds.first(),
        Some(&"session_started"),
        r#"`docs/events.md`, "`session_started`": Durable. The first line of every session's log."#
    );
    fakes::event_kinds::assert_order(
        &kinds,
        ("session_started", "fiber_started"),
        fakes::event_kinds::Relation::JustBefore,
        r#"`docs/events.md`, "`fiber_started`": Durable. The first line a process writes when it resumes a session; in a new session it follows `session_started`, which is always the log's first line."#,
    );
    fakes::event_kinds::assert_order(
        &kinds,
        ("model_changed", "preamble_built"),
        fakes::event_kinds::Relation::After,
        r#"`docs/events.md`, "`preamble_built`": `preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request."#,
    );
    let changed: Vec<&Value> = events
        .iter()
        .filter(|line| line["kind"] == "model_changed")
        .collect();
    assert_eq!(changed.len(), 1, "{kinds:?}");
    assert_eq!(changed[0]["payload"]["source"], "driver");
    assert_eq!(changed[0]["payload"]["before"]["credential"], "home");
    assert_eq!(changed[0]["payload"]["after"]["credential"], "work");
    assert_eq!(
        kinds
            .iter()
            .copied()
            .filter(|kind| *kind == "session_started")
            .count(),
        1,
        "{kinds:?}"
    );
    assert_eq!(
        kinds
            .iter()
            .copied()
            .filter(|kind| *kind == "fiber_started")
            .count(),
        1,
        "the running open starts no new session process: {kinds:?}"
    );
    assert_config_unchanged(&setup, &before_config);
    // Both terminals leave before either is reaped: each wait holds
    // for the hub's exit, which waits for the last client to leave.
    quit_keys(&mut second);
    quit_keys(&mut first);
    assert_exited(second);
    assert_exited(first);
}

/// Repro for #2211: the second terminal attaches while turn 1 still
/// runs, so an offset taken before turn 1's markers reach it matches
/// turn 1, not turn 2. Turn 2's reply stays held through the
/// `turn_finished` wait, which returns on turn 1's stale paint and
/// title while turn 2 still streams; the reply is released only after
/// that, and the log is read under the deadline, so the full ordered
/// log lands before the assertion.
#[test]
fn resume_with_a_credential_second_turn_outlives_a_stale_completed_paint() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello(), text_reply("The second answer.")]).unwrap();
    provider(&setup, &server);
    labels(&setup, "home", &["home", "work"]);
    let before_config = snapshot_config(&setup);
    let mut first = terminal(&setup, 120, 32, &[], &[]);
    first.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_97 = first.ready();
    server.hold();
    let __pty_mark_98 = first.write(b"first\r");
    assert!(
        server.await_requests(1, setup.deadline),
        "the first request to reach the server"
    );
    let id = only_session(&setup);
    let mut second = resume_with(&setup, &id, "work");
    second.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let attached = second.ready();
    // The finished attention is broadcast only to attached terminals;
    // ready alone does not prove that the session has opened.
    second.wait_bytes(attached, TITLE, "the attached session's title");
    server.release_one();
    let __pty_mark_100 = first.turn_finished(__pty_mark_98);
    let _turn_one_finished = second.turn_finished(attached);
    let second_turn = second.write(b"second\r");
    assert!(
        server.await_requests(2, setup.deadline),
        "the second request to reach the server"
    );
    second.wait_screen(
        second_turn,
        "turn 2 running over turn 1's completed reply",
        |grid| {
            grid.contents.contains("Hello.")
                && grid.contents.contains("▣ completed")
                && working_elapsed(&grid.contents)
        },
    );
    server.release_one();

    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_fingerprint(&requests[0], "Bearer home-key");
    assert_fingerprint(&requests[1], "Bearer work-key");
    second.wait_screen(second_turn, "the second answer", |grid| {
        grid.contents.contains("The second answer.")
    });
    let finished = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        second.turn_finished(second_turn)
    }));
    if let Err(payload) = finished {
        let failure = payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| {
                payload
                    .downcast_ref::<&str>()
                    .map(|message| (*message).to_owned())
            })
            .unwrap_or_else(|| "the second-turn completion wait failed".to_owned());
        let request_log: Vec<(String, String, usize)> = server
            .requests()
            .into_iter()
            .map(|request| (request.method, request.path, request.body_len))
            .collect();
        panic!(
            "{failure}; fake request log (method, path, body length): {request_log:?}; {}",
            resume_wait_report(&setup, &id, &server)
        );
    }
    // The complete log as a set with counts: the finished-title wait
    // does not prove turn 2's durable events landed. A duplicated or
    // missing event fails here; each promised order below carries its doc line.
    let mut expected = opened_kinds(false);
    expected.extend_from_slice(RESUMED_QUEUED_SWITCH_KINDS);
    expected.extend(resumed_turn_kinds());
    let events = wait_session_events_multiset(&setup, &id, &expected);
    support::assert_kinds_multiset(&events, &expected, &[], None, support::COUNT_DOC);
    let kinds = support::kinds(&events);
    assert_eq!(
        kinds.first(),
        Some(&"session_started"),
        r#"`docs/events.md`, "`session_started`": Durable. The first line of every session's log."#
    );
    fakes::event_kinds::assert_order(
        &kinds,
        ("session_started", "fiber_started"),
        fakes::event_kinds::Relation::JustBefore,
        r#"`docs/events.md`, "`fiber_started`": Durable. The first line a process writes when it resumes a session; in a new session it follows `session_started`, which is always the log's first line."#,
    );
    fakes::event_kinds::assert_order(
        &kinds,
        ("model_changed", "preamble_built"),
        fakes::event_kinds::Relation::After,
        r#"`docs/events.md`, "`preamble_built`": `preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request."#,
    );
    assert_config_unchanged(&setup, &before_config);
    quit_keys(&mut second);
    quit_keys(&mut first);
    assert_exited(second);
    assert_exited(first);
}

#[test]
fn resume_with_a_credential_after_the_recorded_key_was_deleted() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    provider(&setup, &server);
    labels(&setup, "home", &["home", "work"]);
    let asked = ask(&setup, &["ask", "first"]);
    assert_eq!(asked.status.code(), Some(0));
    let id = only_session(&setup);
    // The recorded label's key is gone; only the asked label's remains.
    // Startup must use the asked label before the recorded one, not
    // switch late: resolving `home` first would refuse the resume.
    fs::remove_file(setup.home().join("credentials/fake/home")).unwrap();
    let before_resume = snapshot_config(&setup);
    let mut run = resume_with(&setup, &id, "work");
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_103 = run.ready();
    run.wait_screen(__pty_mark_103, "the restored answer", |grid| {
        grid.contents.contains("Hello.")
    });
    let __pty_mark_104 = run.write(b"second\r");
    assert!(
        server.await_requests(2, setup.deadline),
        "the second request to reach the server"
    );
    let __pty_mark_105 = run.turn_finished(__pty_mark_104);
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_fingerprint(&requests[1], "Bearer work-key");
    // The complete log as a set with counts, as for an exited switch
    // onto the asked label: the asked label wins before the recorded
    // one is read, so the log matches a switch, not a late refusal. A
    // duplicated or missing event fails here; each promised order below
    // carries its doc line.
    let mut expected = opened_kinds(true);
    expected.extend_from_slice(RESUMED_SWITCH_STARTUP_KINDS);
    expected.extend(resumed_turn_kinds());
    let events = wait_session_events_multiset(&setup, &id, &expected);
    support::assert_kinds_multiset(&events, &expected, &[], None, support::COUNT_DOC);
    let kinds = support::kinds(&events);
    assert_eq!(
        kinds.first(),
        Some(&"session_started"),
        r#"`docs/events.md`, "`session_started`": Durable. The first line of every session's log."#
    );
    fakes::event_kinds::assert_order(
        &kinds,
        ("session_started", "fiber_started"),
        fakes::event_kinds::Relation::JustBefore,
        r#"`docs/events.md`, "`fiber_started`": Durable. The first line a process writes when it resumes a session; in a new session it follows `session_started`, which is always the log's first line."#,
    );
    fakes::event_kinds::assert_order(
        &kinds,
        ("model_changed", "preamble_built"),
        fakes::event_kinds::Relation::After,
        r#"`docs/events.md`, "`preamble_built`": `preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request."#,
    );
    let changed: Vec<&Value> = events
        .iter()
        .filter(|line| line["kind"] == "model_changed")
        .collect();
    assert_eq!(changed.len(), 1, "{:?}", support::kinds(&events));
    assert_eq!(changed[0]["payload"]["before"]["credential"], "home");
    assert_eq!(changed[0]["payload"]["after"]["credential"], "work");
    assert_config_unchanged(&setup, &before_resume);
    quit_live(run);
}

fn socket_refusal_session(setup: &support::Setup, server: &ProviderServer) -> String {
    provider(setup, server);
    let asked = ask(setup, &["ask", "say hi"]);
    assert_eq!(asked.status.code(), Some(0));
    let id = only_session(setup);
    let events = events_bytes(setup, &id);
    assert!(
        kinds_of_bytes(&events).contains(&"fiber_exited".to_owned()),
        "the seeded session exited before the socket refusal"
    );
    assert_eq!(
        ask(setup, &["stop"]).status.code(),
        Some(0),
        "stop the seeding hub before placing the socket-path directory"
    );
    let socket = setup.home().join("run").join(&id);
    fs::create_dir_all(&socket).unwrap();
    assert!(socket.is_dir(), "the session socket path is a directory");
    id
}

// RULING-5175-8: helper extraction reached 27 grid reads, over the ratchet
// maximum of 24, so keep this predicate duplicated rather than add the helper.
#[test]
fn resume_refusal_is_shown_on_screen() {
    // No product change is needed for this Bind::Exited refusal shape: it
    // already renders. The red-before-fix bind-timeout route is #5235; the
    // deleted-workspace selector failure is #5228.
    let setup = setup_within(Deadline::after(Duration::from_secs(45)));
    let server = ProviderServer::start([hello()]).unwrap();
    let id = socket_refusal_session(&setup, &server);
    let mut run = terminal(&setup, 120, 32, &["resume", &id], &[]);
    run.wait_screen_any("the io_failed refusal notice", |grid| {
        let notice = grid.rows.iter().position(|row| row.contains("io_failed"));
        let input = grid
            .rows
            .iter()
            .position(|row| !row.is_empty() && row.chars().all(|ch| ch == '▄'));
        grid.contents.contains(&id)
            && notice
                .zip(input)
                .is_some_and(|(notice, input)| notice < input)
    });
    quit_clean(run);
}

#[test]
fn home_row_resume_refusal_is_shown_on_screen() {
    let setup = setup_within(Deadline::after(Duration::from_secs(45)));
    let server = ProviderServer::start([hello()]).unwrap();
    let id = socket_refusal_session(&setup, &server);
    let mut run = terminal(&setup, 120, 32, &["resume"], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_106 = run.ready();
    run.wait_screen(__pty_mark_106, "the seeded session row", |grid| {
        grid.contents.contains("say hi")
    });
    let __pty_mark_107 = run.write(b"\r");
    run.wait_screen(__pty_mark_107, "the io_failed refusal notice", |grid| {
        let notice = grid.rows.iter().position(|row| row.contains("io_failed"));
        let input = grid
            .rows
            .iter()
            .position(|row| !row.is_empty() && row.chars().all(|ch| ch == '▄'));
        grid.contents.contains(&id)
            && notice
                .zip(input)
                .is_some_and(|(notice, input)| notice < input)
    });
    quit_clean(run);
}

#[test]
fn resume_with_an_unknown_credential_on_an_exited_session_stays_home() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    provider(&setup, &server);
    labels(&setup, "home", &["home", "work"]);
    let asked = ask(&setup, &["ask", "first"]);
    assert_eq!(asked.status.code(), Some(0));
    let id = only_session(&setup);
    let before = events_bytes(&setup, &id);
    let before_config = snapshot_config(&setup);
    let mut run = resume_with(&setup, &id, "nope");
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_108 = run.ready();
    // The refused open returns home with the resolver's notice, naming
    // the labels the provider has: the row carries the code, and a
    // click opens the whole text in the overlay (`docs/tui.md`,
    // "Notices").
    run.wait_screen(__pty_mark_108, "the refusal notice", |grid| {
        grid.rows.iter().any(|row| {
            row.contains("credential_missing") && row.contains("has no credential label")
        })
    });
    // Home draws notice rows directly above the bottom input box. The
    // box's all-▄ top edge gives the row the click must hit.
    // ready: nothing can move the notice row after its wait. The refused
    // resume sends no request and appends nothing to the log, raises no
    // attention line, and leaves no session attached — so no bell, title
    // emission, or session event follows the notice, and the row assert
    // below pins it directly above the input box.
    run.click_where("the refusal notice", |grid| {
        let row = grid
            .rows
            .iter()
            .position(|row| row.contains("credential_missing"))
            .expect("the notice row");
        let box_top = grid
            .rows
            .iter()
            .position(|line| !line.is_empty() && line.chars().all(|ch| ch == '▄'))
            .expect("the input box top edge");
        assert_eq!(
            row + 1,
            box_top,
            "the notice stays directly above the input box"
        );
        Some((2, u16::try_from(row).expect("the notice row fits in u16")))
    });
    run.wait_screen(__pty_mark_108, "the notice overlay", |grid| {
        // The overlay wraps at the width, so each fragment fits on
        // one of its rows: the message's start and its credential
        // path, which no wrap splits.
        grid.contents.contains("`nope`. The labels for `fake` are:")
            && grid.contents.contains("default, home, work")
    });
    assert_eq!(
        server.requests().len(),
        1,
        "the refused resume sends no new request"
    );
    let after = events_bytes(&setup, &id);
    assert!(
        after == before,
        "the refused resume appends nothing to the log: after kinds {:?}, before kinds {:?}",
        kinds_of_bytes(&after),
        kinds_of_bytes(&before),
    );
    assert_config_unchanged(&setup, &before_config);
    quit_clean(run);
}

#[test]
fn resume_with_an_unknown_credential_on_a_running_session_stays_attached() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    provider(&setup, &server);
    hide_rail(&setup);
    labels(&setup, "home", &["home", "work"]);
    let mut first = terminal(&setup, 120, 32, &[], &[]);
    first.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_109 = first.ready();
    let __pty_mark_110 = first.write(b"first\r");
    assert!(
        server.await_requests(1, setup.deadline),
        "the first request to reach the server"
    );
    let __pty_mark_111 = first.turn_finished(__pty_mark_110);
    let id = only_session(&setup);
    let before = events_bytes(&setup, &id);
    let before_config = snapshot_config(&setup);
    let mut second = resume_with(&setup, &id, "nope");
    second.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_112 = second.ready();
    // The running open is accepted, and the refused switch arrives as a
    // notice naming the labels the provider has: no rejection, no trip
    // home. The row carries the code and the message's start; a click
    // opens the whole text in the overlay (`docs/tui.md`, "Notices").
    second.wait_screen(__pty_mark_112, "the refusal notice", |grid| {
        grid.rows.iter().any(|row| {
            row.contains("credential_missing") && row.contains("has no credential label")
        })
    });
    // The attach replays the finished turn, redrawing the stops as
    // its lines arrive: walk only once the replayed reply and its
    // close are drawn, so the stops under the walk stay put.
    second.wait_screen(__pty_mark_112, "the replayed turn", |grid| {
        grid.contents.contains("Hello.") && grid.contents.contains("completed")
    });
    // The notice row moves when the layout below it changes, so a
    // read-then-click can land elsewhere: reach it by keyboard focus,
    // which follows the notice by id, then Enter opens it whole in the
    // overlay (`docs/tui.md`, "Notices").
    focus_notice(&mut second, "credential_missing");
    let __pty_mark_113 = second.write(b"\r");
    second.wait_screen(__pty_mark_113, "the notice overlay", |grid| {
        grid.contents.contains("has no credential label")
            && grid.contents.contains("`nope`. The labels for `fake` are:")
            && grid.contents.contains("default, home, work")
    });
    // Back to the input box: opening the notice keeps its focus, so
    // typing would stay in navigate mode. The first Esc closes the
    // overlay with focus staying on the notice, the second leaves
    // navigate mode, which clears the focus look. Esc is kitty's
    // `CSI 27 u`: a lone ESC starts a sequence and is held.
    let __pty_mark_114 = second.write(b"\x1b[27u");
    second.wait_screen(__pty_mark_114, "the closed notice overlay", |grid| {
        !grid.contents.contains("`nope`. The labels for `fake` are:")
    });
    let __pty_mark_115 = second.write(b"\x1b[27u");
    second.wait_screen(__pty_mark_115, "the input box back", |grid| {
        let mut inverse = reversed_cells(grid).into_iter();
        let Some((x, y)) = inverse.next() else {
            return false;
        };
        inverse.next().is_none()
            && x >= 2
            && grid.cell(x - 2, y).symbol == "›"
            && grid.cell(x - 1, y).symbol == " "
            && grid.cell(x, y).symbol == " "
    });
    // Nothing ran on its own: no new request, no turn, no change event.
    assert_eq!(
        server.requests().len(),
        1,
        "the refused switch starts no request"
    );
    assert_eq!(
        events_bytes(&setup, &id),
        before,
        "the refused switch appends nothing to the log"
    );
    // The old label still serves: an explicit prompt goes out on it.
    let __pty_mark_116 = second.write(b"second\r");
    assert!(
        server.await_requests(2, setup.deadline),
        "the second request to reach the server"
    );
    let __pty_mark_117 = second.turn_finished(__pty_mark_116);
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_fingerprint(&requests[1], "Bearer home-key");
    // The complete ordered log: the live session's two turns with no
    // switch between them. A duplicated, missing or reordered event
    // fails here.
    let mut expected = opened_kinds(false);
    expected.extend(resumed_turn_kinds());
    let events = wait_session_events(&setup, &id, &expected);
    assert_eq!(support::kinds(&events), expected);
    assert!(
        events.iter().all(|line| line["kind"] != "model_changed"),
        "no switch was recorded: {:?}",
        support::kinds(&events)
    );
    assert_config_unchanged(&setup, &before_config);
    // Both terminals leave before either is reaped: each wait holds
    // for the hub's exit, which waits for the last client to leave.
    quit_keys(&mut second);
    quit_keys(&mut first);
    assert_exited(second);
    assert_exited(first);
}

#[test]
fn resume_with_the_recorded_credential_records_nothing() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    provider(&setup, &server);
    labels(&setup, "home", &["home", "work"]);
    let asked = ask(&setup, &["ask", "first"]);
    assert_eq!(asked.status.code(), Some(0));
    let id = only_session(&setup);
    let before_config = snapshot_config(&setup);
    // Asking for the label the session already has is a no-op: the
    // turn still runs, on the same key, with no change recorded.
    let mut run = resume_with(&setup, &id, "home");
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_118 = run.ready();
    run.wait_screen(__pty_mark_118, "the restored answer", |grid| {
        grid.contents.contains("Hello.")
    });
    let __pty_mark_119 = run.write(b"second\r");
    assert!(
        server.await_requests(2, setup.deadline),
        "the second request to reach the server"
    );
    let __pty_mark_120 = run.turn_finished(__pty_mark_119);
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_fingerprint(&requests[1], "Bearer home-key");
    // The complete ordered log: the seeded ask, a label-free resume
    // startup, then the typed turn. A duplicated, missing or reordered
    // event fails here.
    let mut expected = opened_kinds(true);
    expected.extend(["fiber_started", "extensions_loaded", "preamble_built"]);
    expected.extend(resumed_turn_kinds());
    let events = wait_session_events(&setup, &id, &expected);
    assert_eq!(support::kinds(&events), expected);
    assert!(
        events.iter().all(|line| line["kind"] != "model_changed"),
        "the same label records no change: {:?}",
        support::kinds(&events)
    );
    assert_config_unchanged(&setup, &before_config);
    quit_live(run);
}

#[test]
fn resume_with_the_current_credential_on_a_running_session_records_nothing() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    provider(&setup, &server);
    labels(&setup, "home", &["home", "work"]);
    let mut first = terminal(&setup, 120, 32, &[], &[]);
    first.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_121 = first.ready();
    let __pty_mark_122 = first.write(b"first\r");
    assert!(
        server.await_requests(1, setup.deadline),
        "the first request to reach the server"
    );
    let __pty_mark_123 = first.turn_finished(__pty_mark_122);
    let id = only_session(&setup);
    let before_config = snapshot_config(&setup);
    // The second terminal opens the running session on the label it
    // already has: the conversation is there, and no change is queued.
    let mut second = resume_with(&setup, &id, "home");
    second.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_124 = second.ready();
    second.wait_screen(__pty_mark_124, "the shared answer", |grid| {
        grid.contents.contains("Hello.")
    });
    let __pty_mark_125 = second.write(b"second\r");
    assert!(
        server.await_requests(2, setup.deadline),
        "the second request to reach the server"
    );
    let __pty_mark_126 = second.turn_finished(__pty_mark_125);
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_fingerprint(&requests[1], "Bearer home-key");
    // The complete ordered log: the live session's two turns with no
    // switch between them. A duplicated, missing or reordered event
    // fails here.
    let mut expected = opened_kinds(false);
    expected.extend(resumed_turn_kinds());
    let events = wait_session_events(&setup, &id, &expected);
    assert_eq!(support::kinds(&events), expected);
    assert!(
        events.iter().all(|line| line["kind"] != "model_changed"),
        "the same label records no change: {:?}",
        support::kinds(&events)
    );
    assert_config_unchanged(&setup, &before_config);
    // Both terminals leave before either is reaped: each wait holds
    // for the hub's exit, which waits for the last client to leave.
    quit_keys(&mut second);
    quit_keys(&mut first);
    assert_exited(second);
    assert_exited(first);
}

#[test]
fn resume_credential_without_an_id_is_a_usage_error() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    provider(&setup, &server);
    labels(&setup, "home", &["home", "work"]);
    let before = snapshot_config(&setup);
    // No tty: a bare `fiber resume --credential` fails at parse time,
    // before any terminal, hub or session exists.
    let mut command = setup.fiber(&["resume", "--credential", "work"]);
    command.current_dir(setup.workspace());
    let output = support::run_to_exit(setup.deadline, "`fiber resume --credential work`", command);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("<id>"),
        "the error names the missing id: {stderr}"
    );
    assert_config_unchanged(&setup, &before);
    let sessions = sessions(&setup);
    let live: Vec<String> = fs::read_dir(&sessions)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    assert!(live.is_empty(), "no session log was created: {live:?}");
}

#[test]
fn sigterm_takes_the_normal_exit_path_with_143() {
    signal_takes_the_normal_exit_path("TERM", 143);
}

#[test]
fn sighup_takes_the_normal_exit_path_with_129() {
    signal_takes_the_normal_exit_path("HUP", 129);
}

/// Sends `signal` to a terminal with one live session: the terminal
/// takes its normal exit path, restoring the screen and printing one
/// resume line for the live session, then exits with `code`
/// (`docs/tui.md`, "On exit"; `docs/invocation.md`, "Shutdown"). The terminal's guard exits at once today, skipping the
/// restore and the lines, so the byte assertions fail until the fix.
#[track_caller]
fn signal_takes_the_normal_exit_path(signal: &'static str, code: i32) {
    let setup = support::Setup::new();
    let server = ProviderServer::start([reply("Hello.")]).unwrap();
    provider(&setup, &server);
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_127 = run.ready();
    let __pty_mark_128 = run.write(b"say hi\r");
    // The reply streams in two deltas; the turn's close says it finished
    // and the session is live, so the signal below lands with one
    // session to resume.
    run.wait_screen(__pty_mark_128, "the answer", |grid| {
        grid.contents.contains("Hel")
    });
    let __pty_mark_129 = run.turn_finished(__pty_mark_128);
    let id = only_session(&setup);
    fakes::kill_pid(run.id(), signal).unwrap();
    let output = run.wait();
    assert_eq!(
        output.status.code(),
        Some(code),
        "a {signal} signal exits {code}"
    );
    // The drained output holds every byte through end of file: leaving
    // the alternate screen proves the restore ran, and the resume line
    // proves the exit lines printed after it.
    let terminal = String::from_utf8_lossy(&output.terminal);
    assert!(
        terminal.contains("\x1b[?1049l"),
        "a {signal} signal restores the terminal; terminal:\n{terminal}"
    );
    let line = format!("fiber resume {id}");
    assert!(
        terminal.contains(&line),
        "a {signal} signal prints the live session's resume line; terminal:\n{terminal}"
    );
}

/// Installs a provider `fake` with the models `m` and `n` on
/// `openai-responses` at the fake server, reading its key from
/// `FIBER_TEST_FAKE_KEY`, and makes `fake/m` the configured model: `m`
/// declares the thinking levels low, medium and high, defaulting to
/// high, so the Session card opens on `fake/m` with `high`. A second
/// provider `other` carries `om`, whose key comes from a command that
/// exits at once, so choosing it rejects while the turn runs (`docs/model-routing.md`,
/// "When a credential is missing or fails"). The hub idles out a second
/// after its last client leaves, so no hub lingers.
fn provider_thinking_pair(setup: &support::Setup, server: &ProviderServer) {
    let source = setup.root.path().join("src");
    write_json(
        &source.join("extension.json"),
        &json!({"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1, "providers": {"fake": [format!("{}/v1", server.url())]}}),
    );
    write_json(
        &source.join("providers/fake.json"),
        &json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_FAKE_KEY"},
            "models": [
                {"id": "m", "protocol": "openai-responses",
                 "base_url": format!("{}/v1", server.url()), "context_window": 100000,
                 "thinking_levels": ["low", "medium", "high"], "thinking_default": "high"},
                {"id": "n", "protocol": "openai-responses",
                 "base_url": format!("{}/v1", server.url()), "context_window": 100000},
            ],
        }),
    );
    let request = extensions::Request::Path(source);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.0.0",
        None,
    );
    let other = setup.root.path().join("src-other");
    write_json(
        &other.join("extension.json"),
        &json!({"name": "other", "version": "v0.0.0", "fiber": "0.0.0", "api": 1, "providers": {"other": [format!("{}/v1", server.url())]}}),
    );
    write_json(
        &other.join("providers/other.json"),
        &json!({
            "name": "other",
            "credential": {"command": ["sh", "-c", "exit 1"]},
            "models": [{"id": "om", "protocol": "openai-responses",
                        "base_url": format!("{}/v1", server.url()), "context_window": 100000}],
        }),
    );
    let request = extensions::Request::Path(other);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.0.0",
        None,
    );
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "hub": {"idle_exit_ms": 1000}}),
    );
}

/// Whether any grid row holds `needle`.
fn shows(grid: &support::pty::Grid, needle: &str) -> bool {
    grid.rows.iter().any(|row| row.contains(needle))
}

/// The session log's `model_changed` lines for a stall report, so a
/// picker stall says whether a switch already landed. Reads under
/// construction are absent, never failures: a missing session dir or
/// log reads as empty.
fn session_model_changed(setup: &support::Setup) -> String {
    let sessions = log::sessions_dir(&setup.home(), &worktree::project(&setup.workspace()));
    let mut switches = Vec::new();
    if let Ok(dirs) = fs::read_dir(&sessions) {
        for dir in dirs.filter_map(Result::ok) {
            let log = fs::read_to_string(dir.path().join("events.jsonl")).unwrap_or_default();
            switches.extend(
                support::complete_lines(&log)
                    .into_iter()
                    .filter(|line| line["kind"] == "model_changed"),
            );
        }
    }
    format!("session model_changed: {switches:?}")
}

/// The resume run's list state for a stall report, so a no-row expiry
/// says whether the row was never written or the feed never reached
/// it: the session dir entries prove the row's source on disk, and the
/// hub socket proves the hub bound its socket (it binds before its
/// feed starts). The recent names say whether `recent.jsonl` at the top
/// of Fiber home (`docs/state.md`) holds the exited row: only the
/// `name` field is read, never any prompt text beside it. The hub log
/// says how far the hub got. Reads under construction are absent,
/// never failures: a missing dir, recent file or log reads as empty.
fn resume_list_state(setup: &support::Setup) -> String {
    let mut entries: Vec<String> = fs::read_dir(sessions(setup))
        .map(|dirs| {
            dirs.filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    entries.sort();
    let recent = match fs::read_to_string(setup.home().join("recent.jsonl")) {
        Err(_) => "absent (no recent.jsonl)".to_owned(),
        Ok(text) => {
            let mut names: Vec<String> = text
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter_map(|row| row.get("name")?.as_str().map(str::to_owned))
                .filter(|name| !name.is_empty())
                .collect();
            names.sort();
            if names.is_empty() {
                "absent (no name in recent.jsonl)".to_owned()
            } else {
                format!("{names:?}")
            }
        }
    };
    format!(
        "hub socket present: {}; sessions: {entries:?}; recent names: {recent}; hub log:\n{}",
        setup.hub_socket().exists(),
        setup.hub_log(),
    )
}

#[test]
fn resume_list_state_reports_recent_names() {
    let setup = support::Setup::new();
    fs::write(
        setup.home().join("recent.jsonl"),
        "{\"session_id\":\"s1\",\"name\":\"first\",\"content\":\"secret-prompt-text\"}\n",
    )
    .unwrap();
    let report = resume_list_state(&setup);
    assert!(
        report.contains("first"),
        "the report names the recent row: {report}"
    );
    assert!(
        !report.contains("secret-prompt-text"),
        "the report reads only the name field: {report}"
    );
}

#[test]
fn resume_list_state_reports_absent_recent() {
    let setup = support::Setup::new();
    let report = resume_list_state(&setup);
    assert!(
        report.contains("no recent.jsonl"),
        "the report says the file is absent: {report}"
    );
    fs::write(setup.home().join("recent.jsonl"), "{}\n").unwrap();
    let report = resume_list_state(&setup);
    assert!(
        report.contains("no name"),
        "the report says no name is present: {report}"
    );
}

/// The Session card keeps the old chips through the send: some row still
/// names `fake/m` with `high`, and no row outside the pending notice
/// names `gone`. The pending notice names the new choice too, so a row
/// carrying the notice's code does not count against the card.
#[track_caller]
fn assert_card_stale(grid: &support::pty::Grid, gone: &str) {
    let rows = &grid.rows;
    assert!(
        rows.iter().any(|row| row.contains("fake/m")),
        "the Session card keeps the old model: {rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("high")),
        "the Session card keeps the old level: {rows:?}"
    );
    for row in rows {
        if row.contains(gone) {
            assert!(
                row.contains("switch_pending"),
                "the Session card shows the unapplied choice {gone}: {row}"
            );
        }
    }
}

/// Whether some row outside the pending notice names `reference`
/// (and, for a level choice, ends with that level): the card applies
/// the pending choice once the turn ends, while the pending notice
/// stands as its record. Rows are full-width, so the card's indent
/// rules out `starts_with`; the pending notice carries its code, which
/// rules it out instead.
fn card_applies(grid: &support::pty::Grid, reference: &str, level: Option<&str>) -> bool {
    grid.rows.iter().any(|row| {
        row.contains(reference)
            && !row.contains("switch_pending")
            && level.is_none_or(|want| row.trim_end().ends_with(want))
    })
}

/// The Session card applies the pending choice once the turn ends: a
/// non-notice row names the new reference, and ends with the new level
/// when the choice names one.
#[track_caller]
fn assert_card_applies(grid: &support::pty::Grid, reference: &str, level: Option<&str>) {
    assert!(
        card_applies(grid, reference, level),
        "the Session card applies the pending choice {reference} {level:?}: {:?}",
        grid.rows
    );
}

/// Interrupts the running turn and waits for the interrupted screen:
/// the turn never finishes on interrupt, and the loop admits the queued
/// choice only after this boundary.
#[track_caller]
fn interrupt_turn(run: &mut support::pty::Run) {
    let __pty_mark_130 = run.write(b"\x1b[27u");
    run.wait_screen(__pty_mark_130, "the interrupted turn", |grid| {
        grid.alternate_screen && grid.contents.contains("interrupted")
    });
}

#[test]
fn choosing_a_model_mid_turn_notices_that_it_applies_when_the_turn_ends() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([stalled()]).unwrap();
    provider_thinking_pair(&setup, &server);
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    // The first frame draws the input line; its title proves the input
    // reader runs before the prompt goes out.
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_131 = run.ready();
    let __pty_mark_132 = run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    let __pty_mark_133 = run.write(b"say hi\r");
    // The elapsed count proves `turn_started` folded, which opens the
    // turn: the choice below sends while it runs.
    run.wait_screen(__pty_mark_133, "the running turn", |grid| {
        working_elapsed(&grid.contents)
    });
    // Ctrl+L opens the picker: the open wait names the picker frame and
    // the count wait names the answered catalogue, so a stall says
    // whether the picker never opened or the catalogue never answered,
    // with the session log saying whether a switch already landed.
    let __pty_mark_134 = run.write(b"\x0c");
    run.wait_screen_reporting(
        __pty_mark_134,
        "the open picker",
        |grid| shows(grid, "Type to search"),
        || session_model_changed(&setup),
    );
    // "n" keeps only `fake/n`: the count names one row of the three
    // installed models.
    let __pty_mark_135 = run.write(b"n");
    run.wait_screen_reporting(
        __pty_mark_135,
        "the filtered list",
        |grid| shows(grid, "1 of 3 models"),
        || session_model_changed(&setup),
    );
    let __pty_mark_136 = run.write(b"\r");
    let sent = run.wait_screen_reporting(
        __pty_mark_136,
        "the pending-choice notice",
        |grid| shows(grid, "fake/n applies when this turn ends"),
        || session_model_changed(&setup),
    );
    // The chips hold the old model through the send; only the notice
    // names the new one.
    assert_card_stale(&sent, "fake/n");
    interrupt_turn(&mut run);
    // The loop admits the queued choice at the post-interrupt boundary
    // and applies it: the card names the new model, with no new
    // notice of its own.
    let applied = run.wait_screen_reporting(
        __pty_mark_136,
        "the applied choice",
        |grid| card_applies(grid, "fake/n", None),
        || session_model_changed(&setup),
    );
    assert_card_applies(&applied, "fake/n", None);
    quit_live(run);
}

#[test]
fn choosing_a_level_mid_turn_notices_that_it_applies_when_the_turn_ends() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([stalled()]).unwrap();
    provider_thinking_pair(&setup, &server);
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_137 = run.ready();
    let __pty_mark_138 = run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    let __pty_mark_139 = run.write(b"say hi\r");
    run.wait_screen(__pty_mark_139, "the running turn", |grid| {
        working_elapsed(&grid.contents)
    });
    let __pty_mark_140 = run.write(b"\x0c");
    run.wait_screen_reporting(
        __pty_mark_140,
        "the open picker",
        |grid| shows(grid, "Type to search"),
        || session_model_changed(&setup),
    );
    // "m" keeps the current model and the other provider's model: the
    // count names two rows of the three installed models.
    let __pty_mark_141 = run.write(b"m");
    run.wait_screen_reporting(
        __pty_mark_141,
        "the filtered list",
        |grid| shows(grid, "2 of 3 models"),
        || session_model_changed(&setup),
    );
    // Left moves the focused row's chip from high to medium; Enter
    // chooses the model with its touched level.
    let __pty_mark_142 = run.write(b"\x1b[D");
    let __pty_mark_143 = run.write(b"\r");
    let sent = run.wait_screen_reporting(
        __pty_mark_143,
        "the pending-choice notice",
        |grid| shows(grid, "thinking medium applies when this turn ends"),
        || session_model_changed(&setup),
    );
    // The chips hold the old level through the send; only the notice
    // names the new one.
    assert_card_stale(&sent, "medium");
    interrupt_turn(&mut run);
    // The loop admits the queued choice at the post-interrupt boundary
    // and applies it: the card names the model with the chosen level,
    // with no new notice of its own.
    let applied = run.wait_screen_reporting(
        __pty_mark_143,
        "the applied choice",
        |grid| card_applies(grid, "fake/m", Some("medium")),
        || session_model_changed(&setup),
    );
    assert_card_applies(&applied, "fake/m", Some("medium"));
    quit_live(run);
}

#[test]
fn choosing_a_model_while_idle_applies_at_once_with_no_pending_notice() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([support::hello()]).unwrap();
    provider_thinking_pair(&setup, &server);
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_144 = run.ready();
    let __pty_mark_145 = run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    // An idle warm-up turn proves the hub answers before the picker
    // opens, so the choice below sends while idle, not mid-turn.
    let __pty_mark_146 = run.write(b"say hi\r");
    run.wait_screen(__pty_mark_146, "the reply", |grid| {
        grid.contents.contains("Hel")
    });
    let __pty_mark_147 = run.turn_finished(__pty_mark_146);
    let __pty_mark_148 = run.write(b"\x0c");
    run.wait_screen_reporting(
        __pty_mark_148,
        "the open picker",
        |grid| shows(grid, "Type to search"),
        || session_model_changed(&setup),
    );
    let __pty_mark_149 = run.write(b"n");
    run.wait_screen_reporting(
        __pty_mark_149,
        "the filtered list",
        |grid| shows(grid, "1 of 3 models"),
        || session_model_changed(&setup),
    );
    let __pty_mark_150 = run.write(b"\r");
    // The idle switch applies at once: the card names the new model with
    // no pending notice on the way there.
    let switched = run.wait_screen_reporting(
        __pty_mark_150,
        "the session on fake/n",
        |grid| shows(grid, "fake/n") && !shows(grid, "Type to search"),
        || session_model_changed(&setup),
    );
    assert!(
        !shows(&switched, "applies when this turn ends"),
        "no pending notice while idle: {:?}",
        switched.rows
    );
    quit_live(run);
}

#[test]
fn choosing_an_unreadable_model_mid_turn_replaces_the_pending_notice_with_its_rejection() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([stalled()]).unwrap();
    provider_thinking_pair(&setup, &server);
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_151 = run.ready();
    let __pty_mark_152 = run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    let __pty_mark_153 = run.write(b"say hi\r");
    run.wait_screen(__pty_mark_153, "the running turn", |grid| {
        working_elapsed(&grid.contents)
    });
    let __pty_mark_154 = run.write(b"\x0c");
    run.wait_screen_reporting(
        __pty_mark_154,
        "the open picker",
        |grid| shows(grid, "Type to search"),
        || session_model_changed(&setup),
    );
    // "om" keeps only `other/om`: the count names one row of the three
    // installed models.
    let __pty_mark_155 = run.write(b"om");
    run.wait_screen_reporting(
        __pty_mark_155,
        "the filtered list",
        |grid| shows(grid, "1 of 3 models"),
        || session_model_changed(&setup),
    );
    let __pty_mark_156 = run.write(b"\r");
    run.wait_screen_reporting(
        __pty_mark_156,
        "the pending-choice notice",
        |grid| shows(grid, "other/om applies when this turn ends"),
        || session_model_changed(&setup),
    );
    // Esc interrupts the running turn; the loop then admits the queued
    // choice and prepares it, and preparing it runs the key command,
    // which exits at once, so the session rejects with
    // `credential_missing`: "nothing is stored in
    // credentials/other/default, and `sh` failed (exit status: 1)"
    // (`config::Credentials`, "The one precedence"). The notice row
    // cuts the long message short, so the wait names the head that fits
    // on screen. The rejection takes the pending notice's place, and the
    // card keeps the old chips.
    let __pty_mark_157 = run.write(b"\x1b[27u");
    run.wait_screen(__pty_mark_157, "the interrupted turn", |grid| {
        grid.alternate_screen && grid.contents.contains("interrupted")
    });
    let rejected = run.wait_screen_reporting(
        __pty_mark_157,
        "the rejection notice",
        |grid| shows(grid, "nothing is stored in credentials"),
        || session_model_changed(&setup),
    );
    assert!(
        shows(&rejected, "credential_missing"),
        "the rejection notice names its code: {:?}",
        rejected.rows
    );
    assert!(
        !shows(&rejected, "applies when this turn ends"),
        "the rejection replaces the pending notice: {:?}",
        rejected.rows
    );
    assert_card_stale(&rejected, "other/om");
    quit_live(run);
}

/// Drives the same switch through the picker or its label shortcut.
fn credential_journey(pick: Option<&[u8]>) {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello(), text_reply("The credential answer.")]).unwrap();
    provider(&setup, &server);
    labels(&setup, "home", &["home", "work"]);
    let before = snapshot_config(&setup);
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_158 = run.ready();
    let __pty_mark_159 = run.write(b"first\r");
    let __pty_mark_160 = run.turn_finished(__pty_mark_159);
    assert_eq!(server.requests().len(), 1);
    assert_fingerprint(&server.requests()[0], "Bearer home-key");
    let id = only_session(&setup);
    let credential_mark = match pick {
        Some(key) => {
            let __pty_mark_161 = run.write(b"/credential\r");
            let grid = run.wait_screen(__pty_mark_161, "the credential picker on home", |grid| {
                grid.contents.contains("Credentials")
                    && grid.rows.iter().any(|row| row.contains("home  ● current"))
            });
            assert!(grid.rows.iter().any(|row| row.contains("work")));
            let __pty_mark_162 = run.write(b"\x1b[B");
            run.write(key)
        }
        None => run.write(b"/credential work\r"),
    };
    run.wait_screen(credential_mark, "the cache rebuild notice", |grid| {
        grid.contents.contains("cache_rebuild")
    });
    let __pty_mark_164 = run.write(b"second\r");
    assert!(
        server.await_requests(2, setup.deadline),
        "the second request"
    );
    run.wait_screen(__pty_mark_164, "the second answer", |grid| {
        grid.contents.contains("The credential answer.")
    });
    let __pty_mark_165 = run.turn_finished(__pty_mark_164);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_fingerprint(&requests[1], "Bearer work-key");
    let mut expected = opened_kinds(false);
    expected.extend(["model_changed", "preamble_built"]);
    expected.extend(resumed_turn_kinds());
    let events = wait_session_events(&setup, &id, &expected);
    assert_eq!(support::kinds(&events), expected);
    let changed: Vec<_> = events
        .iter()
        .filter(|line| line["kind"] == "model_changed")
        .collect();
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0]["payload"]["before"]["credential"], "home");
    assert_eq!(changed[0]["payload"]["after"]["credential"], "work");
    assert_eq!(changed[0]["payload"]["source"], "driver");
    if pick == Some(b"\x13".as_slice()) {
        assert_config_unchanged(&setup, &before);
    } else {
        let config: Value =
            serde_json::from_slice(&fs::read(setup.home().join("config.json")).unwrap()).unwrap();
        assert_eq!(config["providers"]["fake"]["credential"], "work");
    }
    quit_live(run);
}

#[test]
fn credential_picker_switches_and_saves_the_label() {
    credential_journey(Some(b"\r"));
}

#[test]
fn credential_picker_ctrl_s_switches_this_session_only() {
    credential_journey(Some(b"\x13"));
}

#[test]
fn credential_with_a_label_switches_and_saves() {
    credential_journey(None);
}

/// Stores `<label>-key` under `label` through the open `/login` list, then
/// leaves the reviewer step without saving, back on the list.
#[track_caller]
fn log_in_as(run: &mut support::pty::Run, label: &str) {
    let mark = run.write(b"\r");
    run.wait_screen(mark, "the key entry", |grid| shows(grid, "Key for fake:"));
    run.write(format!("{label}-key").as_bytes());
    run.write(b"\t");
    let mark = run.write(label.as_bytes());
    run.wait_screen(mark, "the typed label", |grid| shows(grid, label));
    let mark = run.write(b"\r");
    run.wait_screen(mark, "the reviewer step", |grid| {
        shows(grid, "Enter/Space save")
    });
    let mark = run.write(b"\x1b[27u");
    run.wait_screen(mark, "the provider list again", |grid| {
        shows(grid, "Enter log in")
    });
}

/// One person's two accounts from a terminal attached to `hub`'s sessions:
/// log both in, take a turn, switch, take a turn, log the second out, and
/// start a new session. `client` is the other device, or `None` for a
/// terminal on the hub's own machine (see `docs/testing/journeys.md`).
fn account_journey(hub: &support::Setup, server: &ProviderServer, client: Option<&support::Setup>) {
    let mut run = match client {
        Some(client) => terminal(client, 120, 32, &["--hub", "box"], &[]),
        None => terminal(hub, 120, 32, &[], &[]),
    };
    run.wait_screen_any("the first-run login", |grid| shows(grid, "Log in"));
    run.ready();
    log_in_as(&mut run, "home");
    log_in_as(&mut run, "work");
    let mark = run.write(b"\x1b[27u");
    run.wait_screen(mark, "the login list closed", |grid| !shows(grid, "Log in"));
    if client.is_some() {
        // Another device carries no workspace of the hub's: choose one.
        let mark = run.write(b"w");
        run.wait_screen(mark, "the focused hub workspace", |grid| shows(grid, "› w"));
        let mark = run.write(b"\r");
        run.wait_screen(mark, "the chosen hub workspace", |grid| {
            !shows(grid, "Workspaces") && !shows(grid, "[no workspace]")
        });
    }
    assert!(server.requests().is_empty(), "logging in bills nothing");

    let mark = run.write(b"first\r");
    run.turn_finished(mark);
    assert_eq!(server.requests().len(), 1);
    assert_fingerprint(&server.requests()[0], "Bearer home-key");

    let mark = run.write(b"/credential work\r");
    run.wait_screen(mark, "the cache rebuild notice", |grid| {
        shows(grid, "cache_rebuild")
    });
    let mark = run.write(b"second\r");
    assert!(server.await_requests(2, hub.deadline), "the second request");
    run.turn_finished(mark);
    assert_eq!(server.requests().len(), 2);
    assert_fingerprint(&server.requests()[1], "Bearer work-key");

    let mark = run.write(b"/logout\r");
    run.wait_screen(mark, "the logout list", |grid| shows(grid, "Enter delete"));
    // The account in use, `work`, is listed first and focused.
    let mark = run.write(b"\r");
    run.wait_screen(mark, "the confirmation", |grid| {
        shows(grid, "Delete fake/work?")
    });
    let mark = run.write(b"\r");
    run.wait_screen(mark, "the removed account", |grid| {
        shows(grid, "Removed credentials/fake/work")
    });
    assert!(!hub.home().join("credentials/fake/work").exists());
    assert!(hub.home().join("credentials/fake/home").exists());
    let mark = run.write(b"\x1b[27u");
    run.wait_screen(mark, "the logout list closed", |grid| {
        !shows(grid, "Enter delete")
    });

    // A new session asks for the account this one was using: it is refused,
    // and the other account is not billed in its place.
    let mark = run.write(b"/clear\r");
    run.wait_screen(mark, "the refused new session", |grid| {
        shows(grid, "credential_missing")
    });
    assert_eq!(server.requests().len(), 2, "nothing sent after logout");
    quit_live(run);
}

/// A hub-side provider whose only keys are the ones `/login` stores, with
/// the first-run import offer already answered.
fn account_provider(setup: &support::Setup, server: &ProviderServer) {
    provider_full(setup, &json!({}), server, None, "FIBER_TEST_NO_KEY");
    for receipt in ["import-claude-code.json", "import-codex.json"] {
        write_json(
            &setup.home().join(receipt),
            &json!({"source": receipt, "imported_at": 1}),
        );
    }
}

#[test]
fn login_does_not_mark_the_package_default_reviewer_as_saved() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([]).unwrap();
    account_provider(&setup, &server);
    let path = setup.home().join("extensions/fake/providers/fake.json");
    let mut data: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    data["reviewer_model"] = json!("m");
    write_json(&path, &data);
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first-run login", |grid| shows(grid, "Log in"));
    run.ready();
    let mark = run.write(b"\r");
    run.wait_screen(mark, "the key entry", |grid| shows(grid, "Key for fake:"));
    run.write(b"key");
    let mark = run.write(b"\r");
    let grid = run.wait_screen(mark, "the reviewer step with no reviewer saved", |grid| {
        shows(grid, "Enter/Space save") && shows(grid, "1) m") && !shows(grid, "(saved)")
    });
    // settled: `grid` is the grid the reviewer wait above returned.
    assert!(
        !grid.contents.contains("(saved)"),
        "no reviewer is saved: {grid:?}"
    );
}

#[test]
fn each_account_is_billed_after_a_switch_and_not_after_logout() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    account_provider(&setup, &server);
    account_journey(&setup, &server, None);
}

#[test]
fn each_account_is_billed_after_a_switch_and_not_after_logout_from_another_device() {
    let hub = support::Setup::new();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    account_provider(&hub, &server);
    let served = installed_hub(&hub);
    let client = paired_client(&hub, &served, false);
    let _session = support::SessionGuard::arm(
        hub.deadline,
        &hub.home(),
        &hub.workspace().to_string_lossy(),
    );
    account_journey(&hub, &server, Some(&client));
    // The other device stored neither account.
    assert!(!client.home().join("credentials/fake").exists());
    reap_served(served);
}

/// Installs both credential-taking providers in one extension.
fn credential_provider_pair(setup: &support::Setup, server: &ProviderServer) {
    let source = setup.root.path().join("credential-pair");
    let url = format!("{}/v1", server.url());
    write_json(
        &source.join("extension.json"),
        &json!({"name":"credential-pair", "version":"v0.0.0", "fiber":"0.0.0", "api":1,
        "providers":{"fake":[url], "other":[url]}}),
    );
    for (name, model) in [("fake", "m"), ("other", "n")] {
        write_json(
            &source.join(format!("providers/{name}.json")),
            &json!({"name":name, "credential":{"env":"FIBER_TEST_FAKE_KEY"},
            "models":[{"id":model,"protocol":"openai-responses","base_url":url,"context_window":100000}]}),
        );
    }
    let request = extensions::Request::Path(source);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.0.0",
        None,
    );
    for (provider, names) in [("fake", ["home", "work"]), ("other", ["day", "night"])] {
        for name in names {
            config::store_credential(
                &setup.home(),
                provider,
                name,
                &config::Secret::new(format!("{name}-key\n")),
            )
            .unwrap();
        }
    }
    write_json(
        &setup.home().join("config.json"),
        &json!({"model":"fake/m", "providers":{"fake":{"credential":"home"},"other":{"credential":"day"}},"hub":{"idle_exit_ms":1000}}),
    );
}

#[test]
fn credential_after_a_queued_model_switch_saves_to_the_queued_provider() {
    // The credential-pair extension supplies both providers and the selected model.
    let setup = support::Setup::without_provider();
    let server = ProviderServer::start([
        calls_echo_hi(),
        hello(),
        text_reply("The queued credential answer."),
    ])
    .unwrap();
    credential_provider_pair(&setup, &server);
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision":"ask", "tool":"shell", "prefix":"echo hi"})
        ),
    )
    .unwrap();
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_166 = run.ready();
    let __pty_mark_167 = run.write(b"first\r");
    run.wait_screen(__pty_mark_167, "the pending approval", |grid| {
        grid.contents.contains("Allow once")
    });
    assert_eq!(server.requests().len(), 1);
    assert_fingerprint(&server.requests()[0], "Bearer home-key");
    let id = only_session(&setup);
    // Put the approval aside without answering it so commands reach the draft.
    let __pty_mark_168 = run.write(b"\x1b[27u");
    run.wait_screen(__pty_mark_168, "the approval put aside", |grid| {
        grid.contents.contains("approvals waiting")
    });
    let __pty_mark_169 = run.write(b"/model\r");
    run.wait_screen(__pty_mark_169, "the model picker", |grid| {
        grid.contents.contains("Type to search")
    });
    let __pty_mark_170 = run.write(b"n");
    run.wait_screen(__pty_mark_170, "the other model", |grid| {
        grid.contents.contains("1 of 2 models")
    });
    let __pty_mark_171 = run.write(b"\r");
    // The model is written only after its command is accepted. Its exact
    // saved value proves admission while the approval still holds the turn.
    loop {
        let config: Value =
            serde_json::from_slice(&fs::read(setup.home().join("config.json")).unwrap()).unwrap();
        if config["model"] == "other/n" {
            break;
        }
        assert!(
            !setup.deadline.left().is_zero(),
            "the model command's acceptance to save other/n"
        );
        thread::yield_now();
    }
    let __pty_mark_172 = run.write(b"/credential night\r");
    // Saving this label proves the credential switch was admitted on other,
    // before the approval is released, not merely dispatched on the terminal.
    loop {
        let config: Value =
            serde_json::from_slice(&fs::read(setup.home().join("config.json")).unwrap()).unwrap();
        if config["providers"]["other"]["credential"] == "night" {
            break;
        }
        assert!(
            !setup.deadline.left().is_zero(),
            "the credential command's acceptance to save night"
        );
        thread::yield_now();
    }
    let __pty_mark_173 = run.write(b"\x1ba");
    run.wait_screen(__pty_mark_173, "the approval reopened", |grid| {
        grid.contents.contains("Allow once")
    });
    let __pty_mark_174 = run.write(b"\r");
    let __pty_mark_175 = run.turn_finished(__pty_mark_174);
    assert!(
        server.await_requests(2, setup.deadline),
        "the first turn's follow-up"
    );
    let __pty_mark_176 = run.write(b"second\r");
    assert!(
        server.await_requests(3, setup.deadline),
        "the second turn's request"
    );
    run.wait_screen(__pty_mark_176, "the queued credential answer", |grid| {
        grid.contents.contains("The queued credential answer.")
    });
    let __pty_mark_177 = run.turn_finished(__pty_mark_176);
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert_fingerprint(&requests[2], "Bearer night-key");
    let body: Value = serde_json::from_slice(&requests[2].body).unwrap();
    assert_eq!(body["model"], "n");
    let config: Value =
        serde_json::from_slice(&fs::read(setup.home().join("config.json")).unwrap()).unwrap();
    assert_eq!(config["providers"]["fake"]["credential"], "home");
    assert_eq!(config["providers"]["other"]["credential"], "night");
    let mut expected = Vec::new();
    expected.extend_from_slice(QUEUED_CREDENTIAL_SESSION_START_KINDS);
    expected.extend_from_slice(QUEUED_CREDENTIAL_APPROVAL_TURN_KINDS);
    expected.extend_from_slice(QUEUED_CREDENTIAL_FIRST_REPLY_KINDS);
    expected.extend_from_slice(QUEUED_CREDENTIAL_SWITCH_KINDS);
    expected.extend(resumed_turn_kinds());
    assert!(same_kind_multiset(
        &["session_started", "turn_started"],
        &["turn_started", "session_started"],
    ));
    assert!(!same_kind_multiset(
        &["session_started", "turn_started"],
        &["session_started"],
    ));
    assert!(!same_kind_multiset(
        &["session_started", "turn_started"],
        &["session_started", "session_started"],
    ));
    let events = wait_session_events_multiset(&setup, &id, &expected);
    support::assert_kinds_multiset(&events, &expected, &[], None, support::COUNT_DOC);
    let kinds = support::kinds(&events);
    assert_eq!(
        kinds.first(),
        Some(&"session_started"),
        r#"`docs/events.md`, "`session_started`": Durable. The first line of every session's log."#
    );
    fakes::event_kinds::assert_order(
        &kinds,
        ("session_started", "fiber_started"),
        fakes::event_kinds::Relation::JustBefore,
        r#"`docs/events.md`, "`fiber_started`": Durable. The first line a process writes when it resumes a session; in a new session it follows `session_started`, which is always the log's first line."#,
    );
    fakes::event_kinds::assert_order(
        &kinds,
        ("fiber_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        r#"`docs/events.md`, "`preamble_built`": `preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request."#,
    );
    fakes::event_kinds::assert_order(
        &kinds,
        ("preamble_built", "turn_started"),
        fakes::event_kinds::Relation::After,
        r#"`docs/events.md`, "`preamble_built`": Lines the turn-start checks write, `preamble_built`, `instruction_file`, `skills_changed` and their notices, come before that turn's `turn_started`, so each belongs to the turn it opens."#,
    );
    for start in events
        .iter()
        .filter(|line| line["kind"] == "assistant_message_started")
    {
        let action_id = start["action_id"]
            .as_str()
            .expect("assistant_message_started carries an action id");
        let action: Vec<Value> = events
            .iter()
            .filter(|line| line["action_id"] == action_id)
            .cloned()
            .collect();
        for item_kind in ["text_completed", "tool_call_requested"] {
            if action.iter().any(|line| line["kind"] == item_kind) {
                fakes::event_kinds::assert_order(
                    &action,
                    ("assistant_message_started", item_kind),
                    fakes::event_kinds::Relation::After,
                    r#"`docs/events.md`, "`text_completed`": A reply's items are logged in the order the model produced them: its `text_completed`, `reasoning_completed` and `tool_call_requested` lines follow its `assistant_message_started` in that order, and its `assistant_message_completed` closes it."#,
                );
                fakes::event_kinds::assert_order(
                    &action,
                    (item_kind, "assistant_message_completed"),
                    fakes::event_kinds::Relation::After,
                    r#"`docs/events.md`, "`assistant_message_completed`": A reply's items are logged in the order the model produced them: its `text_completed`, `reasoning_completed` and `tool_call_requested` lines follow its `assistant_message_started` in that order, and its `assistant_message_completed` closes it."#,
                );
            }
        }
    }
    let changed: Vec<_> = events
        .iter()
        .filter(|line| line["kind"] == "model_changed")
        .collect();
    assert_eq!(changed.len(), 2);
    assert_eq!(changed[0]["payload"]["before"]["model"], "fake/m");
    assert_eq!(changed[0]["payload"]["before"]["credential"], "home");
    assert_eq!(changed[0]["payload"]["after"]["model"], "other/n");
    assert_eq!(changed[0]["payload"]["after"]["credential"], "day");
    assert_eq!(changed[1]["payload"]["before"]["credential"], "day");
    assert_eq!(changed[1]["payload"]["after"]["credential"], "night");
    for change in changed {
        assert_eq!(change["payload"]["source"], "driver");
    }
    let last_change = events
        .iter()
        .rposition(|line| line["kind"] == "model_changed")
        .expect("the queued model changes are present");
    fakes::event_kinds::assert_order(
        &events[last_change..],
        ("model_changed", "preamble_built"),
        fakes::event_kinds::Relation::After,
        r#"`docs/events.md`, "`preamble_built`": `preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request."#,
    );
    fakes::event_kinds::assert_order(
        &events[last_change..],
        ("preamble_built", "turn_started"),
        fakes::event_kinds::Relation::After,
        r#"`docs/events.md`, "`preamble_built`": Lines the turn-start checks write, `preamble_built`, `instruction_file`, `skills_changed` and their notices, come before that turn's `turn_started`, so each belongs to the turn it opens."#,
    );
    quit_live(run);
}

/// The `user` input texts of an `openai-responses` request body, in
/// order: the prompts the turn carries, oldest first.
fn user_texts(body: &[u8]) -> Vec<String> {
    let body: Value = serde_json::from_slice(body).unwrap();
    body["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["role"] == "user")
        .filter_map(|item| item["content"].as_str().map(str::to_owned))
        .collect()
}

/// Refusing an unknown slash command keeps the draft, shows the exact
/// notice and sends nothing; a path first word is sent, and a skill the
/// turn-start `commands` answer discovers runs by name on the next
/// submit. The provider's recorded requests prove the refused text
/// never went out: none carries the refused name.
#[test]
fn unknown_slash_is_refused_while_paths_and_fresh_skills_are_sent() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([
        reply("First reply."),
        reply("Path reply."),
        reply("Second reply."),
        reply("Skill reply."),
    ])
    .unwrap();
    provider(&setup, &server);
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_178 = run.ready();
    let __pty_mark_179 = run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    // A first prompt attaches the session.
    let __pty_mark_180 = run.write(b"first marker\r");
    assert!(
        server.await_requests(1, setup.deadline),
        "the first turn's request"
    );
    run.wait_screen(__pty_mark_180, "the first reply", |grid| {
        grid.contents.contains("First reply.")
    });
    let __pty_mark_181 = run.turn_finished(__pty_mark_180);
    // The unknown command is refused: the exact notice shows, keeping
    // the draft, and no prompt goes out for it.
    let __pty_mark_182 = run.write(b"/nosuch\r");
    run.wait_screen(__pty_mark_182, "the unknown-command notice", |grid| {
        grid.contents
            .contains("Unknown command /nosuch. Type / for the list.")
    });
    // Clearing the kept draft, then sending a path: the path goes out
    // as a prompt and answers.
    let __pty_mark_183 = run.write(b"\x03");
    let __pty_mark_184 = run.write(b"/usr/bin/env\r");
    assert!(
        server.await_requests(2, setup.deadline),
        "the path turn's request"
    );
    run.wait_screen(__pty_mark_184, "the path reply", |grid| {
        grid.contents.contains("Path reply.")
    });
    let __pty_mark_185 = run.turn_finished(__pty_mark_184);
    // A skill created after the path turn completes is discovered at
    // the next turn start: its name runs on the submit after that.
    fs::create_dir_all(setup.root.path().join(".agents/skills/tdd")).unwrap();
    fs::write(
        setup.root.path().join(".agents/skills/tdd/SKILL.md"),
        "---\nname: tdd\ndescription: Tests first.\n---\nWrite the failing test first.\n",
    )
    .unwrap();
    let __pty_mark_186 = run.write(b"second marker\r");
    assert!(
        server.await_requests(3, setup.deadline),
        "the second turn's request"
    );
    run.wait_screen(__pty_mark_186, "the second reply", |grid| {
        grid.contents.contains("Second reply.")
    });
    let __pty_mark_187 = run.turn_finished(__pty_mark_186);
    let __pty_mark_188 = run.write(b"/tdd\r");
    assert!(
        server.await_requests(4, setup.deadline),
        "the skill turn's request"
    );
    run.wait_screen(__pty_mark_188, "the skill reply", |grid| {
        grid.contents.contains("Skill reply.")
    });
    let __pty_mark_189 = run.turn_finished(__pty_mark_188);
    // The refused text never went out: no recorded request carries
    // it. Each submitted prompt reached the provider: the path went
    // out as written, and the skill turn carries the discovered
    // skill's body.
    let requests = server.requests();
    assert!(
        !requests.is_empty(),
        "at least one request reached the provider"
    );
    for (at, request) in requests.iter().enumerate() {
        for text in user_texts(&request.body) {
            assert!(
                !text.contains("nosuch"),
                "request {at} carries the refused text: {text}"
            );
        }
    }
    let lasts: Vec<Vec<String>> = requests
        .iter()
        .map(|request| user_texts(&request.body))
        .collect();
    for want in ["first marker", "/usr/bin/env", "second marker"] {
        assert!(
            lasts
                .iter()
                .any(|texts| texts.last().is_some_and(|text| text == want)),
            "no request carries {want:?}: {lasts:?}"
        );
    }
    assert!(
        lasts.iter().any(|texts| texts
            .last()
            .is_some_and(|text| text.contains("Write the failing test first."))),
        "{lasts:?}"
    );
    quit_live(run);
}

/// `/compact focus on X` restarts the context from a note requested with
/// those instructions and draws the compaction band; the command's retired
/// name is an unknown command that sends nothing.
#[test]
fn compact_with_instructions_restarts_from_a_note_that_names_them() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([reply("First reply."), reply("The note.")]).unwrap();
    provider(&setup, &server);
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_190 = run.ready();
    let __pty_mark_191 = run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    // A first prompt attaches the session. A step is one round-trip and a
    // reply with no tool call ends the turn, so the turn makes one request
    // (`docs/loop.md`, "One step").
    let __pty_mark_192 = run.write(b"first marker\r");
    assert!(
        server.await_requests(1, setup.deadline),
        "the first turn's request"
    );
    run.wait_screen(__pty_mark_192, "the first reply", |grid| {
        grid.contents.contains("First reply.")
    });
    let __pty_mark_193 = run.turn_finished(__pty_mark_192);
    // The command asks the model for a note, naming the instructions: one
    // note request, making two in all (`docs/compaction.md`, "A person":
    // "Fiber asks for the note exactly as for an automatic compaction").
    let __pty_mark_194 = run.write(b"/compact focus on X\r");
    assert!(server.await_requests(2, setup.deadline), "the note request");
    let requests = server.requests();
    let texts = user_texts(&requests[1].body);
    let at = texts
        .iter()
        .position(|text| text.contains("The person asked that the next stretch of work focus on:"))
        .unwrap_or_else(|| panic!("the focus section is in the note request: {texts:?}"));
    assert!(texts[at].ends_with("focus on X"), "{:?}", texts[at]);
    run.wait_screen(__pty_mark_194, "the compaction band", |grid| {
        grid.contents
            .contains(" ⇄ compaction · you asked with /compact")
    });
    // The retired name is refused: the exact notice shows and nothing
    // more goes out (`docs/tui.md`, "Slash commands": an unrecognised
    // `/name` is refused and kept in the input box), so the count stays two.
    let __pty_mark_195 = run.write(b"/handoff\r");
    run.wait_screen(__pty_mark_195, "the unknown-command notice", |grid| {
        grid.contents
            .contains("Unknown command /handoff. Type / for the list.")
    });
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "the refused command sent nothing");
    for (at, request) in requests.iter().enumerate() {
        for text in user_texts(&request.body) {
            assert!(
                !text.contains("/handoff"),
                "request {at} carries the refused text: {text}"
            );
        }
    }
    // The refused draft is kept; clear it before quitting.
    let __pty_mark_196 = run.write(b"\x03");
    quit_live(run);
}

/// `/hooks` lists one hook from the first-party configuration registrar,
/// one ordinary extension hook and one watcher, and names its empty state
/// with none registered.
/// The terminal types the command and asserts on the screen, so the
/// driver's answer reaches the swapped view it opens.
#[test]
fn hooks_lists_registered_rows_and_names_its_empty_state() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    provider(&setup, &server);
    let hooks = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions/hooks");
    let request = extensions::Request::Path(hooks);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.0.0",
        None,
    );
    write_json(
        &setup.home().join("config/hooks.json"),
        &json!({"hooks": {"audit": {
            "point": "before_tool",
            "command": "/bin/true",
            "args": [],
            "timeout": 5000,
            "on_failure": "blocking"
        }}}),
    );
    let source = setup.root.path().join("hookbox");
    std::fs::create_dir_all(&source).unwrap();
    write_json(
        &source.join("extension.json"),
        &json!({"name": "hookbox", "version": "v0.0.0", "fiber": "0.0.0", "api": 1}),
    );
    std::fs::write(
        source.join("init.lua"),
        "fiber.hook(\"before_tool\", { timeout = 5000, on_failure = \"blocking\", run = function() end })\n\
         fiber.watch({ \"turn_completed\" }, { timeout = 5000, run = function() end })\n",
    )
    .unwrap();
    let request = extensions::Request::Path(source);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.0.0",
        None,
    );
    let second = setup.root.path().join("second");
    std::fs::create_dir_all(&second).unwrap();
    write_json(
        &second.join("extension.json"),
        &json!({"name": "second", "version": "v0.0.0", "fiber": "0.0.0", "api": 1}),
    );
    std::fs::write(
        second.join("init.lua"),
        "fiber.hook(\"after_tool\", { phase = \"sanitize\", timeout = 5000, on_failure = \"non-blocking\", run = function() end })\n",
    )
    .unwrap();
    let request = extensions::Request::Path(second);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.0.0",
        None,
    );
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_197 = run.ready();
    let __pty_mark_198 = run.write(b"first marker\r");
    assert!(
        server.await_requests(1, setup.deadline),
        "the first turn's request"
    );
    run.wait_screen(__pty_mark_198, "the first reply", |grid| {
        grid.contents.contains("Hello.")
    });
    let __pty_mark_199 = run.write(b"/hooks\r");
    run.wait_screen(__pty_mark_199, "the hooks rows", |grid| {
        grid.contents.contains("Hooks")
            && grid.contents.contains("audit")
            && grid.contents.contains("hookbox")
            && grid.contents.contains("second")
            && grid.contents.contains("before_tool")
            && grid.contents.contains("after_tool")
            && grid.contents.contains("blocking")
            && grid.contents.contains("non-blocking")
            && grid.contents.contains("watcher")
    });
    quit_live(run);
    let empty = support::Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    provider(&empty, &server);
    let mut run = terminal(&empty, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_200 = run.ready();
    let __pty_mark_201 = run.write(b"first marker\r");
    assert!(
        server.await_requests(1, empty.deadline),
        "the empty session's first turn"
    );
    run.wait_screen(__pty_mark_201, "the first reply", |grid| {
        grid.contents.contains("Hello.")
    });
    let __pty_mark_202 = run.write(b"/hooks\r");
    run.wait_screen(__pty_mark_202, "the empty hooks view", |grid| {
        grid.contents.contains("Hooks") && grid.contents.contains("No hooks")
    });
    quit_live(run);
}

#[test]
fn two_shadowed_skills_show_one_row_once_per_terminal_run() {
    // Two Repository skills, each shadowed by the same name in the
    // person's `~/.agents/skills`: the first session stacks one grouped row, and
    // a second session in the same terminal run stacks none (`#3679`,
    // "The rule"; `docs/tui.md`, "Notices": one pass stacks one grouped
    // row, and a notice shown once does not show again in the same run).
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    provider(&setup, &server);
    for name in ["dup00", "dup01"] {
        let body =
            format!("---\nname: {name}\ndescription: {name} skill.\n---\n{name} does things.\n");
        let winner = setup.workspace().join(".agents/skills").join(name);
        fs::create_dir_all(&winner).unwrap();
        fs::write(winner.join("SKILL.md"), &body).unwrap();
        let loser = setup.root.path().join(".agents/skills").join(name);
        fs::create_dir_all(&loser).unwrap();
        fs::write(loser.join("SKILL.md"), &body).unwrap();
    }

    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_203 = run.ready();
    // Home starts no session: the first prompt opens the run's first
    // session, whose opening stacks the grouped row.
    let __pty_mark_204 = run.write(b"say hi\r");
    // One grouped row for the run's first session, directly above the
    // input box (`docs/tui.md`, "Notices": one row per code, above the
    // working line).
    let grid = run.wait_screen(__pty_mark_204, "the grouped shadow notice", |grid| {
        grid.rows
            .iter()
            .any(|row| row.contains("2 skills are shadowed"))
    });
    assert_eq!(
        grid.rows
            .iter()
            .filter(|row| row.contains("skills are shadowed"))
            .count(),
        1,
        "one visible row"
    );
    let row = grid
        .rows
        .iter()
        .position(|row| row.contains("2 skills are shadowed"))
        .expect("the notice row");
    // The notice sits under the composed content, above the input box:
    // the input's `›` is the last such row on the grid (`docs/tui.md`,
    // "Notices": rows sit above the working line).
    let input = grid
        .rows
        .iter()
        .rposition(|row| row.contains("›"))
        .expect("the input row");
    assert!(
        row < input,
        "the notice row {row} sits above the input row {input}"
    );
    // The first turn completes before dismissal, so Esc leaves navigate
    // mode without cancelling it and the layout stays put for the focus
    // walk (`docs/testing.md`, "Waits and timeouts": turn_finished, not
    // a real-clock wait).
    let __pty_mark_205 = run.turn_finished(__pty_mark_204);
    // Dismiss the row through keyboard focus on its ✕, so the second
    // session's absence is observable without waiting for the 10 s fade
    // (`docs/testing.md`, "Waits and timeouts": no real-clock wait). The
    // run already showed the grouped text, so the identical notice stays
    // suppressed. Enter on the dismiss cross dismisses; Esc leaves
    // navigate mode so the next prompt goes to the input box.
    focus_notice(&mut run, "skills are shadowed");
    let grid = run.wait_screen(__pty_mark_205, "the notice focused", |grid| {
        grid.rows
            .iter()
            .any(|row| row.contains("2 skills are shadowed"))
    });
    let before = reversed_cells(&grid);
    let __pty_mark_206 = run.write(b"\x1b[B");
    run.wait_screen(__pty_mark_206, "the dismiss cross focused", |next| {
        reversed_cells(next) != before
    });
    let __pty_mark_207 = run.write(b"\r");
    run.wait_screen(__pty_mark_207, "the dismissed row clears", |grid| {
        !grid.contents.contains("skills are shadowed")
    });
    run.wait_screen(__pty_mark_207, "the input box back", |grid| {
        let mut inverse = reversed_cells(grid).into_iter();
        let Some((x, y)) = inverse.next() else {
            return false;
        };
        inverse.next().is_none()
            && x >= 2
            && grid.cell(x - 2, y).symbol == "›"
            && grid.cell(x - 1, y).symbol == " "
            && grid.cell(x, y).symbol == " "
    });
    // `/new` goes home with the cursor in the input box; the next prompt
    // starts the second session beside the first. Its identical opening
    // notice shows no row again, since the run already showed it
    // (`docs/tui.md`, "Notices").
    let __pty_mark_209 = run.write(b"/new\r");
    run.wait_screen(__pty_mark_209, "home for the second session", |grid| {
        grid.contents.contains("Enter starts a session")
    });
    let __pty_mark_210 = run.write(b"say hi\r");
    let dir = sessions(&setup);
    fakes::wait_until("the second session", setup.deadline, move || {
        support::read_dir_entries(&dir, fs::read_dir(&dir), true)
            .is_some_and(|entries| entries.len() == 2)
    });
    let grid = run.wait_screen(__pty_mark_210, "the second session's reply", |grid| {
        grid.contents.contains("Hello.")
    });
    // No repeat in the second session (`docs/tui.md`, "Notices": a notice
    // shown once does not show again in the same run).
    assert!(
        !grid.contents.contains("skills are shadowed"),
        "no repeat in a second session"
    );
    quit_live(run);
}

#[test]
fn first_run_completed_setup_skips_login_and_model_picker() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    provider(&setup, &server);
    fs::remove_file(setup.home().join("config.json")).unwrap();
    let configured = ask(
        &setup,
        &["setup", "--model", "fake/m", "--no-hub", "--no-completions"],
    );
    assert_eq!(configured.status.code(), Some(0), "{configured:?}");
    let mut config: Value =
        serde_json::from_str(&fs::read_to_string(setup.home().join("config.json")).unwrap())
            .unwrap();
    config["hub"]["idle_exit_ms"] = json!(200);
    write_json(&setup.home().join("config.json"), &config);
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    let grid = run.wait_screen_any("configured home", |grid| grid.contents.contains("›"));
    assert!(!grid.contents.contains("Log in"), "{grid:?}");
    // settled: `grid` is the grid the wait above returned.
    assert!(!grid.contents.contains("Choose a model"), "{grid:?}");
    let __pty_mark_211 = run.ready();
    let __pty_mark_212 = run.write(b"\x03\x03\r");
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

fn install_function_provider(setup: &support::Setup, name: &str) {
    let dir = setup.home().join("extensions").join(name);
    support::package::copy_package(name, &dir, "", "");
    support::write_record(&dir);
}

#[test]
fn remote_login_list_omits_function_credential_providers() {
    let hub = support::Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    provider(&hub, &server);
    install_function_provider(&hub, "bedrock");
    install_function_provider(&hub, "vertex");
    hub.seed_claude_dir();
    let served = installed_hub(&hub);
    let client = paired_client(&hub, &served, false);
    let mut run = terminal(
        &client,
        120,
        32,
        &["--hub", "box"],
        &[("FIBER_TEST_FAKE_KEY", "")],
    );

    run.wait_screen_any("the first-run import offer", |grid| {
        grid.contents.contains("Import settings")
    });
    let __pty_mark_227 = run.write(b"\x1b[27u");
    run.wait_screen(__pty_mark_227, "the workspace picker", |grid| {
        grid.contents.contains("Workspaces")
    });
    let __pty_mark_228 = run.write(b"w");
    run.wait_screen(__pty_mark_228, "the focused hub workspace", |grid| {
        grid.contents.contains("› w")
    });
    let __pty_mark_229 = run.write(b"\r");
    run.wait_screen(__pty_mark_229, "the chosen hub workspace", |grid| {
        grid.contents.contains("›")
            && !grid.contents.contains("Workspaces")
            && !grid.contents.contains("[no workspace]")
    });
    let __pty_mark_230 = run.write(b"/login\r");
    let grid = run.wait_screen(__pty_mark_230, "the remote login list", |grid| {
        grid.contents.contains("Log in") && grid.contents.contains("fake")
    });
    // settled: `grid` is the grid the remote login wait above returned.
    assert!(!grid.contents.contains("bedrock"), "{grid:?}");
    // settled: `grid` is the grid the remote login wait above returned.
    assert!(!grid.contents.contains("vertex"), "{grid:?}");
    assert!(
        server.requests().is_empty(),
        "login listing made a provider request"
    );

    let __pty_mark_231 = run.write(b"\x1b[27u");
    run.wait_screen(__pty_mark_231, "the login list closed", |grid| {
        grid.contents.contains("›") && !grid.contents.contains("Log in")
    });
    let __pty_mark_232 = run.write(b"/quit\r");
    assert_eq!(run.wait().status.code(), Some(0));
    reap_served(served);
}

#[test]
fn first_run_local_without_credential_opens_login_on_home() {
    // `docs/tui.md`, "First run": with no usable credential a home launch
    // opens on home with the `/login` overlay up, even with a model
    // configured; Esc leaves home without it.
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    provider(&setup, &server);
    let mut run = terminal(&setup, 120, 32, &[], &[("FIBER_TEST_FAKE_KEY", "")]);
    let grid = run.wait_screen_any("home with the first-run login", |grid| {
        grid.contents.contains("Log in")
    });
    // settled: `grid` is the grid the login wait above returned.
    assert!(grid.contents.contains("Log in"), "{grid:?}");
    // settled: `grid` is the grid the login wait above returned.
    assert!(!grid.contents.contains("Choose a model"), "{grid:?}");
    assert!(server.requests().is_empty(), "no billed call");
    let __pty_mark_214 = run.write(b"\x1b[27u");
    let grid = run.wait_screen(
        __pty_mark_214,
        "home after closing the first-run login",
        |grid| grid.contents.contains("›") && !grid.contents.contains("Log in"),
    );
    // settled: `grid` is the grid the close wait above returned.
    assert!(!grid.contents.contains("Log in"), "{grid:?}");
    let __pty_mark_215 = run.write(b"/quit\r");
    assert_eq!(run.wait().status.code(), Some(0));
}

#[test]
fn first_run_remote_uses_hub_credential_without_client_key() {
    let hub = support::Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    provider(&hub, &server);
    let served = installed_hub(&hub);
    let client = paired_client(&hub, &served, false);
    let mut run = terminal(
        &client,
        120,
        32,
        &["--hub", "box"],
        &[("FIBER_TEST_FAKE_KEY", "")],
    );
    let grid = run.wait_screen_any("remote home with hub credential", |grid| {
        grid.contents.contains("›")
    });
    assert!(!grid.contents.contains("Log in"), "{grid:?}");
    let __pty_mark_216 = run.ready();
    let __pty_mark_217 = run.write(b"\x03\x03\r");
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
    reap_served(served);
}

#[test]
fn first_run_remote_ignores_client_environment_key() {
    let hub = support::Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    provider_full(&hub, &json!({}), &server, None, "OPENCODE_API_KEY");
    let served = installed_hub(&hub);
    let client = paired_client(&hub, &served, false);
    let mut run = terminal(
        &client,
        120,
        32,
        &["--hub", "box"],
        &[("OPENCODE_API_KEY", "client-only")],
    );
    let grid = run.wait_screen_any("remote login from hub catalogue", |grid| {
        grid.contents.contains("Log in")
    });
    assert!(grid.contents.contains("Log in"), "{grid:?}");
    let __pty_mark_218 = run.ready();
    let __pty_mark_219 = run.write(b"\x03\x03\r");
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
    reap_served(served);
}

#[test]
fn first_run_remote_esc_on_login_draws_no_client_blocker() {
    let hub = support::Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    provider(&hub, &server);
    hub.seed_claude_dir();
    let served = installed_hub(&hub);
    let client = paired_client(&hub, &served, false);
    let mut run = terminal(
        &client,
        120,
        32,
        &["--hub", "box"],
        &[("FIBER_TEST_FAKE_KEY", "")],
    );
    // The remote reads the hub's import receipts and source directories,
    // which the seeded client home does not cover, so the first-run
    // import offer opens: say not now.
    run.wait_screen_any("the first-run import offer", |grid| {
        grid.contents.contains("Import settings")
    });
    let __pty_mark_220 = run.ready();
    let __pty_mark_221 = run.write(b"\x1b[27u");
    // The hub holds the credential, so the keyless client opens no
    // overlay of its own: the remote terminal never reads the client's
    // blocker. The workspace picker opened at startup (a remote home
    // carries no workspace) and keeps the draft's keys: choose the
    // hub's workspace first. Its `~/` listing was queued at startup,
    // so typing `w` focuses the completion and Enter chooses it.
    run.wait_screen(__pty_mark_221, "the workspace picker", |grid| {
        grid.contents.contains("Workspaces")
    });
    // The hub listing lands after the keystroke when it was not
    // cached: Enter only resolves once the `w` row focuses, so wait
    // for the focused row before choosing it.
    let __pty_mark_222 = run.write(b"w");
    run.wait_screen(__pty_mark_222, "the focused hub workspace", |grid| {
        grid.contents.contains("› w")
    });
    let __pty_mark_223 = run.write(b"\r");
    let grid = run.wait_screen(__pty_mark_223, "the chosen hub workspace", |grid| {
        grid.contents.contains("›")
            && !grid.contents.contains("Workspaces")
            && !grid.contents.contains("[no workspace]")
    });
    // settled: `grid` is the grid the workspace wait above returned.
    assert!(!grid.contents.contains("Workspaces"), "{grid:?}");
    // settled: `grid` chose a workspace with no login overlay of its own.
    assert!(!grid.contents.contains("Log in"), "{grid:?}");
    let __pty_mark_224 = run.ready();
    let __pty_mark_225 = run.write(b"/login\r");
    run.wait_screen(__pty_mark_225, "the hub login view", |grid| {
        grid.contents.contains("Log in")
    });
    let __pty_mark_226 = run.write(b"\x1b[27u");
    // Esc closes the login view without restoring the client's line:
    // the hub sends no blocker on the wire (RULING-4402-4).
    let grid = run.wait_screen(__pty_mark_226, "the login view closed", |grid| {
        grid.contents.contains("›") && !grid.contents.contains("Log in")
    });
    // settled: `grid` is the grid the close wait above returned.
    assert!(!grid.contents.contains("no key for fake"), "{grid:?}");
    let __pty_mark_227 = run.write(b"\x03\x03\r");
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
    reap_served(served);
}

#[test]
fn pty_launch_uses_default_test_credential_before_caller_env() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    provider(&setup, &server);
    let mut run = support::pty::Run::spawn(&setup, 120, 32, &[], &[]);
    let grid = run.wait_screen_any("the default signed-in home", |grid| {
        grid.contents.contains("Enter starts a session")
            && !grid.contents.contains("Log in")
            && !grid.contents.contains("Choose a model")
    });
    assert!(!grid.contents.contains("Log in"), "{grid:?}");
    assert!(!grid.contents.contains("Choose a model"), "{grid:?}");
    let __pty_mark_228 = run.ready();
    let __pty_mark_229 = run.write(b"say hi\r");
    run.wait_screen(
        __pty_mark_229,
        "the default credential's response",
        |grid| grid.contents.contains("Hel"),
    );
    quit_live(run);

    let mut run = support::pty::Run::spawn(&setup, 120, 32, &[], &[("FIBER_TEST_FAKE_KEY", "")]);
    run.wait_screen_any("the caller-overridden keyless login", |grid| {
        grid.contents.contains("Log in")
    });
    let __pty_mark_231 = run.write(b"\x1b[27u");
    let grid = run.wait_screen(__pty_mark_231, "home with the keyless blocker", |grid| {
        grid.contents.contains("Enter starts a session")
            && grid.contents.contains("no key for fake")
    });
    // settled: `grid` is the grid the Esc wait above returned.
    assert!(!grid.contents.contains("Log in"), "{grid:?}");
    let __pty_mark_232 = run.write(b"/quit\r");
    assert_eq!(run.wait().status.code(), Some(0));
}

/// Two old sessions, then a person searches for words from the older one's
/// answer and opens the session the search names (`docs/invocation.md`,
/// "Commands and flags": `sessions search`, `resume`).
#[test]
fn journey_search_text_then_open_that_old_session() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([
        reply("The marmalade ledger balances."),
        reply("The copper kettle shines."),
    ])
    .unwrap();
    provider(&setup, &server);
    for prompt in ["first question", "second question"] {
        let mut command = setup.fiber(&["ask", prompt]);
        command
            .current_dir(setup.workspace())
            .env("FIBER_TEST_FAKE_KEY", "sk-test");
        let asked = support::run_to_exit(setup.deadline, "`fiber ask`", command);
        assert_eq!(
            asked.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&asked.stderr)
        );
    }
    let found = ask(&setup, &["sessions", "search", "MARMALADE"]);
    assert_eq!(found.status.code(), Some(0));
    let found = String::from_utf8(found.stdout).unwrap();
    let id = found
        .split_once("session ")
        .and_then(|(_, rest)| rest.split([' ', ',']).next())
        .unwrap_or_else(|| panic!("the search names no session: {found}"));
    let mut run = terminal(&setup, 120, 32, &["resume", id], &[]);
    run.wait_screen_any("the old session the search named", |grid| {
        grid.alternate_screen && grid.contents.contains("The marmalade ledger balances.")
    });
    let mark = run.write(b"\x03\x03\r");
    run.wait_screen(mark, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    assert_eq!(run.wait().status.code(), Some(0));
}

/// A reply that calls `name` with `arguments` as call `id`.
fn calls(id: &str, name: &str, arguments: &Value) -> Response {
    support::stream(&[support::function_call(id, name, arguments)])
}

/// Quits an idle or just-finished terminal and waits for its exit.
fn leave(mut run: support::pty::Run) {
    let quit = run.write(b"\x03\x03\r");
    run.wait_screen(quit, "the primary screen with the resume line", |grid| {
        !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
    });
    assert_eq!(run.wait().status.code(), Some(0));
}

/// A command a standing rule blocks: opening its row says why
/// (`docs/tui.md`, "Tool groups and the ledger").
#[test]
fn a_blocked_command_shows_why_when_opened() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([
        calls(
            "call_1",
            "shell",
            &json!({"command": "touch blocked-marker"}),
        ),
        text_reply("Understood."),
    ])
    .unwrap();
    provider(&setup, &server);
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "deny", "tool": "shell", "prefix": "touch"})
        ),
    )
    .unwrap();
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.ready();
    let prompt = run.write(b"make the marker\r");
    run.turn_finished(prompt);
    run.click_where("the turn's collapsed commands", |grid| {
        // settled: `grid` is the frame `click_where` clicks in.
        (0u16..).zip(&grid.rows).find_map(|(y, row)| {
            let at = row.find("Ran 1 command")?;
            row.contains('▸')
                .then(|| Some((u16::try_from(row[..at].chars().count()).ok()?, y)))?
        })
    });
    let row = run.click_where("the denied call's row", |grid| {
        (0u16..)
            // settled: `grid` is the frame `click_where` clicks in.
            .zip(&grid.rows)
            .find(|(_, row)| row.contains("touch blocked-marker") && row.contains("denied"))
            .and_then(|(y, row)| {
                let at = row.find("shell")?;
                Some((u16::try_from(row[..at].chars().count()).ok()?, y))
            })
    });
    run.wait_screen(row, "why the command was blocked", |grid| {
        grid.contents
            .contains("A standing rule refuses this call. It did not run.")
    });
    assert!(!setup.workspace().join("blocked-marker").exists());
    leave(run);
}

/// A session made in the terminal is exported there with `/export`, as a
/// Markdown transcript, and then from the command line with
/// `fiber sessions export`, as its log.
#[test]
fn a_new_session_exports_from_the_terminal_and_the_command_line() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([text_reply("The exported answer.")]).unwrap();
    provider(&setup, &server);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &extensions::Request::Path(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions/export"),
        ),
        "0.0.0",
        None,
    );
    let mut run = terminal(&setup, 160, 48, &[], &[]);
    run.ready();
    let prompt = run.write(b"the exported question\r");
    run.turn_finished(prompt);
    let id = only_session(&setup);
    run.write(b"/export notes.md\r");
    // The terminal shows no extension status, so the written file is the
    // only signal (`docs/extensions.md`, "Commands and screens").
    let expected = format!("# Session {id}\n\n> the exported question\n\nThe exported answer.\n\n");
    let notes = setup.workspace().join("notes.md");
    let wait = setup.deadline.start_wait();
    loop {
        let transcript = fs::read_to_string(&notes).unwrap_or_default();
        if transcript == expected {
            break;
        }
        assert!(
            !wait.left().is_zero(),
            "waited until the deadline for the transcript; got {transcript:?}"
        );
        thread::yield_now();
    }
    leave(run);

    let exported = ask(&setup, &["sessions", "export", &id, "copy"]);
    assert_eq!(exported.status.code(), Some(0), "{exported:?}");
    let log = fs::read_to_string(setup.workspace().join("copy/events.jsonl")).unwrap();
    assert!(log.contains("the exported question"), "{log}");
    assert!(log.contains("The exported answer."), "{log}");
}

/// A file chosen with `@` goes into the prompt as its path, the model
/// reads it, and its text reaches the model (`docs/tui.md`, "Rules").
#[test]
fn a_file_attached_with_at_reaches_the_model() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([
        calls("call_1", "read", &json!({"path": "attached-notes.txt"})),
        text_reply("Read it."),
    ])
    .unwrap();
    provider(&setup, &server);
    let workspace = setup.workspace();
    fs::write(
        workspace.join("attached-notes.txt"),
        "the secret word is heron\n",
    )
    .unwrap();
    for args in [&["init", "-q"][..], &["add", "attached-notes.txt"]] {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&workspace)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}: {status}");
    }
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.ready();
    let search = run.write(b"summarise @notes");
    run.wait_screen(search, "the matching file", |grid| {
        grid.contents.contains("attached-notes.txt")
    });
    let chosen = run.write(b"\r");
    run.wait_screen(chosen, "the path in the draft", |grid| {
        grid.contents.contains("summarise attached-notes.txt")
    });
    let prompt = run.write(b"\r");
    run.turn_finished(prompt);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let first = String::from_utf8_lossy(&requests[0].body);
    assert!(first.contains("summarise attached-notes.txt"), "{first}");
    let second = String::from_utf8_lossy(&requests[1].body);
    assert!(second.contains("the secret word is heron"), "{second}");
    leave(run);
}
