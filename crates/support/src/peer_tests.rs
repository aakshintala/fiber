//! The peer credential, the ancestor walk, the predicate walk and both
//! platform parsers. The `KERN_PROCARGS2` parser tests pin the exact word
//! slicing; the predicate-walk tests pin owner-first reads and same-owner
//! membership.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code"
)]

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
#[cfg(target_os = "macos")]
use std::sync::mpsc;
#[cfg(target_os = "macos")]
use std::thread;

use super::{
    EffectiveUid, ExitState, IncompleteWalk, KernelProcessRead, Pid, ProcessInfo, ProcessRead,
    ReadError, within_dir,
};
use crate::clock::{Clock, Manual};
use crate::deadline::Deadline;
use rustix::process::Signal;

#[cfg(target_os = "macos")]
fn within<T: Send + 'static>(
    what: &str,
    deadline: Deadline,
    work: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let _sent = done.send(work());
    });
    let waited = deadline.left();
    match deadline.recv(&finished) {
        Ok(value) => value,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            panic!("waited {waited:?} for {what}");
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            panic!("the wait for {what} ended without a result");
        }
    }
}

/// A scripted process tree: parents, owners and argument vectors by pid,
/// with named unreadable pids and recorded argument-vector reads.
#[derive(Default)]
struct Script {
    parents: HashMap<Pid, Pid>,
    euids: HashMap<Pid, EffectiveUid>,
    argvs: HashMap<Pid, Vec<Vec<u8>>>,
    unreadable_parent: Vec<Pid>,
    unreadable_euid: Vec<Pid>,
    unreadable_argv: Vec<Pid>,
    invalid_argv: Vec<Pid>,
    denied_cmdline: Vec<Pid>,
    missing_cmdline: Vec<Pid>,
    exit_states: HashMap<Pid, ExitState>,
    /// A process exit can change its child's parent immediately before the
    /// walk re-reads that parent.
    reparent_on_exit: HashMap<Pid, (Pid, Pid)>,
    unreadable_current: bool,
    argv_reads: std::cell::RefCell<Vec<Pid>>,
    /// Staged mid-walk exits, each fired once by the read it targets, in
    /// walk order so consecutive exits re-home the same child twice.
    flips: std::cell::RefCell<Vec<MidWalkFlip>>,
    /// Pids whose parent was read, in call order.
    parent_reads: std::cell::RefCell<Vec<Pid>>,
    /// The child's parent as the walk sees it after the flip fired: a
    /// pid re-homes the child, while `None` removes its parent row so a
    /// re-read fails too.
    reparented: std::cell::RefCell<HashMap<Pid, Option<Pid>>>,
    /// Exited pids, whose rows the flip dropped: every later read of one
    /// fails.
    exited: std::cell::RefCell<Vec<Pid>>,
}

/// A one-shot exit staged on a scripted tree: the first effective-uid or
/// parent read of `old_parent` after the parent read returned it for
/// `child` re-homes `child` to `new_parent`, then fails that read. A
/// `new_parent` equal to `old_parent` leaves the tree alone, and `None`
/// removes the child's parent row. The exited parent's own rows vanish
/// with it, so a later read of it fails.
struct MidWalkFlip {
    child: Pid,
    old_parent: Pid,
    new_parent: Option<Pid>,
    fail_parent: bool,
}

impl Script {
    /// The child's parent as the walk currently sees it: the re-homed
    /// view after an earlier flip fired, else the staged tree.
    fn effective_parent(&self, child: Pid) -> Option<Pid> {
        if let Some(view) = self.reparented.borrow().get(&child).copied() {
            return view;
        }
        self.parents.get(&child).copied()
    }

    /// Fire the staged exit when this read is the one it targets: the
    /// read that follows the parent read which returned the old parent
    /// for the flip's child. Re-homes the child, drops the exited
    /// parent's rows, and reports that this read fails. Each staged flip
    /// fires once, in walk order.
    fn fire_flip(&self, pid: Pid, is_parent_read: bool) -> bool {
        let at = self.flips.borrow().iter().position(|flip| {
            is_parent_read == flip.fail_parent
                && pid == flip.old_parent
                && self.parent_reads.borrow().contains(&flip.child)
                && self.effective_parent(flip.child) == Some(flip.old_parent)
        });
        let Some(at) = at else {
            return false;
        };
        let flip = self.flips.borrow_mut().remove(at);
        self.reparented
            .borrow_mut()
            .insert(flip.child, flip.new_parent);
        self.exited.borrow_mut().push(flip.old_parent);
        true
    }
}

fn scripted_read_error(pid: Pid, what: &'static str) -> ReadError {
    let (error_kind, raw_os_error) = match what {
        "parent" => (std::io::ErrorKind::NotFound, Some(3)),
        "euid" => (std::io::ErrorKind::PermissionDenied, Some(13)),
        "argv" => (std::io::ErrorKind::NotFound, Some(2)),
        _ => (std::io::ErrorKind::Other, None),
    };
    ReadError::Unreadable {
        pid,
        what,
        error_kind,
        raw_os_error,
    }
}

impl ProcessRead for Script {
    fn current_euid(&self) -> Result<EffectiveUid, ReadError> {
        if self.unreadable_current {
            return Err(scripted_read_error(Pid(0), "euid"));
        }
        Ok(EffectiveUid(1000))
    }

    fn euid(&self, pid: Pid) -> Result<EffectiveUid, ReadError> {
        if self.fire_flip(pid, false) {
            return Err(scripted_read_error(pid, "euid"));
        }
        if self.exited.borrow().contains(&pid) {
            return Err(scripted_read_error(pid, "euid"));
        }
        if self.unreadable_euid.contains(&pid) {
            return Err(scripted_read_error(pid, "euid"));
        }
        self.euids
            .get(&pid)
            .copied()
            .ok_or_else(|| scripted_read_error(pid, "euid"))
    }

    fn exit_state(&self, pid: Pid) -> Result<ExitState, ReadError> {
        if let Some((child, parent)) = self.reparent_on_exit.get(&pid) {
            self.reparented.borrow_mut().insert(*child, Some(*parent));
        }
        Ok(self
            .exit_states
            .get(&pid)
            .copied()
            .unwrap_or(ExitState::Alive))
    }

    fn parent(&self, pid: Pid) -> Result<Pid, ReadError> {
        if self.fire_flip(pid, true) {
            return Err(scripted_read_error(pid, "parent"));
        }
        self.parent_reads.borrow_mut().push(pid);
        if self.exited.borrow().contains(&pid) {
            return Err(scripted_read_error(pid, "parent"));
        }
        if let Some(view) = self.reparented.borrow().get(&pid).copied() {
            return view.ok_or_else(|| scripted_read_error(pid, "parent"));
        }
        if self.unreadable_parent.contains(&pid) {
            return Err(scripted_read_error(pid, "parent"));
        }
        self.parents
            .get(&pid)
            .copied()
            .ok_or_else(|| scripted_read_error(pid, "parent"))
    }

    fn argv(&self, pid: Pid) -> Result<Vec<Vec<u8>>, ReadError> {
        self.argv_reads.borrow_mut().push(pid);
        if self.unreadable_argv.contains(&pid) {
            return Err(scripted_read_error(pid, "argv"));
        }
        if self.missing_cmdline.contains(&pid) {
            // The process exited: its child is reparented as the read fails.
            if let Some((child, parent)) = self.reparent_on_exit.get(&pid) {
                self.reparented.borrow_mut().insert(*child, Some(*parent));
            }
            return Err(ReadError::Unreadable {
                pid,
                what: "cmdline",
                error_kind: std::io::ErrorKind::NotFound,
                raw_os_error: Some(2),
            });
        }
        if self.denied_cmdline.contains(&pid) {
            return Err(ReadError::Unreadable {
                pid,
                what: "cmdline",
                error_kind: std::io::ErrorKind::PermissionDenied,
                raw_os_error: Some(13),
            });
        }
        if self.invalid_argv.contains(&pid) {
            return Err(ReadError::Unreadable {
                pid,
                what: "cmdline",
                error_kind: std::io::ErrorKind::InvalidData,
                raw_os_error: None,
            });
        }
        self.argvs
            .get(&pid)
            .cloned()
            .ok_or_else(|| scripted_read_error(pid, "argv"))
    }
}

#[test]
fn ancestors_walk_strict_ancestors_through_pid_1() {
    let read = Script {
        parents: [(Pid(100), Pid(50)), (Pid(50), Pid(1)), (Pid(1), Pid(0))]
            .into_iter()
            .collect(),
        euids: [(Pid(50), EffectiveUid(1000)), (Pid(1), EffectiveUid(0))]
            .into_iter()
            .collect(),
        ..Script::default()
    };
    let ancestors = super::ancestors(Pid(100), &read).unwrap();
    assert!(ancestors.contains(&ProcessInfo {
        pid: Pid(50),
        euid: EffectiveUid(1000),
    }));
    assert!(ancestors.contains(&ProcessInfo {
        pid: Pid(1),
        euid: EffectiveUid(0),
    }));
}

#[test]
fn ancestors_stop_at_a_zero_parent_without_reading_its_owner() {
    let read = Script {
        parents: [(Pid(100), Pid(0))].into_iter().collect(),
        unreadable_euid: vec![Pid(0)],
        ..Script::default()
    };
    assert_eq!(super::ancestors(Pid(100), &read).unwrap(), []);
}

#[test]
fn ancestors_name_an_unreadable_owner() {
    let read = Script {
        parents: [(Pid(100), Pid(50))].into_iter().collect(),
        unreadable_euid: vec![Pid(50)],
        ..Script::default()
    };
    assert_eq!(super::ancestors(Pid(100), &read).unwrap_err().pid, Pid(50));
}

#[test]
fn ancestors_treat_pid_1_as_root_when_its_owner_is_unreadable() {
    let read = Script {
        parents: [(Pid(100), Pid(1)), (Pid(1), Pid(0))].into_iter().collect(),
        unreadable_euid: vec![Pid(1)],
        ..Script::default()
    };
    assert_eq!(
        super::ancestors(Pid(100), &read).unwrap(),
        [ProcessInfo {
            pid: Pid(1),
            euid: EffectiveUid(0),
        }]
    );
}

#[test]
fn ancestors_still_name_an_unreadable_non_init_owner() {
    let read = Script {
        parents: [(Pid(100), Pid(50))].into_iter().collect(),
        unreadable_euid: vec![Pid(50)],
        ..Script::default()
    };
    assert_eq!(super::ancestors(Pid(100), &read).unwrap_err().pid, Pid(50));
}

#[test]
fn ancestors_name_an_unreadable_parent() {
    let read = Script {
        parents: [(Pid(100), Pid(50))].into_iter().collect(),
        unreadable_parent: vec![Pid(50)],
        euids: [(Pid(50), EffectiveUid(1000))].into_iter().collect(),
        ..Script::default()
    };
    assert_eq!(super::ancestors(Pid(100), &read).unwrap_err().pid, Pid(50));
}

/// A 100 -> 50 -> 70 -> 1 tree with a staged exit of PID 50: the first
/// owner or parent read of PID 50 after the parent read returns it for
/// PID 100 re-homes PID 100 to `new_parent`, then fails. PID 60's row
/// points at PID 70, so a re-homed walk can continue through it.
fn exiting_parent_tree(new_parent: Option<Pid>, fail_parent: bool) -> Script {
    Script {
        parents: [
            (Pid(100), Pid(50)),
            (Pid(50), Pid(70)),
            (Pid(60), Pid(70)),
            (Pid(70), Pid(1)),
            (Pid(1), Pid(0)),
        ]
        .into_iter()
        .collect(),
        euids: [
            (Pid(50), EffectiveUid(1000)),
            (Pid(60), EffectiveUid(1000)),
            (Pid(70), EffectiveUid(1000)),
            (Pid(1), EffectiveUid(0)),
        ]
        .into_iter()
        .collect(),
        flips: std::cell::RefCell::new(vec![MidWalkFlip {
            child: Pid(100),
            old_parent: Pid(50),
            new_parent,
            fail_parent,
        }]),
        ..Script::default()
    }
}

#[test]
fn ancestors_reparented_mid_walk_continues_from_the_new_parent() {
    let read = exiting_parent_tree(Some(Pid(60)), false);
    let found = super::ancestors(Pid(100), &read).expect("the walk continues from the new parent");
    assert_eq!(
        found,
        [
            ProcessInfo {
                pid: Pid(60),
                euid: EffectiveUid(1000),
            },
            ProcessInfo {
                pid: Pid(70),
                euid: EffectiveUid(1000),
            },
            ProcessInfo {
                pid: Pid(1),
                euid: EffectiveUid(0),
            },
        ]
    );
}

#[test]
fn ancestors_refuse_when_the_re_read_parent_is_unchanged() {
    let read = exiting_parent_tree(Some(Pid(50)), false);
    assert_incomplete_walk(
        super::ancestors(Pid(100), &read).unwrap_err(),
        Pid(50),
        "euid",
        std::io::ErrorKind::PermissionDenied,
        Some(13),
        1,
        Pid(100),
    );
}

#[test]
fn ancestors_treat_a_re_read_pid_1_as_root() {
    // A re-homed child of PID 1 walks from PID 1, where the root
    // exemption still applies to an unreadable owner.
    let read = Script {
        unreadable_euid: vec![Pid(1)],
        ..exiting_parent_tree(Some(Pid(1)), false)
    };
    assert_eq!(
        super::ancestors(Pid(100), &read).unwrap(),
        [ProcessInfo {
            pid: Pid(1),
            euid: EffectiveUid(0),
        }]
    );
}

#[test]
fn ancestors_refuse_when_the_re_homed_parent_owner_is_unreadable() {
    let read = Script {
        unreadable_euid: vec![Pid(60)],
        ..exiting_parent_tree(Some(Pid(60)), false)
    };
    assert_incomplete_walk(
        super::ancestors(Pid(100), &read).unwrap_err(),
        Pid(60),
        "euid",
        std::io::ErrorKind::PermissionDenied,
        Some(13),
        1,
        Pid(100),
    );
}

#[test]
fn ancestors_name_the_child_when_the_re_read_parent_fails() {
    let read = exiting_parent_tree(None, false);
    assert_incomplete_walk(
        super::ancestors(Pid(100), &read).unwrap_err(),
        Pid(100),
        "parent",
        std::io::ErrorKind::NotFound,
        Some(3),
        0,
        Pid(100),
    );
}

#[test]
fn ancestors_continues_when_the_parent_vanishes_after_its_owner_read() {
    // PID 50 exits after its owner is read, re-homing PID 100 to PID 60:
    // the walk drops PID 50, re-reads PID 100's parent once and continues
    // from the changed parent, leaving PID 50 off the list so no
    // same-owner argument read can refuse on it.
    let read = exiting_parent_tree(Some(Pid(60)), true);
    assert_eq!(
        super::ancestors(Pid(100), &read).unwrap(),
        [
            ProcessInfo {
                pid: Pid(60),
                euid: EffectiveUid(1000),
            },
            ProcessInfo {
                pid: Pid(70),
                euid: EffectiveUid(1000),
            },
            ProcessInfo {
                pid: Pid(1),
                euid: EffectiveUid(0),
            },
        ]
    );
}

#[test]
fn ancestors_continues_through_two_consecutive_parent_exits() {
    // PID 50 exits after its owner is read, re-homing PID 100 to PID 60,
    // then PID 60 exits before its own parent is read, re-homing PID 100
    // to PID 70: the second recovery must re-read PID 100's parent (now
    // 70), not the vanished PID 50's, so the walk continues through 70.
    let read = exiting_parent_tree(Some(Pid(60)), true);
    read.flips.borrow_mut().push(MidWalkFlip {
        child: Pid(100),
        old_parent: Pid(60),
        new_parent: Some(Pid(70)),
        fail_parent: true,
    });
    assert_eq!(
        super::ancestors(Pid(100), &read).unwrap(),
        [
            ProcessInfo {
                pid: Pid(70),
                euid: EffectiveUid(1000),
            },
            ProcessInfo {
                pid: Pid(1),
                euid: EffectiveUid(0),
            },
        ]
    );
}

#[test]
fn ancestors_refuse_when_the_parent_reread_is_unchanged() {
    let read = exiting_parent_tree(Some(Pid(50)), true);
    assert_incomplete_walk(
        super::ancestors(Pid(100), &read).unwrap_err(),
        Pid(50),
        "parent",
        std::io::ErrorKind::NotFound,
        Some(3),
        1,
        Pid(100),
    );
}

#[test]
fn ancestors_name_the_predecessor_when_the_parent_reread_fails() {
    let read = exiting_parent_tree(None, true);
    assert_incomplete_walk(
        super::ancestors(Pid(100), &read).unwrap_err(),
        Pid(100),
        "parent",
        std::io::ErrorKind::NotFound,
        Some(3),
        0,
        Pid(100),
    );
}

#[test]
fn ancestors_name_the_target_when_its_own_parent_is_unreadable() {
    let read = Script {
        parents: [(Pid(100), Pid(50))].into_iter().collect(),
        unreadable_parent: vec![Pid(100)],
        ..Script::default()
    };
    assert_eq!(super::ancestors(Pid(100), &read).unwrap_err().pid, Pid(100));
}

#[test]
fn ancestors_name_a_repeated_pid() {
    let read = Script {
        parents: [(Pid(100), Pid(50)), (Pid(50), Pid(100))]
            .into_iter()
            .collect(),
        euids: [
            (Pid(100), EffectiveUid(1000)),
            (Pid(50), EffectiveUid(1000)),
        ]
        .into_iter()
        .collect(),
        ..Script::default()
    };
    assert_eq!(super::ancestors(Pid(100), &read).unwrap_err().pid, Pid(100));
}

#[test]
fn ancestors_name_a_self_parent_pid() {
    let read = Script {
        parents: [(Pid(100), Pid(100))].into_iter().collect(),
        euids: [(Pid(100), EffectiveUid(1000))].into_iter().collect(),
        ..Script::default()
    };
    assert_eq!(super::ancestors(Pid(100), &read).unwrap_err().pid, Pid(100));
}

/// A chain of `depth` strict ancestors ending at PID 1: pids
/// `start + 1` through `start + depth`, then PID 1.
fn chain(start: u32, depth: usize) -> Script {
    let mut parents: HashMap<Pid, Pid> = HashMap::new();
    let mut euids: HashMap<Pid, EffectiveUid> = HashMap::new();
    let mut child = Pid(start);
    for step in 1..=depth {
        let parent = Pid(start + u32::try_from(step).expect("test chain fits in u32"));
        parents.insert(child, parent);
        euids.insert(parent, EffectiveUid(1000));
        child = parent;
    }
    parents.insert(child, Pid(1));
    euids.insert(Pid(1), EffectiveUid(0));
    Script {
        parents,
        euids,
        ..Script::default()
    }
}

fn empty_argv_tree() -> Script {
    Script {
        parents: [
            (Pid(100), Pid(50)),
            (Pid(50), Pid(1)),
            (Pid(60), Pid(70)),
            (Pid(70), Pid(1)),
            (Pid(1), Pid(0)),
        ]
        .into_iter()
        .collect(),
        euids: [
            (Pid(50), EffectiveUid(1000)),
            (Pid(60), EffectiveUid(1000)),
            (Pid(70), EffectiveUid(1000)),
            (Pid(1), EffectiveUid(0)),
        ]
        .into_iter()
        .collect(),
        argvs: [(Pid(60), Vec::new())].into_iter().collect(),
        invalid_argv: vec![Pid(50)],
        ..Script::default()
    }
}

#[test]
fn walk_rehomes_an_empty_cmdline_exiting_ancestor_to_the_boundary() {
    let mut read = empty_argv_tree();
    read.exit_states.insert(Pid(50), ExitState::Dead);
    read.reparent_on_exit.insert(Pid(50), (Pid(100), Pid(60)));
    let clock = Manual::new();

    let bounded = super::walk_ancestors_until(
        Pid(100),
        Pid(70),
        &read,
        clock.as_ref(),
        |_| false,
        |_| false,
    )
    .expect("the walk follows the new parent to its boundary");

    assert!(bounded.reached_boundary);
    assert_eq!(bounded.walk.parent_pid, Some(Pid(60)));
    assert_eq!(bounded.walk.grandparent_pid, Some(Pid(70)));
}

#[test]
fn walk_reports_an_alive_empty_cmdline_at_its_ancestor_depth() {
    let read = empty_argv_tree();
    let clock = Manual::new();

    assert_incomplete_walk(
        super::walk_ancestors(Pid(100), &read, clock.as_ref(), |_| false, |_| false).unwrap_err(),
        Pid(50),
        "cmdline",
        std::io::ErrorKind::InvalidData,
        None,
        1,
        Pid(100),
    );
}

#[test]
fn walk_does_not_rehome_an_empty_cmdline_when_the_parent_is_unchanged() {
    let mut read = empty_argv_tree();
    read.exit_states.insert(Pid(50), ExitState::Dead);
    let clock = Manual::new();

    assert_incomplete_walk(
        super::walk_ancestors(Pid(100), &read, clock.as_ref(), |_| false, |_| false).unwrap_err(),
        Pid(50),
        "cmdline_exiting",
        std::io::ErrorKind::InvalidData,
        None,
        1,
        Pid(100),
    );
}

#[test]
fn walk_does_not_resolve_a_non_invalid_empty_cmdline_error() {
    let mut read = empty_argv_tree();
    read.invalid_argv.clear();
    read.unreadable_argv.push(Pid(50));
    read.exit_states.insert(Pid(50), ExitState::Dead);
    read.reparent_on_exit.insert(Pid(50), (Pid(100), Pid(60)));
    let clock = Manual::new();

    assert_incomplete_walk(
        super::walk_ancestors(Pid(100), &read, clock.as_ref(), |_| false, |_| false).unwrap_err(),
        Pid(50),
        "argv",
        std::io::ErrorKind::NotFound,
        Some(2),
        1,
        Pid(100),
    );
}

#[test]
fn walk_does_not_resolve_a_cmdline_error_that_is_neither_empty_nor_missing() {
    let mut read = empty_argv_tree();
    read.invalid_argv.clear();
    read.denied_cmdline.push(Pid(50));
    read.exit_states.insert(Pid(50), ExitState::Dead);
    read.reparent_on_exit.insert(Pid(50), (Pid(100), Pid(60)));
    let clock = Manual::new();

    assert_incomplete_walk(
        super::walk_ancestors(Pid(100), &read, clock.as_ref(), |_| false, |_| false).unwrap_err(),
        Pid(50),
        "cmdline",
        std::io::ErrorKind::PermissionDenied,
        Some(13),
        1,
        Pid(100),
    );
}

#[test]
fn walk_rereads_the_parent_once_after_a_missing_cmdline() {
    let mut read = empty_argv_tree();
    read.invalid_argv.clear();
    read.missing_cmdline.push(Pid(50));
    read.reparent_on_exit.insert(Pid(50), (Pid(100), Pid(60)));
    let clock = Manual::new();

    let bounded = super::walk_ancestors_until(
        Pid(100),
        Pid(70),
        &read,
        clock.as_ref(),
        |_| false,
        |_| false,
    )
    .expect("a changed parent resumes the walk");
    assert_eq!(bounded.walk.parent_pid, Some(Pid(60)));

    let unchanged = {
        let mut read = empty_argv_tree();
        read.invalid_argv.clear();
        read.missing_cmdline.push(Pid(50));
        read
    };
    assert_incomplete_walk(
        super::walk_ancestors(Pid(100), &unchanged, clock.as_ref(), |_| false, |_| false)
            .unwrap_err(),
        Pid(50),
        "cmdline_exiting",
        std::io::ErrorKind::NotFound,
        Some(2),
        1,
        Pid(100),
    );
}

#[test]
fn walk_waits_until_the_empty_cmdline_exit_deadline() {
    let mut read = empty_argv_tree();
    read.exit_states.insert(Pid(50), ExitState::Exiting);
    let clock = Manual::new();
    let start = clock.now();

    assert_incomplete_walk(
        super::walk_ancestors(Pid(100), &read, clock.as_ref(), |_| false, |_| false).unwrap_err(),
        Pid(50),
        "cmdline_exiting",
        std::io::ErrorKind::InvalidData,
        None,
        1,
        Pid(100),
    );
    assert_eq!(
        clock.now().duration_since(start),
        std::time::Duration::from_millis(100)
    );
}

#[test]
fn ancestors_allow_4096_ancestors() {
    let found = super::ancestors(Pid(10_000), &chain(10_000, 4096)).unwrap();
    assert!(found.iter().any(|ancestor| ancestor.pid == Pid(1)));
}

#[test]
fn ancestors_name_the_4097th_ancestor() {
    assert_eq!(
        super::ancestors(Pid(10_000), &chain(10_000, 4097))
            .unwrap_err()
            .pid,
        Pid(14_097)
    );
}

#[test]
fn peer_pid_of_a_socket_pair_is_the_caller() {
    let caller = Pid(std::process::id());
    assert_ne!(
        caller,
        Pid(1),
        "this test must distinguish a fabricated PID 1"
    );
    let (first, second) = UnixStream::pair().unwrap();
    assert_eq!(super::peer_pid(&first).unwrap(), caller);
    assert_eq!(super::peer_pid(&second).unwrap(), caller);
}

#[test]
fn the_caller_reads_its_own_kernel_identity() {
    let read = KernelProcessRead;
    assert_eq!(
        read.current_euid().unwrap(),
        EffectiveUid(rustix::process::geteuid().as_raw())
    );
    let pid = Pid(std::process::id());
    let caller_euid = EffectiveUid(rustix::process::geteuid().as_raw());
    assert!(
        caller_euid > EffectiveUid(1),
        "the kernel reader test needs a non-root uid"
    );
    assert_eq!(read.euid(pid).unwrap(), caller_euid);
    let ppid = Pid(u32::try_from(rustix::process::getppid().unwrap().as_raw_pid()).unwrap());
    assert!(
        ppid > Pid(1),
        "the kernel reader test needs a non-init parent"
    );
    assert_eq!(read.parent(pid).unwrap(), ppid);
    let argv = read.argv(pid).unwrap();
    let expected: Vec<Vec<u8>> = std::env::args_os()
        .map(|arg| arg.as_encoded_bytes().to_vec())
        .collect();
    assert_eq!(argv, expected);
    // A spawned child reads the same way: its parent is the caller and
    // its owner matches the caller's. Both are set at fork, so they need
    // no wait. The argument vector is exact only once the child execs: a
    // read mid-exec sees an empty vector, and a pre-exec read sees the
    // spawner's own, so the test polls for the spawned words within a wall
    // deadline (`docs/testing.md`, "Waits and timeouts"). The child runs
    // in its own process group, and the guard kills that group and reaps
    // the child on every exit path, so an assertion or timeout never leaks
    // it.
    struct ChildGuard {
        child: std::process::Child,
        group: u32,
    }
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            match crate::group::signal(self.group, Signal::KILL) {
                Ok(()) | Err(_) => {}
            }
            match self.child.wait() {
                Ok(_) | Err(_) => {}
            }
            assert!(
                !crate::group::alive(self.group),
                "the kernel reader test left its helper group behind"
            );
        }
    }
    let child = {
        use std::os::unix::process::CommandExt as _;
        std::process::Command::new("sleep")
            .arg("60")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .spawn()
            .expect("the kernel reader test spawns a helper child")
    };
    let guard = ChildGuard {
        group: child.id(),
        child,
    };
    let child_pid = Pid(guard.group);
    assert_eq!(read.parent(child_pid).unwrap(), pid);
    assert_eq!(read.euid(child_pid).unwrap(), caller_euid);
    let wanted = [b"sleep".to_vec(), b"60".to_vec()];
    let deadline = Deadline::after(std::time::Duration::from_secs(10));
    let argv = loop {
        let argv = read.argv(child_pid).unwrap_or_default();
        if argv == wanted || deadline.left().is_zero() {
            break argv;
        }
        std::thread::yield_now();
    };
    assert_eq!(argv, wanted);
}

fn expected_read_error(
    pid: Pid,
    what: &'static str,
    error_kind: std::io::ErrorKind,
    raw_os_error: Option<i32>,
) -> ReadError {
    ReadError::Unreadable {
        pid,
        what,
        error_kind,
        raw_os_error,
    }
}

#[cfg(target_os = "linux")]
#[test]
fn proc_read_preserves_the_os_error_kind_and_code() {
    let error = super::read_proc(Pid(u32::MAX), "stat").unwrap_err();
    assert_eq!(
        error,
        expected_read_error(Pid(u32::MAX), "stat", std::io::ErrorKind::NotFound, Some(2),)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn status_reports_the_second_uid_field() {
    let bytes = b"Name:\ttest\nGid:\t1000\t1000\t1000\t1000\nUid:\t1000\t2000\t1000\t1000\n";
    assert_eq!(
        super::parse_status_euid(bytes, Pid(7)).unwrap(),
        EffectiveUid(2000)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn status_without_a_uid_line_is_unreadable() {
    let bytes = b"Name:\ttest\nGid:\t1000\t1000\t1000\t1000\n";
    assert_eq!(
        super::parse_status_euid(bytes, Pid(7)).unwrap_err(),
        expected_read_error(Pid(7), "status", std::io::ErrorKind::InvalidData, None,)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn stat_reads_the_parent_past_a_tricky_command_name() {
    let bytes = b"123 (my ) proc) R 567 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0";
    assert_eq!(super::parse_stat_parent(bytes, Pid(123)).unwrap(), Pid(567));
}

#[cfg(target_os = "linux")]
#[test]
fn stat_classifies_exit_flags_and_dead_states() {
    // `proc_pid_stat(5)`: after the command name come state (3), ppid (4),
    // pgrp, session, tty_nr, tpgid, flags (9) and minflt (10).
    let stat = |state: &str, flags: u32, minflt: u32| {
        format!("123 (name ) with ) parens) {state} 567 0 0 0 0 {flags} {minflt} 0 0").into_bytes()
    };

    assert_eq!(
        super::parse_exit_state(&stat("Z", 0, 0), Pid(123)).unwrap(),
        ExitState::Dead
    );
    assert_eq!(
        super::parse_exit_state(&stat("X", 0, 0), Pid(123)).unwrap(),
        ExitState::Dead
    );
    assert_eq!(
        super::parse_exit_state(&stat("R", 3, 4), Pid(123)).unwrap(),
        ExitState::Alive,
        "a minflt with the exit bit set is not the flags field"
    );
    assert_eq!(
        super::parse_exit_state(&stat("R", 0, 4), Pid(123)).unwrap(),
        ExitState::Alive
    );
    assert_eq!(
        super::parse_exit_state(&stat("R", 4, 0), Pid(123)).unwrap(),
        ExitState::Exiting,
        "the flags field carries PF_EXITING"
    );
    assert_eq!(
        super::parse_exit_state(&stat("R", 5, 0), Pid(123)).unwrap(),
        ExitState::Exiting
    );
    assert_eq!(
        super::parse_exit_state(b"123 (short) R 1 2 3 4 5 4", Pid(123)).unwrap(),
        ExitState::Exiting,
        "flags is the last field this read needs"
    );
    assert_eq!(
        super::parse_exit_state(b"123 (short) R 1 2 3 4 5", Pid(123)).unwrap_err(),
        expected_read_error(Pid(123), "stat", std::io::ErrorKind::InvalidData, None,),
        "one field fewer than flags is unreadable"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn stat_without_a_close_paren_is_unreadable() {
    let bytes = b"123 R 567";
    assert_eq!(
        super::parse_stat_parent(bytes, Pid(123)).unwrap_err(),
        expected_read_error(Pid(123), "stat", std::io::ErrorKind::InvalidData, None,)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn cmdline_splits_on_nul_and_drops_one_trailing_nul() {
    assert_eq!(
        super::parse_cmdline_argv(b"fiber\0session\0--id=s_1\0", Pid(7)).unwrap(),
        [b"fiber".to_vec(), b"session".to_vec(), b"--id=s_1".to_vec()]
    );
    assert_eq!(
        super::parse_cmdline_argv(b"fiber\0session", Pid(7)).unwrap(),
        [b"fiber".to_vec(), b"session".to_vec()]
    );
    assert_eq!(
        super::parse_cmdline_argv(b"", Pid(7)).unwrap_err(),
        expected_read_error(Pid(7), "cmdline", std::io::ErrorKind::InvalidData, None,)
    );
}

/// A `KERN_PROCARGS2` buffer: `argc`, the exec path, padding, then the
/// words and the environment that follows them.
fn procargs2(argc: i32, exec: &[u8], pad: usize, words: &[&[u8]]) -> Vec<u8> {
    let mut buffer = Vec::new();
    buffer.extend_from_slice(&argc.to_ne_bytes());
    buffer.extend_from_slice(exec);
    buffer.push(0);
    buffer.extend(std::iter::repeat_n(0, pad));
    for word in words {
        buffer.extend_from_slice(word);
        buffer.push(0);
    }
    buffer.extend_from_slice(b"ENVIRONMENT=1\0");
    buffer
}

#[test]
fn procargs2_returns_exactly_argc_words_past_the_padding() {
    let buffer = procargs2(
        3,
        b"/bin/fiber",
        5,
        &[b"/bin/fiber", b"session", b"--id=s_1"],
    );
    assert_eq!(
        super::parse_procargs2(&buffer, Pid(7)).unwrap(),
        [
            b"/bin/fiber".to_vec(),
            b"session".to_vec(),
            b"--id=s_1".to_vec()
        ]
    );
}

#[test]
fn procargs2_refuses_a_short_buffer_with_the_pid() {
    for buffer in [
        vec![],
        vec![1, 0],
        procargs2(3, b"/bin/fiber", 5, &[b"/bin/fiber"]),
    ] {
        assert_eq!(
            super::parse_procargs2(&buffer, Pid(7)).unwrap_err(),
            expected_read_error(Pid(7), "argv", std::io::ErrorKind::InvalidData, None,)
        );
    }
}

#[test]
fn procargs2_refuses_a_missing_or_empty_count_or_exec() {
    assert_eq!(
        super::parse_procargs2(&procargs2(0, b"/bin/fiber", 0, &[]), Pid(7)).unwrap_err(),
        expected_read_error(Pid(7), "argv", std::io::ErrorKind::InvalidData, None,)
    );
    let mut buffer = procargs2(-1, b"/bin/fiber", 0, &[]);
    assert_eq!(
        super::parse_procargs2(&buffer, Pid(7)).unwrap_err(),
        expected_read_error(Pid(7), "argv", std::io::ErrorKind::InvalidData, None,)
    );
    buffer = procargs2(1, b"", 0, &[b"session"]);
    assert_eq!(
        super::parse_procargs2(&buffer, Pid(7)).unwrap_err(),
        expected_read_error(Pid(7), "argv", std::io::ErrorKind::InvalidData, None,)
    );
}

type FakeQuery =
    Box<dyn FnMut(&mut [i32; 3], Option<&mut [u8]>, &mut usize) -> std::io::Result<()>>;

fn fake_sysctl(
    data: Vec<u8>,
    probe_result: i32,
    fill_result: i32,
    probe_len: usize,
    fill_len: usize,
) -> (FakeQuery, std::rc::Rc<std::cell::Cell<usize>>) {
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let called = std::rc::Rc::clone(&calls);
    let query = move |_mib: &mut [i32; 3], buffer: Option<&mut [u8]>, length: &mut usize| {
        called.set(called.get() + 1);
        let result = match buffer {
            None => {
                *length = probe_len;
                probe_result
            }
            Some(buffer) => {
                let copied = buffer.len().min(data.len());
                buffer[..copied].copy_from_slice(&data[..copied]);
                *length = fill_len;
                fill_result
            }
        };
        if result == 0 {
            Ok(())
        } else {
            Err(std::io::Error::from_raw_os_error(result))
        }
    };
    (Box::new(query), calls)
}

#[test]
fn sysctl_mib_orders_kernel_query_and_pid() {
    assert_eq!(super::sysctl_mib(Pid(17), 1, 49).unwrap(), [1, 49, 17]);
}

#[test]
fn sysctl_argv_reads_and_parses_the_exact_filled_bytes() {
    let data = procargs2(2, b"/bin/fiber", 3, &[b"/bin/fiber", b"session"]);
    let length = data.len();
    let (query, calls) = fake_sysctl(data, 0, 0, length, length);
    assert_eq!(
        super::argv_from_sysctl(Pid(7), [1, 49, 7], query).unwrap(),
        [b"/bin/fiber".to_vec(), b"session".to_vec()]
    );
    assert_eq!(calls.get(), 2);
}

#[test]
fn sysctl_argv_rejects_failed_zero_and_oversized_probes_without_filling() {
    for (probe_result, length) in [(1, 64), (0, 0), (0, (1 << 20) + 1)] {
        let (query, calls) = fake_sysctl(Vec::new(), probe_result, 0, length, length);
        assert_eq!(
            super::argv_from_sysctl(Pid(7), [1, 49, 7], query).unwrap_err(),
            expected_read_error(
                Pid(7),
                "argv",
                if probe_result == 0 {
                    std::io::ErrorKind::InvalidData
                } else {
                    std::io::ErrorKind::PermissionDenied
                },
                (probe_result != 0).then_some(probe_result),
            )
        );
        assert_eq!(calls.get(), 1, "invalid probe never fills the buffer");
    }
}

#[test]
fn sysctl_argv_accepts_the_exact_size_limit() {
    let mut data = procargs2(2, b"/bin/fiber", 3, &[b"/bin/fiber", b"session"]);
    data.resize(1 << 20, 0);
    let (query, calls) = fake_sysctl(data, 0, 0, 1 << 20, 1 << 20);
    assert_eq!(
        super::argv_from_sysctl(Pid(7), [1, 49, 7], query).unwrap(),
        [b"/bin/fiber".to_vec(), b"session".to_vec()]
    );
    assert_eq!(calls.get(), 2);
}

#[test]
fn sysctl_argv_refuses_a_failed_fill() {
    let data = procargs2(2, b"/bin/fiber", 3, &[b"/bin/fiber", b"session"]);
    let length = data.len();
    let (query, calls) = fake_sysctl(data, 0, 1, length, length);
    assert_eq!(
        super::argv_from_sysctl(Pid(7), [1, 49, 7], query).unwrap_err(),
        expected_read_error(
            Pid(7),
            "argv",
            std::io::ErrorKind::PermissionDenied,
            Some(1),
        )
    );
    assert_eq!(calls.get(), 2);
}

#[test]
fn sysctl_argv_parses_only_the_bytes_the_kernel_says_it_filled() {
    let data = procargs2(2, b"/bin/fiber", 3, &[b"/bin/fiber", b"session"]);
    let length = data.len();
    let (query, _) = fake_sysctl(data, 0, 0, length, 1);
    assert_eq!(
        super::argv_from_sysctl(Pid(7), [1, 49, 7], query).unwrap_err(),
        expected_read_error(Pid(7), "argv", std::io::ErrorKind::InvalidData, None,)
    );
}

/// A 10 -> 20 -> 30 -> 1 walk: 20 and 30 share the caller's owner and carry
/// the wanted word, while PID 1 is foreign-owned.
fn wanted_walk() -> Script {
    Script {
        parents: [
            (Pid(10), Pid(20)),
            (Pid(20), Pid(30)),
            (Pid(30), Pid(1)),
            (Pid(1), Pid(0)),
        ]
        .into_iter()
        .collect(),
        euids: [
            (Pid(20), EffectiveUid(1000)),
            (Pid(30), EffectiveUid(1000)),
            (Pid(1), EffectiveUid(0)),
        ]
        .into_iter()
        .collect(),
        argvs: [
            (Pid(20), vec![b"fiber".to_vec(), b"wanted".to_vec()]),
            (Pid(30), vec![b"fiber".to_vec(), b"wanted".to_vec()]),
        ]
        .into_iter()
        .collect(),
        ..Script::default()
    }
}

fn is_wanted(argv: &[Vec<u8>]) -> bool {
    argv.iter().any(|word| word == b"wanted")
}

#[test]
fn walk_collects_same_owner_matches() {
    let read = wanted_walk();
    let walk = super::walk_ancestors(
        Pid(10),
        &read,
        crate::clock::Manual::new().as_ref(),
        is_wanted,
        |_| false,
    )
    .unwrap();
    assert_eq!(walk.parent_pid, Some(Pid(20)));
    assert_eq!(walk.grandparent_pid, Some(Pid(30)));
    assert!(!walk.parent_is_keeper);
    assert!(walk.matched_pids.contains(&Pid(20)));
    assert!(walk.matched_pids.contains(&Pid(30)));
    assert!(read.argv_reads.borrow().contains(&Pid(20)));
    assert!(read.argv_reads.borrow().contains(&Pid(30)));
}

#[test]
fn walk_classifies_the_same_owner_parent_from_its_existing_argv_read() {
    let read = wanted_walk();
    let mut classified = Vec::new();
    let walk = super::walk_ancestors(
        Pid(10),
        &read,
        crate::clock::Manual::new().as_ref(),
        |_| false,
        |argv| {
            classified.push(argv[1].clone());
            argv[1] == b"wanted"
        },
    )
    .unwrap();
    assert!(walk.parent_is_keeper);
    assert_eq!(classified, vec![b"wanted".to_vec()]);
    assert_eq!(
        read.argv_reads
            .borrow()
            .iter()
            .filter(|pid| **pid == Pid(20))
            .count(),
        1
    );
}

#[test]
fn walk_never_reads_a_foreign_owned_argv() {
    let read = Script {
        parents: [(Pid(10), Pid(20)), (Pid(20), Pid(1)), (Pid(1), Pid(0))]
            .into_iter()
            .collect(),
        euids: [(Pid(20), EffectiveUid(2000)), (Pid(1), EffectiveUid(1000))]
            .into_iter()
            .collect(),
        argvs: [(Pid(1), vec![b"fiber".to_vec(), b"wanted".to_vec()])]
            .into_iter()
            .collect(),
        ..Script::default()
    };
    let walk = super::walk_ancestors(
        Pid(10),
        &read,
        crate::clock::Manual::new().as_ref(),
        is_wanted,
        |_| true,
    )
    .unwrap();
    assert_eq!(walk.parent_pid, Some(Pid(20)));
    assert!(
        !walk.parent_is_keeper,
        "foreign-owned parent is not classified"
    );
    assert!(walk.matched_pids.contains(&Pid(1)));
    let argv_reads = read.argv_reads.borrow();
    assert!(argv_reads.contains(&Pid(1)));
    assert!(!argv_reads.contains(&Pid(20)));
}

#[test]
fn walk_returns_no_matches_for_a_plain_walk() {
    let read = wanted_walk();
    let walk = super::walk_ancestors(
        Pid(10),
        &read,
        crate::clock::Manual::new().as_ref(),
        |_| false,
        |_| false,
    )
    .unwrap();
    assert_eq!(walk.parent_pid, Some(Pid(20)));
    assert!(walk.matched_pids.is_empty());
}

#[test]
fn bounded_walk_stops_at_the_boundary_without_reading_its_or_later_argv() {
    let read = Script {
        parents: [
            (Pid(10), Pid(20)),
            (Pid(20), Pid(30)),
            (Pid(30), Pid(40)),
            (Pid(40), Pid(1)),
            (Pid(1), Pid(0)),
        ]
        .into_iter()
        .collect(),
        euids: [
            (Pid(20), EffectiveUid(1000)),
            (Pid(30), EffectiveUid(1000)),
            (Pid(40), EffectiveUid(1000)),
            (Pid(1), EffectiveUid(0)),
        ]
        .into_iter()
        .collect(),
        argvs: [
            (Pid(20), vec![b"fiber".to_vec(), b"wanted".to_vec()]),
            (Pid(30), vec![b"fiber".to_vec(), b"wanted".to_vec()]),
            (Pid(40), vec![b"fiber".to_vec(), b"wanted".to_vec()]),
        ]
        .into_iter()
        .collect(),
        ..Script::default()
    };
    let bounded = super::walk_ancestors_until(
        Pid(10),
        Pid(30),
        &read,
        crate::clock::Manual::new().as_ref(),
        is_wanted,
        |_| false,
    )
    .unwrap();
    assert!(bounded.reached_boundary);
    assert_eq!(bounded.walk.matched_pids, [Pid(20)]);
    assert!(!read.argv_reads.borrow().contains(&Pid(30)));
    assert!(!read.argv_reads.borrow().contains(&Pid(40)));
}

#[test]
fn bounded_walk_reports_a_complete_boundary_miss_separately() {
    let read = Script {
        parents: [(Pid(10), Pid(20)), (Pid(20), Pid(1)), (Pid(1), Pid(0))]
            .into_iter()
            .collect(),
        euids: [(Pid(20), EffectiveUid(1000)), (Pid(1), EffectiveUid(0))]
            .into_iter()
            .collect(),
        argvs: [(Pid(20), vec![b"fiber".to_vec(), b"wanted".to_vec()])]
            .into_iter()
            .collect(),
        ..Script::default()
    };
    let bounded = super::walk_ancestors_until(
        Pid(10),
        Pid(30),
        &read,
        crate::clock::Manual::new().as_ref(),
        is_wanted,
        |_| false,
    )
    .unwrap();
    assert!(!bounded.reached_boundary);
    assert_eq!(bounded.walk.matched_pids, [Pid(20)]);
}

#[test]
fn bounded_walk_uses_the_boundary_as_grandparent_after_one_ancestor() {
    let read = Script {
        parents: [(Pid(10), Pid(20)), (Pid(20), Pid(30))]
            .into_iter()
            .collect(),
        euids: [(Pid(20), EffectiveUid(2000)), (Pid(30), EffectiveUid(2000))]
            .into_iter()
            .collect(),
        ..Script::default()
    };
    let bounded = super::walk_ancestors_until(
        Pid(10),
        Pid(30),
        &read,
        crate::clock::Manual::new().as_ref(),
        |_| false,
        |_| false,
    )
    .unwrap();
    assert!(bounded.reached_boundary);
    assert_eq!(bounded.walk.parent_pid, Some(Pid(20)));
    assert_eq!(bounded.walk.grandparent_pid, Some(Pid(30)));
}

#[test]
fn bounded_walk_miss_with_one_ancestor_has_no_grandparent() {
    let read = Script {
        parents: [(Pid(10), Pid(20)), (Pid(20), Pid(0))]
            .into_iter()
            .collect(),
        euids: [(Pid(20), EffectiveUid(2000))].into_iter().collect(),
        ..Script::default()
    };
    let bounded = super::walk_ancestors_until(
        Pid(10),
        Pid(30),
        &read,
        crate::clock::Manual::new().as_ref(),
        |_| false,
        |_| false,
    )
    .unwrap();
    assert!(!bounded.reached_boundary);
    assert_eq!(bounded.walk.parent_pid, Some(Pid(20)));
    assert_eq!(bounded.walk.grandparent_pid, None);
}

#[test]
fn bounded_walk_names_an_unreadable_ancestor_before_the_boundary() {
    let read = Script {
        parents: [(Pid(10), Pid(20))].into_iter().collect(),
        unreadable_parent: vec![Pid(20)],
        ..Script::default()
    };
    assert_eq!(
        super::walk_ancestors_until(
            Pid(10),
            Pid(30),
            &read,
            crate::clock::Manual::new().as_ref(),
            is_wanted,
            |_| false
        )
        .unwrap_err()
        .pid,
        Pid(20)
    );
}

#[test]
fn bounded_walk_accepts_the_peer_as_its_boundary() {
    let read = Script {
        unreadable_current: true,
        ..Script::default()
    };
    let bounded = super::walk_ancestors_until(
        Pid(30),
        Pid(30),
        &read,
        crate::clock::Manual::new().as_ref(),
        is_wanted,
        |_| false,
    )
    .unwrap();
    assert!(bounded.reached_boundary);
    assert!(bounded.walk.matched_pids.is_empty());
}

#[test]
fn walk_names_an_unreadable_same_owner_argv() {
    let read = Script {
        unreadable_argv: vec![Pid(20)],
        ..wanted_walk()
    };
    assert_eq!(
        super::walk_ancestors(
            Pid(10),
            &read,
            crate::clock::Manual::new().as_ref(),
            is_wanted,
            |_| false
        )
        .unwrap_err()
        .pid,
        Pid(20)
    );
}

#[test]
fn walk_names_an_unreadable_owner_or_parent() {
    let read = Script {
        unreadable_euid: vec![Pid(20)],
        ..wanted_walk()
    };
    assert_eq!(
        super::walk_ancestors(
            Pid(10),
            &read,
            crate::clock::Manual::new().as_ref(),
            is_wanted,
            |_| false
        )
        .unwrap_err()
        .pid,
        Pid(20)
    );
    let read = Script {
        unreadable_parent: vec![Pid(30)],
        ..wanted_walk()
    };
    assert_eq!(
        super::walk_ancestors(
            Pid(10),
            &read,
            crate::clock::Manual::new().as_ref(),
            is_wanted,
            |_| false
        )
        .unwrap_err()
        .pid,
        Pid(30)
    );
}

fn assert_incomplete_walk(
    incomplete: IncompleteWalk,
    pid: Pid,
    what: &str,
    error_kind: std::io::ErrorKind,
    raw_os_error: Option<i32>,
    depth: usize,
    child: Pid,
) {
    assert_eq!(incomplete.pid, pid);
    assert_eq!(incomplete.what, what);
    assert_eq!(incomplete.error_kind, error_kind);
    assert_eq!(incomplete.raw_os_error, raw_os_error);
    assert_eq!(incomplete.depth, depth);
    assert_eq!(incomplete.child, child);
}

fn diagnostic_walk(unreadable: &str, pid: Pid) -> Script {
    let mut read = Script {
        parents: [(Pid(100), Pid(50)), (Pid(50), Pid(1)), (Pid(1), Pid(0))]
            .into_iter()
            .collect(),
        euids: [(Pid(50), EffectiveUid(1000)), (Pid(1), EffectiveUid(0))]
            .into_iter()
            .collect(),
        argvs: [
            (Pid(50), vec![b"/bin/sh".to_vec()]),
            (Pid(1), vec![b"/sbin/init".to_vec()]),
        ]
        .into_iter()
        .collect(),
        ..Script::default()
    };
    match unreadable {
        "parent" => read.unreadable_parent.push(pid),
        "euid" => read.unreadable_euid.push(pid),
        "argv" => read.unreadable_argv.push(pid),
        _ => unreachable!(),
    }
    read
}

#[test]
fn incomplete_walk_records_parent_error_and_position() {
    let error = super::ancestors(Pid(100), &diagnostic_walk("parent", Pid(50))).unwrap_err();
    assert_incomplete_walk(
        error,
        Pid(50),
        "parent",
        std::io::ErrorKind::NotFound,
        Some(3),
        1,
        Pid(100),
    );
}

#[test]
fn incomplete_walk_records_effective_uid_error_and_position() {
    let error = super::ancestors(Pid(100), &diagnostic_walk("euid", Pid(50))).unwrap_err();
    assert_incomplete_walk(
        error,
        Pid(50),
        "euid",
        std::io::ErrorKind::PermissionDenied,
        Some(13),
        1,
        Pid(100),
    );
}

#[test]
fn incomplete_walk_records_argv_error_and_position() {
    let error = super::walk_ancestors(
        Pid(100),
        &diagnostic_walk("argv", Pid(50)),
        crate::clock::Manual::new().as_ref(),
        |_| false,
        |_| false,
    )
    .unwrap_err();
    assert_incomplete_walk(
        error,
        Pid(50),
        "argv",
        std::io::ErrorKind::NotFound,
        Some(2),
        1,
        Pid(100),
    );
}

#[test]
fn walk_names_the_peer_when_the_caller_owner_is_unreadable() {
    let read = Script {
        unreadable_current: true,
        ..wanted_walk()
    };
    assert_incomplete_walk(
        super::walk_ancestors(
            Pid(10),
            &read,
            crate::clock::Manual::new().as_ref(),
            is_wanted,
            |_| false,
        )
        .unwrap_err(),
        Pid(10),
        "euid",
        std::io::ErrorKind::PermissionDenied,
        Some(13),
        0,
        Pid(10),
    );
}

/// One `ps` row: the pid, its parent, its kernel uid and its real uid. `ps`
/// reads through `sysctl`, which stays readable for another user's
/// processes, so it is the oracle the kernel reader is checked against.
#[cfg(target_os = "macos")]
fn ps_identities(deadline: Deadline) -> Vec<(Pid, Pid, EffectiveUid, u32)> {
    let output = within("ps to list processes", deadline, || {
        std::process::Command::new("ps")
            .args(["-o", "pid=,ppid=,uid=,ruid=", "-A"])
            .output()
            .expect("ps lists processes")
    });
    assert!(output.status.success(), "ps lists processes");
    let text = String::from_utf8(output.stdout).expect("ps output is UTF-8");
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse::<u32>().ok()?;
            let ppid = fields.next()?.parse::<u32>().ok()?;
            let uid = fields.next()?.parse::<u32>().ok()?;
            let ruid = fields.next()?.parse::<u32>().ok()?;
            Some((Pid(pid), Pid(ppid), EffectiveUid(uid), ruid))
        })
        .collect()
}

/// Whether `ps` still lists `pid`: a candidate that exits between the
/// listing and the read is tried no further, so a short-lived daemon cannot
/// fail the test.
#[cfg(target_os = "macos")]
fn ps_lists(deadline: Deadline, pid: Pid) -> bool {
    ps_identities(deadline)
        .iter()
        .any(|(listed, _, _, _)| *listed == pid)
}

/// The kernel reader reports a root-owned process other than PID 1: its
/// effective uid reads 0 and its parent reads the `ps` parent. A setuid-root
/// candidate reads first, so a real uid beside 0 proves the uid is the
/// effective one; any root daemon proves the flavor stays readable for
/// another user's processes. An argument vector of another owner's process
/// stays unreadable.
#[cfg(target_os = "macos")]
#[test]
fn kernel_reader_reads_a_root_owned_non_init_process() {
    let read = KernelProcessRead;
    let deadline = Deadline::after(std::time::Duration::from_secs(10));
    let mut candidates: Vec<(Pid, Pid, EffectiveUid, u32)> = ps_identities(deadline)
        .into_iter()
        .filter(|(pid, _, euid, _)| *pid != Pid(1) && *euid == EffectiveUid(0))
        .collect();
    assert!(
        !candidates.is_empty(),
        "ps lists a root-owned process other than PID 1"
    );
    candidates.sort_by_key(|(_, _, _, ruid)| *ruid == 0);
    for (pid, ppid, _, ruid) in candidates.into_iter().take(8) {
        assert_ne!(pid, Pid(1), "the candidate is not PID 1");
        let euid = match read.euid(pid) {
            Ok(euid) => euid,
            Err(_) if !ps_lists(deadline, pid) => continue,
            Err(error) => {
                panic!("the kernel reader reports the effective uid of root-owned {pid}: {error}")
            }
        };
        let parent = match read.parent(pid) {
            Ok(parent) => parent,
            Err(_) if !ps_lists(deadline, pid) => continue,
            Err(error) => {
                panic!("the kernel reader reports the parent of root-owned {pid}: {error}")
            }
        };
        assert_eq!(
            euid,
            EffectiveUid(0),
            "the effective uid of root-owned {pid} is 0 beside real uid {ruid}"
        );
        assert_eq!(parent, ppid, "the parent of root-owned {pid} matches ps");
        assert!(
            read.argv(pid).is_err(),
            "the argument vector of root-owned {pid} stays unreadable"
        );
        return;
    }
    panic!("every root-owned candidate exited before its reads");
}

#[test]
fn within_dir_matches_the_directory_itself_and_what_it_holds() {
    use std::path::Path;
    let dir = Path::new("/tmp/fh-aaaa1111");
    assert!(within_dir(dir, Path::new("/tmp/fh-aaaa1111")));
    assert!(within_dir(dir, Path::new("/tmp/fh-aaaa1111/logs/hub.log")));
    assert!(within_dir(dir, Path::new("/tmp/fh-aaaa1111/h")));
    assert!(!within_dir(dir, Path::new("/tmp/fh-aaaa11112")));
    assert!(!within_dir(dir, Path::new("/tmp/fh-aaaa1111-sibling")));
    assert!(!within_dir(dir, Path::new("/tmp")));
    assert!(!within_dir(dir, Path::new("/tmp/other")));
    assert!(!within_dir(dir, Path::new("/var/tmp/fh-aaaa1111")));
    let slashed = Path::new("/tmp/fh-aaaa1111/");
    assert!(within_dir(slashed, Path::new("/tmp/fh-aaaa1111/h")));
}
