#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]

use std::os::unix::fs::symlink;
use std::sync::{Arc, Mutex};

use serde_json::json;

use crate::support::{
    Deadline, HubConnect, HubProc, Setup, connect_hub, connect_hub_started, connect_hub_within,
    write_json,
};

#[test]
fn a_hub_does_not_recreate_its_removed_home() {
    // The hub's shutdown diagnostic runs when the last client disconnects.
    // diag::append opens the log per write; after a failed open it recreates
    // the logs directory, so an idle-exit write can resurrect this home.
    let outside = fakes::TempDir::new("fiber-hub-outside");
    let setup = Setup::new();
    let root = setup.root.path().to_path_buf();
    let home = setup.home();
    std::fs::remove_dir_all(&home).unwrap();
    let external_home = outside.path().join("home");
    std::fs::create_dir_all(&external_home).unwrap();
    symlink(&external_home, &home).unwrap();
    write_json(
        &home.join("config.json"),
        &json!({"hub": {"idle_exit_ms": 200}}),
    );

    let mut serve = setup.fiber(&["hub", "serve"]);
    serve.current_dir(outside.path());
    let hub = Arc::new(Mutex::new(None::<HubProc>));
    let (client, _) = connect_hub_started(
        &setup,
        &hub,
        HubConnect {
            serve,
            wait: setup.deadline.left(),
            bound: setup.deadline,
            name: "hub",
            stretched: true,
            start: HubProc::spawn_command,
            report: |_: &Setup, _: &Mutex<Option<HubProc>>| "the custom hub".to_owned(),
            marker: std::marker::PhantomData,
        },
    );
    let group = hub.lock().unwrap().as_ref().expect("the hub started").group;
    // The custom-start helper does not register the hub. Connecting through
    // the normal helper records the already-running process for Setup::drop.
    let tracked_client = connect_hub_within(&setup, &hub, setup.deadline.left()).0;
    drop(tracked_client);
    assert!(
        fakes::group_alive(group),
        "the hub is live before setup drops"
    );
    let deadline = setup.deadline;

    drop(setup);
    assert!(!root.exists(), "setup removes its non-held temp root");
    drop(client);
    match hub.lock().unwrap().take() {
        Some(hub) => assert_eq!(hub.wait().code(), Some(0)),
        None => assert!(fakes::group_empties(group, deadline.start_wait())),
    }
    assert!(
        !root.exists(),
        "the hub must not recreate its removed home after it exits"
    );
    assert!(
        !root.join("h/logs/hub.log").exists(),
        "the hub's post-removal diagnostic write must not recreate its home"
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
    let deadline = setup.deadline;
    drop(client);

    let hub = hub.lock().unwrap().take().expect("the hub started");
    assert_eq!(hub.wait().code(), Some(0));
    drop(setup);
    assert!(fakes::group_empties(group, deadline.start_wait()));
    assert!(!root.exists(), "a normally stopped hub leaves no root");
    assert!(
        !root.join("h/logs/hub.log").exists(),
        "a normally stopped hub does not recreate its removed home"
    );
}
