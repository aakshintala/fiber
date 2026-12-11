#![allow(clippy::unwrap_used, reason = "test code; a failure is the test's")]

use super::{models_dev_url, write_models_dev};
use crate::{MUST_SUCCEED_WITHIN, TempDir};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};

#[test]
fn writes_exact_model_dev_cache_bytes() {
    let home = TempDir::new("models-dev-write");
    let bytes = b"{\"models\":[\"exact bytes\"]}\n";

    write_models_dev(home.path(), bytes).unwrap();

    assert_eq!(
        std::fs::read(home.path().join("cache/models.dev/api.json")).unwrap(),
        bytes
    );
}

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
