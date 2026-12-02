use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;
use std::thread;

use fakes::Deadline;
use fakes::clock::FakeClock;

use super::hub::{Progress, Run, Unsent};
use super::*;

/// Bound on a wait for the hub's state, a held request to reach its server,
/// or the extension thread to quit.
const WAIT_UNTIL: Duration = fakes::MUST_SUCCEED_WITHIN;

/// Bound on a wait for a test server to accept, or a caller to park.
const WAIT_SERVER: Duration = fakes::MUST_SUCCEED_WITHIN;

fn registration_result(init: &str, command: Option<&str>) -> Result<Vec<(String, String)>, Error> {
    let dir = extension("registration-guards", init);
    let ext = LuaExtension::new("ext", dir.path(), dir.path(), FakeClock::new());
    let command = command.map(str::to_owned);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = match command {
            Some(command) => ext
                .command(&command, "")
                .map(|reply| vec![(command, reply)]),
            None => ext.commands(),
        };
        tx.send(result).unwrap();
        drop(dir);
    });
    Deadline::after(WAIT_UNTIL).recv_or_fail(&rx, "registration guard result")
}

#[test]
fn provider_registration_in_init_is_refused_plain_and_caught() {
    for init in [
        "fiber.provider('acme', {})",
        "pcall(function() fiber.provider('acme', {}) end)",
    ] {
        let err = registration_result(init, None).unwrap_err();
        let Error::Lua { message, .. } = err else {
            panic!("{err:?}")
        };
        assert!(message.contains("init.lua"), "{message}");
        assert!(message.contains("providers/acme.lua"), "{message}");
    }
}

#[test]
fn registration_from_a_command_is_refused_for_each_registration_kind() {
    for call in [
        "fiber.command('late', {timeout=100, run=function() end})",
        "fiber.hook('turn_start', {timeout=100, on_failure='blocking', run=function() end})",
        "fiber.provider('acme', {})",
    ] {
        let init = format!("fiber.command('test', {{timeout=1000, run=function() {call} end}})");
        let err = registration_result(&init, Some("test")).unwrap_err();
        let Error::Lua { message, .. } = err else {
            panic!("{err:?}")
        };
        assert!(message.contains("init.lua:1:"), "{message}");
        assert!(message.contains("only while"), "{message}");
    }
}

#[test]
fn registration_from_a_deferred_timer_never_makes_a_command_callable() {
    let dir = extension(
        "timer-registration",
        r#"
        visited = false
        fiber.command('probe', {timeout=1000, run=function() return tostring(visited) .. ' ' .. tostring(reason) end})
        host.after(0, function()
            visited = true
            local ok
            ok, reason = pcall(function()
                fiber.command('late', {timeout=1000, run=function() return 'late' end})
            end)
            host.status('timer-ready')
        end, {timeout=1000})
    "#,
    );
    let ext = LuaExtension::new("ext", dir.path(), dir.path(), FakeClock::new());
    struct TimerSignal(mpsc::Sender<()>);
    impl contract::emit::Emit for TimerSignal {
        fn emit(&self, _: &contract::events::Event) {
            match self.0.send(()) {
                Ok(()) | Err(mpsc::SendError(())) => {}
            }
        }
    }
    let (ready_tx, ready_rx) = mpsc::channel();
    ext.set_emit(Arc::new(TimerSignal(ready_tx)));
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        ext.commands().unwrap();
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&ready_rx, "timer completed its registration attempt");
        let probe = ext.command("probe", "");
        let late = ext.command("late", "");
        tx.send((probe, late)).unwrap();
        drop(dir);
    });
    let (probe, late) = Deadline::after(WAIT_UNTIL).recv_or_fail(&rx, "timer registration result");
    let probe = probe.unwrap();
    assert!(probe.starts_with("true "), "{probe}");
    assert!(probe.contains("init.lua:"), "{probe}");
    assert!(probe.contains("only while"), "{probe}");
    assert!(matches!(late, Err(Error::UnknownCommand { command, .. }) if command == "late"));
}

/// A panic in a host function is never a Lua error the extension's `pcall`
/// can catch (`docs/code-quality.md`, "Panics"). Tests run under unwind,
/// where it reaches the Rust caller past the `pcall`; Fiber's builds abort at
/// the panic.
#[test]
fn a_panic_in_a_host_function_passes_the_extensions_pcall() {
    let clock = FakeClock::new();
    let hub = Hub::new(clock.clone());
    let vm = Vm::load(
        &hub,
        &schedule::Start {
            name: "fixture".to_owned(),
            dir: fakes::lua_fixture(),
            home: PathBuf::from("/nonexistent-fiber-home"),
            run_entry: true,
            load_by: Some(clock.now().checked_add(LOAD_TIMEOUT).unwrap()),
            memory_cap: MEMORY_CAP,
            browser: Arc::new(SystemBrowser::default()),
            session: None,
            secrets: Vec::new(),
            deps: Default::default(),
        },
    )
    .unwrap();
    let boom = vm
        .lua
        .create_function(|_, ()| -> mlua::Result<()> { panic!("host bug") })
        .unwrap();
    vm.lua.globals().set("boom", boom).unwrap();
    let f = vm
        .lua
        .load(r#"local ok, e = pcall(boom) return tostring(ok) .. " " .. tostring(e)"#)
        .into_function()
        .unwrap();
    vm.deadline
        .restore(Some(clock.now().checked_add(LOAD_TIMEOUT).unwrap()));
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        vm.resume(f, "boom", LOAD_TIMEOUT, mlua::Value::Nil)
    }));
    assert!(outcome.is_err(), "the panic became {outcome:?}");
}

/// Loads the VM over `dir` with this entry choice: the common setup
/// runs either way, and only the entry script itself is conditional.
fn load_vm(dir: &std::path::Path, run_entry: bool, clock: Arc<FakeClock>) -> Result<Vm, Error> {
    let hub = Hub::new(clock.clone());
    Vm::load(
        &hub,
        &schedule::Start {
            name: "fixture".to_owned(),
            dir: dir.to_path_buf(),
            home: PathBuf::from("/nonexistent-fiber-home"),
            run_entry,
            load_by: Some(clock.now().checked_add(LOAD_TIMEOUT).unwrap()),
            memory_cap: MEMORY_CAP,
            browser: Arc::new(SystemBrowser::default()),
            session: None,
            secrets: Vec::new(),
            deps: Default::default(),
        },
    )
}

#[test]
fn a_provider_only_vm_skips_a_trapping_init_and_serves_providers() {
    let clock = FakeClock::new();
    let dir = extension("provider-only", "error(\"init must not run\")");
    std::fs::create_dir_all(dir.path().join("providers")).unwrap();
    std::fs::write(
        dir.path().join("providers/p.lua"),
        "fiber.provider(\"p\", {})",
    )
    .unwrap();
    let vm = load_vm(dir.path(), false, clock).unwrap();
    // The entry script never ran, but the provider script still loads.
    assert!(vm.load_provider("p", None).is_ok());
}

#[test]
fn a_default_vm_runs_a_trapping_init() {
    let clock = FakeClock::new();
    let dir = extension("default-entry", "error(\"init must run\")");
    let err = match load_vm(dir.path(), true, clock) {
        Ok(_) => panic!("a default VM runs its entry script"),
        Err(err) => err,
    };
    assert!(err.to_string().contains("init must run"), "{err:?}");
}

#[test]
fn a_provider_only_vm_without_an_init_loads() {
    let clock = FakeClock::new();
    let dir = fakes::TempDir::new("fiber-lua-no-entry");
    load_vm(dir.path(), false, clock).unwrap();
}

#[test]
fn load_completion_wins_at_the_abandonment_boundary() {
    provider_load_race(true);
}

#[test]
fn load_abandonment_wins_before_recording() {
    provider_load_race(false);
}

#[allow(
    clippy::unwrap_used,
    reason = "a race fixture must be created and each bounded wait must finish"
)]
fn provider_load_race(completion_first: bool) {
    use super::hub::Window;
    use contract::clock::Wake;
    struct ClockMoved(mpsc::Sender<()>);
    impl Wake for ClockMoved {
        fn wake(&self) {
            match self.0.send(()) {
                Ok(()) | Err(mpsc::SendError(())) => {}
            }
        }
    }
    let clock = FakeClock::new();
    let (moved_tx, moved_rx) = mpsc::channel();
    let moved: Arc<dyn Wake> = Arc::new(ClockMoved(moved_tx));
    clock.subscribe(Arc::downgrade(&moved));
    let dir = extension("load-race", "");
    std::fs::create_dir_all(dir.path().join("providers")).unwrap();
    std::fs::write(
        dir.path().join("providers/p.lua"),
        "require('hold')\n fiber.provider('p', {})",
    )
    .unwrap();
    let fifo = dir.path().join("hold.lua");
    fakes::fifo(&fifo);
    let (held_tx, held_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    thread::spawn(move || {
        let held = std::fs::OpenOptions::new().write(true).open(fifo).unwrap();
        held_tx.send(()).unwrap();
        match release_rx.recv() {
            Ok(()) | Err(mpsc::RecvError) => {}
        }
        drop(held);
    });
    let ext = Arc::new(LuaExtension::new(
        "ext",
        dir.path(),
        dir.path(),
        clock.clone(),
    ));
    let (recorded_tx, recorded_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let resume_rx = std::sync::Mutex::new(resume_rx);
    ext.hub.pause_at_windows(Arc::new(move |_, window| {
        if window == Window::LoadRecorded {
            recorded_tx.send(()).unwrap();
            match resume_rx.lock().unwrap().recv() {
                Ok(()) | Err(mpsc::RecvError) => {}
            }
        }
    }));
    let (result_tx, result_rx) = mpsc::channel();
    let caller = Arc::clone(&ext);
    let asked = clock.now();
    let abandon_at = asked + LOAD_TIMEOUT + GRACE;
    let caller_thread = thread::spawn(move || result_tx.send(caller.provider_functions("p")));
    Deadline::after(fakes::MUST_SUCCEED_WITHIN).recv_or_fail(&held_rx, "provider held in read");
    assert!(clock.await_parked(
        abandon_at,
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
    ));
    if completion_first {
        release_tx.send(()).unwrap();
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&recorded_rx, "load result recorded before abandonment");
        let (advanced_tx, advanced_rx) = mpsc::channel();
        let advance_clock = Arc::clone(&clock);
        let caller_id = caller_thread.thread().id();
        thread::spawn(move || {
            advance_clock.advance_when_parked(
                Some(abandon_at),
                Some(caller_id),
                LOAD_TIMEOUT + GRACE,
                &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            );
            advanced_tx.send(()).unwrap();
        });
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&moved_rx, "clock moved before hub wake");
        resume_tx.send(()).unwrap();
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&advanced_rx, "clock advance completed");
        assert_eq!(
            Deadline::after(fakes::MUST_SUCCEED_WITHIN)
                .recv_or_fail(&result_rx, "completed load result")
                .unwrap(),
            Vec::<String>::new()
        );
        assert!(ext.is_running());
    } else {
        clock.advance_when_parked(
            Some(abandon_at),
            Some(caller_thread.thread().id()),
            LOAD_TIMEOUT + GRACE,
            &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        );
        let err = Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&result_rx, "abandonment before recording")
            .unwrap_err();
        assert!(matches!(err, Error::Abandoned { callback, .. } if callback == "providers/p.lua"));
        release_tx.send(()).unwrap();
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&recorded_rx, "late load result dropped");
        resume_tx.send(()).unwrap();
        assert!(!ext.is_running());
        let (retry_tx, retry_rx) = mpsc::channel();
        let retry = Arc::clone(&ext);
        thread::spawn(move || retry_tx.send(retry.provider_functions("p")));
        assert!(matches!(
            Deadline::after(fakes::MUST_SUCCEED_WITHIN)
                .recv_or_fail(&retry_rx, "abandonment stays final"),
            Err(Error::Abandoned { .. })
        ));
    }
}

fn command(name: &str) -> Target {
    Target::Command(name.to_owned())
}

fn in_phase(phase: Phase) -> Shared {
    let mut shared = Shared::default();
    shared.phase = phase;
    shared
}

fn ready(commands: &[(&str, u64)]) -> Shared {
    let mut timeouts = CallbackTimeouts::default();
    for (name, ms) in commands {
        timeouts.commands.insert(
            (*name).to_owned(),
            crate::lua::declared::DeclaredCommand {
                timeout: Duration::from_millis(*ms),
                description: String::new(),
            },
        );
    }
    in_phase(Phase::Ready(timeouts))
}

fn returned(next: (Next, Unsent)) -> Result<Value, Error> {
    match next.0 {
        Next::Return(result) => result,
        Next::Sleep(until) => panic!("slept until {until:?}"),
    }
}

fn abandoned_notices<'a>(
    events: impl IntoIterator<Item = &'a contract::events::Event>,
) -> Vec<&'a contract::events::Notice> {
    events
        .into_iter()
        .filter_map(|event| {
            let contract::events::Event::Notice(notice) = event else {
                return None;
            };
            (notice.code == contract::ErrorCode::ExtensionAbandoned).then_some(notice)
        })
        .collect()
}

fn assert_abandoned_notice(shared: &Shared, name: &str, callback: &str) {
    let notices = abandoned_notices(shared.router.emitted_events());
    // `docs/extensions.md`, "When an extension misbehaves": Fiber shows one
    // `extension_abandoned` notice.
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].extension.as_deref(), Some(name));
    assert_eq!(
        notices[0].message,
        format!(
            "Extension `{name}` was abandoned: `{callback}` could not be stopped at its timeout. Its thread may still be using CPU; end the session or restart Fiber to reclaim it."
        )
    );
}

struct HeldModule {
    entered: mpsc::Receiver<String>,
    opened: mpsc::Receiver<()>,
    release: mpsc::Sender<()>,
    done: mpsc::Receiver<()>,
    writer: thread::JoinHandle<()>,
}

impl HeldModule {
    fn release(self) {
        match self.release.send(()) {
            Ok(()) | Err(mpsc::SendError(())) => {}
        }
        Deadline::after(Duration::from_secs(10))
            .recv(&self.done)
            .expect("the held module writer did not finish");
        self.writer.join().unwrap();
    }
}

/// A required Lua module whose FIFO read stays in C until the test releases
/// its writer. The load observer signals before the read starts.
fn held_module(dir: &Path, name: &str) -> HeldModule {
    let path = dir.join(format!("go_{name}.lua"));
    fakes::fifo(&path);
    let (entered_tx, entered) = mpsc::channel();
    crate::lua::observe_load(
        path.canonicalize().unwrap(),
        Box::new(move || {
            let thread = thread::current().name().unwrap_or("<unnamed>").to_owned();
            match entered_tx.send(thread) {
                Ok(()) | Err(mpsc::SendError(_)) => {}
            }
        }),
    );
    let (release, release_rx) = mpsc::channel();
    let (opened_tx, opened) = mpsc::channel();
    let (done_tx, done) = mpsc::channel();
    let writer = thread::spawn(move || {
        let held = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        opened_tx.send(()).unwrap();
        match release_rx.recv() {
            Ok(()) | Err(mpsc::RecvError) => {}
        }
        drop(held);
        match done_tx.send(()) {
            Ok(()) | Err(mpsc::SendError(())) => {}
        }
    });
    HeldModule {
        entered,
        opened,
        release,
        done,
        writer,
    }
}

struct StuckCommand {
    _dir: fakes::TempDir,
    extension: Arc<LuaExtension>,
    clock: Arc<FakeClock>,
    emitter: Arc<fakes::Recorder>,
    module: HeldModule,
    result: mpsc::Receiver<Result<String, Error>>,
    caller: thread::JoinHandle<()>,
    asked: Instant,
}

fn stuck_command(tag: &str) -> StuckCommand {
    let dir = extension(
        tag,
        r#"
        fiber.command("spin", { timeout = 50, run = function()
            setmetatable({}, { __gc = function() require("go_spin") end })
            collectgarbage()
        end })
        fiber.command("later", { timeout = 1000, run = function() return "later" end })
        "#,
    );
    let module = held_module(dir.path(), "spin");
    let clock = FakeClock::new();
    let extension = Arc::new(LuaExtension::new(
        "ext",
        dir.path(),
        dir.path(),
        clock.clone(),
    ));
    let emitter = Arc::new(fakes::Recorder::default());
    extension.set_emit(Arc::clone(&emitter) as Arc<dyn contract::emit::Emit>);
    let asked = clock.now();
    let (result_tx, result) = mpsc::channel();
    let caller_extension = Arc::clone(&extension);
    let caller =
        thread::spawn(
            move || match result_tx.send(caller_extension.command("spin", "")) {
                Ok(()) | Err(mpsc::SendError(_)) => {}
            },
        );
    assert_eq!(
        Deadline::after(Duration::from_secs(10))
            .recv(&module.entered)
            .expect("the finalizer never entered the held module"),
        "lua ext"
    );
    Deadline::after(Duration::from_secs(10))
        .recv(&module.opened)
        .expect("the finalizer never blocked in the module read");
    StuckCommand {
        _dir: dir,
        extension,
        clock,
        emitter,
        module,
        result,
        caller,
        asked,
    }
}

fn abandon_stuck_command(stuck: StuckCommand) -> StuckCommand {
    let timeout = stuck.asked.checked_add(Duration::from_millis(50)).unwrap();
    assert!(
        stuck
            .clock
            .await_parked(timeout, Deadline::after(Duration::from_secs(10)))
    );
    stuck.clock.advance_when_parked(
        Some(timeout),
        Some(stuck.caller.thread().id()),
        Duration::from_millis(50),
        &Deadline::after(Duration::from_secs(10)),
    );
    let error = Deadline::after(Duration::from_secs(10))
        .recv(&stuck.result)
        .expect("the callback caller did not return at its timeout")
        .unwrap_err();
    assert!(
        matches!(&error, Error::Timeout { callback, timeout_ms: 50, .. } if callback == "spin"),
        "{error:?}"
    );

    let abandon_at = timeout.checked_add(GRACE).unwrap();
    assert!(
        stuck
            .clock
            .await_parked(abandon_at, Deadline::after(Duration::from_secs(10))),
        "the independent abandon watch did not park at its grace deadline"
    );
    stuck.clock.advance_when_parked(
        Some(abandon_at),
        None,
        GRACE,
        &Deadline::after(Duration::from_secs(10)),
    );
    assert!(until(&stuck.extension.hub, |shared| matches!(
        &shared.phase,
        Phase::Stopped(hub::StopReason::Abandoned { callback, .. }) if callback == "spin"
    )));
    stuck
}

/// An abandoned callback emits its notice at grace without another hub call.
#[test]
fn a_stuck_callback_without_a_later_call_emits_one_abandoned_notice() {
    let stuck = abandon_stuck_command(stuck_command("stuck-callback-no-later-call"));
    let events = stuck.emitter.events();
    let notices = abandoned_notices(events.iter());
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].extension.as_deref(), Some("ext"));
    assert_eq!(
        notices[0].message,
        "Extension `ext` was abandoned: `spin` could not be stopped at its timeout. Its thread may still be using CPU; end the session or restart Fiber to reclaim it."
    );
    stuck.module.release();
}

/// A later judge sees the stopped phase and does not emit a second notice.
#[test]
fn a_later_call_after_the_abandon_wake_emits_only_one_notice() {
    let stuck = abandon_stuck_command(stuck_command("stuck-callback-later-call"));
    let error = stuck.extension.command("later", "").unwrap_err();
    assert!(
        matches!(&error, Error::Abandoned { callback, .. } if callback == "spin"),
        "{error:?}"
    );
    let events = stuck.emitter.events();
    let notices = abandoned_notices(events.iter());
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].extension.as_deref(), Some("ext"));
    assert_eq!(
        notices[0].message,
        "Extension `ext` was abandoned: `spin` could not be stopped at its timeout. Its thread may still be using CPU; end the session or restart Fiber to reclaim it."
    );
    stuck.module.release();
}

/// An instant `ms` before `now`, on one fake clock's origin.
fn ago(now: Instant, ms: u64) -> Instant {
    now.checked_sub(Duration::from_millis(ms)).unwrap()
}

fn now() -> Instant {
    FakeClock::new().origin()
}

/// A call waiting on registration sleeps until the entry script's grace
/// ends, and no later.
#[test]
fn a_call_waiting_on_registration_sleeps_until_the_entry_scripts_grace_ends() {
    let asked = now();
    let abandon_at = asked.checked_add(Duration::from_secs(5));
    let mut shared = in_phase(Phase::Registering { abandon_at });
    let id = shared.push(command("x"), Value::Null, asked);
    let (Next::Sleep(until), _) = shared.judge("ext", id, &command("x"), asked, asked) else {
        panic!("a waiter returned during registration")
    };
    assert_eq!(until, abandon_at);
    assert!(matches!(shared.phase, Phase::Registering { .. }));
}

/// The verify-3 hang: an entry script the hook cannot stop is abandoned by
/// the first waiter past its grace, and every other waiter gets the same
/// error instead of waiting on its own reply.
#[test]
fn every_call_waiting_on_an_abandoned_registration_gets_abandoned() {
    let at = now();
    let mut shared = in_phase(Phase::Registering {
        abandon_at: Some(ago(at, 1)),
    });
    let first = shared.push(command("a"), Value::Null, ago(at, 5));
    let second = shared.push(command("b"), Value::Null, ago(at, 5));
    for (id, name) in [(first, "a"), (second, "b")] {
        let err = returned(shared.judge("ext", id, &command(name), ago(at, 5), at)).unwrap_err();
        let Error::Abandoned { callback, .. } = &err else {
            panic!("{err:?}")
        };
        assert_eq!(callback, "init.lua");
    }
    assert!(matches!(shared.phase, Phase::Stopped(_)));
    assert!(shared.queue.is_empty() && shared.calls.is_empty());
}

#[test]
fn an_abandoned_entry_script_emits_one_notice() {
    let at = now();
    let mut shared = in_phase(Phase::Registering {
        abandon_at: Some(ago(at, 1)),
    });
    let (gate, unsent) = shared.gate("ext", at);
    assert!(matches!(
        gate,
        hub::Gate::Stopped(Error::Abandoned { callback, .. }) if callback == "init.lua"
    ));
    drop(unsent);
    assert_abandoned_notice(&shared, "ext", "init.lua");
}

#[test]
fn an_abandoned_entry_script_after_dispose_emits_no_notice() {
    let at = now();
    let mut shared = in_phase(Phase::Registering {
        abandon_at: Some(ago(at, 1)),
    });
    shared.router.dispose();
    let (gate, unsent) = shared.gate("ext", at);
    assert!(matches!(
        gate,
        hub::Gate::Stopped(Error::Abandoned { callback, .. }) if callback == "init.lua"
    ));
    drop(unsent);
    assert!(abandoned_notices(shared.router.emitted_events()).is_empty());
}

#[test]
fn an_abandoned_provider_load_emits_one_notice() {
    let at = now();
    let mut shared = ready(&[]);
    shared.loads.insert(
        "p".to_owned(),
        hub::ProviderLoad::Running {
            abandon_at: Some(ago(at, 1)),
        },
    );
    let error = returned(shared.judge_load("ext", "p", at, at)).unwrap_err();
    assert!(
        matches!(&error, Error::Abandoned { callback, .. } if callback == "providers/p.lua"),
        "{error:?}"
    );
    assert!(matches!(
        shared.phase,
        Phase::Stopped(hub::StopReason::Abandoned { .. })
    ));
    assert_abandoned_notice(&shared, "ext", "providers/p.lua");
}

#[test]
fn a_queued_call_abandons_only_after_the_vm_has_collected_for_grace() {
    let at = now();
    let callback = "`__gc` after `boom`";
    for (elapsed, abandoned) in [(999, false), (1000, true), (1001, true)] {
        let mut shared = ready(&[("ok", 50)]);
        let asked = ago(at, 100);
        shared.collecting = Some((ago(at, elapsed), "boom".to_owned()));
        let id = shared.push(command("ok"), Value::Null, asked);
        let error = returned(shared.judge("ext", id, &command("ok"), asked, at)).unwrap_err();
        if abandoned {
            assert!(
                matches!(&error, Error::Abandoned { callback: got, .. } if got == callback),
                "{error:?}"
            );
            assert!(matches!(
                shared.phase,
                Phase::Stopped(hub::StopReason::Abandoned { .. })
            ));
            assert_abandoned_notice(&shared, "ext", callback);
        } else {
            assert!(
                matches!(&error, Error::Timeout { callback: got, timeout_ms: 50, .. } if got == "ok"),
                "{error:?}"
            );
            assert!(matches!(shared.phase, Phase::Ready(_)));
            assert!(abandoned_notices(shared.router.emitted_events()).is_empty());
        }
    }

    let mut shared = ready(&[("ok", 50)]);
    let asked = ago(at, 100);
    let id = shared.push(command("ok"), Value::Null, asked);
    let error = returned(shared.judge("ext", id, &command("ok"), asked, at)).unwrap_err();
    assert!(
        matches!(&error, Error::Timeout { callback, timeout_ms: 50, .. } if callback == "ok"),
        "{error:?}"
    );
    assert!(matches!(shared.phase, Phase::Ready(_)));
    assert!(abandoned_notices(shared.router.emitted_events()).is_empty());
}

#[test]
fn an_expired_provider_load_removal_preserves_a_distinct_queued_provider() {
    let at = now();
    let elapsed = u64::try_from(LOAD_TIMEOUT.as_millis()).unwrap_or(u64::MAX) + 1;
    let asked = ago(at, elapsed);
    let mut shared = ready(&[]);
    shared
        .loads
        .insert("expired".to_owned(), hub::ProviderLoad::Queued { asked });
    shared.loads.insert(
        "still-queued".to_owned(),
        hub::ProviderLoad::Queued { asked: at },
    );
    shared
        .pending_loads
        .extend(["expired".to_owned(), "still-queued".to_owned()]);

    let (next, unsent) = shared.judge_load("ext", "expired", asked, at);
    drop(unsent);
    assert!(matches!(next, Next::Return(Err(Error::Timeout { .. }))));
    assert_eq!(
        shared.pending_loads,
        std::collections::VecDeque::from(["still-queued".to_owned()])
    );
}

#[test]
fn buffering_an_event_without_an_emitter_does_not_enter_the_emitting_window() {
    use hub::Window;
    let hub = Hub::new(FakeClock::new());
    let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed = Arc::clone(&entered);
    hub.pause_at_windows(Arc::new(move |_, at| {
        if at == Window::Emitting {
            observed.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }));
    let event = contract::events::Event::ExtensionUi(contract::events::ExtensionUi {
        extension: "ext".to_owned(),
        ui: contract::events::Ui::Status {
            status: "buffered".to_owned(),
        },
    });

    hub.emit(event.clone());

    assert!(!entered.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(
        hub.lock()
            .router
            .emitted_events()
            .iter()
            .cloned()
            .collect::<Vec<_>>(),
        vec![event]
    );
}

#[test]
fn a_queued_provider_load_abandons_only_after_the_vm_has_collected_for_grace() {
    let at = now();
    let callback = "`__gc` after `boom`";
    let asked = ago(at, 3000);
    for (elapsed, abandoned) in [(999, false), (1000, true), (1001, true)] {
        let mut shared = ready(&[]);
        shared.collecting = Some((ago(at, elapsed), "boom".to_owned()));
        shared
            .loads
            .insert("p".to_owned(), hub::ProviderLoad::Queued { asked });
        let error = returned(shared.judge_load("ext", "p", asked, at)).unwrap_err();
        if abandoned {
            assert!(
                matches!(&error, Error::Abandoned { callback: got, .. } if got == callback),
                "{error:?}"
            );
            assert!(matches!(
                shared.phase,
                Phase::Stopped(hub::StopReason::Abandoned { .. })
            ));
            assert_abandoned_notice(&shared, "ext", callback);
        } else {
            assert!(
                matches!(
                    &error,
                    Error::Timeout { callback: got, .. } if got == "providers/p.lua"
                ),
                "{error:?}"
            );
            assert!(matches!(shared.phase, Phase::Ready(_)));
            assert!(abandoned_notices(shared.router.emitted_events()).is_empty());
        }
    }
}

#[test]
fn a_call_queued_behind_a_stuck_collect_abandons_and_emits_one_notice() {
    let dir = extension(
        "stuck-collect",
        r#"
        fiber.command("boom", { timeout = 1000, run = function()
            setmetatable({}, { __gc = function()
                require("go_gc")
                while true do end
            end })
            error("boom")
        end })
        fiber.command("ok", { timeout = 50, run = function() return "ok" end })
        "#,
    );
    let collecting = go_module(dir.path(), "gc");
    let clock = FakeClock::new();
    let ext = Arc::new(LuaExtension::new(
        "ext",
        dir.path(),
        dir.path(),
        clock.clone(),
    ));
    let emitter = Arc::new(fakes::Recorder::default());
    ext.set_emit(Arc::clone(&emitter) as Arc<dyn contract::emit::Emit>);

    let error = ext.command("boom", "").unwrap_err();
    assert!(error.to_string().contains("boom"), "{error:?}");
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&collecting)
            .expect("the finalizer never entered collection"),
        "lua ext"
    );

    // The caller parks at its timeout before the fake clock advances from `asked`.
    let asked = clock.now();
    let (result_tx, result_rx) = mpsc::channel();
    let caller = Arc::clone(&ext);
    let _caller_thread = thread::spawn(move || result_tx.send(caller.command("ok", "")));
    let timeout = asked.checked_add(Duration::from_millis(50)).unwrap();
    assert!(
        clock.await_parked(timeout, Deadline::after(Duration::from_secs(15))),
        "the queued call did not park at its timeout"
    );
    // `await_parked` proves the caller's exact timeout park before this late wake.
    #[allow(
        clippy::disallowed_methods,
        reason = "late wake past a park proven at its exact instant just before (docs/testing.md, \"Waits and timeouts\", comment 6261259790)"
    )]
    clock.advance(GRACE + Duration::from_millis(50));

    let error = Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&result_rx)
        .expect("the queued call did not return after collection grace")
        .unwrap_err();
    let callback = "`__gc` after `boom`";
    assert!(
        matches!(&error, Error::Abandoned { callback: got, .. } if got == callback),
        "{error:?}"
    );
    let events = emitter.events();
    let notices = abandoned_notices(events.iter());
    // `docs/extensions.md`, "When an extension misbehaves": Fiber shows one
    // `extension_abandoned` notice.
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].extension.as_deref(), Some("ext"));
    assert_eq!(
        notices[0].message,
        format!(
            "Extension `ext` was abandoned: `{callback}` could not be stopped at its timeout. Its thread may still be using CPU; end the session or restart Fiber to reclaim it."
        )
    );

    let stored = ext.command("ok", "").unwrap_err();
    assert!(
        matches!(&stored, Error::Abandoned { callback: got, .. } if got == callback),
        "{stored:?}"
    );
}

/// A queued call fails on its own timeout from when it was asked, leaves
/// the queue, and leaves the VM up.
#[test]
fn a_queued_call_past_its_own_timeout_times_out_and_the_vm_stays() {
    let at = now();
    let mut shared = ready(&[("quick", 100), ("slow", 10_000)]);
    let asked = ago(at, 150);
    let quick = shared.push(command("quick"), Value::Null, asked);
    let slow = shared.push(command("slow"), Value::Null, asked);
    let err = returned(shared.judge("ext", quick, &command("quick"), asked, at)).unwrap_err();
    assert!(
        matches!(&err, Error::Timeout { callback, timeout_ms: 100, .. } if callback == "quick"),
        "{err:?}"
    );
    assert!(matches!(shared.phase, Phase::Ready(_)));
    assert_eq!(
        shared.queue.iter().map(|job| job.id).collect::<Vec<_>>(),
        [slow]
    );
    let (Next::Sleep(until), _) = shared.judge("ext", slow, &command("slow"), asked, at) else {
        panic!("slow returned")
    };
    assert_eq!(until, Some(asked + Duration::from_secs(10)));
}

/// Once registration has published, a callback it did not register fails
/// at once.
#[test]
fn a_call_the_entry_script_did_not_register_is_unknown() {
    let at = now();
    let mut shared = ready(&[]);
    let id = shared.push(command("nope"), Value::Null, at);
    let err = returned(shared.judge("ext", id, &command("nope"), at, at)).unwrap_err();
    assert!(matches!(err, Error::UnknownCommand { .. }), "{err:?}");
    assert!(shared.queue.is_empty());
}

/// A parked call that the thread has not failed by its grace, because the
/// thread is busy with another callback, times out alone: the VM stays.
#[test]
fn a_parked_call_past_its_grace_times_out_and_the_vm_stays() {
    let at = now();
    let mut shared = ready(&[("park", 100)]);
    let asked = ago(at, 2000);
    let id = shared.push(command("park"), Value::Null, asked);
    shared.queue.clear();
    shared.calls.insert(
        id,
        Progress::Started {
            deadline: Some(ago(at, 1100)),
            run: Run::Parked,
        },
    );
    let err = returned(shared.judge("ext", id, &command("park"), asked, at)).unwrap_err();
    assert!(
        matches!(
            err,
            Error::Timeout {
                timeout_ms: 100,
                ..
            }
        ),
        "{err:?}"
    );
    assert!(matches!(shared.phase, Phase::Ready(_)));
}

#[test]
fn a_login_wait_past_its_grace_reports_authentication_failed() {
    let at = now();
    let mut shared = ready(&[("login", 100)]);
    let asked = ago(at, 2000);
    let target = command("login");
    let id = shared.push(target.clone(), Value::Null, asked);
    shared.queue.clear();
    shared.calls.insert(
        id,
        Progress::Started {
            deadline: Some(ago(at, 1100)),
            run: Run::LoginWait,
        },
    );
    let error = returned(shared.judge("ext", id, &target, asked, at)).unwrap_err();
    assert!(
        matches!(
            error,
            Error::LoginTimedOut {
                timeout_ms: 100,
                ..
            }
        ),
        "{error:?}"
    );
    assert!(matches!(shared.phase, Phase::Ready(_)));
}

/// A running command past its deadline times out and arms the abandon watch,
/// then past its grace abandons the VM.
#[test]
fn a_running_call_past_its_grace_abandons_the_vm() {
    let at = now();
    let mut shared = ready(&[("spin", 100)]);
    let asked = ago(at, 600);
    let id = shared.push(command("spin"), Value::Null, asked);
    shared.queue.clear();
    let inside = ago(at, 500);
    shared.calls.insert(
        id,
        Progress::Started {
            deadline: Some(inside),
            run: Run::Running,
        },
    );
    let err = returned(shared.judge("ext", id, &command("spin"), asked, at)).unwrap_err();
    assert!(
        matches!(&err, Error::Timeout { callback, timeout_ms: 100, .. } if callback == "spin"),
        "{err:?}"
    );
    assert!(matches!(shared.phase, Phase::Ready(_)));
    assert!(
        shared.abandon.as_ref().is_some_and(|watch| watch.id == id),
        "the Timeout arms the abandon watch"
    );
    assert!(abandoned_notices(shared.router.emitted_events()).is_empty());
    shared.calls.insert(
        id,
        Progress::Started {
            deadline: Some(ago(at, 1100)),
            run: Run::Running,
        },
    );
    let err = returned(shared.judge("ext", id, &command("spin"), ago(at, 1200), at)).unwrap_err();
    assert!(matches!(err, Error::Abandoned { .. }), "{err:?}");
    assert!(matches!(
        shared.phase,
        Phase::Stopped(hub::StopReason::Abandoned { .. })
    ));
    let notices = abandoned_notices(shared.router.emitted_events());
    // `docs/extensions.md`, "When an extension misbehaves": Fiber shows one
    // `extension_abandoned` notice.
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].extension.as_deref(), Some("ext"));
    assert_eq!(
        notices[0].message,
        "Extension `ext` was abandoned: `spin` could not be stopped at its timeout. Its thread may still be using CPU; end the session or restart Fiber to reclaim it."
    );
}

fn run_abandon_watch(hub: &Hub, id: u64, target: &Target, deadline: Instant) {
    let worker = {
        let shared = hub.lock();
        shared
            .schedule_abandon_watch("ext", id, target, Some(deadline))
            .expect("the abandon watch should start")
    };
    worker.join().unwrap();
}

fn overdue_abandon_deadline(now: Instant) -> Instant {
    now.checked_sub(GRACE + Duration::from_millis(1)).unwrap()
}

/// A stale watch for another call cannot abandon this extension.
#[test]
fn an_abandon_watch_requires_the_same_call_id() {
    let clock = FakeClock::new();
    let deadline = overdue_abandon_deadline(clock.now());
    let target = command("spin");
    let hub = Hub::new(clock);
    {
        let mut shared = hub.lock();
        shared.phase = Phase::Ready(CallbackTimeouts::default());
        shared.abandon = Some(hub::AbandonWatch {
            id: 2,
            target: target.clone(),
            deadline: Some(deadline),
        });
    }

    run_abandon_watch(&hub, 1, &target, deadline);

    let shared = hub.lock();
    assert!(matches!(&shared.phase, Phase::Ready(_)));
    assert_eq!(shared.abandon.as_ref().map(|watch| watch.id), Some(2));
    assert!(abandoned_notices(shared.router.emitted_events()).is_empty());
}

/// A stale watch with a different timeout cannot abandon this extension.
#[test]
fn an_abandon_watch_requires_the_same_deadline() {
    let clock = FakeClock::new();
    let deadline = overdue_abandon_deadline(clock.now());
    let later_deadline = deadline.checked_add(Duration::from_millis(1)).unwrap();
    let target = command("spin");
    let hub = Hub::new(clock);
    {
        let mut shared = hub.lock();
        shared.phase = Phase::Ready(CallbackTimeouts::default());
        shared.abandon = Some(hub::AbandonWatch {
            id: 1,
            target: target.clone(),
            deadline: Some(later_deadline),
        });
    }

    run_abandon_watch(&hub, 1, &target, deadline);

    let shared = hub.lock();
    assert!(matches!(&shared.phase, Phase::Ready(_)));
    assert_eq!(
        shared.abandon.as_ref().and_then(|watch| watch.deadline),
        Some(later_deadline)
    );
    assert!(abandoned_notices(shared.router.emitted_events()).is_empty());
}

/// A watch that loses a race with stopping cannot replace the stored reason.
#[test]
fn an_abandon_watch_does_not_replace_a_stopped_reason() {
    let clock = FakeClock::new();
    let deadline = overdue_abandon_deadline(clock.now());
    let target = command("spin");
    let hub = Hub::new(clock);
    {
        let mut shared = hub.lock();
        shared.phase = Phase::Stopped(hub::StopReason::Stopped);
        shared.abandon = Some(hub::AbandonWatch {
            id: 1,
            target: target.clone(),
            deadline: Some(deadline),
        });
    }

    run_abandon_watch(&hub, 1, &target, deadline);

    let shared = hub.lock();
    assert!(matches!(
        &shared.phase,
        Phase::Stopped(hub::StopReason::Stopped)
    ));
    assert!(shared.abandon.is_some());
    assert!(abandoned_notices(shared.router.emitted_events()).is_empty());
}

/// Every waiter on a stopped extension gets the error that stopped it, at
/// once.
#[test]
fn every_waiter_on_a_stopped_extension_gets_the_stored_error() {
    let stored = [
        hub::StopReason::Lua {
            extension: "ext".to_owned(),
            message: "init.lua:1: bad".to_owned(),
        },
        hub::StopReason::Timeout {
            extension: "ext".to_owned(),
            callback: "init.lua".to_owned(),
            timeout_ms: 2000,
        },
        hub::StopReason::Io {
            path: "/gone".into(),
            kind: std::io::ErrorKind::NotFound,
            message: std::io::Error::from(std::io::ErrorKind::NotFound).to_string(),
        },
        hub::StopReason::Stopped,
    ];
    for reason in stored {
        let text = reason.error("ext").to_string();
        let mut shared = in_phase(Phase::Stopped(reason));
        let at = now();
        for _ in 0..2 {
            let id = shared.push(command("x"), Value::Null, at);
            let err = returned(shared.judge("ext", id, &command("x"), at, at)).unwrap_err();
            assert_eq!(err.to_string(), text);
        }
    }
}

/// A finished call returns its result while the extension is up.
#[test]
fn a_finished_call_returns_its_result() {
    let at = now();
    let mut shared = ready(&[("x", 1000)]);
    let id = shared.push(command("x"), Value::Null, at);
    shared.finish(id, Ok(Value::String("done".to_owned())));
    assert_eq!(
        returned(shared.judge("ext", id, &command("x"), at, at)).unwrap(),
        "done"
    );
    assert!(shared.calls.is_empty());
}

/// Once the extension is stopped, a waiter holding a finished result gets
/// the stopped error: Stopped is final for every waiter.
#[test]
fn a_finished_call_on_a_stopped_extension_gets_the_stopped_error() {
    let at = now();
    let mut shared = in_phase(Phase::Stopped(hub::StopReason::Stopped));
    let id = shared.push(command("x"), Value::Null, at);
    shared.finish(id, Ok(Value::String("done".to_owned())));
    let err = returned(shared.judge("ext", id, &command("x"), at, at)).unwrap_err();
    assert!(matches!(err, Error::Stopped { .. }), "{err:?}");
    assert!(shared.calls.is_empty());
}

/// When `provider_functions` abandons registration, it wakes every other
/// waiter. The other waiter here sleeps with no limit, so only that wake
/// ends its wait.
#[test]
fn provider_functions_abandoning_registration_wakes_every_waiter() {
    let clock = FakeClock::new();
    let ext = Arc::new(LuaExtension::new(
        "ext",
        fakes::lua_fixture(),
        "/nonexistent-fiber-home",
        clock.clone(),
    ));
    ext.hub.lock().phase = Phase::Registering {
        abandon_at: Some(clock.origin()),
    };
    let hub = Arc::clone(&ext.hub);
    let (waiting_tx, waiting_rx) = mpsc::channel();
    let (woke_tx, woke_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut shared = hub.lock();
        // Sent while holding the lock, so the abandonment comes after the wait starts.
        waiting_tx.send(()).unwrap();
        while !matches!(shared.phase, Phase::Stopped(_)) {
            shared = hub.wait(shared, None);
        }
        woke_tx.send(()).unwrap();
    });
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&waiting_rx)
        .expect("waited for the other waiter to take the lock");
    // Its own thread, so a call that never returns fails the test.
    let (done_tx, done_rx) = mpsc::channel();
    let caller = Arc::clone(&ext);
    thread::spawn(move || done_tx.send(caller.provider_functions("fixture")));
    let err = Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&done_rx)
        .expect("provider_functions never returned")
        .unwrap_err();
    assert!(matches!(err, Error::Abandoned { .. }), "{err:?}");
    // A hang guard only: without the wake the waiter never returns.
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&woke_rx)
        .expect("the other waiter was never woken");
}

/// An extension dropped while running is stopped, so its thread quits.
#[test]
fn dropping_the_extension_stops_it() {
    let ext = Arc::new(LuaExtension::new(
        "fixture",
        fakes::lua_fixture(),
        "/nonexistent-fiber-home",
        FakeClock::new(),
    ));
    let caller = Arc::clone(&ext);
    let (done_tx, done_rx) = mpsc::channel();
    thread::spawn(move || {
        let result = caller.command("echo", "hi");
        drop(caller);
        match done_tx.send(result) {
            Ok(()) | Err(mpsc::SendError(_)) => {}
        }
    });
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&done_rx)
            .expect("waited for echo")
            .unwrap(),
        "hi"
    );
    let hub = Arc::clone(&ext.hub);
    drop(ext);
    assert!(matches!(
        hub.lock().phase,
        Phase::Stopped(hub::StopReason::Stopped)
    ));
}

#[test]
fn dropping_a_vm_with_a_looping_finalizer_does_not_block_the_caller() {
    let dir = extension(
        "drop-looping-finalizer",
        r#"
        closing = true
        held = setmetatable({}, { __gc = function()
            if closing then require("go_close") while true do end end
        end })
        fiber.command("start", { timeout = 1000, run = function() return "started" end })
        fiber.command("disable", { timeout = 1000, run = function() closing = false return "disabled" end })
        fiber.command("answer", { timeout = 1000, run = function() return "answered" end })
        "#,
    );
    let closed = go_module(dir.path(), "close");
    let ext = LuaExtension::new("ext", dir.path(), dir.path(), FakeClock::new());
    assert_eq!(ext.command("start", "").unwrap(), "started");
    drop(ext);
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&closed)
            .expect("the finalizer never ran on the extension thread"),
        "lua ext"
    );

    let fresh = LuaExtension::new("ext", dir.path(), dir.path(), FakeClock::new());
    assert_eq!(fresh.command("disable", "").unwrap(), "disabled");
    assert_eq!(fresh.command("answer", "").unwrap(), "answered");
    drop(fresh);
}

/// A mixed fixture's provider registration is the last block of its script.
fn mixed_extension(tag: &str, script: &str) -> fakes::TempDir {
    let (init, provider) = script.split_once("fiber.provider").unwrap();
    let dir = extension(tag, init);
    std::fs::create_dir_all(dir.path().join("providers")).unwrap();
    std::fs::write(
        dir.path().join("providers/p.lua"),
        format!("fiber.provider{provider}"),
    )
    .unwrap();
    dir
}

/// An extension directory in a fresh temporary directory, with `init`.
fn extension(tag: &str, init: &str) -> fakes::TempDir {
    let dir = fakes::TempDir::new(&format!("fiber-lua-{tag}"));
    std::fs::write(dir.path().join("init.lua"), init).unwrap();
    dir
}

/// Runs the thread on `dir`, once a call to `first` is queued. The receiver
/// gets one message when the thread returns.
fn serve_after(
    dir: &Path,
    first: &str,
    clock: &Arc<FakeClock>,
) -> (Arc<Hub>, u64, mpsc::Receiver<()>) {
    let hub = Hub::new(clock.clone());
    let asked = clock.now();
    let provider_file = dir.join("providers/p.lua").is_file();
    let id = {
        let mut shared = hub.lock();
        shared.phase = Phase::Registering { abandon_at: None };
        if provider_file {
            shared
                .loads
                .insert("p".to_owned(), hub::ProviderLoad::Queued { asked });
            shared.pending_loads.push_back("p".to_owned());
        }
        shared.push(command(first), Value::String(String::new()), asked)
    };
    let (thread_hub, dir) = (Arc::clone(&hub), dir.to_owned());
    let (done_tx, done_rx) = mpsc::channel();
    let load_by = asked.checked_add(LOAD_TIMEOUT);
    thread::spawn(move || {
        schedule::serve(
            Arc::clone(&thread_hub),
            schedule::Start {
                name: "ext".to_owned(),
                dir,
                home: PathBuf::from("/nonexistent-fiber-home"),
                run_entry: true,
                load_by,
                memory_cap: MEMORY_CAP,
                browser: Arc::new(SystemBrowser::default()),
                session: None,
                secrets: Vec::new(),
                deps: Default::default(),
            },
        );
        match done_tx.send(()) {
            Ok(()) | Err(mpsc::SendError(())) => {}
        }
    });
    if provider_file {
        assert!(until(&hub, |shared| matches!(
            shared.loads.get("p"),
            Some(hub::ProviderLoad::Loaded)
        )));
    }
    (hub, id, done_rx)
}

/// Waits until `check` holds for the hub's state, or the must-succeed bound passes.
fn until(hub: &Hub, check: impl Fn(&Shared) -> bool) -> bool {
    let shared = hub.lock();
    hub.wait_for(shared, WAIT_UNTIL, check)
}

fn stop(hub: &Hub) {
    hub.lock().phase = Phase::Stopped(hub::StopReason::Stopped);
    hub.notify();
}

/// A stopped extension's thread quits while a callback is parked, and the
/// call queued behind it never starts.
#[test]
fn the_thread_quits_once_stopped_with_a_callback_parked() {
    let server = fakes::ProviderServer::start([fakes::Response::status(200, "ok")]).unwrap();
    server.hold();
    let url = server.url();
    let dir = extension(
        "parked",
        &format!(
            "fiber.command(\"hold\", {{ timeout = 5000, run = function() return host.http({{ url = \"{url}\" }}).body end }})\n\
             fiber.command(\"later\", {{ timeout = 5000, run = function() return \"later\" end }})\n"
        ),
    );
    let clock = FakeClock::new();
    let (hub, hold, done) = serve_after(dir.path(), "hold", &clock);
    assert!(
        server.await_requests(1, Deadline::after(WAIT_UNTIL)),
        "waited for hold to reach the server"
    );
    assert!(until(&hub, |s| matches!(
        s.calls.get(&hold),
        Some(Progress::Started {
            run: Run::Parked,
            ..
        })
    )));
    let later = hub.lock().push(command("later"), Value::Null, clock.now());
    stop(&hub);
    Deadline::after(WAIT_UNTIL)
        .recv(&done)
        .expect("waited for the extension thread to quit");
    assert!(matches!(
        hub.lock().calls.get(&later),
        Some(Progress::Queued)
    ));
}

/// While a command is parked, the next command does not start: a provider
/// call queued behind the queued command still runs, which proves the
/// thread judged the queue with the command in front of it.
#[test]
fn a_command_queued_behind_a_parked_command_does_not_start() {
    let server = fakes::ProviderServer::start([fakes::Response::status(200, "ok")]).unwrap();
    server.hold();
    let url = server.url();
    let dir = mixed_extension(
        "parked-second",
        &format!(
            "fiber.command(\"hold\", {{ timeout = 5000, run = function() return host.http({{ url = \"{url}\" }}).body end }})\n\
             fiber.command(\"second\", {{ timeout = 5000, run = function() return \"second\" end }})\n\
             fiber.provider(\"p\", {{ sign = {{ timeout = 1000, run = function() return {{}} end }} }})\n"
        ),
    );
    let clock = FakeClock::new();
    let (hub, hold, done) = serve_after(dir.path(), "hold", &clock);
    assert!(
        server.await_requests(1, Deadline::after(WAIT_UNTIL)),
        "waited for hold to reach the server"
    );
    assert!(until(&hub, |s| matches!(
        s.calls.get(&hold),
        Some(Progress::Started {
            run: Run::Parked,
            ..
        })
    )));
    let asked = clock.now();
    let (second, sign) = {
        let mut shared = hub.lock();
        let second = shared.push(command("second"), Value::Null, asked);
        let sign = shared.push(
            Target::Provider {
                name: "p".to_owned(),
                function: "sign",
                credential: None,
            },
            Value::Null,
            asked,
        );
        (second, sign)
    };
    hub.notify();
    assert!(until(&hub, |s| matches!(
        s.calls.get(&sign),
        Some(Progress::Done(Ok(_)))
    )));
    {
        let shared = hub.lock();
        assert!(
            matches!(shared.calls.get(&second), Some(Progress::Queued)),
            "the second command started while hold was parked"
        );
        assert!(shared.queue.iter().any(|job| job.id == second));
    }
    stop(&hub);
    Deadline::after(WAIT_UNTIL)
        .recv(&done)
        .expect("waited for the extension thread to quit");
}

/// A thread stopped while a callback runs quits when that callback ends,
/// and does not start the call queued behind it.
#[test]
fn the_thread_quits_after_the_running_callback_once_stopped() {
    let dir = extension(
        "running",
        "fiber.command(\"spin\", { timeout = 1000, run = function() require(\"go_spin\") while true do end end })\n\
         fiber.command(\"later\", { timeout = 5000, run = function() return \"later\" end })\n",
    );
    let went = go_module(dir.path(), "spin");
    let clock = FakeClock::new();
    let (hub, spin, done) = serve_after(dir.path(), "spin", &clock);
    let later = hub.lock().push(command("later"), Value::Null, clock.now());
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&went)
        .expect("waited for spin to pass its clock check");
    assert!(until(&hub, |s| matches!(
        s.calls.get(&spin),
        Some(Progress::Started {
            run: Run::Running,
            ..
        })
    )));
    stop(&hub);
    // No thread of the code under test waits on the clock: the spinning callback reads it in its interrupt and never parks (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_millis(1000));
    assert!(until(&hub, |s| matches!(
        s.calls.get(&spin),
        Some(Progress::Done(_))
    )));
    Deadline::after(WAIT_UNTIL)
        .recv(&done)
        .expect("waited for the extension thread to quit");
    assert!(matches!(
        hub.lock().calls.get(&later),
        Some(Progress::Queued)
    ));
}

/// `require("go_<name>")` is a signal, not a barrier. The loader runs the
/// registered observer before it opens the file; the observer reports that
/// and `require` reads an empty module, so the code runs on. Nothing stays
/// blocked in it. Each name is used once per VM, because `require` caches.
fn go_module(dir: &Path, name: &str) -> mpsc::Receiver<String> {
    let path = dir.join(format!("go_{name}.lua"));
    std::fs::File::create(&path).unwrap();
    let (tx, rx) = mpsc::channel();
    crate::lua::observe_load(
        path.canonicalize().unwrap(),
        Box::new(move || {
            let thread = thread::current().name().unwrap_or("<unnamed>").to_owned();
            match tx.send(thread) {
                Ok(()) | Err(mpsc::SendError(_)) => {}
            }
        }),
    );
    rx
}

/// When a running callback abandons the VM, every other waiter, queued or
/// parked, command or provider call, gets `Stopped` at once rather than at
/// its own deadline.
#[test]
fn an_abandoned_vm_wakes_every_queued_and_parked_waiter() {
    let park = fakes::ProviderServer::start([fakes::Response::status(200, "ok")]).unwrap();
    park.hold();
    let models = fakes::ProviderServer::start([fakes::Response::status(200, "ok")]).unwrap();
    models.hold();
    let (park_url, models_url) = (park.url(), models.url());
    let dir = mixed_extension(
        "abandon",
        &format!(
            "fiber.command(\"park\", {{ timeout = 30000, run = function() return host.http({{ url = \"{park_url}\" }}).body end }})\n\
             fiber.command(\"queued\", {{ timeout = 8000, run = function() return \"ran\" end }})\n\
             fiber.provider(\"p\", {{\n\
               models = {{ timeout = 30000, run = function() return host.http({{ url = \"{models_url}\" }}).body end }},\n\
               sign = {{ timeout = 50, run = function() require(\"go_sign\") setmetatable({{}}, {{ __gc = function() while true do end end }}); collectgarbage() end }},\n\
             }})\n"
        ),
    );
    // The go module is sign's first statement, before the finalizer's loop.
    // The finalizer runs with the hook off, so only the caller's grace stops it.
    let went = go_module(dir.path(), "sign");
    let clock = FakeClock::new();
    let ext = Arc::new(LuaExtension::new(
        "ext",
        dir.path(),
        "/nonexistent-fiber-home",
        clock.clone(),
    ));
    let (tx, rx) = mpsc::channel();
    let run = |what: &'static str, f: fn(&LuaExtension) -> Result<Value, Error>| {
        let (ext, tx) = (Arc::clone(&ext), tx.clone());
        thread::spawn(move || tx.send((what, f(&ext))))
            .thread()
            .id()
    };
    let asked = clock.now();
    run("park", |e| e.command("park", "").map(Value::String));
    assert!(
        park.await_requests(1, Deadline::after(WAIT_SERVER)),
        "waited for park to reach the server"
    );
    run("models", |e| e.provider_call("p", "models", Value::Null));
    assert!(
        models.await_requests(1, Deadline::after(WAIT_SERVER)),
        "waited for models to reach the server"
    );
    run("queued", |e| e.command("queued", "").map(Value::String));
    let sign = run("sign", |e| e.provider_call("p", "sign", Value::Null));
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&went)
        .expect("waited for sign to pass its clock check");
    let abandon = asked + Duration::from_millis(50) + GRACE;
    assert!(
        clock.await_parked(abandon, fakes::Deadline::after(WAIT_SERVER)),
        "waited for sign to park at its grace"
    );
    clock.advance_when_parked(
        Some(abandon),
        Some(sign),
        Duration::from_millis(50) + GRACE,
        &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
    );
    let mut seen = BTreeMap::new();
    // One deadline for the whole wait: the loop drains one stream.
    let wait = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    for _ in 0..4 {
        let (what, result) = wait.recv(&rx).expect("waited for a waiter to return");
        seen.insert(what, result.unwrap_err());
    }
    let Error::Abandoned { callback, .. } = &seen["sign"] else {
        panic!("sign did not abandon: {:?}", seen["sign"])
    };
    for what in ["park", "models", "queued"] {
        assert!(
            matches!(seen[what], Error::Stopped { .. }),
            "{what}: {:?}",
            seen[what]
        );
    }
    let shared = ext.hub.lock();
    assert_abandoned_notice(&shared, "ext", callback);
    drop(shared);
    assert!(!ext.is_running());
}

/// A call that finds no thread started fails rather than wait forever.
#[test]
fn a_call_on_an_extension_with_no_thread_is_stopped() {
    let at = now();
    let mut shared = Shared::default();
    let id = shared.push(command("x"), Value::Null, at);
    let err = returned(shared.judge("ext", id, &command("x"), at, at)).unwrap_err();
    assert!(matches!(err, Error::Stopped { .. }), "{err:?}");
}

/// A credential lock on a fresh file, and a second handle on it.
fn held_lock(tag: &str) -> (fakes::TempDir, config::CredentialFile, host::Reply) {
    let home = fakes::TempDir::new(&format!("fiber-lua-{tag}"));
    let file = config::CredentialFile::new(home.path(), "acme", "default").unwrap();
    let lock = file.try_lock().unwrap().unwrap();
    (
        home,
        file,
        host::Reply::Lock(Ok(crate::oauth::Holder::File(lock))),
    )
}

#[test]
fn a_lock_reply_for_a_stopped_extension_is_dropped_and_releases_the_lock() {
    let (_home, file, reply) = held_lock("deliver-stopped");
    let hub = Hub::new(FakeClock::new());
    hub.lock().phase = Phase::Stopped(hub::StopReason::Stopped);
    assert!(file.try_lock().unwrap().is_none());
    hub.deliver(7, reply);
    assert!(hub.lock().replies.is_empty());
    assert!(file.try_lock().unwrap().is_some());
}

#[test]
fn a_lock_reply_queued_when_the_extension_stops_is_dropped_and_releases_the_lock() {
    let (_home, file, reply) = held_lock("stop-queued");
    let hub = Hub::new(FakeClock::new());
    hub.lock().phase = Phase::Ready(CallbackTimeouts::default());
    hub.deliver(7, reply);
    assert_eq!(hub.lock().replies.len(), 1);
    assert!(file.try_lock().unwrap().is_none());
    hub.lock().stop(hub::StopReason::Stopped);
    assert!(hub.lock().replies.is_empty());
    assert!(file.try_lock().unwrap().is_some());
}

#[test]
fn a_lock_reply_for_a_ready_extension_is_kept_with_its_lock() {
    let (_home, file, reply) = held_lock("deliver-ready");
    let hub = Hub::new(FakeClock::new());
    hub.lock().phase = Phase::Ready(CallbackTimeouts::default());
    hub.deliver(7, reply);
    assert_eq!(hub.lock().replies.len(), 1);
    assert!(file.try_lock().unwrap().is_none());
}

/// A timer target names its id: `timer <id>`.
#[test]
fn a_timer_target_displays_its_id() {
    assert_eq!(Target::Timer { id: 7 }.to_string(), "timer 7");
}

/// A hook queued while a command is parked on `host.http` starts only after
/// the command finishes: hooks, watcher deliveries and commands form one
/// stream, in the order they happened.
#[test]
fn a_hook_queued_behind_a_parked_command_does_not_start() {
    let server = fakes::ProviderServer::start([fakes::Response::status(200, "ok")]).unwrap();
    server.hold();
    let url = server.url();
    let dir = mixed_extension(
        "hook-behind-parked-command",
        &format!(
            "fiber.command(\"hold\", {{ timeout = 5000, run = function() return host.http({{ url = \"{url}\" }}).body end }})\n\
             fiber.hook(\"after_tool\", {{ timeout = 5000, on_failure = \"non-blocking\", run = function(call) return {{}} end }})\n\
             fiber.provider(\"p\", {{ sign = {{ timeout = 1000, run = function() return {{}} end }} }})\n"
        ),
    );
    let clock = FakeClock::new();
    let (hub, hold, done) = serve_after(dir.path(), "hold", &clock);
    assert!(
        server.await_requests(1, Deadline::after(WAIT_UNTIL)),
        "waited for hold to reach the server"
    );
    assert!(until(&hub, |s| matches!(
        s.calls.get(&hold),
        Some(Progress::Started {
            run: Run::Parked,
            ..
        })
    )));
    let asked = clock.now();
    let (hook, sign) = {
        let mut shared = hub.lock();
        let hook = shared.push(
            Target::Hook {
                point: "after_tool".to_owned(),
                index: 0,
            },
            serde_json::json!({}),
            asked,
        );
        // A provider function queued behind the hook still runs, which proves
        // the thread judged the queue with the hook in front of it.
        let sign = shared.push(
            Target::Provider {
                name: "p".to_owned(),
                function: "sign",
                credential: None,
            },
            Value::Null,
            asked,
        );
        (hook, sign)
    };
    hub.notify();
    assert!(until(&hub, |s| matches!(
        s.calls.get(&sign),
        Some(Progress::Done(Ok(_)))
    )));
    {
        let shared = hub.lock();
        assert!(
            matches!(shared.calls.get(&hook), Some(Progress::Queued)),
            "the hook started while hold was parked"
        );
        assert!(shared.queue.iter().any(|job| job.id == hook));
    }
    stop(&hub);
    Deadline::after(WAIT_UNTIL)
        .recv(&done)
        .expect("waited for the extension thread to quit");
}

/// A command queued while a hook is parked likewise waits for the hook.
#[test]
fn a_command_queued_behind_a_parked_hook_does_not_start() {
    let server = fakes::ProviderServer::start([fakes::Response::status(200, "ok")]).unwrap();
    server.hold();
    let url = server.url();
    let dir = mixed_extension(
        "command-behind-parked-hook",
        &format!(
            "fiber.command(\"later\", {{ timeout = 5000, run = function() return \"later\" end }})\n\
             fiber.hook(\"after_tool\", {{ timeout = 5000, on_failure = \"non-blocking\", run = function(call) return host.http({{ url = \"{url}\" }}) end }})\n\
             fiber.provider(\"p\", {{ sign = {{ timeout = 1000, run = function() return {{}} end }} }})\n"
        ),
    );
    let clock = FakeClock::new();
    let hub = Hub::new(clock.clone());
    let asked = clock.now();
    let hook = {
        let mut shared = hub.lock();
        shared.phase = Phase::Registering { abandon_at: None };
        shared
            .loads
            .insert("p".to_owned(), hub::ProviderLoad::Queued { asked });
        shared.pending_loads.push_back("p".to_owned());
        shared.push(
            Target::Hook {
                point: "after_tool".to_owned(),
                index: 0,
            },
            serde_json::json!({}),
            asked,
        )
    };
    let (thread_hub, dir) = (Arc::clone(&hub), dir.path().to_owned());
    let (done_tx, done_rx) = mpsc::channel();
    let load_by = asked.checked_add(LOAD_TIMEOUT);
    thread::spawn(move || {
        schedule::serve(
            Arc::clone(&thread_hub),
            schedule::Start {
                name: "ext".to_owned(),
                dir,
                home: PathBuf::from("/nonexistent-fiber-home"),
                run_entry: true,
                load_by,
                memory_cap: MEMORY_CAP,
                browser: Arc::new(SystemBrowser::default()),
                session: None,
                secrets: Vec::new(),
                deps: Default::default(),
            },
        );
        match done_tx.send(()) {
            Ok(()) | Err(mpsc::SendError(())) => {}
        }
    });
    assert!(until(&hub, |shared| matches!(
        shared.loads.get("p"),
        Some(hub::ProviderLoad::Loaded)
    )));
    assert!(
        server.await_requests(1, Deadline::after(WAIT_UNTIL)),
        "waited for the hook to reach the server"
    );
    assert!(until(&hub, |s| matches!(
        s.calls.get(&hook),
        Some(Progress::Started {
            run: Run::Parked,
            ..
        })
    )));
    let asked = clock.now();
    let (later, sign) = {
        let mut shared = hub.lock();
        let later = shared.push(command("later"), Value::Null, asked);
        let sign = shared.push(
            Target::Provider {
                name: "p".to_owned(),
                function: "sign",
                credential: None,
            },
            Value::Null,
            asked,
        );
        (later, sign)
    };
    hub.notify();
    assert!(until(&hub, |s| matches!(
        s.calls.get(&sign),
        Some(Progress::Done(Ok(_)))
    )));
    {
        let shared = hub.lock();
        assert!(
            matches!(shared.calls.get(&later), Some(Progress::Queued)),
            "the command started while the hook was parked"
        );
        assert!(shared.queue.iter().any(|job| job.id == later));
    }
    stop(&hub);
    Deadline::after(WAIT_UNTIL)
        .recv(&done_rx)
        .expect("waited for the extension thread to quit");
}

/// A held command does not start, and a hook queued after it waits too,
/// until `release`; after `release` it runs.
#[test]
fn a_held_command_blocks_the_stream_until_released() {
    let dir = mixed_extension(
        "held-blocks-stream",
        "fiber.command(\"held\", { timeout = 5000, run = function() host.log(\"held ran\") end })\n\
         fiber.hook(\"after_tool\", { timeout = 5000, on_failure = \"non-blocking\", run = function(call) return {} end })\n\
         fiber.provider(\"p\", { sign = { timeout = 1000, run = function() return {} end } })\n",
    );
    let clock = FakeClock::new();
    let hub = Hub::new(clock.clone());
    let asked = clock.now();
    let held = {
        let mut shared = hub.lock();
        shared.phase = Phase::Registering { abandon_at: None };
        shared
            .loads
            .insert("p".to_owned(), hub::ProviderLoad::Queued { asked });
        shared.pending_loads.push_back("p".to_owned());
        shared.push_held(command("held"), Value::Null, asked)
    };
    let (thread_hub, dir) = (Arc::clone(&hub), dir.path().to_owned());
    let (done_tx, done_rx) = mpsc::channel();
    let load_by = asked.checked_add(LOAD_TIMEOUT);
    thread::spawn(move || {
        schedule::serve(
            Arc::clone(&thread_hub),
            schedule::Start {
                name: "ext".to_owned(),
                dir,
                home: PathBuf::from("/nonexistent-fiber-home"),
                run_entry: true,
                load_by,
                memory_cap: MEMORY_CAP,
                browser: Arc::new(SystemBrowser::default()),
                session: None,
                secrets: Vec::new(),
                deps: Default::default(),
            },
        );
        match done_tx.send(()) {
            Ok(()) | Err(mpsc::SendError(())) => {}
        }
    });
    // Wait until the entry script has run: the held job is still queued.
    assert!(until(&hub, |s| matches!(s.phase, Phase::Ready(_))));
    assert!(until(&hub, |shared| matches!(
        shared.loads.get("p"),
        Some(hub::ProviderLoad::Loaded)
    )));
    let asked = clock.now();
    let (hook, sign) = {
        let mut shared = hub.lock();
        let hook = shared.push(
            Target::Hook {
                point: "after_tool".to_owned(),
                index: 0,
            },
            serde_json::json!({}),
            asked,
        );
        let sign = shared.push(
            Target::Provider {
                name: "p".to_owned(),
                function: "sign",
                credential: None,
            },
            Value::Null,
            asked,
        );
        (hook, sign)
    };
    hub.notify();
    // The provider runs in the gap, proving the thread judged the queue; the
    // held command and the hook behind it stay queued.
    assert!(until(&hub, |s| matches!(
        s.calls.get(&sign),
        Some(Progress::Done(Ok(_)))
    )));
    {
        let shared = hub.lock();
        assert!(
            matches!(shared.calls.get(&held), Some(Progress::Queued)),
            "the held command started before release"
        );
        assert!(
            matches!(shared.calls.get(&hook), Some(Progress::Queued)),
            "the hook queued after a held command started"
        );
    }
    hub.release(held);
    assert!(until(&hub, |s| !matches!(
        s.calls.get(&held),
        Some(Progress::Queued)
    )));
    stop(&hub);
    Deadline::after(WAIT_UNTIL)
        .recv(&done_rx)
        .expect("waited for the extension thread to quit");
}

/// Each bad `fiber.command` spec leaves one problem naming it, and the other
/// registrations stand.
#[test]
fn each_bad_command_spec_leaves_one_problem_and_the_rest_stand() {
    let dir = extension(
        "bad-command-specs",
        "fiber.command(\"\", { timeout = 1000, run = function() end })\n\
         fiber.command(\"has space\", { timeout = 1000, run = function() end })\n\
         fiber.command(\"a/b\", { timeout = 1000, run = function() end })\n\
         fiber.command(\"a:b\", { timeout = 1000, run = function() end })\n\
         fiber.command(\"no-timeout\", { run = function() end })\n\
         fiber.command(\"no-run\", { timeout = 1000 })\n\
         fiber.command(\"bad-desc\", { timeout = 1000, run = function() end, description = \"two\\nlines\" })\n\
         fiber.command(\"good\", { timeout = 1000, description = \"fine\", run = function() return \"good\" end })\n",
    );
    let clock = FakeClock::new();
    let ext = LuaExtension::new(
        "ext",
        dir.path(),
        PathBuf::from("/nonexistent-fiber-home"),
        clock,
    );
    let declared = ext.hooks().expect("the entry script runs");
    assert_eq!(
        declared.problems.len(),
        7,
        "one problem per bad spec: {:?}",
        declared.problems
    );
    for name in [
        "``",
        "`has space`",
        "`a/b`",
        "`a:b`",
        "`no-timeout`",
        "`no-run`",
        "`bad-desc`",
    ] {
        assert!(
            declared.problems.iter().any(|p| p.contains(name)),
            "a problem names {name}: {:?}",
            declared.problems
        );
    }
    let commands = ext.commands().expect("commands list");
    assert_eq!(
        commands,
        vec![("good".to_owned(), "fine".to_owned())],
        "the good registration stands"
    );
}

/// A command registers with and without `description`; absent defaults to `""`.
#[test]
fn a_command_registers_with_and_without_description() {
    let dir = extension(
        "command-descriptions",
        "fiber.command(\"plain\", { timeout = 1000, run = function() end })\n\
         fiber.command(\"noted\", { timeout = 1000, description = \"Does things.\", run = function() end })\n",
    );
    let clock = FakeClock::new();
    let ext = LuaExtension::new(
        "ext",
        dir.path(),
        PathBuf::from("/nonexistent-fiber-home"),
        clock,
    );
    let mut commands = ext.commands().expect("commands list");
    commands.sort();
    assert_eq!(
        commands,
        vec![
            ("noted".to_owned(), "Does things.".to_owned()),
            ("plain".to_owned(), String::new()),
        ]
    );
}

/// A hook target at `point`, first in registration order.
fn hook(point: &str) -> Target {
    Target::Hook {
        point: point.to_owned(),
        index: 0,
    }
}

/// Ready with one hook at `point` timing out after `ms`.
fn ready_hook(point: &str, ms: u64) -> Shared {
    let mut shared = in_phase(Phase::Ready(CallbackTimeouts::default()));
    let Phase::Ready(timeouts) = &mut shared.phase else {
        panic!("not ready");
    };
    timeouts.hooks.by_point.insert(
        point.to_owned(),
        vec![declared::DeclaredHook {
            phase: HookPhase::Transform,
            blocking: false,
            timeout: Duration::from_millis(ms),
            entry: None,
            phase_explicit: false,
        }],
    );
    shared
}

/// A running hook at its deadline has failed: the caller takes the timeout
/// at once, without waiting the grace, and the VM stays up.
#[test]
fn a_running_hook_at_its_deadline_times_out_and_leaves_the_vm_up() {
    let at = now();
    let asked = ago(at, 50);
    let mut shared = ready_hook("before_message", 50);
    let id = shared.push(hook("before_message"), Value::Null, asked);
    shared.queue.clear();
    shared.calls.insert(
        id,
        Progress::Started {
            deadline: Some(at),
            run: Run::Running,
        },
    );
    let err = returned(shared.judge("ext", id, &hook("before_message"), asked, at)).unwrap_err();
    assert!(
        matches!(&err, Error::Timeout { callback, timeout_ms: 50, .. } if callback == "before_message"),
        "{err:?}"
    );
    assert!(matches!(shared.phase, Phase::Ready(_)));
    assert!(shared.calls.is_empty() && shared.queue.is_empty());
}

/// A running hook just before its deadline still waits: flipping the
/// deadline comparison to answer early would return here.
#[test]
fn a_running_hook_before_its_deadline_waits() {
    let at = now();
    let asked = ago(at, 49);
    let mut shared = ready_hook("before_message", 50);
    let id = shared.push(hook("before_message"), Value::Null, asked);
    shared.queue.clear();
    shared.calls.insert(
        id,
        Progress::Started {
            deadline: Some(at),
            run: Run::Running,
        },
    );
    let (Next::Sleep(until), _) =
        shared.judge("ext", id, &hook("before_message"), asked, ago(at, 1))
    else {
        panic!("a hook returned before its deadline")
    };
    assert_eq!(until, Some(at));
}

/// A hook still on the thread past its grace abandons the VM: the
/// interrupt could not stop it. The next call fails with the stored
/// abandoned error.
#[test]
fn a_running_hook_past_its_grace_abandons_the_vm() {
    let at = now();
    let asked = ago(at, 1200);
    let mut shared = ready_hook("before_message", 50);
    let id = shared.push(hook("before_message"), Value::Null, asked);
    shared.queue.clear();
    shared.calls.insert(
        id,
        Progress::Started {
            deadline: Some(ago(at, 1100)),
            run: Run::Running,
        },
    );
    let err = returned(shared.judge("ext", id, &hook("before_message"), asked, at)).unwrap_err();
    assert!(
        matches!(&err, Error::Abandoned { callback, .. } if callback == "before_message"),
        "{err:?}"
    );
    assert!(matches!(
        shared.phase,
        Phase::Stopped(hub::StopReason::Abandoned { .. })
    ));
    assert_abandoned_notice(&shared, "ext", "before_message");
    let next = shared.push(hook("before_message"), Value::Null, at);
    let err = returned(shared.judge("ext", next, &hook("before_message"), at, at)).unwrap_err();
    assert!(
        matches!(&err, Error::Abandoned { callback, .. } if callback == "before_message"),
        "{err:?}"
    );
    // `docs/extensions.md`, "When an extension misbehaves": Fiber shows one
    // `extension_abandoned` notice.
    assert_eq!(abandoned_notices(shared.router.emitted_events()).len(), 1);
}

/// A hook that outruns its caller's `Timeout` is abandoned by the next call
/// past its grace: the worker may be stuck in the VM, so the next judge
/// stops it. Within its grace the VM stays up.
#[test]
fn a_timed_out_hook_still_running_past_its_grace_abandons_on_the_next_call() {
    let at = now();
    let asked = ago(at, 1200);
    let mut shared = ready_hook("before_message", 50);
    let id = shared.push(hook("before_message"), Value::Null, asked);
    shared.queue.clear();
    shared.calls.insert(
        id,
        Progress::Started {
            deadline: Some(ago(at, 1150)),
            run: Run::Running,
        },
    );
    let err = returned(shared.judge("ext", id, &hook("before_message"), asked, ago(at, 200)))
        .unwrap_err();
    assert!(
        matches!(&err, Error::Timeout { callback, timeout_ms: 50, .. } if callback == "before_message"),
        "{err:?}"
    );
    assert!(matches!(shared.phase, Phase::Ready(_)));
    let next = shared.push(hook("before_message"), Value::Null, at);
    let err = returned(shared.judge("ext", next, &hook("before_message"), at, at)).unwrap_err();
    assert!(
        matches!(&err, Error::Abandoned { callback, .. } if callback == "before_message"),
        "{err:?}"
    );
    assert!(matches!(
        shared.phase,
        Phase::Stopped(hub::StopReason::Abandoned { .. })
    ));
    assert_abandoned_notice(&shared, "ext", "before_message");
}

/// A parked hook at its deadline still waits out its grace: only a hook on
/// the thread answers at its deadline, which a flipped park check would
/// break here.
#[test]
fn a_parked_hook_at_its_deadline_waits_out_its_grace() {
    let at = now();
    let asked = ago(at, 50);
    let mut shared = ready_hook("before_message", 50);
    let id = shared.push(hook("before_message"), Value::Null, asked);
    shared.queue.clear();
    shared.calls.insert(
        id,
        Progress::Started {
            deadline: Some(at),
            run: Run::Parked,
        },
    );
    let (Next::Sleep(until), _) = shared.judge("ext", id, &hook("before_message"), asked, at)
    else {
        panic!("a parked hook returned at its deadline")
    };
    assert_eq!(until, Some(at + GRACE));
}

/// A running command at its deadline has failed: the caller takes the timeout
/// at once, without waiting the grace, and the VM stays up.
#[test]
fn a_running_command_at_its_deadline_times_out_and_leaves_the_vm_up() {
    let at = now();
    let asked = ago(at, 50);
    let mut shared = ready(&[("spin", 50)]);
    let id = shared.push(command("spin"), Value::Null, asked);
    shared.queue.clear();
    shared.calls.insert(
        id,
        Progress::Started {
            deadline: Some(at),
            run: Run::Running,
        },
    );
    let err = returned(shared.judge("ext", id, &command("spin"), asked, at)).unwrap_err();
    assert!(
        matches!(&err, Error::Timeout { callback, timeout_ms: 50, .. } if callback == "spin"),
        "{err:?}"
    );
    assert!(matches!(shared.phase, Phase::Ready(_)));
    assert!(
        shared.abandon.as_ref().is_some_and(|watch| watch.id == id),
        "the Timeout arms the abandon watch"
    );
}

/// A running command just before its deadline still waits: flipping the
/// deadline comparison to answer early would return here.
#[test]
fn a_running_command_before_its_deadline_waits() {
    let at = now();
    let asked = ago(at, 49);
    let mut shared = ready(&[("spin", 50)]);
    let id = shared.push(command("spin"), Value::Null, asked);
    shared.queue.clear();
    shared.calls.insert(
        id,
        Progress::Started {
            deadline: Some(at),
            run: Run::Running,
        },
    );
    let (Next::Sleep(until), _) = shared.judge("ext", id, &command("spin"), asked, ago(at, 1))
    else {
        panic!("a command returned before its deadline")
    };
    assert_eq!(until, Some(at));
}

/// A running command inside its grace times out, and at its grace it is
/// abandoned: both sides of the grace boundary.
#[test]
fn a_running_command_one_millisecond_inside_its_grace_times_out() {
    let deadline = now();
    let asked = ago(deadline, 50);
    // One millisecond inside the grace: the caller takes the timeout and the
    // VM stays up.
    {
        let at = deadline
            .checked_add(GRACE)
            .and_then(|at| at.checked_sub(Duration::from_millis(1)))
            .unwrap();
        let mut shared = ready(&[("spin", 50)]);
        let id = shared.push(command("spin"), Value::Null, asked);
        shared.queue.clear();
        shared.calls.insert(
            id,
            Progress::Started {
                deadline: Some(deadline),
                run: Run::Running,
            },
        );
        let err = returned(shared.judge("ext", id, &command("spin"), asked, at)).unwrap_err();
        assert!(
            matches!(&err, Error::Timeout { callback, timeout_ms: 50, .. } if callback == "spin"),
            "{err:?}"
        );
        assert!(matches!(shared.phase, Phase::Ready(_)));
    }
    // Exactly at the grace: the VM is abandoned.
    {
        let at = deadline + GRACE;
        let mut shared = ready(&[("spin", 50)]);
        let id = shared.push(command("spin"), Value::Null, asked);
        shared.queue.clear();
        shared.calls.insert(
            id,
            Progress::Started {
                deadline: Some(deadline),
                run: Run::Running,
            },
        );
        let err = returned(shared.judge("ext", id, &command("spin"), asked, at)).unwrap_err();
        assert!(
            matches!(&err, Error::Abandoned { callback, .. } if callback == "spin"),
            "{err:?}"
        );
        assert!(matches!(
            shared.phase,
            Phase::Stopped(hub::StopReason::Abandoned { .. })
        ));
    }
}

/// A parked command at its deadline still waits out its grace: only a command
/// on the thread answers at its deadline.
#[test]
fn a_parked_command_at_its_deadline_waits_out_its_grace() {
    let at = now();
    let asked = ago(at, 50);
    let mut shared = ready(&[("spin", 50)]);
    let id = shared.push(command("spin"), Value::Null, asked);
    shared.queue.clear();
    shared.calls.insert(
        id,
        Progress::Started {
            deadline: Some(at),
            run: Run::Parked,
        },
    );
    let (Next::Sleep(until), _) = shared.judge("ext", id, &command("spin"), asked, at) else {
        panic!("a parked command returned at its deadline")
    };
    assert_eq!(until, Some(at + GRACE));
}

/// A command that outruns its caller's `Timeout` is abandoned by the next call
/// past its grace: the worker may be stuck in the VM, so the next judge
/// stops it. Within its grace the VM stays up.
#[test]
fn a_timed_out_command_still_running_past_its_grace_abandons_on_the_next_call() {
    let at = now();
    let asked = ago(at, 1200);
    let mut shared = ready(&[("spin", 50)]);
    let id = shared.push(command("spin"), Value::Null, asked);
    shared.queue.clear();
    shared.calls.insert(
        id,
        Progress::Started {
            deadline: Some(ago(at, 1150)),
            run: Run::Running,
        },
    );
    let err = returned(shared.judge("ext", id, &command("spin"), asked, ago(at, 200))).unwrap_err();
    assert!(
        matches!(&err, Error::Timeout { callback, timeout_ms: 50, .. } if callback == "spin"),
        "{err:?}"
    );
    assert!(matches!(shared.phase, Phase::Ready(_)));
    let next = shared.push(command("spin"), Value::Null, at);
    let err = returned(shared.judge("ext", next, &command("spin"), at, at)).unwrap_err();
    assert!(
        matches!(&err, Error::Abandoned { callback, .. } if callback == "spin"),
        "{err:?}"
    );
    assert!(matches!(
        shared.phase,
        Phase::Stopped(hub::StopReason::Abandoned { .. })
    ));
}

/// While one extension's hook completion is withheld, other extensions, other
/// points and commands all complete: the pause passes everything else
/// through, which a widened check would hold up here. Nothing is released.
#[test]
fn a_withheld_hook_completion_passes_other_traffic() {
    let dir = extension(
        "other",
        "fiber.command(\"quick\", { timeout = 5000, run = function() return \"quick\" end })\n\
         fiber.hook(\"after_tool\", { timeout = 5000, on_failure = \"non-blocking\",\n\
           run = function(call) return {} end })\n\
         fiber.hook(\"before_message\", { timeout = 5000, on_failure = \"non-blocking\",\n\
           run = function(call) return {} end })\n",
    );
    let clock = FakeClock::new();
    let ext = Arc::new(LuaExtension::new(
        "fiber.test/other",
        dir.path(),
        PathBuf::from("/nonexistent-fiber-home"),
        clock,
    ));
    let (_hold_tx, hold_rx) = mpsc::channel();
    super::schedule::withhold_hook_completion("fiber.test/withheld", "before_message", hold_rx);
    // Each blocking call runs on a thread, received here with a deadline
    // naming the wait, so a pause that wrongly captured it fails here
    // instead of hanging the test.
    let (quick_tx, quick_rx) = mpsc::channel();
    let quick_caller = Arc::clone(&ext);
    thread::spawn(move || quick_tx.send(quick_caller.command("quick", "")));
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&quick_rx)
            .expect("waited for the quick command")
            .unwrap(),
        "quick"
    );
    let (after_tx, after_rx) = mpsc::channel();
    let after_caller = Arc::clone(&ext);
    thread::spawn(move || after_tx.send(after_caller.hook("after_tool", 0, serde_json::json!({}))));
    assert!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&after_rx)
            .expect("waited for the after_tool hook")
            .is_ok()
    );
    let (before_tx, before_rx) = mpsc::channel();
    let before_caller = Arc::clone(&ext);
    thread::spawn(move || {
        before_tx.send(before_caller.hook("before_message", 0, serde_json::json!({})))
    });
    assert!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&before_rx)
            .expect("waited for the before_message hook")
            .is_ok()
    );
    super::schedule::release_hook_completion();
}

/// The `before_message` flake (#2256) forced on every run: a hook spinning
/// on its first call, whose completion the test withholds past the answer
/// wait. The timeout answer must arrive off the clock advance, without the
/// worker's delivery; the worker's late completion is dropped and the VM
/// stays usable. With the delivery withheld and no fix, the answer never
/// comes and this fails at the wait below, every run and under no load.
#[test]
fn a_non_blocking_before_message_hook_past_its_timeout_is_dropped_while_its_completion_is_withheld()
{
    let dir = extension(
        "withheld",
        "local calls = 0\n\
         fiber.hook(\"before_message\", { timeout = 50, on_failure = \"non-blocking\",\n\
           run = function(call)\n\
             calls = calls + 1\n\
             if calls == 1 then require(\"go_spin\") while true do end end\n\
             return {} end })\n",
    );
    let went = go_module(dir.path(), "spin");
    let clock = FakeClock::new();
    let ext = Arc::new(LuaExtension::new(
        "fiber.test/withheld",
        dir.path(),
        PathBuf::from("/nonexistent-fiber-home"),
        clock.clone(),
    ));
    // Calling code that blocks runs on a thread, received here with a
    // deadline naming the wait.
    let (tx, rx) = mpsc::channel();
    let caller = Arc::clone(&ext);
    let caller_thread =
        thread::spawn(move || tx.send(caller.hook("before_message", 0, serde_json::json!({}))));
    // Withhold the worker's completion past the answer wait below.
    let (hold_tx, hold_rx) = mpsc::channel();
    super::schedule::withhold_hook_completion("fiber.test/withheld", "before_message", hold_rx);
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&went)
        .expect("waited for the hook to start");
    // The worker runs the hook, past the arming of its deadline: the signal
    // the advance below waits on.
    assert!(
        until(&ext.hub, |shared| shared.calls.values().any(
            |progress| matches!(
                progress,
                Progress::Started {
                    run: Run::Running,
                    ..
                }
            )
        )),
        "waited for the worker to run the hook"
    );
    let timeout_at = clock.origin() + Duration::from_millis(50);
    let caller_id = caller_thread.thread().id();
    assert!(
        clock.await_thread_parked(
            caller_id,
            Some(timeout_at),
            fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        ),
        "waited for the caller to park at its timeout"
    );
    clock.advance_when_parked(
        Some(timeout_at),
        Some(caller_id),
        Duration::from_millis(50),
        &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
    );
    let err = Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .expect("waited for the timeout answer without the worker's delivery")
        .unwrap_err();
    assert!(
        matches!(&err, Error::Timeout { callback, timeout_ms: 50, .. } if callback == "before_message"),
        "{err:?}"
    );
    assert!(err.to_string().contains("50 ms timeout"), "{err:?}");
    // The answer arrived while the worker was still withheld, so this
    // release only lets its late completion land, dropped, and the VM stays
    // usable: the next call runs the hook again.
    drop(hold_tx);
    super::schedule::release_hook_completion();
    let (again_tx, again_rx) = mpsc::channel();
    let again_caller = Arc::clone(&ext);
    thread::spawn(move || {
        again_tx.send(again_caller.hook("before_message", 0, serde_json::json!({})))
    });
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&again_rx)
        .expect("waited for the hook to run again after its timeout")
        .unwrap();
}

/// A command spinning past its timeout is answered while its completion is
/// withheld: the timeout answer must arrive off the clock advance, without
/// the worker's delivery; the worker's late completion is dropped and the VM
/// stays usable. Without the fix the answer waits on the worker's delivery,
/// so this fails at the wait below on every run.
#[test]
fn a_running_command_past_its_timeout_is_answered_while_its_completion_is_withheld() {
    let dir = extension(
        "withheld-command",
        "fiber.command(\"echo\", { timeout = 1000, run = function(text) return text end })\n\
         fiber.command(\"spin\", { timeout = 50, run = function()\n\
           require(\"go_spin\") while true do end end })\n",
    );
    let went = go_module(dir.path(), "spin");
    let clock = FakeClock::new();
    let ext = Arc::new(LuaExtension::new(
        "fiber.test/withheld-command",
        dir.path(),
        PathBuf::from("/nonexistent-fiber-home"),
        clock.clone(),
    ));
    // Withhold the worker's completion past the answer wait below.
    let (hold_tx, hold_rx) = mpsc::channel();
    super::schedule::withhold_command_completion("fiber.test/withheld-command", "spin", hold_rx);
    // Calling code that blocks runs on a thread, received here with a
    // deadline naming the wait.
    let (tx, rx) = mpsc::channel();
    let caller = Arc::clone(&ext);
    let caller_thread = thread::spawn(move || tx.send(caller.command("spin", "")));
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&went)
        .expect("waited for the command to start");
    // The worker runs the command, past the arming of its deadline: the
    // signal the advance below waits on.
    assert!(
        until(&ext.hub, |shared| shared.calls.values().any(
            |progress| matches!(
                progress,
                Progress::Started {
                    run: Run::Running,
                    ..
                }
            )
        )),
        "waited for the worker to run the command"
    );
    let timeout_at = clock.origin() + Duration::from_millis(50);
    let caller_id = caller_thread.thread().id();
    assert!(
        clock.await_thread_parked(
            caller_id,
            Some(timeout_at),
            fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        ),
        "waited for the caller to park at its timeout"
    );
    clock.advance_when_parked(
        Some(timeout_at),
        Some(caller_id),
        Duration::from_millis(50),
        &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
    );
    let err = Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .expect("waited for the timeout answer without the worker's delivery")
        .unwrap_err();
    assert!(
        matches!(&err, Error::Timeout { callback, timeout_ms: 50, .. } if callback == "spin"),
        "{err:?}"
    );
    assert!(err.to_string().contains("50 ms timeout"), "{err:?}");
    // The answer arrived while the worker was still withheld, so this
    // release only lets its late completion land, dropped, and the VM stays
    // usable: the next call runs again.
    drop(hold_tx);
    super::schedule::release_hook_completion();
    let (again_tx, again_rx) = mpsc::channel();
    let again_caller = Arc::clone(&ext);
    thread::spawn(move || again_tx.send(again_caller.command("echo", "alive")));
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&again_rx)
            .expect("waited for the next command after the timeout")
            .unwrap(),
        "alive"
    );
}

/// The watchers one entry script registered, loaded on a thread under
/// [`fakes::MUST_SUCCEED_WITHIN`]: the fake clock never ends a wait the runtime does not end
/// itself.
#[track_caller]
fn watchers_result(init: &str) -> Result<DeclaredWatchers, Error> {
    let dir = extension("watch-registration", init);
    let ext = LuaExtension::new("ext", dir.path(), dir.path(), FakeClock::new());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = ext.watchers();
        tx.send(result).unwrap();
        drop(dir);
    });
    Deadline::after(fakes::MUST_SUCCEED_WITHIN).recv_or_fail(&rx, "watch registration result")
}

/// One `host.status` line per watcher run, in run order: the fake emitter
/// the tests install, so no file or clock is involved.
struct StatusSignal(mpsc::Sender<String>);

impl contract::emit::Emit for StatusSignal {
    fn emit(&self, event: &contract::events::Event) {
        if let contract::events::Event::ExtensionUi(ui) = event
            && let contract::events::Ui::Status { status } = &ui.ui
        {
            match self.0.send(status.clone()) {
                Ok(()) | Err(mpsc::SendError(_)) => {}
            }
        }
    }
}

/// Installs the status emitter on `ext` and boots it on a thread: the
/// receiver gets the registration once the entry script ran.
#[track_caller]
fn boot_watching(
    ext: &Arc<LuaExtension>,
    statuses: mpsc::Sender<String>,
) -> mpsc::Receiver<Result<DeclaredWatchers, Error>> {
    ext.set_emit(Arc::new(StatusSignal(statuses)));
    let caller = Arc::clone(ext);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        tx.send(caller.watchers()).unwrap();
    });
    rx
}

#[test]
fn fiber_watch_registers_kinds_and_timeout() {
    let declared = watchers_result(
        "fiber.watch({\"notice\", \"step_started\"}, { timeout = 2000, run = function(ev) end })\n",
    )
    .unwrap();
    assert!(declared.problems.is_empty(), "{:?}", declared.problems);
    assert_eq!(declared.watchers.len(), 1);
    assert_eq!(
        declared.watchers[0].kinds,
        vec!["notice".to_owned(), "step_started".to_owned()]
    );
    assert_eq!(declared.watchers[0].timeout, Duration::from_millis(2000));
}

#[test]
fn a_watch_missing_its_timeout_is_not_registered_and_says_why() {
    let declared =
        watchers_result("fiber.watch({\"notice\"}, { run = function(ev) end })\n").unwrap();
    assert!(declared.watchers.is_empty());
    assert_eq!(declared.problems.len(), 1);
    assert!(
        declared.problems[0].contains("`watcher:0`")
            && declared.problems[0].contains("missing `timeout`"),
        "{}",
        declared.problems[0]
    );
}

#[test]
fn a_watch_with_a_non_table_kinds_is_not_registered_and_says_why() {
    let declared =
        watchers_result("fiber.watch(\"notice\", { timeout = 100, run = function(ev) end })\n")
            .unwrap();
    assert!(declared.watchers.is_empty());
    assert_eq!(declared.problems.len(), 1);
    assert!(
        declared.problems[0].contains("`watcher:0`") && declared.problems[0].contains("`kinds`"),
        "{}",
        declared.problems[0]
    );
}

#[test]
fn a_watch_with_an_empty_kinds_list_is_not_registered_and_says_why() {
    let declared =
        watchers_result("fiber.watch({}, { timeout = 100, run = function(ev) end })\n").unwrap();
    assert!(declared.watchers.is_empty());
    assert_eq!(declared.problems.len(), 1);
    assert!(
        declared.problems[0].contains("`watcher:0`") && declared.problems[0].contains("`kinds`"),
        "{}",
        declared.problems[0]
    );
}

#[test]
fn a_watch_with_a_non_string_kind_is_not_registered_and_says_why() {
    let declared =
        watchers_result("fiber.watch({42}, { timeout = 100, run = function(ev) end })\n").unwrap();
    assert!(declared.watchers.is_empty());
    assert_eq!(declared.problems.len(), 1);
    assert!(
        declared.problems[0].contains("`watcher:0`") && declared.problems[0].contains("`kinds`"),
        "{}",
        declared.problems[0]
    );
}

#[test]
fn a_watch_on_an_unknown_kind_is_not_registered_and_names_the_kind() {
    let declared = watchers_result(
        "fiber.watch({\"frobnicate\"}, { timeout = 100, run = function(ev) end })\n",
    )
    .unwrap();
    assert!(declared.watchers.is_empty());
    assert_eq!(declared.problems.len(), 1);
    assert!(
        declared.problems[0].contains("`watcher:0`")
            && declared.problems[0].contains("`frobnicate`"),
        "{}",
        declared.problems[0]
    );
}

#[test]
fn a_watch_keeps_its_known_kinds_and_drops_the_unknown_one() {
    let declared = watchers_result(
        "fiber.watch({\"notice\", \"frobnicate\"}, { timeout = 100, run = function(ev) end })\n",
    )
    .unwrap();
    assert_eq!(declared.watchers.len(), 1);
    assert_eq!(declared.watchers[0].kinds, vec!["notice".to_owned()]);
    assert_eq!(declared.problems.len(), 1);
    assert!(
        declared.problems[0].contains("`frobnicate`"),
        "{}",
        declared.problems[0]
    );
}

/// A pushed watcher job runs under the timeout it declared, and one the
/// entry script never registered is refused by name.
#[test]
fn a_watcher_job_serves_its_declared_timeout() {
    let dir = extension(
        "watch-serve",
        "fiber.watch({\"notice\"}, { timeout = 2000, run = function(ev) host.status('watcher-ran') end })\n",
    );
    let clock = FakeClock::new();
    let ext = Arc::new(LuaExtension::new(
        "ext",
        dir.path(),
        dir.path(),
        clock.clone(),
    ));
    let (status_tx, status_rx) = mpsc::channel();
    let boot_rx = boot_watching(&ext, status_tx);
    assert!(
        until(&ext.hub, |shared| matches!(shared.phase, Phase::Ready(_))),
        "waited for the extension to be ready"
    );
    let asked = clock.now();
    {
        let mut shared = ext.hub.lock();
        shared.push(
            Target::Watcher { index: 0 },
            serde_json::json!({"kind": "notice", "payload": {}}),
            asked,
        );
    }
    ext.hub.notify();
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&status_rx)
            .expect("waited for the watcher to run"),
        "watcher-ran"
    );
    assert!(
        until(&ext.hub, |shared| !shared.watcher_busy.contains(&0)),
        "waited for the watcher's busy bit to clear"
    );
    // A watcher the entry script never registered is refused by name.
    let missing = {
        let mut shared = ext.hub.lock();
        shared.push(
            Target::Watcher { index: 3 },
            serde_json::json!({"kind": "notice", "payload": {}}),
            clock.now(),
        )
    };
    ext.hub.notify();
    assert!(
        until(&ext.hub, |shared| matches!(
            shared.calls.get(&missing),
            Some(Progress::Done(Err(Error::UnknownCallback { callback, .. })))
            if callback == "watcher:3"
        )),
        "waited for the unregistered watcher to be refused"
    );
    assert!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&boot_rx)
            .expect("waited for the registration")
            .is_ok()
    );
}

/// A hook queued behind a watcher parked on a host call does not start:
/// the watcher holds the ordered stream.
#[test]
fn a_hook_queued_behind_a_parked_watcher_does_not_start() {
    let server = fakes::ProviderServer::start([fakes::Response::status(200, "ok")]).unwrap();
    server.hold();
    let url = server.url();
    let dir = extension(
        "hook-behind-parked-watcher",
        &format!(
            "fiber.hook(\"after_tool\", {{ timeout = 5000, on_failure = \"non-blocking\", run = function(call) host.status('hook-ran') return {{}} end }})\n\
             fiber.watch({{\"notice\"}}, {{ timeout = 5000, run = function(ev) host.http({{ url = \"{url}\" }}) host.status('watcher-ran') end }})\n"
        ),
    );
    let clock = FakeClock::new();
    let ext = Arc::new(LuaExtension::new(
        "ext",
        dir.path(),
        dir.path(),
        clock.clone(),
    ));
    let (status_tx, status_rx) = mpsc::channel();
    let _boot_rx = boot_watching(&ext, status_tx);
    assert!(
        until(&ext.hub, |shared| matches!(shared.phase, Phase::Ready(_))),
        "waited for the extension to be ready"
    );
    let asked = clock.now();
    {
        let mut shared = ext.hub.lock();
        shared.push(
            Target::Watcher { index: 0 },
            serde_json::json!({"kind": "notice", "payload": {}}),
            asked,
        );
    }
    ext.hub.notify();
    assert!(
        server.await_requests(1, Deadline::after(WAIT_UNTIL)),
        "waited for the watcher to reach the server"
    );
    assert!(
        until(&ext.hub, |shared| shared.calls.values().any(
            |progress| matches!(
                progress,
                Progress::Started {
                    run: Run::Parked,
                    ..
                }
            )
        )),
        "waited for the watcher to park"
    );
    let hook = {
        let mut shared = ext.hub.lock();
        shared.push(
            Target::Hook {
                point: "after_tool".to_owned(),
                index: 0,
            },
            serde_json::json!({}),
            clock.now(),
        )
    };
    ext.hub.notify();
    // The hook may not start while the watcher is parked: judged under the
    // hub lock, so a racing start cannot slip between the check and this.
    {
        let shared = ext.hub.lock();
        assert!(
            matches!(shared.calls.get(&hook), Some(Progress::Queued)),
            "the hook started while the watcher was parked"
        );
        assert!(shared.queue.iter().any(|job| job.id == hook));
    }
    server.release();
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&status_rx)
            .expect("waited for the watcher to run"),
        "watcher-ran"
    );
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&status_rx)
            .expect("waited for the hook to run"),
        "hook-ran"
    );
}

/// A watcher queued behind a parked hook likewise waits for the stream.
#[test]
fn a_watcher_queued_behind_a_parked_hook_does_not_start() {
    let server = fakes::ProviderServer::start([fakes::Response::status(200, "ok")]).unwrap();
    server.hold();
    let url = server.url();
    let dir = extension(
        "watcher-behind-parked-hook",
        &format!(
            "fiber.hook(\"after_tool\", {{ timeout = 5000, on_failure = \"non-blocking\", run = function(call) host.http({{ url = \"{url}\" }}) host.status('hook-ran') return {{}} end }})\n\
             fiber.watch({{\"notice\"}}, {{ timeout = 5000, run = function(ev) host.status('watcher-ran') end }})\n"
        ),
    );
    let clock = FakeClock::new();
    let ext = Arc::new(LuaExtension::new(
        "ext",
        dir.path(),
        dir.path(),
        clock.clone(),
    ));
    let (status_tx, status_rx) = mpsc::channel();
    let _boot_rx = boot_watching(&ext, status_tx);
    assert!(
        until(&ext.hub, |shared| matches!(shared.phase, Phase::Ready(_))),
        "waited for the extension to be ready"
    );
    let asked = clock.now();
    {
        let mut shared = ext.hub.lock();
        shared.push(
            Target::Hook {
                point: "after_tool".to_owned(),
                index: 0,
            },
            serde_json::json!({}),
            asked,
        );
    }
    ext.hub.notify();
    assert!(
        server.await_requests(1, Deadline::after(WAIT_UNTIL)),
        "waited for the hook to reach the server"
    );
    assert!(
        until(&ext.hub, |shared| shared.calls.values().any(
            |progress| matches!(
                progress,
                Progress::Started {
                    run: Run::Parked,
                    ..
                }
            )
        )),
        "waited for the hook to park"
    );
    let watcher = {
        let mut shared = ext.hub.lock();
        shared.push(
            Target::Watcher { index: 0 },
            serde_json::json!({"kind": "notice", "payload": {}}),
            clock.now(),
        )
    };
    ext.hub.notify();
    {
        let shared = ext.hub.lock();
        assert!(
            matches!(shared.calls.get(&watcher), Some(Progress::Queued)),
            "the watcher started while the hook was parked"
        );
        assert!(shared.queue.iter().any(|job| job.id == watcher));
    }
    server.release();
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&status_rx)
            .expect("waited for the hook to run"),
        "hook-ran"
    );
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&status_rx)
            .expect("waited for the watcher to run"),
        "watcher-ran"
    );
}

/// While one watcher's completion is withheld, the hook, the later watcher
/// and the command behind it all wait; released, they run in stream order.
#[test]
fn a_parked_watcher_holds_a_hook_a_later_watcher_and_a_command() {
    let dir = extension(
        "withheld-watcher",
        "fiber.command(\"later\", { timeout = 5000, run = function(text) host.status('command-ran') return \"later\" end })\n\
         fiber.hook(\"after_tool\", { timeout = 5000, on_failure = \"non-blocking\", run = function(call) host.status('hook-ran') return {} end })\n\
         fiber.watch({\"notice\"}, { timeout = 5000, run = function(ev) host.status('watcher-zero') end })\n\
         fiber.watch({\"notice\"}, { timeout = 5000, run = function(ev) host.status('watcher-one') end })\n",
    );
    let clock = FakeClock::new();
    let ext = Arc::new(LuaExtension::new(
        "fiber.test/withheld-watcher",
        dir.path(),
        dir.path(),
        clock.clone(),
    ));
    let (status_tx, status_rx) = mpsc::channel();
    let _boot_rx = boot_watching(&ext, status_tx);
    assert!(
        until(&ext.hub, |shared| matches!(shared.phase, Phase::Ready(_))),
        "waited for the extension to be ready"
    );
    // Withhold the first watcher's completion past everything queued below.
    let (hold_tx, hold_rx) = mpsc::channel();
    super::schedule::withhold_watcher_completion("fiber.test/withheld-watcher", 0, hold_rx);
    let asked = clock.now();
    {
        let mut shared = ext.hub.lock();
        shared.push(
            Target::Watcher { index: 0 },
            serde_json::json!({"kind": "notice", "payload": {}}),
            asked,
        );
    }
    ext.hub.notify();
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&status_rx)
            .expect("waited for the first watcher to run"),
        "watcher-zero"
    );
    // A hook, a later watcher and a command queue behind the withheld one.
    // The hook and the later watcher queue through the hub; the command
    // through its caller, which blocks until the stream reaches it.
    let hook = {
        let mut shared = ext.hub.lock();
        shared.push(
            Target::Hook {
                point: "after_tool".to_owned(),
                index: 0,
            },
            serde_json::json!({}),
            clock.now(),
        )
    };
    let second = {
        let mut shared = ext.hub.lock();
        shared.push(
            Target::Watcher { index: 1 },
            serde_json::json!({"kind": "notice", "payload": {}}),
            clock.now(),
        )
    };
    let (command_tx, command_rx) = mpsc::channel();
    let command_caller = Arc::clone(&ext);
    thread::spawn(move || {
        command_tx
            .send(command_caller.command("later", ""))
            .unwrap();
    });
    ext.hub.notify();
    // None of the three starts while the first watcher is withheld: judged
    // under the hub lock, so a racing start cannot slip between the checks.
    assert!(
        until(&ext.hub, |shared| shared.queue.len() == 3),
        "waited for the hook, the later watcher and the command to queue"
    );
    {
        let shared = ext.hub.lock();
        assert!(
            matches!(shared.calls.get(&hook), Some(Progress::Queued)),
            "the hook started while the watcher was withheld"
        );
        assert!(
            matches!(shared.calls.get(&second), Some(Progress::Queued)),
            "the later watcher started while the first was withheld"
        );
    }
    // Released, they run in stream order behind the first watcher: dropping
    // the hold sender lets the withheld completion land at once.
    drop(hold_tx);
    super::schedule::release_hook_completion();
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&command_rx)
            .expect("waited for the command to run")
            .unwrap(),
        "later"
    );
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&status_rx)
            .expect("waited for the hook's line"),
        "hook-ran"
    );
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&status_rx)
            .expect("waited for the later watcher's line"),
        "watcher-one"
    );
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&status_rx)
            .expect("waited for the command's line"),
        "command-ran"
    );
}

/// Every `fiber.hook` refusal names the entry when one is declared, and
/// matches today's string without one.
#[test]
fn hook_refusals_name_the_entry_when_given() {
    // Each refusal as the point expression, the spec's fields and the
    // reason, emitted declaring `fmt`; one refusal without an entry pins
    // today's unlabelled string. Rows that fail the same check the same
    // way share one pin (`0` stands in for `-5`, `"100"` for `1.5`,
    // `"maybe"` for `1`, `{[2] = ...}` for `{[1] = ..., [3] = ...}`); the
    // numeric point guards nothing `after_call` does not, so it has none.
    let cases: &[(&str, &str, &str)] = &[
        (
            "\"after_tool\"",
            "on_failure = \"blocking\", run = run",
            "missing `timeout`",
        ),
        (
            "\"after_tool\"",
            "timeout = 100, run = run",
            "missing `on_failure`",
        ),
        (
            "\"after_call\"",
            "timeout = 100, on_failure = \"blocking\", run = run",
            "`after_call` is not a hook point",
        ),
        (
            "\"after_tool\"",
            "phase = \"late\", timeout = 100, on_failure = \"blocking\", run = run",
            "`phase` must be `sanitize`, `transform` or `check`",
        ),
        (
            "\"after_tool\"",
            "phase = \"check\", timeout = 100, on_failure = \"blocking\", run = run",
            "a `check` hook exists only at `before_message`, `before_tool` and `before_model_call`",
        ),
        (
            "\"after_tool\"",
            "timeout = 100, on_failure = \"blocking\", run = \"no\"",
            "`run` must be a function",
        ),
        (
            "\"after_tool\"",
            "timeout = 0, on_failure = \"blocking\", run = run",
            "`timeout` must be a whole number of milliseconds above 0",
        ),
        (
            "\"after_tool\"",
            "timeout = \"100\", on_failure = \"blocking\", run = run",
            "`timeout` must be a whole number of milliseconds above 0",
        ),
        (
            "\"after_tool\"",
            "timeout = 100, on_failure = \"maybe\", run = run",
            "`on_failure` must be `blocking` or `non-blocking`",
        ),
    ];
    let mut init = String::from("local run = function() end\n");
    let mut expected = Vec::new();
    for (point, fields, why) in cases {
        init.push_str(&format!(
            "fiber.hook({point}, {{ entry = \"fmt\", {fields} }})\n"
        ));
        let name = point.trim_matches('"');
        expected.push(format!(
            "`{name}` hook not registered for entry `fmt`: {why}"
        ));
    }
    init.push_str("fiber.hook(\"after_tool\", { on_failure = \"blocking\", run = run })\n");
    expected.push("`after_tool` hook not registered: missing `timeout`".to_owned());
    init.push_str("fiber.hook(\"after_tool\", \"no\")\n");
    expected.push(
        "`after_tool` hook not registered: it takes a table of `timeout`, `on_failure` and `run`"
            .to_owned(),
    );
    init.push_str(
        "fiber.hook(\"before_tool\", { entry = \"fmt\", phase = \"check\", timeout = 1, on_failure = \"blocking\", run = run })\n",
    );
    let dir = extension("entry-labeled-refusals", &init);
    let clock = FakeClock::new();
    let ext = LuaExtension::new(
        "ext",
        dir.path(),
        PathBuf::from("/nonexistent-fiber-home"),
        clock,
    );
    let declared = ext.hooks().expect("the entry script runs");
    assert_eq!(declared.problems, expected);
    // The valid entry-carrying hook registered: the label changes only
    // refusals.
    assert_eq!(declared.by_point.get("before_tool").map(Vec::len), Some(1));
}

/// Declared entry and explicit phase survive the registrar, while an
/// omitted phase defaults to `transform` without marking itself explicit.
/// Flipping the explicit flag would list an undeclared phase; dropping the
/// entry would lose the configuration key. The phase default and its
/// explicitness follow `docs/extensions.md`, "When several hooks share a
/// point"; declared `entry` survives only from configuration declarations
/// (`docs/extensions.md`, "Hooks declared in configuration").
#[test]
fn declared_entry_and_explicit_phase_survive_the_registrar() {
    let init = [
        "local run = function() end",
        "fiber.hook(\"after_tool\", { phase = \"sanitize\", timeout = 1, on_failure = \"blocking\", entry = \"audit\", run = run })",
        "fiber.hook(\"after_tool\", { timeout = 1, on_failure = \"non-blocking\", run = run })",
        "fiber.hook(\"after_tool\", { phase = \"transform\", timeout = 1, on_failure = \"blocking\", run = run })",
        "fiber.watch({ \"turn_completed\" }, { timeout = 1, entry = \"ping\", run = run })",
        "fiber.watch({ \"turn_completed\" }, { timeout = 1, run = run })",
    ]
    .join("\n");
    let dir = extension("declared-metadata", &init);
    let clock = FakeClock::new();
    let ext = LuaExtension::new(
        "ext",
        dir.path(),
        PathBuf::from("/nonexistent-fiber-home"),
        clock,
    );
    let declared = ext.hooks().expect("the entry script runs");
    assert!(declared.problems.is_empty(), "{:?}", declared.problems);
    let hooks = &declared.by_point["after_tool"];
    assert_eq!(hooks.len(), 3);
    assert_eq!(hooks[0].entry.as_deref(), Some("audit"));
    assert!(hooks[0].phase_explicit);
    assert_eq!(hooks[0].phase, crate::lua::HookPhase::Sanitize);
    assert_eq!(hooks[1].entry, None);
    assert!(!hooks[1].phase_explicit);
    assert_eq!(hooks[1].phase, crate::lua::HookPhase::Transform);
    assert_eq!(hooks[2].entry, None);
    assert!(hooks[2].phase_explicit);
    assert_eq!(hooks[2].phase, crate::lua::HookPhase::Transform);
    let watchers = ext.watchers().expect("the entry script runs");
    assert!(watchers.problems.is_empty(), "{:?}", watchers.problems);
    assert_eq!(watchers.watchers.len(), 2);
    assert_eq!(watchers.watchers[0].entry.as_deref(), Some("ping"));
    assert_eq!(watchers.watchers[0].kinds, ["turn_completed"]);
    assert_eq!(watchers.watchers[1].entry, None);
}

/// Test-only wrappers over the hub's probes: each reaches hub state no
/// public API exposes, so the rendezvous and drain proofs call them.
impl LuaExtension {
    /// The installed diagnostic sink, if any. Test-only: no public API
    /// exposes it, and attachment is otherwise observable only through
    /// HTTP observation.
    pub(crate) fn hub_diagnostics(&self) -> Option<Arc<dyn DebugLog>> {
        self.hub.diagnostics()
    }

    /// Whether the hub lock is free right now. Test-only: the rendezvous
    /// proof reads it while an observed worker waits past it. No public
    /// API exposes the lock, and the ordering is otherwise unobservable.
    pub(crate) fn hub_unlocked(&self) -> bool {
        self.hub.try_lock().is_some()
    }

    /// Fires `hook` once when the drain's pre-replay wait parks with a
    /// watcher delivery still queued or running: the test's proof the wait
    /// engaged before it releases the parked delivery.
    pub(crate) fn pause_at_drain_wait(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        self.hub.pause_at_windows(Arc::new(move |_, window| {
            if matches!(window, hub::Window::DrainWait) {
                hook();
            }
        }));
    }

    /// Runs the hook `index` registered at `point`, in registration order
    /// from 0, passing `arg`, and returns what its `run` returned as JSON.
    pub(crate) fn hook(&self, point: &str, index: usize, arg: Value) -> Result<Value, Error> {
        self.hook_with(point, index, arg, |value| Ok((value, false)))
            .map(|(value, _, _)| value)
    }
}
