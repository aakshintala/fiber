//! Tests for the feed: finding sessions in `run/` under the fake clock,
//! relaying their status, deciding how each left, seeding from
//! `recent.jsonl`, fan-out past a dead or slow client, `attention` for a
//! waiting session and a finished turn, `dismiss`, `recent` and stop.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use fakes::MUST_SUCCEED_WITHIN;
use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use fakes::Deadline;
use fakes::clock::FakeClock;
use serde_json::{Value, json};

use super::*;
use crate::fake::{FakeSession, FakeStarter, status, status_line};
use crate::testkit::{args, await_scanner, await_true, id, new_feed, start, stop_within};

/// One named deadline per wait: the feed answers before it.
const DEADLINE: Duration = Duration::from_secs(10);

/// A shutdown handle for a subscriber on `writer`: its own clone, so
/// cleanup never clones at the moment it runs.
fn closer_for(writer: &UnixStream) -> Closer {
    Closer {
        stream: writer.try_clone().unwrap(),
        web: None,
    }
}

/// `wall()` on a fake clock nobody advanced, in milliseconds.
const WALL: u64 = 1_700_000_000_000;

struct Temp {
    dir: PathBuf,
    #[expect(dead_code, reason = "Drop removes the directory")]
    held: fakes::TempDir,
}

impl Temp {
    fn new() -> Self {
        let (held, dir) = crate::testkit::with_run("hf");
        support::private_fs::normalize_private_dir(&dir).unwrap();
        support::private_fs::normalize_private_dir(&dir.join("run")).unwrap();
        Self { dir, held }
    }

    /// Session `n`'s directory in `project`, its log ending in `last`.
    fn session(&self, n: u64, project: &str, last: &str) -> String {
        let id = id(n);
        let dir = log::session_dir(
            &self.dir,
            project,
            &SessionId::parse((id.clone()).as_str()).expect("canonical session ID"),
        );
        fs::create_dir_all(&dir).unwrap();
        let log = format!("{{\"kind\":\"session_started\"}}\n{{\"kind\":\"{last}\"}}\n");
        fs::write(dir.join("events.jsonl"), log).unwrap();
        id
    }

    fn rows(&self) -> Vec<Value> {
        fs::read_to_string(self.dir.join("recent.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn append(&self, row: &Value) {
        let row: RecentRow = serde_json::from_value(row.clone()).unwrap();
        recent::append(&self.dir, &row).unwrap();
    }
}

/// A row for session `n` as JSON.
fn row(n: u64, project: &str, how: &str, state: Option<&str>) -> Value {
    let mut row = json!({
        "session_id": id(n), "ts": n, "project": project, "workspace": "/w",
        "name": "n", "how": how,
    });
    if let Some(state) = state {
        row["status"] = status("n", "/w", state, None);
    }
    row
}

/// A feed subscriber's far end: lines read under [`DEADLINE`].
struct Sub {
    id: u64,
    read: BufReader<UnixStream>,
}

impl Sub {
    fn new(feed: &Feed) -> Self {
        let (a, b) = UnixStream::pair().unwrap();
        b.set_read_timeout(Some(DEADLINE)).unwrap();
        let closer = closer_for(&a);
        let id = feed.subscribe(Arc::new(Mutex::new(a)), closer).unwrap();
        Self {
            id,
            read: BufReader::new(b),
        }
    }

    fn raw(&mut self, what: &str) -> String {
        let mut text = String::new();
        self.read
            .read_line(&mut text)
            .unwrap_or_else(|_| panic!("never received {what}"));
        assert!(!text.is_empty(), "the feed closed before {what}");
        text
    }

    fn next(&mut self, what: &str) -> Value {
        serde_json::from_str(&self.raw(what)).unwrap()
    }

    /// The next line, which must be `session_left` for `id` with `how`.
    fn left(&mut self, id: &str, how: &str) {
        let line = self.next("session_left");
        assert_eq!(line["kind"], "session_left", "{line}");
        assert_eq!(line["payload"], json!({"session_id": id, "how": how}));
        assert!(line.get("session_id").is_none());
        assert_eq!(line["schema_version"], 1);
        assert_eq!(line["ts"], WALL);
    }
}

/// Drops attention listener `id` on a thread and receives its return
/// under [`DEADLINE`]: joining its writer blocks.
#[track_caller]
fn unlisten_within(feed: &Arc<Feed>, id: u64) {
    let (done_tx, done_rx) = mpsc::channel();
    let ending = Arc::clone(feed);
    thread::spawn(move || {
        ending.attention.unlisten(id);
        done_tx.send(()).unwrap_or(());
    });
    assert!(
        Deadline::after(DEADLINE).recv(&done_rx).is_ok(),
        "unlisten returns"
    );
}

fn entry_of(feed: &Feed, id: &str) -> Option<&'static str> {
    lock(&feed.state).entries.get(id).map(|entry| match entry {
        Entry::Running(_) => "running",
        Entry::Left(_, Left::Exited) => "exited",
        Entry::Left(_, Left::Crashed) => "crashed",
    })
}

/// Advances to the scanner's next scan at the clock's now plus `RUN_SCAN`;
/// fails inside the helper when the started scanner is not parked there.
fn advance_to_scan(feed: &Feed, clock: &FakeClock) {
    let scanner = lock(&feed.scanner)
        .as_ref()
        .expect("the feed is started")
        .thread()
        .id();
    clock.advance_when_parked(
        Some(clock.now() + RUN_SCAN),
        Some(scanner),
        RUN_SCAN,
        &Deadline::after(DEADLINE),
    );
}

/// A running session `id` saying `state`; its status line.
fn running(temp: &Temp, id: &str, state: &str) -> (FakeSession, String) {
    let session = FakeSession::bind(&temp.dir, id);
    let line = status_line(id, &status("n", "/w", state, None));
    session.say(&line);
    (session, line)
}

#[test]
fn the_summary_subscribe_is_the_documented_line() {
    use std::os::unix::net::UnixListener;

    let temp = Temp::new();
    let (feed, _) = new_feed(&temp.dir);
    // Two sessions: one that is followed already is not followed again.
    let listeners =
        [id(1), id(2)].map(|id| UnixListener::bind(temp.dir.join("run").join(id)).unwrap());
    // The receive runs on a thread: a follow that never connects or
    // sends leaves the bounded wait below to fail, not a blocked test.
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut texts = Vec::new();
        for listener in listeners {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut read = BufReader::new(stream);
            let mut text = String::new();
            if read.read_line(&mut text).is_err() {
                return;
            }
            texts.push(text);
        }
        tx.send(texts).unwrap_or(());
    });
    feed.follow(id(1));
    feed.follow(id(2));
    let texts = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .expect("the hub to send two subscribes");
    assert_eq!(texts.len(), 2);
    let mut got = Vec::new();
    for text in &texts {
        let line: Value = serde_json::from_str(text).unwrap();
        assert_eq!(line["command"], "subscribe");
        assert_eq!(line["args"], json!({"level": "summary"}));
        let sub = line["id"].as_str().unwrap().to_owned();
        assert!(sub.starts_with("c_hub_feed_"), "{line}");
        got.push(sub);
    }
    assert_ne!(got[0], got[1], "two follows use different command ids");
    stop_within(&feed);
}

#[test]
fn a_running_session_is_found_at_start_and_its_status_relayed_byte_for_byte() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    let id = temp.session(1, "p", "turn_completed");
    let (session, line) = running(&temp, &id, "idle");
    let mut sub = Sub::new(&feed);
    start(&feed, &clock);
    assert!(session.await_subscribed(1, DEADLINE));
    assert_keepers_empty(&mut sub);
    assert_eq!(sub.raw("the session's status"), line);
    assert_eq!(entry_of(&feed, &id), Some("running"));
    stop_within(&feed);
}

#[test]
fn a_socket_that_appears_after_start_is_found_after_one_scan() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    start(&feed, &clock);
    let id = temp.session(1, "p", "turn_completed");
    let (session, line) = running(&temp, &id, "idle");
    let mut sub = Sub::new(&feed);
    // Exactly one period: the scan is due at, not after, it.
    advance_to_scan(&feed, &clock);
    assert!(session.await_subscribed(1, DEADLINE));
    assert_keepers_empty(&mut sub);
    assert_eq!(sub.raw("the late session's status"), line);
    stop_within(&feed);
}

#[test]
fn a_name_that_is_not_a_session_id_is_never_connected() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    let hub = FakeSession::bind(&temp.dir, "hub");
    let id = temp.session(1, "p", "turn_completed");
    let (session, _) = running(&temp, &id, "idle");
    start(&feed, &clock);
    assert!(session.await_subscribed(1, DEADLINE));
    // The scan that found the session is complete: `hub` was skipped.
    assert!(!lock(&feed.state).tracked.contains_key("hub"));
    assert!(!hub.await_subscribed(1, Duration::ZERO));
    stop_within(&feed);
}

#[test]
fn a_delegate_never_reaches_a_subscriber_and_is_not_connected_again() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    let delegate = id(9);
    let child = FakeSession::bind(&temp.dir, &delegate);
    child.say(&status_line(
        &delegate,
        &status("d", "/w", "idle", Some(&id(1))),
    ));
    let top = temp.session(1, "p", "turn_completed");
    let (session, first) = running(&temp, &top, "idle");
    let mut sub = Sub::new(&feed);
    start(&feed, &clock);
    let marked = Arc::clone(&feed);
    let named = delegate.clone();
    await_true("the delegate to be marked", move || {
        lock(&marked.state).delegates.contains(&named)
    });
    assert!(!lock(&feed.state).tracked.contains_key(&delegate));
    let second = status_line(&top, &status("n2", "/w", "idle", None));
    session.say(&second);
    assert_keepers_empty(&mut sub);
    assert_eq!(sub.raw("the top-level status"), first);
    assert_eq!(sub.raw("the top-level change"), second);
    // A later scan leaves the delegate alone.
    advance_to_scan(&feed, &clock);
    await_scanner(&clock);
    assert!(!child.await_subscribed(2, Duration::ZERO));
    assert_eq!(entry_of(&feed, &delegate), None);
    stop_within(&feed);
}

/// The snapshot's closing keepers line, empty: no probe is set in
/// these tests (`docs/events.md`, "Hub feed").
fn assert_keepers_empty(sub: &mut Sub) {
    let line = sub.next("the keepers line");
    assert_eq!(line["kind"], "keepers");
    assert_eq!(line["payload"], json!({"keepers": []}));
}

/// Runs session 1 to its socket's close, its log ending in `last` and its
/// status in `state`; returns the `how` of its `session_left`.
fn leave(
    temp: &Temp,
    last: &str,
    state: &str,
    killed: bool,
) -> (Arc<Feed>, Arc<FakeClock>, Sub, String) {
    let (feed, clock) = new_feed(&temp.dir);
    let id = temp.session(1, "p", last);
    let (session, line) = running(temp, &id, state);
    let mut sub = Sub::new(&feed);
    start(&feed, &clock);
    assert_keepers_empty(&mut sub);
    assert_eq!(sub.raw("the status"), line);
    if killed {
        session.kill();
    } else {
        session.close();
    }
    let left = sub.next("session_left");
    assert_eq!(left["kind"], "session_left");
    assert_eq!(left["payload"]["session_id"], id.as_str());
    let how = left["payload"]["how"].as_str().unwrap().to_owned();
    (feed, clock, sub, how)
}

#[test]
fn a_log_ending_in_fiber_exited_is_exited_and_the_session_leaves_the_feed() {
    let temp = Temp::new();
    let (feed, _, _sub, how) = leave(&temp, "fiber_exited", "idle", false);
    assert_eq!(how, "exited");
    assert_eq!(entry_of(&feed, &id(1)), None);
    assert!(temp.rows().is_empty(), "the session appends its own row");
    stop_within(&feed);
}

#[test]
fn a_log_ending_in_rewound_is_exited() {
    let temp = Temp::new();
    let (feed, _, _sub, how) = leave(&temp, "rewound", "idle", false);
    assert_eq!(how, "exited");
    assert_eq!(entry_of(&feed, &id(1)), None);
    stop_within(&feed);
}

#[test]
fn any_other_last_line_is_crashed_with_a_row_and_the_session_stays() {
    let temp = Temp::new();
    let (feed, _, _sub, how) = leave(&temp, "turn_completed", "idle", true);
    assert_eq!(how, "crashed");
    assert_eq!(entry_of(&feed, &id(1)), Some("crashed"));
    let rows = temp.rows();
    assert_eq!(rows.len(), 1);
    let row = rows.first().unwrap();
    assert_eq!(row["session_id"], id(1).as_str());
    assert_eq!(row["how"], "crashed");
    assert_eq!(row["project"], "p");
    assert_eq!(row["workspace"], "/w");
    assert_eq!(row["name"], "n");
    assert_eq!(row["ts"], WALL);
    assert_eq!(row["status"]["state"], "idle");
    // A fresh subscriber is sent the crashed session first.
    let mut fresh = Sub::new(&feed);
    assert_eq!(fresh.next("the crashed status")["kind"], "session_status");
    fresh.left(&id(1), "crashed");
    stop_within(&feed);
}

#[test]
fn a_session_that_exits_waiting_stays_in_the_feed() {
    let temp = Temp::new();
    let (feed, _, _sub, how) = leave(&temp, "fiber_exited", "waiting", false);
    assert_eq!(how, "exited");
    assert_eq!(entry_of(&feed, &id(1)), Some("exited"));
    assert!(temp.rows().is_empty());
    let mut fresh = Sub::new(&feed);
    let line = fresh.next("the waiting status");
    assert_eq!(line["payload"]["state"], "waiting");
    fresh.left(&id(1), "exited");
    stop_within(&feed);
}

#[test]
fn a_session_whose_directory_is_gone_exited_and_leaves_nothing() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    let id = temp.session(1, "p", "turn_completed");
    let dir = feed.directory(&id).unwrap().1;
    let (session, line) = running(&temp, &id, "waiting");
    let mut sub = Sub::new(&feed);
    start(&feed, &clock);
    assert_keepers_empty(&mut sub);
    assert_eq!(sub.raw("the status"), line);
    fs::remove_dir_all(dir).unwrap();
    session.kill();
    sub.left(&id, "exited");
    let forgot = sub.next("session_deleted");
    assert_eq!(forgot["kind"], "session_deleted", "{forgot}");
    assert_eq!(forgot["payload"], json!({"session_id": id, "project": "p"}));
    assert_eq!(entry_of(&feed, &id), None);
    assert!(temp.rows().is_empty());
    stop_within(&feed);
}

#[test]
fn a_session_that_never_sent_a_status_gets_no_session_left() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    let quiet = temp.session(1, "p", "fiber_exited");
    let silent = FakeSession::bind(&temp.dir, &quiet);
    let mut sub = Sub::new(&feed);
    start(&feed, &clock);
    assert!(silent.await_subscribed(1, DEADLINE));
    silent.close();
    let watched = Arc::clone(&feed);
    let named = quiet.clone();
    await_true("the quiet session to be dropped", move || {
        !lock(&watched.state).tracked.contains_key(&named)
    });
    let other = temp.session(2, "p", "turn_completed");
    let (_session, line) = running(&temp, &other, "idle");
    advance_to_scan(&feed, &clock);
    assert_keepers_empty(&mut sub);
    assert_eq!(sub.raw("the next session's status"), line);
    stop_within(&feed);
}

#[test]
fn a_crashed_session_that_comes_back_is_running_again() {
    let temp = Temp::new();
    let (feed, clock, mut sub, how) = leave(&temp, "turn_completed", "idle", true);
    assert_eq!(how, "crashed");
    let id = id(1);
    fs::remove_file(temp.dir.join("run").join(&id)).unwrap();
    let back = FakeSession::bind(&temp.dir, &id);
    let line = status_line(&id, &status("again", "/w", "idle", None));
    back.say(&line);
    advance_to_scan(&feed, &clock);
    assert!(back.await_subscribed(1, DEADLINE));
    assert_eq!(sub.raw("the resumed status"), line);
    assert_eq!(entry_of(&feed, &id), Some("running"));
    let refused = feed.dismiss(&args(json!({"session": id}))).unwrap_err();
    assert_eq!(refused.code, ErrorCode::StaleRequest);
    stop_within(&feed);
}

#[test]
fn a_dead_or_slow_subscriber_does_not_stop_a_live_one() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    let id = temp.session(1, "p", "turn_completed");
    let session = FakeSession::bind(&temp.dir, &id);
    // Never read: its socket buffer fills and its writer blocks.
    let (slow, slow_far) = UnixStream::pair().unwrap();
    let slow_closer = closer_for(&slow);
    feed.subscribe(Arc::new(Mutex::new(slow)), slow_closer)
        .unwrap();
    // Gone: its writes fail.
    let (dead, dead_far) = UnixStream::pair().unwrap();
    drop(dead_far);
    let dead_closer = closer_for(&dead);
    feed.subscribe(Arc::new(Mutex::new(dead)), dead_closer)
        .unwrap();
    let mut live = Sub::new(&feed);
    start(&feed, &clock);
    assert_keepers_empty(&mut live);
    assert!(session.await_subscribed(1, DEADLINE));
    let name = "x".repeat(2_000);
    let count = 1_000;
    for n in 0..count {
        session.say(&status_line(
            &id,
            &status(&format!("{n}:{name}"), "/w", "idle", None),
        ));
    }
    for n in 0..count {
        let line = live.next("every status");
        assert!(
            line["payload"]["name"]
                .as_str()
                .unwrap()
                .starts_with(&format!("{n}:")),
            "line {n} in order"
        );
    }
    let live_id = live.id;
    // Under a deadline: ending the live subscriber must never wait on the
    // slow one's blocked writer.
    let (done_tx, done_rx) = mpsc::channel();
    let ending = Arc::clone(&feed);
    thread::spawn(move || {
        ending.unsubscribe(live_id);
        done_tx.send(()).unwrap_or(());
    });
    assert!(
        Deadline::after(DEADLINE).recv(&done_rx).is_ok(),
        "unsubscribe returns"
    );
    // The sole subscriber is gone: its far end reads EOF, not a line.
    let mut buf = [0; 1];
    assert_eq!(
        live.read.read(&mut buf).unwrap(),
        0,
        "the live side sees EOF"
    );
    drop(slow_far);
    stop_within(&feed);
}

#[test]
fn a_stalled_subscriber_is_dropped_at_the_bound_and_a_live_one_keeps_every_line() {
    let temp = Temp::new();
    let (feed, _) = new_feed(&temp.dir);
    // Stalled: the test holds the writer mutex before subscribing, so the
    // writer thread can never dequeue.
    let (stalled, mut stalled_far) = UnixStream::pair().unwrap();
    stalled_far.set_read_timeout(Some(DEADLINE)).unwrap();
    let stalled_closer = closer_for(&stalled);
    let kept = Arc::new(Mutex::new(stalled));
    let guard = kept.lock().unwrap();
    let stalled_id = feed.subscribe(Arc::clone(&kept), stalled_closer).unwrap();
    // Live: drains each line before the next broadcast, in order.
    let mut live = Sub::new(&feed);
    assert_keepers_empty(&mut live);
    let count = crate::feed::QUEUE + 2;
    for n in 0..count {
        let session = id(n as u64);
        let line = status_line(&session, &status("n", "/w", "streaming", None));
        assert!(
            feed.on_line(&session, 0, line.as_bytes(), None),
            "the code path takes every change"
        );
        let got = live.next("every status");
        assert_eq!(got["session_id"], json!(session), "line {n} in order");
    }
    // The bound fired while the mutex was still held: the stalled
    // registration is gone and the live one is retained.
    drop(guard);
    // The overflow shut the stalled connection both ways: EOF, not a line.
    let mut buf = [0; 1];
    assert_eq!(
        stalled_far.read(&mut buf).unwrap(),
        0,
        "the stalled side sees EOF"
    );
    // Unsubscribing the removed id is a no-op, and stop joins the retired
    // writer: no Arc survives it.
    feed.unsubscribe(stalled_id);
    stop_within(&feed);
    assert_eq!(Arc::strong_count(&kept), 1, "the writer ended and joined");
}

#[test]
fn an_oversized_snapshot_arrives_whole_before_later_changes() {
    let temp = Temp::new();
    let (feed, _) = new_feed(&temp.dir);
    // QUEUE+5 running sessions: far more lines than any queue could hold
    // one by one, each with a distinct session.
    let count = crate::feed::QUEUE + 5;
    let mut sessions = Vec::with_capacity(count);
    for n in 0..count {
        let session = id(n as u64);
        let line = status_line(&session, &status("n", "/w", "streaming", None));
        assert!(feed.on_line(&session, 0, line.as_bytes(), None));
        sessions.push(session);
    }
    // Subscribe while the writer cannot dequeue: the whole snapshot must
    // arrive as one queue item.
    let (writer, far) = UnixStream::pair().unwrap();
    far.set_read_timeout(Some(DEADLINE)).unwrap();
    let closer = closer_for(&writer);
    let writer = Arc::new(Mutex::new(writer));
    let guard = writer.lock().unwrap();
    feed.subscribe(Arc::clone(&writer), closer).unwrap();
    drop(guard);
    // Every status exactly once, in map order, under one deadline for
    // the whole snapshot.
    let mut read = BufReader::new(far);
    for (n, session) in sessions.iter().enumerate() {
        let mut text = String::new();
        read.read_line(&mut text)
            .unwrap_or_else(|_| panic!("never received snapshot line {n}"));
        let line: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            line["session_id"],
            json!(session),
            "snapshot line {n} in order"
        );
    }
    // The snapshot closes with the keepers line; a later change
    // follows it (`docs/events.md`, "Hub feed").
    {
        let mut text = String::new();
        read.read_line(&mut text)
            .unwrap_or_else(|_| panic!("never received the keepers line"));
        let line: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(line["kind"], "keepers");
        assert_eq!(line["payload"], json!({"keepers": []}));
    }
    let later = id(count as u64);
    let line = status_line(&later, &status("n", "/w", "streaming", None));
    feed.on_line(&later, 0, line.as_bytes(), None);
    let mut text = String::new();
    read.read_line(&mut text).expect("the later change");
    let line: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(line["session_id"], json!(later));
    stop_within(&feed);
}

#[test]
fn each_subscriber_gets_its_own_id_and_unsubscribe_ends_only_that_one() {
    let temp = Temp::new();
    let (feed, _) = new_feed(&temp.dir);
    let mut first = Sub::new(&feed);
    let mut second = Sub::new(&feed);
    assert_eq!((first.id, second.id), (1, 2));
    assert_keepers_empty(&mut first);
    assert_keepers_empty(&mut second);
    let (done_tx, done_rx) = mpsc::channel();
    let ending = Arc::clone(&feed);
    let id = second.id;
    thread::spawn(move || {
        ending.unsubscribe(id);
        done_tx.send(()).unwrap_or(());
    });
    assert!(
        Deadline::after(DEADLINE).recv(&done_rx).is_ok(),
        "unsubscribe returns"
    );
    // The removed subscriber is gone: its far end reads EOF, not a line.
    let mut buf = [0; 1];
    assert_eq!(
        second.read.read(&mut buf).unwrap(),
        0,
        "the removed side sees EOF"
    );
    // The live subscriber still receives: one valid line through the code
    // path reaches it.
    let session = crate::testkit::id(3);
    let line = status_line(&session, &status("n", "/w", "streaming", None));
    assert!(
        feed.on_line(&session, 0, line.as_bytes(), None),
        "the code path takes the change"
    );
    assert_eq!(
        first.next("the live subscriber's line")["session_id"],
        json!(session)
    );
    stop_within(&feed);
}

#[test]
fn a_scan_skips_followed_sessions_and_delegates() {
    let temp = Temp::new();
    let (feed, _) = new_feed(&temp.dir);
    let names = BTreeSet::from([id(1), id(2), id(3)]);
    let mut state = lock(&feed.state);
    let (followed, _far) = UnixStream::pair().unwrap();
    let (_reader, stop) = support::stoppable::reader(followed.try_clone().unwrap()).unwrap();
    state.tracked.insert(
        id(1),
        Tracked {
            stream: followed,
            stop,
            closing: false,
            serial: 0,
            run: None,
        },
    );
    state.delegates.insert(id(2));
    assert_eq!(state.fresh(&names), [id(3)]);
}

#[test]
fn a_snapshot_sends_left_sessions_before_running_ones() {
    let temp = Temp::new();
    // The running session sorts first, so order is not the map's.
    let live = temp.session(1, "p", "turn_completed");
    let crashed = temp.session(2, "p", "turn_completed");
    temp.append(&row(2, "p", "crashed", Some("idle")));
    let (feed, clock) = new_feed(&temp.dir);
    let (_session, line) = running(&temp, &live, "idle");
    start(&feed, &clock);
    let watched = Arc::clone(&feed);
    let named = live.clone();
    await_true("the live session to be running", move || {
        entry_of(&watched, &named) == Some("running")
    });
    let mut sub = Sub::new(&feed);
    let first = sub.next("the crashed status");
    assert_eq!(first["kind"], "session_status");
    assert_eq!(first["session_id"], crashed.as_str());
    assert_eq!(first["ts"], 2);
    sub.left(&crashed, "crashed");
    assert_eq!(sub.raw("the running status"), line);
    assert_keepers_empty(&mut sub);
    stop_within(&feed);
}

#[test]
fn start_seeds_crashed_and_waiting_sessions_but_not_running_or_gone_ones() {
    let temp = Temp::new();
    temp.session(1, "p", "turn_completed");
    temp.append(&row(1, "p", "crashed", Some("idle")));
    temp.session(2, "p", "fiber_exited");
    temp.append(&row(2, "p", "exited", Some("waiting")));
    temp.append(&row(3, "p", "crashed", Some("idle")));
    temp.session(4, "p", "turn_completed");
    temp.append(&row(4, "p", "crashed", Some("idle")));
    temp.session(5, "p", "fiber_exited");
    temp.append(&row(5, "p", "exited", Some("idle")));
    temp.session(6, "p", "turn_completed");
    temp.append(&row(6, "p", "crashed", None));
    let (feed, clock) = new_feed(&temp.dir);
    // Running: its socket accepts, so it is not seeded.
    let alive = FakeSession::bind(&temp.dir, &id(4));
    feed.start();
    assert_eq!(entry_of(&feed, &id(1)), Some("crashed"));
    assert_eq!(entry_of(&feed, &id(2)), Some("exited"));
    assert_eq!(entry_of(&feed, &id(3)), None);
    assert_eq!(entry_of(&feed, &id(5)), None);
    // With no status there is nothing to send.
    assert_eq!(entry_of(&feed, &id(6)), None);
    await_scanner(&clock);
    // The running one sent no status, so it is in no entry at all.
    assert!(alive.await_subscribed(1, DEADLINE));
    assert_eq!(entry_of(&feed, &id(4)), None);
    let mut sub = Sub::new(&feed);
    assert_eq!(sub.next("the first seed")["session_id"], id(1).as_str());
    sub.left(&id(1), "crashed");
    assert_eq!(sub.next("the second seed")["payload"]["state"], "waiting");
    sub.left(&id(2), "exited");
    stop_within(&feed);
}

#[test]
fn start_leaves_archived_crashes_and_waiting_exits_unseeded() {
    let temp = Temp::new();
    temp.session(1, "p", "turn_completed");
    let mut crashed = row(1, "p", "crashed", Some("idle"));
    crashed["archived"] = true.into();
    temp.append(&crashed);
    temp.session(2, "p", "fiber_exited");
    let mut waiting = row(2, "p", "exited", Some("waiting"));
    waiting["archived"] = true.into();
    temp.append(&waiting);
    temp.session(3, "p", "turn_completed");
    temp.append(&row(3, "p", "crashed", Some("idle")));
    let (feed, _) = new_feed(&temp.dir);
    feed.start();
    // Archived rows never seed, whatever their exit: only the ordinary
    // crash does.
    assert_eq!(entry_of(&feed, &id(1)), None);
    assert_eq!(entry_of(&feed, &id(2)), None);
    assert_eq!(entry_of(&feed, &id(3)), Some("crashed"));
    stop_within(&feed);
}

#[test]
fn dismiss_drops_only_a_crashed_session() {
    let temp = Temp::new();
    let (feed, _, _sub, _) = leave(&temp, "turn_completed", "idle", true);
    let crashed = id(1);
    let waiting = temp.session(2, "p", "fiber_exited");
    temp.append(&row(2, "p", "exited", Some("waiting")));
    let (seeded, _) = new_feed(&temp.dir);
    seeded.start();
    assert_eq!(entry_of(&seeded, &waiting), Some("exited"));
    let stale = |feed: &Feed, session: &str| {
        let refused = feed
            .dismiss(&args(json!({ "session": session })))
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::StaleRequest, "{session}");
    };
    stale(&seeded, &waiting);
    stale(&feed, &id(7));
    assert_eq!(feed.dismiss(&args(json!({ "session": crashed }))), Ok(None));
    assert_eq!(entry_of(&feed, &crashed), None);
    stale(&feed, &crashed);
    stop_within(&seeded);
    stop_within(&feed);
}

#[test]
fn dismiss_and_recent_refuse_arguments_that_do_not_fit() {
    let temp = Temp::new();
    let (feed, _) = new_feed(&temp.dir);
    for bad in [
        json!({}),
        json!({"session": 1}),
        json!({"session": "s", "extra": "x"}),
    ] {
        let refused = feed.dismiss(&args(bad.clone())).unwrap_err();
        assert_eq!(refused.code, ErrorCode::InvalidArguments, "{bad}");
    }
    for bad in [
        json!({"before": 1}),
        json!({"project": true}),
        json!({"limit": "x"}),
        json!({"before": id(5)}),
        json!({"archived": 1}),
        json!({"archived": "yes"}),
        json!({"archived": null}),
        json!({"archived": true, "limit": "x"}),
    ] {
        let refused = feed.recent(&args(bad.clone())).unwrap_err();
        assert_eq!(refused.code, ErrorCode::InvalidArguments, "{bad}");
    }
    assert_eq!(
        feed.recent(&Map::new()),
        Ok(Some(json!({"sessions": [], "total": 0})))
    );
}

#[test]
fn recent_answers_a_page_without_running_sessions() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    for n in 1..=3 {
        let project = if n == 2 { "q" } else { "p" };
        temp.session(n, project, "fiber_exited");
        temp.append(&row(n, project, "exited", None));
    }
    // Session 3 runs again.
    let (_session, line) = running(&temp, &id(3), "idle");
    let mut sub = Sub::new(&feed);
    start(&feed, &clock);
    assert_keepers_empty(&mut sub);
    assert_eq!(sub.raw("the running status"), line);
    let ids = |page: Option<Value>| -> Vec<String> {
        page.unwrap()["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["session_id"].as_str().unwrap().to_owned())
            .collect()
    };
    let total = |page: Option<Value>| -> u64 { page.unwrap()["total"].as_u64().unwrap() };
    assert_eq!(ids(feed.recent(&Map::new()).unwrap()), [id(2), id(1)]);
    assert_eq!(total(feed.recent(&Map::new()).unwrap()), 2);
    assert_eq!(
        ids(feed.recent(&args(json!({"project": "p"}))).unwrap()),
        [id(1)]
    );
    assert_eq!(
        total(feed.recent(&args(json!({"project": "p"}))).unwrap()),
        1
    );
    assert_eq!(
        ids(feed.recent(&args(json!({"before": id(2)}))).unwrap()),
        [id(1)]
    );
    stop_within(&feed);
}

#[test]
fn stop_closes_a_stalled_subscriber_at_the_bound() {
    let temp = Temp::new();
    let (feed, _) = new_feed(&temp.dir);
    let (writer, mut far) = UnixStream::pair().unwrap();
    far.set_read_timeout(Some(DEADLINE)).unwrap();
    let closer = closer_for(&writer);
    let kept = Arc::new(Mutex::new(writer));
    let guard = kept.lock().unwrap();
    feed.subscribe(Arc::clone(&kept), closer).unwrap();
    // Past the bound while the writer cannot dequeue: the registration is
    // gone before stop runs, and the overflow shutdown is still pending.
    let line: Line = Arc::from(vec![b'x'; 2_000]);
    let mut closers = Vec::new();
    {
        let mut state = lock(&feed.state);
        for _ in 0..crate::feed::QUEUE + 2 {
            closers.extend(state.fanout.broadcast(&line));
        }
    }
    assert!(!closers.is_empty(), "the bound fired");
    // The overflow shutdown reaches the far end: EOF, not megabytes.
    close_connections(closers, UnixStream::shutdown);
    let mut buf = [0; 1];
    assert_eq!(far.read(&mut buf).unwrap(), 0, "the stalled side sees EOF");
    drop(guard);
    // Stop joins the retired writer: no Arc survives it.
    stop_within(&feed);
    assert_eq!(Arc::strong_count(&kept), 1, "the writer ended and joined");
}

#[test]
fn stop_frees_a_writer_blocked_below_the_cap() {
    let temp = Temp::new();
    let (feed, _) = new_feed(&temp.dir);
    let (writer, mut far) = UnixStream::pair().unwrap();
    far.set_read_timeout(Some(DEADLINE)).unwrap();
    let closer = closer_for(&writer);
    let kept = Arc::new(Mutex::new(writer));
    let guard = kept.lock().unwrap();
    feed.subscribe(Arc::clone(&kept), closer).unwrap();
    // Below the cap: only a few lines wait, but the writer cannot dequeue.
    {
        let line: Line = Arc::from(vec![b'x'; 8]);
        let mut state = lock(&feed.state);
        for _ in 0..10 {
            state.fanout.broadcast(&line);
        }
    }
    let stopping = Arc::clone(&feed);
    let (stopped_tx, stopped_rx) = mpsc::channel();
    thread::spawn(move || {
        stopping.stop();
        stopped_tx.send(()).unwrap_or(());
    });
    // Releasing the mutex lets the writer observe the shutdown: stop
    // returns under its deadline instead of hanging on the blocked writer.
    drop(guard);
    assert!(
        Deadline::after(DEADLINE).recv(&stopped_rx).is_ok(),
        "stop returns"
    );
    // Whatever the writer flushed before observing the shutdown drains
    // first; then EOF proves the shutdown shut the connection.
    let mut buf = [0; 8];
    loop {
        match far.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => panic!("the far end reads to EOF: {error}"),
        }
    }
    assert_eq!(Arc::strong_count(&kept), 1, "the writer ended and joined");
}

#[test]
fn overflow_then_stop_still_frees_the_writer() {
    let temp = Temp::new();
    let (feed, _) = new_feed(&temp.dir);
    let (writer, mut far) = UnixStream::pair().unwrap();
    far.set_read_timeout(Some(DEADLINE)).unwrap();
    let closer = closer_for(&writer);
    let kept = Arc::new(Mutex::new(writer));
    let guard = kept.lock().unwrap();
    feed.subscribe(Arc::clone(&kept), closer).unwrap();
    // Past the bound, but the overflow shutdown has not run yet.
    let line: Line = Arc::from(vec![b'x'; 2_000]);
    let mut closers = Vec::new();
    {
        let mut state = lock(&feed.state);
        for _ in 0..crate::feed::QUEUE + 2 {
            closers.extend(state.fanout.broadcast(&line));
        }
    }
    assert!(!closers.is_empty(), "the bound fired");
    // Stop first: the retained shutdown still frees the writer, without
    // waiting for the overflow hand-off.
    let stopping = Arc::clone(&feed);
    let (stopped_tx, stopped_rx) = mpsc::channel();
    thread::spawn(move || {
        stopping.stop();
        stopped_tx.send(()).unwrap_or(());
    });
    drop(guard);
    assert!(
        Deadline::after(DEADLINE).recv(&stopped_rx).is_ok(),
        "stop returns"
    );
    // The late overflow shutdown is harmless, and the far end reaches EOF
    // past whatever the writer flushed before observing the shutdown.
    close_connections(closers, UnixStream::shutdown);
    let mut buf = [0; 8];
    loop {
        match far.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => panic!("the far end reads to EOF: {error}"),
        }
    }
    assert_eq!(Arc::strong_count(&kept), 1, "the writer ended and joined");
}

#[test]
fn subscribe_after_stop_spawns_no_writer() {
    let temp = Temp::new();
    let (feed, _) = new_feed(&temp.dir);
    stop_within(&feed);
    let (writer, _far) = UnixStream::pair().unwrap();
    let closer = closer_for(&writer);
    assert!(
        feed.subscribe(Arc::new(Mutex::new(writer)), closer)
            .is_none(),
        "a stopped feed subscribes nothing"
    );
    stop_within(&feed);
}

#[test]
fn a_repeated_feed_replaces_the_snapshot_without_a_new_writer() {
    let temp = Temp::new();
    let clock = FakeClock::new();
    let hub: Arc<Hub> = Arc::new(crate::testkit::hub(
        &temp.dir,
        Arc::new(FakeStarter::hang(&temp.dir)),
        Arc::clone(&clock) as Arc<dyn Clock>,
    ));
    let (writer, far) = UnixStream::pair().unwrap();
    far.set_read_timeout(Some(DEADLINE)).unwrap();
    let closer = closer_for(&writer);
    let writer = Arc::new(Mutex::new(writer));
    let mut read = BufReader::new(far.try_clone().unwrap());
    let mut fed = None;
    let args = Map::new();
    on_feed(
        &CommandId("c_feed_1".to_owned()),
        &args,
        &hub,
        &writer,
        &closer,
        &mut fed,
    );
    let first = fed;
    assert_eq!(
        next_line(&mut read, "the first acknowledgement")["kind"],
        "command_accepted"
    );
    assert_eq!(
        next_line(&mut read, "the first snapshot keepers line")["payload"],
        json!({"keepers": []})
    );
    // A session arrives between the two feeds: its change reaches the
    // subscriber at once, and the replacement snapshot carries it again,
    // after the second acknowledgement.
    let session = id(1);
    let line = status_line(&session, &status("n", "/w", "streaming", None));
    hub.feed.on_line(&session, 0, line.as_bytes(), None);
    assert_eq!(
        next_line(&mut read, "the change")["session_id"],
        json!(session)
    );
    on_feed(
        &CommandId("c_feed_2".to_owned()),
        &args,
        &hub,
        &writer,
        &closer,
        &mut fed,
    );
    assert_eq!(fed, first, "the live registration is reused");
    assert_eq!(
        next_line(&mut read, "the second acknowledgement")["kind"],
        "command_accepted"
    );
    assert_eq!(
        next_line(&mut read, "the replacement snapshot")["session_id"],
        json!(session)
    );
    assert_eq!(
        next_line(&mut read, "the replacement keepers line")["payload"],
        json!({"keepers": []})
    );
    assert_eq!(Arc::strong_count(&writer), 2, "the test and its writer");
    // A third feed is still acknowledged: the socket never saw EOF.
    on_feed(
        &CommandId("c_feed_3".to_owned()),
        &args,
        &hub,
        &writer,
        &closer,
        &mut fed,
    );
    assert_eq!(
        next_line(&mut read, "the third acknowledgement")["kind"],
        "command_accepted"
    );
    stop_within(&hub.feed);
}

/// The next line on `read`, parsed.
fn next_line(read: &mut BufReader<UnixStream>, what: &str) -> Value {
    let mut text = String::new();
    read.read_line(&mut text)
        .unwrap_or_else(|_| panic!("never received {what}"));
    assert!(!text.is_empty(), "the feed closed before {what}");
    serde_json::from_str(&text).unwrap()
}

#[test]
fn stop_ends_every_thread_and_records_no_crash() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    let id = temp.session(1, "p", "turn_completed");
    let (_session, line) = running(&temp, &id, "idle");
    let mut sub = Sub::new(&feed);
    start(&feed, &clock);
    assert_keepers_empty(&mut sub);
    assert_eq!(sub.raw("the status"), line);
    // A writer the test keeps a handle on: its thread drops the other.
    let (kept, _kept_far) = UnixStream::pair().unwrap();
    let closer = closer_for(&kept);
    let kept = Arc::new(Mutex::new(kept));
    feed.subscribe(Arc::clone(&kept), closer).unwrap();
    let (tx, rx) = mpsc::channel();
    let stopping = Arc::clone(&feed);
    thread::spawn(move || {
        stopping.stop();
        drop(stopping);
        tx.send(()).unwrap_or(());
    });
    assert!(Deadline::after(DEADLINE).recv(&rx).is_ok(), "stop returns");
    // Joined, not just told to end: the scanner and the summary thread
    // each held the feed, and the writer thread held `kept`.
    assert_eq!(Arc::strong_count(&feed), 1);
    assert_eq!(Arc::strong_count(&kept), 1);
    assert!(temp.rows().is_empty());
    assert_eq!(entry_of(&feed, &id), Some("running"));
    assert!(lock(&feed.state).tracked.is_empty());
    assert!(lock(&feed.scanner).is_none());
    let mut rest = String::new();
    assert_eq!(sub.read.read_line(&mut rest).unwrap(), 0, "{rest}");
    let (other, _far) = UnixStream::pair().unwrap();
    let other_closer = closer_for(&other);
    assert!(
        feed.subscribe(Arc::new(Mutex::new(other)), other_closer)
            .is_none()
    );
}

#[test]
fn stop_returns_when_a_silent_session_stays_open() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    let id = temp.session(1, "p", "turn_completed");
    let (_session, line) = running(&temp, &id, "idle");
    let mut sub = Sub::new(&feed);
    start(&feed, &clock);
    // The status arrived, so the summary reader is tracked and reading.
    assert_keepers_empty(&mut sub);
    assert_eq!(sub.raw("the status"), line);
    let (tx, rx) = mpsc::channel();
    let stopping = Arc::clone(&feed);
    thread::spawn(move || {
        stopping.stop();
        drop(stopping);
        tx.send(()).unwrap_or(());
    });
    assert!(Deadline::after(DEADLINE).recv(&rx).is_ok(), "stop returns");
    // Joined, not just told to end: the summary thread held the feed.
    assert_eq!(Arc::strong_count(&feed), 1);
    assert!(lock(&feed.state).tracked.is_empty());
}

#[test]
fn join_returns_only_after_the_joined_thread_ends() {
    let finished = Arc::new(AtomicBool::new(false));
    let (release_tx, release_rx) = mpsc::channel();
    let worker = thread::spawn({
        let finished = Arc::clone(&finished);
        move || {
            release_rx.recv().unwrap();
            finished.store(true, Ordering::SeqCst);
        }
    });
    // Armed before the joiner spawns: fires when it is inside `join`.
    let (inside_tx, inside_rx) = mpsc::channel();
    pause_join_in_lock(move || {
        inside_tx.send(()).unwrap_or(());
    });
    let (done_tx, done_rx) = mpsc::channel();
    thread::spawn(move || {
        join(worker);
        done_tx.send(()).unwrap_or(());
    });
    // The signal proves the joiner is inside `join`, while the worker
    // is still parked on the release the test holds: a return now means
    // `join` never waited, not slow scheduling.
    Deadline::after(DEADLINE).recv_or_fail(&inside_rx, "the joiner reaches inside join");
    assert!(
        done_rx.try_recv().is_err(),
        "join returns before the joined thread ends"
    );
    release_tx.send(()).unwrap();
    Deadline::after(DEADLINE).recv_or_fail(&done_rx, "join returns after the thread ends");
    assert!(
        finished.load(Ordering::SeqCst),
        "join returns after the thread's last write"
    );
}

#[test]
fn a_keeper_socket_keeps_a_crashed_feed_entry_at_scan_and_start() {
    use std::os::unix::net::UnixListener;
    for started in [false, true] {
        let temp = Temp::new();
        let (feed, clock) = new_feed(&temp.dir);
        let id = temp.session(1, "p", "turn_completed");
        temp.append(&row(1, "p", "crashed", Some("idle")));
        let dir = log::session_dir(
            &temp.dir,
            "p",
            &SessionId::parse((id.clone()).as_str()).expect("canonical session ID"),
        );
        let _held = log::try_hold(&dir).unwrap();
        fs::write(dir.join("session.lock"), "keeper 4242\n").unwrap();
        let listener = UnixListener::bind(temp.dir.join("run").join(&id)).unwrap();
        listener.set_nonblocking(true).unwrap();
        if started {
            start(&feed, &clock);
        } else {
            let payload = serde_json::from_value(status("n", "/w", "idle", None)).unwrap();
            let line = Arc::from(status_line(&id, &status("n", "/w", "idle", None)).into_bytes());
            lock(&feed.state).entries.insert(
                id.clone(),
                Entry::Left(Status { line, payload }, Left::Crashed),
            );
            feed.scan();
        }
        assert_eq!(entry_of(&feed, &id), Some("crashed"));
        assert!(lock(&feed.state).tracked.is_empty());
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        stop_within(&feed);
    }
}

#[test]
fn a_stale_socket_costs_one_directory_lookup_across_three_scans() {
    use std::os::unix::net::UnixListener;

    let temp = Temp::new();
    let (feed, _) = new_feed(&temp.dir);
    // Bound then dropped: the file stays in `run/`, nothing listens.
    UnixListener::bind(temp.dir.join("run").join(id(1))).unwrap();
    for _ in 0..3 {
        feed.scan();
    }
    assert_eq!(
        crate::recent::LOOKUPS.load(Ordering::SeqCst),
        1,
        "the directory is cached even when the socket refuses"
    );
    stop_within(&feed);
}

#[test]
fn a_dead_socket_at_start_is_recorded_crashed() {
    use std::os::unix::net::UnixListener;

    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    let with_status = temp.session(1, "p", "turn_completed");
    let payload = status("n", "/w", "idle", None);
    let line = status_line(&with_status, &payload);
    let dir = log::session_dir(
        &temp.dir,
        "p",
        &SessionId::parse((with_status.clone()).as_str()).expect("canonical session ID"),
    );
    fs::write(
        dir.join("events.jsonl"),
        format!("{{\"kind\":\"session_started\"}}\n{line}{{\"kind\":\"turn_completed\"}}\n"),
    )
    .unwrap();
    let without_status = temp.session(2, "p", "turn_completed");
    let without_status_dir = log::session_dir(
        &temp.dir,
        "p",
        &SessionId::parse((without_status.clone()).as_str()).expect("canonical session ID"),
    );
    let session_started = json!({
        "kind": "session_started",
        "session_id": without_status.as_str(),
        "ts": 0,
        "schema_version": contract::SCHEMA_VERSION,
        "seq": 0,
        "payload": {"workspace": "/startup-workspace"}
    });
    let turn_started = json!({
        "kind": "turn_started",
        "session_id": without_status.as_str(),
        "ts": 1,
        "schema_version": contract::SCHEMA_VERSION,
        "seq": 1,
        "payload": {"input": [{"type": "message", "source": "driver", "content": [{"type": "text", "text": "word ".repeat(1_000)}]}]}
    });
    let turn_completed = json!({
        "kind": "turn_completed",
        "session_id": without_status.as_str(),
        "ts": 2,
        "schema_version": contract::SCHEMA_VERSION,
        "seq": 2,
        "payload": {}
    });
    fs::write(
        without_status_dir.join("events.jsonl"),
        format!("{session_started}\n{turn_started}\n{turn_completed}\n"),
    )
    .unwrap();
    let sockets = [&with_status, &without_status].map(|id| temp.dir.join("run").join(id));
    for socket in &sockets {
        drop(UnixListener::bind(socket).unwrap());
    }

    let mut sub = Sub::new(&feed);
    start(&feed, &clock);
    assert_keepers_empty(&mut sub);

    let rows = temp.rows();
    assert_eq!(rows.len(), 2, "each refusing socket gets one recent row");
    let row = rows
        .iter()
        .find(|row| row["session_id"] == with_status)
        .expect("the session with a status has a recent row");
    assert_eq!(row["how"], "crashed");
    assert_eq!(row["project"], "p");
    assert_eq!(row["workspace"], "/w");
    assert_eq!(row["name"], "n");
    assert_eq!(row["ts"], WALL);
    assert_eq!(row["status"]["state"], "idle");
    let row = rows
        .iter()
        .find(|row| row["session_id"] == without_status)
        .expect("the session without a status still has a recent row");
    assert_eq!(row["how"], "crashed");
    assert_eq!(row["workspace"], "/startup-workspace");
    assert_eq!(row["name"], format!("{}word…", "word ".repeat(15)));
    assert!(row.get("status").is_none());
    assert_eq!(entry_of(&feed, &with_status), Some("crashed"));
    assert_eq!(entry_of(&feed, &without_status), None);
    sub.left(&with_status, "crashed");
    assert!(sockets.iter().all(|socket| !socket.exists()));
    stop_within(&feed);
}

#[test]
fn a_keeper_refusal_at_start_is_not_recorded_or_published_as_crashed() {
    use std::os::unix::net::UnixListener;

    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    let id = temp.session(1, "p", "turn_completed");
    let payload = status("n", "/w", "idle", None);
    let line = status_line(&id, &payload);
    let dir = log::session_dir(
        &temp.dir,
        "p",
        &SessionId::parse((id.clone()).as_str()).expect("canonical session ID"),
    );
    fs::write(
        dir.join("events.jsonl"),
        format!("{{\"kind\":\"session_started\"}}\n{line}{{\"kind\":\"turn_completed\"}}\n"),
    )
    .unwrap();
    let _held = log::try_hold(&dir).unwrap();
    fs::write(dir.join("session.lock"), "keeper 4242\n").unwrap();
    let socket = temp.dir.join("run").join(&id);
    drop(UnixListener::bind(&socket).unwrap());

    start(&feed, &clock);

    // A fresh snapshot contains only its closing keepers line: no crash
    // status or `session_left` was recorded for the keeper-held socket.
    let mut sub = Sub::new(&feed);
    let line = sub.next("the keeper-only feed snapshot");
    assert_eq!(line["kind"], "keepers");
    assert_eq!(line["payload"], json!({"keepers": []}));
    assert!(
        temp.rows().is_empty(),
        "a keeper refusal adds no recent row"
    );
    assert_eq!(entry_of(&feed, &id), None);
    assert!(socket.exists(), "a keeper refusal keeps its socket");
    stop_within(&feed);
}

#[test]
fn a_refusing_socket_found_after_start_is_kept_for_retry() {
    use std::os::unix::net::UnixListener;

    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    start(&feed, &clock);
    let id = temp.session(1, "p", "turn_completed");
    let socket = temp.dir.join("run").join(&id);
    drop(UnixListener::bind(&socket).unwrap());

    advance_to_scan(&feed, &clock);
    await_scanner(&clock);

    assert!(
        temp.rows().is_empty(),
        "a later refusal is not a crash record"
    );
    assert_eq!(entry_of(&feed, &id), None);
    assert!(
        socket.exists(),
        "a later refusal keeps the socket for retry"
    );
    stop_within(&feed);
}

#[test]
fn a_startup_crash_snapshot_uses_the_last_logged_status() {
    use std::os::unix::net::UnixListener;

    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    let id = temp.session(1, "p", "turn_completed");
    let earlier = status("earlier", "/old", "idle", None);
    let latest = status("latest", "/w", "waiting", None);
    let first_line = status_line(&id, &earlier);
    let last_line = status_line(&id, &latest);
    let dir = log::session_dir(
        &temp.dir,
        "p",
        &SessionId::parse((id.clone()).as_str()).expect("canonical session ID"),
    );
    fs::write(
        dir.join("events.jsonl"),
        format!(
            "{{\"kind\":\"session_started\"}}\n{first_line}{last_line}{{\"kind\":\"turn_completed\"}}\n"
        ),
    )
    .unwrap();
    let socket = temp.dir.join("run").join(&id);
    drop(UnixListener::bind(&socket).unwrap());

    start(&feed, &clock);

    let rows = temp.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["status"]["name"], "latest");
    assert_eq!(rows[0]["status"]["workspace"], "/w");
    assert_eq!(rows[0]["status"]["state"], "waiting");
    let mut sub = Sub::new(&feed);
    let line = sub.next("the crashed session's last status");
    assert_eq!(line["kind"], "session_status");
    assert_eq!(line["session_id"], id);
    assert_eq!(line["payload"]["name"], "latest");
    assert_eq!(line["payload"]["state"], "waiting");
    sub.left(&id, "crashed");
    assert_keepers_empty(&mut sub);
    assert!(!socket.exists());
    stop_within(&feed);
}

#[test]
fn a_refusing_socket_with_an_exit_log_is_not_recorded() {
    use std::os::unix::net::UnixListener;

    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    let id = temp.session(1, "p", "fiber_exited");
    let socket = temp.dir.join("run").join(&id);
    drop(UnixListener::bind(&socket).unwrap());

    start(&feed, &clock);
    assert!(temp.rows().is_empty());
    assert_eq!(entry_of(&feed, &id), None);
    assert!(socket.exists(), "an exited log keeps the retryable socket");
    stop_within(&feed);
}

#[test]
fn a_refusing_socket_with_an_archived_log_is_not_recorded() {
    use std::os::unix::net::UnixListener;

    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    let id = temp.session(1, "p", "archived");
    let socket = temp.dir.join("run").join(&id);
    drop(UnixListener::bind(&socket).unwrap());

    start(&feed, &clock);
    assert!(temp.rows().is_empty());
    assert_eq!(entry_of(&feed, &id), None);
    assert!(
        socket.exists(),
        "an archived log keeps the retryable socket"
    );
    stop_within(&feed);
}

#[test]
fn a_refusing_socket_with_a_gone_directory_is_not_recorded() {
    use std::os::unix::net::UnixListener;

    let temp = Temp::new();
    let (feed, _) = new_feed(&temp.dir);
    let id = temp.session(1, "p", "turn_completed");
    let dir = feed.directory(&id).unwrap().1;
    fs::remove_dir_all(&dir).unwrap();
    let socket = temp.dir.join("run").join(&id);
    drop(UnixListener::bind(&socket).unwrap());

    feed.follow(id.clone());

    assert!(temp.rows().is_empty());
    assert_eq!(entry_of(&feed, &id), None);
    assert!(socket.exists());
    stop_within(&feed);
}

#[test]
fn a_missing_socket_is_not_recorded_as_crashed() {
    let temp = Temp::new();
    let (feed, _) = new_feed(&temp.dir);
    let id = temp.session(1, "p", "turn_completed");

    feed.follow(id.clone());

    assert!(temp.rows().is_empty());
    assert_eq!(entry_of(&feed, &id), None);
    stop_within(&feed);
}

#[test]
fn a_live_crash_is_not_recorded_again_when_its_socket_refuses() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    let id = temp.session(1, "p", "turn_completed");
    let (session, line) = running(&temp, &id, "idle");
    let mut sub = Sub::new(&feed);
    start(&feed, &clock);
    assert_keepers_empty(&mut sub);
    assert_eq!(sub.raw("the session's status"), line);

    session.kill();
    sub.left(&id, "crashed");
    let socket = temp.dir.join("run").join(&id);
    assert!(socket.exists(), "a killed session leaves its socket path");
    assert_eq!(temp.rows().len(), 1);

    feed.scan();

    assert_eq!(temp.rows().len(), 1, "the same death is recorded once");
    assert_eq!(entry_of(&feed, &id), Some("crashed"));
    assert!(
        socket.exists(),
        "a later refusal keeps the socket for retry"
    );
    stop_within(&feed);
}

#[test]
fn a_followed_session_looks_up_its_directory_once() {
    let temp = Temp::new();
    let (feed, _) = new_feed(&temp.dir);
    let id = temp.session(1, "p", "turn_completed");
    let (session, _) = running(&temp, &id, "idle");
    feed.follow(id);
    assert!(session.await_subscribed(1, DEADLINE));
    assert_eq!(
        crate::recent::LOOKUPS.load(Ordering::SeqCst),
        1,
        "one lookup per followed session"
    );
    stop_within(&feed);
}

#[test]
fn a_session_without_a_log_still_gets_its_crashed_row() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    let id = id(1);
    // The directory exists but holds no log: the session crashed
    // before writing a line.
    fs::create_dir_all(log::session_dir(
        &temp.dir,
        "p",
        &SessionId::parse((id.clone()).as_str()).expect("canonical session ID"),
    ))
    .unwrap();
    let session = FakeSession::bind(&temp.dir, &id);
    let line = status_line(&id, &status("n", "/w", "idle", None));
    session.say(&line);
    let mut sub = Sub::new(&feed);
    start(&feed, &clock);
    assert_keepers_empty(&mut sub);
    assert_eq!(sub.raw("the session's status"), line);
    session.close();
    sub.left(&id, "crashed");
    let rows = temp.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["how"], "crashed");
    assert_eq!(rows[0]["project"], "p");
    stop_within(&feed);
}

#[test]
fn how_left_names_both_exit_lines() {
    let temp = Temp::new();
    for (last, how) in [
        ("fiber_exited", Left::Exited),
        ("rewound", Left::Exited),
        ("turn_completed", Left::Crashed),
    ] {
        let dir = temp.dir.join(last);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("events.jsonl"),
            format!("{{\"kind\":\"{last}\"}}\n"),
        )
        .unwrap();
        assert_eq!(how_left(&dir), how, "{last}");
    }
    assert_eq!(how_left(&temp.dir.join("none")), Left::Crashed);
}

#[test]
fn a_session_resumed_before_its_end_is_read_is_not_crashed() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    let id = temp.session(1, "p", "fiber_started");
    let (session, line) = running(&temp, &id, "idle");
    let mut sub = Sub::new(&feed);
    start(&feed, &clock);
    assert_keepers_empty(&mut sub);
    assert_eq!(sub.raw("the status"), line);
    // The followed run exits, and the resumed run has written past its
    // `fiber_exited` already.
    let log = log::session_dir(
        &temp.dir,
        "p",
        &SessionId::parse((id.clone()).as_str()).expect("canonical session ID"),
    )
    .join("events.jsonl");
    let mut file = fs::OpenOptions::new().append(true).open(log).unwrap();
    file.write_all(b"{\"kind\":\"fiber_exited\"}\n{\"kind\":\"fiber_started\"}\n")
        .unwrap();
    let back = session.resumed(&temp.dir, &id);
    let again = status_line(&id, &status("again", "/w", "idle", None));
    back.say(&again);
    sub.left(&id, "exited");
    assert!(temp.rows().is_empty());
    advance_to_scan(&feed, &clock);
    assert_eq!(sub.raw("the resumed status"), again);
    stop_within(&feed);
}

#[test]
fn an_exit_line_from_before_the_follow_is_not_the_followed_runs() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    let id = temp.session(1, "p", "fiber_started");
    // The earlier run's exit line is already in the log when the hub
    // follows: only an exit line written after that point ends this run.
    let log = log::session_dir(
        &temp.dir,
        "p",
        &SessionId::parse((id.clone()).as_str()).expect("canonical session ID"),
    )
    .join("events.jsonl");
    fs::write(
        &log,
        "{\"kind\":\"session_started\"}\n{\"kind\":\"fiber_exited\"}\n{\"kind\":\"fiber_started\"}\n",
    )
    .unwrap();
    let (session, line) = running(&temp, &id, "idle");
    let mut sub = Sub::new(&feed);
    start(&feed, &clock);
    assert_keepers_empty(&mut sub);
    assert_eq!(sub.raw("the status"), line);
    // The followed run writes no exit line.
    session.close();
    sub.left(&id, "crashed");
    assert_eq!(entry_of(&feed, &id), Some("crashed"));
    let rows = temp.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["how"], "crashed");
    stop_within(&feed);
}

/// An attention listener's far end: lines read under [`DEADLINE`].
struct Heard {
    id: u64,
    read: BufReader<UnixStream>,
}

impl Heard {
    fn new(feed: &Feed) -> Self {
        let (a, b) = UnixStream::pair().unwrap();
        b.set_read_timeout(Some(DEADLINE)).unwrap();
        let (closer, retired) = (closer_for(&a), closer_for(&a));
        let id = feed
            .attention
            .listen(Arc::new(Mutex::new(a)), closer, retired)
            .unwrap();
        Self {
            id,
            read: BufReader::new(b),
        }
    }

    fn next(&mut self, what: &str) -> Value {
        let mut text = String::new();
        self.read
            .read_line(&mut text)
            .unwrap_or_else(|_| panic!("never received {what}"));
        assert!(!text.is_empty(), "attention closed before {what}");
        serde_json::from_str(&text).unwrap()
    }
}

/// A `session_status` payload with `state`: `since` is explicit because
/// `fake::status` has `since: 1`, before the hub's start, so an `idle`
/// built from it would never be fresh. `"tool"` runs `"shell"`;
/// `"waiting"` carries `request_id` and `summary "run <request>"`.
fn state_of(state: &str, request: &str, since: u64) -> Value {
    let mut payload = status("n", "/w", "idle", None);
    let map = payload.as_object_mut().unwrap();
    map.insert("state".to_owned(), Value::String(state.to_owned()));
    match state {
        "tool" => {
            map.insert("tool".to_owned(), Value::String("shell".to_owned()));
        }
        "waiting" => {
            map.insert(
                "waiting".to_owned(),
                json!({
                    "request_id": request,
                    "kind": "approval",
                    "summary": format!("run {request}"),
                }),
            );
        }
        _ => {}
    }
    map.insert("since".to_owned(), Value::Number(since.into()));
    payload
}

/// A `turn_completed` log line with `ts`.
fn turned(ts: u64) -> String {
    format!("{{\"kind\":\"turn_completed\",\"ts\":{ts}}}\n")
}

impl Temp {
    /// Appends one line to session `n`'s `events.jsonl` in `project`.
    fn log(&self, n: u64, project: &str, line: &str) {
        let log = log::session_dir(
            &self.dir,
            project,
            &SessionId::parse((id(n)).as_str()).expect("canonical session ID"),
        )
        .join("events.jsonl");
        fs::OpenOptions::new()
            .append(true)
            .open(log)
            .unwrap()
            .write_all(line.as_bytes())
            .unwrap();
    }
}

/// Binds session 1's socket: the feed follows it once started.

#[test]
fn waiting_then_a_finished_turn_each_send_one_attention() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    temp.session(1, "p", "turn_completed");
    let heard = Heard::new(&feed);
    let mut heard = heard;
    let session = FakeSession::bind(&temp.dir, &id(1));
    start(&feed, &clock);
    assert!(session.await_subscribed(1, DEADLINE));
    let say = |state: &str, request: &str, since: u64| {
        session.say(&status_line(&id(1), &state_of(state, request, since)));
    };
    say("streaming", "r1", WALL + 1);
    say("waiting", "r1", WALL + 1);
    say("waiting", "r1", WALL + 2);
    say("tool", "r1", WALL + 3);
    say("streaming", "r1", WALL + 4);
    say("idle", "r1", WALL + 5);
    say("idle", "r1", WALL + 5);
    say("waiting", "r2", WALL + 6);
    let waiting = heard.next("the waiting attention");
    assert_eq!(waiting["kind"], "attention");
    assert_eq!(waiting["payload"]["reason"], "waiting");
    assert_eq!(waiting["payload"]["summary"], "run r1");
    assert_eq!(waiting["payload"]["session_id"], id(1).as_str());
    let finished = heard.next("the finished attention");
    assert_eq!(finished["payload"]["reason"], "finished");
    assert!(finished["payload"].get("summary").is_none());
    // The waiting r2 arrives third, so no duplicate finished came first.
    let again = heard.next("the second waiting attention");
    assert_eq!(again["payload"]["reason"], "waiting");
    assert_eq!(again["payload"]["summary"], "run r2");
    unlisten_within(&feed, heard.id);
    stop_within(&feed);
}

#[test]
fn idle_without_a_turn_sends_nothing() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    temp.session(1, "p", "turn_completed");
    let mut heard = Heard::new(&feed);
    let session = FakeSession::bind(&temp.dir, &id(1));
    start(&feed, &clock);
    assert!(session.await_subscribed(1, DEADLINE));
    session.say(&status_line(&id(1), &state_of("idle", "r1", WALL)));
    let mut renamed = state_of("idle", "r1", WALL);
    renamed["name"] = json!("n2");
    session.say(&status_line(&id(1), &renamed));
    session.say(&status_line(&id(1), &state_of("jobs", "r1", WALL)));
    session.say(&status_line(&id(1), &state_of("idle", "r1", WALL)));
    session.say(&status_line(&id(1), &state_of("waiting", "r1", WALL)));
    // The waiting r1 arrives first, so no idle or jobs line sent one.
    let waiting = heard.next("the waiting attention");
    assert_eq!(waiting["payload"]["reason"], "waiting");
    unlisten_within(&feed, heard.id);
    stop_within(&feed);
}

#[test]
fn a_late_reader_still_sends_one_finished_per_turn() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    temp.session(1, "p", "turn_completed");
    let session = FakeSession::bind(&temp.dir, &id(1));
    let say = |state: &str, request: &str, since: u64| {
        session.say(&status_line(&id(1), &state_of(state, request, since)));
    };
    say("streaming", "r1", WALL);
    say("idle", "r1", WALL + 1);
    say("streaming", "r1", WALL + 1);
    say("idle", "r1", WALL + 2);
    say("waiting", "r1", WALL + 2);
    let mut heard = Heard::new(&feed);
    start(&feed, &clock);
    assert!(session.await_subscribed(1, DEADLINE));
    assert_eq!(
        heard.next("the first finished")["payload"]["reason"],
        "finished"
    );
    assert_eq!(
        heard.next("the second finished")["payload"]["reason"],
        "finished"
    );
    // The waiting r1 arrives third, so each turn sent exactly one.
    let waiting = heard.next("the waiting attention");
    assert_eq!(waiting["payload"]["reason"], "waiting");
    unlisten_within(&feed, heard.id);
    stop_within(&feed);
}

#[test]
fn a_turn_that_ended_before_the_hub_followed_is_announced() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    temp.session(1, "p", "session_started");
    temp.log(1, "p", &turned(WALL + 5));
    let mut heard = Heard::new(&feed);
    let session = FakeSession::bind(&temp.dir, &id(1));
    start(&feed, &clock);
    assert!(session.await_subscribed(1, DEADLINE));
    session.say(&status_line(&id(1), &state_of("idle", "r1", WALL + 5)));
    let finished = heard.next("the finished attention");
    assert_eq!(finished["payload"]["reason"], "finished");
    assert_eq!(finished["payload"]["session_id"], id(1).as_str());
    unlisten_within(&feed, heard.id);
    stop_within(&feed);
}

#[test]
fn a_turn_that_ended_before_the_hub_started_is_not() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    temp.session(1, "p", "session_started");
    temp.log(1, "p", &turned(WALL - 1));
    let mut heard = Heard::new(&feed);
    let session = FakeSession::bind(&temp.dir, &id(1));
    start(&feed, &clock);
    assert!(session.await_subscribed(1, DEADLINE));
    session.say(&status_line(&id(1), &state_of("idle", "r1", WALL - 1)));
    session.say(&status_line(&id(1), &state_of("waiting", "r1", WALL)));
    // The waiting r1 arrives first, so the stale idle sent nothing.
    let waiting = heard.next("the waiting attention");
    assert_eq!(waiting["payload"]["reason"], "waiting");
    unlisten_within(&feed, heard.id);
    stop_within(&feed);
}

#[test]
fn a_delegate_never_sends_attention() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    temp.session(9, "p", "session_started");
    temp.log(9, "p", &turned(WALL + 5));
    temp.session(1, "p", "turn_completed");
    let mut heard = Heard::new(&feed);
    let delegate = FakeSession::bind(&temp.dir, &id(9));
    let mut idle = state_of("idle", "r1", WALL + 5);
    idle["parent"] = json!(id(1));
    delegate.say(&status_line(&id(9), &idle));
    let top = FakeSession::bind(&temp.dir, &id(1));
    start(&feed, &clock);
    assert!(top.await_subscribed(1, DEADLINE));
    let marked = Arc::clone(&feed);
    await_true("the delegate to be marked", move || {
        lock(&marked.state).delegates.contains(&id(9))
    });
    top.say(&status_line(&id(1), &state_of("waiting", "r1", WALL)));
    // The top-level waiting arrives first, so the delegate sent nothing.
    let waiting = heard.next("the waiting attention");
    assert_eq!(waiting["payload"]["session_id"], id(1).as_str());
    assert_eq!(waiting["payload"]["reason"], "waiting");
    unlisten_within(&feed, heard.id);
    stop_within(&feed);
}

#[test]
fn a_resumed_session_raising_its_request_again_is_not_announced_but_its_turn_end_is() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    temp.session(1, "p", "fiber_exited");
    let mut heard = Heard::new(&feed);
    let session = FakeSession::bind(&temp.dir, &id(1));
    start(&feed, &clock);
    assert!(session.await_subscribed(1, DEADLINE));
    session.say(&status_line(&id(1), &state_of("waiting", "r1", WALL)));
    assert_eq!(
        heard.next("the waiting attention")["payload"]["reason"],
        "waiting"
    );
    session.close();
    let back = session.resumed(&temp.dir, &id(1));
    back.say(&status_line(&id(1), &state_of("waiting", "r1", WALL)));
    back.say(&status_line(&id(1), &state_of("streaming", "r1", WALL + 8)));
    back.say(&status_line(&id(1), &state_of("idle", "r1", WALL + 9)));
    let dropped = Arc::clone(&feed);
    await_true("the hub to drop the old run", move || {
        entry_of(&dropped, &id(1)) != Some("running")
    });
    advance_to_scan(&feed, &clock);
    await_scanner(&clock);
    // The finished arrives next, so the repeated waiting r1 sent nothing.
    let finished = heard.next("the finished attention");
    assert_eq!(finished["payload"]["reason"], "finished");
    unlisten_within(&feed, heard.id);
    stop_within(&feed);
}

#[test]
fn a_resumed_run_that_starts_idle_is_not_announced() {
    let temp = Temp::new();
    temp.session(1, "p", "turn_completed");
    temp.append(&row(1, "p", "crashed", Some("streaming")));
    let (feed, clock) = new_feed(&temp.dir);
    let mut heard = Heard::new(&feed);
    let session = FakeSession::bind(&temp.dir, &id(1));
    session.say(&status_line(&id(1), &state_of("idle", "r1", WALL + 7)));
    session.say(&status_line(&id(1), &state_of("waiting", "r1", WALL + 7)));
    start(&feed, &clock);
    advance_to_scan(&feed, &clock);
    assert!(session.await_subscribed(1, DEADLINE));
    // The waiting r1 arrives first, so the idle without a turn sent nothing.
    let waiting = heard.next("the waiting attention");
    assert_eq!(waiting["payload"]["reason"], "waiting");
    unlisten_within(&feed, heard.id);
    stop_within(&feed);
}

#[test]
fn a_listener_added_later_gets_no_replay() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    temp.session(1, "p", "turn_completed");
    let mut first = Heard::new(&feed);
    let session = FakeSession::bind(&temp.dir, &id(1));
    start(&feed, &clock);
    assert!(session.await_subscribed(1, DEADLINE));
    session.say(&status_line(&id(1), &state_of("waiting", "r1", WALL)));
    assert_eq!(
        first.next("the waiting attention")["payload"]["reason"],
        "waiting"
    );
    let mut second = Heard::new(&feed);
    session.say(&status_line(&id(1), &state_of("idle", "r1", WALL + 1)));
    // Each listener's next line is the finished: nothing was replayed.
    assert_eq!(
        second.next("the finished attention")["payload"]["reason"],
        "finished"
    );
    assert_eq!(
        first.next("the finished attention")["payload"]["reason"],
        "finished"
    );
    unlisten_within(&feed, first.id);
    unlisten_within(&feed, second.id);
    stop_within(&feed);
}

#[test]
fn older_lines_after_a_snapshot_are_not_announced_twice() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    temp.session(1, "p", "session_started");
    temp.log(1, "p", &turned(WALL + 5));
    let session = FakeSession::bind(&temp.dir, &id(1));
    let say = |state: &str, request: &str, since: u64| {
        session.say(&status_line(&id(1), &state_of(state, request, since)));
    };
    say("idle", "r1", WALL + 5);
    say("streaming", "r1", WALL + 5);
    say("idle", "r1", WALL + 5);
    say("waiting", "r1", WALL + 5);
    say("streaming", "r1", WALL + 5);
    say("waiting", "r1", WALL + 5);
    say("waiting", "r2", WALL + 5);
    let mut heard = Heard::new(&feed);
    start(&feed, &clock);
    assert!(session.await_subscribed(1, DEADLINE));
    assert_eq!(
        heard.next("the finished attention")["payload"]["reason"],
        "finished"
    );
    let waiting = heard.next("the waiting attention");
    assert_eq!(waiting["payload"]["summary"], "run r1");
    // The waiting r2 arrives third, so neither line was announced twice.
    let again = heard.next("the second waiting attention");
    assert_eq!(again["payload"]["summary"], "run r2");
    unlisten_within(&feed, heard.id);
    stop_within(&feed);
}

#[test]
fn a_resume_that_starts_idle_does_not_announce_a_turn_again() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    temp.session(1, "p", "session_started");
    temp.log(1, "p", &turned(WALL + 5));
    let mut heard = Heard::new(&feed);
    let session = FakeSession::bind(&temp.dir, &id(1));
    start(&feed, &clock);
    assert!(session.await_subscribed(1, DEADLINE));
    session.say(&status_line(&id(1), &state_of("streaming", "r1", WALL)));
    session.say(&status_line(&id(1), &state_of("idle", "r1", WALL + 5)));
    assert_eq!(
        heard.next("the finished attention")["payload"]["reason"],
        "finished"
    );
    temp.log(1, "p", "{\"kind\":\"fiber_exited\"}\n");
    session.close();
    let back = session.resumed(&temp.dir, &id(1));
    back.say(&status_line(&id(1), &state_of("idle", "r1", WALL + 5)));
    back.say(&status_line(&id(1), &state_of("waiting", "r1", WALL + 5)));
    let dropped = Arc::clone(&feed);
    await_true("the hub to drop the old run", move || {
        entry_of(&dropped, &id(1)) != Some("running")
    });
    advance_to_scan(&feed, &clock);
    await_scanner(&clock);
    // The waiting r1 arrives next, so the repeated idle sent nothing.
    let waiting = heard.next("the waiting attention");
    assert_eq!(waiting["payload"]["reason"], "waiting");
    unlisten_within(&feed, heard.id);
    stop_within(&feed);
}

#[test]
fn a_feed_subscriber_alone_gets_no_attention() {
    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    temp.session(1, "p", "turn_completed");
    let session = FakeSession::bind(&temp.dir, &id(1));
    let mut sub = Sub::new(&feed);
    start(&feed, &clock);
    assert!(session.await_subscribed(1, DEADLINE));
    let streaming = status_line(&id(1), &state_of("streaming", "r1", WALL));
    let waiting = status_line(&id(1), &state_of("waiting", "r1", WALL));
    session.say(&streaming);
    session.say(&waiting);
    assert_keepers_empty(&mut sub);
    assert_eq!(sub.raw("the streaming status"), streaming);
    assert_eq!(sub.raw("the waiting status"), waiting);
    stop_within(&feed);
}

/// A session directory holding a two-line log: `session_started`, then
/// `last` as the final line.
fn logged(temp: &Temp, n: u64, last: &Value) -> (String, PathBuf) {
    let session = id(n);
    let dir = log::session_dir(
        &temp.dir,
        "-w-d1bb8ca354673cd5",
        &SessionId::parse((session.clone()).as_str()).expect("canonical session ID"),
    );
    fs::create_dir_all(&dir).unwrap();
    let first = json!({
        "kind": "session_started", "session_id": session, "ts": 1, "schema_version": 1,
        "payload": {"workspace": "/w"},
    });
    fs::write(
        dir.join("events.jsonl"),
        format!(
            "{first}\n{last}\n",
            first = serde_json::to_string(&first).unwrap(),
            last = serde_json::to_string(last).unwrap(),
        ),
    )
    .unwrap();
    (session, dir)
}

fn rewound_last(old: &str, next: &str) -> Value {
    json!({
        "kind": "rewound", "session_id": old, "ts": 2, "schema_version": 1, "seq": 5,
        "payload": {"new_session_id": next, "seq": 3, "jobs": []},
    })
}

#[test]
fn on_rewound_fires_once_for_a_rewound_last_line() {
    let temp = Temp::new();
    let (feed, _clock) = new_feed(&temp.dir);
    let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    assert!(
        feed.on_rewound
            .set(Box::new({
                let seen = Arc::clone(&seen);
                move |from: SessionId, next: SessionId| {
                    seen.lock()
                        .unwrap()
                        .push((from.as_str().to_owned(), next.as_str().to_owned()));
                }
            }))
            .is_ok(),
        "the callback sets"
    );
    let next = id(9);
    let (old, dir) = logged(&temp, 1, &rewound_last(&id(1), &next));
    feed.on_left(&old, 0, Some(("-w-d1bb8ca354673cd5".to_owned(), dir, 0)));
    assert_eq!(
        seen.lock().unwrap().clone(),
        vec![(old, next)],
        "the feed starts the named session once"
    );
}

#[test]
fn on_rewound_ignores_anything_but_a_rewound_last_line() {
    let temp = Temp::new();
    let (feed, _clock) = new_feed(&temp.dir);
    let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    assert!(
        feed.on_rewound
            .set(Box::new({
                let seen = Arc::clone(&seen);
                move |from: SessionId, next: SessionId| {
                    seen.lock()
                        .unwrap()
                        .push((from.as_str().to_owned(), next.as_str().to_owned()));
                }
            }))
            .is_ok(),
        "the callback sets"
    );
    // An exit starts nothing.
    let (exited, exited_dir) = logged(
        &temp,
        1,
        &json!({
            "kind": "fiber_exited", "session_id": id(1),
            "ts": 2, "schema_version": 1, "seq": 5, "payload": {},
        }),
    );
    feed.on_left(
        &exited,
        0,
        Some(("-w-d1bb8ca354673cd5".to_owned(), exited_dir, 0)),
    );
    // A crash starts nothing.
    let (crashed, crashed_dir) = logged(
        &temp,
        2,
        &json!({
            "kind": "turn_completed", "session_id": id(2),
            "ts": 2, "schema_version": 1, "seq": 5, "payload": {},
        }),
    );
    feed.on_left(
        &crashed,
        0,
        Some(("-w-d1bb8ca354673cd5".to_owned(), crashed_dir, 0)),
    );
    // A session with no directory starts nothing.
    feed.on_left(&id(3), 0, None);
    assert!(
        seen.lock().unwrap().is_empty(),
        "only a rewound last line starts a session"
    );
}

fn moved_last(old: &str, next: &str) -> Value {
    json!({
        "kind": "moved", "session_id": old, "ts": 2, "schema_version": 1, "seq": 5,
        "payload": {"new_session_id": next, "seq": 3, "workspace": "/target"},
    })
}

#[test]
fn a_log_ending_in_moved_is_exited() {
    let temp = Temp::new();
    let (feed, _, _sub, how) = leave(&temp, "moved", "idle", false);
    assert_eq!(how, "exited");
    assert_eq!(entry_of(&feed, &id(1)), None);
    stop_within(&feed);
}

#[test]
fn a_moved_session_that_exits_waiting_stays_in_the_feed() {
    let temp = Temp::new();
    let (feed, _, _sub, how) = leave(&temp, "moved", "waiting", false);
    assert_eq!(how, "exited");
    assert_eq!(entry_of(&feed, &id(1)), Some("exited"));
    stop_within(&feed);
}

#[test]
fn on_rewound_fires_once_for_a_moved_last_line() {
    let temp = Temp::new();
    let (feed, _clock) = new_feed(&temp.dir);
    let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    assert!(
        feed.on_rewound
            .set(Box::new({
                let seen = Arc::clone(&seen);
                move |from: SessionId, next: SessionId| {
                    seen.lock()
                        .unwrap()
                        .push((from.as_str().to_owned(), next.as_str().to_owned()));
                }
            }))
            .is_ok(),
        "the callback sets"
    );
    let next = id(9);
    let (old, dir) = logged(&temp, 1, &moved_last(&id(1), &next));
    feed.on_left(&old, 0, Some(("-w-d1bb8ca354673cd5".to_owned(), dir, 0)));
    assert_eq!(
        seen.lock().unwrap().clone(),
        vec![(old, next)],
        "the feed retries the same child once"
    );
}

#[test]
fn a_second_hub_lists_a_session_the_first_hub_already_followed() {
    use std::collections::HashSet;
    use std::io::Write as _;
    use std::os::unix::net::UnixListener;
    use std::sync::Condvar;

    /// A session socket that answers `subscribe` like `Gate`: the first
    /// command id is accepted, a repeated id is rejected
    /// `duplicate_command`, and only accepted connections get status.
    struct Shared {
        ids: HashSet<String>,
        received: Vec<String>,
        writers: Vec<UnixStream>,
        subscribed: usize,
    }

    let temp = Temp::new();
    let id = temp.session(1, "p", "turn_completed");
    let socket = temp.dir.join("run").join(&id);
    let shared: Arc<(Mutex<Shared>, Condvar)> = Arc::new((
        Mutex::new(Shared {
            ids: HashSet::new(),
            received: Vec::new(),
            writers: Vec::new(),
            subscribed: 0,
        }),
        Condvar::new(),
    ));
    let listener = UnixListener::bind(&socket).unwrap();
    let serving = Arc::clone(&shared);
    // Exactly the two follows below connect: each blocking receive runs
    // on a thread, and the test awaits their results with a deadline
    // (`await_subscribed`, `await_received`), so a missing follow fails
    // there instead of blocking the test.
    thread::spawn(move || {
        for _ in 0..2 {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let serving = Arc::clone(&serving);
            thread::spawn(move || {
                let Ok(writer) = stream.try_clone() else {
                    return;
                };
                let mut read = BufReader::new(stream);
                let mut buf = Vec::new();
                // A probe that sends nothing closes; only a subscriber is held.
                match read.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {}
                }
                let text = String::from_utf8_lossy(&buf).into_owned();
                let Some(got) = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|line| line.get("id").cloned())
                    .and_then(|got| got.as_str().map(str::to_owned))
                else {
                    return;
                };
                let mut writer = writer;
                let duplicate = {
                    let (state, grew) = &*serving;
                    let mut state = lock(state);
                    state.received.push(got.clone());
                    let duplicate = !state.ids.insert(got.clone());
                    let ack = if duplicate {
                        json!({
                            "kind": "command_rejected", "ts": 1, "schema_version": 1,
                            "payload": {
                                "code": "duplicate_command",
                                "command_id": got,
                                "message": "A command with this id was already accepted.",
                            },
                        })
                    } else {
                        state.writers.push(writer.try_clone().unwrap());
                        state.subscribed += 1;
                        json!({
                            "kind": "command_accepted", "ts": 1, "schema_version": 1,
                            "payload": { "command_id": got },
                        })
                    };
                    let mut bytes = serde_json::to_vec(&ack).unwrap();
                    bytes.push(b'\n');
                    writer
                        .write_all(&bytes)
                        .and_then(|()| writer.flush())
                        .unwrap_or(());
                    grew.notify_all();
                    duplicate
                };
                let _ = duplicate;
                // Held open, as a live session holds its summary connection:
                // the feed sees no close either way.
                loop {
                    buf.clear();
                    match read.read_until(b'\n', &mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {}
                    }
                }
            });
        }
    });
    let say = |line: &str| {
        let (state, _) = &*shared;
        let state = lock(state);
        for conn in &state.writers {
            let mut conn = conn;
            conn.write_all(line.as_bytes()).unwrap_or(());
        }
    };
    let await_subscribed = |count: usize| {
        let (state, grew) = &*shared;
        let (state, _) = grew
            .wait_timeout_while(lock(state), MUST_SUCCEED_WITHIN, |state| {
                state.subscribed < count
            })
            .unwrap();
        assert!(
            state.subscribed >= count,
            "the session accepted {count} subscribes"
        );
    };
    let await_received = |count: usize| {
        let (state, grew) = &*shared;
        let (state, _) = grew
            .wait_timeout_while(lock(state), MUST_SUCCEED_WITHIN, |state| {
                state.received.len() < count
            })
            .unwrap();
        assert!(
            state.received.len() >= count,
            "the session received {count} subscribes"
        );
    };

    let (first, first_clock) = new_feed(&temp.dir);
    let mut first_sub = Sub::new(&first);
    start(&first, &first_clock);
    await_subscribed(1);
    let line = status_line(&id, &status("n", "/w", "idle", None));
    say(&line);
    assert_keepers_empty(&mut first_sub);
    assert_eq!(first_sub.raw("the session's status"), line);
    assert_eq!(entry_of(&first, &id), Some("running"));

    let (second, second_clock) = new_feed(&temp.dir);
    let mut second_sub = Sub::new(&second);
    start(&second, &second_clock);
    await_received(2);
    let ids = lock(&shared.0).received.clone();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1], "two follows use different command ids");
    let again = status_line(&id, &status("n2", "/w", "idle", None));
    say(&again);
    {
        let watched = Arc::clone(&second);
        let named = id.clone();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            while entry_of(&watched, &named) != Some("running") {
                thread::yield_now();
            }
            tx.send(()).unwrap_or(());
        });
        assert!(
            Deadline::after(MUST_SUCCEED_WITHIN).recv(&rx).is_ok(),
            "the second hub lists the session"
        );
    }
    assert_keepers_empty(&mut second_sub);
    assert_eq!(
        second_sub.raw("the session's status on the second hub"),
        again
    );
    stop_within(&second);
    stop_within(&first);
}

#[test]
fn a_repeated_feed_on_a_stalled_subscriber_shuts_its_connection_and_drops_the_registration() {
    let temp = Temp::new();
    let (feed, _) = new_feed(&temp.dir);
    // Stalled: the test holds the writer mutex before subscribing, so the
    // writer thread can never dequeue.
    let (stalled, stalled_far) = UnixStream::pair().unwrap();
    stalled_far.set_read_timeout(Some(DEADLINE)).unwrap();
    let stalled_closer = closer_for(&stalled);
    let kept = Arc::new(Mutex::new(stalled));
    let guard = kept.lock().unwrap();
    let stalled_id = feed.subscribe(Arc::clone(&kept), stalled_closer).unwrap();
    // A few changes through the code path, so the re-queued snapshot is
    // not empty.
    for n in 0..5u64 {
        let session = id(n);
        let line = status_line(&session, &status("n", "/w", "streaming", None));
        assert!(
            feed.on_line(&session, 0, line.as_bytes(), None),
            "the code path takes every change"
        );
    }
    // Repeated feeds re-queue the snapshot behind its acknowledgement.
    // Each fills one more slot, and the writer is still blocked on the
    // held mutex, so a Full is certain within QUEUE further replaces:
    // every Sent stays queued, and only 1,024 slots exist.
    let mut full = Vec::new();
    for i in 0..crate::feed::QUEUE + 1 {
        let closers = feed.replace_snapshot(stalled_id);
        if !closers.is_empty() {
            full = closers;
            break;
        }
        // Gone would resurrect nothing and DeadWriter would park the
        // handle: neither may happen while the registration is live and
        // its writer only waits on the held mutex. A parked handle would
        // land in the join pool, so its absence pins each replacement as
        // neither Gone (which removes the registration, making the final
        // Full impossible) nor DeadWriter.
        assert!(
            lock(&feed.state).threads.is_empty(),
            "no replacement parked the writer (replace {i})"
        );
    }
    assert_eq!(full.len(), 1, "the full queue hands back its shutdown");
    close_connections(full, UnixStream::shutdown);
    drop(guard);
    // The overflow shut the stalled connection both ways: EOF, not a line.
    let mut buf = [0; 1];
    assert_eq!(
        BufReader::new(stalled_far).read(&mut buf).unwrap(),
        0,
        "the stalled side sees EOF"
    );
    // Unsubscribing the removed id is a no-op, and stop joins the retired
    // writer: no Arc survives it.
    feed.unsubscribe(stalled_id);
    stop_within(&feed);
    assert_eq!(Arc::strong_count(&kept), 1, "the writer ended and joined");
}

/// Asserts no line arrived: the scan published nothing. The caller
/// signals scan completion first (`await_scanner`), so the queue is
/// final; the read itself waits nothing (`docs/testing.md`, "Waits and
/// timeouts"): one nonblocking read, then the blocking deadline back.
fn assert_silent(sub: &mut Sub, what: &str) {
    sub.read.get_mut().set_nonblocking(true).unwrap();
    let mut text = String::new();
    let read = sub.read.read_line(&mut text);
    sub.read.get_mut().set_nonblocking(false).unwrap();
    sub.read.get_mut().set_read_timeout(Some(DEADLINE)).unwrap();
    assert!(
        read.is_err() || text.is_empty(),
        "an unexpected line {what}: {text}"
    );
}

#[test]
fn the_snapshot_ends_with_the_probe_keeper_set() {
    use crate::fake::FakeKeeperProbe;

    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    let probe = Arc::new(FakeKeeperProbe::new(vec![]));
    feed.probe
        .get_or_init(|| Arc::clone(&probe) as Arc<dyn crate::KeeperProbe>);
    let mut sub = Sub::new(&feed);
    start(&feed, &clock);
    // Empty still snapshots: one keepers line, always, even empty
    // (`docs/events.md`, "Hub feed").
    let keepers = sub.next("the empty keepers line");
    assert_eq!(keepers["kind"], "keepers");
    assert_eq!(keepers["payload"], json!({"keepers": []}));
    // A scan publishes the new set, and a later subscriber snapshots
    // it; an unchanged scan publishes nothing (`docs/events.md`,
    // "Hub feed").
    probe.set(vec![
        SessionId::parse((id(1)).as_str()).expect("canonical session ID"),
        SessionId::parse((id(2)).as_str()).expect("canonical session ID"),
    ]);
    advance_to_scan(&feed, &clock);
    let published = sub.next("the published keepers line");
    assert_eq!(published["kind"], "keepers");
    assert_eq!(published["payload"], json!({"keepers": [id(1), id(2)]}));
    let mut late = Sub::new(&feed);
    assert_eq!(
        late.next("the snapshot keepers line")["payload"],
        json!({"keepers": [id(1), id(2)]})
    );
    advance_to_scan(&feed, &clock);
    await_scanner(&clock);
    assert_silent(&mut sub, "the unchanged scan");
    stop_within(&feed);
}

#[test]
fn a_scan_counts_only_confirmed_keepers_never_answer_excluded() {
    use crate::fake::FakeKeeperProbe;

    let temp = Temp::new();
    let (feed, clock) = new_feed(&temp.dir);
    // Accepts and never answers: the probe never confirms it, so no
    // scan counts it.
    let _held = FakeKeeperProbe::hold(
        &temp.dir,
        &SessionId::parse((id(2)).as_str()).expect("canonical session ID"),
    );
    let probe = Arc::new(FakeKeeperProbe::new(vec![
        SessionId::parse((id(1)).as_str()).expect("canonical session ID"),
    ]));
    feed.probe
        .get_or_init(|| Arc::clone(&probe) as Arc<dyn crate::KeeperProbe>);
    let mut sub = Sub::new(&feed);
    start(&feed, &clock);
    // The subscribe-time snapshot predates the first scan: empty
    // (`docs/events.md`, "Hub feed").
    let snapshotted = sub.next("the snapshot keepers line");
    assert_eq!(snapshotted["kind"], "keepers");
    assert_eq!(snapshotted["payload"], json!({"keepers": []}));
    // The first scan publishes the probe's set; the held socket that
    // never answers is not in it (`docs/events.md`, "Hub feed").
    let published = sub.next("the published keepers line");
    assert_eq!(published["kind"], "keepers");
    assert_eq!(published["payload"], json!({"keepers": [id(1)]}));
    // A later scan keeps the set: still no line for the held socket.
    advance_to_scan(&feed, &clock);
    await_scanner(&clock);
    assert_silent(&mut sub, "the rescan");
    stop_within(&feed);
}

#[test]
fn a_close_for_a_session_followed_on_the_same_run_opens_no_second_follower() {
    let temp = Temp::new();
    let (feed, _clock) = new_feed(&temp.dir);
    let id = id(1);
    let (_session, _) = running(&temp, &id, "idle");
    assert!(feed.follow_before_close(&id));
    assert_eq!(feed.followers(), 1);
    assert!(feed.follow_before_close(&id));
    assert_eq!(feed.followers(), 1, "the follower of this run is kept");
    stop_within(&feed);
}

/// A run that resumes and is followed while the earlier follower writes its
/// crashed row is left alone by that follower: it stays tracked and gets
/// its own `session_left`, once.
#[test]
fn a_follower_replaced_while_its_crashed_row_is_written_leaves_the_new_one() {
    let temp = Temp::new();
    let inner = FakeClock::new();
    let clock = Arc::new(fakes::Overridden::wrap(&inner));
    let timed: Arc<dyn Clock> = Arc::clone(&clock) as Arc<dyn Clock>;
    let feed = Arc::new(Feed::new(&temp.dir, timed));
    let id = temp.session(1, "p", "fiber_started");
    let (earlier, line) = running(&temp, &id, "idle");
    let mut sub = Sub::new(&feed);
    assert_keepers_empty(&mut sub);
    assert!(feed.follow_before_close(&id));
    assert_eq!(sub.raw("the earlier status"), line);

    // The next wall read is the crashed row's, between the follower's two
    // checks of whether it was replaced.
    let again = status_line(&id, &status("again", "/w", "idle", None));
    let (resumed_tx, resumed_rx) = mpsc::channel();
    let mut resume = Some({
        let (feed, id, again, dir) = (
            Arc::clone(&feed),
            id.clone(),
            again.clone(),
            temp.dir.clone(),
        );
        move || {
            // The link keeps the earlier socket's inode in use, so the new
            // bind is told apart from it.
            let socket = dir.join("run").join(&id);
            fs::hard_link(&socket, dir.join("earlier-socket")).unwrap();
            fs::remove_file(&socket).unwrap();
            let resumed = FakeSession::bind(&dir, &id);
            resumed.say(&again);
            let followed = feed.follow_before_close(&id);
            resumed_tx.send((resumed, followed)).unwrap_or(());
        }
    });
    *lock(&clock.on_wall) = Some(Box::new(move |wall| {
        if let Some(resume) = resume.take() {
            resume();
        }
        wall()
    }));
    earlier.kill();
    let (resumed, followed) = Deadline::after(DEADLINE)
        .recv(&resumed_rx)
        .expect("the crashed row is written");
    assert!(followed, "the new run is followed");
    let ending = Arc::clone(&feed);
    await_true("the earlier follower to end", move || {
        ending.followers_ended() == 1
    });
    assert!(lock(&feed.state).tracked.contains_key(&id));
    assert_eq!(sub.raw("the resumed status"), again);

    resumed.close();
    sub.left(&id, "crashed");
    let ending = Arc::clone(&feed);
    await_true("every follower to end", move || {
        ending.followers_ended() == 2
    });
    // The queue is ordered, so a second `session_left` would arrive before
    // another session's line.
    let marker = crate::testkit::id(2);
    let (_marker, marked) = running(&temp, &marker, "idle");
    assert!(feed.follow_before_close(&marker));
    assert_eq!(sub.raw("the marker's status"), marked);
    stop_within(&feed);
}
