//! The pinned-directory primitives: no-follow opens, descriptor-relative
//! removal and the replacement of a file by a new one. Unix only: the tests
//! plant symlinks and FIFOs.
#![cfg(unix)]

use std::ffi::{OsStr, OsString};
use std::io::{self, Read as _};
use std::os::fd::{AsFd as _, OwnedFd};
use std::os::unix::ffi::OsStringExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use super::{
    NameKind, Site, fill, gap, kind_at, list, make_dir_at, make_symlink_at, mode_of, open_dir_at,
    open_file_at, open_parent, read_link_at, remove_at, replace_file_at, set_mode,
};

/// A descriptor for `dir` itself, opened as the parent of a name in it.
fn pin(dir: &Path) -> OwnedFd {
    open_parent(&dir.join("name"), false)
        .expect("the directory opens")
        .0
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

/// The mode bits of `path`, without following a link.
fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path)
        .expect("path exists")
        .permissions()
        .mode()
        & 0o7777
}

#[test]
fn open_parent_follows_an_alias_in_the_existing_prefix_and_returns_the_final_name() {
    let root = fakes::TempDir::new("fiber-pinned-alias");
    let real = root.path().join("real");
    std::fs::create_dir(&real).expect("real dir");
    std::fs::write(real.join("file"), b"x").expect("file");
    let alias = root.path().join("alias");
    std::os::unix::fs::symlink(&real, &alias).expect("alias");

    let (dir, name) = open_parent(&alias.join("file"), false).expect("the alias resolves");

    assert_eq!(name, OsString::from("file"));
    assert_eq!(
        kind_at(dir.as_fd(), &name).expect("name is there"),
        NameKind::File,
        "the descriptor is the aliased directory"
    );
}

#[test]
fn open_parent_refuses_a_path_with_no_final_component() {
    let error = open_parent(Path::new("/"), false).expect_err("the root has no name");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
}

#[test]
fn open_parent_of_a_missing_parent_is_not_found_unless_it_creates() {
    let root = fakes::TempDir::new("fiber-pinned-missing");
    let path = root.path().join("a/b/file");

    let error = open_parent(&path, false).expect_err("the parent is missing");
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    assert!(!root.path().join("a").exists(), "nothing is created");

    let (dir, name) = open_parent(&path, true).expect("the ancestors are made");
    assert_eq!(name, OsString::from("file"));
    assert!(root.path().join("a/b").is_dir(), "both ancestors exist");
    assert_eq!(
        list(dir.as_fd()).expect("lists"),
        Vec::<OsString>::new(),
        "the descriptor is the new innermost directory"
    );
}

#[test]
fn open_parent_creating_never_follows_a_link_planted_where_an_ancestor_would_be() {
    let root = fakes::TempDir::new("fiber-pinned-create-link");
    let outside = root.path().join("outside");
    std::fs::create_dir(&outside).expect("outside dir");
    std::os::unix::fs::symlink(root.path().join("nowhere"), root.path().join("planted"))
        .expect("dangling link");

    let error = open_parent(&root.path().join("planted/inner/file"), true)
        .expect_err("a link where a directory belongs fails the walk");

    assert_ne!(error.kind(), std::io::ErrorKind::NotFound, "{error}");
    assert!(
        !root.path().join("nowhere").exists(),
        "the link's target is never created"
    );
    assert!(listing(&outside).is_empty());
}

#[test]
fn a_no_follow_open_refuses_a_link_and_a_non_directory_and_reports_a_missing_name() {
    let root = fakes::TempDir::new("fiber-pinned-nofollow");
    let real = root.path().join("real");
    std::fs::create_dir(&real).expect("real dir");
    std::fs::write(root.path().join("file"), b"x").expect("file");
    std::os::unix::fs::symlink(&real, root.path().join("dirlink")).expect("dir link");
    std::os::unix::fs::symlink(root.path().join("file"), root.path().join("filelink"))
        .expect("file link");
    let dir = pin(root.path());

    let through_link = open_dir_at(dir.as_fd(), OsStr::new("dirlink"), None)
        .expect_err("a link to a directory is not entered");
    assert!(
        [rustix::io::Errno::LOOP, rustix::io::Errno::NOTDIR]
            .map(rustix::io::Errno::raw_os_error)
            .contains(&through_link.raw_os_error().unwrap_or(0)),
        "a link is refused, got {through_link}"
    );
    let not_dir =
        open_dir_at(dir.as_fd(), OsStr::new("file"), None).expect_err("a file is not a directory");
    assert_eq!(
        not_dir.raw_os_error(),
        Some(rustix::io::Errno::NOTDIR.raw_os_error())
    );
    let missing = open_dir_at(dir.as_fd(), OsStr::new("absent"), None).expect_err("absent");
    assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);

    let file_link = open_file_at(dir.as_fd(), OsStr::new("filelink"))
        .expect_err("a link to a file is not read");
    assert_eq!(
        file_link.raw_os_error(),
        Some(rustix::io::Errno::LOOP.raw_os_error())
    );
    let dir_as_file = open_file_at(dir.as_fd(), OsStr::new("real"))
        .expect_err("a directory is not a regular file");
    assert_ne!(dir_as_file.kind(), std::io::ErrorKind::NotFound);
    let absent = open_file_at(dir.as_fd(), OsStr::new("absent")).expect_err("absent");
    assert_eq!(absent.kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn open_file_at_reads_a_regular_file_and_rejects_a_fifo_without_blocking() {
    let root = fakes::TempDir::new("fiber-pinned-fifo");
    std::fs::write(root.path().join("file"), b"bytes").expect("file");
    fakes::fifo(root.path().join("pipe"));
    let dir = pin(root.path());

    let mut text = String::new();
    open_file_at(dir.as_fd(), OsStr::new("file"))
        .expect("a regular file opens")
        .read_to_string(&mut text)
        .expect("reads");
    assert_eq!(text, "bytes");

    let error = open_file_at(dir.as_fd(), OsStr::new("pipe")).expect_err("a FIFO is refused");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("not a regular file"), "{error}");
}

#[test]
fn kind_at_tells_each_kind_apart_without_following_a_link() {
    let root = fakes::TempDir::new("fiber-pinned-kind");
    std::fs::write(root.path().join("file"), b"x").expect("file");
    std::fs::create_dir(root.path().join("dir")).expect("dir");
    std::os::unix::fs::symlink(root.path().join("dir"), root.path().join("link")).expect("link");
    fakes::fifo(root.path().join("pipe"));
    let dir = pin(root.path());
    let kind = |name: &str| kind_at(dir.as_fd(), OsStr::new(name));

    assert_eq!(kind("file").expect("file"), NameKind::File);
    assert_eq!(kind("dir").expect("dir"), NameKind::Dir);
    assert_eq!(kind("link").expect("link"), NameKind::Symlink);
    assert_eq!(kind("pipe").expect("pipe"), NameKind::Other);
    assert_eq!(
        kind("absent").expect_err("absent").kind(),
        std::io::ErrorKind::NotFound
    );
}

#[test]
fn list_returns_names_without_dots() {
    let root = fakes::TempDir::new("fiber-pinned-list");
    std::fs::write(root.path().join("plain"), b"x").expect("plain file");
    let dir = pin(root.path());

    let names = list(dir.as_fd()).expect("lists");
    let again = list(dir.as_fd()).expect("lists again");

    assert_eq!(names, vec![OsString::from("plain")]);
    assert_eq!(again, names, "a second listing starts from the beginning");
}

#[cfg(target_os = "linux")]
#[test]
fn list_returns_non_utf8_names_raw() {
    let root = fakes::TempDir::new("fiber-pinned-list-raw");
    // Linux only: macOS rejects non-UTF-8 file names (EILSEQ).
    let raw = OsString::from_vec(b"raw-\xff-name".to_vec());
    std::fs::write(root.path().join(&raw), b"x").expect("raw file");
    std::fs::write(root.path().join("plain"), b"x").expect("plain file");
    let dir = pin(root.path());

    let mut names = list(dir.as_fd()).expect("lists");
    names.sort();
    let mut again = list(dir.as_fd()).expect("lists again");
    again.sort();

    assert_eq!(names, vec![OsString::from("plain"), raw]);
    assert_eq!(again, names, "a second listing starts from the beginning");
}

#[test]
fn read_link_at_returns_the_raw_target_and_make_symlink_at_writes_it() {
    let root = fakes::TempDir::new("fiber-pinned-readlink");
    let dir = pin(root.path());
    let target = OsString::from_vec(b"../t\xfe/arget".to_vec());

    make_symlink_at(dir.as_fd(), OsStr::new("link"), &target).expect("link made");

    assert_eq!(
        read_link_at(dir.as_fd(), OsStr::new("link")).expect("link reads"),
        target
    );
    assert_eq!(
        read_link_at(dir.as_fd(), OsStr::new("absent"))
            .expect_err("absent")
            .kind(),
        std::io::ErrorKind::NotFound
    );
}

#[test]
fn make_dir_at_makes_a_directory_for_its_owner_alone() {
    let root = fakes::TempDir::new("fiber-pinned-mkdir");
    let dir = pin(root.path());

    make_dir_at(dir.as_fd(), OsStr::new("made")).expect("dir made");

    assert!(root.path().join("made").is_dir());
    assert_eq!(mode(&root.path().join("made")), 0o700);
    assert!(
        make_dir_at(dir.as_fd(), OsStr::new("made")).is_err(),
        "an existing name is refused"
    );
}

#[test]
fn remove_at_removes_a_tree_with_a_link_to_outside_and_leaves_the_outside_alone() {
    let root = fakes::TempDir::new("fiber-pinned-remove");
    let outside = root.path().join("outside");
    std::fs::create_dir(&outside).expect("outside dir");
    std::fs::write(outside.join("keep"), b"keep").expect("outside file");
    let tree = root.path().join("tree");
    std::fs::create_dir_all(tree.join("deep/er")).expect("tree");
    std::fs::write(tree.join("deep/er/file"), b"x").expect("file");
    std::os::unix::fs::symlink(&outside, tree.join("deep/link")).expect("link out");
    let dir = pin(root.path());

    remove_at(dir.as_fd(), OsStr::new("tree")).expect("tree removed");

    assert!(!tree.exists(), "the tree is gone");
    assert_eq!(
        std::fs::read(outside.join("keep")).expect("outside file survives"),
        b"keep"
    );
}

#[test]
fn remove_at_unlinks_a_file_and_a_link_and_treats_an_absent_name_as_done() {
    let root = fakes::TempDir::new("fiber-pinned-remove-leaf");
    std::fs::write(root.path().join("file"), b"x").expect("file");
    std::os::unix::fs::symlink("file", root.path().join("link")).expect("link");
    let dir = pin(root.path());

    remove_at(dir.as_fd(), OsStr::new("link")).expect("link removed");
    remove_at(dir.as_fd(), OsStr::new("file")).expect("file removed");
    remove_at(dir.as_fd(), OsStr::new("absent")).expect("absent is done");

    assert!(listing(root.path()).is_empty());
}

#[test]
fn replace_file_at_over_a_link_replaces_the_link_and_leaves_its_target_alone() {
    let root = fakes::TempDir::new("fiber-pinned-replace-link");
    let victim = root.path().join("victim");
    std::fs::write(&victim, b"victim").expect("victim");
    std::os::unix::fs::symlink(&victim, root.path().join("name")).expect("link");
    let dir = pin(root.path());

    replace_file_at(dir.as_fd(), OsStr::new("name"), b"new", 0o600).expect("replaced");

    let meta = std::fs::symlink_metadata(root.path().join("name")).expect("name exists");
    assert!(meta.file_type().is_file(), "the link is gone");
    assert_eq!(
        std::fs::read(root.path().join("name")).expect("reads"),
        b"new"
    );
    assert_eq!(std::fs::read(&victim).expect("victim reads"), b"victim");
}

#[test]
fn replace_file_at_clears_a_directory_holding_the_name() {
    let root = fakes::TempDir::new("fiber-pinned-replace-dir");
    std::fs::create_dir_all(root.path().join("name/sub")).expect("tree");
    std::fs::write(root.path().join("name/sub/file"), b"x").expect("file");
    let dir = pin(root.path());

    replace_file_at(dir.as_fd(), OsStr::new("name"), b"new", 0o600).expect("replaced");

    assert_eq!(
        std::fs::read(root.path().join("name")).expect("reads"),
        b"new"
    );
}

#[test]
fn replace_file_at_applies_the_recorded_mode_whatever_the_umask() {
    let root = fakes::TempDir::new("fiber-pinned-replace-mode");
    let dir = pin(root.path());
    // 0o777 loses bits to any umask that bites; 0o4751 has a bit above 0o777;
    // 0o100640 carries file-type bits the mask drops.
    for (recorded, expected) in [
        (0o777, 0o777),
        (0o640, 0o640),
        (0o4751, 0o4751),
        (0o100_640, 0o640),
    ] {
        replace_file_at(dir.as_fd(), OsStr::new("name"), b"x", recorded).expect("replaced");
        assert_eq!(
            mode(&root.path().join("name")),
            expected,
            "recorded {recorded:o}"
        );
    }
}

#[test]
fn replace_file_at_leaves_no_temporary_name_after_success() {
    let root = fakes::TempDir::new("fiber-pinned-replace-clean");
    let dir = pin(root.path());

    replace_file_at(dir.as_fd(), OsStr::new("name"), b"x", 0o600).expect("replaced");

    assert_eq!(listing(root.path()), vec![OsString::from("name")]);
}

#[test]
fn a_replacement_that_meets_a_directory_planted_after_the_clear_fails_and_leaves_no_temporary() {
    let root = fakes::TempDir::new("fiber-pinned-replace-planted");
    let planted = root.path().join("name");
    let target = planted.clone();
    let _armed = gap::arm(Site::RestoreReplace, move |_| {
        std::fs::create_dir(&target).expect("directory planted");
    });
    let dir = pin(root.path());

    let result = replace_file_at(dir.as_fd(), OsStr::new("name"), b"x", 0o600);

    assert!(result.is_err(), "the planted directory wins");
    assert_eq!(
        listing(root.path()),
        vec![OsString::from("name")],
        "no temporary name is left"
    );
    assert!(planted.is_dir(), "the planted directory is untouched");
}

#[test]
fn a_replacement_leaves_the_old_file_in_place_until_the_new_one_lands() {
    let root = fakes::TempDir::new("fiber-pinned-replace-atomic");
    let name = root.path().join("name");
    std::fs::write(&name, b"old").expect("old file");
    let seen = std::rc::Rc::new(std::cell::RefCell::new(None));
    let (watched, record) = (name.clone(), std::rc::Rc::clone(&seen));
    let _armed = gap::arm(Site::RestoreReplace, move |_| {
        *record.borrow_mut() = Some(std::fs::read(&watched));
    });
    let dir = pin(root.path());

    replace_file_at(dir.as_fd(), OsStr::new("name"), b"new", 0o600).expect("replaced");

    let seen = seen.borrow_mut().take().expect("the gap was reached");
    assert_eq!(seen.expect("the name is never absent"), b"old");
    assert_eq!(std::fs::read(&name).expect("reads"), b"new");
}

#[test]
fn a_name_planted_where_the_old_file_was_is_replaced_not_a_failure() {
    let root = fakes::TempDir::new("fiber-pinned-replace-plant-name");
    let name = root.path().join("name");
    std::fs::write(&name, b"old").expect("old file");
    let target = name.clone();
    let _armed = gap::arm(Site::RestoreReplace, move |_| {
        std::fs::remove_file(&target).expect("old file removed");
        std::fs::write(&target, b"planted").expect("name planted");
    });
    let dir = pin(root.path());

    replace_file_at(dir.as_fd(), OsStr::new("name"), b"new", 0o600).expect("replaced");

    assert_eq!(std::fs::read(&name).expect("reads"), b"new");
    assert_eq!(listing(root.path()), vec![OsString::from("name")]);
}

/// The path of the temporary file the replacement built in `dir`.
fn temporary(dir: &Path) -> PathBuf {
    let temp = listing(dir)
        .into_iter()
        .find(|entry| entry.to_string_lossy().starts_with(".fiber-restore-"))
        .expect("the temporary file exists");
    dir.join(temp)
}

/// A temporary name swapped for another file before the rename: the name
/// ends up holding the file built here, or the replacement fails.
fn swap_temp_for_a_file(root: &fakes::TempDir) -> io::Result<()> {
    let dir_path = root.path().to_path_buf();
    let _armed = gap::arm(Site::RestoreReplace, move |_| {
        let temp = temporary(&dir_path);
        std::fs::remove_file(&temp).expect("temporary removed");
        std::fs::write(&temp, b"attacker").expect("temporary swapped");
    });
    let dir = pin(root.path());
    replace_file_at(dir.as_fd(), OsStr::new("name"), b"new", 0o600)
}

#[cfg(target_os = "linux")]
#[test]
fn a_temporary_name_swapped_before_the_rename_is_recovered_from() {
    let root = fakes::TempDir::new("fiber-pinned-replace-swap-temp");

    swap_temp_for_a_file(&root).expect("replaced");

    assert_eq!(
        std::fs::read(root.path().join("name")).expect("reads"),
        b"new"
    );
    assert_eq!(listing(root.path()), vec![OsString::from("name")]);
}

#[cfg(not(target_os = "linux"))]
#[test]
fn a_temporary_name_swapped_before_the_rename_fails_the_replacement() {
    let root = fakes::TempDir::new("fiber-pinned-replace-swap-temp");

    assert!(swap_temp_for_a_file(&root).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn a_temporary_name_swapped_for_a_link_before_the_rename_is_recovered_from() {
    let root = fakes::TempDir::new("fiber-pinned-replace-swap-link");
    let victim = root.path().join("victim");
    std::fs::write(&victim, b"victim").expect("victim");
    let (dir_path, target) = (root.path().to_path_buf(), victim.clone());
    let _armed = gap::arm(Site::RestoreReplace, move |_| {
        let temp = temporary(&dir_path);
        std::fs::remove_file(&temp).expect("temporary removed");
        std::os::unix::fs::symlink(&target, &temp).expect("temporary linked");
    });
    let dir = pin(root.path());

    replace_file_at(dir.as_fd(), OsStr::new("name"), b"new", 0o600).expect("replaced");

    let name = root.path().join("name");
    assert!(
        std::fs::symlink_metadata(&name)
            .expect("name exists")
            .file_type()
            .is_file(),
        "the name holds the file built here, not the link"
    );
    assert_eq!(std::fs::read(&name).expect("reads"), b"new");
    assert_eq!(std::fs::read(&victim).expect("victim reads"), b"victim");
}

#[test]
fn bytes_changed_in_the_temporary_file_before_the_rename_are_put_right() {
    let root = fakes::TempDir::new("fiber-pinned-replace-tamper-bytes");
    let dir_path = root.path().to_path_buf();
    let _armed = gap::arm(Site::RestoreReplace, move |_| {
        let temp = temporary(&dir_path);
        std::fs::write(&temp, b"bad").expect("temporary rewritten");
    });
    let dir = pin(root.path());

    replace_file_at(dir.as_fd(), OsStr::new("name"), b"new", 0o600).expect("replaced");

    assert_eq!(
        std::fs::read(root.path().join("name")).expect("reads"),
        b"new"
    );
}

#[test]
fn bytes_appended_to_the_temporary_file_before_the_rename_are_cut_off() {
    let root = fakes::TempDir::new("fiber-pinned-replace-tamper-append");
    let dir_path = root.path().to_path_buf();
    let _armed = gap::arm(Site::RestoreReplace, move |_| {
        let temp = temporary(&dir_path);
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&temp)
            .expect("temporary opens");
        std::io::Write::write_all(&mut file, b"-extra").expect("temporary extended");
    });
    let dir = pin(root.path());

    replace_file_at(dir.as_fd(), OsStr::new("name"), b"new", 0o600).expect("replaced");

    assert_eq!(
        std::fs::read(root.path().join("name")).expect("reads"),
        b"new"
    );
}

#[test]
fn fill_writes_the_bytes_and_masks_the_mode_to_its_permission_bits() {
    let root = fakes::TempDir::new("fiber-pinned-fill");
    let path = root.path().join("file");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .expect("file created");

    // 0o100640 carries file-type bits that must not reach the mode.
    fill(&file, b"bytes", 0o100_640).expect("filled");

    assert_eq!(std::fs::read(&path).expect("reads"), b"bytes");
    assert_eq!(mode(&path), 0o640);
}

#[test]
fn a_mode_changed_on_the_temporary_file_before_the_rename_is_put_right() {
    let root = fakes::TempDir::new("fiber-pinned-replace-tamper-mode");
    let dir_path = root.path().to_path_buf();
    let _armed = gap::arm(Site::RestoreReplace, move |_| {
        let temp = temporary(&dir_path);
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o777))
            .expect("temporary opened up");
    });
    let dir = pin(root.path());

    replace_file_at(dir.as_fd(), OsStr::new("name"), b"new", 0o640).expect("replaced");

    assert_eq!(mode(&root.path().join("name")), 0o640);
}

#[test]
fn set_mode_and_mode_of_round_trip_the_permission_bits() {
    let root = fakes::TempDir::new("fiber-pinned-set-mode");
    std::fs::create_dir(root.path().join("sub")).expect("sub");
    let dir = pin(root.path());
    let sub = open_dir_at(dir.as_fd(), OsStr::new("sub"), None).expect("sub opens");

    set_mode(sub.as_fd(), 0o100_750).expect("mode set");

    assert_eq!(mode_of(sub.as_fd()).expect("mode reads"), 0o750);
    assert_eq!(mode(&root.path().join("sub")), 0o750);
}

#[cfg(target_os = "linux")]
#[test]
fn open_dir_at_repairs_a_directory_it_cannot_open_only_when_asked() {
    let root = fakes::TempDir::new("fiber-pinned-repair");
    let locked = root.path().join("locked");
    std::fs::create_dir(&locked).expect("dir");
    fakes::set_mode(&locked, 0o000);
    if std::fs::read_dir(&locked).is_ok() {
        // A privileged runner opens the directory anyway: nothing to repair.
        fakes::set_mode(&locked, 0o755);
        return;
    }
    let dir = pin(root.path());

    let refused = open_dir_at(dir.as_fd(), OsStr::new("locked"), None)
        .expect_err("no repair without a recorded mode");
    assert_eq!(
        refused.raw_os_error(),
        Some(rustix::io::Errno::ACCESS.raw_os_error())
    );
    assert_eq!(mode(&locked), 0, "nothing was changed");

    let repaired = open_dir_at(dir.as_fd(), OsStr::new("locked"), Some(0o750))
        .expect("the recorded mode is put back");
    assert_eq!(mode_of(repaired.as_fd()).expect("mode reads"), 0o750);
    assert_eq!(mode(&locked), 0o750);
}

#[cfg(target_os = "linux")]
#[test]
fn a_repair_never_follows_a_link_in_the_directory_name() {
    let root = fakes::TempDir::new("fiber-pinned-repair-link");
    let outside = root.path().join("outside");
    std::fs::create_dir(&outside).expect("outside dir");
    fakes::set_mode(&outside, 0o700);
    std::os::unix::fs::symlink(&outside, root.path().join("name")).expect("link");
    let dir = pin(root.path());

    open_dir_at(dir.as_fd(), OsStr::new("name"), Some(0o755))
        .expect_err("a link is refused even with a repair mode");

    assert_eq!(mode(&outside), 0o700, "the link's target is untouched");
}
