/// A host and port parsed from an HTTP(S) URL.
pub type Host = (String, u16);

/// The URL's host and port, normalised to the scheme's default port when absent.
// debt: host_of mirrors what crates/tools/src/web_fetch/target.rs connects to through http::Uri, ceiling: two parsers, upgrade trigger: a shared normaliser in contract, or a cross-crate test, once the fast path changes
pub fn host_of(url: &str) -> Option<Host> {
    let (scheme, rest) = url.split_once("://")?;
    let default = if scheme.eq_ignore_ascii_case("https") {
        443
    } else if scheme.eq_ignore_ascii_case("http") {
        80
    } else {
        return None;
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let (host, tail) = bracketed.split_once(']')?;
        let port = if tail.is_empty() {
            ""
        } else {
            tail.strip_prefix(':')?
        };
        (host, port)
    } else {
        authority.split_once(':').unwrap_or((authority, ""))
    };
    if host.is_empty() || !host.is_ascii() || host.contains(['%', '[', ']', ' ', '\t', '\n', '\r'])
    {
        return None;
    }
    let port = if port.is_empty() {
        default
    } else {
        if !port.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        port.parse().ok()?
    };
    Some((host.to_ascii_lowercase(), port))
}

#[cfg(test)]
#[path = "url_host_tests.rs"]
mod tests;
