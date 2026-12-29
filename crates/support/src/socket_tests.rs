use std::io::{self, ErrorKind};
use std::os::unix::fs::PermissionsExt;

use rustix::fs::{OFlags, fcntl_getfl};
use rustix::io::{FdFlags, fcntl_getfd};

use super::*;
use crate::test_support::TempDir;

#[test]
fn a_nonblocking_socket_is_nonblocking_and_close_on_exec() {
    let fd = nonblocking_socket().unwrap();
    assert!(fcntl_getfl(&fd).unwrap().contains(OFlags::NONBLOCK));
    assert!(fcntl_getfd(&fd).unwrap().contains(FdFlags::CLOEXEC));
}

#[test]
fn only_a_path_with_nothing_live_behind_it_is_replaceable() {
    let temp = TempDir::new("socket-replaceable");
    let path = temp.path().join("s");
    let other = io::Error::from(ErrorKind::PermissionDenied);
    assert!(replaceable(&path, &ErrorKind::NotFound.into()));
    assert!(replaceable(&path, &ErrorKind::ConnectionRefused.into()));
    assert!(!replaceable(&path, &other));
    std::os::unix::fs::symlink(&path, &path).unwrap();
    assert!(!replaceable(&path, &other));
    remove_socket(&path);
    assert!(fs::symlink_metadata(&path).is_err());
    fs::write(&path, b"").unwrap();
    assert!(replaceable(&path, &other));
}

#[test]
fn a_bound_socket_is_private() {
    let temp = TempDir::new("socket-bind");
    let path = temp.path().join("s");
    let _listener = bind_private(&path).unwrap();
    let mode = fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}
