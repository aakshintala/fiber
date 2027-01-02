//! Contract-free helpers for tests and jigs: clocks, deadlines, temporary
//! directories, HTTP servers, process helpers and fixtures
//! (`docs/testing/fakes.md`, "Fakes"). Its only workspace dependency is
//! `support`; contract-dependent fakes live in `fakes-contract`. Product crates
//! use this crate only as a test dependency; no release binary contains it
//! (`docs/architecture.md`, "The call rules").

pub mod alloc;
pub mod children;
mod client;
pub mod clock;
mod connect_proxy;
#[cfg(target_os = "macos")]
mod crash_ports;
pub mod deadline;
#[cfg(target_os = "linux")]
mod exit_watch;
mod fifo;
mod finished;
mod gated_http;
mod hold;
pub(crate) mod http_server;
mod jig_start;
mod models_dev;
mod oauth_server;
mod overridden_clock;
mod process_group;
pub mod process_read;
mod provider_server;
pub mod pty;
mod raw_http_server;
mod record;
pub mod refused;
mod rerun;
mod temp_dir;
mod tls_alert;
pub mod ustar;
mod wait_output;
mod wait_until;
mod watchdog;
pub mod wire;
mod within;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub use client::Client;
pub use clock::FakeClock;
pub use connect_proxy::ConnectProxy;
pub use deadline::Deadline;
#[cfg(target_os = "linux")]
pub use exit_watch::{ExitWatch, Observing};
pub use fifo::fifo;
pub use finished::finished;
pub use gated_http::GatedHttp;
pub use jig_start::{START_BOUND, WarmedJig, warm_up};
pub use overridden_clock::Overridden;
pub use support::cancel::Token as CancelToken;
pub mod git;
pub use hold::Hold;
/// The dropped server's own state, read after the drop: the public path
/// for integration tests, which reach only the public wrappers.
#[doc(hidden)]
pub use http_server::server::DropProbe;
pub use models_dev::{models_dev_url, write_models_dev};
pub use oauth_server::{OauthReply, OauthRequest, OauthServer, jwt};
pub use process_group::{
    POLL, ProcessRow, WATCHDOG_SCRIPT, group_alive, group_empties, kill_group, kill_matching,
    kill_pid, matching, matching_exits, pid_alive, pids_exit, process_row, try_matching_exits,
};
pub use provider_server::{ProviderServer, Request, RequestMark, Response, fingerprint};
pub use raw_http_server::RawHttpServer;
pub use record::write_record;
pub use rerun::{rerun, rerun_prepared, rerun_within};

/// Runs the named test in an isolated child with umask 0002. Returns true only
/// in that child, so the caller can perform its assertions without changing
/// the parent process's umask.
#[track_caller]
pub fn under_group_writable_umask(test: &str) -> bool {
    const CHILD: &str = "FIBER_TEST_UMASK_CHILD";
    if std::env::var_os(CHILD).is_some() {
        rustix::process::umask(rustix::fs::Mode::from_bits_truncate(0o002));
        return true;
    }
    let name = test.split_once("::").map_or(test, |(_, name)| name);
    let output = rerun(name, &[(CHILD, "1")]);
    assert!(
        output.status.success(),
        "{name} under umask 0002 failed: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "child did not run {name}"
    );
    false
}
pub use temp_dir::TempDir;
pub use tls_alert::TlsAlertOrigin;
pub use wait_output::wait_output;
pub use wait_until::wait_until;
pub use watchdog::Watchdog;
pub use within::{MUST_SUCCEED_WITHIN, WHOLE_SUBSYSTEM_WITHIN, within, within_with_diagnostics};

/// Finds the Cargo profile's examples directory from either supported
/// location for a test executable, including a custom target root.
fn example_directory(executable: &Path) -> Option<PathBuf> {
    let executable_dir = executable.parent()?;
    match executable_dir.file_name()? {
        name if name == "deps" => Some(executable_dir.parent()?.join("examples")),
        name if name == "out" => {
            let hash_dir = executable_dir.parent()?;
            let package_or_build_dir = hash_dir.parent()?;
            let enclosing_dir = package_or_build_dir.parent()?;
            let build_dir = if enclosing_dir.file_name()? == "build" {
                enclosing_dir
            } else if package_or_build_dir.file_name()? == "build" {
                package_or_build_dir
            } else {
                return None;
            };
            Some(build_dir.parent()?.join("examples"))
        }
        _ => None,
    }
}

/// Finds a built example in the Cargo profile's examples directory and warms
/// it with `args`, returning its path after it exits with `expected_status`.
///
/// Cargo test executables live either in the profile's `deps` directory or
/// somewhere under its `build` directory; each layout uses the same examples directory.
#[allow(clippy::expect_used, reason = "a test helper; a failure is the test's")]
#[track_caller]
pub fn example_path(name: &str, args: &[&str], expected_status: i32) -> WarmedJig {
    cold_example_path(name).warm(args, expected_status)
}

/// A built example path that can be hard-linked or warmed, but not executed
/// before its freshness check and start bound have run.
pub struct ColdJigSource(PathBuf);

impl ColdJigSource {
    /// Creates a hard link to the built example at `link`.
    pub fn hard_link(&self, link: &Path) -> std::io::Result<()> {
        std::fs::hard_link(&self.0, link)
    }

    /// Checks freshness and warms the built example with `args` and `expected_status`.
    #[track_caller]
    pub fn warm(&self, args: &[&str], expected_status: i32) -> WarmedJig {
        WarmedJig::warm(self.0.clone(), args, expected_status)
    }
}

/// Finds a built example in the Cargo profile's examples directory without
/// warming it. The returned source exposes only hard-link and warm operations.
#[allow(clippy::expect_used, reason = "a test helper; a failure is the test's")]
#[track_caller]
pub fn cold_example_path(name: &str) -> ColdJigSource {
    let executable = std::env::current_exe().expect("the test binary knows its path");
    let examples = example_directory(&executable)
        .expect("Cargo test binary is under its profile's deps or build directory");
    let path = examples.join(name);
    assert!(
        path.exists(),
        "{} is not built; run cargo build --examples (scripts/check does this for you)",
        path.display()
    );
    ColdJigSource(path)
}

/// Sets Unix permission bits on a test path.
#[cfg(unix)]
#[allow(clippy::expect_used, reason = "a test helper; a failure is the test's")]
#[track_caller]
pub fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;

    let mut perms = std::fs::metadata(path)
        .expect("the test path exists")
        .permissions();
    perms.set_mode(mode);
    std::fs::set_permissions(path, perms).expect("the test path permissions change");
}

/// Single-quotes a path for use in a shell command.
pub fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

/// The check run's nonce for a child process: `("FIBER_CHECK_RUN", value)`
/// when the test process carries it, and nothing otherwise. For a child whose
/// environment is cleared, use `child_env()` to restore both the nonce and
/// available nextest identity values (`docs/testing.md`, "Running tests").
// Mutants run without FIBER_CHECK_RUN, and no test may set it, so a mutant
// returns what the real function does; scripts/test-leak-probe tests it end to end.
#[cfg_attr(false, mutants::skip)]
pub fn check_run() -> Option<(&'static str, std::ffi::OsString)> {
    std::env::var_os("FIBER_CHECK_RUN").map(|value| ("FIBER_CHECK_RUN", value))
}

/// The nextest identity values available to a test process, for a child whose
/// environment is cleared. Missing values are omitted.
pub fn nextest_identity() -> impl Iterator<Item = (&'static str, std::ffi::OsString)> {
    ["NEXTEST_BINARY_ID", "NEXTEST_TEST_NAME"]
        .into_iter()
        .filter_map(|name| std::env::var_os(name).map(|value| (name, value)))
}

/// Environment values a test should restore for a child after `.env_clear()`.
// The helper is a direct composition; its inputs are covered independently.
#[cfg_attr(false, mutants::skip)]
pub fn child_env() -> impl Iterator<Item = (&'static str, std::ffi::OsString)> {
    check_run().into_iter().chain(nextest_identity())
}

#[cfg(test)]
mod shell_quote_tests {
    use std::path::Path;

    #[test]
    fn quotes_paths_with_spaces_and_single_quotes() {
        assert_eq!(
            super::shell_quote(Path::new("/tmp/a path")),
            "'/tmp/a path'"
        );
        assert_eq!(super::shell_quote(Path::new("/tmp/a'b")), "'/tmp/a'\\''b'");
    }
}

#[cfg(test)]
mod nextest_identity_tests {
    #[test]
    fn preserves_nextest_identity_variables() {
        let binary_id = std::env::var_os("NEXTEST_BINARY_ID")
            .expect("nextest test process must provide NEXTEST_BINARY_ID");
        let test_name = std::env::var_os("NEXTEST_TEST_NAME")
            .expect("nextest test process must provide NEXTEST_TEST_NAME");
        assert_eq!(
            super::nextest_identity().collect::<Vec<_>>(),
            vec![
                ("NEXTEST_BINARY_ID", binary_id),
                ("NEXTEST_TEST_NAME", test_name),
            ]
        );
    }
}

/// The context window every fake model declares, in tokens: the window
/// fixtures build sessions with, so size notices and the compaction trigger
/// run as they do in production.
pub const CONTEXT_WINDOW: u64 = 1_000_000;

/// A stand-in script the kernel may exec: `dir/name` is a symlink to the
/// checked-in trampoline, and the freshly written `body` runs through
/// `/bin/sh` as `dir/name.sh` (`docs/testing.md`, "Waits and timeouts": a
/// test does not execute a file it wrote in the same run). The link keeps
/// the pid through `exec`, and a repeat call with the same `dir`/`name`
/// rewrites the body while keeping the link.
///
/// # Panics
///
/// When the body cannot be written or the link cannot be created.
#[allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test helper; a failure is the test's"
)]
pub fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let sh = dir.join(format!("{name}.sh"));
    std::fs::write(&sh, body).unwrap_or_else(|err| panic!("writing {}: {err}", sh.display()));
    let link = dir.join(name);
    if std::fs::symlink_metadata(&link).is_err() {
        let trampoline =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("script-fixture/trampoline.sh");
        std::os::unix::fs::symlink(&trampoline, &link)
            .unwrap_or_else(|err| panic!("linking {}: {err}", link.display()));
    }
    link
}

/// The fixture Lua extension's directory: `extension.json`, `init.lua` and
/// the module it requires, one command per runtime behaviour a test exercises.
pub fn lua_fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lua-fixture")
}

/// The fake MCP stdio server's `server.sh`: it reads the directory named
/// by its first argument, holding `tools.json` and one `call-<tool>.json`
/// per tool.
///
/// The server leaves its starting directory for `/` and its stderr for
/// `/dev/null` before it writes `pid.txt`, reaching everything through
/// its first argument by absolute path instead: a server that outlives
/// the test never holds the spawner's directory through its working
/// directory or an inherited descriptor, whatever directory spawns it.
/// Every caller gets that behaviour with no change of its own.
///
/// Returning the path warms the script once per test process through the
/// shared helper's start bound (`warm_up`), because the first exec of a
/// freshly linked binary can stall for seconds on macOS. The warm runs the
/// script with no arguments, which fast-fails with status 1 before reading
/// anything, so it never blocks on input and warms the original path every
/// caller executes.
pub fn mcp_fixture() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("mcp-fixture/server.sh");
    MCP_WARMED.get_or_init(|| warm_up(&path, &[], 1));
    path
}

/// The checked-in script warmed past its first-exec stall in this test
/// process: nextest runs a test binary in one process, so the first lookup
/// warms and later lookups skip it.
static MCP_WARMED: OnceLock<()> = OnceLock::new();

#[cfg(test)]
mod example_path_tests;

#[cfg(test)]
mod fixture_tests;
