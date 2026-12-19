//! The app tests' shared fixtures: the `hub_hello` line, the injected
//! clock's now, and a hub that rejects every command. Fixtures never
//! sleep, read the wall clock, or advance a clock; a test advances a
//! fake clock only after a signal that the code under test is waiting
//! on it.

use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Instant;

use contract::clock::Clock;
use contract::{HubEventKind, events::EventKind};
use serde_json::json;

use super::{App, Effect};
use crate::configure::ConfigureError;
use crate::configure_fake::Fake;
use crate::home::{Launch, LaunchLocation};
use crate::link::Line;
use crate::remote::{Remote, Router};
use fakes::Deadline;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

/// The session every app test attaches to.
pub(crate) const SESSION: &str = "s_aaaaaaaaaaaaaaaa";

/// A `hub_hello` this terminal reads.
pub(crate) fn hello() -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    })
}

/// The injected clock's now.
pub(crate) fn now() -> Instant {
    fakes::clock::FakeClock::new().now()
}

pub(crate) fn row_text(buf: &Buffer, y: u16) -> String {
    (buf.area.left()..buf.area.right())
        .map(|x| buf[(x, y)].symbol().to_owned())
        .collect()
}

pub(crate) fn rows(buf: &Buffer) -> Vec<String> {
    (buf.area.top()..buf.area.bottom())
        .map(|y| row_text(buf, y))
        .collect()
}

pub(crate) fn home_rows(app: &App) -> Vec<String> {
    app.home_screen()
        .map(|screen| {
            crate::home::home_test_rows(&screen)
                .into_iter()
                .map(|(_, line)| line)
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn session_rows(app: &App) -> Vec<String> {
    app.session_view_screen(80)
        .expect("the view is open")
        .rows
        .iter()
        .map(|row| row.iter().map(|(text, _, _)| text.as_str()).collect())
        .collect()
}

pub(crate) fn rendered_rows(app: &App) -> Vec<String> {
    let mut buf = Buffer::empty(Rect::new(0, 0, app.screen.width(), app.screen.height()));
    crate::view::render(app, buf.area, &mut buf, None);
    rows(&buf)
}

/// A canonical local launch at `/w` for tests.
pub(crate) fn launch() -> Launch {
    Launch {
        location: LaunchLocation::Local {
            workspace: PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        },
        hover: true,
        version: "0.0.1".to_owned(),
        model: Some("test/model".to_owned()),
        thinking: None,
        reviewer_enabled: true,
        logo_glyph: "⌇".to_owned(),
        keys: crate::KeysSetup::default(),
        rail_share: 15.0,
        panel_share: 21.0,
        panel_cards: Vec::new(),
        ..Default::default()
    }
}

/// The canonical launch at a listed remote hub.
pub(crate) fn launch_remote(hub: &str) -> Launch {
    let mut launch = launch();
    launch.location = LaunchLocation::Remote {
        hub: hub.to_owned(),
    };
    launch
}

/// Extracts raw command lines from send effects without choosing how callers
/// handle non-send effects or parse failures.
pub(crate) fn sent_lines(effect: Effect) -> Result<Vec<(Option<String>, String)>, Effect> {
    match effect {
        Effect::Send(lines) => Ok(lines.into_iter().map(|line| (None, line)).collect()),
        Effect::SendTracked(sents) => Ok(sents
            .into_iter()
            .map(|sent| (Some(sent.id.0), sent.line))
            .collect()),
        effect @ Effect::None
        | effect @ Effect::Quit
        | effect @ Effect::ExitTracked(_)
        | effect @ Effect::ListFiles
        | effect @ Effect::Search { .. }
        | effect @ Effect::Editor { .. }
        | effect @ Effect::Copy(_)
        | effect @ Effect::FindPause { .. }
        | effect @ Effect::OpenLink(_)
        | effect @ Effect::ReadImage(_)
        | effect @ Effect::Feedback { .. }
        | effect @ Effect::OpenFile(_) => Err(effect),
    }
}

/// A session envelope with the common test metadata.
pub(crate) fn envelope(
    session: &str,
    kind: &str,
    payload: serde_json::Value,
) -> contract::Envelope {
    envelope_with_metadata(
        EventKind::from_name(kind),
        contract::SessionId(session.to_owned()),
        0,
        None,
        None,
        None,
        payload.as_object().cloned().unwrap_or_default(),
    )
}

/// A session envelope with the supplied event metadata and payload.
pub(crate) fn envelope_with_metadata(
    kind: EventKind,
    session_id: contract::SessionId,
    ts: u64,
    turn_id: Option<contract::TurnId>,
    action_id: Option<contract::ActionId>,
    seq: Option<contract::Seq>,
    payload: serde_json::Map<String, serde_json::Value>,
) -> contract::Envelope {
    contract::Envelope {
        kind,
        session_id,
        ts,
        schema_version: contract::SCHEMA_VERSION,
        turn_id,
        action_id,
        seq,
        payload,
    }
}

/// An idle `session_status` for `session`.
pub(crate) fn status(session: &str) -> Line {
    Line::Session(status_with_state(session, "idle"))
}

/// A `session_status` envelope for `session` in `state`.
pub(crate) fn status_with_state(session: &str, state: &str) -> contract::Envelope {
    envelope(
        session,
        "session_status",
        json!({
            "name": "fix the parser", "workspace": "/w", "project": "-w",
            "state": state, "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2},
                "cost": 0.0, "subscription_cost": 0.0},
            "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
        }),
    )
}

/// An app on home at `w` by `h`, launched with `launch`: home first, then
/// the size, the order every home test already builds.
pub(crate) fn home_with(w: u16, h: u16, launch: Launch) -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home(launch);
    app.set_size(w, h);
    app
}

/// An app attached to `SESSION` at `width` by `height`: new, then the
/// size, then attach, the order every attach test already builds.
pub(crate) fn attached(width: u16, height: u16) -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_size(width, height);
    app.attach(contract::SessionId(SESSION.to_owned()));
    app
}

/// The sender session a named message comes from: not the attached one.
pub(crate) const SENDER: &str = "s_bbbbbbbbbbbbbbbb";

/// A `session_status` for [`SENDER`], titled `name`, naming it only when
/// `named`: a status from the hub's feed carries the sender's actual
/// name, its title only as a display fallback.
pub(crate) fn sender_status(name: &str, named: bool) -> Line {
    let mut payload = json!({
        "name": name,
        "workspace": "/w",
        "project": "-w",
        "state": "idle",
        "started": 0, "calls": 0, "since": 0,
        "spend": {"tokens": {"input": 1, "cache_read": 0,
            "cache_write": {}, "output": 2},
            "cost": 0.0, "subscription_cost": 0.0},
        "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
    });
    if named {
        payload["named"] = json!(true);
    }
    Line::Session(contract::Envelope {
        kind: EventKind::SessionStatus,
        session_id: contract::SessionId(SENDER.to_owned()),
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        turn_id: None,
        action_id: None,
        seq: None,
        payload: payload.as_object().cloned().unwrap_or_default(),
    })
}

/// A live `session_status` for `session`, streaming.
pub(crate) fn live(session: contract::SessionId) -> Line {
    Line::Session(contract::Envelope {
        kind: EventKind::SessionStatus,
        session_id: session,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        turn_id: None,
        action_id: None,
        seq: None,
        payload: serde_json::json!({
            "name": "fix the parser",
            "workspace": "/w",
            "project": "-w",
            "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2},
                "cost": 0.0, "subscription_cost": 0.0},
            "model": "test/model",
            "delegates": 0,
            "jobs": 0,
            "clients": 0,
            "state": "streaming",
        })
        .as_object()
        .cloned()
        .unwrap_or_default(),
    })
}

/// A remote hub whose `global_file` read is rejected: every
/// no-workspace configuration read through it fails. It records every
/// line the terminal sends and answers each at once with a rejection,
/// so an unexpected call fails the test's assertion instead of hanging
/// on a wait.
pub(crate) struct FailingHub {
    router: Arc<Router>,
    pub(crate) lines: mpsc::Receiver<serde_json::Value>,
    pub(crate) remote: Arc<Remote>,
}

impl FailingHub {
    pub(crate) fn new() -> Self {
        let router = Router::new();
        let (client, hub) = UnixStream::pair().unwrap();
        router.attach(client);
        let (tx, lines) = mpsc::channel();
        let router_ref = Arc::downgrade(&router);
        thread::spawn(move || {
            for line in BufReader::new(hub).lines() {
                let Ok(line) = line else {
                    break;
                };
                let line: serde_json::Value = serde_json::from_str(&line).unwrap();
                if tx.send(line.clone()).is_err() {
                    break;
                }
                let response: contract::HubLine = serde_json::from_value(json!({
                    "kind": "command_rejected",
                    "ts": 1,
                    "schema_version": 1,
                    "payload": {
                        "command_id": line["id"],
                        "code": "stale_request",
                        "message": "hub message"
                    }
                }))
                .unwrap();
                let Some(router) = router_ref.upgrade() else {
                    break;
                };
                // Answer now so a regression fails an assertion instead of hanging.
                let _ = router.route(&Line::Hub(response));
            }
        });
        let remote = Arc::new(Remote::new(
            Arc::new(Fake::new(vec![])),
            PathBuf::from("/client"),
            Arc::clone(&router),
        ));
        Self {
            router,
            lines,
            remote,
        }
    }

    /// Rejects the next `global_file` ask and returns its failure.
    pub(crate) fn reject_global_file(&self) -> ConfigureError {
        let deadline = Deadline::start();
        let remote = Arc::clone(&self.remote);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            tx.send(remote.global_parent()).unwrap_or(());
        });
        let line = deadline.recv_or_fail(&self.lines, "global file ask");
        assert_eq!(line["command"], "configure");
        assert_eq!(line["args"], json!({"operation": "global_file"}));
        deadline
            .recv_or_fail(&rx, "global parent answer")
            .unwrap_err()
    }
}

impl Drop for FailingHub {
    fn drop(&mut self) {
        self.router.detach();
    }
}

/// One session envelope, in `turn` when one is given.
fn session_envelope(
    session: &str,
    kind: &str,
    turn: Option<&str>,
    payload: serde_json::Value,
    action: Option<&str>,
) -> Line {
    Line::Session(contract::Envelope {
        kind: EventKind::from_name(kind),
        session_id: contract::SessionId(session.to_owned()),
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        turn_id: turn.map(|id| contract::TurnId(id.to_owned())),
        action_id: action.map(|id| contract::ActionId(id.to_owned())),
        seq: None,
        payload: payload.as_object().cloned().unwrap_or_default(),
    })
}

/// One session envelope.
pub(crate) fn session_line(
    session: &str,
    kind: &str,
    payload: serde_json::Value,
    action: Option<&str>,
) -> Line {
    session_envelope(session, kind, None, payload, action)
}

/// One session envelope in `turn`, such as a usage or turn-started line.
pub(crate) fn session_line_in_turn(
    session: &str,
    kind: &str,
    turn: &str,
    payload: serde_json::Value,
    action: Option<&str>,
) -> Line {
    session_envelope(session, kind, Some(turn), payload, action)
}

/// Seeds the attached screen's pages with `seed` after the launch
/// clear, so an ended install has a kept screen to preserve: the
/// event-loop open tests call it through the post-`Connected` hook,
/// since no in-test-file hook reaches the screen state (the screen is
/// private, its accessors are `pub(super)`, `load_inner` misses the
/// cleared index, and `on_line` gates the opening session's lines
/// away).
pub(crate) fn seed_after_launch(app: &mut App, seed: &[contract::Envelope]) {
    for envelope in seed {
        app.attached_screen_mut().pages_mut().apply(envelope);
    }
    app.attached_screen_mut().follow();
}

/// Feeds `count` completed one-line driver turns into `app`, oldest
/// first, with sequence numbers from `seq`, so the conversation grows
/// taller than the window and scrolls. A wheel test scrolls up from the
/// followed bottom first, making a wheel that reaches the conversation
/// move its top.
pub(crate) fn long_turns(app: &mut App, seq: &mut u64, count: u64) {
    for at in 0..count {
        let message = format!("a_m{at}");
        let mut push = |kind: &str, action: Option<&str>, payload: serde_json::Value| {
            app.on_line(Line::Session(contract::Envelope {
                kind: EventKind::from_name(kind),
                session_id: contract::SessionId(SESSION.to_owned()),
                ts: *seq,
                schema_version: contract::SCHEMA_VERSION,
                turn_id: None,
                action_id: action.map(|id| contract::ActionId(id.to_owned())),
                seq: Some(contract::Seq(*seq)),
                payload: payload.as_object().cloned().unwrap_or_default(),
            }));
            *seq += 1;
        };
        push(
            "turn_started",
            None,
            json!({"input": [{"type": "message", "source": "driver",
                "content": [{"type": "text", "text": "prompt"}]}]}),
        );
        push("step_started", None, json!({}));
        push("assistant_message_started", Some(&message), json!({}));
        push(
            "text_completed",
            Some(&message),
            json!({"text": "a one-line reply"}),
        );
        push(
            "assistant_message_completed",
            Some(&message),
            json!({"outcome": "completed"}),
        );
        push("turn_completed", None, json!({"outcome": "completed"}));
    }
}

/// Every line an effect sends, parsed.
pub(crate) fn sent(effect: Effect) -> Vec<serde_json::Value> {
    match effect {
        Effect::Send(lines) => lines
            .iter()
            .map(|line| serde_json::from_str(line).unwrap_or_default())
            .collect(),
        Effect::SendTracked(sents) => sents
            .iter()
            .map(|sent| serde_json::from_str(&sent.line).unwrap_or_default())
            .collect(),
        Effect::None
        | Effect::ExitTracked(_)
        | Effect::Copy(_)
        | Effect::OpenLink(_)
        | Effect::OpenFile(_)
        | Effect::Quit
        | Effect::ListFiles
        | Effect::ReadImage(_)
        | Effect::Feedback { .. }
        | Effect::FindPause { .. }
        | Effect::Search { .. }
        | Effect::Editor { .. } => Vec::new(),
    }
}
