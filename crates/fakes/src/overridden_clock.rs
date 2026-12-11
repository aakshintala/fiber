//! Shared method overrides for the fake clock (`docs/testing/fakes.md`,
//! "Fakes"). Unset hooks delegate to the wrapped clock; a test hook that
//! replaces a method deliberately does not call its delegate.

use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};

use support::clock::{Clock, Wake};

use crate::clock::FakeClock;

/// A fake clock with per-method hooks for test-specific observation or
/// replacement.
///
/// Each hook runs while its field is locked. A hook must not touch that hook
/// field, and must call its delegate when it wants the wrapped behaviour.
#[allow(
    clippy::type_complexity,
    reason = "the public hook types mirror the five Clock methods"
)]
pub struct Overridden {
    /// The fake clock used whenever a hook delegates.
    pub inner: Arc<FakeClock>,
    /// A hook for monotonic reads; the closure receives the wrapped read.
    pub on_now: Mutex<Option<Box<dyn FnMut(&dyn Fn() -> Instant) -> Instant + Send>>>,
    /// A hook for wall-clock reads; the closure receives the wrapped read.
    pub on_wall: Mutex<Option<Box<dyn FnMut(&dyn Fn() -> SystemTime) -> SystemTime + Send>>>,
    /// A hook for sleeps; the closure receives the wrapped sleep.
    pub on_sleep: Mutex<Option<Box<dyn FnMut(Duration, &dyn Fn(Duration)) + Send>>>,
    /// A hook for clock waits; the closure receives the wrapped wait.
    pub on_wait_until: Mutex<
        Option<
            Box<
                dyn FnMut(
                        Option<Instant>,
                        &mut dyn FnMut(Option<Duration>),
                        &dyn Fn(Option<Instant>, &mut dyn FnMut(Option<Duration>)),
                    ) + Send,
            >,
        >,
    >,
    /// A hook for waiter registrations; the closure receives the wrapped registration.
    pub on_subscribe: Mutex<Option<Box<dyn FnMut(Weak<dyn Wake>, &dyn Fn(Weak<dyn Wake>)) + Send>>>,
}

impl Overridden {
    /// Wraps `inner` with every hook unset.
    pub fn wrap(inner: &Arc<FakeClock>) -> Self {
        Self {
            inner: Arc::clone(inner),
            on_now: Mutex::new(None),
            on_wall: Mutex::new(None),
            on_sleep: Mutex::new(None),
            on_wait_until: Mutex::new(None),
            on_subscribe: Mutex::new(None),
        }
    }
}

impl Clock for Overridden {
    fn now(&self) -> Instant {
        let mut hook = support::lock(&self.on_now);
        match hook.as_mut() {
            Some(hook) => hook(&|| self.inner.now()),
            None => self.inner.now(),
        }
    }

    fn wall(&self) -> SystemTime {
        let mut hook = support::lock(&self.on_wall);
        match hook.as_mut() {
            Some(hook) => hook(&|| self.inner.wall()),
            None => self.inner.wall(),
        }
    }

    fn sleep(&self, duration: Duration) {
        let mut hook = support::lock(&self.on_sleep);
        match hook.as_mut() {
            Some(hook) => hook(duration, &|duration| self.inner.sleep(duration)),
            None => self.inner.sleep(duration),
        }
    }

    fn wait_until(&self, until: Option<Instant>, wait: &mut dyn FnMut(Option<Duration>)) {
        let mut hook = support::lock(&self.on_wait_until);
        match hook.as_mut() {
            Some(hook) => hook(until, wait, &|until, wait| {
                self.inner.wait_until(until, wait)
            }),
            None => self.inner.wait_until(until, wait),
        }
    }

    fn subscribe(&self, waker: Weak<dyn Wake>) {
        let mut hook = support::lock(&self.on_subscribe);
        match hook.as_mut() {
            Some(hook) => hook(waker, &|waker| self.inner.subscribe(waker)),
            None => self.inner.subscribe(waker),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime};

    use support::clock::{Clock, Wake};

    use crate::Overridden;
    use crate::clock::FakeClock;

    #[derive(Default)]
    struct CountWake(AtomicUsize);

    impl Wake for CountWake {
        fn wake(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (docs/testing.md, \"Waits and timeouts\")"
    )]
    #[test]
    fn unset_hooks_delegate_all_five_methods() {
        let inner = FakeClock::new();
        let clock = Overridden::wrap(&inner);
        let start = inner.origin();
        assert_eq!(clock.now(), start);
        let wall = inner.wall();
        assert_eq!(clock.wall(), wall);

        let sleep = Duration::from_secs(2);
        clock.sleep(sleep);
        assert_eq!(clock.now(), start + sleep);
        assert_eq!(clock.wall(), wall + sleep);

        let future = inner.now().checked_add(Duration::from_secs(1)).unwrap();
        let mut bounds = Vec::new();
        clock.wait_until(Some(future), &mut |bound| bounds.push(bound));
        assert_eq!(bounds, [None]);
        clock.wait_until(Some(inner.now()), &mut |bound| bounds.push(bound));
        assert_eq!(bounds, [None, Some(Duration::ZERO)]);

        let waker = Arc::new(CountWake::default());
        let waker_dyn: Arc<dyn Wake> = waker.clone();
        clock.subscribe(Arc::downgrade(&waker_dyn));
        inner.advance(Duration::from_millis(1));
        assert_eq!(waker.0.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn on_now_observes_and_changes_the_delegated_value() {
        let inner = FakeClock::new();
        let clock = Overridden::wrap(&inner);
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(None));
        let hook_calls = Arc::clone(&calls);
        let hook_seen = Arc::clone(&seen);
        *support::lock(&clock.on_now) = Some(Box::new(move |delegate| {
            hook_calls.fetch_add(1, Ordering::SeqCst);
            let value = delegate();
            *support::lock(&hook_seen) = Some(value);
            value.checked_add(Duration::from_secs(1)).unwrap()
        }));

        assert_eq!(clock.now(), inner.origin() + Duration::from_secs(1));
        assert_eq!(*support::lock(&seen), Some(inner.origin()));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn on_wall_can_replace_the_wrapped_value() {
        let inner = FakeClock::new();
        let clock = Overridden::wrap(&inner);
        let replacement = SystemTime::UNIX_EPOCH + Duration::from_secs(1234);
        *support::lock(&clock.on_wall) = Some(Box::new(move |_| replacement));

        assert_eq!(clock.wall(), replacement);
        assert_ne!(clock.wall(), inner.wall());
    }

    #[test]
    fn on_sleep_can_signal_around_delegation_or_skip_it() {
        let inner = FakeClock::new();
        let clock = Overridden::wrap(&inner);
        let start = inner.now();
        let order = Arc::new(Mutex::new(Vec::new()));
        let hook_order = Arc::clone(&order);
        *support::lock(&clock.on_sleep) = Some(Box::new(move |duration, delegate| {
            support::lock(&hook_order).push("before");
            delegate(duration);
            support::lock(&hook_order).push("after");
        }));

        clock.sleep(Duration::from_secs(2));
        assert_eq!(*support::lock(&order), ["before", "after"]);
        assert_eq!(inner.now(), start + Duration::from_secs(2));

        *support::lock(&clock.on_sleep) = Some(Box::new(|_, _| {}));
        clock.sleep(Duration::from_secs(3));
        assert_eq!(inner.now(), start + Duration::from_secs(2));
    }

    #[test]
    fn on_wait_until_can_wrap_the_delegate_or_stub_it() {
        let inner = FakeClock::new();
        let clock = Overridden::wrap(&inner);
        let until = inner.origin();
        let order = Arc::new(Mutex::new(Vec::new()));
        let hook_order = Arc::clone(&order);
        *support::lock(&clock.on_wait_until) = Some(Box::new(move |until, wait, delegate| {
            support::lock(&hook_order).push("before");
            delegate(until, &mut |bound| {
                support::lock(&hook_order).push("delegated");
                wait(bound);
            });
            support::lock(&hook_order).push("after");
        }));

        let mut bounds = Vec::new();
        clock.wait_until(Some(until), &mut |bound| bounds.push(bound));
        assert_eq!(bounds, [Some(Duration::ZERO)]);
        assert_eq!(*support::lock(&order), ["before", "delegated", "after"]);

        *support::lock(&clock.on_wait_until) = Some(Box::new(|_, wait, _| {
            wait(Some(Duration::from_secs(7)));
        }));
        clock.wait_until(None, &mut |bound| bounds.push(bound));
        assert_eq!(bounds, [Some(Duration::ZERO), Some(Duration::from_secs(7))]);
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (docs/testing.md, \"Waits and timeouts\")"
    )]
    #[test]
    fn on_subscribe_can_record_and_delegate_or_replace_registration() {
        let inner = FakeClock::new();
        let clock = Overridden::wrap(&inner);
        let registered = Arc::new(AtomicUsize::new(0));
        let hook_registered = Arc::clone(&registered);
        *support::lock(&clock.on_subscribe) = Some(Box::new(move |waker, delegate| {
            hook_registered.fetch_add(1, Ordering::SeqCst);
            delegate(waker);
        }));

        let first = Arc::new(CountWake::default());
        let first_dyn: Arc<dyn Wake> = first.clone();
        clock.subscribe(Arc::downgrade(&first_dyn));
        inner.advance(Duration::from_millis(1));
        assert_eq!(registered.load(Ordering::SeqCst), 1);
        assert_eq!(first.0.load(Ordering::SeqCst), 1);

        *support::lock(&clock.on_subscribe) = Some(Box::new(|_, _| {}));
        let second = Arc::new(CountWake::default());
        let second_dyn: Arc<dyn Wake> = second.clone();
        clock.subscribe(Arc::downgrade(&second_dyn));
        inner.advance(Duration::from_millis(1));
        assert_eq!(first.0.load(Ordering::SeqCst), 2);
        assert_eq!(second.0.load(Ordering::SeqCst), 0);
    }
}
