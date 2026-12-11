#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]

use std::sync::{Arc, Mutex};

use serde_json::json;

use crate::support::{Deadline, DetachedHub, HubProc, Setup, connect_hub, write_json};

#[test]
fn setup_drop_surfaces_a_normal_hub_kill_panic() {
    use std::os::unix::process::CommandExt;

    let setup = Setup::new();
    let hub = Arc::new(Mutex::new(None::<HubProc>));
    let (client, _) = connect_hub(&setup, &hub);
    drop(client);
    hub.lock()
        .unwrap()
        .take()
        .expect("the hub started")
        .kill_and_wait();

    let mut command = std::process::Command::new("/bin/sh");
    command.arg("-c").arg("exit 0").process_group(0);
    let child = command.spawn().unwrap();
    let group = child.id();
    let child = fakes::within("the fixture hub child to exit", setup.deadline, move || {
        let mut child = child;
        child.wait().unwrap();
        child
    });
    // The child is already reaped; group 1 makes kill_and_wait panic before
    // any signal, so this safely proves normal Setup drop surfaces failures.
    *hub.lock().unwrap() = Some(HubProc {
        child: Some(child),
        watchdog: Some(fakes::Watchdog::group(group)),
        group: 1,
        deadline: setup.deadline,
    });

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(setup)));
    assert!(
        result.is_err(),
        "normal Setup drop must not swallow a hub kill panic"
    );
}

#[test]
fn setup_drop_reaps_a_live_hub_during_test_unwind() {
    let mut group = None;
    let mut root = None;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let setup = Setup::new();
        write_json(
            &setup.home().join("config.json"),
            &json!({"hub": {"idle_exit_ms": 200}}),
        );
        root = Some(setup.root.path().to_path_buf());
        let hub = Arc::new(Mutex::new(None::<HubProc>));
        let (client, _) = connect_hub(&setup, &hub);
        group = Some(hub.lock().unwrap().as_ref().expect("the hub started").group);
        assert!(
            hub.lock()
                .unwrap()
                .as_mut()
                .expect("the hub started")
                .child
                .as_mut()
                .expect("the hub child is still owned")
                .try_wait()
                .unwrap()
                .is_none(),
            "the hub is live before the test unwinds"
        );
        drop(client);
        panic!("exercise setup teardown during unwinding");
    }));
    assert!(result.is_err(), "the test body panics deliberately");
    assert!(!fakes::group_alive(group.expect("the hub started")));
    assert!(!root.expect("the setup started").exists());
}

#[test]
fn a_later_tempdir_under_sweeps_an_exited_owner() {
    use std::os::unix::process::CommandExt;

    let parent = fakes::TempDir::new("fiber-sweep-parent");
    let mut owner = std::process::Command::new("/bin/sh");
    owner.arg("-c").arg("exit 0").process_group(0);
    let child = owner.spawn().unwrap();
    let owner_pid = child.id();
    assert!(
        fakes::wait_output(child, "the stale temp-dir owner")
            .status
            .success()
    );

    let stale = parent.path().join("fh-stale");
    std::fs::create_dir(&stale).unwrap();
    std::fs::write(
        parent.path().join("fh-stale.fiber-owner-pid"),
        owner_pid.to_string(),
    )
    .unwrap();
    assert!(
        stale.exists(),
        "the exited owner's directory is present before sweep"
    );

    let fresh = fakes::TempDir::under(parent.path(), "fh");
    assert!(fresh.path().exists(), "the new temp directory was created");
    assert!(
        !stale.exists(),
        "the later under-sweep removes the stale sibling"
    );
}

#[test]
fn dropping_an_unwaited_hub_proc_kills_and_reaps_its_group() {
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    let root = fakes::TempDir::new("fiber-hub-proc-drop");
    let root_path = root.path().to_path_buf();
    let deadline = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    let mut serve = Command::new("sh");
    serve
        .args(["-c", "exec sleep 30"])
        .current_dir(root.path())
        .process_group(0);
    let mut hub = HubProc::spawn_command(deadline, &mut serve);
    let group = hub.group;

    // Keep the hub's own watchdog alive until after the assertion so only
    // HubProc's drop can make the target group empty.
    let mut sacrificial = Command::new("sh");
    sacrificial.args(["-c", "exit 0"]).process_group(0);
    let mut sacrificial = sacrificial.spawn().unwrap();
    let sacrificial_group = sacrificial.id();
    assert!(
        fakes::within("the sacrificial process to exit", deadline, move || {
            sacrificial.wait().unwrap().success()
        }),
        "the sacrificial process exited successfully"
    );
    let target_watchdog = hub
        .watchdog
        .replace(fakes::Watchdog::group(sacrificial_group))
        .expect("the hub watchdog is still owned");
    drop(hub);

    let group_emptied = !fakes::group_alive(group);
    if !group_emptied {
        // The negative control leaves the child live; clean it up and reap it
        // before failing so the regression does not leak a process.
        match fakes::kill_group(group, "KILL") {
            Ok(_) | Err(_) => {}
        }
        let pid = rustix::process::Pid::from_raw(i32::try_from(group).unwrap()).unwrap();
        let (done, reaped) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            match done.send(rustix::process::waitpid(
                Some(pid),
                rustix::process::WaitOptions::empty(),
            )) {
                Ok(()) | Err(_) => {}
            }
        });
        let reaped = match Deadline::after(fakes::MUST_SUCCEED_WITHIN).recv(&reaped) {
            Ok(result) => result.expect("waiting for the negative-control child succeeds"),
            Err(_) => panic!("the negative-control hub child was reaped within the deadline"),
        };
        let (reaped_pid, _) = reaped.expect("the negative-control hub child was reaped");
        assert_eq!(reaped_pid, pid, "the dropped HubProc child was reaped");
    }
    target_watchdog.stand_down(Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    drop(root);

    assert!(group_emptied, "dropping HubProc empties its process group");
    assert!(!root_path.exists(), "the stopped hub leaves no temp root");
}

#[test]
fn stopping_a_hub_before_dropping_its_home_leaves_no_root() {
    let setup = Setup::new();
    write_json(
        &setup.home().join("config.json"),
        &json!({"hub": {"idle_exit_ms": 200}}),
    );
    let root = setup.root.path().to_path_buf();
    let hub = Arc::new(Mutex::new(None::<HubProc>));
    let (client, _) = connect_hub(&setup, &hub);
    let group = hub.lock().unwrap().as_ref().expect("the hub started").group;
    assert!(
        hub.lock()
            .unwrap()
            .as_mut()
            .expect("the hub started")
            .child
            .as_mut()
            .expect("the hub child is still owned")
            .try_wait()
            .unwrap()
            .is_none(),
        "the hub is live before normal setup teardown"
    );
    // Setup::drop owns the live hub now: it must kill and reap it before the
    // root TempDir is dropped.
    drop(client);
    drop(setup);
    assert!(!fakes::group_alive(group));
    assert!(!root.exists(), "a normally stopped hub leaves no root");
    assert!(
        !root.join("h/logs/hub.log").exists(),
        "a normally stopped hub does not recreate its removed home"
    );
}

#[test]
fn panicking_cleanup_logs_its_outcome() {
    use std::os::unix::process::CommandExt;

    const CHILD_MODE: &str = "FIBER_TEST_UNWIND_CLEANUP_LOG_CHILD";
    if std::env::var_os(CHILD_MODE).is_some() {
        let mut setup_group = None;
        let setup_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let setup = Setup::new();
            write_json(
                &setup.home().join("config.json"),
                &json!({"hub": {"idle_exit_ms": 200}}),
            );
            let hub = Arc::new(Mutex::new(None::<HubProc>));
            let (client, _) = connect_hub(&setup, &hub);
            setup_group = Some(hub.lock().unwrap().as_ref().expect("the hub started").group);
            drop(client);
            panic!("exercise setup cleanup during unwinding");
        }));
        assert!(setup_result.is_err(), "the setup test panics deliberately");
        assert!(!fakes::group_alive(
            setup_group.expect("the setup hub started")
        ));

        let mut proc_group = None;
        let proc_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let root = fakes::TempDir::new("fiber-hub-proc-unwind");
            let mut serve = std::process::Command::new("sh");
            serve
                .args(["-c", "exec sleep 30"])
                .current_dir(root.path())
                .process_group(0);
            let hub =
                HubProc::spawn_command(Deadline::after(fakes::MUST_SUCCEED_WITHIN), &mut serve);
            proc_group = Some(hub.group);
            panic!("exercise HubProc cleanup during unwinding");
        }));
        assert!(proc_result.is_err(), "the HubProc test panics deliberately");
        assert!(!fakes::group_alive(
            proc_group.expect("the HubProc started")
        ));

        let mut detached_group = None;
        let detached_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut serve = std::process::Command::new("sh");
            serve.args(["-c", "exec sleep 30"]);
            let hub =
                DetachedHub::spawn_command(Deadline::after(fakes::MUST_SUCCEED_WITHIN), &mut serve);
            detached_group = Some(hub.group);
            panic!("exercise detached-hub cleanup during unwinding");
        }));
        assert!(
            detached_result.is_err(),
            "the detached-hub test panics deliberately"
        );
        assert!(!fakes::group_alive(
            detached_group.expect("the detached hub started")
        ));
        return;
    }

    let mut child_command = std::process::Command::new(std::env::current_exe().unwrap());
    child_command
        .arg("panicking_cleanup_logs_its_outcome")
        .arg("--nocapture")
        .env(CHILD_MODE, "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0);
    let child = child_command.spawn().unwrap();
    let watchdog = fakes::Watchdog::group(child.id());
    let deadline = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    let output = fakes::within("unwind cleanup child to exit", deadline, move || {
        child.wait_with_output()
    })
    .unwrap();
    watchdog.stand_down(Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    let transcript = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "the unwind child failed: {transcript}"
    );
    assert!(
        transcript.contains("cleanup completed during test unwinding"),
        "Setup reports its unwind cleanup outcome: {transcript}"
    );
    assert!(
        transcript.contains("HubProc drop during test unwinding")
            && transcript.contains("child_reap=Ok"),
        "HubProc reports its unwind cleanup outcome: {transcript}"
    );
    assert!(
        transcript.contains("detached hub group")
            && transcript.contains("TERM during test unwinding")
            && transcript.contains("empty after TERM during test unwinding: true"),
        "DetachedHub reports its unwind cleanup outcome: {transcript}"
    );
}
