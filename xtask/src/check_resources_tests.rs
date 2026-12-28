//! The resource-exhaustion guard's tests (`scripts/check-resources`):
//! `preflight` refuses when the machine has no room to build, and `classify`
//! names a killed compile or link step. The logic stays in the script because
//! a check of whether the machine can build cannot need a build
//! (`docs/testing.md`); these tests run that script on supplied inputs.

use std::os::unix::process::CommandExt as _;
use std::process::{Command, Stdio};

use fakes::TempDir;

fn script() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scripts/check-resources")
}

/// The single way these tests run `scripts/check-resources`: spawn in its own
/// process group and wait under a wall-clock bound. `fakes::wait_output`
/// reaps the group with SIGKILL through `fakes::process_group::kill_group`
/// on every exit path (success, failure, timeout).
fn run_check_resources(args: &[&str], envs: &[(&str, &str)], what: &str) -> std::process::Output {
    let mut command = Command::new(script());
    command.args(args);
    // A test that sets no `FIBER_CHECK_DISK_FLOORS` must see it unset, not a
    // value the developer's shell or CI runner exported.
    command.env_remove("FIBER_CHECK_DISK_FLOORS");
    for (key, value) in envs {
        command.env(key, value);
    }
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    fakes::wait_output(child, what)
}

/// Returns a `PATH` value with the checked-in `df` stub first
/// (`tests/check_resources/df`). The stub prints one fixed `df -Pk` table
/// with the free space from `CHECK_RESOURCES_DF_AVAIL_KIB`, which each
/// preflight test sets; the stub is checked in (rather than written per run)
/// because a test never executes a file it wrote in the same run
/// (`docs/testing.md`, "Waits and timeouts").
fn df_path() -> String {
    let stub_dir =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/check_resources");
    format!(
        "{}:{}",
        stub_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

fn scratch_and_target(dir: &TempDir) -> (std::path::PathBuf, std::path::PathBuf) {
    let scratch = dir.path().join("scratch");
    let target = dir.path().join("target");
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    (scratch, target)
}

#[test]
fn preflight_refuses_when_df_reports_too_little_space() {
    let dir = TempDir::new("xtask-check-resources");
    let (scratch, target) = scratch_and_target(&dir);
    let path = df_path();
    // Every wait has a deadline (`docs/testing.md`, "Waits and timeouts").
    let output = run_check_resources(
        &["preflight"],
        &[
            ("PATH", path.as_str()),
            ("GITHUB_ACTIONS", ""),
            ("CHECK_RESOURCES_DF_AVAIL_KIB", "0"),
            ("TMPDIR", scratch.to_str().expect("scratch path is UTF-8")),
            (
                "CARGO_TARGET_DIR",
                target.to_str().expect("target path is UTF-8"),
            ),
        ],
        "preflight with too little space",
    );
    assert_eq!(output.status.code(), Some(75));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("not started:"),
        "refusal names no start: {stdout}"
    );
    assert!(
        stdout.contains("share a filesystem"),
        "refusal names no shared filesystem: {stdout}"
    );
    assert!(
        stdout.contains("(PREFLIGHT_TMPDIR_MIN_MIB + PREFLIGHT_TARGET_MIN_MIB)"),
        "refusal names no summed constants: {stdout}"
    );
    assert!(
        stdout.contains("the code is untested."),
        "refusal holds no untested line: {stdout}"
    );
    assert!(
        stdout.contains("TMPDIR="),
        "refusal names no TMPDIR: {stdout}"
    );
    assert!(
        stdout.contains("0 MiB free"),
        "refusal names no free space value: {stdout}"
    );
    assert!(
        stdout.contains("58472 MiB"),
        "refusal names no threshold value: {stdout}"
    );
    assert!(
        stdout.contains("set TMPDIR="),
        "refusal names no fix text: {stdout}"
    );
}

#[test]
fn preflight_passes_when_df_reports_generous_space() {
    let dir = TempDir::new("xtask-check-resources");
    let (scratch, target) = scratch_and_target(&dir);
    let path = df_path();
    // Every wait has a deadline (`docs/testing.md`, "Waits and timeouts").
    let output = run_check_resources(
        &["preflight"],
        &[
            ("PATH", path.as_str()),
            ("CHECK_RESOURCES_DF_AVAIL_KIB", "100000000"),
            ("TMPDIR", scratch.to_str().expect("scratch path is UTF-8")),
            (
                "CARGO_TARGET_DIR",
                target.to_str().expect("target path is UTF-8"),
            ),
        ],
        "preflight with generous space",
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "generous preflight failed: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn preflight_ci_floor_passes_at_proven_small_shape_free() {
    let dir = TempDir::new("xtask-check-resources");
    let (scratch, target) = scratch_and_target(&dir);
    let path = df_path();
    // Every wait has a deadline (`docs/testing.md`, "Waits and timeouts").
    let output = run_check_resources(
        &["preflight"],
        &[
            ("PATH", path.as_str()),
            ("GITHUB_ACTIONS", "true"),
            ("CHECK_RESOURCES_DF_AVAIL_KIB", "33554432"),
            ("TMPDIR", scratch.to_str().expect("scratch path is UTF-8")),
            (
                "CARGO_TARGET_DIR",
                target.to_str().expect("target path is UTF-8"),
            ),
        ],
        "preflight CI floor with small-shape free space",
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "CI-floor preflight refused: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("share a filesystem"),
        "CI-floor pass names no shared filesystem: {stdout}"
    );
    assert!(
        stdout.contains("32161 MiB"),
        "CI-floor pass names no 32161 MiB floor: {stdout}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn preflight_ci_floor_refuses_weak_tmpdir_on_own_filesystem() {
    let dir = TempDir::new("xtask-check-resources");
    let (scratch, target) = scratch_and_target(&dir);
    let path = df_path();
    // Every wait has a deadline (`docs/testing.md`, "Waits and timeouts").
    let output = run_check_resources(
        &["preflight"],
        &[
            ("PATH", path.as_str()),
            ("GITHUB_ACTIONS", "true"),
            ("CHECK_RESOURCES_DF_AVAIL_KIB", "0"),
            ("CHECK_RESOURCES_DF_AVAIL_KIB_SCRATCH", "2109440"),
            ("CHECK_RESOURCES_DF_AVAIL_KIB_TARGET", "100000000"),
            ("TMPDIR", scratch.to_str().expect("scratch path is UTF-8")),
            (
                "CARGO_TARGET_DIR",
                target.to_str().expect("target path is UTF-8"),
            ),
        ],
        "preflight CI floor with weak scratch on its own filesystem",
    );
    assert_eq!(output.status.code(), Some(75));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("not started:"),
        "CI-floor refusal names no start: {stdout}"
    );
    assert!(
        !stdout.contains("share a filesystem"),
        "CI-floor refusal names a shared filesystem: {stdout}"
    );
    assert!(
        stdout.contains("2060 MiB free"),
        "CI-floor refusal names no scratch free value: {stdout}"
    );
    assert!(
        stdout.contains("2061 MiB"),
        "CI-floor refusal names no 2061 MiB TMPDIR floor: {stdout}"
    );
    assert!(
        stdout.contains("(PREFLIGHT_TMPDIR_MIN_MIB)"),
        "CI-floor refusal names no TMPDIR constant: {stdout}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn preflight_ci_floor_keeps_darwin_values() {
    let dir = TempDir::new("xtask-check-resources");
    let (scratch, target) = scratch_and_target(&dir);
    let path = df_path();
    // Every wait has a deadline (`docs/testing.md`, "Waits and timeouts").
    let output = run_check_resources(
        &["preflight"],
        &[
            ("PATH", path.as_str()),
            ("GITHUB_ACTIONS", "true"),
            ("CHECK_RESOURCES_DF_AVAIL_KIB", "0"),
            ("TMPDIR", scratch.to_str().expect("scratch path is UTF-8")),
            (
                "CARGO_TARGET_DIR",
                target.to_str().expect("target path is UTF-8"),
            ),
        ],
        "preflight Darwin floor under CI",
    );
    assert_eq!(output.status.code(), Some(75));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("58472 MiB"),
        "Darwin refusal names no 58472 MiB floor: {stdout}"
    );
}

#[test]
fn classify_reports_bus_error_linker_death_as_resource_exhaustion() {
    let dir = TempDir::new("xtask-check-resources");
    dir.write(
        "build.log",
        "collect2: fatal error: ld terminated with signal 7 [Bus error]\nerror: linking with `cc` failed: exit code: 1\n",
    );
    let log = dir.path().join("build.log");
    let log = log.to_string_lossy().into_owned();
    // Every wait has a deadline (`docs/testing.md`, "Waits and timeouts").
    let output = run_check_resources(
        &["classify", log.as_str()],
        &[],
        "classify a bus-error linker death",
    );
    assert_eq!(output.status.code(), Some(75));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.as_ref(),
        "the build was killed for lack of resources (matched \"terminated with signal 7\"); the code is unproven, not broken; rerun once the machine has memory.\n"
    );
}

#[test]
fn classify_ordinary_link_error_keeps_its_own_code() {
    let dir = TempDir::new("xtask-check-resources");
    dir.write(
        "ordinary-link.log",
        "error: linking with `cc` failed: exit code: 1\n",
    );
    let log = dir.path().join("ordinary-link.log");
    let log = log.to_string_lossy().into_owned();
    // Every wait has a deadline (`docs/testing.md`, "Waits and timeouts").
    let output = run_check_resources(
        &["classify", log.as_str()],
        &[],
        "classify an ordinary link error",
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "ordinary link error refused: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).is_empty(),
        "ordinary link error printed: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn classify_large_log_still_matches() {
    let dir = TempDir::new("xtask-check-resources");
    // The marker comes first so the old `printf | grep -q` pipeline had to
    // match early and then push more than 100 KiB through the pipe: under
    // `pipefail` the writer took SIGPIPE and the match was lost. The filler
    // still sits before the signal line, with no newlines of its own.
    let filler = "x".repeat(110 * 1024);
    let content = format!(
        "error: linking with `cc` failed: exit code: 1\n{filler}\ncollect2: fatal error: ld terminated with signal 7 [Bus error]\n"
    );
    dir.write("large.log", &content);
    let log = dir.path().join("large.log");
    let log = log.to_string_lossy().into_owned();
    // Every wait has a deadline (`docs/testing.md`, "Waits and timeouts").
    let output = run_check_resources(
        &["classify", log.as_str()],
        &[],
        "classify a large log with a bus-error linker death",
    );
    assert_eq!(
        output.status.code(),
        Some(75),
        "large log with bus-error linker death not refused: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.as_ref(),
        "the build was killed for lack of resources (matched \"terminated with signal 7\"); the code is unproven, not broken; rerun once the machine has memory.\n"
    );
}

#[test]
fn classify_256k_log_with_signal_at_end_still_matches() {
    let dir = TempDir::new("xtask-check-resources");
    // The marker comes first so a `printf | grep -q` pipeline had to match
    // early and then push at least 256 KiB through the pipe: under
    // `pipefail` the writer took SIGPIPE and the match was lost. The filler
    // still sits before the signal line, with no newlines of its own, and
    // the signal line stays at the end.
    let filler = "x".repeat(256 * 1024);
    let content = format!(
        "error: linking with `cc` failed: exit code: 1\n{filler}\ncollect2: fatal error: ld terminated with signal 7 [Bus error]\n"
    );
    dir.write("large-256k.log", &content);
    let log = dir.path().join("large-256k.log");
    let log = log.to_string_lossy().into_owned();
    // Every wait has a deadline (`docs/testing.md`, "Waits and timeouts").
    let output = run_check_resources(
        &["classify", log.as_str()],
        &[],
        "classify a 256 KiB log with a bus-error linker death at the end",
    );
    assert_eq!(
        output.status.code(),
        Some(75),
        "256 KiB log with bus-error linker death not refused: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.as_ref(),
        "the build was killed for lack of resources (matched \"terminated with signal 7\"); the code is unproven, not broken; rerun once the machine has memory.\n"
    );
}

#[test]
fn classify_guard_bare_killed_compiler_shape_from_test_output_is_ignored() {
    let dir = TempDir::new("xtask-check-resources");
    dir.write(
        "bare-signal.log",
        "collect2: fatal error: ld terminated with signal 7\n",
    );
    let log = dir.path().join("bare-signal.log");
    let log = log.to_string_lossy().into_owned();
    // Every wait has a deadline (`docs/testing.md`, "Waits and timeouts").
    let output = run_check_resources(
        &["classify", log.as_str()],
        &[],
        "classify a bare killed-compiler shape",
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "bare signal without marker refused: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).is_empty(),
        "bare signal without marker printed: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

/// `FIBER_CHECK_DISK_FLOORS` unset and empty both keep the local pair (58472
/// MiB shared). Free space of 32768 MiB sits between the two pairs, so a
/// script that wrongly picked CI's 32161 MiB would pass and fail this test.
#[test]
fn disk_floors_unset_or_empty_keeps_local_pair() {
    for value in [None, Some("")] {
        let dir = TempDir::new("xtask-check-resources");
        let (scratch, target) = scratch_and_target(&dir);
        let path = df_path();
        let mut envs = vec![
            ("PATH", path.clone()),
            ("GITHUB_ACTIONS", String::new()),
            ("CHECK_RESOURCES_DF_AVAIL_KIB", "33554432".to_owned()),
            (
                "TMPDIR",
                scratch.to_str().expect("scratch path is UTF-8").to_owned(),
            ),
            (
                "CARGO_TARGET_DIR",
                target.to_str().expect("target path is UTF-8").to_owned(),
            ),
        ];
        if let Some(value) = value {
            envs.push(("FIBER_CHECK_DISK_FLOORS", value.to_owned()));
        }
        let envs: Vec<(&str, &str)> = envs.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let output = run_check_resources(&["preflight"], &envs, "preflight with local floors");
        assert_eq!(
            output.status.code(),
            Some(75),
            "{value:?} did not keep the local pair: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("58472 MiB"),
            "{value:?} refusal names no local pair sum: {stdout}"
        );
    }
}

/// `FIBER_CHECK_DISK_FLOORS=ci` on Linux picks CI's pair: 32768 MiB free
/// passes the 32161 MiB sum.
#[cfg(target_os = "linux")]
#[test]
fn disk_floors_ci_picks_ci_pair_on_linux() {
    let dir = TempDir::new("xtask-check-resources");
    let (scratch, target) = scratch_and_target(&dir);
    let path = df_path();
    let output = run_check_resources(
        &["preflight"],
        &[
            ("PATH", path.as_str()),
            ("GITHUB_ACTIONS", ""),
            ("FIBER_CHECK_DISK_FLOORS", "ci"),
            ("CHECK_RESOURCES_DF_AVAIL_KIB", "33554432"),
            ("TMPDIR", scratch.to_str().expect("scratch path is UTF-8")),
            (
                "CARGO_TARGET_DIR",
                target.to_str().expect("target path is UTF-8"),
            ),
        ],
        "preflight with FIBER_CHECK_DISK_FLOORS=ci on Linux",
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "ci floors refused on Linux: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("need 32161 MiB"),
        "ci pass names no CI pair sum: {stdout}"
    );
}

/// A value other than `ci` (a number, which would zero the floor, or a
/// near-miss spelling) exits 2 and stderr names the variable and the value,
/// never 75. Generous free space means a script that ignored the value would
/// pass, so the exit code alone shows the refusal. A value with a newline
/// prints as one line: each control character shows as `?`, so the refusal
/// stays one stderr line.
#[test]
fn disk_floors_unknown_value_exits_two_and_names_it() {
    for (value, shown) in [
        ("0", "0"),
        ("1", "1"),
        ("CI", "CI"),
        ("ci ", "ci "),
        ("true", "true"),
        ("bad\nvalue", "bad?value"),
    ] {
        let dir = TempDir::new("xtask-check-resources");
        let (scratch, target) = scratch_and_target(&dir);
        let path = df_path();
        let output = run_check_resources(
            &["preflight"],
            &[
                ("PATH", path.as_str()),
                ("GITHUB_ACTIONS", ""),
                ("FIBER_CHECK_DISK_FLOORS", value),
                ("CHECK_RESOURCES_DF_AVAIL_KIB", "100000000"),
                ("TMPDIR", scratch.to_str().expect("scratch path is UTF-8")),
                (
                    "CARGO_TARGET_DIR",
                    target.to_str().expect("target path is UTF-8"),
                ),
            ],
            "preflight with an unknown FIBER_CHECK_DISK_FLOORS value",
        );
        assert_eq!(
            output.status.code(),
            Some(2),
            "{value:?} not refused with exit 2: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("FIBER_CHECK_DISK_FLOORS") && stderr.contains(&format!("={shown} ")),
            "{value:?} refusal names no variable and value: {stderr}"
        );
        assert_eq!(
            stderr.lines().count(),
            1,
            "{value:?} refusal is not one stderr line: {stderr:?}"
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).is_empty(),
            "{value:?} refusal printed on stdout"
        );
    }
}

/// `FIBER_CHECK_DISK_FLOORS=ci` off Linux exits 2. A `uname` stub reports
/// Darwin, so the refusal is tested on every host, not only macOS.
#[test]
fn disk_floors_ci_refused_when_not_linux() {
    let dir = TempDir::new("xtask-check-resources");
    let (scratch, target) = scratch_and_target(&dir);
    let stub_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/check_resources/not-linux");
    let path = format!("{}:{}", stub_dir.display(), df_path());
    let output = run_check_resources(
        &["preflight"],
        &[
            ("PATH", path.as_str()),
            ("GITHUB_ACTIONS", ""),
            ("FIBER_CHECK_DISK_FLOORS", "ci"),
            ("CHECK_RESOURCES_DF_AVAIL_KIB", "100000000"),
            ("TMPDIR", scratch.to_str().expect("scratch path is UTF-8")),
            (
                "CARGO_TARGET_DIR",
                target.to_str().expect("target path is UTF-8"),
            ),
        ],
        "preflight with FIBER_CHECK_DISK_FLOORS=ci off Linux",
    );
    assert_eq!(
        output.status.code(),
        Some(2),
        "ci floors not refused off Linux: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("FIBER_CHECK_DISK_FLOORS=ci") && stderr.contains("Darwin"),
        "off-Linux refusal names no variable, value and system: {stderr}"
    );
}
