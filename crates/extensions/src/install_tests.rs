//! The swap that puts a fresh copy in place, with renames that fail on
//! purpose.

use std::cell::Cell;
use std::fs;
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use super::{Paths, commit_all, swap};

struct Dirs {
    root: PathBuf,
    _held: fakes::TempDir,
}

impl Dirs {
    fn new(name: &str) -> Self {
        let held = fakes::TempDir::new(&format!("fiber-swap-{name}"));
        let root = held.path().to_path_buf();
        fs::create_dir_all(root.join("fresh")).unwrap();
        fs::write(root.join("fresh/v"), "new").unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::write(root.join("target/v"), "old").unwrap();
        Self { root, _held: held }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn swap(&self, fail_on: usize) -> Result<(), crate::Error> {
        let calls = Cell::new(0);
        swap(
            &self.path("fresh"),
            &self.path("target"),
            &self.path("old"),
            |from: &Path, to: &Path| {
                calls.set(calls.get() + 1);
                if calls.get() == fail_on {
                    Err(io::Error::other("injected"))
                } else {
                    fs::rename(from, to)
                }
            },
        )
    }
}

#[test]
fn malformed_session_ranges_are_refused_before_copying() {
    use super::{Provenance, Record, stage};
    use serde_json::json;
    for range in [
        json!(null),
        json!({}),
        json!({"min":"not-a-tag"}),
        json!({"min":"v2.0.0","before":"v2.0.0"}),
        json!({"min":"v2.0.0","before":"v1.0.0"}),
        json!({"min":"v1.0.0","before":"not-a-tag"}),
        json!({"min":"v1.0.0-rc.1"}),
        json!({"min":"v1.0.0","before":"v2.0.0-rc.1"}),
    ] {
        let dirs = Dirs::new("tui-range");
        let source = dirs.path("src");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("extension.json"),json!({"name":"acme","version":"v1.0.0","fiber":"0.1.0","api":1,"tui":{"session_versions":range}}).to_string()).unwrap();
        let record = Record {
            name: "acme".into(),
            provenance: Provenance::Path(source.clone()),
            version: "v1.0.0".into(),
            requested: true,
            floor: None,
        };
        let home = dirs.path("home");
        let error = match stage(&home, &source, "0.1.0", &record) {
            Err(error) => error,
            Ok(_) => panic!("invalid range staged: {range}"),
        };
        assert!(
            matches!(&error, crate::Error::Config(config::ConfigError::WrongType{key,..}) if key=="tui.session_versions"),
            "{error}"
        );
        assert!(error.to_string().contains("acme"), "{error}");
        assert!(
            !home.join("extensions").exists(),
            "copy started for {range}"
        );
    }
}

#[test]
fn a_swap_puts_the_fresh_copy_in_place() {
    let dirs = Dirs::new("ok");
    dirs.swap(0).unwrap();
    assert_eq!(fs::read_to_string(dirs.path("target/v")).unwrap(), "new");
    assert!(!dirs.path("fresh").exists());
}

#[test]
fn a_failed_move_aside_leaves_the_installed_copy() {
    let dirs = Dirs::new("aside");
    dirs.swap(1).unwrap_err();
    assert_eq!(fs::read_to_string(dirs.path("target/v")).unwrap(), "old");
}

#[test]
fn a_failed_promotion_restores_the_installed_copy() {
    let dirs = Dirs::new("promote");
    let err = dirs.swap(2).unwrap_err();
    assert_eq!(err.code(), contract::ErrorCode::IoFailed);
    assert_eq!(fs::read_to_string(dirs.path("target/v")).unwrap(), "old");
    assert!(!dirs.path("old").exists());
    assert_eq!(fs::read_to_string(dirs.path("fresh/v")).unwrap(), "new");
}

#[test]
fn a_first_install_has_nothing_to_move_aside() {
    let dirs = Dirs::new("first");
    fs::remove_dir_all(dirs.path("target")).unwrap();
    dirs.swap(2).unwrap();
    assert_eq!(fs::read_to_string(dirs.path("target/v")).unwrap(), "new");
}

/// Two staged copies, `a` and `b`, each replacing an installed one.
fn pair(name: &str) -> (Dirs, [Paths; 2]) {
    let dirs = Dirs::new(name);
    let make = |n: &str| {
        fs::create_dir_all(dirs.path(&format!("{n}-fresh"))).unwrap();
        fs::write(dirs.path(&format!("{n}-fresh/v")), "new").unwrap();
        fs::create_dir_all(dirs.path(&format!("{n}-target"))).unwrap();
        fs::write(dirs.path(&format!("{n}-target/v")), "old").unwrap();
        Paths {
            fresh: dirs.path(&format!("{n}-fresh")),
            target: dirs.path(&format!("{n}-target")),
            old: dirs.path(&format!("{n}-old")),
        }
    };
    let paths = [make("a"), make("b")];
    (dirs, paths)
}

#[test]
fn a_failed_second_move_puts_the_first_copy_back() {
    // Moves: a aside, a in place, b aside, b in place.
    for fail_on in [3, 4] {
        let (dirs, paths) = pair(&format!("commit-{fail_on}"));
        let calls = Cell::new(0);
        let err = commit_all(
            &paths,
            |from, to| {
                calls.set(calls.get() + 1);
                if calls.get() == fail_on {
                    Err(io::Error::other("injected"))
                } else {
                    fs::rename(from, to)
                }
            },
            |_, _| Ok(()),
        )
        .unwrap_err();
        assert_eq!(err.code(), contract::ErrorCode::IoFailed);
        for n in ["a", "b"] {
            let v = fs::read_to_string(dirs.path(&format!("{n}-target/v"))).unwrap();
            assert_eq!(v, "old", "{n} after failing move {fail_on}");
            assert!(!dirs.path(&format!("{n}-fresh")).exists(), "{n}");
        }
        assert!(!dirs.root.join(".commit").exists());
    }
}

#[test]
fn every_staged_copy_goes_in_place_and_nothing_is_left_beside() {
    let (dirs, paths) = pair("commit-ok");
    commit_all(&paths, |from, to| fs::rename(from, to), |_, _| Ok(())).unwrap();
    for n in ["a", "b"] {
        let v = fs::read_to_string(dirs.path(&format!("{n}-target/v"))).unwrap();
        assert_eq!(v, "new");
        assert!(!dirs.path(&format!("{n}-old")).exists());
    }
    assert!(!dirs.root.join(".commit").exists());
}

#[test]
fn a_failed_committed_journal_write_puts_every_target_back() {
    let dirs = Dirs::new("committed-journal");
    let paths = [Paths {
        fresh: dirs.path("fresh"),
        target: dirs.path("target"),
        old: dirs.path("old"),
    }];
    let err = commit_all(
        &paths,
        |from, to| fs::rename(from, to),
        |_, _| {
            // The committed journal write creates `<dir>/.commit.new` as
            // a file; a directory in its place fails that write.
            fs::create_dir(dirs.root.join(".commit.new")).unwrap();
            Ok(())
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains(".commit.new"), "{err}");
    assert_eq!(fs::read_to_string(dirs.path("target/v")).unwrap(), "old");
    assert!(!dirs.path("old").exists());
    assert!(!dirs.path("fresh").exists());
    assert!(!dirs.root.join(".commit").exists());
}

#[test]
fn a_copy_that_cannot_be_put_back_is_an_error_naming_it() {
    // Moves: a aside, a in place, b aside (fails), then a's old copy back
    // (fails).
    let (dirs, paths) = pair("stuck");
    let calls = Cell::new(0);
    let err = commit_all(
        &paths,
        |from, to| {
            calls.set(calls.get() + 1);
            if matches!(calls.get(), 3 | 4) {
                Err(io::Error::other("injected"))
            } else {
                fs::rename(from, to)
            }
        },
        |_, _| Ok(()),
    )
    .unwrap_err();
    let crate::Error::Rollback { why, stuck } = &err else {
        panic!("{err}")
    };
    assert!(why.contains("injected"), "{why}");
    assert_eq!(stuck, &[dirs.path("a-target")]);
    assert_eq!(err.code(), contract::ErrorCode::IoFailed);
    assert!(err.to_string().contains("a-target"), "{err}");
    // `a` was removed and the restore rename failed, so the journal remains.
    assert!(dirs.root.join(".commit").is_file());
    assert!(!dirs.path("a-target").exists());
    let b = fs::read_to_string(dirs.path("b-target/v")).unwrap();
    assert_eq!(b, "old");
    super::recover(&dirs.root).unwrap();
    assert_eq!(fs::read_to_string(dirs.path("a-target/v")).unwrap(), "old");
    assert_eq!(fs::read_to_string(dirs.path("b-target/v")).unwrap(), "old");
    assert!(!dirs.path("a-old").exists());
    assert!(!dirs.root.join(".commit").exists());
}

#[test]
fn a_copy_whose_own_put_back_fails_is_put_back_by_the_rollback() {
    // Moves: a aside, a in place, b aside, b in place (fails), b back
    // (fails), then the rollback: a back, b back.
    let (dirs, paths) = pair("own-put-back");
    let calls = Cell::new(0);
    commit_all(
        &paths,
        |from, to| {
            calls.set(calls.get() + 1);
            if matches!(calls.get(), 4 | 5) {
                Err(io::Error::other("injected"))
            } else {
                fs::rename(from, to)
            }
        },
        |_, _| Ok(()),
    )
    .unwrap_err();
    for n in ["a", "b"] {
        let v = fs::read_to_string(dirs.path(&format!("{n}-target/v"))).unwrap();
        assert_eq!(v, "old", "{n}");
        assert!(!dirs.path(&format!("{n}-old")).exists(), "{n}");
    }
    assert!(!dirs.root.join(".commit").exists());
}

#[test]
fn staging_directories_differ_by_call() {
    use super::{Provenance, Record, stage};
    let dirs = Dirs::new("ids");
    let source = dirs.path("src");
    fs::create_dir_all(&source).unwrap();
    fs::write(
        source.join("extension.json"),
        r#"{"name":"acme","version":"v1","fiber":"0.1.0","api":1}"#,
    )
    .unwrap();
    let record = Record {
        name: "acme".into(),
        provenance: Provenance::Path(source.clone()),
        version: "v1".into(),
        requested: true,
        floor: None,
    };
    let home = dirs.path("home");
    let one = stage(&home, &source, "0.1.0", &record).unwrap().2;
    let two = stage(&home, &source, "0.1.0", &record).unwrap().2;
    assert_ne!(one.fresh, two.fresh);
    assert!(one.fresh.is_dir() && two.fresh.is_dir());
}

#[test]
fn unique_names_carry_the_prefix_pid_and_counter_and_never_repeat() {
    let pid = std::process::id();
    let a = super::unique_name("x");
    let b = super::unique_name("x");
    assert_ne!(a, b);
    for name in [&a, &b] {
        assert!(name.starts_with(&format!("x-{pid}-")), "{name}");
    }
}

#[test]
fn two_scratch_directories_are_never_shared() {
    let held = fakes::TempDir::new("fiber-scratch");
    let one = super::Scratch::create(held.path(), "fiber-release", 0o700).unwrap();
    let two = super::Scratch::create(held.path(), "fiber-release", 0o700).unwrap();
    assert_ne!(one.path, two.path);
    assert!(one.path.is_dir() && two.path.is_dir());
    let (first, second) = (one.path.clone(), two.path.clone());
    drop(one);
    assert!(!first.exists());
    assert!(second.is_dir());
}

#[test]
fn a_taken_scratch_name_is_skipped_not_reused() {
    let held = fakes::TempDir::new("fiber-scratch-taken");
    let pid = std::process::id();
    let next = super::NEXT.load(std::sync::atomic::Ordering::Relaxed);
    let taken = held.path().join(format!("fiber-release-{pid}-{next}"));
    fs::create_dir(&taken).unwrap();
    fs::write(taken.join("mine"), "x").unwrap();
    let got = super::Scratch::create(held.path(), "fiber-release", 0o700).unwrap();
    assert_ne!(got.path, taken);
    assert_eq!(fs::read_dir(&got.path).unwrap().count(), 0);
    assert!(taken.join("mine").exists());
}

#[test]
fn a_scratch_directory_that_cannot_be_made_is_that_error_not_a_retry() {
    let held = fakes::TempDir::new("fiber-scratch-missing");
    let missing = held.path().join("missing");
    let before = super::NEXT.load(std::sync::atomic::Ordering::Relaxed);
    let Err(err) = super::Scratch::create(&missing, "fiber-release", 0o700) else {
        panic!("a scratch directory was made under a missing directory");
    };
    let crate::Error::Io { path, source } = &err else {
        panic!("{err:?}");
    };
    assert_eq!(path.parent(), Some(missing.as_path()), "{err}");
    assert_eq!(source.kind(), io::ErrorKind::NotFound, "{err}");
    // Other tests may take names meanwhile, but never all the tries.
    let after = super::NEXT.load(std::sync::atomic::Ordering::Relaxed);
    assert!(after - before < super::SCRATCH_TRIES, "{before}..{after}");
}

#[test]
fn a_scratch_directory_is_created_with_its_mode() {
    let held = fakes::TempDir::new("fiber-scratch-mode");
    let got = super::Scratch::create(held.path(), "fiber-release", 0o700).unwrap();
    let mode = fs::metadata(got.path()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn fetch_scratch_in_home_is_private_and_inside_the_fetch_directory() {
    let held = fakes::TempDir::new("fiber-fetch-scratch-private");
    let home = held.path().join("home");
    let fetch = config::fetch_scratch_dir(&home);
    let got = super::Scratch::in_fetch_dir(&home, "fiber-fetch").unwrap();
    assert_eq!(got.path().parent(), Some(fetch.as_path()));
    let name = got.path().file_name().unwrap().to_string_lossy();
    assert!(
        name.starts_with(&format!("fiber-fetch-{}-", std::process::id())),
        "{name}"
    );
    // `docs/state.md`, "File permissions": Fiber creates directories with mode
    // `0700`; the scratch tree line under "Fiber home" gives the scratch 0700.
    for dir in [got.path(), fetch.as_path(), &home.join("cache"), &home] {
        assert_eq!(mode(dir), 0o700, "{}", dir.display());
    }
    let scratch = got.path().to_path_buf();
    drop(got);
    assert!(!scratch.exists(), "the scratch is removed on drop");
    assert!(fetch.is_dir(), "the fetch directory stays");
}

#[test]
fn fetch_scratch_in_home_names_the_directory_it_could_not_make() {
    let held = fakes::TempDir::new("fiber-fetch-scratch-blocked");
    let home = held.path().join("home");
    let fetch = config::fetch_scratch_dir(&home);
    fs::create_dir_all(fetch.parent().unwrap()).unwrap();
    fs::write(&fetch, "in the way").unwrap();
    let Err(err) = super::Scratch::in_fetch_dir(&home, "fiber-fetch") else {
        panic!("a scratch was made where the fetch directory is a file");
    };
    let crate::Error::Io { path, source } = &err else {
        panic!("{err:?}");
    };
    assert_eq!(path, &fetch);
    assert_eq!(source.kind(), io::ErrorKind::AlreadyExists, "{err}");
}

#[test]
fn fetch_scratch_in_home_refuses_a_link_at_the_fetch_directory() {
    let held = fakes::TempDir::new("fiber-fetch-scratch-link");
    let home = held.path().join("home");
    let fetch = config::fetch_scratch_dir(&home);
    let target = held.path().join("elsewhere");
    fs::create_dir_all(fetch.parent().unwrap()).unwrap();
    fs::create_dir(&target).unwrap();
    symlink(&target, &fetch).unwrap();
    let Err(err) = super::Scratch::in_fetch_dir(&home, "fiber-fetch") else {
        panic!("a scratch was made through a link at the fetch directory");
    };
    let crate::Error::Io { path, source } = &err else {
        panic!("{err:?}");
    };
    assert_eq!(path, &fetch);
    assert_eq!(source.kind(), io::ErrorKind::InvalidInput, "{err}");
    // `docs/sandbox.md`, "What it cannot do": staging lives in
    // `cache/extension-fetch/` in Fiber home, so a link must not lead it to
    // another directory.
    assert!(fs::read_dir(&target).unwrap().next().is_none());
}

#[test]
fn fetch_scratch_in_home_refuses_a_link_at_cache() {
    let held = fakes::TempDir::new("fiber-fetch-scratch-cache-link");
    let home = held.path().join("home");
    let fetch = config::fetch_scratch_dir(&home);
    let target = held.path().join("elsewhere");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir(&target).unwrap();
    symlink(&target, home.join("cache")).unwrap();
    let Err(err) = super::Scratch::in_fetch_dir(&home, "fiber-fetch") else {
        panic!("a scratch was made through a link at cache/");
    };
    let crate::Error::Io { path, .. } = &err else {
        panic!("{err:?}");
    };
    assert_eq!(path, &fetch);
    assert!(!target.join("extension-fetch").exists());
    // `docs/sandbox.md`, "What it cannot do": staging lives in
    // `cache/extension-fetch/` in Fiber home, so a link must not lead it to
    // another directory.
    assert!(fs::read_dir(&target).unwrap().next().is_none());
}

fn journal(dir: &Path, committed: bool, steps: serde_json::Value) {
    fs::write(
        dir.join(".commit"),
        serde_json::json!({ "committed": committed, "steps": steps }).to_string(),
    )
    .unwrap();
}

fn step<'a>(target: &'a Path, old: &'a Path, fresh: &'a Path, had_old: bool) -> serde_json::Value {
    serde_json::json!({
        "target": target.display().to_string(),
        "old": old.display().to_string(),
        "fresh": fresh.display().to_string(),
        "had_old": had_old,
    })
}

#[test]
fn an_uncommitted_journal_removes_a_new_install_and_restores_a_replacement() {
    let dirs = Dirs::new("journal-abort");
    let installed = dirs.path("installed");
    let backup = dirs.path("backup");
    let leftover = dirs.path("leftover");
    fs::create_dir_all(&installed).unwrap();
    fs::write(installed.join("v"), "new").unwrap();
    fs::create_dir_all(&leftover).unwrap();
    let replaced = dirs.path("replaced");
    fs::create_dir_all(&replaced).unwrap();
    fs::write(replaced.join("v"), "new").unwrap();
    fs::create_dir_all(&backup).unwrap();
    fs::write(backup.join("v"), "old").unwrap();
    fs::create_dir_all(dirs.path("replaced-fresh")).unwrap();
    journal(
        &dirs.root,
        false,
        serde_json::json!([
            step(&installed, &dirs.path("no-backup"), &leftover, false),
            step(&replaced, &backup, &dirs.path("replaced-fresh"), true),
        ]),
    );
    super::recover(&dirs.root).unwrap();
    assert!(!installed.exists(), "a new install is removed");
    assert!(!leftover.exists());
    assert_eq!(fs::read_to_string(replaced.join("v")).unwrap(), "old");
    assert!(!backup.exists());
    assert!(!dirs.path("replaced-fresh").exists());
    assert!(!dirs.root.join(".commit").exists());
}

#[test]
fn a_target_that_cannot_be_stated_stops_before_any_move() {
    let (dirs, paths) = pair("meta");
    fakes::set_mode(&dirs.root, 0);
    let err = commit_all(&paths, |from, to| fs::rename(from, to), |_, _| Ok(())).unwrap_err();
    fakes::set_mode(&dirs.root, 0o755);
    assert!(err.to_string().contains("a-target"), "{err}");
    assert!(!dirs.root.join(".commit").exists());
    assert_eq!(fs::read_to_string(dirs.path("a-target/v")).unwrap(), "old");
}

#[test]
fn a_path_whose_metadata_fails_is_an_error_naming_it() {
    let dirs = Dirs::new("exists");
    let hidden = dirs.path("hidden");
    fs::create_dir(&hidden).unwrap();
    fs::write(hidden.join("f"), "x").unwrap();
    fakes::set_mode(&hidden, 0);
    let err = super::exists(&hidden.join("f")).unwrap_err();
    fakes::set_mode(&hidden, 0o755);
    assert!(
        err.to_string().contains("hidden/f") || err.to_string().contains("f"),
        "{err}"
    );
}

#[test]
fn a_journal_that_cannot_be_read_is_an_error_naming_it() {
    let dirs = Dirs::new("journal-dir");
    fs::create_dir(dirs.root.join(".commit")).unwrap();
    let Err(err) = super::read_journal(&dirs.root) else {
        panic!("a directory was read as a journal");
    };
    assert!(err.to_string().contains(".commit"), "{err}");
}

#[test]
fn removing_a_missing_directory_succeeds_and_a_file_fails_naming_it() {
    let dirs = Dirs::new("remove");
    // A missing directory is already gone: removing it succeeds.
    super::remove(&dirs.path("no-such-dir")).unwrap();
    // A regular file is not a directory: removing it fails, naming it.
    let file = dirs.path("file");
    fs::write(&file, "x").unwrap();
    let err = super::remove(&file).unwrap_err();
    assert!(err.to_string().contains("file"), "{err}");
}

#[test]
fn removing_a_missing_journal_succeeds() {
    let dirs = Dirs::new("journal-missing");
    super::remove_journal(&dirs.root).unwrap();
}

#[test]
fn removing_a_journal_that_is_a_directory_fails_naming_it() {
    let dirs = Dirs::new("journal-not-file");
    fs::create_dir(dirs.root.join(".commit")).unwrap();
    let err = super::remove_journal(&dirs.root).unwrap_err();
    assert!(err.to_string().contains(".commit"), "{err}");
    assert!(dirs.root.join(".commit").is_dir());
}

#[test]
fn the_step_runs_after_every_swap_at_each_target() {
    let (dirs, paths) = pair("step-order");
    let seen = std::cell::RefCell::new(Vec::new());
    commit_all(
        &paths,
        |from, to| fs::rename(from, to),
        |i, target| {
            // Every swap is done, so each target already holds the new copy.
            assert_eq!(
                fs::read_to_string(target.join("v")).unwrap(),
                "new",
                "item {i} ran before its swap"
            );
            seen.borrow_mut().push(target.to_path_buf());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        seen.borrow().as_slice(),
        [dirs.path("a-target"), dirs.path("b-target")]
    );
}

#[test]
fn a_failed_swap_runs_no_step() {
    let (_dirs, paths) = pair("no-run");
    let calls = Cell::new(0);
    commit_all(
        &paths,
        |_, _| Err(io::Error::other("injected")),
        |_, _| {
            calls.set(calls.get() + 1);
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(calls.get(), 0);
}

#[test]
fn a_failing_step_restores_every_target_and_leaves_no_journal() {
    // The step fails on the first item, then on the second: either way both
    // targets hold what they held before, with no backup, staged copy or
    // journal left.
    for fail_on in [0, 1] {
        let (dirs, paths) = pair(&format!("step-fail-{fail_on}"));
        let err = commit_all(
            &paths,
            |from, to| fs::rename(from, to),
            |i, _| {
                if i == fail_on {
                    Err(crate::Error::InstallExited {
                        name: "x".into(),
                        why: "injected".into(),
                    })
                } else {
                    Ok(())
                }
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, crate::Error::InstallExited { .. }),
            "the step's own error, not a rollback: {err}"
        );
        for n in ["a", "b"] {
            let v = fs::read_to_string(dirs.path(&format!("{n}-target/v"))).unwrap();
            assert_eq!(v, "old", "{n} after a step failing on {fail_on}");
            assert!(!dirs.path(&format!("{n}-fresh")).exists(), "{n}");
            assert!(!dirs.path(&format!("{n}-old")).exists(), "{n}");
        }
        assert!(!dirs.root.join(".commit").exists());
    }
}

#[test]
fn a_committed_journal_keeps_the_new_copy_and_drops_the_backup() {
    let dirs = Dirs::new("journal-commit");
    let target = dirs.path("target");
    let backup = dirs.path("backup");
    let fresh = dirs.path("fresh-left");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("v"), "new").unwrap();
    fs::create_dir_all(&backup).unwrap();
    fs::write(backup.join("v"), "old").unwrap();
    fs::create_dir_all(&fresh).unwrap();
    journal(
        &dirs.root,
        true,
        serde_json::json!([step(&target, &backup, &fresh, true)]),
    );
    super::recover(&dirs.root).unwrap();
    assert_eq!(fs::read_to_string(target.join("v")).unwrap(), "new");
    assert!(!backup.exists());
    assert!(!fresh.exists());
    assert!(!dirs.root.join(".commit").exists());
}

/// A provider file with one model, `id`.
fn provider_file(id: &str) -> String {
    serde_json::json!({
        "name": "x",
        "credential": { "env": "FIBER_TEST_UNSET_KEY" },
        "models": [{
            "id": id,
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1",
            "context_window": 1000,
        }],
    })
    .to_string()
}

#[test]
fn staging_reads_providers_from_the_copy_not_the_source() {
    use super::{Provenance, Record, check, stage};
    let dirs = Dirs::new("staged-providers");
    let source = dirs.path("src/acme");
    fs::create_dir_all(source.join("providers")).unwrap();
    fs::write(
        source.join("extension.json"),
        r#"{"name":"acme","version":"v1","fiber":"0.1.0","api":1}"#,
    )
    .unwrap();
    // `providers/x.json -> ../../x.json` reads `src/x.json` at the source,
    // and `extensions/x.json` in Fiber home once copied.
    std::os::unix::fs::symlink("../../x.json", source.join("providers/x.json")).unwrap();
    fs::write(dirs.path("src/x.json"), provider_file("from-source")).unwrap();
    let record = Record {
        name: "acme".into(),
        provenance: Provenance::Path(source.clone()),
        version: "v1".into(),
        requested: true,
        floor: None,
    };
    let home = dirs.path("home");
    let (_, at_source) = check(&source, "0.1.0").unwrap();
    assert_eq!(at_source[0].models[0].id, "from-source");

    // The link dangles in the copy: staging refuses and removes its copy.
    let Err(err) = stage(&home, &source, "0.1.0", &record) else {
        panic!("a dangling provider link was staged");
    };
    assert!(matches!(err, crate::Error::Config(_)), "{err}");
    let left: Vec<String> = fs::read_dir(home.join("extensions"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(left.is_empty(), "{left:?}");

    // The link resolves in the copy to another file: that one is returned.
    fs::write(home.join("extensions/x.json"), provider_file("from-copy")).unwrap();
    let (_, providers, paths) = stage(&home, &source, "0.1.0", &record).unwrap();
    assert_eq!(providers[0].models[0].id, "from-copy");
    assert!(paths.fresh.is_dir());
}

/// A directory holding `text` as its install record.
fn record_dir(root: &std::path::Path, text: &str) -> PathBuf {
    let dir = root.join("recorded");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(".fiber.json"), text).unwrap();
    dir
}

#[test]
fn a_record_without_a_floor_reads_with_no_floor_and_writes_none() {
    use super::{Provenance, Record, stage};
    let dirs = Dirs::new("floor-absent");
    // A record written before floors existed has no `floor` key.
    let dir = record_dir(
        &dirs.root,
        r#"{"name":"acme","version":"v1.0.0","requested":true,"source":{"path":"/p"}}"#,
    );
    let record = Record::read(&dir).unwrap();
    assert_eq!(record.floor, None);
    assert_eq!(record.name, "acme");
    // A fresh record with no floor writes no `floor` key either.
    let source = dirs.path("src");
    fs::create_dir_all(&source).unwrap();
    fs::write(
        source.join("extension.json"),
        r#"{"name":"acme","version":"v1","fiber":"0.1.0","api":1}"#,
    )
    .unwrap();
    let staged = Record {
        name: "acme".into(),
        provenance: Provenance::Path(source.clone()),
        version: "v1".into(),
        requested: true,
        floor: None,
    };
    let (_, _, paths) = stage(&dirs.path("home"), &source, "0.1.0", &staged).unwrap();
    let text = fs::read_to_string(paths.fresh.join(".fiber.json")).unwrap();
    assert!(!text.contains("\"floor\":"), "{text}");
    assert_eq!(Record::read(&paths.fresh).unwrap().floor, None);
}

#[test]
fn a_record_with_a_floor_round_trips_through_staging() {
    use super::{Provenance, Record, stage};
    let dirs = Dirs::new("floor-round-trip");
    let source = dirs.path("src");
    fs::create_dir_all(&source).unwrap();
    fs::write(
        source.join("extension.json"),
        r#"{"name":"acme","version":"v1","fiber":"0.1.0","api":1}"#,
    )
    .unwrap();
    let staged = Record {
        name: "acme".into(),
        provenance: Provenance::Path(source.clone()),
        version: "v1".into(),
        requested: false,
        floor: Some("v1.5.0".into()),
    };
    let (_, _, paths) = stage(&dirs.path("home"), &source, "0.1.0", &staged).unwrap();
    let text = fs::read_to_string(paths.fresh.join(".fiber.json")).unwrap();
    assert!(text.contains("\"floor\":\"v1.5.0\""), "{text}");
    let back = Record::read(&paths.fresh).unwrap();
    assert_eq!(back.floor.as_deref(), Some("v1.5.0"));
    assert!(!back.requested);
}

#[test]
fn a_record_with_a_nightly_floor_reads_back_intact() {
    use super::Record;
    let dirs = Dirs::new("floor-nightly");
    // The tag verbatim, as the update writes the floor, and the same
    // nightly without its `v`: both order in the resolver, so both read.
    for floor in ["v0.0.1-nightly.20240102", "0.0.1-nightly.20240101"] {
        let dir = record_dir(
            &dirs.root,
            &format!(
                r#"{{"name":"acme","version":"v1.0.0","requested":true,"floor":"{floor}","source":{{"commit":"abc"}}}}"#
            ),
        );
        let record = Record::read(&dir).unwrap();
        assert_eq!(record.floor.as_deref(), Some(floor), "{floor}");
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn a_record_with_a_junk_floor_is_a_bad_record() {
    use super::Record;
    let dirs = Dirs::new("floor-junk");
    // Null, a non-string and strings no minimum parser orders are damage,
    // naming the record file and the bad floor.
    for floor in [
        "null".to_owned(),
        "true".to_owned(),
        r#"{"x":1}"#.to_owned(),
        "\"x\"".to_owned(),
        "\"1.2.3.4\"".to_owned(),
        "\"\"".to_owned(),
        "\"0.0.1-nightly.2024010\"".to_owned(),
        "\"v1.2.0-rc.1\"".to_owned(),
    ] {
        let dir = record_dir(
            &dirs.root,
            &format!(
                r#"{{"name":"acme","version":"v1.0.0","requested":false,"floor":{floor},"source":{{"commit":"abc"}}}}"#
            ),
        );
        let err = Record::read(&dir).unwrap_err();
        assert!(
            matches!(err, crate::Error::BadRecord { .. }),
            "{floor}: {err}"
        );
        assert!(err.to_string().contains("bad `floor`"), "{floor}: {err}");
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn a_record_with_a_bad_floor_is_a_bad_record() {
    use super::Record;
    let dirs = Dirs::new("floor-bad");
    // Null, a non-string and a string that is not a full version are all
    // damage, naming the record file.
    for floor in [
        "null".to_owned(),
        "1".to_owned(),
        "true".to_owned(),
        r#"{"x":1}"#.to_owned(),
        "\"x\"".to_owned(),
    ] {
        let dir = record_dir(
            &dirs.root,
            &format!(
                r#"{{"name":"acme","version":"v1.0.0","requested":false,"floor":{floor},"source":{{"commit":"abc"}}}}"#
            ),
        );
        let err = Record::read(&dir).unwrap_err();
        assert!(
            matches!(err, crate::Error::BadRecord { .. }),
            "{floor}: {err}"
        );
        assert!(err.to_string().contains(".fiber.json"), "{floor}: {err}");
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn a_record_that_cannot_be_written_fails_naming_it_and_leaves_nothing() {
    use super::{Provenance, Record, stage};
    let dirs = Dirs::new("floor-write-fails");
    let source = dirs.path("src");
    fs::create_dir_all(&source).unwrap();
    fs::write(
        source.join("extension.json"),
        r#"{"name":"acme","version":"v1","fiber":"0.1.0","api":1}"#,
    )
    .unwrap();
    // The source carries `.fiber.json` as a directory, so writing the
    // record through it fails.
    fs::create_dir_all(source.join(".fiber.json/nested")).unwrap();
    let record = Record {
        name: "acme".into(),
        provenance: Provenance::Path(source.clone()),
        version: "v1".into(),
        requested: true,
        floor: Some("v1.5.0".into()),
    };
    let home = dirs.path("home");
    let Err(err) = stage(&home, &source, "0.1.0", &record) else {
        panic!("a record that cannot be written was staged");
    };
    assert!(err.to_string().contains(".fiber.json"), "{err}");
    let left: Vec<String> = fs::read_dir(home.join("extensions"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_candidate_runs_what_it_meets_and_no_manifest_may_require_one() {
    let dirs = Dirs::new("candidate-requirement");
    let source = dirs.path("src");
    fs::create_dir_all(&source).unwrap();
    let requires = |fiber: &str| {
        fs::write(
            source.join("extension.json"),
            format!(r#"{{"name":"acme","version":"v1","fiber":"{fiber}","api":1}}"#),
        )
        .unwrap();
        super::check(&source, "1.2.0-rc.1").map(|_| ())
    };
    requires("1.1.0").unwrap();
    assert!(matches!(
        requires("1.2.0"),
        Err(crate::Error::NeedsNewerFiber { .. })
    ));
    assert!(matches!(
        requires("1.2.0-rc.1"),
        Err(crate::Error::BadVersion { .. })
    ));
}
