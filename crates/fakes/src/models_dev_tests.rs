#![allow(clippy::unwrap_used, reason = "test code; a failure is the test's")]

use super::models_dev_url;
use crate::MUST_SUCCEED_WITHIN;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};

#[test]
fn returns_api_url_and_fallback_response() {
    let url = models_dev_url().unwrap();
    let base = url.strip_suffix("/api.json").unwrap();
    let address = base.strip_prefix("http://").unwrap();
    let address = address.parse::<SocketAddr>().unwrap();
    let mut stream = TcpStream::connect_timeout(&address, MUST_SUCCEED_WITHIN).unwrap();
    stream.set_read_timeout(Some(MUST_SUCCEED_WITHIN)).unwrap();
    stream.set_write_timeout(Some(MUST_SUCCEED_WITHIN)).unwrap();
    write!(
        stream,
        "GET /api.json HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response:?}");
    assert!(response.ends_with("\r\n\r\n{}"), "{response:?}");
}
