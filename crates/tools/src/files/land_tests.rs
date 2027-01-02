use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::process;
use std::sync::atomic::Ordering;

use fakes::TempDir;

use super::{Ending, Old, TEMP_SEQ, ending_of, land, replace, shape_replacement, temporary_name};

fn fiber_temps(dir: &std::path::Path) -> Vec<String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        if name.contains(".fiber-") {
            names.push(name);
        }
    }
    names
}

#[test]
fn a_successful_write_leaves_no_temp_file() {
    let dir = TempDir::new("fiber-land-ok");
    let target = dir.path().join("a.txt");
    land(&target, b"hi\n").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"hi\n");
    assert!(fiber_temps(dir.path()).is_empty());
}

#[test]
fn a_failed_rename_leaves_no_temp_file() {
    let dir = TempDir::new("fiber-land-dir");
    let target = dir.path().join("sub");
    fs::create_dir(&target).unwrap();
    let err = land(&target, b"nope").unwrap_err();
    assert!(!err.to_string().is_empty());
    assert!(fiber_temps(dir.path()).is_empty());
    assert!(target.is_dir());
}

#[test]
fn permission_bits_are_kept() {
    let dir = TempDir::new("fiber-land-mode");
    let target = dir.path().join("a.txt");
    fs::write(&target, b"old").unwrap();
    let mut perms = fs::metadata(&target).unwrap().permissions();
    perms.set_mode(0o640);
    fs::set_permissions(&target, perms).unwrap();
    land(&target, b"new").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"new");
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o640
    );
}

#[test]
fn the_temp_file_of_a_private_target_is_private_before_any_content() {
    let dir = TempDir::new("fiber-land-private");
    let target = dir.path().join("a.txt");
    fs::write(&target, b"old").unwrap();
    fakes::set_mode(&target, 0o600);
    let gid = fs::metadata(&target).unwrap().gid();
    let old = Old { mode: 0o600, gid };
    replace(&target, Some(old), |file| {
        let meta = file.metadata()?;
        assert_eq!(meta.len(), 0);
        assert_eq!(meta.permissions().mode() & 0o077, 0);
        file.write_all(b"new")
    })
    .unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"new");
}

#[test]
fn a_group_that_cannot_be_kept_gets_no_more_than_others() {
    let dir = TempDir::new("fiber-land-group");
    let target = dir.path().join("a.txt");
    // No unprivileged user can give a file to this group.
    let gid = u32::MAX - 1;
    for (mode, kept) in [(0o440, 0o400), (0o2664, 0o644), (0o604, 0o600)] {
        replace(&target, Some(Old { mode, gid }), |file| {
            file.write_all(b"new")
        })
        .unwrap();
        let got = fs::metadata(&target).unwrap().permissions().mode() & 0o7777;
        assert_eq!(got, kept, "{mode:o}");
    }
}

#[test]
fn a_read_only_file_is_replaced_and_stays_read_only() {
    let dir = TempDir::new("fiber-land-ro");
    let target = dir.path().join("a.txt");
    fs::write(&target, b"old").unwrap();
    let mut perms = fs::metadata(&target).unwrap().permissions();
    perms.set_mode(0o444);
    fs::set_permissions(&target, perms).unwrap();
    land(&target, b"new").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"new");
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o444
    );
}

#[test]
fn a_hard_link_is_written_in_place() {
    let dir = TempDir::new("fiber-land-link");
    let outside = TempDir::new("fiber-land-link-out");
    let primary = dir.path().join("a.txt");
    let other = outside.path().join("b.txt");
    fs::write(&primary, b"old").unwrap();
    fs::hard_link(&primary, &other).unwrap();
    let inode = fs::metadata(&primary).unwrap().ino();
    land(&primary, b"new").unwrap();
    assert_eq!(fs::read(&primary).unwrap(), b"new");
    assert_eq!(fs::read(&other).unwrap(), b"new");
    assert_eq!(fs::metadata(&primary).unwrap().ino(), inode);
    assert!(fiber_temps(dir.path()).is_empty());
}

#[test]
fn missing_parents_are_created() {
    let dir = TempDir::new("fiber-land-parents");
    let target = dir.path().join("a").join("b").join("c.txt");
    land(&target, b"hi\n").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"hi\n");
    assert!(fiber_temps(&dir.path().join("a").join("b")).is_empty());
}

#[test]
fn the_temp_name_sits_beside_the_target() {
    let target = std::path::Path::new("/ws/dir/foo.txt");
    let got = temporary_name(target, process::id(), 7);
    assert_eq!(
        got,
        std::path::PathBuf::from(format!("/ws/dir/.foo.txt.fiber-{}-7.tmp", process::id()))
    );
}

#[test]
fn line_endings_and_the_byte_order_mark_follow_the_existing_file() {
    assert_eq!(ending_of(b"a\r\nb\n"), Ending::Crlf);
    assert_eq!(ending_of(b"a\nb\r\n"), Ending::Lf);
    assert_eq!(ending_of(b"no newline"), Ending::Lf);
    assert_eq!(ending_of(b"\n"), Ending::Lf);

    let existing = b"\xEF\xBB\xBFa\r\nb\r\n";
    assert_eq!(
        shape_replacement(existing, "a\nc\n"),
        b"\xEF\xBB\xBFa\r\nc\r\n"
    );
    assert_eq!(
        shape_replacement(existing, "\u{feff}a\r\nc"),
        b"\xEF\xBB\xBFa\r\nc"
    );
    assert_eq!(shape_replacement(b"a\nb\n", "\u{feff}a\nc\n"), b"a\nc\n");
    assert_eq!(shape_replacement(b"a\n", "b\r\nc\n"), b"b\nc\n");
}

#[test]
fn a_lone_carriage_return_is_kept() {
    assert_eq!(shape_replacement(b"a\nb\n", "x\ry\n"), b"x\ry\n");
    assert_eq!(shape_replacement(b"a\r\nb\r\n", "x\ry\n"), b"x\ry\r\n");
}

#[test]
fn a_relative_target_keeps_the_temp_name_relative() {
    let got = temporary_name(std::path::Path::new("foo.txt"), 3, 7);
    assert_eq!(got, std::path::PathBuf::from(".foo.txt.fiber-3-7.tmp"));
}

#[test]
fn an_unsearchable_directory_takes_no_temp_name() {
    let dir = TempDir::new("fiber-land-unsearch");
    let locked = dir.path().join("locked");
    fs::create_dir(&locked).unwrap();
    fakes::set_mode(&locked, 0o000);
    let before = TEMP_SEQ.load(Ordering::Relaxed);
    let err = land(&locked.join("a.txt"), b"hi").unwrap_err();
    let after = TEMP_SEQ.load(Ordering::Relaxed);
    fakes::set_mode(&locked, 0o755);
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(after, before);
    assert!(fiber_temps(&locked).is_empty());
}

#[test]
fn a_read_only_directory_returns_the_permission_error() {
    let dir = TempDir::new("fiber-land-rodir");
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    fakes::set_mode(&sub, 0o555);
    let before = TEMP_SEQ.load(Ordering::Relaxed);
    let err = land(&sub.join("a.txt"), b"hi\n").unwrap_err();
    let after = TEMP_SEQ.load(Ordering::Relaxed);
    fakes::set_mode(&sub, 0o755);
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(after, before + 1);
    assert!(fiber_temps(&sub).is_empty());
}

#[test]
fn an_existing_temp_name_is_skipped() {
    let dir = TempDir::new("fiber-land-collide");
    let target = dir.path().join("a.txt");
    let n = TEMP_SEQ.load(Ordering::Relaxed);
    let blocker = temporary_name(&target, process::id(), n);
    fs::write(&blocker, b"keep").unwrap();
    land(&target, b"hi\n").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"hi\n");
    assert_eq!(fs::read(&blocker).unwrap(), b"keep");
    assert_eq!(fiber_temps(dir.path()).len(), 1);
}

#[test]
fn a_parent_that_is_a_file_creates_nothing() {
    let dir = TempDir::new("fiber-land-parent-file");
    let parent = dir.path().join("f");
    fs::write(&parent, b"x").unwrap();
    assert!(land(&parent.join("child"), b"nope").is_err());
    assert_eq!(fs::read(&parent).unwrap(), b"x");
    assert!(fiber_temps(dir.path()).is_empty());
}
