use std::io;
use std::sync::OnceLock;

use crate::{ProviderServer, Response};

/// URL of the shared `models.dev` fallback list: one lazily started fallback
/// [`ProviderServer`] answering `200` `{}` per test binary, at `{base}/api.json`.
/// Returns the server's [`io::Error`] when the fallback fails to start.
pub fn models_dev_url() -> io::Result<String> {
    static SERVER: OnceLock<ProviderServer> = OnceLock::new();

    if SERVER.get().is_none() {
        let server = ProviderServer::start_with_fallback([], Response::status(200, "{}"))?;
        match SERVER.set(server) {
            Ok(()) | Err(_) => {}
        }
    }

    let server = SERVER
        .get()
        .ok_or_else(|| io::Error::other("models.dev fallback server was not initialized"))?;
    Ok(format!("{}/api.json", server.url()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "test code; a failure is the test's")]

    use super::models_dev_url;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;

    #[test]
    fn returns_api_url_and_fallback_response() {
        let url = models_dev_url().unwrap();
        let base = url.strip_suffix("/api.json").unwrap();
        let address = base.strip_prefix("http://").unwrap();
        let address = address.parse::<SocketAddr>().unwrap();
        let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(10)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .unwrap();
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
}
