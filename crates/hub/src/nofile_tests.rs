use std::cell::{Cell, RefCell};
use std::io;

use rustix::process::Rlimit;

use super::{pick_new_soft, raise_with};

#[test]
fn nofile_hard_below_cap_uses_hard_limit() {
    assert_eq!(
        pick_new_soft(Some(1024), Some(61440), Some(256)),
        Some(1024)
    );
}

#[test]
fn nofile_unlimited_hard_uses_cap() {
    assert_eq!(pick_new_soft(None, Some(61440), Some(256)), Some(61440));
}

#[test]
fn nofile_soft_above_target_is_never_lowered() {
    assert_eq!(pick_new_soft(Some(512), None, Some(1024)), None);
}

#[test]
fn nofile_soft_at_target_is_not_reset() {
    assert_eq!(pick_new_soft(Some(1024), None, Some(1024)), None);
}

#[test]
fn nofile_unlimited_soft_is_never_lowered() {
    assert_eq!(pick_new_soft(Some(1024), None, None), None);
}

#[test]
fn nofile_unlimited_hard_without_cap_has_no_target() {
    assert_eq!(pick_new_soft(None, None, Some(256)), None);
}

#[test]
fn nofile_raise_with_applies_cap_and_preserves_hard_maximum() {
    let sets = Cell::new(0);
    let set_value = Cell::new(None);
    let warnings = RefCell::new(Vec::new());
    raise_with(
        || Rlimit {
            current: Some(256),
            maximum: Some(1024),
        },
        || Some(512),
        |new| {
            sets.set(sets.get() + 1);
            set_value.set(Some(new));
            Ok(())
        },
        |message| warnings.borrow_mut().push(message),
    );
    assert_eq!(sets.get(), 1);
    assert_eq!(
        set_value.get(),
        Some(Rlimit {
            current: Some(512),
            maximum: Some(1024),
        })
    );
    assert!(warnings.borrow().is_empty());
}

#[test]
fn nofile_raise_with_never_lowers_the_soft_limit() {
    for current in [Some(1024), None] {
        let sets = Cell::new(0);
        raise_with(
            || Rlimit {
                current,
                maximum: Some(512),
            },
            || None,
            |_| {
                sets.set(sets.get() + 1);
                Ok(())
            },
            |_| {},
        );
        assert_eq!(sets.get(), 0);
    }
}

#[test]
fn nofile_raise_with_warns_once_and_continues_after_set_failure() {
    let sets = Cell::new(0);
    let warnings = RefCell::new(Vec::new());
    raise_with(
        || Rlimit {
            current: Some(256),
            maximum: Some(512),
        },
        || None,
        |_| {
            sets.set(sets.get() + 1);
            Err(io::Error::other("setrlimit denied"))
        },
        |message| warnings.borrow_mut().push(message),
    );
    assert_eq!(sets.get(), 1);
    assert_eq!(warnings.borrow().as_slice(), ["setrlimit denied"]);
}
