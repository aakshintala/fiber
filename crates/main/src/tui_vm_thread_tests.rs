use super::*;

#[test]
fn an_answered_vm_timeout_at_the_deadline_remains_typed() {
    let (reply, replies) = mpsc::channel();
    assert!(
        reply
            .send(Message::Done(Err(extensions::Error::TuiTimeout)))
            .is_ok()
    );
    let mut vm = VmThread {
        requests: None,
        worker: None,
        clock: Arc::new(support::clock::System),
    };

    assert!(matches!(
        vm.deadline_missed(&replies),
        Err(CallError::Vm(extensions::Error::TuiTimeout))
    ));
}

#[test]
fn a_queued_result_at_the_deadline_wins() {
    let (reply, replies) = mpsc::channel();
    assert!(reply.send(Message::Done(Ok(Output::Unit))).is_ok());
    let mut vm = VmThread {
        requests: None,
        worker: None,
        clock: Arc::new(support::clock::System),
    };

    assert!(matches!(vm.deadline_missed(&replies), Ok(Output::Unit)));
}

#[test]
fn abandoning_vm_thread_disconnects_requests() {
    let (requests, receiver) = mpsc::channel();
    let mut vm = VmThread {
        requests: Some(requests),
        worker: None,
        clock: Arc::new(support::clock::System),
    };

    vm.abandon();

    assert!(matches!(
        receiver.try_recv(),
        Err(TryRecvError::Disconnected)
    ));
}

#[test]
fn vm_thread_debug_names_the_handle() {
    let vm = VmThread {
        requests: None,
        worker: None,
        clock: Arc::new(support::clock::System),
    };

    assert_eq!(format!("{vm:?}"), "VmThread");
}
