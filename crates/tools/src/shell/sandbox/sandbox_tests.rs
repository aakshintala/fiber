//! The OS sandbox policy: unavailable cases, the read-deny contract proved
//! by confined commands, and the walk measurement helper. Tests that need
//! Landlock or a confined spawn run only on Linux, and Seatbelt ones only
//! on macOS; the unavailable variants they assert never arise elsewhere.

#[cfg(target_os = "linux")]
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::time::Duration;

#[cfg(target_os = "linux")]
use super::denied_paths;
#[cfg(target_os = "macos")]
use super::{
    MarkerWatch, StripMarker, apply_cause, check_available_with_exec, marker_token, prepare,
    wrap_command,
};
use super::{Settings, Unavailable, check_available};

#[allow(
    clippy::duplicate_mod,
    reason = "each unit-test file includes the shared support itself"
)]
#[path = "../../../tests/support/sandbox_home.rs"]
mod sandbox_home;

#[allow(
    clippy::too_many_arguments,
    reason = "matches the shell execution inputs"
)]
fn execute_for_test(
    program: &Path,
    command: &str,
    workdir: &Path,
    timeout: Option<Duration>,
    clock: &dyn contract::clock::Clock,
    cancel: &dyn contract::tool::Cancel,
    emit: &dyn contract::emit::Emit,
    policy: super::super::command::MovePolicy,
    jobs: Option<&dyn contract::jobs::Jobs>,
    spill: Option<super::super::command::SpillConfig>,
    matches: Option<&Path>,
    sandbox_settings: &Settings,
    sandbox_workspace: &Path,
    protection: Option<&super::super::sandbox::protected::ProtectedPaths>,
) -> Result<super::super::command::Ran, std::io::Error> {
    super::super::command::execute_inner_with_session(
        program,
        command,
        workdir,
        timeout,
        clock,
        cancel,
        emit,
        policy,
        jobs,
        spill,
        matches,
        sandbox_settings,
        sandbox_workspace,
        protection,
        None,
        support::group::alive,
        Path::new("ps"),
        super::install,
    )
}

#[cfg(target_os = "macos")]
#[allow(
    clippy::too_many_arguments,
    reason = "matches the confined shell execution inputs"
)]
fn execute_confined_for_test(
    program: &Path,
    command: &str,
    workdir: &Path,
    timeout: Option<Duration>,
    clock: &dyn contract::clock::Clock,
    cancel: &dyn contract::tool::Cancel,
    emit: &dyn contract::emit::Emit,
    policy: super::super::command::MovePolicy,
    jobs: Option<&dyn contract::jobs::Jobs>,
    spill: Option<super::super::command::SpillConfig>,
    matches: Option<&Path>,
    alive: fn(u32) -> bool,
    ps: &Path,
    profile: &str,
    bindings: &[(String, String)],
) -> Result<super::super::command::Ran, std::io::Error> {
    super::super::command::execute_confined_with_session(
        program, command, workdir, timeout, clock, cancel, emit, policy, jobs, spill, matches,
        alive, ps, profile, bindings, None,
    )
}

/// A fixture root under the owner's home, not the temp dir: the sandbox
/// grants the temp dir as writable, so a deny beneath it would overlap and
/// report unavailable instead of confining. Every fixture shares the
/// `fiber-tools-shell-sandbox-protected` prefix, so one glob sweeps every
/// leftover. Each call gets a fresh random suffix and removes itself on
/// drop.
fn fixture() -> fakes::TempDir {
    let home = std::env::var_os("HOME").expect("HOME names the owner's home");
    // The profile binds resolved paths, so a link on the way to HOME is resolved here too.
    let home = std::fs::canonicalize(&home).expect("HOME resolves to a directory");
    sandbox_home::SandboxHome::new(&home, "fiber-tools-shell-sandbox-protected").into_root()
}

fn disabled() -> Settings {
    Settings {
        enabled: false,
        allow_write: Vec::new(),
        deny_read: Vec::new(),
        fiber_home: PathBuf::new(),
    }
}

fn workspace_settings(fiber_home: &Path) -> Settings {
    Settings {
        enabled: true,
        allow_write: Vec::new(),
        deny_read: Vec::new(),
        fiber_home: fiber_home.to_path_buf(),
    }
}

#[test]
fn dev_path_check_is_component_wise() {
    assert!(super::is_dev_path(Path::new("/dev")));
    assert!(super::is_dev_path(Path::new("/dev/zero")));
    assert!(!super::is_dev_path(Path::new("/device")));
    assert!(!super::is_dev_path(Path::new("/var/dev")));
}

#[test]
fn disabled_reports_off() {
    let dir = fixture();
    let unavailable =
        check_available(&disabled(), dir.path()).expect_err("disabled is unavailable");
    assert_eq!(unavailable, Unavailable::Off);
    assert_eq!(unavailable.to_string(), "the sandbox is off");
}

#[test]
fn enabled_without_overlap_is_available_on_linux() {
    let dir = fixture();
    let workspace = dir.path().join("workspace");
    let fiber_home = dir.path().join("fiber-home");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let settings = workspace_settings(&fiber_home);
    #[cfg(target_os = "linux")]
    check_available(&settings, &workspace).expect("no overlap is available");
    #[cfg(target_os = "macos")]
    check_available(&settings, &workspace).expect("no overlap is available");
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    check_available(&settings, &workspace).expect_err("other platforms are unavailable");
}

#[cfg(target_os = "linux")]
#[test]
fn deny_inside_the_workspace_is_unavailable_naming_the_path() {
    let dir = fixture();
    let workspace = dir.path().join("workspace");
    let denied = workspace.join("secret");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    std::fs::write(&denied, "secret").expect("write secret");
    let mut settings = workspace_settings(&dir.path().join("fiber-home"));
    settings.deny_read.push(denied.clone());
    let unavailable = check_available(&settings, &workspace).expect_err("overlap is unavailable");
    assert_eq!(
        unavailable,
        Unavailable::DenyInsideWrite {
            configured: denied.clone(),
            overlapping: denied.clone(),
            root: workspace.clone(),
        }
    );
    assert_eq!(unavailable.code(), contract::ErrorCode::InvalidArguments);
    // The lexical deny overlaps, so no arrow follows the configured path.
    let notice = unavailable.to_string();
    assert!(
        notice.contains(&*denied.to_string_lossy()),
        "names {notice}"
    );
    assert!(
        notice.contains(&*workspace.to_string_lossy()),
        "names {notice}"
    );
    assert!(!notice.contains('\u{2192}'), "no target in {notice}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_relative_deny_inside_the_workspace_is_unavailable() {
    struct RestoreCwd(Option<PathBuf>);
    impl Drop for RestoreCwd {
        fn drop(&mut self) {
            if let Some(previous) = self.0.take() {
                drop(std::env::set_current_dir(previous));
            }
        }
    }
    let dir = fixture();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    std::fs::write(workspace.join("secret"), "secret").expect("write secret");
    let previous = std::env::current_dir().expect("read the working directory");
    let _restore = RestoreCwd(Some(previous));
    std::env::set_current_dir(dir.path()).expect("enter the fixture root");
    let relative = PathBuf::from("workspace/secret");
    let mut settings = workspace_settings(&dir.path().join("fiber-home"));
    settings.deny_read.push(relative.clone());
    let unavailable = check_available(&settings, &workspace).expect_err("overlap is unavailable");
    let lexical = workspace.join("secret");
    assert_eq!(
        unavailable,
        Unavailable::DenyInsideWrite {
            configured: relative.clone(),
            overlapping: lexical.clone(),
            root: workspace.clone(),
        }
    );
    assert_eq!(unavailable.code(), contract::ErrorCode::InvalidArguments);
    let notice = unavailable.to_string();
    assert!(
        notice.contains(&*relative.to_string_lossy()),
        "names the configured spelling in {notice}"
    );
    assert!(
        notice.contains(&*lexical.to_string_lossy()),
        "names the normalized path in {notice}"
    );
    assert!(notice.contains('\u{2192}'), "arrows in {notice}");
}

#[cfg(target_os = "linux")]
#[test]
fn deny_inside_allow_write_is_unavailable() {
    let dir = fixture();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let extra = dir.path().join("extra-write");
    std::fs::create_dir_all(&extra).expect("create extra write");
    let denied = extra.join("secret");
    std::fs::write(&denied, "secret").expect("write secret");
    let mut settings = workspace_settings(&dir.path().join("fiber-home"));
    settings.allow_write.push(extra.clone());
    settings.deny_read.push(denied.clone());
    let unavailable = check_available(&settings, &workspace).expect_err("overlap is unavailable");
    assert_eq!(
        unavailable,
        Unavailable::DenyInsideWrite {
            configured: denied.clone(),
            overlapping: denied,
            root: extra,
        }
    );
    assert_eq!(unavailable.code(), contract::ErrorCode::InvalidArguments);
}

#[cfg(target_os = "linux")]
#[test]
fn deny_through_an_aliased_write_root_is_unavailable() {
    let dir = fixture();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let real = dir.path().join("real-write");
    std::fs::create_dir_all(&real).expect("create real write");
    let alias = dir.path().join("alias-write");
    std::os::unix::fs::symlink(&real, &alias).expect("link the alias");
    let denied = real.join("secret");
    std::fs::write(&denied, "secret").expect("write secret");
    let mut settings = workspace_settings(&dir.path().join("fiber-home"));
    settings.allow_write.push(alias);
    settings.deny_read.push(denied.clone());
    let unavailable = check_available(&settings, &workspace).expect_err("overlap is unavailable");
    // The lexical roots miss the deny; the resolved write root catches it.
    assert_eq!(
        unavailable,
        Unavailable::DenyInsideWrite {
            configured: denied.clone(),
            overlapping: denied,
            root: real,
        }
    );
}

#[cfg(target_os = "linux")]
#[test]
fn resolved_target_inside_a_write_grant_is_unavailable_with_an_arrow() {
    let dir = fixture();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let grants = dir.path().join("grants");
    std::fs::create_dir_all(&grants).expect("create grants");
    let link = dir.path().join("link");
    let target = grants.join("secret");
    std::fs::write(&target, "secret").expect("write secret");
    std::os::unix::fs::symlink(&target, &link).expect("link to the target");
    let mut settings = workspace_settings(&dir.path().join("fiber-home"));
    settings.allow_write.push(grants.clone());
    settings.deny_read.push(link.clone());
    let unavailable = check_available(&settings, &workspace).expect_err("overlap is unavailable");
    // Only the resolved target overlaps, so the notice carries the arrow.
    assert_eq!(
        unavailable,
        Unavailable::DenyInsideWrite {
            configured: link.clone(),
            overlapping: target.clone(),
            root: grants.clone(),
        }
    );
    assert_eq!(unavailable.code(), contract::ErrorCode::InvalidArguments);
    let notice = unavailable.to_string();
    assert!(notice.contains(&*link.to_string_lossy()), "names {notice}");
    assert!(
        notice.contains(&*target.to_string_lossy()),
        "resolves {notice}"
    );
    assert!(notice.contains('\u{2192}'), "arrows in {notice}");
    assert!(
        notice.contains(&*grants.to_string_lossy()),
        "grants in {notice}"
    );
}

/// A workspace inside `credentials/` overlaps the built-in deny from the
/// other side: the write grant sits inside the denied path.
#[cfg(target_os = "linux")]
#[test]
fn writable_root_inside_credentials_is_unavailable() {
    let dir = fixture();
    let fiber_home = dir.path().join("fiber-home");
    let credentials = fiber_home.join("credentials");
    let workspace = credentials.join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let settings = workspace_settings(&fiber_home);
    let unavailable = check_available(&settings, &workspace).expect_err("overlap is unavailable");
    assert_eq!(
        unavailable,
        Unavailable::DenyInsideWrite {
            configured: credentials.clone(),
            overlapping: credentials.clone(),
            root: workspace.clone(),
        }
    );
    assert_eq!(unavailable.code(), contract::ErrorCode::InvalidArguments);
    let notice = unavailable.to_string();
    assert!(
        notice.contains(&*credentials.to_string_lossy()),
        "names {notice}"
    );
    assert!(
        notice.contains(&*workspace.to_string_lossy()),
        "names {notice}"
    );
    assert!(
        !notice.contains("sandbox.deny_read"),
        "credential paths are no deny_read attribution in {notice}"
    );
    assert!(!notice.contains('\u{2192}'), "no target in {notice}");
}

/// An `allow_write` grant inside a denied staging directory is refused,
/// like a deny inside a grant.
#[cfg(target_os = "linux")]
#[test]
fn allow_write_inside_deny_read_is_unavailable() {
    let dir = fixture();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let staging = dir.path().join("fiber-home/cache/extension-fetch");
    let grant = staging.join("scratch");
    std::fs::create_dir_all(&grant).expect("create grant");
    let mut settings = workspace_settings(&dir.path().join("fiber-home"));
    settings.allow_write.push(grant.clone());
    settings.deny_read.push(staging.clone());
    let unavailable = check_available(&settings, &workspace).expect_err("overlap is unavailable");
    assert_eq!(
        unavailable,
        Unavailable::DenyInsideWrite {
            configured: staging.clone(),
            overlapping: staging,
            root: grant,
        }
    );
    assert_eq!(unavailable.code(), contract::ErrorCode::InvalidArguments);
}

/// A deny whose resolved target holds the write grant is refused with the
/// arrow, though the deny's own spelling overlaps nothing.
#[cfg(target_os = "linux")]
#[test]
fn write_grant_inside_a_resolved_deny_target_is_unavailable_with_an_arrow() {
    let dir = fixture();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let outer = dir.path().join("outer");
    let grant = outer.join("grant");
    std::fs::create_dir_all(&grant).expect("create grant");
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&outer, &link).expect("link to the outer");
    let mut settings = workspace_settings(&dir.path().join("fiber-home"));
    settings.allow_write.push(grant.clone());
    settings.deny_read.push(link.clone());
    let unavailable = check_available(&settings, &workspace).expect_err("overlap is unavailable");
    assert_eq!(
        unavailable,
        Unavailable::DenyInsideWrite {
            configured: link,
            overlapping: outer,
            root: grant,
        }
    );
    assert!(unavailable.to_string().contains('\u{2192}'));
}

/// A write grant that reaches the denied path only through a symlink is
/// refused by its resolved root.
#[cfg(target_os = "linux")]
#[test]
fn aliased_write_root_inside_a_deny_is_unavailable() {
    let dir = fixture();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let denied = dir.path().join("denied");
    let real = denied.join("real");
    std::fs::create_dir_all(&real).expect("create real");
    let alias = dir.path().join("alias-write");
    std::os::unix::fs::symlink(&real, &alias).expect("link the alias");
    let mut settings = workspace_settings(&dir.path().join("fiber-home"));
    settings.allow_write.push(alias);
    settings.deny_read.push(denied.clone());
    let unavailable = check_available(&settings, &workspace).expect_err("overlap is unavailable");
    // The lexical alias misses the deny; the resolved root sits inside it.
    assert_eq!(
        unavailable,
        Unavailable::DenyInsideWrite {
            configured: denied.clone(),
            overlapping: denied,
            root: real,
        }
    );
}

/// Siblings that merely share a name prefix do not overlap.
#[cfg(target_os = "linux")]
#[test]
fn sibling_write_root_beside_a_deny_is_available() {
    let dir = fixture();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let denied = dir.path().join("denied");
    let grant = dir.path().join("denied-grant");
    std::fs::create_dir_all(&denied).expect("create denied");
    std::fs::create_dir_all(&grant).expect("create grant");
    let mut settings = workspace_settings(&dir.path().join("fiber-home"));
    settings.allow_write.push(grant);
    settings.deny_read.push(denied);
    check_available(&settings, &workspace).expect("siblings do not overlap");
}

#[cfg(target_os = "linux")]
#[test]
fn an_unresolved_write_root_is_unavailable() {
    let dir = fixture();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let missing = dir.path().join("missing-write");
    let mut settings = workspace_settings(&dir.path().join("fiber-home"));
    settings.allow_write.push(missing.clone());
    let unavailable =
        check_available(&settings, &workspace).expect_err("unresolved is unavailable");
    assert_eq!(unavailable, Unavailable::UnresolvedWrite { root: missing });
    assert_eq!(unavailable.code(), contract::ErrorCode::ToolError);
}

/// A write grant of `<home>/cache` covers the extension fetch staging
/// directory, so the sandbox is unavailable, as for `credentials/`.
#[cfg(target_os = "linux")]
#[test]
fn a_write_grant_covering_the_fetch_staging_dir_is_unavailable() {
    let dir = fixture();
    let workspace = dir.path().join("workspace");
    let fiber_home = dir.path().join("fiber-home");
    let cache = fiber_home.join("cache");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    std::fs::create_dir_all(&cache).expect("create cache");
    let mut settings = workspace_settings(&fiber_home);
    settings.allow_write.push(cache.clone());
    let unavailable = check_available(&settings, &workspace).expect_err("cache grant refused");
    assert_eq!(
        unavailable,
        Unavailable::DenyInsideWrite {
            configured: config::fetch_scratch_dir(&fiber_home),
            overlapping: config::fetch_scratch_dir(&fiber_home),
            root: cache,
        }
    );
}

/// A write grant of the staging directory itself is refused the same way.
#[cfg(target_os = "linux")]
#[test]
fn a_write_grant_of_the_fetch_staging_dir_itself_is_unavailable() {
    let dir = fixture();
    let workspace = dir.path().join("workspace");
    let fiber_home = dir.path().join("fiber-home");
    let staging = config::fetch_scratch_dir(&fiber_home);
    std::fs::create_dir_all(&workspace).expect("create workspace");
    std::fs::create_dir_all(&staging).expect("create staging");
    let mut settings = workspace_settings(&fiber_home);
    settings.allow_write.push(staging.clone());
    let unavailable = check_available(&settings, &workspace).expect_err("staging grant refused");
    assert_eq!(
        unavailable,
        Unavailable::DenyInsideWrite {
            configured: staging.clone(),
            overlapping: staging.clone(),
            root: staging,
        }
    );
}

#[cfg(target_os = "linux")]
#[test]
fn denied_paths_compare_as_a_set() {
    let dir = fixture();
    let fiber_home = dir.path().join("fiber-home");
    let denied: Vec<PathBuf> = vec![dir.path().join("b"), dir.path().join("a")];
    let settings = Settings {
        enabled: true,
        allow_write: Vec::new(),
        deny_read: denied.clone(),
        fiber_home: fiber_home.clone(),
    };
    let mut expected = BTreeSet::new();
    expected.insert(fiber_home.join("credentials"));
    expected.insert(config::fetch_scratch_dir(&fiber_home));
    expected.extend(denied);
    assert_eq!(
        denied_paths(&settings).into_iter().collect::<BTreeSet<_>>(),
        expected
    );
}

/// A fixture home with one denied file and readable siblings. The workspace
/// the sandbox grants is a sibling directory: the deny never overlaps it.
#[cfg(target_os = "linux")]
struct HomeFixture {
    dir: fakes::TempDir,
    home: PathBuf,
    workspace: PathBuf,
    settings: Settings,
}

#[cfg(target_os = "linux")]
impl HomeFixture {
    fn new(deny: &[&str]) -> Self {
        let dir = fixture();
        let home = dir.path().join("home");
        let workspace = dir.path().join("workspace");
        let fiber_home = dir.path().join("fiber-home");
        ::support::private_fs::create_private_dir(&home).expect("create home");
        std::fs::create_dir_all(&workspace).expect("create workspace");
        let mut settings = workspace_settings(&fiber_home);
        settings.deny_read = deny.iter().map(|rel| dir.path().join(rel)).collect();
        Self {
            dir,
            home,
            workspace,
            settings,
        }
    }

    fn confined(&self, command: &str) -> super::super::command::Finished {
        use super::super::command::MovePolicy;
        let clock = fakes::clock::FakeClock::new();
        let cancel = fakes::CancelToken::new();
        let ran = execute_for_test(
            std::path::Path::new("/bin/sh"),
            command,
            &self.home,
            Some(Duration::from_secs(60)),
            clock.as_ref(),
            &cancel,
            &fakes::Recorder::default(),
            MovePolicy::Stay,
            None,
            None,
            None,
            &self.settings,
            &self.workspace,
            None,
        )
        .expect("a confined spawn succeeds");
        let super::super::command::Ran::Finished(finished, _) = ran else {
            panic!("a Stay call finishes in the foreground");
        };
        finished
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_denied_urandom_stays_unreadable() {
    let dir = fixture();
    let link = dir.path().join("random");
    std::os::unix::fs::symlink("/dev/urandom", &link).expect("link the device");
    for denied in [PathBuf::from("/dev/urandom"), PathBuf::from("/dev"), link] {
        let mut fixture = HomeFixture::new(&[]);
        fixture.settings.deny_read.push(denied.clone());
        assert_device_refused(&fixture, "/dev/urandom");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_sibling_of_a_denied_file_stays_readable() {
    let mut fixture = HomeFixture::new(&["home/secret"]);
    std::fs::write(fixture.home.join("secret"), "shh").expect("write secret");
    std::fs::write(fixture.home.join("sibling"), "ok").expect("write sibling");
    // Two denies prove the point of the fix: one walk must never re-grant
    // the other's denied subtree.
    fixture
        .settings
        .deny_read
        .push(fixture.dir.path().join("home/other-secret"));
    let secret = fixture.confined("cat secret");
    assert!(
        secret.status.is_some_and(|status| !status.success()),
        "the denied file stays unreadable"
    );
    let sibling = fixture.confined("cat sibling");
    assert!(sibling.status.is_some_and(|status| status.success()));
    assert!(
        matches!(sibling.output, super::super::command::Kept::Whole(ref bytes) if bytes == b"ok"),
        "the sibling stays readable"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_missing_deny_leaves_the_parents_siblings_readable() {
    let fixture = HomeFixture::new(&["home/.aws"]);
    std::fs::write(fixture.home.join("sibling"), "ok").expect("write sibling");
    // Nothing grants the missing deny point upward: only its existing
    // parent's siblings stay readable.
    let sibling = fixture.confined("cat sibling");
    assert!(sibling.status.is_some_and(|status| status.success()));
    assert!(
        matches!(sibling.output, super::super::command::Kept::Whole(ref bytes) if bytes == b"ok"),
        "the sibling stays readable past the missing deny"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_missing_deny_remains_in_the_resolved_deny_list() {
    let dir = fixture();
    let missing = dir.path().join("home/.aws/credentials");
    let mut settings = workspace_settings(&dir.path().join("fiber-home"));
    settings.deny_read.push(missing.clone());

    let resolved = super::resolve_denies(&settings).expect("a missing deny resolves");
    assert!(
        resolved
            .iter()
            .any(|deny| deny.configured.as_path() == missing),
        "the configured missing path stays in the resolved deny list"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_symlink_to_a_directory_denies_its_target_and_keeps_siblings() {
    let dir = fixture();
    let home = dir.path().join("home");
    let data = dir.path().join("data");
    let workspace = dir.path().join("workspace");
    let fiber_home = dir.path().join("fiber-home");
    for directory in [&home, &data, &workspace] {
        std::fs::create_dir_all(directory).expect("create fixture dir");
    }
    let aws = data.join("aws");
    std::fs::create_dir_all(&aws).expect("create aws");
    std::fs::write(aws.join("file"), "shh").expect("write target file");
    std::fs::write(data.join("other"), "ok").expect("write data sibling");
    std::fs::write(home.join("sibling"), "ok").expect("write home sibling");
    std::os::unix::fs::symlink(&aws, home.join(".aws")).expect("link to the directory");
    let mut settings = workspace_settings(&fiber_home);
    // The deny path traverses `.aws` as a symlink component. The resolved
    // target must stay unreadable by its real path as well as through the link.
    settings.deny_read.push(home.join(".aws/file"));
    let fixture = HomeFixture {
        dir,
        home,
        workspace,
        settings,
    };
    let target = fixture.confined("cat ../data/aws/file");
    assert!(
        target.status.is_some_and(|status| !status.success()),
        "the linked target stays unreadable"
    );
    let through_link = fixture.confined("cat .aws/file");
    assert!(
        through_link.status.is_some_and(|status| !status.success()),
        "the link itself stays unreadable"
    );
    let other = fixture.confined("cat ../data/other");
    assert!(other.status.is_some_and(|status| status.success()));
    assert!(
        matches!(other.output, super::super::command::Kept::Whole(ref bytes) if bytes == b"ok"),
        "the target's sibling stays readable"
    );
    let sibling = fixture.confined("cat sibling");
    assert!(sibling.status.is_some_and(|status| status.success()));
    assert!(
        matches!(sibling.output, super::super::command::Kept::Whole(ref bytes) if bytes == b"ok"),
        "the home sibling stays readable"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_symlink_to_a_file_denies_both_paths_and_keeps_siblings() {
    let dir = fixture();
    let home = dir.path().join("home");
    let data = dir.path().join("data");
    let workspace = dir.path().join("workspace");
    let fiber_home = dir.path().join("fiber-home");
    for directory in [&home, &data, &workspace] {
        std::fs::create_dir_all(directory).expect("create fixture dir");
    }
    let secret = b"shh-file-secret";
    std::fs::write(data.join("secret"), secret).expect("write target file");
    std::fs::write(data.join("other"), "ok").expect("write data sibling");
    std::fs::write(home.join("sibling"), "ok").expect("write home sibling");
    std::os::unix::fs::symlink("../data/secret", home.join("link")).expect("link to the file");
    let mut settings = workspace_settings(&fiber_home);
    // The deny names the file symlink itself; the resolved target must stay
    // unreadable by its real path as well as through the link.
    settings.deny_read.push(home.join("link"));
    let fixture = HomeFixture {
        dir,
        home,
        workspace,
        settings,
    };
    for command in ["cat link", "cat ../data/secret"] {
        let denied = fixture.confined(command);
        assert!(
            denied.status.is_some_and(|status| !status.success()),
            "{command} stays unreadable"
        );
        let super::super::command::Kept::Whole(bytes) = &denied.output else {
            panic!("{command} keeps a small output whole");
        };
        assert!(
            bytes.windows(secret.len()).all(|window| window != secret),
            "{command} leaks no secret bytes"
        );
    }
    let other = fixture.confined("cat ../data/other");
    assert!(other.status.is_some_and(|status| status.success()));
    assert!(
        matches!(other.output, super::super::command::Kept::Whole(ref bytes) if bytes == b"ok"),
        "the target's sibling stays readable"
    );
    let sibling = fixture.confined("cat sibling");
    assert!(sibling.status.is_some_and(|status| status.success()));
    assert!(
        matches!(sibling.output, super::super::command::Kept::Whole(ref bytes) if bytes == b"ok"),
        "the home sibling stays readable"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_dangling_directory_link_with_a_suffix_keeps_siblings_readable() {
    use std::os::unix::fs::symlink;

    let fixture = HomeFixture::new(&["home/link/secret"]);
    symlink("missing-directory", fixture.home.join("link")).expect("dangle the directory link");
    std::fs::write(fixture.home.join("sibling"), "ok").expect("write sibling");
    let sibling = fixture.confined("cat sibling");
    assert!(sibling.status.is_some_and(|status| status.success()));
    assert!(
        matches!(sibling.output, super::super::command::Kept::Whole(ref bytes) if bytes == b"ok"),
        "the dangling deny leaves its sibling readable"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_dangling_link_created_after_setup_stays_unreadable() {
    let fixture = HomeFixture::new(&["home/link"]);
    // The link dangles at setup; its target arrives after, and the confined
    // read still cannot reach it.
    std::os::unix::fs::symlink("target", fixture.home.join("link")).expect("dangle the link");
    std::fs::write(fixture.home.join("sibling"), "ok").expect("write sibling");
    std::fs::write(fixture.home.join("target"), "shh").expect("create the target after setup");
    let target = fixture.confined("cat target");
    assert!(
        target.status.is_some_and(|status| !status.success()),
        "the late target stays unreadable"
    );
    let sibling = fixture.confined("cat sibling");
    assert!(sibling.status.is_some_and(|status| status.success()));
    assert!(
        matches!(sibling.output, super::super::command::Kept::Whole(ref bytes) if bytes == b"ok"),
        "the sibling stays readable"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_created_missing_deny_stays_unreadable_during_the_call() {
    use super::super::command::MovePolicy;
    let dir = fixture();
    let home = dir.path().join("home");
    let workspace = dir.path().join("workspace");
    let fiber_home = dir.path().join("fiber-home");
    ::support::private_fs::create_private_dir(&home).expect("create home");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    std::fs::write(home.join("sibling"), "ok").expect("write sibling");
    let mut settings = workspace_settings(&fiber_home);
    settings.deny_read.push(home.join(".aws/credentials"));
    // The handshake fifos live in the granted workspace: the confined side
    // could never open them under the denied home.
    let ready = workspace.join("ready");
    let go = workspace.join("go");
    for fifo in [&ready, &go] {
        rustix::fs::mkfifoat(
            rustix::fs::CWD,
            fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        )
        .expect("make the handshake fifo");
    }
    let script = format!(
        "echo ready > {}; read go < {}; cat .aws/credentials; echo \"secret-rc=$?\"; cat sibling",
        ready.display(),
        go.display()
    );
    // The confined command blocks on its handshake fifo; the unconfined
    // test creates the missing deny path, then releases it. Pipes, not
    // sleeps, order the two sides.
    let (tx, rx) = mpsc::channel();
    std::thread::spawn({
        let home = home.clone();
        let workspace = workspace.clone();
        move || {
            let clock = fakes::clock::FakeClock::new();
            let cancel = fakes::CancelToken::new();
            let ran = execute_for_test(
                std::path::Path::new("/bin/sh"),
                &script,
                &home,
                Some(Duration::from_secs(60)),
                clock.as_ref(),
                &cancel,
                &fakes::Recorder::default(),
                MovePolicy::Stay,
                None,
                None,
                None,
                &settings,
                &workspace,
                None,
            )
            .expect("a confined spawn succeeds");
            let super::super::command::Ran::Finished(finished, _) = ran else {
                panic!("a Stay call finishes in the foreground");
            };
            let _sent = tx.send(finished);
        }
    });
    // `ready` opens only once the confined side writes; `go` opens only
    // once it reads, so the secret lands between the two.
    let mut ready = std::fs::File::open(&ready).expect("the confined side signals ready");
    {
        use std::io::BufRead as _;
        let mut line = String::new();
        std::io::BufReader::new(&mut ready)
            .read_line(&mut line)
            .expect("read the ready line");
        assert_eq!(line.trim(), "ready");
    }
    let aws = home.join(".aws");
    std::fs::create_dir_all(&aws).expect("create the missing deny parent");
    std::fs::write(aws.join("credentials"), "shh").expect("create the missing deny file");
    std::fs::write(&go, "go\n").expect("release the confined side");
    let finished = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .expect("the confined call ends within the deadline");
    let super::super::command::Kept::Whole(bytes) = finished.output else {
        panic!("a small output stays whole");
    };
    let text = String::from_utf8(bytes).expect("the output is text");
    assert!(
        text.contains("secret-rc=1"),
        "the created deny stays unreadable: {text}"
    );
    assert!(text.ends_with("ok"), "the sibling stays readable: {text}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_symlink_loop_makes_the_sandbox_unavailable() {
    let dir = fixture();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    std::os::unix::fs::symlink("b", &a).expect("link a to b");
    std::os::unix::fs::symlink("a", &b).expect("link b to a");
    let mut settings = workspace_settings(&dir.path().join("fiber-home"));
    settings.deny_read.push(a.clone());
    let unavailable = check_available(&settings, &workspace).expect_err("a loop is unavailable");
    assert_eq!(unavailable, Unavailable::UnresolvableDeny { configured: a });
    assert_eq!(unavailable.code(), contract::ErrorCode::ToolError);
}

/// Resolving a denied link through its parent alias twice reaches the true
/// target, and the confined policy denies both spellings.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_repeated_parent_link_resolves_and_stays_unreadable() {
    use super::super::command::MovePolicy;
    use std::os::unix::fs::symlink;

    let dir = fixture();
    let parent = dir.path().join("parent");
    let parent_link = dir.path().join("parent-link");
    let workspace = dir.path().join("workspace");
    let fiber_home = dir.path().join("fiber-home");
    std::fs::create_dir_all(parent.join("a")).expect("create source directory");
    std::fs::create_dir_all(parent.join("b")).expect("create target directory");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let target = parent.join("b/secret");
    std::fs::write(&target, "secret").expect("write true target");
    let canonical_target = std::fs::canonicalize(&target).expect("canonicalize true target");
    symlink(&parent, &parent_link).expect("create parent alias");
    let denied = parent.join("a/secret");
    symlink(parent_link.join("b/secret"), &denied).expect("link through parent alias");

    assert_eq!(
        super::resolve_target(&parent_link.join("a/secret")),
        Ok(Some(canonical_target)),
        "the second parent-alias traversal reaches the true target"
    );
    let mut settings = workspace_settings(&fiber_home);
    settings.deny_read.push(parent_link.join("a/secret"));
    check_available(&settings, &workspace).expect("the deny resolves without a false loop");

    let command = "if cat ../parent-link/a/secret >/dev/null 2>&1; then echo link-readable; else echo link-denied; fi; if cat b/secret >/dev/null 2>&1; then echo target-readable; else echo target-denied; fi";
    let clock = fakes::clock::FakeClock::new();
    let cancel = fakes::CancelToken::new();
    let ran = {
        #[cfg(target_os = "linux")]
        {
            execute_for_test(
                Path::new("/bin/sh"),
                command,
                &parent,
                Some(Duration::from_secs(60)),
                clock.as_ref(),
                &cancel,
                &fakes::Recorder::default(),
                MovePolicy::Stay,
                None,
                None,
                None,
                &settings,
                &workspace,
                None,
            )
            .expect("confined command starts")
        }
        #[cfg(target_os = "macos")]
        {
            let prepared = super::prepare(&settings, &workspace, None).expect("profile builds");
            execute_confined_for_test(
                Path::new("/bin/sh"),
                command,
                &parent,
                Some(Duration::from_secs(60)),
                clock.as_ref(),
                &cancel,
                &fakes::Recorder::default(),
                MovePolicy::Stay,
                None,
                None,
                None,
                support::group::alive,
                Path::new("ps"),
                &prepared.profile,
                &prepared.bindings,
            )
            .expect("confined command starts")
        }
    };
    let super::super::command::Ran::Finished(finished, _) = ran else {
        panic!("the foreground command finishes");
    };
    assert!(
        finished.status.is_some_and(|status| status.success()),
        "the readability probes complete: {:?}",
        finished.status
    );
    assert!(
        matches!(finished.output, super::super::command::Kept::Whole(ref bytes) if bytes == b"link-denied\ntarget-denied\n"),
        "both the configured link and true target stay unreadable"
    );
}

/// Git before 2.50, as Linux distributions build it, reads /dev/urandom to
/// name its temporary files, so a confined call reads that device.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_confined_read_of_urandom_succeeds() {
    use super::super::command::MovePolicy;

    let dir = fixture();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let settings = workspace_settings(&dir.path().join("fiber-home"));
    let command = "head -c 1 /dev/urandom >/dev/null";
    let clock = fakes::clock::FakeClock::new();
    let cancel = fakes::CancelToken::new();
    let ran = {
        #[cfg(target_os = "linux")]
        {
            execute_for_test(
                Path::new("/bin/sh"),
                command,
                &workspace,
                Some(Duration::from_secs(60)),
                clock.as_ref(),
                &cancel,
                &fakes::Recorder::default(),
                MovePolicy::Stay,
                None,
                None,
                None,
                &settings,
                &workspace,
                None,
            )
            .expect("confined command starts")
        }
        #[cfg(target_os = "macos")]
        {
            let prepared = super::prepare(&settings, &workspace, None).expect("profile builds");
            execute_confined_for_test(
                Path::new("/bin/sh"),
                command,
                &workspace,
                Some(Duration::from_secs(60)),
                clock.as_ref(),
                &cancel,
                &fakes::Recorder::default(),
                MovePolicy::Stay,
                None,
                None,
                None,
                support::group::alive,
                Path::new("ps"),
                &prepared.profile,
                &prepared.bindings,
            )
            .expect("confined command starts")
        }
    };
    let super::super::command::Ran::Finished(finished, _) = ran else {
        panic!("the foreground command finishes");
    };
    let super::super::command::Kept::Whole(bytes) = finished.output else {
        panic!("a silent command keeps output whole");
    };
    assert!(
        finished.status.is_some_and(|status| status.success()),
        "a confined read of /dev/urandom succeeds: {}",
        String::from_utf8_lossy(&bytes)
    );
}

/// Git opens /dev/null read-write on the commit path, so the Linux profile
/// grants exactly the device literal with read and write only: a confined
/// commit succeeds, /dev/null stays usable both ways, and no sibling
/// device becomes writable (writes are never granted outside the profile's
/// roots; /dev/null is a sink, so its grant carries no information).
#[cfg(target_os = "linux")]
fn assert_device_refused(fixture: &HomeFixture, device: &str) {
    let read = fixture.confined(&format!("head -c 1 {device}"));
    assert!(
        read.status.is_some_and(|status| !status.success()),
        "reading {device} must be refused"
    );
    let super::super::command::Kept::Whole(bytes) = read.output else {
        panic!("a one-byte device read keeps output whole");
    };
    let output = String::from_utf8_lossy(&bytes);
    assert!(
        output.contains("Permission denied"),
        "the refusal is reported: {output}"
    );
    assert!(!bytes.contains(&0), "no NUL device byte reaches output");
    let null = fixture.confined("cat /dev/null");
    assert!(
        null.status.is_some_and(|status| status.success()),
        "/dev/null stays readable"
    );
}

/// The `shell` definition tells the model this (`docs/sandbox.md`, "On both
/// platforms"): opening `/dev/ptmx` is how a new pseudo-terminal is made.
#[cfg(target_os = "linux")]
#[test]
fn a_confined_command_cannot_open_a_new_pseudo_terminal() {
    let fixture = HomeFixture::new(&[]);
    let opened = fixture.confined("exec 3<>/dev/ptmx");
    assert!(
        opened.status.is_some_and(|status| !status.success()),
        "opening a new pseudo-terminal must be refused"
    );
    let super::super::command::Kept::Whole(bytes) = opened.output else {
        panic!("a refused open keeps its output whole");
    };
    let output = String::from_utf8_lossy(&bytes);
    assert!(
        output.contains("Permission denied"),
        "the refusal is reported: {output}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_prepare_builds_a_landlock_policy() {
    let dir = fixture();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let settings = workspace_settings(&dir.path().join("fiber-home"));
    let prepared = super::prepare(&settings, &workspace, None).expect("prepare policy");
    assert!(prepared.ruleset.is_some(), "Landlock ruleset is installed");
    assert!(!prepared.program.is_empty(), "seccomp policy is compiled");
}

#[cfg(target_os = "linux")]
#[test]
fn a_confined_read_of_another_device_is_refused() {
    let fixture = HomeFixture::new(&[]);
    assert_device_refused(&fixture, "/dev/zero");
}

#[cfg(target_os = "linux")]
#[test]
fn a_confined_allow_write_of_dev_grants_no_device() {
    let mut fixture = HomeFixture::new(&[]);
    fixture.settings.allow_write.push(PathBuf::from("/dev"));
    assert_device_refused(&fixture, "/dev/zero");
}

#[cfg(target_os = "linux")]
#[test]
fn a_confined_allow_write_beneath_dev_grants_no_device() {
    let mut fixture = HomeFixture::new(&[]);
    fixture
        .settings
        .allow_write
        .push(PathBuf::from("/dev/zero"));
    assert_device_refused(&fixture, "/dev/zero");
}

#[cfg(target_os = "linux")]
#[allow(clippy::print_stderr, reason = "a skipped test states why")]
#[test]
fn a_confined_truncate_reaches_only_the_writable_roots() {
    use landlock::{Access as _, Compatible as _, RulesetAttr as _};
    let required =
        || landlock::Ruleset::default().set_compatibility(landlock::CompatLevel::HardRequirement);
    // The sandbox's floor. A blocked syscall or a failed create fails here,
    // so neither reads as an old kernel.
    required()
        .handle_access(landlock::AccessFs::from_all(landlock::ABI::V2))
        .and_then(|ruleset| ruleset.create())
        .expect("Landlock ABI 2 ruleset");
    // Handling a right only compares it with the kernel's ABI.
    if required()
        .handle_access(landlock::AccessFs::Truncate)
        .is_err()
    {
        eprintln!("skipped: Landlock below ABI 3 cannot restrict truncation");
        return;
    }
    let fixture = HomeFixture::new(&[]);
    let outside = fixture.home.join("outside");
    let inside = fixture.workspace.join("inside");
    std::fs::write(&outside, "keep").expect("write outside");
    std::fs::write(&inside, "drop").expect("write inside");
    // Perl's truncate on a path is truncate(2): no open for write, which
    // the older rights already refuse.
    let truncate = |path: &Path| {
        fixture.confined(&format!(
            "perl -e 'truncate($ARGV[0], 0) or die \"$!\\n\"' '{}'",
            path.display()
        ))
    };
    let refused = truncate(&outside);
    assert!(
        refused.status.is_some_and(|status| !status.success()),
        "truncating outside the writable roots is refused"
    );
    assert_eq!(std::fs::read(&outside).expect("read outside"), b"keep");
    let allowed = truncate(&inside);
    assert!(allowed.status.is_some_and(|status| status.success()));
    assert_eq!(std::fs::read(&inside).expect("read inside"), b"");
    let null = fixture.confined(": > /dev/null");
    assert!(
        null.status.is_some_and(|status| status.success()),
        "/dev/null still takes a truncating redirect"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_confined_commit_reaches_only_the_null_device() {
    let fixture = HomeFixture::new(&[]);
    let repo = fixture.workspace.join("repo");
    std::fs::create_dir_all(&repo).expect("create repo");
    let git = |args: &[&str]| {
        let status = support::spawn::spawn(
            std::process::Command::new("git")
                .args(args)
                .current_dir(&repo),
        )
        .expect("spawn git")
        .wait()
        .expect("wait for git");
        assert!(status.success(), "{args:?}");
    };
    git(&["init", "--quiet"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("file"), "contents").expect("write file");
    git(&["add", "."]);
    let committed = fixture.confined(&format!(
        "cd {} && git commit --quiet -m base",
        repo.display()
    ));
    assert_eq!(
        committed.status.and_then(|status| status.code()),
        Some(0),
        "a confined commit succeeds"
    );
    let null = fixture.confined("echo hi > /dev/null && cat /dev/null");
    assert_eq!(
        null.status.and_then(|status| status.code()),
        Some(0),
        "/dev/null stays readable and writable"
    );
    let zero = fixture.confined("echo hi > /dev/zero");
    assert_ne!(
        zero.status.and_then(|status| status.code()),
        Some(0),
        "no sibling device becomes writable"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_permission_denied_during_deny_resolution_makes_the_sandbox_unavailable() {
    use std::os::unix::fs::PermissionsExt;

    let dir = fixture();
    let workspace = dir.path().join("workspace");
    let locked = dir.path().join("locked");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    std::fs::create_dir(&locked).expect("create locked directory");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o0))
        .expect("hide locked directory");
    let denied = locked.join("secret");
    let mut settings = workspace_settings(&dir.path().join("fiber-home"));
    settings.deny_read.push(denied.clone());

    let result = check_available(&settings, &workspace);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700))
        .expect("restore locked directory permissions");
    assert_eq!(
        result.expect_err("a permission error is not a missing path"),
        Unavailable::UnresolvableDeny { configured: denied }
    );
}

#[cfg(target_os = "linux")]
#[test]
fn forty_hops_resolve_and_forty_one_do_not() {
    use std::os::unix::fs::symlink;
    for (links, available) in [(40, true), (41, false)] {
        let dir = fixture();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("create workspace");
        let real = dir.path().join("real");
        std::fs::write(&real, "shh").expect("write the target");
        let mut next = real.clone();
        for hop in 0..links {
            let link = dir.path().join(format!("l{hop}"));
            symlink(&next, &link).expect("chain the link");
            next = link;
        }
        let target = super::resolve_target(&next);
        assert_eq!(
            target.is_ok(),
            available,
            "resolve_target accepts exactly 40 endpoint hops"
        );
        if available {
            assert_eq!(target.expect("40 hops resolve"), Some(real.clone()));
        }
        let mut settings = workspace_settings(&dir.path().join("fiber-home"));
        settings.deny_read.push(next.clone());
        let result = check_available(&settings, &workspace);
        assert_eq!(
            result.is_ok(),
            available,
            "{links} hops resolve within the budget"
        );
        if !available {
            assert_eq!(
                result.expect_err("over budget is unavailable"),
                Unavailable::UnresolvableDeny { configured: next }
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn forty_symlink_components_resolve_and_forty_one_fail() {
    use std::os::unix::fs::symlink;

    for (links, available) in [(40, true), (41, false)] {
        let dir = fixture();
        let start = dir.path().join("start");
        std::fs::create_dir(&start).expect("create start directory");
        let mut current = start.clone();
        for hop in 0..links {
            let target = dir.path().join(format!("target-{hop}"));
            std::fs::create_dir(&target).expect("create target directory");
            symlink(&target, current.join("next")).expect("link to the next directory");
            current = target;
        }
        let mut path = start;
        for _ in 0..links {
            path.push("next");
        }

        let result = super::resolve_target(&path);

        assert_eq!(
            result.is_ok(),
            available,
            "resolve_target accepts exactly 40 symlink components"
        );
        if available {
            assert_eq!(result.expect("40 components resolve"), Some(current));
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn open_nofollow_never_resolves_a_symlink() {
    use std::os::unix::fs::symlink;
    use std::os::unix::io::AsFd as _;
    let dir = fixture();
    let file = dir.path().join("file");
    std::fs::write(&file, "data").expect("write the file");
    let link = dir.path().join("link");
    symlink(&file, &link).expect("link to the file");
    // `O_PATH` opens the link itself without resolving it: the descriptor
    // names the link's inode, never the target's.
    let fd = super::open_nofollow(&link).expect("a link opens as a link");
    let opened = rustix::fs::fstat(rustix::fd::AsFd::as_fd(&fd)).expect("stat the descriptor");
    let link_meta = rustix::fs::lstat(&link).expect("stat the link");
    let file_meta = rustix::fs::stat(&file).expect("stat the target");
    assert_eq!(opened.st_ino, link_meta.st_ino);
    assert_ne!(opened.st_ino, file_meta.st_ino);
    let sub = dir.path().join("sub");
    std::fs::create_dir_all(&sub).expect("create the dir");
    for path in [&file, &sub] {
        let fd = super::open_nofollow(path).expect("a real entry opens");
        // Dropping `O_CLOEXEC` clears the flag: the check below kills it.
        let flags = rustix::io::fcntl_getfd(fd.as_fd()).expect("read the descriptor flags");
        assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));
    }
    // Dropping `O_PATH` lets reads through: this read must fail.
    let fd = super::open_nofollow(&file).expect("a real file opens");
    let mut byte = [0u8; 1];
    let result = rustix::io::read(rustix::fd::AsFd::as_fd(&fd), &mut byte);
    assert_eq!(
        result,
        Err(rustix::io::Errno::BADF),
        "an O_PATH descriptor never reads"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn errno_of_names_the_syscall_errno() {
    assert_eq!(
        super::errno_of(&std::io::Error::from_raw_os_error(libc::EPERM)),
        libc::EPERM
    );
    // An error with no operating-system cause falls back to EIO.
    assert_eq!(super::errno_of(&std::fmt::Error), libc::EIO);
}

#[cfg(target_os = "linux")]
#[test]
fn setup_error_maps_each_case_to_its_code() {
    use super::SetupError;
    // An unavailable policy keeps its own code: off is a tool error,
    // while a deny inside a writable grant is a bad configuration. A
    // mutant replacing the delegation with one fixed code fails one side.
    let off = SetupError::Unavailable(Unavailable::Off);
    assert_eq!(off.code(), contract::ErrorCode::ToolError);
    let overlap = SetupError::Unavailable(Unavailable::DenyInsideWrite {
        configured: PathBuf::from("/work/secret"),
        overlapping: PathBuf::from("/work/secret"),
        root: PathBuf::from("/work"),
    });
    assert_eq!(overlap.code(), contract::ErrorCode::InvalidArguments);
    // Every setup failure is a tool error: a mutant mapping one case
    // elsewhere fails its line below.
    let resolve = SetupError::Resolve {
        label: "the workspace",
        path: PathBuf::from("/work"),
        source: std::io::Error::from_raw_os_error(libc::ENOENT),
    };
    assert_eq!(resolve.code(), contract::ErrorCode::ToolError);
    assert!(
        resolve.to_string().contains("/work"),
        "the resolve message names the root: {resolve}"
    );
    let open = SetupError::Open {
        path: PathBuf::from("/work/grant"),
        source: std::io::Error::from_raw_os_error(libc::ENOENT),
    };
    assert_eq!(open.code(), contract::ErrorCode::ToolError);
    assert!(
        open.to_string().contains("/work/grant"),
        "the open message names the file: {open}"
    );
    let list = SetupError::List {
        path: PathBuf::from("/work/ancestor"),
        source: std::io::Error::from_raw_os_error(libc::ENOENT),
    };
    assert_eq!(list.code(), contract::ErrorCode::ToolError);
    assert!(
        list.to_string().contains("/work/ancestor"),
        "the list message names the directory: {list}"
    );
    let ruleset = SetupError::Ruleset {
        detail: "landlock failed".to_owned(),
    };
    assert_eq!(ruleset.code(), contract::ErrorCode::ToolError);
    let grant = SetupError::AddGrant {
        detail: "landlock failed".to_owned(),
    };
    assert_eq!(grant.code(), contract::ErrorCode::ToolError);
    let seccomp = SetupError::Seccomp {
        detail: "unknown architecture for seccomp".to_owned(),
    };
    assert_eq!(seccomp.code(), contract::ErrorCode::ToolError);
}

/// Walks `denied` under `root` with `clock` and returns the grant count and
/// the walk time. Fixtures pass their own root, so the count depends only
/// on the fixture; production passes `/`. Reports the time to the caller
/// but never asserts it (`docs/testing.md`, "Testing").
#[cfg(target_os = "linux")]
fn measure_read_walk(
    root: &Path,
    denied: &[PathBuf],
    clock: &dyn contract::clock::Clock,
) -> (usize, Duration) {
    let start = clock.now();
    let mut rules = Vec::new();
    for deny in denied {
        super::add_ancestor_grants(deny, denied, landlock::ABI::V2, root, &mut rules)
            .expect("a fixture walk succeeds");
    }
    let elapsed = clock.now().saturating_duration_since(start);
    (rules.len(), elapsed)
}

#[cfg(target_os = "linux")]
#[test]
fn a_fixture_walk_counts_every_grant_exactly() {
    let dir = fixture();
    let home = dir.path().join("home");
    ::support::private_fs::create_private_dir(&home).expect("create home");
    for name in ["secret", "first", "second", "third", "fourth"] {
        std::fs::write(home.join(name), name).expect("write the fixture file");
    }
    let denied = [home.join("secret")];
    let clock = fakes::clock::FakeClock::new();
    let (count, _elapsed) = measure_read_walk(dir.path(), &denied, clock.as_ref());
    // `docs/sandbox.md`, "How read denies are built" promises a read grant for every entry except
    // the one leading to the denied path; the denied path gets nothing. Here
    // that grants `home`'s four readable siblings. A mutant returning 0, 1, 2
    // or 3 fails here.
    assert_eq!(count, 4);
}

#[cfg(target_os = "linux")]
#[allow(
    clippy::print_stdout,
    reason = "the pull-request body reports this line"
)]
#[test]
fn the_owner_home_walk_reports_its_count_and_time() {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        panic!("HOME names the owner's home");
    };
    // The system clock reports the real walk time for the pull-request
    // body; nothing asserts on it (`docs/testing.md`, "Testing").
    let clock = fakes::clock::SystemClock;
    let (count, elapsed) =
        measure_read_walk(&PathBuf::from("/"), &[home.join("credentials")], &clock);
    assert!(count > 1, "a home walk grants more than one rule");
    // Reported for the pull-request body, never asserted.
    println!("home sandbox walk: {count} read grants in {elapsed:?}");
}

/// A macOS fixture: an enabled sandbox with no overlap, so `prepare`
/// builds a profile. Runs only on macOS, where `sandbox-exec` ships.
#[cfg(target_os = "macos")]
struct MacosFixture {
    dir: fakes::TempDir,
    workspace: PathBuf,
    settings: Settings,
}

#[cfg(target_os = "macos")]
impl MacosFixture {
    fn new() -> Self {
        let dir = fixture();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("create workspace");
        let settings = workspace_settings(&dir.path().join("fiber-home"));
        Self {
            dir,
            workspace,
            settings,
        }
    }

    fn binding<'a>(prepared: &'a super::Prepared, name: &str) -> &'a str {
        prepared
            .bindings
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .unwrap_or_else(|| panic!("a {name} binding exists"))
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_enabled_without_overlap_is_available() {
    let fixture = MacosFixture::new();
    check_available(&fixture.settings, &fixture.workspace)
        .expect("overlap-free settings are available on macOS");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_missing_executable_reports_the_binary() {
    let fixture = MacosFixture::new();
    let missing = fixture.dir.path().join("no-sandbox-exec");
    let unavailable = check_available_with_exec(&fixture.settings, &fixture.workspace, &missing)
        .expect_err("a missing binary is unavailable");
    assert_eq!(
        unavailable,
        Unavailable::SandboxExecUnavailable {
            path: missing.clone()
        }
    );
    assert_eq!(unavailable.code(), contract::ErrorCode::ToolError);
    assert!(
        unavailable
            .to_string()
            .contains(&*missing.to_string_lossy()),
        "the notice names the binary it looked for: {unavailable}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_a_directory_as_the_executable_is_unavailable() {
    let fixture = MacosFixture::new();
    let unavailable =
        check_available_with_exec(&fixture.settings, &fixture.workspace, fixture.dir.path())
            .expect_err("a directory is not a usable binary");
    assert!(
        matches!(unavailable, Unavailable::SandboxExecUnavailable { .. }),
        "a directory reports the missing-binary case: {unavailable}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_deny_inside_write_is_unavailable_with_a_generic_label() {
    let mut fixture = MacosFixture::new();
    let denied = fixture.workspace.join("secret");
    std::fs::write(&denied, "secret").expect("write secret");
    fixture.settings.deny_read.push(denied.clone());
    let unavailable = check_available(&fixture.settings, &fixture.workspace).expect_err("overlap");
    assert_eq!(
        unavailable,
        Unavailable::DenyInsideWrite {
            configured: denied.clone(),
            overlapping: denied.clone(),
            root: fixture.workspace.clone(),
        }
    );
    assert_eq!(unavailable.code(), contract::ErrorCode::InvalidArguments);
    let notice = unavailable.to_string();
    assert!(
        notice.contains("sandbox read-deny path"),
        "the label names no source: {notice}"
    );
    assert!(
        !notice.contains("sandbox.deny_read"),
        "a credential path gets no deny_read attribution: {notice}"
    );
    assert!(
        notice.contains(&*denied.to_string_lossy()),
        "the notice names the configured path: {notice}"
    );
    assert!(
        notice.contains(&*fixture.workspace.to_string_lossy()),
        "the notice names the writable root: {notice}"
    );
    assert!(!notice.contains('\u{2192}'), "no target in {notice}");
}

/// The actual wrapper rejects an invalid profile before the user program
/// runs: no marker line is observed, so the call fails closed with the
/// wrapper's diagnostic instead of a normal end.
#[cfg(target_os = "macos")]
#[test]
fn macos_rejected_profile_runs_nothing_and_fails_closed() {
    use super::super::command::{MovePolicy, SandboxApply};
    let dir = fixture();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let side_effect = workspace.join("side-effect");
    let command = format!("touch {}", side_effect.display());
    let clock = fakes::clock::FakeClock::new();
    let cancel = fakes::CancelToken::new();
    let Err(error) = execute_confined_for_test(
        std::path::Path::new("/bin/sh"),
        &command,
        &workspace,
        Some(Duration::from_secs(60)),
        clock.as_ref(),
        &cancel,
        &fakes::Recorder::default(),
        MovePolicy::Stay,
        None,
        None,
        None,
        support::group::alive,
        std::path::Path::new("ps"),
        "(version 1)\n(deny bogus-operation-for-fiber-test)",
        &[],
    ) else {
        panic!("a rejected profile fails");
    };
    let apply = error
        .get_ref()
        .and_then(|error| error.downcast_ref::<SandboxApply>())
        .expect("a rejected profile maps to a sandbox-apply failure");
    assert!(
        apply.cause.contains("sandbox-exec"),
        "the cause names the wrapper: {}",
        apply.cause
    );
    assert!(
        !side_effect.exists(),
        "the user program never ran past the rejected profile"
    );
}

/// Unavailable settings never reach spawn: the pre-spawn check fails the
/// call with the overlap, and no command runs.
#[cfg(target_os = "macos")]
#[test]
fn macos_unavailable_settings_never_reach_spawn() {
    use super::super::command::{MovePolicy, SandboxApply};
    let mut fixture = MacosFixture::new();
    let missing = fixture.dir.path().join("missing-write");
    fixture.settings.allow_write.push(missing.clone());
    let clock = fakes::clock::FakeClock::new();
    let cancel = fakes::CancelToken::new();
    let Err(error) = execute_for_test(
        std::path::Path::new("/bin/sh"),
        "touch side-effect",
        &fixture.workspace,
        Some(Duration::from_secs(60)),
        clock.as_ref(),
        &cancel,
        &fakes::Recorder::default(),
        MovePolicy::Stay,
        None,
        None,
        None,
        &fixture.settings,
        &fixture.workspace,
        None,
    ) else {
        panic!("unavailable settings fail");
    };
    let apply = error
        .get_ref()
        .and_then(|error| error.downcast_ref::<SandboxApply>())
        .expect("an unavailable sandbox maps to a sandbox-apply failure");
    assert!(
        apply.cause.contains(&*missing.to_string_lossy()),
        "the cause names the unresolvable root: {}",
        apply.cause
    );
    assert!(
        !fixture.workspace.join("side-effect").exists(),
        "no command ran past the failed check"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_prepare_failure_names_the_unresolvable_root() {
    let mut fixture = MacosFixture::new();
    let missing = fixture.dir.path().join("missing-write");
    fixture.settings.allow_write.push(missing.clone());
    let error =
        prepare(&fixture.settings, &fixture.workspace, None).expect_err("no grant is missing");
    assert!(
        error.to_string().contains(&*missing.to_string_lossy()),
        "the setup error names the root: {error}"
    );
}

/// The profile carries exactly the registered submodule and worktree
/// protections, without following an unregistered nested repository.
#[cfg(target_os = "macos")]
#[test]
fn macos_profile_denies_registered_git_metadata_only() {
    let fixture = MacosFixture::new();
    let repo = fakes::git::repo("fiber-macos-registered-git");
    let module = add_registered_submodule(repo.path());
    let other = linked(repo.path(), "wt-config");
    let repo_root = std::fs::canonicalize(repo.path()).expect("repository root resolves");
    let other_root = std::fs::canonicalize(&other).expect("worktree root resolves");
    let common = std::fs::canonicalize(repo.path().join(".git")).expect("common git dir resolves");
    let pointer = std::fs::read_to_string(other.join(".git")).expect("worktree pointer reads");
    let worktree_gitdir =
        super::pointer_gitdir(&other, &pointer).expect("worktree gitdir resolves");
    std::fs::write(common.join("config.worktree"), "[core]\n").expect("write main worktree config");
    std::fs::write(worktree_gitdir.join("config.worktree"), "[core]\n")
        .expect("write linked worktree config");
    std::fs::write(module.join("config.worktree"), "[core]\n")
        .expect("write submodule worktree config");

    let unregistered = add_unregistered_git_metadata(repo.path(), &common);

    let prepared = prepare(&fixture.settings, repo.path(), None)
        .expect("profile with protected Git metadata builds");
    let paths: Vec<&str> = prepared
        .bindings
        .iter()
        .map(|(_, path)| path.as_str())
        .collect();
    let registered = [
        common.join("config.worktree"),
        worktree_gitdir.join("config.worktree"),
        module.join("config"),
        module.join("hooks"),
        module.join("config.worktree"),
        repo_root.join("submodule/.git"),
        other_root.join("submodule/.git"),
    ];
    for path in registered {
        assert!(
            paths.contains(&path.to_str().expect("path is UTF-8")),
            "Seatbelt binds registered Git metadata: {}, got {paths:?}",
            path.display()
        );
    }
    assert_unregistered_git_metadata_absent(&paths, unregistered);
    assert!(
        prepared
            .profile
            .contains("(deny file-write* (literal (param \"FIBER_GIT_PROTECTED_")
    );
    assert!(
        prepared
            .profile
            .contains("(deny file-write* (subpath (param \"FIBER_GIT_PROTECTED_")
    );
}

/// A registered submodule with missing optional metadata still gets literal
/// denies for its named paths, and profile generation handles NotFound.
#[cfg(target_os = "macos")]
#[test]
fn macos_profile_handles_missing_submodule_metadata() {
    let fixture = MacosFixture::new();
    let repo = fakes::git::repo("fiber-macos-missing-git-metadata");
    let module = add_registered_submodule(repo.path());
    let repo_root = std::fs::canonicalize(repo.path()).expect("repository root resolves");
    let common = std::fs::canonicalize(repo.path().join(".git")).expect("common git dir resolves");
    std::fs::remove_dir_all(common.join("modules")).expect("remove optional module metadata");

    let prepared = prepare(&fixture.settings, repo.path(), None)
        .expect("missing optional metadata does not abort profile generation");
    let paths: Vec<&str> = prepared
        .bindings
        .iter()
        .map(|(_, path)| path.as_str())
        .collect();
    for path in [
        repo_root.join("submodule/.git"),
        module.join("config"),
        module.join("hooks"),
        module.join("config.worktree"),
    ] {
        assert!(
            paths.contains(&path.to_str().expect("path is UTF-8")),
            "missing registered metadata still gets a deny: {}, got {paths:?}",
            path.display()
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_profile_grants_roots_denies_and_names_no_paths() {
    let dir = fixture();
    let settings = workspace_settings(dir.path());
    let repo = fakes::git::repo("fiber-macos-profile-roots");
    let secret = dir.path().join("secret");
    std::fs::write(&secret, "secret").expect("write secret");
    let mut settings = settings;
    settings.deny_read.push(secret.clone());
    let prepared = prepare(&settings, repo.path(), None).expect("a profile builds");
    let profile = &prepared.profile;
    for rule in [
        "(deny default)",
        "(allow process-exec)",
        "(allow process-fork)",
        "(allow sysctl-read)",
        "(allow file-read* (subpath \"/\"))",
        "(allow file-ioctl (regex #\"^/dev/ttys[0-9]+$\"))",
        "(deny network-outbound)",
        "(deny network-inbound)",
        "(deny network-bind)",
        "(deny system-socket)",
        "launchd",
        "/.git/config",
        "/.git/hooks",
        "/.fiber",
        "(param \"FIBER_WS\")",
        "(param \"FIBER_TMPDIR\")",
        "(param \"FIBER_TMP\")",
    ] {
        assert!(profile.contains(rule), "the profile carries {rule}");
    }
    let workspace = std::fs::canonicalize(repo.path()).expect("resolve workspace");
    let temp = std::fs::canonicalize(std::env::temp_dir()).expect("resolve temp");
    let tmp = std::fs::canonicalize("/tmp").expect("resolve /tmp");
    assert_eq!(
        MacosFixture::binding(&prepared, "FIBER_WS"),
        workspace.to_str().expect("utf8")
    );
    assert_eq!(
        MacosFixture::binding(&prepared, "FIBER_TMPDIR"),
        temp.to_str().expect("utf8")
    );
    assert_eq!(
        MacosFixture::binding(&prepared, "FIBER_TMP"),
        tmp.to_str().expect("utf8")
    );
    for dynamic in [
        workspace.to_string_lossy(),
        temp.to_string_lossy(),
        tmp.to_string_lossy(),
        secret.to_string_lossy(),
    ] {
        assert!(
            !profile.contains(dynamic.as_ref()),
            "no dynamic path text in the profile source: {dynamic}"
        );
    }
    assert!(
        prepared
            .bindings
            .iter()
            .any(|(_, value)| value == &secret.to_string_lossy()),
        "the deny travels as a binding"
    );
}

/// A quote, parentheses and a newline stay literal through `-D`: the
/// profile source never sees them and the binding carries them whole.
#[cfg(target_os = "macos")]
#[test]
fn macos_profile_denies_devices_but_keeps_null_and_pty() {
    let fixture = MacosFixture::new();
    let prepared = prepare(&fixture.settings, &fixture.workspace, None).expect("profile builds");
    let profile = &prepared.profile;
    let wide = profile
        .find("(allow file-read* (subpath \"/\"))")
        .expect("wide read");
    let deny = profile
        .find("(deny file-read* file-write* (regex #\"^/dev/\"))")
        .expect("device deny");
    let null = profile
        .find("(allow file-read* file-write* (literal \"/dev/null\"))")
        .expect("null reallow");
    let urandom = profile
        .find("(allow file-read* (literal \"/dev/urandom\"))")
        .expect("urandom read reallow");
    assert!(deny < urandom, "the device deny precedes the urandom read");
    let pty = profile
        .find("(allow file-ioctl (regex #\"^/dev/ttys[0-9]+$\"))")
        .expect("pty ioctl reallow");
    assert!(
        wide < deny && deny < null && null < pty,
        "device deny precedes narrow exceptions"
    );
    let dev_workspace = prepare(&fixture.settings, Path::new("/dev"), None)
        .expect("the device-root profile builds");
    assert!(
        !dev_workspace
            .profile
            .contains(r#"(allow file-write* (subpath (param "FIBER_WS")))"#),
        "a /dev workspace receives no write grant"
    );
    assert!(
        !dev_workspace
            .profile
            .contains(r#"(allow file-write* (subpath (param "FIBER_GITDIR")))"#),
        "git roots beneath a /dev workspace receive no write grant"
    );
    assert!(
        !profile.lines().any(|line| line.contains("ttys")
            && (line.contains("file-read*") || line.contains("file-write*"))),
        "tty paths receive no read or write grant"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_profile_keeps_hostile_paths_literal() {
    let mut fixture = MacosFixture::new();
    let hostile = fixture.dir.path().join("we'ird (dir)");
    std::fs::create_dir_all(&hostile).expect("create hostile dir");
    let newline = fixture.dir.path().join("line\nbreak");
    std::fs::create_dir_all(&newline).expect("create newline dir");
    fixture.settings.allow_write.push(hostile.clone());
    fixture.settings.deny_read.push(newline.clone());
    let prepared = prepare(&fixture.settings, &fixture.workspace, None).expect("a profile builds");
    for dynamic in ["we'ird (dir)", "line\nbreak"] {
        assert!(
            !prepared.profile.contains(dynamic),
            "hostile text never reaches the profile source"
        );
    }
    for expected in [&hostile, &newline] {
        assert!(
            prepared
                .bindings
                .iter()
                .any(|(_, value)| Path::new(value) == expected),
            "the binding carries {} whole",
            expected.display()
        );
    }
}

/// A symlink deny binds both spellings: the lexical path and the resolved
/// target the sandbox judges the access by.
#[cfg(target_os = "macos")]
#[test]
fn macos_profile_denies_a_link_and_its_target() {
    use std::os::unix::fs::symlink;
    let mut fixture = MacosFixture::new();
    let target = fixture.dir.path().join("target");
    std::fs::write(&target, "shh").expect("write target");
    let link = fixture.dir.path().join("link");
    symlink(&target, &link).expect("link to the target");
    fixture.settings.deny_read.push(link.clone());
    let prepared = prepare(&fixture.settings, &fixture.workspace, None).expect("a profile builds");
    for expected in [&link, &target] {
        assert!(
            prepared
                .bindings
                .iter()
                .any(|(_, value)| Path::new(value) == expected),
            "the deny binds {}",
            expected.display()
        );
    }
}

/// A checkout's `.git` directory grants commits while its config and hooks
/// stay denied.
#[cfg(target_os = "macos")]
#[test]
fn macos_profile_protects_a_checkout_gitdir() {
    let repo = fakes::git::repo("fiber-macos-checkout-gitdir");
    let dir = fixture();
    let settings = workspace_settings(dir.path());
    let prepared = prepare(&settings, repo.path(), None).expect("a profile builds");
    let resolved = std::fs::canonicalize(repo.path()).expect("resolve workspace");
    let gitdir = resolved.join(".git");
    assert_eq!(
        MacosFixture::binding(&prepared, "FIBER_GITDIR"),
        gitdir.to_str().expect("utf8")
    );
    assert_eq!(
        MacosFixture::binding(&prepared, "FIBER_COMMONDIR"),
        gitdir.to_str().expect("utf8")
    );
}

/// A worktree's `.git` file denies the pointer while the outside gitdir and
/// the shared objects, refs and logs stay writable for commits.
#[cfg(target_os = "macos")]
#[test]
fn macos_profile_follows_a_worktree_pointer() {
    let fixture = MacosFixture::new();
    let gitdir = fixture.dir.path().join("real-gitdir");
    std::fs::create_dir_all(&gitdir).expect("create gitdir");
    std::fs::write(gitdir.join("commondir"), "../common").expect("write commondir");
    std::fs::write(
        gitdir.join("gitdir"),
        fixture.workspace.join(".git").to_str().unwrap(),
    )
    .expect("write the belonging back-pointer");
    let common = fixture.dir.path().join("common");
    for name in ["objects", "refs", "logs", "hooks"] {
        std::fs::create_dir_all(common.join(name)).expect("create common dir");
    }
    std::fs::write(
        fixture.workspace.join(".git"),
        format!("gitdir: {}\n", gitdir.display()),
    )
    .expect("write the worktree pointer");
    let prepared = prepare(&fixture.settings, &fixture.workspace, None).expect("a profile builds");
    let gitdir_resolved = std::fs::canonicalize(&gitdir).expect("resolve gitdir");
    let common_resolved = std::fs::canonicalize(&common).expect("resolve common");
    assert_eq!(
        MacosFixture::binding(&prepared, "FIBER_GITDIR"),
        gitdir_resolved.to_str().expect("utf8")
    );
    assert_eq!(
        MacosFixture::binding(&prepared, "FIBER_COMMONDIR"),
        common_resolved.to_str().expect("utf8")
    );
    for rule in [
        "(allow file-write* (subpath (param \"FIBER_GITDIR\")))",
        "(deny file-write* (literal (string-append (param \"FIBER_GITDIR\") \"/commondir\")))",
        "(deny file-write* (subpath (string-append (param \"FIBER_COMMONDIR\") \"/hooks\")))",
        "(deny file-write* (literal (string-append (param \"FIBER_COMMONDIR\") \"/config\")))",
        "(deny file-write* (literal (string-append (param \"FIBER_WS\") \"/.git\")))",
    ] {
        assert!(
            prepared.profile.contains(rule),
            "the profile carries {rule}"
        );
    }
}

/// A hostile `.git` pointer at the filesystem root earns no git write
/// grant: `/` is no recognized git layout, so both directories fall back to
/// the workspace-local `.git` the workspace grant already covers.
#[cfg(target_os = "macos")]
#[test]
fn macos_absolute_git_pointer_at_root_grants_neither() {
    let fixture = MacosFixture::new();
    std::fs::write(fixture.workspace.join(".git"), "gitdir: /\n").expect("write hostile pointer");
    let prepared = prepare(&fixture.settings, &fixture.workspace, None).expect("a profile builds");
    let workspace = std::fs::canonicalize(&fixture.workspace).expect("resolve workspace");
    let fallback = workspace.join(".git").to_str().expect("utf8").to_owned();
    assert_eq!(
        MacosFixture::binding(&prepared, "FIBER_GITDIR"),
        fallback,
        "an unverified gitdir falls back inside the workspace"
    );
    assert_eq!(
        MacosFixture::binding(&prepared, "FIBER_COMMONDIR"),
        fallback,
        "an unverified common dir falls back inside the workspace"
    );
    for (_, value) in &prepared.bindings {
        assert!(
            !["/", "/objects", "/refs", "/logs"].contains(&value.as_str()),
            "no binding names the root or its git entries: {value}"
        );
    }
}

/// A pointer at an existing directory without git entries earns no grant
/// either: only a recognized layout carries the commit paths.
#[cfg(target_os = "macos")]
#[test]
fn macos_git_pointer_at_a_non_git_dir_grants_neither() {
    let fixture = MacosFixture::new();
    let plain = fixture.dir.path().join("plain");
    std::fs::create_dir_all(&plain).expect("create plain dir");
    std::fs::write(
        fixture.workspace.join(".git"),
        format!("gitdir: {}\n", plain.display()),
    )
    .expect("write hostile pointer");
    let prepared = prepare(&fixture.settings, &fixture.workspace, None).expect("a profile builds");
    let workspace = std::fs::canonicalize(&fixture.workspace).expect("resolve workspace");
    let fallback = workspace.join(".git").to_str().expect("utf8").to_owned();
    assert_eq!(
        MacosFixture::binding(&prepared, "FIBER_GITDIR"),
        fallback,
        "a non-git dir falls back inside the workspace"
    );
    assert_eq!(
        MacosFixture::binding(&prepared, "FIBER_COMMONDIR"),
        fallback,
        "a non-git common dir falls back inside the workspace"
    );
    assert!(
        prepared
            .bindings
            .iter()
            .all(|(_, value)| value != &plain.to_string_lossy()),
        "the plain dir earns no binding"
    );
}

/// A valid gitdir whose `commondir` points at `/` still grants neither: the
/// common directory is validated as a recognized layout too.
#[cfg(target_os = "macos")]
#[test]
fn macos_git_pointer_with_root_commondir_grants_neither() {
    let fixture = MacosFixture::new();
    let gitdir = fixture.dir.path().join("real-gitdir");
    std::fs::create_dir_all(&gitdir).expect("create gitdir");
    std::fs::write(gitdir.join("commondir"), "/\n").expect("write hostile commondir");
    std::fs::write(
        fixture.workspace.join(".git"),
        format!("gitdir: {}\n", gitdir.display()),
    )
    .expect("write the worktree pointer");
    let prepared = prepare(&fixture.settings, &fixture.workspace, None).expect("a profile builds");
    let workspace = std::fs::canonicalize(&fixture.workspace).expect("resolve workspace");
    let fallback = workspace.join(".git").to_str().expect("utf8").to_owned();
    assert_eq!(
        MacosFixture::binding(&prepared, "FIBER_GITDIR"),
        fallback,
        "an unverified common dir pulls the gitdir back inside the workspace"
    );
    assert_eq!(
        MacosFixture::binding(&prepared, "FIBER_COMMONDIR"),
        fallback,
        "an unverified common dir falls back inside the workspace"
    );
    for (_, value) in &prepared.bindings {
        assert!(
            !["/", "/objects", "/refs", "/logs"].contains(&value.as_str()),
            "no binding names the root or its git entries: {value}"
        );
    }
}

/// The wrapper prints the marker before the user program; the strip
/// adapter removes exactly that first line, even when the user program
/// echoes the marker text afterwards (`docs/sandbox.md`, "On macOS": the
/// marker line precedes the user program, and the reader strips exactly
/// that first line).
#[cfg(target_os = "macos")]
#[test]
fn macos_marker_wrap_then_strip_is_byte_identical() {
    use std::io::Read as _;
    let token = marker_token();
    let user = "user output\nFIBER_SANDBOX_CONFINED echoed\ntrailing\n";
    let wrapped = wrap_command("ignored", &token);
    assert!(
        wrapped.starts_with(&format!(
            "printf '%s\\n' 'FIBER_SANDBOX_CONFINED {token}'; "
        )),
        "the marker runs first: {wrapped}"
    );
    let watch = std::sync::Arc::new(MarkerWatch::new(&token));
    let output = format!("FIBER_SANDBOX_CONFINED {token}\n{user}");
    let mut strip = StripMarker::new(std::io::Cursor::new(output.into_bytes()), watch.clone());
    let mut kept = Vec::new();
    strip.read_to_end(&mut kept).expect("strip reads");
    assert!(watch.observed(), "the marker is recognized");
    assert_eq!(kept, user.as_bytes(), "user output stays byte-identical");
}

/// A pty translates the marker's newline to carriage-return newline; the
/// adapter still recognizes it and passes the rest through untouched.
#[cfg(target_os = "macos")]
#[test]
fn macos_marker_strip_tolerates_a_pty_carriage_return() {
    use std::io::Read as _;
    let token = marker_token();
    let watch = std::sync::Arc::new(MarkerWatch::new(&token));
    let output = format!("FIBER_SANDBOX_CONFINED {token}\r\nuser\n");
    let mut strip = StripMarker::new(std::io::Cursor::new(output.into_bytes()), watch.clone());
    let mut kept = Vec::new();
    strip.read_to_end(&mut kept).expect("strip reads");
    assert!(watch.observed(), "the carriage-return marker is recognized");
    assert_eq!(kept, b"user\n");
}

/// Observing the marker wakes the parked drive loop: a quiet call offers
/// no later output to wake on, so the observation itself must wake the
/// loop (`docs/sandbox.md`, "On macOS": no move before the marker is
/// observed). The test asserts delivery, not a count; the observable
/// transfer timing is pinned by
/// `macos_confined_quiet_call_hands_off_right_after_its_marker`.
#[cfg(target_os = "macos")]
#[test]
fn macos_marker_observation_wakes_the_parked_loop() {
    let token = marker_token();
    let watch = MarkerWatch::new(&token);
    let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let delivered = fired.clone();
    watch.set_wake(std::sync::Arc::new(move || {
        delivered.store(true, std::sync::atomic::Ordering::SeqCst);
    }));
    assert!(
        watch.check(format!("FIBER_SANDBOX_CONFINED {token}").as_bytes()),
        "the marker is recognized"
    );
    assert!(
        fired.load(std::sync::atomic::Ordering::SeqCst),
        "the first observation wakes the loop"
    );
    assert!(
        !watch.check(b"something else"),
        "a later line is not the marker"
    );
    assert!(watch.observed(), "the marker stays observed");
}

/// Without the marker the adapter drains what the wrapper wrote and reports
/// a miss, so the call fails closed with the wrapper's own bytes as cause.
#[cfg(target_os = "macos")]
#[test]
fn macos_missing_marker_drains_as_a_miss() {
    use std::io::Read as _;
    let token = marker_token();
    let watch = std::sync::Arc::new(MarkerWatch::new(&token));
    let diagnostic = "sandbox-exec: unbound variable: bogus\n\nBacktrace: <input>\n";
    let mut strip = StripMarker::new(
        std::io::Cursor::new(diagnostic.as_bytes().to_vec()),
        watch.clone(),
    );
    let mut kept = Vec::new();
    strip.read_to_end(&mut kept).expect("strip reads");
    assert!(!watch.observed(), "no marker means no confinement");
    assert_eq!(
        kept,
        diagnostic.as_bytes(),
        "the diagnostic drains for the cause"
    );
    let cause = apply_cause(&watch, None);
    assert!(
        cause.contains("sandbox-exec: unbound variable: bogus"),
        "the cause names Seatbelt's diagnostic: {cause}"
    );
}

/// A marker that arrives alone in the first reads is not end-of-file: the
/// reader must wait for the user bytes behind it, never close the pipe
/// while the command still runs.
#[cfg(target_os = "macos")]
#[test]
fn macos_marker_arriving_alone_is_not_end_of_file() {
    use std::io::Read as _;
    struct Ones {
        data: Vec<u8>,
        pos: usize,
    }
    impl std::io::Read for Ones {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.data.len() || buf.is_empty() {
                return Ok(0);
            }
            buf[0] = self.data[self.pos];
            self.pos += 1;
            Ok(1)
        }
    }
    let token = marker_token();
    let watch = std::sync::Arc::new(MarkerWatch::new(&token));
    let mut bytes = format!("FIBER_SANDBOX_CONFINED {token}\n").into_bytes();
    bytes.extend_from_slice(b"user\n");
    let mut strip = StripMarker::new(
        Ones {
            data: bytes,
            pos: 0,
        },
        watch.clone(),
    );
    let mut kept = Vec::new();
    strip.read_to_end(&mut kept).expect("strip reads");
    assert!(watch.observed(), "the split marker is recognized");
    assert_eq!(kept, b"user\n", "the reader waits past a lone marker");
}

/// A first line without a newline past the stash budget fails closed too.
/// The expected marker is fixed and short, so such a line is never the
/// marker; the budget only bounds the buffering. At, just below and just
/// above the edge the call fails closed identically, and the stream stays
/// byte-identical: the boundary must neither lose nor duplicate a byte.
#[cfg(target_os = "macos")]
#[test]
fn macos_a_line_past_the_stash_budget_is_a_miss() {
    use std::io::Read as _;
    /// Yields at most `chunk` bytes per read, so the stash crosses the
    /// budget mid-prefix instead of in one read.
    struct Chunks {
        data: Vec<u8>,
        pos: usize,
        chunk: usize,
    }
    impl std::io::Read for Chunks {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            let end = (self.pos + self.chunk)
                .min(self.data.len())
                .min(self.pos + buf.len());
            let count = end - self.pos;
            buf[..count].copy_from_slice(&self.data[self.pos..end]);
            self.pos = end;
            Ok(count)
        }
    }
    for length in [
        super::MARKER_STASH_CAP - 1,
        super::MARKER_STASH_CAP,
        super::MARKER_STASH_CAP + 1,
    ] {
        let token = marker_token();
        let watch = std::sync::Arc::new(MarkerWatch::new(&token));
        let mut bytes = vec![b'x'; length];
        bytes.extend_from_slice(b"tail\n");
        let input = bytes.clone();
        let mut strip = StripMarker::new(
            Chunks {
                data: bytes,
                pos: 0,
                chunk: 1024,
            },
            watch.clone(),
        );
        let mut kept = Vec::new();
        strip.read_to_end(&mut kept).expect("strip reads");
        assert!(
            !watch.observed(),
            "a {length}-byte first line is never the marker"
        );
        assert_eq!(
            kept, input,
            "the boundary keeps a {length}-byte prefix byte-identical"
        );
    }
}

// The protected paths across confined calls: one baseline per project,
// compare, restore and report at a call's end. The production helper is
// the only seam these tests use.

#[cfg(target_os = "linux")]
use super::protected::registry;
use super::protected::{ProtectedPaths, Report, baseline};

/// A Fiber home for the protection state, beside the fixture.
#[cfg(target_os = "linux")]
#[test]
fn recorded_git_grants_survive_a_live_commondir_retarget_and_restore_it() {
    let repo = fakes::git::repo("fiber-recorded-grants");
    let second = fakes::git::repo("fiber-foreign-grants");
    let workspace = linked(repo.path(), "linked");
    let home = protected_home(&repo);
    let handle = open_handle(&home, &workspace);
    let begin = handle
        .begin(
            &workspace,
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin records the assigned repository");
    let path = baseline_file(&home);
    let entries = baseline::read_baseline(&path).unwrap().entries;
    let pointer = std::fs::read_to_string(workspace.join(".git")).unwrap();
    let gitdir = PathBuf::from(pointer.trim().strip_prefix("gitdir: ").unwrap());
    let commondir = gitdir.join("commondir");
    let original = std::fs::read(&commondir).unwrap();
    assert!(
        entries
            .iter()
            .any(|entry| Path::new(&entry.path) == commondir)
    );
    let common = repo.path().join(".git").canonicalize().unwrap();
    for name in ["config", "hooks"] {
        assert!(
            entries
                .iter()
                .any(|entry| Path::new(&entry.path) == common.join(name))
        );
    }
    for name in ["objects", "refs", "logs"] {
        assert!(
            !entries
                .iter()
                .any(|entry| Path::new(&entry.path) == common.join(name))
        );
    }
    std::fs::write(&commondir, second.path().join(".git").to_str().unwrap()).unwrap();
    assert_eq!(
        super::recorded_git_roots(&workspace, &entries),
        vec![
            gitdir,
            common.join("objects"),
            common.join("refs"),
            common.join("logs")
        ]
    );
    let sandbox_home = fixture();
    super::prepare(
        &workspace_settings(sandbox_home.path()),
        &workspace,
        Some(&path),
    )
    .expect("prepare uses the original baseline while live identity differs");
    let mut settings = workspace_settings(sandbox_home.path());
    settings.deny_read = vec![common.join("refs/private")];
    assert!(
        super::prepare(&settings, &workspace, Some(&path)).is_err(),
        "Git write grants cannot bypass a read deny"
    );
    let report = begin.guard.finish();
    assert_eq!(std::fs::read(&commondir).unwrap(), original);
    assert_eq!(
        report.restored,
        vec![baseline::display(repo.path(), &commondir)]
    );
    assert!(report.failed.is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn retarget_after_open_refuses_begin_and_foreign_workspace_refuses_approved_write() {
    let repo = fakes::git::repo("fiber-fixed-identity");
    let second = fakes::git::repo("fiber-other-identity");
    let workspace = linked(repo.path(), "linked");
    let home = protected_home(&repo);
    let handle = open_handle(&home, &workspace);
    let pointer = std::fs::read_to_string(workspace.join(".git")).unwrap();
    let commondir =
        PathBuf::from(pointer.trim().strip_prefix("gitdir: ").unwrap()).join("commondir");
    let original = std::fs::read(&commondir).unwrap();
    std::fs::write(&commondir, second.path().join(".git").to_str().unwrap()).unwrap();
    let error = handle
        .begin(
            &workspace,
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect_err("a live retarget cannot select another baseline");
    assert!(
        error
            .message
            .contains("belongs to another project identity"),
        "{error:?}"
    );
    assert!(
        !home.join("projects").exists(),
        "refusal precedes baseline creation"
    );
    let error = handle
        .note_approved_write(second.path(), &second.path().join(".git/config"))
        .expect_err("another workspace cannot advance this baseline");
    assert!(
        error.contains("belongs to another project identity"),
        "{error}"
    );
    std::fs::write(&commondir, original).unwrap();
    assert!(
        handle
            .begin(
                &workspace,
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System
            )
            .expect("the original identity still works")
            .guard
            .finish()
            .is_empty()
    );
}

#[test]
fn begin_identity_lookup_depends_on_workspace_and_deferral() {
    for (same_workspace, deferred_identity, should_begin) in [
        (true, true, true),
        (true, false, false),
        (false, true, false),
        (false, false, false),
    ] {
        let temp = fakes::TempDir::new("fiber-protected-begin-identity-selector");
        let home = temp.path().join("home");
        let state_workspace = temp.path().join("state-workspace");
        std::fs::create_dir(&state_workspace).expect("state workspace created");
        let program = temp.path().join("no-git-program");
        let program = program.to_str().expect("program path is UTF-8");
        let dir = baseline::state_paths(
            &home,
            &state_workspace,
            program,
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("the unmarked state workspace falls back to its own identity");

        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(workspace.join(".git")).expect("Git marker created");
        let requested = if same_workspace {
            workspace.clone()
        } else {
            let other = temp.path().join("other-workspace");
            std::fs::create_dir_all(other.join(".git")).expect("other Git marker created");
            other
        };
        let handle = super::protected::ProtectedPaths::initialized_for_test(
            &home,
            &workspace,
            deferred_identity,
            dir,
        );

        // The missing program fails identity lookup before any child starts.
        let result = handle.begin(
            &requested,
            program,
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        );
        assert_eq!(
            result.is_ok(),
            should_begin,
            "same_workspace={same_workspace}, deferred_identity={deferred_identity}"
        );
        if should_begin {
            drop(result.unwrap().guard.finish());
        } else {
            let error = result.expect_err("this case must look up the marked workspace");
            assert!(error.message.contains("could not be read"), "{error:?}");
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn recorded_git_grants_require_the_workspaces_back_pointer() {
    let repo = fakes::git::repo("fiber-belonging-grants");
    let workspace = linked(repo.path(), "linked");
    let entries = baseline::snapshot(&workspace).unwrap();
    assert_eq!(super::recorded_git_roots(&workspace, &entries).len(), 4);
    let unrelated = repo.path().join("unrelated");
    std::fs::create_dir(&unrelated).unwrap();
    std::fs::copy(workspace.join(".git"), unrelated.join(".git")).unwrap();
    let mut foreign = entries.clone();
    foreign.push(baseline::snapshot_entry(&unrelated.join(".git"), "unrelated/.git").unwrap());
    assert!(super::recorded_git_roots(&unrelated, &foreign).is_empty());
    let pointer = std::fs::read_to_string(workspace.join(".git")).unwrap();
    let gitdir = PathBuf::from(pointer.trim().strip_prefix("gitdir: ").unwrap());
    std::fs::write(
        gitdir.join("gitdir"),
        unrelated.join(".git").to_str().unwrap(),
    )
    .unwrap();
    assert!(super::recorded_git_roots(&workspace, &entries).is_empty());
    std::fs::remove_file(gitdir.join("gitdir")).unwrap();
    assert!(super::recorded_git_roots(&workspace, &entries).is_empty());
    assert!(super::recorded_git_roots(repo.path(), &[]).is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn recorded_git_missing_baseline_fails_closed_and_hostile_pointers_grant_nothing() {
    let root = fixture();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let settings = workspace_settings(&root.path().join("fiber-home"));
    let missing = root.path().join("missing-baseline.json");
    assert!(super::prepare(&settings, &workspace, Some(&missing)).is_err());
    assert!(super::prepare(&settings, &workspace, None).is_ok());
    assert!(super::recorded_git_roots(&workspace, &[]).is_empty());
    for pointer in [
        "gitdir: /",
        "gitdir: ",
        "not a git pointer",
        "gitdir:",
        "gitdir: /nonexistent",
    ] {
        std::fs::write(workspace.join(".git"), pointer).unwrap();
        let entry = baseline::snapshot_entry(&workspace.join(".git"), ".git").unwrap();
        assert!(
            super::recorded_git_roots(&workspace, &[entry]).is_empty(),
            "{pointer}"
        );
    }
}

fn protected_home(dir: &fakes::TempDir) -> std::path::PathBuf {
    dir.path().join("fiber-home")
}

/// Opens the handle for `workspace`, failing the test on a setup error.
fn open_handle(
    home: &std::path::Path,
    workspace: &std::path::Path,
) -> std::sync::Arc<ProtectedPaths> {
    let (handle, startup) = ProtectedPaths::open(
        home,
        workspace,
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("open recovers");
    assert!(
        startup.is_none(),
        "a fresh project recovers nothing, got {startup:?}"
    );
    handle
}

/// The baseline file of the one project under `home`.
fn baseline_file(home: &std::path::Path) -> std::path::PathBuf {
    let projects = home.join("projects");
    let mut found = Vec::new();
    for project in std::fs::read_dir(&projects).expect("projects lists") {
        let project = project.expect("project entry reads");
        let candidate = project.path().join("protected-paths").join("baseline.json");
        if candidate.is_file() {
            found.push(candidate);
        }
    }
    assert_eq!(found.len(), 1, "one project holds one baseline");
    found.pop().expect("one baseline")
}

/// A linked worktree on a detached head at `name` under the repository.
fn linked(repo: &std::path::Path, name: &str) -> std::path::PathBuf {
    let path = repo.join(name);
    fakes::git::git(
        repo,
        &[
            "worktree",
            "add",
            "--detach",
            path.to_str().expect("path is UTF-8"),
        ],
    );
    path
}

/// Adds and commits one real gitlink so its metadata is registered with Git.
fn add_registered_submodule(repo: &std::path::Path) -> std::path::PathBuf {
    let source = fakes::git::repo("fiber-submodule-source");
    fakes::git::git(
        repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--quiet",
            "--name",
            "acme",
            source.path().to_str().expect("source path is UTF-8"),
            "submodule",
        ],
    );
    fakes::git::git(repo, &["commit", "--quiet", "-m", "register submodule"]);
    std::fs::canonicalize(repo.join(".git"))
        .expect("common git dir resolves")
        .join("modules/acme")
}

/// Adds one deliberately unregistered module and nested repository, returning
/// the paths whose absence the callers assert.
fn add_unregistered_git_metadata(repo: &Path, common: &Path) -> (PathBuf, PathBuf) {
    let unregistered_module = common.join("modules/unregistered");
    std::fs::create_dir_all(unregistered_module.join("hooks"))
        .expect("create unregistered module metadata");
    std::fs::write(unregistered_module.join("HEAD"), b"ref: refs/heads/main\n")
        .expect("write unregistered module HEAD");
    std::fs::write(unregistered_module.join("config"), b"[core]\n")
        .expect("write unregistered module config");
    let unregistered_repo = repo.join("loose");
    std::fs::create_dir_all(&unregistered_repo).expect("create unregistered nested repository");
    std::fs::write(
        unregistered_repo.join(".git"),
        format!("gitdir: {}\n", unregistered_module.display()),
    )
    .expect("write unregistered git entry");
    (
        unregistered_module.join("config"),
        unregistered_repo.join(".git"),
    )
}

/// Asserts that neither unregistered Git metadata path is protected.
fn assert_unregistered_git_metadata_absent(paths: &[&str], unregistered: (PathBuf, PathBuf)) {
    for path in [unregistered.0, unregistered.1] {
        assert!(
            !paths.contains(&path.to_str().expect("path is UTF-8")),
            "unregistered metadata is out of scope: {}, got {paths:?}",
            path.display()
        );
    }
}

#[test]
fn baseline_covers_shared_state_once_and_each_worktree_pointer_and_fiber() {
    let repo = fakes::git::repo("fiber-protected-baseline");
    let other = linked(repo.path(), "wt1");
    let home = protected_home(&repo);
    let handle = open_handle(&home, repo.path());
    let begin = handle
        .begin(
            repo.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin snapshots");
    let raw = std::fs::read_to_string(baseline_file(&home)).expect("baseline reads");
    let baseline: serde_json::Value = serde_json::from_str(&raw).expect("baseline is JSON");
    let entries = baseline
        .get("entries")
        .and_then(|entries| entries.as_array())
        .expect("baseline holds entries");
    let paths: Vec<&str> = entries
        .iter()
        .filter_map(|entry| entry.get("path").and_then(|path| path.as_str()))
        .collect();
    let main_git = std::fs::canonicalize(repo.path().join(".git")).expect("main git dir resolves");
    let other_git = std::fs::canonicalize(other.join(".git")).expect("linked git pointer resolves");
    let main_fiber = std::fs::canonicalize(repo.path())
        .expect("main worktree resolves")
        .join(".fiber");
    let other_fiber = std::fs::canonicalize(&other)
        .expect("linked worktree resolves")
        .join(".fiber");
    assert!(
        paths.iter().any(|path| path.ends_with("/config")),
        "the shared config is recorded, got {paths:?}"
    );
    assert!(
        paths.iter().any(|path| path.ends_with("/hooks")),
        "the shared hooks are recorded, got {paths:?}"
    );
    assert!(
        !paths.iter().any(|path| Path::new(path) == main_git),
        "the main checkout's own directory is never snapshotted, got {paths:?}"
    );
    assert!(
        paths.iter().any(|path| Path::new(path) == other_git),
        "the linked worktree's pointer is recorded, got {paths:?}"
    );
    assert!(
        paths.iter().any(|path| Path::new(path) == main_fiber),
        "the main checkout's fiber dir is recorded, got {paths:?}"
    );
    assert!(
        paths.iter().any(|path| Path::new(path) == other_fiber),
        "the linked worktree's fiber dir is recorded, got {paths:?}"
    );
    let shared: Vec<&&str> = paths
        .iter()
        .filter(|path| path.ends_with("/config") || path.ends_with("/hooks"))
        .collect();
    assert_eq!(
        shared.len(),
        2,
        "shared state is stored once, got {paths:?}"
    );
    let report = begin.guard.finish();
    assert!(report.is_empty(), "an untouched call reports nothing");
}

#[test]
fn baseline_covers_registered_submodule_and_worktree_git_metadata_only() {
    let repo = fakes::git::repo("fiber-protected-registered-git");
    let module = add_registered_submodule(repo.path());
    let other = linked(repo.path(), "wt-config");
    let repo_root = std::fs::canonicalize(repo.path()).expect("repository root resolves");
    let other_root = std::fs::canonicalize(&other).expect("worktree root resolves");
    let pointer = std::fs::read_to_string(other.join(".git")).expect("worktree pointer reads");
    let worktree_gitdir =
        super::pointer_gitdir(&other, &pointer).expect("worktree gitdir resolves");
    let common = std::fs::canonicalize(repo.path().join(".git")).expect("common git dir resolves");
    std::fs::write(common.join("config.worktree"), b"[core]\n")
        .expect("main worktree config written");
    std::fs::write(worktree_gitdir.join("config.worktree"), b"[core]\n")
        .expect("linked worktree config written");
    std::fs::write(module.join("config.worktree"), b"[core]\n")
        .expect("submodule worktree config written");

    let unregistered = add_unregistered_git_metadata(repo.path(), &common);

    let entries = baseline::snapshot(repo.path()).expect("repository snapshot");
    let paths: Vec<&str> = entries
        .iter()
        .map(|entry| entry.path.to_str().expect("entry path is UTF-8"))
        .collect();
    let registered = [
        module.join("config"),
        module.join("hooks"),
        module.join("config.worktree"),
        common.join("config.worktree"),
        worktree_gitdir.join("config.worktree"),
        repo_root.join("submodule/.git"),
        other_root.join("submodule/.git"),
    ];
    for path in registered {
        assert!(
            paths.contains(&path.to_str().expect("path is UTF-8")),
            "registered Git metadata is recorded: {}, got {paths:?}",
            path.display()
        );
    }
    assert_unregistered_git_metadata_absent(&paths, unregistered);
    assert!(
        !paths.contains(&module.to_str().expect("path is UTF-8")),
        "the whole metadata directory is never a snapshot target"
    );
}

#[test]
fn gitlink_paths_must_be_nonempty_and_relative() {
    let worktree = Path::new("/repo");
    let valid = b"160000 0123456789012345678901234567890123456789 0\tsubmodule\0";
    assert_eq!(
        super::protected::baseline::parse_gitlinks(worktree, valid).expect("valid gitlink parses"),
        vec![PathBuf::from("submodule")]
    );

    for path in [&b""[..], b"../outside", b"/absolute"] {
        let mut record = b"160000 0123456789012345678901234567890123456789 0\t".to_vec();
        record.extend_from_slice(path);
        record.push(0);
        assert!(
            super::protected::baseline::parse_gitlinks(worktree, &record).is_err(),
            "invalid gitlink path {:?} is rejected",
            String::from_utf8_lossy(path)
        );
    }
}

#[test]
fn baseline_discovers_registered_nested_metadata_by_worktree_backpointer() {
    let repo = fakes::git::repo("fiber-protected-registered-backpointer");
    let module = add_registered_submodule(repo.path());
    let repo_root = std::fs::canonicalize(repo.path()).expect("repository root resolves");
    let pointer = repo_root.join("submodule/.git");
    std::fs::remove_file(&pointer).expect("remove the submodule worktree pointer");

    let nested = module.join("modules/registered");
    std::fs::create_dir_all(&nested).expect("create registered nested module metadata");
    std::fs::write(nested.join("HEAD"), b"ref: refs/heads/main\n")
        .expect("write nested module HEAD");
    std::fs::write(nested.join("gitdir"), format!("{}\n", pointer.display()))
        .expect("write nested module backpointer");

    let entries = baseline::snapshot(repo.path()).expect("registered metadata is discovered");
    let paths: Vec<&str> = entries
        .iter()
        .map(|entry| entry.path.to_str().expect("entry path is UTF-8"))
        .collect();
    for path in [
        pointer,
        nested.join("config"),
        nested.join("hooks"),
        nested.join("config.worktree"),
    ] {
        assert!(
            paths.contains(&path.to_str().expect("path is UTF-8")),
            "registered metadata remains named: {}, got {paths:?}",
            path.display()
        );
    }
}

#[test]
fn registered_git_metadata_denies_missing_named_paths() {
    let repo = fakes::git::repo("fiber-protected-missing-module-metadata");
    let module = add_registered_submodule(repo.path());
    let other = linked(repo.path(), "wt-missing-module-metadata");
    let repo_root = std::fs::canonicalize(repo.path()).expect("repository root resolves");
    let other_root = std::fs::canonicalize(&other).expect("worktree root resolves");
    let pointer = std::fs::read_to_string(other.join(".git")).expect("worktree pointer reads");
    let worktree_gitdir =
        super::pointer_gitdir(&other, &pointer).expect("worktree gitdir resolves");
    let common = std::fs::canonicalize(repo.path().join(".git")).expect("common git dir resolves");
    std::fs::remove_dir_all(&module).expect("remove optional module metadata");

    let entries = baseline::snapshot(repo.path()).expect("missing metadata is still named");
    let snapshot_paths: Vec<&str> = entries
        .iter()
        .map(|entry| entry.path.to_str().expect("entry path is UTF-8"))
        .collect();
    let expected = [
        module.join("config"),
        module.join("hooks"),
        module.join("config.worktree"),
        common.join("config.worktree"),
        worktree_gitdir.join("config.worktree"),
        repo_root.join("submodule/.git"),
        other_root.join("submodule/.git"),
    ];
    for path in &expected {
        assert!(
            snapshot_paths.contains(&path.to_str().expect("path is UTF-8")),
            "missing metadata remains in the baseline: {}, got {snapshot_paths:?}",
            path.display()
        );
    }

    let mut profile = String::new();
    let mut bindings = Vec::new();
    super::append_git_metadata_denies(repo.path(), &mut profile, &mut bindings)
        .expect("Seatbelt rules include missing registered paths");
    for path in &expected {
        let text = path.to_str().expect("path is UTF-8");
        let (name, _) = bindings
            .iter()
            .find(|(_, bound)| bound == text)
            .unwrap_or_else(|| panic!("missing Seatbelt binding for {text}: {bindings:?}"));
        let kind = if text.ends_with("/hooks") {
            "subpath"
        } else {
            "literal"
        };
        assert!(
            profile.contains(&format!("(deny file-write* ({kind} (param \"{name}\")))")),
            "Seatbelt profile denies {text} with {kind}: {profile}"
        );
    }
}

#[test]
fn baseline_rejects_untrusted_registered_submodule_pointers() {
    let repo = fakes::git::repo("fiber-protected-untrusted-submodule-pointer");
    add_registered_submodule(repo.path());
    let pointer = repo.path().join("submodule/.git");
    let text = std::fs::read_to_string(&pointer).expect("submodule pointer reads");
    let pointer_copy = repo.path().join("pointer-copy");
    std::fs::write(&pointer_copy, text).expect("copy submodule pointer");
    std::fs::remove_file(&pointer).expect("remove submodule pointer");
    std::os::unix::fs::symlink("../pointer-copy", &pointer).expect("make pointer a symlink");
    assert!(
        baseline::snapshot(repo.path()).is_err(),
        "a symlink is not a regular submodule pointer"
    );

    std::fs::remove_file(&pointer).expect("remove symlink pointer");
    let outside = repo.path().join("outside-gitdir");
    std::fs::write(&outside, b"not a Git directory").expect("create outside gitdir target");
    std::fs::write(&pointer, format!("gitdir: {}\n", outside.display()))
        .expect("write external pointer");
    assert!(
        baseline::snapshot(repo.path()).is_err(),
        "a pointer outside .git/modules is rejected"
    );
    let mut profile = String::new();
    let mut bindings = Vec::new();
    assert!(
        super::append_git_metadata_denies(repo.path(), &mut profile, &mut bindings).is_err(),
        "Seatbelt metadata discovery rejects pointers outside .git/modules"
    );
}

#[test]
fn baseline_rejects_nonregular_registered_worktree_pointer() {
    let repo = fakes::git::repo("fiber-protected-worktree-pointer-symlink");
    let other = linked(repo.path(), "wt-pointer-symlink");
    let pointer = other.join(".git");
    let text = std::fs::read_to_string(&pointer).expect("worktree pointer reads");
    let copy = other.join("stored-git-pointer");
    std::fs::write(&copy, text).expect("copy worktree pointer");
    std::fs::remove_file(&pointer).expect("remove worktree pointer");
    std::os::unix::fs::symlink("stored-git-pointer", &pointer)
        .expect("make worktree pointer a symlink");

    assert!(
        baseline::snapshot(repo.path()).is_err(),
        "a symlink is not a regular worktree pointer"
    );
}

#[test]
fn baseline_rejects_nonregular_discovered_module_files() {
    let repo = fakes::git::repo("fiber-protected-nonregular-module-files");
    let module = add_registered_submodule(repo.path());
    let pointer = repo.path().join("submodule/.git");
    std::fs::remove_file(&pointer).expect("remove submodule pointer to require discovery");
    let nested = module.join("modules/registered");
    std::fs::create_dir_all(&nested).expect("create registered nested module metadata");
    std::fs::write(nested.join("HEAD"), b"ref: refs/heads/main\n")
        .expect("write nested module HEAD");
    std::fs::write(nested.join("gitdir"), format!("{}\n", pointer.display()))
        .expect("write nested module backpointer");

    let head = nested.join("HEAD");
    let head_text = std::fs::read(&head).expect("module HEAD reads");
    std::fs::remove_file(&head).expect("remove module HEAD");
    std::fs::create_dir(&head).expect("replace module HEAD with a directory");
    assert!(
        baseline::snapshot(repo.path()).is_err(),
        "a module HEAD directory is rejected"
    );

    std::fs::remove_dir(&head).expect("remove module HEAD directory");
    std::fs::write(&head, head_text).expect("restore module HEAD");
    let backpointer = nested.join("gitdir");
    let backpointer_text = std::fs::read(&backpointer).expect("module backpointer reads");
    let copy = repo.path().join("backpointer-copy");
    std::fs::write(&copy, backpointer_text).expect("copy module backpointer");
    std::fs::remove_file(&backpointer).expect("remove module backpointer");
    std::os::unix::fs::symlink(&copy, &backpointer).expect("make backpointer a symlink");
    assert!(
        baseline::snapshot(repo.path()).is_err(),
        "a symlink is not a regular module backpointer"
    );
}

#[test]
fn baseline_fails_closed_when_registered_submodule_git_is_a_directory() {
    let repo = fakes::git::repo("fiber-protected-submodule-git-directory");
    add_registered_submodule(repo.path());
    let pointer = repo.path().join("submodule/.git");
    std::fs::remove_file(&pointer).expect("remove the submodule Git pointer");
    std::fs::create_dir(&pointer).expect("replace the submodule pointer with a Git directory");

    assert!(
        baseline::snapshot(repo.path()).is_err(),
        "a registered gitlink with a Git directory fails closed"
    );
}

#[test]
fn baseline_fails_closed_when_git_modules_is_not_a_directory() {
    let repo = fakes::git::repo("fiber-protected-nondirectory-modules");
    add_registered_submodule(repo.path());
    let common = std::fs::canonicalize(repo.path().join(".git")).expect("common git dir resolves");
    let modules = common.join("modules");
    std::fs::remove_dir_all(&modules).expect("remove module metadata directory");
    std::fs::write(&modules, b"not a directory").expect("replace modules with a file");

    assert!(
        baseline::snapshot(repo.path()).is_err(),
        "metadata discovery errors fail closed"
    );
}

#[test]
fn a_call_from_another_worktree_reuses_the_same_baseline() {
    let repo = fakes::git::repo("fiber-protected-shared");
    let other = linked(repo.path(), "wt1");
    let home = protected_home(&repo);
    let handle = open_handle(&home, repo.path());
    let first = handle
        .begin(
            repo.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("first call snapshots");
    let before = std::fs::read(baseline_file(&home)).expect("baseline reads");
    let second = handle
        .begin(
            &other,
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("second call reuses");
    let after = std::fs::read(baseline_file(&home)).expect("baseline reads");
    assert_eq!(before, after, "an active call fixes the baseline");
    assert!(
        second.guard.recovered.is_empty(),
        "a reused baseline recovers nothing"
    );
    let first_report = first.guard.finish();
    assert!(first_report.is_empty(), "an untouched call reports nothing");
    let second_report = second.guard.finish();
    assert!(
        second_report.is_empty(),
        "an untouched call reports nothing"
    );
}

#[test]
fn changed_bytes_new_entries_deletions_and_modes_are_restored() {
    let workspace = fakes::TempDir::new("fiber-protected-restore");
    let fiber = workspace.path().join(".fiber");
    std::fs::create_dir_all(fiber.join("sub")).expect("fiber dir created");
    std::fs::write(fiber.join("keep.txt"), b"original").expect("file written");
    std::fs::write(fiber.join("sub").join("nested.txt"), b"nested").expect("file written");
    let home = protected_home(&workspace);
    let handle = open_handle(&home, workspace.path());
    let begin = handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin snapshots");
    // A confined call's damage: changed bytes, a new file, a new directory,
    // a deletion, a file swapped for a directory, and changed permissions.
    std::fs::write(fiber.join("keep.txt"), b"changed").expect("file changed");
    std::fs::write(fiber.join("added.txt"), b"new").expect("file added");
    std::fs::create_dir_all(fiber.join("newdir")).expect("dir added");
    std::fs::remove_file(fiber.join("sub").join("nested.txt")).expect("file deleted");
    std::fs::write(fiber.join("sub").join("other.txt"), b"other").expect("file written");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            fiber.join("keep.txt"),
            std::fs::Permissions::from_mode(0o600),
        )
        .expect("mode changed");
    }
    let report = begin.guard.finish();
    assert_eq!(
        std::fs::read(fiber.join("keep.txt")).expect("file reads"),
        b"original",
        "changed bytes are restored"
    );
    assert!(!fiber.join("added.txt").exists(), "a new file is removed");
    assert!(!fiber.join("newdir").exists(), "a new dir is removed");
    assert_eq!(
        std::fs::read(fiber.join("sub").join("nested.txt")).expect("file reads"),
        b"nested",
        "a deletion is recreated"
    );
    assert!(
        !fiber.join("sub").join("other.txt").exists(),
        "a new nested file is removed"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(fiber.join("keep.txt"))
            .expect("file stats")
            .permissions()
            .mode()
            & 0o7777;
        assert_ne!(mode, 0o600, "changed permissions are restored");
    }
    assert_eq!(report.restored, vec![".fiber".to_owned()]);
    assert!(
        report.failed.is_empty(),
        "nothing fails, got {:?}",
        report.failed
    );
    assert_eq!(
        report.warning_lines().len(),
        1,
        "one notice per changed path"
    );
}

#[test]
fn created_paths_for_missing_entries_are_removed() {
    let workspace = fakes::TempDir::new("fiber-protected-missing");
    let home = protected_home(&workspace);
    let handle = open_handle(&home, workspace.path());
    let begin = handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin snapshots");
    let fiber = workspace.path().join(".fiber");
    std::fs::create_dir_all(fiber.join("made")).expect("dir created");
    std::fs::write(fiber.join("made").join("file.txt"), b"x").expect("file written");
    let report = begin.guard.finish();
    assert!(!fiber.exists(), "a created fiber dir is removed");
    assert_eq!(report.restored, vec![".fiber".to_owned()]);
}

#[test]
fn an_untouched_call_reports_nothing() {
    let workspace = fakes::TempDir::new("fiber-protected-quiet");
    std::fs::create_dir_all(workspace.path().join(".fiber")).expect("fiber dir created");
    let home = protected_home(&workspace);
    let handle = open_handle(&home, workspace.path());
    let begin = handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin snapshots");
    let report = begin.guard.finish();
    assert!(report.is_empty(), "no change means no report");
    assert!(
        report.warning_lines().is_empty(),
        "no change means no notice"
    );
    assert!(
        Report {
            restored: Vec::new(),
            failed: Vec::new(),
        }
        .is_empty(),
        "no change means no report and no details"
    );
}

#[test]
fn recovery_restores_and_drops_a_stale_baseline() {
    let workspace = fakes::TempDir::new("fiber-protected-stale");
    let fiber = workspace.path().join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    std::fs::write(fiber.join("keep.txt"), b"original").expect("file written");
    let home = protected_home(&workspace);
    let handle = open_handle(&home, workspace.path());
    // A call that dies before its end: the guard drops without finishing,
    // and the operating system releases the active lock with it.
    let begin = handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin snapshots");
    std::fs::write(fiber.join("keep.txt"), b"changed").expect("file changed");
    drop(begin.guard);
    let baseline = baseline_file(&home);
    assert!(baseline.is_file(), "a dead call leaves its baseline");
    let (_, startup) = ProtectedPaths::open(
        &home,
        workspace.path(),
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("open recovers");
    let report = startup.expect("a stale baseline reports");
    assert_eq!(report.restored, vec![".fiber".to_owned()]);
    assert_eq!(
        std::fs::read(fiber.join("keep.txt")).expect("file reads"),
        b"original",
        "startup recovery restores the stale change"
    );
    assert!(!baseline.exists(), "startup recovery drops the baseline");
    let (_, quiet) = ProtectedPaths::open(
        &home,
        workspace.path(),
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("open recovers");
    assert!(quiet.is_none(), "a dropped baseline recovers nothing");
}

#[test]
fn recovery_leaves_a_live_baseline_untouched() {
    let workspace = fakes::TempDir::new("fiber-protected-live");
    let fiber = workspace.path().join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    std::fs::write(fiber.join("keep.txt"), b"original").expect("file written");
    let home = protected_home(&workspace);
    let handle = open_handle(&home, workspace.path());
    let begin = handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin snapshots");
    std::fs::write(fiber.join("keep.txt"), b"changed").expect("file changed");
    let (_, startup) = ProtectedPaths::open(
        &home,
        workspace.path(),
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("open recovers");
    assert!(startup.is_none(), "a live baseline is left for its holders");
    assert_eq!(
        std::fs::read(fiber.join("keep.txt")).expect("file reads"),
        b"changed",
        "a live baseline restores nothing at startup"
    );
    let report = begin.guard.finish();
    assert_eq!(report.restored, vec![".fiber".to_owned()]);
    assert_eq!(
        std::fs::read(fiber.join("keep.txt")).expect("file reads"),
        b"original",
        "the holder's end restores"
    );
}

#[test]
fn a_stale_baseline_is_recovered_before_a_new_snapshot() {
    let workspace = fakes::TempDir::new("fiber-protected-resnapshot");
    let fiber = workspace.path().join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    std::fs::write(fiber.join("keep.txt"), b"original").expect("file written");
    let home = protected_home(&workspace);
    let handle = open_handle(&home, workspace.path());
    let first = handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin snapshots");
    std::fs::write(fiber.join("keep.txt"), b"changed").expect("file changed");
    drop(first.guard);
    let second = handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin recovers");
    assert_eq!(
        second.guard.recovered.restored,
        vec![".fiber".to_owned()],
        "the stale change is recovered and reported"
    );
    assert_eq!(
        std::fs::read(fiber.join("keep.txt")).expect("file reads"),
        b"original",
        "the new snapshot records the restored value"
    );
    let report = second.guard.finish();
    // The end carries the stale recovery with the call's own changes,
    // each path named once: nothing further changed past the recovery.
    assert_eq!(
        report.restored,
        vec![".fiber".to_owned()],
        "the end names the recovered path once"
    );
}

/// Restores a directory's mode on drop, so a failed assertion never leaves a
/// temp tree that cannot be deleted.
#[cfg(unix)]
struct UnlockOnDrop(std::path::PathBuf);

#[cfg(unix)]
impl Drop for UnlockOnDrop {
    fn drop(&mut self) {
        set_mode(&self.0, 0o755);
    }
}

#[cfg(unix)]
fn set_mode(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("mode set");
}

/// Locks `dir` read-only so a restore that must unlink inside it fails.
/// `None` on a privileged runner, which still unlinks through the mode: the
/// failure cannot be injected there, so the caller's test proves nothing and
/// stops.
#[cfg(unix)]
fn lock_dir(dir: &std::path::Path) -> Option<UnlockOnDrop> {
    set_mode(dir, 0o555);
    let guard = UnlockOnDrop(dir.to_path_buf());
    let probe = dir.join("fiber-lock-probe");
    if std::fs::write(&probe, b"x").is_ok() {
        std::fs::remove_file(&probe).expect("probe removed");
        return None;
    }
    Some(guard)
}

fn begin_call(
    handle: &ProtectedPaths,
    workspace: &std::path::Path,
) -> Result<super::protected::Begin, super::protected::SetupError> {
    handle.begin(
        workspace,
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
}

/// The paths a report names as failed. `docs/sandbox.md`, "Protected paths",
/// promises that a restore that fails lands in the report's `failed` list
/// with its cause and that the notice names each failed path; it promises
/// no count, so the tests below assert that a path is named, never how many.
fn failed_paths(report: &super::protected::Report) -> Vec<&str> {
    report
        .failed
        .iter()
        .map(|failure| failure.path.as_str())
        .collect()
}

/// The marker a failed restore leaves beside the baseline.
fn restore_failed_marker(baseline: &std::path::Path) -> std::path::PathBuf {
    baseline.with_file_name("restore-failed")
}

/// The refusal sentence a failed protected-path restore ends with, up to the
/// baseline path.
const KEPT_BASELINE_SENTENCE: &str = "The protected-path baseline is kept; confined calls fail until every protected path restores. Fix the cause above, or delete";

#[cfg(unix)]
#[test]
fn a_failed_restore_fails_the_next_call_closed_and_keeps_the_baseline() {
    let repo = fakes::git::repo("fiber-protected-failed-restore");
    let home = protected_home(&repo);
    let handle = open_handle(&home, repo.path());
    let first = begin_call(&handle, repo.path()).expect("first call begins");
    let baseline = baseline_file(&home);
    let recorded = std::fs::read(&baseline).expect("baseline reads");
    let config = repo.path().join(".git/config");
    let original = std::fs::read(&config).expect("config reads");
    std::fs::write(&config, b"[changed]\n").expect("config changed");
    let Some(_unlock) = lock_dir(&repo.path().join(".git")) else {
        return;
    };
    let report = first.guard.finish();
    assert!(
        failed_paths(&report).contains(&".git/config"),
        "the unlink fails and the report names the path: {report:?}"
    );
    assert_eq!(
        std::fs::read(&config).expect("config reads"),
        b"[changed]\n",
        "the failed restore leaves the change"
    );

    let refused =
        begin_call(&handle, repo.path()).expect_err("a failed restore fails the next call closed");
    assert!(
        refused.to_string().contains(".git/config"),
        "the refusal names the path: {refused}"
    );
    assert_eq!(
        std::fs::read(&baseline).expect("baseline reads"),
        recorded,
        "the refused call keeps the old baseline"
    );
    assert_eq!(
        std::fs::read(&config).expect("config reads"),
        b"[changed]\n",
        "nothing re-snapshotted the changed config"
    );

    set_mode(&repo.path().join(".git"), 0o755);
    let third = begin_call(&handle, repo.path()).expect("the third call restores and begins");
    assert_eq!(
        third.guard.recovered.restored,
        vec![".git/config".to_owned()]
    );
    assert_eq!(
        std::fs::read(&config).expect("config reads"),
        original,
        "the restore that succeeds writes the old bytes back"
    );
    let report = third.guard.finish();
    assert_eq!(
        report.restored,
        vec![".git/config".to_owned()],
        "the end names the recovered path once"
    );
    assert!(report.failed.is_empty(), "{report:?}");
}

#[cfg(unix)]
#[test]
fn the_refusal_names_each_failed_and_each_restored_path() {
    let repo = fakes::git::repo("fiber-protected-refusal-text");
    let fiber = repo.path().join(".fiber/keep.txt");
    std::fs::create_dir_all(fiber.parent().expect("parent")).expect("fiber dir created");
    std::fs::write(&fiber, b"original").expect("file written");
    let home = protected_home(&repo);
    let handle = open_handle(&home, repo.path());
    let first = begin_call(&handle, repo.path()).expect("first call begins");
    let config = repo.path().join(".git/config");
    std::fs::write(&config, b"[changed]\n").expect("config changed");
    std::fs::write(&fiber, b"changed").expect("fiber changed");
    let Some(_unlock) = lock_dir(&repo.path().join(".git")) else {
        return;
    };
    // The end restores `.fiber` and fails on the config. Change `.fiber`
    // again after it, so the refused call has a restored path to name.
    let report = first.guard.finish();
    assert_eq!(report.restored, vec![".fiber".to_owned()]);
    assert!(failed_paths(&report).contains(&".git/config"), "{report:?}");
    std::fs::write(&fiber, b"changed again").expect("fiber changed again");

    let refused = begin_call(&handle, repo.path())
        .expect_err("a failed restore fails the next call closed")
        .to_string();
    assert!(
        refused.contains(
            "Protected path .git/config changed while a confined call ran; Fiber could not restore it:"
        ),
        "the failed path and its cause: {refused}"
    );
    assert!(
        refused.contains(
            "Protected path .fiber changed while a confined call ran; Fiber restored it."
        ),
        "the restored path: {refused}"
    );
    let baseline = baseline_file(&home);
    assert!(
        refused.contains(&format!(
            "{KEPT_BASELINE_SENTENCE} {} to accept the current state",
            baseline.display()
        )),
        "the sentence names both ways out and the real baseline path: {refused}"
    );
}

#[cfg(unix)]
#[test]
fn startup_recovery_keeps_a_baseline_whose_restore_failed() {
    let repo = fakes::git::repo("fiber-protected-startup-failed");
    let home = protected_home(&repo);
    let handle = open_handle(&home, repo.path());
    let begin = begin_call(&handle, repo.path()).expect("call begins");
    let baseline = baseline_file(&home);
    let recorded = std::fs::read(&baseline).expect("baseline reads");
    let config = repo.path().join(".git/config");
    let original = std::fs::read(&config).expect("config reads");
    std::fs::write(&config, b"[changed]\n").expect("config changed");
    let Some(_unlock) = lock_dir(&repo.path().join(".git")) else {
        return;
    };
    // A dead call: the guard drops without finishing.
    drop(begin.guard);

    let (restarted, startup) = ProtectedPaths::open(
        &home,
        repo.path(),
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("a failed recovery is still a report, not an open error");
    let report = startup.expect("a stale baseline reports");
    assert!(failed_paths(&report).contains(&".git/config"), "{report:?}");
    assert!(
        restore_failed_marker(&baseline).is_file(),
        "a failed recovery leaves the marker for calls that reuse the baseline"
    );
    assert_eq!(
        std::fs::read(&baseline).expect("the baseline survives"),
        recorded,
        "a failed recovery keeps the baseline"
    );
    begin_call(&restarted, repo.path()).expect_err("the kept baseline fails the next call closed");

    set_mode(&repo.path().join(".git"), 0o755);
    let (_, retried) = ProtectedPaths::open(
        &home,
        repo.path(),
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("open recovers");
    let report = retried.expect("the kept baseline reports again");
    assert_eq!(report.restored, vec![".git/config".to_owned()]);
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(std::fs::read(&config).expect("config reads"), original);
    assert!(!baseline.exists(), "a recovery that succeeds drops it");
    assert!(
        !restore_failed_marker(&baseline).exists(),
        "a recovery that succeeds drops the marker too"
    );
}

#[cfg(unix)]
#[test]
fn a_new_call_while_a_holder_is_active_refuses_an_unrestored_failure() {
    let repo = fakes::git::repo("fiber-protected-reuse-refuses");
    let home = protected_home(&repo);
    let handle = open_handle(&home, repo.path());
    let holder = begin_call(&handle, repo.path()).expect("holder begins");
    let reuser = begin_call(&handle, repo.path()).expect("a second call reuses the baseline");
    let baseline = baseline_file(&home);
    let recorded = std::fs::read(&baseline).expect("baseline reads");
    let config = repo.path().join(".git/config");
    let original = std::fs::read(&config).expect("config reads");
    std::fs::write(&config, b"[changed]\n").expect("config changed");
    let Some(_unlock) = lock_dir(&repo.path().join(".git")) else {
        return;
    };
    // A holder that is still running is not broken: its own end restores.
    let reuse_while_damaged = begin_call(&handle, repo.path());
    assert!(
        reuse_while_damaged.is_ok(),
        "damage mid-call is the holder's to restore: {reuse_while_damaged:?}"
    );
    drop(reuse_while_damaged);
    assert!(
        !restore_failed_marker(&baseline).exists(),
        "no restore has failed yet, so there is no marker"
    );

    let report = holder.guard.finish();
    assert!(failed_paths(&report).contains(&".git/config"), "{report:?}");
    assert!(
        restore_failed_marker(&baseline).is_file(),
        "a finish whose restore failed leaves the marker"
    );

    // The reuser still holds the active lock, so the next call takes the
    // reuse arm; it must not spawn over the unrestored change.
    let refused = begin_call(&handle, repo.path())
        .expect_err("a reusing call refuses after a failed restore")
        .to_string();
    assert!(
        refused.contains("Protected path .git/config changed while a confined call ran;"),
        "the refusal quotes the marker's report: {refused}"
    );
    assert!(
        refused.contains(&format!(
            "{KEPT_BASELINE_SENTENCE} {} to accept the current state",
            baseline.display()
        )),
        "the refusal names both ways out: {refused}"
    );
    assert_eq!(
        std::fs::read(&baseline).expect("baseline reads"),
        recorded,
        "the reuse arm never writes the baseline"
    );

    drop(reuser.guard);
    set_mode(&repo.path().join(".git"), 0o755);
    let next = begin_call(&handle, repo.path()).expect("the next call restores and begins");
    assert_eq!(
        next.guard.recovered.restored,
        vec![".git/config".to_owned()]
    );
    assert_eq!(std::fs::read(&config).expect("config reads"), original);
}

#[cfg(unix)]
#[test]
fn a_full_restore_clears_the_restore_failed_marker() {
    let repo = fakes::git::repo("fiber-protected-marker-cleared");
    let home = protected_home(&repo);
    let handle = open_handle(&home, repo.path());
    let holder = begin_call(&handle, repo.path()).expect("holder begins");
    let reuser = begin_call(&handle, repo.path()).expect("a second call reuses the baseline");
    let baseline = baseline_file(&home);
    let config = repo.path().join(".git/config");
    let original = std::fs::read(&config).expect("config reads");
    std::fs::write(&config, b"[changed]\n").expect("config changed");
    let Some(_unlock) = lock_dir(&repo.path().join(".git")) else {
        return;
    };
    let report = holder.guard.finish();
    assert!(failed_paths(&report).contains(&".git/config"), "{report:?}");
    begin_call(&handle, repo.path()).expect_err("the marker refuses a reusing call");
    assert!(restore_failed_marker(&baseline).is_file());

    // The cause is fixed and every holder is done: the next call restores
    // against the old baseline, clears the marker and runs.
    drop(reuser.guard);
    set_mode(&repo.path().join(".git"), 0o755);
    let next = begin_call(&handle, repo.path()).expect("the exclusive call restores and begins");
    assert_eq!(
        next.guard.recovered.restored,
        vec![".git/config".to_owned()]
    );
    assert_eq!(std::fs::read(&config).expect("config reads"), original);
    assert!(
        !restore_failed_marker(&baseline).exists(),
        "a full restore removes the marker"
    );
    let report = next.guard.finish();
    assert_eq!(report.restored, vec![".git/config".to_owned()]);
    assert!(report.failed.is_empty(), "{report:?}");
    let again = begin_call(&handle, repo.path()).expect("a further call is not refused");
    assert!(again.guard.recovered.is_empty());
}

/// Makes the marker a directory: neither removable as a file nor readable,
/// on every platform and for a privileged runner too.
fn wedge_marker(baseline: &std::path::Path) -> std::path::PathBuf {
    let marker = restore_failed_marker(baseline);
    std::fs::create_dir(&marker).expect("marker wedged");
    std::fs::write(marker.join("keep"), b"x").expect("marker kept non-empty");
    marker
}

#[cfg(unix)]
#[test]
fn a_marker_that_cannot_be_removed_fails_the_exclusive_call() {
    let repo = fakes::git::repo("fiber-protected-marker-unremovable");
    let home = protected_home(&repo);
    let handle = open_handle(&home, repo.path());
    let first = begin_call(&handle, repo.path()).expect("first call begins");
    let report = first.guard.finish();
    assert!(report.failed.is_empty(), "{report:?}");
    let marker = wedge_marker(&baseline_file(&home));
    let cause = std::fs::remove_file(&marker)
        .expect_err("a directory is not removed as a file")
        .to_string();

    let refused = begin_call(&handle, repo.path())
        .expect_err("a marker clear that fails stops the call before spawn")
        .to_string();
    assert!(refused.contains(&cause), "the refusal names why: {refused}");
}

#[cfg(unix)]
#[test]
fn a_marker_that_cannot_be_read_fails_a_reusing_call_naming_why() {
    let repo = fakes::git::repo("fiber-protected-marker-unreadable");
    let home = protected_home(&repo);
    let handle = open_handle(&home, repo.path());
    let holder = begin_call(&handle, repo.path()).expect("holder begins");
    let baseline = baseline_file(&home);
    let marker = wedge_marker(&baseline);
    let cause = std::fs::read(&marker)
        .expect_err("a directory does not read as a file")
        .to_string();

    // The holder keeps the active lock, so this call takes the reuse arm.
    let refused = begin_call(&handle, repo.path())
        .expect_err("an unreadable marker still refuses a reusing call")
        .to_string();
    assert!(
        refused.contains("Protected path restore-failed"),
        "the refusal names the marker: {refused}"
    );
    assert!(refused.contains(&cause), "the refusal names why: {refused}");
    assert!(
        refused.contains(&format!(
            "{KEPT_BASELINE_SENTENCE} {} to accept the current state",
            baseline.display()
        )),
        "the refusal names both ways out: {refused}"
    );
    drop(holder.guard);
}

#[cfg(unix)]
#[test]
fn deleting_the_baseline_accepts_the_current_state_after_a_failed_restore() {
    let repo = fakes::git::repo("fiber-protected-way-out");
    let home = protected_home(&repo);
    let handle = open_handle(&home, repo.path());
    let first = begin_call(&handle, repo.path()).expect("first call begins");
    let baseline = baseline_file(&home);
    let config = repo.path().join(".git/config");
    std::fs::write(&config, b"[changed]\n").expect("config changed");
    let Some(_unlock) = lock_dir(&repo.path().join(".git")) else {
        return;
    };
    let report = first.guard.finish();
    assert!(failed_paths(&report).contains(&".git/config"), "{report:?}");
    begin_call(&handle, repo.path()).expect_err("the failed restore refuses the next call");
    assert!(restore_failed_marker(&baseline).is_file());

    std::fs::remove_file(&baseline).expect("the owner deletes the baseline");
    let next = begin_call(&handle, repo.path()).expect("a missing baseline is the way out");
    assert!(
        next.guard.recovered.is_empty(),
        "nothing to restore against"
    );
    assert!(
        !restore_failed_marker(&baseline).exists(),
        "the stray marker goes with the fresh snapshot"
    );
    assert_eq!(
        std::fs::read(&config).expect("config reads"),
        b"[changed]\n",
        "the current state is the new reference"
    );
    assert!(baseline.is_file(), "a fresh baseline is recorded");
}

#[cfg(unix)]
#[test]
fn deleting_the_baseline_while_a_call_is_active_refuses_as_missing_until_it_ends() {
    let repo = fakes::git::repo("fiber-protected-way-out-active");
    let home = protected_home(&repo);
    let handle = open_handle(&home, repo.path());
    let holder = begin_call(&handle, repo.path()).expect("holder begins");
    let reuser = begin_call(&handle, repo.path()).expect("a second call reuses the baseline");
    let baseline = baseline_file(&home);
    let config = repo.path().join(".git/config");
    std::fs::write(&config, b"[changed]\n").expect("config changed");
    let Some(_unlock) = lock_dir(&repo.path().join(".git")) else {
        return;
    };
    let report = holder.guard.finish();
    assert!(failed_paths(&report).contains(&".git/config"), "{report:?}");
    assert!(restore_failed_marker(&baseline).is_file());

    std::fs::remove_file(&baseline).expect("the owner deletes the baseline");
    let refused = begin_call(&handle, repo.path())
        .expect_err("a call cannot reuse a baseline that is gone")
        .to_string();
    assert!(
        refused.contains("baseline is missing while confined calls are active"),
        "the refusal is the missing baseline, not the stale marker: {refused}"
    );
    assert!(
        !refused.contains(KEPT_BASELINE_SENTENCE),
        "the marker no longer speaks once the baseline is gone: {refused}"
    );

    drop(reuser.guard);
    let next = begin_call(&handle, repo.path()).expect("with no call active, the way out works");
    assert!(next.guard.recovered.is_empty());
    assert!(
        !restore_failed_marker(&baseline).exists(),
        "the fresh snapshot removes the stray marker"
    );
}

/// The path a baseline is set aside to when the marker cannot be written.
fn failed_baseline(baseline: &std::path::Path) -> std::path::PathBuf {
    baseline.with_file_name("baseline.json.failed")
}

/// Makes the atomic write on this thread fail before its rename, so the
/// restore-failed marker cannot be written while no marker exists. The
/// temporary name is unique per write, so no path can be blocked in advance.
/// The seam covers every atomic write on the thread: a test calls
/// `unblock_marker` right after the write under test.
fn block_marker() {
    support::atomic::fail_at(Some(support::atomic::Stage::BeforeRename));
}

/// Lets atomic writes on this thread succeed again.
fn unblock_marker() {
    support::atomic::fail_at(None);
}

#[cfg(unix)]
#[test]
fn a_marker_that_cannot_be_written_sets_the_baseline_aside_and_fails_another_sessions_reusing_call()
{
    let repo = fakes::git::repo("fiber-protected-marker-unwritable");
    let home = protected_home(&repo);
    let handle = open_handle(&home, repo.path());
    let holder = begin_call(&handle, repo.path()).expect("holder begins");
    let reuser = begin_call(&handle, repo.path()).expect("a second call reuses the baseline");
    let baseline = baseline_file(&home);
    let recorded = std::fs::read(&baseline).expect("baseline reads");
    let config = repo.path().join(".git/config");
    let original = std::fs::read(&config).expect("config reads");
    std::fs::write(&config, b"[changed]\n").expect("config changed");
    block_marker();
    let Some(unlock) = lock_dir(&repo.path().join(".git")) else {
        unblock_marker();
        return;
    };
    let report = holder.guard.finish();
    unblock_marker();
    assert!(failed_paths(&report).contains(&".git/config"), "{report:?}");
    assert!(
        failed_paths(&report).contains(&"restore-failed"),
        "the lost marker is reported: {report:?}"
    );
    assert!(!restore_failed_marker(&baseline).exists());
    assert!(!baseline.exists(), "the baseline is set aside");
    assert_eq!(
        std::fs::read(failed_baseline(&baseline)).expect("set-aside baseline reads"),
        recorded,
        "the set-aside baseline keeps every byte"
    );

    // Another session: no shared memory, only the files. The reuser still
    // holds the active lock, so this call takes the reuse arm and finds no
    // baseline.
    let (other, startup) = ProtectedPaths::open(
        &home,
        repo.path(),
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("another session opens");
    assert!(startup.is_none(), "{startup:?}");
    let refused = begin_call(&other, repo.path())
        .expect_err("another session's reusing call refuses")
        .to_string();
    assert!(refused.contains("missing"), "{refused}");

    // Every holder done and the directory writable: the exclusive call
    // renames the copy back, restores from it and clears it.
    drop(reuser.guard);
    drop(unlock);
    let next = begin_call(&other, repo.path()).expect("the exclusive call restores and begins");
    assert_eq!(
        next.guard.recovered.restored,
        vec![".git/config".to_owned()]
    );
    assert_eq!(std::fs::read(&config).expect("config reads"), original);
    assert!(!failed_baseline(&baseline).exists());
    assert!(!restore_failed_marker(&baseline).exists());
    let reuse = begin_call(&other, repo.path()).expect("the failure is forgotten");
    drop((next, reuse));
}

#[cfg(unix)]
#[test]
fn a_baseline_that_cannot_be_set_aside_still_fails_this_sessions_reusing_call() {
    let repo = fakes::git::repo("fiber-protected-set-aside-fails");
    let home = protected_home(&repo);
    let handle = open_handle(&home, repo.path());
    let holder = begin_call(&handle, repo.path()).expect("holder begins");
    let reuser = begin_call(&handle, repo.path()).expect("a second call reuses the baseline");
    let baseline = baseline_file(&home);
    let recorded = std::fs::read(&baseline).expect("baseline reads");
    let config = repo.path().join(".git/config");
    let original = std::fs::read(&config).expect("config reads");
    std::fs::write(&config, b"[changed]\n").expect("config changed");
    block_marker();
    // A non-empty directory at the set-aside path makes the rename fail.
    let aside = failed_baseline(&baseline);
    std::fs::create_dir(&aside).expect("set-aside path blocked");
    std::fs::write(aside.join("occupied"), b"x").expect("set-aside path occupied");
    let Some(unlock) = lock_dir(&repo.path().join(".git")) else {
        unblock_marker();
        return;
    };
    let report = holder.guard.finish();
    unblock_marker();
    assert!(failed_paths(&report).contains(&".git/config"), "{report:?}");
    assert_eq!(
        std::fs::read(&baseline).expect("baseline reads"),
        recorded,
        "a baseline that cannot be set aside stays intact"
    );

    let refused = begin_call(&handle, repo.path())
        .expect_err("this session's memory refuses the reusing call")
        .to_string();
    assert!(
        refused.contains(".git/config") && refused.contains(KEPT_BASELINE_SENTENCE),
        "{refused}"
    );

    drop(reuser.guard);
    drop(unlock);
    std::fs::remove_dir_all(&aside).expect("set-aside path cleared");
    let next = begin_call(&handle, repo.path()).expect("the exclusive call restores and begins");
    assert_eq!(
        next.guard.recovered.restored,
        vec![".git/config".to_owned()]
    );
    assert_eq!(std::fs::read(&config).expect("config reads"), original);
    let other = begin_call(&handle, repo.path()).expect("the failure is forgotten");
    drop((next, other));
}

/// Leaves a stale baseline set aside: a call begins and its session dies
/// before the end, then the baseline is renamed as a failed marker write
/// would leave it. Returns the baseline path.
fn set_aside_stale_baseline(home: &std::path::Path, repo: &std::path::Path) -> std::path::PathBuf {
    let handle = open_handle(home, repo);
    drop(begin_call(&handle, repo).expect("call begins"));
    let baseline = baseline_file(home);
    std::fs::rename(&baseline, failed_baseline(&baseline)).expect("baseline set aside");
    baseline
}

#[test]
fn an_exclusive_call_refuses_and_keeps_a_set_aside_baseline_while_the_marker_cannot_be_written() {
    let repo = fakes::git::repo("fiber-protected-reclaim-begin");
    let home = protected_home(&repo);
    let baseline = set_aside_stale_baseline(&home, repo.path());
    let config = repo.path().join(".git/config");
    let original = std::fs::read(&config).expect("config reads");
    std::fs::write(&config, b"[changed]\n").expect("config changed");
    let handle = ProtectedPaths::deferred(&home, repo.path()).expect("handle opens");

    block_marker();
    let refused = begin_call(&handle, repo.path())
        .expect_err("no marker, no rename back")
        .to_string();
    unblock_marker();
    assert!(
        refused.contains(KEPT_BASELINE_SENTENCE)
            && refused.contains(&failed_baseline(&baseline).display().to_string()),
        "the refusal names the set-aside file: {refused}"
    );
    assert!(failed_baseline(&baseline).exists());
    assert!(!baseline.exists());

    let next = begin_call(&handle, repo.path()).expect("the exclusive call restores and begins");
    assert_eq!(
        next.guard.recovered.restored,
        vec![".git/config".to_owned()]
    );
    assert_eq!(std::fs::read(&config).expect("config reads"), original);
    assert!(!failed_baseline(&baseline).exists());
    assert!(!restore_failed_marker(&baseline).exists());
}

#[test]
fn a_set_aside_baseline_is_not_renamed_back_over_a_present_baseline() {
    let repo = fakes::git::repo("fiber-protected-reclaim-both");
    let home = protected_home(&repo);
    let handle = open_handle(&home, repo.path());
    drop(begin_call(&handle, repo.path()).expect("call begins"));
    let baseline = baseline_file(&home);
    std::fs::write(failed_baseline(&baseline), b"not a baseline").expect("set-aside file written");

    let next = begin_call(&handle, repo.path()).expect("the present baseline is used");
    drop(next);
    assert_eq!(
        std::fs::read(failed_baseline(&baseline)).expect("set-aside file reads"),
        b"not a baseline"
    );
}

#[test]
fn startup_recovery_restores_from_a_set_aside_baseline_and_keeps_it_while_the_marker_cannot_be_written()
 {
    let repo = fakes::git::repo("fiber-protected-reclaim-startup");
    let home = protected_home(&repo);
    let baseline = set_aside_stale_baseline(&home, repo.path());
    let config = repo.path().join(".git/config");
    let original = std::fs::read(&config).expect("config reads");
    std::fs::write(&config, b"[changed]\n").expect("config changed");
    let open = || {
        ProtectedPaths::open(
            &home,
            repo.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("startup opens")
        .1
    };

    block_marker();
    let report = open().expect("startup reports the unwritable marker");
    unblock_marker();
    assert!(
        failed_paths(&report).contains(&"restore-failed"),
        "{report:?}"
    );
    assert!(failed_baseline(&baseline).exists());
    assert!(!baseline.exists());

    let report = open().expect("startup reports the restore");
    assert_eq!(report.restored, vec![".git/config".to_owned()]);
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(std::fs::read(&config).expect("config reads"), original);
    assert!(!failed_baseline(&baseline).exists());
    assert!(!baseline.exists(), "a recovered baseline is dropped");
    assert!(!restore_failed_marker(&baseline).exists());
}

#[test]
fn colliding_project_slugs_do_not_share_protected_baselines() {
    let root = fakes::TempDir::new("fiber-protected-colliding-project-slugs");
    let hyphenated = root.path().join("a-b");
    let nested = root.path().join("a/b");
    let hyphenated_fiber = hyphenated.join(".fiber");
    let nested_fiber = nested.join(".fiber");
    std::fs::create_dir_all(&hyphenated_fiber).expect("hyphenated project");
    std::fs::create_dir_all(&nested_fiber).expect("nested project");
    let hyphenated_file = hyphenated_fiber.join("keep.txt");
    let nested_file = nested_fiber.join("keep.txt");
    std::fs::write(&hyphenated_file, b"hyphenated original").expect("first protected file");
    std::fs::write(&nested_file, b"nested original").expect("second protected file");

    let home = protected_home(&root);
    let first_identity = baseline::identity(
        &hyphenated,
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("first identity")
    .path;
    let second_identity = baseline::identity(
        &nested,
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("second identity")
    .path;
    let first_key = support::project_key::project_key(&first_identity);
    let second_key = support::project_key::project_key(&second_identity);
    assert_ne!(
        first_key, second_key,
        "distinct identities have distinct project keys"
    );
    let first_paths = baseline::state_paths(
        &home,
        &hyphenated,
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("first state paths");
    let second_paths = baseline::state_paths(
        &home,
        &nested,
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("second state paths");
    assert_eq!(
        first_paths.dir,
        home.join("projects")
            .join(first_key)
            .join("protected-paths"),
        "protected state uses the project key, without a second key scheme"
    );
    assert_ne!(
        first_paths.dir, second_paths.dir,
        "protected state is isolated by identity"
    );
    assert_ne!(
        first_paths.identity_marker, second_paths.identity_marker,
        "the baseline's absolute protected path records the identity"
    );

    let first = open_handle(&home, &hyphenated);
    let second = open_handle(&home, &nested);
    let active = first
        .begin(
            &hyphenated,
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("first call begins");
    let second_active = second
        .begin(
            &nested,
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("the distinct identity owns an independent baseline");
    assert!(
        ProtectedPaths::open(
            &home,
            &nested,
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System
        )
        .is_ok(),
        "one identity can open its own baseline while another is active"
    );
    assert!(
        second.note_approved_write(&nested, &nested_file).is_ok(),
        "an approved write updates the matching identity's baseline"
    );
    drop(second_active.guard);
    std::fs::write(&hyphenated_file, b"damaged first project").expect("first path changed");
    drop(active.guard); // Simulate a call that ended before recovery ran.

    let (_nested, nested_startup) = ProtectedPaths::open(
        &home,
        &nested,
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("the other identity has its own state");
    assert!(
        nested_startup.is_none(),
        "the other identity has no stale baseline"
    );
    let (_first, startup) = ProtectedPaths::open(
        &home,
        &hyphenated,
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("the baseline's identity can recover it");
    assert_eq!(
        startup
            .expect("the first project's baseline is recovered")
            .restored,
        vec![".fiber".to_owned()]
    );
    assert_eq!(
        std::fs::read(&hyphenated_file).expect("first file reads"),
        b"hyphenated original",
        "the original identity can still restore its protected path"
    );

    let (second, startup) = ProtectedPaths::open(
        &home,
        &nested,
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("second project opens");
    assert!(
        startup.is_none(),
        "the state directory is free after recovery"
    );
    assert_eq!(
        std::fs::read(&nested_file).expect("second file reads"),
        b"nested original",
        "the second identity's protected path is untouched"
    );
    let active = second
        .begin(
            &nested,
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("second call snapshots its own project");
    std::fs::write(&nested_file, b"damaged second project").expect("second path changed");
    assert_eq!(active.guard.finish().restored, vec![".fiber".to_owned()]);
    assert_eq!(
        std::fs::read(&nested_file).expect("second file reads after restore"),
        b"nested original",
        "the second identity restores only its own baseline"
    );
}

#[cfg(unix)]
#[test]
fn a_baseline_identity_is_recognized_through_a_workspace_symlink() {
    let root = fakes::TempDir::new("fiber-protected-identity-symlink");
    let project = root.path().join("project");
    let fiber = project.join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir");
    let protected = fiber.join("keep.txt");
    std::fs::write(&protected, b"original").expect("protected file");
    let alias = root.path().join("alias");
    std::os::unix::fs::symlink(&project, &alias).expect("workspace symlink");

    let home = protected_home(&root);
    let handle = open_handle(&home, &project);
    let active = handle
        .begin(
            &project,
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("call begins");
    std::fs::write(&protected, b"changed").expect("protected file changed");
    drop(active.guard);

    let (_alias_handle, startup) = ProtectedPaths::open(
        &home,
        &alias,
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("alias opens");
    let report = startup.expect("the recorded baseline belongs to this project");
    assert_eq!(report.restored, vec![".fiber".to_owned()]);
    assert_eq!(
        std::fs::read(&protected).expect("protected file reads"),
        b"original",
        "the alias finds and restores the same project's baseline"
    );
}

#[test]
fn a_workspace_no_project_key_can_name_fails_before_spawn() {
    let dir = fakes::TempDir::new("fiber-protected-bad-key");
    let home = protected_home(&dir);
    let handle = open_handle(&home, dir.path());
    // A NUL byte survives the slug but no project key can name it.
    let bad = dir.path().join("no\0key");
    let error = handle
        .begin(
            &bad,
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect_err("no key names the workspace");
    assert!(
        error.to_string().contains("is not a project key"),
        "the failure names the key: {error}"
    );
    assert!(
        !home.join("projects").exists(),
        "the failed begin records nothing"
    );
}

/// No baseline file exists under `home`.
fn no_baseline_yet(home: &std::path::Path) {
    let projects = home.join("projects");
    if let Ok(entries) = std::fs::read_dir(&projects) {
        for project in entries.flatten() {
            assert!(
                !project
                    .path()
                    .join("protected-paths")
                    .join("baseline.json")
                    .is_file(),
                "no baseline is recorded yet"
            );
        }
    }
}

#[test]
fn an_approved_write_advances_the_baseline() {
    let workspace = fakes::TempDir::new("fiber-protected-approved");
    let fiber = workspace.path().join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    let protected = fiber.join("keep.txt");
    std::fs::write(&protected, b"original").expect("file written");
    let home = protected_home(&workspace);
    let handle = open_handle(&home, workspace.path());
    // An unrelated path is a no-op, even before any baseline exists.
    handle
        .note_approved_write(workspace.path(), &workspace.path().join("unrelated.txt"))
        .expect("an unrelated path is a no-op");
    no_baseline_yet(&home);
    let begin = handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin snapshots");
    // Fiber's own write lands, then advances the entry under the lock.
    std::fs::write(&protected, b"approved").expect("file written");
    handle
        .note_approved_write(workspace.path(), &protected)
        .expect("an approved write advances");
    handle
        .note_approved_write(workspace.path(), &workspace.path().join("unrelated.txt"))
        .expect("an unrelated path is a no-op");
    let report = begin.guard.finish();
    assert!(
        report.is_empty(),
        "an approved write is never restored away"
    );
    assert_eq!(
        std::fs::read(&protected).expect("file reads"),
        b"approved",
        "the approved value stands"
    );
}

#[test]
fn a_shell_side_change_after_an_approved_write_still_restores() {
    let workspace = fakes::TempDir::new("fiber-protected-approved-shell");
    let fiber = workspace.path().join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    let protected = fiber.join("keep.txt");
    std::fs::write(&protected, b"original").expect("file written");
    let home = protected_home(&workspace);
    let handle = open_handle(&home, workspace.path());
    let begin = handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin snapshots");
    std::fs::write(&protected, b"approved").expect("file written");
    handle
        .note_approved_write(workspace.path(), &protected)
        .expect("an approved write advances");
    // The shell then changes the same path: the approved value is what
    // the call's end compares against.
    std::fs::write(&protected, b"shell").expect("file written");
    let report = begin.guard.finish();
    assert_eq!(report.restored, vec![".fiber".to_owned()]);
    assert_eq!(
        std::fs::read(&protected).expect("file reads"),
        b"approved",
        "the shell change is restored to the approved value"
    );
}

#[test]
fn a_symlink_to_a_matching_file_is_restored_as_a_file() {
    // A symlink to a file with identical bytes and permissions is a
    // changed symlink, never an unchanged file: the compare checks the
    // entry type without following links.
    let workspace = fakes::TempDir::new("fiber-protected-symlink-file");
    let fiber = workspace.path().join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    let protected = fiber.join("keep.txt");
    std::fs::write(&protected, b"same bytes").expect("file written");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&protected, std::fs::Permissions::from_mode(0o644))
            .expect("mode set");
    }
    let home = protected_home(&workspace);
    let handle = open_handle(&home, workspace.path());
    let begin = handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin snapshots");
    let target = fiber.join("target.txt");
    std::fs::write(&target, b"same bytes").expect("target written");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644))
            .expect("mode set");
    }
    std::fs::remove_file(&protected).expect("file removed");
    #[cfg(unix)]
    std::os::unix::fs::symlink("target.txt", &protected).expect("symlink created");
    assert_eq!(
        std::fs::read(&protected).expect("symlink reads through"),
        b"same bytes",
        "the fixture really matches through the link"
    );
    let report = begin.guard.finish();
    assert_eq!(report.restored, vec![".fiber".to_owned()]);
    assert!(
        std::fs::symlink_metadata(&protected)
            .expect("metadata reads")
            .file_type()
            .is_file(),
        "the symlink is restored to its baseline file type"
    );
    assert_eq!(
        std::fs::read(&protected).expect("file reads"),
        b"same bytes",
        "the baseline bytes stand"
    );
}

#[test]
fn a_baseline_read_failure_at_finish_is_reported_not_empty() {
    // A compare or baseline-read failure at finish never becomes an empty
    // report: it lands as a `failed` entry naming the baseline and its
    // cause (`docs/sandbox.md`, "Protected paths").
    let workspace = fakes::TempDir::new("fiber-protected-finish-fail");
    let fiber = workspace.path().join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    std::fs::write(fiber.join("keep.txt"), b"original").expect("file written");
    let home = protected_home(&workspace);
    let handle = open_handle(&home, workspace.path());
    let begin = handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin snapshots");
    std::fs::write(baseline_file(&home), b"not json").expect("baseline corrupted");
    let report = begin.guard.finish();
    assert!(
        report.restored.is_empty(),
        "nothing is reported as restored: {report:?}"
    );
    assert_eq!(
        report.failed.len(),
        1,
        "the failure is reported: {report:?}"
    );
    assert_eq!(report.failed[0].path, "baseline.json");
    assert!(
        !report.failed[0].message.is_empty(),
        "the error is named: {report:?}"
    );
    assert!(
        !report.is_empty(),
        "a failed restore is never reported as success: {report:?}"
    );
    assert!(
        !report.is_empty(),
        "the result carries the failure: {report:?}"
    );
    assert_eq!(
        report.warning_lines().len(),
        1,
        "the warning carries the failure"
    );
}

#[cfg(unix)]
#[test]
fn a_failed_baseline_update_reaches_the_caller_and_keeps_the_approved_write() {
    // The read-only state directory blocks atomic replacement but leaves the
    // old baseline file writable. This exercises the in-memory guard path and
    // ensures another session fails closed on the invalidated disk baseline.
    use std::os::unix::fs::PermissionsExt as _;

    let workspace = fakes::TempDir::new("fiber-protected-approved-fail");
    let fiber = workspace.path().join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    let protected = fiber.join("keep.txt");
    std::fs::write(&protected, b"original").expect("file written");
    let home = protected_home(&workspace);
    let handle = open_handle(&home, workspace.path());
    let begin = handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin snapshots");
    std::fs::write(&protected, b"approved").expect("approved lands");
    let state_dir = baseline_file(&home)
        .parent()
        .expect("the baseline has a parent")
        .to_path_buf();
    std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o555))
        .expect("state directory becomes read-only");
    let error = handle
        .note_approved_write(workspace.path(), &protected)
        .expect_err("the baseline failure propagates");
    let other_handle = open_handle(&home, workspace.path());
    let other_error = other_handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect_err("another session fails closed on the invalid baseline");
    let report = begin.guard.finish();
    std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o755))
        .expect("state directory becomes writable again");

    assert!(!error.is_empty(), "the failure names its cause: {error}");
    assert!(
        !other_error.message.is_empty(),
        "the other session fails closed with a cause"
    );
    assert_eq!(
        std::fs::read(&protected).expect("file reads"),
        b"approved",
        "the approved write survives the holder's end"
    );
    assert!(
        report.restored.is_empty(),
        "nothing is restored over the approved write: {report:?}"
    );
    assert!(
        report
            .failed
            .iter()
            .any(|failure| failure.path == "baseline.json"),
        "the baseline failure is named: {report:?}"
    );

    let begin = handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("the pending entry is persisted before the next call");
    assert_eq!(
        std::fs::read(&protected).expect("file reads"),
        b"approved",
        "the stale on-disk baseline is never used"
    );
    begin.guard.finish();
}

#[test]
fn an_unreadable_protected_file_fails_begin_before_spawn() {
    // Capture that cannot be recorded fails before spawn: an unreadable
    // protected file is never snapshotted as empty bytes.
    let workspace = fakes::TempDir::new("fiber-protected-unreadable");
    let fiber = workspace.path().join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    let protected = fiber.join("keep.txt");
    std::fs::write(&protected, b"secret").expect("file written");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&protected, std::fs::Permissions::from_mode(0o000))
            .expect("mode removed");
    }
    if std::fs::read(&protected).is_ok() {
        // A privileged runner still reads through the mode: nothing here
        // can fail, so the test proves nothing and stops.
        return;
    }
    let home = protected_home(&workspace);
    let handle = open_handle(&home, workspace.path());
    let error = handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect_err("an unrecordable baseline stops the call");
    assert!(!error.to_string().is_empty(), "the failure names its cause");
}

#[test]
fn an_unreadable_protected_file_fails_the_end_compare() {
    // The baseline records the readable file, but the end cannot read it
    // back: the compare fails with the path and its cause, and nothing is
    // reported as restored over the unreadable file.
    let workspace = fakes::TempDir::new("fiber-protected-unreadable-end");
    let fiber = workspace.path().join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    let protected = fiber.join("keep.txt");
    std::fs::write(&protected, b"original").expect("file written");
    let home = protected_home(&workspace);
    let handle = open_handle(&home, workspace.path());
    let begin = handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin snapshots");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&protected, std::fs::Permissions::from_mode(0o000))
            .expect("mode removed");
    }
    if std::fs::read(&protected).is_ok() {
        // A privileged runner still reads through the mode: nothing here
        // can fail, so the test proves nothing and stops.
        return;
    }
    let report = begin.guard.finish();
    assert!(
        report.restored.is_empty(),
        "nothing is reported as restored: {report:?}"
    );
    assert_eq!(
        report.failed.len(),
        1,
        "the compare failure is reported: {report:?}"
    );
    assert_eq!(report.failed[0].path, ".fiber");
    assert!(
        report.failed[0].message.contains("could not be compared"),
        "the error names its cause: {report:?}"
    );
    assert!(
        std::fs::symlink_metadata(&protected).is_ok(),
        "the unreadable file is left alone"
    );
}

#[test]
fn setup_fails_closed_when_the_state_cannot_be_recorded() {
    let workspace = fakes::TempDir::new("fiber-protected-unwritable");
    let file = workspace.path().join("file-home");
    std::fs::write(&file, b"x").expect("file written");
    let error = ProtectedPaths::open(
        &file,
        workspace.path(),
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect_err("no state is recorded");
    assert!(
        !error.to_string().is_empty(),
        "the failure names its cause: {error}"
    );
}

#[test]
fn a_corrupt_baseline_fails_the_call_closed() {
    let workspace = fakes::TempDir::new("fiber-protected-corrupt");
    std::fs::create_dir_all(workspace.path().join(".fiber")).expect("fiber dir created");
    let home = protected_home(&workspace);
    let handle = open_handle(&home, workspace.path());
    let begin = handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin snapshots");
    let baseline = baseline_file(&home);
    drop(begin.guard);
    std::fs::write(&baseline, b"not json").expect("baseline corrupted");
    let error = handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect_err("a corrupt baseline stops the call");
    assert!(!error.to_string().is_empty(), "the failure names its cause");
}

#[test]
fn broken_git_discovery_fails_begin_before_spawn() {
    // A repository git cannot read is incomplete discovery, not a plain
    // directory: the call fails before spawn instead of running with a
    // workspace-only baseline that leaves the shared config, hooks and
    // worktree pointers unprotected.
    let repo = fakes::git::repo("fiber-protected-broken-discovery");
    let home = protected_home(&repo);
    let handle = open_handle(&home, repo.path());
    std::fs::write(repo.path().join(".git/config"), b"garbage{{{").expect("config broken");
    let listed = baseline::enumerate(repo.path()).expect_err("no listing from broken git");
    assert!(
        listed.contains("could not be listed"),
        "the listing failure names its cause: {listed}"
    );
    let error = handle
        .begin(
            repo.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect_err("broken discovery stops the call");
    assert!(
        error.to_string().contains("could not be read"),
        "the failure names its cause: {error}"
    );
}

#[test]
fn an_empty_worktree_listing_fails_closed() {
    // `git worktree list` proved the repository, so a listing that names
    // no checkout is incomplete discovery, never a single checkout.
    let workspace = fakes::TempDir::new("fiber-protected-empty-list");
    let error = baseline::parse_worktrees(workspace.path(), b"")
        .expect_err("an empty listing stops the call");
    assert!(
        error.contains("listed none"),
        "the failure names its cause: {error}"
    );
    let names = baseline::parse_worktrees(
        workspace.path(),
        b"worktree /repo\nHEAD abc\n\nworktree /repo/wt\nHEAD abc\n",
    )
    .expect("a listing names its checkouts");
    assert_eq!(names.len(), 2, "every listed checkout is kept");
    assert!(names[0].main, "the first checkout stays the main one");
    assert!(!names[1].main, "later checkouts are linked ones");
}

#[test]
fn symlinks_renames_and_type_swaps_are_restored() {
    let workspace = fakes::TempDir::new("fiber-protected-links");
    let fiber = workspace.path().join(".fiber");
    std::fs::create_dir_all(fiber.join("dir")).expect("dir created");
    std::fs::write(fiber.join("dir").join("file.txt"), b"data").expect("file written");
    #[cfg(unix)]
    std::os::unix::fs::symlink("dir/file.txt", fiber.join("link")).expect("link created");
    let home = protected_home(&workspace);
    let handle = open_handle(&home, workspace.path());
    let begin = handle
        .begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin snapshots");
    // Rename the directory away, replace the link with a file, and add a
    // new symlink the baseline never recorded.
    std::fs::rename(fiber.join("dir"), fiber.join("moved")).expect("dir renamed");
    #[cfg(unix)]
    {
        std::fs::remove_file(fiber.join("link")).expect("link removed");
        std::fs::write(fiber.join("link"), b"now a file").expect("file written");
        std::os::unix::fs::symlink("moved", fiber.join("extra")).expect("link created");
    }
    let report = begin.guard.finish();
    assert!(
        fiber.join("dir").join("file.txt").is_file(),
        "the rename is undone"
    );
    assert!(!fiber.join("moved").exists(), "the renamed dir is gone");
    #[cfg(unix)]
    {
        assert_eq!(
            std::fs::read_link(fiber.join("link")).expect("link reads"),
            std::path::Path::new("dir/file.txt"),
            "the link target is restored"
        );
        assert!(
            !fiber.join("extra").exists(),
            "an unrecorded link is removed"
        );
    }
    assert_eq!(report.restored, vec![".fiber".to_owned()]);
}

#[test]
fn overlapping_calls_share_one_baseline_and_restore_once() {
    let repo = fakes::git::repo("fiber-protected-overlap");
    let other = linked(repo.path(), "wt1");
    let fiber = repo.path().join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    std::fs::write(fiber.join("note.txt"), b"original").expect("note written");
    let home = protected_home(&repo);
    let handle = open_handle(&home, repo.path());
    // Plain receivers are Send but not Sync, so each one waits
    // behind a mutex to cross the scoped-thread boundary.
    let (a_running_tx, a_running_rx) = mpsc::channel::<()>();
    let (b_started_tx, b_started_rx) = mpsc::channel::<()>();
    let (a_done_tx, a_done_rx) = mpsc::channel::<()>();
    let a_running_rx = std::sync::Mutex::new(a_running_rx);
    let b_started_rx = std::sync::Mutex::new(b_started_rx);
    let a_done_rx = std::sync::Mutex::new(a_done_rx);
    let wait = |what: &str, rx: &std::sync::Mutex<mpsc::Receiver<()>>| {
        let rx = rx.lock().expect("the rendezvous locks");
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&rx)
            .unwrap_or_else(|_| panic!("{what}"));
    };
    std::thread::scope(|scope| {
        // B starts while A holds the baseline: it reuses the fixed
        // snapshot and ends with nothing to restore.
        scope.spawn(|| {
            wait("A takes its baseline first", &a_running_rx);
            let begin = handle
                .begin(
                    &other,
                    "git",
                    crate::BASELINE_IDENTITY_BOUND,
                    &support::clock::System,
                )
                .expect("B reuses the live baseline");
            assert!(
                begin.guard.recovered.is_empty(),
                "a reused baseline recovers nothing"
            );
            let baseline = std::fs::read(baseline_file(&home)).expect("the baseline reads");
            b_started_tx.send(()).expect("B signals");
            wait("A ends first", &a_done_rx);
            assert_eq!(
                std::fs::read(baseline_file(&home)).expect("the baseline reads"),
                baseline,
                "the baseline never moves while calls hold it"
            );
            let report = begin.guard.finish();
            assert!(report.is_empty(), "B restores nothing back");
        });
        // A runs on this thread: it restores exactly once.
        let begin = handle
            .begin(
                repo.path(),
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System,
            )
            .expect("A takes the baseline");
        a_running_tx.send(()).expect("A signals");
        wait("B reuses the baseline", &b_started_rx);
        std::fs::write(fiber.join("note.txt"), b"changed").expect("note changed");
        let report = begin.guard.finish();
        assert_eq!(report.restored, vec![".fiber".to_owned()]);
        assert_eq!(
            std::fs::read(fiber.join("note.txt")).expect("note reads"),
            b"original",
            "A restores"
        );
        a_done_tx.send(()).expect("A signals");
    });
}

#[cfg(target_os = "linux")]
mod linux_signal {
    use super::super::protected::{ProtectedPaths, linux_policy, supervisor, supervisor_rules};
    use super::{open_handle, protected_home};

    /// The supervisor under test: distinct session and hub identities, so
    /// every rule names both.
    fn two_process() -> super::super::protected::Supervisor {
        super::super::protected::Supervisor {
            session_pid: 100,
            session_pgid: 300,
            hub_pid: 200,
            hub_pgid: 400,
        }
    }

    fn syscalls(rules: &[(i64, Vec<seccompiler::SeccompRule>)]) -> Vec<i64> {
        let mut syscalls: Vec<i64> = rules.iter().map(|(syscall, _)| *syscall).collect();
        syscalls.sort_unstable();
        syscalls
    }

    #[test]
    fn the_narrow_rule_names_only_the_ruled_targets() {
        let rules = supervisor_rules(&two_process()).expect("rules build");
        assert_eq!(
            syscalls(&rules),
            {
                let mut syscalls: Vec<i64> = vec![
                    libc::SYS_kill,
                    libc::SYS_pidfd_open,
                    libc::SYS_tgkill,
                    libc::SYS_tkill,
                ];
                syscalls.sort_unstable();
                syscalls
            },
            "only the ruled syscalls are filtered"
        );
    }

    #[test]
    fn kill_covers_processes_groups_and_everyone_but_never_zero() {
        let rules = supervisor_rules(&two_process()).expect("rules build");
        let kill = rules
            .iter()
            .find(|(syscall, _)| *syscall == libc::SYS_kill)
            .expect("kill is filtered");
        // Five distinct targets: the two processes, the two groups as
        // negative pids, and -1 for every process (`docs/sandbox.md`, "Protected paths",
        // the below-ABI-6 target set).
        assert_eq!(kill.1.len(), 5, "kill names five targets, got {kill:?}");
        let debug = format!("{kill:?}");
        for pid in [100u64, 200] {
            assert!(
                debug.contains(&format!("value: {pid}")),
                "kill names pid {pid}"
            );
        }
        for pgid in [300u64, 400] {
            let neg = 0u64.wrapping_sub(pgid);
            assert!(
                debug.contains(&format!("value: {neg}")),
                "kill names group -{pgid}"
            );
            assert!(
                !debug.contains(&format!("value: {pgid}")),
                "a group is never a bare pid"
            );
        }
        assert!(
            debug.contains(&format!("value: {}", u64::MAX)),
            "kill names -1"
        );
        assert!(
            !debug.contains("value: 0"),
            "pid 0 stays open for the call's own group"
        );
    }

    #[test]
    fn neighbors_of_the_targets_are_not_matched() {
        let rules = supervisor_rules(&two_process()).expect("rules build");
        let debug = format!("{rules:?}");
        for pid in [99u64, 101, 199, 201, 299, 301, 399, 401] {
            assert!(
                !debug.contains(&format!("value: {pid}")),
                "pid {pid} is not a target"
            );
        }
    }

    #[test]
    fn tgkill_covers_both_arguments_and_pidfd_open_covers_only_pids() {
        let rules = supervisor_rules(&two_process()).expect("rules build");
        let tgkill = rules
            .iter()
            .find(|(syscall, _)| *syscall == libc::SYS_tgkill)
            .expect("tgkill is filtered");
        // `docs/sandbox.md`, "Protected paths": tgkill covers both args, pidfd_open covers
        // only pids, tkill covers tids.
        assert_eq!(tgkill.1.len(), 4, "tgkill names both args, got {tgkill:?}");
        let pidfd = rules
            .iter()
            .find(|(syscall, _)| *syscall == libc::SYS_pidfd_open)
            .expect("pidfd_open is filtered");
        assert_eq!(pidfd.1.len(), 2, "pidfd_open names two pids, got {pidfd:?}");
        let tkill = rules
            .iter()
            .find(|(syscall, _)| *syscall == libc::SYS_tkill)
            .expect("tkill is filtered");
        assert_eq!(tkill.1.len(), 2, "tkill names two tids, got {tkill:?}");
    }

    #[test]
    fn one_process_collapses_the_hub_slot() {
        let single = super::super::protected::Supervisor {
            session_pid: 100,
            session_pgid: 300,
            hub_pid: 100,
            hub_pgid: 300,
        };
        let rules = supervisor_rules(&single).expect("rules build");
        let kill = rules
            .iter()
            .find(|(syscall, _)| *syscall == libc::SYS_kill)
            .expect("kill is filtered");
        // `docs/sandbox.md`, "Protected paths": one process collapses the hub slot, so
        // kill names three targets.
        assert_eq!(
            kill.1.len(),
            3,
            "one process names three targets, got {kill:?}"
        );
    }

    /// The project's `protected-paths` directory: the one project under `home`.
    fn state_dir(home: &std::path::Path) -> std::path::PathBuf {
        let mut found = Vec::new();
        for project in std::fs::read_dir(home.join("projects")).expect("projects lists") {
            let project = project.expect("project entry reads");
            found.push(project.path().join("protected-paths"));
        }
        assert_eq!(found.len(), 1, "one project holds one state dir");
        found.pop().expect("one state dir")
    }

    /// A foreign process holds the active lock at `lock`, then dies without
    /// releasing it, proving the operating system releases the lock with
    /// the dead process.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_dead_holders_lock_releases_and_startup_recovers() {
        use std::os::unix::process::CommandExt as _;
        let workspace = fakes::TempDir::new("fiber-protected-crash");
        let fiber = workspace.path().join(".fiber");
        std::fs::create_dir_all(&fiber).expect("fiber dir created");
        std::fs::write(fiber.join("keep.txt"), b"original").expect("file written");
        let home = protected_home(&workspace);
        let handle = open_handle(&home, workspace.path());
        // A call takes its baseline, damages a protected path, and dies
        // before its end: dropping the guard releases the descriptor, as
        // the operating system releases a dead process's descriptors.
        let begin = handle
            .begin(
                workspace.path(),
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System,
            )
            .expect("begin snapshots");
        std::fs::write(fiber.join("keep.txt"), b"changed").expect("file changed");
        let active = state_dir(&home).join("active.lock");
        drop(begin.guard);
        // The holder is a foreign process blocked on stdin, holding the
        // active lock: `echo ready` proves it holds the lock, and `read`
        // holds it until the test kills the group. No wall-clock sleep or
        // poll decides when to proceed (`docs/testing.md`, "Waits and
        // timeouts").
        let mut child = std::process::Command::new("flock");
        child
            .arg("-s")
            .arg(&active)
            .arg("sh")
            .arg("-c")
            .arg("echo ready; read line")
            .process_group(0)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        let mut child = support::spawn::spawn(&mut child)
            .expect("flock holds the active lock in a dead-end process");
        let pid = child.id();
        let _held_stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("piped stdout");
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            use std::io::BufRead as _;
            let mut lines = std::io::BufReader::new(stdout).lines();
            let ready = lines.next().map(|line| line.expect("the holder signals"));
            if ready.as_deref() == Some("ready") {
                let _sent = ready_tx.send(());
            }
        });
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&ready_rx)
            .unwrap_or_else(|_| panic!("the holder takes the lock"));
        // SIGKILL to the holder's group: the spawned child leads its own
        // group, and flock forks the holder keeping the inherited lock
        // descriptor, so killing the parent alone leaves the lock held. The
        // wait reaps the direct child on every path past this point.
        support::group::signal(pid, rustix::process::Signal::KILL).expect("the holder dies");
        child.wait().expect("the holder reaps");
        // Nobody holds the active lock anymore: the kernel frees the last
        // descriptor at death. One blocking take proves the release, on a
        // thread with the test's deadline, never a poll loop.
        let (released_tx, released_rx) = std::sync::mpsc::channel();
        let released = active.clone();
        std::thread::spawn(move || {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&released)
                .expect("the lock opens");
            file.lock().expect("the dead holder released the lock");
            file.unlock().expect("the probe releases");
            let _sent = released_tx.send(());
        });
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&released_rx)
            .unwrap_or_else(|_| panic!("the dead holder released the lock"));
        // The next session start restores the abandoned damage and drops
        // the stale baseline.
        let (_, startup) = ProtectedPaths::open(
            &home,
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("open recovers");
        let report = startup.expect("a stale baseline reports");
        assert_eq!(report.restored, vec![".fiber".to_owned()]);
        assert_eq!(
            std::fs::read(fiber.join("keep.txt")).expect("file reads"),
            b"original",
            "startup recovery restores"
        );
        assert!(
            !state_dir(&home).join("baseline.json").exists(),
            "startup recovery drops the baseline"
        );
    }

    #[test]
    fn the_policy_matches_the_kernel_capability() {
        use landlock::{Access as _, Compatible as _, RulesetAttr as _};
        let supported = landlock::Ruleset::default()
            .set_compatibility(landlock::CompatLevel::HardRequirement)
            .handle_access(landlock::AccessFs::from_all(landlock::ABI::V6))
            .and_then(|ruleset| ruleset.create())
            .is_ok();
        let policy = linux_policy().expect("policy selects");
        if supported {
            assert_eq!(
                policy,
                super::super::protected::LinuxPolicy::LandlockSignalScope,
                "ABI 6 and above uses Landlock signal scope"
            );
        } else {
            let super::super::protected::LinuxPolicy::SupervisorSeccomp(rules) = policy else {
                panic!("below ABI 6 uses the supervisor seccomp policy");
            };
            // `docs/sandbox.md`, "Protected paths": below ABI 6 the policy denies kill,
            // tkill, tgkill and pidfd_open.
            assert_eq!(syscalls(&rules).len(), 4);
        }
    }

    #[test]
    fn collection_names_this_process() {
        let collected = supervisor();
        assert_eq!(collected.session_pid, std::process::id());
        assert!(collected.session_pgid != 0, "the session group is real");
        assert!(collected.hub_pid != 0, "the hub slot is real");
    }

    #[test]
    fn the_compiled_filter_keeps_socket_denials_beside_supervisor_rules() {
        let rules = supervisor_rules(&two_process()).expect("rules build");
        let program = super::super::compile_seccomp(&rules).expect("filter compiles");
        // Instruction classes from the kernel's filter header: the low
        // three bits name the class, so a jump comparing a number keeps
        // working whatever addressing the compiler chose.
        const JUMP: u16 = 0x05;
        const RETURN: u16 = 0x06;
        // Every denied call is compared by number: a jump on the syscall
        // number reaches the refusal below, so a dropped entry with no
        // comparison to make cannot deny.
        for denied in [
            libc::SYS_socket,
            libc::SYS_connect,
            libc::SYS_bind,
            libc::SYS_listen,
            libc::SYS_accept,
            libc::SYS_accept4,
            libc::SYS_io_uring_setup,
        ] {
            let want = u32::try_from(denied).expect("denied syscall number fits in u32");
            assert!(
                program
                    .iter()
                    .any(|instruction| instruction.code & 0x07 == JUMP && instruction.k == want),
                "the filter compares {denied}"
            );
        }
        // The refusal the comparisons reach: EPERM, the errno the sandbox
        // promises for denied calls.
        const EPERM_RETURN: u32 = 0x0005_0000 | libc::EPERM as u32;
        assert!(
            program
                .iter()
                .any(|instruction| instruction.code & 0x07 == RETURN
                    && instruction.k == EPERM_RETURN),
            "the filter returns EPERM"
        );
    }
}

// A registration made during a confined call is rolled back at its end
// (`docs/sandbox.md`, "Protected paths"). These tests build every `begin`
// with a fake clock and a day-long identity bound, so no test reads or waits
// on the real clock.

#[cfg(target_os = "linux")]
/// The identity bound of the registry tests: a day, far beyond the fake
/// clock's advance while one git child runs.
const REGISTRY_IDENTITY_BOUND: std::time::Duration = std::time::Duration::from_secs(86_400);

#[cfg(target_os = "linux")]
/// Begins a confined call in `workspace` under a fake clock.
fn begin_on_fake_clock(handle: &ProtectedPaths, workspace: &Path) -> super::protected::Begin {
    let clock = fakes::clock::FakeClock::new();
    handle
        .begin(workspace, "git", REGISTRY_IDENTITY_BOUND, clock.as_ref())
        .expect("begin snapshots")
}

#[cfg(target_os = "linux")]
/// What a confined command that registers a second worktree and keeps state
/// in it leaves behind.
fn register_worktree_with_fiber_state(repo: &Path, name: &str) -> PathBuf {
    fakes::git::git(repo, &["worktree", "add", "--detach", name, "HEAD"]);
    let root = repo.join(name);
    std::fs::create_dir_all(root.join(".fiber")).expect("state directory is created");
    std::fs::write(root.join(".fiber/state"), b"x").expect("state is written");
    root
}

#[cfg(target_os = "linux")]
#[test]
fn an_outside_worktree_added_during_a_linked_call_survives_finish() {
    // A private boundary gives the outside git process a deterministic pause
    // between begin and finish; losing another job's registration is real harm.
    let repo = fakes::git::repo("fiber-outside-worktree");
    let active = linked(repo.path(), "active");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, &active);
    let begin = begin_with_folders(&handle, &active, &linked_folders(&active));
    let added = register_worktree_with_fiber_state(repo.path(), "outside");
    let before = std::process::Command::new("git")
        .arg("-C")
        .arg(&added)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .expect("outside worktree can be queried");
    assert!(before.status.success(), "outside registration starts valid");

    let report = begin.guard.finish();

    let after = std::process::Command::new("git")
        .arg("-C")
        .arg(&added)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .expect("outside worktree can be queried after finish");
    assert!(
        after.status.success(),
        "outside git status: {after:?}; {report:?}"
    );
    assert_eq!(
        after.stdout, before.stdout,
        "finish must leave the outside worktree registered; {report:?}"
    );
    assert!(
        added.join(".fiber/state").is_file(),
        "outside state survives; {report:?}"
    );
}

#[cfg(target_os = "linux")]
/// Explicit grants avoid the fixture's temp parent granting the whole clone.
fn linked_folders(workspace: &Path) -> Vec<PathBuf> {
    let pointer = std::fs::read_to_string(workspace.join(".git")).expect("pointer reads");
    vec![
        workspace.canonicalize().expect("workspace resolves"),
        super::pointer_gitdir(workspace, &pointer).expect("linked Git data resolves"),
    ]
}

#[cfg(target_os = "linux")]
fn begin_with_folders(
    handle: &ProtectedPaths,
    workspace: &Path,
    folders: &[PathBuf],
) -> super::protected::Begin {
    let clock = fakes::clock::FakeClock::new();
    let begin = handle
        .begin_tracked(workspace, "git", REGISTRY_IDENTITY_BOUND, clock.as_ref())
        .expect("begin snapshots");
    super::protected::provenance::record(&begin.guard.dir.baseline, folders)
        .expect("grants recorded before the call");
    begin
}

#[cfg(target_os = "linux")]
#[test]
fn outside_worktree_removal_during_and_between_calls_stays_removed() {
    let repo = fakes::git::repo("fiber-outside-removal");
    let active = linked(repo.path(), "active");
    let during = register_worktree_with_fiber_state(repo.path(), "during");
    let between = register_worktree_with_fiber_state(repo.path(), "between");
    let home = protected_home(&repo);
    let alias = home.join("clone-alias");
    std::fs::create_dir_all(&home).expect("create home");
    std::os::unix::fs::symlink(repo.path(), &alias).expect("alias the clone");
    std::fs::write(
        during.join(".git"),
        format!(
            "gitdir: {}\n",
            alias.join(".git/worktrees/during").display()
        ),
    )
    .expect("use a valid aliased admin path");
    let handle = open_on_fake_clock(&home, &active);
    let mut folders = linked_folders(&active);
    // Even granting the removed checkout cannot remove its admin directory.
    folders.push(during.clone());
    folders.push(between.clone());
    let begin = begin_with_folders(&handle, &active, &folders);
    fakes::git::git(repo.path(), &["worktree", "remove", "--force", "during"]);
    let report = begin.guard.finish();
    assert!(
        report.is_empty(),
        "outside removal is not restored: {report:?}"
    );
    assert!(
        !during.exists(),
        "finish must not resurrect the removed checkout"
    );
    fakes::git::git(repo.path(), &["worktree", "remove", "--force", "between"]);
    let next = begin_with_folders(&handle, &active, &linked_folders(&active));
    assert!(
        !between.exists(),
        "begin must not resurrect a removed checkout"
    );
    assert!(next.guard.finish().is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn symlinked_workspace_restores_its_own_protected_paths() {
    // Explicit grants isolate the workspace from the fixture's writable temp
    // parent. Private begin/finish provides a deterministic mutation boundary.
    let workspace = fakes::TempDir::new("fiber-aliased-protection");
    let home = protected_home(&workspace);
    let aliases = fakes::TempDir::new("fiber-workspace-alias");
    let alias = aliases.path().join("workspace-alias");
    std::os::unix::fs::symlink(workspace.path(), &alias).expect("alias the workspace");
    let fiber = workspace.path().join(".fiber");
    std::fs::create_dir(&fiber).expect("create state");
    std::fs::write(fiber.join("state"), b"original").expect("write state");
    let handle = open_on_fake_clock(&home, &alias);
    let folders = [workspace.path().canonicalize().expect("workspace resolves")];
    for remove in [false, true] {
        let begin = begin_with_folders(&handle, &alias, &folders);
        if remove {
            std::fs::remove_dir_all(&fiber).expect("remove state");
        } else {
            std::fs::write(fiber.join("state"), b"changed and longer").expect("change state");
            std::fs::write(fiber.join("new"), b"new state").expect("add state");
            std::fs::write(alias.join(".git"), b"new invalid pointer").expect("add pointer");
        }
        let report = begin.guard.finish();
        assert!(report.failed.is_empty(), "restore succeeds: {report:?}");
        assert_eq!(
            std::fs::read(fiber.join("state")).expect("state restores"),
            b"original"
        );
        assert!(!fiber.join("new").exists(), "unrecorded state is removed");
        assert!(
            !alias.join(".git").exists(),
            "unrecorded pointer is removed"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn prepare_refuses_when_grants_cannot_be_persisted() {
    // A readable baseline and lock allow prepare to reach the provenance
    // write, but a read-only parent prevents its atomic replacement.
    let workspace = fakes::TempDir::new("fiber-grant-write-failure");
    let home = protected_home(&workspace);
    let handle = open_on_fake_clock(&home, workspace.path());
    let clock = fakes::clock::FakeClock::new();
    let begin = handle
        .begin_tracked(
            workspace.path(),
            "git",
            REGISTRY_IDENTITY_BOUND,
            clock.as_ref(),
        )
        .expect("tracked baseline starts");
    let path = &begin.guard.dir.baseline;
    let before = baseline::read_baseline(path).expect("baseline reads");
    assert!(before.writable_folders.as_ref().is_some_and(Vec::is_empty));
    let settings_home = fixture();
    let settings = workspace_settings(settings_home.path());
    let dir = path.parent().expect("baseline parent");
    assert!(made_unwritable(dir), "test requires permission enforcement");
    let result = super::prepare(&settings, workspace.path(), Some(path));
    made_writable(dir);
    let error = result
        .err()
        .expect("a call must not run with unrecorded grants");
    assert!(matches!(error, super::SetupError::Open { path: failed, .. } if failed == *path));
    let after = baseline::read_baseline(path).expect("baseline remains readable");
    assert!(after.writable_folders.as_ref().is_some_and(Vec::is_empty));
    assert!(begin.guard.finish().is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn outside_registration_survives_dead_session_recovery_without_quarantine() {
    let repo = fakes::git::repo("fiber-outside-recovery");
    let active = linked(repo.path(), "active");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, &active);
    let begin = begin_with_folders(&handle, &active, &linked_folders(&active));
    let added = register_worktree_with_fiber_state(repo.path(), "outside");
    drop(begin.guard);
    drop(handle);
    let clock = fakes::clock::FakeClock::new();
    let (reopened, report) = ProtectedPaths::open(
        &home,
        &active,
        "git",
        REGISTRY_IDENTITY_BOUND,
        clock.as_ref(),
    )
    .expect("dead session recovers");
    assert!(
        report.is_none_or(|report| report.is_empty()),
        "nothing is quarantined"
    );
    assert!(!repo.path().join(".git/fiber-quarantine").exists());
    assert!(added.join(".git").is_file());
    assert!(added.join(".fiber/state").is_file());
    fakes::git::git(&added, &["status", "--porcelain"]);
    let next = begin_with_folders(&reopened, &active, &linked_folders(&active));
    assert!(next.guard.finish().is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn outside_config_edits_survive_but_truncate_and_chmod_restore() {
    use std::os::unix::fs::PermissionsExt as _;
    let repo = fakes::git::repo("fiber-outside-config");
    let active = linked(repo.path(), "active");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, &active);
    let config = repo.path().join(".git/config");
    let mode = std::fs::metadata(&config)
        .expect("config metadata")
        .permissions()
        .mode();
    let mut edited = std::fs::read(&config).expect("config reads");
    edited.extend_from_slice(b"\n[ticket]\n\toutside = kept\n");
    let begin = begin_with_folders(&handle, &active, &linked_folders(&active));
    // An approved write advances the contents, not the provenance.
    let mut approved = std::fs::read(&config).expect("config reads");
    approved.extend_from_slice(b"\n[ticket]\n\tapproved = kept\n");
    std::fs::write(&config, &approved).expect("approved config write");
    handle
        .note_approved_write(&active, &config)
        .expect("approved write advances baseline");
    std::fs::write(&config, &edited).expect("outside edits config");
    assert!(begin.guard.finish().is_empty());
    assert_eq!(std::fs::read(&config).expect("config reads"), edited);
    for zeros in [false, true] {
        let begin = begin_with_folders(&handle, &active, &linked_folders(&active));
        let mut truncated = edited[..8].to_vec();
        if zeros {
            truncated.resize(edited.len() + 5, 0);
        }
        std::fs::write(&config, truncated).expect("truncate config");
        let report = begin.guard.finish();
        assert!(report.failed.is_empty(), "truncate restores: {report:?}");
        assert_eq!(std::fs::read(&config).expect("config reads"), edited);
    }
    let begin = begin_with_folders(&handle, &active, &linked_folders(&active));
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o0)).expect("chmod config");
    let report = begin.guard.finish();
    assert!(report.failed.is_empty(), "chmod restores: {report:?}");
    assert_eq!(
        std::fs::metadata(&config)
            .expect("config metadata")
            .permissions()
            .mode(),
        mode
    );
    assert_eq!(std::fs::read(&config).expect("config reads"), edited);
}

#[cfg(target_os = "linux")]
#[test]
fn outside_protected_directories_are_compared_file_by_file() {
    let repo = fakes::git::repo("fiber-outside-protected-trees");
    let active = linked(repo.path(), "active");
    let other = register_worktree_with_fiber_state(repo.path(), "other");
    let hook = repo.path().join(".git/hooks/kept");
    std::fs::write(&hook, b"old hook").expect("hook writes");
    let state = other.join(".fiber/state");
    std::fs::write(&state, b"old state").expect("state writes");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, &active);
    let begin = begin_with_folders(&handle, &active, &linked_folders(&active));
    std::fs::write(&hook, b"outside hook edit").expect("outside edits hook");
    std::fs::write(hook.with_file_name("new"), b"new hook").expect("outside adds hook");
    std::fs::write(&state, b"old").expect("truncate state");
    std::fs::write(state.with_file_name("new"), b"new state").expect("outside adds state");
    let report = begin.guard.finish();
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(
        std::fs::read(&hook).expect("hook reads"),
        b"outside hook edit"
    );
    assert_eq!(
        std::fs::read(hook.with_file_name("new")).expect("new hook reads"),
        b"new hook"
    );
    assert_eq!(std::fs::read(&state).expect("state reads"), b"old state");
    assert_eq!(
        std::fs::read(state.with_file_name("new")).expect("new state reads"),
        b"new state"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn wide_and_legacy_calls_keep_full_registration_protection() {
    for case in ["main", "clone-grant", "legacy", "overlap"] {
        let repo = fakes::git::repo("fiber-wide-registration");
        let active = linked(repo.path(), "active");
        let workspace = if case == "main" { repo.path() } else { &active };
        let home = protected_home(&repo);
        let handle = open_on_fake_clock(&home, workspace);
        let folders = if matches!(case, "main" | "clone-grant") {
            vec![repo.path().canonicalize().expect("clone resolves")]
        } else {
            linked_folders(&active)
        };
        let begin = begin_with_folders(&handle, workspace, &folders);
        if case == "legacy" {
            let path = &begin.guard.dir.baseline;
            let mut value: serde_json::Value =
                serde_json::from_slice(&std::fs::read(path).expect("baseline reads"))
                    .expect("baseline JSON");
            value
                .as_object_mut()
                .expect("baseline object")
                .remove("writable_folders");
            std::fs::write(path, serde_json::to_vec(&value).expect("baseline JSON"))
                .expect("legacy baseline writes");
        }
        let overlap = (case == "overlap").then(|| {
            begin_with_folders(
                &handle,
                workspace,
                &[repo.path().canonicalize().expect("clone resolves")],
            )
        });
        let added = register_worktree_with_fiber_state(repo.path(), "new");
        let config = repo.path().join(".git/config");
        let original = std::fs::read(&config).expect("config reads");
        let mut changed = original.clone();
        changed.extend_from_slice(b"\n[ticket]\n\toutside = undone\n");
        std::fs::write(&config, changed).expect("config changes");
        let report = begin.guard.finish();
        assert!(report.failed.is_empty(), "{case}: {report:?}");
        assert!(
            !added.join(".git").exists(),
            "{case} rolls back registration"
        );
        assert!(!added.join(".fiber").exists(), "{case} rolls back state");
        assert_eq!(
            std::fs::read(&config).expect("config reads"),
            original,
            "{case}"
        );
        if let Some(overlap) = overlap {
            assert!(overlap.guard.finish().is_empty());
            let later = begin_with_folders(&handle, &active, &linked_folders(&active));
            let added = register_worktree_with_fiber_state(repo.path(), "later");
            assert!(
                later.guard.finish().is_empty(),
                "an ended wide grant is forgotten"
            );
            assert!(
                added.join(".git").is_file(),
                "the fresh narrow snapshot leaves outside work alone"
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_worktree_registered_mid_call_has_its_fiber_state_removed_at_finish() {
    let repo = fakes::git::repo("fiber-registry-red-worktree");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let begin = begin_on_fake_clock(&handle, repo.path());
    let root = register_worktree_with_fiber_state(repo.path(), "new-wt");

    let report = begin.guard.finish();

    assert!(
        !root.join(".fiber/state").exists(),
        "the state a call kept in a new worktree is removed, got {report:?}"
    );
    assert!(
        report
            .restored
            .contains(&"new-wt/.fiber (removed; the files in new-wt remain)".to_owned()),
        "the removal is reported, got {report:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_submodule_registered_mid_call_is_rolled_back_at_finish() {
    let repo = fakes::git::repo("fiber-registry-red-submodule");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let begin = begin_on_fake_clock(&handle, repo.path());
    let source = fakes::git::repo("fiber-registry-red-source");
    fakes::git::git(
        repo.path(),
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--quiet",
            "--name",
            "acme",
            source.path().to_str().expect("source path is UTF-8"),
            "sub",
        ],
    );
    let module = repo.path().join(".git/modules/acme");
    std::fs::write(module.join("hooks/post-commit"), b"#!/bin/sh\n").expect("a hook is written");
    std::fs::create_dir_all(repo.path().join("sub/.fiber")).expect("state directory is created");
    std::fs::write(repo.path().join("sub/.fiber/state"), b"x").expect("state is written");

    let report = begin.guard.finish();

    assert!(!module.exists(), "the module directory is removed");
    assert!(
        !repo.path().join("sub/.git").exists(),
        "the submodule pointer is removed"
    );
    assert!(
        repo.path().join("sub").is_dir(),
        "the submodule's files remain"
    );
    for label in [
        ".git/modules/acme (removed; the files in sub remain)",
        "sub/.git (removed; the files in sub remain)",
        "sub/.fiber (removed; the files in sub remain)",
    ] {
        assert!(
            report.restored.contains(&label.to_owned()),
            "{label} is reported, got {report:?}"
        );
    }
}

#[cfg(target_os = "linux")]
/// The identity of `workspace` under a fake clock and the day-long bound.
fn identity_on_fake_clock(workspace: &Path) -> baseline::Identity {
    let clock = fakes::clock::FakeClock::new();
    baseline::identity(workspace, "git", REGISTRY_IDENTITY_BOUND, clock.as_ref())
        .expect("the identity resolves")
}

#[cfg(target_os = "linux")]
#[test]
fn discovery_names_every_path_the_snapshot_records_for_worktrees_and_submodules() {
    let repo = fakes::git::repo("fiber-discovery");
    let other = linked(repo.path(), "wt1");
    add_registered_submodule(repo.path());
    let found = identity_on_fake_clock(repo.path());

    let discovered = baseline::discover(repo.path(), &found).expect("discovery succeeds");
    let entries = baseline::snapshot(repo.path()).expect("repository snapshot");

    let roots: Vec<PathBuf> = discovered
        .worktrees
        .iter()
        .map(|worktree| worktree.root.clone())
        .collect();
    assert_eq!(
        roots,
        vec![
            repo.path().canonicalize().expect("repository resolves"),
            other.canonicalize().expect("worktree resolves"),
        ],
        "the main checkout is listed first, then the linked worktree"
    );
    assert!(
        discovered.worktrees.first().is_some_and(|tree| tree.main),
        "the first listed worktree is the main checkout"
    );
    assert_eq!(
        discovered.main_root,
        repo.path().canonicalize().expect("repository resolves")
    );
    assert!(
        !discovered.git_metadata.is_empty(),
        "a repository with a worktree and a submodule has metadata paths"
    );
    for metadata in &discovered.git_metadata {
        assert!(
            entries
                .iter()
                .any(|entry| Path::new(&entry.path) == metadata.path),
            "{} is recorded by the snapshot",
            metadata.path.display()
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn discovery_outside_a_repository_names_the_workspace_alone() {
    let plain = fakes::TempDir::new("fiber-discovery-plain");
    let found = identity_on_fake_clock(plain.path());
    assert!(
        !found.in_repository,
        "a plain directory is not a repository"
    );

    let discovered = baseline::discover(plain.path(), &found).expect("discovery succeeds");

    assert!(
        discovered
            .worktrees
            .iter()
            .all(|tree| tree.main && tree.root == plain.path()),
        "the workspace alone is listed, marked main"
    );
    assert!(!discovered.worktrees.is_empty(), "the workspace is listed");
    assert_eq!(discovered.main_root, plain.path());
    assert!(
        discovered.git_metadata.is_empty(),
        "no metadata paths outside a repository"
    );
}

#[cfg(target_os = "linux")]
/// The entries a snapshot of `repo` records, on a fake clock.
fn recorded_entries(repo: &Path) -> Vec<baseline::Entry> {
    let found = identity_on_fake_clock(repo);
    baseline::snapshot_with_identity(repo, &found).expect("repository snapshot")
}

#[cfg(target_os = "linux")]
/// The end of a call that began in `workspace` against `entries`: the
/// compare, then the registry step.
fn end_of_call(home: &Path, workspace: &Path, entries: &[baseline::Entry]) -> Report {
    let clock = fakes::clock::FakeClock::new();
    let dir = baseline::state_paths(
        home,
        workspace,
        "git",
        REGISTRY_IDENTITY_BOUND,
        clock.as_ref(),
    )
    .expect("state paths resolve");
    let held = baseline::Baseline {
        version: 2,
        entries: entries.to_vec(),
        writable_folders: None,
    };
    registry::restore_entries(&held, &dir, workspace)
}

#[cfg(target_os = "linux")]
/// The labels of `report.restored`, unordered: no test asserts their order.
fn restored_labels(report: &Report) -> std::collections::BTreeSet<String> {
    report.restored.iter().cloned().collect()
}

#[cfg(target_os = "linux")]
fn label_set(labels: &[&str]) -> std::collections::BTreeSet<String> {
    labels.iter().map(|label| (*label).to_owned()).collect()
}

#[cfg(target_os = "linux")]
/// Whether git lists a worktree at a path ending `name`.
fn lists_worktree(repo: &Path, name: &str) -> bool {
    fakes::git::git(repo, &["worktree", "list", "--porcelain"])
        .lines()
        .any(|line| line.starts_with("worktree ") && line.ends_with(name))
}

#[cfg(target_os = "linux")]
/// A registered worktree at `name` on a detached head, with no `.fiber/`.
fn register_worktree(repo: &Path, name: &str) -> PathBuf {
    fakes::git::git(repo, &["worktree", "add", "--detach", name, "HEAD"]);
    repo.join(name)
}

#[cfg(target_os = "linux")]
/// The common git directory of `repo`, canonical.
fn common_dir(repo: &Path) -> PathBuf {
    repo.join(".git")
        .canonicalize()
        .expect("common dir resolves")
}

#[cfg(target_os = "linux")]
/// Adds the submodule `name` at `path` from a fresh source repository.
fn register_submodule(repo: &Path, name: &str, path: &str) {
    let source = fakes::git::repo("fiber-registry-source");
    fakes::git::git(
        repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--quiet",
            "--name",
            name,
            source.path().to_str().expect("source path is UTF-8"),
            path,
        ],
    );
}

#[cfg(target_os = "linux")]
#[test]
fn registry_removes_a_new_worktrees_admin_dir_pointer_and_fiber_state() {
    let repo = fakes::git::repo("fiber-registry-worktree");
    let home = protected_home(&repo);
    linked(repo.path(), "wt1");
    let entries = recorded_entries(repo.path());
    let root = register_worktree_with_fiber_state(repo.path(), "new-wt");
    assert!(lists_worktree(repo.path(), "new-wt"));

    let report = end_of_call(&home, repo.path(), &entries);

    assert!(!repo.path().join(".git/worktrees/new-wt").exists());
    assert!(!root.join(".git").exists());
    assert!(!root.join(".fiber").exists());
    assert!(root.join("file.txt").is_file(), "the tree files remain");
    assert!(lists_worktree(repo.path(), "wt1"), "wt1 is untouched");
    assert!(report.failed.is_empty(), "got {report:?}");
    assert_eq!(
        restored_labels(&report),
        label_set(&[
            ".git/worktrees/new-wt (removed; the files in new-wt remain)",
            "new-wt/.git (removed; the files in new-wt remain)",
            "new-wt/.fiber (removed; the files in new-wt remain)",
        ])
    );
}

#[cfg(target_os = "linux")]
#[test]
fn registry_removes_only_two_paths_for_a_worktree_with_no_fiber_state() {
    let repo = fakes::git::repo("fiber-registry-no-state");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    let root = register_worktree(repo.path(), "new-wt");

    let report = end_of_call(&home, repo.path(), &entries);

    assert!(root.is_dir());
    assert!(report.failed.is_empty(), "got {report:?}");
    assert_eq!(
        restored_labels(&report),
        label_set(&[
            ".git/worktrees/new-wt (removed; the files in new-wt remain)",
            "new-wt/.git (removed; the files in new-wt remain)",
        ])
    );
}

#[cfg(target_os = "linux")]
#[test]
fn registry_removes_a_new_submodules_module_dir_pointer_and_fiber_state() {
    let repo = fakes::git::repo("fiber-registry-submodule");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    register_submodule(repo.path(), "acme", "sub");
    let module = repo.path().join(".git/modules/acme");
    std::fs::write(module.join("hooks/post-commit"), b"#!/bin/sh\n").expect("a hook is written");
    std::fs::create_dir_all(repo.path().join("sub/.fiber")).expect("state directory is created");
    std::fs::write(repo.path().join("sub/.fiber/state"), b"x").expect("state is written");

    let report = end_of_call(&home, repo.path(), &entries);

    assert!(!module.exists());
    assert!(!repo.path().join("sub/.git").exists());
    assert!(!repo.path().join("sub/.fiber").exists());
    assert!(
        repo.path().join("sub/file.txt").is_file(),
        "the files remain"
    );
    assert!(report.failed.is_empty(), "got {report:?}");
    assert_eq!(
        restored_labels(&report),
        // `git submodule add` also writes `.git/config`, which the compare
        // restores.
        label_set(&[
            ".git/config",
            ".git/modules/acme (removed; the files in sub remain)",
            "sub/.git (removed; the files in sub remain)",
            "sub/.fiber (removed; the files in sub remain)",
        ])
    );
}

#[cfg(target_os = "linux")]
#[test]
fn registry_names_every_removed_path_with_its_files_remaining() {
    let repo = fakes::git::repo("fiber-registry-warnings");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    register_worktree_with_fiber_state(repo.path(), "new-wt");

    let report = end_of_call(&home, repo.path(), &entries);

    let lines: std::collections::BTreeSet<String> = report.warning_lines().into_iter().collect();
    assert_eq!(
        lines,
        label_set(&[
            "Protected path .git/worktrees/new-wt (removed; the files in new-wt remain) changed while a confined call ran; Fiber restored it.",
            "Protected path new-wt/.git (removed; the files in new-wt remain) changed while a confined call ran; Fiber restored it.",
            "Protected path new-wt/.fiber (removed; the files in new-wt remain) changed while a confined call ran; Fiber restored it.",
        ])
    );
}

#[cfg(target_os = "linux")]
/// Asserts a candidate that did not verify: one `failed` entry naming
/// `root`, nothing restored, and the victim's state intact.
fn assert_kept_with_one_failure(report: &Report, root: &str, state: &Path) {
    assert!(
        report.restored.is_empty(),
        "nothing is removed, got {report:?}"
    );
    assert_eq!(
        report
            .failed
            .iter()
            .map(|failure| failure.path.as_str())
            .collect::<std::collections::BTreeSet<_>>(),
        [root].into_iter().collect(),
        "the failure names {root}, got {report:?}"
    );
    assert!(state.is_file(), "{} survives", state.display());
}

#[cfg(target_os = "linux")]
#[test]
fn registry_keeps_a_worktree_whose_gitdir_back_pointer_is_forged() {
    // (a) a forged admin directory names a victim whose `.git` names another
    // admin directory.
    let repo = fakes::git::repo("fiber-registry-forged-a");
    let home = protected_home(&repo);
    register_worktree(repo.path(), "other-wt");
    let entries = recorded_entries(repo.path());
    let common = common_dir(repo.path());
    let victim = repo.path().join("victim");
    std::fs::create_dir_all(victim.join(".fiber")).expect("victim state directory");
    std::fs::write(victim.join(".fiber/state"), b"x").expect("victim state");
    std::fs::write(
        victim.join(".git"),
        format!("gitdir: {}\n", common.join("worktrees/other-wt").display()),
    )
    .expect("victim pointer");
    let forged = common.join("worktrees/forged");
    std::fs::create_dir_all(&forged).expect("forged admin directory");
    std::fs::write(
        forged.join("gitdir"),
        format!("{}\n", victim.join(".git").display()),
    )
    .expect("forged back-pointer");
    std::fs::write(forged.join("commondir"), b"../..\n").expect("forged commondir");
    std::fs::write(
        forged.join("HEAD"),
        fakes::git::git(repo.path(), &["rev-parse", "HEAD"]),
    )
    .expect("forged HEAD");
    assert!(
        lists_worktree(repo.path(), "victim"),
        "git lists the forgery"
    );
    let report = end_of_call(&home, repo.path(), &entries);
    assert_kept_with_one_failure(&report, "victim", &victim.join(".fiber/state"));
    assert!(forged.is_dir() && victim.join(".git").is_file());

    // (b) a real registration whose `.git` is rewritten to name another admin
    // directory than the one naming the root.
    let repo = fakes::git::repo("fiber-registry-forged-b");
    let home = protected_home(&repo);
    register_worktree(repo.path(), "other-wt");
    let entries = recorded_entries(repo.path());
    let root = register_worktree_with_fiber_state(repo.path(), "new-wt");
    let common = common_dir(repo.path());
    std::fs::write(
        root.join(".git"),
        format!("gitdir: {}\n", common.join("worktrees/other-wt").display()),
    )
    .expect("rewritten pointer");
    assert!(lists_worktree(repo.path(), "new-wt"));
    let report = end_of_call(&home, repo.path(), &entries);
    assert_kept_with_one_failure(&report, "new-wt", &root.join(".fiber/state"));
    assert!(common.join("worktrees/new-wt").is_dir());

    // (c) the admin directory is a symlink to a directory outside
    // `<common>/worktrees`.
    let repo = fakes::git::repo("fiber-registry-forged-c");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    let root = register_worktree_with_fiber_state(repo.path(), "new-wt");
    let common = common_dir(repo.path());
    let outside = fakes::TempDir::new("fiber-registry-forged-outside");
    let admin = common.join("worktrees/new-wt");
    copy_dir(&admin, outside.path());
    std::fs::write(
        outside.path().join("commondir"),
        format!("{}\n", common.display()),
    )
    .expect("absolute commondir");
    std::fs::remove_dir_all(&admin).expect("admin directory removed");
    std::os::unix::fs::symlink(outside.path(), &admin).expect("admin symlink");
    assert!(lists_worktree(repo.path(), "new-wt"));
    let report = end_of_call(&home, repo.path(), &entries);
    assert_kept_with_one_failure(&report, "new-wt", &root.join(".fiber/state"));
    assert!(outside.path().join("gitdir").is_file());

    // (e) the admin directory is a symlink to a sibling admin directory.
    let repo = fakes::git::repo("fiber-registry-forged-e");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    let root = register_worktree_with_fiber_state(repo.path(), "new-wt");
    let common = common_dir(repo.path());
    std::fs::rename(
        common.join("worktrees/new-wt"),
        common.join("worktrees/real"),
    )
    .expect("admin directory renamed");
    std::os::unix::fs::symlink("real", common.join("worktrees/new-wt")).expect("admin symlink");
    assert!(lists_worktree(repo.path(), "new-wt"));
    let report = end_of_call(&home, repo.path(), &entries);
    assert_kept_with_one_failure(&report, "new-wt", &root.join(".fiber/state"));
    assert!(common.join("worktrees/real").is_dir());

    // (d) the pointer names a real directory nested below
    // `<common>/worktrees`, whose own back-pointer is right.
    let repo = fakes::git::repo("fiber-registry-forged-d");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    let root = register_worktree_with_fiber_state(repo.path(), "new-wt");
    let common = common_dir(repo.path());
    let nested = common.join("worktrees/outer/inner");
    std::fs::create_dir_all(&nested).expect("nested directory");
    copy_dir(&common.join("worktrees/new-wt"), &nested);
    std::fs::write(nested.join("commondir"), format!("{}\n", common.display()))
        .expect("absolute commondir");
    std::fs::write(
        nested.join("gitdir"),
        format!("{}\n", root.join(".git").display()),
    )
    .expect("nested back-pointer");
    std::fs::write(root.join(".git"), format!("gitdir: {}\n", nested.display()))
        .expect("rewritten pointer");
    assert!(lists_worktree(repo.path(), "new-wt"));
    let report = end_of_call(&home, repo.path(), &entries);
    assert_kept_with_one_failure(&report, "new-wt", &root.join(".fiber/state"));
}

#[cfg(target_os = "linux")]
/// Copies the files of the flat directory `from` into `to`.
fn copy_dir(from: &Path, to: &Path) {
    for item in std::fs::read_dir(from).expect("directory lists") {
        let item = item.expect("entry reads");
        if item.file_type().expect("type reads").is_file() {
            std::fs::copy(item.path(), to.join(item.file_name())).expect("file copied");
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn registry_keeps_a_worktree_whose_git_entry_is_a_directory() {
    let repo = fakes::git::repo("fiber-registry-dir-pointer");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    let root = register_worktree_with_fiber_state(repo.path(), "new-wt");
    std::fs::remove_file(root.join(".git")).expect("pointer removed");
    std::fs::create_dir(root.join(".git")).expect("directory in its place");
    assert!(lists_worktree(repo.path(), "new-wt"));

    let report = end_of_call(&home, repo.path(), &entries);

    assert_kept_with_one_failure(&report, "new-wt", &root.join(".fiber/state"));
    assert!(
        report.failed.iter().all(|failure| failure
            .message
            .contains("is not a regular Git pointer file")),
        "the failure names the check, got {report:?}"
    );
    assert!(root.join(".git").is_dir());
}

#[cfg(target_os = "linux")]
#[test]
fn a_git_pointer_that_cannot_be_read_is_an_error_not_a_missing_pointer() {
    let plain = fakes::TempDir::new("fiber-registry-pointer");
    let root = plain.path().join("root");
    std::fs::create_dir(&root).expect("root is created");
    std::fs::write(root.join(".git"), b"gitdir: x\n").expect("pointer is written");
    let under_a_file = plain.path().join("file/.git");
    std::fs::write(plain.path().join("file"), b"x").expect("a file where a root would be");

    assert_eq!(
        registry::regular_pointer(&root.join(".git")),
        Ok(Some("gitdir: x\n".to_owned())),
        "a regular pointer is read"
    );
    assert_eq!(
        registry::regular_pointer(&root.join("absent")),
        Ok(None),
        "a missing pointer is none"
    );
    let Err(message) = registry::regular_pointer(&under_a_file) else {
        panic!("a pointer under a file is not a missing pointer");
    };
    assert!(message.contains("could not be read"), "{message}");
}

#[cfg(target_os = "linux")]
#[test]
fn registry_keeps_a_module_whose_core_worktree_is_forged() {
    let repo = fakes::git::repo("fiber-registry-forged-module");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    register_submodule(repo.path(), "acme", "sub");
    std::fs::create_dir_all(repo.path().join("sub/.fiber")).expect("state directory");
    std::fs::write(repo.path().join("sub/.fiber/state"), b"x").expect("state");
    std::fs::create_dir(repo.path().join("elsewhere")).expect("another checkout");
    let config = repo.path().join(".git/modules/acme/config");
    fakes::git::git(
        repo.path(),
        &[
            "config",
            "--file",
            config.to_str().expect("path is UTF-8"),
            "core.worktree",
            "../../../elsewhere",
        ],
    );
    assert!(fakes::git::git(repo.path(), &["ls-files", "--stage"]).contains("160000"));

    let report = end_of_call(&home, repo.path(), &entries);

    assert_eq!(
        report
            .failed
            .iter()
            .map(|failure| failure.path.as_str())
            .collect::<std::collections::BTreeSet<_>>(),
        ["sub"].into_iter().collect(),
        "the failure names sub, got {report:?}"
    );
    assert!(
        report
            .restored
            .iter()
            .all(|label| !label.contains("(removed;")),
        "nothing is removed, got {report:?}"
    );
    assert!(repo.path().join("sub/.fiber/state").is_file());
    assert!(repo.path().join(".git/modules/acme").is_dir());
}

#[cfg(target_os = "linux")]
#[test]
fn registry_leaves_a_prunable_or_vanished_registration_alone() {
    let repo = fakes::git::repo("fiber-registry-prunable");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());

    // The root is deleted: git still lists the registration as prunable.
    let gone = register_worktree(repo.path(), "gone-wt");
    std::fs::remove_dir_all(&gone).expect("root removed");
    assert!(lists_worktree(repo.path(), "gone-wt"));
    let report = end_of_call(&home, repo.path(), &entries);
    assert!(
        report.is_empty(),
        "a prunable registration reports nothing, got {report:?}"
    );
    assert!(repo.path().join(".git/worktrees/gone-wt").is_dir());

    // The registration is removed within the call.
    let removed = register_worktree(repo.path(), "removed-wt");
    fakes::git::git(
        repo.path(),
        &["worktree", "remove", "--force", "removed-wt"],
    );
    assert!(!lists_worktree(repo.path(), "removed-wt"));
    assert!(!removed.exists());
    let report = end_of_call(&home, repo.path(), &entries);
    assert!(report.is_empty(), "got {report:?}");

    // A gitlink with no checkout has no pointer to remove.
    let sha = fakes::git::git(repo.path(), &["rev-parse", "HEAD"]);
    fakes::git::git(
        repo.path(),
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{sha},ghost"),
        ],
    );
    let report = end_of_call(&home, repo.path(), &entries);
    assert!(
        report.is_empty(),
        "an uninitialised gitlink reports nothing, got {report:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn registry_does_nothing_outside_a_repository() {
    let plain = fakes::TempDir::new("fiber-registry-plain");
    let home = plain.path().join("fiber-home");
    let workspace = plain.path().join("ws");
    std::fs::create_dir(&workspace).expect("workspace created");
    let entries = recorded_entries(&workspace);
    let nested = workspace.join("nested");
    std::fs::create_dir(&nested).expect("nested directory");
    fakes::git::git(&nested, &["init", "--quiet"]);
    std::fs::write(nested.join("file.txt"), b"x").expect("file");
    fakes::git::git(&nested, &["add", "."]);
    fakes::git::git(&nested, &["commit", "--quiet", "-m", "first"]);
    let linked_root = register_worktree_with_fiber_state(&nested, "new-wt");

    let report = end_of_call(&home, &workspace, &entries);

    assert!(report.is_empty(), "got {report:?}");
    assert!(linked_root.join(".git").is_file());
    assert!(linked_root.join(".fiber/state").is_file());
    assert!(nested.join(".git/worktrees/new-wt").is_dir());
}

#[cfg(target_os = "linux")]
#[test]
fn registry_never_removes_the_workspace_roots_git_pointer() {
    let repo = fakes::git::repo("fiber-registry-workspace-root");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    let root = register_worktree_with_fiber_state(repo.path(), "ws");
    assert!(lists_worktree(repo.path(), "ws"));

    // A call that began in the new worktree keeps its own checkout.
    let report = end_of_call(&home, &root, &entries);
    assert!(report.is_empty(), "got {report:?}");
    assert!(root.join(".git").is_file());
    assert!(root.join(".fiber/state").is_file());

    // The same registration, seen from the main checkout, is rolled back.
    let report = end_of_call(&home, repo.path(), &entries);
    assert!(!root.join(".git").exists(), "got {report:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn registry_fails_closed_on_a_submodule_whose_git_entry_is_a_directory() {
    let repo = fakes::git::repo("fiber-registry-dir-submodule");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    let sha = fakes::git::git(repo.path(), &["rev-parse", "HEAD"]);
    fakes::git::git(
        repo.path(),
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{sha},inner"),
        ],
    );
    std::fs::create_dir(repo.path().join("inner")).expect("inner directory");
    fakes::git::git(&repo.path().join("inner"), &["init", "--quiet"]);
    let root = register_worktree_with_fiber_state(repo.path(), "new-wt");

    let report = end_of_call(&home, repo.path(), &entries);

    assert!(report.restored.is_empty(), "got {report:?}");
    assert!(!report.failed.is_empty(), "got {report:?}");
    assert!(
        report.failed.iter().all(|failure| failure
            .message
            .contains("is not a regular submodule Git pointer")),
        "got {report:?}"
    );
    assert!(
        root.join(".git").is_file(),
        "the registration survives whole"
    );
    assert!(root.join(".fiber/state").is_file());
    assert!(repo.path().join(".git/worktrees/new-wt").is_dir());
}

#[cfg(target_os = "linux")]
#[test]
fn registry_rolls_back_registrations_under_a_temp_grant() {
    let repo = fakes::git::repo("fiber-registry-temp-grant");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    let temp = fakes::TempDir::new("fiber-registry-temp-root");
    let root = temp.path().join("new-wt");
    fakes::git::git(
        repo.path(),
        &[
            "worktree",
            "add",
            "--detach",
            root.to_str().expect("path is UTF-8"),
            "HEAD",
        ],
    );
    std::fs::create_dir_all(root.join(".fiber")).expect("state directory");
    std::fs::write(root.join(".fiber/state"), b"x").expect("state");

    let report = end_of_call(&home, repo.path(), &entries);

    let main_root = repo.path().canonicalize().expect("repository resolves");
    let root = root.canonicalize().expect("root resolves");
    let shown_root = baseline::display(&main_root, &root);
    let expected: std::collections::BTreeSet<String> = [
        main_root.join(".git/worktrees/new-wt"),
        root.join(".git"),
        root.join(".fiber"),
    ]
    .iter()
    .map(|path| {
        format!(
            "{} (removed; the files in {shown_root} remain)",
            baseline::display(&main_root, path)
        )
    })
    .collect();
    assert_eq!(restored_labels(&report), expected);
    assert!(report.failed.is_empty(), "got {report:?}");
    assert!(!root.join(".git").exists());
    assert!(root.join("file.txt").is_file());
}

#[cfg(target_os = "linux")]
#[test]
fn registry_keeps_every_recorded_registration() {
    let repo = fakes::git::repo("fiber-registry-recorded");
    let home = protected_home(&repo);
    let wt1 = linked(repo.path(), "wt1");
    let module = add_registered_submodule(repo.path());
    let entries = recorded_entries(repo.path());
    std::fs::create_dir_all(wt1.join(".fiber")).expect("state directory");
    std::fs::write(wt1.join(".fiber/state"), b"x").expect("state");
    let config = module.join("config");
    let mut text = std::fs::read_to_string(&config).expect("module config reads");
    text.push_str("[fiber]\n\ttest = 1\n");
    std::fs::write(&config, text).expect("module config rewritten");

    let report = end_of_call(&home, repo.path(), &entries);

    assert!(wt1.join(".git").is_file());
    assert!(module.is_dir());
    assert!(repo.path().join("submodule/.git").is_file());
    assert!(lists_worktree(repo.path(), "wt1"));
    assert!(
        report
            .restored
            .iter()
            .all(|label| !label.contains("(removed;")),
        "a recorded registration is never removed, got {report:?}"
    );
    assert!(report.failed.is_empty(), "got {report:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn registry_rediscovers_only_after_the_baseline_is_restored() {
    let repo = fakes::git::repo("fiber-registry-order");
    let home = protected_home(&repo);
    let wt1 = linked(repo.path(), "wt1");
    let entries = recorded_entries(repo.path());
    let recorded_pointer = std::fs::read(wt1.join(".git")).expect("pointer reads");
    std::fs::write(wt1.join(".git"), b"junk").expect("pointer overwritten");
    let root = register_worktree_with_fiber_state(repo.path(), "new-wt");

    let report = end_of_call(&home, repo.path(), &entries);

    assert!(report.failed.is_empty(), "got {report:?}");
    assert_eq!(
        std::fs::read(wt1.join(".git")).expect("pointer reads"),
        recorded_pointer,
        "the recorded pointer is restored first"
    );
    assert!(!root.join(".git").exists());
    assert!(!root.join(".fiber").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn registry_sanitizes_commas_in_removal_labels() {
    let repo = fakes::git::repo("fiber-registry-comma");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    register_worktree_with_fiber_state(repo.path(), "a,b");

    let report = end_of_call(&home, repo.path(), &entries);

    assert_eq!(
        report
            .restored
            .iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>(),
        rollback_labels("a;b"),
        "labels hold a semicolon where the path held a comma, got {report:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn registry_does_not_reconcile_when_a_recorded_path_fails_to_restore() {
    let repo = fakes::git::repo("fiber-registry-failed-compare");
    let home = protected_home(&repo);
    let mut entries = recorded_entries(repo.path());
    // A file whose parent directory became a regular file cannot be restored.
    let parent = repo.path().join("blocker");
    std::fs::create_dir(&parent).expect("blocker directory");
    std::fs::write(parent.join("child"), b"x").expect("blocker child");
    entries.push(
        baseline::snapshot_entry(&parent.join("child"), "blocker/child").expect("entry builds"),
    );
    std::fs::remove_dir_all(&parent).expect("blocker directory removed");
    std::fs::write(&parent, b"x").expect("blocker file");
    let root = register_worktree_with_fiber_state(repo.path(), "new-wt");

    let report = end_of_call(&home, repo.path(), &entries);

    assert!(!report.failed.is_empty(), "got {report:?}");
    assert!(
        report
            .restored
            .iter()
            .all(|label| !label.contains("(removed;")),
        "the registry is not rolled back over an unrestored baseline, got {report:?}"
    );
    assert!(root.join(".git").is_file());
    assert!(repo.path().join(".git/worktrees/new-wt").is_dir());
}

#[cfg(target_os = "linux")]
#[test]
fn registry_report_rolls_back_from_the_baseline_file() {
    let repo = fakes::git::repo("fiber-registry-report");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    let clock = fakes::clock::FakeClock::new();
    let dir = baseline::state_paths(
        &home,
        repo.path(),
        "git",
        REGISTRY_IDENTITY_BOUND,
        clock.as_ref(),
    )
    .expect("state paths resolve");
    baseline::create_dir(&dir.dir).expect("state directory");
    baseline::write_baseline(&dir.baseline, &entries).expect("baseline written");
    register_worktree_with_fiber_state(repo.path(), "new-wt");

    let report = registry::restore_report(&dir, repo.path()).expect("restore reports");

    assert_eq!(
        report
            .restored
            .iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>(),
        rollback_labels("new-wt"),
        "got {report:?}"
    );
    assert!(!repo.path().join("new-wt/.git").exists());
    // No baseline file records nothing, so nothing is new.
    std::fs::remove_file(&dir.baseline).expect("baseline removed");
    register_worktree(repo.path(), "later-wt");
    let report = registry::restore_report(&dir, repo.path()).expect("restore reports");
    assert!(report.is_empty(), "got {report:?}");
    assert!(repo.path().join("later-wt/.git").is_file());
}

#[cfg(target_os = "linux")]
/// Opens the handle for `workspace` on a fake clock, failing the test on a
/// setup error or a startup report.
fn open_on_fake_clock(home: &Path, workspace: &Path) -> std::sync::Arc<ProtectedPaths> {
    let clock = fakes::clock::FakeClock::new();
    let (handle, startup) = ProtectedPaths::open(
        home,
        workspace,
        "git",
        REGISTRY_IDENTITY_BOUND,
        clock.as_ref(),
    )
    .expect("open recovers");
    assert!(
        startup.is_none(),
        "a fresh project recovers nothing, got {startup:?}"
    );
    handle
}

#[cfg(target_os = "linux")]
/// The labels the rollback of the worktree `name` reports.
fn rollback_labels(name: &str) -> std::collections::BTreeSet<String> {
    [
        format!(".git/worktrees/{name} (removed; the files in {name} remain)"),
        format!("{name}/.git (removed; the files in {name} remain)"),
        format!("{name}/.fiber (removed; the files in {name} remain)"),
    ]
    .into_iter()
    .collect()
}

#[cfg(target_os = "linux")]
#[test]
fn finish_registry_reports_one_warning_line_per_removed_path() {
    let repo = fakes::git::repo("fiber-finish-registry-warnings");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let begin = begin_on_fake_clock(&handle, repo.path());
    register_worktree_with_fiber_state(repo.path(), "new-wt");

    let report = begin.guard.finish();

    let lines: std::collections::BTreeSet<String> = report.warning_lines().into_iter().collect();
    let expected: std::collections::BTreeSet<String> = rollback_labels("new-wt")
        .into_iter()
        .map(|label| {
            format!("Protected path {label} changed while a confined call ran; Fiber restored it.")
        })
        .collect();
    assert_eq!(lines, expected);
}

#[cfg(target_os = "linux")]
#[test]
fn finish_registry_leaves_the_baseline_file_bytes_identical() {
    let repo = fakes::git::repo("fiber-finish-registry-bytes");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let begin = begin_on_fake_clock(&handle, repo.path());
    register_worktree_with_fiber_state(repo.path(), "new-wt");
    let before = std::fs::read(baseline_file(&home)).expect("baseline reads");

    let report = begin.guard.finish();

    assert_eq!(
        report
            .restored
            .iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>(),
        rollback_labels("new-wt"),
        "the registration is rolled back"
    );
    assert_eq!(
        std::fs::read(baseline_file(&home)).expect("baseline reads"),
        before,
        "the baseline stays fixed while any call is active"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn finish_registry_second_call_ending_after_the_first_finds_nothing_left() {
    let repo = fakes::git::repo("fiber-finish-registry-second");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let first = begin_on_fake_clock(&handle, repo.path());
    let second = begin_on_fake_clock(&handle, repo.path());
    register_worktree_with_fiber_state(repo.path(), "new-wt");

    let first_report = first.guard.finish();
    let second_report = second.guard.finish();

    assert_eq!(restored_labels(&first_report), rollback_labels("new-wt"));
    assert!(
        second_report.is_empty(),
        "the first call's end rolled it back, got {second_report:?}"
    );
}

#[cfg(all(target_os = "linux", unix))]
#[test]
fn finish_registry_runs_on_the_pending_baseline_arm() {
    use std::os::unix::fs::PermissionsExt as _;

    for scoped in [false, true] {
        let repo = fakes::git::repo("fiber-finish-registry-pending");
        let active = linked(repo.path(), "active");
        let workspace = if scoped {
            active.as_path()
        } else {
            repo.path()
        };
        let home = protected_home(&repo);
        std::fs::create_dir_all(workspace.join(".fiber")).expect("fiber dir created");
        let kept = workspace.join(".fiber/keep.txt");
        std::fs::write(&kept, b"original").expect("file written");
        let handle = open_on_fake_clock(&home, workspace);
        let begin = if scoped {
            begin_with_folders(&handle, workspace, &linked_folders(workspace))
        } else {
            begin_on_fake_clock(&handle, workspace)
        };
        std::fs::write(&kept, b"approved").expect("approved write lands");
        let state_dir = baseline_file(&home)
            .parent()
            .expect("the baseline has a parent")
            .to_path_buf();
        std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o555))
            .expect("state directory becomes read-only");
        handle
            .note_approved_write(workspace, &kept)
            .expect_err("the baseline cannot be persisted, so the entries stay pending");
        std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o755))
            .expect("state directory becomes writable again");
        let added = register_worktree_with_fiber_state(repo.path(), "new-wt");

        let report = begin.guard.finish();

        assert_eq!(
            std::fs::read(&kept).expect("file reads"),
            b"approved",
            "the pending entries keep the approved write"
        );
        assert!(report.failed.is_empty(), "{report:?}");
        if scoped {
            assert!(report.is_empty(), "outside registration stays: {report:?}");
            assert!(added.join(".git").is_file());
            assert!(added.join(".fiber/state").is_file());
            let held = super::protected::baseline::read_baseline(&baseline_file(&home))
                .expect("baseline reads");
            assert!(
                held.writable_folders.is_some(),
                "persistence retains provenance"
            );
        } else {
            assert!(
                rollback_labels("new-wt")
                    .iter()
                    .all(|label| report.restored.contains(label)),
                "the pending arm rolls the registration back, got {report:?}"
            );
        }
    }
}

#[cfg(target_os = "linux")]
/// A clock whose wall time is `ms` milliseconds after the epoch, so the
/// quarantine's stamp is fixed.
fn clock_at(ms: u64) -> fakes::Overridden {
    let clock = fakes::Overridden::wrap(&fakes::clock::FakeClock::new());
    *support::lock(&clock.on_wall) = Some(Box::new(move |_| {
        std::time::UNIX_EPOCH + Duration::from_millis(ms)
    }));
    clock
}

#[cfg(target_os = "linux")]
/// Begins a confined call in `workspace` on `clock`.
fn begin_on_clock(
    handle: &ProtectedPaths,
    workspace: &Path,
    clock: &dyn support::clock::Clock,
) -> super::protected::Begin {
    handle
        .begin(workspace, "git", REGISTRY_IDENTITY_BOUND, clock)
        .expect("begin snapshots")
}

#[cfg(target_os = "linux")]
/// Opens the handle for `workspace` on `clock` and returns the startup report.
fn open_on_clock(
    home: &Path,
    workspace: &Path,
    clock: &dyn support::clock::Clock,
) -> (std::sync::Arc<ProtectedPaths>, Option<Report>) {
    ProtectedPaths::open(home, workspace, "git", REGISTRY_IDENTITY_BOUND, clock)
        .expect("open recovers")
}

#[cfg(target_os = "linux")]
/// The quarantine directory a recovery stamped `ms` makes.
fn quarantine_root(repo: &Path, ms: u64) -> PathBuf {
    common_dir(repo)
        .join("fiber-quarantine")
        .join(ms.to_string())
}

#[cfg(target_os = "linux")]
/// The two labels a moved registration reports, admin directory first.
/// `admin_rel` is `worktrees/<name>` or `modules/<name>`; `root_rel` is the
/// checkout's root relative to the repository.
fn moved_labels(repo: &Path, admin_rel: &str, root_rel: &str, ms: u64) -> [String; 2] {
    let canonical = repo.canonicalize().expect("repo resolves");
    [
        format!(
            ".git/{admin_rel} (moved to quarantine {}/{admin_rel}; the files in {root_rel} remain)",
            quarantine_root(repo, ms).display()
        ),
        format!(
            "{root_rel}/.git (moved to quarantine {}/{root_rel}/.git.fiber-quarantined-{ms}; the files in {root_rel} remain)",
            canonical.display()
        ),
    ]
}

#[cfg(target_os = "linux")]
/// The sentence for a move, at startup and at `begin`.
fn moved_line(labels: &[String; 2]) -> String {
    format!(
        "moved registrations to quarantine: {}, {}; to put one back, rename each destination back to the path named before it (a relative path is relative to the repository root)",
        labels[0], labels[1]
    )
}

#[cfg(target_os = "linux")]
/// The `.git.fiber-quarantined-*` files in a checkout's root.
fn quarantined_pointers(root: &Path) -> Vec<String> {
    std::fs::read_dir(root)
        .expect("checkout lists")
        .map(|entry| {
            entry
                .expect("entry reads")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.starts_with(".git.fiber-quarantined-"))
        .collect()
}

#[cfg(target_os = "linux")]
/// The mark a call leaves beside the baseline.
fn call_open_mark(home: &Path) -> PathBuf {
    baseline_file(home).with_file_name("call-open")
}

/// Only a call's own end rolls a registration back: a registration made
/// after a call ended normally is kept by the next begin and open, which find
/// no mark.
#[cfg(target_os = "linux")]
#[test]
fn begin_and_open_leave_a_registration_made_after_a_finished_call() {
    let repo = fakes::git::repo("fiber-begin-registry-finished");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let first = begin_on_fake_clock(&handle, repo.path());
    let _ended = first.guard.finish();
    let root = register_worktree_with_fiber_state(repo.path(), "new-wt");

    let next = begin_on_fake_clock(&handle, repo.path());
    assert!(
        next.guard
            .recovered
            .restored
            .iter()
            .all(|label| !label.contains("(removed;") && !label.contains("(moved to quarantine")),
        "begin removes and moves no registration, got {:?}",
        next.guard.recovered
    );
    assert!(root.join(".git").is_file());
    assert!(repo.path().join(".git/worktrees/new-wt").is_dir());
    assert!(!common_dir(repo.path()).join("fiber-quarantine").exists());
    assert!(quarantined_pointers(&root).is_empty());
    let _ended = next.guard.finish();

    let clock = clock_at(1_700_000_000_999);
    let (_second, startup) = open_on_clock(&home, repo.path(), &clock);
    assert!(
        startup
            .is_none_or(|report| report.restored.iter().all(
                |label| !label.contains("(removed;") && !label.contains("(moved to quarantine")
            )),
        "open removes and moves no registration"
    );
    assert!(root.join(".git").is_file());
    assert!(repo.path().join(".git/worktrees/new-wt").is_dir());
    assert!(!common_dir(repo.path()).join("fiber-quarantine").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn a_dead_calls_worktree_is_moved_to_quarantine_at_the_next_begin() {
    let ms = 1_700_000_000_123;
    let repo = fakes::git::repo("fiber-begin-quarantine-worktree");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let dead = begin_on_fake_clock(&handle, repo.path());
    let root = register_worktree_with_fiber_state(repo.path(), "new-wt");
    let pointer = std::fs::read(root.join(".git")).expect("pointer reads");
    drop(dead.guard);

    let clock = clock_at(ms);
    let next = begin_on_clock(&handle, repo.path(), &clock);

    assert_eq!(
        restored_labels(&next.guard.recovered),
        moved_labels(repo.path(), "worktrees/new-wt", "new-wt", ms)
            .into_iter()
            .collect::<BTreeSet<_>>()
    );
    assert!(next.guard.recovered.failed.is_empty());
    assert!(
        quarantine_root(repo.path(), ms)
            .join("worktrees/new-wt")
            .is_dir()
    );
    assert_eq!(
        std::fs::read(root.join(format!(".git.fiber-quarantined-{ms}"))).expect("pointer moved"),
        pointer
    );
    assert!(!root.join(".git").exists());
    assert!(!repo.path().join(".git/worktrees/new-wt").exists());
    assert!(
        root.join(".fiber/state").is_file(),
        "the checkout's files stay"
    );
    assert!(!lists_worktree(repo.path(), "new-wt"));
    let state_dir = baseline_file(&home)
        .parent()
        .expect("the baseline has a parent")
        .to_path_buf();
    for entry in std::fs::read_dir(state_dir).expect("state lists") {
        let name = entry.expect("entry reads").file_name();
        assert!(
            !name.to_string_lossy().contains("quarantine"),
            "nothing goes under Fiber home, got {name:?}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_dead_calls_submodule_is_moved_to_quarantine_at_the_next_begin() {
    let ms = 1_700_000_000_123;
    let repo = fakes::git::repo("fiber-begin-quarantine-submodule");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let dead = begin_on_fake_clock(&handle, repo.path());
    register_submodule(repo.path(), "acme", "sub");
    std::fs::create_dir_all(repo.path().join("sub/.fiber")).expect("state directory is created");
    std::fs::write(repo.path().join("sub/.fiber/state"), b"x").expect("state is written");
    drop(dead.guard);

    let clock = clock_at(ms);
    let next = begin_on_clock(&handle, repo.path(), &clock);

    let moved = moved_labels(repo.path(), "modules/acme", "sub", ms);
    let restored = restored_labels(&next.guard.recovered);
    assert!(
        moved.iter().all(|label| restored.contains(label)),
        "the move is reported, got {restored:?}"
    );
    assert!(next.guard.recovered.failed.is_empty());
    assert!(
        quarantine_root(repo.path(), ms)
            .join("modules/acme")
            .is_dir()
    );
    assert!(
        repo.path()
            .join(format!("sub/.git.fiber-quarantined-{ms}"))
            .is_file()
    );
    assert!(!repo.path().join("sub/.git").exists());
    assert!(!repo.path().join(".git/modules/acme").exists());
    assert!(repo.path().join("sub/.fiber/state").is_file());
}

#[cfg(target_os = "linux")]
#[test]
fn a_dead_calls_worktree_is_moved_to_quarantine_at_startup() {
    let ms = 1_700_000_000_456;
    let repo = fakes::git::repo("fiber-open-quarantine-worktree");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let dead = begin_on_fake_clock(&handle, repo.path());
    let root = register_worktree_with_fiber_state(repo.path(), "new-wt");
    drop(dead.guard);
    let state_dir = baseline_file(&home)
        .parent()
        .expect("the baseline has a parent")
        .to_path_buf();

    let clock = clock_at(ms);
    let (_second, startup) = open_on_clock(&home, repo.path(), &clock);

    let report = startup.unwrap_or(Report {
        restored: Vec::new(),
        failed: Vec::new(),
    });
    assert_eq!(
        restored_labels(&report),
        moved_labels(repo.path(), "worktrees/new-wt", "new-wt", ms)
            .into_iter()
            .collect::<BTreeSet<_>>()
    );
    assert!(report.failed.is_empty(), "got {report:?}");
    assert!(!state_dir.join("baseline.json").exists());
    assert!(!state_dir.join("call-open").exists());
    assert!(
        quarantine_root(repo.path(), ms)
            .join("worktrees/new-wt")
            .is_dir()
    );
    assert!(root.join(format!(".git.fiber-quarantined-{ms}")).is_file());
    assert!(!root.join(".git").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn a_begin_that_moves_a_registration_reports_the_startup_wording() {
    let ms = 1_700_000_000_123;
    let repo = fakes::git::repo("fiber-begin-quarantine-wording");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let dead = begin_on_fake_clock(&handle, repo.path());
    register_worktree_with_fiber_state(repo.path(), "new-wt");
    drop(dead.guard);

    let clock = clock_at(ms);
    let next = begin_on_clock(&handle, repo.path(), &clock);

    let lines = next.guard.recovered.warning_lines();
    assert_eq!(
        lines,
        vec![moved_line(&moved_labels(
            repo.path(),
            "worktrees/new-wt",
            "new-wt",
            ms
        ))]
    );
    assert!(
        lines.iter().all(|line| !line.contains("restored")),
        "a move is never said to be restored, got {lines:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_call_that_ends_before_its_peer_leaves_the_open_mark_for_the_last_to_clear() {
    let repo = fakes::git::repo("fiber-call-open-peers");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let first = begin_on_fake_clock(&handle, repo.path());
    let second = begin_on_fake_clock(&handle, repo.path());
    let mark = call_open_mark(&home);

    let _first = first.guard.finish();
    assert!(mark.exists(), "a peer is still running");
    let _second = second.guard.finish();
    assert!(!mark.exists(), "the last call to end clears the mark");
}

#[cfg(target_os = "linux")]
/// The registry step's quarantine arm for a call that began in `workspace`
/// against `entries`, on the stamp `ms`.
fn quarantine_end_of_call(
    home: &Path,
    workspace: &Path,
    entries: &[baseline::Entry],
    ms: u64,
) -> Report {
    let clock = fakes::clock::FakeClock::new();
    let dir = baseline::state_paths(
        home,
        workspace,
        "git",
        REGISTRY_IDENTITY_BOUND,
        clock.as_ref(),
    )
    .expect("state paths resolve");
    let held = baseline::Baseline {
        version: 2,
        entries: entries.to_vec(),
        writable_folders: None,
    };
    registry::quarantine_entries(&held, &dir, workspace, ms)
}

#[cfg(target_os = "linux")]
/// The sorted names in `dir`.
fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("directory lists")
        .map(|entry| {
            entry
                .expect("entry reads")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[cfg(all(target_os = "linux", unix))]
/// Makes `dir` read-only. Returns `false`, restoring it, on a privileged
/// runner that can still create files there and so cannot exercise a
/// permission failure.
fn made_unwritable(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).expect("dir locks");
    let probe = dir.join("probe");
    if std::fs::write(&probe, b"x").is_ok() {
        std::fs::remove_file(&probe).expect("probe removed");
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).expect("dir unlocks");
        return false;
    }
    true
}

#[cfg(all(target_os = "linux", unix))]
fn made_writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).expect("dir unlocks");
}

#[cfg(target_os = "linux")]
/// The failure `report` names for `path`; fails the test when it names none.
fn failure_for<'a>(report: &'a Report, path: &str) -> &'a super::protected::RestoreFailure {
    report
        .failed
        .iter()
        .find(|failure| failure.path == path)
        .unwrap_or_else(|| panic!("no failure for {path}, got {report:?}"))
}

#[cfg(target_os = "linux")]
#[test]
fn quarantine_moves_an_outside_worktree_in_place() {
    let ms = 1_700_000_000_123;
    let repo = fakes::git::repo("fiber-quarantine-outside");
    let outside = fakes::TempDir::new("fiber-quarantine-outside-root");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    let root = outside
        .path()
        .canonicalize()
        .expect("outside resolves")
        .join("out-wt");
    fakes::git::git(
        repo.path(),
        &[
            "worktree",
            "add",
            "--detach",
            root.to_str().expect("UTF-8"),
            "HEAD",
        ],
    );

    let report = quarantine_end_of_call(&home, repo.path(), &entries, ms);

    assert!(report.failed.is_empty(), "got {report:?}");
    let main_root = repo.path().canonicalize().expect("repo resolves");
    let shown = baseline::display(&main_root, &root);
    let pointer = baseline::display(&main_root, &root.join(".git"));
    assert_eq!(
        restored_labels(&report),
        [
            format!(
                ".git/worktrees/out-wt (moved to quarantine {}/worktrees/out-wt; the files in {shown} remain)",
                quarantine_root(repo.path(), ms).display()
            ),
            format!(
                "{pointer} (moved to quarantine {}/.git.fiber-quarantined-{ms}; the files in {shown} remain)",
                root.display()
            ),
        ]
        .into_iter()
        .collect::<BTreeSet<_>>()
    );
    assert!(root.join(format!(".git.fiber-quarantined-{ms}")).is_file());
    assert!(!root.join(".git").exists());
    assert_eq!(names_in(&quarantine_root(repo.path(), ms)), ["worktrees"]);
    assert!(!home.exists(), "nothing goes under Fiber home");
    assert_eq!(
        names_in(outside.path()),
        ["out-wt"],
        "nothing else is made beside the checkout"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn quarantine_creates_no_directory_when_nothing_is_registered() {
    let repo = fakes::git::repo("fiber-quarantine-nothing");
    let home = protected_home(&repo);
    register_worktree(repo.path(), "recorded-wt");
    let entries = recorded_entries(repo.path());

    let report = quarantine_end_of_call(&home, repo.path(), &entries, 1_700_000_000_123);

    assert!(report.is_empty(), "got {report:?}");
    assert!(!common_dir(repo.path()).join("fiber-quarantine").exists());
    assert!(lists_worktree(repo.path(), "recorded-wt"));
}

#[cfg(target_os = "linux")]
#[test]
fn quarantine_names_a_path_with_a_comma_exactly() {
    let ms = 1_700_000_000_123;
    let repo = fakes::git::repo("fiber-quarantine-comma");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    let outside = fakes::TempDir::new("fiber-quarantine-comma-root");
    let root = outside
        .path()
        .canonicalize()
        .expect("outside resolves")
        .join("out,wt");
    fakes::git::git(
        repo.path(),
        &[
            "worktree",
            "add",
            "--detach",
            root.to_str().expect("UTF-8"),
            "HEAD",
        ],
    );

    let report = quarantine_end_of_call(&home, repo.path(), &entries, ms);

    assert!(report.failed.is_empty(), "got {report:?}");
    let main_root = repo.path().canonicalize().expect("repo resolves");
    let shown = baseline::display(&main_root, &root);
    let moved = root.join(format!(".git.fiber-quarantined-{ms}"));
    assert!(moved.is_file());
    assert_eq!(
        restored_labels(&report),
        [
            format!(
                ".git/worktrees/out,wt (moved to quarantine {}/worktrees/out,wt; the files in {shown} remain)",
                quarantine_root(repo.path(), ms).display()
            ),
            format!(
                "{shown}/.git (moved to quarantine {}; the files in {shown} remain)",
                moved.display()
            ),
        ]
        .into_iter()
        .collect::<BTreeSet<_>>()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn quarantine_never_reuses_a_directory_a_recovery_already_made() {
    let ms = 1_700_000_000_123;
    let repo = fakes::git::repo("fiber-quarantine-reuse");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    register_worktree(repo.path(), "first-wt");
    let first = quarantine_end_of_call(&home, repo.path(), &entries, ms);
    assert!(first.failed.is_empty(), "got {first:?}");
    register_worktree(repo.path(), "second-wt");

    let second = quarantine_end_of_call(&home, repo.path(), &entries, ms);

    let failure = failure_for(&second, ".git/worktrees/second-wt");
    assert!(failure.message.contains("not moved"), "got {second:?}");
    assert!(second.restored.is_empty(), "got {second:?}");
    assert_eq!(
        names_in(&quarantine_root(repo.path(), ms).join("worktrees")),
        ["first-wt"],
        "the first recovery's entries are untouched"
    );
    assert!(lists_worktree(repo.path(), "second-wt"));
}

#[cfg(target_os = "linux")]
#[test]
fn a_later_quarantine_adds_a_new_directory_and_keeps_the_old() {
    let repo = fakes::git::repo("fiber-quarantine-later");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    register_worktree(repo.path(), "first-wt");
    let first = quarantine_end_of_call(&home, repo.path(), &entries, 1_700_000_000_123);
    assert!(first.failed.is_empty(), "got {first:?}");
    register_worktree(repo.path(), "second-wt");

    let second = quarantine_end_of_call(&home, repo.path(), &entries, 1_700_000_000_124);

    assert!(second.failed.is_empty(), "got {second:?}");
    assert_eq!(
        names_in(&quarantine_root(repo.path(), 1_700_000_000_123).join("worktrees")),
        ["first-wt"]
    );
    assert_eq!(
        names_in(&quarantine_root(repo.path(), 1_700_000_000_124).join("worktrees")),
        ["second-wt"]
    );
}

#[cfg(all(target_os = "linux", unix))]
#[test]
fn quarantine_puts_the_first_entry_back_when_the_second_cannot_move() {
    let ms = 1_700_000_000_123;
    let repo = fakes::git::repo("fiber-quarantine-undo");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    let root = register_worktree(repo.path(), "new-wt");
    if !made_unwritable(&root) {
        return;
    }

    let report = quarantine_end_of_call(&home, repo.path(), &entries, ms);
    made_writable(&root);

    let failure = failure_for(&report, "new-wt/.git");
    assert!(failure.message.starts_with("not moved: "), "got {report:?}");
    assert!(report.restored.is_empty(), "got {report:?}");
    assert!(repo.path().join(".git/worktrees/new-wt").is_dir());
    assert!(root.join(".git").is_file());
    assert!(lists_worktree(repo.path(), "new-wt"));
    assert!(
        !quarantine_root(repo.path(), ms)
            .join("worktrees/new-wt")
            .exists(),
        "the admin directory was moved back"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_quarantine_destination_keeps_only_worktrees_and_modules() {
    let common = Path::new("/repo/.git");
    let stamp = Path::new("/repo/.git/fiber-quarantine/1");
    for (admin, kept) in [
        ("/repo/.git/worktrees/a", Some("worktrees/a")),
        ("/repo/.git/modules/a/b", Some("modules/a/b")),
        ("/repo/.git/hooks/a", None),
        ("/repo/.git/objects", None),
        ("/repo/.git/worktrees/../objects", None),
        ("/repo/.git", None),
        ("/elsewhere/worktrees/a", None),
    ] {
        let got = registry::admin_destination(common, stamp, Path::new(admin));
        match kept {
            Some(relative) => assert_eq!(got, Ok(stamp.join(relative)), "{admin}"),
            None => {
                let message = got.expect_err(admin);
                assert!(message.contains("is not inside"), "{admin}: {message}");
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn quarantine_never_overwrites_a_pointer_destination() {
    let ms = 1_700_000_000_123;
    let repo = fakes::git::repo("fiber-quarantine-overwrite");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    let root = register_worktree(repo.path(), "new-wt");
    let taken = root.join(format!(".git.fiber-quarantined-{ms}"));
    std::fs::write(&taken, b"a person's file").expect("destination is taken");

    let report = quarantine_end_of_call(&home, repo.path(), &entries, ms);

    let failure = failure_for(&report, "new-wt/.git");
    assert!(failure.message.starts_with("not moved: "), "got {report:?}");
    assert!(repo.path().join(".git/worktrees/new-wt").is_dir());
    assert!(root.join(".git").is_file());
    assert_eq!(
        std::fs::read(&taken).expect("file reads"),
        b"a person's file"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn quarantine_fails_when_the_quarantine_directory_cannot_be_made() {
    let repo = fakes::git::repo("fiber-quarantine-blocked");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    let root = register_worktree(repo.path(), "new-wt");
    std::fs::write(
        common_dir(repo.path()).join("fiber-quarantine"),
        b"in the way",
    )
    .expect("a file blocks the directory");

    let report = quarantine_end_of_call(&home, repo.path(), &entries, 1_700_000_000_123);

    let failure = failure_for(&report, ".git/worktrees/new-wt");
    assert!(failure.message.starts_with("not moved: "), "got {report:?}");
    assert!(
        failure.message.contains("os error"),
        "the OS cause is named, got {report:?}"
    );
    assert!(report.restored.is_empty());
    assert!(root.join(".git").is_file());
    assert!(lists_worktree(repo.path(), "new-wt"));
}

#[cfg(target_os = "linux")]
#[test]
fn quarantine_leaves_a_recorded_registration_and_the_checkout_it_runs_in() {
    let ms = 1_700_000_000_123;
    let repo = fakes::git::repo("fiber-quarantine-skips");
    let home = protected_home(&repo);
    register_worktree(repo.path(), "recorded-wt");
    let entries = recorded_entries(repo.path());
    let running = register_worktree(repo.path(), "running-wt");
    register_worktree(repo.path(), "moved-wt");

    let report = quarantine_end_of_call(&home, &running, &entries, ms);

    assert!(report.failed.is_empty(), "got {report:?}");
    assert_eq!(
        restored_labels(&report),
        moved_labels(repo.path(), "worktrees/moved-wt", "moved-wt", ms)
            .into_iter()
            .collect::<BTreeSet<_>>()
    );
    assert!(lists_worktree(repo.path(), "recorded-wt"));
    assert!(
        running.join(".git").is_file(),
        "the call's own checkout stays"
    );
    assert!(repo.path().join(".git/worktrees/running-wt").is_dir());
}

#[cfg(target_os = "linux")]
#[test]
fn quarantine_refuses_a_registration_that_does_not_verify() {
    let repo = fakes::git::repo("fiber-quarantine-unverified");
    let home = protected_home(&repo);
    let entries = recorded_entries(repo.path());
    let root = register_worktree(repo.path(), "new-wt");
    std::fs::remove_file(root.join(".git")).expect("pointer removed");
    std::fs::create_dir(root.join(".git")).expect("a directory in its place");

    let report = quarantine_end_of_call(&home, repo.path(), &entries, 1_700_000_000_123);

    let message = &failure_for(&report, "new-wt").message;
    assert!(message.starts_with("not moved: "), "got {message}");
    assert!(
        message.ends_with("is not a regular Git pointer file"),
        "got {message}"
    );
    assert!(!common_dir(repo.path()).join("fiber-quarantine").exists());
    assert!(repo.path().join(".git/worktrees/new-wt").is_dir());
}

#[cfg(target_os = "linux")]
/// Whether `label` says a registration of `name` was removed or moved.
fn names_a_change_of(label: &str, name: &str) -> bool {
    label.contains(name) && (label.contains("(removed;") || label.contains("(moved to quarantine"))
}

#[cfg(target_os = "linux")]
#[test]
fn a_dead_call_among_live_peers_is_rolled_back_directly_by_the_last_to_finish() {
    let repo = fakes::git::repo("fiber-call-open-dead-peer");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let dead = begin_on_fake_clock(&handle, repo.path());
    let live = begin_on_fake_clock(&handle, repo.path());
    let root = register_worktree_with_fiber_state(repo.path(), "new-wt");
    drop(dead.guard);

    let report = live.guard.finish();

    assert_eq!(restored_labels(&report), rollback_labels("new-wt"));
    assert!(!common_dir(repo.path()).join("fiber-quarantine").exists());
    assert!(quarantined_pointers(&root).is_empty());
    assert!(
        !call_open_mark(&home).exists(),
        "the last call to end cleared the mark"
    );

    register_worktree(repo.path(), "later-wt");
    let next = begin_on_fake_clock(&handle, repo.path());
    assert!(
        next.guard
            .recovered
            .restored
            .iter()
            .all(|label| !names_a_change_of(label, "later-wt")),
        "got {:?}",
        next.guard.recovered
    );
    assert!(lists_worktree(repo.path(), "later-wt"));
}

#[cfg(target_os = "linux")]
#[test]
fn a_registration_fiber_approved_during_a_dead_call_survives_the_next_begin() {
    let repo = fakes::git::repo("fiber-call-open-approved");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let dead = begin_on_fake_clock(&handle, repo.path());
    let clock = fakes::clock::FakeClock::new();
    let made = handle
        .registering(
            repo.path(),
            REGISTRY_IDENTITY_BOUND,
            clock.as_ref(),
            || -> Result<PathBuf, String> { Ok(register_worktree(repo.path(), "new-wt")) },
            |root| Some(root.clone()),
        )
        .expect("the creation is approved");
    drop(dead.guard);

    let next = begin_on_clock(&handle, repo.path(), &clock_at(1_700_000_000_123));

    assert!(
        next.guard
            .recovered
            .restored
            .iter()
            .all(|label| !names_a_change_of(label, "new-wt")),
        "got {:?}",
        next.guard.recovered
    );
    assert!(made.join(".git").is_file());
    assert!(lists_worktree(repo.path(), "new-wt"));
    assert!(!common_dir(repo.path()).join("fiber-quarantine").exists());
}

#[cfg(all(target_os = "linux", unix))]
#[test]
fn a_dead_call_is_quarantined_on_the_pending_baseline_arm() {
    use std::os::unix::fs::PermissionsExt as _;

    let ms = 1_700_000_000_123;
    let repo = fakes::git::repo("fiber-call-open-pending");
    let home = protected_home(&repo);
    std::fs::create_dir_all(repo.path().join(".fiber")).expect("fiber dir created");
    let kept = repo.path().join(".fiber/keep.txt");
    std::fs::write(&kept, b"original").expect("file written");
    let handle = open_on_fake_clock(&home, repo.path());
    let dead = begin_on_fake_clock(&handle, repo.path());
    std::fs::write(&kept, b"approved").expect("approved write lands");
    let state_dir = baseline_file(&home)
        .parent()
        .expect("the baseline has a parent")
        .to_path_buf();
    std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o555))
        .expect("state directory becomes read-only");
    let noted = handle.note_approved_write(repo.path(), &kept);
    std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o755))
        .expect("state directory becomes writable again");
    noted.expect_err("the baseline cannot be persisted, so the entries stay pending");
    register_worktree(repo.path(), "new-wt");
    drop(dead.guard);

    let next = begin_on_clock(&handle, repo.path(), &clock_at(ms));

    assert_eq!(std::fs::read(&kept).expect("file reads"), b"approved");
    let moved = moved_labels(repo.path(), "worktrees/new-wt", "new-wt", ms);
    let restored = restored_labels(&next.guard.recovered);
    assert!(
        moved.iter().all(|label| restored.contains(label)),
        "got {restored:?}"
    );
    assert!(!lists_worktree(repo.path(), "new-wt"));
}

#[cfg(all(target_os = "linux", unix))]
#[test]
fn a_failed_finish_keeps_the_open_mark() {
    let repo = fakes::git::repo("fiber-call-open-failed-finish");
    let home = protected_home(&repo);
    let fiber = repo.path().join(".fiber");
    std::fs::create_dir(&fiber).expect("fiber dir");
    // Recorded read-only, so the restore cannot clear what a call adds.
    if !made_unwritable(&fiber) {
        return;
    }
    let handle = open_on_fake_clock(&home, repo.path());
    let begin = begin_on_fake_clock(&handle, repo.path());
    made_writable(&fiber);
    std::fs::write(fiber.join("extra"), b"unexpected").expect("extra child");
    assert!(made_unwritable(&fiber));

    let report = begin.guard.finish();
    made_writable(&fiber);

    assert!(
        !report.failed.is_empty(),
        "the restore fails, got {report:?}"
    );
    assert!(
        call_open_mark(&home).exists(),
        "a failed end keeps the mark"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_mark_that_cannot_be_removed_is_a_failed_entry() {
    let repo = fakes::git::repo("fiber-call-open-stuck");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let begin = begin_on_fake_clock(&handle, repo.path());
    let mark = call_open_mark(&home);
    std::fs::remove_file(&mark).expect("mark removed");
    std::fs::create_dir(&mark).expect("a directory in its place");
    std::fs::write(mark.join("inside"), b"x").expect("directory is not empty");

    let report = begin.guard.finish();

    let failure = report
        .failed
        .iter()
        .find(|failure| failure.path == "call-open")
        .unwrap_or_else(|| panic!("the mark is a failed entry, got {report:?}"));
    assert!(!failure.message.is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn a_finish_that_cannot_open_the_baseline_lock_keeps_the_mark() {
    let repo = fakes::git::repo("fiber-call-open-no-lock");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let begin = begin_on_fake_clock(&handle, repo.path());
    let lock = baseline_file(&home).with_file_name("baseline.lock");
    std::fs::remove_file(&lock).expect("lock removed");
    std::fs::create_dir(&lock).expect("a directory in its place");

    let report = begin.guard.finish();

    assert!(
        report
            .failed
            .iter()
            .any(|failure| failure.path == "baseline.json"),
        "got {report:?}"
    );
    assert!(call_open_mark(&home).exists());
}

#[cfg(target_os = "linux")]
#[test]
fn a_baseline_deleted_after_a_dead_call_accepts_its_registration() {
    let repo = fakes::git::repo("fiber-call-open-deleted-baseline");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let dead = begin_on_fake_clock(&handle, repo.path());
    register_worktree(repo.path(), "new-wt");
    drop(dead.guard);
    std::fs::remove_file(baseline_file(&home)).expect("the owner deletes the baseline");

    let next = begin_on_clock(&handle, repo.path(), &clock_at(1_700_000_000_123));

    assert!(
        next.guard.recovered.is_empty(),
        "got {:?}",
        next.guard.recovered
    );
    assert!(!common_dir(repo.path()).join("fiber-quarantine").exists());
    assert!(lists_worktree(repo.path(), "new-wt"));
    let adopted = std::fs::read_to_string(baseline_file(&home)).expect("baseline reads");
    assert!(adopted.contains("new-wt"), "the new baseline records it");
    assert!(call_open_mark(&home).exists(), "the new call owns a mark");
}

#[cfg(target_os = "linux")]
#[test]
fn a_begin_that_cannot_move_a_dead_calls_registration_refuses_and_keeps_the_mark() {
    let repo = fakes::git::repo("fiber-call-open-refused");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let dead = begin_on_fake_clock(&handle, repo.path());
    let root = register_worktree(repo.path(), "new-wt");
    drop(dead.guard);
    std::fs::write(
        common_dir(repo.path()).join("fiber-quarantine"),
        b"in the way",
    )
    .expect("a file blocks the directory");
    let before = std::fs::read(baseline_file(&home)).expect("baseline reads");

    let refused = handle
        .begin(
            repo.path(),
            "git",
            REGISTRY_IDENTITY_BOUND,
            &clock_at(1_700_000_000_123),
        )
        .expect_err("a move that fails refuses the call");

    let message = refused.to_string();
    assert!(message.contains(".git/worktrees/new-wt"), "got {message}");
    assert!(message.contains("not moved"), "got {message}");
    assert!(
        message.contains("The protected-path baseline is kept"),
        "got {message}"
    );
    assert_eq!(
        std::fs::read(baseline_file(&home)).expect("baseline reads"),
        before
    );
    assert!(call_open_mark(&home).exists());
    assert!(
        baseline_file(&home)
            .with_file_name("restore-failed")
            .exists()
    );
    assert!(root.join(".git").is_file());
    assert!(lists_worktree(repo.path(), "new-wt"));
}

#[cfg(target_os = "linux")]
#[test]
fn startup_keeps_the_baseline_and_the_mark_when_the_move_fails() {
    let repo = fakes::git::repo("fiber-call-open-startup-refused");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let dead = begin_on_fake_clock(&handle, repo.path());
    register_worktree(repo.path(), "new-wt");
    drop(dead.guard);
    std::fs::write(
        common_dir(repo.path()).join("fiber-quarantine"),
        b"in the way",
    )
    .expect("a file blocks the directory");

    let (_second, startup) = open_on_clock(&home, repo.path(), &clock_at(1_700_000_000_456));

    let report = startup.expect("the failure is reported");
    assert!(!report.failed.is_empty(), "got {report:?}");
    assert!(baseline_file(&home).exists());
    assert!(call_open_mark(&home).exists());
}

#[cfg(target_os = "linux")]
#[test]
fn a_dead_calls_worktree_is_kept_when_the_next_session_runs_in_it() {
    let repo = fakes::git::repo("fiber-call-open-runs-in");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let dead = begin_on_fake_clock(&handle, repo.path());
    let root = register_worktree(repo.path(), "new-wt");
    drop(dead.guard);

    let (_second, startup) = open_on_clock(&home, &root, &clock_at(1_700_000_000_456));

    assert!(
        startup.is_none(),
        "nothing is moved or failed, got {startup:?}"
    );
    assert!(root.join(".git").is_file());
    assert!(repo.path().join(".git/worktrees/new-wt").is_dir());
    assert!(!common_dir(repo.path()).join("fiber-quarantine").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn a_dead_call_that_registered_nothing_leaves_no_quarantine_directory() {
    let repo = fakes::git::repo("fiber-call-open-nothing");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let dead = begin_on_fake_clock(&handle, repo.path());
    drop(dead.guard);

    let next = begin_on_clock(&handle, repo.path(), &clock_at(1_700_000_000_123));

    assert!(
        next.guard.recovered.is_empty(),
        "got {:?}",
        next.guard.recovered
    );
    assert!(call_open_mark(&home).exists());
    assert!(!common_dir(repo.path()).join("fiber-quarantine").exists());
}

#[test]
fn the_probe_is_released_before_the_baseline_lock() {
    // `docs/sandbox.md`, "Protected paths": a recovery releases the active-lock
    // probe before the baseline lock.
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Spy(&'static str, Rc<RefCell<Vec<&'static str>>>);
    impl Drop for Spy {
        fn drop(&mut self) {
            self.1.borrow_mut().push(self.0);
        }
    }

    let order = Rc::new(RefCell::new(Vec::new()));

    super::protected::release_in_order(
        Spy("probe", Rc::clone(&order)),
        Spy("baseline lock", Rc::clone(&order)),
    );

    assert_eq!(*order.borrow(), ["probe", "baseline lock"]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_call_released_before_it_spawned_leaves_no_open_mark() {
    let repo = fakes::git::repo("fiber-call-open-released");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let begin = begin_on_fake_clock(&handle, repo.path());

    begin.guard.release();

    assert!(!call_open_mark(&home).exists());
    register_worktree(repo.path(), "new-wt");
    let next = begin_on_clock(&handle, repo.path(), &clock_at(1_700_000_000_123));
    assert!(
        next.guard.recovered.is_empty(),
        "got {:?}",
        next.guard.recovered
    );
    assert!(lists_worktree(repo.path(), "new-wt"));
    assert!(!common_dir(repo.path()).join("fiber-quarantine").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn a_released_call_among_live_peers_leaves_the_mark() {
    let repo = fakes::git::repo("fiber-call-open-released-peer");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let first = begin_on_fake_clock(&handle, repo.path());
    let second = begin_on_fake_clock(&handle, repo.path());

    first.guard.release();
    assert!(call_open_mark(&home).exists(), "a peer is still running");
    let _ended = second.guard.finish();

    assert!(!call_open_mark(&home).exists());
}

#[cfg(target_os = "linux")]
#[test]
fn a_release_that_cannot_open_the_baseline_lock_leaves_the_mark() {
    let repo = fakes::git::repo("fiber-call-open-release-no-lock");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let begin = begin_on_fake_clock(&handle, repo.path());
    let lock = baseline_file(&home).with_file_name("baseline.lock");
    std::fs::remove_file(&lock).expect("lock removed");
    std::fs::create_dir(&lock).expect("a directory in its place");

    begin.guard.release();

    assert!(call_open_mark(&home).exists());
}

#[cfg(target_os = "linux")]
#[test]
fn registering_keeps_a_registration_fiber_made_while_a_call_is_active() {
    let repo = fakes::git::repo("fiber-registering-keeps");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let begin = begin_on_fake_clock(&handle, repo.path());
    let clock = fakes::clock::FakeClock::new();
    let made = handle
        .registering(
            repo.path(),
            REGISTRY_IDENTITY_BOUND,
            clock.as_ref(),
            || -> Result<PathBuf, String> {
                // The window also holds a registration nothing approved.
                register_worktree(repo.path(), "other-wt");
                Ok(register_worktree(repo.path(), "new-wt"))
            },
            |root| Some(root.clone()),
        )
        .expect("the creation is approved");
    std::fs::create_dir_all(made.join(".fiber")).expect("state directory");
    std::fs::write(made.join(".fiber/state"), b"x").expect("state");

    let report = begin.guard.finish();

    assert!(
        made.join(".git").is_file(),
        "Fiber's worktree keeps its pointer"
    );
    assert!(repo.path().join(".git/worktrees/new-wt").is_dir());
    assert!(lists_worktree(repo.path(), "new-wt"));
    assert!(
        !made.join(".fiber/state").exists(),
        "its `.fiber/` is a protected path like any other"
    );
    assert!(
        report
            .restored
            .iter()
            .all(|label| !(label.contains("(removed;") && label.contains("new-wt"))),
        "the approved registration is not rolled back, got {report:?}"
    );
    assert!(
        !repo.path().join("other-wt/.git").exists(),
        "the hook approves only the root it was given"
    );
    assert!(!repo.path().join(".git/worktrees/other-wt").exists());
    assert!(
        report
            .restored
            .contains(&"other-wt/.git (removed; the files in other-wt remain)".to_owned()),
        "got {report:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn registering_holds_the_baseline_lock_while_create_runs() {
    let repo = fakes::git::repo("fiber-registering-lock");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let begin = begin_on_fake_clock(&handle, repo.path());
    let lock_path = baseline_file(&home).with_file_name("baseline.lock");
    let clock = fakes::clock::FakeClock::new();

    let held_during_create = handle
        .registering(
            repo.path(),
            REGISTRY_IDENTITY_BOUND,
            clock.as_ref(),
            || -> Result<bool, String> {
                let lock = baseline::open_lock(&lock_path).expect("lock opens");
                Ok(matches!(
                    lock.try_lock(),
                    Err(std::fs::TryLockError::WouldBlock)
                ))
            },
            |_held| None,
        )
        .expect("the creation runs");

    assert!(held_during_create, "creation runs under the baseline lock");
    // A concurrently forked child can retain the released descriptor until
    // exec. Check the release only after that spawn window has closed.
    let no_child_forking = support::spawn::hold();
    let lock = baseline::open_lock(&lock_path).expect("lock opens");
    assert!(
        lock.try_lock().is_ok(),
        "the lock is released once registering returns"
    );
    drop(lock);
    drop(no_child_forking);
    begin.guard.finish();
}

/// Whether `/proc/locks` lists a blocked request (`->`) on the file with
/// `inode`: a thread waiting in `flock` for a lock another holds.
#[cfg(target_os = "linux")]
fn lock_has_a_blocked_waiter(inode: u64) -> bool {
    let locks = std::fs::read_to_string("/proc/locks").expect("the kernel lists its locks");
    let suffix = format!(":{inode}");
    locks.lines().any(|line| {
        let mut fields = line.split_whitespace();
        fields.nth(1) == Some("->") && fields.any(|field| field.ends_with(&suffix))
    })
}

#[cfg(target_os = "linux")]
#[test]
fn finish_waits_for_an_in_flight_creation_then_keeps_it() {
    use std::os::unix::fs::MetadataExt as _;

    let repo = fakes::git::repo("fiber-finish-waits");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let begin = begin_on_fake_clock(&handle, repo.path());
    let lock_path = baseline_file(&home).with_file_name("baseline.lock");
    let handle = &handle;
    let repo_path = repo.path();
    std::thread::scope(|scope| {
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<Report>();
        scope.spawn(move || {
            let clock = fakes::clock::FakeClock::new();
            handle
                .registering(
                    repo_path,
                    REGISTRY_IDENTITY_BOUND,
                    clock.as_ref(),
                    || -> Result<PathBuf, String> {
                        let root = register_worktree(repo_path, "new-wt");
                        entered_tx.send(()).expect("the test listens");
                        // The test's sender dropping, on a failed wait, ends this too.
                        let _released = release_rx.recv();
                        Ok(root)
                    },
                    |root| Some(root.clone()),
                )
                .expect("the creation is approved");
        });
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&entered_rx, "the creation to register the worktree");
        scope.spawn(move || {
            done_tx
                .send(begin.guard.finish())
                .expect("the test listens");
        });
        // The kernel lists a blocked `flock` request beside the held lock:
        // once the finish shows there, it is waiting on the baseline lock
        // the creation holds, and cannot have answered.
        let lock_inode = std::fs::metadata(&lock_path)
            .expect("the baseline lock exists")
            .ino();
        fakes::wait_until(
            "the finish to block on the baseline lock",
            fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            move || lock_has_a_blocked_waiter(lock_inode),
        );
        assert!(
            done_rx.try_recv().is_err(),
            "the finish waits while the creation holds the lock"
        );
        release_tx.send(()).expect("the creation listens");
        let report = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&done_rx, "the finish after the creation");
        assert!(
            report.is_empty(),
            "the finish keeps the approved registration, got {report:?}"
        );
    });
    assert!(repo.path().join("new-wt/.git").is_file());
    assert!(repo.path().join(".git/worktrees/new-wt").is_dir());
}

#[cfg(target_os = "linux")]
#[test]
fn a_creation_that_fails_after_registering_is_rolled_back_by_the_next_finish() {
    let repo = fakes::git::repo("fiber-registering-fails");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let begin = begin_on_fake_clock(&handle, repo.path());
    let clock = fakes::clock::FakeClock::new();

    let outcome = handle.registering(
        repo.path(),
        REGISTRY_IDENTITY_BOUND,
        clock.as_ref(),
        || -> Result<PathBuf, String> {
            register_worktree_with_fiber_state(repo.path(), "new-wt");
            Err("the checkout failed".to_owned())
        },
        |root| Some(root.clone()),
    );

    assert_eq!(
        outcome,
        Err(super::protected::Registering::Create(
            "the checkout failed".to_owned()
        ))
    );
    let report = begin.guard.finish();
    assert_eq!(restored_labels(&report), rollback_labels("new-wt"));
}

#[cfg(target_os = "linux")]
#[test]
fn registering_without_project_state_only_runs_create() {
    let repo = fakes::git::repo("fiber-registering-no-state");
    let home = protected_home(&repo);
    let handle = ProtectedPaths::deferred(&home, repo.path()).expect("the handle defers");
    let clock = fakes::clock::FakeClock::new();
    let mut ran = false;

    let outcome = handle.registering(
        repo.path(),
        REGISTRY_IDENTITY_BOUND,
        clock.as_ref(),
        || -> Result<(), String> {
            ran = true;
            Ok(())
        },
        |()| Some(repo.path().join("never-read")),
    );

    assert_eq!(outcome, Ok(()));
    assert!(ran, "create ran");
    assert!(!home.exists(), "no state directory appeared");
}

#[cfg(target_os = "linux")]
#[test]
fn registering_reports_an_approval_that_cannot_be_recorded() {
    let repo = fakes::git::repo("fiber-registering-unrecorded");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let begin = begin_on_fake_clock(&handle, repo.path());
    std::fs::write(baseline_file(&home), b"{").expect("the baseline is invalid JSON");
    let clock = fakes::clock::FakeClock::new();

    let outcome = handle.registering(
        repo.path(),
        REGISTRY_IDENTITY_BOUND,
        clock.as_ref(),
        || -> Result<PathBuf, String> { Ok(register_worktree(repo.path(), "new-wt")) },
        |root| Some(root.clone()),
    );

    let Err(super::protected::Registering::Protect(cause)) = outcome else {
        panic!("an unreadable baseline cannot record the approval, got {outcome:?}");
    };
    assert!(!cause.is_empty(), "the failure names its cause");
    assert!(
        repo.path().join("new-wt/.git").is_file(),
        "the created worktree stays"
    );
    drop(begin);
}

#[cfg(target_os = "linux")]
#[test]
fn an_approved_write_refuses_a_baseline_another_project_wrote() {
    let repo = fakes::git::repo("fiber-foreign-baseline");
    let home = protected_home(&repo);
    let handle = open_on_fake_clock(&home, repo.path());
    let begin = begin_on_fake_clock(&handle, repo.path());
    baseline::write_baseline(&baseline_file(&home), &[]).expect("a baseline with no marker");

    let error = handle
        .note_approved_write(repo.path(), &repo.path().join(".git/config"))
        .expect_err("a baseline that does not record this project is refused");

    assert!(
        error.contains("belongs to another project identity"),
        "{error}"
    );
    drop(begin);
}

#[cfg(target_os = "linux")]
#[test]
fn registry_approved_entries_cover_the_pointer_commondir_config_and_fiber_paths() {
    let repo = fakes::git::repo("fiber-approved-entries");
    let root = register_worktree(repo.path(), "new-wt");
    let found = identity_on_fake_clock(repo.path());

    let entries = registry::approved_entries(repo.path(), &found, &root).expect("a real worktree");

    let main_root = repo.path().canonicalize().expect("repository resolves");
    let root = root.canonicalize().expect("root resolves");
    let admin = main_root.join(".git/worktrees/new-wt");
    let paths: std::collections::BTreeSet<PathBuf> = entries
        .iter()
        .map(|entry| PathBuf::from(&entry.path))
        .collect();
    assert_eq!(
        paths,
        [
            root.join(".git"),
            admin.join("commondir"),
            admin.join("config.worktree"),
            root.join(".fiber"),
        ]
        .into_iter()
        .collect()
    );
    for entry in &entries {
        assert_eq!(
            entry.display,
            baseline::display(&main_root, Path::new(&entry.path))
        );
    }

    // A directory git does not list as a worktree names the failed check.
    let plain = repo.path().join("plain");
    std::fs::create_dir(&plain).expect("plain directory");
    let error = registry::approved_entries(repo.path(), &found, &plain)
        .expect_err("an unlisted directory is not approved");
    assert!(error.contains("does not list"), "got {error}");

    // A forged registration passes git's listing and fails the identity check.
    let common = common_dir(repo.path());
    let victim = repo.path().join("victim");
    std::fs::create_dir_all(&victim).expect("victim directory");
    std::fs::write(
        victim.join(".git"),
        format!("gitdir: {}\n", common.join("worktrees/new-wt").display()),
    )
    .expect("victim pointer");
    let forged = common.join("worktrees/forged");
    std::fs::create_dir_all(&forged).expect("forged admin directory");
    std::fs::write(
        forged.join("gitdir"),
        format!("{}\n", victim.join(".git").display()),
    )
    .expect("forged back-pointer");
    std::fs::write(forged.join("commondir"), b"../..\n").expect("forged commondir");
    std::fs::write(
        forged.join("HEAD"),
        fakes::git::git(repo.path(), &["rev-parse", "HEAD"]),
    )
    .expect("forged HEAD");
    let error = registry::approved_entries(repo.path(), &found, &victim)
        .expect_err("a forged registration is not approved");
    assert!(error.contains("does not name"), "got {error}");
}

#[cfg(test)]
mod protected_mutant_regressions {
    use super::super::protected::{ProtectedPaths, baseline};
    use std::path::{Path, PathBuf};

    fn home(dir: &fakes::TempDir) -> PathBuf {
        dir.path().join("fiber-home")
    }

    fn open(home: &Path, workspace: &Path) -> std::sync::Arc<ProtectedPaths> {
        ProtectedPaths::open(
            home,
            workspace,
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("open protected paths")
        .0
    }

    fn baseline_file(home: &Path) -> PathBuf {
        let mut paths = Vec::new();
        for project in std::fs::read_dir(home.join("projects")).expect("projects list") {
            paths.push(
                project
                    .expect("project entry")
                    .path()
                    .join("protected-paths/baseline.json"),
            );
        }
        assert_eq!(paths.len(), 1, "one project baseline exists");
        paths.pop().expect("one project baseline")
    }

    #[test]
    fn active_calls_distinguish_missing_from_corrupt_baselines() {
        let workspace = fakes::TempDir::new("fiber-protected-active-missing");
        std::fs::create_dir_all(workspace.path().join(".fiber")).expect("fiber dir");
        let home = home(&workspace);
        let handle = open(&home, workspace.path());
        let active = handle
            .begin(
                workspace.path(),
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System,
            )
            .expect("first call begins");
        let baseline = baseline_file(&home);
        std::fs::remove_file(&baseline).expect("baseline removed while active");
        let missing = handle
            .begin(
                workspace.path(),
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System,
            )
            .expect_err("a missing active baseline fails closed");
        assert!(
            missing
                .message
                .contains("baseline is missing while confined calls are active"),
            "missing has its specific cause: {missing}"
        );

        std::fs::write(&baseline, b"not json").expect("baseline corrupted");
        let corrupt = handle
            .begin(
                workspace.path(),
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System,
            )
            .expect_err("corrupt active baseline fails closed");
        assert!(
            !corrupt.message.contains("baseline is missing"),
            "corrupt data keeps its parse cause: {corrupt}"
        );
        active.guard.finish();
    }

    #[test]
    fn approved_writes_ignore_a_missing_baseline_but_propagate_corruption() {
        let workspace = fakes::TempDir::new("fiber-protected-approved-missing");
        let fiber = workspace.path().join(".fiber");
        std::fs::create_dir_all(&fiber).expect("fiber dir");
        let protected = fiber.join("keep.txt");
        std::fs::write(&protected, b"original").expect("protected file");
        let home = home(&workspace);
        let handle = open(&home, workspace.path());
        let active = handle
            .begin(
                workspace.path(),
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System,
            )
            .expect("call begins");
        let baseline = baseline_file(&home);
        std::fs::remove_file(&baseline).expect("baseline removed");
        handle
            .note_approved_write(workspace.path(), &protected)
            .expect("missing baseline is a no-op");
        std::fs::write(&baseline, b"not json").expect("baseline corrupted");
        let error = handle
            .note_approved_write(workspace.path(), &protected)
            .expect_err("corrupt baseline is not a no-op");
        assert!(
            !error.contains("missing"),
            "the parse cause survives: {error}"
        );
        active.guard.finish();
    }

    #[cfg(unix)]
    #[test]
    fn approved_writes_match_paths_resolved_through_a_workspace_symlink() {
        use std::os::unix::fs::symlink;

        let dir = fakes::TempDir::new("fiber-protected-approved-alias");
        let workspace = dir.path().join("workspace");
        let fiber = workspace.join(".fiber");
        std::fs::create_dir_all(&fiber).expect("fiber dir");
        let protected = fiber.join("keep.txt");
        std::fs::write(&protected, b"original").expect("protected file");
        let alias = dir.path().join("workspace-alias");
        symlink(&workspace, &alias).expect("workspace alias");
        let home = home(&dir);
        let handle = open(&home, &alias);
        let active = handle
            .begin(
                &alias,
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System,
            )
            .expect("call begins through alias");

        std::fs::write(&protected, b"approved").expect("approved write");
        let resolved = std::fs::canonicalize(&protected).expect("file resolves through alias");
        handle
            .note_approved_write(&alias, &resolved)
            .expect("the resolved spelling advances its entry");
        std::fs::write(&protected, b"shell").expect("shell changes the file");
        let report = active.guard.finish();
        assert_eq!(report.restored, vec![".fiber".to_owned()]);
        assert_eq!(
            std::fs::read(&protected).expect("protected file restored"),
            b"approved",
            "canonical and lexical workspace spellings identify one protected entry"
        );
    }

    #[test]
    fn an_approved_descendant_does_not_replace_a_baseline_file_with_a_directory() {
        let workspace = fakes::TempDir::new("fiber-protected-approved-descendant");
        let protected = workspace.path().join(".fiber");
        std::fs::write(&protected, b"original file").expect("baseline file");
        let home = home(&workspace);
        let handle = open(&home, workspace.path());
        let active = handle
            .begin(
                workspace.path(),
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System,
            )
            .expect("call begins");
        std::fs::remove_file(&protected).expect("file replaced");
        std::fs::create_dir(&protected).expect("replacement directory");
        let child = protected.join("approved.txt");
        std::fs::write(&child, b"approved").expect("approved descendant");
        handle
            .note_approved_write(workspace.path(), &child)
            .expect("a non-protected descendant is ignored");
        let report = active.guard.finish();
        assert_eq!(
            std::fs::read(&protected).expect("baseline file restored"),
            b"original file",
            "the approved descendant cannot advance a file entry"
        );
        assert_eq!(report.restored, vec![".fiber".to_owned()]);
    }

    #[test]
    fn a_missing_baseline_at_call_end_is_reported() {
        let workspace = fakes::TempDir::new("fiber-protected-end-missing");
        std::fs::create_dir_all(workspace.path().join(".fiber")).expect("fiber dir");
        let home = home(&workspace);
        let active = open(&home, workspace.path())
            .begin(
                workspace.path(),
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System,
            )
            .expect("call begins");
        std::fs::remove_file(baseline_file(&home)).expect("baseline removed");
        let report = active.guard.finish();
        assert_eq!(report.failed.len(), 1, "missing baseline is reported");
        assert_eq!(report.failed[0].path, "baseline.json");
    }

    #[cfg(unix)]
    #[test]
    fn a_stale_recovery_failure_fails_begin_and_keeps_the_baseline() {
        use std::os::unix::fs::PermissionsExt as _;

        let workspace = fakes::TempDir::new("fiber-protected-stale-failure");
        let fiber = workspace.path().join(".fiber");
        std::fs::create_dir(&fiber).expect("fiber dir");
        std::fs::set_permissions(&fiber, std::fs::Permissions::from_mode(0o555))
            .expect("baseline is not writable");
        let home = home(&workspace);
        let handle = open(&home, workspace.path());
        let first = handle
            .begin(
                workspace.path(),
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System,
            )
            .expect("first call begins");
        drop(first.guard);
        let recorded = std::fs::read(baseline_file(&home)).expect("baseline reads");

        std::fs::set_permissions(&fiber, std::fs::Permissions::from_mode(0o755))
            .expect("allow unexpected child creation");
        let extra = fiber.join("extra");
        std::fs::write(&extra, b"unexpected").expect("extra child");
        std::fs::set_permissions(&fiber, std::fs::Permissions::from_mode(0o555))
            .expect("make directory non-writable");
        if std::fs::remove_file(&extra).is_ok() {
            // A privileged runner can remove a child from a read-only
            // directory; it cannot exercise this recovery failure.
            std::fs::set_permissions(&fiber, std::fs::Permissions::from_mode(0o755))
                .expect("restore directory mode");
            return;
        }

        let refused = handle.begin(
            workspace.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        );
        let kept = std::fs::read(baseline_file(&home)).expect("baseline reads");
        std::fs::set_permissions(&fiber, std::fs::Permissions::from_mode(0o755))
            .expect("restore directory mode");
        let refused = refused.expect_err("a stale recovery failure fails the call closed");
        assert!(
            refused
                .to_string()
                .contains("Protected path .fiber changed"),
            "the refusal names the failed path: {refused}"
        );
        assert_eq!(
            kept, recorded,
            "the unrecorded child never becomes part of the baseline"
        );
    }

    #[cfg(unix)]
    #[test]
    fn clearing_pending_keeps_new_worktrees_protected() {
        use std::os::unix::fs::PermissionsExt as _;

        let repo = fakes::git::repo("fiber-protected-cleared-pending");
        let home = home(&repo);
        let handle = open(&home, repo.path());
        let first = handle
            .begin(
                repo.path(),
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System,
            )
            .expect("first call begins");
        let config = repo.path().join(".git/config");
        let mut approved = std::fs::read(&config).expect("git config reads");
        approved.extend_from_slice(b"\n# approved write\n");
        std::fs::write(&config, &approved).expect("approved config write");
        let state_dir = baseline_file(&home)
            .parent()
            .expect("baseline has parent")
            .to_path_buf();
        std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o555))
            .expect("state dir read-only");
        let update = handle.note_approved_write(repo.path(), &config);
        std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o755))
            .expect("state dir writable");
        if update.is_ok() {
            first.guard.finish();
            return;
        }
        first.guard.finish();

        let linked = repo.path().join("wt1");
        fakes::git::git(
            repo.path(),
            &[
                "worktree",
                "add",
                "--detach",
                linked.to_str().expect("UTF-8 path"),
            ],
        );
        let pointer = linked.join(".git");
        let original_pointer = std::fs::read(&pointer).expect("linked pointer reads");
        let second = handle
            .begin(
                repo.path(),
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System,
            )
            .expect("new call snapshots new worktree");
        std::fs::write(&pointer, b"damaged pointer").expect("pointer damaged");
        let report = second.guard.finish();
        assert_eq!(
            std::fs::read(&pointer).expect("pointer restored"),
            original_pointer,
            "persisted pending state must not hide newly discovered worktrees"
        );
        assert!(
            report.restored.iter().any(|path| path == "wt1/.git"),
            "new pointer is reported: {report:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn denied_metadata_is_not_mistaken_for_a_missing_snapshot_entry() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = fakes::TempDir::new("fiber-protected-snapshot-metadata");
        let blocked = dir.path().join("blocked");
        std::fs::create_dir(&blocked).expect("parent directory");
        std::fs::write(blocked.join("entry"), b"data").expect("entry");
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o000))
            .expect("parent unreadable");
        let path = blocked.join("entry");
        if std::fs::symlink_metadata(&path).is_ok() {
            std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o700))
                .expect("restore parent mode");
            return;
        }
        assert!(
            baseline::snapshot_kind(&path).is_err(),
            "permission failure is not recorded as Missing"
        );
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o700))
            .expect("restore parent mode");
    }

    #[cfg(unix)]
    #[test]
    fn snapshots_preserve_permission_bits_not_just_file_contents() {
        use super::super::protected::baseline::EntryKind;
        use std::os::unix::fs::PermissionsExt as _;

        let dir = fakes::TempDir::new("fiber-protected-snapshot-mode");
        let path = dir.path().join("file");
        std::fs::write(&path, b"same").expect("file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o751))
            .expect("specific mode");
        let EntryKind::File { mode, .. } = baseline::snapshot_kind(&path).expect("snapshot") else {
            panic!("regular file keeps its kind");
        };
        assert_eq!(mode & 0o7777, 0o751, "all permission bits are captured");
    }

    #[cfg(unix)]
    #[test]
    fn a_snapshot_never_reads_a_file_through_a_name_swapped_for_a_symlink() {
        use super::super::protected::pinned::{Site, gap};

        let dir = fakes::TempDir::new("fiber-protected-snapshot-swap-file");
        let path = dir.path().join("file");
        std::fs::write(&path, b"recorded").expect("file");
        let victim = dir.path().join("victim");
        std::fs::write(&victim, b"victim").expect("victim");
        let target = victim.clone();
        let _armed = gap::arm(Site::SnapshotRead, move |name| {
            std::fs::remove_file(name).expect("name cleared");
            std::os::unix::fs::symlink(&target, name).expect("name linked to the victim");
        });

        let result = baseline::snapshot_kind(&path);

        let error = result.expect_err("a swapped name is not recorded through its link");
        assert!(error.contains("could not be recorded"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_snapshot_never_lists_a_directory_through_a_name_swapped_for_a_symlink() {
        use super::super::protected::pinned::{Site, gap};

        let dir = fakes::TempDir::new("fiber-protected-snapshot-swap-dir");
        let path = dir.path().join("tree");
        std::fs::create_dir(&path).expect("tree");
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).expect("outside");
        std::fs::write(outside.join("secret"), b"outside").expect("outside file");
        let (target, moved) = (outside.clone(), dir.path().join("moved"));
        let _armed = gap::arm(Site::SnapshotList, move |name| {
            std::fs::rename(name, &moved).expect("directory moved away");
            std::os::unix::fs::symlink(&target, name).expect("name linked outside");
        });

        let result = baseline::snapshot_kind(&path);

        let error = result.expect_err("a swapped name is not listed through its link");
        assert!(error.contains("could not be recorded"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_swapped_in_at_snapshot_is_an_error_not_a_hang() {
        use super::super::protected::pinned::{Site, gap};

        let dir = fakes::TempDir::new("fiber-protected-snapshot-swap-fifo");
        let path = dir.path().join("file");
        std::fs::write(&path, b"recorded").expect("file");
        let name = path.clone();
        let _armed = gap::arm(Site::SnapshotRead, move |_| {
            std::fs::remove_file(&name).expect("file removed");
            fakes::fifo(&name);
        });

        let error = baseline::snapshot_kind(&path).expect_err("a FIFO is not recorded as a file");

        assert!(error.contains("could not be recorded"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_snapshot_of_a_path_whose_parent_is_missing_is_missing() {
        use super::super::protected::baseline::EntryKind;

        let dir = fakes::TempDir::new("fiber-protected-snapshot-no-parent");

        let kind = baseline::snapshot_kind(&dir.path().join("absent/inner/file"))
            .expect("a missing parent is not an error");

        assert_eq!(kind, EntryKind::Missing);
        assert!(
            !dir.path().join("absent").exists(),
            "a snapshot creates nothing"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_snapshot_whose_name_cannot_be_looked_up_fails_instead_of_recording_missing() {
        let dir = fakes::TempDir::new("fiber-protected-snapshot-long-name");
        // Longer than NAME_MAX: the lookup fails with ENAMETOOLONG, not ENOENT.
        let path = dir.path().join("n".repeat(300));

        let error = baseline::snapshot_kind(&path)
            .expect_err("a name that cannot be looked up is not a missing path");

        assert!(error.contains("could not be recorded"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_snapshot_records_a_nested_tree_through_descriptors() {
        use super::super::protected::baseline::EntryKind;
        use std::collections::BTreeMap;
        use std::ffi::OsString;

        let dir = fakes::TempDir::new("fiber-protected-snapshot-tree");
        let tree = dir.path().join("tree");
        std::fs::create_dir_all(tree.join("sub")).expect("tree");
        fakes::set_mode(&tree, 0o750);
        fakes::set_mode(&tree.join("sub"), 0o700);
        std::fs::write(tree.join("file"), b"bytes").expect("file");
        fakes::set_mode(&tree.join("file"), 0o640);
        std::os::unix::fs::symlink("file", tree.join("link")).expect("link");
        std::fs::write(tree.join("sub/inner"), b"in").expect("inner");
        fakes::set_mode(&tree.join("sub/inner"), 0o600);

        let kind = baseline::snapshot_kind(&tree).expect("snapshot");

        // The baseline records the whole mode word, file-type bits included.
        let expected = EntryKind::Dir {
            mode: 0o040_750,
            children: BTreeMap::from([
                (
                    OsString::from("file"),
                    EntryKind::File {
                        mode: 0o100_640,
                        bytes: b"bytes".to_vec(),
                    },
                ),
                (
                    OsString::from("link"),
                    EntryKind::Symlink {
                        target: "file".into(),
                    },
                ),
                (
                    OsString::from("sub"),
                    EntryKind::Dir {
                        mode: 0o040_700,
                        children: BTreeMap::from([(
                            OsString::from("inner"),
                            EntryKind::File {
                                mode: 0o100_600,
                                bytes: b"in".to_vec(),
                            },
                        )]),
                    },
                ),
            ]),
        };
        assert_eq!(kind, expected);
    }

    #[cfg(unix)]
    #[test]
    fn an_unchanged_link_to_the_same_target_is_not_reported() {
        let workspace = fakes::TempDir::new("fiber-protected-unchanged-link");
        let fiber = workspace.path().join(".fiber");
        std::fs::create_dir(&fiber).expect("fiber dir");
        let target = fiber.join("target");
        let link = fiber.join("link");
        std::fs::write(&target, b"target").expect("target file");
        std::os::unix::fs::symlink("target", &link).expect("symlink");
        let handle = open(&home(&workspace), workspace.path());
        let active = handle
            .begin(
                workspace.path(),
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System,
            )
            .expect("call begins");
        let report = active.guard.finish();
        assert!(report.is_empty(), "unchanged link is quiet: {report:?}");
        assert_eq!(
            std::fs::read_link(&link).expect("link reads"),
            Path::new("target")
        );
    }

    #[cfg(unix)]
    #[test]
    fn mode_only_damage_is_restored_with_the_recorded_mode() {
        use std::os::unix::fs::PermissionsExt as _;

        let workspace = fakes::TempDir::new("fiber-protected-mode-only");
        let fiber = workspace.path().join(".fiber");
        std::fs::create_dir(&fiber).expect("fiber dir");
        let protected = fiber.join("keep.txt");
        std::fs::write(&protected, b"same bytes").expect("protected file");
        std::fs::set_permissions(&protected, std::fs::Permissions::from_mode(0o640))
            .expect("baseline mode");
        let active = open(&home(&workspace), workspace.path())
            .begin(
                workspace.path(),
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System,
            )
            .expect("call begins");
        std::fs::set_permissions(&protected, std::fs::Permissions::from_mode(0o600))
            .expect("mode changed only");
        let report = active.guard.finish();
        assert_eq!(report.restored, vec![".fiber".to_owned()]);
        assert_eq!(
            std::fs::metadata(&protected)
                .expect("file stats")
                .permissions()
                .mode()
                & 0o7777,
            0o640,
            "unchanged bytes do not hide changed permissions"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_extra_child_that_cannot_be_inspected_is_not_claimed_removed() {
        use std::os::unix::fs::PermissionsExt as _;

        let workspace = fakes::TempDir::new("fiber-protected-remove-denied");
        let fiber = workspace.path().join(".fiber");
        std::fs::create_dir(&fiber).expect("fiber dir");
        std::fs::set_permissions(&fiber, std::fs::Permissions::from_mode(0o400))
            .expect("baseline directory mode");
        if std::fs::read_dir(&fiber).is_err() {
            std::fs::set_permissions(&fiber, std::fs::Permissions::from_mode(0o700))
                .expect("restore directory mode");
            return;
        }
        let active = open(&home(&workspace), workspace.path())
            .begin(
                workspace.path(),
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System,
            )
            .expect("call begins");
        std::fs::set_permissions(&fiber, std::fs::Permissions::from_mode(0o700))
            .expect("allow child creation");
        let extra = fiber.join("extra");
        std::fs::write(&extra, b"unexpected").expect("extra child");
        std::fs::set_permissions(&fiber, std::fs::Permissions::from_mode(0o400))
            .expect("deny child lookup");
        if std::fs::symlink_metadata(&extra).is_ok() {
            std::fs::set_permissions(&fiber, std::fs::Permissions::from_mode(0o700))
                .expect("restore directory mode");
            return;
        }
        let report = active.guard.finish();
        std::fs::set_permissions(&fiber, std::fs::Permissions::from_mode(0o700))
            .expect("restore directory mode");
        assert_eq!(report.failed.len(), 1, "inspection failure is reported");
        assert_eq!(report.failed[0].path, ".fiber");
        assert!(extra.exists(), "the uninspected child remains");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn supervisor_ids_match_the_kernel_queries() {
        use super::super::protected::{parent_pid, process_group};
        use rustix::process::{Pid, getpgid, getppid};

        let current = std::process::id();
        let pid = Pid::from_raw(i32::try_from(current).expect("pid fits"))
            .expect("current pid is positive");
        let current_group =
            u32::try_from(getpgid(None).expect("current process group").as_raw_pid())
                .expect("group fits");
        let target_group = u32::try_from(
            getpgid(Some(pid))
                .expect("target process group")
                .as_raw_pid(),
        )
        .expect("group fits");
        let expected_parent =
            u32::try_from(getppid().expect("parent pid").as_raw_pid()).expect("parent pid fits");
        assert_eq!(process_group(None), Some(current_group));
        assert_eq!(process_group(Some(current)), Some(target_group));
        assert_eq!(parent_pid(), Some(expected_parent));
    }

    #[cfg(unix)]
    #[test]
    fn git_identity_lookup_fails_closed_when_dot_git_lookup_crosses_a_regular_file() {
        let dir = fakes::TempDir::new("fiber-protected-dot-git-enotdir");
        let regular_file = dir.path().join("regular-file");
        std::fs::write(&regular_file, b"not a directory").expect("regular-file component");
        let workspace = regular_file.join("workspace");
        let dot_git = workspace.join(".git");

        let error = std::fs::symlink_metadata(&dot_git).expect_err(".git lookup crosses a file");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotADirectory,
            "the fixture makes the .git lookup fail with ENOTDIR"
        );
        assert!(
            baseline::identity(
                &workspace,
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System
            )
            .is_err(),
            "ENOTDIR while looking for .git must not become a workspace identity"
        );
    }

    #[cfg(unix)]
    #[test]
    fn git_identity_lookup_fails_closed_for_a_symlink_dot_git_entry() {
        use std::os::unix::fs::symlink;

        let dir = fakes::TempDir::new("fiber-protected-dot-git-symlink");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir(&workspace).expect("workspace");
        let pointer = dir.path().join("git-pointer");
        std::fs::write(&pointer, "gitdir: missing-gitdir\n").expect("pointer contents");
        let dot_git = workspace.join(".git");
        symlink(&pointer, &dot_git).expect("symlink .git entry");
        assert!(
            std::fs::symlink_metadata(&dot_git)
                .expect(".git entry metadata")
                .file_type()
                .is_symlink(),
            "the fixture is a non-regular .git entry"
        );

        assert!(
            baseline::identity(
                &workspace,
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System
            )
            .is_err(),
            "a symlink .git entry must remain fail-closed when Git cannot use it"
        );
    }

    #[cfg(unix)]
    #[test]
    fn git_pointer_target_with_head_keeps_identity_on_git_failure() {
        use std::os::unix::fs::symlink;

        let dir = fakes::TempDir::new("fiber-protected-pointer-head");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir(&workspace).expect("workspace");
        let gitdir = dir.path().join("gitdir");
        std::fs::create_dir(&gitdir).expect("gitdir");
        std::fs::write(gitdir.join("HEAD"), b"not-a-ref\n").expect("present but invalid HEAD");
        let gitdir_link = dir.path().join("gitdir-link");
        symlink(&gitdir, &gitdir_link).expect("gitdir symlink");
        std::fs::write(
            workspace.join(".git"),
            format!("gitdir: {}\n", gitdir_link.display()),
        )
        .expect("write pointer to gitdir");

        assert!(
            baseline::identity(
                &workspace,
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System
            )
            .is_err(),
            "a pointer target with HEAD remains a repository marker after Git fails"
        );
    }

    #[cfg(unix)]
    #[test]
    fn git_pointer_directory_target_with_head_keeps_identity_on_git_failure() {
        let dir = fakes::TempDir::new("fiber-protected-pointer-directory-head");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir(&workspace).expect("workspace");
        let gitdir = dir.path().join("gitdir");
        std::fs::create_dir(&gitdir).expect("directory gitdir");
        std::fs::write(gitdir.join("HEAD"), b"not-a-ref\n").expect("present but invalid HEAD");
        std::fs::write(
            workspace.join(".git"),
            format!("gitdir: {}\n", gitdir.display()),
        )
        .expect("write pointer to directory gitdir");

        assert!(
            baseline::identity(
                &workspace,
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System
            )
            .is_err(),
            "a directory pointer target with HEAD remains a repository marker after Git fails"
        );
    }

    #[cfg(unix)]
    #[test]
    fn git_pointer_head_lookup_fails_closed_below_a_regular_file() {
        let dir = fakes::TempDir::new("fiber-protected-head-enotdir");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir(&workspace).expect("workspace");
        let regular_file = dir.path().join("regular-file");
        std::fs::write(&regular_file, b"not a directory").expect("regular-file component");
        let gitdir = regular_file.join("gitdir");
        std::fs::write(
            workspace.join(".git"),
            format!("gitdir: {}\n", gitdir.display()),
        )
        .expect("write pointer below regular file");

        let error = std::fs::metadata(&gitdir).expect_err("gitdir lookup crosses a file");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotADirectory,
            "the fixture makes the gitdir lookup fail with ENOTDIR"
        );
        assert!(
            baseline::identity(
                &workspace,
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System
            )
            .is_err(),
            "ENOTDIR while looking for HEAD must not become a workspace identity"
        );
    }

    #[cfg(unix)]
    #[test]
    fn permission_denied_git_pointer_head_lookup_fails_identity_discovery() {
        use std::os::unix::fs::PermissionsExt as _;

        assert!(
            !rustix::process::geteuid().is_root(),
            "this test requires a non-root user: root bypasses file modes"
        );

        let repo = fakes::git::repo("fiber-protected-pointer-head-permission");
        let workspace = repo.path();
        let gitdir = workspace.join("gitdir");
        std::fs::rename(workspace.join(".git"), &gitdir).expect("move repository gitdir");
        let original_mode = std::fs::metadata(&gitdir)
            .expect("gitdir metadata")
            .permissions()
            .mode()
            & 0o7777;
        std::fs::write(gitdir.join("HEAD"), b"not-a-ref\n").expect("create HEAD");
        std::fs::write(
            workspace.join(".git"),
            format!("gitdir: {}\n", gitdir.display()),
        )
        .expect("write pointer to repository gitdir");

        std::fs::set_permissions(&gitdir, std::fs::Permissions::from_mode(0o600))
            .expect("remove gitdir search permission");
        let head_lookup = std::fs::symlink_metadata(gitdir.join("HEAD"));
        let identity = baseline::identity(
            workspace,
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        );
        std::fs::set_permissions(&gitdir, std::fs::Permissions::from_mode(original_mode))
            .expect("restore original gitdir mode");

        assert_eq!(
            head_lookup
                .expect_err("HEAD lookup through the unreadable gitdir")
                .kind(),
            std::io::ErrorKind::PermissionDenied,
            "the fixture makes HEAD lookup fail with EACCES"
        );
        assert!(
            identity.is_err(),
            "PermissionDenied while looking for HEAD must fail identity discovery"
        );
    }

    #[test]
    fn workspace_identity_is_used_when_git_cannot_find_a_repository() {
        fn assert_workspace_identity_and_empty_metadata(workspace: &Path, label: &str) {
            let identity = baseline::identity(
                workspace,
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System,
            )
            .unwrap_or_else(|error| panic!("{label}: identity lookup failed: {error}"));
            assert_eq!(
                identity.path,
                std::fs::canonicalize(workspace).expect("resolve workspace"),
                "{label}: workspace identity"
            );
            let metadata = baseline::registered_git_metadata(workspace)
                .unwrap_or_else(|error| panic!("{label}: metadata lookup failed: {error}"));
            assert!(metadata.is_empty(), "{label}: no registered Git metadata");
        }

        let plain = fakes::TempDir::new("fiber-protected-no-repository");
        let plain_workspace = plain.path().join("workspace");
        std::fs::create_dir(&plain_workspace).expect("create workspace");
        assert_workspace_identity_and_empty_metadata(&plain_workspace, "no Git entry");

        let invalid = fakes::TempDir::new("fiber-protected-invalid-gitfile");
        let invalid_workspace = invalid.path().join("workspace");
        std::fs::create_dir(&invalid_workspace).expect("create workspace");
        std::fs::write(invalid_workspace.join(".git"), "gitdir: /missing/gitdir\n")
            .expect("write invalid Git pointer");
        assert_workspace_identity_and_empty_metadata(&invalid_workspace, "invalid gitfile");

        let malformed = fakes::TempDir::new("fiber-protected-malformed-gitfile");
        let malformed_workspace = malformed.path().join("workspace");
        std::fs::create_dir(&malformed_workspace).expect("create workspace");
        std::fs::write(malformed_workspace.join(".git"), "not a Git pointer\n")
            .expect("write malformed pointer");
        assert_workspace_identity_and_empty_metadata(&malformed_workspace, "malformed gitfile");

        let non_directory = fakes::TempDir::new("fiber-protected-non-directory-gitdir");
        let non_directory_workspace = non_directory.path().join("workspace");
        std::fs::create_dir(&non_directory_workspace).expect("create workspace");
        std::fs::write(
            non_directory_workspace.join(".git"),
            "gitdir: not-a-git-directory\n",
        )
        .expect("write invalid Git pointer");
        std::fs::write(
            non_directory_workspace.join("not-a-git-directory"),
            b"not a directory",
        )
        .expect("write non-directory target");
        assert_workspace_identity_and_empty_metadata(
            &non_directory_workspace,
            "gitfile target is not a directory",
        );

        let non_repository = fakes::TempDir::new("fiber-protected-non-repository-gitdir");
        let plain_gitdir = non_repository.path().join("plain");
        std::fs::create_dir(&plain_gitdir).expect("create plain target");
        let pointed_workspace = non_repository.path().join("workspace");
        std::fs::create_dir(&pointed_workspace).expect("create workspace");
        std::fs::write(
            pointed_workspace.join(".git"),
            format!("gitdir: {}\n", plain_gitdir.display()),
        )
        .expect("write pointer to plain directory");
        assert_workspace_identity_and_empty_metadata(
            &pointed_workspace,
            "existing non-Git directory is not a repository",
        );

        let root_pointer = fakes::TempDir::new("fiber-protected-root-git-pointer");
        let root_pointer_workspace = root_pointer.path().join("workspace");
        std::fs::create_dir(&root_pointer_workspace).expect("create workspace");
        std::fs::write(root_pointer_workspace.join(".git"), "gitdir: /\n")
            .expect("write pointer to filesystem root");
        assert_workspace_identity_and_empty_metadata(
            &root_pointer_workspace,
            "filesystem root is not a repository",
        );

        let invalid_common = fakes::TempDir::new("fiber-protected-invalid-common-dir");
        let gitdir = invalid_common.path().join("real-gitdir");
        std::fs::create_dir(&gitdir).expect("create gitdir");
        std::fs::write(gitdir.join("commondir"), "/\n").expect("write invalid common dir");
        let invalid_common_workspace = invalid_common.path().join("workspace");
        std::fs::create_dir(&invalid_common_workspace).expect("create workspace");
        std::fs::write(
            invalid_common_workspace.join(".git"),
            format!("gitdir: {}\n", gitdir.display()),
        )
        .expect("write pointer to gitdir without HEAD");
        assert_workspace_identity_and_empty_metadata(
            &invalid_common_workspace,
            "gitdir without HEAD is not a repository",
        );

        use std::os::unix::fs::PermissionsExt as _;
        let unreadable = fakes::TempDir::new("fiber-protected-unreadable-gitdir");
        let unreadable_workspace = unreadable.path().join("workspace");
        let unreadable_gitdir = unreadable_workspace.join(".git");
        std::fs::create_dir_all(&unreadable_gitdir).expect("create gitdir");
        std::fs::set_permissions(&unreadable_gitdir, std::fs::Permissions::from_mode(0o000))
            .expect("make git metadata unreadable");
        let identity = baseline::identity(
            &unreadable_workspace,
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        );
        std::fs::set_permissions(&unreadable_gitdir, std::fs::Permissions::from_mode(0o700))
            .expect("restore gitdir permissions");
        assert!(
            identity.is_err(),
            "unreadable Git metadata does not become a workspace identity"
        );

        let unreadable_pointer = fakes::TempDir::new("fiber-protected-unreadable-gitfile");
        let unreadable_pointer_workspace = unreadable_pointer.path().join("workspace");
        std::fs::create_dir(&unreadable_pointer_workspace).expect("create workspace");
        let pointer = unreadable_pointer_workspace.join(".git");
        std::fs::write(&pointer, "gitdir: /missing/gitdir\n").expect("write pointer");
        std::fs::set_permissions(&pointer, std::fs::Permissions::from_mode(0o000))
            .expect("make pointer unreadable");
        let identity = baseline::identity(
            &unreadable_pointer_workspace,
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        );
        std::fs::set_permissions(&pointer, std::fs::Permissions::from_mode(0o600))
            .expect("restore pointer permissions");
        assert!(
            identity.is_err(),
            "an unreadable Git pointer does not become a workspace identity"
        );
    }

    #[test]
    fn unusable_repository_head_fails_identity_discovery() {
        let repo = fakes::git::repo("fiber-protected-unusable-head");
        std::fs::write(repo.path().join(".git/HEAD"), "garbage\n").expect("break repository HEAD");

        assert!(
            baseline::identity(
                repo.path(),
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System
            )
            .is_err(),
            "a Git entry rejected as not a repository must not become a workspace identity"
        );
        assert!(
            baseline::registered_git_metadata(repo.path()).is_err(),
            "metadata discovery must fail closed instead of returning no protected paths"
        );
    }

    #[test]
    fn repository_directory_without_head_fails_identity_discovery() {
        let repo = fakes::git::repo("fiber-protected-missing-head");
        std::fs::remove_file(repo.path().join(".git/HEAD")).expect("remove repository HEAD");

        assert!(
            baseline::identity(
                repo.path(),
                "git",
                crate::BASELINE_IDENTITY_BOUND,
                &support::clock::System
            )
            .is_err(),
            "a Git directory without HEAD must not become a workspace identity"
        );
        assert!(
            baseline::registered_git_metadata(repo.path()).is_err(),
            "metadata discovery must fail closed instead of returning no protected paths"
        );

        #[cfg(target_os = "macos")]
        {
            let fiber_home = super::fixture();
            let settings = super::workspace_settings(fiber_home.path());
            let error = super::prepare(&settings, repo.path(), None)
                .expect_err("profile construction must fail closed without repository HEAD");
            assert!(
                error.to_string().contains("Git metadata discovery failed"),
                "profile construction reports the failed Git discovery: {error}"
            );
        }
    }

    #[test]
    fn broken_git_discovery_keeps_git_diagnostic_text() {
        let repo = fakes::git::repo("fiber-protected-git-diagnostic");
        std::fs::write(repo.path().join(".git/config"), b"garbage{{{\n").expect("config broken");
        let error = match baseline::identity(
            repo.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        ) {
            Err(error) => error,
            Ok(_) => panic!("broken git cannot be identified"),
        };
        assert!(
            error.contains("fatal:"),
            "git diagnostic is preserved: {error}"
        );
    }

    #[test]
    fn a_directory_pointer_in_a_linked_worktree_is_snapshotted() {
        let repo = fakes::git::repo("fiber-protected-directory-pointer");
        let linked = repo.path().join("wt1");
        fakes::git::git(
            repo.path(),
            &[
                "worktree",
                "add",
                "--detach",
                linked.to_str().expect("UTF-8 path"),
            ],
        );
        let pointer = linked.join(".git");
        std::fs::remove_file(&pointer).expect("linked pointer removed");
        std::fs::create_dir(&pointer).expect("replacement directory pointer");
        std::fs::write(pointer.join("marker"), b"keep me").expect("pointer content");
        let entries = baseline::snapshot(repo.path()).expect("repository snapshot");
        let pointer = std::fs::canonicalize(&pointer).expect("pointer path resolves");
        assert!(
            entries
                .iter()
                .any(|entry| Path::new(&entry.path) == pointer),
            "a non-shared directory pointer is protected"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_denied_folder_stays_unreadable_with_a_denied_path_inside_it() {
    let fixture = HomeFixture::new(&["data", "data/sub/key"]);
    let data = fixture.dir.path().join("data");
    std::fs::create_dir_all(data.join("sub")).expect("create sub");
    std::fs::write(data.join("secret"), "shh").expect("write secret");
    std::fs::write(data.join("sub/key"), "k").expect("write key");
    std::fs::write(fixture.home.join("sibling"), "ok").expect("write sibling");
    let sibling = fixture.confined("cat sibling");
    assert!(
        matches!(sibling.output, super::super::command::Kept::Whole(ref bytes) if bytes == b"ok"),
        "the sibling stays readable"
    );
    let secret = fixture.confined("cat ../data/secret");
    assert!(
        secret.status.is_some_and(|status| !status.success()),
        "a file in the denied folder stays unreadable"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn resolve_target_follows_links_before_parent_components() {
    use std::os::unix::fs::symlink;
    let dir = fixture();
    let root = dir.path();
    std::fs::create_dir_all(root.join("data/inner")).unwrap();
    symlink(root.join("data/inner"), root.join("jump")).unwrap();
    symlink("jump/../secret", root.join("link")).unwrap();
    let expected = root.join("data/secret");
    assert_eq!(
        super::resolve_target(&root.join("link")).unwrap(),
        Some(expected.clone())
    );
    assert_eq!(
        super::resolve_target(&root.join("jump/../secret")).unwrap(),
        Some(expected.clone())
    );
    assert_eq!(
        super::resolve_target(&root.join("missing/../jump/../secret")).unwrap(),
        Some(expected)
    );
    symlink("/../../", root.join("root-link")).unwrap();
    assert_eq!(
        super::resolve_target(&root.join("root-link")).unwrap(),
        Some(PathBuf::from("/"))
    );
}

#[cfg(target_os = "linux")]
fn check_denied_paths_keep_sibling_readable(case: usize) {
    use std::os::unix::fs::symlink;
    let denies: &[&str] = match case {
        0 => &["data"],
        1 => &["home/link"],
        2 => &["data/link"],
        3 => &["data", "data/sub/key"],
        4 => &["data/sub/key", "data"],
        _ => &["fiber-home"],
    };
    let fixture = HomeFixture::new(denies);
    let data = fixture
        .dir
        .path()
        .join(if case == 5 { "fiber-home" } else { "data" });
    std::fs::create_dir_all(data.join("sub")).unwrap();
    std::fs::create_dir_all(data.join("inner")).unwrap();
    std::fs::write(data.join("secret"), "shh").unwrap();
    std::fs::write(data.join("sub/key"), "k").unwrap();
    std::fs::write(fixture.home.join("sibling"), "ok").unwrap();
    if case == 1 {
        symlink(data.join("inner"), fixture.home.join("jump")).unwrap();
        symlink("jump/../secret", fixture.home.join("link")).unwrap();
        assert_eq!(std::fs::read(fixture.home.join("link")).unwrap(), b"shh");
    }
    if case == 2 {
        symlink(&data, data.join("link")).unwrap();
    }
    let sibling = fixture.confined("cat sibling");
    assert!(
        matches!(sibling.output, super::super::command::Kept::Whole(ref bytes) if bytes == b"ok"),
        "sibling, case {case}"
    );
    let secret = fixture.confined(if case == 5 {
        "cat ../fiber-home/secret"
    } else {
        "cat ../data/secret"
    });
    assert!(
        secret.status.is_some_and(|status| !status.success()),
        "secret, case {case}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn plain_denied_folder_is_unreadable() {
    check_denied_paths_keep_sibling_readable(0);
}

#[cfg(target_os = "linux")]
#[test]
fn denied_link_target_resolves_parent_after_link() {
    check_denied_paths_keep_sibling_readable(1);
}

#[cfg(target_os = "linux")]
#[test]
fn denied_link_to_parent_keeps_parent_unreadable() {
    check_denied_paths_keep_sibling_readable(2);
}

#[cfg(target_os = "linux")]
#[test]
fn nested_denies_are_unreadable_in_either_order() {
    check_denied_paths_keep_sibling_readable(3);
    check_denied_paths_keep_sibling_readable(4);
}

#[cfg(target_os = "linux")]
#[test]
fn denied_fiber_home_is_unreadable() {
    check_denied_paths_keep_sibling_readable(5);
}
