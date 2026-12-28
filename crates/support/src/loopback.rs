//! One HTTP request on a loopback callback listener: reading its head,
//! parsing its request line and query, and answering it. The caller keeps
//! its own accept loop, deadline and policy for a bad request.

use std::io::{Read, Write};

/// The longest request head a callback listener reads. Past it the client
/// gets a 431 and the listener serves the next connection.
pub const MAX_HEAD: usize = 8 * 1024;

/// How many reads in a row a connection may send nothing before the listener
/// drops it and serves the next. A listener serves one connection at a time
/// and browsers open idle speculative connections, so silence on one cannot
/// end the wait. The count restarts whenever bytes arrive.
pub const SILENT_POLLS: u32 = 100;

/// What the browser shows after the redirect.
const PAGE: &str =
    "<!doctype html><title>Fiber</title><p>You can close this tab and return to Fiber.</p>";

/// How reading a request head ended.
pub enum Head {
    /// The head, through its blank line.
    Complete(Vec<u8>),
    /// The first [`MAX_HEAD`] bytes of a longer head.
    TooLong(Vec<u8>),
    /// Closed, or silent or failing for the bound of reads in a row.
    Gone,
    /// The caller stopped the read.
    Stopped,
}

/// Whether `head` ends with the blank line that ends a request head.
pub fn head_ended(head: &[u8]) -> bool {
    head.ends_with(b"\r\n\r\n") || head.ends_with(b"\n\n")
}

/// Reads one byte at a time through the blank line that ends the head.
/// `stopped` is asked before every read, so a client that keeps sending
/// cannot outlive the caller's wait. `polled` hears each read's outcome:
/// true for a byte, false for a read that failed.
pub fn read_head(
    stream: &mut impl Read,
    silent_polls: u32,
    mut stopped: impl FnMut() -> bool,
    mut polled: impl FnMut(bool),
) -> Head {
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    let mut silent = 0;
    while !head_ended(&head) {
        if stopped() {
            return Head::Stopped;
        }
        if head.len() >= MAX_HEAD {
            return Head::TooLong(head);
        }
        match stream.read(&mut byte) {
            Ok(0) => return Head::Gone,
            Ok(_) => {
                head.push(byte[0]);
                silent = 0;
                polled(true);
            }
            // A read that times out is one silent poll. Any other error
            // counts as one too, so a connection that keeps failing ends
            // within the same bound.
            Err(_) => {
                silent += 1;
                polled(false);
                if silent >= silent_polls {
                    return Head::Gone;
                }
            }
        }
    }
    Head::Complete(head)
}

/// The target of the request line `METHOD target HTTP/x`.
pub fn request_target(head: &[u8]) -> Option<&str> {
    let line = head.split(|byte| *byte == b'\n').next()?;
    let line = std::str::from_utf8(line).ok()?;
    let mut parts = line.split_whitespace();
    let (_method, target, version) = (parts.next()?, parts.next()?, parts.next()?);
    (version.starts_with("HTTP/") && parts.next().is_none()).then_some(target)
}

/// A request target's path and query; the query is empty with no `?`.
pub fn split_target(target: &str) -> (&str, &str) {
    target.split_once('?').unwrap_or((target, ""))
}

/// A query string's parameters, in order and still encoded. A bare `?` or
/// an empty pair gives nothing; a key without `=` has an empty value.
pub fn query_pairs(query: &str) -> impl Iterator<Item = (&str, &str)> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
}

/// Percent-decodes one query key or value, with `+` as a space. A `%`
/// without two hex digits stays literal.
pub fn form_decode(text: &str) -> Vec<u8> {
    crate::percent_decode(text.replace('+', " ").as_bytes())
}

/// Writes the reply for `status`, with the closing page on a 200. A peer
/// that has gone is not an error.
pub fn respond(stream: &mut impl Write, status: &str) {
    let body = if status.starts_with("200") { PAGE } else { "" };
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    match stream.write_all(reply.as_bytes()) {
        Ok(()) | Err(_) => {}
    }
}
