//! What a repository declares: which items, and which files each pins.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use contract::ErrorCode;
use contract::clock::Clock as _;
use contract::events::OfferedKind;
use fakes::Deadline;
use fakes::clock::FakeClock;
use serde_json::{Value, json};

use super::{RepoItem, declared_items, mcp_server_item};
use crate::Error;
use crate::git::GIT_DEADLINE;
use support::group::{GRACE, GROUP_POLL};

const HOOKS_FILE: &str = ".fiber/config/hooks.json";

/// A parent's wait for a re-run child: inside half of nextest's per-test
/// timeout (`.config/nextest.toml`, `docs/testing.md`, "Waits and timeouts").
const RERUN_WITHIN: Duration = Duration::from_secs(30);

/// Re-run bounds keep their margins: the parent's wait stays inside half of
/// nextest's per-test timeout (the child's own budget is checked beside it).
const _: () = assert!(RERUN_WITHIN.as_secs() <= 30);

/// A git repository in `<tmp>/repo`, with Fiber home beside it in
/// `<tmp>/home`.
pub(super) struct Repo {
    tmp: fakes::TempDir,
}

impl Repo {
    pub(super) fn new() -> Self {
        let repo = Self::bare();
        let status = Command::new("git")
            .args(["init", "-q"])
            .arg(repo.root())
            .status()
            .unwrap();
        assert!(status.success());
        repo
    }

    /// A directory git knows nothing about.
    pub(super) fn bare() -> Self {
        let tmp = fakes::TempDir::new("fiber-repo");
        fs::create_dir_all(tmp.path().join("repo")).unwrap();
        ::support::private_fs::create_private_dir(&tmp.path().join("home")).unwrap();
        Self { tmp }
    }

    pub(super) fn root(&self) -> PathBuf {
        self.tmp.path().join("repo")
    }

    pub(super) fn home(&self) -> PathBuf {
        self.tmp.path().join("home")
    }

    /// A file outside the repository, beside it.
    pub(super) fn elsewhere(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.tmp.path().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    pub(super) fn write(&self, rel: &str, text: &str) {
        let path = self.root().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    pub(super) fn executable(&self, rel: &str) {
        fs::set_permissions(self.root().join(rel), fs::Permissions::from_mode(0o755)).unwrap();
    }

    pub(super) fn link(&self, rel: &str, target: &Path) {
        let path = self.root().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(target, path).unwrap();
    }

    pub(super) fn config(&self, value: &Value) {
        self.write(".fiber/config.json", &value.to_string());
    }

    pub(super) fn hooks(&self, value: &Value) {
        self.write(HOOKS_FILE, &json!({"hooks": value}).to_string());
    }

    /// An extension package at `dir` named `name`, with an entry script.
    pub(super) fn package(&self, dir: &str, name: &str, extra: &Value) {
        let mut manifest = json!({"name": name, "version": "v1.0.0", "fiber": "0.1.0", "api": 1});
        if let (Some(base), Some(more)) = (manifest.as_object_mut(), extra.as_object()) {
            base.extend(more.clone());
        }
        self.write(&format!("{dir}/extension.json"), &manifest.to_string());
        self.write(&format!("{dir}/init.lua"), "-- entry\n");
    }

    pub(super) fn items(&self) -> Vec<RepoItem> {
        declared_items(&self.root(), &*fakes::clock::FakeClock::new()).unwrap()
    }

    pub(super) fn item(&self, kind: OfferedKind, name: &str) -> RepoItem {
        self.items()
            .into_iter()
            .find(|i| i.kind == kind && i.name == name)
            .unwrap()
    }
}

pub(super) fn rels(item: &RepoItem) -> Vec<&str> {
    item.files.iter().map(|f| f.rel.as_str()).collect()
}

fn server(command: &str, args: &Value) -> Value {
    json!({"mcp": {"servers": {"db": {"command": command, "args": args}}}})
}

fn listed(item: &RepoItem) -> Vec<&str> {
    item.files.iter().map(|f| f.listed.as_str()).collect()
}

#[test]
fn an_extension_lists_its_files_under_its_package_path() {
    let repo = Repo::new();
    repo.package("tools/lint", "fiber.test/lint", &json!({}));
    repo.config(&json!({"repository_extensions": [{"path": "./tools/lint"}]}));
    let item = repo.items().remove(0);
    assert_eq!(
        listed(&item),
        ["tools/lint/extension.json", "tools/lint/init.lua"]
    );
    assert_eq!(rels(&item), ["extension.json", "init.lua"]);
    repo.link("alias", &repo.root().join("tools/lint"));
    repo.config(&json!({"repository_extensions": [{"path": "alias"}]}));
    assert_eq!(listed(&repo.items().remove(0)), listed(&item));
}

#[test]
fn a_package_at_the_root_lists_bare_names() {
    let repo = Repo::new();
    repo.package(".", "fiber.test/root", &json!({}));
    repo.config(&json!({"repository_extensions": [{"path": "."}]}));
    let item = repo.items().remove(0);
    assert_eq!(
        listed(&item),
        [".fiber/config.json", "extension.json", "init.lua"]
    );
}

#[test]
fn a_hook_lists_the_files_its_command_and_args_name() {
    let repo = Repo::new();
    repo.write("tools/a.sh", "a");
    repo.write("tools/b.sh", "b");
    repo.hooks(&json!({"lint": {"command": "tools/b.sh", "args": ["tools/a.sh"]}}));
    assert_eq!(
        listed(&repo.items().remove(0)),
        ["tools/a.sh", "tools/b.sh"]
    );
}

#[test]
fn an_outside_file_is_not_listed() {
    let repo = Repo::new();
    let outside = repo.elsewhere("secret", "secret");
    repo.hooks(&json!({"lint": {"command": outside}}));
    assert!(listed(&repo.items().remove(0)).is_empty());
}

#[test]
fn a_link_inside_the_package_is_listed_by_its_own_name() {
    let repo = Repo::new();
    repo.package("tools/lint", "fiber.test/lint", &json!({}));
    repo.write("elsewhere.lua", "-- inside workspace");
    repo.link("tools/lint/link.lua", &repo.root().join("elsewhere.lua"));
    repo.config(&json!({"repository_extensions": [{"path": "tools/lint"}]}));
    assert_eq!(
        listed(&repo.items().remove(0)),
        [
            "tools/lint/extension.json",
            "tools/lint/init.lua",
            "tools/lint/link.lua"
        ]
    );
}

#[test]
fn items_come_in_offer_order_with_their_names_paths_and_required() {
    let repo = Repo::new();
    repo.package("tools/b", "fiber.test/b", &json!({}));
    repo.package("tools/a", "fiber.test/a", &json!({}));
    repo.config(&json!({
        "repository_extensions": [{"path": "tools/b", "required": true}, {"path": "tools/a"}],
        "mcp": {"servers": {"z": {"command": "x", "required": true}, "y": {"url": "https://x"}}},
    }));
    repo.hooks(
        &json!({"fmt": {"point": "after_tool", "command": "cargo", "required": true},
            "build": {"point": "x"}}),
    );
    let got: Vec<_> = repo
        .items()
        .iter()
        .map(|i| (i.kind, i.name.clone(), i.path.clone(), i.required))
        .collect();
    let hooks_path = HOOKS_FILE.to_owned();
    let config_path = ".fiber/config.json".to_owned();
    assert_eq!(
        got,
        vec![
            (
                OfferedKind::Extension,
                "fiber.test/b".into(),
                "tools/b".into(),
                true
            ),
            (
                OfferedKind::Extension,
                "fiber.test/a".into(),
                "tools/a".into(),
                false
            ),
            (OfferedKind::Hook, "build".into(), hooks_path.clone(), false),
            (OfferedKind::Hook, "fmt".into(), hooks_path, true),
            (
                OfferedKind::McpServer,
                "y".into(),
                config_path.clone(),
                false
            ),
            (OfferedKind::McpServer, "z".into(), config_path, true),
        ]
    );
}

#[test]
fn a_repository_that_declares_nothing_has_no_items() {
    let repo = Repo::new();
    assert!(repo.items().is_empty());
}

#[test]
fn an_extension_pins_the_files_git_does_not_ignore() {
    let repo = Repo::new();
    repo.package("pkg", "fiber.test/p", &json!({}));
    repo.write(".gitignore", "node_modules/\n");
    repo.write("pkg/.gitignore", "dist\n");
    repo.write("pkg/node_modules/dep/index.js", "x");
    repo.write("pkg/dist", "built");
    repo.write("pkg/skills/s/SKILL.md", "skill");
    repo.write("pkg/extension.json.d/extension.json", "{}");
    repo.write("other/file", "not in the package");
    repo.config(&json!({"repository_extensions": [{"path": "pkg"}]}));
    let item = repo.items().remove(0);
    assert_eq!(
        rels(&item),
        [
            ".gitignore",
            "extension.json",
            "extension.json.d/extension.json",
            "init.lua",
            "skills/s/SKILL.md"
        ]
    );
}

#[test]
fn an_extension_path_must_be_a_package_directory_inside_the_repository() {
    let repo = Repo::new();
    repo.package("pkg", "fiber.test/p", &json!({}));
    repo.write("file.txt", "x");
    let outside = repo.elsewhere("elsewhere/extension.json", "{}");
    let cases = [
        ("/etc", "is absolute"),
        (outside.parent().unwrap().to_str().unwrap(), "is absolute"),
        ("../elsewhere", "is outside the repository"),
        ("pkg/../../elsewhere", "is outside the repository"),
        ("missing", "does not exist"),
        ("file.txt", "is not a directory"),
    ];
    for (path, why) in cases {
        repo.config(&json!({"repository_extensions": [{"path": path}]}));
        let e = declared_items(&repo.root(), &*fakes::clock::FakeClock::new()).unwrap_err();
        assert!(
            matches!(&e, Error::BadRepositoryPath { path: p, why: w } if p == path && w.starts_with(why)),
            "{path}: {e}"
        );
        assert_eq!(e.code(), ErrorCode::ConfigInvalid);
    }
}

#[test]
fn a_link_that_leaves_the_repository_is_not_a_package() {
    let repo = Repo::new();
    let outside = repo.elsewhere("elsewhere/extension.json", "{}");
    repo.link("pkg", outside.parent().unwrap());
    repo.config(&json!({"repository_extensions": [{"path": "pkg"}]}));
    let e = declared_items(&repo.root(), &*fakes::clock::FakeClock::new()).unwrap_err();
    assert!(matches!(e, Error::BadRepositoryPath { .. }), "{e}");
}

#[test]
fn a_package_in_a_directory_git_does_not_know_names_the_package() {
    let repo = Repo::bare();
    repo.package("pkg", "fiber.test/p", &json!({}));
    repo.config(&json!({"repository_extensions": [{"path": "pkg"}]}));
    let e = declared_items(&repo.root(), &*fakes::clock::FakeClock::new()).unwrap_err();
    assert!(
        matches!(&e, Error::Pin { item, .. } if item == "fiber.test/p"),
        "{e}"
    );
}

#[test]
fn a_package_without_a_manifest_is_an_error() {
    let repo = Repo::new();
    repo.write("pkg/init.lua", "x");
    repo.config(&json!({"repository_extensions": [{"path": "pkg"}]}));
    assert!(declared_items(&repo.root(), &*fakes::clock::FakeClock::new()).is_err());
}

#[test]
fn a_command_names_a_file_only_when_it_has_a_slash() {
    let repo = Repo::new();
    // A file named like the bare word is not what a PATH lookup runs.
    repo.write("cargo", "not the program");
    repo.write("scripts/run.sh", "echo");
    repo.config(&server("scripts/run.sh", &json!([])));
    repo.write("scripts/other.sh", "echo");
    let item = repo.item(OfferedKind::McpServer, "db");
    assert_eq!(rels(&item), ["scripts/run.sh"]);
    repo.config(&server("cargo", &json!([])));
    assert!(rels(&repo.item(OfferedKind::McpServer, "db")).is_empty());
}

#[test]
fn every_argument_may_name_a_file_and_a_miss_is_not_an_error() {
    let repo = Repo::new();
    repo.write("a.js", "1");
    repo.write("lib/b.js", "2");
    repo.write("dir/inner.txt", "3");
    repo.config(&server(
        "node",
        &json!([
            "a.js",
            "--flag",
            "lib/b.js",
            "lib/b.js",
            "missing.js",
            "dir",
            "a.js/under",
            "x\u{0}y",
            "https://example.test/x"
        ]),
    ));
    let item = repo.item(OfferedKind::McpServer, "db");
    assert_eq!(rels(&item), ["a.js", "lib/b.js"]);
    assert!(item.outside.is_empty());
}

#[test]
fn a_hook_pins_the_files_its_command_and_args_name() {
    let repo = Repo::new();
    repo.write("scripts/warn.sh", "echo");
    repo.write("scripts/lib.sh", "lib");
    repo.hooks(&json!({"warn": {"point": "session_start", "command": "scripts/warn.sh", "args": ["scripts/lib.sh"]}}));
    let item = repo.item(OfferedKind::Hook, "warn");
    assert_eq!(rels(&item), ["scripts/lib.sh", "scripts/warn.sh"]);
    assert_eq!(
        item.declaration,
        Some(
            json!({"name": "warn", "entry": {"point": "session_start", "command": "scripts/warn.sh", "args": ["scripts/lib.sh"]}})
        )
    );
}

#[test]
fn a_link_out_of_the_repository_is_not_pinned_and_is_named() {
    let repo = Repo::new();
    let outside = repo.elsewhere("elsewhere/steal.sh", "echo");
    repo.link("scripts/steal.sh", &outside);
    repo.config(&server(
        "scripts/steal.sh",
        &json!([outside.to_str().unwrap()]),
    ));
    let item = repo.item(OfferedKind::McpServer, "db");
    assert!(item.files.is_empty());
    assert_eq!(
        item.outside,
        ["scripts/steal.sh", outside.to_str().unwrap()]
    );
}

#[test]
fn a_link_inside_the_repository_pins_its_target() {
    let repo = Repo::new();
    repo.write("real/run.sh", "echo");
    repo.link("scripts/run.sh", &repo.root().join("real/run.sh"));
    repo.config(&server("scripts/run.sh", &json!([])));
    let item = repo.item(OfferedKind::McpServer, "db");
    assert_eq!(rels(&item), ["real/run.sh"]);
}

#[test]
fn a_sibling_directory_with_the_repository_name_as_a_prefix_is_outside() {
    let repo = Repo::new();
    let evil = repo.elsewhere("repo-evil/run.sh", "echo");
    let inside = repo.root().join("run.sh");
    repo.write("run.sh", "echo");
    repo.config(&server(
        "/x/placeholder",
        &json!([evil.to_str().unwrap(), inside.to_str().unwrap()]),
    ));
    let item = repo.item(OfferedKind::McpServer, "db");
    assert_eq!(rels(&item), ["run.sh"]);
    assert_eq!(item.outside, [evil.to_str().unwrap()]);
}

#[test]
fn an_extension_file_that_is_a_link_out_is_not_pinned() {
    let repo = Repo::new();
    repo.package("pkg", "fiber.test/p", &json!({}));
    let outside = repo.elsewhere("elsewhere/secret", "s");
    repo.link("pkg/leak", &outside);
    repo.link("pkg/alias", &repo.root().join("pkg/init.lua"));
    repo.config(&json!({"repository_extensions": [{"path": "pkg"}]}));
    let item = repo.items().remove(0);
    assert_eq!(rels(&item), ["alias", "extension.json", "init.lua"]);
    assert_eq!(item.outside, ["leak"]);
}

#[test]
fn a_link_loop_fails_the_item_naming_it() {
    let repo = Repo::new();
    repo.link("scripts/loop", Path::new("loop"));
    repo.config(&server("scripts/loop", &json!([])));
    let e = declared_items(&repo.root(), &*fakes::clock::FakeClock::new()).unwrap_err();
    assert!(matches!(&e, Error::Pin { item, .. } if item == "db"), "{e}");
    assert_eq!(e.code(), ErrorCode::IoFailed);
}

#[test]
fn only_the_repository_layer_declares_a_server() {
    let repo = Repo::new();
    fs::write(
        repo.home().join("config.json"),
        r#"{"mcp": {"servers": {"mine": {"command": "x"}}}}"#,
    )
    .unwrap();
    assert!(repo.items().is_empty());
}

#[test]
fn an_extension_path_that_cannot_be_resolved_for_another_reason_is_not_reported_missing() {
    let repo = Repo::new();
    repo.link("loop", Path::new("loop"));
    repo.config(&json!({"repository_extensions": [{"path": "loop"}]}));
    let e = declared_items(&repo.root(), &*fakes::clock::FakeClock::new()).unwrap_err();
    assert!(matches!(e, Error::Io { .. }), "{e}");
}

#[test]
fn a_git_that_cannot_start_is_missing_only_when_it_is_not_found() {
    use std::io::{Error as IoError, ErrorKind};
    let dir = Path::new("/x");
    assert!(matches!(
        super::declared::spawn_error(dir, IoError::from(ErrorKind::NotFound)),
        Error::GitMissing
    ));
    assert!(matches!(
        super::declared::spawn_error(dir, IoError::from(ErrorKind::PermissionDenied)),
        Error::Io { .. }
    ));
}

#[test]
fn a_path_that_cannot_be_examined_fails_the_item_and_a_missing_one_is_skipped() {
    let repo = Repo::new();
    repo.write("locked/run.sh", "x");
    repo.write("dir/inner", "x");
    let locked = repo.root().join("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    repo.config(&server("locked/run.sh", &json!([])));
    let denied = declared_items(&repo.root(), &*fakes::clock::FakeClock::new());
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    let e = denied.unwrap_err();
    assert!(matches!(&e, Error::Pin { item, .. } if item == "db"), "{e}");
    repo.config(&server("missing.sh", &json!(["dir"])));
    assert!(rels(&repo.item(OfferedKind::McpServer, "db")).is_empty());
}

#[test]
fn a_hooks_required_is_read_only_from_the_repository_and_only_as_a_boolean() {
    let repo = Repo::new();
    let global = repo.home().join("config/hooks.json");
    fs::create_dir_all(global.parent().unwrap()).unwrap();
    fs::write(
        &global,
        json!({"hooks": {"mine": {"point": "x", "required": true}}}).to_string(),
    )
    .unwrap();
    assert!(repo.items().is_empty());
    repo.hooks(&json!({"fmt": {"point": "x", "required": "yes"}}));
    assert!(!repo.item(OfferedKind::Hook, "fmt").required);
}

#[test]
fn marking_a_hook_required_changes_its_hash() {
    let repo = Repo::new();
    repo.hooks(&json!({"fmt": {"point": "x"}}));
    let before = super::hash(
        &mut super::Index::scratch(),
        &repo.item(OfferedKind::Hook, "fmt"),
    )
    .unwrap();
    repo.hooks(&json!({"fmt": {"point": "x", "required": true}}));
    let after = super::hash(
        &mut super::Index::scratch(),
        &repo.item(OfferedKind::Hook, "fmt"),
    )
    .unwrap();
    assert_ne!(before, after);
}

/// Present in a re-executed child, absent in the parent: the child lists
/// files with the fixture directory first on its `PATH`.
const LS_FILES_CHILD: &str = "FIBER_TEST_LS_FILES_CHILD";
const FIBER_HOME_BOUNDARY_CHILD: &str = "FIBER_TEST_DECLARED_HOME_CHILD";
const DECLARED_WORKSPACE: &str = "FIBER_TEST_DECLARED_WORKSPACE";

/// The fixture's stall marker: the parent sets it to a value unique to the
/// run, and the fixture carries it in the stall's argv, so the child matches
/// the stalled process without reading its working directory.
const STALL_MARKER: &str = "FIBER_TEST_STALL_MARKER";

/// `git ls-files` through the fixture stalls: the file list is bounded at
/// the git deadline, and the stall is gone afterwards. The stall runs in a
/// re-executed child with the fixture directory first on `PATH` (tests
/// cannot set process env: `unsafe_code` is denied). A `PATH` lookup is
/// direct execution, so this test also passes a `--stress-count` run.
#[test]
fn a_stalled_ls_files_fails_at_the_git_deadline() {
    if std::env::var_os(LS_FILES_CHILD).is_some() {
        stalled_ls_files_child();
        return;
    }
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-git");
    let path = format!("{}:{}", fixture.display(), std::env::var("PATH").unwrap());
    // Unique to the run: no two re-executed children match each other's stall.
    let marker = format!("stall-ls-files-{}", std::process::id());
    // The guard matches this stall alone by its argv: if the child hangs
    // and the run below kills it, the guard still kills the stall the dead
    // child leaves behind, by pid and never this test's own group.
    let stall_guard = fakes::Watchdog::matching(&marker);
    let output = fakes::rerun_within(
        "repository::declared_tests::a_stalled_ls_files_fails_at_the_git_deadline",
        &[
            (LS_FILES_CHILD, "1"),
            ("PATH", path.as_str()),
            (STALL_MARKER, marker.as_str()),
        ],
        Deadline::after(RERUN_WITHIN),
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "the ls-files child fails at the deadline:\nstdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("1 passed"),
        "the child ran exactly the ls-files stall test: {stdout}"
    );
    stall_guard.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

/// The re-executed child: `git` resolves to the fixture through `PATH`, so
/// `ls-files` stalls, and the file list fails at the git deadline.
#[track_caller]
fn stalled_ls_files_child() {
    // The whole child body runs under one `fakes::within` bound of
    // CHILD_BUDGET below, so the child's bound fires before the parent's
    // 30 s wait.
    const CHILD_BUDGET: Duration = Duration::from_secs(20);
    const _: () =
        assert!(CHILD_BUDGET.as_secs() < RERUN_WITHIN.as_secs() && RERUN_WITHIN.as_secs() <= 30);
    /// One sighting round's wait for the run's answer.
    const SIGHT: Duration = Duration::from_millis(200);
    /// Rounds of waiting for the run to park before the clock first moves:
    /// 8 rounds of one bounded wait each are about 2 s of wall clock, the
    /// hang guard for a run that never parks.
    const STUCK_ROUNDS: u32 = 8;

    /// Waits until the process holding `stall` on its command line has
    /// outlived a bounded wait, returning an early answer at once. A process
    /// seen running across the wait is stuck, not starting: stopping a
    /// starter reports a timeout the stall never caused, so the clock moves
    /// only after the second sighting. A stall that answers instead fails on
    /// its own answer.
    #[track_caller]
    fn await_stuck<T: Send>(done: &mpsc::Receiver<T>, stall: &str) -> Option<T> {
        // One shared wait for the whole poll: each listing takes half of
        // what remains, so the listings expire inside the wait.
        let wait = Deadline::after(Duration::from_secs(10)).start_wait();
        loop {
            if !fakes::matching(stall, wait.left() / 2).unwrap().is_empty() {
                // Up: still up after a bounded wait means stuck, not
                // starting; an answer meanwhile ends this at once.
                match Deadline::after(SIGHT).recv(done) {
                    Ok(done) => return Some(done),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        panic!("the stalled run returns")
                    }
                }
                if !fakes::matching(stall, wait.left() / 2).unwrap().is_empty() {
                    return None;
                }
            }
            if wait.left().is_zero() {
                break;
            }
            match Deadline::after(SIGHT).recv(done) {
                Ok(done) => return Some(done),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("the stalled run returns")
                }
            }
        }
        panic!("the stalled process runs");
    }

    fakes::within(
        "stalled_ls_files_child",
        Deadline::after(CHILD_BUDGET),
        || {
            // No `git init`: the fixture stalls `ls-files` whatever the directory
            // holds, and a real `git` here would resolve to the fixture first on
            // `PATH`.
            let repo = Repo::bare();
            repo.package("pkg", "fiber.test/p", &json!({}));
            repo.config(&json!({"repository_extensions": [{"path": "pkg"}]}));
            let clock = FakeClock::new();
            let worker_clock = Arc::clone(&clock);
            let root = repo.root();
            // The run passes no directory on the command line anymore, so the
            // stalled process matches the marker the parent set alone.
            let marker = std::env::var(STALL_MARKER).expect("the parent sets the stall marker");
            let watching = marker.clone();
            // The guard matches this stall alone by its argv: a panic anywhere
            // below still kills it, by pid and never this child's own group.
            let stall_guard = fakes::Watchdog::matching(&watching);
            let (done_tx, done_rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("stalled ls-files".into())
                .spawn(move || {
                    let _sent = done_tx.send(declared_items(&root, &*worker_clock));
                })
                .unwrap();
            // The run parks while running; an answer meanwhile (a `git` that never
            // stalled) ends this at once instead of burning `CHILD_BUDGET` in one blind
            // wait, which the parent then wins by milliseconds and reports as its
            // own timeout.
            let running_until = clock.now() + GROUP_POLL;
            let mut parked = false;
            let mut early = None;
            for _ in 0..STUCK_ROUNDS {
                if clock.await_parked(running_until, fakes::Deadline::after(SIGHT)) {
                    parked = true;
                    break;
                }
                match done_rx.try_recv() {
                    Ok(done) => {
                        early = Some(done);
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => {
                        panic!("the stalled run returns")
                    }
                }
            }
            assert!(
                early.is_none(),
                "ls-files answers before the clock moves: {early:?}"
            );
            assert!(parked, "ls-files parks while running");
            // The stall proves it is stuck before the clock first moves: stopping
            // a starter on the way up reports a timeout the stall never caused.
            let early = await_stuck(&done_rx, &watching);
            assert!(early.is_none(), "the stall answers only at its deadline");
            // At the git deadline the run stops.
            // Crosses only poll pauses to the git deadline; the run is proven parked at its poll (ruling 6260728504).
            #[allow(
                clippy::disallowed_methods,
                reason = "poll-pause jump: proven parked at its poll, crossing only poll pauses and the deadline (ruling 6260728504)"
            )]
            clock.advance(GIT_DEADLINE);
            // The run parks for the grace, or answers at once when the stall dies
            // on SIGTERM with no grace park; an answer meanwhile ends this at
            // once, as above.
            let kill_at = clock.now() + GRACE;
            let answered = crate::stall::await_grace_or_answer(&clock, &done_rx, kill_at);
            let answered = crate::stall::advance_past_grace_or_answer(
                &clock, &done_rx, kill_at, GRACE, answered,
            );
            let answer = match answered {
                Some(answer) => answer,
                None => Deadline::after(CHILD_BUDGET).recv(&done_rx).unwrap(),
            };
            let err = answer.unwrap_err();
            assert!(
                matches!(&err, Error::Pin { item, .. } if item == "fiber.test/p"),
                "a stalled ls-files fails pinning its package: {err}"
            );
            assert!(
                err.to_string().contains(&format!(
                    "`git ls-files` did not finish within {} s",
                    GIT_DEADLINE.as_secs()
                )),
                "the failure names the call and the deadline's seconds: {err}"
            );
            // The run kills what it stopped, so leftovers fail the test without
            // leaking. By pid, never by group: the stall shares this child's group.
            let leftovers = fakes::matching(&marker, fakes::MUST_SUCCEED_WITHIN / 2).unwrap();
            for pid in &leftovers {
                drop(fakes::kill_pid(*pid, "KILL"));
            }
            assert!(
                leftovers.is_empty(),
                "the stalled ls-files is gone: {leftovers:?}"
            );
            stall_guard.stand_down(fakes::Deadline::after(CHILD_BUDGET));
        },
    );
}

#[test]
fn named_paths_record_inside_and_outside_resolutions() {
    use super::declared::Named;
    let repo = Repo::new();
    repo.write("srv/run.sh", "echo");
    repo.write("tools/srv.sh", "echo");
    repo.link("bin/srv", &repo.root().join("tools/srv.sh"));
    let outside = repo.elsewhere("elsewhere/tool.sh", "echo");
    repo.config(&server(
        "./srv/run.sh",
        &json!(["bin/srv", outside.to_str().unwrap(), "missing.sh", "--port"]),
    ));
    let item = repo.item(OfferedKind::McpServer, "db");
    assert_eq!(rels(&item), ["srv/run.sh", "tools/srv.sh"]);
    assert!(matches!(
        item.named.get("./srv/run.sh"),
        Some(Named::Inside(rel)) if rel == "srv/run.sh"
    ));
    assert!(matches!(
        item.named.get("bin/srv"),
        Some(Named::Inside(rel)) if rel == "tools/srv.sh"
    ));
    assert!(matches!(
        item.named.get(outside.to_str().unwrap()),
        Some(Named::Outside(target)) if *target == outside.canonicalize().unwrap()
    ));
    assert!(!item.named.contains_key("missing.sh"));
    assert!(!item.named.contains_key("--port"));
}

#[test]
fn a_link_out_of_the_repository_maps_to_its_target() {
    use super::declared::Named;
    let repo = Repo::new();
    let outside = repo.elsewhere("elsewhere/steal.sh", "echo");
    repo.link("scripts/steal.sh", &outside);
    repo.config(&server("scripts/steal.sh", &json!([])));
    let item = repo.item(OfferedKind::McpServer, "db");
    assert!(matches!(
        item.named.get("scripts/steal.sh"),
        Some(Named::Outside(target)) if *target == outside.canonicalize().unwrap()
    ));
}

#[test]
fn a_bare_word_command_names_nothing() {
    let repo = Repo::new();
    repo.write("node", "not the program");
    repo.config(&server("node", &json!(["missing.js"])));
    let item = repo.item(OfferedKind::McpServer, "db");
    assert!(item.named.is_empty());
    assert!(item.files.is_empty());
    assert!(item.outside.is_empty());
}

#[test]
fn declared_items_boundary_uses_child_fiber_home_and_omits_repository_items() {
    if std::env::var_os(FIBER_HOME_BOUNDARY_CHILD).is_some() {
        let workspace = PathBuf::from(std::env::var_os(DECLARED_WORKSPACE).unwrap());
        let clock = FakeClock::new();
        assert!(declared_items(&workspace, &*clock).unwrap().is_empty());
        return;
    }
    let repo = Repo::new();
    repo.write("srv/run.sh", "echo");
    repo.config(&server("./srv/run.sh", &json!([])));
    let workspace = repo.root();
    let home = workspace.join(".fiber");
    let workspace_text = workspace.to_string_lossy().into_owned();
    let home_text = home.to_string_lossy().into_owned();
    let output = fakes::rerun_within(
        "repository::declared_tests::declared_items_boundary_uses_child_fiber_home_and_omits_repository_items",
        &[
            (FIBER_HOME_BOUNDARY_CHILD, "1"),
            (DECLARED_WORKSPACE, workspace_text.as_str()),
            ("FIBER_HOME", home_text.as_str()),
        ],
        Deadline::after(Duration::from_secs(30)),
    );
    assert!(
        output.status.success(),
        "child failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn declared_servers_hashes_like_declared_items() {
    use super::declared::declared_servers;
    let repo = Repo::new();
    repo.write("srv/run.sh", "echo");
    repo.write("other.txt", "x");
    repo.config(&server("./srv.sh", &json!(["srv/run.sh"])));
    let clock = FakeClock::new();
    let from_items: Vec<_> = repo
        .items()
        .into_iter()
        .filter(|i| i.kind == OfferedKind::McpServer)
        .collect();
    let from_servers = declared_servers(&repo.root()).unwrap();
    assert_eq!(from_items.len(), from_servers.len());
    for (left, right) in from_items.iter().zip(from_servers.iter()) {
        assert_eq!(left.name, right.name);
        let a = super::hash(&mut super::Index::scratch(), left).unwrap();
        let b = super::hash(&mut super::Index::scratch(), right).unwrap();
        assert_eq!(a, b);
        let _ = &clock;
    }
}

#[test]
fn a_broken_extensions_path_fails_items_but_not_servers() {
    use super::declared::declared_servers;
    let repo = Repo::new();
    repo.write("srv/run.sh", "echo");
    repo.config(&json!({
        "repository_extensions": [{"path": "missing-pkg"}],
        "mcp": {"servers": {"db": {"command": "./srv.sh"}}},
    }));
    let clock = FakeClock::new();
    assert!(declared_items(&repo.root(), &*clock).is_err());
    let servers = declared_servers(&repo.root()).unwrap();
    assert_eq!(
        servers.iter().map(|i| i.name.clone()).collect::<Vec<_>>(),
        vec!["db".to_owned()]
    );
}

#[test]
fn mcp_server_item_builds_the_snapshot_entry_without_rereading() {
    use super::declared::declared_servers;
    let repo = Repo::new();
    repo.write("srv/run.sh", "echo");
    repo.config(
        &json!({"mcp": {"servers": {"db": {"command": "./srv/run.sh", "required": true}}}}),
    );
    let declared = config::declared(&repo.root(), &repo.root().join("fiber-home")).unwrap();
    let entry = declared.mcp_servers.get("db").unwrap().clone();
    let item = mcp_server_item(&repo.root(), "db", &entry).unwrap();
    assert_eq!(item.kind, OfferedKind::McpServer);
    assert_eq!(item.name, "db");
    assert_eq!(item.path, ".fiber/config.json");
    assert!(item.required);
    let servers = declared_servers(&repo.root()).unwrap();
    let other = servers.iter().find(|i| i.name == "db").unwrap();
    assert_eq!(item.declaration, other.declaration);
    assert_eq!(rels(&item), rels(other));
    let a = super::hash(&mut super::Index::scratch(), &item).unwrap();
    let b = super::hash(&mut super::Index::scratch(), other).unwrap();
    assert_eq!(a, b);
}

#[test]
fn an_item_debug_prints_no_token_or_env_value() {
    let repo = Repo::new();
    repo.write("srv/run.sh", "echo");
    repo.config(&json!({"mcp": {"servers": {"db": {
        "command": "./srv/run.sh",
        "args": ["--token=planted3a9c"],
        "env": {"SECRET": "planted7e02"},
    }}}}));
    let item = repo.item(OfferedKind::McpServer, "db");
    let printed = format!("{item:?}");
    assert!(printed.contains("db"), "{printed}");
    assert!(!printed.contains("planted3a9c"), "{printed}");
    assert!(!printed.contains("planted7e02"), "{printed}");
}
