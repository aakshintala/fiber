//! A session's socket at `run/<session_id>` (`docs/state.md`, "What each part holds"):
//! binding it, and telling a live one from a dead process's.

use std::io;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use support::socket::{bind_private, replaceable};

use crate::SessionError;

pub(crate) use support::socket::remove_socket;

/// The longest socket path the platform binds: `sun_path` less its
/// terminating byte (`docs/state.md`, "What each part holds").
pub const SOCKET_PATH_MAX: usize = if cfg!(target_os = "macos") { 103 } else { 107 };

/// Fails with the session's `FIBER_HOME` sentence when `run/<file_name>`
/// under `home` is too long to bind. Sessions and doctor share it, so the
/// report names the same cause a session start would fail with.
pub fn check_socket_path(home: &Path, file_name: &str) -> Result<(), SessionError> {
    let socket = config::run_dir(home).join(file_name);
    if socket.as_os_str().len() > SOCKET_PATH_MAX {
        return Err(SessionError::SocketPathTooLong {
            max: SOCKET_PATH_MAX,
        });
    }
    Ok(())
}

/// Binds the session's socket at `run/<session_id>`, mode 0600 in a 0700
/// directory (`docs/state.md`, "What each part holds"). A socket a connect reaches is
/// live: fail `session_held` and leave it alone; a refusal, a missing path,
/// or a regular file is removed before binding. Any other error
/// may hide a live session, so the path stays and this fails `io_failed`.
pub fn bind(home: &Path, dir: &Path) -> Result<(PathBuf, UnixListener), SessionError> {
    let name = dir.file_name().unwrap_or_default();
    // One length check for every session socket: doctor reuses it, so the
    // report names the same cause a session start would fail with.
    check_socket_path(home, &name.to_string_lossy())?;
    let run = home.join("run");
    let socket = run.join(name);
    support::private_fs::create_private_dir(&run).map_err(|error| io_failed(&run, error))?;
    support::private_fs::ensure_owned_by_me(&run).map_err(|error| io_failed(&run, error))?;
    support::private_fs::normalize_private_dir(&run).map_err(|error| io_failed(&run, error))?;
    match UnixStream::connect(&socket) {
        Ok(_) => {
            return Err(SessionError::SocketHeld {
                socket: socket.clone(),
            });
        }
        Err(error) if replaceable(&socket, &error) => remove_socket(&socket),
        Err(error) => return Err(io_failed(&socket, error)),
    }
    let listener = bind_private(&socket).map_err(|e| io_failed(&socket, e))?;
    Ok((socket, listener))
}

fn io_failed(path: &Path, source: io::Error) -> SessionError {
    SessionError::SocketIo {
        path: path.to_owned(),
        source,
    }
}
