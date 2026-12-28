//! The hub's end of the websocket frames (`docs/invocation.md`, "What the
//! hub speaks"): masked client frames in, unmasked server frames out, over
//! `support::websocket`.

use std::io::BufRead;

use support::websocket::{self, Sender};

/// The largest pre-authentication message, in payload bytes summed over
/// fragments: past it the hub closes 1009. Authenticated messages use the
/// same 64 MiB cap as `support::framing::MAX_LINE`.
pub(crate) const FIRST_MESSAGE_MAX: usize = 65_536;

/// What one [`Reader::next`] call decided.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Incoming {
    /// A whole text message, assembled over its fragments.
    Text(String),
    /// A ping and its payload, to answer with a pong carrying the same.
    Ping(Vec<u8>),
    /// A pong, ignored.
    Pong,
    /// A close: the client's code and reason, or nothing when it sent no
    /// payload, to echo before shutting the stream down.
    Close(Option<(u16, String)>),
    /// A protocol failure: the close code to send before shutting down.
    Fail(u16),
    /// The stream ended, in a header or a payload: the connection is gone.
    Gone,
}

/// Reads masked client frames.
pub(crate) struct Reader(websocket::Reader);

impl Reader {
    /// Reads messages of at most `limit` payload bytes, summed over
    /// fragments; past it [`Incoming::Fail`] carries 1009.
    pub(crate) fn new(limit: usize) -> Self {
        Self(websocket::Reader::new(Sender::Client, limit))
    }

    /// Reads one frame: a whole text message, a control frame's answer, a
    /// protocol failure's close code, or [`Incoming::Gone`] at EOF.
    pub(crate) fn next(&mut self, read: &mut impl BufRead) -> Incoming {
        match self.0.next(read) {
            websocket::Incoming::Text(text) => Incoming::Text(text),
            websocket::Incoming::Ping(payload) => Incoming::Ping(payload),
            websocket::Incoming::Pong => Incoming::Pong,
            websocket::Incoming::Close(payload) => {
                Incoming::Close(payload.split_first_chunk().map(|(code, reason)| {
                    let reason = String::from_utf8_lossy(reason).into_owned();
                    (u16::from_be_bytes(*code), reason)
                }))
            }
            websocket::Incoming::Fail(code) => Incoming::Fail(code),
            websocket::Incoming::Gone => Incoming::Gone,
        }
    }
}

/// Writes `payload` as one unmasked text frame with FIN set.
pub(crate) fn text_frame(payload: &[u8]) -> Vec<u8> {
    websocket::frame(0x81, payload, None)
}

/// Writes `payload` as one unmasked pong frame.
pub(crate) fn pong_frame(payload: &[u8]) -> Vec<u8> {
    websocket::frame(0x8A, payload, None)
}

/// Writes a close frame carrying `code` and `reason`.
pub(crate) fn close_frame(code: u16, reason: &str) -> Vec<u8> {
    let payload = [&code.to_be_bytes(), reason.as_bytes()].concat();
    websocket::frame(0x88, &payload, None)
}

/// Echoes a client's close: its code with an empty reason, or an empty
/// payload when it sent none.
pub(crate) fn echo_close(code: Option<u16>) -> Vec<u8> {
    match code {
        Some(code) => close_frame(code, ""),
        None => websocket::frame(0x88, &[], None),
    }
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
