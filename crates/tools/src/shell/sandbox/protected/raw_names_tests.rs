//! Protected names that are not UTF-8 survive the baseline and the restore
//! byte for byte (`docs/sandbox.md`, "Protected paths"). Linux only: the
//! raw names below are legal on its filesystems and rejected on others.
#![cfg(target_os = "linux")]

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use super::ProtectedPaths;
use super::baseline::{
    BASELINE_IDENTITY_BOUND, parse_worktrees, read_baseline, snapshot_entry, state_paths,
    write_baseline,
};
use super::restore::compare_restore_entries;

/// A name or target that is not valid UTF-8.
fn raw(bytes: &[u8]) -> OsString {
    OsString::from_vec(bytes.to_vec())
}

/// A `.fiber` directory under `root` holding `keep.txt`.
fn fiber_dir(root: &Path) -> PathBuf {
    let fiber = root.join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    std::fs::write(fiber.join("keep.txt"), b"keep").expect("keep written");
    fiber
}

/// The names `dir` lists, in byte order.
fn listing(dir: &Path) -> Vec<OsString> {
    let mut names: Vec<OsString> = std::fs::read_dir(dir)
        .expect("dir lists")
        .map(|entry| entry.expect("entry reads").file_name())
        .collect();
    names.sort();
    names
}

#[test]
fn raw_names_non_utf8_child_added_to_a_protected_dir_is_removed() {
    let root = fakes::TempDir::new("fiber-raw-names-added");
    let fiber = fiber_dir(root.path());
    let entry = snapshot_entry(&fiber, ".fiber").expect("snapshot");
    let stray = fiber.join(raw(b"a\xffb"));
    std::fs::write(&stray, b"stray").expect("stray written");

    let report = compare_restore_entries(&[entry]);

    assert!(
        std::fs::symlink_metadata(&stray).is_err(),
        "the raw entry is removed, not left beside its lossy name"
    );
    assert_eq!(report.restored, vec![".fiber".to_owned()]);
    assert!(report.failed.is_empty(), "{:?}", report.failed);
}

#[test]
fn raw_names_non_utf8_child_deleted_from_a_protected_dir_is_restored_by_its_bytes() {
    let root = fakes::TempDir::new("fiber-raw-names-deleted");
    let fiber = fiber_dir(root.path());
    let child = fiber.join(raw(b"a\xffb"));
    std::fs::write(&child, b"payload").expect("child written");
    let entry = snapshot_entry(&fiber, ".fiber").expect("snapshot");
    let file = root.path().join("baseline.json");
    write_baseline(&file, &[entry]).expect("baseline written");
    let read = read_baseline(&file).expect("baseline reads back");
    std::fs::remove_file(&child).expect("child deleted");

    let report = compare_restore_entries(&read.entries);

    assert_eq!(
        std::fs::read(&child).expect("the raw child is back"),
        b"payload"
    );
    assert_eq!(
        listing(&fiber),
        vec![raw(b"a\xffb"), OsString::from("keep.txt")]
    );
    assert_eq!(report.restored, vec![".fiber".to_owned()]);
}

#[test]
fn raw_names_non_utf8_names_equal_after_lossy_conversion_stay_distinct() {
    let root = fakes::TempDir::new("fiber-raw-names-distinct");
    let fiber = fiber_dir(root.path());
    let names = [
        (raw(b"a\xffb"), b"1"),
        (raw(b"a\xfeb"), b"2"),
        (OsString::from("a\u{FFFD}b"), b"3"),
    ];
    for (name, bytes) in &names {
        std::fs::write(fiber.join(name), bytes).expect("child written");
    }
    let entry = snapshot_entry(&fiber, ".fiber").expect("snapshot");
    let file = root.path().join("baseline.json");
    write_baseline(&file, &[entry]).expect("baseline written");
    let read = read_baseline(&file).expect("baseline reads back");
    for (name, _) in &names {
        std::fs::remove_file(fiber.join(name)).expect("child deleted");
    }

    compare_restore_entries(&read.entries);

    for (name, bytes) in &names {
        assert_eq!(
            std::fs::read(fiber.join(name)).unwrap_or_default(),
            bytes.to_vec(),
            "{name:?} keeps its own bytes"
        );
    }
}

#[test]
fn raw_names_non_utf8_symlink_retargeted_between_lossy_equal_targets_is_restored() {
    let root = fakes::TempDir::new("fiber-raw-names-retarget");
    let fiber = fiber_dir(root.path());
    let link = fiber.join("link");
    std::os::unix::fs::symlink(raw(b"t\xffx"), &link).expect("link created");
    let entry = snapshot_entry(&fiber, ".fiber").expect("snapshot");
    std::fs::remove_file(&link).expect("link removed");
    std::os::unix::fs::symlink(raw(b"t\xfex"), &link).expect("link retargeted");

    let report = compare_restore_entries(&[entry]);

    assert_eq!(
        std::fs::read_link(&link).expect("link reads").as_os_str(),
        OsStr::from_bytes(b"t\xffx"),
        "the retargeted link is put back by its bytes"
    );
    assert_eq!(report.restored, vec![".fiber".to_owned()]);
}

#[test]
fn raw_names_symlink_target_compare_is_bytewise_not_by_components() {
    let root = fakes::TempDir::new("fiber-raw-names-components");
    let fiber = fiber_dir(root.path());
    let link = fiber.join("link");
    std::os::unix::fs::symlink("a", &link).expect("link created");
    let entry = snapshot_entry(&fiber, ".fiber").expect("snapshot");

    assert!(
        compare_restore_entries(std::slice::from_ref(&entry)).is_empty(),
        "an unchanged link is not reported"
    );
    for lookalike in ["a/", "./a"] {
        std::fs::remove_file(&link).expect("link removed");
        std::os::unix::fs::symlink(lookalike, &link).expect("link retargeted");

        let report = compare_restore_entries(std::slice::from_ref(&entry));

        // `Path` equality compares components, so it would call `a/` equal
        // to `a`; only the bytes tell them apart.
        assert_eq!(
            std::fs::read_link(&link)
                .expect("link reads")
                .as_os_str()
                .as_bytes(),
            b"a",
            "{lookalike} is put back byte for byte"
        );
        assert_eq!(report.restored, vec![".fiber".to_owned()]);
    }
}

#[test]
fn raw_names_protected_dir_under_a_non_utf8_workspace_is_restored_through_begin_and_finish() {
    let root = fakes::TempDir::new("fiber-raw-names-workspace");
    let workspace = root.path().join(raw(b"ws\xff"));
    let fiber = workspace.join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    let note = fiber.join("note");
    std::fs::write(&note, b"original").expect("note written");
    let home = root.path().join("fiber-home");
    let handle = ProtectedPaths::deferred(&home, &workspace).expect("handle opens");
    let begin = handle
        .begin(
            &workspace,
            "git",
            BASELINE_IDENTITY_BOUND,
            &fakes::clock::SystemClock,
        )
        .expect("begin snapshots");
    std::fs::write(&note, b"changed").expect("note rewritten");

    let report = begin.guard.finish();

    assert_eq!(std::fs::read(&note).expect("note reads"), b"original");
    assert_eq!(report.restored, vec![".fiber".to_owned()]);
    assert!(report.failed.is_empty(), "{:?}", report.failed);
}

#[test]
fn raw_names_entry_path_keeps_non_utf8_bytes() {
    let root = fakes::TempDir::new("fiber-raw-names-entry");
    let dir = root.path().join(raw(b"d\xff"));
    std::fs::create_dir(&dir).expect("dir created");

    let entry = snapshot_entry(&dir, "shown").expect("snapshot");

    assert_eq!(
        Path::new(&entry.path).as_os_str().as_bytes(),
        dir.as_os_str().as_bytes()
    );
    assert_eq!(entry.display, "shown");
}

#[test]
fn raw_names_parse_worktrees_keeps_non_utf8_roots() {
    let names = parse_worktrees(
        Path::new("/repo"),
        b"worktree /repo\nHEAD abc\n\nworktree /repo/wt\xffx\nHEAD abc\n",
    )
    .expect("a listing names its checkouts");

    assert_eq!(names.len(), 2);
    assert!(names[0].main);
    assert!(!names[1].main);
    assert_eq!(names[1].root.as_os_str().as_bytes(), b"/repo/wt\xffx");
}

#[test]
fn raw_names_a_v1_baseline_left_by_an_older_fiber_is_restored_and_rewritten_as_v2() {
    let root = fakes::TempDir::new("fiber-raw-names-v1");
    let workspace = root.path().join("workspace");
    let fiber = fiber_dir(&workspace);
    std::fs::write(fiber.join("keep.txt"), b"orig").expect("keep written");
    std::os::unix::fs::symlink("keep.txt", fiber.join("link")).expect("link created");
    let mode = |path: &Path| {
        std::fs::symlink_metadata(path)
            .expect("metadata reads")
            .permissions()
            .mode()
    };
    let workspace = workspace.canonicalize().expect("workspace canonicalizes");
    let fiber = workspace.join(".fiber");
    let home = root.path().join("fiber-home");
    let paths = state_paths(
        &home,
        &workspace,
        "git",
        BASELINE_IDENTITY_BOUND,
        &fakes::clock::SystemClock,
    )
    .expect("state paths resolve");
    std::fs::create_dir_all(&paths.dir).expect("state dir created");
    let v1 = serde_json::json!({
        "version": 1,
        "entries": [{
            "path": fiber.to_str().expect("path is UTF-8"),
            "display": ".fiber",
            "kind": {"Dir": {
                "mode": mode(&fiber),
                "children": {
                    "keep.txt": {"File": {
                        "mode": mode(&fiber.join("keep.txt")),
                        "bytes": [111, 114, 105, 103],
                    }},
                    "link": {"Symlink": {"target": "keep.txt"}},
                },
            }},
        }],
    });
    std::fs::write(&paths.baseline, v1.to_string()).expect("v1 baseline written");
    std::fs::write(fiber.join("keep.txt"), b"changed").expect("keep changed");
    let handle = ProtectedPaths::deferred(&home, &workspace).expect("handle opens");

    let begin = handle
        .begin(
            &workspace,
            "git",
            BASELINE_IDENTITY_BOUND,
            &fakes::clock::SystemClock,
        )
        .expect("a v1 baseline is read, not refused");

    assert_eq!(begin.guard.recovered.restored, vec![".fiber".to_owned()]);
    assert_eq!(
        std::fs::read(fiber.join("keep.txt")).expect("keep reads"),
        b"orig"
    );
    assert_eq!(
        std::fs::read_link(fiber.join("link")).expect("link reads"),
        Path::new("keep.txt")
    );
    let rewritten: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&paths.baseline).expect("baseline reads"))
            .expect("baseline parses");
    assert_eq!(rewritten["version"], 2, "the next begin writes version 2");
    drop(begin.guard.finish());
}

/// The `InvalidData` message `read_baseline` gives for `entry`.
fn read_error_for(label: &str, entry: serde_json::Value) -> String {
    let root = fakes::TempDir::new(label);
    let file = root.path().join("baseline.json");
    let baseline = serde_json::json!({ "version": 2, "entries": [entry] });
    std::fs::write(&file, baseline.to_string()).expect("baseline written");
    let error = read_baseline(&file).expect_err("a wrong-typed name is refused");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    error.to_string()
}

#[test]
fn raw_names_a_wrong_typed_path_is_refused_naming_the_two_forms() {
    let message = read_error_for(
        "fiber-raw-names-bad-path",
        serde_json::json!({"path": 5, "display": ".fiber", "kind": "Missing"}),
    );

    assert!(
        message.contains("expected a string or an array of bytes"),
        "{message}"
    );
}

#[test]
fn raw_names_wrong_typed_children_are_refused_naming_the_two_forms() {
    let message = read_error_for(
        "fiber-raw-names-bad-children",
        serde_json::json!({
            "path": "/ws/.fiber",
            "display": ".fiber",
            "kind": {"Dir": {"mode": 493, "children": 5}},
        }),
    );

    assert!(
        message.contains("expected an array of [name, kind] pairs or an object of names"),
        "{message}"
    );
}
