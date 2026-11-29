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
#[path = "models_dev_tests.rs"]
mod tests;
