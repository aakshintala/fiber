use super::*;

#[test]
fn open_handler_result_crosses_the_vm_thread_unchanged() {
    let (finished, result) = mpsc::channel();
    thread::spawn(move || {
        let source = r#"
            fiber.slot("view:inspector", {
                timeout = 500,
                render = function() return {} end
            })
            fiber.command("inspect", {
                timeout = 500,
                run = function()
                    return {open = "view:inspector", value = {title = "Run", steps = {"build", "test"}}}
                end
            })
        "#;
        let clock = fakes::clock::FakeClock::new();
        let (mut vm, registration) =
            VmThread::spawn("open-result", move || Ok(source.to_owned()), clock).unwrap();
        assert!(registration.slots.contains_key("view:inspector"));
        let result = vm.run_command_result(Duration::from_millis(500), "inspect", Some("s1"), "");
        finished
            .send(result)
            .expect("the test is waiting for the worker handler result");
    });

    let result = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv_or_fail(&result, "the open handler result from the VM thread");
    let Ok(result) = result else {
        panic!("the VM thread returned an error: {result:?}");
    };
    assert_eq!(
        result,
        extensions::TuiHandlerResult::Open {
            slot: "view:inspector".to_owned(),
            value: serde_json::json!({"title": "Run", "steps": ["build", "test"]}),
        }
    );
}

#[test]
fn on_key_open_result_crosses_the_vm_thread_unchanged() {
    let (finished, result) = mpsc::channel();
    thread::spawn(move || {
        let source = r#"
            fiber.slot("view:inspector", {
                timeout = 500,
                render = function() return {} end
            })
            fiber.slot("input_box", {
                timeout = 500,
                render = function() return {} end,
                on_key = {
                    timeout = 500,
                    run = function()
                        return {open = "view:inspector", value = {title = "Run"}}
                    end
                }
            })
        "#;
        let clock = fakes::clock::FakeClock::new();
        let (mut vm, registration) =
            VmThread::spawn("on-key-open-result", move || Ok(source.to_owned()), clock).unwrap();
        assert!(registration.slots.contains_key("input_box"));
        let result = vm.run_on_key_result(
            Duration::from_millis(500),
            "input_box",
            OnKeyInput::Key("ctrl+o"),
            Some("s1"),
        );
        finished
            .send(result)
            .expect("the test is waiting for the worker handler result");
    });

    let result = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv_or_fail(&result, "the on_key open result from the VM thread");
    let Ok(result) = result else {
        panic!("the VM thread returned an error: {result:?}");
    };
    assert_eq!(
        result,
        extensions::TuiHandlerResult::Open {
            slot: "view:inspector".to_owned(),
            value: serde_json::json!({"title": "Run"}),
        }
    );
}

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

#[test]
fn focused_key_text_and_paste_reach_the_worker_handler() {
    let (finished, result) = mpsc::channel();
    thread::spawn(move || {
        let source = r#"
            fiber.slot("input_box", {
                timeout = 500,
                render = function() return {} end,
                on_key = {
                    timeout = 500,
                    run = function(input)
                        if input.session_id ~= "s_focused" then return false end
                        if input.key == "ctrl+o" then
                            return input.text == nil and input.paste == nil
                        end
                        if input.text == "typed" then
                            return input.key == nil and input.paste == nil
                        end
                        if input.paste == "pasted" then
                            return input.key == nil and input.text == nil
                        end
                        return false
                    end
                }
            })
        "#;
        let clock = fakes::clock::FakeClock::new();
        let (mut vm, registration) =
            VmThread::spawn("focused-input", move || Ok(source.to_owned()), clock).unwrap();
        assert!(registration.slots.contains_key("input_box"));
        let timeout = Duration::from_millis(500);
        for input in [
            OnKeyInput::Key("ctrl+o"),
            OnKeyInput::Text("typed"),
            OnKeyInput::Paste("pasted"),
        ] {
            assert!(matches!(
                vm.run_on_key_result(timeout, "input_box", input, Some("s_focused")),
                Ok(extensions::TuiHandlerResult::Handled(true))
            ));
        }
        finished
            .send(())
            .expect("the test is waiting for the worker calls");
    });
    fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv_or_fail(&result, "the focused input worker calls");
}

#[test]
fn a_hanging_focused_handler_is_abandoned_at_its_deadline() {
    let (caller_sent, caller_id) = mpsc::channel();
    let (clock_sent, clock_received) = mpsc::channel::<Arc<FocusedDeadlineClock>>();
    let (finished, result) = mpsc::channel();
    thread::spawn(move || {
        caller_sent
            .send(thread::current().id())
            .expect("the parent is waiting for the VM caller");
        let clock = clock_received.recv().expect("the test clock");
        let source = r#"
            fiber.slot("input_box", {
                timeout = 100,
                render = function() return {} end,
                on_key = {
                    timeout = 100,
                    run = function() while true do end end
                }
            })
        "#;
        let (mut vm, registration) = VmThread::spawn(
            "hanging-focused-input",
            move || Ok(source.to_owned()),
            clock.clone(),
        )
        .unwrap();
        assert!(registration.slots.contains_key("input_box"));
        clock.activate();
        let result = vm.run_on_key_result(
            Duration::from_millis(100),
            "input_box",
            OnKeyInput::Key("ctrl+o"),
            Some("s_focused"),
        );
        finished
            .send((result, vm.requests.is_none()))
            .expect("the test is waiting for the focused handler result");
    });

    let caller = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv_or_fail(&caller_id, "the VM caller thread");
    let (handler_entered, handler_running) = mpsc::channel();
    let (worker_timed_out, worker_timeout) = mpsc::channel();
    let clock = Arc::new(FocusedDeadlineClock::new(
        caller,
        fakes::clock::FakeClock::new().now(),
        handler_entered,
        worker_timed_out,
    ));
    clock_sent
        .send(Arc::clone(&clock))
        .expect("the VM caller is waiting for the test clock");
    if fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&handler_running)
        .is_err()
    {
        clock.expire_terminal();
        clock.expire_worker();
        panic!("the focused handler did not enter its Lua loop");
    }
    clock.expire_terminal();
    let (answer, detached) = match fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN).recv(&result)
    {
        Ok(answer) => answer,
        Err(error) => {
            clock.expire_worker();
            panic!("the focused worker was not abandoned: {error}");
        }
    };
    assert!(matches!(answer, Err(CallError::Abandoned)));
    assert!(detached, "the abandoned VM handle is detached");
    clock.expire_worker();
    fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN).recv_or_fail(
        &worker_timeout,
        "the abandoned Lua loop to reach its deadline",
    );
}

struct FocusedDeadlineClock {
    caller: thread::ThreadId,
    origin: Instant,
    state: std::sync::Mutex<FocusedDeadlineState>,
    changed: std::sync::Condvar,
    handler_entered: mpsc::Sender<()>,
    worker_timed_out: mpsc::Sender<()>,
}

#[derive(Default)]
struct FocusedDeadlineState {
    active: bool,
    worker_reads: usize,
    handler_signaled: bool,
    terminal_expired: bool,
    worker_expired: bool,
    worker_timeout_signaled: bool,
}

impl FocusedDeadlineClock {
    fn new(
        caller: thread::ThreadId,
        origin: Instant,
        handler_entered: mpsc::Sender<()>,
        worker_timed_out: mpsc::Sender<()>,
    ) -> Self {
        Self {
            caller,
            origin,
            state: std::sync::Mutex::new(FocusedDeadlineState::default()),
            changed: std::sync::Condvar::new(),
            handler_entered,
            worker_timed_out,
        }
    }

    fn activate(&self) {
        self.state.lock().unwrap().active = true;
    }

    fn expire_terminal(&self) {
        self.state.lock().unwrap().terminal_expired = true;
        self.changed.notify_all();
    }

    fn expire_worker(&self) {
        self.state.lock().unwrap().worker_expired = true;
        self.changed.notify_all();
    }
}

impl contract::clock::Clock for FocusedDeadlineClock {
    fn now(&self) -> Instant {
        let mut state = self.state.lock().unwrap();
        if !state.active {
            return self.origin;
        }
        if thread::current().id() == self.caller {
            while !state.terminal_expired {
                state = self.changed.wait(state).unwrap();
            }
            return self.origin + Duration::from_millis(200);
        }
        state.worker_reads += 1;
        if state.worker_reads >= 3 && !state.handler_signaled {
            state.handler_signaled = true;
            self.handler_entered.send(()).unwrap_or(());
        }
        if state.worker_expired {
            if !state.worker_timeout_signaled {
                state.worker_timeout_signaled = true;
                self.worker_timed_out.send(()).unwrap_or(());
            }
            self.origin + Duration::from_millis(200)
        } else {
            self.origin
        }
    }

    fn wall(&self) -> std::time::SystemTime {
        std::time::SystemTime::UNIX_EPOCH
    }

    fn sleep(&self, _duration: Duration) {}

    fn wait_until(&self, until: Option<Instant>, wait: &mut dyn FnMut(Option<Duration>)) {
        wait(until.map(|at| at.saturating_duration_since(self.now())));
    }

    fn subscribe(&self, _waker: std::sync::Weak<dyn contract::clock::Wake>) {}
}
