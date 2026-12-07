use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, mpsc};

use support::peer::{EffectiveUid, ExitState, Pid, ProcessRead, ReadError};

use super::{ProcessReadScript, ScriptedReads};

const PID: Pid = Pid(42);

#[test]
fn unrelated_default_keeps_its_complete_unrelated_ancestry() {
    let reader = ProcessReadScript::default();

    assert_eq!(reader.current_euid(), Ok(EffectiveUid(12_345)));
    assert_eq!(reader.euid(PID), Ok(EffectiveUid(12_345)));
    assert_eq!(reader.parent(Pid(0)), Ok(Pid(1)));
    assert_eq!(reader.parent(Pid(1)), Ok(Pid(0)));
    assert_eq!(reader.parent(Pid(2)), Ok(Pid(1)));
    assert_eq!(
        reader.argv(Pid(0)),
        Err(ReadError::Unreadable {
            pid: Pid(0),
            what: "argv",
            error_kind: std::io::ErrorKind::Other,
            raw_os_error: None,
        })
    );
    assert_eq!(reader.argv(Pid(1)), Ok(vec![b"/sbin/init".to_vec()]));
    assert_eq!(
        reader.argv(Pid(2)),
        Err(ReadError::Unreadable {
            pid: Pid(2),
            what: "argv",
            error_kind: std::io::ErrorKind::Other,
            raw_os_error: None,
        })
    );
    assert_eq!(
        reader.argv(PID),
        Err(ReadError::Unreadable {
            pid: PID,
            what: "argv",
            error_kind: std::io::ErrorKind::Other,
            raw_os_error: None,
        })
    );
}

#[test]
fn scripted_reads_return_configured_values_and_default_the_current_uid_to_zero() {
    let configured = ScriptedReads {
        current: EffectiveUid(81),
        euids: [(PID, EffectiveUid(82))].into_iter().collect(),
        parents: [(PID, Pid(43))].into_iter().collect(),
        argvs: [(PID, vec![b"/path/to/program".to_vec(), b"arg".to_vec()])]
            .into_iter()
            .collect(),
        ..ScriptedReads::default()
    };
    let reader = ProcessReadScript::scripted(configured);

    assert_eq!(reader.current_euid(), Ok(EffectiveUid(81)));
    assert_eq!(reader.euid(PID), Ok(EffectiveUid(82)));
    assert_eq!(reader.parent(PID), Ok(Pid(43)));
    assert_eq!(
        reader.argv(PID),
        Ok(vec![b"/path/to/program".to_vec(), b"arg".to_vec()])
    );
    assert_eq!(
        ProcessReadScript::Scripted(Box::default()).current_euid(),
        Ok(EffectiveUid(0))
    );
}

#[test]
fn missing_scripted_entries_name_the_pid_and_read() {
    let reader = ProcessReadScript::Scripted(Box::default());

    assert_eq!(
        reader.euid(PID),
        Err(ReadError::Unreadable {
            pid: PID,
            what: "euid",
            error_kind: std::io::ErrorKind::Other,
            raw_os_error: None,
        })
    );
    assert_eq!(
        reader.parent(PID),
        Err(ReadError::Unreadable {
            pid: PID,
            what: "parent",
            error_kind: std::io::ErrorKind::Other,
            raw_os_error: None,
        })
    );
    assert_eq!(
        reader.argv(PID),
        Err(ReadError::Unreadable {
            pid: PID,
            what: "argv",
            error_kind: std::io::ErrorKind::Other,
            raw_os_error: None,
        })
    );
}

fn configured_reads() -> ScriptedReads {
    ScriptedReads {
        euids: [(PID, EffectiveUid(82))].into_iter().collect(),
        parents: [(PID, Pid(43))].into_iter().collect(),
        argvs: [(PID, vec![b"/path/to/program".to_vec()])]
            .into_iter()
            .collect(),
        ..ScriptedReads::default()
    }
}

#[test]
fn forced_unreadable_entries_override_configured_values() {
    let configured = ProcessReadScript::Scripted(Box::new(configured_reads()));
    assert_eq!(configured.euid(PID), Ok(EffectiveUid(82)));
    assert_eq!(configured.parent(PID), Ok(Pid(43)));
    assert_eq!(configured.argv(PID), Ok(vec![b"/path/to/program".to_vec()]));

    let forced = ProcessReadScript::Scripted(Box::new(ScriptedReads {
        unreadable_euid: [PID].into_iter().collect::<HashSet<_>>(),
        unreadable_parent: [PID].into_iter().collect(),
        unreadable_argv: [PID].into_iter().collect(),
        ..configured_reads()
    }));
    assert_eq!(
        forced.euid(PID),
        Err(ReadError::Unreadable {
            pid: PID,
            what: "euid",
            error_kind: std::io::ErrorKind::Other,
            raw_os_error: None,
        })
    );
    assert_eq!(
        forced.parent(PID),
        Err(ReadError::Unreadable {
            pid: PID,
            what: "parent",
            error_kind: std::io::ErrorKind::Other,
            raw_os_error: None,
        })
    );
    assert_eq!(
        forced.argv(PID),
        Err(ReadError::Unreadable {
            pid: PID,
            what: "argv",
            error_kind: std::io::ErrorKind::Other,
            raw_os_error: None,
        })
    );
}

#[test]
fn parent_sequences_answer_first_then_repeat_the_later_value() {
    let reader = ProcessReadScript::Scripted(Box::new(ScriptedReads {
        parents: [(PID, Pid(99))].into_iter().collect(),
        parent_after: [(PID, (Pid(43), Pid(44)))].into_iter().collect(),
        ..ScriptedReads::default()
    }));

    assert_eq!(reader.parent(PID), Ok(Pid(43)));
    assert_eq!(reader.parent(PID), Ok(Pid(44)));
    assert_eq!(reader.parent(PID), Ok(Pid(44)));
}

#[test]
fn first_parent_gate_waits_once_for_the_test_owned_release() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ProcessReadScript>();

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let reader = Arc::new(ProcessReadScript::Scripted(Box::new(ScriptedReads {
        parents: [(PID, Pid(43))].into_iter().collect(),
        pause_first_parent: Some((
            entered_tx,
            Mutex::new(release_rx),
            crate::MUST_SUCCEED_WITHIN,
        )),
        ..ScriptedReads::default()
    })));
    let worker_reader = Arc::clone(&reader);
    std::thread::spawn(move || {
        result_tx.send(worker_reader.parent(PID)).unwrap_or(());
    });

    crate::Deadline::after(crate::MUST_SUCCEED_WITHIN)
        .recv_or_fail(&entered_rx, "first parent read to enter its gate");
    assert!(
        matches!(result_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "the parent read returned before the test released the gate"
    );
    release_tx
        .send(())
        .expect("the first parent read is waiting");
    assert_eq!(
        crate::Deadline::after(crate::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&result_rx, "first parent read release"),
        Ok(Pid(43))
    );

    assert_eq!(reader.parent(PID), Ok(Pid(43)));
    assert!(
        matches!(entered_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "later parent reads do not re-enter the one-shot gate"
    );
}

#[test]
fn first_argv_gate_waits_once_for_the_test_owned_release() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ProcessReadScript>();

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let argv = vec![b"/path/to/program".to_vec()];
    let reader = Arc::new(ProcessReadScript::Scripted(Box::new(ScriptedReads {
        argvs: [(PID, argv.clone())].into_iter().collect(),
        pause_first_argv: Some((
            entered_tx,
            Mutex::new(release_rx),
            crate::MUST_SUCCEED_WITHIN,
        )),
        ..ScriptedReads::default()
    })));
    let worker_reader = Arc::clone(&reader);
    std::thread::spawn(move || {
        result_tx.send(worker_reader.argv(PID)).unwrap_or(());
    });

    crate::Deadline::after(crate::MUST_SUCCEED_WITHIN)
        .recv_or_fail(&entered_rx, "first argv read to enter its gate");
    assert!(
        matches!(result_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "the argv read returned before the test released the gate"
    );
    release_tx.send(()).expect("the first argv read is waiting");
    assert_eq!(
        crate::Deadline::after(crate::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&result_rx, "first argv read release"),
        Ok(argv.clone())
    );

    assert_eq!(reader.argv(PID), Ok(argv));
    assert!(
        matches!(entered_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "later argv reads do not re-enter the one-shot gate"
    );
}

#[test]
fn parent_read_counter_is_shared_and_counts_each_pid() {
    let parent_reads = Arc::new(Mutex::new(HashMap::new()));
    let observed = Arc::clone(&parent_reads);
    let other_pid = Pid(43);
    let reader = ProcessReadScript::Scripted(Box::new(ScriptedReads {
        parents: [(PID, Pid(43)), (other_pid, Pid(1))].into_iter().collect(),
        parent_reads,
        ..ScriptedReads::default()
    }));

    assert_eq!(reader.parent(PID), Ok(Pid(43)));
    assert_eq!(reader.parent(PID), Ok(Pid(43)));
    assert_eq!(reader.parent(other_pid), Ok(Pid(1)));

    let counts = support::lock(&observed);
    assert_eq!(counts.get(&PID), Some(&2));
    assert_eq!(counts.get(&other_pid), Some(&1));
}

#[test]
fn scripted_exit_states_return_first_then_repeat_the_later_value() {
    let sequenced_pid = Pid(43);
    let missing_pid = Pid(44);
    let unreadable_pid = Pid(45);
    let zombie_pid = Pid(46);
    let reader = ProcessReadScript::scripted(ScriptedReads {
        exit_states: [(PID, ExitState::Exiting), (zombie_pid, ExitState::Zombie)]
            .into_iter()
            .collect(),
        exit_state_after: [(sequenced_pid, (ExitState::Alive, ExitState::Exiting))]
            .into_iter()
            .collect(),
        unreadable_exit_state: [unreadable_pid].into_iter().collect(),
        ..ScriptedReads::default()
    });

    assert_eq!(reader.exit_state(PID), Ok(ExitState::Exiting));
    assert_eq!(reader.exit_state(zombie_pid), Ok(ExitState::Zombie));
    assert_eq!(reader.exit_state(sequenced_pid), Ok(ExitState::Alive));
    assert_eq!(reader.exit_state(sequenced_pid), Ok(ExitState::Exiting));
    assert_eq!(reader.exit_state(sequenced_pid), Ok(ExitState::Exiting));
    for pid in [missing_pid, unreadable_pid] {
        assert_eq!(
            reader.exit_state(pid),
            Err(ReadError::Unreadable {
                pid,
                what: "stat",
                error_kind: std::io::ErrorKind::Other,
                raw_os_error: None,
            })
        );
    }
}
