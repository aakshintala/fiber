use super::*;
use contract::ErrorCode;
use fakes::Deadline;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

struct Show(Sender<(String, String)>);
impl LoginShow for Show {
    fn open(&self, _: &str) {
        panic!("remote login must never open a browser");
    }
    fn show(&self, url: &str, code: &str) {
        self.0.send((url.into(), code.into())).unwrap();
    }
}
struct Hub {
    router: Arc<Router>,
    lines: Receiver<Value>,
}
impl Hub {
    fn new() -> Self {
        let router = Router::new();
        let lines = Self::attach(&router);
        Self { router, lines }
    }
    fn attach(router: &Router) -> Receiver<Value> {
        let (client, hub) = UnixStream::pair().unwrap();
        router.attach(client);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(hub).lines() {
                let Ok(line) = line else {
                    break;
                };
                if tx.send(serde_json::from_str(&line).unwrap()).is_err() {
                    break;
                }
            }
        });
        rx
    }
    fn reply(&self, line: &Value, result: Value) {
        self.route(line, "command_accepted", json!({"result":result}));
    }
    fn route(&self, line: &Value, kind: &str, mut payload: Value) {
        payload["command_id"] = line["id"].clone();
        let answer = serde_json::from_value(
            json!({"kind":kind,"ts":1,"schema_version":1,"payload":payload}),
        )
        .unwrap();
        assert!(self.router.route(&crate::link::Line::Hub(answer)));
    }
    fn login(&self) -> (Arc<RemoteLogin>, Receiver<(String, String)>) {
        let (tx, rx) = mpsc::channel();
        (
            Arc::new(RemoteLogin::new(
                Arc::clone(&self.router),
                "acme".into(),
                Arc::new(Show(tx)),
            )),
            rx,
        )
    }
    fn barrier(&self, deadline: &Deadline) {
        let router = Arc::clone(&self.router);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            tx.send(router.ask(HubCommand::Status(NoArgs {}), crate::remote::Caller::Loop))
                .unwrap();
        });
        let sentinel = self.line(deadline, "status");
        self.reply(&sentinel, json!(null));
        assert!(
            Deadline::start()
                .recv_or_fail(&rx, "sentinel answer")
                .is_ok()
        );
    }
    fn line(&self, deadline: &Deadline, command: &str) -> Value {
        let line = deadline.recv_or_fail(&self.lines, command);
        assert_eq!(line["command"], command);
        line
    }
}
impl Drop for Hub {
    fn drop(&mut self) {
        self.router.detach();
    }
}
fn run(login: &Arc<RemoteLogin>) -> Receiver<Result<Stored, ConfigureError>> {
    let login = Arc::clone(login);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        tx.send(login.run()).unwrap();
    });
    rx
}
fn cancel(login: &Arc<RemoteLogin>) -> Receiver<()> {
    let login = Arc::clone(login);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        login.cancel();
        tx.send(()).unwrap();
    });
    rx
}
fn hold(pause: &Mutex<Option<Pause>>) -> (Receiver<()>, Sender<()>) {
    let (tx, rx) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    *support::lock(pause) = Some((tx, resume));
    (rx, release)
}
fn waiting(router: &Router, deadline: &Deadline) {
    while router.link_waiters() != 1 {
        assert!(
            !deadline.left().is_zero(),
            "login did not park waiting for link"
        );
        thread::yield_now();
    }
}
fn released(login: &Arc<RemoteLogin>, deadline: &Deadline) {
    while !login.l1_free() {
        assert!(!deadline.left().is_zero(), "cancel did not release L1");
        thread::yield_now();
    }
}
fn no_answer<T>(rx: &Receiver<T>) {
    assert!(matches!(
        Deadline::after(Duration::from_millis(100)).recv(rx),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
}

#[test]
fn silent_cancel_returns_after_ten_seconds_and_discards_late_answer() {
    let clock = fakes::clock::FakeClock::new();
    let router = Router::with_clock(clock.clone());
    let hub = Hub {
        lines: Hub::attach(&router),
        router,
    };
    let (login, _shown) = hub.login();
    let result = run(&login);
    hub.line(&Deadline::start(), "device_login");
    let cancelled = cancel(&login);
    let command = hub.line(&Deadline::start(), "device_login_cancel");
    let until = clock.origin().checked_add(Duration::from_secs(10)).unwrap();
    clock.advance_when_parked(
        Some(until),
        None,
        Duration::from_secs(10),
        &Deadline::start(),
    );
    Deadline::start().recv_or_fail(&cancelled, "cancel returns after ten seconds");
    let answer = serde_json::from_value(json!({"kind":"command_accepted","ts":1,"schema_version":1,"payload":{"command_id":command["id"],"result":null}})).unwrap();
    assert!(!hub.router.route(&crate::link::Line::Hub(answer)));
    assert_eq!(
        Deadline::start()
            .recv_or_fail(&result, "login sees lost connection")
            .unwrap_err()
            .message,
        "connection lost"
    );
}

#[test]
fn escape_from_login_view_unblocks_after_silent_cancel() {
    use crate::app::{App, Effect};
    use crate::configure::{LoginKind, LoginTarget};
    use crate::keys::Key;
    use crate::login_worker::LoginWorker;

    let clock = fakes::clock::FakeClock::new();
    let router = Router::with_clock(clock.clone());
    let (client, socket) = UnixStream::pair().unwrap();
    let (reader, stop) = support::stoppable::reader(client.try_clone().unwrap()).unwrap();
    let clock_for_retry: Arc<dyn support::clock::Clock> = clock.clone();
    let retry = crate::retry::Retry::new(&clock_for_retry);
    assert!(retry.track(&client, stop).unwrap());
    router.set_retry(retry);
    router.attach(client);
    let (feed_tx, feed_rx) = mpsc::channel();
    let feed = crate::link::Feed::from(feed_tx).routed(Arc::clone(&router));
    thread::spawn(move || crate::link::read_lines(reader, &feed));
    let (lines_tx, lines) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(socket).lines().map_while(Result::ok) {
            if lines_tx.send(serde_json::from_str(&line).unwrap()).is_err() {
                break;
            }
        }
    });
    let hub = Hub { lines, router };
    let (login, _shown) = hub.login();
    let result = run(&login);
    hub.line(&Deadline::start(), "device_login");
    let now = clock.origin();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let fake = Arc::new(crate::configure_fake::Fake::new(vec![]));
        *support::lock(&fake.targets) = Ok(vec![LoginTarget {
            name: "acme".into(),
            kind: LoginKind::Browser,
            label: None,
        }]);
        let mut app = crate::app::testkit::home_with(80, 24, crate::app::testkit::launch());
        app.set_configure(fake);
        app.on_line(crate::link::Line::Hub(contract::HubLine {
            kind: contract::HubEventKind::HubHello,
            ts: 0,
            schema_version: contract::SCHEMA_VERSION,
            payload: serde_json::Map::new(),
        }));
        app.open_login_on("acme");
        assert!(app.config_view_open());
        assert_eq!(app.on_key(Key::Enter, now), Effect::None);
        let start = app.take_login_start().expect("login start");
        app.login_started(LoginWorker::new(start.ticket, login));
        assert_eq!(app.on_key(Key::Esc, now), Effect::None);
        tx.send(app).unwrap();
    });
    let cancel = hub.line(&Deadline::start(), "device_login_cancel");
    let until = clock.origin().checked_add(Duration::from_secs(10)).unwrap();
    clock.advance_when_parked(
        Some(until),
        None,
        Duration::from_secs(10),
        &Deadline::start(),
    );
    let mut app: App = Deadline::start().recv_or_fail(&rx, "app after cancel");
    assert!(matches!(
        Deadline::start().recv_or_fail(&feed_rx, "connection loss delivered to loop"),
        crate::Input::Disconnected
    ));
    app.disconnected();
    assert!(app.notices().iter().any(|line| matches!(line,
        crate::app::NoticeLine::Notice { text, .. } if text.contains("Connection lost")
    )));
    assert!(app.config_view_open());
    assert_eq!(app.on_key(Key::Esc, now), Effect::None);
    assert!(!app.config_view_open());
    assert_eq!(
        Deadline::start()
            .recv_or_fail(&result, "login lost")
            .unwrap_err()
            .message,
        "connection lost"
    );
    let answer = serde_json::from_value(json!({"kind":"command_accepted","ts":1,"schema_version":1,"payload":{"command_id":cancel["id"],"result":null}})).unwrap();
    assert!(!hub.router.route(&crate::link::Line::Hub(answer)));
}

#[test]
fn malformed_device_answers_fail_without_sending_a_later_command() {
    for answer in [
        json!({"code":"code"}),
        json!({"url":"url"}),
        json!({"url":7,"code":"code"}),
        json!({"url":"url","code":7}),
    ] {
        let hub = Hub::new();
        let (login, _shown) = hub.login();
        let result = run(&login);
        let start = hub.line(&Deadline::start(), "device_login");
        hub.reply(&start, answer);
        let error = Deadline::start()
            .recv_or_fail(&result, "malformed start")
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::IoFailed);
        assert!(error.message.contains("device_login"));
        assert!(hub.lines.try_recv().is_err());
    }
    let hub = Hub::new();
    let (login, shown) = hub.login();
    let result = run(&login);
    let start = hub.line(&Deadline::start(), "device_login");
    hub.reply(&start, json!({"url":"url","code":"code"}));
    let after_start = Deadline::start();
    after_start.recv_or_fail(&shown, "code");
    let finish = hub.line(&after_start, "device_login_result");
    hub.reply(&finish, json!({"path":7}));
    assert!(
        Deadline::start()
            .recv_or_fail(&result, "malformed stored path")
            .unwrap_err()
            .message
            .contains("device_login_result")
    );
}

#[test]
fn login_shows_device_code_and_stores_the_hubs_path() {
    let hub = Hub::new();
    let (login, shown) = hub.login();
    let result = run(&login);
    let start = hub.line(&Deadline::start(), "device_login");
    assert_eq!(start["args"], json!({"name":"acme"}));
    hub.reply(
        &start,
        json!({"url":"https://example.test/device","code":"ABCD"}),
    );
    let after_start = Deadline::start();
    assert_eq!(
        after_start.recv_or_fail(&shown, "device code"),
        ("https://example.test/device".into(), "ABCD".into())
    );
    let finish = hub.line(&after_start, "device_login_result");
    assert_eq!(finish["args"], json!({}));
    hub.reply(&finish, json!({"path":"credentials/acme/default"}));
    assert_eq!(
        Deadline::start()
            .recv_or_fail(&result, "stored login")
            .unwrap(),
        Stored {
            path: "credentials/acme/default".into(),
            replaced: false
        }
    );
}

#[test]
fn rejected_start_and_cancel_before_run_write_no_result() {
    let hub = Hub::new();
    let (login, _) = hub.login();
    Deadline::start().recv_or_fail(&cancel(&login), "early cancel");
    assert_eq!(
        Deadline::start()
            .recv_or_fail(&run(&login), "cancelled run")
            .unwrap_err()
            .code,
        ErrorCode::Cancelled
    );
    assert!(hub.lines.try_recv().is_err());
    let (login, _) = hub.login();
    let result = run(&login);
    let start = hub.line(&Deadline::start(), "device_login");
    hub.route(
        &start,
        "command_rejected",
        json!({"code":"authentication_failed","message":"refused"}),
    );
    assert_eq!(
        Deadline::start()
            .recv_or_fail(&result, "refused login")
            .unwrap_err(),
        ConfigureError {
            code: ErrorCode::AuthenticationFailed,
            message: "refused".into()
        }
    );
    assert!(hub.lines.try_recv().is_err());
}

#[test]
fn cancellation_waits_for_its_answer_without_holding_login_state() {
    let hub = Hub::new();
    let (login, shown) = hub.login();
    let result = run(&login);
    let start = hub.line(&Deadline::start(), "device_login");
    hub.reply(&start, json!({"url":"url","code":"code"}));
    let after_start = Deadline::start();
    after_start.recv_or_fail(&shown, "shown");
    let finish = hub.line(&after_start, "device_login_result");
    let cancelled = cancel(&login);
    let command = hub.line(&Deadline::start(), "device_login_cancel");
    released(&login, &Deadline::start());
    no_answer(&cancelled);
    hub.route(
        &finish,
        "command_rejected",
        json!({"code":"cancelled","message":"cancelled"}),
    );
    hub.reply(&command, json!(null));
    let after_cancel_reply = Deadline::start();
    after_cancel_reply.recv_or_fail(&cancelled, "cancel answer");
    assert_eq!(
        after_cancel_reply
            .recv_or_fail(&result, "cancelled result")
            .unwrap_err()
            .code,
        ErrorCode::Cancelled
    );
}

#[test]
fn detached_start_retries_outside_l1_and_can_be_cancelled_there() {
    for cancelled in [false, true] {
        let mut hub = Hub::new();
        let (login, shown) = hub.login();
        let (paused, release) = hold(&login.pause_before_start);
        let result = run(&login);
        Deadline::start().recv_or_fail(&paused, "start under L1");
        hub.router.detach();
        release.send(()).unwrap();
        waiting(&hub.router, &Deadline::start());
        assert!(login.l1_free());
        assert!(hub.lines.try_recv().is_err());
        if cancelled {
            Deadline::start().recv_or_fail(&cancel(&login), "cancel detached start");
            assert_eq!(
                Deadline::start()
                    .recv_or_fail(&result, "cancelled link wait")
                    .unwrap_err()
                    .code,
                ErrorCode::Cancelled
            );
            let (tx, rx) = mpsc::channel();
            let router = Arc::clone(&hub.router);
            thread::spawn(move || {
                let lines = Hub::attach(&router);
                tx.send(lines).unwrap();
            });
            let _lines = Deadline::start().recv_or_fail(&rx, "attach after cancellation");
        } else {
            hub.lines = Hub::attach(&hub.router);
            let start = hub.line(&Deadline::start(), "device_login");
            hub.reply(&start, json!({"url":"url","code":"code"}));
            let after_start = Deadline::start();
            assert_eq!(
                after_start.recv_or_fail(&shown, "retry device code"),
                ("url".into(), "code".into())
            );
            let finish = hub.line(&after_start, "device_login_result");
            hub.reply(&finish, json!({"path":"stored"}));
            assert_eq!(
                Deadline::start()
                    .recv_or_fail(&result, "retry stored")
                    .unwrap()
                    .path,
                "stored"
            );
        }
    }
}

#[test]
fn cancel_serializes_with_start_and_result_writes() {
    for at_result in [false, true] {
        let hub = Hub::new();
        let (login, shown) = hub.login();
        let pause = if at_result {
            &login.pause_before_result_send
        } else {
            &login.pause_before_start
        };
        let (paused, release) = hold(pause);
        let result = run(&login);
        if at_result {
            let start = hub.line(&Deadline::start(), "device_login");
            hub.reply(&start, json!({"url":"url","code":"code"}));
            let after_start = Deadline::start();
            after_start.recv_or_fail(&shown, "shown before result pause");
            after_start.recv_or_fail(&paused, "write under L1");
        } else {
            Deadline::start().recv_or_fail(&paused, "write under L1");
        }
        let cancelled = cancel(&login);
        no_answer(&cancelled);
        release.send(()).unwrap();
        let first = hub.line(
            &Deadline::start(),
            if at_result {
                "device_login_result"
            } else {
                "device_login"
            },
        );
        let command = hub.line(&Deadline::start(), "device_login_cancel");
        released(&login, &Deadline::start());
        hub.route(
            &first,
            "command_rejected",
            json!({"code":"cancelled","message":"cancelled"}),
        );
        hub.reply(&command, json!(null));
        let after_cancel_reply = Deadline::start();
        after_cancel_reply.recv_or_fail(&cancelled, "serialized cancel");
        assert_eq!(
            after_cancel_reply
                .recv_or_fail(&result, "serialized run")
                .unwrap_err()
                .code,
            ErrorCode::Cancelled
        );
    }
}

#[test]
fn cancelling_a_before_b_starts_prevents_as_result_from_reaching_b() {
    let hub = Hub::new();
    let (a, shown) = hub.login();
    let (paused, release) = hold(&a.pause_before_result);
    let a_result = run(&a);
    let start = hub.line(&Deadline::start(), "device_login");
    hub.reply(&start, json!({"url":"a","code":"A"}));
    let after_start = Deadline::start();
    after_start.recv_or_fail(&shown, "A code");
    after_start.recv_or_fail(&paused, "A before result");
    let cancelled = cancel(&a);
    let command = hub.line(&Deadline::start(), "device_login_cancel");
    hub.reply(&command, json!(null));
    let after_cancel_reply = Deadline::start();
    after_cancel_reply.recv_or_fail(&cancelled, "A cancelled");
    let (b, shown) = hub.login();
    let b_result = run(&b);
    let start = hub.line(&Deadline::start(), "device_login");
    hub.reply(&start, json!({"url":"b","code":"B"}));
    Deadline::start().recv_or_fail(&shown, "B code");
    release.send(()).unwrap();
    assert_eq!(
        Deadline::start()
            .recv_or_fail(&a_result, "A cannot send result")
            .unwrap_err()
            .code,
        ErrorCode::Cancelled
    );
    let finish = hub.line(&Deadline::start(), "device_login_result");
    hub.reply(&finish, json!({"path":"B stored"}));
    assert_eq!(
        Deadline::start()
            .recv_or_fail(&b_result, "B stored")
            .unwrap()
            .path,
        "B stored"
    );
    hub.barrier(&Deadline::start());
}

#[test]
fn reconnect_before_result_never_writes_to_the_new_connection() {
    let mut hub = Hub::new();
    let (login, shown) = hub.login();
    let (paused, release) = hold(&login.pause_before_result);
    let result = run(&login);
    let start = hub.line(&Deadline::start(), "device_login");
    hub.reply(&start, json!({"url":"url","code":"code"}));
    let after_start = Deadline::start();
    after_start.recv_or_fail(&shown, "shown");
    after_start.recv_or_fail(&paused, "before reconnect");
    hub.router.detach();
    hub.lines = Hub::attach(&hub.router);
    release.send(()).unwrap();
    assert_eq!(
        Deadline::start()
            .recv_or_fail(&result, "connection changed")
            .unwrap_err()
            .message,
        "connection changed"
    );
    assert_eq!(hub.router.registered(), 0);
    hub.barrier(&Deadline::start());
    Deadline::start().recv_or_fail(&cancel(&login), "cancel older epoch");
    hub.barrier(&Deadline::start());
}

#[test]
fn lost_start_and_lost_result_end_run_and_cancel_without_retry() {
    for during_result in [false, true] {
        let hub = Hub::new();
        let (login, shown) = hub.login();
        let result = run(&login);
        let start = hub.line(&Deadline::start(), "device_login");
        if during_result {
            hub.reply(&start, json!({"url":"url","code":"code"}));
            let after_start = Deadline::start();
            after_start.recv_or_fail(&shown, "shown");
            hub.line(&after_start, "device_login_result");
            let cancelled = cancel(&login);
            hub.line(&Deadline::start(), "device_login_cancel");
            hub.router.detach();
            Deadline::start().recv_or_fail(&cancelled, "lost cancel");
        } else {
            hub.router.detach();
        }
        assert_eq!(
            Deadline::start()
                .recv_or_fail(&result, "lost login")
                .unwrap_err()
                .message,
            "connection lost"
        );
        Deadline::start().recv_or_fail(&cancel(&login), "detached cancel");
        let reconnected = Hub {
            router: Arc::clone(&hub.router),
            lines: Hub::attach(&hub.router),
        };
        Deadline::start().recv_or_fail(&cancel(&login), "reattached cancelled login");
        reconnected.barrier(&Deadline::start());
    }
}
