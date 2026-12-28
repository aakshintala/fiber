//! Debug-only shared offset for tests of real processes. The offset file is
//! replaced atomically by the driver; each process remembers its high-water
//! mark, including when a reader races the rename or sees malformed bytes.

use std::cell::RefCell;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::marker::PhantomData;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use super::{Parker, Wake};

pub(super) struct Moved {
    directory: PathBuf,
    offset: AtomicU64,
    subscribers: Mutex<Vec<Weak<dyn Wake>>>,
    watcher: OnceLock<()>,
}

pub(super) fn active() -> Option<&'static Arc<Moved>> {
    static CLOCK: OnceLock<Option<Arc<Moved>>> = OnceLock::new();
    CLOCK
        .get_or_init(|| {
            std::env::var_os("FIBER_TEST_CLOCK")
                .filter(|v| !v.is_empty())
                .map(|directory| Moved::new(directory.into()))
        })
        .as_ref()
}

impl Moved {
    fn new(directory: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            directory,
            offset: AtomicU64::new(0),
            subscribers: Mutex::new(Vec::new()),
            watcher: OnceLock::new(),
        })
    }

    pub(super) fn offset(&self) -> Duration {
        let read = fs::read_to_string(self.directory.join("offset"))
            .ok()
            .and_then(|text| text.trim().parse::<u64>().ok())
            .unwrap_or(0);
        Duration::from_nanos(self.offset.fetch_max(read, Ordering::SeqCst).max(read))
    }

    pub(super) fn subscribe(self: &Arc<Self>, waker: Weak<dyn Wake>) {
        crate::lock(&self.subscribers).push(waker);
        self.watcher.get_or_init(|| {
            let weak = Arc::downgrade(self);
            std::thread::spawn(move || watch(weak));
        });
    }

    pub(super) fn arm(&self, now: Instant, offset: Duration) {
        #[cfg(test)]
        tests::pause(tests::PauseAt::AfterRead);
        NAMED.with(|named| {
            let mut named = named.borrow_mut();
            if let Some(named) = named.as_mut()
                && named.until > now
                && named.recorded != Some(offset)
            {
                named.armed = Some((self.directory.clone(), offset));
            }
        });
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "the debug clock watcher polls external file changes on real time"
)]
fn watch(weak: Weak<Moved>) {
    let mut last = Duration::ZERO;
    loop {
        std::thread::sleep(Duration::from_millis(5));
        let Some(clock) = weak.upgrade() else { return };
        let offset = clock.offset();
        let live = {
            let mut subscribers = crate::lock(&clock.subscribers);
            let live: Vec<_> = subscribers.iter().filter_map(Weak::upgrade).collect();
            subscribers.retain(|waker| waker.strong_count() != 0);
            live
        };
        if offset != last {
            last = offset;
            for waker in live {
                waker.wake();
            }
        }
    }
}

struct Named {
    name: &'static str,
    until: Instant,
    recorded: Option<Duration>,
    armed: Option<(PathBuf, Duration)>,
}

thread_local! {
    static NAMED: RefCell<Option<Named>> = const { RefCell::new(None) };
    static SLEEPER: Arc<Parker> = {
        let parker = Arc::new(Parker::new());
        if let Some(clock) = active() {
            let waker: Arc<dyn Wake> = parker.clone();
            clock.subscribe(Arc::downgrade(&waker));
        }
        parker
    };
}

/// Names the current thread's limit until dropped. A guard cannot leave its
/// thread; nested guards restore the outer name.
pub struct Waiting {
    previous: Option<Named>,
    _thread: PhantomData<Rc<()>>,
}

pub(super) fn waiting(name: &'static str, until: Instant) -> Waiting {
    let previous = NAMED.with(|cell| {
        cell.replace(Some(Named {
            name,
            until,
            recorded: None,
            armed: None,
        }))
    });
    Waiting {
        previous,
        _thread: PhantomData,
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        NAMED.with(|cell| {
            cell.replace(self.previous.take());
        });
    }
}

pub(super) fn record() {
    NAMED.with(|cell| {
        let mut cell = cell.borrow_mut();
        let Some(named) = cell.as_mut() else { return };
        let Some((directory, offset)) = named.armed.take() else {
            return;
        };
        let line = format!(
            "{} {} {}\n",
            std::process::id(),
            named.name,
            offset.as_nanos()
        );
        // One append syscall keeps lines from independent processes together.
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(directory.join("limits"))
            && file
                .write(line.as_bytes())
                .is_ok_and(|count| count == line.len())
        {
            named.recorded = Some(offset);
        }
    });
    #[cfg(test)]
    tests::pause(tests::PauseAt::BeforePark);
}

pub(super) fn disarm() {
    NAMED.with(|cell| {
        if let Some(named) = cell.borrow_mut().as_mut() {
            named.armed = None;
        }
    });
}

pub(super) fn sleep(duration: Duration) {
    use super::{Clock, System};
    SLEEPER.with(|parker| {
        let until = System.now() + duration;
        loop {
            let seen = parker.generation();
            if System.now() >= until {
                return;
            }
            parker.park(&System, Some(until), seen);
        }
    });
}

#[cfg(test)]
#[path = "moved_tests.rs"]
mod tests;
