//! The attach bound (#2232): the parsed live hub events alive at once,
//! from the socket read to the fold, stay within K.

use super::super::hub::Connection;
use super::super::pause;
use super::{
    DEADLINE, answers_all, counted, counting, line, opened, quit, quit_leaving_work, run_queued,
    serve, session, shown, turn_lines,
};
use crate::Input;
use crate::link::{Credits, Feed, Line, answers, read_lines};
use crate::retry::Retry;
use contract::ErrorCode;
use contract::HubEventKind;
use contract::clock::Clock;
use contract::events::EventKind;
use fakes::Deadline;
use fakes::clock::FakeClock;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

/// The parsed live hub events allowed at once: the reader's pending
/// line, the channel and the batch, plus the one lookahead.
const K: usize = 1 + 64 + 64 + 1;

/// The replay's lines, far more than K.
const LINES: usize = 600;

/// A link handing one JSON line per `read` call and reporting each
/// hand-out's line number, then `Ok(0)` after [`LINES`], reporting
/// `LINES + 1` as EOF. `BufReader` never reads ahead of the line the
/// reader is parsing, so lines handed out are lines parsed.
struct FakeLink {
    lines: Vec<Vec<u8>>,
    at: usize,
    within: usize,
    handouts: mpsc::Sender<usize>,
    eof: bool,
}

impl FakeLink {
    fn new(handouts: mpsc::Sender<usize>, first_seq: u64) -> Self {
        Self::with_lines(
            handouts,
            (0..LINES)
                .map(|at| replay_line(first_seq + at as u64, at as u64))
                .collect(),
        )
    }

    fn with_lines(handouts: mpsc::Sender<usize>, lines: Vec<Vec<u8>>) -> Self {
        Self {
            lines,
            at: 0,
            within: 0,
            handouts,
            eof: false,
        }
    }
}

/// One replay line: session line `seq` carrying marker `at`.
fn replay_line(seq: u64, at: u64) -> Vec<u8> {
    let envelope = line(
        "text_completed",
        Some(seq),
        Some("a_m"),
        json!({"text": format!("replay {at}")}),
    );
    let mut bytes = serde_json::to_vec(&envelope).unwrap_or_else(|err| panic!("encode: {err}"));
    bytes.push(b'\n');
    bytes
}

impl Read for FakeLink {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let Some(bytes) = self.lines.get(self.at) else {
            if !self.eof {
                self.eof = true;
                self.handouts.send(self.at + 1).unwrap_or(());
            }
            return Ok(0);
        };
        let start = self.within;
        let end = start + buf.len().min(bytes.len() - start);
        buf[..end - start].copy_from_slice(&bytes[start..end]);
        self.within = end;
        if self.within >= bytes.len() {
            self.at += 1;
            self.within = 0;
            self.handouts.send(self.at).unwrap_or(());
        }
        Ok(end - start)
    }
}

/// Waits until one lane parks in `take` at a full cap: every test fills
/// the cap on its own thread first, so a waiter seen here has reached
/// the full-capacity branch. A cap that never fills fails here, naming
/// the waiter, instead of passing on an unscheduled thread.
#[track_caller]
fn await_waiter(credits: &Credits, what: &str) {
    let wait = Deadline::after(DEADLINE);
    while credits.waiters() == 0 {
        if wait.left().is_zero() {
            panic!("waited {DEADLINE:?} for {what}");
        }
        std::thread::yield_now();
    }
}

#[test]
fn attach_bounded_reader_stops_at_the_queue_cap() {
    let (tx, rx) = mpsc::channel();
    // The connection owns the credits the reader takes at, so the
    // plateau below is exactly the queue's: dropping it ends the
    // reader with one `Disconnected`.
    let hub = Connection::new(super::super::tests::idle_retry());
    let feed = Feed::new(tx.clone(), hub.credits());
    let (hand_tx, hand_rx) = mpsc::channel();
    let first_seq = session().len() as u64;
    let link = FakeLink::new(hand_tx, first_seq);
    // One deadline for the whole drain to the plateau, made before the
    // reader starts.
    let handouts = Deadline::after(DEADLINE);
    let (reader, done) = spawn_reader(link, feed);
    for want in 1..=65usize {
        match handouts.recv(&hand_rx) {
            Ok(got) => assert_eq!(got, want, "hand-outs arrive in order"),
            Err(err) => panic!("waited {DEADLINE:?} for hand-out {want}: {err}"),
        }
    }
    // The 65th line waits for a unit the loop's first receive releases:
    // the reader parks at the full-capacity branch, so no 66th line is
    // parsed.
    await_waiter(&hub.credits(), "the reader to wait at the queue cap");
    assert!(
        hand_rx.try_recv().is_err(),
        "hand-out 66 arrived with 65 lines unreceived"
    );
    // One receive releases one unit: hand-out 66 follows, and 67 does
    // not — the 64/65/66 edges. The release is the loop's receive of
    // a hub line, explicit here with no loop running.
    let queued = Deadline::after(DEADLINE);
    let first = match queued.recv(&rx) {
        Ok(input @ crate::Input::Hub(_)) => input,
        Ok(_) => panic!("the first queued input is a hub line"),
        Err(err) => panic!("waited {DEADLINE:?} for the first queued line: {err}"),
    };
    hub.credits().received(&first);
    let released = Deadline::after(DEADLINE);
    match released.recv(&hand_rx) {
        Ok(got) => assert_eq!(got, 66, "one receive releases one line"),
        Err(err) => panic!("waited {DEADLINE:?} for hand-out 66: {err}"),
    }
    await_waiter(&hub.credits(), "the reader to wait after one receive");
    assert!(
        hand_rx.try_recv().is_err(),
        "hand-out 67 arrived after one receive"
    );
    drop(hub);
    drop(rx);
    drop(tx);
    Deadline::after(DEADLINE).recv_or_fail(&done, "the reader to return");
    reader.join().unwrap_or_else(|err| panic!("join: {err:?}"));
}

#[test]
fn attach_bounded_live_events_stay_within_k_while_the_fold_is_held() {
    let (mut lp, theirs, tx, rx) = opened();
    let _served = serve(theirs, tx.clone(), answers_all());
    let (hand_tx, hand_rx) = mpsc::channel();
    let first_seq = session().len() as u64;
    let link = FakeLink::new(hand_tx, first_seq);
    // The reader runs first, with no consumer, taking at the loop's
    // credits.
    let feed = Feed::new(tx.clone(), lp.hub.credits());
    std::thread::Builder::new()
        .name("attach-read".to_owned())
        .spawn(move || read_lines(link, &feed))
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    let handouts = Deadline::after(DEADLINE);
    for want in 1..=65usize {
        match handouts.recv(&hand_rx) {
            Ok(got) => assert_eq!(got, want, "hand-outs arrive in order"),
            Err(err) => panic!("waited {DEADLINE:?} for hand-out {want}: {err}"),
        }
    }
    // Then the loop runs on a worker with the fold held: every wait
    // after this action is a new wait with its own deadline. The credits
    // stay here, so the test still sees the reader park.
    let credits = lp.hub.credits();
    let (reached_tx, reached) = mpsc::channel();
    let (release_tx, release) = mpsc::channel();
    let (done_tx, done) = mpsc::channel();
    std::thread::Builder::new()
        .name("attach-run".to_owned())
        .spawn(move || {
            pause::install(reached_tx, release);
            let code = lp
                .run(&rx)
                .expect("loop completes without terminal failure");
            done_tx.send((code, lp)).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    Deadline::after(DEADLINE).recv_or_fail(&reached, "the loop to hold before the fold");
    let refill = Deadline::after(DEADLINE);
    for want in 66..=129usize {
        match refill.recv(&hand_rx) {
            Ok(got) => assert_eq!(got, want, "hand-outs arrive in order"),
            Err(err) => panic!("waited {DEADLINE:?} for hand-out {want}: {err}"),
        }
    }
    // The fold is held before folding any of the 129 parsed lines, so
    // the 130th line waits at the full-capacity branch: the parked
    // reader parses nothing more.
    await_waiter(&credits, "the reader to wait with the fold held");
    assert!(
        hand_rx.try_recv().is_err(),
        "hand-out 130 arrived with the fold held"
    );
    let handed = 129;
    let folded = 0;
    assert!(
        handed - folded <= K,
        "live parsed events {handed} exceed K = {K} with {folded} folded"
    );
    // Dropping the release sender lets every later fold through, and a
    // panicking test releases the loop the same way.
    drop(release_tx);
    // Draining hand-outs to the EOF report on one deadline: the loop
    // folds every chunk once released.
    let eof = Deadline::after(DEADLINE);
    loop {
        match eof.recv(&hand_rx) {
            Ok(got) if got == LINES + 1 => break,
            Ok(_) => {}
            Err(err) => panic!("waited {DEADLINE:?} for the EOF report: {err}"),
        }
    }
    tx.send(quit()).unwrap_or_else(|err| panic!("send: {err}"));
    let returned = Deadline::after(DEADLINE);
    let (code, _) = returned.recv_or_fail(&done, "the loop to quit");
    assert_eq!(code, 0);
}

/// One hub line with identity `seq`.
fn hub_line(seq: u64) -> Input {
    Input::Hub(Line::Session(line(
        &format!("line-{seq}"),
        Some(seq),
        Some("a_m"),
        json!({"text": format!("line {seq}")}),
    )))
}

/// What each input is, in order: hub identities, or the input's shape.
fn kinds(inputs: &[Input]) -> Vec<String> {
    inputs
        .iter()
        .map(|input| match input {
            Input::Hub(Line::Session(line)) => line.kind.name().to_owned(),
            Input::Hub(Line::Hub(line)) => line.kind.name().to_owned(),
            Input::Hub(Line::PreSessionExit(_)) => "fiber_exited".to_owned(),
            Input::Bytes(_) => "bytes".to_owned(),
            Input::Tick => "tick".to_owned(),
            Input::Converted { .. } => "other".to_owned(),
            Input::Connected(..)
            | Input::ConnectFailed(_)
            | Input::Disconnected
            | Input::WriteFailed(_)
            | Input::Resize
            | Input::Signal(_)
            | Input::Files { .. }
            | Input::FindDue(_)
            | Input::Image { .. }
            | Input::Feedback(_)
            | Input::Viewed { .. }
            | Input::Models(_)
            | Input::Install { .. }
            | Input::HooksOfferNames { .. }
            | Input::HooksInstalled { .. }
            | Input::Login { .. }
            | Input::LinkFailed(_)
            | Input::KittyFailed => "other".to_owned(),
        })
        .collect()
}

/// One wire line with identity `name`.
fn wire(name: &str) -> String {
    serde_json::json!({"kind": name, "session_id": "s_x", "ts": 0,
        "schema_version": contract::SCHEMA_VERSION, "payload": {}})
    .to_string()
}

/// Writes `lines` to the hub's end, one per line.
fn write_lines(client: &mut UnixStream, lines: &[String]) {
    for line in lines {
        client
            .write_all(format!("{line}\n").as_bytes())
            .unwrap_or_else(|err| panic!("write: {err}"));
    }
}

/// Reads `end` on a thread through `feed`, signalling its return.
fn spawn_reader(
    end: impl Read + Send + 'static,
    feed: Feed,
) -> (std::thread::JoinHandle<()>, mpsc::Receiver<()>) {
    let (done_tx, done) = mpsc::channel();
    let reader = std::thread::Builder::new()
        .name("attach-read".to_owned())
        .spawn(move || {
            read_lines(end, &feed);
            done_tx.send(()).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    (reader, done)
}

/// The hub's greeting.
fn hello() -> contract::HubLine {
    contract::HubLine {
        kind: contract::HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }
}

/// A socket pair: the terminal's end and the hub's.
fn pair() -> (UnixStream, UnixStream) {
    UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"))
}

/// A connect handing out `streams` in order and failing after, reporting
/// each call and its drop, which happens when the hub thread that owns
/// it returns.
fn dial(
    streams: Vec<(UnixStream, contract::HubLine)>,
) -> (crate::Connect, mpsc::Receiver<()>, mpsc::Receiver<()>) {
    struct Dial {
        streams: VecDeque<(UnixStream, contract::HubLine)>,
        calls: mpsc::Sender<()>,
        gone: mpsc::Sender<()>,
    }
    impl Dial {
        fn next(&mut self) -> std::io::Result<(UnixStream, contract::HubLine)> {
            self.calls.send(()).unwrap_or(());
            self.streams
                .pop_front()
                .ok_or_else(|| std::io::Error::other("refused"))
        }
    }
    impl Drop for Dial {
        fn drop(&mut self) {
            self.gone.send(()).unwrap_or(());
        }
    }
    let (calls, called) = mpsc::channel();
    let (gone, ended) = mpsc::channel();
    let mut dial = Dial {
        streams: streams.into(),
        calls,
        gone,
    };
    (Box::new(move || dial.next()), called, ended)
}

#[test]
fn a_key_behind_a_full_queue_keeps_its_own_frame() {
    key_behind_a_full_queue(Input::Bytes(b"a".to_vec()));
}

#[test]
fn a_resize_behind_a_full_queue_keeps_its_own_frame() {
    key_behind_a_full_queue(Input::Resize);
}

/// 128 hub inputs ready; `take_batch` returns chunk 1 (64); the probe
/// sent next; `next_chunk` returns chunk 2 (the 64 hub inputs that
/// arrived before it); the next `next_chunk` returns `None` with the
/// probe at the stash's front; `take_batch` returns the probe alone; a
/// hub input sent after it runs in the batch after it, never before.
#[track_caller]
fn key_behind_a_full_queue(probe: Input) {
    let mut hub = Connection::new(super::super::tests::idle_retry());
    let (tx, rx) = mpsc::channel();
    for seq in 0..128u64 {
        tx.send(hub_line(seq))
            .unwrap_or_else(|err| panic!("send: {err}"));
    }
    let chunk1: Vec<_> = hub.take_batch(&rx).expect("chunk 1").into_iter().collect();
    assert_eq!(chunk1.len(), 64);
    let probe_kind = if matches!(&probe, Input::Bytes(_)) {
        "bytes"
    } else {
        "other"
    };
    tx.send(probe).unwrap_or_else(|err| panic!("send: {err}"));
    let chunk2: Vec<_> = hub
        .next_chunk(&rx, 64)
        .expect("chunk 2")
        .into_iter()
        .collect();
    assert_eq!(chunk2.len(), 64);
    assert!(hub.next_chunk(&rx, 128).is_none());
    assert_eq!(
        hub.stashed().len(),
        1,
        "the probe waits at the stash's front"
    );
    // The chunks hold the hub inputs that arrived before the probe, in
    // order, none dropped or duplicated.
    let held: Vec<String> = [chunk1, chunk2]
        .iter()
        .flat_map(|chunk| kinds(chunk))
        .collect();
    let want: Vec<String> = (0..128).map(|seq| format!("line-{seq}")).collect();
    assert_eq!(held, want);
    let alone: Vec<_> = hub
        .take_batch(&rx)
        .expect("the probe")
        .into_iter()
        .collect();
    assert_eq!(alone.len(), 1);
    assert_eq!(kinds(&alone), [probe_kind]);
    tx.send(hub_line(128))
        .unwrap_or_else(|err| panic!("send: {err}"));
    let after: Vec<_> = hub.take_batch(&rx).expect("after").into_iter().collect();
    assert_eq!(kinds(&after), ["line-128"]);
}

#[test]
fn a_key_among_128_plus_64_lines_draws_its_own_frame() {
    let (mut lp, flushes, tx, rx) = counting();
    let mut seq = 0u64;
    let mut turn = 0;
    let mut inputs = Vec::new();
    while inputs.len() < 128 {
        let mut lines = turn_lines(&format!("marker {turn}"), turn, &mut seq);
        turn += 1;
        lines.truncate(128 - inputs.len());
        inputs.extend(lines);
    }
    inputs.push(Input::Bytes(b"a".to_vec()));
    while inputs.len() < 128 + 1 + 64 {
        let mut lines = turn_lines(&format!("marker {turn}"), turn, &mut seq);
        turn += 1;
        lines.truncate(128 + 1 + 64 - inputs.len());
        inputs.extend(lines);
    }
    // The last turn may truncate to its `turn_started` alone, which is
    // always pushed: its prompt proves the last line folded.
    let last = format!("prompt {}", turn - 1);
    assert_eq!(run_queued(&mut lp, rx, tx, inputs), 0);
    // The 128 as one logical batch, the key's own, the last 64.
    assert_eq!(flushes.get(), 3);
    assert_eq!(lp.app.draft(), "a");
    let screen = counted(&lp);
    assert!(screen.contains(&last), "{screen}");
}

#[test]
fn quit_while_full_ends_the_reader() {
    let hub = Connection::new(super::super::tests::idle_retry());
    let (tx, rx) = mpsc::channel();
    let feed = Feed::new(tx.clone(), hub.credits());
    let (mut client, end) = pair();
    write_lines(
        &mut client,
        &(0..65u64)
            .map(|seq| wire(&format!("s1-{seq}")))
            .collect::<Vec<_>>(),
    );
    let (reader, done) = spawn_reader(end, feed);
    // The reader sends 64 lines, then waits for a unit with the 65th
    // parsed and pending: drain the 64 first, in order, so the hang-up
    // below lands while it waits.
    let waiting = Deadline::after(DEADLINE);
    for seq in 0..64u64 {
        match waiting.recv(&rx) {
            Ok(input) => assert_eq!(kinds(std::slice::from_ref(&input)), [format!("s1-{seq}")]),
            Err(err) => panic!("waited {DEADLINE:?} for line {seq}: {err}"),
        }
    }
    await_waiter(&hub.credits(), "the reader to wait with the 65th line");
    drop(hub);
    // The reader ends: its disconnect is the last input.
    Deadline::after(DEADLINE).recv_or_fail(&done, "the reader to return");
    reader.join().unwrap_or_else(|err| panic!("join: {err:?}"));
    let queued = Deadline::after(DEADLINE);
    match queued.recv(&rx) {
        Ok(Input::Disconnected) => {}
        Ok(_) => panic!("one disconnect after the queued lines"),
        Err(err) => panic!("waited {DEADLINE:?} for the disconnect: {err}"),
    }
    assert!(rx.try_recv().is_err(), "nothing follows the disconnect");
    drop(tx);
}

#[test]
fn hang_up_while_full_then_reconnect() {
    let mut hub = Connection::new(super::super::tests::idle_retry());
    let (tx, rx) = mpsc::channel();
    let feed = Feed::new(tx.clone(), hub.credits());
    // The first stream hands out far more lines than the queue holds.
    // The plateau, then one chunk through the connection, leaves the
    // reader waiting with the 129th line parsed and pending: a take
    // after the cancel fails even with room, and the link holds a
    // parsed line for a reader still in its read.
    let (hand_tx, hand_rx) = mpsc::channel();
    let first_seq = session().len() as u64;
    let link1 = FakeLink::with_lines(hand_tx, stream_lines("s1", 200, first_seq));
    let lane1 = feed.lane();
    let (reader1, done1) = spawn_reader(link1, lane1);
    let plateau = Deadline::after(DEADLINE);
    for want in 1..=65usize {
        match plateau.recv(&hand_rx) {
            Ok(got) => assert_eq!(got, want, "hand-outs arrive in order"),
            Err(err) => panic!("waited {DEADLINE:?} for hand-out {want}: {err}"),
        }
    }
    // One chunk through the connection releases 64 units, so the
    // reader refills the queue and waits again.
    let chunk1: Vec<_> = hub.take_batch(&rx).expect("chunk 1").into_iter().collect();
    assert_eq!(chunk1.len(), 64);
    assert_eq!(
        kinds(&chunk1)[0],
        "s1-0",
        "the first chunk holds the first stream's lines",
    );
    let refill = Deadline::after(DEADLINE);
    for want in 66..=129usize {
        match refill.recv(&hand_rx) {
            Ok(got) => assert_eq!(got, want, "hand-outs arrive in order"),
            Err(err) => panic!("waited {DEADLINE:?} for hand-out {want}: {err}"),
        }
    }
    await_waiter(&hub.credits(), "the reader to wait with the 129th line");
    hub.hang_up();
    // The cancelled reader sends only its disconnect: chunk 2 through
    // `take_batch`, the disconnect at the stash's front, then the
    // disconnect alone.
    let chunk2: Vec<_> = hub.take_batch(&rx).expect("chunk 2").into_iter().collect();
    assert_eq!(chunk2.len(), 64);
    let held: Vec<String> = [chunk1, chunk2]
        .iter()
        .flat_map(|chunk| kinds(chunk))
        .collect();
    let want: Vec<String> = (0..128).map(|seq| format!("s1-{seq}")).collect();
    assert_eq!(held, want);
    assert!(hub.next_chunk(&rx, 128).is_none());
    let end: Vec<_> = hub
        .take_batch(&rx)
        .expect("the disconnect")
        .into_iter()
        .collect();
    assert_eq!(end.len(), 1);
    assert!(matches!(end.first(), Some(Input::Disconnected)));
    Deadline::after(DEADLINE).recv_or_fail(&done1, "the first reader to return");
    reader1.join().unwrap_or_else(|err| panic!("join: {err:?}"));
    // A lane made after the cancel is not cancelled: the second stream
    // reaches its own plateau of 65, with only its own identities. No
    // line of the first stream follows its disconnect.
    let (hand2_tx, hand2_rx) = mpsc::channel();
    let link2 = FakeLink::with_lines(hand2_tx, stream_lines("s2", 65, first_seq));
    let lane2 = feed.lane();
    let (reader2, done2) = spawn_reader(link2, lane2);
    let handouts = Deadline::after(DEADLINE);
    for want in 1..=65usize {
        match handouts.recv(&hand2_rx) {
            Ok(got) => assert_eq!(got, want, "hand-outs arrive in order"),
            Err(err) => panic!("waited {DEADLINE:?} for hand-out {want}: {err}"),
        }
    }
    let second = Deadline::after(DEADLINE);
    for seq in 0..64u64 {
        match second.recv(&rx) {
            Ok(input) => assert_eq!(kinds(std::slice::from_ref(&input)), [format!("s2-{seq}")]),
            Err(err) => panic!("waited {DEADLINE:?} for line {seq} of the second stream: {err}"),
        }
    }
    // The second reader parks at its own plateau, so nothing more
    // arrives.
    await_waiter(&hub.credits(), "the second reader to wait at its plateau");
    assert!(
        rx.try_recv().is_err(),
        "the second stream passed its plateau"
    );
    drop(hub);
    let last = Deadline::after(DEADLINE);
    match last.recv(&rx) {
        Ok(Input::Disconnected) => {}
        Ok(_) => panic!("one disconnect for the second stream"),
        Err(err) => panic!("waited {DEADLINE:?} for the second disconnect: {err}"),
    }
    Deadline::after(DEADLINE).recv_or_fail(&done2, "the second reader to return");
    reader2.join().unwrap_or_else(|err| panic!("join: {err:?}"));
    drop(tx);
}

/// Wire lines with identities `{prefix}-{i}`, numbered from `first_seq`.
fn stream_lines(prefix: &str, count: usize, first_seq: u64) -> Vec<Vec<u8>> {
    (0..count)
        .map(|at| {
            let envelope = line(
                &format!("{prefix}-{at}"),
                Some(first_seq + at as u64),
                Some("a_m"),
                json!({"text": format!("{prefix} {at}")}),
            );
            let mut bytes =
                serde_json::to_vec(&envelope).unwrap_or_else(|err| panic!("encode: {err}"));
            bytes.push(b'\n');
            bytes
        })
        .collect()
}

/// Receives one hub line with identity `want` on `wait`.
#[track_caller]
fn recv_line(rx: &mpsc::Receiver<Input>, wait: &Deadline, want: &str) {
    match wait.recv(rx) {
        Ok(input) => assert_eq!(kinds(std::slice::from_ref(&input)), [want]),
        Err(err) => panic!("waited {DEADLINE:?} for {want}: {err}"),
    }
}

/// Receives the disconnect ending one stream.
#[track_caller]
fn recv_disconnect(rx: &mpsc::Receiver<Input>, wait: &Deadline) {
    match wait.recv(rx) {
        Ok(Input::Disconnected) => {}
        Ok(_) => panic!("one disconnect"),
        Err(err) => panic!("waited {DEADLINE:?} for the disconnect: {err}"),
    }
}

#[test]
fn routed_loop_wait_lends_one_queue_then_parks_or_reconnects_at_the_bound() {
    use std::io::{BufRead, BufReader};
    for extra in [64, 65] {
        let d = Deadline::start();
        let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
        let retry = Retry::new(&clock);
        let hub = Connection::new(Arc::clone(&retry));
        // The router's own clock: moving it wakes a waiter the disconnect
        // did not, so no case sleeps out the loop's ten-second bound.
        let router_clock = fakes::clock::FakeClock::new();
        let router = crate::remote::Router::with_clock(router_clock.clone());
        let (tx, rx) = mpsc::channel();
        let feed = Feed::new(tx, hub.credits()).routed(Arc::clone(&router));
        let (ours, theirs) = pair();
        let (next, next_hub) = pair();
        let (release, resume) = mpsc::channel();
        let (served, server_done) = mpsc::channel();
        std::thread::spawn(move || {
            for index in 0..64 {
                crate::link::write_line(&theirs, &wire(&format!("before-{index}"))).unwrap();
            }
            let mut request = String::new();
            BufReader::new(theirs.try_clone().unwrap())
                .read_line(&mut request)
                .unwrap();
            let request: serde_json::Value = serde_json::from_str(&request).unwrap();
            for index in 0..extra {
                crate::link::write_line(&theirs, &wire(&format!("extra-{index}"))).unwrap();
            }
            crate::link::write_line(&theirs,&json!({"kind":"command_accepted","ts":0,"schema_version":1,"payload":{"command_id":request["id"],"result":{"ok":true}}}).to_string()).unwrap_or(());
            resume.recv().unwrap_or(());
            if extra == 64 {
                crate::link::write_line(&theirs, &wire("after-lend")).unwrap();
            }
            served.send(()).unwrap();
        });
        let (connect, _called, gone) = dial(vec![(ours, hello()), (next, hello())]);
        crate::sources::spawn_hub(connect, feed, Arc::clone(&retry), clock);
        assert!(matches!(
            d.recv_or_fail(&rx, "connected before lend"),
            Input::Connected(..)
        ));
        let mut held = Vec::new();
        let initial = d.start_wait();
        for index in 0..64 {
            let input = initial.recv_or_fail(&rx, "initial full queue");
            assert_eq!(
                kinds(std::slice::from_ref(&input)),
                [format!("before-{index}")]
            );
            held.push(input);
        }
        let worker = Arc::clone(&router);
        let (done, result) = mpsc::channel();
        std::thread::spawn(move || {
            done.send(worker.ask(
                contract::commands::hub::HubCommand::Configure(
                    contract::commands::hub::Configure {
                        operation: "settings".into(),
                        arguments: serde_json::Map::new(),
                    },
                ),
                crate::remote::Caller::Loop,
            ))
            .unwrap();
        });
        let lent = d.start_wait();
        for index in 0..64 {
            let input = lent.recv_or_fail(&rx, "extra bounded queue");
            assert_eq!(
                kinds(std::slice::from_ref(&input)),
                [format!("extra-{index}")]
            );
            held.push(input);
        }
        if extra == 64 {
            let answer = d.recv_or_fail(&result, "routed call past full queue");
            assert_eq!(
                answer.unwrap().payload.get("result"),
                Some(&json!({"ok":true}))
            );
            release.send(()).unwrap();
            await_waiter(&hub.credits(), "reader after lend drops above cap");
            assert!(rx.try_recv().is_err());
            for input in held.iter().take(65) {
                hub.credits().received(input);
            }
            recv_line(&rx, &d, "after-lend");
            recv_disconnect(&rx, &d);
        } else {
            // The disconnect has dropped the pending answer by now.
            recv_disconnect(&rx, &d);
            // A waiter woken just before its channel closed is parked
            // again: move the router's clock past it, if it is.
            let bound = Duration::from_secs(10);
            let until = router_clock.origin().checked_add(bound);
            let pause = Duration::from_millis(50);
            let answer = (0..200)
                .find_map(|_| {
                    let answer = Deadline::after(Duration::from_millis(50))
                        .recv(&result)
                        .ok();
                    if answer.is_none()
                        && let Err(_not_parked) =
                            router_clock.try_advance_when_parked(until, None, bound, pause)
                    {
                    }
                    answer
                })
                .expect("routed call lost with its connection");
            assert_eq!(answer.unwrap_err(), crate::remote::AskError::Lost);
            release.send(()).unwrap();
            for input in &held {
                hub.credits().received(input);
            }
            retry.give(Duration::ZERO);
            let connected = d.recv_or_fail(&rx, "reconnected after lend overflow");
            assert!(matches!(connected, Input::Connected(..)));
            let peer = next_hub.try_clone().unwrap();
            let (sent, feed_sent) = mpsc::channel();
            std::thread::spawn(move || {
                let mut text = String::new();
                BufReader::new(peer).read_line(&mut text).unwrap();
                sent.send(serde_json::from_str::<serde_json::Value>(&text).unwrap())
                    .unwrap();
            });
            let (handled, handle_done) = mpsc::channel();
            std::thread::spawn(move || {
                let (mut terminal, old_peer, _, _) = opened();
                drop(old_peer);
                terminal.app = crate::app::App::new(std::path::PathBuf::from("/w"));
                terminal.app.set_home(crate::Launch::default());
                let initial = terminal.app.on_line(Line::Hub(hello()));
                let initial: serde_json::Value = serde_json::from_str(&initial[0]).unwrap();
                assert_eq!(initial["command"], "feed");
                assert_eq!(
                    (terminal.handle(Input::Disconnected)).expect("event loop result succeeds"),
                    None
                );
                assert_eq!(
                    (terminal.handle(connected)).expect("event loop result succeeds"),
                    None
                );
                handled.send(()).unwrap();
            });
            assert_eq!(
                d.recv_or_fail(&feed_sent, "feed resent after overflow reconnect")["command"],
                "feed"
            );
            d.recv_or_fail(&handle_done, "loop handled overflow reconnect");
        }
        d.recv_or_fail(&server_done, "flood server done");
        drop(next_hub);
        drop(hub);
        d.recv_or_fail(&gone, "hub thread stopped");
    }
}

#[test]
fn spawn_hub_full_queue_hang_up_then_reconnect() {
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let retry = Retry::new(&clock);
    let mut hub = Connection::new(Arc::clone(&retry));
    let (tx, rx) = mpsc::channel();
    let feed = Feed::new(tx.clone(), hub.credits());
    let (ours1, theirs1) = pair();
    let (ours2, theirs2) = pair();
    let mut theirs1 = theirs1;
    let mut theirs2 = theirs2;
    write_lines(
        &mut theirs1,
        &(0..66u64)
            .map(|seq| wire(&format!("s1-{seq}")))
            .collect::<Vec<_>>(),
    );
    write_lines(
        &mut theirs2,
        &(0..66u64)
            .map(|seq| wire(&format!("s2-{seq}")))
            .collect::<Vec<_>>(),
    );
    let (connect, _called, gone) = dial(vec![(ours1, hello()), (ours2, hello())]);
    crate::sources::spawn_hub(connect, feed, Arc::clone(&retry), Arc::clone(&clock));
    // The connection, then exactly 64 hub inputs with raw receives:
    // raw receives release nothing.
    let connected = Deadline::after(DEADLINE);
    match connected.recv(&rx) {
        Ok(Input::Connected(..)) => {}
        Ok(_) => panic!("the first input is the connection"),
        Err(err) => panic!("waited {DEADLINE:?} for the connection: {err}"),
    }
    let queued = Deadline::after(DEADLINE);
    let mut drained = Vec::new();
    for seq in 0..64u64 {
        let input = match queued.recv(&rx) {
            Ok(input) => input,
            Err(err) => panic!("waited {DEADLINE:?} for s1-{seq}: {err}"),
        };
        assert_eq!(kinds(std::slice::from_ref(&input)), [format!("s1-{seq}")]);
        drained.push(input);
    }
    // The 65th waits for a unit: the reader parks at the
    // full-capacity branch, so nothing more arrives.
    await_waiter(&hub.credits(), "the reader to wait at the queue cap");
    assert!(
        rx.try_recv().is_err(),
        "the 65th line arrived with none released"
    );
    // Releasing one unit lets the 65th through: no more, so the 66th
    // stays parsed-but-waiting and the hang-up below lands while the
    // reader waits.
    hub.credits().received(&drained[0]);
    let arrived = Deadline::after(DEADLINE);
    let last = match arrived.recv(&rx) {
        Ok(input) => input,
        Err(err) => panic!("waited {DEADLINE:?} for s1-64: {err}"),
    };
    assert_eq!(kinds(std::slice::from_ref(&last)), ["s1-64"]);
    drained.push(last);
    await_waiter(&hub.credits(), "the reader to wait with the 66th line");
    hub.hang_up();
    // The reader ends: one disconnect follows the queued lines.
    let ended = Deadline::after(DEADLINE);
    recv_disconnect(&rx, &ended);
    // Fill again: release every drained line, so the second stream
    // starts with its whole queue of credit. Releases saturate at
    // zero.
    for input in &drained {
        hub.credits().received(input);
    }
    // The permit lets the second stream through: its lines are the only
    // ones after that disconnect, up to its own plateau of 64.
    retry.give(Duration::ZERO);
    let connected2 = Deadline::after(DEADLINE);
    match connected2.recv(&rx) {
        Ok(Input::Connected(..)) => {}
        Ok(_) => panic!("the second input is the second connection"),
        Err(err) => panic!("waited {DEADLINE:?} for the second connection: {err}"),
    }
    let second = Deadline::after(DEADLINE);
    for seq in 0..64u64 {
        recv_line(&rx, &second, &format!("s2-{seq}"));
    }
    // The second reader parks at its own plateau, so nothing more
    // arrives.
    await_waiter(&hub.credits(), "the second reader to wait at its plateau");
    assert!(
        rx.try_recv().is_err(),
        "the second stream passed its plateau"
    );
    drop(hub);
    let last = Deadline::after(DEADLINE);
    recv_disconnect(&rx, &last);
    match Deadline::after(DEADLINE).recv(&gone) {
        Ok(()) => {}
        Err(err) => panic!("waited {DEADLINE:?} for the hub thread to end: {err}"),
    }
    assert!(
        rx.try_recv().is_err(),
        "nothing follows the last disconnect"
    );
    drop(tx);
}

#[test]
fn dropping_the_connection_ends_a_full_reader() {
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let retry = Retry::new(&clock);
    let hub = Connection::new(Arc::clone(&retry));
    let (tx, rx) = mpsc::channel();
    let feed = Feed::new(tx.clone(), hub.credits());
    let (ours1, theirs1) = pair();
    let mut theirs1 = theirs1;
    write_lines(
        &mut theirs1,
        &(0..66u64)
            .map(|seq| wire(&format!("s1-{seq}")))
            .collect::<Vec<_>>(),
    );
    let (connect, _called, gone) = dial(vec![(ours1, hello())]);
    crate::sources::spawn_hub(connect, feed, Arc::clone(&retry), Arc::clone(&clock));
    let connected = Deadline::after(DEADLINE);
    match connected.recv(&rx) {
        Ok(Input::Connected(..)) => {}
        Ok(_) => panic!("the first input is the connection"),
        Err(err) => panic!("waited {DEADLINE:?} for the connection: {err}"),
    }
    let queued = Deadline::after(DEADLINE);
    for seq in 0..64u64 {
        recv_line(&rx, &queued, &format!("s1-{seq}"));
    }
    // Dropping the connection ends the waiting reader the same way a
    // hang-up does: it quits the permit and cancels the capacity wait.
    await_waiter(&hub.credits(), "the reader to wait with the 65th line");
    drop(hub);
    let ended = Deadline::after(DEADLINE);
    recv_disconnect(&rx, &ended);
    match Deadline::after(DEADLINE).recv(&gone) {
        Ok(()) => {}
        Err(err) => panic!("waited {DEADLINE:?} for the hub thread to end: {err}"),
    }
    assert!(rx.try_recv().is_err(), "nothing follows the disconnect");
    drop(tx);
}

#[test]
fn spawn_hub_overlapping_reconnect_while_full() {
    // The permit is already given, as at `event_loop.rs:230` before
    // `hub.rs:276` quits the permit: the hub thread may connect reader
    // 2 while reader 1 still waits.
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let retry = Retry::new(&clock);
    retry.give(Duration::ZERO);
    let mut hub = Connection::new(Arc::clone(&retry));
    let (tx, rx) = mpsc::channel();
    let feed = Feed::new(tx.clone(), hub.credits());
    let (ours1, theirs1) = pair();
    let (ours2, theirs2) = pair();
    let mut theirs1 = theirs1;
    let mut theirs2 = theirs2;
    write_lines(
        &mut theirs1,
        &(0..66u64)
            .map(|seq| wire(&format!("s1-{seq}")))
            .collect::<Vec<_>>(),
    );
    write_lines(
        &mut theirs2,
        &(0..66u64)
            .map(|seq| wire(&format!("s2-{seq}")))
            .collect::<Vec<_>>(),
    );
    let (connect, _called, gone) = dial(vec![(ours1, hello()), (ours2, hello())]);
    crate::sources::spawn_hub(connect, feed, Arc::clone(&retry), Arc::clone(&clock));
    let connected = Deadline::after(DEADLINE);
    match connected.recv(&rx) {
        Ok(Input::Connected(..)) => {}
        Ok(_) => panic!("the first input is the connection"),
        Err(err) => panic!("waited {DEADLINE:?} for the connection: {err}"),
    }
    let queued = Deadline::after(DEADLINE);
    let mut drained = Vec::new();
    for seq in 0..64u64 {
        let input = match queued.recv(&rx) {
            Ok(input) => input,
            Err(err) => panic!("waited {DEADLINE:?} for s1-{seq}: {err}"),
        };
        assert_eq!(kinds(std::slice::from_ref(&input)), [format!("s1-{seq}")]);
        drained.push(input);
    }
    // Reader 1 waits with the 65th parsed and pending: no release yet,
    // so the hang-up lands while it waits. Then release every drained
    // line, so the second stream starts with its whole queue of
    // credit; the permit already given connects reader 2, which fills
    // its own queue and waits.
    await_waiter(&hub.credits(), "the reader to wait with the 65th line");
    hub.hang_up();
    let ended1 = Deadline::after(DEADLINE);
    recv_disconnect(&rx, &ended1);
    for input in &drained {
        hub.credits().received(input);
    }
    let connected2 = Deadline::after(DEADLINE);
    match connected2.recv(&rx) {
        Ok(Input::Connected(..)) => {}
        Ok(_) => panic!("the next connection is the second stream's"),
        Err(err) => panic!("waited {DEADLINE:?} for the second connection: {err}"),
    }
    let second = Deadline::after(DEADLINE);
    for seq in 0..64u64 {
        recv_line(&rx, &second, &format!("s2-{seq}"));
    }
    // No input of the first stream follows its disconnect: every input
    // after it is the second stream's.
    await_waiter(&hub.credits(), "the second reader to wait at its plateau");
    drop(hub);
    let ended2 = Deadline::after(DEADLINE);
    recv_disconnect(&rx, &ended2);
    match Deadline::after(DEADLINE).recv(&gone) {
        Ok(()) => {}
        Err(err) => panic!("waited {DEADLINE:?} for the hub thread to end: {err}"),
    }
    // The second disconnect is the last input.
    assert!(
        rx.try_recv().is_err(),
        "nothing follows the last disconnect"
    );
    drop(tx);
}

/// One replay envelope with identity `seq`.
fn replay(seq: u64) -> contract::Envelope {
    line(
        &format!("replay-{seq}"),
        Some(seq),
        Some("a_m"),
        json!({"text": format!("replay {seq}")}),
    )
}

/// The answer to command `id` carrying `lines`.
fn command_answer(id: &str, lines: Vec<contract::Envelope>) -> contract::Envelope {
    let mut answer = line("command_accepted", None, None, json!({}));
    answer.payload = json!({"command_id": id, "result": {"lines": lines}})
        .as_object()
        .cloned()
        .unwrap_or_default();
    answer
}

/// The socket lines `replay` then `answer`, each with its newline.
fn socket_lines(replay: &[contract::Envelope], answer: &contract::Envelope) -> Vec<String> {
    replay
        .iter()
        .chain(std::iter::once(answer))
        .map(|envelope| {
            serde_json::to_string(envelope).unwrap_or_else(|err| panic!("encode: {err}"))
        })
        .collect()
}

/// A history wait behind replay: the answer's result, the stash's peak
/// and length, and the loop, channel, reader done and join handle back
/// for draining and ending the reader.
type WaitedHistory = (
    Result<Vec<contract::Envelope>, String>,
    usize,
    usize,
    super::super::Loop<ratatui::backend::TestBackend>,
    mpsc::Receiver<Input>,
    mpsc::Receiver<()>,
    std::thread::JoinHandle<()>,
);

/// Runs a history wait behind `replay` lines on its own thread: the
/// answer's result, the stash's peak and length, and the loop back for
/// draining.
#[track_caller]
fn wait_behind_replay(
    replay_lines: Vec<contract::Envelope>,
    answer: contract::Envelope,
) -> WaitedHistory {
    let (mut lp, _theirs, tx, rx) = opened();
    let (write_end, read_end) = pair();
    let feed = Feed::new(tx.clone(), lp.hub.credits());
    let (reader, done) = spawn_reader(read_end, feed);
    let (answered_tx, answered) = mpsc::channel();
    std::thread::Builder::new()
        .name("attach-answer".to_owned())
        .spawn(move || {
            let target = lp.app.session().cloned().expect("attached");
            let result = lp
                .hub
                .answer(
                    &rx,
                    "a_1",
                    &target,
                    &mut lp.app,
                    &lp.tick,
                    lp.clock.as_ref(),
                    lp.tick.armed(),
                )
                .map(|answer| match answer {
                    super::super::hub::Answer::Lines(lines) => lines,
                    super::super::hub::Answer::Reopened => {
                        panic!("no reopening in this script")
                    }
                });
            let peak = lp.hub.answer_stash_peak();
            let stashed = lp.hub.stashed().len();
            answered_tx
                .send((result, peak, stashed, lp, rx))
                .unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    // Written only once the reader and the wait run, on a thread of its
    // own: a full socket buffer blocks the writer, and the wait's deadline
    // below bounds that too.
    let mut write_end = write_end;
    let lines = socket_lines(&replay_lines, &answer);
    std::thread::Builder::new()
        .name("attach-write".to_owned())
        .spawn(move || write_lines(&mut write_end, &lines))
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    let answered_wait = Deadline::after(DEADLINE);
    let (result, peak, stashed, lp, rx) = answered_wait.recv_or_fail(&answered, "the history wait");
    (result, peak, stashed, lp, rx, done, reader)
}

#[test]
fn a_history_wait_behind_replay_stashes_and_returns() {
    // 300 session lines, then the matching answer: progress, not a
    // bound — the wait completes with the stash growing.
    let replay_lines: Vec<_> = (0..300u64).map(replay).collect();
    let want = vec![replay(1000), replay(1001)];
    let (result, peak, stashed, mut lp, rx, done, reader) =
        wait_behind_replay(replay_lines, command_answer("a_1", want.clone()));
    assert_eq!(result.unwrap_or_else(|err| panic!("answer: {err}")), want);
    assert_eq!(peak, 300);
    assert_eq!(stashed, 300);
    // Draining yields the 300 identities in order, the first 64 as one
    // chunk.
    let mut drained = Vec::new();
    let Some(first) = lp.hub.take_batch(&rx) else {
        panic!("the first chunk");
    };
    let mut taken = 0usize;
    let mut chunk = Some(first);
    while let Some(batch) = chunk {
        let inputs: Vec<_> = batch.into_iter().collect();
        taken += inputs.len();
        drained.extend(kinds(&inputs));
        chunk = lp.hub.next_chunk(&rx, taken);
    }
    assert_eq!(taken, 300);
    let first_chunk: Vec<String> = drained.iter().take(64).cloned().collect();
    assert_eq!(first_chunk.len(), 64);
    let want_kinds: Vec<String> = (0..300).map(|seq| format!("replay-{seq}")).collect();
    assert_eq!(drained, want_kinds);
    // The reader ends on EOF behind the stash.
    Deadline::after(DEADLINE).recv_or_fail(&done, "the reader to return");
    reader.join().unwrap_or_else(|err| panic!("join: {err:?}"));
}

#[test]
fn an_answer_first_leaves_no_stash() {
    // The answer arrives before any replay: nothing is stashed. The
    // link hands the answer first, so the wait ends at once; the
    // replay behind it fills the queue, and dropping the loop ends
    // the reader waiting for a unit.
    let (mut lp, _theirs, tx, rx) = opened();
    let first_seq = session().len() as u64;
    let want = vec![replay(first_seq + 1000)];
    let mut lines = vec![{
        let answer = command_answer("a_1", want.clone());
        let mut bytes = serde_json::to_vec(&answer).unwrap_or_else(|err| panic!("encode: {err}"));
        bytes.push(b'\n');
        bytes
    }];
    lines.extend((0..64u64).map(|at| replay_line(first_seq + at, at)));
    let (hand_tx, hand_rx) = mpsc::channel();
    let link = FakeLink::with_lines(hand_tx, lines);
    let feed = Feed::new(tx.clone(), lp.hub.credits());
    let (reader, done) = spawn_reader(link, feed);
    let (answered_tx, answered) = mpsc::channel();
    std::thread::Builder::new()
        .name("attach-answer".to_owned())
        .spawn(move || {
            let target = lp.app.session().cloned().expect("attached");
            let result = lp
                .hub
                .answer(
                    &rx,
                    "a_1",
                    &target,
                    &mut lp.app,
                    &lp.tick,
                    lp.clock.as_ref(),
                    lp.tick.armed(),
                )
                .map(|answer| match answer {
                    super::super::hub::Answer::Lines(lines) => lines,
                    super::super::hub::Answer::Reopened => {
                        panic!("no reopening in this script")
                    }
                });
            let peak = lp.hub.answer_stash_peak();
            let stashed = lp.hub.stashed().len();
            answered_tx.send((result, peak, stashed, lp)).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    // The link hands the answer first: one drain for its hand-out.
    let leading = Deadline::after(DEADLINE);
    match leading.recv(&hand_rx) {
        Ok(got) => assert_eq!(got, 1, "the answer is handed out first"),
        Err(err) => panic!("waited {DEADLINE:?} for the answer's hand-out: {err}"),
    }
    let answered_wait = Deadline::after(DEADLINE);
    let (result, peak, stashed, lp) = answered_wait.recv_or_fail(&answered, "the history wait");
    assert_eq!(result.unwrap_or_else(|err| panic!("answer: {err}")), want);
    assert_eq!(peak, 0);
    assert_eq!(stashed, 0);
    // The replay behind it fills the queue; dropping the loop ends the
    // reader waiting for a unit.
    drop(lp);
    Deadline::after(DEADLINE).recv_or_fail(&done, "the reader to return");
    reader.join().unwrap_or_else(|err| panic!("join: {err:?}"));
}

#[test]
fn bad_answers_behind_replay_keep_the_stash() {
    // Rejected, unreadable and empty answers behind replay return their
    // existing results with the same stash.
    let mut rejected = line("command_rejected", None, None, json!({}));
    rejected.payload = json!({"command_id": "a_1", "message": "gone"})
        .as_object()
        .cloned()
        .unwrap_or_default();
    let mut unreadable = line("command_accepted", None, None, json!({}));
    unreadable.payload = json!({"command_id": "a_1", "result": {}})
        .as_object()
        .cloned()
        .unwrap_or_default();
    let empty = command_answer("a_1", Vec::new());
    for (name, answer, check) in [
        ("rejected", rejected, "Err(gone)"),
        (
            "unreadable",
            unreadable,
            "Err(the answer could not be read)",
        ),
        ("empty", empty, "Ok(vec![])"),
    ] {
        let replay_lines: Vec<_> = (0..30u64).map(replay).collect();
        let (result, peak, stashed, lp, _rx, done, reader) =
            wait_behind_replay(replay_lines, answer);
        match (name, result) {
            ("rejected", Err(message)) => assert_eq!(message, "gone"),
            ("unreadable", Err(message)) => assert_eq!(message, "the answer could not be read"),
            ("empty", Ok(lines)) => assert!(lines.is_empty()),
            (name, result) => panic!("{name} holds its result, not {check}: {result:?}"),
        }
        assert_eq!(peak, 30, "{name} records its stash");
        assert_eq!(stashed, 30, "{name} keeps its stash");
        drop(lp);
        Deadline::after(DEADLINE).recv_or_fail(&done, "the reader to return");
        reader.join().unwrap_or_else(|err| panic!("join: {err:?}"));
    }
}

/// Drains one logical batch through `take_batch` then `next_chunk`
/// until `None`: the chunk sizes, and the inputs folded.
#[track_caller]
fn drain_logical(hub: &mut Connection, rx: &mpsc::Receiver<Input>) -> Vec<Vec<Input>> {
    let mut chunks = Vec::new();
    let Some(first) = hub.take_batch(rx) else {
        return chunks;
    };
    let mut taken = 0usize;
    let mut chunk = Some(first);
    while let Some(batch) = chunk {
        let inputs: Vec<_> = batch.into_iter().collect();
        taken += inputs.len();
        chunks.push(inputs);
        chunk = hub.next_chunk(rx, taken);
    }
    chunks
}

#[test]
fn logical_batch_4095_4096_4097() {
    // 4095, 4096 and 4097 ready hub inputs give logical batches of
    // 4095; 4096; and 4096 then 1.
    for (count, sizes) in [
        (
            4095usize,
            vec![64; 63].into_iter().chain([63]).collect::<Vec<_>>(),
        ),
        (4096, vec![64; 64]),
        (4097, vec![64; 64]),
    ] {
        let mut hub = Connection::new(super::super::tests::idle_retry());
        let (tx, rx) = mpsc::channel();
        for seq in 0..count as u64 {
            tx.send(hub_line(seq))
                .unwrap_or_else(|err| panic!("send: {err}"));
        }
        // The first logical batch: every chunk but the last holds 64.
        let chunks = drain_logical(&mut hub, &rx);
        let got: Vec<usize> = chunks.iter().map(Vec::len).collect();
        assert_eq!(got, sizes, "{count} inputs");
        let kinds_got: Vec<String> = chunks.iter().flat_map(|chunk| kinds(chunk)).collect();
        let want: Vec<String> = (0..got.iter().sum::<usize>() as u64)
            .map(|seq| format!("line-{seq}"))
            .collect();
        assert_eq!(kinds_got, want, "ordered identities for {count}");
        if count == 4097 {
            // `taken` 4096 ends the batch receiving nothing: the last
            // line waits in the channel for the next batch.
            assert!(hub.next_chunk(&rx, 4096).is_none());
            let rest: Vec<_> = hub
                .take_batch(&rx)
                .expect("the last line")
                .into_iter()
                .collect();
            assert_eq!(kinds(&rest), ["line-4096"]);
        }
    }
}

#[test]
fn logical_batch_with_a_tick_at_4096() {
    // The 4096th input a tick: it joins the hub batch, and the logical
    // batch still holds 4096.
    let mut hub = Connection::new(super::super::tests::idle_retry());
    let (tx, rx) = mpsc::channel();
    for seq in 0..4095u64 {
        tx.send(hub_line(seq))
            .unwrap_or_else(|err| panic!("send: {err}"));
    }
    tx.send(Input::Tick)
        .unwrap_or_else(|err| panic!("send: {err}"));
    let chunks = drain_logical(&mut hub, &rx);
    let sizes: Vec<usize> = chunks.iter().map(Vec::len).collect();
    assert_eq!(sizes, vec![64; 64]);
    let kinds_got: Vec<String> = chunks.iter().flat_map(|chunk| kinds(chunk)).collect();
    assert_eq!(kinds_got.len(), 4096);
    assert_eq!(kinds_got[4095], "tick");
    assert_eq!(kinds_got[4094], "line-4094");
}

#[test]
fn logical_batch_with_a_key_inside() {
    // A key at position 64 ends the logical hub batch at the chunk
    // boundary and draws on its own frame: the hub inputs that arrived
    // before it fold first, in order.
    let mut hub = Connection::new(super::super::tests::idle_retry());
    let (tx, rx) = mpsc::channel();
    for seq in 0..64u64 {
        tx.send(hub_line(seq))
            .unwrap_or_else(|err| panic!("send: {err}"));
    }
    tx.send(Input::Bytes(b"a".to_vec()))
        .unwrap_or_else(|err| panic!("send: {err}"));
    for seq in 64..128u64 {
        tx.send(hub_line(seq))
            .unwrap_or_else(|err| panic!("send: {err}"));
    }
    let chunks = drain_logical(&mut hub, &rx);
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].len(), 64);
    let key: Vec<_> = hub.take_batch(&rx).expect("the key").into_iter().collect();
    assert_eq!(kinds(&key), ["bytes"]);
    let rest = drain_logical(&mut hub, &rx);
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].len(), 64);
    let kinds_got: Vec<String> = rest.iter().flat_map(|chunk| kinds(chunk)).collect();
    let want: Vec<String> = (64..128).map(|seq| format!("line-{seq}")).collect();
    assert_eq!(kinds_got, want);
    // A key after a full 4096 ends the batch receiving nothing: the key
    // waits in the channel for its own batch.
    let mut hub = Connection::new(super::super::tests::idle_retry());
    let (tx, rx) = mpsc::channel();
    for seq in 0..4096u64 {
        tx.send(hub_line(seq))
            .unwrap_or_else(|err| panic!("send: {err}"));
    }
    tx.send(Input::Bytes(b"a".to_vec()))
        .unwrap_or_else(|err| panic!("send: {err}"));
    let chunks = drain_logical(&mut hub, &rx);
    assert_eq!(chunks.len(), 64);
    assert!(hub.next_chunk(&rx, 4096).is_none());
    let key: Vec<_> = hub.take_batch(&rx).expect("the key").into_iter().collect();
    assert_eq!(kinds(&key), ["bytes"]);
}

#[test]
fn a_history_wait_at_the_plateau_stashes_queue_plus_one() {
    // The structural minimum of the attach shape: 65 replay lines with
    // the answer next in socket order. The reader parses only what flow
    // control lets it, so it holds at the plateau of 65 before the wait
    // starts; the wait then stashes exactly those 65.
    let first_seq = session().len() as u64;
    let mut lines: Vec<Vec<u8>> = (0..65u64)
        .map(|at| replay_line(first_seq + at, at))
        .collect();
    let want = vec![replay(first_seq + 1000), replay(first_seq + 1001)];
    let answer = command_answer("a_1", want.clone());
    lines.push(serde_json::to_vec(&answer).unwrap_or_else(|err| panic!("encode: {err}")));
    if let Some(last) = lines.last_mut() {
        last.push(b'\n');
    }
    let (hand_tx, hand_rx) = mpsc::channel();
    let link = FakeLink::with_lines(hand_tx, lines);
    let (mut lp, _theirs, tx, rx) = opened();
    let feed = Feed::new(tx.clone(), lp.hub.credits());
    let (reader, done) = spawn_reader(link, feed);
    // The plateau of 65 with nothing received: one drain.
    let plateau = Deadline::after(DEADLINE);
    for want_hand in 1..=65usize {
        match plateau.recv(&hand_rx) {
            Ok(got) => assert_eq!(got, want_hand, "hand-outs arrive in order"),
            Err(err) => panic!("waited {DEADLINE:?} for hand-out {want_hand}: {err}"),
        }
    }
    await_waiter(&lp.hub.credits(), "the reader to wait at its plateau");
    let (answered_tx, answered) = mpsc::channel();
    std::thread::Builder::new()
        .name("attach-answer".to_owned())
        .spawn(move || {
            let target = lp.app.session().cloned().expect("attached");
            let result = lp
                .hub
                .answer(
                    &rx,
                    "a_1",
                    &target,
                    &mut lp.app,
                    &lp.tick,
                    lp.clock.as_ref(),
                    lp.tick.armed(),
                )
                .map(|answer| match answer {
                    super::super::hub::Answer::Lines(lines) => lines,
                    super::super::hub::Answer::Reopened => {
                        panic!("no reopening in this script")
                    }
                });
            let peak = lp.hub.answer_stash_peak();
            let stashed = lp.hub.stashed().len();
            answered_tx.send((result, peak, stashed, lp)).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    let answered_wait = Deadline::after(DEADLINE);
    let (result, peak, stashed, lp) = answered_wait.recv_or_fail(&answered, "the history wait");
    assert_eq!(result.unwrap_or_else(|err| panic!("answer: {err}")), want);
    assert_eq!(peak, 65);
    assert_eq!(stashed, 65);
    drop(lp);
    Deadline::after(DEADLINE).recv_or_fail(&done, "the reader to return");
    reader.join().unwrap_or_else(|err| panic!("join: {err:?}"));
}

/// The fake hub's socket buffer: a bounded queue of serialized lines.
/// The writer pushes replay lines, the link pops one line per read,
/// and the command thread appends the history answer behind them.
/// Workers retain their own `Arc`, so the test's [`CloseOnDrop`] guard
/// closes it on unwind, releasing every waiter.
struct Wire {
    state: std::sync::Mutex<WireState>,
    changed: std::sync::Condvar,
    cap: usize,
}

/// What the wire holds, and whether it is closed.
struct WireState {
    lines: VecDeque<Vec<u8>>,
    closed: bool,
}

impl Wire {
    /// Holds at most `cap` lines.
    fn new(cap: usize) -> Arc<Wire> {
        Arc::new(Self {
            state: std::sync::Mutex::new(WireState {
                lines: VecDeque::new(),
                closed: false,
            }),
            changed: std::sync::Condvar::new(),
            cap,
        })
    }

    /// The state, even after a thread panicked holding it.
    fn lock(&self) -> std::sync::MutexGuard<'_, WireState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Pushes a line, waiting for room with the test's deadline. False
    /// when closed, or when the wait expires: expiry ends the writer
    /// like a close, and the test's own deadline then names the
    /// missing hand-out.
    fn push(&self, line: Vec<u8>) -> bool {
        let state = self.lock();
        let (mut state, waited) = self
            .changed
            .wait_timeout_while(state, DEADLINE, |state| {
                state.lines.len() >= self.cap && !state.closed
            })
            .unwrap_or_else(|poison| poison.into_inner());
        if state.closed || (waited.timed_out() && state.lines.len() >= self.cap) {
            return false;
        }
        state.lines.push_back(line);
        self.changed.notify_one();
        true
    }

    /// Pops the oldest line. None when closed and empty, or when the
    /// wait expires: expiry ends the reader like a close, and the
    /// test's own deadline then names the missing hand-out.
    fn pop(&self) -> Option<Vec<u8>> {
        let state = self.lock();
        let (mut state, waited) = self
            .changed
            .wait_timeout_while(state, DEADLINE, |state| {
                state.lines.is_empty() && !state.closed
            })
            .unwrap_or_else(|poison| poison.into_inner());
        if waited.timed_out() && state.lines.is_empty() && !state.closed {
            return None;
        }
        let line = state.lines.pop_front();
        if line.is_some() {
            self.changed.notify_one();
        }
        line
    }

    /// Closes the wire: every waiter wakes and ends.
    fn close(&self) {
        self.lock().closed = true;
        self.changed.notify_all();
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        self.close();
    }
}

/// Closes the wire when the test unwinds: it holds its own `Arc`, apart
/// from the ones the workers retain, so dropping the test's `Arc`
/// releases nothing but dropping this guard still closes the wire.
struct CloseOnDrop(Arc<Wire>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// The link reading the wire: one line per read, reporting each
/// hand-out's count, blocking when empty until the wire closes. A short
/// read finishes the same line on the next read, reported once.
struct WireLink {
    wire: Arc<Wire>,
    handouts: mpsc::Sender<usize>,
    current: Vec<u8>,
    at: usize,
    handed: usize,
    count: Arc<AtomicUsize>,
    eof: bool,
}

impl WireLink {
    fn new(wire: Arc<Wire>, handouts: mpsc::Sender<usize>) -> Self {
        Self {
            wire,
            handouts,
            current: Vec::new(),
            at: 0,
            handed: 0,
            count: Arc::new(AtomicUsize::new(0)),
            eof: false,
        }
    }
}

impl Read for WireLink {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.at >= self.current.len() {
            match self.wire.pop() {
                None => {
                    if !self.eof {
                        self.eof = true;
                        self.handouts.send(self.handed + 1).unwrap_or(());
                    }
                    return Ok(0);
                }
                Some(line) => {
                    self.current = line;
                    self.at = 0;
                }
            }
        }
        let start = self.at;
        let end = start + buf.len().min(self.current.len() - start);
        buf[..end - start].copy_from_slice(&self.current[start..end]);
        self.at = end;
        if self.at >= self.current.len() {
            self.current.clear();
            self.at = 0;
            self.handed += 1;
            self.count.store(self.handed, Ordering::SeqCst);
            self.handouts.send(self.handed).unwrap_or(());
        }
        Ok(end - start)
    }
}

/// The attach row's 10 MiB band: the fixture pool's serialized bytes
/// reach 10,485,760 and stay under 11,534,336, the band `size_note`
/// states in `crates/bench/examples/bench/attach.rs`.
const TEN_MIB_LOW: usize = 10_485_760;
const TEN_MIB_HIGH: usize = 11_534_336;

/// One 4,096-byte reply carrying marker `turn`.
fn big_reply(turn: usize) -> String {
    let mut text = format!("fixture {turn} ");
    while text.len() < 4096 {
        text.push_str(&format!("fixture {turn} "));
    }
    text.truncate(4096);
    text
}

/// Wire lines numbered from the session's last line, as serialized lines
/// with their newlines, with the pool's total bytes: whole turns until at
/// least `min_lines` lines and `min_bytes` bytes are held, so asking for a
/// prefix of the 10 MiB pool gives lines byte-identical to its start.
fn fixture_lines(min_lines: usize, min_bytes: usize) -> (Vec<Vec<u8>>, usize) {
    let first_seq = session().len() as u64;
    let mut lines = Vec::new();
    let mut bytes = 0usize;
    let mut seq = first_seq;
    let mut turn = 0usize;
    while bytes < min_bytes || lines.len() < min_lines {
        let prompt = json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": format!("prompt {turn}")}]}]});
        for (kind, action, payload) in [
            ("turn_started", None, prompt),
            (
                "text_completed",
                Some(format!("a_m{turn}")),
                json!({"text": big_reply(turn)}),
            ),
            ("turn_completed", None, json!({"outcome": "completed"})),
        ] {
            let envelope = line(kind, Some(seq), action.as_deref(), payload);
            seq += 1;
            let mut wire =
                serde_json::to_vec(&envelope).unwrap_or_else(|err| panic!("encode: {err}"));
            wire.push(b'\n');
            bytes += wire.len();
            lines.push(wire);
        }
        turn += 1;
    }
    (lines, bytes)
}

/// The 10 MiB fixture pool: turns with 4,096-byte replies, as
/// `fixture_lines` builds them, up to the attach row's 10 MiB band.
fn ten_mib_fixture() -> (Vec<Vec<u8>>, usize) {
    fixture_lines(0, TEN_MIB_LOW)
}

/// Serves `history` on the hub's end from the session's lines: the
/// first command waits for the test's go-ahead, later ones answer at
/// once, and the count of history commands seen returns with the
/// thread. A window with no `from_seq` answers the latest lines up to
/// `to_seq`, as the hub does. Ends at EOF, when the loop hangs up.
fn serve_history(
    theirs: UnixStream,
    wire: Arc<Wire>,
    go: mpsc::Receiver<()>,
    lines: Vec<contract::Envelope>,
    observed: Option<(Arc<AtomicUsize>, mpsc::Sender<usize>)>,
) -> (
    std::thread::JoinHandle<()>,
    mpsc::Receiver<(usize, Vec<contract::Envelope>)>,
) {
    let (done_tx, done) = mpsc::channel();
    let hub = std::thread::Builder::new()
        .name("attach-commands".to_owned())
        .spawn(move || {
            let mut reader = std::io::BufReader::new(theirs);
            let mut text = String::new();
            let mut seen = 0usize;
            let mut answered = Vec::new();
            let mut go = Some(go);
            loop {
                text.clear();
                match std::io::BufRead::read_line(&mut reader, &mut text) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let command: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
                if command["command"] != "history" {
                    continue;
                }
                seen += 1;
                if let Some((count, report)) = &observed {
                    report.send(count.load(Ordering::SeqCst)).unwrap_or(());
                }
                if let Some(go) = go.take() {
                    // The test's go-ahead, sent once the writer is
                    // joined; a dropped sender releases a panicking
                    // test's thread.
                    if go.recv().is_err() {
                        break;
                    }
                }
                let from = command["args"]["from_seq"].as_u64().unwrap_or(0);
                let to = command["args"]["to_seq"].as_u64().unwrap_or(u64::MAX);
                let id = command["id"].as_str().unwrap_or_default().to_owned();
                let result = super::tail_history(&lines, from, to);
                if answered.is_empty() {
                    answered = result.clone();
                }
                let mut reply = serde_json::to_vec(&command_answer(&id, result))
                    .unwrap_or_else(|err| panic!("encode: {err}"));
                reply.push(b'\n');
                if !wire.push(reply) {
                    break;
                }
            }
            done_tx.send((seen, answered)).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    (hub, done)
}

/// A full subscription's opening boundary, without adding a durable line.
fn opening(app: &mut crate::app::App, last: u64) {
    app.on_line(Line::Session(line(
        "command_accepted",
        None,
        None,
        json!({"command_id": "opening", "result": {"last_seq": last}}),
    )));
}

/// The opening boundary carrying the open's own summary id, so the
/// accept matches the in-flight subscribe and the gate reaches `Due`.
fn opening_as(app: &mut crate::app::App, id: &str, last: u64) {
    app.on_line(Line::Session(line(
        "command_accepted",
        None,
        None,
        json!({"command_id": id, "result": {"last_seq": last}}),
    )));
}

/// A hub event naming one session, with or without a fold boundary.
fn stream_event(kind: &str, session: &contract::SessionId, last: Option<u64>) -> Line {
    let mut payload = json!({"session_id": session.0, "how": "crashed"});
    if let Some(last) = last {
        payload["last_seq"] = json!(last);
    }
    Line::Hub(contract::HubLine {
        kind: contract::HubEventKind::from(kind.to_owned()),
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: payload.as_object().unwrap().clone(),
    })
}

/// Scrolls to the dropped first page using the app's injected clock.
fn demand_top(lp: &mut super::super::Loop<ratatui::backend::TestBackend>) {
    for _ in 0..100 {
        lp.app.on_key(crate::keys::Key::PageUp, lp.clock.now());
    }
}

#[test]
fn a_history_wait_does_not_end_on_an_unrelated_hub_line() {
    let (mut lp, _theirs, tx, rx) = opened();
    let session = lp.app.session().unwrap().clone();
    let want = vec![replay(1000)];
    tx.send(Input::Hub(stream_event("attention", &session, None)))
        .unwrap();
    tx.send(Input::Hub(Line::Session(command_answer(
        "a_1",
        want.clone(),
    ))))
    .unwrap();
    // Every input is ready and EOF bounds the wait without a timer.
    drop(tx);
    let answer = lp.hub.answer(
        &rx,
        "a_1",
        &session,
        &mut lp.app,
        &lp.tick,
        lp.clock.as_ref(),
        lp.tick.armed(),
    );
    assert_eq!(answer, Ok(super::super::hub::Answer::Lines(want)));
    assert!(!lp.app.pass_open());
    let stashed = lp.hub.stashed();
    assert_eq!(stashed.len(), 1);
    assert!(
        matches!(&stashed[0], Input::Hub(Line::Hub(line)) if line.kind == HubEventKind::Attention)
    );
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

/// One `history` wait through a reopening: the fetch's result and the loop
/// back, with the minted id, the needed span and the awaited lines.
type FetchedPastReopen = (
    Result<Vec<contract::Envelope>, String>,
    super::super::Loop<ratatui::backend::TestBackend>,
    String,
    std::ops::RangeInclusive<contract::Seq>,
    Vec<contract::Envelope>,
);

/// Runs one `history` wait for the attached session through `fetch` on a
/// thread of its own, answering the minted command after a `stream_reopened`
/// naming `reopened`. The caller names which reopening the wait sees:
/// another session's, or the read one.
fn fetch_past_reopen(
    read: contract::SessionId,
    reopened: contract::SessionId,
) -> FetchedPastReopen {
    let (mut lp, theirs, tx, rx) = opened();
    assert_eq!(
        lp.app.session(),
        Some(&read),
        "the read session is attached"
    );
    demand_top(&mut lp);
    let needed = lp.app.needs();
    assert!(!needed.is_empty(), "the top page still needs its lines");
    let (segment, span) = needed[0].clone();
    assert_eq!(segment, read, "the top page is the read session's");
    // One `history` command answers 256 lines at most: fetch the span's
    // first chunk, so the wait below sees exactly one command. The fold
    // still lands the span's page, which is what `needs` tracks.
    let from = span.start().0;
    let end = from
        .saturating_add(super::super::hub::HISTORY_LINES - 1)
        .min(span.end().0);
    let range = contract::Seq(from)..=contract::Seq(end);
    let want = super::history(&session(), from, end);
    assert!(!want.is_empty(), "the chunk holds the read session's lines");
    let fetch_session = segment.clone();
    let fetch_range = range.clone();
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("attach-history-fetch".to_owned())
        .spawn(move || {
            let result = lp.hub.fetch(
                &rx,
                &fetch_session,
                &fetch_range,
                &mut lp.app,
                &lp.tick,
                lp.clock.as_ref(),
                lp.tick.armed(),
            );
            done.send((result, lp)).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    // The write precedes the wait: the command is already buffered once the
    // fetch runs, so the read below returns at once.
    theirs
        .set_nonblocking(true)
        .unwrap_or_else(|err| panic!("nonblocking: {err}"));
    let command = read_command(&theirs);
    assert_eq!(
        command["command"], "history",
        "the fetch asks once: {command}"
    );
    let id = command["id"]
        .as_str()
        .unwrap_or_else(|| panic!("the minted id: {command}"))
        .to_owned();
    let last = session().len() as u64;
    tx.send(Input::Hub(stream_event(
        "stream_reopened",
        &reopened,
        Some(last),
    )))
    .unwrap_or_else(|err| panic!("send: {err}"));
    // The wait may already have ended on the reopening, leaving the answer
    // nowhere to go; the assertions below tell a live wait from a dead one.
    tx.send(Input::Hub(Line::Session(command_answer(&id, want.clone()))))
        .unwrap_or(());
    let (result, lp) = Deadline::after(DEADLINE).recv_or_fail(&finished, "the history wait to end");
    // No second command went out: the fetch returned after its one answer.
    let mut byte = [0u8; 1];
    match (&theirs).read(&mut byte) {
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
        Ok(0) => panic!("the hub's end closed"),
        Ok(_) => panic!("the fetch asked twice"),
        Err(error) => panic!("the hub's read failed: {error}"),
    }
    (result, lp, id, span, want)
}

/// A reopening for another session leaves the read's history wait live:
/// the wait answers with the read session's lines, which fold into its
/// page. B is the session being read; A resumes alongside it.
#[test]
fn a_reopened_stream_for_another_session_leaves_the_history_wait_live() {
    let read = contract::SessionId(super::SESSION.to_owned());
    let other = contract::SessionId("s_bbbbbbbbbbbbbbbb".into());
    assert_ne!(read, other, "two sessions resume at once");
    let (result, mut lp, id, span, want) = fetch_past_reopen(read.clone(), other);
    let lines = result.unwrap_or_else(|err| panic!("the foreign reopening ends the wait: {err}"));
    assert_eq!(
        lines, want,
        "the wait answers with the read session's lines"
    );
    assert_eq!(
        lp.app.outbox.waiting(&id),
        None,
        "the foreign reopening abandons nothing"
    );
    lp.app.load_inner(&read, lines);
    assert!(
        !lp.app.needs().contains(&(read.clone(), span)),
        "the folded page is no longer needed"
    );
    assert!(
        lp.app.pages().part(0).is_some(),
        "the folded page is resident"
    );
}

/// A reopening for the read session abandons its history wait at once:
/// the wait ends with no lines and the minted id is abandoned.
#[test]
fn a_reopened_stream_for_the_read_session_abandons_its_wait() {
    let read = contract::SessionId(super::SESSION.to_owned());
    let (result, lp, id, _, _) = fetch_past_reopen(read.clone(), read.clone());
    assert_eq!(
        result,
        Ok(Vec::new()),
        "the reopening ends the wait with no lines"
    );
    assert_eq!(
        lp.app.outbox.waiting(&id),
        Some(crate::app::Waiting::Abandoned),
        "the read session's reopening abandons its wait"
    );
}

#[test]
fn a_full_ack_replaces_its_own_boundary_and_keeps_other_sessions_passes() {
    let (mut lp, _, _, _) = opened();
    let last = session().len() as u64 + 10;
    opening(&mut lp.app, last + 10);
    opening(&mut lp.app, last);
    lp.app.on_line(Line::Session(replay(last - 1)));
    assert!(
        lp.app.pass_open(),
        "the replacement boundary is not folded yet"
    );
    lp.app.on_line(Line::Session(replay(last)));
    assert!(
        !lp.app.pass_open(),
        "the superseded boundary must not remain"
    );

    let other = contract::SessionId("s_bbbbbbbbbbbbbbbb".into());
    lp.app
        .on_line(stream_event("stream_reopened", &other, Some(last + 20)));
    opening(&mut lp.app, last);
    lp.app.on_line(Line::Session(replay(last)));
    assert!(
        lp.app.pass_open(),
        "the acknowledgement preserves the other session's pass"
    );
    lp.app.on_line(stream_event("stream_closed", &other, None));
    assert!(!lp.app.pass_open());
}

#[test]
fn marking_a_reopen_pending_replaces_its_session_and_keeps_other_pending_passes() {
    let (mut lp, _, _, _) = opened();
    let session = lp.app.session().unwrap().clone();
    let other = contract::SessionId("s_bbbbbbbbbbbbbbbb".into());
    let last = super::session().len() as u64 + 10;
    opening(&mut lp.app, last);
    lp.app.reopen_pending(session.clone());
    lp.app.on_line(Line::Session(replay(last)));
    assert!(
        lp.app.pass_open(),
        "a pending reopening supersedes the old boundary"
    );
    lp.app.reopen_pending(session.clone());
    assert!(
        lp.app.pass_open(),
        "marking the same session pending again keeps it open"
    );
    lp.app.reopen_pending(other.clone());
    lp.app
        .on_line(stream_event("stream_reopened", &other, None));
    assert!(
        lp.app.pass_open(),
        "marking another session pending must preserve the first"
    );
    lp.app
        .on_line(stream_event("stream_reopened", &session, None));
    assert!(!lp.app.pass_open(), "both pending passes have now ended");
}

#[test]
fn opening_passes_gate_pages_until_the_boundary_is_folded() {
    let (mut lp, _, _, _) = opened();
    demand_top(&mut lp);
    let needs = lp.app.needs();
    assert!(!needs.is_empty());
    let last = session().len() as u64 + 10;
    opening(&mut lp.app, last);
    assert!(lp.app.pass_open());
    assert!(lp.app.needs().is_empty());
    lp.app.on_line(Line::Session(replay(last - 1)));
    assert!(lp.app.pass_open());
    assert!(lp.app.needs().is_empty());
    lp.app.on_line(Line::Session(replay(last)));
    assert!(!lp.app.pass_open());
    assert_eq!(lp.app.needs(), needs);
    opening(&mut lp.app, last);
    lp.app.on_line(Line::Session(replay(last + 1)));
    assert!(!lp.app.pass_open());
    let empty = line(
        "command_accepted",
        None,
        None,
        json!({"command_id": "empty"}),
    );
    lp.app.on_line(Line::Session(empty));
    assert!(!lp.app.pass_open());
}

#[test]
fn stream_endings_close_only_the_named_pass_and_disconnect_clears_all() {
    let (mut lp, _, _, _) = opened();
    let session = lp.app.session().unwrap().clone();
    let other = contract::SessionId("s_bbbbbbbbbbbbbbbb".into());
    opening(&mut lp.app, 9000);
    lp.app.on_line(stream_event("stream_closed", &other, None));
    assert!(lp.app.pass_open());
    lp.app
        .on_line(stream_event("stream_closed", &session, None));
    assert!(!lp.app.pass_open());
    opening(&mut lp.app, 9000);
    lp.app
        .on_line(stream_event("stream_reopened", &other, Some(9000)));
    let mut other_boundary = replay(9000);
    other_boundary.session_id = other.clone();
    lp.app.on_line(Line::Session(other_boundary));
    assert!(
        lp.app.pass_open(),
        "another session's boundary leaves this pass open"
    );
    lp.app.on_line(stream_event("session_left", &session, None));
    assert!(!lp.app.pass_open(), "the top-level session ends its pass");
    lp.app
        .on_line(stream_event("stream_reopened", &session, Some(9000)));
    assert!(lp.app.pass_open());
    lp.app
        .on_line(stream_event("stream_reopened", &other, Some(9001)));
    lp.app
        .on_line(stream_event("stream_closed", &session, None));
    assert!(lp.app.pass_open(), "the delegate session's pass remains");
    let mut other_boundary = replay(9001);
    other_boundary.session_id = other.clone();
    lp.app.on_line(Line::Session(other_boundary));
    assert!(!lp.app.pass_open(), "the delegate boundary ends its pass");
    lp.app
        .on_line(stream_event("stream_reopened", &session, Some(9002)));
    lp.app
        .on_line(stream_event("stream_reopened", &other, None));
    assert!(lp.app.pass_open());
    lp.app
        .on_line(stream_event("stream_reopened", &session, None));
    assert!(!lp.app.pass_open(), "an empty reopening has no pass");
    opening(&mut lp.app, 9000);
    lp.app.disconnected();
    assert!(!lp.app.pass_open());
}

#[test]
fn pending_reopen_survives_older_end_events_and_seq_lines() {
    let (mut lp, _, _, _) = opened();
    let session = lp.app.session().unwrap().clone();
    lp.app.reopen_pending(session.clone());
    for kind in ["session_left", "stream_closed"] {
        lp.app.on_line(stream_event(kind, &session, None));
        assert!(lp.app.pass_open(), "{kind} predates the pending reopening");
    }
    lp.app.on_line(Line::Session(replay(9999)));
    assert!(lp.app.pass_open(), "only the reopening resolves Pending");
    lp.app
        .on_line(stream_event("stream_reopened", &session, Some(10000)));
    lp.app.on_line(Line::Session(replay(9999)));
    assert!(lp.app.pass_open());
    lp.app.on_line(Line::Session(replay(10000)));
    assert!(!lp.app.pass_open());
    lp.app.reopen_pending(session);
    lp.app.disconnected();
    assert!(!lp.app.pass_open());
}

#[test]
fn abandoned_history_answers_are_discarded_once_by_id() {
    for kind in ["command_accepted", "command_rejected"] {
        let (mut lp, _, _, _) = opened();
        lp.app.abandon_history("late".into());
        let mut answer = line(
            kind,
            None,
            None,
            json!({"command_id": "late", "result": {"last_seq": 9000}}),
        );
        lp.app.on_line(Line::Session(answer.clone()));
        assert!(!lp.app.pass_open());
        answer.kind = EventKind::CommandAccepted;
        lp.app.on_line(Line::Session(answer));
        assert!(
            lp.app.pass_open(),
            "the abandoned id leaves the set on its first answer"
        );
    }
    let (mut lp, _, _, _) = opened();
    lp.app.abandon_history("late".into());
    lp.app.disconnected();
    lp.app.on_line(Line::Session(line(
        "command_accepted",
        None,
        None,
        json!({"command_id": "late", "result": {"last_seq": 9000}}),
    )));
    assert!(lp.app.pass_open(), "disconnect clears abandoned ids");
}

#[test]
fn the_boundary_line_sends_a_deferred_search_without_another_hub_line() {
    let (mut lp, _, _, _) = opened();
    let last = session().len() as u64 + 10;
    opening(&mut lp.app, last);
    lp.app.on_key(crate::keys::Key::CtrlF, lp.clock.now());
    lp.app.on_key(crate::keys::Key::Char('z'), lp.clock.now());
    assert!(lp.app.find_due(1).is_empty());
    let outgoing = lp.app.on_line(Line::Session(replay(last)));
    assert!(outgoing.iter().any(
        |text| serde_json::from_str::<serde_json::Value>(text).unwrap()["command"] == "history"
    ));
}

#[test]
fn a_session_left_before_the_boundary_allows_history_on_demand() {
    let (mut lp, theirs, tx, rx) = opened();
    let session = lp.app.session().unwrap().clone();
    let last = super::session().len() as u64 + 10;
    opening(&mut lp.app, last);
    lp.app.on_line(Line::Session(replay(last - 1)));
    lp.app.on_line(stream_event("session_left", &session, None));
    assert!(!lp.app.pass_open());
    let seen = serve(theirs, tx.clone(), answers_all());
    let _lp = super::run(lp, rx, &tx, super::to_the_top());
    assert!(!super::ranges(&seen).is_empty());
}

/// A mouse report against the targets drawn for the app's current view.
fn select_report(app: &mut crate::app::App, kind: crate::keys::MouseKind, col: u16, row: u16) {
    // The app's own size: the layout draws to its height.
    let (width, height) = app.screen_size();
    let area = ratatui::layout::Rect::new(0, 0, width, height);
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    let targets = crate::view::render(app, area, &mut buffer, None);
    app.on_select(&crate::keys::Mouse { kind, col, row }, &targets);
}

#[test]
fn an_open_delegate_item_pass_ends_on_the_delegates_last_seq() {
    use crate::app::items::testkit;
    let mut app = testkit::home();
    testkit::opened(&mut app);
    testkit::start_delegate(&mut app, "j_pass", testkit::DELEGATE_A);
    let outgoing = testkit::open(&mut app, "j_pass");
    assert!(app.item_open());
    let mut accepted = line(
        "command_accepted",
        None,
        None,
        json!({"command_id": outgoing[0]["id"], "result": {"last_seq": 9000}}),
    );
    accepted.session_id = contract::SessionId(testkit::DELEGATE_A.into());
    app.on_line(Line::Session(accepted));
    assert!(
        app.pass_open(),
        "the item subscribe is consumed only after opening its pass"
    );
    let mut boundary = replay(9000);
    boundary.session_id = contract::SessionId(testkit::DELEGATE_A.into());
    app.on_line(Line::Session(boundary));
    assert!(!app.pass_open());
}

#[test]
fn a_copy_pins_its_dropped_page_without_loading_during_a_pass() {
    use crate::keys::{Button, Key, MouseKind};
    let (mut lp, _, _, _) = opened();
    demand_top(&mut lp);
    let needed = lp.app.needs();
    assert!(!needed.is_empty());
    // A whole page can span several wire answers; the app loads it whole.
    let first: Vec<_> = session()
        .into_iter()
        .filter(|line| needed[0].1.contains(&line.seq.unwrap()))
        .collect();
    let piece = first
        .first()
        .map(|line| line.session_id.clone())
        .expect("the log names its session");
    lp.app.load(&piece, first.clone());
    assert!(lp.app.pages().part(0).is_some());
    select_report(&mut lp.app, MouseKind::Press(Button::Left), 2, 0);
    select_report(&mut lp.app, MouseKind::Drag(Button::Left), 59, 2);
    lp.app.on_key(Key::End, lp.clock.now());
    assert!(lp.app.pages().part(0).is_none());
    let last = session().len() as u64 + 10;
    opening(&mut lp.app, last);
    select_report(&mut lp.app, MouseKind::Release, 59, 2);
    // The release waits on its dropped page: the copy below runs once it
    // loads.
    assert_eq!(lp.app.take_copy(), None);
    assert!(lp.app.needs().is_empty());
    lp.app.on_line(Line::Session(replay(last)));
    assert!(lp.app.needs().iter().any(|(_, range)| range.start().0 == 0));
    lp.app.load(&piece, first);
    assert!(
        lp.app
            .take_copy()
            .expect("copy after its page loads")
            .contains("first")
    );
}

/// Runs a history wait whose answer follows a reopening and a finite fold.
/// The older ending case also queues a key ahead of the reopening.
fn reopened_history(older_ending: bool) {
    let r = 367usize;
    let (pool, _) = fixture_lines(r, 0);
    let wire = Wire::new(174);
    let _guard = CloseOnDrop(Arc::clone(&wire));
    let (hand_tx, hand_rx) = mpsc::channel();
    let link = WireLink::new(Arc::clone(&wire), hand_tx);
    let count = Arc::clone(&link.count);
    let count_for_taken = Arc::clone(&link.count);
    let (mut lp, theirs, tx, rx) = opened();
    let session_id = lp.app.session().unwrap().clone();
    let feed = Feed::new(tx.clone(), lp.hub.credits());
    let (reader, reader_done) = spawn_reader(link, feed);
    demand_top(&mut lp);
    let (history_tx, histories) = mpsc::channel();
    let (server_done_tx, server_done) = mpsc::channel();
    let (taken_tx, taken) = mpsc::channel();
    let server_wire = Arc::clone(&wire);
    let input = tx.clone();
    let prefix = if older_ending { 3 } else { 1 };
    // A `full` subscribe folds the whole log from seq 0: the session's
    // own lines, then the tail.
    let mut script: Vec<Vec<u8>> = session()
        .iter()
        .map(|env| {
            let mut b = serde_json::to_vec(env).unwrap();
            b.push(b'\n');
            b
        })
        .collect();
    script.extend(pool[..r].iter().cloned());
    let script_len = script.len();
    // The hub answers `history` from the same log it replays.
    let mut full = session();
    full.extend(
        pool[..r]
            .iter()
            .map(|bytes| serde_json::from_slice::<contract::Envelope>(bytes).unwrap()),
    );
    let (page_zero_tx, page_zero) = mpsc::channel();
    // The loop writes a command line per replayed line (`commands`). The
    // server below waits on the wire while the replay drains, so a
    // thread of its own keeps reading the socket: with the server the
    // only reader, a full socket buffer blocks the loop's write, the
    // loop stops returning the reader's credits, and the hand-outs the
    // server waits for stop. It ends when the loop drops its end.
    let (command_tx, command_rx) = mpsc::channel::<String>();
    let command_reader = std::thread::spawn(move || {
        let mut commands = std::io::BufReader::new(theirs);
        loop {
            let mut text = String::new();
            match std::io::BufRead::read_line(&mut commands, &mut text) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            if command_tx.send(text).is_err() {
                break;
            }
        }
    });
    let server = std::thread::spawn(move || {
        let mut seen = 0;
        // Ends when the reader thread above ends and drops its sender.
        while let Ok(text) = command_rx.recv() {
            let command: serde_json::Value = serde_json::from_str(&text).unwrap();
            if command["command"] != "history" {
                continue;
            }
            seen += 1;
            history_tx.send(count.load(Ordering::SeqCst)).unwrap_or(());
            if seen == 1 {
                let encode = |line: Line| {
                    let mut bytes = match line {
                        Line::Hub(line) => serde_json::to_vec(&line).unwrap(),
                        Line::Session(line) => serde_json::to_vec(&line).unwrap(),
                        Line::PreSessionExit(line) => serde_json::to_vec(&line).unwrap(),
                    };
                    bytes.push(b'\n');
                    bytes
                };
                if older_ending {
                    assert!(server_wire.push(encode(stream_event(
                        "session_left",
                        &session_id,
                        None
                    ))));
                    // A second read proves the previous line was sent to
                    // the input channel before the key is sent there.
                    assert!(server_wire.push(encode(Line::Session(line(
                        "read_marker",
                        None,
                        None,
                        json!({})
                    )))));
                    let wait = Deadline::after(DEADLINE);
                    for want in 1..=2 {
                        assert_eq!(
                            wait.recv_or_fail(&hand_rx, "the older ending to reach the reader"),
                            want
                        );
                    }
                    let keys = super::to_the_top()
                        .into_iter()
                        .flat_map(|input| {
                            let Input::Bytes(bytes) = input else {
                                panic!("PageUp bytes");
                            };
                            bytes
                        })
                        .collect();
                    input.send(Input::Bytes(keys)).unwrap();
                }
                let last = session().len() + r - 1;
                assert!(server_wire.push(encode(stream_event(
                    "stream_reopened",
                    &session_id,
                    Some(last as u64)
                ))));
                // A push that fails would leave the replay short of the
                // threshold below, so it fails here, naming the push.
                for line in &script {
                    assert!(
                        server_wire.push(line.clone()),
                        "the wire to take every replayed line"
                    );
                }
            }
            let from = command["args"]["from_seq"].as_u64().unwrap();
            let to = command["args"]["to_seq"].as_u64().unwrap();
            let id = command["id"].as_str().unwrap();
            // The abandoned first answer must never populate page zero.
            let lines = if seen == 1 {
                Vec::new()
            } else {
                super::history(&full, from, to)
            };
            let mut answer = serde_json::to_vec(&command_answer(id, lines)).unwrap();
            answer.push(b'\n');
            if !server_wire.push(answer) {
                break;
            }
            if seen == 1 {
                // A read after the late answer proves the answer reached
                // the loop's input before any key the test sends next.
                let mut marker = serde_json::to_vec(&line("read_marker", None, None, json!({})))
                    .unwrap_or_else(|err| panic!("encode: {err}"));
                marker.push(b'\n');
                assert!(server_wire.push(marker));
                let wire_lines = prefix + script_len + 2;
                let reads = Deadline::after(DEADLINE);
                while reads.recv_or_fail(&hand_rx, "the reader to take the late answer")
                    < wire_lines
                {}
                taken_tx.send(()).unwrap_or(());
            }
        }
        server_done_tx.send(seen).unwrap_or(());
    });
    let (done_tx, done) = mpsc::channel();
    std::thread::spawn(move || {
        pause::install_page_zero(b"\x1b[6~", page_zero_tx);
        let code = lp
            .run(&rx)
            .expect("loop completes without terminal failure");
        done_tx.send((code, lp)).unwrap_or(());
    });
    for input in super::to_the_top() {
        tx.send(input).unwrap();
    }
    let wait = Deadline::after(DEADLINE);
    assert_eq!(
        wait.recv_or_fail(&histories, "the initial history request"),
        0
    );
    // Its own bound, made when this wait starts: the replay drain is a slow
    // step of its own, and must not use up the late-answer wait's time
    // (`docs/testing.md`, "Waits and timeouts"). The count is the existing
    // hand-out signal the server's late-answer wait reads.
    let drained = Deadline::after(DEADLINE);
    while count_for_taken.load(Ordering::SeqCst) < prefix + script_len {
        if drained.left().is_zero() {
            panic!("waited {DEADLINE:?} for the replay to drain");
        }
        std::thread::yield_now();
    }
    Deadline::after(DEADLINE).recv_or_fail(&taken, "the reader to take the late answer");
    // The fold held page zero, so the top owes nothing: a few pages down
    // reach the page after it, which the landing dropped.
    for _ in 0..12 {
        tx.send(Input::Bytes(b"\x1b[6~".to_vec())).unwrap();
    }
    // Page 0 as the loop held it when the first PageDown arrived, after
    // the landing and the late empty answer: the fold's first page.
    let held_zero = Deadline::after(DEADLINE).recv_or_fail(&page_zero, "page 0 before the keys");
    assert!(
        held_zero.iter().any(|row| row.contains("first")),
        "page zero holds the session's first prompt: {held_zero:?}"
    );
    // The late empty answer did not erase the landed page: the first
    // turn's tool steps still follow its prompt.
    assert!(
        held_zero.iter().any(|row| row.contains("read")),
        "page zero keeps the first turn's tool steps: {held_zero:?}"
    );
    // Its own bound, made when this wait starts: the replay drain above
    // is a slow step of its own, and must not use up this step's time.
    let second =
        Deadline::after(DEADLINE).recv_or_fail(&histories, "history after the reopened fold");
    tx.send(quit_leaving_work()).unwrap();
    let (code, lp) = Deadline::after(DEADLINE).recv_or_fail(&done, "the loop to quit after paging");
    wire.close();
    // (`docs/tui.md`, "History and paging": a pass blocks `history`, so the
    // reopened fold's history waits until the pass ends; scrolling waits too).
    assert!(
        second >= prefix + script_len,
        "history before the last fold line: {second}, prefix {prefix}, replay {script_len}"
    );
    assert!(lp.hub.answer_stash_peak() <= K);
    assert!(!lp.app.pass_open());
    assert_eq!(code, 0);
    drop(lp);
    Deadline::after(DEADLINE).recv_or_fail(&reader_done, "the reader to end");
    reader.join().unwrap();
    let seen = Deadline::after(DEADLINE).recv_or_fail(&server_done, "the command server to end");
    server.join().unwrap();
    command_reader.join().unwrap();
    // (`docs/tui.md`, "History and paging": the late answer is discarded by
    // its id, and the page loads in a frame after the pass ends).
    assert!(seen > 1, "pages load after the pass ends");
}

#[test]
fn page_zero_is_observed_when_page_down_follows_page_up_in_a_batch() {
    let (mut lp, _theirs, tx, rx) = opened();
    let (page_zero_tx, page_zero) = mpsc::channel();
    tx.send(Input::Bytes(b"\x1b[5~".to_vec())).unwrap();
    tx.send(Input::Bytes(b"\x1b[6~".to_vec())).unwrap();
    tx.send(quit_leaving_work()).unwrap();
    pause::install_page_zero(b"\x1b[6~", page_zero_tx);
    lp.run(&rx)
        .expect("loop completes without terminal failure");
    Deadline::after(DEADLINE).recv_or_fail(&page_zero, "page 0 before the keys");
}

#[test]
fn a_reopen_ends_the_history_wait_at_the_opening_window() {
    reopened_history(false);
}

#[test]
fn a_stashed_session_left_and_page_up_cannot_clear_a_pending_reopen() {
    reopened_history(true);
}

#[test]
fn a_history_waits_for_the_opening_pass_at_the_opening_window() {
    const LARGEST_REPLAY: usize = 193 + 174;
    let (pool, _) = fixture_lines(LARGEST_REPLAY, 0);
    for w in [64usize, 65, 66, 174] {
        let r = 193 + w;
        let wire = Wire::new(w);
        let _guard = CloseOnDrop(Arc::clone(&wire));
        let (hand_tx, hand_rx) = mpsc::channel();
        let link = WireLink::new(Arc::clone(&wire), hand_tx);
        let count = Arc::clone(&link.count);
        let (mut lp, theirs, tx, rx) = opened();
        // The demand the history answers is staged before the pass
        // opens: paging waits while the pass runs (`docs/tui.md`,
        // "History and paging"), so mid-pass pages are dropped.
        demand_top(&mut lp);
        let last = session().len() + r - 1;
        lp.app.on_line(Line::Session(line(
            "command_accepted",
            None,
            None,
            json!({"command_id": "opening", "result": {"last_seq": last}}),
        )));
        lp.app.set_size(70, 12);
        let feed = Feed::new(tx.clone(), lp.hub.credits());
        let (reader, reader_done) = spawn_reader(link, feed);
        let writer_lines = pool[..r].to_vec();
        let wire_writer = Arc::clone(&wire);
        let (writer_done_tx, writer_done) = mpsc::channel();
        let writer = std::thread::spawn(move || {
            for line in writer_lines {
                if !wire_writer.push(line) {
                    break;
                }
            }
            writer_done_tx.send(()).unwrap_or(());
        });
        let (observed_tx, observed) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        go_tx.send(()).unwrap();
        let (commands, commands_done) = serve_history(
            theirs,
            Arc::clone(&wire),
            go_rx,
            session(),
            Some((count, observed_tx)),
        );
        let plateau = Deadline::after(DEADLINE);
        for want in 1..=65usize {
            assert_eq!(
                plateau.recv_or_fail(&hand_rx, "the initial reader plateau"),
                want
            );
        }
        let (reached_tx, reached) = mpsc::channel();
        let (release_tx, release) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        std::thread::spawn(move || {
            pause::install(reached_tx, release);
            let code = lp
                .run(&rx)
                .expect("loop completes without terminal failure");
            done_tx.send((code, lp)).unwrap_or(());
        });
        Deadline::after(DEADLINE).recv_or_fail(&reached, "chunk one to wait");
        let mut keys = Vec::new();
        keys.extend_from_slice(b"\x06fixture");
        tx.send(Input::Bytes(keys)).unwrap();
        tx.send(Input::FindDue(7)).unwrap();
        drop(release_tx);
        let first = Deadline::after(DEADLINE).recv_or_fail(&observed, "history after opening");
        // The answer follows the finite replay on the same wire.
        let reads = Deadline::after(DEADLINE);
        loop {
            if reads.recv_or_fail(&hand_rx, "the first history answer") == r + 1 {
                break;
            }
        }
        tx.send(quit_leaving_work()).unwrap();
        let (code, lp) = Deadline::after(DEADLINE).recv_or_fail(&done, "the loop to quit");
        wire.close();
        let peak = lp.hub.answer_stash_peak();
        drop(lp);
        Deadline::after(DEADLINE).recv_or_fail(&writer_done, "the finite writer");
        writer.join().unwrap();
        Deadline::after(DEADLINE).recv_or_fail(&reader_done, "the reader");
        reader.join().unwrap();
        let (seen, _) =
            Deadline::after(DEADLINE).recv_or_fail(&commands_done, "the command thread");
        commands.join().unwrap();
        assert_eq!(first, r, "no history before the last opening line, W = {w}");
        assert!(peak <= K, "answer stash {peak} exceeds K = {K}, W = {w}");
        assert!(seen > 0, "pages load after the pass");
        assert_eq!(code, 0);
    }
}

#[test]
#[allow(clippy::print_stdout, reason = "the evidence run reads the peak line")]
fn attach_stash_peak_at_the_ten_mib_fixture() {
    let (pool, pool_bytes) = ten_mib_fixture();
    assert!(
        (TEN_MIB_LOW..TEN_MIB_HIGH).contains(&pool_bytes),
        "the pool holds the attach row's 10 MiB: {pool_bytes} bytes",
    );
    // The reader parses only what flow control lets it, so far fewer
    // lines than the pool are read before the stop.
    for w in [1usize, 64, 65, 66, 174] {
        // R is the most lines the writer can send and still be joined
        // before the answer: the pipeline holds 128 lines in the two
        // held chunks, the channel's 64, the reader's 1 and the wire's
        // W; one line more and the writer blocks on a full wire.
        let r = 193 + w;
        let wire = Wire::new(w);
        // Apart from the workers' `Arc`s: unwinding closes the wire
        // during the unwind, releasing every waiter.
        let _guard = CloseOnDrop(Arc::clone(&wire));
        let (hand_tx, hand_rx) = mpsc::channel();
        let link = WireLink::new(Arc::clone(&wire), hand_tx);
        let (mut lp, theirs, tx, rx) = opened();
        let feed = Feed::new(tx.clone(), lp.hub.credits());
        let (reader, reader_done) = spawn_reader(link, feed);
        // The finite writer sends exactly R pool lines, then ends. The
        // order on the wire is writer-before-answer by construction.
        let writer_lines = pool[..r].to_vec();
        let wire_writer = Arc::clone(&wire);
        let (writer_done_tx, writer_done) = mpsc::channel();
        let writer = std::thread::Builder::new()
            .name("attach-writer".to_owned())
            .spawn(move || {
                for line in writer_lines {
                    if !wire_writer.push(line) {
                        break;
                    }
                }
                writer_done_tx.send(()).unwrap_or(());
            })
            .unwrap_or_else(|err| panic!("spawn: {err}"));
        // The command thread serves history from the session's lines.
        let (go_tx, go_rx) = mpsc::channel();
        let (commands, commands_done) =
            serve_history(theirs, Arc::clone(&wire), go_rx, session(), None);
        // The loop runs on a worker with the fold held. It starts
        // only once the reader has sent its pre-loop 64: the 65
        // hand-outs force 64 takes, which need no release, so the
        // first chunk is deterministically full and releases 64.
        // The receivers above all predate their threads.
        let plateau = Deadline::after(DEADLINE);
        for want in 1..=65usize {
            match plateau.recv(&hand_rx) {
                Ok(got) => assert_eq!(got, want, "hand-outs arrive in order"),
                Err(err) => panic!("waited {DEADLINE:?} for hand-out {want}: {err}"),
            }
        }
        let (reached_tx, reached) = mpsc::channel();
        let (release_tx, release) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        std::thread::Builder::new()
            .name("attach-run".to_owned())
            .spawn(move || {
                pause::install(reached_tx, release);
                let code = lp
                    .run(&rx)
                    .expect("loop completes without terminal failure");
                done_tx.send((code, lp)).unwrap_or(());
            })
            .unwrap_or_else(|err| panic!("spawn: {err}"));
        // Hold chunk 1; drain hand-outs to the plateau of 129. One
        // deadline for the drain.
        Deadline::after(DEADLINE).recv_or_fail(&reached, "the loop to hold chunk 1");
        let held = Deadline::after(DEADLINE);
        for want in 66..=129usize {
            match held.recv(&hand_rx) {
                Ok(got) => assert_eq!(got, want, "hand-outs arrive in order"),
                Err(err) => panic!("waited {DEADLINE:?} for hand-out {want}: {err}"),
            }
        }
        // The live parsed events at the first hold: 129 handed out,
        // none folded, the fold being held before it folds chunk 1.
        let handed = 129;
        let folded = 0;
        assert!(handed - folded <= K, "the first hold stays within K = {K}");
        // A frame must load pages while the replay streams: far more
        // than enough PageUps to reach the top, clamping there, in one
        // terminal read, so one key batch draws one frame. One read can
        // carry many escape sequences, as a tty read does.
        let mut top = Vec::new();
        for _ in 0..10 {
            for input in super::to_the_top() {
                let Input::Bytes(bytes) = input else {
                    panic!("to_the_top sends bytes");
                };
                top.extend(bytes);
            }
        }
        tx.send(Input::Bytes(top))
            .unwrap_or_else(|err| panic!("send: {err}"));
        release_tx
            .send(())
            .unwrap_or_else(|err| panic!("release: {err}"));
        // Hold chunk 2, where the reader's hand-outs reach 193.
        Deadline::after(DEADLINE).recv_or_fail(&reached, "the loop to hold chunk 2");
        let refill = Deadline::after(DEADLINE);
        for want in 130..=193usize {
            match refill.recv(&hand_rx) {
                Ok(got) => assert_eq!(got, want, "hand-outs arrive in order"),
                Err(err) => panic!("waited {DEADLINE:?} for hand-out {want}: {err}"),
            }
        }
        // The live parsed events at the second hold: 193 handed out,
        // 64 folded. The second hold runs after chunk 1's fold, so
        // chunk 1's 64 lines are folded.
        let handed = 193;
        let folded = 64;
        assert!(handed - folded <= K, "the second hold stays within K = {K}");
        // Join the writer: it ends only once its R lines are all on
        // the wire or past it.
        let joined = Deadline::after(DEADLINE);
        joined.recv_or_fail(&writer_done, "the writer to end");
        writer.join().unwrap_or_else(|err| panic!("join: {err:?}"));
        // Only then is the answer appended: the go-ahead lets the
        // command thread append it behind the wire's W lines.
        go_tx.send(()).unwrap_or_else(|err| panic!("go: {err}"));
        release_tx
            .send(())
            .unwrap_or_else(|err| panic!("release: {err}"));
        // The loop folds chunk 2, ends the batch at the key, draws,
        // handles the key, and its frame waits in `answer` with the
        // channel at 64 hub lines, the reader at 1 and the wire at W.
        // The third hold is the receipt signal: it runs in the next
        // `take_batch` after the key's frame, whose `page_in` returns
        // only once `answer` has returned with the answer line.
        let resumed = Deadline::after(DEADLINE);
        match resumed.recv(&reached) {
            Ok(()) => {}
            Err(err) => panic!("waited for the loop to resume folding after the answer: {err}"),
        }
        // Quit is ordered after the answer is received by the loop, so
        // it cannot meet the stash arm in `answer`.
        tx.send(quit_leaving_work())
            .unwrap_or_else(|err| panic!("send: {err}"));
        release_tx
            .send(())
            .unwrap_or_else(|err| panic!("release: {err}"));
        drop(release_tx);
        let returned = Deadline::after(DEADLINE);
        let (code, lp) = returned.recv_or_fail(&done, "the loop to quit");
        assert_eq!(code, 0);
        let peak = lp.hub.answer_stash_peak();
        assert_eq!(peak, 65 + w, "the stash peaks at 65 + W");
        // The evidence run reads this line with `--no-capture`.
        println!("answer_stash_peak = {peak}, K = {K}, W = {w}");
        // Release every waiter, then read the evidence.
        wire.close();
        drop(lp);
        Deadline::after(DEADLINE).recv_or_fail(&reader_done, "the reader to return");
        reader.join().unwrap_or_else(|err| panic!("join: {err:?}"));
        let commands_wait = Deadline::after(DEADLINE);
        let (history_seen, first_answer) =
            commands_wait.recv_or_fail(&commands_done, "the command thread to end");
        commands
            .join()
            .unwrap_or_else(|err| panic!("join: {err:?}"));
        // The top page spans 513 lines, fetched in three `history`
        // commands, plus the one stale page the live folds mark next.
        // The later waits stash nothing more, the hub being exhausted,
        // so the peak still stands: no second wait adds stashed inputs.
        assert_eq!(
            history_seen, 4,
            "the top page's commands plus one stale refetch"
        );
        assert!(!first_answer.is_empty(), "the answer is returned");
        // Every line the writer sent was read exactly once: the R
        // replay lines and the answer. The EOF report follows.
        let reads = Deadline::after(DEADLINE);
        loop {
            match reads.recv(&hand_rx) {
                Ok(got) if got == r + 1 => break,
                Ok(_) => {}
                Err(err) => panic!("waited {DEADLINE:?} for hand-out {}: {err}", r + 1),
            }
        }
        let mut extra = 0usize;
        while hand_rx.try_recv().is_ok() {
            extra += 1;
        }
        assert!(
            r + 1 + extra <= 129 + w + 200,
            "far fewer lines than the pool are read before the stop"
        );
        drop(tx);
        drop(wire);
    }
}

/// A backend sending each flush's buffer text to the test's channel, so
/// the test orders the first frame against the hub's reads. Like
/// `loop_tests` `CountingBackend`, but recording instead of counting.
/// While armed, the flush reports and then waits for the test's release:
/// the raise reaching the socket before the release proves it was
/// written before `draw` returned.
struct RecordBackend {
    inner: ratatui::backend::TestBackend,
    events: mpsc::Sender<String>,
    block: std::sync::Arc<std::sync::atomic::AtomicBool>,
    release: mpsc::Receiver<()>,
}

impl crate::screen::SyncEmit for RecordBackend {
    fn emit(&mut self, _begin: bool) -> std::result::Result<(), Self::Error> {
        Ok(())
    }
}

impl ratatui::backend::Backend for RecordBackend {
    type Error = <ratatui::backend::TestBackend as ratatui::backend::Backend>::Error;

    fn draw<'a, I>(&mut self, content: I) -> std::result::Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
    {
        self.inner.draw(content)
    }

    fn hide_cursor(&mut self) -> std::result::Result<(), Self::Error> {
        self.inner.hide_cursor()
    }

    fn show_cursor(&mut self) -> std::result::Result<(), Self::Error> {
        self.inner.show_cursor()
    }

    fn get_cursor_position(
        &mut self,
    ) -> std::result::Result<ratatui::layout::Position, Self::Error> {
        self.inner.get_cursor_position()
    }

    fn set_cursor_position<P: Into<ratatui::layout::Position>>(
        &mut self,
        position: P,
    ) -> std::result::Result<(), Self::Error> {
        self.inner.set_cursor_position(position)
    }

    fn clear(&mut self) -> std::result::Result<(), Self::Error> {
        self.inner.clear()
    }

    fn clear_region(
        &mut self,
        clear_type: ratatui::backend::ClearType,
    ) -> std::result::Result<(), Self::Error> {
        self.inner.clear_region(clear_type)
    }

    fn size(&self) -> std::result::Result<ratatui::layout::Size, Self::Error> {
        self.inner.size()
    }

    fn window_size(&mut self) -> std::result::Result<ratatui::backend::WindowSize, Self::Error> {
        self.inner.window_size()
    }

    fn flush(&mut self) -> std::result::Result<(), Self::Error> {
        let text = crate::view::text(self.inner.buffer());
        self.events.send(format!("frame\n{text}")).unwrap_or(());
        if self.block.load(std::sync::atomic::Ordering::SeqCst) {
            self.events.send("frame-enter".to_owned()).unwrap_or(());
            fakes::Deadline::after(DEADLINE)
                .recv(&self.release)
                .unwrap_or_else(|err| panic!("the frame never released: {err}"));
        }
        self.inner.flush()
    }
}

/// The open's `full` raise is written after the first frame draws, never
/// before it (`docs/tui.md`, "History and paging": the first frame draws
/// the preview, then the terminal raises the subscription to `full`).
/// The recording backend's armed flush parks the frame's
/// worker mid-`draw`: a raise on the socket before the test's release
/// fails, and the raise after it passes. Moving the raise before `draw`
/// in a scratch copy fails this test at the parked read.
#[test]
fn the_raise_is_written_after_the_frame_draws() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut app = crate::app::App::new(std::path::PathBuf::from("/w"));
    app.set_size(60, 12);
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: std::path::PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        };
        test_value.hover = true;
        test_value.version = "0.0.1".to_owned();
        test_value.model = None;
        test_value.thinking = None;
        test_value.logo_glyph = "\u{2318}".to_owned();
        test_value.keys = crate::KeysSetup::default();
        test_value.rail_share = 15.0;
        test_value.panel_share = 21.0;
        test_value.panel_cards = Vec::new();
        test_value.open_at =
            crate::OpenAt::Session(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()), None);
        test_value
    });
    app.set_size(60, 12);
    let (events_tx, events) = mpsc::channel();
    let block = std::sync::Arc::new(AtomicBool::new(false));
    let (release_tx, release) = mpsc::channel();
    let backend = RecordBackend {
        inner: ratatui::backend::TestBackend::new(60, 12),
        events: events_tx,
        block: std::sync::Arc::clone(&block),
        release,
    };
    let screen = super::Screen::new(backend, 60, 12).unwrap_or_else(|err| panic!("screen: {err}"));
    let lp = super::super::Loop::for_test(app, screen);
    let (ours, theirs) = pair();
    theirs
        .set_read_timeout(Some(DEADLINE))
        .unwrap_or_else(|err| panic!("timeout: {err}"));
    let mut reader = std::io::BufReader::new(theirs);
    let socket_line = |reader: &mut std::io::BufReader<UnixStream>| {
        let mut text = String::new();
        match std::io::BufRead::read_line(reader, &mut text) {
            Ok(0) => panic!("the hub hung up"),
            Ok(_) => Some(text),
            Err(_) => None,
        }
    };
    // The first park: the writer is slow from the start, so the first
    // frame parks in its flush; the launch open's lines still arrive.
    block.store(true, Ordering::SeqCst);
    let (tx1, rx1) = mpsc::channel();
    let mut connect = Some((ours, hello()));
    let (first_tx, first_done) = mpsc::channel();
    std::thread::Builder::new()
        .name("first-frame".to_owned())
        .spawn(move || {
            let (ours, hello) = connect.take().unwrap_or_else(|| panic!("once"));
            let mut lp = lp;
            let out = lp.step(Input::Connected(ours, hello), &rx1);
            first_tx.send((lp, out)).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    let wait = Deadline::after(DEADLINE);
    let frame = wait.recv_or_fail(&events, "the first frame");
    assert!(frame.starts_with("frame\n"), "{frame:?}");
    assert_eq!(
        wait.recv_or_fail(&events, "the parked first flush"),
        "frame-enter"
    );
    // Feed, recent and summary go out while the writer is slow;
    // commands waits for summary acceptance, and full for the frame.
    // The three reads share one deadline.
    let (open_tx, open_rx) = mpsc::channel();
    let mut seen = Vec::new();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for _ in 0..3 {
                let line = socket_line(&mut reader).unwrap_or_else(|| panic!("an open line"));
                open_tx.send(line).unwrap_or(());
            }
        });
        let open = Deadline::after(DEADLINE);
        for _ in 0..3 {
            seen.push(open.recv_or_fail(&open_rx, "an open line"));
        }
    });
    // One release, then disarmed: the first frame finishes.
    block.store(false, Ordering::SeqCst);
    release_tx
        .send(())
        .unwrap_or_else(|err| panic!("release: {err}"));
    let (mut lp, out) =
        Deadline::after(DEADLINE).recv_or_fail(&first_done, "the first frame's step");
    assert_eq!((out).expect("event loop result succeeds"), None);
    drop(tx1);
    let lines: Vec<serde_json::Value> = seen
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let subscribes: Vec<&serde_json::Value> = lines
        .iter()
        .filter(|line| line["command"] == "subscribe")
        .collect();
    assert_eq!(subscribes.len(), 1, "{lines:?}");
    assert_eq!(subscribes[0]["args"]["level"], "summary");
    let summary = subscribes[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("a summary id"))
        .to_owned();
    // The next frame repaints whole: the resize drops `last`, so the
    // armed flush parks inside `draw` even when the screen did not change.
    lp.screen
        .resize(60, 12)
        .unwrap_or_else(|err| panic!("resize: {err}"));
    while events.try_recv().is_ok() {}
    // Acking the summary makes the raise due; the worker parks in the
    // next frame's flush, before `draw` returns.
    block.store(true, Ordering::SeqCst);
    let ack = Line::Session({
        crate::app::testkit::envelope_with_metadata(
            contract::events::EventKind::CommandAccepted,
            contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()),
            0,
            None,
            None,
            None,
            [("command_id".to_owned(), serde_json::Value::String(summary))]
                .into_iter()
                .collect(),
        )
    });
    let (tx, rx) = mpsc::channel();
    let (raised_tx, raised) = mpsc::channel();
    std::thread::Builder::new()
        .name("raise-frame".to_owned())
        .spawn(move || raised_tx.send(lp.step(Input::Hub(ack), &rx)).unwrap_or(()))
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    // The tail read's `history` goes out before `draw`: answer it with
    // no lines, as an empty log would, so the frame installs its
    // preview and parks. No reader thread bridges the socket here, so
    // the answer goes straight onto the worker's channel.
    let commands = socket_line(&mut reader).unwrap_or_else(|| panic!("commands after acceptance"));
    let commands: serde_json::Value = serde_json::from_str(&commands).unwrap_or_default();
    assert_eq!(commands["command"], "commands");
    let read = socket_line(&mut reader).unwrap_or_else(|| panic!("the tail read"));
    let read: serde_json::Value = serde_json::from_str(&read).unwrap_or_default();
    assert_eq!(read["command"], "history");
    let history = read["id"]
        .as_str()
        .unwrap_or_else(|| panic!("a history id"))
        .to_owned();
    let mut answer = serde_json::to_value(super::line("command_accepted", None, None, json!({})))
        .unwrap_or_default();
    answer["payload"] = json!({"command_id": history, "result": {"lines": []}});
    let answer: contract::Envelope =
        serde_json::from_value(answer).unwrap_or_else(|err| panic!("an answer: {err}"));
    tx.send(Input::Hub(Line::Session(answer)))
        .unwrap_or_else(|err| panic!("answer: {err}"));
    let parked = Deadline::after(DEADLINE);
    let flushed = parked.recv_or_fail(&events, "the parked frame");
    assert!(flushed.starts_with("frame\n"), "{flushed:?}");
    assert_eq!(
        parked.recv_or_fail(&events, "the parked flush"),
        "frame-enter"
    );
    // The raise is not on the socket yet: it goes out after `draw`
    // returns, which waits on the release below. A raise here fails.
    // The parked flush already proves no raise was written yet, so the
    // absence check takes no wait: the socket reads non-blocking.
    reader
        .get_mut()
        .set_nonblocking(true)
        .unwrap_or_else(|err| panic!("non-blocking: {err}"));
    assert!(
        socket_line(&mut reader).is_none(),
        "the raise was written before `draw` returned"
    );
    reader
        .get_mut()
        .set_nonblocking(false)
        .unwrap_or_else(|err| panic!("blocking: {err}"));
    // `frame-enter` above holds the worker in flush, so its loop and
    // peer cannot drop until release below. Arm the read timeout first:
    // macOS refuses this setup after the peer closes with `EINVAL` (#3436).
    reader
        .get_mut()
        .set_read_timeout(Some(DEADLINE))
        .unwrap_or_else(|err| panic!("timeout: {err}"));
    // One release, then disarmed: later flushes in this step run
    // through, so the frame always finishes after exactly one park.
    block.store(false, Ordering::SeqCst);
    release_tx
        .send(())
        .unwrap_or_else(|err| panic!("release: {err}"));
    let raise = socket_line(&mut reader).unwrap_or_else(|| panic!("the raise"));
    let raise: serde_json::Value = serde_json::from_str(&raise).unwrap_or_default();
    assert_eq!(raise["command"], "subscribe");
    assert_eq!(raise["args"], json!({"level": "full"}));
    assert_eq!(
        (Deadline::after(DEADLINE).recv_or_fail(&raised, "the raise frame's step"))
            .expect("event loop result succeeds"),
        None
    );
}

// The open's tail read: the scripted hub, the loop it drives, and the
// cases below (`docs/tui.md`, "History and paging"). The hub answers
// feed, recent, the summary subscribe and the session's commands at
// once, the tail's history windows from the log, and the `full` raise
// per the script; every command it reads is recorded in order.

/// What the scripted hub answers to the `full` raise.
enum Full {
    /// Accepts with the log's last seq, streams the log, serves the
    /// replay's `commands` requests, then hangs up.
    Replay,
    /// Accepts with no result: no pass opens.
    Accepted,
    /// Reads the raise and hangs up without answering.
    Hung,
    /// Accepts with no result, then serves a replay the test feeds
    /// itself: every post-raise `commands` is read but not answered, so
    /// the pass the test choreographs gains no input, and the hub hangs
    /// up when the loop does.
    ManualReplay,
}

/// What the scripted hub answers to a `history` read.
enum History {
    /// The doors' window: the last 256 lines at or below `to_seq`.
    Windows,
    /// The chain's pools: the own log, then the ancestor log when the
    /// args name a session, each read through the doors' window.
    Chain { ancestor: Vec<contract::Envelope> },
    /// Rejects with the message.
    Reject(&'static str),
    /// Answers no lines.
    Empty,
    /// Drops the stream without answering.
    Drop,
    /// Answers the first read's window, rejects the rest with the message.
    FailSecond(&'static str),
    /// Serves the first window, then delivers a target-session
    /// `stream_reopened` during the second wait and keeps serving: the
    /// reopened answer abandons the read, and what follows it is late.
    ReopenSecond,
    /// Serves the pre-frame windows, rejects the first count-phase read
    /// with the message.
    FailCount(&'static str),
}

/// The loop an open's tail read drives: the recording backend's frames,
/// the hub's answers, and the channels the test steps and drains. The
/// loop is stepped through the summary ack, so the frame ran the read,
/// installed the preview and sent the raise.
struct TailOpen {
    lp: super::super::Loop<RecordBackend>,
    events: mpsc::Receiver<String>,
    seen: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    tx: mpsc::Sender<Input>,
    rx: mpsc::Receiver<Input>,
    hub_done: mpsc::Receiver<()>,
    /// Releases the hub's gated redundant accept in manual-replay mode:
    /// the test sends once it has held the loop where it wants the ack
    /// to land. A test that never sends keeps the ack parked, so its
    /// pass stays single-sourced; dropping the sender parks it too.
    manual_ack_release: mpsc::Sender<()>,
    /// Fires after the gated accept is delivered (or skipped), so the
    /// test's next send orders behind it on the channel.
    manual_ack_done: mpsc::Receiver<()>,
}

/// The doors' history window over `log`: the last 256 lines at or below
/// the args' `to_seq`, oldest first.
fn doors_window(log: &[contract::Envelope], args: &serde_json::Value) -> Vec<contract::Envelope> {
    let end = args
        .get("to_seq")
        .and_then(|to| to.as_u64())
        .unwrap_or(u64::MAX);
    let mut out: Vec<contract::Envelope> = log
        .iter()
        .filter(|line| line.seq.is_some_and(|seq| seq.0 <= end))
        .cloned()
        .collect();
    out.drain(..out.len().saturating_sub(256));
    out
}

/// One open through the scripted hub: feed, recent, the summary ack,
/// the tail's history windows from `log` with `extra` hub lines before
/// each answer, then the scripted `full` answer. Stepped through the
/// summary ack, so the frame ran the read and sent the raise.
fn tail_open(
    log: Vec<contract::Envelope>,
    full: Full,
    history: History,
    extra: Vec<serde_json::Value>,
) -> TailOpen {
    tail_open_prepared(log, full, history, extra, |_| {}, |_| {})
}

fn tail_open_prepared(
    log: Vec<contract::Envelope>,
    full: Full,
    history: History,
    extra: Vec<serde_json::Value>,
    prepare: impl FnOnce(&mut crate::app::App),
    after_connected: impl FnOnce(&mut crate::app::App),
) -> TailOpen {
    use std::sync::Mutex;
    let mut app = crate::app::App::new(std::path::PathBuf::from("/w"));
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: std::path::PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        };
        test_value.hover = false;
        test_value.version = "0.0.1".to_owned();
        test_value.model = None;
        test_value.thinking = None;
        test_value.logo_glyph = "⌇".to_owned();
        test_value.keys = crate::KeysSetup::default();
        test_value.rail_share = 15.0;
        test_value.panel_share = 21.0;
        test_value.panel_cards = Vec::new();
        test_value.open_at =
            crate::OpenAt::Session(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()), None);
        test_value
    });
    app.set_size(60, 12);
    prepare(&mut app);
    let (width, height) = app.screen_size();
    let (events_tx, events) = mpsc::channel();
    let backend = RecordBackend {
        inner: ratatui::backend::TestBackend::new(width, height),
        events: events_tx,
        block: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        release: mpsc::channel().1,
    };
    let screen =
        super::Screen::new(backend, width, height).unwrap_or_else(|err| panic!("screen: {err}"));
    let mut lp = super::super::Loop::for_test(app, screen);
    lp.hover = false;
    let (ours, hub_end) = pair();
    let (tx, rx) = mpsc::channel();
    let read_end = ours
        .try_clone()
        .unwrap_or_else(|err| panic!("clone: {err}"));
    let read_tx = tx.clone();
    let feed = Feed::new(read_tx, lp.hub.credits());
    let (reader_done_tx, reader_done) = mpsc::channel();
    std::thread::Builder::new()
        .name("tail-read".to_owned())
        .spawn(move || {
            read_lines(read_end, &feed);
            reader_done_tx.send(()).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let want_full = matches!(
        full,
        Full::Replay | Full::Accepted | Full::Hung | Full::ManualReplay
    );
    let want_drop = matches!(history, History::Drop);
    let (hub_done_tx, hub_done) = mpsc::channel();
    let (full_tx, full_seen) = mpsc::channel();
    // The gated redundant accept's release and done ends: the hub thread
    // owns the wait, the open owns the test's ends.
    let (manual_ack_release, ack_release) = mpsc::channel();
    let (ack_done, manual_ack_done) = mpsc::channel();
    let replay = matches!(full, Full::Replay);
    let manual = matches!(full, Full::ManualReplay);
    // Every replayed turn start sends `commands` again: the streamed
    // replay's turn starts, which the hub serves before hanging up.
    let replay_turns = log
        .iter()
        .filter(|envelope| envelope.kind == EventKind::TurnStarted)
        .count();
    // One manual replay per open takes the gated accept's wait ends.
    let mut ack_gate = Some((ack_release, ack_done));
    std::thread::Builder::new()
        .name("tail-hub".to_owned())
        .spawn(move || {
            let mut reader = std::io::BufReader::new(hub_end);
            let mut text = String::new();
            let mut writer = reader
                .get_mut()
                .try_clone()
                .unwrap_or_else(|err| panic!("clone: {err}"));
            let mut write = move |value: serde_json::Value| {
                use std::io::Write;
                let mut bytes = serde_json::to_string(&value).unwrap_or_default();
                bytes.push('\n');
                writer
                    .write_all(bytes.as_bytes())
                    .unwrap_or_else(|err| panic!("hub write: {err}"));
            };
            let hub_ack = |id: &serde_json::Value, result: serde_json::Value| {
                json!({"kind": "command_accepted", "ts": 0,
                    "schema_version": contract::SCHEMA_VERSION,
                    "payload": {"command_id": id, "result": result}})
            };
            let session_ack = |id: &serde_json::Value, result: serde_json::Value| {
                let envelope = super::line("command_accepted", None, None, json!({}));
                let mut value = serde_json::to_value(&envelope).unwrap_or_default();
                value["payload"] = json!({"command_id": id, "result": result});
                value
            };
            let session_rejected = |id: &serde_json::Value, message: &str| {
                let envelope = super::line("command_rejected", None, None, json!({}));
                let mut value = serde_json::to_value(&envelope).unwrap_or_default();
                value["payload"] = json!({"command_id": id, "message": message});
                value
            };
            let mut reads = 0usize;
            let mut replaying = false;
            let mut replay_commands = 0usize;
            while std::io::BufRead::read_line(&mut reader, &mut text).is_ok_and(|read| read > 0) {
                let command: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
                text.clear();
                if let Ok(mut held) = record.lock() {
                    held.push(command.clone());
                }
                let id = command["id"].clone();
                match command["command"].as_str() {
                    Some("feed") => write(hub_ack(&id, json!({}))),
                    Some("recent") => write(hub_ack(&id, json!({"sessions": []}))),
                    Some("commands") => {
                        if replaying && manual {
                            // The test feeds the replay itself: the request
                            // is recorded above, and no answer goes out, so
                            // the choreographed pass gains no input.
                        } else {
                            write(session_ack(&id, json!({"commands": []})));
                            if replaying {
                                replay_commands += 1;
                                if replay_commands >= replay_turns {
                                    break;
                                }
                            }
                        }
                    }
                    Some("subscribe") if command["args"]["level"] == "full" => {
                        full_tx.send(()).unwrap_or(());
                        match full {
                            Full::Replay => {
                                let last = log
                                    .iter()
                                    .filter_map(|envelope| envelope.seq.map(|seq| seq.0))
                                    .max()
                                    .unwrap_or(0);
                                write(session_ack(&id, json!({"last_seq": last})));
                                for envelope in &log {
                                    write(serde_json::to_value(envelope).unwrap_or_default());
                                }
                                // The streamed replay's turn starts send
                                // `commands` again: serve those, then hang
                                // up, so no send lands on a dead hub.
                                replaying = true;
                            }
                            Full::Accepted => {
                                write(session_ack(&id, json!({})));
                            }
                            Full::Hung => {}
                            Full::ManualReplay => {
                                // The hub's own accept is redundant beside
                                // the accept the test feeds itself: wait out
                                // the test's release, then signal done while
                                // sending nothing, so the choreographed pass
                                // stays single-sourced. The wait runs off the
                                // read loop, which keeps draining the loop's
                                // `commands` writes.
                                let (release, done) = ack_gate
                                    .take()
                                    .unwrap_or_else(|| panic!("one manual replay per open"));
                                std::thread::Builder::new()
                                    .name("manual-ack".to_owned())
                                    .spawn(move || {
                                        release.recv().unwrap_or(());
                                        done.send(()).unwrap_or(());
                                    })
                                    .unwrap_or_else(|err| panic!("spawn: {err}"));
                                // The test feeds the replay itself: read
                                // its `commands`, answer none, and hang up
                                // when the loop does.
                                replaying = true;
                            }
                        }
                        if !replaying {
                            break;
                        }
                    }
                    Some("subscribe") => write(session_ack(&id, json!({}))),
                    Some("history") => {
                        for line in &extra {
                            write(line.clone());
                        }
                        if replaying && manual {
                            // The test feeds the replay itself: an empty
                            // window keeps the choreographed pass
                            // single-sourced.
                            write(session_ack(&id, json!({"lines": []})));
                            continue;
                        }
                        reads += 1;
                        match &history {
                            History::Windows => write(session_ack(
                                &id,
                                json!({"lines": doors_window(&log, &command["args"])}),
                            )),
                            History::Chain { ancestor } => {
                                let pool = if command["args"].get("session_id").is_some() {
                                    ancestor
                                } else {
                                    &log
                                };
                                write(session_ack(
                                    &id,
                                    json!({"lines": doors_window(pool, &command["args"])}),
                                ))
                            }
                            History::Reject(message) => write(session_rejected(&id, message)),
                            History::Empty => write(session_ack(&id, json!({"lines": []}))),
                            History::Drop => break,
                            History::FailSecond(message) if reads > 1 => {
                                write(session_rejected(&id, message));
                            }
                            History::FailSecond(_) => write(session_ack(
                                &id,
                                json!({"lines": doors_window(&log, &command["args"])}),
                            )),
                            History::ReopenSecond if reads == 1 => write(session_ack(
                                &id,
                                json!({"lines": doors_window(&log, &command["args"])}),
                            )),
                            History::ReopenSecond => {
                                // The reopening lands mid-read: the tail
                                // abandons without a notice, and the
                                // window served after it is late.
                                write(json!({"kind": "stream_reopened", "ts": 0,
                                    "schema_version": contract::SCHEMA_VERSION,
                                    "payload": {"session_id": "s_aaaaaaaaaaaaaaaa"}}));
                                write(session_ack(
                                    &id,
                                    json!({"lines": doors_window(&log, &command["args"])}),
                                ));
                            }
                            History::FailCount(message) if reads > 2 => {
                                write(session_rejected(&id, message));
                            }
                            History::FailCount(_) => write(session_ack(
                                &id,
                                json!({"lines": doors_window(&log, &command["args"])}),
                            )),
                        }
                    }
                    _ => write(hub_ack(&id, json!({}))),
                }
            }
            hub_done_tx.send(()).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    assert_eq!(
        (lp.step(Input::Connected(ours, hello()), &rx)).expect("event loop result succeeds"),
        None
    );
    // The launch clear ran with `Connected`: a seed landing now
    // survives to the ended install, while `prepare` ran before it.
    after_connected(&mut lp.app);
    // The hub answers feed and recent: neither frame reads yet.
    let answers = Deadline::after(DEADLINE);
    for what in ["the feed answer", "the recent answer"] {
        let input = answers.recv_or_fail(&rx, what);
        assert_eq!(
            (lp.step(input, &rx)).expect("event loop result succeeds"),
            None
        );
    }
    // Summary acceptance releases commands and starts the tail read.
    // Its commands reply can be stashed while the read awaits history.
    let summary = Deadline::after(DEADLINE).recv_or_fail(&rx, "the summary subscribe answer");
    assert_eq!(
        (lp.step(summary, &rx)).expect("event loop result succeeds"),
        None
    );
    let commands = lp
        .hub
        .pop_stashed()
        .unwrap_or_else(|| panic!("the stashed commands reply"));
    assert!(matches!(&commands, Input::Hub(Line::Session(envelope))
        if envelope.payload.get("result").is_some_and(|result| result.get("commands").is_some())));
    assert_eq!(
        (lp.step(commands, &rx)).expect("event loop result succeeds"),
        None
    );
    // The step on `commands` sent the raise: what the hub does with it,
    // and then what the reader sees, are new waits, each with its own bound.
    if want_full && !want_drop {
        Deadline::after(DEADLINE).recv_or_fail(&full_seen, "the hub to read the raise");
    }
    if want_drop {
        Deadline::after(DEADLINE).recv_or_fail(&hub_done, "the hub to drop the stream");
        Deadline::after(DEADLINE).recv_or_fail(&reader_done, "the reader to reach EOF");
    } else if !replay && !manual {
        Deadline::after(DEADLINE).recv_or_fail(&hub_done, "the hub to hang up");
        Deadline::after(DEADLINE).recv_or_fail(&reader_done, "the reader to reach EOF");
    }
    TailOpen {
        lp,
        events,
        seen,
        tx,
        rx,
        hub_done,
        manual_ack_release,
        manual_ack_done,
    }
}

/// The hub's commands in order, as (command, level or empty) pairs.
fn seen_commands(open: &TailOpen) -> Vec<(String, String)> {
    open.seen
        .lock()
        .map(|held| {
            held.iter()
                .map(|command| {
                    (
                        command["command"].as_str().unwrap_or_default().to_owned(),
                        command["args"]["level"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The recording backend's frame texts, oldest first.
fn frames(open: &TailOpen) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(event) = open.events.try_recv() {
        if let Some(text) = event.strip_prefix("frame\n") {
            out.push(text.to_owned());
        }
    }
    out
}

/// The first frame draws the last page of the tail before the `full`
/// raise: the preview's last reply shows, and the raise goes out after
/// the frame's history read.
#[test]
fn startup_loader_completes_before_the_first_draw_observes_its_result() {
    struct TracedLoad(mpsc::Sender<&'static str>);
    impl crate::ext::Load for TracedLoad {
        fn load(&self) -> (std::rc::Rc<dyn crate::ext::Renderer>, Vec<(String, String)>) {
            let loaded: (std::rc::Rc<dyn crate::ext::Renderer>, Vec<(String, String)>) = (
                std::rc::Rc::new(crate::ext::tests::SessionRenderer::new("first-renderer")),
                vec![("extension_failed".into(), "FIRST-LOAD-RESULT".into())],
            );
            self.0.send("load completed").unwrap();
            loaded
        }
    }
    let pair = crate::event_loop::tests::open();
    let watched = crate::pty_watch::watch(&pair.main, vec![b"\x1b]2;fiber\x07"]);
    let (trace_tx, trace) = mpsc::channel();
    let observer = trace_tx.clone();
    let (done, finished) = mpsc::channel();
    let mut launch = crate::event_loop::tests::launch();
    launch.hover = false;
    launch.version = String::new();
    launch.model = None;
    launch.logo_glyph = String::new();
    launch.rail_share = 0.0;
    launch.panel_share = 0.0;
    launch.extensions = Some(Arc::new(TracedLoad(trace_tx)));
    std::thread::spawn(move || {
        let result = crate::event_loop::run_with(
            pair.slave,
            launch,
            Box::new(|| Err(std::io::Error::other("unused"))),
            Box::new(|_| {}),
            fakes::clock::FakeClock::new(),
            |tty, tx| {
                crate::event_loop::Reader::spawn_with(
                    tty,
                    tx,
                    |_| Err(std::io::Error::other("stop after first frame")),
                    std::io::pipe,
                    |builder, body| builder.spawn(body),
                )
            },
            |builder, body| builder.spawn(body),
            crate::timing::info_diag(),
            None,
        );
        done.send(result).unwrap();
    });
    let wait = Deadline::after(DEADLINE);
    let bytes = wait.recv_or_fail(&watched, "the first frame title");
    assert!(
        String::from_utf8_lossy(&bytes).contains("FIRST-LOAD-RESULT"),
        "first draw must observe the loader result"
    );
    observer.send("first draw").unwrap();
    // `docs/tui.md`, "How a TUI extension runs": the first frame waits for the loader, so load
    // completion precedes the first draw observation in this trace.
    assert_eq!(
        wait.recv_or_fail(&trace, "load completion"),
        "load completed"
    );
    let observed = Deadline::after(DEADLINE);
    assert_eq!(
        observed.recv_or_fail(&trace, "first draw observation"),
        "first draw"
    );
    assert!(
        observed
            .recv_or_fail(&finished, "terminal cleanup")
            .is_err()
    );
}

#[test]
fn tail_speculation_failure_survives_replay_and_reaches_actual_app_drain_once() {
    let mut log = super::compaction_log(3, "tail reply");
    let at = log
        .iter()
        .position(|line| line.kind == EventKind::AssistantMessageCompleted)
        .unwrap();
    let mut tool = log[at].clone();
    tool.kind = EventKind::ToolCallRequested;
    tool.action_id = Some(contract::ActionId("a_tail_tool".into()));
    tool.payload = json!({"name":"shell","arguments":{"command":"echo tail"}})
        .as_object()
        .unwrap()
        .clone();
    log.insert(at, tool);
    for (at, line) in log.iter_mut().enumerate() {
        line.seq = Some(contract::Seq(at as u64));
    }
    let mut fake = crate::ext::tests::SessionRenderer::new("tail-failure");
    fake.failure = Some(crate::ext::FailureKind::HookFailed);
    let fake = std::rc::Rc::new(fake);
    let renderer = fake.clone();
    let mut open = tail_open_prepared(
        log,
        Full::Replay,
        History::Windows,
        Vec::new(),
        move |app| {
            app.install_renderer(renderer);
            app.on_key(
                crate::keys::Key::CtrlO,
                contract::clock::Clock::now(&*fakes::clock::FakeClock::new()),
            );
        },
        |_| {},
    );
    assert!(
        !fake.calls.borrow().is_empty(),
        "tail counted a rendered tool row"
    );
    open.lp.app.drawn(&[]);
    let notices = open.lp.app.notices();
    // `docs/tui.md`, "When an extension fails": the failure keeps one hook_failed per extension and slot.
    assert_eq!(notices.iter().filter(|line|matches!(line,crate::app::NoticeLine::Notice{code,text,..} if *code == ErrorCode::HookFailed&&text.contains("session-test"))).count(),1);
    assert!(!open.lp.app.drawn(&[]), "a replay cannot report it twice");
}

#[test]
fn tail_speculation_notice_survives_replay_and_reaches_durable_drain_once() {
    // Two contenders claim every ledger row: selection stays inert and
    // queues one conflict notice through the shared sink, without halves.
    #[derive(Debug)]
    struct ConflictPair {
        pending: std::cell::RefCell<Vec<(String, String)>>,
        reported: std::cell::Cell<bool>,
    }
    impl crate::ext::Renderer for ConflictPair {
        fn name(&self) -> &str {
            "tail-a"
        }
        fn fills(&self, slot: &str) -> bool {
            slot.starts_with("ledger_row")
        }
        fn fills_for(
            &self,
            _ctx: &crate::ext::SessionCtx,
            slot: &str,
        ) -> crate::ext::SlotSelection {
            if !self.fills(slot) {
                return crate::ext::SlotSelection::Absent;
            }
            if !self.reported.replace(true) {
                self.pending.borrow_mut().push((
                    "command_conflict".into(),
                    format!("extensions tail-a, tail-b replace {slot}; the built-in stays"),
                ));
            }
            crate::ext::SlotSelection::Suppressed
        }
        fn take_pending(&self) -> Vec<(String, String)> {
            std::mem::take(&mut *self.pending.borrow_mut())
        }
        fn render(
            &self,
            _ctx: &crate::ext::SessionCtx,
            _slot: &str,
            _input: &crate::ext::Input<'_>,
            _width: u16,
            _builtin: &dyn Fn(&crate::ext::Input<'_>, u16) -> Vec<Vec<crate::ext::RawSpan>>,
        ) -> crate::ext::Decision {
            crate::ext::Decision::Draw {
                extension: "tail-a".into(),
                lines: Vec::new(),
            }
        }
    }
    let mut log = super::compaction_log(3, "tail reply");
    let at = log
        .iter()
        .position(|line| line.kind == EventKind::AssistantMessageCompleted)
        .unwrap();
    let mut tool = log[at].clone();
    tool.kind = EventKind::ToolCallRequested;
    tool.action_id = Some(contract::ActionId("a_tail_tool".into()));
    tool.payload = json!({"name":"shell","arguments":{"command":"echo tail"}})
        .as_object()
        .unwrap()
        .clone();
    log.insert(at, tool);
    for (at, line) in log.iter_mut().enumerate() {
        line.seq = Some(contract::Seq(at as u64));
    }
    let renderer = std::rc::Rc::new(ConflictPair {
        pending: std::cell::RefCell::new(Vec::new()),
        reported: std::cell::Cell::new(false),
    });
    let mut open = tail_open_prepared(
        log,
        Full::Replay,
        History::Windows,
        Vec::new(),
        move |app| {
            app.install_renderer(renderer);
            app.on_key(
                crate::keys::Key::CtrlO,
                contract::clock::Clock::now(&*fakes::clock::FakeClock::new()),
            );
        },
        |_| {},
    );
    open.lp.app.drawn(&[]);
    let notices = open.lp.app.notices();
    // `docs/tui.md`, "When two extensions want one slot": one command_conflict per slot and set of contenders.
    assert_eq!(notices.iter().filter(|line|matches!(line,crate::app::NoticeLine::Notice{code,text,..} if *code == ErrorCode::CommandConflict&&text.contains("tail-a, tail-b"))).count(),1);
    assert!(
        !open.lp.app.drawn(&[]),
        "a replay cannot report the notice twice"
    );
}

#[test]
fn the_first_frame_draws_the_last_page_before_the_full_subscribe() {
    let log = super::compaction_log(3, "the last reply holds quokkas");
    let open = tail_open(log, Full::Hung, History::Windows, Vec::new());
    assert_eq!(
        seen_commands(&open),
        [
            ("feed".to_owned(), String::new()),
            ("recent".to_owned(), String::new()),
            ("subscribe".to_owned(), "summary".to_owned()),
            ("commands".to_owned(), String::new()),
            ("history".to_owned(), String::new()),
            ("subscribe".to_owned(), "full".to_owned()),
        ]
    );
    let drawn = frames(&open);
    let frame = drawn.last().unwrap_or_else(|| panic!("a frame"));
    assert!(frame.contains("quokkas"), "{frame}");
}

/// Older reads ask `to_seq` just below the earliest held line: a
/// 304-line session reads the last 256, then the window below line 48.
#[test]
fn older_reads_use_to_seq_just_below_the_earliest_held_line() {
    let log = usage_log();
    assert!(log.len() > 256, "two windows");
    let open = tail_open(log.clone(), Full::Accepted, History::Windows, Vec::new());
    let histories: Vec<serde_json::Value> = open
        .seen
        .lock()
        .map(|held| {
            held.iter()
                .filter(|command| command["command"] == "history")
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(histories.len(), 2, "{histories:?}");
    assert_eq!(histories[0]["args"], json!({}));
    let earliest = log.len() as u64 - 256;
    assert_eq!(histories[1]["args"], json!({"to_seq": earliest - 1}));
}

/// A rejected history read shows the notice and still raises: the tail
/// ends as failed with the answer's message, and the raise goes out.
#[test]
fn a_history_rejection_shows_the_notice_and_still_raises() {
    let log = super::compaction_log(3, "the last reply");
    let open = tail_open(log, Full::Accepted, History::Reject("boom"), Vec::new());
    assert_eq!(open.lp.app.notice(), Some("Could not load history: boom"));
    assert_eq!(
        open.lp.app.pages().index().total(),
        0,
        // docs/tui.md ("History and paging"): a rejected tail read installs nothing.
        "the fresh screen stays empty"
    );
    let levels: Vec<String> = seen_commands(&open)
        .into_iter()
        .filter(|(command, _)| command == "subscribe")
        .map(|(_, level)| level)
        .collect();
    assert_eq!(levels, ["summary".to_owned(), "full".to_owned()]);
    let drawn = frames(&open);
    let frame = drawn.last().unwrap_or_else(|| panic!("a frame"));
    // docs/testing.md ("What a change ships with"): a bug seen on screen gets a screen test.
    // docs/testing/screens.md ("Screens"): the in-memory screen is the surface.
    assert!(!frame.contains("the last reply"), "{frame}");
}

/// A reopening during the read abandons it and still raises: the live
/// `stream_reopened` ends the tail without a notice, the pass stays
/// open, and the raise goes out.
#[test]
fn a_reopening_during_the_read_abandons_it_and_still_raises() {
    let log = super::compaction_log(3, "the last reply");
    let reopened = json!({"kind": "stream_reopened", "ts": 0,
        "schema_version": contract::SCHEMA_VERSION,
        "payload": {"session_id": "s_aaaaaaaaaaaaaaaa"}});
    let open = tail_open(log, Full::Accepted, History::Windows, vec![reopened]);
    assert!(open.lp.app.pass_open(), "the reopening holds the pass");
    assert_eq!(open.lp.app.notice(), None);
    assert_eq!(
        open.lp.app.pages().index().total(),
        0,
        // docs/tui.md ("History and paging"): an abandoned tail read installs nothing.
        "the fresh screen stays empty"
    );
    let levels: Vec<String> = seen_commands(&open)
        .into_iter()
        .filter(|(command, _)| command == "subscribe")
        .map(|(_, level)| level)
        .collect();
    assert_eq!(levels, ["summary".to_owned(), "full".to_owned()]);
    let drawn = frames(&open);
    let frame = drawn.last().unwrap_or_else(|| panic!("a frame"));
    // docs/testing.md ("What a change ships with"): a bug seen on screen gets a screen test.
    // docs/testing/screens.md ("Screens"): the in-memory screen is the surface.
    assert!(!frame.contains("the last reply"), "{frame}");
}

/// The seeded transcript an ended install must keep: one driver turn
/// with a text no log below uses, plus its page total folded fresh.
fn seeded_screen() -> (Vec<contract::Envelope>, usize) {
    let seed = super::compaction_log(1, "the seeded reply holds quails");
    let mut pages = crate::window::Pages::new(60);
    for envelope in &seed {
        pages.apply(envelope);
    }
    let total = pages.index().total();
    assert!(total > 0, "the seed draws");
    (seed, total)
}

/// A rejected second window installs nothing: the tail ends as failed
/// with the answer's message, the kept screen stays, and the raise
/// still goes out over it.
#[test]
fn a_rejected_second_window_installs_nothing() {
    let log = usage_log();
    assert!(log.len() > 256, "two windows");
    let (seed, total) = seeded_screen();
    let open = tail_open_prepared(
        log,
        Full::Accepted,
        History::FailSecond("boom"),
        Vec::new(),
        |_| {},
        |app| crate::app::testkit::seed_after_launch(app, &seed),
    );
    assert_eq!(open.lp.app.notice(), Some("Could not load history: boom"));
    assert_eq!(
        open.lp.app.pages().index().total(),
        total,
        // docs/tui.md ("History and paging"): a rejected tail read installs nothing.
        "the kept screen stays"
    );
    let rows: Vec<String> = open
        .lp
        .app
        .lines()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(
        rows.iter().any(|row| row.contains("quails")),
        "the seed stays: {rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("second")),
        "no partial-prefix row shows: {rows:?}"
    );
    assert!(
        seen_commands(&open)
            .iter()
            .any(|(command, level)| command == "subscribe" && level == "full"),
        // docs/tui.md ("History and paging"): the raise still goes out.
        "the raise"
    );
    let drawn = frames(&open);
    let frame = drawn.last().unwrap_or_else(|| panic!("a frame"));
    // docs/testing.md ("What a change ships with"): a bug seen on screen gets a screen test.
    // docs/testing/screens.md ("Screens"): the in-memory screen is the surface.
    assert!(frame.contains("quails"), "{frame}");
    assert!(!frame.contains("second"), "{frame}");
}

/// A reopened second window abandons without installing: the live
/// `stream_reopened` ends the tail with no notice, the kept screen
/// stays, the pass stays open, and the raise still goes out.
#[test]
fn a_reopened_second_window_abandons_without_installing() {
    let log = usage_log();
    assert!(log.len() > 256, "two windows");
    let (seed, total) = seeded_screen();
    let open = tail_open_prepared(
        log,
        Full::Accepted,
        History::ReopenSecond,
        Vec::new(),
        |_| {},
        |app| crate::app::testkit::seed_after_launch(app, &seed),
    );
    assert!(open.lp.app.pass_open(), "the reopening holds the pass");
    assert_eq!(open.lp.app.notice(), None);
    assert_eq!(
        open.lp.app.pages().index().total(),
        total,
        // docs/tui.md ("History and paging"): an abandoned tail read installs nothing.
        "the kept screen stays"
    );
    let rows: Vec<String> = open
        .lp
        .app
        .lines()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(
        rows.iter().any(|row| row.contains("quails")),
        "the seed stays: {rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("second")),
        "no partial-prefix row shows: {rows:?}"
    );
    assert!(
        seen_commands(&open)
            .iter()
            .any(|(command, level)| command == "subscribe" && level == "full"),
        // docs/tui.md ("History and paging"): the raise still goes out.
        "the raise"
    );
    let drawn = frames(&open);
    let frame = drawn.last().unwrap_or_else(|| panic!("a frame"));
    // docs/testing.md ("What a change ships with"): a bug seen on screen gets a screen test.
    // docs/testing/screens.md ("Screens"): the in-memory screen is the surface.
    assert!(frame.contains("quails"), "{frame}");
    assert!(!frame.contains("second"), "{frame}");
}

/// A rejected count folds nothing: the tail installs its preview, the
/// count's rejection drops without folding, the preview stays, and the
/// raise still goes out with the notice.
#[test]
fn a_rejected_count_folds_nothing() {
    const ROOT: &str = "s_arrrrrrrrrrrrrr";
    const CHILD: &str = "s_aaaaaaaaaaaaaaaa";
    let mut root_seq = 1u64;
    let mut ancestor = vec![started(ROOT, None)];
    ancestor.extend(segment_turns(ROOT, "root reply", 100, 2, &mut root_seq));
    let point = root_seq - 1;
    // The own run fills the display in one window: the install's
    // preview holds the whole window, and the base count fold carries
    // its first turn start above, so the red total moves by its rows.
    let mut child = vec![started(CHILD, Some((ROOT, point)))];
    // `started` holds seq zero, so the next line takes one.
    let mut child_seq = 1u64;
    for turn in 0..4 {
        let message = format!("a_m{turn}");
        let prompt = if turn == 0 {
            "the count prompt holds thrashers"
        } else {
            "prompt"
        };
        push_line(
            &mut child,
            &mut child_seq,
            "turn_started",
            None,
            json!({"input": [{"type": "message", "source": "driver",
                "content": [{"type": "text", "text": prompt}]}]}),
        );
        push_line(&mut child, &mut child_seq, "step_started", None, json!({}));
        push_line(
            &mut child,
            &mut child_seq,
            "assistant_message_started",
            Some(&message),
            json!({}),
        );
        push_line(
            &mut child,
            &mut child_seq,
            "text_completed",
            Some(&message),
            json!({"text": "the count preview holds quokkas"}),
        );
        push_line(
            &mut child,
            &mut child_seq,
            "assistant_message_completed",
            Some(&message),
            json!({"outcome": "completed"}),
        );
        push_line(
            &mut child,
            &mut child_seq,
            "turn_completed",
            None,
            json!({"outcome": "completed"}),
        );
    }
    while child.len() < 257 {
        push_line(
            &mut child,
            &mut child_seq,
            "usage_recorded",
            Some("a_m0"),
            usage_payload(),
        );
    }
    assert_eq!(child.len(), 257, "one window with the trailer first");
    let open = tail_open_prepared(
        child.clone(),
        Full::Accepted,
        History::FailCount("boom"),
        Vec::new(),
        |_| {},
        |_| {},
    );
    assert_eq!(open.lp.app.notice(), Some("Could not load history: boom"));
    // The installed preview is the window past its first turn start: the
    // lone trailer text never belongs to it.
    let window = &child[child.len() - 256..];
    let at = window
        .iter()
        .position(|line| line.kind == EventKind::TurnStarted)
        .unwrap_or_else(|| panic!("a turn start in the window"));
    let mut preview = crate::window::Pages::new(60);
    for envelope in &window[at..] {
        preview.apply(envelope);
    }
    let total = preview.index().total();
    assert!(total > 0, "the preview draws");
    assert_eq!(
        open.lp.app.pages().index().total(),
        total,
        // docs/tui.md ("History and paging"): a rejected count read installs nothing.
        "the installed preview stays"
    );
    let rows: Vec<String> = open
        .lp
        .app
        .lines()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(
        rows.iter().any(|row| row.contains("quokkas")),
        "the preview stays: {rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("thrashers")),
        "the trailer prompt stays: {rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("root reply")),
        "no ancestor row shows: {rows:?}"
    );
    assert!(
        seen_commands(&open)
            .iter()
            .any(|(command, level)| command == "subscribe" && level == "full"),
        // docs/tui.md ("History and paging"): the raise still goes out.
        "the raise"
    );
    let drawn = frames(&open);
    let frame = drawn.last().unwrap_or_else(|| panic!("a frame"));
    // docs/testing.md ("What a change ships with"): a bug seen on screen gets a screen test.
    // docs/testing/screens.md ("Screens"): the in-memory screen is the surface.
    assert!(frame.contains("quokkas"), "{frame}");
    assert!(!frame.contains("thrashers"), "{frame}");
}

/// A lost connection during the read ends everything: the link drops,
/// the tail never installs, and no raise goes out.
#[test]
fn a_lost_connection_during_the_read_ends_everything() {
    let log = super::compaction_log(3, "the last reply");
    let mut open = tail_open(log, Full::Hung, History::Drop, Vec::new());
    assert!(!open.lp.app.connected());
    assert!(!open.lp.hub.has_stream());
    assert_eq!(
        open.lp.app.notice(),
        Some("Connection lost."),
        "a lost read ends through disconnected, never as a failed tail"
    );
    assert_eq!(open.lp.app.take_raise(), None);
    assert!(
        !seen_commands(&open)
            .iter()
            .any(|(command, level)| command == "subscribe" && level == "full"),
        "no raise"
    );
}

/// An empty log draws no history and raises: the frame holds no rows,
/// the install holds nothing, and the ack without a result opens no
/// pass.
#[test]
fn an_empty_log_draws_no_history_and_raises() {
    let log = super::compaction_log(3, "the last reply holds quokkas");
    let mut open = tail_open(log, Full::Accepted, History::Empty, Vec::new());
    let drawn = frames(&open);
    let frame = drawn.last().unwrap_or_else(|| panic!("a frame"));
    assert!(!frame.contains("quokkas"), "{frame}");
    assert_eq!(open.lp.app.pages().index().total(), 0);
    assert!(
        seen_commands(&open)
            .iter()
            .any(|(command, level)| command == "subscribe" && level == "full"),
        "the raise"
    );
    let wait = Deadline::after(DEADLINE);
    let ack = wait.recv_or_fail(&open.rx, "the raise's ack");
    assert_eq!(
        (open.lp.step(ack, &open.rx)).expect("event loop result succeeds"),
        None
    );
    assert!(!open.lp.app.pass_open());
    assert_eq!(open.lp.app.take_raise(), None);
}

/// The tail read stashes other inputs and replays them in order: two
/// notices arriving mid-read wait the answer out, then fold oldest
/// first with the answer wait holding the commands reply and two notices.
#[test]
fn the_tail_read_stashes_other_inputs_and_replays_them_in_order() {
    let log = super::compaction_log(3, "the last reply");
    let notice = |text: &str| {
        let envelope = super::line("notice", None, None, json!({"message": text}));
        let mut value = serde_json::to_value(&envelope).unwrap_or_default();
        value["session_id"] = json!("s_aaaaaaaaaaaaaaaa");
        value
    };
    let mut open = tail_open(
        log,
        Full::Accepted,
        History::Windows,
        vec![notice("first"), notice("second")],
    );
    assert!(open.lp.hub.answer_stash_peak() <= 3);
    drop(open.tx);
    assert_eq!(
        (open.lp.run(&open.rx)).expect("event loop result succeeds"),
        0
    );
    let texts: Vec<String> = open
        .lp
        .app
        .notices()
        .into_iter()
        .filter_map(|line| match line {
            crate::app::NoticeLine::Notice { text, .. } => Some(text),
            crate::app::NoticeLine::More(_) => None,
        })
        .collect();
    // The run's EOF notice lands after the replayed pair.
    assert!(texts.len() >= 2, "{texts:?}");
    assert_eq!(&texts[..2], ["first".to_owned(), "second".to_owned()]);
}

/// No frame shows part of the replay through a slow channel: the test
/// is the slow producer, sending the replay in parts and each part only
/// after the loop reports the held batch before it ended. The loop
/// waits at each batch end until the next part is wholly queued, so
/// every batch takes exactly the part meant for it. The first
/// part fills one `HUB_BATCH` batch, the next empties the channel short
/// of the boundary, a scroll key goes in mid-pass, and the last part
/// holds the boundary with two live lines above it. Neither the full
/// batch, the emptied channel nor the key writes a frame; the landing
/// writes the one frame, the whole session with the live lines below.
#[test]
fn no_frame_shows_part_of_the_replay_through_a_slow_channel() {
    use crate::event_loop::batch::HUB_BATCH;
    const SESSION: &str = "s_aaaaaaaaaaaaaaaa";
    // The lines the emptied channel takes behind the full batch.
    const SHORT: usize = 50;
    // Nine lines a turn bar the last: the replay overfills one batch,
    // with a tail behind the short part.
    let log = super::compaction_log(479, "the last reply holds quokkas");
    // The ack and `HUB_BATCH - 1` lines fill the first batch.
    let head = HUB_BATCH - 1;
    assert!(
        log.len() > head + SHORT + 1,
        "the boundary sits behind the emptied channel"
    );
    let last = last_seq(&log);
    let live = [
        super::line(
            "turn_started",
            Some(last + 1),
            None,
            json!({"input": [{"type": "message", "source": "driver",
                "content": [{"type": "text", "text": "live otters"}]}]}),
        ),
        // A whole turn, so the quit below finds nothing running to
        // interrupt.
        super::line(
            "turn_completed",
            Some(last + 2),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    // The hub serves the replay the test feeds below: it reads every
    // `commands` a replayed turn start sends but answers none, so the
    // choreographed batches gain no input.
    // The taller input box shrank the conversation area by two rows:
    // widen the screen back so the landing frame keeps its old window.
    let open = tail_open_prepared(
        log.clone(),
        Full::ManualReplay,
        History::Windows,
        Vec::new(),
        |app| app.set_size(60, 14),
        |_| {},
    );
    let first = frames(&open)
        .pop()
        .unwrap_or_else(|| panic!("a preview frame"));
    assert!(first.contains("quokkas"), "{first}");
    // No drain: the hub's own ack stays gated until released, so the
    // worker sees exactly one pass, this ack, then the replay.
    let raise_id = open
        .seen
        .lock()
        .map(|held| {
            held.iter()
                .find(|command| {
                    command["command"] == "subscribe" && command["args"]["level"] == "full"
                })
                .and_then(|command| command["id"].as_str().map(str::to_owned))
        })
        .unwrap_or_default()
        .unwrap_or_else(|| panic!("the raise"));
    let TailOpen {
        mut lp,
        events,
        seen,
        tx,
        rx,
        hub_done,
        // Held, never sent: the gated accept stays parked, so this pass
        // stays single-sourced.
        manual_ack_release: _held_ack,
        manual_ack_done: _ack_done,
    } = open;
    let send = |input: Input| tx.send(input).unwrap_or_else(|error| panic!("{error}"));
    let send_lines = |lines: &[contract::Envelope]| {
        for envelope in lines {
            send(Input::Hub(Line::Session(envelope.clone())));
        }
    };
    // The first part: the ack carrying the boundary and enough replay
    // to fill a batch.
    send(Input::Hub(raise_accepted(SESSION, &raise_id, last)));
    send_lines(&log[..head]);
    let (ended_tx, ended) = mpsc::channel();
    let (release_tx, release) = mpsc::channel();
    let (done_tx, done) = mpsc::channel();
    std::thread::spawn(move || {
        pause::report_ends(ended_tx, release);
        let code = lp
            .run(&rx)
            .expect("loop completes without terminal failure");
        done_tx.send((code, lp)).unwrap_or(());
    });
    let mut taken = Vec::new();
    // Each batch end holds the loop until this send: the next part is
    // queued whole by then.
    let resume = || {
        release_tx
            .send(())
            .unwrap_or_else(|error| panic!("{error}"))
    };
    // Each batch-end wait carries its own full deadline: the receives are
    // separated by `resume` sends the next one awaits, so they are separate
    // waits, and the label names the taken counts so far. Each invocation
    // starts its own full deadline, so an earlier wait cannot spend the
    // later one's budget.
    let mut batch_end = |what: &str| {
        let wait = Deadline::after(DEADLINE);
        let label = format!("{what} after {taken:?}");
        let count = wait.recv_or_fail(&ended, &label);
        taken.push(count);
        count
    };
    let drawn = || {
        let mut out = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let Some(text) = event.strip_prefix("frame\n") {
                out.push(text.to_owned());
            }
        }
        out
    };
    assert_eq!(batch_end("the full batch"), HUB_BATCH);
    // The second part, sent after the full batch ended: it empties the
    // channel short of the boundary.
    send_lines(&log[head..head + SHORT]);
    resume();
    assert_eq!(batch_end("the emptied channel"), SHORT);
    // A scroll key mid-pass, then the last part: the rest of the replay
    // with the live lines pushed behind the boundary line.
    send(Input::Bytes(b"\x1b[5~".to_vec()));
    send_lines(&log[head + SHORT..]);
    send_lines(&live);
    resume();
    let landing = batch_end("the landing batch");
    // The landing batch began after the full batch's, the emptied
    // channel's and the key's frames were all written: none was.
    assert!(
        drawn().is_empty(),
        "no frame before the landing: neither the full batch, the emptied channel nor the key draws"
    );
    assert_eq!(landing, log.len() - head - SHORT + live.len());
    // Every later batch end runs through.
    drop(release_tx);
    send(quit());
    let (code, lp) =
        Deadline::after(DEADLINE).recv_or_fail(&done, "the loop to quit after the replay");
    assert_eq!(code, 0);
    assert!(
        taken.contains(&HUB_BATCH),
        "a full batch was taken: {taken:?}"
    );
    assert!(
        taken[..taken.len() - 1]
            .iter()
            .any(|count| *count < HUB_BATCH),
        "the channel emptied mid-pass: {taken:?}"
    );
    // Every frame written: the landing's alone, holding the session's
    // last reply with the live lines below it.
    let written = drawn();
    assert_eq!(written.len(), 1, "the landing frame alone: {written:?}");
    let shown = &written[0];
    assert_ne!(*shown, first, "the landing draws");
    let otters = shown
        .find("live otters")
        .unwrap_or_else(|| panic!("the live lines show: {shown}"));
    if let Some(quokkas) = shown.find("quokkas") {
        assert!(quokkas < otters, "the live lines sit below: {shown}");
    }
    assert!(!lp.app.pass_open());
    let mut whole = lp.app.pages().fresh();
    for envelope in log.iter().chain(&live) {
        whole.apply(envelope);
    }
    assert_eq!(lp.app.pages().index().total(), whole.index().total());
    // Every replayed turn start sends `commands` again: one per log
    // turn plus the live one, each read and none answered.
    drop(lp);
    Deadline::after(DEADLINE).recv_or_fail(&hub_done, "the hub to hang up");
    let replay_turns = log
        .iter()
        .filter(|envelope| envelope.kind == EventKind::TurnStarted)
        .count()
        + 1;
    let seen_commands: Vec<serde_json::Value> =
        seen.lock().map(|held| held.clone()).unwrap_or_default();
    let full_at = seen_commands
        .iter()
        .position(|command| command["command"] == "subscribe" && command["args"]["level"] == "full")
        .expect("the full subscribe");
    let replayed: Vec<&serde_json::Value> = seen_commands[full_at + 1..]
        .iter()
        .filter(|command| command["command"] == "commands")
        .collect();
    // `docs/tui.md`, "Slash commands": one `commands` request per `turn_started` (`docs/testing.md`, "Event streams").
    assert_eq!(replayed.len(), replay_turns, "{replayed:?}");
}

/// The parked redundant manual-replay accept adds nothing to the pass:
/// with the loop held at the first batch end, the test releases the gate
/// ahead of the short part and waits for done, so the capped first batch
/// still takes `HUB_BATCH`, the emptied channel takes exactly `SHORT`
/// and the landing keeps the boundary tail. The same interleaving on the
/// unfixed fake, which delivered the hub-built accept, took `SHORT + 1`,
/// the total conserved across the shifted boundary (the cap is checked
/// before a pop in `crate::event_loop::batch`, so no input is taken and
/// put back).
#[test]
fn a_gated_redundant_ack_shifts_the_middle_batch() {
    use crate::event_loop::batch::HUB_BATCH;
    const SESSION: &str = "s_aaaaaaaaaaaaaaaa";
    // The lines the emptied channel takes behind the full batch.
    const SHORT: usize = 50;
    // Nine lines a turn bar the last: the replay overfills one batch,
    // with a tail behind the short part.
    let log = super::compaction_log(479, "the last reply holds quokkas");
    // The ack and `HUB_BATCH - 1` lines fill the first batch.
    let head = HUB_BATCH - 1;
    assert!(
        log.len() > head + SHORT + 1,
        "the boundary sits behind the emptied channel"
    );
    let last = last_seq(&log);
    let live = [
        super::line(
            "turn_started",
            Some(last + 1),
            None,
            json!({"input": [{"type": "message", "source": "driver",
                "content": [{"type": "text", "text": "live otters"}]}]}),
        ),
        // A whole turn, so the quit below finds nothing running to
        // interrupt.
        super::line(
            "turn_completed",
            Some(last + 2),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    // The hub gates its own accept on the test's release: nothing extra
    // is queued until the test releases it, so the choreographed pass
    // starts single-sourced.
    let open = tail_open(
        log.clone(),
        Full::ManualReplay,
        History::Windows,
        Vec::new(),
    );
    let first = frames(&open)
        .pop()
        .unwrap_or_else(|| panic!("a preview frame"));
    assert!(first.contains("quokkas"), "{first}");
    let raise_id = open
        .seen
        .lock()
        .map(|held| {
            held.iter()
                .find(|command| {
                    command["command"] == "subscribe" && command["args"]["level"] == "full"
                })
                .and_then(|command| command["id"].as_str().map(str::to_owned))
        })
        .unwrap_or_default()
        .unwrap_or_else(|| panic!("the raise"));
    let TailOpen {
        mut lp,
        events: _events,
        seen,
        tx,
        rx,
        hub_done,
        manual_ack_release,
        manual_ack_done,
    } = open;
    let send = |input: Input| tx.send(input).unwrap_or_else(|error| panic!("{error}"));
    let send_lines = |lines: &[contract::Envelope]| {
        for envelope in lines {
            send(Input::Hub(Line::Session(envelope.clone())));
        }
    };
    // The first part: the ack carrying the boundary and enough replay
    // to fill a batch.
    send(Input::Hub(raise_accepted(SESSION, &raise_id, last)));
    send_lines(&log[..head]);
    let (ended_tx, ended) = mpsc::channel();
    let (release_tx, release) = mpsc::channel();
    let (done_tx, done) = mpsc::channel();
    std::thread::spawn(move || {
        pause::report_ends(ended_tx, release);
        let code = lp
            .run(&rx)
            .expect("loop completes without terminal failure");
        done_tx.send((code, lp)).unwrap_or(());
    });
    let mut taken = Vec::new();
    // Each batch end holds the loop until this send: the next part is
    // queued whole by then.
    let resume = || {
        release_tx
            .send(())
            .unwrap_or_else(|error| panic!("{error}"))
    };
    // Each batch-end wait carries its own full deadline: the receives are
    // separated by `resume` sends the next one awaits, so they are separate
    // waits, and the label names the taken counts so far. Each invocation
    // starts its own full deadline, so an earlier wait cannot spend the
    // later one's budget.
    let mut batch_end = |what: &str| {
        let wait = Deadline::after(DEADLINE);
        let label = format!("{what} after {taken:?}");
        let count = wait.recv_or_fail(&ended, &label);
        taken.push(count);
        count
    };
    // `docs/tui.md`, "History and paging": queued hub lines share one frame
    // in arrival order, up to 4,096 inputs (`docs/testing.md`, "Event streams"). Each count below derives from what the test queued under
    // that cap: the ack plus `head` lines fill the first batch, exactly
    // `SHORT` lines sit behind the emptied channel, and the rest plus the
    // live lines land last.
    assert_eq!(batch_end("the full batch"), HUB_BATCH);
    // The forced interleaving: the test releases the parked ack ahead of
    // the short part, and the done wait orders the short part behind it,
    // so the emptied channel takes exactly what the test queued.
    manual_ack_release
        .send(())
        .unwrap_or_else(|error| panic!("{error}"));
    Deadline::after(DEADLINE).recv_or_fail(&manual_ack_done, "the gated ack to land");
    send_lines(&log[head..head + SHORT]);
    resume();
    let middle = batch_end("the emptied channel");
    // The last part: the rest of the replay with the live lines pushed
    // behind the boundary line.
    send_lines(&log[head + SHORT..]);
    send_lines(&live);
    resume();
    let landing = batch_end("the landing batch");
    let boundary = log.len() - head - SHORT + live.len();
    // Every later batch end runs through.
    drop(release_tx);
    send(quit());
    let (code, lp) =
        Deadline::after(DEADLINE).recv_or_fail(&done, "the loop to quit after the replay");
    assert_eq!(code, 0);
    assert_eq!(
        middle, SHORT,
        "the parked gated ack adds nothing to the emptied channel: full {HUB_BATCH}, middle {middle}, landing {landing}"
    );
    assert_eq!(
        landing, boundary,
        "the landing keeps the tail: {landing} against {boundary}"
    );
    assert!(
        taken.contains(&HUB_BATCH),
        "a full batch was taken: {taken:?}"
    );
    // Every replayed turn start sends `commands` again: one per log
    // turn plus the live one, each read and none answered.
    drop(lp);
    Deadline::after(DEADLINE).recv_or_fail(&hub_done, "the hub to hang up");
    let replay_turns = log
        .iter()
        .filter(|envelope| envelope.kind == EventKind::TurnStarted)
        .count()
        + 1;
    let seen_commands: Vec<serde_json::Value> =
        seen.lock().map(|held| held.clone()).unwrap_or_default();
    let full_at = seen_commands
        .iter()
        .position(|command| command["command"] == "subscribe" && command["args"]["level"] == "full")
        .expect("the full subscribe");
    let replayed: Vec<&serde_json::Value> = seen_commands[full_at + 1..]
        .iter()
        .filter(|command| command["command"] == "commands")
        .collect();
    // `docs/tui.md`, "Slash commands": one `commands` request per `turn_started` (`docs/testing.md`, "Event streams").
    assert_eq!(replayed.len(), replay_turns, "{replayed:?}");
}

#[test]
fn a_preview_survives_the_pass_and_lands_with_the_whole_session() {
    let log = super::compaction_log(3, "the last reply holds quokkas");
    let mut open = tail_open(log.clone(), Full::Replay, History::Windows, Vec::new());
    let drawn = frames(&open);
    let frame = drawn.last().unwrap_or_else(|| panic!("a frame"));
    assert!(frame.contains("quokkas"), "{frame}");
    assert!(open.lp.app.pages().index().total() > 0);
    let mut whole = open.lp.app.pages().fresh();
    for envelope in &log {
        whole.apply(envelope);
    }
    drop(open.tx);
    assert_eq!(
        (open.lp.run(&open.rx)).expect("event loop result succeeds"),
        0
    );
    assert_eq!(open.lp.app.pages().index().total(), whole.index().total());
    assert!(!open.lp.app.pass_open());
    assert_eq!(open.lp.app.take_raise(), None);
    // Every replayed turn start sends `commands` again: the requests
    // after the `full` subscribe match the log's turn starts one for one.
    Deadline::after(DEADLINE).recv_or_fail(&open.hub_done, "the hub to hang up");
    let replay_turns = log
        .iter()
        .filter(|envelope| envelope.kind == EventKind::TurnStarted)
        .count();
    let seen_commands: Vec<serde_json::Value> = open
        .seen
        .lock()
        .map(|held| held.clone())
        .unwrap_or_default();
    let full_at = seen_commands
        .iter()
        .position(|command| command["command"] == "subscribe" && command["args"]["level"] == "full")
        .expect("the full subscribe");
    let replayed = &seen_commands[full_at + 1..];
    // `docs/tui.md`, "Slash commands": one `commands` request per `turn_started` (`docs/testing.md`, "Event streams").
    assert_eq!(replayed.len(), replay_turns, "{replayed:?}");
    assert!(
        replayed
            .iter()
            .all(|command| command["command"] == "commands"),
        "{replayed:?}"
    );
}

/// A log whose last 256 lines hold the second turn's start with about
/// one row: the first read installs them without filling the screen, so
/// the read continues to the second window.
fn push_line(
    log: &mut Vec<contract::Envelope>,
    seq: &mut u64,
    kind: &str,
    action: Option<&str>,
    payload: serde_json::Value,
) {
    log.push(super::line(kind, Some(*seq), action, payload));
    *seq += 1;
}

fn usage_payload() -> serde_json::Value {
    json!({"generation_id": "g1", "model": "fake/m",
        "tokens": {"input": 1, "cache_read": 0, "cache_write": {}, "output": 1},
        "input_bytes": 0, "cost": null})
}

fn usage_log() -> Vec<contract::Envelope> {
    let mut log = Vec::new();
    let mut seq = 0u64;
    // The first turn fills the lines above the window: its usage lines
    // fold to no rows.
    push_line(
        &mut log,
        &mut seq,
        "turn_started",
        None,
        json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": "first"}]}]}),
    );
    push_line(&mut log, &mut seq, "step_started", None, json!({}));
    push_line(
        &mut log,
        &mut seq,
        "text_completed",
        Some("a_m0"),
        json!({"text": "the first reply"}),
    );
    push_line(
        &mut log,
        &mut seq,
        "assistant_message_completed",
        Some("a_m0"),
        json!({"outcome": "completed"}),
    );
    for _ in 0..39 {
        push_line(
            &mut log,
            &mut seq,
            "usage_recorded",
            Some("a_m0"),
            usage_payload(),
        );
    }
    push_line(
        &mut log,
        &mut seq,
        "turn_completed",
        None,
        json!({"outcome": "completed"}),
    );
    // The second turn's start sits at line 44 with usage behind it.
    push_line(
        &mut log,
        &mut seq,
        "turn_started",
        None,
        json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": "second"}]}]}),
    );
    while log.len() < 300 {
        push_line(
            &mut log,
            &mut seq,
            "usage_recorded",
            Some("a_m1"),
            usage_payload(),
        );
    }
    log
}

/// A failed read installs nothing and keeps the notice: the second
/// read rejected, the kept screen stays with the refusal, and the raise
/// still goes out over it.
#[test]
fn a_failed_read_installs_nothing_and_keeps_the_notice() {
    let log = usage_log();
    assert!(log.len() > 256, "two windows");
    let (seed, total) = seeded_screen();
    let open = tail_open_prepared(
        log,
        Full::Accepted,
        History::FailSecond("boom"),
        Vec::new(),
        |_| {},
        |app| crate::app::testkit::seed_after_launch(app, &seed),
    );
    assert_eq!(open.lp.app.notice(), Some("Could not load history: boom"));
    assert_eq!(
        open.lp.app.pages().index().total(),
        total,
        // docs/tui.md ("History and paging"): a rejected tail read installs nothing.
        "the kept screen stays"
    );
    let rows: Vec<String> = open
        .lp
        .app
        .lines()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(
        rows.iter().any(|row| row.contains("quails")),
        "the seed stays: {rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("second")),
        "no partial-prefix row shows: {rows:?}"
    );
    assert!(
        seen_commands(&open)
            .iter()
            .any(|(command, level)| command == "subscribe" && level == "full"),
        // docs/tui.md ("History and paging"): the raise still goes out.
        "the raise"
    );
    let drawn = frames(&open);
    let frame = drawn.last().unwrap_or_else(|| panic!("a frame"));
    // docs/testing.md ("What a change ships with"): a bug seen on screen gets a screen test.
    // docs/testing/screens.md ("Screens"): the in-memory screen is the surface.
    assert!(frame.contains("quails"), "{frame}");
    assert!(!frame.contains("second"), "{frame}");
}

/// An attached app at 60x12 with the hub up and the session live: lines
/// fold straight in, with no open in flight.
fn live_app() -> crate::app::App {
    let mut app = crate::app::App::new(std::path::PathBuf::from("/w"));
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: std::path::PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        };
        test_value.hover = false;
        test_value.version = "0.0.1".to_owned();
        test_value.model = None;
        test_value.thinking = None;
        test_value.logo_glyph = "⌇".to_owned();
        test_value.keys = crate::KeysSetup::default();
        test_value.rail_share = 15.0;
        test_value.panel_share = 21.0;
        test_value.panel_cards = Vec::new();
        test_value.open_at = crate::OpenAt::Home;
        test_value
    });
    app.set_size(60, 12);
    app.on_line(Line::Hub(hello()));
    app.attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    app
}

/// A session `command_accepted` carrying the command's id.
fn session_accepted(session: &str, command: &str) -> Line {
    Line::Session({
        crate::app::testkit::envelope_with_metadata(
            contract::events::EventKind::CommandAccepted,
            contract::SessionId(session.to_owned()),
            0,
            None,
            None,
            None,
            [("command_id".to_owned(), json!(command))]
                .into_iter()
                .collect(),
        )
    })
}

/// The raise's acceptance with the pass ending at `last`.
fn raise_accepted(session: &str, command: &str, last: u64) -> Line {
    Line::Session({
        crate::app::testkit::envelope_with_metadata(
            contract::events::EventKind::CommandAccepted,
            contract::SessionId(session.to_owned()),
            0,
            None,
            None,
            None,
            [
                ("command_id".to_owned(), json!(command)),
                ("result".to_owned(), json!({"last_seq": last})),
            ]
            .into_iter()
            .collect(),
        )
    })
}

/// The launched open's summary id: the summary subscribe among the
/// lines the reconnect returns.
fn summary_id(lines: &[String]) -> String {
    lines
        .iter()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap_or_default())
        .find(|line| line["command"] == "subscribe" && line["args"]["level"] == "summary")
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("a summary subscribe in {lines:?}"))
}

/// The whole 60x12 screen text.
fn rendered(app: &crate::app::App) -> String {
    let area = ratatui::layout::Rect::new(0, 0, 60, 12);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    crate::view::text(&buf)
}

/// Drops the disconnect notice: the place asserts compare the
/// conversation, and the disconnect notice is covered by the loop's
/// lost-connection case.
fn dismiss_notices(app: &mut crate::app::App) {
    let ids: Vec<usize> = app
        .notices()
        .into_iter()
        .filter_map(|line| match line {
            crate::app::NoticeLine::Notice { id, .. } => Some(id),
            crate::app::NoticeLine::More(_) => None,
        })
        .collect();
    for id in ids {
        app.dismiss_notice(id);
    }
}

/// The last seq in `log`.
fn last_seq(log: &[contract::Envelope]) -> u64 {
    log.iter()
        .filter_map(|envelope| envelope.seq.map(|seq| seq.0))
        .max()
        .unwrap_or(0)
}

/// A reconnect to the session on screen reads nothing and keeps its
/// place: no `history` goes out, the rows and the jumped top stay, and
/// the replay from zero lands with the same rows on screen. Without
/// the anchor the landing follows the end instead, and a row open
/// still reads and follows.
#[test]
fn a_reconnect_to_the_session_on_screen_reads_nothing_and_keeps_its_place() {
    const SESSION: &str = "s_aaaaaaaaaaaaaaaa";
    // The held rows stay the preview through the reconnect.
    let log = super::compaction_log(5, "the held reply holds quokkas");
    let last = last_seq(&log);
    let mut app = live_app();
    for envelope in &log {
        app.on_line(Line::Session(envelope.clone()));
    }
    let total = app.pages().index().total();
    assert!(total > 12, "taller than the screen");
    app.jump(2);
    let before = rendered(&app);
    app.disconnected();
    let lines = app.on_line(Line::Hub(hello()));
    dismiss_notices(&mut app);
    assert!(
        !lines.iter().any(|line| line.contains("\"history\"")),
        "reads nothing: {lines:?}"
    );
    assert_eq!(app.tail_due(), None);
    assert_eq!(app.pages().index().total(), total);
    assert_eq!(rendered(&app), before);
    let summary = summary_id(&lines);
    app.on_line(session_accepted(SESSION, &summary));
    let raise: serde_json::Value =
        serde_json::from_str(&app.take_raise().expect("a raise")).unwrap_or_default();
    assert_eq!(raise["command"], "subscribe");
    assert_eq!(raise["args"]["level"], "full");
    let raise_id = raise["id"].as_str().unwrap_or_else(|| panic!("an id"));
    app.on_line(raise_accepted(SESSION, raise_id, last));
    assert!(app.pass_open());
    for envelope in &log {
        app.on_line(Line::Session(envelope.clone()));
    }
    assert!(!app.pass_open());
    assert_eq!(app.pages().index().total(), total);
    assert_eq!(rendered(&app), before);

    // Without the anchor the landing follows the end: the replay
    // lacks the top row's reply, so the top row's text is gone and
    // the last lines show.
    let log = super::compaction_log(2, "the first reply");
    let mut app = live_app();
    for envelope in &log {
        app.on_line(Line::Session(envelope.clone()));
    }
    app.jump(app.pages().index().total() - 1);
    app.disconnected();
    let lines = app.on_line(Line::Hub(hello()));
    assert!(
        !lines.iter().any(|line| line.contains("\"history\"")),
        "reads nothing: {lines:?}"
    );
    let other = super::compaction_log(1, "the other last reply");
    let summary = summary_id(&lines);
    app.on_line(session_accepted(SESSION, &summary));
    let raise: serde_json::Value =
        serde_json::from_str(&app.take_raise().expect("a raise")).unwrap_or_default();
    let raise_id = raise["id"].as_str().unwrap_or_else(|| panic!("an id"));
    app.on_line(raise_accepted(SESSION, raise_id, last_seq(&other)));
    for envelope in &other {
        app.on_line(Line::Session(envelope.clone()));
    }
    assert!(!app.pass_open());
    let mut whole = app.pages().fresh();
    for envelope in &other {
        whole.apply(envelope);
    }
    assert_eq!(app.pages().index().total(), whole.index().total());
    let screen = rendered(&app);
    assert!(screen.contains("the other last reply"), "{screen}");
    assert!(!screen.contains("the first reply"), "{screen}");

    // A row open still reads and follows: the tail read goes out,
    // and the landed screen shows the end of a session taller than
    // the screen.
    let log = super::compaction_log(5, "the last reply holds quokkas");
    let mut open = tail_open(log, Full::Replay, History::Windows, Vec::new());
    assert!(
        open.seen
            .lock()
            .map(|held| held.iter().any(|command| command["command"] == "history"))
            .unwrap_or_default(),
        "the tail read goes out"
    );
    drop(open.tx);
    assert_eq!(
        (open.lp.run(&open.rx)).expect("event loop result succeeds"),
        0
    );
    let screen = rendered(&open.lp.app);
    assert!(screen.contains("quokkas"), "{screen}");
    assert!(!screen.contains("turn 0"), "{screen}");
}

/// A log with one delegate job between two turns.
fn job_log() -> Vec<contract::Envelope> {
    let mut log = Vec::new();
    let mut seq = 0u64;
    let prompt = |text: &str| {
        json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": text}]}]})
    };
    push_line(&mut log, &mut seq, "turn_started", None, prompt("first"));
    push_line(&mut log, &mut seq, "step_started", None, json!({}));
    push_line(
        &mut log,
        &mut seq,
        "text_completed",
        Some("a_m0"),
        json!({"text": "the first reply"}),
    );
    push_line(
        &mut log,
        &mut seq,
        "assistant_message_completed",
        Some("a_m0"),
        json!({"outcome": "completed"}),
    );
    push_line(
        &mut log,
        &mut seq,
        "job_started",
        Some("a_1"),
        json!({"job_id": "j_1", "description": "task 1", "output_path": "/tmp/out"}),
    );
    push_line(
        &mut log,
        &mut seq,
        "delegate_started",
        Some("a_1"),
        json!({"job_id": "j_1", "delegate_session_id": "s_j_00000000000001",
            "harness": "fiber", "model": "test/model", "workspace": "/w"}),
    );
    push_line(
        &mut log,
        &mut seq,
        "turn_completed",
        None,
        json!({"outcome": "completed"}),
    );
    push_line(&mut log, &mut seq, "turn_started", None, prompt("second"));
    push_line(&mut log, &mut seq, "step_started", None, json!({}));
    push_line(
        &mut log,
        &mut seq,
        "text_completed",
        Some("a_m1"),
        json!({"text": "the last reply"}),
    );
    push_line(
        &mut log,
        &mut seq,
        "assistant_message_completed",
        Some("a_m1"),
        json!({"outcome": "completed"}),
    );
    push_line(
        &mut log,
        &mut seq,
        "turn_completed",
        None,
        json!({"outcome": "completed"}),
    );
    log
}

/// A held reconnect replay leaves one job card: the same log replayed
/// through the held pass and through the loop's read shows one card
/// and the same panel.
#[test]
fn a_held_reconnect_replay_leaves_one_job_card() {
    const SESSION: &str = "s_aaaaaaaaaaaaaaaa";
    let log = job_log();
    let last = last_seq(&log);
    let mut held = live_app();
    for envelope in &log {
        held.on_line(Line::Session(envelope.clone()));
    }
    held.disconnected();
    let lines = held.on_line(Line::Hub(hello()));
    dismiss_notices(&mut held);
    let summary = summary_id(&lines);
    held.on_line(session_accepted(SESSION, &summary));
    let raise: serde_json::Value =
        serde_json::from_str(&held.take_raise().expect("a raise")).unwrap_or_default();
    let raise_id = raise["id"].as_str().unwrap_or_else(|| panic!("an id"));
    held.on_line(raise_accepted(SESSION, raise_id, last));
    for envelope in &log {
        held.on_line(Line::Session(envelope.clone()));
    }
    assert!(!held.pass_open());
    let mut open = tail_open(log.clone(), Full::Replay, History::Windows, Vec::new());
    let wait = Deadline::after(DEADLINE);
    for _ in 0..log.len() + 1 {
        let input = wait.recv_or_fail(&open.rx, "the replay");
        assert_eq!(
            (open.lp.step(input, &open.rx)).expect("event loop result succeeds"),
            None
        );
    }
    assert!(!open.lp.app.pass_open());
    assert_eq!(rendered(&held).matches("task 1").count(), 1);
    assert_eq!(rendered(&open.lp.app).matches("task 1").count(), 1);
    assert_eq!(held.panel(), open.lp.app.panel());
    // The running delegate's spinner animates, so the screens can show
    // different frames of the same card: the counts above pin the one
    // card, the panel pins its state.
}

/// The ancestor's session: the chain's first segment.
const ANCESTOR: &str = "s_bbbbbbbbbbbbbbbb";

/// Ancestor lines, `turns` turns numbered from `seq 0` under [`ANCESTOR`].
fn ancestor_lines(turns: usize) -> Vec<contract::Envelope> {
    let mut seq = 0u64;
    let mut lines = Vec::new();
    for turn in 0..turns {
        for input in super::turn_lines(&format!("ancestor reply {turn}"), turn + 100, &mut seq) {
            if let Input::Hub(Line::Session(mut envelope)) = input {
                envelope.session_id = contract::SessionId(ANCESTOR.to_owned());
                lines.push(envelope);
            }
        }
    }
    lines
}

/// Answers every `history` window from the pool its args name: the
/// ancestor's lines when the args carry [`ANCESTOR`], the own log's
/// otherwise.
fn chain_answers(
    owned: Vec<contract::Envelope>,
    ancestor: Vec<contract::Envelope>,
) -> super::Script {
    Box::new(move |command: &serde_json::Value| {
        if command["command"] != "history" {
            return Vec::new();
        }
        let id = command["id"].as_str().unwrap_or_default().to_owned();
        let from = command["args"]["from_seq"].as_u64().unwrap_or(0);
        let to = command["args"]["to_seq"].as_u64().unwrap_or(u64::MAX);
        let pool = match command["args"].get("session_id").and_then(|id| id.as_str()) {
            Some(ANCESTOR) => &ancestor,
            _ => &owned,
        };
        let lines: Vec<contract::Envelope> = pool
            .iter()
            .filter(|line| line.seq.is_some_and(|seq| from <= seq.0 && seq.0 <= to))
            .cloned()
            .collect();
        vec![Input::Hub(Line::Session(command_answer(&id, lines)))]
    })
}

#[test]
fn history_fetch_names_each_window_with_its_segment_session() {
    use contract::Seq;
    use std::ops::RangeInclusive;
    let (mut lp, theirs, tx, rx) = opened();
    let owned = session();
    let ancestor = ancestor_lines(8);
    let serving = contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned());
    let seen = serve(
        theirs,
        tx.clone(),
        chain_answers(owned.clone(), ancestor.clone()),
    );
    // The own run's windows carry no session: absent means the serving
    // session, exactly as today.
    let range: RangeInclusive<Seq> = Seq(0)..=Seq(300);
    let lines = lp
        .hub
        .fetch(
            &rx,
            &serving,
            &range,
            &mut lp.app,
            &lp.tick,
            lp.clock.as_ref(),
            lp.tick.armed(),
        )
        .unwrap_or_else(|err| panic!("own fetch: {err}"));
    assert_eq!(lines.len(), 301, "both own windows answer");
    // The ancestor's window rides the serving session's chain read: the
    // top-level session stays the serving one, and the args name the
    // ancestor.
    let last = u64::try_from(ancestor.len())
        .expect("ancestor lines")
        .saturating_sub(1);
    let arange: RangeInclusive<Seq> = Seq(0)..=Seq(last);
    let alines = lp
        .hub
        .fetch(
            &rx,
            &contract::SessionId(ANCESTOR.to_owned()),
            &arange,
            &mut lp.app,
            &lp.tick,
            lp.clock.as_ref(),
            lp.tick.armed(),
        )
        .unwrap_or_else(|err| panic!("ancestor fetch: {err}"));
    assert_eq!(alines.len(), ancestor.len(), "the ancestor window answers");
    assert!(
        alines
            .iter()
            .all(|line| line.session_id == contract::SessionId(ANCESTOR.to_owned())),
        "the ancestor's lines come back under its session"
    );
    let seen = seen.lock().unwrap_or_else(|err| panic!("seen: {err}"));
    assert_eq!(seen.len(), 3, "two own windows and one ancestor window");
    for command in &seen[..2] {
        assert_eq!(command["command"], "history");
        assert_eq!(command["session_id"], "s_aaaaaaaaaaaaaaaa");
        assert!(
            command["args"].get("session_id").is_none(),
            "an own window names no session: {command}"
        );
    }
    assert_eq!(seen[0]["args"]["from_seq"], 0);
    assert_eq!(seen[0]["args"]["to_seq"], 255);
    assert_eq!(seen[1]["args"]["from_seq"], 256);
    assert_eq!(seen[1]["args"]["to_seq"], 300);
    assert_eq!(seen[2]["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(seen[2]["args"]["session_id"], ANCESTOR);
    assert_eq!(seen[2]["args"]["from_seq"], 0);
    assert_eq!(seen[2]["args"]["to_seq"], last);
}

#[test]
fn history_fetch_past_the_point_fails_with_its_message() {
    use contract::Seq;
    use std::ops::RangeInclusive;
    let (mut lp, theirs, tx, rx) = opened();
    let seen = serve(
        theirs,
        tx.clone(),
        Box::new(|command: &serde_json::Value| {
            if command["command"] != "history" {
                return Vec::new();
            }
            let id = command["id"].as_str().unwrap_or_default().to_owned();
            if command["args"].get("session_id").and_then(|id| id.as_str()) == Some(ANCESTOR) {
                let mut rejected = line("command_rejected", None, None, json!({}));
                rejected.payload =
                    json!({"command_id": id, "message": "from_seq is past the point"})
                        .as_object()
                        .cloned()
                        .unwrap_or_default();
                return vec![Input::Hub(Line::Session(rejected))];
            }
            vec![Input::Hub(Line::Session(command_answer(&id, Vec::new())))]
        }),
    );
    let range: RangeInclusive<Seq> = Seq(0)..=Seq(10);
    let err = lp
        .hub
        .fetch(
            &rx,
            &contract::SessionId(ANCESTOR.to_owned()),
            &range,
            &mut lp.app,
            &lp.tick,
            lp.clock.as_ref(),
            lp.tick.armed(),
        )
        .expect_err("past the point fails");
    assert_eq!(err, "from_seq is past the point");
    let seen = seen.lock().unwrap_or_else(|err| panic!("seen: {err}"));
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["args"]["session_id"], ANCESTOR);
}

/// A `session_started` opening `session` at seq zero, continuing from
/// `parent` when rewound.
fn started(session: &str, parent: Option<(&str, u64)>) -> contract::Envelope {
    let mut payload = json!({});
    if let Some((parent_session, point)) = parent {
        payload = json!({"forked_from": {"session_id": parent_session, "seq": point}});
    }
    {
        crate::app::testkit::envelope_with_metadata(
            contract::events::EventKind::SessionStarted,
            contract::SessionId(session.to_owned()),
            0,
            None,
            None,
            Some(contract::Seq(0)),
            payload.as_object().cloned().unwrap_or_default(),
        )
    }
}

/// `turns` full turns under `session` from `seq`, each replying
/// `marker N`, rehomed from the loop session.
fn segment_turns(
    session: &str,
    marker: &str,
    turn_at: usize,
    turns: usize,
    seq: &mut u64,
) -> Vec<contract::Envelope> {
    let mut lines = Vec::new();
    for turn in 0..turns {
        let message = format!("a_m{turn_at}_{turn}");
        push_line(
            &mut lines,
            seq,
            "turn_started",
            None,
            json!({"input": [{"type": "message", "source": "driver",
                "content": [{"type": "text", "text": "prompt"}]}]}),
        );
        push_line(&mut lines, seq, "step_started", None, json!({}));
        push_line(
            &mut lines,
            seq,
            "assistant_message_started",
            Some(&message),
            json!({}),
        );
        push_line(
            &mut lines,
            seq,
            "text_completed",
            Some(&message),
            json!({"text": format!("{marker} {turn}")}),
        );
        push_line(
            &mut lines,
            seq,
            "assistant_message_completed",
            Some(&message),
            json!({"outcome": "completed"}),
        );
        push_line(
            &mut lines,
            seq,
            "turn_completed",
            None,
            json!({"outcome": "completed"}),
        );
    }
    for envelope in &mut lines {
        envelope.session_id = contract::SessionId(session.to_owned());
    }
    lines
}

/// An open across a continuation point draws the own screen first,
/// then walks the chain: the own window draws before the ancestor's
/// count under its session, and the joint total matches the joint
/// fold.
#[test]
fn the_open_walks_the_chain_and_shows_the_joint_total() {
    const ROOT: &str = "s_arrrrrrrrrrrrrr";
    const CHILD: &str = "s_aaaaaaaaaaaaaaaa";
    let mut root_seq = 1u64;
    let mut ancestor = vec![started(ROOT, None)];
    ancestor.extend(segment_turns(ROOT, "root reply", 100, 3, &mut root_seq));
    let point = root_seq - 1;
    let mut child = vec![started(CHILD, Some((ROOT, point)))];
    let mut child_seq = 1u64;
    child.extend(segment_turns(CHILD, "child reply", 200, 30, &mut child_seq));
    assert!(child.len() <= 256, "the own run fits one window");
    let open = tail_open(
        child.clone(),
        Full::Hung,
        History::Chain {
            ancestor: ancestor.clone(),
        },
        Vec::new(),
    );
    let histories: Vec<serde_json::Value> = open
        .seen
        .lock()
        .map(|held| {
            held.iter()
                .filter(|command| command["command"] == "history")
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        histories
            .iter()
            .map(|command| &command["args"])
            .collect::<Vec<_>>(),
        vec![&json!({}), &json!({"session_id": ROOT, "to_seq": point}),],
        // docs/tui.md ("History and paging"): own window before ancestor count.
        "the own window, then the ancestor's under its session: {histories:?}"
    );
    let mut preview = crate::window::Pages::new(60);
    for line in ancestor.iter().chain(&child) {
        preview.apply(line);
    }
    assert_eq!(
        open.lp.app.scroll().1,
        preview.index().total(),
        // docs/tui.md ("History and paging"): count carries ancestor runs above the preview for the joint total.
        "the joint total spans the chain"
    );
    // The preview follows to the bottom: the last frame shows the
    // child, the joint total counts the chain, and the trimmed
    // ancestor page stays paged under its own session for a scroll up.
    // The child frame precedes the ancestor count request by
    // construction here: the own window fills the screen, so the first
    // frame draws before the count runs. The parked-draw proof of that
    // order is the_first_frame_draws_before_the_ancestor_count_and_the_raise:
    // pre- and post-count frames are pixel-identical while following
    // the bottom, so no frame-content assert can state it.
    let drawn = frames(&open).join("\n");
    // docs/tui.md ("History and paging"): the first frame draws the preview.
    assert!(drawn.contains("child reply 29"), "the child shows: {drawn}");
    let pages = open.lp.app.pages();
    let total = pages.index().total();
    let top_needs = pages.needs(0, total);
    assert!(
        top_needs.iter().any(|(session, range)| session.0 == ROOT
            && *range == (contract::Seq(0)..=contract::Seq(point))),
        // docs/tui.md ("History and paging"): chain as one history, ancestor pages under its session.
        "the ancestor stays paged under its session: {top_needs:?}"
    );
}

/// A child that cannot fill the display waits through the chain root:
/// the root completes the preview before the first frame and the `full`
/// raise. The parked flush proves the chain-root answer precedes the
/// first draw; the joint total is exact after the count, before the bar.
#[test]
fn a_short_child_waits_for_the_chain_root_to_fill_the_screen() {
    use std::sync::atomic::{AtomicBool, Ordering};
    const ROOT: &str = "s_arrrrrrrrrrrrrr";
    const CHILD: &str = "s_aaaaaaaaaaaaaaaa";
    let mut root_seq = 1u64;
    let mut ancestor = vec![started(ROOT, None)];
    ancestor.extend(segment_turns(ROOT, "root reply", 100, 4, &mut root_seq));
    let point = root_seq - 1;
    let mut child = vec![started(CHILD, Some((ROOT, point)))];
    child.push(line(
        "turn_started",
        Some(1),
        None,
        json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": "child prompt"}]}]}),
    ));
    let mut size = crate::app::App::new(std::path::PathBuf::from("/w"));
    size.set_size(60, 14);
    let height = size.conversation_height();
    let mut child_pages = crate::window::Pages::new(60);
    for line in &child {
        child_pages.apply(line);
    }
    assert!(
        child_pages.index().total() < height,
        // docs/tui.md ("History and paging"): the terminal asks
        // for older own-segment windows until the preview fills.
        "the child alone cannot fill the display"
    );
    let mut joint_pages = crate::window::Pages::new(60);
    for line in ancestor.iter().chain(&child) {
        joint_pages.apply(line);
    }
    assert!(
        joint_pages.index().total() >= height,
        // docs/tui.md ("History and paging"): a run that reaches
        // `seq 0` short of the display crosses into its ancestors before
        // the first frame instead.
        "the crossed run fills the display"
    );
    let mut app = crate::app::App::new(std::path::PathBuf::from("/w"));
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: std::path::PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        };
        test_value.hover = false;
        test_value.version = "0.0.1".to_owned();
        test_value.model = None;
        test_value.thinking = None;
        test_value.logo_glyph = "⌇".to_owned();
        test_value.keys = crate::KeysSetup::default();
        test_value.rail_share = 15.0;
        test_value.panel_share = 21.0;
        test_value.panel_cards = Vec::new();
        test_value.open_at = crate::OpenAt::Session(contract::SessionId(CHILD.to_owned()), None);
        test_value
    });
    app.set_size(60, 14);
    let (events_tx, events) = mpsc::channel();
    let block = std::sync::Arc::new(AtomicBool::new(false));
    let (release_tx, release) = mpsc::channel();
    let backend = RecordBackend {
        inner: ratatui::backend::TestBackend::new(60, 14),
        events: events_tx,
        block: std::sync::Arc::clone(&block),
        release,
    };
    let screen = super::Screen::new(backend, 60, 14).unwrap_or_else(|err| panic!("screen: {err}"));
    let mut lp = super::super::Loop::for_test(app, screen);
    lp.hover = false;
    let (ours, theirs) = pair();
    theirs
        .set_read_timeout(Some(DEADLINE))
        .unwrap_or_else(|err| panic!("timeout: {err}"));
    let mut reader = std::io::BufReader::new(theirs);
    let socket_line = |reader: &mut std::io::BufReader<UnixStream>| {
        let mut text = String::new();
        match std::io::BufRead::read_line(reader, &mut text) {
            Ok(0) => panic!("the hub hung up"),
            Ok(_) => Some(text),
            Err(_) => None,
        }
    };
    let (tx, rx) = mpsc::channel();
    assert_eq!(
        (lp.step(Input::Connected(ours, hello()), &rx)).expect("event loop result succeeds"),
        None
    );
    let mut seen = Vec::new();
    for _ in 0..3 {
        seen.push(socket_line(&mut reader).unwrap_or_else(|| panic!("an open line")));
    }
    let lines: Vec<serde_json::Value> = seen
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let summary = lines
        .iter()
        .find(|line| line["command"] == "subscribe")
        .and_then(|line| line["id"].as_str())
        .unwrap_or_else(|| panic!("a summary subscribe: {lines:?}"))
        .to_owned();
    while events.try_recv().is_ok() {}
    block.store(true, Ordering::SeqCst);
    let ack = Line::Session({
        crate::app::testkit::envelope_with_metadata(
            contract::events::EventKind::CommandAccepted,
            contract::SessionId(CHILD.to_owned()),
            0,
            None,
            None,
            None,
            [("command_id".to_owned(), serde_json::Value::String(summary))]
                .into_iter()
                .collect(),
        )
    });
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("short-child-root".to_owned())
        .spawn(move || {
            let mut lp = lp;
            let out = lp.step(Input::Hub(ack), &rx);
            done.send((lp, out)).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    let commands = socket_line(&mut reader).unwrap_or_else(|| panic!("commands after acceptance"));
    let commands: serde_json::Value = serde_json::from_str(&commands).unwrap_or_default();
    assert_eq!(commands["command"], "commands");
    let first = socket_line(&mut reader).unwrap_or_else(|| panic!("the child window read"));
    let first: serde_json::Value = serde_json::from_str(&first).unwrap_or_default();
    assert_eq!(first["command"], "history");
    assert_eq!(
        first["args"],
        json!({}),
        // docs/tui.md ("History and paging"): asks `history` with no
        // `from_seq` for the session's last lines.
        "the newest own window first"
    );
    let first_id = first["id"]
        .as_str()
        .unwrap_or_else(|| panic!("a history id"))
        .to_owned();
    let window = doors_window(&child, &json!({}));
    let mut answer = serde_json::to_value(super::line("command_accepted", None, None, json!({})))
        .unwrap_or_default();
    answer["payload"] = json!({"command_id": first_id, "result": {"lines": window}});
    let answer: contract::Envelope =
        serde_json::from_value(answer).unwrap_or_else(|err| panic!("an answer: {err}"));
    tx.send(Input::Hub(Line::Session(answer)))
        .unwrap_or_else(|err| panic!("answer: {err}"));
    // The child alone leaves the display short, so the read crosses the
    // seam before the first frame: the ancestor request goes out while
    // the flush still parks, proving the root precedes the draw.
    let second = socket_line(&mut reader).unwrap_or_else(|| panic!("the chain-root read"));
    let second: serde_json::Value = serde_json::from_str(&second).unwrap_or_default();
    assert_eq!(second["command"], "history");
    assert_eq!(
        second["args"],
        json!({"session_id": ROOT, "to_seq": point}),
        // docs/tui.md ("History and paging"): a run that reaches
        // `seq 0` short of the display crosses into its ancestors before
        // the first frame instead.
        "the chain-root request precedes the first frame"
    );
    let second_id = second["id"]
        .as_str()
        .unwrap_or_else(|| panic!("a count id"))
        .to_owned();
    let window = doors_window(&ancestor, &second["args"]);
    let mut answer = serde_json::to_value(super::line("command_accepted", None, None, json!({})))
        .unwrap_or_default();
    answer["payload"] = json!({"command_id": second_id, "result": {"lines": window}});
    let answer: contract::Envelope =
        serde_json::from_value(answer).unwrap_or_else(|err| panic!("an answer: {err}"));
    tx.send(Input::Hub(Line::Session(answer)))
        .unwrap_or_else(|err| panic!("answer: {err}"));
    // The crossed run now fills the display, so no third read goes out
    // before the frame: the parked flush reports with nothing further on
    // the socket.
    let wait = Deadline::after(DEADLINE);
    let first_frame = wait.recv_or_fail(&events, "the first frame");
    assert!(first_frame.starts_with("frame\n"), "{first_frame:?}");
    assert_eq!(
        wait.recv_or_fail(&events, "the parked first flush"),
        "frame-enter"
    );
    reader
        .get_mut()
        .set_nonblocking(true)
        .unwrap_or_else(|err| panic!("non-blocking: {err}"));
    assert!(
        socket_line(&mut reader).is_none(),
        "a hub command went out after the root but before the first frame drew"
    );
    reader
        .get_mut()
        .set_nonblocking(false)
        .unwrap_or_else(|err| panic!("blocking: {err}"));
    assert!(
        first_frame.contains("▣ completed"),
        // docs/tui.md ("History and paging"): the first frame
        // draws the preview.
        "the root supplies the fill: {first_frame}"
    );
    assert!(
        first_frame.contains("child prompt"),
        // docs/tui.md ("History and paging"): the first frame
        // draws the preview.
        "the child remains visible: {first_frame}"
    );
    block.store(false, Ordering::SeqCst);
    release_tx
        .send(())
        .unwrap_or_else(|err| panic!("release: {err}"));
    let raise = socket_line(&mut reader).unwrap_or_else(|| panic!("the raise"));
    let raise: serde_json::Value = serde_json::from_str(&raise).unwrap_or_default();
    assert_eq!(raise["command"], "subscribe");
    assert_eq!(
        raise["args"],
        json!({"level": "full"}),
        // docs/tui.md ("History and paging"): the terminal then raises
        // the subscription to `full`.
        "the raise follows the root-filled frame"
    );
    let (lp, out) = Deadline::after(DEADLINE).recv_or_fail(&finished, "the worker's step");
    assert_eq!((out).expect("event loop result succeeds"), None);
    let mut joint = crate::window::Pages::new(60);
    for line in ancestor.iter().chain(&child) {
        joint.apply(line);
    }
    assert_eq!(
        lp.app.scroll().1,
        joint.index().total(),
        // docs/tui.md ("History and paging"): after the frame the
        // terminal reads older windows to the chain root, carrying ancestor
        // runs above the preview for the joint total.
        "the joint total spans the chain"
    );
    let pages = lp.app.pages();
    let held: Vec<(String, u64, u64)> = pages
        .index()
        .pages()
        .iter()
        .filter(|page| page.lines > 0)
        .map(|page| (page.session.0.clone(), page.first_seq.0, page.last_seq.0))
        .collect();
    assert!(
        held.iter()
            .any(|(session, first, last)| session == ROOT && *first == 0 && *last == point),
        // docs/tui.md ("History and paging"): a dropped ancestor
        // page loads again with `history` under its `session_id`.
        "the ancestor stays paged under its session: {held:?}"
    );
}

/// The first frame draws the own-log screen before any ancestor count
/// request and before the `full` raise: the own window fills the
/// display, so the frame shows the child's last page without waiting
/// for the ancestor; the ancestor count follows the frame, and the
/// raise goes last with the joint total exact.
#[test]
fn the_first_frame_draws_before_the_ancestor_count_and_the_raise() {
    use std::sync::atomic::{AtomicBool, Ordering};
    const ROOT: &str = "s_arrrrrrrrrrrrrr";
    const CHILD: &str = "s_aaaaaaaaaaaaaaaa";
    let mut root_seq = 1u64;
    let mut ancestor = vec![started(ROOT, None)];
    ancestor.extend(segment_turns(ROOT, "root reply", 100, 3, &mut root_seq));
    let point = root_seq - 1;
    let mut child_seq = 1u64;
    let mut child = vec![started(CHILD, Some((ROOT, point)))];
    child.extend(segment_turns(CHILD, "child reply", 200, 30, &mut child_seq));
    assert!(child.len() <= 256, "the own run fits one window");
    let mut app = crate::app::App::new(std::path::PathBuf::from("/w"));
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: std::path::PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        };
        test_value.hover = false;
        test_value.version = "0.0.1".to_owned();
        test_value.model = None;
        test_value.thinking = None;
        test_value.logo_glyph = "⌇".to_owned();
        test_value.keys = crate::KeysSetup::default();
        test_value.rail_share = 15.0;
        test_value.panel_share = 21.0;
        test_value.panel_cards = Vec::new();
        test_value.open_at = crate::OpenAt::Session(contract::SessionId(CHILD.to_owned()), None);
        test_value
    });
    app.set_size(60, 12);
    let (events_tx, events) = mpsc::channel();
    let block = std::sync::Arc::new(AtomicBool::new(false));
    let (release_tx, release) = mpsc::channel();
    let backend = RecordBackend {
        inner: ratatui::backend::TestBackend::new(60, 12),
        events: events_tx,
        block: std::sync::Arc::clone(&block),
        release,
    };
    let screen = super::Screen::new(backend, 60, 12).unwrap_or_else(|err| panic!("screen: {err}"));
    let mut lp = super::super::Loop::for_test(app, screen);
    lp.hover = false;
    let (ours, theirs) = pair();
    theirs
        .set_read_timeout(Some(DEADLINE))
        .unwrap_or_else(|err| panic!("timeout: {err}"));
    let mut reader = std::io::BufReader::new(theirs);
    let socket_line = |reader: &mut std::io::BufReader<UnixStream>| {
        let mut text = String::new();
        match std::io::BufRead::read_line(reader, &mut text) {
            Ok(0) => panic!("the hub hung up"),
            Ok(_) => Some(text),
            Err(_) => None,
        }
    };
    let (tx, rx) = mpsc::channel();
    assert_eq!(
        (lp.step(Input::Connected(ours, hello()), &rx)).expect("event loop result succeeds"),
        None
    );
    // The launch open's lines: feed, recent and the summary subscribe.
    let mut seen = Vec::new();
    for _ in 0..3 {
        seen.push(socket_line(&mut reader).unwrap_or_else(|| panic!("an open line")));
    }
    let lines: Vec<serde_json::Value> = seen
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    let summary = lines
        .iter()
        .find(|line| line["command"] == "subscribe")
        .and_then(|line| line["id"].as_str())
        .unwrap_or_else(|| panic!("a summary subscribe: {lines:?}"))
        .to_owned();
    while events.try_recv().is_ok() {}
    // The own window fills the display on its own segment.
    let height = lp.app.conversation_height();
    let mut filled = crate::window::Pages::new(60);
    for line in doors_window(&child, &json!({})) {
        filled.apply(&line);
    }
    assert!(
        filled.index().total() >= height,
        // docs/tui.md ("History and paging"): older own-segment windows until the preview fills.
        "the own window fills the screen"
    );
    // Acking the summary starts the tail read on a worker; the first
    // frame parks in its flush once the preview installs.
    block.store(true, Ordering::SeqCst);
    let ack = Line::Session({
        crate::app::testkit::envelope_with_metadata(
            contract::events::EventKind::CommandAccepted,
            contract::SessionId(CHILD.to_owned()),
            0,
            None,
            None,
            None,
            [("command_id".to_owned(), serde_json::Value::String(summary))]
                .into_iter()
                .collect(),
        )
    });
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("first-frame".to_owned())
        .spawn(move || {
            let mut lp = lp;
            let out = lp.step(Input::Hub(ack), &rx);
            done.send((lp, out)).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    let commands = socket_line(&mut reader).unwrap_or_else(|| panic!("commands after acceptance"));
    let commands: serde_json::Value = serde_json::from_str(&commands).unwrap_or_default();
    assert_eq!(commands["command"], "commands");
    let read = socket_line(&mut reader).unwrap_or_else(|| panic!("the tail read"));
    let read: serde_json::Value = serde_json::from_str(&read).unwrap_or_default();
    assert_eq!(read["command"], "history");
    // docs/tui.md ("History and paging"): asks history with no from_seq for the last lines.
    assert_eq!(read["args"], json!({}), "the newest own window first");
    let history = read["id"]
        .as_str()
        .unwrap_or_else(|| panic!("a history id"))
        .to_owned();
    let window = doors_window(&child, &json!({}));
    let mut answer = serde_json::to_value(super::line("command_accepted", None, None, json!({})))
        .unwrap_or_default();
    answer["payload"] = json!({"command_id": history, "result": {"lines": window}});
    let answer: contract::Envelope =
        serde_json::from_value(answer).unwrap_or_else(|err| panic!("an answer: {err}"));
    tx.send(Input::Hub(Line::Session(answer)))
        .unwrap_or_else(|err| panic!("answer: {err}"));
    // The first frame draws before any ancestor read: the parked flush
    // reports, while any hub command on the socket fails: the ancestor
    // count and the raise both follow the frame.
    // docs/tui.md ("History and paging"): the first frame draws
    // the preview before the ancestor count and the raise.
    let wait = Deadline::after(DEADLINE);
    let first = wait.recv_or_fail(&events, "the first frame");
    assert!(first.starts_with("frame\n"), "{first:?}");
    assert_eq!(
        wait.recv_or_fail(&events, "the parked first flush"),
        "frame-enter"
    );
    // While the flush parks, no hub command goes out: the socket reads
    // non-blocking and finds none.
    reader
        .get_mut()
        .set_nonblocking(true)
        .unwrap_or_else(|err| panic!("non-blocking: {err}"));
    assert!(
        socket_line(&mut reader).is_none(),
        "a hub command went out before the first frame drew"
    );
    reader
        .get_mut()
        .set_nonblocking(false)
        .unwrap_or_else(|err| panic!("blocking: {err}"));
    // docs/tui.md ("History and paging"): the first frame draws the preview.
    assert!(
        first.contains("child reply 29"),
        "the first frame shows the child's last page: {first}"
    );
    // One release: the frame finishes, the ancestor count follows it,
    // and the raise goes last.
    block.store(false, Ordering::SeqCst);
    release_tx
        .send(())
        .unwrap_or_else(|err| panic!("release: {err}"));
    let count = socket_line(&mut reader).unwrap_or_else(|| panic!("the ancestor count"));
    let count: serde_json::Value = serde_json::from_str(&count).unwrap_or_default();
    assert_eq!(count["command"], "history");
    assert_eq!(
        count["args"],
        json!({"session_id": ROOT, "to_seq": point}),
        // docs/tui.md ("History and paging"): after the frame, older windows and ancestors for the joint total.
        "the ancestor count follows the frame"
    );
    let count_id = count["id"]
        .as_str()
        .unwrap_or_else(|| panic!("a count id"))
        .to_owned();
    let window = doors_window(&ancestor, &count["args"]);
    let mut answer = serde_json::to_value(super::line("command_accepted", None, None, json!({})))
        .unwrap_or_default();
    answer["payload"] = json!({"command_id": count_id, "result": {"lines": window}});
    let answer: contract::Envelope =
        serde_json::from_value(answer).unwrap_or_else(|err| panic!("an answer: {err}"));
    tx.send(Input::Hub(Line::Session(answer)))
        .unwrap_or_else(|err| panic!("answer: {err}"));
    let raise = socket_line(&mut reader).unwrap_or_else(|| panic!("the raise"));
    let raise: serde_json::Value = serde_json::from_str(&raise).unwrap_or_default();
    assert_eq!(raise["command"], "subscribe");
    assert_eq!(
        raise["args"],
        json!({"level": "full"}),
        // docs/tui.md ("History and paging"): then raises the subscription to full.
        "the raise follows the count"
    );
    let (lp, out) = Deadline::after(DEADLINE).recv_or_fail(&finished, "the worker's step");
    assert_eq!((out).expect("event loop result succeeds"), None);
    // The ancestor count is included: the joint total spans the chain,
    // and the ancestor stays paged under its own session.
    let mut joint = crate::window::Pages::new(60);
    for line in ancestor.iter().chain(&child) {
        joint.apply(line);
    }
    assert_eq!(
        lp.app.scroll().1,
        joint.index().total(),
        // docs/tui.md ("History and paging"): count carries ancestor runs above the preview for the joint total.
        "the joint total spans the chain"
    );
    let pages = lp.app.pages();
    // The ancestor stays paged under its own session, before the own
    // run: the index carries both runs whether or not the window since
    // trimmed the ancestor's pages out of the frame.
    let held: Vec<(String, u64, u64)> = pages
        .index()
        .pages()
        .iter()
        .filter(|page| page.lines > 0)
        .map(|page| (page.session.0.clone(), page.first_seq.0, page.last_seq.0))
        .collect();
    assert!(
        held.iter()
            .any(|(session, first, last)| session == ROOT && *first == 0 && *last == point),
        // docs/tui.md ("History and paging"): chain as one history, ancestor pages under its session.
        "the ancestor stays paged under its session: {held:?}"
    );
    assert!(
        held.iter()
            .take_while(|(session, _, _)| session == ROOT)
            .count()
            > 0
            && held
                .iter()
                .skip_while(|(session, _, _)| session == ROOT)
                .all(|(session, _, _)| session == CHILD),
        // docs/tui.md ("History and paging"): chain as one history, ancestors before the own run.
        "ancestors first, then the own run: {held:?}"
    );
}

/// The history wait's bound in milliseconds, beside the production
/// constant it pins.
const WAIT_MS: u64 = 10_000;

/// The wait's deadline from the fake clock's origin: the clock moves
/// only when the test moves it, so a wait that starts before the first
/// move starts at the origin.
fn wait_deadline(clock: &FakeClock) -> std::time::Instant {
    clock
        .origin()
        .checked_add(super::super::hub::HISTORY_WAIT)
        .expect("10 s past the origin")
}

/// Reads one JSON command the loop wrote to the hub's end, within
/// [`DEADLINE`]: the write precedes the wait, so the line is already
/// buffered once the writer runs.
fn read_command(mut theirs: &UnixStream) -> serde_json::Value {
    let wait = Deadline::after(DEADLINE);
    let mut bytes = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match theirs.read(&mut byte) {
            Ok(0) => panic!("the hub's end closed before the command arrived"),
            Ok(_) => {
                bytes.extend_from_slice(&byte);
                if byte == *b"\n" {
                    break;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if wait.left().is_zero() {
                    panic!("waited {DEADLINE:?} for the history command");
                }
                std::thread::yield_now();
            }
            Err(error) => panic!("the hub's read failed: {error}"),
        }
    }
    serde_json::from_slice(&bytes).unwrap_or_else(|err| panic!("decode: {err}"))
}

/// Handles stashed terminal bytes the way the loop does short of the
/// frame: parsed with the real parser, each event applied to the app,
/// and a prompt the app sends dropped on the hung-up stream, as the
/// loop's event handling does with no connection.
fn press(lp: &mut super::super::Loop<ratatui::backend::TestBackend>, bytes: &[u8]) {
    use crate::app::Effect;
    use crate::keys::{Event, Parser};
    let now = lp.clock.now();
    for event in Parser::default().feed(bytes) {
        let effect = match event {
            Event::Stroke(stroke) => lp.app.on_press(stroke, now),
            Event::Key(key) => lp.app.on_key(key, now),
            Event::Edit(edit) => lp.app.on_edit(edit),
            Event::Mouse(_) | Event::Reply(_) | Event::Focus(_) => {
                panic!("a typed key parses to a stroke, key or edit")
            }
        };
        if let Effect::Send(lines) = effect {
            assert!(lp.hub.send(&lines, &mut lp.app).is_none());
        } else if !matches!(effect, Effect::None) {
            panic!("a typed key sends at most its prompt");
        }
    }
}

/// Runs the wait for command `a_1` on a thread of its own and hands the
/// loop back with it, so a wait that never ends fails on the
/// [`DEADLINE`] below instead of hanging the suite.
fn wait_on(
    mut lp: super::super::Loop<ratatui::backend::TestBackend>,
    rx: mpsc::Receiver<Input>,
    frame_deadline: Option<std::time::Instant>,
) -> mpsc::Receiver<Finished> {
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("attach-history-wait".to_owned())
        .spawn(move || {
            let target = lp.app.session().cloned().expect("attached");
            let result = lp.hub.answer(
                &rx,
                "a_1",
                &target,
                &mut lp.app,
                &lp.tick,
                lp.clock.as_ref(),
                frame_deadline,
            );
            done.send((result, lp, rx)).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    finished
}

/// The wait's result, the loop back, and its channel back.
type Finished = (
    Result<super::super::hub::Answer, String>,
    super::super::Loop<ratatui::backend::TestBackend>,
    mpsc::Receiver<Input>,
);

/// A hub that holds the connection and drops the `history` command: once
/// the injected clock passes 10 seconds the wait ends as a lost
/// connection, and a key pressed during the wait is handled after it.
#[test]
fn a_silent_hub_ends_the_history_wait_as_a_lost_connection() {
    use contract::Seq;
    let (mut lp, mut theirs, tx, rx) = opened();
    theirs
        .set_nonblocking(true)
        .unwrap_or_else(|err| panic!("nonblocking: {err}"));
    let clock = FakeClock::new();
    lp.clock = clock.clone();
    let shared: Arc<dyn Clock> = clock.clone();
    // Our reader turns the wait's hang-up into `Disconnected`, the way
    // the loop's reader does.
    let end = lp
        .hub
        .stream()
        .and_then(|stream| stream.try_clone().ok())
        .expect("the loop holds the stream");
    let feed = Feed::new(tx.clone(), lp.hub.credits());
    let (_reader, reader_done) = spawn_reader(end, feed);
    // The ticker runs on the fake clock, and the fetch waits on a
    // thread of its own, handing the loop back.
    lp.tick
        .start(shared, tx.clone())
        .unwrap_or_else(|err| panic!("tick start: {err}"));
    let deadline = wait_deadline(&clock);
    let session = lp.app.session().cloned().expect("attached");
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("attach-silent-hub".to_owned())
        .spawn(move || {
            let result = lp.hub.fetch(
                &rx,
                &session,
                &(Seq(0)..=Seq(5)),
                &mut lp.app,
                &lp.tick,
                lp.clock.as_ref(),
                None,
            );
            done.send((result, lp, rx)).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    // The write precedes the wait: the command is already buffered, and
    // the parked ticker proves the wait armed its deadline.
    let command = read_command(&theirs);
    assert_eq!(command["command"], "history");
    assert!(
        clock.await_parked(deadline, Deadline::after(DEADLINE)),
        "waited {DEADLINE:?} for the ticker to park at the wait's deadline"
    );
    // Before the deadline nothing ends: the wait holds past 9.999 s.
    assert!(matches!(
        finished.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    tx.send(Input::Bytes(b"x".to_vec()))
        .unwrap_or_else(|err| panic!("send: {err}"));
    clock.advance_when_parked(
        Some(deadline),
        None,
        Duration::from_millis(WAIT_MS - 1),
        &Deadline::after(DEADLINE),
    );
    assert!(matches!(
        finished.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    clock.advance_when_parked(
        Some(deadline),
        None,
        Duration::from_millis(1),
        &Deadline::after(DEADLINE),
    );
    let (result, mut lp, rx) = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the history wait to end: {err}"));
    assert_eq!(result, Err(super::super::hub::LOST.to_owned()));
    assert!(!lp.hub.has_stream(), "the expired wait hangs up");
    // The hang-up ends our reader, whose `Disconnected` reconnects like
    // any other lost connection.
    Deadline::after(DEADLINE)
        .recv(&reader_done)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the reader to end: {err}"));
    // The key may have reached the wait before the clock moved, ending
    // the wait on the tick, or after, ending it on the key with the tick
    // still queued: either way the stash and the loss match, so drain to
    // the disconnect, acking a stray tick. One deadline for the whole
    // drain (`docs/testing.md`, "Waits and timeouts"): a fresh deadline
    // per receive would keep resetting the wait.
    let drain = Deadline::after(DEADLINE);
    loop {
        match drain.recv(&rx) {
            Ok(Input::Disconnected) => {
                lp.hub.on_disconnected(&mut lp.app);
                break;
            }
            Ok(Input::Tick) => lp.tick.ack(),
            Ok(_) => panic!("the hang-up reads as a disconnect"),
            Err(error) => panic!("waited {DEADLINE:?} for the disconnect: {error}"),
        }
    }
    // The loss reconnects as after a disconnect (`docs/tui.md`, "History and paging", and "A dropped connection" for the banner and the
    // draft staying).
    assert_eq!(
        lp.app.banner().as_deref(),
        Some("Connection lost · reconnecting (attempt 1)…")
    );
    // The key pressed during the wait waits stashed (`docs/tui.md`, "History and paging": stashed lines fold in order): every stashed
    // line is that key, however many the wait held — no count, just
    // what the wait held.
    assert!(
        lp.hub
            .stashed()
            .iter()
            .all(|input| matches!(input, Input::Bytes(bytes) if bytes.as_slice() == b"x")),
        "the wait stashed only the key pressed during it"
    );
    let Some(first) = lp.hub.take_batch(&rx) else {
        panic!("the stashed key");
    };
    for input in first {
        if let Input::Bytes(bytes) = input {
            press(&mut lp, &bytes);
        } else {
            panic!("the stash holds only the key");
        }
    }
    assert_eq!(lp.app.draft(), "x");
    // Enter while disconnected sends no prompt on the old connection:
    // the hub's end stays silent, or reads its end when every end but
    // it has closed.
    press(&mut lp, b"\r");
    let mut byte = [0u8; 1];
    match theirs.read(&mut byte) {
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
        Ok(0) => {}
        Ok(_) => panic!("Enter wrote on the hung-up stream"),
        Err(error) => panic!("the hub's read failed: {error}"),
    }
}

/// Starts the loop's ticker on the fake clock: the thread sending its
/// ticks to the wait's channel.
fn start_tick(
    lp: &mut super::super::Loop<ratatui::backend::TestBackend>,
    clock: Arc<FakeClock>,
    tx: &mpsc::Sender<Input>,
) {
    let shared: Arc<dyn Clock> = clock;
    lp.tick
        .start(shared, tx.clone())
        .unwrap_or_else(|err| panic!("tick start: {err}"));
}

/// An answer handled just before the deadline draws: 9.999 s into the
/// wait the ticker stays quiet and the lines return with no hang-up.
#[test]
fn an_answer_just_before_the_deadline_draws() {
    let (mut lp, _theirs, tx, rx) = opened();
    let clock = FakeClock::new();
    lp.clock = clock.clone();
    start_tick(&mut lp, clock.clone(), &tx);
    let deadline = wait_deadline(&clock);
    let want = vec![replay(1000), replay(1001)];
    let finished = wait_on(lp, rx, None);
    assert!(
        clock.await_parked(deadline, Deadline::after(DEADLINE)),
        "waited {DEADLINE:?} for the ticker to park at the wait's deadline"
    );
    clock.advance_when_parked(
        Some(deadline),
        None,
        Duration::from_millis(WAIT_MS - 1),
        &Deadline::after(DEADLINE),
    );
    tx.send(Input::Hub(Line::Session(command_answer(
        "a_1",
        want.clone(),
    ))))
    .unwrap_or_else(|err| panic!("send: {err}"));
    let (result, lp, rx) = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the history wait to end: {err}"));
    assert_eq!(result, Ok(super::super::hub::Answer::Lines(want)));
    assert!(lp.hub.has_stream(), "no hang-up before the deadline");
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
}

/// An answer handled exactly at the deadline ends the wait as lost: the
/// deadline wins, and the matching answer waits stashed.
#[test]
fn an_answer_at_the_deadline_is_stashed_and_lost() {
    let (mut lp, _theirs, tx, rx) = opened();
    let clock = FakeClock::new();
    lp.clock = clock.clone();
    // The ticker stays idle: its arm only records, and no tick ever
    // arrives, so the answer below is what the wait receives.
    let ticker = lp.tick.ticker();
    let deadline = wait_deadline(&clock);
    let want = vec![replay(1000)];
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("attach-late-answer".to_owned())
        .spawn(move || {
            let mut lp = lp;
            let target = lp.app.session().cloned().expect("attached");
            let result = lp.hub.answer(
                &rx,
                "a_1",
                &target,
                &mut lp.app,
                &lp.tick,
                lp.clock.as_ref(),
                None,
            );
            done.send((result, lp)).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    // The recorded arm proves the wait started at the origin: nothing
    // moved the clock, so its deadline is the expected one.
    let wait = Deadline::after(DEADLINE);
    while ticker.armed() != Some(deadline) {
        if wait.left().is_zero() {
            panic!("waited {DEADLINE:?} for the wait to arm its deadline");
        }
        std::thread::yield_now();
    }
    // No code under test waits on the clock here: the ticker stays idle
    // and hub::answer blocks on rx.recv (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(super::super::hub::HISTORY_WAIT);
    // The channel is empty, so the receive below unblocks only after
    // this send, which is after the clock moves.
    tx.send(Input::Hub(Line::Session(command_answer("a_1", want))))
        .unwrap_or_else(|err| panic!("send: {err}"));
    let (result, lp) = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the history wait to end: {err}"));
    assert_eq!(result, Err(super::super::hub::LOST.to_owned()));
    assert!(!lp.hub.has_stream(), "the expired wait hangs up");
    // The input at the deadline waits for after the loss (`docs/tui.md`, "History and paging": stashed lines fold in order): the matching
    // answer is among what the wait held, however many lines that is.
    assert!(
        lp.hub
            .stashed()
            .iter()
            .any(|input| matches!(input, Input::Hub(Line::Session(line)) if answers(line, "a_1"))),
        "the matching answer waits stashed"
    );
}

/// At the deadline the tick ends the wait: a matching answer sent after
/// stays queued, never stashed, and the stream hangs up.
#[test]
fn a_tick_at_the_deadline_ends_the_wait_before_a_late_answer() {
    let (mut lp, _theirs, tx, rx) = opened();
    let clock = FakeClock::new();
    lp.clock = clock.clone();
    start_tick(&mut lp, clock.clone(), &tx);
    let deadline = wait_deadline(&clock);
    let finished = wait_on(lp, rx, None);
    assert!(
        clock.await_parked(deadline, Deadline::after(DEADLINE)),
        "waited {DEADLINE:?} for the ticker to park at the wait's deadline"
    );
    clock.advance_when_parked(
        Some(deadline),
        None,
        super::super::hub::HISTORY_WAIT,
        &Deadline::after(DEADLINE),
    );
    let (result, lp, rx) = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the history wait to end: {err}"));
    assert_eq!(result, Err(super::super::hub::LOST.to_owned()));
    assert!(!lp.hub.has_stream(), "the expired wait hangs up");
    // The wait already ended on the tick: the late answer stays queued.
    tx.send(Input::Hub(Line::Session(command_answer(
        "a_1",
        vec![replay(1000)],
    ))))
    .unwrap_or_else(|err| panic!("send: {err}"));
    assert!(matches!(rx.try_recv(), Ok(Input::Hub(_))));
}

/// A frame deadline earlier than the wait's wakes the wait first: its
/// tick is acked, the wait holds, and the answer draws.
#[test]
fn a_frame_tick_during_the_wait_is_acked_and_the_answer_draws() {
    let (mut lp, _theirs, tx, rx) = opened();
    let clock = FakeClock::new();
    lp.clock = clock.clone();
    start_tick(&mut lp, clock.clone(), &tx);
    let frame = clock
        .origin()
        .checked_add(Duration::from_millis(120))
        .expect("a frame past the origin");
    let want = vec![replay(1000)];
    let finished = wait_on(lp, rx, Some(frame));
    // The wait arms the earlier deadline: the ticker parks at the
    // frame's, not the wait's.
    assert!(
        clock.await_parked(frame, Deadline::after(DEADLINE)),
        "waited {DEADLINE:?} for the ticker to park at the frame's deadline"
    );
    let mark = clock.advance_when_parked(
        Some(frame),
        None,
        Duration::from_millis(120),
        &Deadline::after(DEADLINE),
    );
    // The re-arm proves the tick was received and acked before the
    // answer is sent: the wait holds at its own deadline again, so the
    // answer cannot win the race.
    let deadline = wait_deadline(&clock);
    assert!(
        clock.await_parked_since(&mark, Some(deadline), Deadline::after(DEADLINE)),
        "waited {DEADLINE:?} for the ticker to re-park at the wait's deadline after the tick"
    );
    tx.send(Input::Hub(Line::Session(command_answer(
        "a_1",
        want.clone(),
    ))))
    .unwrap_or_else(|err| panic!("send: {err}"));
    let (result, lp, rx) = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the history wait to end: {err}"));
    assert_eq!(result, Ok(super::super::hub::Answer::Lines(want)));
    assert!(lp.hub.has_stream(), "no hang-up before the deadline");
    // Acked means acked: with no tick out, a deadline already past
    // sends at once.
    lp.tick.arm(Some(clock.origin()));
    assert!(matches!(
        Deadline::after(DEADLINE)
            .recv(&rx)
            .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the next tick: {err}")),
        Input::Tick
    ));
}

/// After a frame tick the wait still ends at its own deadline: the ack
/// re-arms the wait, and silence past 10 s loses the connection.
#[test]
fn after_a_frame_tick_the_wait_still_ends_at_its_deadline() {
    let (mut lp, _theirs, tx, rx) = opened();
    let clock = FakeClock::new();
    lp.clock = clock.clone();
    start_tick(&mut lp, clock.clone(), &tx);
    let frame = clock
        .origin()
        .checked_add(Duration::from_millis(120))
        .expect("a frame past the origin");
    let finished = wait_on(lp, rx, Some(frame));
    assert!(
        clock.await_parked(frame, Deadline::after(DEADLINE)),
        "waited {DEADLINE:?} for the ticker to park at the frame's deadline"
    );
    let mark = clock.advance_when_parked(
        Some(frame),
        None,
        Duration::from_millis(120),
        &Deadline::after(DEADLINE),
    );
    // The ack re-arms the wait: the ticker parks at its deadline again
    // before the clock moves on.
    let deadline = wait_deadline(&clock);
    assert!(
        clock.await_parked_since(&mark, Some(deadline), Deadline::after(DEADLINE)),
        "waited {DEADLINE:?} for the ticker to park at the wait's deadline again"
    );
    clock.advance_when_parked(
        Some(deadline),
        None,
        super::super::hub::HISTORY_WAIT
            .checked_sub(Duration::from_millis(120))
            .expect("within the wait"),
        &Deadline::after(DEADLINE),
    );
    let (result, lp, _) = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the history wait to end: {err}"));
    assert_eq!(result, Err(super::super::hub::LOST.to_owned()));
    assert!(!lp.hub.has_stream(), "the expired wait hangs up");
}

/// A blocked hub write ends in its configured timeout, not forever: the
/// shared helper with a short limit fails a write on a full stream
/// within [`DEADLINE`]. The write runs on a thread of its own, so a
/// timeout that never comes fails here instead of hanging the suite.
#[test]
fn a_blocked_hub_write_ends_in_its_timeout() {
    let (mut ours, theirs) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    // Fill the stream's buffer with the reader holding its end and
    // reading nothing: every further write blocks.
    ours.set_nonblocking(true)
        .unwrap_or_else(|err| panic!("nonblocking: {err}"));
    let chunk = vec![b'x'; 65536];
    loop {
        match ours.write_all(&chunk) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(error) => panic!("the fill failed: {error}"),
        }
    }
    // Blocking again: without the timeout below this write never ends.
    ours.set_nonblocking(false)
        .unwrap_or_else(|err| panic!("blocking: {err}"));
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("attach-write-timeout".to_owned())
        .spawn(move || {
            let result = ours
                .set_write_timeout(Some(Duration::from_millis(100)))
                .and_then(|()| crate::link::write_line(&ours, &"x".repeat(65536)));
            done.send(result.map_err(|error| error.kind()))
                .unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    // An expired send timeout reads back as a blocked write would: the
    // kernel reports no buffer, never a success.
    match Deadline::after(DEADLINE).recv(&finished) {
        Ok(Err(kind))
            if kind == std::io::ErrorKind::WouldBlock || kind == std::io::ErrorKind::TimedOut => {}
        Ok(Err(kind)) => panic!("the blocked write failed, but not with its timeout: {kind:?}"),
        Ok(Ok(())) => panic!("the blocked write succeeded on a full stream"),
        Err(error) => panic!("waited {DEADLINE:?} for the blocked write to end: {error}"),
    }
    drop(theirs);
}

/// Production adopts the stream with the wait's own bound: `store` sets
/// the shared 10 s timeout.
#[test]
fn store_sets_the_history_waits_write_timeout() {
    let (ours, _theirs) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    let mut hub = Connection::new(super::super::tests::idle_retry());
    hub.store(ours);
    assert!(hub.has_stream(), "the stream is adopted");
    let timeout = hub
        .stream()
        .expect("adopted")
        .write_timeout()
        .unwrap_or_else(|err| panic!("timeout: {err}"));
    assert_eq!(timeout, Some(super::super::hub::HISTORY_WAIT));
}

/// A write-timeout setup that fails closes the stream without adopting
/// it: the peer reads the end, and nothing is held.
#[test]
fn a_failed_write_timeout_setup_closes_without_adopting() {
    let (ours, mut theirs) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    theirs
        .set_nonblocking(true)
        .unwrap_or_else(|err| panic!("nonblocking: {err}"));
    let mut hub = Connection::new(super::super::tests::idle_retry());
    let adopted = hub.store_with(ours, |_| Err(std::io::Error::other("no timeout")));
    assert!(!adopted, "the failed stream is not adopted");
    assert!(!hub.has_stream(), "nothing is held");
    // The failed stream is closed: the peer reads its end at once.
    let mut byte = [0u8; 1];
    match theirs.read(&mut byte) {
        Ok(0) => {}
        Ok(_) => panic!("nothing was written on the failed stream"),
        Err(error) => panic!("the peer's read failed: {error}"),
    }
}

/// A frame deadline later than the wait's leaves the wait's first: the
/// ticker parks at 10 s, and silence past it loses the connection.
#[test]
fn a_later_frame_deadline_leaves_the_wait_deadline_first() {
    let (mut lp, _theirs, tx, rx) = opened();
    let clock = FakeClock::new();
    lp.clock = clock.clone();
    start_tick(&mut lp, clock.clone(), &tx);
    let deadline = wait_deadline(&clock);
    let frame = clock
        .origin()
        .checked_add(Duration::from_secs(30))
        .expect("a frame past the wait");
    let finished = wait_on(lp, rx, Some(frame));
    assert!(
        clock.await_parked(deadline, Deadline::after(DEADLINE)),
        "waited {DEADLINE:?} for the ticker to park at the wait's deadline"
    );
    clock.advance_when_parked(
        Some(deadline),
        None,
        super::super::hub::HISTORY_WAIT,
        &Deadline::after(DEADLINE),
    );
    let (result, lp, _) = Deadline::after(DEADLINE)
        .recv(&finished)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the history wait to end: {err}"));
    assert_eq!(result, Err(super::super::hub::LOST.to_owned()));
    assert!(!lp.hub.has_stream(), "the expired wait hangs up");
}

/// A due tail attempt without a stream discards its retained attach spans.
#[test]
fn attach_spans_are_discarded_when_the_due_tail_has_no_stream() {
    let home = fakes::TempDir::new("event-loop-attach-spans-no-stream");
    let session = "s_aaaaaaaaaaaaaaaa";
    let mut app = super::super::App::new(std::path::PathBuf::from("/w"));
    app.set_size(60, 12);
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: std::path::PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        };
        test_value.hover = true;
        test_value.version = "0.0.1".to_owned();
        test_value.open_at = crate::OpenAt::Session(contract::SessionId(session.to_owned()), None);
        test_value
    });
    let hello = contract::HubLine {
        kind: contract::HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    };
    let sent = app.on_line_inner(Line::Hub(hello));
    let summary = sent
        .iter()
        .find_map(|line| {
            let parsed: serde_json::Value = serde_json::from_str(line).ok()?;
            (parsed["command"] == "subscribe")
                .then(|| parsed["id"].as_str().map(str::to_owned))
                .flatten()
        })
        .unwrap_or_else(|| panic!("a summary subscribe among {sent:?}"));
    let accepted = {
        crate::app::testkit::envelope_with_metadata(
            contract::events::EventKind::CommandAccepted,
            contract::SessionId(session.to_owned()),
            0,
            None,
            None,
            None,
            json!({"command_id": summary})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        )
    };
    app.on_line_inner(Line::Session(accepted));

    let (mut lp, _) =
        super::super::tests::new_loop(ratatui::backend::TestBackend::new(60, 12), None);
    lp.app = app;
    let clock: Arc<dyn Clock> = FakeClock::new();
    let diag = Arc::new(diag::diag::Diag::new(
        home.path(),
        diag::diag::Process::Tui,
        diag::diag::Level::Debug,
        clock,
    ));
    lp.timing = crate::timing::Timing::new(diag);
    lp.timing.start_attach_setup();
    lp.timing.stop_attach_setup();
    lp.timing.start_attach_wait();
    lp.attached_frame = lp.timing.attached_frame();

    let (_tx, rx) = mpsc::channel();
    assert!(
        !lp.open_tail(&rx),
        "a due tail without a stream returns false"
    );
    let log = home
        .path()
        .join("logs")
        .join(format!("tui-{}.log", std::process::id()));
    assert!(
        !log.exists(),
        "the false attempt does not emit partial spans"
    );
    lp.timing.discard_attach_spans();
    crate::timing::discard(lp.attached_frame.take());
    assert!(
        !log.exists(),
        "discarding the parent writes no attach spans"
    );
}

/// A reopened tail install emits all child spans before the parent frame.
#[test]
fn attach_spans_are_emitted_at_a_reopened_install_draw() {
    let home = fakes::TempDir::new("event-loop-attach-spans-reopened");
    let session = "s_aaaaaaaaaaaaaaaa";
    let mut app = super::super::App::new(std::path::PathBuf::from("/w"));
    app.set_size(60, 12);
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: std::path::PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        };
        test_value.hover = true;
        test_value.version = "0.0.1".to_owned();
        test_value.open_at = crate::OpenAt::Session(contract::SessionId(session.to_owned()), None);
        test_value
    });
    let sent = app.on_line_inner(crate::app::testkit::hello());
    let summary = sent
        .iter()
        .find_map(|line| {
            let parsed: serde_json::Value = serde_json::from_str(line).ok()?;
            (parsed["command"] == "subscribe")
                .then(|| parsed["id"].as_str().map(str::to_owned))
                .flatten()
        })
        .unwrap_or_else(|| panic!("a summary subscribe among {sent:?}"));
    let accepted = {
        crate::app::testkit::envelope_with_metadata(
            contract::events::EventKind::CommandAccepted,
            contract::SessionId(session.to_owned()),
            0,
            None,
            None,
            None,
            json!({"command_id": summary})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        )
    };
    app.on_line_inner(Line::Session(accepted));

    let (mut lp, _) =
        super::super::tests::new_loop(ratatui::backend::TestBackend::new(60, 12), None);
    lp.app = app;
    let clock: Arc<dyn Clock> = FakeClock::new();
    let diag = Arc::new(diag::diag::Diag::new(
        home.path(),
        diag::diag::Process::Tui,
        diag::diag::Level::Debug,
        clock,
    ));
    lp.timing = crate::timing::Timing::new(diag);
    lp.timing.start_attach_setup();
    lp.timing.stop_attach_setup();
    lp.timing.start_attach_wait();
    lp.attached_frame = lp.timing.attached_frame();
    let (stream, _peer) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    lp.hub.store(stream);
    let (tx, rx) = mpsc::channel();
    for _ in 0..3 {
        tx.send(Input::Hub(Line::Hub(contract::HubLine {
            kind: contract::HubEventKind::StreamReopened,
            ts: 0,
            schema_version: contract::SCHEMA_VERSION,
            payload: json!({"session_id": session})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        })))
        .unwrap_or_else(|err| panic!("queue the reopening: {err}"));
    }
    drop(tx);
    assert_eq!(
        (lp.frame_inner(&rx)).expect("event loop result succeeds"),
        None,
        "the reopened install draws"
    );

    let path = home
        .path()
        .join("logs")
        .join(format!("tui-{}.log", std::process::id()));
    let text = std::fs::read_to_string(path).unwrap_or_else(|err| panic!("read timings: {err}"));
    let lines: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("parse timing: {err}")))
        .filter(|line: &serde_json::Value| {
            line["data"]["op"]
                .as_str()
                .is_some_and(|op| op.starts_with("tui.attach_") || op == "tui.attached_frame")
        })
        .collect();
    let ops: Vec<&str> = lines
        .iter()
        .map(|line| line["data"]["op"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        ops,
        [
            "tui.attach_setup",
            "tui.attach_wait",
            "tui.attach_tail",
            "tui.attach_prepare",
            "tui.attach_draw",
            "tui.attached_frame",
        ],
        "the child spans precede their parent: {lines:?}"
    );
    for (line, op) in lines.iter().zip(ops.clone()) {
        attach_span_tests::assert_span_wire(std::slice::from_ref(line), op);
    }
}

/// The attach spans' boundary and state-machine cases (`docs/state.md`, "What each part holds"), moved out of the production sources
/// (`docs/code-quality.md`, "Size"): the event-loop wiring from
/// `event_loop.rs` and the `Timing` state machine from `timing.rs`,
/// landed here as one set of cases. The two inline modules shared most
/// of their helpers, so the union keeps one copy of each.
mod attach_span_tests {
    use std::io::BufRead;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant, SystemTime};

    use contract::SessionId;
    use contract::clock::Clock;
    use fakes::clock::FakeClock;
    use ratatui::backend::TestBackend;

    use super::super::super::Loop;
    use super::super::super::tests::{DEADLINE, new_loop};
    use crate::Input;
    use crate::link::Line;
    use crate::timing::Timing;

    /// The session every attach test opens.
    const SESSION: &str = "s_aaaaaaaaaaaaaaaa";
    const ATTACH_TIMINGS: [&str; 6] = [
        "tui.attach_setup",
        "tui.attach_wait",
        "tui.attach_tail",
        "tui.attach_prepare",
        "tui.attach_draw",
        "tui.attached_frame",
    ];

    /// A clock stepping 20 ms on every monotonic read, so each stamped
    /// boundary lands on its own instant with no sleep.
    struct StepClock {
        base: Instant,
        reads: AtomicU64,
    }

    impl StepClock {
        fn stepped() -> Arc<Self> {
            Arc::new(Self {
                base: FakeClock::new().now(),
                reads: AtomicU64::new(0),
            })
        }
    }

    impl Clock for StepClock {
        fn now(&self) -> Instant {
            let read = self.reads.fetch_add(1, Ordering::SeqCst);
            self.base + Duration::from_millis(20) * u32::try_from(read).unwrap_or(u32::MAX)
        }

        fn wall(&self) -> SystemTime {
            SystemTime::UNIX_EPOCH
        }

        fn sleep(&self, _d: Duration) {}

        fn wait_until(&self, _until: Option<Instant>, _wait: &mut dyn FnMut(Option<Duration>)) {}

        fn subscribe(&self, _waker: std::sync::Weak<dyn contract::clock::Wake>) {}
    }

    /// A debug writer in `home` on the stepping clock.
    fn debug_diag(home: &std::path::Path) -> Arc<diag::diag::Diag> {
        let clock: Arc<dyn Clock> = StepClock::stepped();
        Arc::new(diag::diag::Diag::new(
            home,
            diag::diag::Process::Tui,
            diag::diag::Level::Debug,
            clock,
        ))
    }

    /// A debug writer in `home` on the stepping clock, with the timing
    /// state sharing it: every timer start and stop reads the steps.
    fn debug_timing(home: &std::path::Path) -> Timing {
        Timing::new(debug_diag(home))
    }

    /// Every `op_timing` line in the process's diagnostic file, in file
    /// order; none when nothing was ever emitted there.
    fn op_lines(home: &std::path::Path) -> Vec<serde_json::Value> {
        let path = home
            .join("logs")
            .join(format!("tui-{}.log", std::process::id()));
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Vec::new();
        };
        text.lines()
            .map(|line| {
                serde_json::from_str(line).unwrap_or_else(|err| panic!("a line parses: {err}"))
            })
            .collect()
    }

    /// Only the five spans and their parent, excluding other terminal
    /// timings that share the diagnostic file.
    fn attach_op_lines(home: &std::path::Path) -> Vec<serde_json::Value> {
        op_lines(home)
            .into_iter()
            .filter(|line| {
                ATTACH_TIMINGS.contains(&line["data"]["op"].as_str().unwrap_or_default())
            })
            .collect()
    }

    /// The wire promise on one attach span line: the keys `op` and `ms`
    /// with an unsigned whole `ms`, on the terminal's debug line. An
    /// `alloc-stats` build adds the documented `alloc_bytes`, `allocs`
    /// and `live_delta_bytes` fields (`docs/performance.md`), so the
    /// assertion allows exactly those documented extras and nothing
    /// else. A default build still pins the two-key set: any third key
    /// fails here. (`tui` carries no `alloc-stats` feature, so no
    /// `cfg(feature)` gate can distinguish the builds here; the
    /// documented-key subset keeps both builds green.)
    #[track_caller]
    pub(super) fn assert_span_wire(lines: &[serde_json::Value], op: &str) {
        assert_eq!(lines.len(), 1, "one {op} line: {lines:?}");
        let line = &lines[0];
        assert_eq!(line["code"], "op_timing", "{line}");
        assert_eq!(line["level"], "debug", "{line}");
        assert_eq!(line["process"], "tui", "{line}");
        assert!(line.get("session_id").is_none(), "{line}");
        assert_eq!(line["message"], "An operation ended.", "{line}");
        assert_eq!(line["data"]["op"], op, "{line}");
        assert!(line["data"]["ms"].as_u64().is_some(), "{line}");
        let data = line["data"].as_object().expect("data is an object");
        for key in data.keys() {
            assert!(
                ["ms", "op", "alloc_bytes", "allocs", "live_delta_bytes"].contains(&key.as_str()),
                "only documented wire keys: {line}"
            );
        }
    }

    /// An app launched to resume the session, on home: the order every
    /// home test already builds.
    fn launch_app() -> crate::app::App {
        let mut app = crate::app::App::new(std::path::PathBuf::from("/w"));
        app.set_home({
            let mut test_value = crate::app::testkit::launch();
            test_value.hover = false;
            test_value.version = String::new();
            test_value.model = None;
            test_value.logo_glyph = String::new();
            test_value.rail_share = 0.0;
            test_value.panel_share = 0.0;
            test_value.location = crate::LaunchLocation::Local {
                workspace: std::path::PathBuf::from("/w"),
                project: "-w".to_owned(),
                git: false,
            };
            test_value.hover = true;
            test_value.version = "0.0.1".to_owned();
            test_value.model = None;
            test_value.thinking = None;
            test_value.logo_glyph = "⌇".to_owned();
            test_value.keys = crate::KeysSetup::default();
            test_value.rail_share = 15.0;
            test_value.panel_share = 21.0;
            test_value.panel_cards = Vec::new();
            test_value.open_at = crate::OpenAt::Session(SessionId(SESSION.to_owned()), None);
            test_value
        });
        app.set_size(60, 12);
        app
    }

    /// Drives `app` through its summary acceptance to the due tail read:
    /// the `hub_hello` gates the summary subscribe, and its acceptance
    /// queues the commands line and leaves the open due.
    fn drive_due(app: &mut crate::app::App) {
        let lines = app.on_line_inner(crate::app::testkit::hello());
        let summary = lines
            .iter()
            .find_map(|line| {
                let parsed: serde_json::Value = serde_json::from_str(line).ok()?;
                if parsed["command"] != "subscribe" {
                    return None;
                }
                parsed["id"].as_str().map(str::to_owned)
            })
            .unwrap_or_else(|| panic!("a summary subscribe among {lines:?}"));
        let accepted = {
            crate::app::testkit::envelope_with_metadata(
                contract::events::EventKind::CommandAccepted,
                SessionId(SESSION.to_owned()),
                0,
                None,
                None,
                None,
                serde_json::json!({"command_id": summary})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            )
        };
        let sent = app.on_line_inner(Line::Session(accepted));
        assert_eq!(sent.len(), 1, "the acceptance queues one line: {sent:?}");
        let commands: serde_json::Value = serde_json::from_str(&sent[0])
            .unwrap_or_else(|err| panic!("the queued line parses: {err}"));
        assert_eq!(commands["command"], "commands", "{commands}");
        assert_eq!(
            app.opening_session(),
            Some(SessionId(SESSION.to_owned())),
            "the open is due"
        );
    }

    /// A hub `stream_reopened` answer, which abandons the waited read
    /// without failing it.
    fn reopened() -> Input {
        Input::Hub(Line::Hub(contract::HubLine {
            kind: contract::HubEventKind::StreamReopened,
            ts: 0,
            schema_version: contract::SCHEMA_VERSION,
            payload: serde_json::json!({"session_id": SESSION})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        }))
    }

    /// A loop on the stepping diagnostic writer, with the `run_with`
    /// prefix simulated: setup stamped at entry, wait running after the
    /// initial draw.
    fn attach_loop(home: &fakes::TempDir, app: crate::app::App) -> Loop<TestBackend> {
        let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
        lp.app = app;
        lp.timing = crate::timing::Timing::new(debug_diag(home.path()));
        lp.timing.start_attach_setup();
        lp.timing.stop_attach_setup();
        lp.timing.start_attach_wait();
        lp.attached_frame = lp.timing.attached_frame();
        lp
    }

    /// Without a due tail the frame draws outside every span, and the
    /// teardown discard writes none: a home launch leaves no span line.
    #[test]
    fn attach_spans_write_nothing_without_a_due_tail() {
        let home = fakes::TempDir::new("event-loop-attach-spans-home");
        let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
        lp.timing = crate::timing::Timing::new(debug_diag(home.path()));
        lp.timing.start_attach_setup();
        lp.timing.stop_attach_setup();
        lp.timing.start_attach_wait();
        lp.attached_frame = lp.timing.attached_frame();
        let (_tx, rx) = mpsc::channel();
        assert_eq!(
            (lp.frame_inner(&rx)).expect("event loop result succeeds"),
            None
        );
        assert!(attach_op_lines(home.path()).is_empty());
        lp.timing.discard_attach_spans();
        crate::timing::discard(lp.attached_frame.take());
        assert!(attach_op_lines(home.path()).is_empty());
    }

    /// A due attempt with no stream returns false: the five spans stay
    /// retained, and the teardown discard writes none of them.
    #[test]
    fn attach_spans_stay_held_through_a_streamless_due_attempt() {
        let home = fakes::TempDir::new("event-loop-attach-spans-no-stream");
        let mut app = launch_app();
        drive_due(&mut app);
        let mut lp = attach_loop(&home, app);
        let (_tx, rx) = mpsc::channel();
        assert!(!lp.open_tail(&rx), "no stream returns false");
        assert!(
            attach_op_lines(home.path()).is_empty(),
            "no attach span emits before its draw"
        );
        lp.timing.discard_attach_spans();
        crate::timing::discard(lp.attached_frame.take());
        assert!(
            attach_op_lines(home.path()).is_empty(),
            "the discard writes no attach timing"
        );
    }

    /// A reopened tail read installs and draws: all five spans emit in
    /// boundary order at the attached-history draw, before the parent
    /// frame line.
    #[test]
    fn attach_spans_emit_at_the_reopened_install_draw() {
        let home = fakes::TempDir::new("event-loop-attach-spans-reopened");
        let mut app = launch_app();
        drive_due(&mut app);
        let mut lp = attach_loop(&home, app);
        let (stream, _peer) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
        lp.hub.store(stream);
        let (tx, rx) = mpsc::channel();
        for _ in 0..3 {
            tx.send(reopened())
                .unwrap_or_else(|err| panic!("queue the reopening: {err}"));
        }
        // Buffered answers stay queued; any read past them fails fast
        // as lost instead of hanging the frame.
        drop(tx);
        assert_eq!(
            (lp.frame_inner(&rx)).expect("event loop result succeeds"),
            None
        );
        let lines = attach_op_lines(home.path());
        let ops: Vec<&str> = lines
            .iter()
            .map(|line| line["data"]["op"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(ops, ATTACH_TIMINGS, "{lines:?}");
        for line in &lines {
            let op = line["data"]["op"].as_str().unwrap_or_default();
            assert_span_wire(std::slice::from_ref(line), op);
        }
    }

    /// A rejected history answer ends the read with its message yet
    /// still installs: the frame's attempt draws and emits all five
    /// spans. The worker parks in its history wait (the socket read is
    /// the signal), the test answers the waited command, and the socket
    /// deadline bounds a missing command.
    #[test]
    fn attach_spans_emit_at_a_rejected_history_install() {
        let home = fakes::TempDir::new("event-loop-attach-spans-rejected");
        let mut app = launch_app();
        drive_due(&mut app);
        let mut lp = attach_loop(&home, app);
        let (stream, peer) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
        lp.hub.store(stream);
        peer.set_read_timeout(Some(DEADLINE))
            .unwrap_or_else(|err| panic!("arm the socket deadline: {err}"));
        let (tx, rx) = mpsc::channel();
        // The history wait reads the channel from the worker: the mutex
        // shares the receiver across the scope's threads.
        let rx = std::sync::Mutex::new(rx);
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let held = rx
                    .lock()
                    .unwrap_or_else(|err| panic!("take the channel: {err}"));
                lp.frame_inner(&held)
            });
            let mut command = String::new();
            std::io::BufReader::new(&peer)
                .read_line(&mut command)
                .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the history command: {err}"));
            let history: serde_json::Value = serde_json::from_str(&command)
                .unwrap_or_else(|err| panic!("a command parses: {err}"));
            assert_eq!(history["command"], "history", "{history}");
            let id = history["id"]
                .as_str()
                .unwrap_or_else(|| panic!("an id: {history}"));
            tx.send(Input::Hub(Line::Session({
                crate::app::testkit::envelope_with_metadata(
                    contract::events::EventKind::CommandRejected,
                    SessionId(SESSION.to_owned()),
                    0,
                    None,
                    None,
                    None,
                    serde_json::json!({"command_id": id, "message": "gone"})
                        .as_object()
                        .cloned()
                        .unwrap_or_default(),
                )
            })))
            .unwrap_or_else(|err| panic!("answer the waited command: {err}"));
            // The frame's later count read sees the closed channel and
            // returns as lost, after the attached-history draw emitted.
            drop(tx);
            assert_eq!(
                (worker.join().unwrap()).expect("event loop result succeeds"),
                None,
                "the rejected history draws"
            );
        });
        let lines = attach_op_lines(home.path());
        let ops: Vec<&str> = lines
            .iter()
            .map(|line| line["data"]["op"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(ops, ATTACH_TIMINGS, "{lines:?}");
        for line in &lines {
            let op = line["data"]["op"].as_str().unwrap_or_default();
            assert_span_wire(std::slice::from_ref(line), op);
        }
    }

    /// One line per span when the attach reaches its draw, in boundary
    /// order, each covering exactly its own step: a span that starts
    /// twice, stops never, or emits twice fails here.
    #[test]
    fn attach_spans_emit_in_boundary_order_with_their_own_steps() {
        let home = fakes::TempDir::new("tui-attach-spans-order");
        let mut timing = debug_timing(home.path());
        timing.start_attach_setup();
        timing.stop_attach_setup();
        timing.start_attach_wait();
        timing.stop_attach_wait();
        timing.start_attach_tail();
        timing.stop_attach_tail();
        timing.start_attach_prepare();
        timing.stop_attach_prepare();
        timing.start_attach_draw();
        timing.stop_attach_draw();
        // Nothing is written before the attached-history draw: the
        // stopped guards are retained, not emitted.
        assert!(op_lines(home.path()).is_empty());
        timing.emit_attach_spans();
        let lines = op_lines(home.path());
        let ops: Vec<&str> = lines
            .iter()
            .map(|line| line["data"]["op"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(
            ops,
            [
                "tui.attach_setup",
                "tui.attach_wait",
                "tui.attach_tail",
                "tui.attach_prepare",
                "tui.attach_draw"
            ]
        );
        for (line, op) in lines.iter().zip(ops.clone()) {
            assert_span_wire(std::slice::from_ref(line), op);
            assert_eq!(line["data"]["ms"], 20, "{op} covers one step: {line}");
        }
    }

    /// A second tail start while the first attempt is still held keeps
    /// the first guard: one tail line, still covering the first start.
    #[test]
    fn attach_tail_keeps_its_first_start_across_attempts() {
        let home = fakes::TempDir::new("tui-attach-spans-retain");
        let mut timing = debug_timing(home.path());
        timing.start_attach_setup();
        timing.stop_attach_setup();
        timing.start_attach_wait();
        timing.stop_attach_wait();
        timing.start_attach_tail();
        // A later false-returning attempt must not restart the span.
        timing.start_attach_tail();
        timing.stop_attach_tail();
        timing.start_attach_prepare();
        timing.stop_attach_prepare();
        timing.start_attach_draw();
        timing.stop_attach_draw();
        timing.emit_attach_spans();
        let lines = op_lines(home.path());
        assert_eq!(lines.len(), 5, "one line per span: {lines:?}");
        let tails: Vec<serde_json::Value> = lines
            .iter()
            .filter(|line| line["data"]["op"] == "tui.attach_tail")
            .cloned()
            .collect();
        assert_span_wire(&tails, "tui.attach_tail");
        assert_eq!(tails[0]["data"]["ms"], 20, "{tails:?}");
    }

    /// The emit and the discard each run once per process: a second
    /// emit writes nothing more, and starts after either write nothing.
    #[test]
    fn attach_spans_emit_and_discard_once_per_process() {
        let home = fakes::TempDir::new("tui-attach-spans-once");
        let mut timing = debug_timing(home.path());
        timing.start_attach_setup();
        timing.stop_attach_setup();
        timing.start_attach_wait();
        timing.stop_attach_wait();
        timing.start_attach_tail();
        timing.stop_attach_tail();
        timing.start_attach_prepare();
        timing.stop_attach_prepare();
        timing.start_attach_draw();
        timing.stop_attach_draw();
        timing.emit_attach_spans();
        timing.emit_attach_spans();
        timing.start_attach_tail();
        timing.emit_attach_spans();
        assert_eq!(op_lines(home.path()).len(), 5);
    }

    /// A parent discard writes none of the five, stopped or running,
    /// and nothing starts afterwards: an attach that never draws leaves
    /// no span line.
    #[test]
    fn attach_spans_discarded_write_none_and_block_restarts() {
        let home = fakes::TempDir::new("tui-attach-spans-discard");
        let mut timing = debug_timing(home.path());
        timing.start_attach_setup();
        timing.stop_attach_setup();
        timing.start_attach_wait();
        timing.discard_attach_spans();
        timing.start_attach_tail();
        timing.stop_attach_tail();
        timing.start_attach_prepare();
        timing.stop_attach_prepare();
        timing.start_attach_draw();
        timing.stop_attach_draw();
        timing.emit_attach_spans();
        assert!(op_lines(home.path()).is_empty());
    }

    /// At `info` the same boundary calls hold nothing and write no
    /// file: silence needs no latches.
    #[test]
    fn attach_spans_at_info_write_nothing() {
        let home = fakes::TempDir::new("tui-attach-spans-info");
        let mut timing = Timing::info();
        timing.start_attach_setup();
        timing.stop_attach_setup();
        timing.start_attach_wait();
        timing.stop_attach_wait();
        timing.start_attach_tail();
        timing.stop_attach_tail();
        timing.start_attach_prepare();
        timing.stop_attach_prepare();
        timing.start_attach_draw();
        timing.stop_attach_draw();
        timing.emit_attach_spans();
        assert!(op_lines(home.path()).is_empty());
    }
}

// ---- #4192: exited session + multi-window log + post-exit prompt ----
//
// The resumed session's 319-line log crosses the 256-line
// `HISTORY_LINES` window, so the resume replay pages: turn 42
// (`turn_started` at seq 307) runs through `turn_completed` at seq
// 318. Each test below drives the same resume shape through the
// history-answer seam and asserts one observable, so a partial fix
// cannot pass: the replay folds the resumed turn, the screen keeps
// the full transcript, Ctrl+C quits.

/// The 319-line exited-session log: `session_started` at 0 without a
/// fork, 41 turns with tool calls and reasoning present,
/// `fiber_exited` at 306, then the resumed turn 42 through
/// `turn_completed` at 318.
fn exited_log() -> Vec<contract::Envelope> {
    let mut lines = Vec::new();
    let mut seq = 0u64;
    let mut push = |kind: &str, action: Option<&str>, payload: serde_json::Value| {
        lines.push(line(kind, Some(seq), action, payload));
        seq += 1;
    };
    let completed = || serde_json::json!({"outcome": "completed"});
    let user = |text: &str| {
        serde_json::json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": text}]}]})
    };
    let assistant = |id: &str| serde_json::json!({"action_id": id});
    let text = |id: &str, reply: &str| serde_json::json!({"action_id": id, "text": reply});
    push("session_started", None, serde_json::json!({}));
    for turn in 1..=41 {
        let action = format!("a_{turn:02}");
        push(
            "turn_started",
            Some(&action),
            user(&format!("prompt {turn}")),
        );
        push("step_started", Some(&action), assistant(&action));
        push(
            "assistant_message_started",
            Some(&action),
            assistant(&action),
        );
        if turn == 7 || turn == 21 || turn == 33 {
            push("reasoning_started", Some(&action), assistant(&action));
            push("reasoning_completed", Some(&action), assistant(&action));
        }
        if turn == 13 || turn == 29 {
            for round in ['a', 'b'] {
                let tool = format!("t_{turn:02}{round}");
                push(
                    "tool_call_requested",
                    Some(&action),
                    serde_json::json!({"tool_call_id": tool, "name": "read", "arguments": {}}),
                );
                push(
                    "tool_call_started",
                    Some(&action),
                    serde_json::json!({"tool_call_id": tool}),
                );
                push(
                    "tool_call_completed",
                    Some(&action),
                    serde_json::json!({"tool_call_id": tool}),
                );
            }
        }
        push(
            "text_completed",
            Some(&action),
            text(&action, &format!("reply {turn}")),
        );
        push(
            "assistant_message_completed",
            Some(&action),
            assistant(&action),
        );
        push("turn_completed", Some(&action), completed());
        push("usage_recorded", Some(&action), serde_json::json!({}));
    }
    push("fiber_exited", None, serde_json::json!({}));
    push("turn_started", Some("a_42"), user("prompt forty-two"));
    push("step_started", Some("a_42"), assistant("a_42"));
    push("assistant_message_started", Some("a_42"), assistant("a_42"));
    push("reasoning_started", Some("a_42"), assistant("a_42"));
    push("reasoning_completed", Some("a_42"), assistant("a_42"));
    push(
        "tool_call_requested",
        Some("a_42"),
        serde_json::json!({"tool_call_id": "t_42", "name": "read", "arguments": {}}),
    );
    push(
        "tool_call_started",
        Some("a_42"),
        serde_json::json!({"tool_call_id": "t_42"}),
    );
    push(
        "tool_call_completed",
        Some("a_42"),
        serde_json::json!({"tool_call_id": "t_42"}),
    );
    push(
        "text_completed",
        Some("a_42"),
        text("a_42", "resumed reply forty-two"),
    );
    push(
        "assistant_message_completed",
        Some("a_42"),
        assistant("a_42"),
    );
    push("usage_recorded", Some("a_42"), serde_json::json!({}));
    push("turn_completed", Some("a_42"), completed());
    assert_eq!(lines.len(), 319, "the log crosses the history window");
    assert_eq!(
        lines[306].kind,
        EventKind::FiberExited,
        "the exit sits at 306"
    );
    assert_eq!(
        lines[318].kind,
        EventKind::TurnCompleted,
        "the resumed turn completes the tail"
    );
    lines
}

/// An attached loop holding the exited session's live transcript
/// through `fiber_exited`, ready for the opening accept: the same
/// shape as `opened`, but the session under test exits. The home
/// launch opens the attached session, so the hello's summary
/// subscribe gates the resume replay: the returned id is the
/// opening accept the tests fold, reaching `Due`. The viewport fits
/// the resumed turn's block, so the turn-start assert reads it with
/// no scrolling.
fn opened_exited(
    prefix: &[contract::Envelope],
) -> (
    super::super::Loop<ratatui::backend::TestBackend>,
    UnixStream,
    mpsc::Sender<Input>,
    mpsc::Receiver<Input>,
    String,
) {
    let mut app = crate::app::App::new(std::path::PathBuf::from("/w"));
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: std::path::PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        };
        test_value.hover = false;
        test_value.version = "0.0.1".to_owned();
        test_value.model = None;
        test_value.thinking = None;
        test_value.logo_glyph = "⌇".to_owned();
        test_value.keys = crate::KeysSetup::default();
        test_value.rail_share = 15.0;
        test_value.panel_share = 21.0;
        test_value.panel_cards = Vec::new();
        test_value.open_at =
            crate::OpenAt::Session(contract::SessionId(super::SESSION.to_owned()), None);
        test_value
    });
    app.set_size(60, 24);
    let hello = contract::HubLine {
        kind: contract::HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    };
    let hello_lines = app.on_line(Line::Hub(hello));
    let summary = summary_id(&hello_lines);
    app.attach(contract::SessionId(super::SESSION.to_owned()));
    for envelope in prefix {
        app.on_line(Line::Session(envelope.clone()));
    }
    let (ours, theirs) = UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"));
    let screen = super::super::Screen::new(ratatui::backend::TestBackend::new(60, 24), 60, 24)
        .unwrap_or_else(|err| panic!("screen: {err}"));
    let mut lp = super::super::Loop::for_test(app, screen);
    lp.hub.store(ours);
    let (tx, rx) = mpsc::channel();
    (lp, theirs, tx, rx, summary)
}

/// One driven exited-prompt replay for the three resume tests: the
/// loop runs the exited log's tail replay, the test types the
/// post-exit prompt and quits, and the teardown handles come back with
/// the exit code for each test's own asserts. `hold_first_answer`
/// delays the history go-ahead until after the keys, so they stash
/// behind the first answer (the Ctrl+C shape).
struct ExitedReplay {
    code: i32,
    lp: super::super::Loop<ratatui::backend::TestBackend>,
    wire: Arc<Wire>,
    _guard: CloseOnDrop,
    reader: std::thread::JoinHandle<()>,
    reader_done: mpsc::Receiver<()>,
    commands: std::thread::JoinHandle<()>,
    commands_done: mpsc::Receiver<(usize, Vec<contract::Envelope>)>,
}

fn drive_exited_replay(hold_first_answer: bool) -> ExitedReplay {
    let log = exited_log();
    let (mut lp, theirs, tx, rx, summary) = opened_exited(&log[..307]);
    opening_as(&mut lp.app, &summary, 318);
    let wire = Wire::new(512);
    let _guard = CloseOnDrop(Arc::clone(&wire));
    let (hand_tx, _hand_rx) = mpsc::channel();
    let link = WireLink::new(Arc::clone(&wire), hand_tx);
    let count = Arc::clone(&link.count);
    let (observed_tx, observed) = mpsc::channel();
    let feed = Feed::new(tx.clone(), lp.hub.credits());
    let (reader, reader_done) = spawn_reader(link, feed);
    let (go_tx, go_rx) = mpsc::channel();
    let (commands, commands_done) = serve_history(
        theirs,
        Arc::clone(&wire),
        go_rx,
        log,
        Some((count, observed_tx)),
    );
    let (done_tx, done) = mpsc::channel();
    std::thread::Builder::new()
        .name("attach-run".to_owned())
        .spawn(move || {
            let code = lp
                .run(&rx)
                .expect("loop completes without terminal failure");
            done_tx.send((code, lp)).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    if !hold_first_answer {
        go_tx.send(()).unwrap_or_else(|err| panic!("go: {err}"));
    }
    tx.send(Input::Bytes(b"take up the resumed work".to_vec()))
        .unwrap_or_else(|err| panic!("send: {err}"));
    Deadline::after(DEADLINE).recv_or_fail(&observed, "the hub to see the first history command");
    tx.send(Input::Bytes(b"\r".to_vec()))
        .unwrap_or_else(|err| panic!("send: {err}"));
    tx.send(quit()).unwrap_or_else(|err| panic!("send: {err}"));
    if hold_first_answer {
        go_tx.send(()).unwrap_or_else(|err| panic!("go: {err}"));
    }
    let what = if hold_first_answer {
        "the loop to quit after the held replay (livelock: Ctrl+C stashed in the resume replay never ran)"
    } else {
        "the loop to quit after the replay (livelock: the resume replay never returned, keys stashed forever)"
    };
    let (code, lp) = Deadline::after(DEADLINE).recv_or_fail(&done, what);
    ExitedReplay {
        code,
        lp,
        wire,
        _guard,
        reader,
        reader_done,
        commands,
        commands_done,
    }
}

/// Reaps a driven replay after its asserts: the history server reports
/// its count before its thread joins, and the reader ends under the
/// test deadline (`docs/testing.md`, "Waits and timeouts"). The count
/// carries no bound: no `docs/tui.md` line promises one.
fn finish_exited_replay(replay: ExitedReplay) {
    let ExitedReplay {
        lp,
        wire,
        _guard,
        reader,
        reader_done,
        commands,
        commands_done,
        ..
    } = replay;
    wire.close();
    drop(lp);
    Deadline::after(DEADLINE).recv_or_fail(&reader_done, "the reader to end");
    reader.join().unwrap_or_else(|_| panic!("join: reader"));
    let _ = Deadline::after(DEADLINE).recv_or_fail(&commands_done, "the history count");
    commands.join().unwrap_or_else(|_| panic!("join: history"));
    drop(_guard);
}

/// The resume replay folds the resumed turn: after the post-exit
/// prompt the replay folds turn 42, so the screen shows its user
/// message. The typed prompt is not the first turn: the "prompt
/// forty-two" below is turn 42's replayed user message.
#[test]
fn exited_prompt_replays_the_resumed_turn() {
    let replay = drive_exited_replay(false);
    assert_eq!(replay.code, 0, "the loop quits after the replay");
    let screen = shown(&replay.lp);
    assert!(
        screen.contains("prompt forty-two"),
        "the replay folded the resumed turn: its user message shows"
    );
    finish_exited_replay(replay);
}

/// The screen keeps the full transcript: the replay reaches the log
/// tail, so the last line is the resumed turn's reply instead of a
/// one-window prefix install.
#[test]
fn exited_prompt_keeps_the_full_transcript() {
    let replay = drive_exited_replay(false);
    assert_eq!(replay.code, 0, "the loop quits after the replay");
    let screen = shown(&replay.lp);
    assert!(
        screen.contains("resumed reply forty-two"),
        "the screen keeps the full transcript through the log tail, not a prefix"
    );
    finish_exited_replay(replay);
}

/// Ctrl+C quits after a held replay: keys pressed while the first
/// history answer waits stash, then the loop handles them after the
/// wait and quits with code 0.
#[test]
fn exited_prompt_ctrl_c_quits() {
    let replay = drive_exited_replay(true);
    assert_eq!(replay.code, 0, "Ctrl+C quits after the replay");
    finish_exited_replay(replay);
}

/// The `fetch` cursor moves past the requested window's start even
/// when every answer ends below it: a boundary window answered low is
/// re-requested from past its start instead of repeated forever
/// (#4192).
///
/// The quirk answers each window with lines below its start, so base
/// (`from = last + 1`) re-requests `(3, 9)` forever while the fix walks
/// past the start and ends. The folded lines repeat the low window and
/// never cover the range: seqs 3..=9 are silently skipped, because
/// `fetch` guarantees progress, not completeness, and gaps stay gaps.
/// Only the windows below pin the advance, so no assert enshrines the
/// skipped seqs.
#[test]
fn fetch_cursor_advances_past_a_window_answered_below_its_start() {
    use contract::Seq;
    use std::ops::RangeInclusive;
    let (mut lp, theirs, tx, rx) = opened();
    let log: Vec<contract::Envelope> = (0..10u64)
        .map(|seq| line("text_completed", Some(seq), None, json!({"text": "line"})))
        .collect();
    let seen = serve(
        theirs,
        tx,
        Box::new(move |command: &serde_json::Value| {
            if command["command"] != "history" {
                return Vec::new();
            }
            let from = command["args"]["from_seq"].as_u64().unwrap_or(0);
            let id = command["id"].as_str().unwrap_or_default().to_owned();
            // The boundary quirk, every window: answer below the
            // requested start, so only an advancing cursor terminates.
            let result = log
                .iter()
                .filter(|line| line.seq.is_some_and(|seq| seq.0 < from))
                .take(3)
                .cloned()
                .collect();
            vec![Input::Hub(Line::Session(command_answer(&id, result)))]
        }),
    );
    let range: RangeInclusive<Seq> = Seq(5)..=Seq(9);
    lp.hub
        .fetch(
            &rx,
            &contract::SessionId(super::SESSION.to_owned()),
            &range,
            &mut lp.app,
            &lp.tick,
            lp.clock.as_ref(),
            lp.tick.armed(),
        )
        .unwrap_or_else(|err| panic!("fetch past the low answer: {err}"));
    let seen = seen.lock().unwrap_or_else(|err| panic!("seen: {err}"));
    let windows: Vec<(u64, u64)> = seen
        .iter()
        .map(|command| {
            (
                command["args"]["from_seq"].as_u64().unwrap_or(0),
                command["args"]["to_seq"].as_u64().unwrap_or(u64::MAX),
            )
        })
        .collect();
    assert_eq!(
        windows,
        vec![(5, 9), (6, 9), (7, 9), (8, 9), (9, 9)],
        "each window starts past the last window's start"
    );
    drop(lp);
}

/// A history answer covering none of its window ends the fetch as
/// a failed range: `page_in` fails the range once instead of
/// re-requesting a window that never fills (#4192).
#[test]
fn fetch_fails_a_window_answered_empty() {
    use contract::Seq;
    use std::ops::RangeInclusive;
    let (mut lp, theirs, tx, rx) = opened();
    demand_top(&mut lp);
    let needed = lp.app.needs();
    assert!(!needed.is_empty(), "the top page still needs its lines");
    let (segment, span) = needed[0].clone();
    // One `history` command answers 256 lines at most: the span's
    // first chunk, answered empty.
    let from = span.start().0;
    let end = from
        .saturating_add(super::super::hub::HISTORY_LINES - 1)
        .min(span.end().0);
    let range: RangeInclusive<Seq> = Seq(from)..=Seq(end);
    let seen = serve(
        theirs,
        tx,
        Box::new(move |command: &serde_json::Value| {
            if command["command"] != "history" {
                return Vec::new();
            }
            let id = command["id"].as_str().unwrap_or_default().to_owned();
            vec![Input::Hub(Line::Session(command_answer(&id, Vec::new())))]
        }),
    );
    let fetched = lp.hub.fetch(
        &rx,
        &segment,
        &range,
        &mut lp.app,
        &lp.tick,
        lp.clock.as_ref(),
        lp.tick.armed(),
    );
    assert_eq!(
        fetched,
        Err("the answer held none of its lines".to_owned()),
        "an empty answer fails the range instead of returning no lines"
    );
    let windows: Vec<(u64, u64)> = seen
        .lock()
        .unwrap_or_else(|err| panic!("seen: {err}"))
        .iter()
        .filter(|command| command["command"] == "history")
        .map(|command| {
            (
                command["args"]["from_seq"].as_u64().unwrap_or(u64::MAX),
                command["args"]["to_seq"].as_u64().unwrap_or(u64::MAX),
            )
        })
        .collect();
    assert_eq!(
        windows,
        vec![(from, end)],
        "the failed range goes out once, never again"
    );
    drop(lp);
}

/// Counts the commands `seen` holds by name.
fn command_counts(seen: &Arc<Mutex<Vec<Value>>>) -> std::collections::BTreeMap<String, usize> {
    let mut counts = std::collections::BTreeMap::new();
    for command in seen
        .lock()
        .unwrap_or_else(|err| panic!("seen: {err}"))
        .iter()
    {
        *counts
            .entry(command["command"].as_str().unwrap_or_default().to_owned())
            .or_insert(0) += 1;
    }
    counts
}

/// A refused resume surfaces its reason as a notice, returns the
/// draft, and the loop still handles a follow-up input; a refusal for
/// another session's id settles nothing on the attached session
/// (#4192).
#[test]
fn failed_resume_keeps_draft_and_loop() {
    let log = exited_log();
    let (mut lp, theirs, tx, rx, summary) = opened_exited(&log[..307]);
    opening_as(&mut lp.app, &summary, 318);
    // The first `prompt` command gets a `session_not_found` refusal
    // naming the attached session, then the follow-up Enter and the
    // quit: one sender keeps the refusal first, so the follow-up runs
    // after the refusal restores the draft. Later prompts go
    // unanswered. A foreign refusal names an unknown command id on
    // another session. The prompt goes out once the open's `full`
    // subscribe is accepted and its fold ends (`docs/tui.md`, "Rewind").
    let last = log.last().cloned().unwrap_or_else(|| panic!("a last line"));
    let mut refused = false;
    let (followed_tx, followed) = mpsc::channel();
    let seen = serve(
        theirs,
        tx.clone(),
        Box::new(move |command: &serde_json::Value| {
            if command["command"] == "subscribe" && command["args"]["level"] == "full" {
                let accepted = line(
                    "command_accepted",
                    None,
                    None,
                    json!({"command_id": command["id"], "result": {"last_seq": last.seq}}),
                );
                return vec![
                    Input::Hub(Line::Session(accepted)),
                    Input::Hub(Line::Session(last.clone())),
                ];
            }
            if command["command"] != "history" {
                if command["command"] == "prompt" && !refused {
                    refused = true;
                    let id = command["id"].as_str().unwrap_or_default().to_owned();
                    let rejected = line(
                        "command_rejected",
                        None,
                        None,
                        json!({"command_id": id, "code": "session_not_found",
                            "message": "No such session."}),
                    );
                    // A foreign refusal settles nothing: it restores no
                    // draft and no prompt goes out for it. It follows the
                    // Enter, so the draft is empty and the follow-up is
                    // pending when the loop reads it.
                    let foreign = line(
                        "command_rejected",
                        None,
                        None,
                        json!({"command_id": "c_ffffffffffffffff", "code": "session_not_found",
                            "message": "Foreign refusal.", "session_id": "s_bbbbbbbbbbbbbbbb"}),
                    );
                    return vec![
                        Input::Hub(Line::Session(rejected)),
                        Input::Bytes(b"\r".to_vec()),
                        Input::Hub(Line::Session(foreign)),
                        quit(),
                    ];
                }
                if command["command"] == "prompt" {
                    followed_tx.send(()).unwrap_or(());
                }
                return Vec::new();
            }
            let from = command["args"]["from_seq"].as_u64().unwrap_or(0);
            let to = command["args"]["to_seq"].as_u64().unwrap_or(u64::MAX);
            let id = command["id"].as_str().unwrap_or_default().to_owned();
            vec![Input::Hub(Line::Session(command_answer(
                &id,
                super::tail_history(&log, from, to),
            )))]
        }),
    );
    let (done_tx, done) = mpsc::channel();
    std::thread::Builder::new()
        .name("attach-run".to_owned())
        .spawn(move || {
            let code = lp
                .run(&rx)
                .expect("loop completes without terminal failure");
            done_tx
                .send((code, lp))
                .unwrap_or_else(|err| panic!("send: {err}"));
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    tx.send(Input::Bytes(b"take up the resumed work".to_vec()))
        .unwrap_or_else(|err| panic!("send: {err}"));
    tx.send(Input::Bytes(b"\r".to_vec()))
        .unwrap_or_else(|err| panic!("send: {err}"));
    let (code, lp) = Deadline::after(DEADLINE).recv_or_fail(&done, "the loop to quit");
    assert_eq!(code, 0, "the loop still quits after a refused resume");
    // The hub's thread records commands on its own time.
    Deadline::after(DEADLINE).recv_or_fail(&followed, "the hub to read the follow-up prompt");
    let counts = command_counts(&seen);
    assert_eq!(
        counts.get("prompt"),
        Some(&2),
        "the follow-up prompt goes out after the refusal: {counts:?}"
    );
    assert_eq!(lp.app.draft(), "", "the follow-up Enter consumes the draft");
    assert!(
        lp.app.notices().iter().any(|line| matches!(
            line,
            crate::app::NoticeLine::Notice { code, text, .. }
            if *code == contract::ErrorCode::SessionNotFound && text == "No such session."
        )),
        "the refused resume surfaces its reason as a notice"
    );
    assert!(
        !lp
            .app
            .notices()
            .iter()
            .any(|line| matches!(line, crate::app::NoticeLine::Notice { text, .. } if text == "Foreign refusal.")),
        "a refusal for another session's id settles nothing locally"
    );
    drop(lp);
}

/// The launch's subscribe is the gate for opening its session. A late
/// refusal for that exact command stays visible on home instead of
/// leaving the open unresolved or falling back silently.
#[test]
fn late_resume_refusal_is_rendered_on_screen() {
    let session = "s_aaaaaaaaaaaaaaaa";
    let mut app = crate::app::App::new(std::path::PathBuf::from("/w"));
    app.set_size(60, 24);
    app.set_home({
        let mut built = crate::app::testkit::launch();
        built.version = String::new();
        built.logo_glyph = String::new();
        built.rail_share = 0.0;
        built.panel_share = 0.0;
        built.hover = false;
        built.model = None;
        built.open_at = crate::OpenAt::Session(contract::SessionId(session.to_owned()), None);
        built
    });
    let screen = super::super::Screen::new(ratatui::backend::TestBackend::new(60, 24), 60, 24)
        .unwrap_or_else(|err| panic!("screen: {err}"));
    let mut lp = super::super::Loop::for_test(app, screen);
    let (ours, theirs) = pair();
    theirs
        .set_read_timeout(Some(DEADLINE))
        .unwrap_or_else(|err| panic!("timeout: {err}"));
    let (_tx, rx) = mpsc::channel();
    lp.step(Input::Connected(ours, hello()), &rx)
        .expect("the connection starts the launch open");

    // Hold the refusal until the request that gates this exact open is
    // observed on the hub wire. It cannot be matched to feed/recent or
    // another command.
    let mut reader = std::io::BufReader::new(theirs);
    let mut subscribe_id = None;
    let wait = Deadline::after(DEADLINE);
    while subscribe_id.is_none() {
        let (line_tx, line_rx) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut line = String::new();
                let result = std::io::BufRead::read_line(&mut reader, &mut line);
                line_tx.send((result, line)).unwrap_or(());
            });
            let (result, line) = wait.recv_or_fail(&line_rx, "the launch subscribe request");
            assert!(
                result.is_ok_and(|read| read > 0),
                "the hub connection stays open"
            );
            let command: Value = serde_json::from_str(&line).expect("a hub command is JSON");
            if command["command"] == "subscribe" && command["session_id"] == session {
                subscribe_id = command["id"].as_str().map(str::to_owned);
            }
        });
    }
    let command_id = subscribe_id.expect("the opening subscribe has an id");
    let message = format!("Session {session} could not resume: it did not bind its socket.");
    let refusal = line(
        "command_rejected",
        None,
        None,
        json!({"command_id": command_id, "code": "io_failed", "message": message}),
    );
    lp.step(Input::Hub(Line::Session(refusal)), &rx)
        .expect("the matching refusal is handled by the event loop");
    let screen = shown(&lp);
    assert!(
        screen.contains("io_failed"),
        "the refusal code is visible: {screen}"
    );
    assert!(
        screen.contains("could not resu"),
        "the refusal detail is visible: {screen}"
    );
    assert!(lp.app.session().is_none(), "the failed open stays on home");
}
