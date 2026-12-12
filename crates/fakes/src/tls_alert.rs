//! A local origin that fails every TLS handshake with a fatal alert, for a
//! client's TLS-failure path (`docs/testing/fakes.md`, "Fakes").
//!
//! The origin reads the client's hello before it writes, and after the alert
//! it waits for the client to close: an origin that wrote and dropped with
//! unread bytes on its socket could reset the connection and lose the alert.
//! It has no deadline of its own (`docs/testing.md`, "Waits and timeouts");
//! the caller's deadlines on [`TlsAlertOrigin::await_alert`] and
//! [`TlsAlertOrigin::finish`] name a failure.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use crate::deadline::Deadline;

/// A TLS alert record: fatal, `handshake_failure`. ureq's Rustls connector
/// wraps it in an I/O error.
const ALERT: [u8; 7] = [0x15, 0x03, 0x03, 0x00, 0x02, 0x02, 0x28];

/// A loopback origin that answers its one connection with [`ALERT`].
pub struct TlsAlertOrigin {
    addr: SocketAddr,
    alerted: Receiver<()>,
    thread: JoinHandle<()>,
}

impl TlsAlertOrigin {
    /// Binds an ephemeral loopback port and starts the origin thread. The
    /// port accepts connections when this returns.
    pub fn start() -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let addr = listener.local_addr()?;
        let (sent, alerted) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("fake-tls-alert-origin".to_owned())
            .spawn(move || serve(&listener, &sent))?;
        Ok(Self {
            addr,
            alerted,
            thread,
        })
    }

    /// The address the origin listens on, `127.0.0.1:<port>`.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The origin's URL, `https://127.0.0.1:<port>/`.
    pub fn url(&self) -> String {
        format!("https://{}/", self.addr)
    }

    /// Waits, at most what remains of `deadline`, for the origin to have
    /// written the alert. True once it has; false at the deadline.
    pub fn await_alert(&self, deadline: Deadline) -> bool {
        deadline.recv(&self.alerted).is_ok()
    }

    /// Joins the origin thread within `deadline`; a thread that does not end
    /// fails the test naming the origin. The thread ends when the client
    /// closes its connection.
    pub fn finish(self, deadline: Deadline) {
        let Self { thread, .. } = self;
        match crate::within("the TLS alert origin to end", deadline, move || {
            thread.join()
        }) {
            Ok(()) | Err(_) => {}
        }
    }
}

/// Accepts one connection, reads once (the hello), writes the alert, signals
/// that it is written, then reads until the client closes.
fn serve(listener: &TcpListener, sent: &Sender<()>) {
    let Ok((mut stream, _)) = listener.accept() else {
        return;
    };
    let mut hello = [0_u8; 4096];
    if !matches!(stream.read(&mut hello), Ok(read) if read > 0) {
        return;
    }
    if stream.write_all(&ALERT).is_err() {
        return;
    }
    match sent.send(()) {
        Ok(()) | Err(_) => {}
    }
    let mut rest = [0_u8; 4096];
    while matches!(stream.read(&mut rest), Ok(read) if read > 0) {}
}

#[cfg(test)]
#[path = "tls_alert_tests.rs"]
mod tests;
