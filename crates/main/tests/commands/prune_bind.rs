//! `sessions prune` against a hub that cannot bind, on a moved clock.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::prune::{prune, session, setup, text, until_absent};
use support::moved_clock::MovedClock;
use support::*;

/// Restores the run directory's writable mode if the test exits early.
struct RunDirPermissions(PathBuf);

impl Drop for RunDirPermissions {
    fn drop(&mut self) {
        fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700)).unwrap_or(());
    }
}

#[test]
fn a_prune_that_cannot_bind_fails_then_meets_a_ready_one() {
    // Spawn-sabotage repro for #2121: with the same `run/` mode and prune
    // inputs, a cold-start cannot bind `run/hub`, while a held hub already
    // bound there lets the prune pass. `doors::hub::connect` retries the
    // absent socket only until its 5 s bind deadline, so the cold run fails
    // deterministically; the `did not bind` error is the signal that the
    // product reached that bounded failure. The test moves the program's
    // clock past the deadline once the connect is waiting.
    let setup = setup();
    let dir = session(&setup, ROOT, None, 0);
    let run = setup.home().join("run");
    fs::create_dir(&run).unwrap();
    let _restore_run_permissions = RunDirPermissions(run.clone());
    fs::set_permissions(&run, fs::Permissions::from_mode(0o500)).unwrap();

    let clock = MovedClock::new(setup.root.path());
    let mut cold = setup.fiber_debug_build(&["sessions", "prune", "--yes", "--older-than", "30d"]);
    let (key, value) = clock.env();
    cold.env(key, value).current_dir(setup.workspace());
    let connecting = clock.mark("hub.connect");
    let deadline = setup.deadline;
    let output = std::thread::scope(|scope| {
        let cold = scope.spawn(move || run_to_exit(deadline, "fiber sessions prune", cold));
        let parked = clock.wait_parked(connecting, deadline);
        clock.advance(&[&parked], Duration::from_secs(5));
        cold.join().unwrap()
    });
    let stderr = text(&output.stderr);
    assert_ne!(output.status.code(), Some(0), "{stderr}");
    assert!(
        stderr.contains("did not bind"),
        "the cold-start hub could not bind run/hub: {stderr}"
    );
    assert!(dir.join("events.jsonl").is_file(), "nothing is deleted");

    // Let the test start and hold a real hub, then restore the same
    // unwritable run-directory condition before the identical prune.
    fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
    let hub = Arc::new(Mutex::new(None));
    let (client, _) = connect_hub(&setup, &hub);
    fs::set_permissions(&run, fs::Permissions::from_mode(0o500)).unwrap();
    let output = prune(&setup, &["--yes", "--older-than", "30d"]);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(!dir.exists(), "the session is gone: {stderr}");

    // The hub needs write permission to unlink its socket on idle exit.
    fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
    drop(client);
    until_absent(setup.deadline, &setup.hub_socket(), "the hub to idle out");
}
