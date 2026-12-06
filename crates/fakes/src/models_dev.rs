use std::fs;
use std::io;
use std::path::Path;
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

/// Atomically writes raw catalog bytes to `cache/models.dev/api.json` under
/// `home`, with mode `0o600`.
pub fn write_models_dev(home: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = home.join("cache/models.dev");
    fs::create_dir_all(&parent)?;
    support::atomic::write_atomic(&parent.join("api.json"), bytes, 0o600)
}

#[cfg(test)]
#[path = "models_dev_tests.rs"]
mod tests;
