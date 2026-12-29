//! A restore never follows a name a call swapped while the supervisor worked
//! (`docs/sandbox.md`, "Protected paths"). Each test pauses the restore at a
//! [`Site`] and swaps a path as a racing call would. Unix only: it swaps
//! names for symlinks.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;

use super::compare_restore_entries;
use crate::shell::sandbox::protected::baseline::{Entry, EntryKind};
use crate::shell::sandbox::protected::pinned::{Site, gap};

/// A file entry the baseline recorded.
fn file_entry(path: &Path, display: &str, mode: u32, bytes: &[u8]) -> Entry {
    Entry {
        path: path.to_path_buf(),
        display: display.to_owned(),
        kind: EntryKind::File {
            mode,
            bytes: bytes.to_vec(),
        },
    }
}

/// A directory entry the baseline recorded.
fn dir_entry(
    path: &Path,
    display: &str,
    mode: u32,
    children: BTreeMap<OsString, EntryKind>,
) -> Entry {
    Entry {
        path: path.to_path_buf(),
        display: display.to_owned(),
        kind: EntryKind::Dir { mode, children },
    }
}

/// The names `dir` lists.
fn names(dir: &Path) -> Vec<OsString> {
    std::fs::read_dir(dir)
        .expect("dir lists")
        .map(|entry| entry.expect("entry reads").file_name())
        .collect()
}

#[test]
fn a_restore_write_never_follows_a_name_swapped_for_a_symlink() {
    let root = fakes::TempDir::new("fiber-restore-swap-name");
    let fiber = root.path().join(".fiber");
    std::fs::create_dir(&fiber).expect("fiber dir created");
    let note = fiber.join("note");
    std::fs::write(&note, b"changed").expect("note written");
    let victim = root.path().join("victim");
    std::fs::write(&victim, b"victim").expect("victim written");
    let entry = file_entry(&note, ".fiber/note", 0o600, b"baseline");
    let (target, name) = (victim.clone(), note.clone());
    let _armed = gap::arm(Site::RestoreReplace, move |_| {
        // A racing call replaces the name just before the restore renames.
        std::fs::remove_file(&name).expect("file removed");
        std::os::unix::fs::symlink(&target, &name).expect("name linked to the victim");
    });

    let report = compare_restore_entries(&[entry]);

    assert_eq!(
        std::fs::read(&victim).expect("victim reads"),
        b"victim",
        "the restore wrote through a swapped-in link, got {report:?}"
    );
    // The name is the baseline file, or the swap made the entry fail: never
    // a link left standing as if restored.
    let meta = std::fs::symlink_metadata(&note).expect("note exists");
    assert!(
        (meta.file_type().is_file() && std::fs::read(&note).expect("note reads") == b"baseline")
            || !report.failed.is_empty(),
        "the name is restored or the entry failed, got {report:?}"
    );
}

#[test]
fn a_restore_write_never_goes_through_a_parent_swapped_for_a_symlink() {
    let root = fakes::TempDir::new("fiber-restore-swap-parent");
    let fiber = root.path().join(".fiber");
    std::fs::create_dir(&fiber).expect("fiber dir created");
    fakes::set_mode(&fiber, 0o755);
    std::fs::write(fiber.join("note"), b"changed").expect("note written");
    let outside = root.path().join("outside");
    std::fs::create_dir(&outside).expect("outside dir created");
    let moved = root.path().join("moved");
    let children = BTreeMap::from([(
        OsString::from("note"),
        EntryKind::File {
            mode: 0o600,
            bytes: b"baseline".to_vec(),
        },
    )]);
    let entry = dir_entry(&fiber, ".fiber", 0o755, children);
    let (swapped, link, away) = (fiber.clone(), outside.clone(), moved.clone());
    let _armed = gap::arm(Site::RestoreReplace, move |_| {
        std::fs::rename(&swapped, &away).expect("parent moved away");
        std::os::unix::fs::symlink(&link, &swapped).expect("parent linked outside");
    });

    let report = compare_restore_entries(&[entry]);

    assert!(
        names(&outside).is_empty(),
        "the restore wrote through a swapped-in parent link, got {report:?}"
    );
}

#[test]
fn a_directory_restore_never_changes_the_mode_of_a_swapped_in_link_target() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = fakes::TempDir::new("fiber-restore-swap-mode");
    let target = root.path().join("target");
    std::fs::create_dir(&target).expect("target dir created");
    fakes::set_mode(&target, 0o755);
    let outside = root.path().join("outside");
    std::fs::create_dir(&outside).expect("outside dir created");
    fakes::set_mode(&outside, 0o700);
    let entry = dir_entry(&target, "target", 0o755, BTreeMap::new());
    let (swapped, link, away) = (target.clone(), outside.clone(), root.path().join("moved"));
    let _armed = gap::arm(Site::RestoreMode, move |_| {
        std::fs::rename(&swapped, &away).expect("directory moved away");
        std::os::unix::fs::symlink(&link, &swapped).expect("name linked outside");
    });

    let report = compare_restore_entries(&[entry]);

    let mode = std::fs::metadata(&outside)
        .expect("outside reads")
        .permissions()
        .mode();
    assert_eq!(
        mode & 0o7777,
        0o700,
        "the restore changed the mode of a link's target, got {report:?}"
    );
}

#[test]
fn a_restored_file_takes_the_recorded_mode_whatever_the_umask() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = fakes::TempDir::new("fiber-restore-mode");
    let fiber = root.path().join(".fiber");
    std::fs::create_dir(&fiber).expect("fiber dir created");
    let note = fiber.join("note");
    std::fs::write(&note, b"changed").expect("note written");
    // 0o777 loses the group and other write bits to the usual 022 umask;
    // 0o4751 has a bit above 0o777.
    for mode in [0o777, 0o4751] {
        let entry = file_entry(&note, ".fiber/note", mode, b"baseline");

        let report = compare_restore_entries(&[entry]);

        assert!(report.failed.is_empty(), "{report:?}");
        assert_eq!(std::fs::read(&note).expect("note reads"), b"baseline");
        assert_eq!(
            std::fs::metadata(&note)
                .expect("note exists")
                .permissions()
                .mode()
                & 0o7777,
            mode,
            "the recorded mode is applied as recorded"
        );
        std::fs::write(&note, b"changed").expect("note changed again");
    }
}

#[test]
fn a_missing_parent_of_a_protected_file_is_recreated_without_following_a_link() {
    let root = fakes::TempDir::new("fiber-restore-parent");
    let note = root.path().join(".fiber/sub/note");
    let entry = file_entry(&note, ".fiber/sub/note", 0o600, b"baseline");

    let report = compare_restore_entries(std::slice::from_ref(&entry));

    assert_eq!(report.restored, [".fiber/sub/note"], "{report:?}");
    assert_eq!(std::fs::read(&note).expect("note restored"), b"baseline");

    // A link where a directory belongs fails the entry: nothing is made
    // through it.
    let planted = fakes::TempDir::new("fiber-restore-parent-link");
    let nowhere = planted.path().join("nowhere");
    std::os::unix::fs::symlink(&nowhere, planted.path().join(".fiber")).expect("dangling link");
    let note = planted.path().join(".fiber/sub/note");
    let entry = file_entry(&note, ".fiber/sub/note", 0o600, b"baseline");

    let report = compare_restore_entries(&[entry]);

    // One failed entry lands in the report's `failed` list with its cause
    // (`docs/sandbox.md`, "Protected paths": "A restore that fails is not
    // retried and not hidden").
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert!(!nowhere.exists(), "the link's target is never created");
}

#[test]
fn a_fifo_swapped_in_at_compare_is_a_failed_entry_not_a_hang() {
    let root = fakes::TempDir::new("fiber-restore-fifo");
    let note = root.path().join("note");
    std::fs::write(&note, b"baseline").expect("note written");
    let entry = file_entry(&note, "note", 0o600, b"baseline");
    let name = note.clone();
    let _armed = gap::arm(Site::RestoreCompare, move |_| {
        std::fs::remove_file(&name).expect("file removed");
        fakes::fifo(&name);
    });

    let report = compare_restore_entries(&[entry]);

    assert!(report.restored.is_empty(), "{report:?}");
    // One failed entry lands in the report's `failed` list with its cause
    // (`docs/sandbox.md`, "Protected paths": "A restore that fails is not
    // retried and not hidden").
    assert_eq!(report.failed.len(), 1, "{report:?}");
    let failure = report.failed.first().expect("one failure");
    assert_eq!(failure.path, "note");
    assert!(
        failure.message.contains("could not be compared"),
        "{failure:?}"
    );
}

#[test]
fn a_failed_replacement_leaves_no_temp_file() {
    let root = fakes::TempDir::new("fiber-restore-no-temp");
    let fiber = root.path().join(".fiber");
    std::fs::create_dir(&fiber).expect("fiber dir created");
    let note = fiber.join("note");
    std::fs::write(&note, b"changed").expect("note written");
    let entry = file_entry(&note, ".fiber/note", 0o600, b"baseline");
    let name = note.clone();
    let _armed = gap::arm(Site::RestoreReplace, move |_| {
        std::fs::remove_file(&name).expect("file removed");
        std::fs::create_dir(&name).expect("directory planted");
        std::fs::write(name.join("inside"), b"x").expect("directory filled");
    });

    let report = compare_restore_entries(&[entry]);

    // One failed entry lands in the report's `failed` list with its cause
    // (`docs/sandbox.md`, "Protected paths": "A restore that fails is not
    // retried and not hidden").
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert!(report.restored.is_empty(), "{report:?}");
    assert_eq!(
        names(&fiber),
        [OsString::from("note")],
        "no temporary name is left beside the planted directory"
    );
}

#[test]
fn a_symlink_entry_is_restored_without_following_the_name() {
    let root = fakes::TempDir::new("fiber-restore-symlink");
    let fiber = root.path().join(".fiber");
    std::fs::create_dir(&fiber).expect("fiber dir created");
    fakes::set_mode(&fiber, 0o755);
    std::os::unix::fs::symlink("other", fiber.join("link")).expect("link changed");
    let outside = root.path().join("outside");
    std::fs::create_dir(&outside).expect("outside dir created");
    let moved = root.path().join("moved");
    let children = BTreeMap::from([(
        OsString::from("link"),
        EntryKind::Symlink {
            target: "keep".into(),
        },
    )]);
    let entry = dir_entry(&fiber, ".fiber", 0o755, children);
    let (swapped, link, away) = (fiber.clone(), outside.clone(), moved.clone());
    let _armed = gap::arm(Site::RestoreSymlink, move |_| {
        std::fs::rename(&swapped, &away).expect("parent moved away");
        std::os::unix::fs::symlink(&link, &swapped).expect("parent linked outside");
    });

    let report = compare_restore_entries(&[entry]);

    assert!(
        names(&outside).is_empty(),
        "the link was made through a swapped-in parent, got {report:?}"
    );
    assert_eq!(
        std::fs::read_link(moved.join("link")).expect("link restored"),
        Path::new("keep")
    );
}

#[test]
fn a_directory_swapped_in_after_a_symlink_compare_is_cleared_and_the_link_restored() {
    let root = fakes::TempDir::new("fiber-restore-symlink-dir");
    let link = root.path().join("link");
    std::os::unix::fs::symlink("other", &link).expect("link changed");
    let entry = Entry {
        path: link.clone(),
        display: "link".to_owned(),
        kind: EntryKind::Symlink {
            target: "keep".into(),
        },
    };
    let name = link.clone();
    let _armed = gap::arm(Site::RestoreSymlink, move |_| {
        std::fs::remove_file(&name).expect("link removed");
        std::fs::create_dir(&name).expect("directory planted");
        std::fs::write(name.join("inside"), b"x").expect("directory filled");
    });

    let report = compare_restore_entries(&[entry]);

    assert_eq!(report.restored, ["link"], "{report:?}");
    assert_eq!(
        std::fs::read_link(&link).expect("link restored"),
        Path::new("keep")
    );
}

#[cfg(target_os = "linux")]
#[test]
fn an_unreadable_protected_directory_gets_its_mode_back() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = fakes::TempDir::new("fiber-restore-unreadable-dir");
    let fiber = root.path().join(".fiber");
    std::fs::create_dir(&fiber).expect("fiber dir created");
    std::fs::write(fiber.join("note"), b"baseline").expect("note written");
    let children = BTreeMap::from([(
        OsString::from("note"),
        EntryKind::File {
            mode: 0o644,
            bytes: b"baseline".to_vec(),
        },
    )]);
    let entry = dir_entry(&fiber, ".fiber", 0o755, children);
    fakes::set_mode(&fiber, 0o000);
    if std::fs::read_dir(&fiber).is_ok() {
        // A privileged runner reads through the mode: nothing to repair.
        fakes::set_mode(&fiber, 0o755);
        return;
    }

    let report = compare_restore_entries(&[entry]);

    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(
        std::fs::metadata(&fiber)
            .expect("fiber dir exists")
            .permissions()
            .mode()
            & 0o7777,
        0o755
    );
}

/// A missing entry the baseline recorded.
fn missing_entry(path: &Path, display: &str) -> Entry {
    Entry {
        path: path.to_path_buf(),
        display: display.to_owned(),
        kind: EntryKind::Missing,
    }
}

#[cfg(target_os = "linux")]
#[test]
fn an_outside_file_under_a_removed_parent_is_left_alone() {
    let root = fakes::TempDir::new("fiber-restore-outside-missing-parent");
    let entry = file_entry(
        &root.path().join("removed/inner/config"),
        "removed/inner/config",
        0o600,
        b"recorded",
    );

    let report = super::compare_restore_scoped(&[entry], Some(&[]), root.path());

    assert!(report.restored.is_empty(), "{report:?}");
    assert!(report.failed.is_empty(), "{report:?}");
    assert!(
        !root.path().join("removed").exists(),
        "an outside removal must not recreate another job's directory"
    );
}

#[test]
fn a_missing_entry_under_a_missing_parent_is_neither_restored_nor_failed() {
    let root = fakes::TempDir::new("fiber-restore-missing-parent");
    let entry = missing_entry(&root.path().join("absent/inner/file"), "absent/inner/file");

    let report = compare_restore_entries(&[entry]);

    assert!(report.restored.is_empty(), "{report:?}");
    assert!(report.failed.is_empty(), "{report:?}");
    assert!(
        !root.path().join("absent").exists(),
        "a missing entry creates nothing"
    );
}

#[test]
fn a_missing_entry_whose_parent_cannot_be_opened_for_another_reason_fails() {
    let root = fakes::TempDir::new("fiber-restore-missing-notdir");
    std::fs::write(root.path().join("file"), b"x").expect("file written");
    let entry = missing_entry(&root.path().join("file/inner"), "file/inner");

    let report = compare_restore_entries(&[entry]);

    // One failed entry lands in the report's `failed` list with its cause
    // (`docs/sandbox.md`, "Protected paths": "A restore that fails is not
    // retried and not hidden").
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert_eq!(report.failed[0].path, "file/inner");
    assert!(report.restored.is_empty(), "{report:?}");
}
