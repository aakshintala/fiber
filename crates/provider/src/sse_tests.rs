use std::io::{BufReader, ErrorKind, Read};

use contract::ErrorCode;

use super::read;
use crate::Error;

/// Supplies an incomplete event line, then reports a read failure.
struct FailsAfterPrefix {
    kind: ErrorKind,
    sent_prefix: bool,
}

impl Read for FailsAfterPrefix {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.sent_prefix {
            return Err(std::io::Error::new(self.kind, "read failed"));
        }
        self.sent_prefix = true;
        let prefix = b"data: partial\n";
        buf[..prefix.len()].copy_from_slice(prefix);
        Ok(prefix.len())
    }
}

fn events(stream: &str) -> Vec<String> {
    let mut out = Vec::new();
    read(stream.as_bytes(), |data| {
        out.push(data.to_owned());
        Ok(false)
    })
    .unwrap();
    out
}

#[test]
fn each_blank_line_dispatches_the_data_before_it() {
    let stream = "event: a\ndata: {\"n\":1}\n\nevent: b\r\ndata:{\"n\":2}\r\n\r\n";
    assert_eq!(events(stream), ["{\"n\":1}", "{\"n\":2}"]);
}

#[test]
fn data_lines_join_with_newlines_and_comments_are_skipped() {
    let stream = ": keep-alive\ndata: one\ndata: two\nid: 7\n\n";
    assert_eq!(events(stream), ["one\ntwo"]);
}

#[test]
fn an_event_the_stream_ends_inside_is_dropped() {
    assert_eq!(events("data: done\n\ndata: half"), ["done"]);
}

#[test]
fn a_timed_out_partial_event_reports_timeout() {
    let stream = BufReader::new(FailsAfterPrefix {
        kind: ErrorKind::TimedOut,
        sent_prefix: false,
    });
    let error = read(stream, |_| Ok(false)).unwrap_err();
    assert!(
        matches!(&error, Error::Timeout(_)),
        "a timed-out partial event is a timeout: {error:?}"
    );
    assert_eq!(error.code(), ErrorCode::Timeout);
}

#[test]
fn a_non_timeout_partial_event_stays_connection_failed() {
    let stream = BufReader::new(FailsAfterPrefix {
        kind: ErrorKind::ConnectionReset,
        sent_prefix: false,
    });
    let error = read(stream, |_| Ok(false)).unwrap_err();
    assert!(
        matches!(&error, Error::Connection(_)),
        "a reset while reading a partial event is a connection failure: {error:?}"
    );
    assert_eq!(error.code(), ErrorCode::ConnectionFailed);
}

#[test]
fn a_field_that_only_starts_with_data_is_not_data() {
    assert_eq!(events("database: x\ndata: y\n\n"), ["y"]);
}

#[test]
fn on_data_returning_true_stops_the_read() {
    let mut seen = 0;
    read("data: 1\n\ndata: 2\n\n".as_bytes(), |_| {
        seen += 1;
        Ok(true)
    })
    .unwrap();
    assert_eq!(seen, 1);
}
