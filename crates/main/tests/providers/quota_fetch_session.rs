//! A model call through a session held open through the hub starts the
//! Lua provider's quota fetch off the request path (`docs/tools.md`,
//! "Provider quota"): the fake provider server records a `/lua-quota`
//! request while the session stays open. `fiber ask` exits without
//! waiting for that fetch, so no `ask` test asserts it (see #2593).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;
use std::sync::{Arc, Mutex, mpsc};

use contract::clock::Clock;
use fakes::{ProviderServer, Response};
use serde_json::{Value, json};
use support::*;

const LONG_QUOTA_WINDOW: &str = "weekly quota window with a long name";

/// Installs the Lua extension `test-ext` with a `test` provider whose
/// models, credential and quota functions each make one real HTTP request.
/// Model URLs come from the test server, so no secret is configured
/// anywhere.
// debt: two copies of the test Lua provider installer and router (extension_diagnostics.rs), upgrade trigger: a third test file that needs them, which moves both into support/
fn install_test_provider(setup: &Setup, server_url: &str) {
    install_test_provider_with_name(setup, server_url, "w");
}

fn install_test_provider_with_name(setup: &Setup, server_url: &str, window_name: &str) {
    let reset_secs = SystemClock
        .wall()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3 * 3600
        + 600;
    install_test_provider_with_reset_and_name(
        setup,
        server_url,
        Some(reset_secs),
        window_name,
        None,
    );
}

fn install_test_provider_with_reset_and_name(
    setup: &Setup,
    server_url: &str,
    reset_secs: Option<u64>,
    window_name: &str,
    window_ms: Option<u64>,
) {
    let source = setup.root.path().join("luasrc");
    let reset = reset_secs.map_or_else(|| "nil".to_owned(), |secs| secs.to_string());
    let window_ms = window_ms.map_or_else(|| "nil".to_owned(), |ms| ms.to_string());
    write_json(
        &source.join("extension.json"),
        &json!({"name": "test-ext", "version": "0.1.0", "fiber": "0.1.0", "api": 1,
                "providers": {"test": [format!("{server_url}/v1")]}}),
    );
    fs::create_dir_all(source.join("providers")).unwrap();
    fs::write(
        source.join("providers/test.lua"),
        format!(
            "fiber.provider(\"test\", {{\n\
               models = {{ timeout = 60000, run = function()\n\
                 local r = host.http({{ url = \"{server_url}/lua-models\" }})\n\
                 return {{{{ id = \"m1\", protocol = \"openai-responses\", base_url = \"{server_url}/v1\", context_window = 100000 }}}}\n\
               end }},\n\
               credential = {{ timeout = 60000, run = function()\n\
                 local r = host.http({{ method = \"POST\", url = \"{server_url}/lua-token\" }})\n\
                 return {{ token = \"tok\", expires_at = 1893456000 }}\n\
               end }},\n\
               quota = {{ timeout = 60000, run = function(q)\n\
                 local r = host.http({{ url = \"{server_url}/lua-quota\" }}); if r.body == \"unreachable\" then error(\"quota fixture unavailable\") end; if r.body == \"credit\" then return {{ credit = {{ remaining = 12.4, limit = 20.0 }} }} end\n\
                 return {{ windows = {{ {{ name = \"{window_name}\", used_percent = tonumber(r.body) or 1, resets_at = {reset}, window_ms = {window_ms} }} }} }}\n\
               end }},\n\
               sign = {{ timeout = 60000, run = function(request) return {{}} end }},\n\
             }})\n"
        ),
    )
    .unwrap();
    let request = extensions::Request::Path(source);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.1.0",
        None,
    );
}

/// A server answering every Lua purpose plus native model calls, without
/// limit.
fn start_routed() -> ProviderServer {
    ProviderServer::start_responding(|request| match request.path.as_str() {
        "/lua-models" | "/lua-token" | "/lua-quota" => Response::status(200, "{}"),
        "/v1/responses" => hello(),
        _ => Response::status(500, "unrouted"),
    })
    .unwrap()
}

fn configure(setup: &Setup, model: &str) {
    // Debug, so the quota fetch's `http_request` line is written.
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": model, "diagnostics": {"level": "debug"}}),
    );
}

/// The test Lua provider with its quota fetch on its own server: the
/// turn's models, token and model calls flow, while the quota response
/// stays held until the test releases it. That parks Fiber itself between
/// the turn and the quota record.
fn install_split_provider(setup: &Setup, flow_url: &str, quota_url: &str) {
    let source = setup.root.path().join("luasrc");
    write_json(
        &source.join("extension.json"),
        &json!({"name": "test-ext", "version": "0.1.0", "fiber": "0.1.0", "api": 1,
                "providers": {"test": [format!("{flow_url}/v1")]}}),
    );
    fs::create_dir_all(source.join("providers")).unwrap();
    fs::write(
        source.join("providers/test.lua"),
        format!(
            "fiber.provider(\"test\", {{\n\
               models = {{ timeout = 60000, run = function()\n\
                 local r = host.http({{ url = \"{flow_url}/lua-models\" }})\n\
                 return {{{{ id = \"m1\", protocol = \"openai-responses\", base_url = \"{flow_url}/v1\", context_window = 100000 }}}}\n\
               end }},\n\
               credential = {{ timeout = 60000, run = function()\n\
                 local r = host.http({{ method = \"POST\", url = \"{flow_url}/lua-token\" }})\n\
                 return {{ token = \"tok\", expires_at = 1893456000 }}\n\
               end }},\n\
               quota = {{ timeout = 60000, run = function(q)\n\
                 local r = host.http({{ url = \"{quota_url}/lua-quota\" }})\n\
                 return {{ windows = {{ {{ name = \"w\", used_percent = tonumber(r.body) or 1, resets_at = 1893456000 }} }} }}\n\
               end }},\n\
               sign = {{ timeout = 60000, run = function(request) return {{}} end }},\n\
             }})\n"
        ),
    )
    .unwrap();
    let request = extensions::Request::Path(source);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.1.0",
        None,
    );
}

/// The held-open session's diagnostic file, parsed: a trailing fragment
/// without its newline is still being written, so it is dropped.
fn session_lines(setup: &Setup, id: &str) -> Vec<Value> {
    let path = setup.home().join("logs").join(format!("session-{id}.log"));
    let text = fs::read_to_string(&path).unwrap_or_default();
    complete_lines(&text)
}

#[test]
fn a_model_call_through_an_open_session_fetches_lua_quota() {
    let setup = Setup::new();
    let server = start_routed();
    let url = server.url();
    install_test_provider(&setup, &url);
    config::store_credential(
        &setup.home(),
        "test",
        "default",
        &config::Secret::new("k-test".into()),
    )
    .unwrap();
    configure(&setup, "test/m1");
    let hub = Arc::new(Mutex::new(None));
    let (client, _) = connect_detached_hub(&setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let requests_before = server.mark();
    let session = start_session(&client, &workspace, "hi");
    // The watch registers before the turn that starts the detached quota
    // fetch: the file wait covers the session creating its log, and the
    // reread after registration covers a record landing before the wait.
    let quota_watch = watch_log(
        &setup
            .home()
            .join("logs")
            .join(format!("session-{session}.log")),
        setup.deadline,
        "the quota http_request record in the session log",
    );
    subscribe(&client, &session);
    until(&client, "the first turn_completed", |line| {
        line["kind"] == "turn_completed"
    });
    // The quota fetch runs off the request path, so it can land after the
    // turn does: each wait below takes what remains of the test's one
    // deadline, and expiry fails naming the missing request.
    assert!(
        server
            .await_request(
                &requests_before,
                |request| request.method == "GET" && request.path == "/lua-quota",
                setup.deadline,
            )
            .is_some(),
        "waited until the deadline for the /lua-quota request after the turn"
    );
    // The fetch thread writes the record synchronously before it stores
    // the fetch, so the record's landing proves the fetch ended. The watch
    // registered before the turn that started the fetch.
    wait_for_watched_line(
        &quota_watch,
        setup.deadline,
        "the quota http_request record in the session log",
        |text| {
            complete_lines(text)
                .into_iter()
                .any(|line| line["code"] == "http_request" && line["data"]["purpose"] == "quota")
        },
    );
    let quota = session_lines(&setup, &session)
        .into_iter()
        .find(|line| line["code"] == "http_request" && line["data"]["purpose"] == "quota")
        .expect("the waited-for quota record is in the session log");
    assert_eq!(quota["message"], "An HTTP request ended.");
    assert_eq!(quota["data"]["provider"], "test");
    assert_eq!(quota["data"]["purpose"], "quota");
    assert_eq!(quota["data"]["attempt"], 1);
    assert_eq!(quota["data"]["status"], 200);
    drop(client);
    // SIGKILL the hub: the session keeps running on its own socket.
    let mut hub = hub.lock().unwrap().take().expect("the starter ran");
    hub.stop();
    let direct = Socket::connect(setup.deadline, &setup.session_socket(&session));
    close_session(&direct);
    drop(direct);
    guard.wait_gone();
}

#[test]
fn quota_record_wait_proves_the_parked_fetch_ended() {
    let flow = start_routed();
    let quota_server = ProviderServer::start([Response::status(200, "{}")]).unwrap();
    quota_server.hold();
    let setup = Setup::new();
    install_split_provider(&setup, &flow.url(), &quota_server.url());
    config::store_credential(
        &setup.home(),
        "test",
        "default",
        &config::Secret::new("k-test".into()),
    )
    .unwrap();
    configure(&setup, "test/m1");
    let hub = Arc::new(Mutex::new(None));
    let (client, _) = connect_detached_hub(&setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let session = start_session(&client, &workspace, "hi");
    let log_path = setup
        .home()
        .join("logs")
        .join(format!("session-{session}.log"));
    // The watch registers before the turn that starts the detached quota
    // fetch: the file wait covers the session creating its log, and the
    // reread after registration covers a record landing before the wait.
    let quota_watch = watch_log(
        &log_path,
        setup.deadline,
        "the quota http_request record in the session log",
    );
    subscribe(&client, &session);
    until(&client, "the first turn_completed", |line| {
        line["kind"] == "turn_completed"
    });
    // The fetch parked on its held response: its request reached the quota
    // server, so Fiber itself is paused between the turn and the record.
    assert!(
        quota_server.await_requests(1, setup.deadline),
        "the detached quota fetch parked on its held response"
    );
    // The old wait reads the log once right after the turn and asserts the
    // record is there: with the fetch parked, it is not.
    let old = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let text = fs::read_to_string(&log_path).unwrap_or_default();
        assert!(
            complete_lines(&text).into_iter().any(|line| {
                line["code"] == "http_request" && line["data"]["purpose"] == "quota"
            }),
            "the quota record is already there"
        );
    }));
    assert!(
        old.is_err(),
        "the old read-once must fail while the fetch is parked"
    );
    quota_server.release();
    // The release ends the parked fetch, and the fetch thread writes its
    // record synchronously before storing it: the wait proves it landed.
    wait_for_watched_line(
        &quota_watch,
        setup.deadline,
        "the quota http_request record in the session log",
        |text| {
            complete_lines(text)
                .into_iter()
                .any(|line| line["code"] == "http_request" && line["data"]["purpose"] == "quota")
        },
    );
    let quota = session_lines(&setup, &session)
        .into_iter()
        .find(|line| line["code"] == "http_request" && line["data"]["purpose"] == "quota")
        .expect("the waited-for quota record is in the session log");
    assert_eq!(quota["data"]["status"], 200);
    drop(client);
    // SIGKILL the hub: the session keeps running on its own socket.
    let mut hub = hub.lock().unwrap().take().expect("the starter ran");
    hub.stop();
    let direct = Socket::connect(setup.deadline, &setup.session_socket(&session));
    close_session(&direct);
    drop(direct);
    guard.wait_gone();
}

#[test]
fn a_hot_window_notices_rearms_and_notices_again_across_resumes() {
    let setup = Setup::new();
    let percent = Arc::new(Mutex::new("90".to_owned()));
    let response = percent.clone();
    let server = ProviderServer::start_responding(move |request| match request.path.as_str() {
        "/lua-quota" => Response::status(200, response.lock().unwrap().clone()),
        "/lua-models" | "/lua-token" => Response::status(200, "{}"),
        "/v1/responses" => hello(),
        _ => Response::status(500, "unrouted"),
    })
    .unwrap();
    install_test_provider(&setup, &server.url());
    // The quota loader enumerates configured credential labels, including
    // when the provider supplies its token through Lua.
    fs::create_dir_all(setup.home().join("credentials/test")).unwrap();
    fs::write(setup.home().join("credentials/test/work"), "test-key").unwrap();
    configure(&setup, "test/m1");
    let hub = Arc::new(Mutex::new(None));
    let (client, _) = connect_detached_hub(&setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let mut guard = Some(SessionGuard::arm(setup.deadline, &setup.home(), &workspace));
    let session = start_session(&client, &workspace, "hi");
    subscribe(&client, &session);
    until(&client, "the initial turn", |line| {
        line["kind"] == "turn_completed"
    });
    let mut expected_quota = Vec::new();
    let mut attempt = 0;
    for (index, used) in [90.0, 40.0, 90.0].into_iter().enumerate() {
        *percent.lock().unwrap() = used.to_string();
        if index != 0 {
            guard = Some(SessionGuard::arm(setup.deadline, &setup.home(), &workspace));
        }
        loop {
            assert!(
                !setup.deadline.left().is_zero(),
                "waited for quota window w at {used}"
            );
            attempt += 1;
            let id = format!("q_{attempt}");
            client.send(&json!({"id":id, "session_id":session, "command":"quota"}).to_string());
            let answer = recv_answer(&client, &id, "the quota answer");
            assert_eq!(answer["kind"], "command_accepted", "{answer}");
            if answer["payload"]["result"]["quota"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["provider"] == "test" && row["windows"][0]["percent_used"] == used)
            {
                break;
            }
            assert!(
                !setup.deadline.left().is_zero(),
                "quota window w never reached {used}: {answer}"
            );
        }
        let direct = Socket::connect(setup.deadline, &setup.session_socket(&session));
        direct.send(r#"{"id":"sub","command":"subscribe","args":{"level":"full"}}"#);
        assert_eq!(
            recv_answer(&direct, "sub", "the subscription")["kind"],
            "command_accepted"
        );
        let prompt_id = format!("next_{index}");
        direct.send(&json!({"id":prompt_id,"command":"prompt","args":{"content":[{"type":"text","text":"next"}]}}).to_string());
        // A full subscription replays the log. Wait for this prompt's own
        // start, not a completed turn from the replay.
        let starts = until(&direct, "this prompt's turn_started", |line| {
            line["kind"] == "turn_started" && line["payload"]["input"][0]["command_id"] == prompt_id
        });
        let mut lines = vec![starts.last().unwrap().clone()];
        let turn_id = lines[0]["turn_id"].clone();
        lines.extend(until(&direct, "this quota turn's completion", |line| {
            line["kind"] == "turn_completed" && line["turn_id"] == turn_id
        }));
        let started = &lines[0];
        let kind = if used == 40.0 {
            "quota_rearmed"
        } else {
            "quota_noticed"
        };
        let durable_kinds: Vec<_> = lines
            .iter()
            .filter(|line| line.get("seq").is_some())
            .map(|line| line["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            durable_kinds,
            [
                "turn_started",
                kind,
                "step_started",
                "assistant_message_started",
                "text_completed",
                "usage_recorded",
                "assistant_message_completed",
                "turn_completed"
            ]
        );
        let quota: Vec<_> = lines
            .iter()
            .filter(|line| line["kind"].as_str().unwrap().starts_with("quota_"))
            .collect();
        assert_eq!(quota.len(), 1, "phase {index}");
        assert_eq!(quota[0]["kind"], kind);
        assert_eq!(quota[0]["turn_id"], started["turn_id"]);
        let credential = quota[0]["payload"]["credential"].as_str().unwrap();
        assert_eq!(credential, "work");
        let mut payload = quota[0]["payload"].as_object().unwrap().clone();
        let resets = payload.remove("resets_at");
        assert_eq!(
            Value::Object(payload),
            json!({"provider":"test","credential":credential,"window":"w","percent_used":used,"notice_at":80.0})
        );
        if kind == "quota_noticed" {
            // The window carries the fake's future reset time through the
            // notice; the rearm carries none.
            let resets_ms = resets.unwrap().as_u64().unwrap();
            let now_secs = SystemClock
                .wall()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            assert!(
                resets_ms / 1000 > now_secs + 3 * 3600,
                "the reset is the fake's ~3h future time, not now: {resets_ms}"
            );
        } else {
            assert!(resets.is_none(), "a rearm carries no reset time");
        }
        let input = started["payload"]["input"].as_array().unwrap();
        assert_eq!(input.len(), if used == 40.0 { 1 } else { 2 });
        if used != 40.0 {
            // The window now carries the fake's reset time, so the notice
            // names it after the base text.
            let text = input.last().unwrap()["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned();
            assert!(
                text.starts_with(&format!(
                    "Fiber: test credential {credential} has used 90% of its w quota, which resets at "
                )) && text.ends_with('.'),
                "unexpected notice text: {text}"
            );
            assert_eq!(
                input.last().unwrap(),
                &json!({"type":"message","source":"fiber","content":[{"type":"text","text":text}]})
            );
        }
        expected_quota.push(kind);
        direct.send(r#"{"id":"close","command":"close"}"#);
        until_close(&direct);
        drop(direct);
        guard.take().unwrap().wait_gone();
        let durable: Vec<Value> = log::lines(&session_dir(&setup, &session))
            .unwrap()
            .map(|line| serde_json::to_value(line.unwrap()).unwrap())
            .collect();
        let actual: Vec<_> = durable
            .iter()
            .filter_map(|line| {
                line["kind"]
                    .as_str()
                    .filter(|kind| kind.starts_with("quota_"))
            })
            .collect();
        assert_eq!(actual, expected_quota);
    }
    drop(client);
    hub.lock().unwrap().take().unwrap().stop();
}

/// The conversation's person rows, ignoring the scroll-gutter marks: a
/// settled row can draw wrapped (`⋮ you … ⋮`, like journeys' wrapped
/// card rows) while still being the turn's `you` row (`docs/tui.md`,
/// "Turns").
fn you_rows(contents: &str) -> usize {
    contents
        .lines()
        .filter(|line| line.trim_start_matches([' ', '⋮']).starts_with("you "))
        .count()
}

/// Pins the grip strip already in `you_rows`. A whitespace trim leaves
/// a leading `⋮`, so that row would not count; `you_rows` counts it.
#[test]
fn you_rows_counts_the_prompt_row_that_wears_the_rail_grip() {
    let gripped = "   ⋮   you 23:16  ⋮";
    assert!(
        !gripped.trim_start().starts_with("you "),
        "whitespace trimming leaves the grip, so the row does not count"
    );
    assert_eq!(you_rows(gripped), 1);
    let plain = "  you 23:16";
    assert_eq!(you_rows(&format!("{plain}\n{gripped}\n")), 2);
}

#[test]
fn quota_notice_is_a_fiber_card_entry_in_pty() {
    let setup = Setup::new();
    let (quota_hit, quota_rx) = mpsc::channel();
    let server = ProviderServer::start_responding(move |request| match request.path.as_str() {
        "/lua-quota" => {
            let _sent = quota_hit.send(());
            Response::status(200, "90")
        }
        "/lua-models" | "/lua-token" => Response::status(200, "{}"),
        "/v1/responses" => hello(),
        _ => Response::status(500, "unrouted"),
    })
    .unwrap();
    install_test_provider_with_reset_and_name(&setup, &server.url(), None, "w", None);
    fs::create_dir_all(setup.home().join("credentials/test")).unwrap();
    fs::write(setup.home().join("credentials/test/work"), "test-key").unwrap();
    configure(&setup, "test/m1");
    let config_path = setup.home().join("config.json");
    let mut config: Value =
        serde_json::from_str(&fs::read_to_string(&config_path).unwrap()).unwrap();
    config["hub"] = json!({"idle_exit_ms": 200});
    fs::write(&config_path, serde_json::to_string_pretty(&config).unwrap()).unwrap();

    // Two extra rows for the branch's taller input box: the conversation
    // holds both turns' `you` rows only once the viewport covers the two
    // rows the box takes. The count below stays exactly two.
    let mut run = support::pty::Run::spawn(&setup, 160, 50, &[], &TRUECOLOUR);
    run.ready();
    let first_mark = run.write(b"first\r");
    run.wait_screen(first_mark, "the first answered turn", |grid| {
        grid.contents.contains("Hello.")
    });
    // The fake signals when the first turn's fetch reaches it, so the
    // waits below run after the fetch started: the signal fires when
    // the request arrives, before the response is built and before
    // `finish_quota` stores it.
    setup.deadline.recv_or_fail(
        &quota_rx,
        "the fake receiving the first turn's quota request",
    );
    // The completed card is recorded here. It proves the transcript
    // and the title, not that the TUI has left the turn.
    run.turn_finished(first_mark);
    // The view's `fetch: true` query either joins that flight or
    // starts its own, and answers only once a fetch ends
    // (`switch/quota.rs`, `answer_fetch` over `force_start_quota`
    // and `wait_quota`), so the drawn value proves `finish_quota`
    // stored it; the answer folds into the panel card too
    // (`tui/src/app/panel/quota.rs`, `panel_quota`). The view draws
    // the cached rows under `/quota · fetching` until that answer
    // lands (`tui/src/quota_view.rs`, `frame`), so the wait also
    // requires the fetching mark gone. `Quota` plus `10%` alone
    // could match the panel card before the view opens, so the wait
    // names the view's title and footer (`/quota` and `Esc close`):
    // only the open view's fetched value passes. Enter is taken by
    // the open `/` panel, which submits its focused row. For this
    // draft that row is `quota`, so `on_enter` still sees `/quota`
    // and returns the quota fetch. The command is a built-in: it
    // does not read `busy`, and it sends no prompt. A screen whose
    // panel says `turns 2` got that turn from `second`, below.
    let quota_mark = run.write(b"/quota\r");
    run.wait_screen(quota_mark, "the fetched quota value", |grid| {
        grid.contents.contains("Quota")
            && grid.contents.contains("/quota")
            && grid.contents.contains("Esc close")
            && grid.contents.contains("10%")
            && !grid.contents.contains("fetching")
    });
    let escape_mark = run.write(b"\x1b[27u");
    run.wait_screen(
        escape_mark,
        "the conversation after the quota view",
        |grid| grid.contents.contains("Hello."),
    );
    // `second` is not a built-in. While the turn is idle it is a
    // prompt, and that prompt is the second turn. Sent while `busy`
    // is still set it is a steer instead, and the panel stays on
    // turns 1.
    let second_mark = run.write(b"second\r");
    // The wait also requires the settled row count: the notice can
    // paint while the first turn's `you` row is still settling, and a
    // frame with one row would fail the count below on the first
    // attempt (`touched-retries` fails a pass on retry). Waiting for
    // both rows makes the returned frame satisfy the assert by
    // construction. The count ignores scroll gutters: macos draws the
    // first row wrapped (`⋮ you … ⋮`) while it is still the turn's row.
    run.wait_screen(
        second_mark,
        "the second turn's Fiber quota notice",
        |grid| {
            grid.contents.contains("Fiber")
                && grid.contents.contains("used 90%")
                && grid.contents.contains("second")
                && you_rows(&grid.contents) == 2
        },
    );
    // Only the person's prompt floats above its card: one `you` row per
    // turn (`docs/tui.md`, "Turns"). The count ignores scroll gutters,
    // like the wait above.
    quit(run);
}

/// The `/lua-quota` gate: armed once the drawn value below proves no
/// fetch is in flight, then holds the view's later fetch until release.
struct QuotaGate {
    armed: bool,
}

/// Quits the run's terminal and waits for it, as `panel_look.rs` does.
fn quit(run: support::pty::Run) {
    let mut run = run;
    run.write(b"\x03\x03\r");
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

/// Gives a quota-screen test a credential and a short-lived hub.
fn configure_quota_screen(setup: &Setup) {
    fs::create_dir_all(setup.home().join("credentials/test")).unwrap();
    fs::write(setup.home().join("credentials/test/work"), "test-key").unwrap();
    configure(setup, "test/m1");
    let config_path = setup.home().join("config.json");
    let mut config: Value =
        serde_json::from_str(&fs::read_to_string(&config_path).unwrap()).unwrap();
    config["hub"] = json!({"idle_exit_ms": 200});
    fs::write(&config_path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
}

/// `/quota` opens the quota view, marks the in-flight fetch, and shows
/// the fetched values: the view's fetch waits on a gate the test
/// releases, so the mark draws deterministically (`docs/tui.md`,
/// "Swapped views").
#[test]
fn slash_quota_opens_the_view_and_shows_the_fetched_values() {
    let setup = Setup::new();
    // Armed after the turn answers: quota hits before that (the session
    // start's fetch, the turn's own read) answer at once, while the
    // view's later fetch waits for the test's release, so the fetching
    // mark stays up until the test has seen it.
    let quota_gate = Arc::new(Mutex::new(QuotaGate { armed: false }));
    // The test owns the release sender: dropping it, even by a failure
    // before the release, unblocks the held fetch, so the server can
    // always shut down instead of hanging a responder.
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let release_at = setup.deadline;
    // The server signals each fetch it holds: the test releases only after
    // that signal, and `recv_or_fail` proves the view's request was held.
    let (held, held_rx) = mpsc::channel();
    let quota_response = Arc::new(Mutex::new("42".to_owned()));
    let server = ProviderServer::start_responding({
        let quota_gate = Arc::clone(&quota_gate);
        let quota_response = Arc::clone(&quota_response);
        let release_rx = Arc::clone(&release_rx);
        move |request| match request.path.as_str() {
            "/lua-models" | "/lua-token" => Response::status(200, "{}"),
            "/lua-quota" => {
                let guard = quota_gate.lock().unwrap();
                if guard.armed {
                    // The view's fetch: hold it until the release. The
                    // wait is bounded by the test's deadline, and the
                    // dropped sender releases it: on a release, a failure
                    // before it, or an expired deadline the fetch is
                    // answered, so the server always shuts down instead of
                    // hanging a responder.
                    let _sent = held.send(());
                    drop(guard);
                    let gate = release_rx.lock().unwrap();
                    let _released = release_at.recv(&gate).is_ok();
                }
                let body = quota_response.lock().unwrap().clone();
                Response::status(200, body)
            }
            "/v1/responses" => hello(),
            _ => Response::status(500, "unrouted"),
        }
    })
    .unwrap();
    // Bound after the server, so drops on every path run in reverse
    // declaration order: the sender drops before the server's bounded
    // shutdown joins the holder.
    let release = release_tx;
    let url = server.url();
    install_test_provider_with_name(&setup, &url, LONG_QUOTA_WINDOW);
    configure_quota_screen(&setup);
    let mut run = support::pty::Run::spawn(&setup, 160, 48, &[], &TRUECOLOUR);
    run.ready();
    // The box starts a session and the turn answers at once; the
    // session start's fetch takes longer and stays in flight.
    let turn_mark = run.write(b"hi\r");
    run.wait_screen(turn_mark, "the answered turn", |grid| {
        grid.contents.contains("Hello.")
    });
    // The view's `fetch: true` query joins the session start's flight
    // or starts its own, and answers only once a fetch ends
    // (`switch/quota.rs`, `answer_fetch` over `force_start_quota`
    // and `wait_quota`), so the drawn value proves `finish_quota`
    // stored it: the store clears the flight under the same lock
    // (`crates/extensions/src/lua_provider/quota.rs`,
    // `finish_quota`), so a drawn value means no flight is in flight.
    // The view draws the cached rows under `/quota · fetching` until
    // that answer lands (`tui/src/quota_view.rs`, `frame`), so the
    // wait also requires the fetching mark gone. The wait is the
    // drawn value itself (`docs/testing.md`, "Waits and timeouts"),
    // not the session-log `http_request` record, which the fetch
    // thread writes when the body ends, synchronously before quota
    // parsing and the store.
    // The turn must end before typing: sent earlier, `/quota`
    // would steer the turn instead of opening the view.
    run.turn_finished(turn_mark);
    let quota_mark = run.write(b"/quota\r");
    run.wait_screen(quota_mark, "the fetched quota value", |grid| {
        let Some((heading_x, heading_y)) = grid.text_at("test · work") else {
            return false;
        };
        let Some((window_x, window_y)) = grid.text_at(LONG_QUOTA_WINDOW) else {
            return false;
        };
        let Some((figure_x, figure_y)) = grid.text_at("58% left") else {
            return false;
        };
        let Some((credential_x, credential_y)) = grid.text_at("work") else {
            return false;
        };
        let Some((scroll_key_x, scroll_key_y)) = grid.text_at("↑↓") else {
            return false;
        };
        let Some((scroll_word_x, scroll_word_y)) = grid.text_at("scroll") else {
            return false;
        };
        let Some((esc_key_x, esc_key_y)) = grid.text_at("Esc") else {
            return false;
        };
        let Some((close_word_x, close_word_y)) = grid.text_at("close") else {
            return false;
        };
        let (cols, _) = grid.size();
        let bar = (0..cols).find_map(|x| {
            let cell = grid.cell(x, window_y);
            (cell.symbol == "▆").then_some(cell)
        });
        let heading = grid.cell(heading_x, heading_y);
        grid.size() == (160, 48)
            && grid.contents.contains("Quota")
            && grid.contents.contains("/quota")
            && grid.contents.contains("Esc close")
            && grid.contents.contains("↑↓")
            && grid.contents.contains("58% left")
            && grid.contents.contains("resets in 3h")
            && grid.contents.contains(LONG_QUOTA_WINDOW)
            && !grid.contents.contains("┃")
            && !grid.contents.contains("pace")
            && !grid.contents.contains("fetching")
            && heading.bold
            && bar.is_some_and(|cell| heading.fg == cell.fg)
            && grid.cell(credential_x, credential_y).dim
            && grid.cell(window_x, window_y).dim
            && grid.cell(figure_x, figure_y).bold
            && grid.cell(scroll_key_x, scroll_key_y).bold
            && grid.cell(scroll_word_x, scroll_word_y).dim
            && grid.cell(esc_key_x, esc_key_y).bold
            && grid.cell(close_word_x, close_word_y).dim
    });

    run.resize(40, 48);
    let narrow_value = run.wait_screen(quota_mark, "the long quota name at 40 columns", |grid| {
        let Some((_, heading_y)) = grid.text_at("test · work") else {
            return false;
        };
        let row_y = heading_y.saturating_add(1);
        let Some(row) = grid.rows.get(usize::from(row_y)) else {
            return false;
        };
        // The view draws in the conversation column beside the rail grip,
        // so at 40 columns its 39-cell frame drops the reset and then the
        // whole figure after cutting the name: figures stay whole or
        // absent, never partial, and the bar stays.
        let whole_or_absent = row.contains("58% left") || !row.contains("58%");
        grid.size() == (40, 48)
            && row.contains('…')
            && whole_or_absent
            && !row.contains("resets in")
            && row.chars().filter(|ch| *ch == '▆').count() == 24
    });
    // settled: this 40-column frame cuts the long name, drops the reset
    // and the whole figure, and keeps the bar.
    assert_eq!(narrow_value.size(), (40, 48));

    run.resize(160, 48);
    run.wait_screen(quota_mark, "the wide quota row after resize", |grid| {
        grid.size() == (160, 48)
            && grid.contents.contains(LONG_QUOTA_WINDOW)
            && grid.contents.contains("58% left")
            && !grid.contents.contains("fetching")
    });

    let escape_mark = run.write(b"\x1b[27u");
    run.wait_screen(
        escape_mark,
        "the conversation after the quota view",
        |grid| grid.contents.contains("Hello."),
    );
    // The drawn value means this session's loader checked every provider
    // as well (`docs/tools.md`, "Fetching": without `fetch` the command
    // answers empty until loading lists labels), and the fresh cache
    // starts no new flight on its own with no turn running, so arming
    // finds no flight in flight: only the view's fetch can arrive now.
    *quota_response.lock().unwrap() = "unreachable".to_owned();
    quota_gate.lock().unwrap().armed = true;
    let fetching_mark = run.write(b"/quota\r");
    run.wait_screen(fetching_mark, "the view's fetching mark", |grid| {
        grid.contents.contains("/quota · fetching") && grid.contents.contains("Esc close")
    });
    // The mark is up, but the fetch may not have reached the server yet:
    // wait for the server to hold it before releasing.
    setup
        .deadline
        .recv_or_fail(&held_rx, "the fake server holding the view's fetch");
    release.send(()).unwrap();
    let shown = run.wait_screen(
        fetching_mark,
        "the failed quota fetch with its last value",
        |grid| {
            let Some((error_x, error_y)) = grid.text_at("unreachable") else {
                return false;
            };
            let Some((reason_x, reason_y)) = grid.text_at("quota fixture unavailable") else {
                return false;
            };
            let Some(row) = grid.rows.get(usize::from(error_y)) else {
                return false;
            };
            let whole_or_absent = row.contains("58% left") || !row.contains("58%");
            grid.contents.contains("Quota")
                && grid.contents.contains("/quota")
                && grid.contents.contains("Esc close")
                && grid.contents.contains("unreachable")
                && grid.contents.contains("quota fixture unavailable")
                && !grid.contents.contains("fetching")
                && !grid.contents.contains("┃")
                && !grid.contents.contains("pace")
                && row.chars().filter(|ch| *ch == '▆').count() == 24
                && whole_or_absent
                && !grid.cell(error_x, error_y).bold
                && grid.cell(reason_x, reason_y).dim
        },
    );
    // settled: the wait checked the retained bar, whole-or-absent figure, error label and reason.
    assert!(
        shown.contents.contains("quota fixture unavailable"),
        "{}",
        shown.contents
    );

    run.resize(40, 48);
    let narrow = run.wait_screen(
        fetching_mark,
        "the quota row narrower than its figures",
        |grid| {
            let Some((_, heading_y)) = grid.text_at("test · work") else {
                return false;
            };
            let row_y = heading_y.saturating_add(1);
            let Some(row) = grid.rows.get(usize::from(row_y)) else {
                return false;
            };
            let whole_or_absent = row.contains("58% left") || !row.contains("58%");
            grid.size() == (40, 48)
                && row.contains('…')
                && whole_or_absent
                && !row.contains("resets in")
                && row.chars().filter(|ch| *ch == '▆').count() == 24
        },
    );
    // settled: this 40-column frame cuts the long name, drops reset first,
    // and keeps the percentage whole or absent beside the bar.
    assert_eq!(narrow.size(), (40, 48));

    // The gate held the view's fetch until release, then the failed refresh
    // retained the prior value and drew its safe reason.
    quit(run);
}

#[test]
fn quota_view_renders_pace_on_a_narrow_screen() {
    let setup = Setup::new();
    let quota_response = Arc::new(Mutex::new("25".to_owned()));
    let response = Arc::clone(&quota_response);
    let server = ProviderServer::start_responding(move |request| match request.path.as_str() {
        "/lua-models" | "/lua-token" => Response::status(200, "{}"),
        "/lua-quota" => Response::status(200, response.lock().unwrap().clone()),
        "/v1/responses" => hello(),
        _ => Response::status(500, "unrouted"),
    })
    .unwrap();
    let reset_secs = SystemClock
        .wall()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 2 * 3600;
    install_test_provider_with_reset_and_name(
        &setup,
        &server.url(),
        Some(reset_secs),
        "weekly",
        Some(4 * 60 * 60 * 1000),
    );
    configure_quota_screen(&setup);
    let mut run = support::pty::Run::spawn(&setup, 72, 48, &[], &TRUECOLOUR);
    run.ready();
    let turn_mark = run.write(b"hi\r");
    run.wait_screen(turn_mark, "the answered turn", |grid| {
        grid.contents.contains("Hello.")
    });
    run.turn_finished(turn_mark);
    let quota_mark = run.write(b"/quota\r");
    run.wait_screen(quota_mark, "narrow quota view under pace", |grid| {
        let Some((_, heading_y)) = grid.text_at("test · work") else {
            return false;
        };
        let Some((pace_x, pace_y)) = grid.text_at("under pace") else {
            return false;
        };
        let window_y = heading_y.saturating_add(1);
        let (cols, _) = grid.size();
        let bar_x = (0..cols).find(|x| grid.cell(*x, window_y).symbol == "▆");
        grid.size() == (72, 48)
            && pace_y == window_y.saturating_add(1)
            && bar_x.is_some_and(|x| pace_x == x + 3)
            && grid.contents.contains("Quota")
            && grid.contents.contains("Esc close")
            && grid.contents.contains("↑↓")
            && grid.contents.contains("under pace")
            && !grid.contents.contains("over pace")
            && !grid.contents.contains("out in")
    });

    let escape_mark = run.write(b"\x1b[27u");
    run.wait_screen(
        escape_mark,
        "the conversation after the quota view",
        |grid| grid.contents.contains("Hello."),
    );
    *quota_response.lock().unwrap() = "90".to_owned();
    let quota_mark = run.write(b"/quota\r");
    run.wait_screen(
        quota_mark,
        "narrow quota view over pace with an estimate",
        |grid| {
            let Some((_, heading_y)) = grid.text_at("test · work") else {
                return false;
            };
            let Some((pace_x, pace_y)) = grid.text_at("over pace") else {
                return false;
            };
            let Some((_, estimate_y)) = grid.text_at("out in") else {
                return false;
            };
            let window_y = heading_y.saturating_add(1);
            let (cols, _) = grid.size();
            let bar_x = (0..cols).find(|x| grid.cell(*x, window_y).symbol == "▆");
            grid.size() == (72, 48)
                && pace_y == window_y.saturating_add(1)
                && estimate_y == pace_y
                && bar_x.is_some_and(|x| pace_x == x + 3)
                && grid.contents.contains("Quota")
                && grid.contents.contains("Esc close")
                && grid.contents.contains("↑↓")
                && grid.contents.contains("over pace")
                && grid.contents.contains("out in")
                && !grid.contents.contains("under pace")
        },
    );
    quit(run);
}

#[test]
fn a_second_quota_open_fetches_after_the_older_answer() {
    let setup = Setup::new();
    let quota_gate = Arc::new(Mutex::new(QuotaGate { armed: false }));
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let release_at = setup.deadline;
    let (held, held_rx) = mpsc::channel();
    let quota_response = Arc::new(Mutex::new("25".to_owned()));
    let server = ProviderServer::start_responding({
        let quota_gate = Arc::clone(&quota_gate);
        let quota_response = Arc::clone(&quota_response);
        let release_rx = Arc::clone(&release_rx);
        move |request| match request.path.as_str() {
            "/lua-models" | "/lua-token" => Response::status(200, "{}"),
            "/lua-quota" => {
                // Capture the value before holding the reply. Changing the
                // fixture later cannot make this older request look fresh.
                let body = quota_response.lock().unwrap().clone();
                let guard = quota_gate.lock().unwrap();
                if guard.armed {
                    let _sent = held.send(body.clone());
                    drop(guard);
                    let gate = release_rx.lock().unwrap();
                    let _released = release_at.recv(&gate).is_ok();
                }
                Response::status(200, body)
            }
            "/v1/responses" => hello(),
            _ => Response::status(500, "unrouted"),
        }
    })
    .unwrap();
    // The test-owned sender drops before the server joins any held request.
    let release = release_tx;
    install_test_provider_with_reset_and_name(&setup, &server.url(), None, "weekly", None);
    configure_quota_screen(&setup);
    let mut run = support::pty::Run::spawn(&setup, 72, 48, &[], &TRUECOLOUR);
    run.ready();
    let turn_mark = run.write(b"hi\r");
    run.wait_screen(turn_mark, "the answered turn", |grid| {
        grid.contents.contains("Hello.")
    });
    let finished_mark = run.turn_finished(turn_mark);
    run.wait_screen(
        finished_mark,
        "the initial quota card at 75% left",
        |grid| grid.contents.contains("Q test 75%"),
    );

    // The first view fetch captures 50% used, then stays in flight while
    // the test leaves and reopens the view. Its answer is deliberately old.
    *quota_response.lock().unwrap() = "50".to_owned();
    quota_gate.lock().unwrap().armed = true;
    let quota_mark = run.write(b"/quota\r");
    run.wait_screen(quota_mark, "the first view fetch mark", |grid| {
        grid.contents.contains("/quota · fetching") && grid.contents.contains("Esc close")
    });
    assert_eq!(
        setup
            .deadline
            .recv_or_fail(&held_rx, "the first quota fetch held by the fake server"),
        "50"
    );
    let escape_mark = run.write(b"\x1b[27u");
    run.wait_screen(
        escape_mark,
        "the conversation after the first quota view",
        |grid| grid.contents.contains("Hello."),
    );

    *quota_response.lock().unwrap() = "90".to_owned();
    let quota_mark = run.write(b"/quota\r");
    run.wait_screen(
        quota_mark,
        "the reopened quota view while the old fetch is held",
        |grid| grid.contents.contains("/quota · fetching") && grid.contents.contains("Esc close"),
    );
    release.send(()).unwrap();

    // The old 50%-used answer must not clear the second open's fetching
    // state. This wait fails on the old code with 50% left and no marker.
    run.wait_screen(
        quota_mark,
        "the second open fetching after the older answer",
        |grid| grid.contents.contains("50% left") && grid.contents.contains("/quota · fetching"),
    );
    assert_eq!(
        setup.deadline.recv_or_fail(
            &held_rx,
            "the fresh quota fetch held after the older answer"
        ),
        "90"
    );
    release.send(()).unwrap();
    run.wait_screen(quota_mark, "the second open's fresh quota answer", |grid| {
        grid.contents.contains("10% left") && !grid.contents.contains("fetching")
    });

    run.write(b"\x1b[27u");
    quit(run);
}

#[test]
fn quota_view_shows_credit_amount_and_limit() {
    let setup = Setup::new();
    let server = ProviderServer::start_responding(|request| match request.path.as_str() {
        "/lua-models" | "/lua-token" => Response::status(200, "{}"),
        "/lua-quota" => Response::status(200, "credit"),
        "/v1/responses" => hello(),
        _ => Response::status(500, "unrouted"),
    })
    .unwrap();
    install_test_provider_with_reset_and_name(&setup, &server.url(), None, "credit", None);
    configure_quota_screen(&setup);
    let mut run = support::pty::Run::spawn(&setup, 160, 48, &[], &TRUECOLOUR);
    run.ready();
    let turn_mark = run.write(b"hi\r");
    run.wait_screen(turn_mark, "the answered turn", |grid| {
        grid.contents.contains("Hello.")
    });
    run.turn_finished(turn_mark);
    let quota_mark = run.write(b"/quota\r");
    let shown = run.wait_screen(quota_mark, "the fetched credit value", |grid| {
        let Some((amount_x, amount_y)) = grid.text_at("$12.40 left of $20.00") else {
            return false;
        };
        let Some((heading_x, heading_y)) = grid.text_at("test · work") else {
            return false;
        };
        let (cols, _) = grid.size();
        let bar = (0..cols).find_map(|x| {
            let cell = grid.cell(x, amount_y);
            (cell.symbol == "▆").then_some(cell)
        });
        grid.contents.contains("Esc close")
            && grid.contents.contains("↑↓")
            && grid.cell(amount_x, amount_y).bold
            && bar.is_some_and(|cell| cell.fg == grid.cell(heading_x, heading_y).fg)
    });
    // settled: the wait checked the credit amount, heading, footer and bar style in one frame.
    assert!(
        shown.contents.contains("$12.40 left of $20.00"),
        "{}",
        shown.contents
    );
    quit(run);
}

#[test]
fn quota_view_shows_an_unreachable_reason_without_a_last_value() {
    let setup = Setup::new();
    let server = ProviderServer::start_responding(|request| match request.path.as_str() {
        "/lua-models" | "/lua-token" => Response::status(200, "{}"),
        "/lua-quota" => Response::status(200, "unreachable"),
        "/v1/responses" => hello(),
        _ => Response::status(500, "unrouted"),
    })
    .unwrap();
    install_test_provider_with_reset_and_name(&setup, &server.url(), None, "weekly", None);
    configure_quota_screen(&setup);
    let mut run = support::pty::Run::spawn(&setup, 160, 48, &[], &TRUECOLOUR);
    run.ready();
    let turn_mark = run.write(b"hi\r");
    run.wait_screen(turn_mark, "the answered turn", |grid| {
        grid.contents.contains("Hello.")
    });
    run.turn_finished(turn_mark);
    let quota_mark = run.write(b"/quota\r");
    let shown = run.wait_screen(quota_mark, "an unreachable quota with its reason", |grid| {
        let Some((error_x, error_y)) = grid.text_at("unreachable") else {
            return false;
        };
        let Some((reason_x, reason_y)) = grid.text_at("quota fixture unavailable") else {
            return false;
        };
        let Some(row) = grid.rows.get(usize::from(error_y)) else {
            return false;
        };
        grid.contents.contains("test · work")
            && grid.contents.contains("Esc close")
            && grid.contents.contains("unreachable")
            && grid.contents.contains("quota fixture unavailable")
            && !row.contains("weekly")
            && !grid.cell(error_x, error_y).bold
            && grid.cell(reason_x, reason_y).dim
    });
    // settled: the wait checked the reason-only error row and both error styles in one frame.
    assert!(
        shown.contents.contains("quota fixture unavailable"),
        "{}",
        shown.contents
    );
    quit(run);
}
