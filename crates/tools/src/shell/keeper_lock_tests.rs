//! Recovery never runs against a live confined writer after keeper death
//! (`docs/tools.md`, "The keeper"): the confined command inherits the
//! active shared hold, so a recovery probe sees `WouldBlock` while the
//! writer lives, and restores only after its last process exits.

#[cfg(target_os = "linux")]
use std::fs::{File, OpenOptions};
#[cfg(target_os = "linux")]
use std::io::Write as _;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd as _;
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt as _;
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::{Child, ChildStdin, Command, Stdio};
#[cfg(target_os = "linux")]
use std::sync::mpsc;
#[cfg(target_os = "linux")]
use std::thread;
#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use fakes::children::Ready;

#[cfg(target_os = "linux")]
use super::super::output::OUTPUT_CAP;
#[cfg(target_os = "linux")]
use super::super::sandbox::protected::{Begin, ProtectedPaths, baseline};

#[allow(
    clippy::duplicate_mod,
    reason = "each unit-test file includes the shared support itself"
)]
#[cfg(target_os = "linux")]
#[path = "../../tests/support/sandbox_home.rs"]
mod sandbox_home;

/// One signal's bound: every wait names the signal or operation it awaits.
#[cfg(target_os = "linux")]
const WAIT: Duration = Duration::from_secs(10);
/// The outer bound for nested waits: twice the longest inner wait plus margin.
#[cfg(target_os = "linux")]
const DEADLINE: Duration = Duration::from_secs(30);

/// The keeper-death fixture entry: spawns the confined writer through the
/// production `keeper_spawn` seam and parks until killed. Started only by
/// the keeper-death tests below, never by a filter run.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "started only by the keeper-death fixture"]
#[allow(
    clippy::print_stderr,
    reason = "the fixture reports a spawn failure where no test reads it"
)]
fn keeper_fixture() {
    let get =
        |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("the fixture needs {name}"));
    let baseline = PathBuf::from(get("FIBER_KEEPER_LOCK_BASELINE"));
    let fiber_home = PathBuf::from(get("FIBER_KEEPER_LOCK_FIBER_HOME"));
    let workspace = PathBuf::from(get("FIBER_KEEPER_LOCK_WORKSPACE"));
    let spec = contract::keeper::Spawn {
        id: "keeper-lock-fixture".to_owned(),
        program: PathBuf::from("/bin/sh"),
        args: vec![
            "-c".to_owned(),
            if get("FIBER_KEEPER_LOCK_MODE") == "grandchild" {
                grandchild_script(
                    &get("FIBER_KEEPER_LOCK_TOKEN"),
                    Path::new(&get("FIBER_KEEPER_LOCK_READY")),
                    Path::new(&get("FIBER_KEEPER_LOCK_RELEASE")),
                    Path::new(&get("FIBER_KEEPER_LOCK_TARGET")),
                )
            } else {
                writer_script(
                    &get("FIBER_KEEPER_LOCK_TOKEN"),
                    Path::new(&get("FIBER_KEEPER_LOCK_READY")),
                    Path::new(&get("FIBER_KEEPER_LOCK_RELEASE")),
                    Path::new(&get("FIBER_KEEPER_LOCK_TARGET")),
                )
            },
        ],
        cwd: workspace.clone(),
        env: Vec::new(),
        stdin: contract::keeper::HostStdin::Null,
        timeout_ms: None,
        output_cap: OUTPUT_CAP,
        sandbox: Some(contract::keeper::Sandbox {
            enabled: true,
            allow_write: Vec::new(),
            deny_read: Vec::new(),
            fiber_home,
            workspace,
            baseline: Some(baseline),
        }),
    };
    let (mut child, _listing, _streams) = match crate::keeper_spawn(&spec) {
        Ok(spawned) => spawned,
        Err(error) => {
            eprintln!("the keeper fixture could not spawn its writer: {error}");
            std::process::exit(1);
        }
    };
    // Reap the direct child, so it never lingers as a zombie: in the
    // grandchild case the leader exits at once while the separately
    // executed descendant lives on in its own group. The streams stay open
    // here, so a later acknowledgement is never lost to a closed pipe.
    let _reaped = child.wait();
    // Park until the parent kills this process: the writer outlives it in
    // its own process group.
    let mut stdin = std::io::stdin();
    let mut parked = [0u8; 1];
    use std::io::Read as _;
    let _parked = stdin.read(&mut parked);
}

/// Writes the shell's process group id, which a confined command's `$$` is
/// not (`docs/sandbox.md`, "Protected paths"), using only shell builtins.
#[cfg(target_os = "linux")]
const REPORT_GROUP: &str = "read -r _ _ _ _ group _ < /proc/$$/stat; echo \"$group\"";

/// The confined writer: damages the protected file, opens the release
/// FIFO, acknowledges past the damage once parked on that open read, then
/// blocks reading it. The acknowledgement proves the release read is
/// open, so a release line written any time after it is never lost to a
/// closed pipe (`docs/testing.md`, "Waits and timeouts").
#[cfg(target_os = "linux")]
fn writer_script(token: &str, ready: &Path, release: &Path, target: &Path) -> String {
    format!(
        "# {token}\n{REPORT_GROUP} > {}\nprintf 'damaged' > {}\nexec 3< {}\necho $$ >> {}\nread -r line <&3",
        fakes::shell_quote(ready),
        fakes::shell_quote(target),
        fakes::shell_quote(release),
        fakes::shell_quote(ready),
    )
}

/// The grandchild variant: the command leader damages nothing itself; it
/// reports its group, starts a separately executed descendant that damages,
/// opens the release FIFO, acknowledges past its own open, then holds the
/// release read, then exits. Opens the release FIFO before the
/// acknowledgement; see `writer_script`.
#[cfg(target_os = "linux")]
fn grandchild_script(token: &str, ready: &Path, release: &Path, target: &Path) -> String {
    format!(
        "# {token}\n{REPORT_GROUP} > {}\nsh -c 'printf \"damaged\" > \"{}\"; exec 3< \"{}\"; echo $$ >> \"{}\"; exec cat <&3 > /dev/null' &\nexit 0",
        fakes::shell_quote(ready),
        fakes::shell_quote(target),
        fakes::shell_quote(release),
        fakes::shell_quote(ready),
    )
}

/// Both scripts open the release FIFO before writing the post-damage
/// acknowledgement: the acknowledgement proves the release read is open,
/// so a release line written any time after it is never lost to a closed
/// pipe (`docs/testing.md`, "Waits and timeouts"). The window is too
/// narrow to reproduce under load, so this order pin is the reproduction:
/// swapping the two lines in either script fails this test.
#[cfg(target_os = "linux")]
#[test]
fn acknowledgement_follows_the_release_open() {
    let dir = Path::new("/probe");
    let ready = dir.join("ready.fifo");
    let release = dir.join("release.fifo");
    let target = dir.join("target");
    for script in [
        writer_script("token", &ready, &release, &target),
        grandchild_script("token", &ready, &release, &target),
    ] {
        let open = script
            .find("exec 3< ")
            .expect("the script opens the release FIFO");
        let ack = script
            .find(">> ")
            .expect("the script acknowledges past the damage");
        assert!(
            open < ack,
            "the acknowledgement proves the release read is open, got:\n{script}"
        );
    }
}

/// The forced keeper-death interleaving: a session guard, a keeper fixture
/// process holding a live confined writer, and the release FIFO that keeps
/// that writer alive independently of every pipe. One value owns every
/// process and pipe, so success, failure or panic releases or kills them.
#[cfg(target_os = "linux")]
struct KeeperDeath {
    work: fakes::TempDir,
    // Held so the sandbox home's root is swept only at test end.
    _settings_home: sandbox_home::SandboxHome,
    state_home: PathBuf,
    handle: std::sync::Arc<ProtectedPaths>,
    session: Option<Begin>,
    target: PathBuf,
    baseline: PathBuf,
    active: PathBuf,
    ready: Ready,
    release: Option<File>,
    keeper: Option<Child>,
    keeper_stdin: Option<ChildStdin>,
    keeper_id: u32,
    writer: Option<u32>,
    matching: Option<fakes::Watchdog>,
    group_watch: Option<fakes::Watchdog>,
}

#[cfg(target_os = "linux")]
impl KeeperDeath {
    /// Records the baseline, starts the keeper fixture for `mode`, and
    /// waits for the writer's acknowledgement past its damage.
    fn start(mode: &str) -> Self {
        let work = fakes::TempDir::new("fiber-keeper-lock-death");
        let fiber = work.path().join(".fiber");
        std::fs::create_dir_all(&fiber).expect("fiber dir created");
        std::fs::write(fiber.join("keep.txt"), b"original").expect("file written");
        let state_home = work.path().join("state-home");
        let (handle, startup) = ProtectedPaths::open(
            &state_home,
            work.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("open recovers");
        assert!(
            startup.is_none(),
            "a fresh project recovers nothing, got {startup:?}"
        );
        let session = Some(
            handle
                .begin_tracked(
                    work.path(),
                    "git",
                    crate::BASELINE_IDENTITY_BOUND,
                    &support::clock::System,
                )
                .expect("begin snapshots"),
        );
        let settings_home = sandbox_home::SandboxHome::protected();
        let target = fiber.join("keep.txt");
        let dir = baseline::state_paths(
            &state_home,
            work.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("state paths");
        // The ready FIFO is read before the writer starts, so its
        // acknowledgement is never lost; the release FIFO is opened
        // read-write, so the open returns at once and the writer's own
        // open for reading succeeds, blocking only for the release bytes.
        let ready = Ready::new(work.path());
        let release_path = work.path().join("release.fifo");
        fakes::fifo(&release_path);
        let release = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&release_path)
            .expect("the release FIFO opens");
        let token = format!("fiber-keeper-lock-{}-{}", mode, std::process::id());
        let matching = fakes::Watchdog::matching(&token);
        let executable = std::env::current_exe().expect("the test executable");
        let mut keeper = Command::new(executable);
        keeper
            .arg("--ignored")
            .arg("--exact")
            .arg("shell::command::keeper_lock_tests::keeper_fixture")
            .arg("--nocapture")
            .env("FIBER_KEEPER_LOCK_BASELINE", &dir.baseline)
            .env("FIBER_KEEPER_LOCK_FIBER_HOME", settings_home.fiber_home())
            .env("FIBER_KEEPER_LOCK_WORKSPACE", work.path())
            .env("FIBER_KEEPER_LOCK_READY", ready.path())
            .env("FIBER_KEEPER_LOCK_RELEASE", &release_path)
            .env("FIBER_KEEPER_LOCK_TARGET", &target)
            .env("FIBER_KEEPER_LOCK_MODE", mode)
            .env("FIBER_KEEPER_LOCK_TOKEN", &token)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .process_group(0);
        let mut keeper = keeper.spawn().expect("the keeper fixture starts");
        let keeper_id = keeper.id();
        let keeper_stdin = keeper.stdin.take();
        let mut death = Self {
            work,
            _settings_home: settings_home,
            state_home,
            handle,
            session,
            target,
            baseline: dir.baseline,
            active: dir.active_lock,
            ready,
            release: Some(release),
            keeper: Some(keeper),
            keeper_stdin,
            keeper_id,
            writer: None,
            matching: Some(matching),
            group_watch: None,
        };
        let group = death.ready.wait(fakes::Deadline::after(WAIT))[0];
        let group_watch = fakes::Watchdog::group(group);
        death.writer = Some(group);
        if let Some(matching) = death.matching.take() {
            matching.stand_down(fakes::Deadline::after(WAIT));
        }
        death.group_watch = Some(group_watch);
        // The second line proves the release read is open; see
        // `writer_script`.
        let _ack = death.ready.wait(fakes::Deadline::after(WAIT));
        death
    }

    /// Drops the session guard without finishing, kills only the keeper
    /// fixture's group, and reaps the keeper. The writer's distinct group
    /// survives, still holding the release FIFO.
    fn kill_keeper(&mut self) {
        drop(self.session.take());
        assert!(
            support::group::alive(self.writer.expect("the writer is known")),
            "the writer lives before the keeper dies"
        );
        support::group::signal(self.keeper_id, rustix::process::Signal::KILL)
            .expect("the keeper dies");
        let mut keeper = self.keeper.take().expect("the keeper is known");
        let (done, finished) = mpsc::channel();
        thread::spawn(move || {
            let status = keeper.wait().expect("the keeper reaps");
            done.send(status).expect("the reap reports");
        });
        let status = fakes::Deadline::after(WAIT)
            .recv(&finished)
            .unwrap_or_else(|_| panic!("the keeper reaps"));
        assert!(
            status.code().is_none(),
            "the keeper died by signal, not by exit: {status}"
        );
        drop(self.keeper_stdin.take());
        assert!(
            support::group::alive(self.writer.expect("the writer is known")),
            "killing the keeper leaves the writer alive"
        );
    }

    /// Releases the writer past its FIFO hold and proves the last active
    /// holder is gone with a worker's exclusive take, released before any
    /// recovery runs.
    fn release_writer(&mut self) {
        if let Some(mut release) = self.release.take() {
            release
                .write_all(b"\n")
                .unwrap_or_else(|_| panic!("the release reaches the writer"));
        }
        let (done, released) = mpsc::channel();
        let active = self.active.clone();
        thread::spawn(move || {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&active)
                .expect("the lock opens");
            file.lock()
                .expect("the last holder released the active lock");
            file.unlock().expect("the probe releases before recovery");
            done.send(()).expect("the release reports");
        });
        fakes::Deadline::after(DEADLINE)
            .recv(&released)
            .unwrap_or_else(|_| panic!("the writer's exit released the active lock"));
        assert!(
            fakes::group_empties(
                self.writer.expect("the writer is known"),
                fakes::Deadline::after(WAIT)
            ),
            "the released writer leaves its group"
        );
    }
}

#[cfg(target_os = "linux")]
impl Drop for KeeperDeath {
    fn drop(&mut self) {
        drop(self.release.take());
        drop(self.session.take());
        if let Some(writer) = self.writer {
            let _killed = support::group::signal(writer, rustix::process::Signal::KILL);
        }
        if self.keeper.is_some() {
            let _killed = support::group::signal(self.keeper_id, rustix::process::Signal::KILL);
        }
    }
}

/// While the writer lives, startup recovery restores nothing and leaves the
/// protected bytes and the serialized baseline unchanged; once the writer
/// exits, it restores and reports, and a repeat recovers nothing.
#[cfg(target_os = "linux")]
#[test]
fn startup_recovery_waits_for_the_live_writer() {
    let mut death = KeeperDeath::start("simple");
    let baseline = std::fs::read(&death.baseline).expect("the baseline reads");
    let recorded = baseline::read_baseline(&death.baseline).expect("the baseline decodes");
    assert!(
        recorded
            .writable_folders
            .as_ref()
            .is_some_and(|folders| !folders.is_empty()),
        "the earlier writer's grants must be recorded before it starts"
    );
    death.kill_keeper();
    let (_, startup) = ProtectedPaths::open(
        &death.state_home,
        death.work.path(),
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("open probes recovery");
    assert!(
        startup.is_none(),
        "a live writer leaves startup recovery empty, got {startup:?}"
    );
    assert_eq!(
        std::fs::read(&death.target).expect("the target reads"),
        b"damaged",
        "startup recovery leaves the writer's bytes"
    );
    assert_eq!(
        std::fs::read(&death.baseline).expect("the baseline reads"),
        baseline,
        "startup recovery leaves the baseline fixed"
    );
    let probe = death
        .handle
        .begin(
            death.work.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin probes");
    assert!(
        probe.guard.recovered.is_empty(),
        "a live writer leaves begin recovery empty, got {:?}",
        probe.guard.recovered
    );
    assert_eq!(
        std::fs::read(&death.target).expect("the target reads"),
        b"damaged",
        "begin recovery leaves the writer's bytes"
    );
    assert_eq!(
        std::fs::read(&death.baseline).expect("the baseline reads"),
        baseline,
        "begin recovery leaves the baseline fixed"
    );
    drop(probe.guard);
    death.release_writer();
    let (_, startup) = ProtectedPaths::open(
        &death.state_home,
        death.work.path(),
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("open recovers");
    let report = startup.expect("a dead writer's baseline reports");
    assert_eq!(
        report.restored,
        vec![".fiber".to_owned()],
        "startup recovery names the restored path"
    );
    assert_eq!(
        std::fs::read(&death.target).expect("the target reads"),
        b"original",
        "startup recovery restores the writer's bytes"
    );
    assert!(
        !death.baseline.exists(),
        "startup recovery drops the baseline"
    );
    let (_, quiet) = ProtectedPaths::open(
        &death.state_home,
        death.work.path(),
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("open recovers");
    assert!(
        quiet.is_none(),
        "a dropped baseline recovers nothing, got {quiet:?}"
    );
    if let Some(watch) = death.group_watch.take() {
        watch.stand_down(fakes::Deadline::after(WAIT));
    }
}

/// While the writer lives, begin recovery recovers nothing; once the writer
/// exits, it recovers the stale baseline and snapshots fresh, so its end
/// reports nothing further.
#[cfg(target_os = "linux")]
#[test]
fn begin_recovery_waits_for_the_live_writer() {
    let mut death = KeeperDeath::start("simple");
    let baseline = std::fs::read(&death.baseline).expect("the baseline reads");
    death.kill_keeper();
    let probe = death
        .handle
        .begin(
            death.work.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin probes");
    assert!(
        probe.guard.recovered.is_empty(),
        "a live writer leaves begin recovery empty, got {:?}",
        probe.guard.recovered
    );
    assert_eq!(
        std::fs::read(&death.target).expect("the target reads"),
        b"damaged",
        "begin recovery leaves the writer's bytes"
    );
    assert_eq!(
        std::fs::read(&death.baseline).expect("the baseline reads"),
        baseline,
        "begin recovery leaves the baseline fixed"
    );
    drop(probe.guard);
    let (_, startup) = ProtectedPaths::open(
        &death.state_home,
        death.work.path(),
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("open probes recovery");
    assert!(
        startup.is_none(),
        "a live writer leaves startup recovery empty, got {startup:?}"
    );
    death.release_writer();
    let begin = death
        .handle
        .begin(
            death.work.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin recovers");
    assert_eq!(
        begin.guard.recovered.restored,
        vec![".fiber".to_owned()],
        "begin recovery names the restored path"
    );
    assert_eq!(
        std::fs::read(&death.target).expect("the target reads"),
        b"original",
        "begin recovery restores the writer's bytes"
    );
    assert!(
        death.baseline.exists(),
        "begin recovery snapshots a fresh baseline"
    );
    let recorded = baseline::read_baseline(&death.baseline).expect("the fresh baseline reads");
    let fiber_entry = recorded
        .entries
        .iter()
        .find(|entry| entry.display == ".fiber")
        .expect("the snapshot records the protected dir");
    let baseline::EntryKind::Dir { children, .. } = &fiber_entry.kind else {
        panic!(
            "the protected dir snapshots as a dir, got {:?}",
            fiber_entry.kind
        );
    };
    let keep = children
        .get(std::ffi::OsStr::new("keep.txt"))
        .expect("the snapshot records the protected file");
    assert!(
        matches!(keep, baseline::EntryKind::File { bytes, .. } if bytes == b"original"),
        "the fresh snapshot records the restored bytes, got {keep:?}"
    );
    let report = begin.guard.finish();
    assert_eq!(
        report.restored,
        vec![".fiber".to_owned()],
        "the end carries the recovery, each path once"
    );
    assert!(
        report.failed.is_empty(),
        "the end adds no failure, got {:?}",
        report.failed
    );
    if let Some(watch) = death.group_watch.take() {
        watch.stand_down(fakes::Deadline::after(WAIT));
    }
}

/// A separately executed descendant holds the recovery off after the
/// command leader exits: with the leader gone and the descendant past exec,
/// neither recovery entry restores, and the descendant's exit releases them.
#[cfg(target_os = "linux")]
#[test]
fn a_live_grandchild_holds_recovery_off_after_the_leader_exits() {
    let mut death = KeeperDeath::start("grandchild");
    let baseline = std::fs::read(&death.baseline).expect("the baseline reads");
    death.kill_keeper();
    let (_, startup) = ProtectedPaths::open(
        &death.state_home,
        death.work.path(),
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("open probes recovery");
    assert!(
        startup.is_none(),
        "a live descendant leaves startup recovery empty, got {startup:?}"
    );
    assert_eq!(
        std::fs::read(&death.target).expect("the target reads"),
        b"damaged",
        "startup recovery leaves the descendant's bytes"
    );
    assert_eq!(
        std::fs::read(&death.baseline).expect("the baseline reads"),
        baseline,
        "startup recovery leaves the baseline fixed"
    );
    let probe = death
        .handle
        .begin(
            death.work.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin probes");
    assert!(
        probe.guard.recovered.is_empty(),
        "a live descendant leaves begin recovery empty, got {:?}",
        probe.guard.recovered
    );
    drop(probe.guard);
    death.release_writer();
    let (_, startup) = ProtectedPaths::open(
        &death.state_home,
        death.work.path(),
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("open recovers");
    let report = startup.expect("the descendant's exit releases recovery");
    assert_eq!(
        report.restored,
        vec![".fiber".to_owned()],
        "startup recovery names the restored path"
    );
    assert_eq!(
        std::fs::read(&death.target).expect("the target reads"),
        b"original",
        "startup recovery restores the descendant's bytes"
    );
    if let Some(watch) = death.group_watch.take() {
        watch.stand_down(fakes::Deadline::after(WAIT));
    }
}

/// A build_inner spec for `work`: `sandbox` carries the confinement the
/// keeper would send, or none for the disabled case.
#[cfg(target_os = "linux")]
fn spawn_spec(
    work: &Path,
    marker: &Path,
    sandbox: Option<contract::keeper::Sandbox>,
) -> contract::keeper::Spawn {
    contract::keeper::Spawn {
        id: "keeper-lock-probe".to_owned(),
        program: PathBuf::from("/bin/sh"),
        args: vec![
            "-c".to_owned(),
            format!("touch {}", fakes::shell_quote(marker)),
        ],
        cwd: work.to_path_buf(),
        env: Vec::new(),
        stdin: contract::keeper::HostStdin::Null,
        timeout_ms: None,
        output_cap: OUTPUT_CAP,
        sandbox,
    }
}

/// Enabled confinement over `fiber_home`, the settings the keeper's spawn
/// carries.
#[cfg(target_os = "linux")]
fn enabled_settings(fiber_home: &Path) -> super::super::sandbox::Settings {
    super::super::sandbox::Settings {
        enabled: true,
        allow_write: Vec::new(),
        deny_read: Vec::new(),
        fiber_home: fiber_home.to_path_buf(),
    }
}

/// Runs the spawned marker to its exit on a worker and reports the wait,
/// so a hung spawn fails the test instead of hanging it.
#[cfg(target_os = "linux")]
fn reap(mut child: std::process::Child, what: &'static str) {
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let status = child.wait().unwrap_or_else(|_| panic!("{what} reaps"));
        done.send(status)
            .unwrap_or_else(|_| panic!("{what} reports"));
    });
    let status = fakes::Deadline::after(WAIT)
        .recv(&finished)
        .unwrap_or_else(|_| panic!("{what} exits"));
    assert!(status.success(), "{what} exits successfully, got {status}");
}

/// A missing supplied lock fails before execution: no substitute state is
/// created and the marker command never runs.
#[cfg(target_os = "linux")]
#[test]
fn missing_supplied_lock_fails_before_execution() {
    let work = fakes::TempDir::new("fiber-keeper-lock-missing");
    let home = sandbox_home::SandboxHome::protected();
    let settings = enabled_settings(home.fiber_home());
    let marker = work.path().join("marker");
    let baseline = work.path().join("protected-paths").join("baseline.json");
    let spec = spawn_spec(
        work.path(),
        &marker,
        Some(contract::keeper::Sandbox {
            enabled: true,
            allow_write: Vec::new(),
            deny_read: Vec::new(),
            fiber_home: home.fiber_home().to_path_buf(),
            workspace: work.path().to_path_buf(),
            baseline: Some(baseline.clone()),
        }),
    );
    let Err(error) = super::build_inner(
        &spec,
        super::MovePolicy::Stay,
        &settings,
        work.path(),
        Some(&baseline),
        super::super::sandbox::install,
    ) else {
        panic!("a missing lock fails");
    };
    assert!(
        error
            .get_ref()
            .and_then(|error| error.downcast_ref::<super::SandboxApply>())
            .is_some(),
        "a missing lock is a sandbox-apply failure, got {error:?}"
    );
    assert!(!marker.is_file(), "no command runs after a missing lock");
    let weird = work.path().join("weird.json");
    let mut renamed = spec;
    renamed.sandbox.as_mut().expect("sandbox set").baseline = Some(weird.clone());
    let Err(error) = super::build_inner(
        &renamed,
        super::MovePolicy::Stay,
        &settings,
        work.path(),
        Some(&weird),
        super::super::sandbox::install,
    ) else {
        panic!("a misnamed baseline fails");
    };
    assert!(
        error
            .get_ref()
            .and_then(|error| error.downcast_ref::<super::SandboxApply>())
            .is_some(),
        "a misnamed baseline is a sandbox-apply failure, got {error:?}"
    );
    assert!(
        !marker.is_file(),
        "no command runs after a misnamed baseline"
    );
}

/// An exclusive holder fails the shared take before execution: the marker
/// command never runs.
#[cfg(target_os = "linux")]
#[test]
fn exclusive_holder_fails_before_execution() {
    let work = fakes::TempDir::new("fiber-keeper-lock-exclusive");
    let home = sandbox_home::SandboxHome::protected();
    let settings = enabled_settings(home.fiber_home());
    let state = work.path().join("protected-paths");
    std::fs::create_dir_all(&state).expect("state dir created");
    let lock = state.join("active.lock");
    let exclusive = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock)
        .expect("the lock opens");
    exclusive.lock().expect("the exclusive hold takes");
    let baseline = state.join("baseline.json");
    let marker = work.path().join("marker");
    let spec = spawn_spec(
        work.path(),
        &marker,
        Some(contract::keeper::Sandbox {
            enabled: true,
            allow_write: Vec::new(),
            deny_read: Vec::new(),
            fiber_home: home.fiber_home().to_path_buf(),
            workspace: work.path().to_path_buf(),
            baseline: Some(baseline.clone()),
        }),
    );
    let Err(error) = super::build_inner(
        &spec,
        super::MovePolicy::Stay,
        &settings,
        work.path(),
        Some(&baseline),
        super::super::sandbox::install,
    ) else {
        panic!("an exclusive holder fails");
    };
    assert!(
        error
            .get_ref()
            .and_then(|error| error.downcast_ref::<super::SandboxApply>())
            .is_some(),
        "an exclusive holder is a sandbox-apply failure, got {error:?}"
    );
    assert!(
        !marker.is_file(),
        "no command runs against an exclusive holder"
    );
    drop(exclusive);
}

/// Enabled confinement without a supplied baseline spawns as before, with
/// no inherited hold to fail on.
#[cfg(target_os = "linux")]
#[test]
fn no_baseline_spawns_without_an_inherited_hold() {
    let work = fakes::TempDir::new("fiber-keeper-lock-no-baseline");
    let home = sandbox_home::SandboxHome::protected();
    let settings = enabled_settings(home.fiber_home());
    let marker = work.path().join("marker");
    let spec = spawn_spec(work.path(), &marker, None);
    let (child, _listing, _streams) = super::build_inner(
        &spec,
        super::MovePolicy::Stay,
        &settings,
        work.path(),
        None,
        super::super::sandbox::install,
    )
    .expect("no baseline still spawns");
    reap(child, "the unbaselined spawn");
    assert!(marker.is_file(), "the command runs without a baseline");
}

/// Disabled confinement ignores a supplied baseline and spawns as before.
#[cfg(target_os = "linux")]
#[test]
fn disabled_spawns_without_an_inherited_hold() {
    let work = fakes::TempDir::new("fiber-keeper-lock-disabled");
    let home = sandbox_home::SandboxHome::protected();
    let settings = super::super::sandbox::Settings {
        enabled: false,
        allow_write: Vec::new(),
        deny_read: Vec::new(),
        fiber_home: home.fiber_home().to_path_buf(),
    };
    let baseline = work.path().join("protected-paths").join("baseline.json");
    let marker = work.path().join("marker");
    let spec = spawn_spec(
        work.path(),
        &marker,
        Some(contract::keeper::Sandbox {
            enabled: false,
            allow_write: Vec::new(),
            deny_read: Vec::new(),
            fiber_home: home.fiber_home().to_path_buf(),
            workspace: work.path().to_path_buf(),
            baseline: Some(baseline.clone()),
        }),
    );
    let (child, _listing, _streams) = super::build_inner(
        &spec,
        super::MovePolicy::Stay,
        &settings,
        work.path(),
        Some(&baseline),
        super::super::sandbox::install,
    )
    .expect("disabled confinement still spawns");
    reap(child, "the disabled spawn");
    assert!(marker.is_file(), "the command runs while disabled");
}

/// A policy the kernel refuses releases the inherited hold: after the
/// failed spawn an exclusive take succeeds, so nothing strands in the
/// dropped command.
#[cfg(target_os = "linux")]
#[test]
fn failed_install_releases_the_inherited_hold() {
    fn refused(_: &mut super::super::sandbox::Prepared) -> Result<(), i32> {
        Err(libc::EPERM)
    }
    let work = fakes::TempDir::new("fiber-keeper-lock-install-fail");
    let fiber = work.path().join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    std::fs::write(fiber.join("keep.txt"), b"original").expect("file written");
    let home = sandbox_home::SandboxHome::protected();
    let settings = enabled_settings(home.fiber_home());
    let state_home = work.path().join("state-home");
    let (handle, startup) = ProtectedPaths::open(
        &state_home,
        work.path(),
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("open recovers");
    assert!(startup.is_none(), "a fresh project recovers nothing");
    let begin = handle
        .begin(
            work.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin snapshots");
    let active = begin.guard.dir.active_lock.clone();
    let baseline = begin.guard.dir.baseline.clone();
    drop(begin.guard);
    let marker = work.path().join("marker");
    let spec = spawn_spec(
        work.path(),
        &marker,
        Some(contract::keeper::Sandbox {
            enabled: true,
            allow_write: Vec::new(),
            deny_read: Vec::new(),
            fiber_home: home.fiber_home().to_path_buf(),
            workspace: work.path().to_path_buf(),
            baseline: Some(baseline.clone()),
        }),
    );
    let Err(error) = super::build_inner(
        &spec,
        super::MovePolicy::Stay,
        &settings,
        work.path(),
        Some(&baseline),
        refused,
    ) else {
        panic!("a refused policy fails");
    };
    assert!(
        error
            .get_ref()
            .and_then(|error| error.downcast_ref::<super::SandboxApply>())
            .is_some(),
        "a refused policy is a sandbox-apply failure, got {error:?}"
    );
    assert!(!marker.is_file(), "no command runs after a refused policy");
    let probe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&active)
        .expect("the lock opens");
    probe
        .try_lock()
        .unwrap_or_else(|_| panic!("the failed spawn released its hold"));
    probe.unlock().expect("the probe releases");
}

/// The parent's hold stays close-on-exec, so an unrelated exec from the
/// same parent does not inherit it.
#[cfg(target_os = "linux")]
#[test]
fn parent_hold_is_not_inherited() {
    use rustix::fd::AsFd as _;
    let work = fakes::TempDir::new("fiber-keeper-lock-cloexec");
    let state = work.path().join("protected-paths");
    std::fs::create_dir_all(&state).expect("state dir created");
    let baseline = state.join("baseline.json");
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(state.join("active.lock"))
        .expect("the lock exists");
    let held = super::super::sandbox::protected::inherit_active(&baseline).expect("the hold takes");
    let flags = rustix::io::fcntl_getfd(held.as_fd()).expect("the descriptor flags read");
    assert!(
        flags.contains(rustix::io::FdFlags::CLOEXEC),
        "the parent hold stays close-on-exec"
    );
    let fd = held.as_raw_fd();
    let mut probe = Command::new("/bin/sh");
    probe
        .arg("-c")
        .arg(format!("test ! -e /proc/self/fd/{fd}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let output = fakes::children::grouped_output(&mut probe, WAIT).expect("the probe runs");
    assert!(
        output.status.success(),
        "an unrelated exec inherits no hold, got {}",
        output.status
    );
}

/// The hold a child inherits is opened under the spawn lock, so no other
/// child copies it, and the lock stays held for the caller's spawn. Each test
/// is its own process, so only this call can hold the lock.
#[cfg(target_os = "linux")]
#[test]
fn the_childs_hold_is_opened_under_the_spawn_lock() {
    let (held_at_open, held) =
        super::super::sandbox::protected::open_for_child(Path::new("baseline.json"), |_| {
            Ok(support::spawn::is_held())
        })
        .expect("the open succeeds");
    assert!(held_at_open, "the hold was opened before the spawn lock");
    assert!(support::spawn::is_held(), "the lock was released too early");
    drop(held);
}

/// Two holds share the project until both release: releasing either leaves
/// an exclusive probe waiting, and the last release frees it.
#[cfg(target_os = "linux")]
#[test]
fn two_holds_share_until_both_release() {
    let work = fakes::TempDir::new("fiber-keeper-lock-two-holds");
    let state = work.path().join("protected-paths");
    std::fs::create_dir_all(&state).expect("state dir created");
    let baseline = state.join("baseline.json");
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(state.join("active.lock"))
        .expect("the lock exists");
    let first =
        super::super::sandbox::protected::inherit_active(&baseline).expect("the first hold takes");
    let second =
        super::super::sandbox::protected::inherit_active(&baseline).expect("the second hold takes");
    drop(first);
    let lone = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(state.join("active.lock"))
        .expect("the lock opens");
    assert!(
        matches!(lone.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
        "one remaining hold still blocks an exclusive take"
    );
    drop(second);
    lone.try_lock()
        .unwrap_or_else(|_| panic!("the last release frees the lock"));
    lone.unlock().expect("the probe releases");
}

/// The exclusive probe succeeds while the keeper fixture itself remains
/// alive: the parent dropped its copy at spawn, so no keeper-wide hold
/// leaks past the writer's exit.
#[cfg(target_os = "linux")]
#[test]
fn exclusive_take_succeeds_while_the_keeper_lives() {
    let mut death = KeeperDeath::start("simple");
    drop(death.session.take());
    death.release_writer();
    assert!(
        support::group::alive(death.keeper_id),
        "the keeper fixture outlives the writer"
    );
    support::group::signal(death.keeper_id, rustix::process::Signal::KILL)
        .expect("the keeper dies");
    let mut keeper = death.keeper.take().expect("the keeper is known");
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let status = keeper.wait().unwrap_or_else(|_| panic!("the keeper reaps"));
        done.send(status)
            .unwrap_or_else(|_| panic!("the reap reports"));
    });
    let status = fakes::Deadline::after(WAIT)
        .recv(&finished)
        .unwrap_or_else(|_| panic!("the keeper reaps"));
    assert!(
        status.code().is_none(),
        "the keeper died by signal, not by exit: {status}"
    );
    drop(death.keeper_stdin.take());
    if let Some(watch) = death.group_watch.take() {
        watch.stand_down(fakes::Deadline::after(WAIT));
    }
}

/// A confined command's leftover that leaves its process group and closes
/// every inherited hold on `active.lock` still keeps the old baseline and
/// its writable folders: the next call must not snapshot fresh while it
/// lives.
#[cfg(target_os = "linux")]
#[test]
fn a_leftover_without_group_or_hold_keeps_the_recorded_folders() {
    let work = fakes::TempDir::new("fiber-keeper-lock-leftover");
    let extra = fakes::TempDir::new("fiber-keeper-lock-leftover-extra");
    let fiber = work.path().join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    let state_home = work.path().join("state-home");
    let settings_home = sandbox_home::SandboxHome::protected();
    let (handle, _) = ProtectedPaths::open(
        &state_home,
        work.path(),
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("open recovers");
    let begin = || {
        handle
            .begin_tracked(
                work.path(),
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System,
            )
            .expect("begin probes")
    };
    let first = begin();
    let dir = baseline::state_paths(
        &state_home,
        work.path(),
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("state paths");
    let ready = Ready::new(work.path());
    let release_path = work.path().join("release.fifo");
    fakes::fifo(&release_path);
    let mut release = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&release_path)
        .expect("the release FIFO opens");
    let token = format!("fiber-keeper-lock-leftover-{}", std::process::id());
    let matching = fakes::Watchdog::matching(&token);
    // The leftover: its own session, no hold on the lock, no pipe of the
    // call's, parked on the release FIFO.
    let leftover = format!(
        "# {token}\nfor f in /proc/$$/fd/*; do case \"$(readlink \"$f\")\" in *active.lock) n=${{f##*/}}; exec {{n}}>&-;; esac; done; exec 3< {release}; echo $$ >> {ready}; read -r line <&3",
        release = fakes::shell_quote(&release_path),
        ready = fakes::shell_quote(ready.path()),
    );
    let spec = contract::keeper::Spawn {
        id: "keeper-lock-leftover".to_owned(),
        program: PathBuf::from("/bin/bash"),
        args: vec![
            "-c".to_owned(),
            format!(
                "setsid bash -c {} </dev/null >/dev/null 2>&1 &",
                fakes::shell_quote(Path::new(&leftover))
            ),
        ],
        cwd: work.path().to_path_buf(),
        env: Vec::new(),
        stdin: contract::keeper::HostStdin::Null,
        timeout_ms: None,
        output_cap: OUTPUT_CAP,
        sandbox: Some(contract::keeper::Sandbox {
            enabled: true,
            allow_write: vec![extra.path().to_path_buf()],
            deny_read: Vec::new(),
            fiber_home: settings_home.fiber_home().to_path_buf(),
            workspace: work.path().to_path_buf(),
            baseline: Some(dir.baseline.clone()),
        }),
    };
    let (mut child, _listing, _streams) = crate::keeper_spawn(&spec).expect("the command spawns");
    let (done, finished) = mpsc::channel();
    thread::spawn(move || done.send(child.wait()));
    let status = fakes::Deadline::after(WAIT)
        .recv(&finished)
        .expect("the command ends while its leftover lives")
        .expect("the command reaps");
    assert!(status.success(), "the command succeeds: {status}");
    let pid = ready.wait(fakes::Deadline::after(WAIT))[0];
    let watch = fakes::Watchdog::group(pid);
    matching.stand_down(fakes::Deadline::after(WAIT));
    let folders = || {
        baseline::read_baseline(&dir.baseline)
            .expect("the baseline reads")
            .writable_folders
    };
    let recorded = folders();
    assert!(
        recorded.as_ref().is_some_and(|held| !held.is_empty()),
        "the command's grants are recorded"
    );
    let report = first.guard.finish();
    assert!(report.is_empty(), "nothing changed, got {report:?}");
    let next = begin();
    assert_eq!(
        folders(),
        recorded,
        "the leftover keeps its writable folders recorded"
    );
    next.guard.release();

    // Once the leftover exits, the hold goes with it.
    release
        .write_all(b"\n")
        .expect("the release reaches the leftover");
    let (done, released) = mpsc::channel();
    let active = dir.active_lock.clone();
    thread::spawn(move || {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&active)
            .expect("the lock opens");
        file.lock().expect("the lock frees");
        done.send(())
    });
    fakes::Deadline::after(WAIT)
        .recv(&released)
        .expect("the leftover's exit frees the active lock");
    watch.stand_down(fakes::Deadline::after(WAIT));
}

/// A confined command with a baseline: what each signal test below starts
/// from.
#[cfg(target_os = "linux")]
struct Confined {
    work: fakes::TempDir,
    extra: fakes::TempDir,
    settings_home: sandbox_home::SandboxHome,
    handle: std::sync::Arc<ProtectedPaths>,
    dir: baseline::StatePaths,
}

#[cfg(target_os = "linux")]
impl Confined {
    fn new() -> Self {
        let work = fakes::TempDir::new("fiber-keeper-lock-signal");
        let extra = fakes::TempDir::new("fiber-keeper-lock-signal-extra");
        std::fs::create_dir_all(work.path().join(".fiber")).expect("fiber dir created");
        let state_home = work.path().join("state-home");
        let (handle, _) = ProtectedPaths::open(
            &state_home,
            work.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("open recovers");
        let dir = baseline::state_paths(
            &state_home,
            work.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("state paths");
        Self {
            work,
            extra,
            settings_home: sandbox_home::SandboxHome::protected(),
            handle,
            dir,
        }
    }

    fn begin(&self) -> Begin {
        self.handle
            .begin_tracked(
                self.work.path(),
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System,
            )
            .expect("begin probes")
    }

    fn spawn(&self, script: String) -> (Child, support::group::Listing, super::SpawnStreams) {
        crate::keeper_spawn(&contract::keeper::Spawn {
            id: "keeper-lock-signal".to_owned(),
            program: PathBuf::from("/bin/bash"),
            args: vec!["-c".to_owned(), script],
            cwd: self.work.path().to_path_buf(),
            env: Vec::new(),
            stdin: contract::keeper::HostStdin::Null,
            timeout_ms: None,
            output_cap: OUTPUT_CAP,
            sandbox: Some(contract::keeper::Sandbox {
                enabled: true,
                allow_write: vec![self.extra.path().to_path_buf()],
                deny_read: Vec::new(),
                fiber_home: self.settings_home.fiber_home().to_path_buf(),
                workspace: self.work.path().to_path_buf(),
                baseline: Some(self.dir.baseline.clone()),
            }),
        })
        .expect("the command spawns")
    }
}

#[cfg(target_os = "linux")]
fn reap_within(mut child: Child) -> std::process::ExitStatus {
    let (done, finished) = mpsc::channel();
    thread::spawn(move || done.send(child.wait()));
    fakes::Deadline::after(WAIT)
        .recv(&finished)
        .expect("the signalled command ends")
        .expect("the command reaps")
}

/// `docs/sandbox.md`, "Protected paths": the guardian leads no group the
/// command is in, so killing the command's group leaves it holding the lock
/// for a leftover in another session.
#[cfg(target_os = "linux")]
#[test]
fn killing_the_command_group_keeps_a_leftovers_folders_recorded() {
    use std::os::unix::process::ExitStatusExt as _;
    let confined = Confined::new();
    let first = confined.begin();
    let ready = Ready::new(confined.work.path());
    let release_path = confined.work.path().join("release.fifo");
    let park_path = confined.work.path().join("park.fifo");
    fakes::fifo(&release_path);
    fakes::fifo(&park_path);
    let hold_open = |path: &Path| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .expect("the FIFO opens")
    };
    let mut release = hold_open(&release_path);
    let _park = hold_open(&park_path);
    let token = format!("fiber-keeper-lock-group-{}", std::process::id());
    let matching = fakes::Watchdog::matching(&token);
    let leftover = format!(
        "# {token}\nfor f in /proc/$$/fd/*; do case \"$(readlink \"$f\")\" in *active.lock) n=${{f##*/}}; exec {{n}}>&-;; esac; done; exec 3< {release}; echo $$ >> {ready}; read -r line <&3",
        release = fakes::shell_quote(&release_path),
        ready = fakes::shell_quote(ready.path()),
    );
    let (child, _listing, _streams) = confined.spawn(format!(
        "setsid bash -c {} </dev/null >/dev/null 2>&1 &\nread -r line < {}",
        fakes::shell_quote(Path::new(&leftover)),
        fakes::shell_quote(&park_path),
    ));
    let group = child.id();
    let command_watch = fakes::Watchdog::group(group);
    let leftover_group = ready.wait(fakes::Deadline::after(WAIT))[0];
    let leftover_watch = fakes::Watchdog::group(leftover_group);
    matching.stand_down(fakes::Deadline::after(WAIT));
    let folders = || {
        baseline::read_baseline(&confined.dir.baseline)
            .expect("the baseline reads")
            .writable_folders
    };
    let recorded = folders();

    support::group::signal(group, rustix::process::Signal::KILL).expect("the group is killed");
    let status = reap_within(child);
    assert_eq!(status.signal(), Some(9), "got {status}");
    // Every member is gone and has closed its files, so a guardian the kill
    // reached no longer holds the lock.
    assert!(
        fakes::group_empties(group, fakes::Deadline::after(WAIT)),
        "the command's group empties"
    );
    command_watch.stand_down(fakes::Deadline::after(WAIT));

    let report = first.guard.finish();
    assert!(report.is_empty(), "nothing changed, got {report:?}");
    let next = confined.begin();
    assert_eq!(
        folders(),
        recorded,
        "the leftover keeps its writable folders recorded"
    );
    next.guard.release();
    release
        .write_all(b"\n")
        .expect("the release reaches the leftover");
    let (done, released) = mpsc::channel();
    let active = confined.dir.active_lock.clone();
    thread::spawn(move || {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&active)
            .expect("the lock opens");
        file.lock().expect("the lock frees");
        done.send(())
    });
    fakes::Deadline::after(WAIT)
        .recv(&released)
        .expect("the leftover's exit frees the active lock");
    leftover_watch.stand_down(fakes::Deadline::after(WAIT));
}

/// `docs/sandbox.md`, "Protected paths": the relay and the guardian hold none
/// of the parent's files, so the spawn returns while the command still runs.
/// A copy of the spawn's own pipe left in either would block it.
#[cfg(target_os = "linux")]
#[test]
fn the_spawn_returns_while_the_confined_command_still_runs() {
    let confined = Confined::new();
    let _first = confined.begin();
    let ready = Ready::new(confined.work.path());
    let park_path = confined.work.path().join("park.fifo");
    fakes::fifo(&park_path);
    let mut park = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&park_path)
        .expect("the FIFO opens");
    // Started before the spawn: a blocked spawn holds the spawn lock, which
    // starting a watchdog takes.
    let token = format!("fiber-keeper-lock-returns-{}", std::process::id());
    let matching = fakes::Watchdog::matching(&token);
    let script = format!(
        "# {token}\necho $$ >> {}\nread -r line < {}",
        fakes::shell_quote(ready.path()),
        fakes::shell_quote(&park_path),
    );
    // Off this thread: a spawn that blocks must fail the wait, not hang.
    let (done, spawned) = mpsc::channel();
    let spawner = std::sync::Arc::new(confined);
    let held = std::sync::Arc::clone(&spawner);
    thread::spawn(move || done.send(held.spawn(script)));
    ready.wait(fakes::Deadline::after(WAIT));
    let returned = fakes::Deadline::after(WAIT).recv(&spawned);
    // Released before the assertion: a blocked spawn's relay holds the
    // watchdog's pipe too, so only this ends the command when it fails.
    park.write_all(b"\n")
        .expect("the release reaches the command");
    let (child, _listing, _streams) =
        returned.expect("the spawn returns while the command is parked");
    let status = reap_within(child);
    assert!(status.success(), "the command succeeds: {status}");
    matching.stand_down(fakes::Deadline::after(WAIT));
}

/// Runs a confined command that installs `setup`, parks, and then has its
/// group sent `SIGTERM`; answers how `Child::wait` saw it end.
///
/// The ready line comes from a child `sh` that bash waits on, not from bash
/// itself. A `SIGTERM` that lands while bash is blocked in a builtin read
/// leaves its trap pending for good, so the test would hang on signal timing;
/// bash runs its trap only once the foreground child it waits on has ended.
#[cfg(target_os = "linux")]
fn terminated(setup: &str) -> std::process::ExitStatus {
    let confined = Confined::new();
    // The call's snapshot: the spawn's baseline is the one it records.
    let _first = confined.begin();
    let ready = Ready::new(confined.work.path());
    let park_path = confined.work.path().join("park.fifo");
    fakes::fifo(&park_path);
    let _park = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&park_path)
        .expect("the FIFO opens");
    let parked = format!(
        "echo $$ >> {}; exec cat {}",
        fakes::shell_quote(ready.path()),
        fakes::shell_quote(&park_path),
    );
    let (child, _listing, _streams) = confined.spawn(format!(
        "{setup}sh -c {}",
        fakes::shell_quote(Path::new(&parked)),
    ));
    let group = child.id();
    let watch = fakes::Watchdog::group(group);
    ready.wait(fakes::Deadline::after(WAIT));
    support::group::signal(group, rustix::process::Signal::TERM).expect("the group is signalled");
    let status = reap_within(child);
    assert!(
        fakes::group_empties(group, fakes::Deadline::after(WAIT)),
        "the command's group empties"
    );
    watch.stand_down(fakes::Deadline::after(WAIT));
    status
}

#[cfg(target_os = "linux")]
#[test]
fn a_confined_command_killed_by_sigterm_reports_that_signal() {
    use std::os::unix::process::ExitStatusExt as _;
    let status = terminated("");
    assert_eq!(status.signal(), Some(15), "got {status}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_confined_command_that_traps_sigterm_reports_its_own_exit() {
    let status = terminated("trap 'exit 7' TERM; ");
    assert_eq!(status.code(), Some(7), "got {status}");
}

/// A real-time signal has no name to end the relay with, so its exit is the
/// shell's convention for it.
#[cfg(target_os = "linux")]
#[test]
fn a_confined_command_killed_by_a_real_time_signal_reports_128_plus_it() {
    let confined = Confined::new();
    let _first = confined.begin();
    let (child, _listing, _streams) = confined.spawn("kill -34 $$".to_owned());
    let watch = fakes::Watchdog::group(child.id());
    let status = reap_within(child);
    watch.stand_down(fakes::Deadline::after(WAIT));
    assert_eq!(status.code(), Some(162), "got {status}");
}
