//! The client's end of the websocket frames: unmasked server frames in,
//! masked client frames out, over `support::websocket`.
use std::io::{self, BufRead};

use support::websocket::{self, Sender};

pub(super) use support::websocket::Incoming;

pub(super) struct Reader(websocket::Reader);

impl Default for Reader {
    fn default() -> Self {
        Self(websocket::Reader::new(Sender::Server, usize::MAX))
    }
}

impl Reader {
    pub(super) fn next(&mut self, read: &mut impl BufRead) -> Incoming {
        match self.0.next(read) {
            // A message becomes one line for the caller, so it holds no newline.
            Incoming::Text(text) if text.contains('\n') => Incoming::Fail(1007),
            frame @ (Incoming::Text(_)
            | Incoming::Ping(_)
            | Incoming::Pong
            | Incoming::Close(_)
            | Incoming::Fail(_)
            | Incoming::Gone) => frame,
        }
    }
}

pub(super) fn encode(
    opcode: u8,
    payload: &[u8],
    draw: &mut impl FnMut(&mut [u8; 4]) -> io::Result<()>,
) -> io::Result<Vec<u8>> {
    let mut mask = [0; 4];
    draw(&mut mask)?;
    Ok(websocket::frame(0x80 | opcode, payload, Some(mask)))
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
