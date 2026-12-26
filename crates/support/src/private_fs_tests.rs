use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::test_support::TempDir;

use super::{
    copy_private, create_private_dir, create_private_file, ensure_owned_by_me,
    normalize_private_dir, write_private_exec, write_private_file,
};

fn normalize_startup_tree(home: &Path) -> std::io::Result<Vec<PathBuf>> {
    super::normalize_startup_tree(
        home,
        [
            home.join("extensions"),
            home.join("projects/project/protected-paths"),
        ],
    )
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn recursive_directories_are_private() {
    let root = TempDir::new("private-fs-dirs");
    let nested = root.path().join("one/two");

    create_private_dir(&nested).unwrap();

    assert_eq!(mode(&nested), 0o700);
    assert_eq!(mode(&root.path().join("one")), 0o700);

    fs::set_permissions(&nested, fs::Permissions::from_mode(0o775)).unwrap();
    create_private_dir(&nested).unwrap();
    assert_eq!(mode(&nested), 0o775);
}

#[test]
fn normalization_only_clears_group_and_other_bits() {
    let root = TempDir::new("private-fs-normalize");
    let directory = root.path().join("state");
    fs::create_dir(&directory).unwrap();

    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!normalize_private_dir(&directory).unwrap());
    assert_eq!(mode(&directory), 0o700);

    fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(normalize_private_dir(&directory).unwrap());
    assert_eq!(mode(&directory), 0o700);
    assert!(!normalize_private_dir(&directory).unwrap());

    fs::set_permissions(&directory, fs::Permissions::from_mode(0o500)).unwrap();
    assert!(!normalize_private_dir(&directory).unwrap());
    assert_eq!(mode(&directory), 0o500);
}

#[test]
fn normalization_does_not_change_a_file() {
    let root = TempDir::new("private-fs-file");
    let file = root.path().join("state");
    fs::write(&file, b"private").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();

    assert!(normalize_private_dir(&file).is_err());
    assert_eq!(mode(&file), 0o640);
}

#[test]
fn ownership_check_accepts_our_directory_and_names_another_owner() {
    let root = TempDir::new("private-fs-owner");
    ensure_owned_by_me(root.path()).unwrap();

    let foreign = Path::new("/");
    let uid = rustix::process::geteuid().as_raw();
    let owner = fs::metadata(foreign).unwrap().uid();
    let result = ensure_owned_by_me(foreign);
    if owner == uid {
        result.unwrap();
    } else {
        let error = result.unwrap_err();
        assert!(error.to_string().contains(&foreign.display().to_string()));
    }
}

#[test]
fn new_files_and_atomic_writes_are_private() {
    let root = TempDir::new("private-fs-files");
    let created = root.path().join("created");
    drop(create_private_file(&created).unwrap());
    assert_eq!(mode(&created), 0o600);

    let written = root.path().join("written");
    write_private_file(&written, b"private bytes").unwrap();
    assert_eq!(fs::read(&written).unwrap(), b"private bytes");
    assert_eq!(mode(&written), 0o600);

    let executable = root.path().join("executable");
    write_private_exec(&executable, b"#!/bin/sh\n").unwrap();
    assert_eq!(mode(&executable), 0o700);
}

#[test]
fn copies_use_private_modes_instead_of_source_modes() {
    let root = TempDir::new("private-fs-copy");
    let ordinary = root.path().join("ordinary-source");
    fs::write(&ordinary, b"ordinary").unwrap();
    fs::set_permissions(&ordinary, fs::Permissions::from_mode(0o644)).unwrap();
    let ordinary_copy = root.path().join("ordinary-copy");
    copy_private(&ordinary, &ordinary_copy).unwrap();
    assert_eq!(fs::read(&ordinary_copy).unwrap(), b"ordinary");
    assert_eq!(mode(&ordinary_copy), 0o600);

    let executable = root.path().join("executable-source");
    fs::write(&executable, b"#!/bin/sh\n").unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    let executable_copy = root.path().join("executable-copy");
    copy_private(&executable, &executable_copy).unwrap();
    assert_eq!(mode(&executable_copy), 0o700);
}

#[test]
fn startup_normalization_propagates_metadata_errors_other_than_not_found() {
    // Root can traverse mode-000 directories, so this fixture cannot deny it access.
    if rustix::process::geteuid().as_raw() == 0 {
        return;
    }
    let root = TempDir::new("private-fs-startup-error");
    let home = root.path().join("home");
    create_private_dir(&home).unwrap();
    struct RestoreMode<'a>(&'a Path);
    impl Drop for RestoreMode<'_> {
        fn drop(&mut self) {
            fs::set_permissions(self.0, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    let _restore = RestoreMode(&home);
    fs::set_permissions(&home, fs::Permissions::from_mode(0o000)).unwrap();

    let error = normalize_startup_tree(&home).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
}

#[test]
fn startup_normalization_rejects_regular_files_unchanged() {
    let root = TempDir::new("private-fs-startup-file");
    let home = root.path().join("home");
    create_private_dir(&home).unwrap();
    let run = home.join("run");
    fs::write(&run, b"leave this file alone").unwrap();
    fs::set_permissions(&run, fs::Permissions::from_mode(0o644)).unwrap();

    let error = normalize_startup_tree(&home).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert_eq!(
        error.to_string(),
        format!("{} is not a directory", run.display())
    );
    assert_eq!(fs::read(&run).unwrap(), b"leave this file alone");
    assert_eq!(mode(&run), 0o644);
}

#[test]
fn startup_normalization_rejects_symlinks_unchanged() {
    let root = TempDir::new("private-fs-startup-link");
    let home = root.path().join("home");
    create_private_dir(&home).unwrap();
    let target = root.path().join("target");
    create_private_dir(&target).unwrap();
    let run = home.join("run");
    std::os::unix::fs::symlink(&target, &run).unwrap();

    let error = normalize_startup_tree(&home).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert_eq!(
        error.to_string(),
        format!("{} is not a directory", run.display())
    );
    assert_eq!(fs::read_link(&run).unwrap(), target);
    assert_eq!(mode(&target), 0o700);
}

#[test]
fn startup_normalizes_extension_and_project_protected_directories() {
    let root = TempDir::new("private-fs-extra-startup");
    let extensions = root.path().join("extensions");
    let protected = root.path().join("projects/project/protected-paths");
    fs::create_dir_all(&extensions).unwrap();
    fs::create_dir_all(&protected).unwrap();
    for dir in [&extensions, &protected] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o775)).unwrap();
    }
    let changed = normalize_startup_tree(root.path()).unwrap();
    for dir in [&extensions, &protected] {
        assert!(changed.contains(dir));
        assert_eq!(mode(dir), 0o700);
    }
}

#[test]
fn startup_normalization_reports_only_existing_directories_that_changed() {
    let root = TempDir::new("private-fs-startup");
    let home = root.path().join("home");
    fs::create_dir(&home).unwrap();
    let run = home.join("run");
    let logs = home.join("logs");
    let devices = home.join("hub/devices");
    let detached = home.join("detached");
    fs::create_dir_all(&detached).unwrap();
    fs::create_dir_all(&run).unwrap();
    fs::create_dir_all(&logs).unwrap();
    fs::create_dir_all(&devices).unwrap();
    for directory in [&home, &run, &logs, &devices, &detached] {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let changed = normalize_startup_tree(&home).unwrap();

    assert_eq!(
        changed,
        vec![
            home.clone(),
            run.clone(),
            logs.clone(),
            devices.clone(),
            detached.clone()
        ]
    );
    for directory in [&home, &run, &logs, &devices, &detached] {
        assert_eq!(mode(directory), 0o700);
    }
    assert!(normalize_startup_tree(&home).unwrap().is_empty());
}
