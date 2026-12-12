//! The hub's socket at `run/hub` (`docs/state.md`, "What each part holds"): the single-hub
//! lock on `run/`, stale-socket removal, and the 0600 bind.
//!
//! [`lock`] opens `run/` (created 0700 if missing) as a `File` and takes an
//! exclusive, non-blocking lock, which the hub keeps for its lifetime.
//! Failing to get it means another hub is starting or running, so a hub a
//! client started exits 0 at once, writing nothing; an installed hub takes
//! the lock with [`lock_wait`] instead, which blocks until it is free. With the lock held, the hub opens its
//! diagnostic log and reads its configuration, then [`bind`] checks that
//! `run/hub` fits the platform's socket path, removes any `run/hub` that is
//! not a live socket, and binds `run/hub` mode 0600. The lock, not the
//! connect probe, decides the race.

use std::fs::{self, File, Permissions, TryLockError};
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use crate::StartError;

/// The longest socket path the platform binds: `sun_path` less its
/// terminating byte (`docs/state.md`, "What each part holds").
pub(crate) const SOCKET_PATH_MAX: usize = if cfg!(target_os = "macos") { 103 } else { 107 };

/// The single-hub lock on `run/`. Only its holder writes `logs/hub.log`,
/// binds `run/hub` or removes it.
pub(crate) struct Lock {
    _file: File,
}

/// `run/hub`, bound by the lock's holder. `dev` and `ino` identify the
/// bound socket, so [`Held::stop`] removes it only while the path is still
/// this hub's socket.
pub(crate) struct Bound {
    listener: UnixListener,
    socket: PathBuf,
    dev: u64,
    ino: u64,
}

/// The hub's hold on `run/`: the lock, the bound socket, and its path.
pub(crate) struct Held {
    _lock: Lock,
    pub(crate) listener: UnixListener,
    pub(crate) socket: PathBuf,
    dev: u64,
    ino: u64,
    /// The installed hub's websocket port, bound after `run/hub`.
    pub(crate) port: Option<crate::port::Listener>,
}

impl Held {
    pub(crate) fn new(lock: Lock, bound: Bound) -> Self {
        Self {
            _lock: lock,
            listener: bound.listener,
            socket: bound.socket,
            dev: bound.dev,
            ino: bound.ino,
            port: None,
        }
    }

    /// Holds the installed hub's bound websocket port.
    pub(crate) fn with_port(self, listener: crate::port::Listener) -> Self {
        Self {
            port: Some(listener),
            ..self
        }
    }

    /// Removes `run/hub` while still holding the lock, but only while the
    /// path is still this hub's socket: `run/` may have been removed and
    /// recreated while this hub lived, and another hub may serve at the path
    /// now. On a mismatch, or when the path is gone, the socket is left alone.
    pub(crate) fn stop(self) {
        drop(self.listener);
        let own = fs::metadata(&self.socket)
            .is_ok_and(|meta| meta.dev() == self.dev && meta.ino() == self.ino);
        if own {
            fs::remove_file(&self.socket).unwrap_or(());
        }
    }
}

/// Creates `run/` and locks it. `None` means another hub is starting or
/// running: exit 0 at once, writing nothing.
pub(crate) fn lock(home: &Path) -> Result<Option<Lock>, StartError> {
    let (run, file) = open_run(home)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(Lock { _file: file })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(source)) => Err(refused(&run, source)),
    }
}

/// Creates `run/` and blocks until its lock is free, then takes it: an
/// installed hub waits for a hub a client started to exit for idleness.
/// While it waits it holds no socket and writes nothing.
pub(crate) fn lock_wait(home: &Path) -> Result<Lock, StartError> {
    let (run, file) = open_run(home)?;
    file.lock().map_err(|e| refused(&run, e))?;
    Ok(Lock { _file: file })
}

/// Creates `run/` 0700 when missing and opens it for locking.
fn open_run(home: &Path) -> Result<(PathBuf, File), StartError> {
    let run = home.join("run");
    support::private_fs::create_private_dir(&run).map_err(|error| refused(&run, error))?;
    support::private_fs::ensure_owned_by_me(&run).map_err(|error| refused(&run, error))?;
    support::private_fs::normalize_private_dir(&run).map_err(|error| refused(&run, error))?;
    let file = File::open(&run).map_err(|e| refused(&run, e))?;
    Ok((run, file))
}

/// Binds `run/hub` for the holder of `_lock`. `None` means something live
/// already answers there, binding nothing. A failure leaves no
/// socket this call bound.
pub(crate) fn bind(_lock: &Lock, home: &Path) -> Result<Option<Bound>, StartError> {
    let socket = home.join("run").join("hub");
    if socket.as_os_str().len() > SOCKET_PATH_MAX {
        return Err(StartError::HomeTooLong {
            max: SOCKET_PATH_MAX,
        });
    }
    match UnixStream::connect(&socket) {
        Ok(_) => return Ok(None),
        Err(error) if replaceable(&socket, &error) => remove_socket(&socket),
        Err(error) => return Err(refused(&socket, error)),
    }
    let listener = UnixListener::bind(&socket).map_err(|e| refused(&socket, e))?;
    if let Err(e) = fs::set_permissions(&socket, Permissions::from_mode(0o600)) {
        drop(listener);
        remove_socket(&socket);
        return Err(refused(&socket, e));
    }
    let (dev, ino) = match fs::metadata(&socket) {
        Ok(meta) => (meta.dev(), meta.ino()),
        Err(e) => {
            drop(listener);
            remove_socket(&socket);
            return Err(refused(&socket, e));
        }
    };
    Ok(Some(Bound {
        listener,
        socket,
        dev,
        ino,
    }))
}

/// Binds `127.0.0.1:<port>` for an installed hub's websockets, and no
/// other address (`docs/invocation.md`, "The hub"). A port of 0 lets the
/// operating system pick.
pub(crate) fn bind_port(port: u16) -> io::Result<TcpListener> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port))
}

/// Whether nothing live can hide behind `socket`, whose connect failed
/// with `error`: a refusal, a missing path, or a regular file. A symlink,
/// or a path whose type cannot be read, may lead to a live session.
fn replaceable(socket: &Path, error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
    ) || fs::symlink_metadata(socket).is_ok_and(|meta| meta.file_type().is_file())
}

fn remove_socket(socket: &Path) {
    // Nothing there is the usual case.
    fs::remove_file(socket).unwrap_or(());
}

fn refused(path: &Path, source: io::Error) -> StartError {
    StartError::Io {
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
#[path = "listen_tests.rs"]
mod tests;
