//! Tests for the hub's start (`docs/state.md`, "What each part holds"): the
//! lock first, then the log, then configuration and the bind, each
//! failure after the lock written to `hub.log` once; and for the hub's
//! signal arm: a raised signal reaches the flag the idle wait reads, then
//! wakes it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use std::fs;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use contract::ErrorCode;
use serde_json::Value;

use super::*;
use crate::fake::{FakeStarter, failure};
use fakes::Deadline;

const WITHIN: Duration = Duration::from_secs(10);

/// A waker that reports each wake on a channel.
struct Sent(Mutex<mpsc::Sender<()>>);

impl Wake for Sent {
    fn wake(&self) {
        let sender = self.0.lock().unwrap();
        sender.send(()).unwrap_or(());
    }
}

/// A `Started` whose exit is already settled, for the default `wait_exited`.
struct Settled(Option<Failure>);

impl Started for Settled {
    fn exited(&self) -> Option<Failure> {
        self.0.clone()
    }
}

#[test]
fn wait_exited_defaults_to_exited() {
    let failure = failure(ErrorCode::IoFailed, "gone");
    assert_eq!(Settled(Some(failure.clone())).wait_exited(), Some(failure));
    assert_eq!(Settled(None).wait_exited(), None);
}

#[test]
fn arm_records_a_signal_raised_at_the_process_and_wakes() {
    let got = Arc::new(AtomicI32::new(0));
    let (woke_tx, woke_rx) = mpsc::channel();
    arm(&got, Arc::new(Sent(Mutex::new(woke_tx))));
    signal_hook::low_level::raise(signal_hook::consts::SIGTERM).unwrap();
    // The handler thread records the signal, then wakes the idle wait.
    Deadline::after(WITHIN)
        .recv(&woke_rx)
        .expect("the arm wakes the idle wait before its deadline");
    assert_eq!(got.load(Ordering::SeqCst), signal_hook::consts::SIGTERM);
}

struct Temp {
    dir: PathBuf,
    #[expect(dead_code, reason = "Drop removes the directory")]
    held: fakes::TempDir,
}

impl Temp {
    fn new() -> Self {
        let (held, dir) = crate::testkit::home("hs");
        support::private_fs::normalize_private_dir(&dir).unwrap();
        Self { dir, held }
    }
}

/// The parsed lines of `home`'s `logs/hub.log`.
fn log_lines(home: &Path) -> Vec<Value> {
    fs::read_to_string(home.join("logs").join("hub.log"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// Runs [`serve`] in `home` on a thread, so a start that never returns
/// fails the test under [`WITHIN`] rather than hanging it.
#[track_caller]
fn serve_in(
    home: &Path,
    mode: Mode,
    configure: impl FnOnce() -> Result<Duration, Failure> + Send + 'static,
) -> Result<i32, StartError> {
    serve_in_env(
        home,
        mode,
        configure,
        crate::Environments::ready(crate::Environment {
            vars: Vec::new(),
            source: contract::events::VariablesSource::Inherited,
        }),
    )
}

/// [`serve_in`] with the hub's shared environment.
#[track_caller]
fn serve_in_env(
    home: &Path,
    mode: Mode,
    configure: impl FnOnce() -> Result<Duration, Failure> + Send + 'static,
    environments: Arc<crate::Environments>,
) -> Result<i32, StartError> {
    let home = home.to_path_buf();
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let starter = Arc::new(FakeStarter::hang(&home));
        let result = serve(
            &home,
            |home| support::private_fs::normalize_startup_tree(home, []),
            mode,
            move || {
                configure().map(|idle_exit| crate::Settings {
                    idle_exit,
                    keep_exited: 10,
                    level: log::diag::Level::Info,
                    port: None,
                })
            },
            "0.0.0",
            None,
            starter,
            fakes::clock::FakeClock::new(),
            environments,
            Arc::new(crate::fake::FakeMachine::default()),
            None,
        );
        done_tx.send(result).unwrap_or(());
    });
    Deadline::after(WITHIN)
        .recv(&done_rx)
        .expect("a hub that cannot start returns before its deadline")
}

/// Runs [`serve`] with `settings` in `home` on a thread, so a start
/// that never returns fails the test under [`WITHIN`] rather than hanging
/// it.
#[track_caller]
fn serve_in_with(home: &Path, mode: Mode, settings: crate::Settings) -> Result<i32, StartError> {
    let home = home.to_path_buf();
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let starter = Arc::new(FakeStarter::hang(&home));
        let result = serve(
            &home,
            |home| support::private_fs::normalize_startup_tree(home, []),
            mode,
            move || Ok(settings),
            "0.0.0",
            None,
            starter,
            fakes::clock::FakeClock::new(),
            crate::Environments::ready(crate::Environment {
                vars: Vec::new(),
                source: contract::events::VariablesSource::Inherited,
            }),
            Arc::new(crate::fake::FakeMachine::default()),
            None,
        );
        done_tx.send(result).unwrap_or(());
    });
    Deadline::after(WITHIN)
        .recv(&done_rx)
        .expect("a hub that cannot start returns before its deadline")
}

/// [`crate::PortSettings`] for `port`, accepting no web page origin.
fn port_settings(port: u16) -> crate::PortSettings {
    crate::PortSettings {
        number: port,
        allowed_origins: Vec::new(),
    }
}

#[test]
fn an_installed_hub_with_a_taken_port_is_io_failed_and_logged() {
    let temp = Temp::new();
    let held = listen::bind_port(0).unwrap();
    let port = held.local_addr().unwrap().port();
    let Err(error) = serve_in_with(
        &temp.dir,
        Mode::Installed,
        crate::Settings {
            idle_exit: Duration::from_secs(1),
            keep_exited: 10,
            level: log::diag::Level::Info,
            port: Some(port_settings(port)),
        },
    ) else {
        panic!("an installed hub with a taken port cannot start");
    };
    assert_eq!(error.code(), ErrorCode::IoFailed);
    assert!(
        matches!(&error, StartError::Port { port: taken, .. } if *taken == port),
        "{error:?}"
    );
    assert!(
        error.to_string().contains(&format!("127.0.0.1:{port}")),
        "{error}"
    );
    let lines = log_lines(&temp.dir);
    let last = lines.last().expect("the error line");
    assert_eq!(last["level"], "error");
    assert_eq!(last["code"], "io_failed");
    assert!(
        last["message"]
            .as_str()
            .unwrap()
            .contains(&format!("127.0.0.1:{port}")),
        "{last}"
    );
    assert!(!temp.dir.join("run").join("hub").exists());
    drop(held);
}

#[test]
fn an_on_demand_hub_never_binds_the_port() {
    let temp = Temp::new();
    let held = listen::bind_port(0).unwrap();
    let port = held.local_addr().unwrap().port();
    let result = serve_in_with(
        &temp.dir,
        Mode::OnDemand,
        crate::Settings {
            idle_exit: Duration::ZERO,
            keep_exited: 10,
            level: log::diag::Level::Info,
            port: Some(port_settings(port)),
        },
    );
    assert_eq!(result.unwrap(), 0);
    drop(held);
}

#[test]
fn hub_start_raises_nofile_limit() {
    let temp = Temp::new();
    let before_limits = rustix::process::getrlimit(rustix::process::Resource::Nofile);
    let before = before_limits.current;
    #[cfg(target_os = "macos")]
    let cap = crate::nofile::macos_cap();
    #[cfg(not(target_os = "macos"))]
    let cap = None;
    let expected = crate::nofile::pick_new_soft(before_limits.maximum, cap, before).map(Some);
    // Zero is already expired on the manual clock, so this test needs no clock driver.
    let result = serve_in_with(
        &temp.dir,
        Mode::OnDemand,
        crate::Settings {
            idle_exit: Duration::ZERO,
            keep_exited: 10,
            level: log::diag::Level::Info,
            port: None,
        },
    );
    assert_eq!(result.unwrap(), 0);
    let after = rustix::process::getrlimit(rustix::process::Resource::Nofile).current;
    assert!(
        match (before, after) {
            (None, Some(_)) => false,
            (None, None) => true,
            (Some(_), None) => true,
            (Some(before), Some(after)) => after >= before,
        },
        "the hub lowered its open-file soft limit: before={before:?}, after={after:?}"
    );
    assert_eq!(
        after,
        expected.unwrap_or(before),
        "the hub did not set its expected open-file soft limit"
    );
}

#[test]
fn raise_restores_a_lowered_nofile_limit_when_soft_equals_hard() {
    let temp = Temp::new();
    let diag = crate::diag::open(&temp.dir, fakes::clock::FakeClock::new());
    let before = rustix::process::getrlimit(rustix::process::Resource::Nofile);
    let (Some(hard), Some(soft)) = (before.maximum, before.current) else {
        return;
    };
    let Some(lowered) = hard.checked_sub(1) else {
        return;
    };
    if soft != hard {
        return;
    }

    #[cfg(target_os = "macos")]
    let cap = crate::nofile::macos_cap();
    #[cfg(not(target_os = "macos"))]
    let cap = None;
    if crate::nofile::pick_new_soft(Some(hard), cap, Some(lowered)) != Some(hard) {
        return;
    }

    rustix::process::setrlimit(
        rustix::process::Resource::Nofile,
        rustix::process::Rlimit {
            current: Some(lowered),
            maximum: before.maximum,
        },
    )
    .expect("lowering the soft open-file limit does not need privilege");
    let lowered_limits = rustix::process::getrlimit(rustix::process::Resource::Nofile);
    assert_eq!(lowered_limits.current, Some(lowered));
    assert_eq!(lowered_limits.maximum, Some(hard));

    crate::nofile::raise(&diag);

    let after = rustix::process::getrlimit(rustix::process::Resource::Nofile);
    assert_eq!(after.current, Some(hard));
    assert_eq!(after.maximum, Some(hard));
}

/// A home whose `run/hub` is one byte past the platform's socket limit.
fn too_long(temp: &Temp) -> PathBuf {
    let pad = listen::SOCKET_PATH_MAX - temp.dir.to_string_lossy().len() - 1 - 8 + 1;
    let home = temp.dir.join("p".repeat(pad));
    support::private_fs::create_private_dir(&home).unwrap();

    home
}

#[test]
fn a_too_long_home_is_usage_written_to_the_hub_log() {
    let temp = Temp::new();
    let home = too_long(&temp);
    let Err(error) = serve_in(&home, Mode::OnDemand, || Ok(Duration::from_secs(1))) else {
        panic!("a too-long home cannot start");
    };
    assert_eq!(error.code(), ErrorCode::Usage);
    assert_eq!(
        error.to_string(),
        format!(
            "FIBER_HOME is too long for the hub's socket path, which must fit in {} bytes.",
            listen::SOCKET_PATH_MAX
        )
    );
    let lines = log_lines(&home);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["level"], "error");
    assert_eq!(lines[0]["process"], "hub");
    assert_eq!(lines[0]["code"], "usage");
    assert_eq!(lines[0]["message"], error.to_string());
    assert!(!home.join("run").join("hub").exists());
}

#[test]
fn a_configure_failure_is_written_with_its_code_while_the_lock_is_held() {
    let temp = Temp::new();
    let home = temp.dir.clone();
    let called = Arc::new(AtomicBool::new(false));
    let saw = Arc::clone(&called);
    let result = serve_in(&temp.dir, Mode::OnDemand, move || {
        // Configuration is read after the lock and the log's directory.
        assert!(home.join("logs").is_dir(), "logs/ exists before configure");
        assert!(
            listen::lock(&home).unwrap().is_none(),
            "the run/ lock is held while configure runs"
        );
        saw.store(true, Ordering::SeqCst);
        Err(failure(
            ErrorCode::ConfigInvalid,
            "config.json is not valid JSON.",
        ))
    });
    assert!(called.load(Ordering::SeqCst), "configure ran");
    let Err(error) = result else {
        panic!("a configure failure cannot start");
    };
    assert_eq!(error.code(), ErrorCode::ConfigInvalid);
    assert_eq!(error.to_string(), "config.json is not valid JSON.");
    let lines = log_lines(&temp.dir);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["level"], "error");
    assert_eq!(lines[0]["code"], "config_invalid");
    assert_eq!(lines[0]["message"], "config.json is not valid JSON.");
    assert!(!temp.dir.join("run").join("hub").exists());
    // The failing start released the lock on its way out.
    assert!(listen::lock(&temp.dir).unwrap().is_some());
}

#[test]
fn a_hub_that_loses_the_lock_writes_nothing_and_reads_no_configuration() {
    let temp = Temp::new();
    let other = listen::lock(&temp.dir)
        .unwrap()
        .expect("the other hub's lock");
    let called = Arc::new(AtomicBool::new(false));
    let saw = Arc::clone(&called);
    let result = serve_in(&temp.dir, Mode::OnDemand, move || {
        saw.store(true, Ordering::SeqCst);
        Ok(Duration::from_secs(1))
    });
    assert_eq!(result.unwrap(), 0);
    assert!(!called.load(Ordering::SeqCst), "configure never ran");
    assert!(!temp.dir.join("logs").exists(), "no logs/ was created");
    drop(other);
}

#[test]
fn a_run_that_cannot_be_locked_is_io_failed_and_not_logged() {
    let temp = Temp::new();
    fs::write(temp.dir.join("run"), b"not a directory").unwrap();
    let Err(error) = serve_in(&temp.dir, Mode::OnDemand, || Ok(Duration::from_secs(1))) else {
        panic!("a file at run/ cannot start");
    };
    assert_eq!(error.code(), ErrorCode::IoFailed);
    assert!(error.to_string().contains("run"), "{error}");
    assert!(!temp.dir.join("logs").exists(), "no logs/ was created");
}

#[test]
fn a_live_hub_on_the_socket_means_exit_0_with_no_error_line() {
    let temp = Temp::new();
    support::private_fs::create_private_dir(&temp.dir.join("run")).unwrap();
    let socket = temp.dir.join("run").join("hub");
    let live = UnixListener::bind(&socket).unwrap();
    let result = serve_in(&temp.dir, Mode::OnDemand, || Ok(Duration::from_secs(1)));
    assert_eq!(result.unwrap(), 0);
    assert!(log_lines(&temp.dir).is_empty());
    assert!(
        UnixStream::connect(&socket).is_ok(),
        "the live socket stays"
    );
    drop(live);
}

#[test]
fn an_installed_hub_with_another_process_on_the_socket_is_io_failed_and_logged() {
    let temp = Temp::new();
    support::private_fs::create_private_dir(&temp.dir.join("run")).unwrap();
    let socket = temp.dir.join("run").join("hub");
    let live = UnixListener::bind(&socket).unwrap();
    let Err(error) = serve_in(&temp.dir, Mode::Installed, || Ok(Duration::from_secs(1))) else {
        panic!("an installed hub that cannot bind does not exit cleanly");
    };
    assert_eq!(error.code(), ErrorCode::IoFailed);
    assert!(
        matches!(&error, StartError::Io { path, .. } if *path == socket),
        "{error:?}"
    );
    assert!(
        error.to_string().contains("without holding the run/ lock"),
        "{error}"
    );
    let lines = log_lines(&temp.dir);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["level"], "error");
    assert_eq!(lines[0]["code"], "io_failed");
    assert_eq!(lines[0]["message"], error.to_string());
    assert!(
        UnixStream::connect(&socket).is_ok(),
        "the other process's socket stays"
    );
    drop(live);
}

#[test]
fn serve_captures_first_then_reports_the_fallback() {
    let temp = Temp::new();
    let clock = fakes::clock::FakeClock::new();
    let origin = clock.origin();
    let idle = Duration::from_secs(1);
    // No `SHELL`: the first capture falls back to the inherited
    // environment.
    let inherited = vec![
        ("HOME".into(), temp.dir.as_os_str().to_owned()),
        ("USER".into(), std::ffi::OsString::from("fiber-test")),
    ];
    let environments = crate::Environments::new(inherited, &temp.dir);
    let home = temp.dir.clone();
    let clock_serve = Arc::clone(&clock);
    let (done_tx, done_rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let starter = Arc::new(FakeStarter::hang(&home));
        let result = serve(
            &home,
            |home| support::private_fs::normalize_startup_tree(home, []),
            Mode::OnDemand,
            || {
                Ok(crate::Settings {
                    idle_exit: idle,
                    keep_exited: 10,
                    level: log::diag::Level::Info,
                    port: None,
                })
            },
            "0.0.0",
            None,
            starter,
            clock_serve,
            environments,
            Arc::new(crate::fake::FakeMachine::default()),
            None,
        );
        done_tx.send(result).unwrap_or(());
    });
    // The idle wait parks past the capture: only after the first capture
    // publishes does the test end the hub.
    crate::testkit::await_true("the first capture publishes", {
        let home = temp.dir.clone();
        move || {
            fs::read_to_string(home.join("logs").join("hub.log"))
                .unwrap_or_default()
                .contains("environment_built")
        }
    });
    let serve_id = handle.thread().id();
    assert!(
        clock.await_parked(origin + idle, fakes::Deadline::after(WITHIN)),
        "the hub idles past the capture"
    );
    clock.advance_when_parked(
        Some(origin + idle),
        Some(serve_id),
        idle,
        &Deadline::after(WITHIN),
    );
    let code = Deadline::after(WITHIN)
        .recv(&done_rx)
        .expect("the hub exits for idleness")
        .expect("serve returns");
    assert_eq!(code, 0);
    let lines = log_lines(&temp.dir);
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(lines[0]["code"], "hub_started");
    assert_eq!(lines[1]["level"], "warn");
    assert_eq!(lines[1]["code"], "environment_built");
    assert_eq!(
        lines[1]["message"],
        "The login-shell capture failed because SHELL is not set, so sessions start with the hub's inherited environment."
    );
    assert_eq!(lines[2]["code"], "hub_stopped");
}

#[test]
fn serve_tightens_existing_dirs_and_logs_each_change() {
    use std::os::unix::fs::PermissionsExt;

    let temp = Temp::new();
    let run = temp.dir.join("run");
    let logs = temp.dir.join("logs");
    let crashes = temp.dir.join("crashes");
    let devices = temp.dir.join("hub/devices");
    for directory in [&run, &logs, &crashes, &devices] {
        fs::create_dir_all(directory).unwrap();
    }
    for directory in [&temp.dir, &run, &logs, &crashes, &devices] {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let error = serve_in(&temp.dir, Mode::OnDemand, || {
        Err(failure(ErrorCode::InvalidArguments, "stop after startup"))
    })
    .unwrap_err();

    assert_eq!(error.code(), ErrorCode::InvalidArguments);
    for directory in [&temp.dir, &run, &logs, &crashes, &devices] {
        assert_eq!(
            fs::metadata(directory).unwrap().permissions().mode() & 0o777,
            0o700,
            "{} stays private",
            directory.display()
        );
    }
    let tightened: Vec<_> = log_lines(&temp.dir)
        .into_iter()
        .filter(|line| line["code"] == "permissions_tightened")
        .collect();
    assert_eq!(tightened.len(), 5, "one line per changed directory");
    for directory in [&temp.dir, &run, &logs, &crashes, &devices] {
        assert_eq!(
            tightened
                .iter()
                .filter(|line| {
                    line["message"]
                        == format!("Permissions were tightened for {}.", directory.display())
                })
                .count(),
            1,
            "one line names {}",
            directory.display()
        );
    }
}

#[test]
fn serve_refuses_a_home_owned_by_another_user() {
    use std::os::unix::fs::MetadataExt;

    let home = PathBuf::from("/");
    if fs::metadata(&home).unwrap().uid() == rustix::process::geteuid().as_raw() {
        return;
    }

    let error = serve_in(&home, Mode::OnDemand, || {
        panic!("ownership is checked before the hub starts")
    })
    .unwrap_err();

    assert_eq!(error.code(), ErrorCode::IoFailed);
    assert!(error.to_string().contains("/"), "{error}");
}
