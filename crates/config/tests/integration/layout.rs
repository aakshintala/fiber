//! The layout of Fiber home: each function names the path its directory
//! lives at under a root named `h`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code"
)]

use std::path::{Path, PathBuf};

use config::{
    crashes_dir, docs_dir, extension_data_dir, extensions_dir, fetch_scratch_dir,
    global_config_file, images_cache_dir, logs_dir, mcp_cache_dir, project_config_file,
    project_data_dir, repository_config_file, run_dir,
};

fn root() -> PathBuf {
    PathBuf::from("/h")
}

#[test]
fn extensions_dir_is_extensions_under_home() {
    assert_eq!(extensions_dir(&root()), Path::new("/h/extensions"));
}

#[test]
fn extension_data_dir_is_data_slug_under_the_layer() {
    assert_eq!(
        extension_data_dir(Path::new("/h"), "acme"),
        PathBuf::from("/h/data/acme")
    );
}

#[test]
fn extension_data_dir_under_a_project_layer_stays_there() {
    assert_eq!(
        extension_data_dir(Path::new("/h/projects/p"), "acme"),
        PathBuf::from("/h/projects/p/data/acme")
    );
}

#[test]
fn project_data_dir_is_project_layer_data_slug() {
    let project = config::ProjectKey::new("proj").unwrap();
    assert_eq!(
        project_data_dir(&root(), &project, "acme"),
        PathBuf::from("/h/projects/proj/data/acme")
    );
}

#[test]
fn mcp_cache_dir_is_cache_mcp() {
    assert_eq!(mcp_cache_dir(&root()), Path::new("/h/cache/mcp"));
}

#[test]
fn images_cache_dir_is_cache_images() {
    assert_eq!(images_cache_dir(&root()), Path::new("/h/cache/images"));
}

#[test]
fn fetch_scratch_dir_is_cache_extension_fetch() {
    assert_eq!(
        fetch_scratch_dir(&root()),
        Path::new("/h/cache/extension-fetch")
    );
}

#[test]
fn crashes_dir_is_crashes_under_home() {
    assert_eq!(crashes_dir(&root()), Path::new("/h/crashes"));
}

#[test]
fn config_files_live_at_their_layout_paths() {
    let project = config::ProjectKey::new("proj").unwrap();
    assert_eq!(global_config_file(&root()), Path::new("/h/config.json"));
    assert_eq!(
        project_config_file(&root(), &project),
        PathBuf::from("/h/projects/proj/config.json")
    );
    assert_eq!(
        repository_config_file(Path::new("/w")),
        PathBuf::from("/w/.fiber/config.json")
    );
}

#[test]
fn logs_dir_is_logs_under_home() {
    assert_eq!(logs_dir(&root()), Path::new("/h/logs"));
}

#[test]
fn docs_dir_is_docs_under_home() {
    assert_eq!(docs_dir(&root()), Path::new("/h/docs"));
}

#[test]
fn run_dir_is_run_under_home() {
    assert_eq!(run_dir(Path::new("/h")), Path::new("/h/run"));
}

#[test]
fn startup_normalizes_extensions_and_each_project_without_following_symlinks() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let root = fakes::TempDir::new("layout-startup-privacy");
    let home = root.path().join("home");
    let extensions = home.join("extensions");
    let protected = home.join("projects/project/protected-paths");
    let outside = root.path().join("outside");
    let outside_protected = outside.join("protected-paths");
    for dir in [&extensions, &protected, &outside_protected] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o775)).unwrap();
    }
    symlink(&outside, home.join("projects/link")).unwrap();
    let changed = config::normalize_startup_tree(&home).unwrap();
    for dir in [&extensions, &protected] {
        assert!(changed.contains(dir));
        assert_eq!(
            std::fs::metadata(dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    assert_eq!(
        std::fs::metadata(outside_protected)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o775
    );
}

#[test]
fn startup_normalizes_extensions_when_projects_is_missing() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = fakes::TempDir::new("layout-startup-no-projects");
    let extensions = root.path().join("extensions");
    std::fs::create_dir(&extensions).unwrap();
    std::fs::set_permissions(&extensions, std::fs::Permissions::from_mode(0o775)).unwrap();

    let changed = config::normalize_startup_tree(root.path()).unwrap();
    assert!(changed.contains(&extensions));
    assert_eq!(
        std::fs::metadata(&extensions).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

#[test]
fn startup_reports_project_metadata_errors_other_than_not_found() {
    let root = fakes::TempDir::new("layout-startup-bad-home");
    let home = root.path().join("file-not-directory");
    std::fs::write(&home, b"not a directory").unwrap();

    let error = config::normalize_startup_tree(&home).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::NotADirectory);
}

#[test]
fn startup_does_not_follow_a_projects_symlink() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = fakes::TempDir::new("startup-projects-symlink");
    let home = root.path().join("home");
    let protected = root.path().join("outside/project/protected-paths");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&protected).unwrap();
    std::fs::set_permissions(&protected, std::fs::Permissions::from_mode(0o775)).unwrap();
    symlink(root.path().join("outside"), home.join("projects")).unwrap();
    let changed = config::normalize_startup_tree(&home).unwrap();
    assert!(!changed.contains(&protected));
    assert_eq!(
        std::fs::metadata(&protected).unwrap().permissions().mode() & 0o777,
        0o775
    );
}

#[test]
fn layout_accessors_create_nothing() {
    let missing = Path::new("/h/no-such-home");
    assert_eq!(logs_dir(missing), Path::new("/h/no-such-home/logs"));
    assert_eq!(docs_dir(missing), Path::new("/h/no-such-home/docs"));
    assert_eq!(crashes_dir(missing), Path::new("/h/no-such-home/crashes"));
    assert!(!missing.exists());
}
