//! Private clock construction isolates each driver without mutating the process
//! environment. These cases prevent stuck tests and misleading wait signals.

use super::*;
use crate::clock::{Clock, park};
use crate::deadline::Deadline;
use crate::test_support::MUST_SUCCEED_WITHIN;
use crate::test_support::TempDir;
use std::sync::{Condvar, mpsc};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum PauseAt {
    AfterRead,
    BeforePark,
}

struct Pause {
    at: PauseAt,
    entered: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
}

thread_local! {
    static PAUSE: RefCell<Option<Pause>> = const { RefCell::new(None) };
}

pub(super) fn pause(at: PauseAt) {
    PAUSE.with(|cell| {
        let hold = cell.borrow_mut().take_if(|hold| hold.at == at);
        if let Some(hold) = hold {
            let _sent = hold.entered.send(());
            let _released = hold.release.recv();
        }
    });
}

/// This test-local adapter isolates the driver's directory while exercising
/// the same offset snapshot, arming and shared park as System. The private
/// pause is needed to force a move while the waiter's mutex is still held.
struct Driver(Arc<Moved>);

impl Clock for Driver {
    fn now(&self) -> Instant {
        crate::clock::System.now() + self.0.offset()
    }
    fn wall(&self) -> std::time::SystemTime {
        crate::clock::System.wall() + self.0.offset()
    }
    fn sleep(&self, _: Duration) {
        panic!("the race test parks explicitly");
    }
    fn wait_until(&self, until: Option<Instant>, wait: &mut dyn FnMut(Option<Duration>)) {
        let offset = self.0.offset();
        let now = crate::clock::System.now() + offset;
        self.0.arm(now, offset);
        wait(until.map(|until| until.saturating_duration_since(now)));
        disarm();
    }
    fn subscribe(&self, waker: Weak<dyn Wake>) {
        self.0.subscribe(waker);
    }
}

#[test]
fn moves_between_the_clock_read_record_and_park_are_never_lost() {
    for at in [PauseAt::AfterRead, PauseAt::BeforePark] {
        let directory = TempDir::new("fiber-moved-race");
        let clock = Moved::new(directory.path().to_owned());
        let driver = Driver(clock.clone());
        let (entered, reached) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let parker = Arc::new(Parker::new());
            let waker: Arc<dyn Wake> = parker.clone();
            driver.subscribe(Arc::downgrade(&waker));
            let until = driver.now() + Duration::from_secs(3600);
            let _waiting = waiting("race", until);
            PAUSE.with(|cell| {
                cell.replace(Some(Pause {
                    at,
                    entered,
                    release: released,
                }))
            });
            loop {
                let seen = parker.generation();
                if driver.now() >= until {
                    break;
                }
                parker.park(&driver, Some(until), seen);
            }
            let _sent = done.send(());
        });
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv_or_fail(&reached, "the race pause with the wait mutex held");
        fs::write(directory.path().join("offset"), "3600000000000").unwrap();
        // A reader cannot consume the watcher's notification.
        assert_eq!(clock.offset(), Duration::from_secs(3600));
        release.send(()).unwrap();
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv_or_fail(&finished, "the parked thread to observe the move");
        worker.join().unwrap();
    }
}

struct Notice(mpsc::Sender<()>);

impl Wake for Notice {
    fn wake(&self) {
        let _sent = self.0.send(());
    }
}

#[test]
fn a_move_wakes_subscribers_even_after_a_reader_has_seen_it() {
    let directory = TempDir::new("fiber-moved-wake");
    let clock = Moved::new(directory.path().to_owned());
    let (sent, received) = mpsc::channel();
    let notice: Arc<dyn Wake> = Arc::new(Notice(sent));
    clock.subscribe(Arc::downgrade(&notice));
    fs::write(directory.path().join("offset"), "3600000000000").unwrap();
    assert_eq!(clock.offset(), Duration::from_secs(3600));
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv_or_fail(&received, "the clock move to wake its subscriber");
}

#[test]
fn a_dropped_subscriber_does_not_keep_its_owner_alive() {
    let directory = TempDir::new("fiber-moved-drop");
    let clock = Moved::new(directory.path().to_owned());
    let (sent, received) = mpsc::channel();
    let notice: Arc<dyn Wake> = Arc::new(Notice(sent));
    let weak = Arc::downgrade(&notice);
    clock.subscribe(weak.clone());
    drop(notice);
    assert!(weak.upgrade().is_none());
    assert!(
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&received)
            .is_err()
    );
    let (sent, received) = mpsc::channel();
    let live: Arc<dyn Wake> = Arc::new(Notice(sent));
    clock.subscribe(Arc::downgrade(&live));
    fs::write(directory.path().join("offset"), "3600000000000").unwrap();
    Deadline::after(MUST_SUCCEED_WITHIN).recv_or_fail(&received, "the remaining subscriber's move");
    // Forgotten registrations must not accumulate during a long-lived hub.
    assert_eq!(crate::lock(&clock.subscribers).len(), 1);
}

#[test]
fn offset_keeps_its_high_water_mark_through_bad_reads() {
    let directory = TempDir::new("fiber-moved-offset");
    let clock = Moved::new(directory.path().to_owned());
    assert_eq!(clock.offset(), Duration::ZERO);
    for (text, expected) in [("3600000000000", 3600), ("1", 3600), ("garbled", 3600)] {
        fs::write(directory.path().join("offset"), text).unwrap();
        assert_eq!(clock.offset(), Duration::from_secs(expected));
    }
    fs::remove_file(directory.path().join("offset")).unwrap();
    assert_eq!(clock.offset(), Duration::from_secs(3600));
}

#[test]
fn a_named_limit_records_only_an_actual_wait_once_per_offset() {
    let directory = TempDir::new("fiber-moved-record");
    let clock = Moved::new(directory.path().to_owned());
    let now = crate::clock::System.now();
    let limits = directory.path().join("limits");
    let _waiting = waiting("test.limit", now + Duration::from_secs(3600));
    assert!(!limits.exists());
    clock.arm(now, Duration::ZERO);
    disarm();
    record();
    assert!(!limits.exists());
    for _ in 0..3 {
        clock.arm(now, Duration::ZERO);
        record();
    }
    assert_eq!(
        fs::read_to_string(&limits).unwrap(),
        format!("{} test.limit 0\n", std::process::id())
    );
    clock.arm(now, Duration::from_secs(30));
    record();
    assert_eq!(fs::read_to_string(&limits).unwrap().lines().count(), 2);
    let _expired = waiting("expired", now);
    clock.arm(now, Duration::ZERO);
    record();
    assert_eq!(fs::read_to_string(&limits).unwrap().lines().count(), 2);
}

#[test]
fn an_already_done_wait_does_not_record() {
    let directory = TempDir::new("fiber-moved-done");
    let clock = Moved::new(directory.path().to_owned());
    let now = crate::clock::System.now();
    let _waiting = waiting("done", now + Duration::from_secs(3600));
    clock.arm(now, Duration::ZERO);
    let mutex = Mutex::new(());
    let changed = Condvar::new();
    let _guard = park(
        &crate::clock::System,
        None,
        None,
        &changed,
        crate::lock(&mutex),
        |_| true,
    );
    disarm();
    assert!(!directory.path().join("limits").exists());
}
