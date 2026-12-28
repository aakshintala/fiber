//! The RFC 6455 pieces both ends of a websocket share: the frame reader and
//! writer, and the accept key. Each side picks the size limit and the mask
//! direction.

use std::io::BufRead;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ring::digest;

/// Payload bytes read per round: a peer-declared length never sizes an
/// allocation. A multiple of the mask key's four bytes.
const CHUNK: usize = 4_096;

/// The end that sent the frames a [`Reader`] reads: a client masks its
/// frames and a server does not.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Sender {
    /// Frames must be masked.
    Client,
    /// Frames must be unmasked.
    Server,
}

/// What one [`Reader::next`] call decided.
#[derive(Debug, PartialEq, Eq)]
pub enum Incoming {
    /// A whole text message, assembled over its fragments.
    Text(String),
    /// A ping and its payload, to answer with a pong carrying the same.
    Ping(Vec<u8>),
    /// A pong.
    Pong,
    /// A close and its checked payload: empty, or a code an endpoint may
    /// send followed by a UTF-8 reason.
    Close(Vec<u8>),
    /// A protocol failure: the close code to send before shutting down.
    Fail(u16),
    /// The stream ended, in a header or a payload: the connection is gone.
    Gone,
}

/// Reads frames through one [`BufRead`], so bytes buffered past a frame are
/// never lost. A fragmented text message assembles across calls; control
/// frames between its fragments answer at once.
pub struct Reader {
    sender: Sender,
    limit: usize,
    open: Option<Vec<u8>>,
}

impl Reader {
    /// Reads `sender`'s messages of at most `limit` payload bytes, summed
    /// over fragments; past it [`Incoming::Fail`] carries 1009.
    pub fn new(sender: Sender, limit: usize) -> Self {
        Self {
            sender,
            limit,
            open: None,
        }
    }

    /// Reads up to the next whole text message, control frame, protocol
    /// failure or end of stream.
    pub fn next(&mut self, read: &mut impl BufRead) -> Incoming {
        loop {
            let mut head = [0; 2];
            if read.read_exact(&mut head).is_err() {
                return Incoming::Gone;
            }
            let [first, second] = head;
            // RSV bits must be clear: no extensions are negotiated.
            if first & 0x70 != 0 {
                return Incoming::Fail(1002);
            }
            let opcode = first & 0x0f;
            if !matches!(opcode, 0 | 1 | 2 | 8 | 9 | 10) {
                return Incoming::Fail(1002);
            }
            let masked = second & 0x80 != 0;
            if masked != (self.sender == Sender::Client) {
                return Incoming::Fail(1002);
            }
            let len = match second & 0x7f {
                126 => {
                    let mut bytes = [0; 2];
                    if read.read_exact(&mut bytes).is_err() {
                        return Incoming::Gone;
                    }
                    let len = u64::from(u16::from_be_bytes(bytes));
                    // Lengths use the minimal encoding.
                    if len < 126 {
                        return Incoming::Fail(1002);
                    }
                    len
                }
                127 => {
                    let mut bytes = [0; 8];
                    if read.read_exact(&mut bytes).is_err() {
                        return Incoming::Gone;
                    }
                    let len = u64::from_be_bytes(bytes);
                    // Minimal, and the top bit is never set.
                    if len < 65_536 || len & (1 << 63) != 0 {
                        return Incoming::Fail(1002);
                    }
                    len
                }
                short => u64::from(short),
            };
            let mut key = None;
            if masked {
                let mut bytes = [0; 4];
                if read.read_exact(&mut bytes).is_err() {
                    return Incoming::Gone;
                }
                key = Some(bytes);
            }
            let fin = first & 0x80 != 0;
            if opcode >= 8 {
                // FIN must be set, and 125 bytes is the most a control
                // frame carries.
                if !fin || len > 125 {
                    return Incoming::Fail(1002);
                }
                let mut payload = Vec::new();
                if let Err(end) = payload_read(read, len, key, usize::MAX, &mut payload) {
                    return end;
                }
                return match opcode {
                    8 => close(payload),
                    9 => Incoming::Ping(payload),
                    10 => Incoming::Pong,
                    _ => Incoming::Fail(1002),
                };
            }
            // A continuation needs a message open, and a new message none.
            if (opcode == 0) == self.open.is_none() {
                return Incoming::Fail(1002);
            }
            if opcode == 2 {
                return Incoming::Fail(1003);
            }
            let bytes = self.open.get_or_insert_with(Vec::new);
            if let Err(end) = payload_read(read, len, key, self.limit, bytes) {
                return end;
            }
            if !fin {
                continue;
            }
            let bytes = self.open.take().unwrap_or_default();
            return match String::from_utf8(bytes) {
                Ok(text) => Incoming::Text(text),
                Err(_) => Incoming::Fail(1007),
            };
        }
    }
}

/// Appends `len` payload bytes to `bytes`, unmasked with `key`, a chunk at a
/// time. `Err` holds what to answer: gone, or 1009 once `bytes` passes `limit`.
fn payload_read(
    read: &mut impl BufRead,
    len: u64,
    key: Option<[u8; 4]>,
    limit: usize,
    bytes: &mut Vec<u8>,
) -> Result<(), Incoming> {
    let mut remaining = len;
    let mut chunk = [0; CHUNK];
    while remaining > 0 {
        let want = usize::try_from(remaining).map_or(CHUNK, |left| left.min(CHUNK));
        let Some(slot) = chunk.get_mut(..want) else {
            return Err(Incoming::Gone);
        };
        if read.read_exact(slot).is_err() {
            return Err(Incoming::Gone);
        }
        if let Some(key) = key {
            for (byte, mask) in slot.iter_mut().zip(key.iter().cycle()) {
                *byte ^= *mask;
            }
        }
        bytes.extend_from_slice(slot);
        if bytes.len() > limit {
            return Err(Incoming::Fail(1009));
        }
        remaining = remaining.saturating_sub(u64::try_from(want).unwrap_or(u64::MAX));
    }
    Ok(())
}

/// Checks a close frame's payload: one byte is a failure, a code no endpoint
/// may send is never echoed, and the reason is UTF-8.
fn close(payload: Vec<u8>) -> Incoming {
    if payload.is_empty() {
        return Incoming::Close(payload);
    }
    let Some((code, reason)) = payload.split_first_chunk() else {
        return Incoming::Fail(1002);
    };
    // 1004, 1005, 1006 and 1015 must never be set, and 1016 to 2999 are
    // unassigned.
    if !matches!(u16::from_be_bytes(*code), 1000..=1003 | 1007..=1014 | 3000..=4999) {
        return Incoming::Fail(1002);
    }
    if std::str::from_utf8(reason).is_err() {
        return Incoming::Fail(1007);
    }
    Incoming::Close(payload)
}

/// One frame: `first` holds FIN and the opcode, the length follows in its
/// minimal encoding, and `mask` (a client's frames) masks the payload.
pub fn frame(first: u8, payload: &[u8], mask: Option<[u8; 4]>) -> Vec<u8> {
    let mut out = Vec::with_capacity(14 + payload.len());
    out.push(first);
    let masked = if mask.is_some() { 0x80 } else { 0 };
    let len = payload.len();
    if len < 126 {
        out.push(masked | u8::try_from(len).unwrap_or(u8::MAX));
    } else if let Ok(short) = u16::try_from(len) {
        out.push(masked | 126);
        out.extend_from_slice(&short.to_be_bytes());
    } else {
        out.push(masked | 127);
        out.extend_from_slice(&u64::try_from(len).unwrap_or(u64::MAX).to_be_bytes());
    }
    match mask {
        Some(mask) => {
            out.extend_from_slice(&mask);
            out.extend(
                payload
                    .iter()
                    .zip(mask.iter().cycle())
                    .map(|(byte, mask)| byte ^ mask),
            );
        }
        None => out.extend_from_slice(payload),
    }
    out
}

/// The `Sec-WebSocket-Accept` answer for `key`: SHA-1 of the key and the
/// websocket GUID, base64-encoded (RFC 6455, 1.3).
pub fn accept_key(key: &str) -> String {
    let mut context = digest::Context::new(&digest::SHA1_FOR_LEGACY_USE_ONLY);
    context.update(key.as_bytes());
    context.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    STANDARD.encode(context.finish())
}
