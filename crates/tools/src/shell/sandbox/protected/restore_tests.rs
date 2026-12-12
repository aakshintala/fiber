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
    let target = victim.clone();
    let _armed = gap::arm(Site::RestoreReplace, move |path| {
        // The restore cleared the name just before this point.
        std::os::unix::fs::symlink(&target, path).expect("name linked to the victim");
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
