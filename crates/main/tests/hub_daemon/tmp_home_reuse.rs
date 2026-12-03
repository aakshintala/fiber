#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]

use std::sync::{Arc, Mutex};

use serde_json::json;

use crate::support::{Deadline, HubProc, Setup, connect_hub, write_json};

#[test]
fn a_hub_does_not_recreate_its_removed_home() {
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
        fakes::group_alive(group),
        "the hub is live before root removal"
    );

    // Remove the home while the non-holder hub and client are still alive.
    // Once the client is dropped, the hub's idle-exit diagnostic attempts a
    // log write; it must not recreate the removed home.
    std::fs::remove_dir_all(&root).unwrap();
    assert!(!root.exists(), "the root is removed while the hub is live");
    drop(client);
    let deadline = setup.deadline;
    let hub = hub.lock().unwrap().take().expect("the hub started");
    let group = hub.group;
    let mut child = fakes::within("the idle hub to exit", deadline, move || {
        let mut hub = hub;
        hub.child.wait().unwrap();
        hub
    });
    assert!(child.child.try_wait().unwrap().is_some(), "idle hub exited");
    drop(child);
    assert!(fakes::group_empties(group, deadline.start_wait()));
    assert!(
        !root.exists(),
        "idle exit must leave the removed root absent"
    );
    assert!(
        !root.join("h/logs/hub.log").exists(),
        "the hub's idle-exit diagnostic must not recreate its home"
    );
}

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
        child,
        watchdog: fakes::Watchdog::group(group),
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
                .try_wait()
                .unwrap()
                .is_none(),
            "the hub is live before the test unwinds"
        );
        drop(client);
        panic!("exercise setup teardown during unwinding");
    }));
    assert!(result.is_err(), "the test body panics deliberately");
    assert!(fakes::group_empties(
        group.expect("the hub started"),
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
    ));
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
    std::fs::write(stale.join(".fiber-owner-pid"), owner_pid.to_string()).unwrap();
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
            .try_wait()
            .unwrap()
            .is_none(),
        "the hub is live before normal setup teardown"
    );
    let deadline = setup.deadline;
    drop(client);

    // Setup::drop owns the live hub now: it must kill and reap it before the
    // root TempDir is dropped.
    drop(setup);
    assert!(fakes::group_empties(group, deadline.start_wait()));
    assert!(!root.exists(), "a normally stopped hub leaves no root");
    assert!(
        !root.join("h/logs/hub.log").exists(),
        "a normally stopped hub does not recreate its removed home"
    );
}
