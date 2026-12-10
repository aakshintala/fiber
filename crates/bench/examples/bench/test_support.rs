#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failure is the test's"
)]

use std::process::Stdio;

use crate::pty::Terminal;
use crate::run::{Proc, System};

/// A terminal around `sleep` on a fresh pty, with a second slave handle for
/// drawing: the child ignores its input, and whatever the test draws on
/// `drawer` reaches the screen like a child drawing. The slave keeps echo
/// but not `ECHOCTL`, so Esc echoes literally instead of as `^[`.
pub(crate) fn loopback() -> (Terminal, std::fs::File) {
    let (main, name) = fakes::pty::open().expect("opening a pty for the test");
    let slave = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&name)
        .expect("opening the pty slave for the test");
    let mut modes = rustix::termios::tcgetattr(&slave).expect("reading the pty flags");
    modes
        .local_modes
        .remove(rustix::termios::LocalModes::ECHOCTL);
    rustix::termios::tcsetattr(&slave, rustix::termios::OptionalActions::Now, &modes)
        .expect("clearing ECHOCTL on the pty");
    let drawer = std::fs::OpenOptions::new()
        .write(true)
        .open(&name)
        .expect("opening the pty drawer for the test");
    let side = || {
        slave
            .try_clone()
            .map(Stdio::from)
            .expect("cloning the pty slave for the test")
    };
    let mut command = std::process::Command::new("sleep");
    command
        .arg("30")
        .stdin(side())
        .stdout(side())
        .stderr(side());
    let proc = Proc::spawn(&mut command, &System).expect("spawning sleep for the test");
    (
        Terminal::watch(proc, main, 60, 12).expect("watching the pty for the test"),
        drawer,
    )
}

/// Send one scripted request to the test provider and return its raw response.
pub(crate) fn provider_reply(home: &crate::home::Home, input: &str) -> Vec<u8> {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};

    let url = home.server().url();
    let address: SocketAddr = url
        .strip_prefix("http://")
        .expect("the provider URL is HTTP")
        .parse()
        .expect("the provider URL has a socket address");
    let within = fakes::MUST_SUCCEED_WITHIN;
    let mut stream = TcpStream::connect_timeout(&address, within).expect("the provider connects");
    stream
        .set_read_timeout(Some(within))
        .expect("the provider read has a deadline");
    stream
        .set_write_timeout(Some(within))
        .expect("the provider write has a deadline");
    let body = serde_json::json!({
        "input": [{"role": "user", "content": input}]
    })
    .to_string();
    write!(
        stream,
        "POST /v1/responses HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .expect("the provider request is sent");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .expect("the provider response completes");
    response
}
