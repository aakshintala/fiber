//! The spending limit and the cost on screen, through the real terminal
//! (`docs/loop.md`, "Spending budget"; `docs/tui.md`, "The panel"): a
//! person sets `budget.usd` in `/settings`, the cost row counts the
//! session, its delegate and its reviewer together before and after a
//! resume, and the turn that passes the limit stops and says why.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use std::fs;
use std::path::Path;

use fakes::wire::function_call;
use fakes::{ProviderServer, Response};
use serde_json::{Value, json};

use crate::support;
use support::journey::shows;
use support::pty::{Grid, Run, until_hub_exits};
use support::{Setup, write_json};

const ENV: [(&str, &str); 1] = [("FIBER_TEST_FAKE_KEY", "sk-test")];

/// A reply of `events` under generation `id`, whose call costs `tokens`
/// cents: every model here is priced at $10,000 per million input tokens.
/// Each call has its own id, as a provider gives it: the spend counts one
/// line per generation (`docs/delegates.md`, "Streams").
fn costing(id: &str, tokens: u64, events: &[Value]) -> Response {
    let done = json!({"type": "response.completed", "response": {
        "id": id, "status": "completed",
        "usage": {"input_tokens": tokens, "output_tokens": 0}}});
    let body = events
        .iter()
        .chain([&done])
        .map(|event| {
            let kind = event["type"].as_str().unwrap();
            format!("event: {kind}\ndata: {event}\n\n")
        })
        .collect::<String>();
    Response::stream(body)
}

fn said(id: &str, tokens: u64, text: &str) -> Response {
    costing(
        id,
        tokens,
        &[
            json!({"type": "response.output_text.delta", "delta": text}),
            json!({"type": "response.output_item.done", "item": {
                "type": "message", "content": [{"type": "output_text", "text": text}]}}),
        ],
    )
}

fn install(setup: &Setup, name: &str, server: &ProviderServer) {
    let source = setup.root.path().join(format!("provider-{name}"));
    let url = format!("{}/v1", server.url());
    write_json(
        &source.join("extension.json"),
        &json!({"name": name, "version": "v0.0.0", "fiber": "0.0.0", "api": 1,
            "providers": {(name): [url]}}),
    );
    write_json(
        &source.join(format!("providers/{name}.json")),
        &json!({"name": name, "credential": {"env": "FIBER_TEST_FAKE_KEY"},
            "models": [{"id": "m", "protocol": "openai-responses", "base_url": url,
                "context_window": 100_000,
                "cost": {"input": 10_000.0, "output": 0.0}}]}),
    );
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &extensions::Request::Path(source),
        "0.0.0",
        None,
    );
}

/// Whether the Session card's cost row reads `figure`.
fn cost_reads(screen: &Grid, figure: &str) -> bool {
    screen
        // settled: this helper is only called by screen-wait predicates.
        .rows
        .iter()
        .any(|row| row.contains("cost  ") && row.contains(figure))
}

/// The one session in `sessions` that started a delegate.
fn parent_of(sessions: &Path) -> String {
    fs::read_dir(sessions)
        .unwrap()
        .flatten()
        .find(|entry| {
            fs::read_to_string(entry.path().join("events.jsonl"))
                .is_ok_and(|log| log.contains("\"delegate_started\""))
        })
        .expect("a session started a delegate")
        .file_name()
        .to_string_lossy()
        .into_owned()
}

#[test]
fn a_limit_set_in_settings_stops_the_turn_and_the_cost_counts_everyone() {
    let setup = Setup::new();
    fs::write(setup.workspace().join("note.txt"), "the note\n").unwrap();
    // Distinct costs, so a total that leaves any call out reads otherwise:
    // session $0.10, $0.20 and $0.40; reviewer $0.80; delegate $1.60.
    let parent = ProviderServer::start([
        costing(
            "gen_1",
            10,
            &[function_call(
                "spawn",
                "delegate_spawn",
                &json!({"description": "scan", "prompt": "say hello", "model": "fiber:kid/m"}),
            )],
        ),
        said("gen_2", 20, "Spawned it."),
        said("gen_3", 40, "Heard back."),
        costing(
            "gen_4",
            400,
            &[function_call(
                "read_note",
                "read",
                &json!({"path": "note.txt"}),
            )],
        ),
    ])
    .unwrap();
    let child = ProviderServer::start([said("gen_kid", 160, "Hello from the delegate.")]).unwrap();
    let reviewer = ProviderServer::start([said("gen_rev", 80, "allow")]).unwrap();
    install(&setup, "fake", &parent);
    install(&setup, "kid", &child);
    install(&setup, "rev", &reviewer);
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "reviewer": {"model": "rev/m"},
            "hub": {"idle_exit_ms": 200},
            "tui": {"rail": {"shown": false}, "panel": {"cards": ["session"]}}}),
    );
    let mut run = Run::spawn(&setup, 120, 32, &[], &ENV);
    run.wait_screen_any("the first frame", |screen| shows(screen, "›"));
    run.ready();

    // The delegate's reply is held until the session's own turn ends, so
    // its result starts the next turn (`docs/delegates.md`, "Results").
    child.hold();
    let spawn = run.write(b"scan the tree\r");
    run.wait_screen(spawn, "the turn that started the delegate", |screen| {
        shows(screen, "Spawned it.") && shows(screen, "▣ completed")
    });
    child.release();
    run.wait_screen(spawn, "the cost of all five calls", |screen| {
        shows(screen, "Heard back.") && cost_reads(screen, "$3.10")
    });

    // The person sets the limit in the terminal: $5 is two steps from none.
    let opened = run.write(b"/settings\r");
    run.wait_screen(opened, "the settings view", |screen| {
        shows(screen, "Settings")
    });
    let searched = run.write(b"budget");
    run.wait_screen(searched, "the budget row", |screen| {
        shows(screen, "Spending budget")
    });
    let first = run.write(b"\r");
    run.wait_screen(first, "the first step", |screen| shows(screen, "$1"));
    let second = run.write(b"\r");
    run.wait_screen(second, "the second step", |screen| shows(screen, "$5"));
    // The first Esc clears the search, the second closes the view.
    let closed = run.write(b"\x1b[27u\x1b[27u");
    run.wait_screen(closed, "the closed settings", |screen| {
        !shows(screen, "Settings")
    });
    let reloaded = run.write(b"/reload\r");
    run.wait_screen(reloaded, "the cost against the limit", |screen| {
        cost_reads(screen, "$3.10 of $5.00")
    });

    // Closed and resumed, the fold over the log reads the same total.
    let workspace = fs::canonicalize(setup.workspace()).unwrap();
    let sessions = setup
        .home()
        .join("projects")
        .join(log::project_key(&workspace))
        .join("sessions");
    let id = parent_of(&sessions);
    run.write(b"/close\r");
    until_hub_exits(
        setup.deadline,
        &setup.session_socket(&id),
        Path::new(""),
        "the session to end",
    );
    let ended = run.write(b"\x03\x03\r");
    run.wait_screen(ended, "the restored primary screen", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    assert_eq!(run.wait().status.code(), Some(0));
    let mut resumed = Run::spawn(&setup, 120, 32, &["resume", &id], &ENV);
    resumed.wait_screen_any("the resumed session's first frame", |screen| {
        shows(screen, "›")
    });
    let drawn = resumed.ready();
    resumed.wait_screen(drawn, "the same cost after resume", |screen| {
        cost_reads(screen, "$3.10 of $5.00")
    });

    // The call that passes the limit was in flight and completes, so the
    // spend reads past it; the next request is never sent
    // (`docs/loop.md`, "Spending budget").
    let last = resumed.write(b"read the note\r");
    resumed.wait_screen(last, "the stop and its reason", |screen| {
        shows(screen, "spending budget of $5.00 (budget.usd)")
            && cost_reads(screen, "$7.10 of $5.00")
    });
    assert_eq!(parent.requests().len(), 4);

    resumed.write(b"/close\r");
    until_hub_exits(
        setup.deadline,
        &setup.session_socket(&id),
        Path::new(""),
        "the resumed session to end",
    );
    let ended = resumed.write(b"\x03\x03\r");
    resumed.wait_screen(ended, "the restored primary screen", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    assert_eq!(resumed.wait().status.code(), Some(0));
}
