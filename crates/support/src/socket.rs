//! The setup both Unix sockets under `run/` share: the non-blocking client
//! socket, and replacing a dead socket with a private listener.

use std::fs::{self, Permissions};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::Path;

use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::io::{FdFlags, fcntl_setfd};
use rustix::net;

/// A non-blocking, close-on-exec stream socket: Apple has no
/// `SOCK_NONBLOCK`, so blocking is cleared after opening.
pub fn nonblocking_socket() -> io::Result<OwnedFd> {
    let fd = net::socket(net::AddressFamily::UNIX, net::SocketType::STREAM, None)?;
    fcntl_setfl(&fd, fcntl_getfl(&fd)?.union(OFlags::NONBLOCK))?;
    fcntl_setfd(&fd, FdFlags::CLOEXEC)?;
    Ok(fd)
}

/// Whether nothing live can hide behind `socket`, whose connect failed
/// with `error`: a refusal, a missing path, or a regular file. A symlink,
/// or a path whose type cannot be read, may lead to a live session.
pub fn replaceable(socket: &Path, error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
    ) || fs::symlink_metadata(socket).is_ok_and(|meta| meta.file_type().is_file())
}

/// Removes the socket file, if it is there.
pub fn remove_socket(socket: &Path) {
    // Nothing there is the usual case.
    fs::remove_file(socket).unwrap_or(());
}

/// Binds a listener at `socket`, mode 0600. A failure leaves no socket
/// this call bound.
pub fn bind_private(socket: &Path) -> io::Result<UnixListener> {
    let listener = UnixListener::bind(socket)?;
    if let Err(error) = fs::set_permissions(socket, Permissions::from_mode(0o600)) {
        drop(listener);
        remove_socket(socket);
        return Err(error);
    }
    Ok(listener)
}

#[cfg(test)]
#[path = "socket_tests.rs"]
mod tests;
