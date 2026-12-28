use crate::MUST_SUCCEED_WITHIN;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
    mpsc,
};
use std::thread;
use std::time::Duration;

use super::*;
use crate::clock::FakeClock;
use crate::deadline::Deadline;
use crate::http_server::{CheckGate, Pause};

const READ_WITHIN: Duration = crate::MUST_SUCCEED_WITHIN;

const STATUS_WITHIN: Duration = crate::MUST_SUCCEED_WITHIN;

/// A test thread may finish after an assertion drops its receiver; other
/// test results are asserted directly instead of passed through this helper.
fn ignore_result<T, E>(result: Result<T, E>) {
    match result {
        Ok(_) | Err(_) => {}
    }
}

/// How long the stalled connection is read for when nothing arrives.
const ABSENT: Duration = Duration::from_secs(1);
/// The shutdown bound of a drop that gives up on a blocked responder.
const STUCK: Duration = Duration::from_millis(200);

#[test]
fn turn_wait_predicate_only_waits_for_an_unstalled_blocked_turn() {
    let blocked = TurnState {
        current: 0,
        running: true,
        stalled: false,
    };
    assert!(blocked.waits(1), "an unstalled blocked turn waits");

    let stalled = TurnState {
        stalled: true,
        ..blocked
    };
    assert!(!stalled.waits(1), "a stalled blocked turn does not wait");
}

#[test]
fn responder_turn_expiry_stalls_the_gate() {
    let turns = ResponderTurns::with_wait(Duration::from_millis(1));
    {
        let mut state = lock(&turns.state);
        state.running = true;
    }

    assert!(!turns.enter(1), "an expired turn is not admitted");
    let state = lock(&turns.state);
    assert!(state.stalled, "expiry permanently stalls later turns");
}

#[test]
fn a_dropped_connection_records_the_request_and_answers_nothing() {
    let server = ProviderServer::start([Response::drop_connection()]).unwrap();
    let addr = server.addr;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.set_read_timeout(Some(READ_WITHIN)).unwrap();
        stream
            .write_all(b"POST /v1 HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
        let mut body = Vec::new();
        let read = stream.read_to_end(&mut body);
        tx.send((read.map(|_| ()), body)).unwrap();
    });

    assert!(
        server.await_requests(1, Deadline::after(READ_WITHIN)),
        "the request is recorded before the connection drops"
    );
    let (read, body) = Deadline::after(READ_WITHIN)
        .recv(&rx)
        .unwrap_or_else(|_| panic!("the dropped connection ends the read within {READ_WITHIN:?}"));
    assert!(
        read.is_ok(),
        "the dropped connection ends the read without failing within {READ_WITHIN:?}"
    );
    assert!(body.is_empty(), "no response follows the request");
    assert!(
        server.await_idle(Deadline::after(MUST_SUCCEED_WITHIN)),
        "a dropped connection ends its recorded reply attempt"
    );
    assert_eq!(server.requests().len(), 1);
    let timeline = server.request_timeline().expect("the server state is idle");
    assert_eq!(timeline.len(), 1);
    let (elapsed, path) = timeline.first().expect("the request is recorded");
    assert_eq!(path, "/v1");
    assert!(*elapsed <= READ_WITHIN, "request recorded at {elapsed:?}");
}

#[test]
fn hold_records_the_request_and_sends_the_body_only_after_release() {
    let server = ProviderServer::start([Response::stream(b"hello")]).unwrap();
    server.hold();
    let addr = server.addr;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.set_read_timeout(Some(READ_WITHIN)).unwrap();
        stream
            .write_all(b"POST /v1 HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
        let mut body = Vec::new();
        stream.read_to_end(&mut body).unwrap_or_else(|e| {
            panic!("the held body arrives after release within {READ_WITHIN:?}: {e}")
        });
        tx.send(body).unwrap();
    });

    assert!(
        server.await_requests(1, Deadline::after(READ_WITHIN)),
        "the request is recorded while the response is held"
    );
    assert!(
        Deadline::after(Duration::from_millis(200))
            .recv(&rx)
            .is_err(),
        "the client has no body while the response is held"
    );

    server.release();
    let body = Deadline::after(READ_WITHIN)
        .recv(&rx)
        .unwrap_or_else(|_| panic!("release sends the held body within {READ_WITHIN:?}"));
    assert!(body.ends_with(b"hello"));
}

/// Sends a GET and reads the whole reply on a thread, naming it on `tx`.
/// The read is bounded, so a failure ends the thread instead of hanging
/// the test's teardown.
fn get_on(addr: SocketAddr, name: &'static str, tx: mpsc::Sender<(&'static str, Vec<u8>)>) {
    thread::spawn(move || {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.set_read_timeout(Some(READ_WITHIN)).unwrap();
        stream
            .write_all(b"GET /v1 HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut body = Vec::new();
        stream.read_to_end(&mut body).unwrap();
        tx.send((name, body)).unwrap();
    });
}

#[test]
fn hold_from_answers_earlier_requests_and_holds_the_rest_until_release() {
    let server =
        ProviderServer::start([Response::stream(b"one"), Response::stream(b"two")]).unwrap();
    server.hold_from(2, MUST_SUCCEED_WITHIN);
    let (tx, rx) = mpsc::channel();
    get_on(server.addr, "a", tx.clone());
    let (name, body) = Deadline::after(READ_WITHIN)
        .recv(&rx)
        .unwrap_or_else(|_| panic!("the first request is answered at once"));
    assert!(body.ends_with(b"one"), "{name}");
    get_on(server.addr, "b", tx);
    assert!(server.await_requests(2, Deadline::after(READ_WITHIN)));
    assert!(
        Deadline::after(Duration::from_millis(200))
            .recv(&rx)
            .is_err(),
        "the second reply is held"
    );
    server.release();
    let (_, body) = Deadline::after(READ_WITHIN)
        .recv(&rx)
        .unwrap_or_else(|_| panic!("release sends the held reply"));
    assert!(body.ends_with(b"two"));
}

#[test]
fn the_default_hold_outlasts_every_test_wait() {
    assert!(HELD_LIMIT >= crate::deadline::WAITS);
}

#[test]
fn a_held_reply_nobody_releases_becomes_a_500_at_its_deadline() {
    let clock = FakeClock::new();
    let server = ProviderServer::start_on(clock.clone(), vec![Response::stream(b"one")]).unwrap();
    server.hold_from(1, Duration::from_secs(5));
    let acks = server.test_acknowledgments();
    let (tx, rx) = mpsc::channel();
    get_on(server.addr, "a", tx);
    assert!(
        server.await_requests(1, Deadline::after(READ_WITHIN)),
        "the held request is recorded"
    );
    // The hold waits on the injected clock: the test advances only past
    // its announced wait.
    let ack = Deadline::after(READ_WITHIN).recv_or_fail(&acks, "the held response's wait");
    assert_eq!(ack.phase, "to wait out the held response");
    assert!(
        clock.await_thread_parked(ack.thread, ack.until, Deadline::after(READ_WITHIN)),
        "the hold parks on the clock before it moves"
    );
    assert!(
        !server.await_idle(Deadline::after(Duration::ZERO)),
        "an expired hold still has a recorded reply attempt"
    );
    #[allow(
        clippy::disallowed_methods,
        reason = "fakes-internal advance inside the crates/fakes path exemption (ruling 6246218049)"
    )]
    clock.advance(Duration::from_secs(5));
    let (_, body) = Deadline::after(READ_WITHIN)
        .recv(&rx)
        .unwrap_or_else(|_| panic!("the deadline ends the hold"));
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains("500"), "{text}");
    assert!(text.contains("never released"), "{text}");
    assert!(
        server.await_idle(Deadline::after(MUST_SUCCEED_WITHIN)),
        "the expired hold's reply attempt has ended"
    );
}

#[test]
fn release_one_sends_one_held_response_and_keeps_holding_the_rest() {
    let server =
        ProviderServer::start([Response::stream(b"one"), Response::stream(b"two")]).unwrap();
    server.hold();
    let addr = server.addr;
    let (tx, rx) = mpsc::channel();
    for name in ["a", "b"] {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream.set_read_timeout(Some(READ_WITHIN)).unwrap();
            stream
                .write_all(b"GET /v1 HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .unwrap();
            let mut body = Vec::new();
            stream.read_to_end(&mut body).unwrap_or_else(|e| {
                panic!("the released body arrives within {READ_WITHIN:?}: {e}")
            });
            tx.send((name, body)).unwrap();
        });
        // One request at a time, so the script's order is known.
        assert!(server.await_requests(
            if name == "a" { 1 } else { 2 },
            Deadline::after(READ_WITHIN)
        ));
    }
    assert!(
        Deadline::after(Duration::from_millis(200))
            .recv(&rx)
            .is_err(),
        "the second body is still held"
    );

    server.release_one();
    let (first, body) = Deadline::after(READ_WITHIN).recv(&rx).unwrap_or_else(|_| {
        panic!("one held response arrives after release_one within {READ_WITHIN:?}")
    });
    assert!(body.ends_with(b"one") || body.ends_with(b"two"), "{first}");
    assert!(
        Deadline::after(Duration::from_millis(200))
            .recv(&rx)
            .is_err(),
        "the other response is still held"
    );

    server.release_one();
    Deadline::after(READ_WITHIN)
        .recv(&rx)
        .unwrap_or_else(|_| panic!("the second release sends the other within {READ_WITHIN:?}"));
}

#[test]
fn a_release_one_before_the_request_lets_it_through() {
    let server = ProviderServer::start([Response::stream(b"hello")]).unwrap();
    server.hold();
    server.release_one();
    assert_eq!(get_status(&server), "200");
}

/// The status line's code of a bodiless GET answered by `server`.
fn get_status(server: &ProviderServer) -> String {
    let mut stream = TcpStream::connect(server.addr).unwrap();
    stream.set_read_timeout(Some(STATUS_WITHIN)).unwrap();
    stream
        .write_all(b"GET /v1 HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let mut text = String::new();
    stream
        .read_to_string(&mut text)
        .unwrap_or_else(|e| panic!("the status reply arrives within {STATUS_WITHIN:?}: {e}"));
    text.split(' ').nth(1).unwrap().to_owned()
}

fn get_status_of(server: &ProviderServer, target: &str) -> String {
    let mut stream = TcpStream::connect(server.addr).unwrap();
    stream.set_read_timeout(Some(STATUS_WITHIN)).unwrap();
    write!(stream, "GET {target} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap_or_else(|e| {
        panic!("the routed status reply arrives within {STATUS_WITHIN:?}: {e}")
    });
    text.split(' ').nth(1).unwrap().to_owned()
}

#[test]
fn a_routed_response_answers_the_first_request_for_its_path_in_any_order() {
    let server = ProviderServer::start_routed(
        [
            ("/a", Response::status(201, "")),
            ("/b", Response::status(202, "")),
        ],
        Response::status(503, ""),
    )
    .unwrap();

    assert_eq!(get_status_of(&server, "/b?x=1"), "202");
    assert_eq!(get_status_of(&server, "/a"), "201");
    // Each route answers once; a second request and an unrouted path get
    // the fallback.
    assert_eq!(get_status_of(&server, "/a"), "503");
    assert_eq!(get_status_of(&server, "/c"), "503");
}

#[test]
fn a_route_outranks_the_script_and_the_script_serves_unrouted_paths() {
    let server = ProviderServer::start_routed(
        [("/a", Response::status(201, ""))],
        Response::status(503, ""),
    )
    .unwrap();
    lock(&server.state)
        .script
        .push_back(Response::status(200, ""));

    assert_eq!(get_status_of(&server, "/a"), "201");
    assert_eq!(get_status_of(&server, "/z"), "200");
}

#[test]
fn a_stall_sends_its_head_and_prefix_then_holds_until_the_client_closes() {
    use std::io::BufRead;
    let server = ProviderServer::start([
        Response::stall(200, b"partial".to_vec(), 100).header("content-type", "text/plain")
    ])
    .unwrap();
    let mut stream = TcpStream::connect(server.addr).unwrap();
    stream.set_read_timeout(Some(READ_WITHIN)).unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
    let mut status = String::new();
    reader
        .read_line(&mut status)
        .unwrap_or_else(|e| panic!("the stall's status line arrives within {READ_WITHIN:?}: {e}"));
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    let mut content_length = String::new();
    let mut content_lengths = 0;
    let mut content_type = String::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap_or_else(|e| {
            panic!("the stall's header line arrives within {READ_WITHIN:?}: {e}")
        });
        let line = line.trim_end_matches(['\r', '\n']).to_owned();
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => {
                content_length = value.trim().to_owned();
                content_lengths += 1;
            }
            "content-type" => content_type = value.trim().to_owned(),
            _ => {}
        }
    }
    assert_eq!(content_length, "100");
    assert_eq!(
        content_lengths, 1,
        "the stall's head carries its one scripted content-length"
    );
    assert_eq!(content_type, "text/plain");
    let mut prefix = vec![0u8; 7];
    reader
        .read_exact(&mut prefix)
        .unwrap_or_else(|e| panic!("the stall's body prefix arrives within {READ_WITHIN:?}: {e}"));
    assert_eq!(prefix, b"partial");
    assert!(
        server.await_partial(1, Deadline::after(READ_WITHIN)),
        "the partial response was sent"
    );
    assert_eq!(server.requests().len(), 1);
    // The rest of the declared body never arrives while the client holds.
    // Nothing arrives, so the read runs out its bound: a short one.
    stream.set_read_timeout(Some(ABSENT)).unwrap();
    let mut one = [0u8; 1];
    let held = reader.read_exact(&mut one);
    assert!(held.is_err(), "the connection is held past its prefix");
    drop(reader);
    drop(stream);
    assert!(
        server.await_closed(1, Deadline::after(READ_WITHIN)),
        "the client close ends the stall"
    );
    assert!(
        server.await_idle(Deadline::after(MUST_SUCCEED_WITHIN)),
        "the closed stalled reply ends its recorded work"
    );
}

#[test]
fn a_scripted_content_length_past_the_body_without_stall_is_sent_and_closed() {
    let server = ProviderServer::start([Response {
        status: 200,
        headers: vec![("content-length".to_owned(), "100".to_owned())],
        body: b"ok".to_vec(),
        drop_connection: false,
        stall: false,
    }])
    .unwrap();
    let mut stream = TcpStream::connect(server.addr).unwrap();
    stream.set_read_timeout(Some(READ_WITHIN)).unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let mut text = String::new();
    // The server closes after the body: the read ends rather than timing out.
    stream.read_to_string(&mut text).unwrap_or_else(|e| {
        panic!("the short body arrives before the close within {READ_WITHIN:?}: {e}")
    });
    assert!(text.ends_with("ok"), "{text}");
    assert!(!server.await_partial(1, Deadline::after(Duration::from_millis(200))));
    assert!(!server.await_closed(1, Deadline::after(Duration::from_millis(200))));
    // Past the count the wait is already over, as at it.
    assert!(
        server.await_closed(0, Deadline::after(READ_WITHIN)),
        "zero closes needed"
    );
}

#[test]
fn await_partial_needs_every_counted_partial() {
    use std::io::BufRead;
    let server = ProviderServer::start([Response::stall(200, b"partial".to_vec(), 100)]).unwrap();
    let mut stream = TcpStream::connect(server.addr).unwrap();
    stream.set_read_timeout(Some(READ_WITHIN)).unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    // Past the head: the prefix is what the read was blocked on.
    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
    let mut head = String::new();
    loop {
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .unwrap_or_else(|e| panic!("the head line arrives within {READ_WITHIN:?}: {e}"));
        head.push_str(&line);
        if line.trim_end_matches(['\r', '\n']).is_empty() {
            break;
        }
    }
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let mut prefix = vec![0u8; 7];
    reader
        .read_exact(&mut prefix)
        .unwrap_or_else(|e| panic!("the stall's body prefix arrives within {READ_WITHIN:?}: {e}"));
    assert_eq!(prefix, b"partial");
    assert!(
        server.await_partial(1, Deadline::after(READ_WITHIN)),
        "the one partial arrived"
    );
    // Past the count the wait is already over, as at it.
    assert!(
        server.await_partial(0, Deadline::after(READ_WITHIN)),
        "zero partials needed"
    );
    assert!(
        !server.await_partial(2, Deadline::after(Duration::from_millis(200))),
        "no second partial is coming"
    );
    drop(reader);
    drop(stream);
    assert!(
        server.await_closed(1, Deadline::after(READ_WITHIN)),
        "the client close ends the stall"
    );
}

/// Sends a GET, reads the head and the 7-byte prefix of a stall, and returns
/// both halves of the connection still open: the client is blocked mid-body.
fn stalled_client(addr: SocketAddr) -> (TcpStream, std::io::BufReader<TcpStream>) {
    use std::io::BufRead;
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.set_read_timeout(Some(READ_WITHIN)).unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
    loop {
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .unwrap_or_else(|e| panic!("the head line arrives within {READ_WITHIN:?}: {e}"));
        if line.trim_end_matches(['\r', '\n']).is_empty() {
            break;
        }
    }
    let mut prefix = vec![0u8; 7];
    reader
        .read_exact(&mut prefix)
        .unwrap_or_else(|e| panic!("the stall's body prefix arrives within {READ_WITHIN:?}: {e}"));
    (stream, reader)
}

/// Runs one wait on its own thread and receives its answer within
/// `MUST_SUCCEED_WITHIN`, so a wait that never ends fails the test instead of
/// hanging it.
fn answered_within(
    server: &Arc<ProviderServer>,
    wait: impl FnOnce(&ProviderServer) -> bool + Send + 'static,
) -> bool {
    let (tx, rx) = mpsc::channel();
    let server = Arc::clone(server);
    thread::spawn(move || tx.send(wait(&server)).unwrap());
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .unwrap_or_else(|_| panic!("the wait returns within {MUST_SUCCEED_WITHIN:?}"))
}

#[test]
fn waits_count_stalls_already_past_their_event() {
    // Every wait starts after its events have happened, so each answer is
    // decided by its count and comparison alone, never by thread timing.
    let event_within = Duration::from_secs(30);
    let server = Arc::new(
        ProviderServer::start([
            Response::stall(200, b"partial".to_vec(), 100),
            Response::stall(200, b"partial".to_vec(), 100),
        ])
        .unwrap(),
    );

    let (first_stream, first_reader) = stalled_client(server.addr);
    assert!(
        server.await_partial(1, Deadline::after(READ_WITHIN)),
        "one partial arrived"
    );
    assert!(answered_within(&server, move |s| s
        .await_partial(1, Deadline::after(event_within))));

    let (second_stream, second_reader) = stalled_client(server.addr);
    assert!(
        server.await_partial(2, Deadline::after(READ_WITHIN)),
        "two partials arrived"
    );
    assert!(answered_within(&server, move |s| s
        .await_partial(1, Deadline::after(event_within))));
    assert!(answered_within(&server, move |s| s
        .await_partial(2, Deadline::after(event_within))));
    assert!(
        !server.await_partial(3, Deadline::after(Duration::from_millis(50))),
        "no third partial is coming"
    );

    drop(first_reader);
    drop(first_stream);
    assert!(
        server.await_closed(1, Deadline::after(READ_WITHIN)),
        "one client closed"
    );
    assert!(answered_within(&server, move |s| s
        .await_closed(1, Deadline::after(event_within))));

    drop(second_reader);
    drop(second_stream);
    assert!(
        server.await_closed(2, Deadline::after(READ_WITHIN)),
        "both clients closed"
    );
    assert!(answered_within(&server, move |s| s
        .await_closed(2, Deadline::after(event_within))));
}

/// Waits until at least `count` persistent windows started on the
/// provider core. A window is announced after its budget exists, so an
/// observed window proves its start precedes the test's next advance.
fn await_provider_windows(server: &ProviderServer, count: usize, deadline: Deadline) -> bool {
    let guard = lock(&server.core.shared.windows);
    let (guard, _) = server
        .core
        .shared
        .windows_changed
        .wait_timeout_while(guard, deadline.left(), |windows| *windows < count)
        .unwrap_or_else(PoisonError::into_inner);
    *guard >= count
}

/// Idle windows never expire the provider: with no client for longer
/// than a request bound, the next request is still served in order.
#[test]
fn idle_windows_do_not_expire_the_provider() {
    let clock = FakeClock::new();
    let server =
        ProviderServer::start_on(clock.clone(), vec![Response::status(200, "ok")]).unwrap();
    assert!(
        await_provider_windows(&server, 1, Deadline::after(READ_WITHIN)),
        "the first window started before the advance"
    );
    // Longer than a request bound with no client: idle windows renew,
    // and no missing request fails.
    #[allow(
        clippy::disallowed_methods,
        reason = "fakes-internal advance inside the crates/fakes path exemption (ruling 6246218049)"
    )]
    clock.advance(Duration::from_secs(31));
    assert!(
        await_provider_windows(&server, 2, Deadline::after(READ_WITHIN)),
        "the second window started before the request"
    );
    assert_eq!(get_status(&server), "200");
    assert_eq!(server.requests().len(), 1);
    assert_eq!(get_status(&server), "500");
}

/// An incomplete request never blocks another connection: a client
/// holding a partial head open does not stall a complete request.
#[test]
fn an_incomplete_request_does_not_block_another_connection() {
    let server = ProviderServer::start([Response::status(200, "ok")]).unwrap();
    let mut partial = TcpStream::connect(server.addr).unwrap();
    partial
        .write_all(b"POST /v1 HTTP/1.1\r\nHost: localhost\r\n")
        .unwrap();
    // The partial head stays open and unanswered while a complete
    // request goes through.
    assert_eq!(get_status(&server), "200");
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    drop(partial);
}

/// Dropping the server releases held responses and reaps stalled ones:
/// every client gets what the server promised before the port closes.
#[test]
fn dropping_releases_holds_and_reaps_stalls() {
    let server = Arc::new(
        ProviderServer::start([
            Response::stall(200, b"partial".to_vec(), 100),
            Response::stream(b"two"),
        ])
        .unwrap(),
    );
    server.hold();
    let addr = server.addr;
    let (tx, rx) = mpsc::channel();
    for name in ["stalled", "streamed"] {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream.set_read_timeout(Some(READ_WITHIN)).unwrap();
            stream
                .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .unwrap();
            let mut body = Vec::new();
            stream.read_to_end(&mut body).unwrap_or_else(|e| {
                panic!("the released body arrives within {READ_WITHIN:?}: {e}")
            });
            tx.send((name, body)).unwrap();
        });
    }
    assert!(
        server.await_requests(2, Deadline::after(READ_WITHIN)),
        "both requests are recorded while held"
    );
    drop(server);
    // Either connection may take either scripted response: the script
    // pops in arrival order, which thread launch order does not fix.
    let mut bodies = [
        Deadline::after(READ_WITHIN)
            .recv(&rx)
            .unwrap_or_else(|_| panic!("the drop releases the first within {READ_WITHIN:?}"))
            .1,
        Deadline::after(READ_WITHIN)
            .recv(&rx)
            .unwrap_or_else(|_| panic!("the drop releases the second within {READ_WITHIN:?}"))
            .1,
    ];
    bodies.sort();
    assert!(
        bodies.iter().any(|body| body.ends_with(b"two")),
        "the streamed reply arrives whole"
    );
    assert!(
        bodies.iter().any(|body| body.ends_with(b"partial")),
        "the stalled reply sent its prefix"
    );
}

/// Dropping an idle server closes its port: the drop joins the serving
/// threads instead of hanging on them.
#[test]
fn dropping_an_idle_server_closes_its_port() {
    let server = ProviderServer::start([Response::status(200, "ok")]).unwrap();
    let probe = server.core.drop_probe();
    drop(server);
    assert!(
        probe.listener_closed(),
        "the dropped server closed its listener"
    );
    assert!(
        probe.accept_joined(),
        "the dropped server joined its accept thread"
    );
}

/// Dropping the server gives up on a responder that never returns: the
/// drop ends within its bound instead of hanging on the callback, and
/// the port still closes.
#[test]
fn dropping_gives_up_on_a_responder_that_never_returns() {
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let (started_tx, started_rx) = mpsc::channel::<()>();
    let server = ProviderServer::start_responding(move |_: &Request| {
        // The request is recorded under the state lock before the callback
        // runs outside it, so this signal proves the callback has started.
        match started_tx.send(()) {
            Ok(()) | Err(_) => {}
        }
        match release_rx.lock().unwrap().recv() {
            Ok(()) | Err(_) => {}
        }
        Response::status(200, "late")
    })
    .unwrap();
    let addr = server.addr;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.set_read_timeout(Some(READ_WITHIN)).unwrap();
        stream
            .write_all(b"GET /v1 HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut body = Vec::new();
        match stream.read_to_end(&mut body) {
            Ok(_) | Err(_) => {}
        }
        match tx.send(body) {
            Ok(()) | Err(_) => {}
        }
    });
    Deadline::after(READ_WITHIN).recv_or_fail(&started_rx, "the blocked responder");
    // The drop ends while the responder is still blocked: it gives the
    // callback up instead of hanging on it. The probe is taken before
    // the server moves into the dropper thread; it holds the shared
    // core, so it stays valid past the drop.
    let probe = server.core.drop_probe();
    // The responder stays stuck, so the drop is meant to run its bound out.
    server.core.test_shutdown_within(STUCK);
    let (done_tx, done_rx) = mpsc::channel();
    thread::spawn(move || {
        drop(server);
        match done_tx.send(()) {
            Ok(()) | Err(_) => {}
        }
    });
    Deadline::after(READ_WITHIN).recv_or_fail(&done_rx, "the drop to give up on the responder");
    assert!(
        probe.listener_closed(),
        "the dropped server closed its listener"
    );
    assert!(
        !probe.accept_joined(),
        "the drop gives up on the stuck responder instead of joining it"
    );
    drop(release_tx);
    match Deadline::after(READ_WITHIN).recv(&rx) {
        Ok(_) | Err(_) => {}
    }
}

/// Posts `body` and reads the whole response.
fn post(addr: std::net::SocketAddr, body: &[u8]) -> Vec<u8> {
    post_path(addr, "/v1", body)
}

fn post_path(addr: std::net::SocketAddr, path: &str, body: &[u8]) -> Vec<u8> {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.set_read_timeout(Some(READ_WITHIN)).unwrap();
    stream
        .write_all(
            format!(
                "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )
        .unwrap();
    stream.write_all(body).unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    response
}

#[test]
fn mentions_properties_decodes_escaped_json_keys() {
    assert!(mentions_properties(
        br#"{"tools":[{"parameters":{"pro\u0070erties":[]}}]}"#
    ));
}

#[test]
fn mentions_properties_is_false_when_body_has_no_such_key() {
    assert!(!mentions_properties(
        br#"{"tools":[{"parameters":{"required":[]}}]}"#
    ));
}

#[test]
fn openai_responses_rejects_non_object_properties_even_when_bodies_are_dropped() {
    let server = ProviderServer::start([Response::status(200, "ok")]).unwrap();
    server.drop_bodies();
    let bad = br#"{"tools":[{"type":"function","parameters":{"properties":[]}}]}"#;
    let response = post_path(server.addr, "/v1/responses", bad);
    assert!(response.starts_with(b"HTTP/1.1 400"), "{response:?}");
    assert!(server.await_requests(1, Deadline::after(MUST_SUCCEED_WITHIN)));
    assert!(server.requests()[0].body.is_empty());
}

#[test]
fn openai_responses_accepts_object_missing_escaped_keys_and_non_json() {
    let server = ProviderServer::start((0..3).map(|_| Response::status(200, "ok"))).unwrap();
    for body in [
        br#"{"tools":[{"parameters":{"properties":{}}}]}"#.as_slice(),
        br#"{"tools":[{"parameters":{}}]}"#.as_slice(),
        b"not json".as_slice(),
    ] {
        let response = post_path(server.addr, "/v1/responses", body);
        assert!(response.starts_with(b"HTTP/1.1 200"), "{response:?}");
    }
    let escaped = br#"{"tools":[{"parameters":{"pro\u0070erties":[]}}]}"#;
    let response = post_path(server.addr, "/v1/responses", escaped);
    assert!(response.starts_with(b"HTTP/1.1 400"), "{response:?}");
}

#[test]
fn validation_leaves_other_protocols_and_nested_schema_positions_alone() {
    let server =
        ProviderServer::start([Response::status(200, "ok"), Response::status(200, "ok")]).unwrap();
    let cases = [
        (
            "/v1/chat/completions",
            br#"{"tools":[{"parameters":{"properties":[]}}]}"#.as_slice(),
        ),
        (
            "/v1/responses",
            br#"{"tools":[{"parameters":{"properties":{"x":{"properties":[]}}}}]}"#.as_slice(),
        ),
    ];
    for (path, body) in cases {
        let response = post_path(server.addr, path, body);
        assert!(
            response.starts_with(b"HTTP/1.1 200"),
            "{path}: {response:?}"
        );
    }
}

#[test]
fn a_responder_answers_each_request_from_its_body() {
    let server = ProviderServer::start_responding(|request: &Request| {
        Response::status(200, format!("saw {}", request.body.len()))
    })
    .unwrap();
    let addr = server.addr;

    let first = post(addr, b"one");
    let second = post(addr, b"three");
    assert!(first.ends_with(b"saw 3"), "{first:?}");
    assert!(second.ends_with(b"saw 5"), "{second:?}");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].body, b"one");
    assert_eq!(requests[1].body, b"three");
}

#[test]
fn dropped_bodies_keep_the_count_and_the_lengths_but_not_the_bytes() {
    let server =
        ProviderServer::start([Response::status(200, "ok"), Response::status(200, "ok")]).unwrap();
    server.drop_bodies();
    let addr = server.addr;

    let first = vec![b'a'; 1_000_000];
    let second = vec![b'b'; 2_000_000];
    post(addr, &first);
    post(addr, &second);
    assert!(
        server.await_requests(2, Deadline::after(READ_WITHIN)),
        "both requests are recorded"
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].body_len, first.len());
    assert_eq!(requests[1].body_len, second.len());
    assert!(
        requests.iter().all(|request| request.body.is_empty()),
        "no stored body holds its bytes"
    );
}

#[test]
fn a_responder_sees_the_full_body_while_dropped_bodies_store_none() {
    let server = ProviderServer::start_responding(|request: &Request| {
        Response::status(200, format!("saw {}", request.body.len()))
    })
    .unwrap();
    server.drop_bodies();
    let addr = server.addr;

    let body = vec![b'a'; 100_000];
    let response = post(addr, &body);
    assert!(response.ends_with(b"saw 100000"), "{response:?}");
    assert!(
        server.await_requests(1, Deadline::after(READ_WITHIN)),
        "the request is recorded"
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body_len, body.len());
    assert!(
        requests[0].body.is_empty(),
        "the stored body holds no bytes"
    );
}

#[test]
fn a_responder_builds_a_later_answer_from_an_earlier_request() {
    let server = ProviderServer::start_responding(|request: &Request| {
        let text = String::from_utf8_lossy(&request.body);
        if text.contains("Started thing t_1.") {
            Response::status(
                200,
                format!("waits on {}", &text[text.find("t_").unwrap()..][..3]),
            )
        } else {
            Response::status(200, "starts thing t_1.")
        }
    })
    .unwrap();
    let addr = server.addr;

    let first = post(addr, b"begin");
    assert!(first.ends_with(b"starts thing t_1."), "{first:?}");
    let second = post(addr, b"answer: Started thing t_1.");
    assert!(second.ends_with(b"waits on t_1"), "{second:?}");
}

#[test]
fn hold_gates_a_responded_answer_as_it_does_a_scripted_one() {
    let server = ProviderServer::start_responding(|request: &Request| {
        Response::status(200, format!("saw {}", request.body.len()))
    })
    .unwrap();
    server.hold();
    let addr = server.addr;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        tx.send(post(addr, b"held")).unwrap();
    });

    assert!(
        server.await_requests(1, Deadline::after(READ_WITHIN)),
        "the request is recorded while the response is held"
    );
    assert!(
        Deadline::after(Duration::from_millis(200))
            .recv(&rx)
            .is_err(),
        "the client has no answer while the response is held"
    );

    server.release();
    let response = Deadline::after(READ_WITHIN)
        .recv(&rx)
        .unwrap_or_else(|_| panic!("release sends the held answer within {READ_WITHIN:?}"));
    assert!(response.ends_with(b"saw 4"), "{response:?}");
}

/// A hold release pins every side: no hold goes with no permit, a hold
/// waits with no permit, and a permit lets a held response go.
#[test]
fn a_hold_release_pins_every_side() {
    assert!(
        hold_released(false, 0),
        "a released hold goes with no permit"
    );
    assert!(
        !hold_released(true, 0),
        "a held response waits with no permit"
    );
    assert!(hold_released(true, 1), "a permit lets one held response go");
    assert!(
        hold_released(false, 1),
        "a released hold with a permit goes"
    );
}

/// A pipelined discard pins every side: only a declared fixed body
/// without transfer-encoding drains already-arrived pipelined bytes.
#[test]
fn a_pipelined_discard_pins_every_side() {
    let content_length = ("content-length".to_string(), "4".to_string());
    let transfer_encoding = ("transfer-encoding".to_string(), "chunked".to_string());
    let host = ("host".to_string(), "localhost".to_string());
    assert!(
        discards_pipelined(std::slice::from_ref(&content_length)),
        "a declared fixed body discards pipelined bytes"
    );
    assert!(
        !discards_pipelined(&[content_length.clone(), transfer_encoding.clone()]),
        "a chunked declared body never drains"
    );
    assert!(
        !discards_pipelined(std::slice::from_ref(&transfer_encoding)),
        "a chunked body with no declared length never drains"
    );
    assert!(
        !discards_pipelined(&[host]),
        "a request with no declared body never drains"
    );
}

// An injected clock that counts monotonic reads, wrapping [`FakeClock`]:
// the regression test below proves the fixed-body reader checks the
// bound once per fill rather than once per byte by counting the clock
// reads one request costs. Every clock delegation keeps the fake's
// semantics; only `now` adds the count.
fn counting_clock() -> (Arc<crate::Overridden>, Arc<AtomicU64>) {
    let inner = FakeClock::new();
    let clock = Arc::new(crate::Overridden::wrap(&inner));
    let reads = Arc::new(AtomicU64::new(0));
    let observed = Arc::clone(&reads);
    *::support::lock(&clock.on_now) = Some(Box::new(move |now| {
        observed.fetch_add(1, Ordering::SeqCst);
        now()
    }));
    (clock, reads)
}

/// The first offset where `recorded` and `sent` differ, or `None` when
/// their shared prefix matches: a large-body assertion reports the length
/// and this offset instead of printing both payloads whole
/// (`docs/testing.md`, "What a test asserts").
fn first_diff(recorded: &[u8], sent: &[u8]) -> Option<usize> {
    recorded
        .iter()
        .zip(sent.iter())
        .position(|(recorded, sent)| recorded != sent)
}

/// Reads `stream` to its close on a thread and receives the whole reply
/// through one named wall-clock deadline: continued partial progress
/// fails the test at the deadline instead of reaching the harness kill.
fn read_reply_within(stream: TcpStream, what: &'static str) -> Vec<u8> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut stream = stream;
        let mut reply = Vec::new();
        stream
            .read_to_end(&mut reply)
            .unwrap_or_else(|e| panic!("{what} within {READ_WITHIN:?}: {e}"));
        tx.send(reply).unwrap();
    });
    Deadline::after(READ_WITHIN)
        .recv(&rx)
        .unwrap_or_else(|_| panic!("{what} within {READ_WITHIN:?}"))
}

/// Runs one bench-shaped exchange (connect, head and body writes, reply
/// read to the server's close) on a worker thread and receives the whole
/// reply through one named wall-clock deadline: continued partial progress
/// in any step fails the test at the deadline instead of reaching the
/// harness kill.
fn exchange_within(addr: SocketAddr, head: Vec<u8>, body: Vec<u8>, what: &'static str) -> Vec<u8> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut stream = TcpStream::connect_timeout(&addr, READ_WITHIN)
            .unwrap_or_else(|e| panic!("{what} within {READ_WITHIN:?}: {e}"));
        stream.set_read_timeout(Some(READ_WITHIN)).unwrap();
        stream.set_write_timeout(Some(READ_WITHIN)).unwrap();
        stream
            .write_all(&head)
            .unwrap_or_else(|e| panic!("{what} within {READ_WITHIN:?}: {e}"));
        stream
            .write_all(&body)
            .unwrap_or_else(|e| panic!("{what} within {READ_WITHIN:?}: {e}"));
        let mut reply = Vec::new();
        stream
            .read_to_end(&mut reply)
            .unwrap_or_else(|e| panic!("{what} within {READ_WITHIN:?}: {e}"));
        tx.send(reply).unwrap();
    });
    Deadline::after(READ_WITHIN)
        .recv(&rx)
        .unwrap_or_else(|_| panic!("{what} within {READ_WITHIN:?}"))
}

// One bench-shaped POST: a large fixed-length body on a fresh connection,
// answered at once, like each of a busy turn's model calls over its own
// `connection: close` connection. The reply completes with the body
// byte-exact, and the frozen injected clock sees only a handful of reads:
// the bulk reader checks the bound once per fill, while the per-byte
// reader it replaced read the clock once per body byte (100_003 here),
// the tax a busy turn paid on every request after #2220.
#[test]
fn a_large_fixed_body_costs_one_bound_check_per_fill_not_per_byte() {
    const BODY_LEN: usize = 100_003;
    // One check per 8 KiB fill plus the head's bytes is far below this;
    // one check per body byte exceeds it twentyfold.
    const NOW_BOUND: u64 = 4_096;
    let (clock, reads) = counting_clock();
    let server =
        ProviderServer::start_on(clock.clone(), vec![Response::status(200, "ok")]).unwrap();
    let addr = server.addr;

    let body: Vec<u8> = (0u8..=250).cycle().take(BODY_LEN).collect();
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.set_read_timeout(Some(READ_WITHIN)).unwrap();
    stream
        .write_all(
            format!("POST /v1 HTTP/1.1\r\nHost: localhost\r\nContent-Length: {BODY_LEN}\r\n\r\n")
                .as_bytes(),
        )
        .unwrap();
    stream.write_all(&body).unwrap();
    // The write side stays open until the reply completes, like the
    // bench's client on its fresh connection per call: a reader that
    // reads past the body waits on the peer instead of answering, so an
    // over-read fails below instead of ending at the reply.
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .unwrap_or_else(|e| panic!("the scripted reply arrives within {READ_WITHIN:?}: {e}"));
    // The reply completed: only now does the client close.
    drop(stream);
    let text = String::from_utf8_lossy(&response);
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    assert!(response.ends_with(b"ok"), "{text}");

    assert!(
        server.await_requests(1, Deadline::after(READ_WITHIN)),
        "the request is recorded"
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body_len, BODY_LEN);
    assert_eq!(
        requests[0].body.len(),
        body.len(),
        "the recorded body has the sent length"
    );
    assert_eq!(
        first_diff(&requests[0].body, &body),
        None,
        "the recorded body is byte-exact"
    );
    // The requests lock synchronises with the serving thread, so every
    // clock read the request cost is counted here.
    let reads = reads.load(Ordering::SeqCst);
    assert!(
        reads <= NOW_BOUND,
        "one request costs {reads} injected-clock reads, at most {NOW_BOUND}: the bound is checked per fill, not per byte"
    );
}

// A fixed body followed by pipelined bytes keeps only its declared
// length. The post-reply seam lets the test send bytes after the reply is
// complete, then waits for a peek that proves they reached the socket while
// leaving them unread for the close path. No scheduling or elapsed-time
// assumption decides the result.
#[test]
fn a_fixed_body_followed_by_pipelined_bytes_keeps_only_its_length() {
    const BODY_LEN: usize = 20_000;
    let clock = FakeClock::new();
    let server = ProviderServer::start_on(clock, vec![Response::status(200, "ok")]).unwrap();
    let (pause, control) = Pause::new();
    Connection::set_test_post_reply_pause(pause);
    let addr = server.addr;

    let body: Vec<u8> = (0u8..=250).cycle().take(BODY_LEN).collect();
    let pipelined = b"GET /next HTTP/1.1\r\nHost: localhost\r\n\r\n";
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.set_read_timeout(Some(READ_WITHIN)).unwrap();
    stream
        .write_all(
            format!("POST /v1 HTTP/1.1\r\nHost: localhost\r\nContent-Length: {BODY_LEN}\r\n\r\n")
                .as_bytes(),
        )
        .unwrap();
    stream.write_all(&body).unwrap();
    assert!(
        server.await_requests(1, Deadline::after(READ_WITHIN)),
        "the request is recorded"
    );

    let deadline = Deadline::after(READ_WITHIN);
    control.wait_hit(&deadline, "the post-reply seam");
    stream.write_all(pipelined).unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    control.wait_hit(&deadline, "the server's peek of pipelined bytes");
    control.release();

    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .unwrap_or_else(|e| panic!("the scripted reply arrives within {READ_WITHIN:?}: {e}"));
    let text = String::from_utf8_lossy(&response);
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    assert!(response.ends_with(b"ok"), "{text}");

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body_len, BODY_LEN);
    assert_eq!(
        requests[0].body.len(),
        body.len(),
        "the recorded body has the sent length"
    );
    assert_eq!(
        first_diff(&requests[0].body, &body),
        None,
        "the recorded body holds its declared bytes, not the pipelined ones"
    );
}

/// Releases the armed check-to-park gate when the test unwinds past
/// it: a waiter held between its check and its park would otherwise
/// outlive the failed test, and shutdown does not release this gate,
/// so an earlier assertion or receive panic would leave server threads
/// held indefinitely. On success the test releases the gate before
/// shutdown, and this drops as a no-op backstop.
struct ReleaseOnDrop {
    gate: Arc<CheckGate>,
}

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        self.gate.release();
    }
}

// Twenty bench-shaped POSTs: byte-slice bodies of growing length, each
// on a fresh connection read to the server's close, against small stream
// replies. The bodies wait ready-built before the server starts, so no
// client think time parks the server idle. Every park is held in the
// test gate and staged: a data park is passed only after its bytes are
// written, so it ends on readiness by construction. The client withholds
// its FIN until the server's post-reply drain park, then writes it and
// passes the park, so the drain ends on readiness too and the count
// includes one drain per call. The readiness counter, which accepts never
// touch, is read once after shutdown joins every connection thread, and
// equals every iteration's passed parks in total. The poll bound outlasts
// every receive's deadline, so a staged park never ends at its bound
// before loopback delivers its bytes. A data park that ignores readiness
// sleeps its bound past the bytes instead, and the count stays short.
#[test]
fn busy_shaped_posts_sleep_only_when_idle() {
    const CALLS: usize = 20;
    const STEP: usize = 2_000;
    const ACCEPT: &str = "to accept the connection";
    const HEAD: &str = "to read the request line";
    const BODY: &str = "to read the fixed body";
    // Not a server phase: the reader's end, merged into the held stream.
    const REPLY: &str = "the reply read to its close";
    // The server's post-reply drain park, held like every other park.
    const DRAIN: &str = "to drain the full reply";
    let clock = FakeClock::new();
    let script: Vec<Response> = (0..CALLS)
        .map(|_| Response::stream("event: done\ndata: {}\n\n"))
        .collect();
    // Built before the server starts, so the server never parks on the
    // client building its next body.
    let bodies: Vec<Vec<u8>> = (0..CALLS)
        .map(|n| (0u8..=250).cycle().take((n + 1) * STEP).collect())
        .collect();
    let core = HttpServer::bind(
        clock.clone() as Arc<dyn Clock>,
        Limits {
            poll: Duration::from_secs(60),
            ..Limits::default()
        },
    )
    .unwrap();
    // Armed before the first window, so every park holds from the start.
    let gate = core.test_gate();
    gate.arm();
    let held = gate
        .held_notes()
        .expect("the test takes the held announcements");
    let reply_tx = gate.held_sender();
    let server = ProviderServer::start_on_core(clock.clone(), core, script);
    let _release = ReleaseOnDrop {
        gate: Arc::clone(&gate),
    };
    let addr = server.addr;
    let next = |deadline: &Deadline, what: &str| deadline.recv_or_fail(&held, what).0;
    let deadline = Deadline::after(READ_WITHIN);
    assert_eq!(
        next(&deadline, "the first accept park"),
        ACCEPT,
        "nothing has connected"
    );
    let readied_at_start = server.core.test_readied_waits();
    let mut total_passed = 0u64;
    for body in bodies.iter() {
        let mut stream = TcpStream::connect_timeout(&addr, READ_WITHIN).unwrap();
        stream.set_read_timeout(Some(READ_WITHIN)).unwrap();
        stream.set_write_timeout(Some(READ_WITHIN)).unwrap();
        // The held accept takes the pending connection, which parks for
        // its head, and the next window parks for the next accept, in
        // either order.
        gate.pass(ACCEPT);
        // One wait for both parks, so one deadline spans both receives.
        let deadline = Deadline::after(READ_WITHIN);
        let mut parked = [
            next(&deadline, "the head park or the next accept park"),
            next(&deadline, "the other of the two"),
        ];
        parked.sort_unstable();
        assert_eq!(parked, [ACCEPT, HEAD], "one accept and one head park");
        stream
            .write_all(
                format!(
                    "POST /v1 HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                )
                .as_bytes(),
            )
            .unwrap_or_else(|e| panic!("the request writes within {READ_WITHIN:?}: {e}"));
        gate.pass(HEAD);
        // No body byte is on the wire yet, so the body read parks.
        let deadline = Deadline::after(READ_WITHIN);
        assert_eq!(
            next(&deadline, "the body park"),
            BODY,
            "the whole head arrives first"
        );
        stream
            .write_all(body)
            .unwrap_or_else(|e| panic!("the request writes within {READ_WITHIN:?}: {e}"));
        gate.pass(BODY);
        let mut passed = 2u64;
        let response = thread::scope(|scope| {
            let reader = scope.spawn(|| {
                let mut response = Vec::new();
                (&stream).read_to_end(&mut response).unwrap_or_else(|e| {
                    panic!("the scripted reply arrives within {READ_WITHIN:?}: {e}")
                });
                reply_tx.send((REPLY, 0)).unwrap();
                response
            });
            // A body larger than one read can outrun loopback delivery:
            // each further park comes after all its bytes were written,
            // so it is passed and counted like the first. The drain park
            // and the reply arrive in either order: the FIN is written
            // only after the drain park holds, then passed, so the drain
            // ends on readiness and is counted once for the call.
            let mut replied = false;
            let mut drained = false;
            loop {
                // Each pass answers the next receive, so each receive is
                // its own wait with its own deadline.
                let deadline = Deadline::after(READ_WITHIN);
                let phase = next(
                    &deadline,
                    "the rest of the body's parks, the drain park or the reply",
                );
                if phase == BODY {
                    assert!(!drained, "no body park follows the drain park, got {phase}");
                    gate.pass(BODY);
                    passed += 1;
                } else if phase == REPLY {
                    assert!(!replied, "the reply arrives once, got {phase}");
                    replied = true;
                } else if phase == DRAIN {
                    assert!(!drained, "the drain parks once, got {phase}");
                    // The drain read parked on an empty socket, so the
                    // FIN written here ends that park on readiness.
                    stream.shutdown(Shutdown::Write).unwrap();
                    gate.pass(DRAIN);
                    passed += 1;
                    drained = true;
                } else {
                    panic!("only BODY, DRAIN or REPLY follow the body pass, got {phase}");
                }
                if replied && drained {
                    break;
                }
            }
            reader.join().unwrap()
        });
        let text = String::from_utf8_lossy(&response);
        assert!(text.starts_with("HTTP/1.1 200"), "{text}");
        assert!(response.ends_with(b"{}\n\n"), "{text}");
        total_passed += passed;
    }
    assert!(
        server.await_requests(CALLS, Deadline::after(READ_WITHIN)),
        "every request is recorded"
    );
    let requests = server.requests();
    assert_eq!(requests.len(), CALLS);
    for (request, expected) in requests.iter().zip(bodies.iter()) {
        assert_eq!(request.body_len, expected.len());
        assert_eq!(
            first_diff(&request.body, expected),
            None,
            "a recorded body is byte-exact"
        );
    }
    // The last window holds its accept park, announced with the last
    // connection: released, it ends stopped at shutdown.
    gate.release();
    assert!(server.core.shutdown(), "shutdown stops the server");
    // Read only after shutdown, which joins every connection thread:
    // each passed park, drain included, has ended on readiness by now.
    assert_eq!(
        server.core.test_readied_waits() - readied_at_start,
        total_passed,
        "every data park passed after its bytes ends on readiness, not its bound"
    );
    assert!(
        held.try_recv().is_err(),
        "no held note is left after shutdown"
    );
}

// Five bench-shaped POSTs: byte-slice bodies of growing length, each on
// a fresh connection read to the server's close, against small stream
// replies, like five of a busy turn's model calls. Bulk body bytes
// bypass the lookahead past the head's leftover, so only each head and
// one fill's over-read transit it: funnelling every body byte through
// the per-byte lookahead, as after #2220, costs the bodies' whole
// ~300 KiB here, far past the bound below.
#[test]
fn growing_fixed_bodies_bypass_the_lookahead() {
    const CALLS: usize = 5;
    const STEP: usize = 20_000;
    // Each call's head plus one 8 KiB fill's over-read past it.
    const LOOKAHEAD_BOUND: u64 = 5 * 16_384;
    let clock = FakeClock::new();
    let script: Vec<Response> = (0..CALLS)
        .map(|_| Response::stream("event: done\ndata: {}\n\n"))
        .collect();
    let bodies: Vec<Vec<u8>> = (0..CALLS)
        .map(|n| (0u8..=250).cycle().take((n + 1) * STEP).collect())
        .collect();
    let server = ProviderServer::start_on(clock, script).unwrap();
    let addr = server.addr;
    for body in bodies.iter() {
        let head = format!(
            "POST /v1 HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        // The write side stays open until the reply completes, like the
        // bench's client on its fresh connection per call: the server
        // closes, so the read ends at the reply instead of its bound.
        // One wall-clock deadline spans the connect, the writes and the
        // whole reply, so continued partial progress fails here instead
        // of at the harness kill.
        let response = exchange_within(addr, head, body.clone(), "the scripted reply arrives");
        let text = String::from_utf8_lossy(&response);
        assert!(text.starts_with("HTTP/1.1 200"), "{text}");
        assert!(response.ends_with(b"{}\n\n"), "{text}");
    }
    assert!(
        server.await_requests(CALLS, Deadline::after(READ_WITHIN)),
        "every request is recorded"
    );
    let requests = server.requests();
    assert_eq!(requests.len(), CALLS);
    for (request, expected) in requests.iter().zip(bodies.iter()) {
        assert_eq!(request.body_len, expected.len());
        assert_eq!(
            first_diff(&request.body, expected),
            None,
            "a recorded body is byte-exact"
        );
    }
    let lookahead = server.core.test_lookahead_bytes();
    assert!(
        lookahead <= LOOKAHEAD_BOUND,
        "five growing bodies cost {lookahead} lookahead bytes, at most {LOOKAHEAD_BOUND}: bulk body bytes bypass the lookahead past the head's leftover"
    );
}

// A fixed body buffered with its head keeps only its declared length:
// the socket-read cap is recomputed after the buffered drain, so the
// tail and the pipelined suffix arriving together never spill into the
// body. The head and the first bytes go as one burst, so the whole head
// and every first byte is buffered before the body read parks (pinned by
// its wait announcement); the tail and the pipelined suffix arrive as a
// second burst. A stale cap reads past the tail into the suffix, the
// body exceeds its length, and the next subtraction panics instead of
// answering.
#[test]
fn a_fixed_body_buffered_with_its_head_keeps_only_its_length() {
    const BODY_LEN: usize = 10_000;
    // With the head, one burst under one 8 KiB fill: every first byte is
    // buffered, and the body read parks with the socket empty.
    const FIRST: usize = 8_100;
    let clock = FakeClock::new();
    let server =
        ProviderServer::start_on(clock.clone(), vec![Response::status(200, "ok")]).unwrap();
    let acks = server.core.test_acknowledgments();
    let addr = server.addr;

    let body: Vec<u8> = (0u8..=250).cycle().take(BODY_LEN).collect();
    let mut pipelined = b"GET /next HTTP/1.1\r\nHost: localhost\r\n\r\n".to_vec();
    pipelined.resize(2_000, 0xabu8);
    let mut stream = TcpStream::connect_timeout(&addr, READ_WITHIN)
        .unwrap_or_else(|e| panic!("the connection arrives within {READ_WITHIN:?}: {e}"));
    stream.set_read_timeout(Some(READ_WITHIN)).unwrap();
    stream.set_write_timeout(Some(READ_WITHIN)).unwrap();
    let mut first =
        format!("POST /v1 HTTP/1.1\r\nHost: localhost\r\nContent-Length: {BODY_LEN}\r\n\r\n")
            .into_bytes();
    first.extend_from_slice(&body[..FIRST]);
    stream.write_all(&first).unwrap_or_else(|e| {
        panic!("the head and the first bytes arrive within {READ_WITHIN:?}: {e}")
    });
    // The server is out of bytes and parked in the body read: only then
    // do the tail and the pipelined suffix arrive, together in one burst.
    // Earlier phases announce first and are passed over; every receive is
    // bounded, so a missing body wait fails, never hangs.
    let deadline = Deadline::after(READ_WITHIN);
    loop {
        let ack = deadline.recv_or_fail(&acks, "the body read's wait");
        if ack.phase == "to read the fixed body" {
            break;
        }
    }
    let mut rest = body[FIRST..].to_vec();
    rest.extend_from_slice(&pipelined);
    stream.write_all(&rest).unwrap_or_else(|e| {
        panic!("the tail and the pipelined suffix arrive within {READ_WITHIN:?}: {e}")
    });
    // Wakes the parked read deterministically: the test advances the
    // fake clock only past the wait the announcement pinned.
    #[allow(
        clippy::disallowed_methods,
        reason = "fakes-internal advance inside the crates/fakes path exemption (ruling 6246218049)"
    )]
    clock.advance(Duration::from_secs(1));
    // Anything past the body sees the close: an over-read loses the
    // reply instead of hanging on it. One wall-clock deadline spans the
    // whole reply, so continued partial progress fails here instead of
    // at the harness kill.
    stream.shutdown(Shutdown::Write).unwrap();
    let response = read_reply_within(stream, "the scripted reply arrives");
    let text = String::from_utf8_lossy(&response);
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    assert!(response.ends_with(b"ok"), "{text}");

    assert!(
        server.await_requests(1, Deadline::after(READ_WITHIN)),
        "the request is recorded"
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body_len, BODY_LEN);
    assert_eq!(
        requests[0].body.len(),
        body.len(),
        "the recorded body has the sent length"
    );
    assert_eq!(
        first_diff(&requests[0].body, &body),
        None,
        "the recorded body holds its declared bytes, not the pipelined ones"
    );
}

// A CONNECT with a declared Content-Length whose payload is larger than
// the head's initial read tunnels every byte to the origin: a CONNECT has
// no message body, so declared bytes are tunnel data, never a body, and
// no discard runs on the tunnel path. The head carries the content-length
// line without its blank line, so the handshake parks (pinned by its wait
// announcement) before the blank line and the whole payload arrive as one
// burst: the burst is queued before the parked read wakes, so a body read
// or a discard, if either ran, would certainly eat socket bytes.
#[test]
fn a_connect_payload_larger_than_the_head_read_reaches_its_origin() {
    use std::io::BufRead as _;

    const PAYLOAD_LEN: usize = 64_000;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(READ_WITHIN)).unwrap();
        // One wall-clock deadline spans the whole payload, so continued
        // partial progress fails here instead of at the harness kill.
        let payload = read_reply_within(stream, "the origin reads the payload");
        tx.send(payload).unwrap();
    });
    let proxy = crate::ConnectProxy::start().unwrap();
    let acks = proxy.test_acknowledgments();
    let target = format!("{origin}");
    let addr: SocketAddr = format!("127.0.0.1:{}", proxy.port()).parse().unwrap();
    let mut client = TcpStream::connect_timeout(&addr, READ_WITHIN)
        .unwrap_or_else(|e| panic!("the connection arrives within {READ_WITHIN:?}: {e}"));
    client.set_read_timeout(Some(READ_WITHIN)).unwrap();
    client.set_write_timeout(Some(READ_WITHIN)).unwrap();
    client
        .write_all(
            format!(
                "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nContent-Length: {PAYLOAD_LEN}\r\n"
            )
            .as_bytes(),
        )
        .unwrap_or_else(|e| panic!("the partial head arrives within {READ_WITHIN:?}: {e}"));
    let deadline = Deadline::after(READ_WITHIN);
    loop {
        let ack = deadline.recv_or_fail(&acks, "the CONNECT head read's wait");
        if ack.phase == "to read the request line" || ack.phase == "to read the headers" {
            break;
        }
    }
    let payload: Vec<u8> = (0u8..=250).cycle().take(PAYLOAD_LEN).collect();
    let mut burst = b"\r\n".to_vec();
    burst.extend_from_slice(&payload);
    client.write_all(&burst).unwrap_or_else(|e| {
        panic!("the blank line and the payload arrive within {READ_WITHIN:?}: {e}")
    });
    assert!(
        proxy.await_connects(1, Deadline::after(READ_WITHIN)),
        "the proxy recorded CONNECT {target}"
    );
    let mut reader = std::io::BufReader::new(client.try_clone().unwrap());
    let mut status = String::new();
    reader
        .read_line(&mut status)
        .unwrap_or_else(|e| panic!("the proxy's CONNECT reply within {READ_WITHIN:?}: {e}"));
    assert!(
        status.starts_with("HTTP/1.1 200"),
        "the CONNECT reply: {status:?}"
    );
    client.shutdown(Shutdown::Write).unwrap();
    let heard = Deadline::after(READ_WITHIN)
        .recv(&rx)
        .unwrap_or_else(|_| panic!("the origin receives the payload within {READ_WITHIN:?}"));
    assert_eq!(
        heard.len(),
        payload.len(),
        "the origin holds the whole payload"
    );
    assert_eq!(
        first_diff(&heard, &payload),
        None,
        "the tunnelled payload is byte-exact"
    );
}

#[test]
fn responder_calls_follow_request_arrival_order_without_overlap() {
    let (calls_tx, calls_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let maximum = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let active_responder = Arc::clone(&active);
    let max_responder = Arc::clone(&maximum);
    let server = ProviderServer::start_responding(move |request: &Request| {
        let running = active_responder.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        max_responder.fetch_max(running, std::sync::atomic::Ordering::SeqCst);
        ignore_result(calls_tx.send(request.body.clone()));
        if request.body == b"first" {
            ignore_result(release_rx.lock().unwrap().recv());
        }
        active_responder.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        Response::status(200, "ok")
    })
    .unwrap();
    let addr = server.addr;
    let (results_tx, results_rx) = mpsc::channel();
    let first = results_tx.clone();
    thread::spawn(move || {
        ignore_result(first.send(post(addr, b"first")));
    });
    assert!(server.await_requests(1, Deadline::after(crate::MUST_SUCCEED_WITHIN)));
    let first_call =
        Deadline::after(crate::MUST_SUCCEED_WITHIN).recv_or_fail(&calls_rx, "first responder call");

    let second = results_tx;
    thread::spawn(move || {
        ignore_result(second.send(post(addr, b"second")));
    });
    assert!(server.await_requests(2, Deadline::after(crate::MUST_SUCCEED_WITHIN)));
    assert_eq!(calls_rx.try_recv(), Err(mpsc::TryRecvError::Empty));
    drop(release_tx);
    let first_result =
        Deadline::after(crate::MUST_SUCCEED_WITHIN).recv_or_fail(&results_rx, "first response");
    assert!(first_result.ends_with(b"ok"));
    let second_call = Deadline::after(crate::MUST_SUCCEED_WITHIN)
        .recv_or_fail(&calls_rx, "second responder call");
    let second_result =
        Deadline::after(crate::MUST_SUCCEED_WITHIN).recv_or_fail(&results_rx, "second response");
    assert!(second_result.ends_with(b"ok"));
    let requests = server.requests();
    // Request order and responder order are part of this fake's contract
    // (`docs/testing/fakes.md`, "Fakes").
    assert_eq!(first_call, requests[0].body);
    assert_eq!(second_call, requests[1].body);
    assert_eq!(maximum.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn await_requests_two_observes_recording_during_first_blocked_callback() {
    let (started_rx, release_tx, server) =
        blocked_responder_server(|_| true, |_| Response::status(200, "released"));
    let addr = server.addr;
    let (first_tx, first_rx) = mpsc::channel();
    thread::spawn(move || {
        ignore_result(first_tx.send(post(addr, b"first")));
    });
    Deadline::after(crate::MUST_SUCCEED_WITHIN)
        .recv_or_fail(&started_rx, "the first responder to block");
    let (second_tx, second_rx) = mpsc::channel();
    thread::spawn(move || {
        ignore_result(second_tx.send(post(addr, b"second")));
    });

    let awaiting = Arc::clone(&server);
    let (await_tx, await_rx) = mpsc::channel();
    thread::spawn(move || {
        ignore_result(
            await_tx.send(awaiting.await_requests(2, Deadline::after(crate::MUST_SUCCEED_WITHIN))),
        );
    });
    assert!(
        Deadline::after(crate::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&await_rx, "await_requests to observe two requests"),
        "both requests are recorded while the first callback remains blocked"
    );
    // The fake's request count is pinned here (`docs/testing/fakes.md`, "Fakes").
    assert_eq!(server.requests().len(), 2);
    drop(release_tx);
    assert!(
        Deadline::after(crate::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&first_rx, "first response")
            .ends_with(b"released")
    );
    assert!(
        Deadline::after(crate::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&second_rx, "second response")
            .ends_with(b"released")
    );
}

#[test]
fn dropping_server_stalls_and_wakes_a_queued_responder_turn() {
    let (started_rx, release_tx, server) =
        blocked_responder_server(|_| true, |_| Response::status(200, "released"));
    let addr = server.addr;
    let (first_tx, first_rx) = mpsc::channel();
    let first_addr = addr;
    thread::spawn(move || {
        ignore_result(first_tx.send(post(first_addr, b"first")));
    });
    Deadline::after(crate::MUST_SUCCEED_WITHIN)
        .recv_or_fail(&started_rx, "the first responder to block");
    let (second_tx, second_rx) = mpsc::channel();
    thread::spawn(move || {
        ignore_result(second_tx.send(post(addr, b"second")));
    });

    let awaiting = Arc::clone(&server);
    let (await_tx, await_rx) = mpsc::channel();
    thread::spawn(move || {
        let seen = awaiting.await_requests(2, Deadline::after(crate::MUST_SUCCEED_WITHIN));
        drop(awaiting);
        ignore_result(await_tx.send(seen));
    });
    assert!(
        Deadline::after(crate::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&await_rx, "the second request to be recorded")
    );
    let server =
        Arc::try_unwrap(server).unwrap_or_else(|_| panic!("only the test owns the server"));
    // The first responder stays blocked, so the drop is meant to run its
    // shutdown bound out.
    server.core.test_shutdown_within(STUCK);
    let (done_tx, done_rx) = mpsc::channel();
    thread::spawn(move || {
        drop(server);
        ignore_result(done_tx.send(()));
    });
    let deadline = Deadline::after(crate::MUST_SUCCEED_WITHIN);
    deadline.recv_or_fail(&done_rx, "server drop to finish");
    assert!(
        deadline
            .recv_or_fail(
                &second_rx,
                "the queued client's unanswered connection to close"
            )
            .is_empty(),
        "the stalled turn closes without a response"
    );
    drop(release_tx);
    ignore_result(Deadline::after(crate::MUST_SUCCEED_WITHIN).recv(&first_rx));
}

#[test]
fn malformed_request_between_good_requests_consumes_no_responder_turn() {
    let (started_rx, release_tx, server) = blocked_responder_server(
        |request| request.body == b"first",
        |request| Response::status(200, request.body.clone()),
    );
    let addr = server.addr;
    let (first_tx, first_rx) = mpsc::channel();
    thread::spawn(move || {
        ignore_result(first_tx.send(post(addr, b"first")));
    });
    Deadline::after(crate::MUST_SUCCEED_WITHIN)
        .recv_or_fail(&started_rx, "first responder to block");

    let (bad_tx, bad_rx) = mpsc::channel();
    let (good_tx, good_rx) = mpsc::channel();
    let bad_addr = server.addr;
    thread::spawn(move || {
        let mut stream = TcpStream::connect(bad_addr).unwrap();
        stream.set_read_timeout(Some(READ_WITHIN)).unwrap();
        stream
            .write_all(b"POST /v1 HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\nzz\r\n")
            .unwrap();
        let mut response = Vec::new();
        ignore_result(stream.read_to_end(&mut response));
        ignore_result(bad_tx.send(response));
    });
    let bad = Deadline::after(crate::MUST_SUCCEED_WITHIN)
        .recv_or_fail(&bad_rx, "malformed request response");
    assert!(bad.starts_with(b"HTTP/1.1 400"), "{bad:?}");
    let good_addr = server.addr;
    thread::spawn(move || {
        ignore_result(good_tx.send(post(good_addr, b"second")));
    });
    assert!(server.await_requests(3, Deadline::after(crate::MUST_SUCCEED_WITHIN)));
    drop(release_tx);
    assert!(
        Deadline::after(crate::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&first_rx, "first responder reply")
            .ends_with(b"first")
    );
    assert!(
        Deadline::after(crate::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&good_rx, "second good responder reply")
            .ends_with(b"second")
    );
}

fn blocked_responder_server(
    block_when: fn(&Request) -> bool,
    respond: fn(&Request) -> Response,
) -> (mpsc::Receiver<()>, mpsc::Sender<()>, Arc<ProviderServer>) {
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let (started_tx, started_rx) = mpsc::channel::<()>();
    let server = Arc::new(
        ProviderServer::start_responding(move |request: &Request| {
            if block_when(request) {
                ignore_result(started_tx.send(()));
                ignore_result(release_rx.lock().unwrap().recv());
            }
            respond(request)
        })
        .unwrap(),
    );
    (started_rx, release_tx, server)
}

#[test]
fn request_marks_are_exclusive_ordered_and_cursor_after_the_first_match() {
    let server = Arc::new(ProviderServer::start([]).unwrap());
    post_path(server.addr, "/before", b"");
    let mark = server.mark();
    for path in ["/noise", "/match/first", "/match/second", "/after"] {
        post_path(server.addr, path, b"");
    }

    // Request arrival order is part of the fake's contract (`docs/testing/fakes.md`, "Fakes").
    let after_mark: Vec<_> = server
        .requests_since(&mark)
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(
        after_mark,
        ["/noise", "/match/first", "/match/second", "/after"]
    );

    let searching = Arc::clone(&server);
    let (found_tx, found_rx) = mpsc::channel();
    thread::spawn(move || {
        let found = searching.await_request(
            &mark,
            |request| {
                let visible = searching.requests_since(&mark);
                !visible.is_empty() && request.path.starts_with("/match/")
            },
            Deadline::after(MUST_SUCCEED_WITHIN),
        );
        ignore_result(found_tx.send(found));
    });
    let (first_match, cursor) = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv_or_fail(&found_rx, "the first matching request after the mark")
        .expect("a matching request was recorded");
    assert_eq!(first_match.path, "/match/first");
    let after_match: Vec<_> = server
        .requests_since(&cursor)
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(after_match, ["/match/second", "/after"]);
}

#[test]
fn await_request_skips_a_background_request_until_the_target_arrives() {
    let server = Arc::new(ProviderServer::start([]).unwrap());
    let mark = server.mark();
    post_path(server.addr, "/background", b"");

    let searching = Arc::clone(&server);
    let (ready_tx, ready_rx) = mpsc::channel();
    let (found_tx, found_rx) = mpsc::channel();
    thread::spawn(move || {
        ignore_result(ready_tx.send(()));
        let found = searching.await_request(
            &mark,
            |request| request.path == "/target",
            Deadline::after(MUST_SUCCEED_WITHIN),
        );
        ignore_result(found_tx.send(found));
    });
    Deadline::after(MUST_SUCCEED_WITHIN).recv_or_fail(&ready_rx, "the predicate waiter to start");
    post_path(server.addr, "/target", b"");

    let (matched, cursor) = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv_or_fail(&found_rx, "the target request after background traffic")
        .expect("the target request was recorded");
    assert_eq!(matched.path, "/target");
    assert!(server.requests_since(&cursor).is_empty());
}

#[test]
fn await_request_returns_none_at_an_expired_deadline() {
    let server = ProviderServer::start([]).unwrap();
    let mark = server.mark();

    assert!(
        server
            .await_request(&mark, |_| true, Deadline::after(Duration::ZERO))
            .is_none(),
        "an absent request is not found after its deadline"
    );
}

#[test]
fn request_wait_end_predicate_requires_timeout_and_checks_the_cursor_boundary() {
    let cursor = 2;
    assert!(
        request_wait_should_end(true, cursor - 1, cursor),
        "a timeout below the cursor is ended"
    );
    assert!(
        request_wait_should_end(true, cursor, cursor),
        "a timeout at the cursor boundary is ended"
    );
    assert!(
        !request_wait_should_end(true, cursor + 1, cursor),
        "a request just beyond the cursor keeps the wait live"
    );
    assert!(
        !request_wait_should_end(false, cursor, cursor),
        "a non-timeout wake with no request keeps waiting"
    );
}

#[test]
#[should_panic(expected = "request mark belongs to a different ProviderServer")]
fn requests_since_rejects_a_mark_from_another_server() {
    let marked = ProviderServer::start([]).unwrap();
    let other = ProviderServer::start([]).unwrap();

    other.requests_since(&marked.mark());
}

#[test]
#[should_panic(expected = "request mark belongs to a different ProviderServer")]
fn await_request_rejects_a_mark_from_another_server() {
    let marked = ProviderServer::start([]).unwrap();
    let other = ProviderServer::start([]).unwrap();

    other.await_request(
        &marked.mark(),
        |_| true,
        Deadline::after(MUST_SUCCEED_WITHIN),
    );
}

#[test]
#[should_panic(expected = "predicate panics propagate")]
fn await_request_propagates_a_predicate_panic() {
    let server = ProviderServer::start([]).unwrap();
    let mark = server.mark();
    post_path(server.addr, "/panic", b"");

    server.await_request(
        &mark,
        |_| panic!("predicate panics propagate"),
        Deadline::after(MUST_SUCCEED_WITHIN),
    );
}

#[test]
fn pending_reply_predicate_excludes_zero_and_includes_nonzero() {
    assert!(!has_pending_replies(0), "no pending replies is idle");
    assert!(has_pending_replies(1), "one pending reply is not idle");
}

#[test]
fn await_idle_tracks_a_recorded_reply_until_a_test_gate_releases_it() {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let server = ProviderServer::start_responding(move |_: &Request| {
        ignore_result(started_tx.send(()));
        ignore_result(Deadline::after(MUST_SUCCEED_WITHIN).recv(&release_rx.lock().unwrap()));
        Response::status(200, "released")
    })
    .unwrap();
    let mark = server.mark();
    assert!(
        server.await_idle(Deadline::after(Duration::ZERO)),
        "idle admits at once"
    );
    let (reply_tx, reply_rx) = mpsc::channel();
    let addr = server.addr;
    thread::spawn(move || {
        ignore_result(reply_tx.send(post(addr, b"held")));
    });

    assert!(
        server
            .await_request(&mark, |_| true, Deadline::after(MUST_SUCCEED_WITHIN))
            .is_some(),
        "the recorded request is the wait signal"
    );
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv_or_fail(&started_rx, "the responder to wait on the test gate");
    assert!(
        !server.await_idle(Deadline::after(Duration::ZERO)),
        "a held recorded reply is unfinished"
    );

    release_tx.send(()).unwrap();
    assert!(
        server.await_idle(Deadline::after(MUST_SUCCEED_WITHIN)),
        "idle follows the end of the reply attempt"
    );
    let response =
        Deadline::after(MUST_SUCCEED_WITHIN).recv_or_fail(&reply_rx, "the released response");
    assert!(response.ends_with(b"released"), "{response:?}");
}

#[test]
fn await_idle_finishes_when_a_responder_turn_is_cancelled() {
    let server =
        ProviderServer::start_responding(|_: &Request| Response::status(200, "unused")).unwrap();
    server.turns.stall();
    let (reply_tx, reply_rx) = mpsc::channel();
    let addr = server.addr;
    thread::spawn(move || {
        ignore_result(reply_tx.send(post(addr, b"cancelled")));
    });

    assert!(server.await_requests(1, Deadline::after(MUST_SUCCEED_WITHIN)));
    let response = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv_or_fail(&reply_rx, "the cancelled responder connection to end");
    assert!(response.is_empty(), "a cancelled responder has no reply");
    assert!(
        server.await_idle(Deadline::after(MUST_SUCCEED_WITHIN)),
        "a cancelled responder turn leaves no unfinished reply"
    );
}

#[test]
fn await_idle_finishes_when_stall_send_fails_after_a_peer_reset() {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let server = ProviderServer::start_responding(move |_: &Request| {
        ignore_result(started_tx.send(()));
        ignore_result(Deadline::after(MUST_SUCCEED_WITHIN).recv(&release_rx.lock().unwrap()));
        Response::stall(200, b"prefix".to_vec(), 100)
    })
    .unwrap();
    let mut stream = TcpStream::connect(server.addr).unwrap();
    stream.set_read_timeout(Some(MUST_SUCCEED_WITHIN)).unwrap();
    stream
        .write_all(b"POST /reset HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n")
        .unwrap();
    rustix::net::sockopt::set_socket_linger(&stream, Some(Duration::ZERO)).unwrap();
    drop(stream);

    assert!(server.await_requests(1, Deadline::after(MUST_SUCCEED_WITHIN)));
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv_or_fail(&started_rx, "the responder to wait on the test gate");
    release_tx.send(()).unwrap();
    assert!(
        server.await_idle(Deadline::after(MUST_SUCCEED_WITHIN)),
        "a reset while sending the stalled head ends the reply attempt"
    );
    assert!(
        !server.await_partial(1, Deadline::after(Duration::ZERO)),
        "a failed stalled send never records a partial response"
    );
}

#[test]
fn await_idle_finishes_after_a_stalled_client_closes() {
    let server = ProviderServer::start([Response::stall(200, b"prefix".to_vec(), 100)]).unwrap();
    let mut stream = TcpStream::connect(server.addr).unwrap();
    stream.set_read_timeout(Some(MUST_SUCCEED_WITHIN)).unwrap();
    stream
        .write_all(b"GET /stall HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    assert!(server.await_partial(1, Deadline::after(MUST_SUCCEED_WITHIN)));
    assert!(
        !server.await_idle(Deadline::after(Duration::ZERO)),
        "the open stalled reply is unfinished"
    );

    drop(stream);
    assert!(server.await_closed(1, Deadline::after(MUST_SUCCEED_WITHIN)));
    assert!(
        server.await_idle(Deadline::after(MUST_SUCCEED_WITHIN)),
        "a closed stalled reply ends pending work"
    );
}

#[test]
fn await_requests_observes_request_while_responder_is_blocked() {
    let (started_rx, release_tx, server) =
        blocked_responder_server(|_| true, |_| Response::status(200, "released"));
    let addr = server.addr;
    let (post_tx, post_rx) = mpsc::channel();
    thread::spawn(move || {
        ignore_result(post_tx.send(post(addr, b"blocked")));
    });
    Deadline::after(crate::MUST_SUCCEED_WITHIN).recv_or_fail(&started_rx, "the responder to block");

    let awaiting = Arc::clone(&server);
    let (await_tx, await_rx) = mpsc::channel();
    thread::spawn(move || {
        ignore_result(
            await_tx.send(awaiting.await_requests(1, Deadline::after(crate::MUST_SUCCEED_WITHIN))),
        );
    });
    assert!(
        Deadline::after(crate::MUST_SUCCEED_WITHIN).recv_or_fail(
            &await_rx,
            "await_requests to observe a recorded blocked request"
        ),
        "the request is visible before the responder is released"
    );

    drop(release_tx);
    ignore_result(Deadline::after(crate::MUST_SUCCEED_WITHIN).recv(&post_rx));
}
