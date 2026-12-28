//! Binary-level tests of `rewind` (`docs/events.md`, "Rewind" and
//! `docs/invocation.md`, "What each command does"): the
//! built `fiber` runs `hub serve` in its own process group with its own
//! `FIBER_HOME`, holding an ordinary provider whose base URL is the fake
//! server. A rewind closes the old session with `rewound`, the hub starts
//! the named session, and every relayed client follows it there.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use contract::SessionId;
use contract::events::{Event, NamedBy, SessionNamed};
use fakes::ProviderServer;
use serde_json::{Value, json};
use support::hello_item_done as hello;
use support::*;

/// A command for `session` on the hub socket, with its own id.
fn command(id: &str, session: Option<&str>, command: &str, args: Value) -> String {
    let mut line = json!({"id": id, "command": command, "args": args});
    if let Some(session) = session {
        line["session_id"] = session.into();
    }
    serde_json::to_string(&line).unwrap()
}

fn subscribe_line(id: &str, session: &str) -> String {
    command(id, Some(session), "subscribe", json!({"level": "full"}))
}

fn prompt(id: &str, session: &str, text: &str) -> String {
    command(
        id,
        Some(session),
        "prompt",
        json!({"content": [{"type": "text", "text": text}]}),
    )
}

fn rewind(id: &str, session: &str, args: Value) -> String {
    command(id, Some(session), "rewind", args)
}

/// The acknowledgement of command `id`: every line until it, the last
/// accepted.
fn until_ack(client: &Socket, what: &str, id: &str) -> Vec<Value> {
    let lines = until(client, what, |line| {
        line["payload"].get("command_id").and_then(Value::as_str) == Some(id)
    });
    assert_eq!(
        lines.last().unwrap()["kind"],
        "command_accepted",
        "{lines:?}"
    );
    lines
}

/// The rejection of command `id`.
fn until_rejected(client: &Socket, what: &str, id: &str) -> Value {
    let lines = until(client, what, |line| {
        line["kind"] == "command_rejected"
            && line["payload"].get("command_id").and_then(Value::as_str) == Some(id)
    });
    lines.last().unwrap().clone()
}

/// The log of session `id`, wherever its project is.
fn session_log(setup: &Setup, id: &str) -> Vec<Value> {
    fs::read_to_string(session_log_path(setup, id))
        .map(|text| complete_lines(&text))
        .unwrap()
}

const REVIEWER_DISABLED_ORDER_DOC: &str = r#"`docs/events.md`, "`reviewer_disabled`": A new session writes it after `session_started` and before its first `preamble_built`."#;

fn assert_initial_reviewer_disabled(setup: &Setup, id: &str) {
    let path = session_log_path(setup, id);
    fakes::wait_until(
        &format!("{id}'s first preamble"),
        setup.deadline.start_wait(),
        move || {
            fs::read_to_string(&path)
                .map(|text| {
                    complete_lines(&text)
                        .iter()
                        .any(|line| line["kind"] == "preamble_built")
                })
                .unwrap_or(false)
        },
    );
    let lines = session_log(setup, id);
    let markers: Vec<_> = lines
        .iter()
        .filter(|line| line["kind"] == "reviewer_disabled")
        .collect();
    assert_eq!(markers.len(), 1, "{id}: {lines:?}");
    assert_eq!(markers[0]["payload"], json!({}));
    fakes::event_kinds::assert_order(
        &lines,
        ("session_started", "reviewer_disabled"),
        Relation::After,
        REVIEWER_DISABLED_ORDER_DOC,
    );
    fakes::event_kinds::assert_order(
        &lines,
        ("reviewer_disabled", "preamble_built"),
        Relation::After,
        REVIEWER_DISABLED_ORDER_DOC,
    );
}

/// Waits for the ordered event kinds after `mark` in the durable session log.
fn wait_session_events_after(
    setup: &Setup,
    id: &str,
    mark: Option<u64>,
    expected: &[&str],
) -> Vec<Value> {
    loop {
        let tail: Vec<Value> = session_log(setup, id)
            .into_iter()
            .filter(|line| match mark {
                Some(mark) => line["seq"].as_u64().is_some_and(|seq| seq > mark),
                None => true,
            })
            .collect();
        if support::kinds(&tail).as_slice() == expected {
            return tail;
        }
        if setup.deadline.left().is_zero() {
            return tail;
        }
        std::thread::yield_now();
    }
}

fn session_log_path(setup: &Setup, id: &str) -> PathBuf {
    fs::read_dir(setup.home().join("projects"))
        .unwrap()
        .map(|entry| {
            entry
                .unwrap()
                .path()
                .join("sessions")
                .join(id)
                .join("events.jsonl")
        })
        .find(|log| log.is_file())
        .expect("the session's log exists")
}

/// The `seq` of every `turn_started` in `lines`.
fn turn_starts(lines: &[Value]) -> Vec<u64> {
    lines
        .iter()
        .filter(|line| line["kind"] == "turn_started")
        .map(|line| line["seq"].as_u64().unwrap())
        .collect()
}

/// Starts the hub, the session guard and one client: the caller runs the
/// turns.
struct Hubbed {
    hub: Arc<Mutex<Option<DetachedHub>>>,
    client: Option<Socket>,
    workspace: String,
    guard: SessionGuard,
}

impl Hubbed {
    fn new(setup: &Setup) -> Self {
        let hub = Arc::new(Mutex::new(None));
        let (client, hello) = connect_detached_hub(setup, &hub);
        assert_eq!(hello["kind"], "hub_hello");
        let workspace = setup.workspace().to_string_lossy().into_owned();
        let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
        Self {
            hub,
            client: Some(client),
            workspace,
            guard,
        }
    }

    fn client(&self) -> &Socket {
        self.client.as_ref().expect("the client is connected")
    }

    /// Drops the hub connection: its relays end, so only the feed can
    /// start the next session after this.
    fn disconnect(&mut self) {
        drop(self.client.take());
    }

    /// Starts a session with `content` under command `id`, subscribes
    /// `sub_id` full to it, and waits for its first turn to complete.
    /// Returns the session with the subscription its acknowledgement
    /// carries, for waits that must start past the fold.
    fn start(&self, id: &str, sub_id: &str, content: &str) -> (String, Subscribed) {
        self.client().send(&command(
            id,
            None,
            "start",
            json!({"workspace": self.workspace, "content": [{"type": "text", "text": content}]}),
        ));
        let ack = until_ack(self.client(), "the start acknowledgement", id);
        let session = ack.last().unwrap()["payload"]["result"]["session_id"]
            .as_str()
            .expect("the start answers with a session id")
            .to_owned();
        self.client().send(&subscribe_line(sub_id, &session));
        let acked = until_ack(self.client(), "the subscribe acknowledgement", sub_id);
        let sub = Subscribed::from_ack(Some(&session), acked.last().unwrap().clone());
        until(self.client(), "the first turn_completed", |line| {
            line["kind"] == "turn_completed" && line["session_id"] == session
        });
        (session, sub)
    }

    /// Prompts `session` with `text` under command `id`, and waits for the
    /// acknowledgement and the turn to complete.
    fn prompt(&self, id: &str, session: &str, text: &str) {
        self.client().send(&prompt(id, session, text));
        until_ack(self.client(), "the prompt acknowledgement", id);
        until(self.client(), "the turn_completed", |line| {
            line["kind"] == "turn_completed" && line["session_id"] == session
        });
    }

    /// Closes `session` under command `id`, and waits for its `fiber_exited`.
    /// A subscription bounds the wait past the fold; a session never
    /// subscribed on this client has no replayed exit, so it waits every
    /// line.
    fn close(&self, id: &str, session: &str, since: Option<&Subscribed>) {
        self.client()
            .send(&command(id, Some(session), "close", json!({})));
        let exited = |line: &Value| line["kind"] == "fiber_exited" && line["session_id"] == session;
        match since {
            Some(sub) => until_after_reopen(self.client(), sub, "the fiber_exited", exited),
            // live: this session was never subscribed on this client, so its `fiber_exited` is not in a fold.
            None => until(self.client(), "the fiber_exited", exited),
        };
    }

    fn finish(self) {
        let Self { hub, guard, .. } = self;
        guard.wait_gone();
        hub.lock().unwrap().take().expect("the hub ran").stop();
    }
}

fn subscribe_session(setup: &Setup, command_id: &str, session: &str) -> (Socket, Subscribed) {
    let client = Socket::connect(setup.deadline, &setup.hub_socket());
    let subscription = subscribe_as(&client, command_id, session);
    (client, subscription)
}

#[test]
fn history_pages_a_rewound_sessions_chain_back_to_the_root() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello(), hello(), hello(), hello()]).unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, _sub) = hubbed.start("c_start", "c_sub", "one");
    hubbed.prompt("c_two", &old, "two");
    let client = hubbed.client();
    client.send(&rewind("c_middle", &old, json!({})));
    let ack = until_ack(client, "the first rewind acknowledgement", "c_middle");
    let middle = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(client, "the middle session's extensions", |line| {
        line["session_id"] == middle && line["kind"] == "extensions_loaded"
    });
    hubbed.prompt("c_three", &middle, "three");
    client.send(&rewind("c_next", &middle, json!({})));
    let ack = until_ack(client, "the second rewind acknowledgement", "c_next");
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(client, "the next session's extensions", |line| {
        line["session_id"] == next && line["kind"] == "extensions_loaded"
    });
    let (other, other_sub) = hubbed.start("c_other", "c_other_sub", "unrelated");
    let snapshots = [&old, &middle].map(|id| fs::read(session_log_path(&setup, id)).unwrap());

    client.send(&command("c_history", Some(&next), "history", json!({})));
    let ack = until_ack(client, "the own history page", "c_history");
    let own = ack.last().unwrap()["payload"]["result"]["lines"]
        .as_array()
        .unwrap();
    assert_eq!(own[0]["kind"], "session_started");
    let mut point = own[0]["payload"]["forked_from"].clone();
    for (index, ancestor) in [&middle, &old].into_iter().enumerate() {
        assert_eq!(point["session_id"], *ancestor);
        let bound = point["seq"].as_u64().unwrap();
        let id = format!("c_ancestor_{index}");
        client.send(&command(
            &id,
            Some(&next),
            "history",
            json!({"session_id":ancestor,"to_seq":bound}),
        ));
        let ack = until_ack(client, "the ancestor history page", &id);
        let page = ack.last().unwrap()["payload"]["result"]["lines"]
            .as_array()
            .unwrap();
        let expected: Vec<Value> = session_log(&setup, ancestor)
            .into_iter()
            .take(usize::try_from(bound).unwrap() + 1)
            .collect();
        assert_eq!(page.len(), expected.len());
        for (offset, (actual, expected)) in page.iter().zip(&expected).enumerate() {
            assert_eq!(actual["kind"], expected["kind"], "{ancestor} line {offset}");
            assert!(actual == expected, "{ancestor} line {offset} differs");
        }
        assert_eq!(page[0]["kind"], "session_started");
        assert_eq!(page[0]["seq"], 0);
        point = page[0]["payload"]
            .get("forked_from")
            .cloned()
            .unwrap_or(Value::Null);
    }
    assert!(point.is_null(), "the root has no forked_from");
    client.send(&command(
        "c_off_chain",
        Some(&next),
        "history",
        json!({"session_id":other}),
    ));
    let rejected = until_rejected(client, "the off-chain rejection", "c_off_chain");
    assert_eq!(rejected["payload"]["code"], "invalid_arguments");
    let next_log = session_log(&setup, &next);
    let bound = next_log[0]["payload"]["forked_from"]["seq"]
        .as_u64()
        .unwrap();
    client.send(&command(
        "c_past",
        Some(&next),
        "history",
        json!({"session_id":middle,"from_seq":bound + 1}),
    ));
    let rejected = until_rejected(client, "the continuation-bound rejection", "c_past");
    assert_eq!(rejected["payload"]["code"], "invalid_arguments");
    for (id, snapshot) in [&old, &middle].into_iter().zip(snapshots) {
        let after = fs::read(session_log_path(&setup, id)).unwrap();
        assert_eq!(after.len(), snapshot.len());
        assert!(after == snapshot, "paging must not resume {id}");
    }
    hubbed.close("c_close_next", &next, None);
    hubbed.close("c_close_other", &other, Some(&other_sub));
    hubbed.finish();
}

#[test]
fn a_rewind_continues_the_session_from_the_latest_turn() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello(), hello(), hello()]).unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, _sub) = hubbed.start("c1_start", "c1_sub", "one");
    let client = hubbed.client();
    hubbed.prompt("c1_p2", &old, "two");

    client.send(&rewind("c1_rw", &old, json!({})));
    let ack = until_ack(client, "the rewind acknowledgement", "c1_rw");
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .expect("the rewind answers with a session id")
        .to_owned();

    // Without sending anything, the client receives the new session's lines.
    until(client, "the new session's start", |line| {
        line["session_id"] == next && line["kind"] == "session_started"
    });

    // The old log ends `turn_completed, rewound`, with no `fiber_exited`.
    let old_log = session_log(&setup, &old);
    let kinds: Vec<&str> = old_log
        .iter()
        .map(|line| line["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds.last().unwrap(), &"rewound", "{kinds:?}");
    let rewound = old_log.last().unwrap();
    let starts = turn_starts(&old_log);
    assert_eq!(starts.len(), 2, "{kinds:?}");
    assert_eq!(rewound["payload"]["seq"], starts[1] - 1);
    assert!(rewound["payload"].get("jobs").is_none());
    assert_eq!(rewound["payload"]["new_session_id"], next);
    assert!(
        rewound
            .get("payload")
            .unwrap()
            .get("from_session_id")
            .is_none()
    );

    // The new session starts on its own: its `fiber_started` arrives live.
    until(client, "the new session's fiber_started", |line| {
        line["session_id"] == next && line["kind"] == "fiber_started"
    });
    until(client, "the new session's extensions_loaded", |line| {
        line["session_id"] == next && line["kind"] == "extensions_loaded"
    });
    // The new log before any prompt is one fresh start continuing the old.
    let new_log = session_log(&setup, &next);
    let new_kinds =
        support::workspace_identity::kinds_without_optional_workspace_identity(&new_log);
    assert_eq!(
        new_kinds,
        [
            "session_started",
            "session_named",
            "preamble_built",
            "fiber_started",
            "extensions_loaded"
        ],
        "{new_kinds:?}"
    );
    let first = &new_log[0];
    assert_eq!(
        first["payload"]["forked_from"],
        json!({"session_id": old, "seq": starts[1] - 1})
    );
    assert!(first["payload"]["rewind"].get("jobs").is_none());
    assert!(first["payload"].get("parent").is_none());
    let note = first["payload"]["rewind"]["note"].as_str().unwrap();
    assert!(note.contains("rewound to this point"), "{note}");
    assert!(note.contains("No file was written"), "{note}");
    assert!(
        new_log.iter().all(|line| line["session_id"] == next),
        "no line names the old session"
    );

    // The new session answers, with the old history before the note.
    hubbed.prompt("c1_p3", &next, "three");
    let requests = server.requests();
    assert_eq!(requests.len(), 3, "one request per turn");
    let second: Value = serde_json::from_slice(&requests[1].body).unwrap();
    let third: Value = serde_json::from_slice(&requests[2].body).unwrap();
    let second_keys: Vec<&str> = second
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let third_keys: Vec<&str> = third
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(second_keys, third_keys, "the same top-level keys");
    for key in second_keys {
        if key == "input" {
            continue;
        }
        assert_eq!(
            serde_json::to_string(&second[key]).unwrap(),
            serde_json::to_string(&third[key]).unwrap(),
            "the {key} matches byte for byte"
        );
    }
    // The history rides in `input` behind the opening environment message:
    // the old request's four inputs byte for byte, then the note, then the
    // new prompt.
    let before = second["input"].as_array().unwrap();
    let after = third["input"].as_array().unwrap();
    assert_eq!(after.len(), 5, "{after:?}");
    for (index, item) in before.iter().take(3).enumerate() {
        assert_eq!(
            serde_json::to_string(&after[index]).unwrap(),
            serde_json::to_string(item).unwrap(),
            "input[{index}] matches byte for byte"
        );
    }
    assert!(
        serde_json::to_string(&after[3])
            .unwrap()
            .contains("rewound to this point"),
        "input[3] is the note: {}",
        after[3]
    );
    assert!(
        serde_json::to_string(&after[4]).unwrap().contains("three"),
        "input[4] is the new prompt: {}",
        after[4]
    );

    hubbed.close("c1_close", &next, None);
    hubbed.finish();
}

#[test]
fn a_disabled_rewind_and_its_fork_descendants_keep_the_mode_before_the_preamble() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    let config_path = setup.home().join("config.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    config["reviewer"] = json!({"enabled": false});
    support::write_json(&config_path, &config);

    let hubbed = Hubbed::new(&setup);
    let (original, _) = hubbed.start("mode_start", "mode_sub", "one");
    assert_initial_reviewer_disabled(&setup, &original);
    hubbed.prompt("mode_two", &original, "two");

    let rewound = rewind_latest(&hubbed, "mode_rewind", &original);
    assert_initial_reviewer_disabled(&setup, &rewound);

    hubbed.client().send(&command(
        "mode_fork_rewind",
        Some(&rewound),
        "fork",
        json!({"workspace": hubbed.workspace}),
    ));
    let ack = until_ack(
        hubbed.client(),
        "the fork of the rewind child",
        "mode_fork_rewind",
    );
    let forked = ack.last().unwrap()["payload"]["result"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (forked_client, forked_sub) = subscribe_session(&setup, "mode_forked_sub", &forked);
    assert_initial_reviewer_disabled(&setup, &forked);

    hubbed.client().send(&command(
        "mode_fork_fork",
        Some(&forked),
        "fork",
        json!({"workspace": hubbed.workspace}),
    ));
    let ack = until_ack(
        hubbed.client(),
        "the fork of the first fork",
        "mode_fork_fork",
    );
    let fork_of_fork = ack.last().unwrap()["payload"]["result"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (fork_of_fork_client, fork_of_fork_sub) =
        subscribe_session(&setup, "mode_fork_of_fork_sub", &fork_of_fork);
    assert_initial_reviewer_disabled(&setup, &fork_of_fork);

    fork_of_fork_client.send(&command(
        "mode_close_fork_of_fork",
        Some(&fork_of_fork),
        "close",
        json!({}),
    ));
    until_after_reopen(
        &fork_of_fork_client,
        &fork_of_fork_sub,
        "the fiber_exited",
        |line| line["kind"] == "fiber_exited" && line["session_id"] == fork_of_fork,
    );
    forked_client.send(&command(
        "mode_close_fork",
        Some(&forked),
        "close",
        json!({}),
    ));
    until_after_reopen(&forked_client, &forked_sub, "the fiber_exited", |line| {
        line["kind"] == "fiber_exited" && line["session_id"] == forked
    });
    hubbed.close("mode_close_rewind", &rewound, None);
    hubbed.finish();
}

#[test]
fn a_point_based_person_fork_before_directory_added_does_not_inherit_it() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello(), hello(), hello()]).unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, _sub) = hubbed.start("c_fork_start", "c_fork_sub", "one");
    let parent_lines = session_log(&setup, &old);
    let first_turn = parent_lines
        .iter()
        .find(|line| line["kind"] == "turn_started")
        .unwrap()["seq"]
        .as_u64()
        .unwrap();
    let point = first_turn - 1;
    let added_holder = fakes::TempDir::new("point-fork-added");
    let added = added_holder.path().join("outside");
    fs::create_dir_all(&added).unwrap();
    hubbed.client().send(&command(
        "c_fork_add",
        Some(&old),
        "add_directory",
        json!({"path": added}),
    ));
    until_ack(
        hubbed.client(),
        "the folder-add acknowledgement",
        "c_fork_add",
    );
    let resolved = fs::canonicalize(&added).unwrap();
    assert!(
        session_log(&setup, &old)
            .iter()
            .any(|line| line["kind"] == "directory_added"
                && line["payload"]["path"] == resolved.to_str().unwrap())
    );

    hubbed
        .client()
        .send(&rewind("c_fork_point", &old, json!({"seq": point})));
    let ack = until_ack(hubbed.client(), "the point-based fork", "c_fork_point");
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(hubbed.client(), "the continued session's start", |line| {
        line["session_id"] == next && line["kind"] == "session_started"
    });
    hubbed.prompt("c_fork_prompt", &next, "check the boundary");
    let request = server.requests().last().unwrap().body.clone();
    assert!(
        !String::from_utf8_lossy(&request).contains(resolved.to_str().unwrap()),
        "the point before directory_added has no added-folder boundary"
    );
    assert!(
        session_log(&setup, &next)
            .iter()
            .all(|line| line["kind"] != "directory_added"),
        "the continued session writes no directory_added event from after its point"
    );

    hubbed.close("c_fork_close_next", &next, None);
    hubbed.finish();
}

#[test]
fn an_at_end_rewind_continues_the_session_from_the_latest_point() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello(), hello(), hello()]).unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, _sub) = hubbed.start("c1_start", "c1_sub", "one");
    let client = hubbed.client();
    hubbed.prompt("c1_p2", &old, "two");

    // The admission-time point is the log's last line before the rewind.
    let at = session_log(&setup, &old).last().unwrap()["seq"]
        .as_u64()
        .unwrap();

    client.send(&rewind("c1_rw", &old, json!({"at_end": true})));
    let ack = until_ack(client, "the rewind acknowledgement", "c1_rw");
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .expect("the rewind answers with a session id")
        .to_owned();

    // Without sending anything, the client receives the new session's lines.
    until(client, "the new session's start", |line| {
        line["session_id"] == next && line["kind"] == "session_started"
    });

    // The old log ends `rewound`, naming the admission-time point, with
    // no summary and no `fiber_exited`.
    let old_log = session_log(&setup, &old);
    let kinds: Vec<&str> = old_log
        .iter()
        .map(|line| line["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds.last().unwrap(), &"rewound", "{kinds:?}");
    let rewound = old_log.last().unwrap();
    assert_eq!(rewound["payload"]["seq"], at);
    assert!(rewound["payload"].get("jobs").is_none());
    assert!(rewound["payload"].get("summary").is_none());
    assert_eq!(rewound["payload"]["new_session_id"], next);
    assert!(
        rewound
            .get("payload")
            .unwrap()
            .get("from_session_id")
            .is_none()
    );

    // The new session starts on its own: its `fiber_started` arrives live.
    until(client, "the new session's fiber_started", |line| {
        line["session_id"] == next && line["kind"] == "fiber_started"
    });
    until(client, "the new session's extensions_loaded", |line| {
        line["session_id"] == next && line["kind"] == "extensions_loaded"
    });
    // The new log before any prompt is one fresh start continuing the old
    // through the admission-time point. Setting aside the optional
    // `workspace_identified` event leaves the four start lines and nothing
    // else.
    // (`docs/extensions.md`: `session_started` is the log's first line,
    // `preamble_built` follows it with the inherited prompt; `fiber_started`
    // starts the process, and `extensions_loaded` is
    // written before the first model request; `docs/events.md`, "Rewind":
    // "It never starts a turn", so no turn line follows before a prompt.)
    let new_log = session_log(&setup, &next);
    let new_kinds =
        support::workspace_identity::kinds_without_optional_workspace_identity(&new_log);
    assert_eq!(
        new_kinds,
        [
            "session_started",
            "session_named",
            "preamble_built",
            "fiber_started",
            "extensions_loaded"
        ],
        "{new_kinds:?}"
    );
    let first = &new_log[0];
    assert_eq!(
        first["payload"]["forked_from"],
        json!({"session_id": old, "seq": at})
    );
    assert!(first["payload"]["rewind"].get("jobs").is_none());
    assert!(first["payload"].get("parent").is_none());
    let note = first["payload"]["rewind"]["note"].as_str().unwrap();
    assert!(note.contains("rewound to this point"), "{note}");
    assert!(note.contains("No file was written"), "{note}");
    assert!(
        new_log.iter().all(|line| line["session_id"] == next),
        "no line names the old session"
    );

    // The new session answers, with the whole history through the point
    // before the note: the old request's inputs byte for byte, then the
    // last turn's completion, the note, and the new prompt. Later
    // old-log lines (`rewound`) ride along in neither.
    hubbed.prompt("c1_p3", &next, "three");
    let requests = server.requests();
    // The fake records requests in call order (`docs/testing/fakes.md`,
    // "Model calls"); compare the old turn and the forked session's request.
    let second: Value =
        serde_json::from_slice(&requests.get(1).expect("the second request").body).unwrap();
    let third: Value = serde_json::from_slice(
        &requests
            .get(2)
            .expect("the forked session's first request")
            .body,
    )
    .unwrap();
    let second_keys: Vec<&str> = second
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let third_keys: Vec<&str> = third
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(second_keys, third_keys, "the same top-level keys");
    for key in second_keys {
        if key == "input" {
            continue;
        }
        assert_eq!(
            serde_json::to_string(&second[key]).unwrap(),
            serde_json::to_string(&third[key]).unwrap(),
            "the {key} matches byte for byte"
        );
    }
    let before = second["input"].as_array().unwrap();
    let after = third["input"].as_array().unwrap();
    assert!(after.len() > before.len(), "{after:?}");
    for (index, item) in before.iter().enumerate() {
        assert_eq!(
            serde_json::to_string(&after[index]).unwrap(),
            serde_json::to_string(item).unwrap(),
            "input[{index}] matches byte for byte"
        );
    }
    let middle = &after[before.len()..after.len() - 2];
    assert!(!middle.is_empty(), "the last turn rides along: {after:?}");
    assert!(
        serde_json::to_string(&after[after.len() - 2])
            .unwrap()
            .contains("rewound to this point"),
        "input[len - 2] is the note: {}",
        after[after.len() - 2]
    );
    assert!(
        serde_json::to_string(&after[after.len() - 1])
            .unwrap()
            .contains("three"),
        "input[len - 1] is the new prompt: {}",
        after[after.len() - 1]
    );

    // The old log eventually ends `rewound`, with nothing after it.
    let old_log = session_log(&setup, &old);
    assert_eq!(old_log.last().unwrap()["kind"], "rewound");

    hubbed.close("c1_close", &next, None);
    hubbed.finish();
}

#[test]
fn a_rewind_stops_a_running_job_and_the_note_names_it() {
    let setup = Setup::new();
    let sleep = function_call(
        "call_1",
        "shell",
        &json!({"command": "sleep 600", "run_in_background": true}),
    );
    let server = ProviderServer::start([stream(&[sleep]), hello(), hello(), hello()]).unwrap();
    setup.provider(&server);
    // A standing rule allows the command without asking.
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": "sleep"})
        ),
    )
    .unwrap();
    let hubbed = Hubbed::new(&setup);
    let (old, _sub) = hubbed.start("c3_start", "c3_sub", "one");
    let client = hubbed.client();
    // The background shell started during the first turn: its
    // `job_started` is in the old log.
    let started_log = session_log(&setup, &old);
    let job = started_log
        .iter()
        .find(|line| line["kind"] == "job_started")
        .expect("the turn started a job")["payload"]["job_id"]
        .as_str()
        .expect("the start names the job")
        .to_owned();
    client.send(&rewind("c3_rw", &old, json!({})));
    let ack = until_ack(client, "the rewind acknowledgement", "c3_rw");
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .expect("the rewind answers with a session id")
        .to_owned();
    // The old log ends with the stop, then `rewound`.
    let old_log = session_log(&setup, &old);
    let kinds: Vec<&str> = old_log
        .iter()
        .map(|line| line["kind"].as_str().unwrap())
        .collect();
    let tail = &kinds[kinds.len() - 2..];
    assert_eq!(tail, ["job_completed", "rewound"], "{kinds:?}");
    let completed = &old_log[old_log.len() - 2];
    assert_eq!(completed["payload"]["job_id"], json!(job));
    assert_eq!(completed["payload"]["status"], json!("cancelled"));
    // The new session's note names the stopped job.
    until(client, "the new session's start", |line| {
        line["session_id"] == next && line["kind"] == "session_started"
    });
    let new_log = session_log(&setup, &next);
    let note = new_log[0]["payload"]["rewind"]["note"]
        .as_str()
        .expect("the start carries the note");
    assert!(note.contains(&job), "{note}");
    assert!(note.contains("Jobs that were running"), "{note}");
    // The new session's first request carries the note.
    hubbed.prompt("c3_p3", &next, "three");
    let requests = server.requests();
    let last: Value = serde_json::from_slice(&requests.last().unwrap().body).unwrap();
    let input = last["input"].as_array().unwrap();
    assert!(
        input
            .iter()
            .any(|item| serde_json::to_string(item).unwrap().contains(&job)),
        "the first request carries the note: {last:?}"
    );
    hubbed.close("c3_close", &next, None);
    hubbed.finish();
}

#[test]
fn a_summary_crosses_the_process_boundary_between_history_and_note() {
    let setup = Setup::new();
    let summary = "Tried the cache fix and reverted it.";
    let reply = stream(&[
        json!({"type":"response.output_item.done", "item":{"type":"message", "content":[{"type":"output_text", "text":summary}]}}),
    ]);
    let server = ProviderServer::start([hello(), hello(), reply, hello()]).unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, _sub) = hubbed.start("sum_start", "sum_sub", "one");
    hubbed.prompt("sum_two", &old, "two");
    let mark = session_log(&setup, &old)
        .last()
        .and_then(|line| line["seq"].as_u64());
    let client = hubbed.client();
    client.send(&rewind("sum_rw", &old, json!({"summarise":true})));
    let ack = until_ack(client, "the summary rewind acknowledgement", "sum_rw");
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(client, "the summary session's extensions", |line| {
        line["session_id"] == next && line["kind"] == "extensions_loaded"
    });
    let expected = [
        "turn_started",
        "step_started",
        "assistant_message_started",
        "text_completed",
        "usage_recorded",
        "assistant_message_completed",
        "turn_completed",
        "rewound",
    ];
    let tail = wait_session_events_after(&setup, &old, mark, &expected);
    assert_eq!(support::kinds(&tail), expected);
    assert_eq!(
        tail[0]["payload"]["input"],
        json!([{"type":"rewind", "command_id":"sum_rw"}])
    );
    assert_eq!(tail[6]["payload"]["outcome"], "completed");
    assert_eq!(tail[7]["payload"]["summary"], summary);
    let new_log = session_log(&setup, &next);
    assert_eq!(new_log[0]["payload"]["rewind"]["summary"], summary);
    assert_eq!(
        new_log
            .iter()
            .filter(|line| line["kind"] == "turn_started")
            .count(),
        0
    );
    hubbed.prompt("sum_three", &next, "three");
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    let second: Value = serde_json::from_slice(&requests[1].body).unwrap();
    let next_request: Value = serde_json::from_slice(&requests[3].body).unwrap();
    let before_input = second["input"].as_array().unwrap();
    let input = next_request["input"].as_array().unwrap();
    assert_eq!(input.len(), 6);
    assert_eq!(&input[..3], &before_input[..3]);
    assert_eq!(input[3], json!({"role":"user", "content":summary}));
    let note = new_log[0]["payload"]["rewind"]["note"].as_str().unwrap();
    assert_eq!(input[4], json!({"role":"user", "content":note}));
    assert_eq!(input[5], json!({"role":"user", "content":"three"}));
    hubbed.close("sum_close", &next, None);
    hubbed.finish();
}

#[test]
fn a_failed_summary_creates_no_session_and_the_old_conversation_continues() {
    let setup = Setup::new();
    let server = ProviderServer::start([
        hello(),
        hello(),
        fakes::Response::status(404, "{}"),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, old_sub) = hubbed.start("fail_start", "fail_sub", "one");
    hubbed.prompt("fail_two", &old, "two");
    let mark = session_log(&setup, &old)
        .last()
        .and_then(|line| line["seq"].as_u64());
    let directory = session_log_path(&setup, &old)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let sessions: Vec<_> = fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    hubbed
        .client()
        .send(&rewind("fail_rw", &old, json!({"summarise":true})));
    let rejected = until_rejected(hubbed.client(), "the failed summary", "fail_rw");
    assert_eq!(rejected["payload"]["code"], "summary_failed");
    assert!(
        rejected["payload"]["message"]
            .as_str()
            .unwrap()
            .starts_with("The summary could not be made: ")
    );
    assert_eq!(
        fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>(),
        sessions
    );
    let expected = [
        "turn_started",
        "step_started",
        "assistant_message_started",
        "usage_recorded",
        "assistant_message_completed",
        "turn_completed",
    ];
    let tail = wait_session_events_after(&setup, &old, mark, &expected);
    assert_eq!(support::kinds(&tail), expected);
    let old_log = session_log(&setup, &old);
    assert_eq!(tail[5]["payload"]["outcome"], "failed");
    assert_eq!(tail[5]["payload"]["error"]["code"], "invalid_request");
    assert!(old_log.iter().all(|line| line["kind"] != "rewound"));
    hubbed.prompt("fail_three", &old, "three");
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    let second: Value = serde_json::from_slice(&requests[1].body).unwrap();
    let next: Value = serde_json::from_slice(&requests[3].body).unwrap();
    let mut expected = second["input"].as_array().unwrap().clone();
    expected.push(json!({"type":"message", "content":[{"type":"output_text", "text":"Hello."}]}));
    expected.push(json!({"role":"user", "content":"three"}));
    assert_eq!(next["input"], json!(expected));
    hubbed.close("fail_close", &old, Some(&old_sub));
    hubbed.finish();
}

#[test]
fn refusals_leave_the_session_running_and_its_log_unchanged() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello(), hello(), hello()]).unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, old_sub) = hubbed.start("c2_start", "c2_sub", "one");
    let client = hubbed.client();
    let (other, other_sub) = hubbed.start("c2_start_other", "c2_sub_other", "other");
    let before = fs::read(session_log_path(&setup, &old)).unwrap();

    // Before the first line's turn: not a step boundary.
    client.send(&rewind("c2_rw_seq", &old, json!({"seq": 0})));
    let refused = until_rejected(client, "the seq refusal", "c2_rw_seq");
    assert_eq!(refused["payload"]["code"], "not_step_boundary");
    assert_eq!(
        fs::read(session_log_path(&setup, &old)).unwrap(),
        before,
        "a refused rewind writes nothing"
    );

    // A session off the chain rewinds through the hub.
    client.send(&rewind(
        "c2_rw_from",
        &old,
        json!({"from_session_id": other}),
    ));
    let refused = until_rejected(client, "the from refusal", "c2_rw_from");
    assert_eq!(refused["payload"]["code"], "invalid_arguments");
    assert!(
        refused["payload"]["message"]
            .as_str()
            .unwrap()
            .contains("through the hub"),
        "{}",
        refused["payload"]["message"]
    );
    assert_eq!(
        fs::read(session_log_path(&setup, &old)).unwrap(),
        before,
        "a refused rewind writes nothing"
    );

    // The session is still running: its next prompt turns.
    hubbed.prompt("c2_p2", &old, "two");
    hubbed.close("c2_close_old", &old, Some(&old_sub));
    hubbed.close("c2_close_other", &other, Some(&other_sub));
    hubbed.finish();
}

#[test]
fn the_feed_starts_a_rewind_no_client_relayed() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    let mut hubbed = Hubbed::new(&setup);
    let (old, _sub) = hubbed.start("c4_start", "c4_sub", "one");
    hubbed.prompt("c4_p2", &old, "two");

    // A second hub client holds a feed subscription only: it relays no
    // session, so only the feed can start the next session. Its status
    // for the old session proves the feed follows it.
    let hub = Arc::clone(&hubbed.hub);
    let (watcher, _) = connect_detached_hub(&setup, &hub);
    watcher.send(&command("c4_watch", None, "feed", json!({})));
    until(&watcher, "the feed following the session", |line| {
        line["kind"] == "session_status" && line["session_id"] == old
    });
    hubbed.disconnect();

    // A client on the session's own socket, not the hub's, rewinds it.
    let direct = Socket::connect(setup.deadline, &setup.session_socket(&old));
    direct.send(&command(
        "d4_sub",
        None,
        "subscribe",
        json!({"level": "full"}),
    ));
    until(&direct, "the direct subscribe acknowledgement", |line| {
        line["payload"].get("command_id").and_then(Value::as_str) == Some("d4_sub")
    });
    direct.send(&command("d4_rw", None, "rewind", json!({})));
    let ack = until(&direct, "the direct rewind acknowledgement", |line| {
        line["payload"].get("command_id").and_then(Value::as_str) == Some("d4_rw")
    });
    assert_eq!(ack.last().unwrap()["kind"], "command_accepted");
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    drop(direct);

    // The feed sees the old session leave, then starts the named session:
    // its status arrives, though no hub client relayed the rewind.
    until(&watcher, "the old session's leaving", |line| {
        line["kind"] == "session_left" && line["payload"]["session_id"] == old
    });
    until(&watcher, "the new session's status", |line| {
        line["kind"] == "session_status" && line["session_id"] == next
    });
    let new_log = session_log(&setup, &next);
    assert_eq!(
        new_log[0]["payload"]["forked_from"]["session_id"], old,
        "the feed started the rewind's session"
    );

    // A client on the new session's own socket closes it: the feed sees
    // that too.
    let direct_next = Socket::connect(setup.deadline, &setup.session_socket(&next));
    direct_next.send(&command(
        "d4_sub",
        None,
        "subscribe",
        json!({"level": "full"}),
    ));
    until(
        &direct_next,
        "the direct subscribe acknowledgement",
        |line| line["payload"].get("command_id").and_then(Value::as_str) == Some("d4_sub"),
    );
    direct_next.send(&command("d4_close", None, "close", json!({})));
    until(&direct_next, "the direct close acknowledgement", |line| {
        line["payload"].get("command_id").and_then(Value::as_str) == Some("d4_close")
    });
    drop(direct_next);
    until(&watcher, "the new session's leaving", |line| {
        line["kind"] == "session_left" && line["payload"]["session_id"] == next
    });
    drop(watcher);
    hubbed.finish();
}

#[test]
fn an_unprompted_rewound_session_is_kept_and_resumes() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello(), hello(), hello()]).unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, _sub) = hubbed.start("c5_start", "c5_sub", "one");
    let client = hubbed.client();
    hubbed.prompt("c5_p2", &old, "two");
    client.send(&rewind("c5_rw", &old, json!({})));
    let ack = until_ack(client, "the rewind acknowledgement", "c5_rw");
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(client, "the new session's start", |line| {
        line["session_id"] == next && line["kind"] == "session_started"
    });

    // Never prompted: closing it still keeps its directory.
    hubbed.close("c5_close", &next, None);
    let dir = session_log_path(&setup, &next).parent().unwrap().to_owned();
    assert!(dir.is_dir(), "the rewound session is kept");
    // The prompt must reach a gone session, not one still shutting down:
    // its socket accepts until the process releases it.
    fakes::try_matching_exits(&hubbed.workspace, setup.deadline).unwrap_or_else(|err| {
        panic!("waited until the deadline for the closed session process to exit: {err}")
    });

    // A prompt through the hub resumes it like any exited session.
    hubbed.prompt("c5_p3", &next, "three");
    hubbed.close("c5_close_again", &next, None);
    hubbed.finish();
}

#[test]
fn a_rewound_session_rewinds_to_an_ancestor_point() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello(), hello(), hello(), hello()]).unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, old_sub) = hubbed.start("c6_start", "c6_sub", "one");
    let client = hubbed.client();
    hubbed.prompt("c6_p2", &old, "two");
    client.send(&rewind("c6_rw", &old, json!({})));
    let ack = until_ack(client, "the rewind acknowledgement", "c6_rw");
    let middle = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(client, "the middle session's start", |line| {
        line["session_id"] == middle && line["kind"] == "session_started"
    });
    until(client, "the middle session's fiber_started", |line| {
        line["session_id"] == middle && line["kind"] == "fiber_started"
    });
    hubbed.prompt("c6_p3", &middle, "three");

    // The ancestor's first turn boundary, through the middle session.
    let old_log = session_log(&setup, &old);
    let point = turn_starts(&old_log)[0] - 1;
    client.send(&rewind(
        "c6_rw_again",
        &middle,
        json!({"from_session_id": old, "seq": point}),
    ));
    let ack = until_ack(client, "the second rewind acknowledgement", "c6_rw_again");
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(client, "the third session's start", |line| {
        line["session_id"] == next && line["kind"] == "session_started"
    });
    until(client, "the third session's fiber_started", |line| {
        line["session_id"] == next && line["kind"] == "fiber_started"
    });
    let new_log = session_log(&setup, &next);
    assert_eq!(
        new_log[0]["payload"]["forked_from"],
        json!({"session_id": old, "seq": point}),
        "the new session continues the ancestor"
    );

    // Its first request replays the ancestor's first inputs, then the note.
    hubbed.prompt("c6_p4", &next, "four");
    // The point is before the ancestor turn's own input, which rides in
    // its `turn_started`: the new session replays only what the point
    // holds, then the note, then the new prompt.
    let requests = server.requests();
    assert_eq!(requests.len(), 4, "one request per turn");
    let first: Value = serde_json::from_slice(&requests[0].body).unwrap();
    let last: Value = serde_json::from_slice(&requests[3].body).unwrap();
    let first_input = first["input"].as_array().unwrap();
    let input = last["input"].as_array().unwrap();
    assert_eq!(input.len(), 3, "{input:?}");
    assert_eq!(
        serde_json::to_string(&input[0]).unwrap(),
        serde_json::to_string(&first_input[0]).unwrap(),
        "the ancestor's input at the point"
    );
    assert!(
        serde_json::to_string(&input[1])
            .unwrap()
            .contains("rewound to this point"),
        "input[1] is the note: {}",
        input[1]
    );
    assert!(
        serde_json::to_string(&input[2]).unwrap().contains("four"),
        "input[2] is the new prompt: {}",
        input[2]
    );

    hubbed.close("c6_close_old", &old, Some(&old_sub));
    hubbed.close("c6_close_middle", &middle, None);
    hubbed.close("c6_close_next", &next, None);
    hubbed.finish();
}

/// The `session_named` lines in `log`, in order.
fn named_lines(log: &[Value]) -> Vec<&Value> {
    log.iter()
        .filter(|line| line["kind"] == "session_named")
        .collect()
}

/// The `name` cell `fiber sessions --json` prints for `id`
/// (`docs/invocation.md`, "Commands and flags"): the session's latest
/// name, live from the hub.
fn listed_name(setup: &Setup, id: &str) -> String {
    let command = setup.fiber(&["sessions", "--json", "--all"]);
    let output = run_to_exit(setup.deadline, "fiber sessions --json --all", command);
    assert_eq!(
        output.status.code(),
        Some(0),
        "fiber sessions --json --all: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    for line in stdout.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        if row["id"].as_str() == Some(id) {
            return row["name"].as_str().unwrap().to_owned();
        }
    }
    panic!("fiber sessions --json --all lists {id}: {stdout}");
}

#[test]
fn a_rewind_starts_with_a_provisional_fork_name_that_yields_to_the_child_prompt() {
    let setup = Setup::new();
    let server = ProviderServer::start([
        hello(),
        hello(),
        stream(&[function_call(
            "n1",
            "name_session",
            &json!({"name": "Theirs"}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, old_sub) = hubbed.start("n1_start", "n1_sub", "one");
    let client = hubbed.client();
    hubbed.close("n1_close_old", &old, Some(&old_sub));
    fakes::try_matching_exits(&hubbed.workspace, setup.deadline).unwrap_or_else(|err| {
        panic!("waited until the deadline for the old session process to exit: {err}")
    });

    // The person names the closed session with an existing fork prefix;
    // the child must not stack another one.
    {
        let dir = session_log_path(&setup, &old);
        let sessions = dir.parent().unwrap().parent().unwrap();
        let log = log::Log::open(sessions, SessionId(old.clone()), Arc::new(SystemClock)).unwrap();
        log.append(
            &Event::SessionNamed(SessionNamed {
                name: Some("fork of Mine".into()),
                by: NamedBy::Person,
            }),
            None,
            None,
        )
        .unwrap();
    }

    // No process holds the session: the hub resumes it, and it rewinds.
    client.send(&rewind("n1_rw", &old, json!({})));
    let ack = until_ack(client, "the rewind acknowledgement", "n1_rw");
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .expect("the rewind answers with a session id")
        .to_owned();
    until(client, "the new session's start", |line| {
        line["session_id"] == next && line["kind"] == "session_started"
    });
    until(client, "the new session's fiber_started", |line| {
        line["session_id"] == next && line["kind"] == "fiber_started"
    });
    until(client, "the new session's extensions_loaded", |line| {
        line["session_id"] == next && line["kind"] == "extensions_loaded"
    });

    // The child starts with the selected source name as provisional fork
    // provenance, rather than inheriting the person's pin.
    let new_log = session_log(&setup, &next);
    let new_kinds =
        support::workspace_identity::kinds_without_optional_workspace_identity(&new_log);
    assert_eq!(
        new_kinds,
        [
            "session_started",
            "session_named",
            "preamble_built",
            "fiber_started",
            "extensions_loaded"
        ],
        "{new_kinds:?}"
    );
    let named = new_log
        .iter()
        .find(|line| line["kind"] == "session_named")
        .expect("the inherited session name is present");
    assert_eq!(
        named["payload"],
        json!({"name": "fork of Mine", "by": "fork"})
    );
    // The listing follows the feed's `run/` scan: wait for the new
    // session's feed entry before listing it, as the feed test does.
    let (watcher, _) = connect_detached_hub(&setup, &hubbed.hub);
    watcher.send(&command("n1_watch", None, "feed", json!({})));
    until(&watcher, "the new session's feed entry", |line| {
        line["kind"] == "session_status" && line["session_id"] == next
    });
    assert_eq!(listed_name(&setup, &next), "fork of Mine");

    // The child's first prompt replaces its provisional fallback, and a
    // later model name call is allowed because a fork name does not pin.
    hubbed.prompt("n1_p2", &next, "two");
    assert_eq!(listed_name(&setup, &next), "two");
    let after_first = session_log(&setup, &next);
    assert_eq!(named_lines(&after_first).len(), 1, "{after_first:?}");
    hubbed.prompt("n1_p3", &next, "three");
    let after = session_log(&setup, &next);
    let named = named_lines(&after);
    assert_eq!(named.len(), 2, "{after:?}");
    assert_eq!(
        named[0]["payload"],
        json!({"name": "fork of Mine", "by": "fork"})
    );
    assert_eq!(
        named[1]["payload"],
        json!({"name": "Theirs", "by": "model"})
    );
    let completed: Vec<&Value> = after
        .iter()
        .filter(|line| line["kind"] == "tool_call_completed")
        .collect();
    assert_eq!(completed.last().unwrap()["payload"]["status"], "completed");
    assert_eq!(listed_name(&setup, &next), "Theirs");

    hubbed.close("n1_close", &next, None);
    hubbed.finish();
}

#[test]
fn a_rewind_uses_the_cleaned_first_prompt_when_the_source_has_no_name() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, old_sub) = hubbed.start("u1_start", "u1_sub", "one");
    assert!(named_lines(&session_log(&setup, &old)).is_empty());
    hubbed.close("u1_close_old", &old, Some(&old_sub));
    fakes::try_matching_exits(&hubbed.workspace, setup.deadline).unwrap_or_else(|err| {
        panic!("waited until the deadline for the old session process to exit: {err}")
    });

    let client = hubbed.client();
    client.send(&rewind("u1_rw", &old, json!({})));
    let ack = until_ack(client, "the unnamed-source rewind acknowledgement", "u1_rw");
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .expect("the rewind answers with a session id")
        .to_owned();
    until(client, "the new session's extensions_loaded", |line| {
        line["session_id"] == next && line["kind"] == "extensions_loaded"
    });
    let child_log = session_log(&setup, &next);
    let named = named_lines(&child_log);
    assert_eq!(named.len(), 1);
    assert_eq!(
        named[0]["payload"],
        json!({"name": "fork of one", "by": "fork"})
    );

    hubbed.prompt("u1_p2", &next, "two");
    let (watcher, _) = connect_detached_hub(&setup, &hubbed.hub);
    watcher.send(&command("u1_watch", None, "feed", json!({})));
    let status = until(&watcher, "the child's first-prompt status", |line| {
        line["kind"] == "session_status"
            && line["session_id"] == next
            && line["payload"]["name"] == "two"
    });
    assert_eq!(status.last().unwrap()["payload"]["name"], "two");
    hubbed.close("u1_close_next", &next, None);
    hubbed.finish();
}

#[test]
fn a_rewind_to_an_ancestor_point_uses_the_latest_name_when_the_point_is_unnamed() {
    // The name is the rewound session's, not the point's session's: the
    // middle session is person-named "Mine" while the ancestor never
    // is, and rewinding the middle to an ancestor point still carries
    // "Mine" with its pin.
    let setup = Setup::new();
    let server = ProviderServer::start([
        hello(),
        hello(),
        hello(),
        stream(&[function_call(
            "a1",
            "name_session",
            &json!({"name": "Theirs"}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, old_sub) = hubbed.start("a1_start", "a1_sub", "one");
    let client = hubbed.client();
    hubbed.prompt("a1_p2", &old, "two");
    client.send(&rewind("a1_rw", &old, json!({})));
    let ack = until_ack(client, "the rewind acknowledgement", "a1_rw");
    let middle = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(client, "the middle session's start", |line| {
        line["session_id"] == middle && line["kind"] == "session_started"
    });
    until(client, "the middle session's fiber_started", |line| {
        line["session_id"] == middle && line["kind"] == "fiber_started"
    });
    hubbed.prompt("a1_p3", &middle, "three");
    hubbed.close("a1_close_middle", &middle, None);
    fakes::try_matching_exits(&hubbed.workspace, setup.deadline).unwrap_or_else(|err| {
        panic!("waited until the deadline for the middle session process to exit: {err}")
    });

    // The person names the closed middle session, as `tests/commands/name_session.rs`
    // does; the ancestor stays unnamed.
    {
        let dir = session_log_path(&setup, &middle);
        let sessions = dir.parent().unwrap().parent().unwrap();
        let log =
            log::Log::open(sessions, SessionId(middle.clone()), Arc::new(SystemClock)).unwrap();
        log.append(
            &Event::SessionNamed(SessionNamed {
                name: Some("Mine".into()),
                by: NamedBy::Person,
            }),
            None,
            None,
        )
        .unwrap();
    }

    // No process holds the middle session: the hub resumes it, and it
    // rewinds to the ancestor's first turn boundary.
    let old_log = session_log(&setup, &old);
    let point = turn_starts(&old_log)[0] - 1;
    client.send(&rewind(
        "a1_rw_again",
        &middle,
        json!({"from_session_id": old, "seq": point}),
    ));
    let ack = until_ack(client, "the second rewind acknowledgement", "a1_rw_again");
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(client, "the third session's start", |line| {
        line["session_id"] == next && line["kind"] == "session_started"
    });
    until(client, "the third session's fiber_started", |line| {
        line["session_id"] == next && line["kind"] == "fiber_started"
    });
    until(client, "the third session's extensions_loaded", |line| {
        line["session_id"] == next && line["kind"] == "extensions_loaded"
    });

    // The latest name from the rewound session supplies the source name
    // because the selected ancestor point has none; it is provisional.
    let new_log = session_log(&setup, &next);
    let new_kinds =
        support::workspace_identity::kinds_without_optional_workspace_identity(&new_log);
    assert_eq!(
        new_kinds,
        [
            "session_started",
            "session_named",
            "preamble_built",
            "fiber_started",
            "extensions_loaded"
        ],
        "{new_kinds:?}"
    );
    let named = new_log
        .iter()
        .find(|line| line["kind"] == "session_named")
        .expect("the inherited session name is present");
    assert_eq!(
        named["payload"],
        json!({"name": "fork of Mine", "by": "fork"})
    );

    // The child can replace its provisional name with the model's name.
    hubbed.prompt("a1_p4", &next, "four");
    let after = session_log(&setup, &next);
    let named = named_lines(&after);
    assert_eq!(named.len(), 2, "{after:?}");
    assert_eq!(
        named[0]["payload"],
        json!({"name": "fork of Mine", "by": "fork"})
    );
    assert_eq!(
        named[1]["payload"],
        json!({"name": "Theirs", "by": "model"})
    );
    let completed: Vec<&Value> = after
        .iter()
        .filter(|line| line["kind"] == "tool_call_completed")
        .collect();
    assert_eq!(completed.last().unwrap()["payload"]["status"], "completed");

    hubbed.close("a1_close_old", &old, Some(&old_sub));
    hubbed.close("a1_close_next", &next, None);
    hubbed.finish();
}

#[test]
fn a_rewind_prefers_the_ancestor_name_at_the_point_over_a_later_rewound_name() {
    let setup = Setup::new();
    let server = ProviderServer::start([
        stream(&[function_call(
            "p1",
            "name_session",
            &json!({"name": "Ancestor"}),
        )]),
        hello(),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, old_sub) = hubbed.start("p1_start", "p1_sub", "one");
    hubbed.prompt("p1_p2", &old, "two");

    let client = hubbed.client();
    client.send(&rewind("p1_rw", &old, json!({})));
    let ack = until_ack(client, "the rewind acknowledgement", "p1_rw");
    let middle = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(client, "the middle session's extensions_loaded", |line| {
        line["session_id"] == middle && line["kind"] == "extensions_loaded"
    });
    hubbed.close("p1_close_middle", &middle, None);
    fakes::try_matching_exits(&hubbed.workspace, setup.deadline).unwrap_or_else(|err| {
        panic!("waited until the deadline for the middle session process to exit: {err}")
    });

    // The middle session gets its own name after it forked from the ancestor.
    {
        let dir = session_log_path(&setup, &middle);
        let sessions = dir.parent().unwrap().parent().unwrap();
        let log =
            log::Log::open(sessions, SessionId(middle.clone()), Arc::new(SystemClock)).unwrap();
        log.append(
            &Event::SessionNamed(SessionNamed {
                name: Some("Later".into()),
                by: NamedBy::Person,
            }),
            None,
            None,
        )
        .unwrap();
    }

    let old_log = session_log(&setup, &old);
    let point = turn_starts(&old_log)[1] - 1;
    let ancestor_name = named_lines(&old_log)
        .into_iter()
        .find(|line| line["payload"]["name"] == "Ancestor")
        .expect("the ancestor is named before the selected point");
    assert!(ancestor_name["seq"].as_u64().unwrap() <= point);
    assert_eq!(
        named_lines(&session_log(&setup, &middle)).last().unwrap()["payload"],
        json!({"name": "Later", "by": "person"})
    );

    client.send(&rewind(
        "p1_rw_again",
        &middle,
        json!({"from_session_id": old, "seq": point}),
    ));
    let ack = until_ack(client, "the ancestor rewind acknowledgement", "p1_rw_again");
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(client, "the child session's extensions_loaded", |line| {
        line["session_id"] == next && line["kind"] == "extensions_loaded"
    });

    let next_log = session_log(&setup, &next);
    let named = named_lines(&next_log);
    assert_eq!(named.len(), 1);
    assert_eq!(
        named[0]["payload"],
        json!({"name": "fork of Ancestor", "by": "fork"})
    );

    hubbed.close("p1_close_old", &old, Some(&old_sub));
    hubbed.close("p1_close_next", &next, None);
    hubbed.finish();
}

#[test]
fn a_rewind_carries_the_model_name_and_the_new_session_renames_it() {
    let setup = Setup::new();
    let server = ProviderServer::start([
        stream(&[function_call(
            "m1",
            "name_session",
            &json!({"name": "Model name"}),
        )]),
        hello(),
        stream(&[function_call(
            "m2",
            "name_session",
            &json!({"name": "New name"}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, _sub) = hubbed.start("m1_start", "m1_sub", "one");
    let client = hubbed.client();
    let old_log = session_log(&setup, &old);
    let old_named = named_lines(&old_log);
    assert_eq!(old_named.len(), 1, "{old_log:?}");
    assert_eq!(
        old_named[0]["payload"],
        json!({"name": "Model name", "by": "model"})
    );

    client.send(&rewind("m1_rw", &old, json!({})));
    let ack = until_ack(client, "the rewind acknowledgement", "m1_rw");
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .expect("the rewind answers with a session id")
        .to_owned();
    until(client, "the new session's start", |line| {
        line["session_id"] == next && line["kind"] == "session_started"
    });
    until(client, "the new session's fiber_started", |line| {
        line["session_id"] == next && line["kind"] == "fiber_started"
    });
    until(client, "the new session's extensions_loaded", |line| {
        line["session_id"] == next && line["kind"] == "extensions_loaded"
    });

    let new_log = session_log(&setup, &next);
    let new_kinds =
        support::workspace_identity::kinds_without_optional_workspace_identity(&new_log);
    assert_eq!(
        new_kinds,
        [
            "session_started",
            "session_named",
            "preamble_built",
            "fiber_started",
            "extensions_loaded"
        ],
        "{new_kinds:?}"
    );
    let named = new_log
        .iter()
        .find(|line| line["kind"] == "session_named")
        .expect("the inherited session name is present");
    assert_eq!(
        named["payload"],
        json!({"name": "fork of Model name", "by": "fork"})
    );
    assert_eq!(
        log::session_name(&setup.home(), &SessionId(next.clone())),
        Some("fork of Model name".to_owned())
    );

    // No pin holds against a model's name: its next `name_session` renames it.
    hubbed.prompt("m1_p2", &next, "two");
    let after = session_log(&setup, &next);
    let named = named_lines(&after);
    assert_eq!(named.len(), 2, "{after:?}");
    assert_eq!(
        named[1]["payload"],
        json!({"name": "New name", "by": "model"})
    );
    assert_eq!(
        log::session_name(&setup.home(), &SessionId(next.clone())),
        Some("New name".to_owned())
    );

    hubbed.close("m1_close", &next, None);
    hubbed.finish();
}

/// Runs the system `git` in `dir` with a clean environment, in its own
/// process group, to its exit under the test's [`Deadline`].
fn git_clean_env(deadline: Deadline, dir: &Path, args: &[&str]) -> String {
    use std::os::unix::process::CommandExt as _;
    let mut command = std::process::Command::new("git");
    command
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
        .args(["-c", "init.defaultBranch=main"])
        .args(args)
        .current_dir(dir)
        .env_clear()
        .envs(fakes::child_env())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0);
    let out = run_to_exit(deadline, &format!("git {args:?}"), command);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A repository with one commit on `main` at `dir`.
fn init_repo(deadline: Deadline, dir: &Path) {
    git_clean_env(deadline, dir, &["init", "--quiet"]);
    fs::write(dir.join("file.txt"), "x").unwrap();
    git_clean_env(deadline, dir, &["add", "."]);
    git_clean_env(deadline, dir, &["commit", "--quiet", "-m", "first"]);
}

#[test]
fn a_rewind_keeps_the_worktree_for_the_next_session() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    init_repo(setup.deadline, &setup.workspace());
    let repo = setup.workspace().to_string_lossy().into_owned();
    let old = "s_7111111111111111";

    // The session runs in a new worktree, as `ask --worktree` does.
    let mut session = setup.fiber(&["session", "--id", old, "--workspace", &repo, "--worktree"]);
    session.current_dir(setup.workspace());
    let mut child = session.spawn().unwrap();
    let stdout = child.stdout.take().unwrap();
    let first: String = support::bounded(setup.deadline, "the session's first line", move || {
        use std::io::BufRead;
        let mut read = std::io::BufReader::new(stdout);
        let mut line = String::new();
        read.read_line(&mut line).unwrap();
        line
    });
    let started: Value = serde_json::from_str(first.trim_end()).unwrap();
    assert_eq!(started["kind"], "session_started", "{started}");
    let worktree = started["payload"]["worktree"]["path"]
        .as_str()
        .expect("the session runs in a worktree")
        .to_owned();
    let branch = started["payload"]["worktree"]["branch"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        started["payload"]["workspace"].as_str().unwrap(),
        worktree,
        "the worktree is the workspace"
    );
    let sessions_guard = SessionGuard::arm(setup.deadline, &setup.home(), &worktree);

    let hubbed = Hubbed::new(&setup);
    let client = hubbed.client();
    client.send(&subscribe_line("c7_sub", old));
    until_ack(client, "the subscribe acknowledgement", "c7_sub");
    hubbed.prompt("c7_p1", old, "hi");
    client.send(&rewind("c7_rw", old, json!({})));
    let ack = until_ack(client, "the rewind acknowledgement", "c7_rw");
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(client, "the new session's start", |line| {
        line["session_id"] == next && line["kind"] == "session_started"
    });
    until(client, "the new session's fiber_started", |line| {
        line["session_id"] == next && line["kind"] == "fiber_started"
    });

    // The old process is gone, and the worktree is still there.
    fakes::try_matching_exits(&repo, setup.deadline).unwrap_or_else(|err| {
        panic!("waited until the deadline for the old session process to exit: {err}")
    });
    support::bounded(setup.deadline, "the old session to be reaped", move || {
        child.wait().unwrap();
    });
    assert!(Path::new(&worktree).is_dir(), "the worktree is kept");
    assert!(
        !git_clean_env(
            setup.deadline,
            &setup.workspace(),
            &["branch", "--list", &branch]
        )
        .is_empty(),
        "its branch is kept"
    );

    // The new session records the same workspace and worktree, and runs.
    let new_log = session_log(&setup, &next);
    assert_eq!(new_log[0]["payload"]["workspace"], worktree);
    assert_eq!(new_log[0]["payload"]["worktree"]["path"], worktree);
    assert_eq!(new_log[0]["payload"]["worktree"]["branch"], branch);
    drop(Socket::connect(
        setup.deadline,
        &setup.session_socket(&next),
    ));
    // Already subscribed at `full` through the redirect: the new session's
    // status arrives with the worktree it runs in.
    let status = until(client, "the new session's status", |line| {
        line["kind"] == "session_status" && line["session_id"] == next
    });
    assert_eq!(
        status.last().unwrap()["payload"]["workspace"],
        worktree,
        "the new session runs in the worktree"
    );
    // The continuing process shares the worktree's lock for its life:
    // the lock file exists, and an exclusive take waits behind it.
    let lock = Path::new(&worktree).with_file_name(format!(
        "{}.lock",
        Path::new(&worktree).file_name().unwrap().to_string_lossy()
    ));
    assert!(lock.is_file(), "the continuation holds the lock file");
    let probe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock)
        .unwrap();
    assert!(
        matches!(probe.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
        "the continuation holds its share"
    );
    drop(probe);

    // Closing the new session never removes the worktree either.
    hubbed.close("c7_close", &next, None);
    assert!(Path::new(&worktree).is_dir(), "the worktree is still there");
    assert!(
        !git_clean_env(
            setup.deadline,
            &setup.workspace(),
            &["branch", "--list", &branch]
        )
        .is_empty(),
        "its branch is still there"
    );
    sessions_guard.wait_gone();
    hubbed.finish();
}

/// A child moved out of its parent's worktree can rewind to a point before
/// the move: the new session runs in the moved workspace, so it records no
/// worktree (`docs/events.md`, "Session and turn").
#[test]
fn a_rewind_to_a_point_before_a_move_records_no_worktree() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    init_repo(setup.deadline, &setup.workspace());
    let elsewhere = setup.workspace().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let repo = setup.workspace().to_string_lossy().into_owned();
    let old = "s_7222222222222222";

    let mut session = setup.fiber(&["session", "--id", old, "--workspace", &repo, "--worktree"]);
    session.current_dir(setup.workspace());
    let mut child = session.spawn().unwrap();
    let stdout = child.stdout.take().unwrap();
    let first: String = support::bounded(setup.deadline, "the session's first line", move || {
        use std::io::BufRead;
        let mut read = std::io::BufReader::new(stdout);
        let mut line = String::new();
        read.read_line(&mut line).unwrap();
        line
    });
    let started: Value = serde_json::from_str(first.trim_end()).unwrap();
    let worktree = started["payload"]["worktree"]["path"]
        .as_str()
        .expect("the session runs in a worktree")
        .to_owned();
    let sessions_guard = SessionGuard::arm(setup.deadline, &setup.home(), &worktree);

    let hubbed = Hubbed::new(&setup);
    let client = hubbed.client();
    client.send(&subscribe_line("c8_sub", old));
    until_ack(client, "the subscribe acknowledgement", "c8_sub");
    hubbed.prompt("c8_p1", old, "hi");
    client.send(&command(
        "c8_mv",
        Some(old),
        "change_workspace",
        json!({"path": elsewhere.to_string_lossy()}),
    ));
    let ack = until(client, "the move's answer", |line| {
        line["payload"]["command_id"] == "c8_mv" && line["payload"].get("result").is_some()
    });
    let moved = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(client, "the moved session's fiber_started", |line| {
        line["session_id"] == moved && line["kind"] == "fiber_started"
    });
    // The moved session's process keeps the worktree path on its command
    // line, so only the old session's own exit is waited for here.
    support::bounded(setup.deadline, "the old session to exit", move || {
        child.wait().unwrap();
    });

    let old_log = session_log(&setup, old);
    let point = turn_starts(&old_log)[0] - 1;
    client.send(&rewind(
        "c8_rw",
        &moved,
        json!({"from_session_id": old, "seq": point}),
    ));
    let ack = until_ack(client, "the rewind acknowledgement", "c8_rw");
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(client, "the new session's fiber_started", |line| {
        line["session_id"] == next && line["kind"] == "fiber_started"
    });
    let new_log = session_log(&setup, &next);
    assert_eq!(
        new_log[0]["payload"]["workspace"].as_str().unwrap(),
        elsewhere.canonicalize().unwrap().to_string_lossy()
    );
    assert!(
        new_log[0]["payload"].get("worktree").is_none(),
        "{new_log:?}"
    );

    hubbed.close("c8_close_moved", &moved, None);
    hubbed.close("c8_close_next", &next, None);
    sessions_guard.wait_gone();
    hubbed.finish();
}

#[test]
fn a_rewind_inherits_a_compaction_by_position() {
    // A compaction completed in the old session applies to a rewind at or
    // past it, and not to one before it (`docs/events.md`, "Rewind"). The
    // compaction is the person's: turn 2 runs, the `compact` command carries
    // on, and turn 3 answers from the new context.
    let setup = Setup::new();
    let server = ProviderServer::start([
        hello(),
        hello(),
        text_reply("The note."),
        hello(),
        hello(),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, _sub) = hubbed.start("h1_start", "h1_sub", "one");
    let client = hubbed.client();
    hubbed.prompt("h1_p2", &old, "two");

    client.send(&command("h1_hand", Some(&old), "compact", json!({})));
    until_ack(client, "the compaction acknowledgement", "h1_hand");
    until(client, "the compaction turn_completed", |line| {
        line["kind"] == "turn_completed" && line["session_id"] == old
    });
    hubbed.prompt("h1_p3", &old, "three");

    // The old log holds the completed compaction in turn 2, and turn 3 runs
    // from its context.
    let old_log = session_log(&setup, &old);
    let kinds: Vec<&str> = old_log
        .iter()
        .map(|line| line["kind"].as_str().unwrap())
        .collect();
    let completed = kinds
        .iter()
        .position(|kind| *kind == "compaction_completed")
        .unwrap();
    assert_eq!(old_log[completed]["payload"]["outcome"], "completed");
    assert_eq!(kinds[completed + 1], "opening_message");
    let starts = turn_starts(&old_log);
    assert!(starts.len() >= 3, "{kinds:?}");
    let requests = server.requests();
    assert_eq!(requests.len(), 4, "two turns, the note, the third turn");
    let third: Value = serde_json::from_slice(&requests[3].body).unwrap();
    let input = third["input"].as_array().unwrap();
    // The compaction turn began as the command and held no message from the
    // person, so the new context is the opening message and the note.
    assert_eq!(input.len(), 3, "{input:?}");
    assert!(
        input[1].to_string().contains("The note."),
        "the compaction note: {input:?}"
    );
    assert!(
        input[2].to_string().contains("three"),
        "the new prompt: {input:?}"
    );

    // Past the compaction, at the default point: the new session's next
    // request carries the compaction's context, then the note, then the
    // prompt, with the old request's other keys.
    client.send(&rewind("h1_rw_after", &old, json!({})));
    let ack = until_ack(client, "the after rewind acknowledgement", "h1_rw_after");
    let after = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .expect("the rewind answers with a session id")
        .to_owned();
    until(client, "the after session's start", |line| {
        line["session_id"] == after && line["kind"] == "session_started"
    });
    hubbed.prompt("h1_p4", &after, "four");
    let requests = server.requests();
    assert_eq!(requests.len(), 5);
    let past: Value = serde_json::from_slice(&requests[4].body).unwrap();
    for key in third
        .as_object()
        .unwrap()
        .keys()
        .filter(|key| key.as_str() != "input")
    {
        assert_eq!(
            serde_json::to_string(&past[key]).unwrap(),
            serde_json::to_string(&third[key]).unwrap(),
            "the {key} matches byte for byte"
        );
    }
    let past_input = past["input"].as_array().unwrap();
    // Turn 3's prompt is past the point: the shared prefix is the compaction's
    // context, then the rewind note, then the new prompt.
    let k = input.len() - 1;
    assert_eq!(past_input.len(), k + 2, "{past_input:?}");
    for (index, item) in input[..k].iter().enumerate() {
        assert_eq!(
            serde_json::to_string(&past_input[index]).unwrap(),
            serde_json::to_string(item).unwrap(),
            "input[{index}] matches byte for byte"
        );
    }
    assert!(
        past_input[k].to_string().contains("rewound to this point"),
        "input[{k}] is the note: {}",
        past_input[k]
    );
    assert!(
        past_input[k + 1].to_string().contains("four"),
        "input[{k}] is the new prompt: {}",
        past_input[k + 1]
    );

    // Before the compaction, at turn 2's start minus one: no compaction note
    // reaches the new session.
    client.send(&rewind(
        "h1_rw_before",
        &old,
        json!({"from_session_id": old, "seq": starts[1] - 1}),
    ));
    let ack = until_ack(client, "the before rewind acknowledgement", "h1_rw_before");
    let before = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .expect("the rewind answers with a session id")
        .to_owned();
    until(client, "the before session's start", |line| {
        line["session_id"] == before && line["kind"] == "session_started"
    });
    hubbed.prompt("h1_p5", &before, "five");
    let requests = server.requests();
    assert_eq!(requests.len(), 6);
    let earlier: Value = serde_json::from_slice(&requests[5].body).unwrap();
    let earlier_input = earlier["input"].as_array().unwrap();
    let second: Value = serde_json::from_slice(&requests[1].body).unwrap();
    let second_input = second["input"].as_array().unwrap();
    // Turn 2's prompt is past the point: the shared prefix is the history
    // before it, then the rewind note, then the new prompt.
    let k = second_input.len() - 1;
    assert_eq!(earlier_input.len(), k + 2, "{earlier_input:?}");
    for (index, item) in second_input[..k].iter().enumerate() {
        assert_eq!(
            serde_json::to_string(&earlier_input[index]).unwrap(),
            serde_json::to_string(item).unwrap(),
            "input[{index}] matches byte for byte"
        );
    }
    assert!(
        earlier_input
            .iter()
            .all(|item| !item.to_string().contains("The note.")),
        "no compaction note reaches the rewound session: {earlier_input:?}"
    );
    assert!(
        earlier_input[k]
            .to_string()
            .contains("rewound to this point"),
        "the note follows the history: {}",
        earlier_input[k]
    );
    assert!(
        earlier_input[k + 1].to_string().contains("five"),
        "the new prompt is last: {}",
        earlier_input[k + 1]
    );

    hubbed.close("h1_close_after", &after, None);
    hubbed.close("h1_close_before", &before, None);
    hubbed.finish();
}

/// The `write` call's completion in `log`: completions carry no tool
/// name, so the request's `action_id` names it.
fn write_completed_in(log: &[Value]) -> &Value {
    let action = log
        .iter()
        .find(|line| line["kind"] == "tool_call_requested" && line["payload"]["name"] == "write")
        .expect("the session called write")["action_id"]
        .clone();
    log.iter()
        .find(|line| line["kind"] == "tool_call_completed" && line["action_id"] == action)
        .expect("the write completed")
}

fn read_reply() -> fakes::Response {
    stream(&[function_call(
        "c_read",
        "read",
        &json!({"path": "note.txt", "offset": null, "limit": null, "pages": null}),
    )])
}

fn write_reply() -> fakes::Response {
    stream(&[function_call(
        "c_write",
        "write",
        &json!({"path": "note.txt", "content": "replaced\n"}),
    )])
}

/// Rewinds `old` to its latest turn boundary and waits for the new
/// session's start, returning its id.
fn rewind_latest(hubbed: &Hubbed, id: &str, session: &str) -> String {
    let client = hubbed.client();
    client.send(&rewind(id, session, json!({})));
    let ack = until_ack(client, "the rewind acknowledgement", id);
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .expect("the rewind answers with a session id")
        .to_owned();
    until(client, "the new session's start", |line| {
        line["session_id"] == next && line["kind"] == "session_started"
    });
    next
}

#[test]
fn a_rewind_rebuilds_seen_files_up_to_its_point() {
    let setup = Setup::new();
    fs::write(setup.workspace().join("note.txt"), "v1\n").unwrap();
    let server = ProviderServer::start([
        hello(),
        read_reply(),
        hello(),
        write_reply(),
        hello(),
        read_reply(),
        hello(),
        hello(),
        write_reply(),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, _sub) = hubbed.start("c_read_start", "c_read_sub", "one");
    hubbed.prompt("c_read_prompt", &old, "read the note");

    // The rewind drops the turn that read the file: the new session
    // continues from the turn before it, so the replacement is refused
    // as not read.
    let next = rewind_latest(&hubbed, "c_read_rw", &old);
    hubbed.prompt("c_write_prompt", &next, "replace the note");
    let log = session_log(&setup, &next);
    let completed = write_completed_in(&log);
    assert_eq!(completed["payload"]["status"], "failed", "{completed}");
    assert_eq!(completed["payload"]["error"]["code"], "stale_file");
    assert!(
        completed["payload"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("was not read"),
        "{completed}"
    );
    assert_eq!(
        fs::read(setup.workspace().join("note.txt")).unwrap(),
        b"v1\n"
    );

    // The session reads the file again, then turns once more: rewinding
    // past that last turn keeps the read, so the replacement lands.
    hubbed.prompt("c_reread_prompt", &next, "read the note again");
    hubbed.prompt("c_smalltalk_prompt", &next, "small talk");
    let after = rewind_latest(&hubbed, "c_reread_rw", &next);
    hubbed.prompt("c_replace_prompt", &after, "replace the note");
    let log = session_log(&setup, &after);
    let completed = write_completed_in(&log);
    assert_eq!(completed["payload"]["status"], "completed", "{completed}");
    assert_eq!(
        fs::read(setup.workspace().join("note.txt")).unwrap(),
        b"replaced\n"
    );
    hubbed.close("c_read_close", &after, None);
    hubbed.finish();
}

#[test]
fn rewound_and_forked_sessions_record_their_own_workspace_roots() {
    let setup = Setup::new();
    let workspace = setup.workspace();
    support::git(setup.deadline, &workspace, &["init", "--quiet"]);
    fs::write(workspace.join("root.txt"), "root").unwrap();
    support::git(setup.deadline, &workspace, &["add", "root.txt"]);
    support::git(
        setup.deadline,
        &workspace,
        &["commit", "--quiet", "-m", "root"],
    );
    let roots: Vec<String> = support::git(
        setup.deadline,
        &workspace,
        &["rev-list", "--max-parents=0", "HEAD"],
    )
    .lines()
    .map(str::to_owned)
    .collect();
    let server = ProviderServer::start([hello(), hello(), hello()]).unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, _) = hubbed.start("c_identity_start", "c_identity_sub", "one");
    hubbed.prompt("c_identity_second", &old, "two");

    let rewound = rewind_latest(&hubbed, "c_identity_rewind", &old);
    support::workspace_identity::await_workspace_identity(
        hubbed.client(),
        &rewound,
        "the session's workspace identity",
        &roots,
        || session_log(&setup, &rewound),
    );
    hubbed.prompt("c_identity_third", &rewound, "three");

    let rewound_log = session_log(&setup, &rewound);
    let first_turn = rewound_log
        .iter()
        .find(|line| line["kind"] == "turn_started")
        .unwrap()["seq"]
        .as_u64()
        .unwrap();
    let point = first_turn - 1;
    hubbed
        .client()
        .send(&rewind("c_identity_fork", &rewound, json!({"seq": point})));
    let ack = until_ack(hubbed.client(), "the point-based fork", "c_identity_fork");
    let forked = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    until(hubbed.client(), "the fork's session_started", |line| {
        line["session_id"] == forked && line["kind"] == "session_started"
    });
    support::workspace_identity::await_workspace_identity(
        hubbed.client(),
        &forked,
        "the session's workspace identity",
        &roots,
        || session_log(&setup, &forked),
    );
    let forked_log = session_log(&setup, &forked);
    assert_eq!(
        forked_log[0]["payload"]["forked_from"]["session_id"],
        rewound
    );

    hubbed.close("c_identity_close", &forked, None);
    hubbed.finish();
}

#[test]
fn a_rewound_sessions_tools_list_is_the_one_its_parent_declared() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, _sub) = hubbed.start("c_start", "c_sub", "one");
    let client = hubbed.client();
    // The file changes under the running parent: the fork has its parent's
    // tools and modes all the same (`docs/tools.md`, "Which tools the model
    // sees").
    let path = setup.home().join("config.json");
    let mut config: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    config["tools"] = json!({"read": {"mode": "off"}});
    write_json(&path, &config);

    client.send(&rewind("c_rw", &old, json!({})));
    let ack = until_ack(client, "the rewind acknowledgement", "c_rw");
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .expect("the rewind answers with a session id")
        .to_owned();
    until(client, "the new session's extensions_loaded", |line| {
        line["session_id"] == next && line["kind"] == "extensions_loaded"
    });
    hubbed.prompt("c_p", &next, "two");

    client.send(&command("c_tools", Some(&next), "tools", json!({})));
    let ack = until_ack(client, "the tools answer", "c_tools");
    let result = &ack.last().unwrap()["payload"]["result"];
    let names: Vec<&str> = result["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"read"), "{names:?}");
    assert!(result.get("built_in_off").is_none(), "{result}");

    hubbed.close("c_close", &next, None);
    hubbed.finish();
}

#[test]
fn a_rewinds_early_tools_list_and_closing_line_are_its_parents() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    let hubbed = Hubbed::new(&setup);
    let (old, _sub) = hubbed.start("c_start", "c_sub", "one");
    let client = hubbed.client();
    // A server that never answers holds the child before its loop, so the
    // `tools` answer is the early one. The child reads `read` as off, which
    // its parent did not.
    let path = setup.home().join("config.json");
    let mut config: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    config["tools"] = json!({"read": {"mode": "off"}});
    config["mcp"] = json!({"servers": {"stuck": {
        "command": "/bin/sh",
        "args": ["-c", "while read -r line; do :; done"],
    }}});
    write_json(&path, &config);

    client.send(&rewind("c_rw", &old, json!({})));
    let ack = until_ack(client, "the rewind acknowledgement", "c_rw");
    let next = ack.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .expect("the rewind answers with a session id")
        .to_owned();
    // The hub may have subscribed this connection already, which it answers
    // with a rejection: either answer leaves it subscribed.
    client.send(&subscribe_line("c_sub_next", &next));
    until(client, "the child's subscription", |line| {
        line["payload"].get("command_id").and_then(Value::as_str) == Some("c_sub_next")
    });
    client.send(&command("c_tools", Some(&next), "tools", json!({})));
    let ack = until_ack(client, "the early tools answer", "c_tools");
    let result = &ack.last().unwrap()["payload"]["result"];
    let names: Vec<&str> = result["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"read"), "{names:?}");
    assert!(result.get("built_in_off").is_none(), "{result}");

    hubbed.close("c_close", &next, None);
    hubbed.finish();
}
