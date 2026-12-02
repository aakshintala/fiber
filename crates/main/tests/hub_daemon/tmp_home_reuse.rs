#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]

use std::sync::{Arc, Mutex};

use serde_json::json;

use crate::support::{HubProc, Setup, connect_hub, write_json};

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
    assert!(
        hub.lock()
            .unwrap()
            .as_mut()
            .expect("the hub started")
            .child
            .try_wait()
            .unwrap()
            .is_none(),
        "the hub is live while the setup drops"
    );

    drop(setup);
    drop(client);
    assert!(
        !root.exists(),
        "setup stops its hub before dropping the root"
    );
    assert!(
        !root.join("h/logs/hub.log").exists(),
        "the stopped hub must not recreate its removed home"
    );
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
    drop(client);

    let hub = hub.lock().unwrap().take().expect("the hub started");
    assert_eq!(hub.wait().code(), Some(0));
    drop(setup);
    assert!(!root.exists(), "a normally stopped hub leaves no root");
}
